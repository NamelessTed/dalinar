//! Self-Update (23): find a newer Dalinar release at the private release
//! location, tell the user, and only after they approve that version,
//! download it, verify it and hand it to the system package manager.
//! Decisions: `docs/adr/0010-self-update-signed-packages-root-helper.md`.
//!
//! - **Check** (at startup, every `self_update_check_interval`, and on
//!   `POST /api/self-update/check`): read `latest` and its `.minisig` only.
//!   A release is offered when it's newer than this Dalinar (pacman's
//!   order) and its signature is by the configured key, for that exact file.
//! - **Approve** (`POST /api/self-update/install {version}`): download into
//!   `<data_dir>/self-update/downloads/`, verify every byte against the
//!   signature, save which Launch Profiles are running
//!   (`self-update/resume.json`), then the Package Installer.
//! - **After the upgrade** the package restarts the service; the new
//!   version starts the saved Profiles again (with the autostart ones) and
//!   reports `updated_from`. Its bundled Engine Catalog is in effect simply
//!   because it is embedded in the new binary.
//!
//! State: `GET /api/self-update` and the `self_update` topic (same view).

pub mod install;
pub mod source;
pub mod view;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dalinar_release::helper::{DOWNLOADS_IN_DATA_DIR, MAX_PACKAGE_BYTES};
use dalinar_release::{PackageFile, ReleaseSignature, UpdateConfig, vercmp};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;

use crate::config::{SelfUpdateSetting, ServiceConfig};
use crate::events::EventBus;
use crate::files::write_atomic;
use crate::instances::Supervisor;

use install::PackageInstaller;
use source::{ReleaseErrorKind, ReleaseSource};
pub use view::{AvailableRelease, DownloadProgress, SelfUpdateView, UpdateError, UpdateState};

/// The topic carrying [`SelfUpdateView`].
pub const TOPIC: &str = "self_update";

/// Installer output lines kept in the view.
const OUTPUT_LINES: usize = 200;

/// Refusals of `check` / `approve`, for the control API.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelfUpdateError {
    NotConfigured(String),
    Busy(UpdateState),
    NoUpdate,
    /// The approved version isn't the one on offer.
    VersionMismatch {
        approved: String,
        offered: String,
    },
    /// No rollback generation is cached.
    NoRollback,
    /// The resume file could not be written.
    RollbackWriteFailed(String),
}

#[derive(Clone)]
pub struct SelfUpdate {
    inner: Arc<Inner>,
}

struct Inner {
    config: Option<UpdateConfig>,
    version: String,
    dir: PathBuf,
    downloads: PathBuf,
    /// The pacman package cache to read the superseded package from.
    cache_dir: PathBuf,
    /// One-slot local rollback cache: the superseded generation + a `version`
    /// marker. See `cache_previous_generation`.
    rollback: PathBuf,
    check_interval: Duration,
    source: Option<Arc<dyn ReleaseSource>>,
    installer: Arc<dyn PackageInstaller>,
    instances: Supervisor,
    events: EventBus,
    view: Mutex<SelfUpdateView>,
    /// The release on offer and its signature (from the last check).
    /// Lock order: `view`, then `offer`.
    offer: Mutex<Option<Offer>>,
    /// Launch Profiles to start again after an update (taken once).
    resume: Mutex<Vec<String>>,
}

/// The release on offer: its package, signature, and the `.minisig` text.
type Offer = (PackageFile, ReleaseSignature, String);

/// `<data_dir>/self-update/resume.json`: written just before the install.
#[derive(Serialize, Deserialize)]
struct Resume {
    from_version: String,
    target_version: String,
    launch_profile_ids: Vec<String>,
}

/// Whether two paths name the same directory, as the helper decides it:
/// it compares canonical paths, so a symlinked data dir is the same dir.
/// Either path may not exist yet (the downloads dir is created on the first
/// download), so the deepest existing ancestor is resolved and the rest
/// re-appended.
fn same_dir(a: &Path, b: &Path) -> bool {
    fn resolve(p: &Path) -> PathBuf {
        let mut tail = Vec::new();
        let mut cur = p;
        loop {
            if let Ok(real) = std::fs::canonicalize(cur) {
                return tail.iter().rev().fold(real, |acc, part| acc.join(part));
            }
            match (cur.parent(), cur.file_name()) {
                (Some(parent), Some(name)) => {
                    tail.push(name.to_owned());
                    cur = parent;
                }
                _ => return p.to_path_buf(),
            }
        }
    }
    a == b || resolve(a) == resolve(b)
}

impl SelfUpdate {
    pub fn new(
        config: &ServiceConfig,
        source: Option<Arc<dyn ReleaseSource>>,
        installer: Arc<dyn PackageInstaller>,
        instances: Supervisor,
        events: &EventBus,
    ) -> Self {
        let dir = config.data_dir.join("self-update");
        let downloads = config.data_dir.join(DOWNLOADS_IN_DATA_DIR);
        let rollback = dir.join("rollback");
        let cache_dir = config.pacman_cache_dir.clone();
        // The helper confines the package path to its own fixed dir; a
        // service pointed at another data dir (XDG_DATA_HOME, DALINAR_DATA_DIR)
        // could only learn that after the user authenticated (SPEC-C-14).
        let helper_downloads = installer.expected_downloads_dir();
        let (update_config, state, error) = match &config.self_update {
            SelfUpdateSetting::NotConfigured => (None, UpdateState::NotConfigured, None),
            SelfUpdateSetting::Invalid(e) => (
                None,
                UpdateState::Misconfigured,
                Some(UpdateError::new("self_update_misconfigured", e.clone())),
            ),
            SelfUpdateSetting::Configured(c) => (Some((**c).clone()), UpdateState::Idle, None),
        };
        let (update_config, state, error) = match helper_downloads {
            Some(expected) if update_config.is_some() && !same_dir(&expected, &downloads) => (
                None,
                UpdateState::Misconfigured,
                Some(UpdateError::new(
                    "self_update_unavailable",
                    format!(
                        "the install helper only accepts packages in {}, but this Dalinar \
                             downloads to {}; run it with its default data dir \
                             (~/.local/share/dalinar) to update itself",
                        expected.display(),
                        downloads.display(),
                    ),
                )),
            ),
            _ => (update_config, state, error),
        };
        let source = update_config
            .as_ref()
            .map(|c| source.unwrap_or_else(|| source::for_location(&c.location)));

        let (updated_from, resume) = read_resume(&dir, &config.version);
        let view = SelfUpdateView {
            state,
            current_version: config.version.clone(),
            location: update_config.as_ref().map(|c| c.location.to_string()),
            available: None,
            progress: None,
            output: Vec::new(),
            error,
            checked_at: None,
            updated_from,
            rollback_version: Self::read_rollback_version(&rollback),
        };
        events.set_state(TOPIC, &view);
        Self {
            inner: Arc::new(Inner {
                config: update_config,
                version: config.version.clone(),
                dir,
                downloads: config.data_dir.join(DOWNLOADS_IN_DATA_DIR),
                cache_dir,
                rollback,
                check_interval: config.self_update_check_interval,
                source,
                installer,
                instances,
                events: events.clone(),
                view: Mutex::new(view),
                offer: Mutex::new(None),
                resume: Mutex::new(resume),
            }),
        }
    }

    pub fn view(&self) -> SelfUpdateView {
        self.inner.view.lock().unwrap().clone()
    }

    /// The Launch Profiles that had an Instance running when this version
    /// was installed. Empty after the first call, and unless this start is
    /// the one right after that update.
    pub fn take_resume(&self) -> Vec<String> {
        std::mem::take(&mut *self.inner.resume.lock().unwrap())
    }

    /// Look for a newer release now (returns at once; the result arrives on
    /// the topic).
    pub fn check(&self) -> Result<SelfUpdateView, SelfUpdateError> {
        self.begin_check()?;
        let me = self.clone();
        tokio::spawn(async move { me.finish_check().await });
        Ok(self.view())
    }

    /// The user approved installing `version`: download, verify, install.
    pub fn approve(&self, version: &str) -> Result<SelfUpdateView, SelfUpdateError> {
        self.configured()?;
        let (package, signature, sig_text) = {
            let mut view = self.inner.view.lock().unwrap();
            if view.state.is_busy() {
                return Err(SelfUpdateError::Busy(view.state));
            }
            let offer = self.inner.offer.lock().unwrap().clone();
            let Some((package, signature, sig_text)) = offer else {
                return Err(SelfUpdateError::NoUpdate);
            };
            if package.version() != version {
                return Err(SelfUpdateError::VersionMismatch {
                    approved: version.to_owned(),
                    offered: package.version().to_owned(),
                });
            }
            view.state = UpdateState::Downloading;
            view.progress = Some(DownloadProgress {
                received_bytes: 0,
                total_bytes: None,
            });
            view.output.clear();
            view.error = None;
            self.inner.events.set_state(TOPIC, &*view);
            (package, signature, sig_text)
        };
        let me = self.clone();
        tokio::spawn(async move { me.download_and_install(package, signature, sig_text).await });
        Ok(self.view())
    }

    /// The user asked to roll back to the cached generation: write the
    /// resume file, then hand the rollback to the helper. Runs in the
    /// background like an install does.
    pub fn rollback(&self) -> Result<SelfUpdateView, SelfUpdateError> {
        self.configured()?;
        let recorded =
            Self::read_rollback_version(&self.inner.rollback).ok_or(SelfUpdateError::NoRollback)?;
        let running: Vec<String> = self
            .inner
            .instances
            .running()
            .into_iter()
            .map(|i| i.launch_profile_id)
            .collect();
        let resume = Resume {
            from_version: self.inner.version.clone(),
            target_version: recorded.clone(),
            launch_profile_ids: running,
        };
        write_atomic(
            &self.inner.dir.join("resume.json"),
            &serde_json::to_vec_pretty(&resume).expect("resume json"),
        )
        .map_err(|e| SelfUpdateError::RollbackWriteFailed(e.to_string()))?;
        let me = self.clone();
        tokio::spawn(async move { me.rollback_and_restart(recorded).await });
        Ok(self.view())
    }

    async fn rollback_and_restart(&self, recorded: String) {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let forward = {
            let me = self.clone();
            tokio::spawn(async move {
                while let Some(line) = rx.recv().await {
                    me.update(|v| {
                        v.output.push(line);
                        let extra = v.output.len().saturating_sub(OUTPUT_LINES);
                        v.output.drain(..extra);
                    });
                }
            })
        };
        let log = self.inner.dir.join("rollback.log");
        let result = self.inner.installer.rollback(&log, tx).await;
        let _ = forward.await;
        match result {
            Ok(_) => self.update(|v| {
                v.state = UpdateState::Installed;
                v.progress = None;
                v.output.push(format!(
                    "Rolled back to {recorded}. Dalinar restarts with it."
                ));
            }),
            Err(e) => {
                let _ = std::fs::remove_file(self.inner.dir.join("resume.json"));
                tracing::warn!("self-update rollback to {recorded} failed: {}", e.message);
                self.update(|v| {
                    v.state = UpdateState::Failed;
                    v.progress = None;
                    v.error = Some(UpdateError::new(e.code, e.message));
                });
            }
        }
    }

    /// Background task: check at startup, then every interval.
    pub async fn run(self) {
        if self.inner.config.is_none() {
            return;
        }
        loop {
            if self.begin_check().is_ok() {
                self.finish_check().await;
            }
            tokio::time::sleep(self.inner.check_interval).await;
        }
    }

    fn configured(&self) -> Result<&UpdateConfig, SelfUpdateError> {
        self.inner.config.as_ref().ok_or_else(|| {
            SelfUpdateError::NotConfigured(
                self.view()
                    .error
                    .map(|e| e.message)
                    .unwrap_or_else(|| "no /etc/dalinar/self-update.toml".to_owned()),
            )
        })
    }

    fn update(&self, f: impl FnOnce(&mut SelfUpdateView)) {
        let mut view = self.inner.view.lock().unwrap();
        f(&mut view);
        view.rollback_version = Self::read_rollback_version(&self.inner.rollback);
        self.inner.events.set_state(TOPIC, &*view);
    }

    /// The cached generation's version, read from the rollback cache's
    /// `version` marker. Reads on every view refresh so the button state
    /// stays honest as the cache changes.
    fn read_rollback_version(rollback: &Path) -> Option<String> {
        let marker = std::fs::read_to_string(rollback.join("version")).ok()?;
        let recorded = marker.trim().to_owned();
        if recorded.is_empty() {
            None
        } else {
            Some(recorded)
        }
    }

    fn begin_check(&self) -> Result<(), SelfUpdateError> {
        self.configured()?;
        let mut view = self.inner.view.lock().unwrap();
        if view.state.is_busy() {
            return Err(SelfUpdateError::Busy(view.state));
        }
        view.state = UpdateState::Checking;
        self.inner.events.set_state(TOPIC, &*view);
        Ok(())
    }

    async fn finish_check(&self) {
        let result = self.find_release().await;
        let mut view = self.inner.view.lock().unwrap();
        let mut offer = self.inner.offer.lock().unwrap();
        view.checked_at = Some(unix_now());
        view.progress = None;
        match result {
            Ok(None) => {
                *offer = None;
                view.state = UpdateState::UpToDate;
                view.available = None;
                view.error = None;
            }
            Ok(Some(found)) => {
                view.state = UpdateState::UpdateAvailable;
                view.available = Some(AvailableRelease {
                    version: found.0.version().to_owned(),
                    file: found.0.file_name().to_owned(),
                });
                view.error = None;
                *offer = Some(found);
            }
            Err(e) => {
                *offer = None;
                view.state = UpdateState::CheckFailed;
                view.available = None;
                view.error = Some(e);
            }
        }
        self.inner.events.set_state(TOPIC, &*view);
    }

    /// The newest release, if it's newer than this Dalinar and validly
    /// signed for its file name.
    async fn find_release(&self) -> Result<Option<Offer>, UpdateError> {
        let (Some(config), Some(source)) = (&self.inner.config, &self.inner.source) else {
            return Ok(None);
        };
        let unreachable = |e: source::ReleaseError| match e.kind {
            ReleaseErrorKind::NotFound => UpdateError::new("release_not_found", e.message),
            _ => UpdateError::new("release_location_unavailable", e.message),
        };
        let latest = source.latest().await.map_err(unreachable)?;
        let package = PackageFile::parse(latest.trim())
            .map_err(|e| UpdateError::new("release_index_invalid", e.to_string()))?;
        if vercmp(package.version(), &self.inner.version) != std::cmp::Ordering::Greater {
            return Ok(None);
        }
        let text = source.signature(&package).await.map_err(unreachable)?;
        let signature = ReleaseSignature::parse(&text)
            .map_err(|e| UpdateError::new(e.code(), e.to_string()))?;
        config
            .public_key
            .check(&signature, package.file_name())
            .map_err(|e| {
                UpdateError::new(
                    e.code(),
                    format!("{}: {e}. It is not offered.", package.file_name()),
                )
            })?;
        Ok(Some((package, signature, text)))
    }

    async fn download_and_install(
        &self,
        package: PackageFile,
        signature: ReleaseSignature,
        sig_text: String,
    ) {
        let downloads = self.inner.downloads.clone();
        // Capture the superseded generation BEFORE the new install (and
        // before anything is downloaded): the running version is still the
        // one about to be replaced. Independent of the install outcome.
        self.cache_previous_generation();
        let result = async {
            let path = self
                .download(&package, &signature, &sig_text, &downloads)
                .await?;
            self.install(&package, &path).await
        }
        .await;
        let _ = std::fs::remove_dir_all(&downloads);
        match result {
            Ok(installed) => self.update(|v| {
                v.state = UpdateState::Installed;
                v.progress = None;
                v.output.push(format!(
                    "Installed {}. Dalinar restarts with it.",
                    if installed.is_empty() {
                        package.version()
                    } else {
                        &installed
                    }
                ));
            }),
            Err(e) => {
                let _ = std::fs::remove_file(self.inner.dir.join("resume.json"));
                tracing::warn!("self-update to {} failed: {}", package.version(), e.message);
                self.update(|v| {
                    v.state = UpdateState::Failed;
                    v.progress = None;
                    v.error = Some(e);
                });
            }
        }
    }

    /// Download into `downloads/` with the signature beside it; every byte
    /// is checked against the signature before the file gets its name.
    /// Copy the currently-running version's package (in pacman's own cache)
    /// into the one-slot rollback cache, overwriting whatever was there.
    /// Never blocks or fails the update: any problem is logged and left to
    /// the caller's normal flow. A missing package (first-ever update, or
    /// an explicit prune of the cache) leaves the cache untouched.
    fn cache_previous_generation(&self) {
        let version = self.inner.version.clone();
        let cache = &self.inner.cache_dir;
        let mut found: Option<PathBuf> = None;
        if let Ok(rd) = std::fs::read_dir(cache) {
            for entry in rd.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.starts_with(&format!("dalinar-{version}-"))
                    && name.ends_with(".pkg.tar.zst")
                {
                    found = Some(entry.path());
                    break;
                }
            }
        }
        let Some(src) = found else {
            tracing::info!(
                "self-update: no cached package for {version} in {}; rollback cache untouched",
                cache.display()
            );
            return;
        };
        if let Err(e) = cache_one_generation(&src, &self.inner.rollback, &version) {
            tracing::warn!("self-update: could not cache previous package: {e}");
        }
    }

    async fn download(
        &self,
        package: &PackageFile,
        signature: &ReleaseSignature,
        sig_text: &str,
        downloads: &Path,
    ) -> Result<PathBuf, UpdateError> {
        let (config, source) = match (&self.inner.config, &self.inner.source) {
            (Some(c), Some(s)) => (c, s),
            _ => return Err(UpdateError::new("self_update_not_configured", "")),
        };
        let io = |e: std::io::Error| UpdateError::new("download_failed", e.to_string());
        let _ = std::fs::remove_dir_all(downloads);
        create_private_dir(&self.inner.dir).map_err(io)?;
        create_private_dir(downloads).map_err(io)?;

        let mut verifier = config
            .public_key
            .verify_file(signature, package.file_name())
            .map_err(|e| UpdateError::new(e.code(), e.to_string()))?;
        let download = source.package(package).await.map_err(|e| {
            UpdateError::new("download_failed", format!("{}: {e}", package.file_name()))
        })?;
        let total = download.size;
        if total.is_some_and(|t| t > MAX_PACKAGE_BYTES) {
            return Err(UpdateError::new(
                "too_large",
                "the package is larger than 1 GiB",
            ));
        }
        let part = downloads.join(format!("{}.part", package.file_name()));
        let mut file = tokio::fs::File::create(&part).await.map_err(io)?;
        let mut received = 0u64;
        let mut last_publish = Instant::now();
        self.update(|v| {
            v.progress = Some(DownloadProgress {
                received_bytes: 0,
                total_bytes: total,
            })
        });
        let mut bytes = download.bytes;
        while let Some(chunk) = bytes.next().await {
            let chunk = chunk.map_err(|e| UpdateError::new("download_failed", e.message))?;
            received += chunk.len() as u64;
            if received > MAX_PACKAGE_BYTES {
                return Err(UpdateError::new(
                    "too_large",
                    "the package is larger than 1 GiB",
                ));
            }
            verifier.update(&chunk);
            file.write_all(&chunk).await.map_err(io)?;
            // The first bytes at once, then at most every 200 ms.
            if received == chunk.len() as u64
                || last_publish.elapsed() >= Duration::from_millis(200)
            {
                last_publish = Instant::now();
                self.update(|v| {
                    v.progress = Some(DownloadProgress {
                        received_bytes: received,
                        total_bytes: total,
                    })
                });
            }
        }
        file.sync_all().await.map_err(io)?;
        drop(file);
        self.update(|v| {
            v.state = UpdateState::Verifying;
            v.progress = Some(DownloadProgress {
                received_bytes: received,
                total_bytes: total.or(Some(received)),
            });
        });
        verifier.finish().map_err(|e| {
            UpdateError::new(
                e.code(),
                format!(
                    "{}: {e}. The download was deleted; nothing was installed.",
                    package.file_name()
                ),
            )
        })?;
        let path = downloads.join(package.file_name());
        std::fs::rename(&part, &path).map_err(io)?;
        // The helper checks this same signature again, as root.
        std::fs::write(downloads.join(package.signature_name()), sig_text).map_err(io)?;
        Ok(path)
    }

    async fn install(&self, package: &PackageFile, path: &Path) -> Result<String, UpdateError> {
        let running: Vec<String> = self
            .inner
            .instances
            .running()
            .into_iter()
            .map(|i| i.launch_profile_id)
            .collect();
        let resume = Resume {
            from_version: self.inner.version.clone(),
            target_version: package.version().to_owned(),
            launch_profile_ids: running,
        };
        write_atomic(
            &self.inner.dir.join("resume.json"),
            &serde_json::to_vec_pretty(&resume).expect("resume json"),
        )
        .map_err(|e| UpdateError::new("install_failed", e.to_string()))?;

        self.update(|v| {
            v.state = UpdateState::Installing;
            v.output.push(format!(
                "Installing {} (the system asks for administrator authentication)…",
                package.version()
            ));
        });
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let forward = {
            let me = self.clone();
            tokio::spawn(async move {
                while let Some(line) = rx.recv().await {
                    me.update(|v| {
                        v.output.push(line);
                        let extra = v.output.len().saturating_sub(OUTPUT_LINES);
                        v.output.drain(..extra);
                    });
                }
            })
        };
        let log = self.inner.dir.join("install.log");
        let result = self.inner.installer.install(path, &log, tx).await;
        let _ = forward.await;
        result.map_err(|f| UpdateError::new(f.code, f.message))
    }
}

/// Read and remove `resume.json`. It counts only when this is the version
/// it was written for (the update happened).
fn read_resume(dir: &Path, version: &str) -> (Option<String>, Vec<String>) {
    let path = dir.join("resume.json");
    let Ok(text) = std::fs::read(&path) else {
        return (None, Vec::new());
    };
    let _ = std::fs::remove_file(&path);
    match serde_json::from_slice::<Resume>(&text) {
        Ok(r) if r.target_version == version => {
            tracing::info!(
                "updated from {} to {version}; starting {} Launch Profile(s) that were running",
                r.from_version,
                r.launch_profile_ids.len()
            );
            (Some(r.from_version), r.launch_profile_ids)
        }
        Ok(r) => {
            tracing::warn!(
                "an update to {} did not happen (this is {version}); not resuming Instances",
                r.target_version
            );
            (None, Vec::new())
        }
        Err(e) => {
            tracing::warn!("{}: {e}", path.display());
            (None, Vec::new())
        }
    }
}

/// Move `src` into the one-slot rollback cache as the cached generation:
/// clear the slot, copy the package, and record the version beside it.
fn cache_one_generation(src: &Path, rollback: &Path, version: &str) -> std::io::Result<()> {
    if rollback.exists() {
        for entry in std::fs::read_dir(rollback)? {
            let p = entry?.path();
            if p.is_dir() {
                std::fs::remove_dir_all(&p)?;
            } else {
                std::fs::remove_file(&p)?;
            }
        }
    }
    create_private_dir(rollback)?;
    std::fs::copy(src, rollback.join(src.file_name().unwrap()))?;
    std::fs::write(rollback.join("version"), format!("{version}\n"))?;
    Ok(())
}

fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    match std::fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir_all(dir)?;
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
        }
        Err(e) => Err(e),
    }
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
