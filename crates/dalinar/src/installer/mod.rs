//! Engine Installer: installs and uninstalls Engine Builds through the
//! Container Runtime adapter.
//!
//! Installing a Build pulls its pinned upstream image (ADR-0004), checks it
//! against the manifest's digest, and records the install under
//! `<data_dir>/installer/`. An install that fails at any step removes what it
//! pulled and leaves the Build exactly as it was, with the reason kept on the
//! Build until the next attempt. Uninstalling removes the image and reports
//! the space freed.
//!
//! Every change is pushed on the `engines` state topic, whose payload is the
//! same [`EngineList`] as `GET /api/engines`. An update installs the newly
//! pinned version and keeps the previous one on disk for one-click rollback
//! (ticket 15); running Instances keep their version until they restart.
//! Install-steps Builds come with the first Engine that needs them: an
//! Engine whose upstream publishes its own release archive instead of an
//! image (29). Dalinar downloads the pinned archive (resumable, with
//! progress), checks it against the manifest's sha256, unpacks it into
//! `<data_dir>/installer/archives/`, and runs it in the Build's declared
//! generic base image with the unpacked directory mounted read-only. ADR-0004
//! still holds: the archive is upstream's, unmodified, and Dalinar never
//! compiles, patches or ports anything.

pub mod records;
pub mod view;

use std::collections::BTreeMap;
use std::io;
use std::io::SeekFrom;
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures_util::StreamExt;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

use crate::access::keys::hex;
use crate::catalog::manifest::Build;
use crate::catalog::view::{BuildInstalls, EngineDetail, EngineList};
use crate::catalog::{Catalog, CatalogEntry};
use crate::containers::{ContainerRuntime, PullProgress, RuntimeError, RuntimeErrorKind};
use crate::events::EventBus;
use crate::model_source::{ModelSource, SourceError, SourceErrorKind};
use crate::upstream_check::UpstreamCheckView;
use records::{InstallRecord, RecordStore, archive_path};
use view::{BuildInstallView, InstallFailure, InstallProgressView, InstallState, InstallStep};

/// The manifest's install step, named apart from the installer's own
/// [`view::InstallStep`] progress steps.
type ManifestStep = crate::catalog::manifest::InstallStep;

/// Event-bus topic carrying the current [`EngineList`].
pub const ENGINES_TOPIC: &str = "engines";

/// Progress is pushed at most this often while bytes flow.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

/// Why an install or uninstall request was refused or failed.
#[derive(Debug)]
pub enum InstallerError {
    EngineNotFound,
    /// The Engine's manifest is invalid.
    EngineUnavailable,
    BuildNotFound,
    /// The Build installs through install steps, not supported yet.
    InstallStepsUnsupported,
    AlreadyInstalled,
    /// An install or uninstall of this Build is already running.
    Busy(InstallState),
    NotInstalled,
    /// The Build is already at the Catalog's pinned version (ticket 15).
    UpdateNotAvailable,
    /// No previous version is kept on disk to roll back to (ticket 15).
    RollbackNotAvailable,
    /// The container runtime failed (uninstall only; install failures are
    /// reported on the Build).
    Runtime(RuntimeError),
}

/// What an uninstall freed.
#[derive(Debug, Clone, Copy)]
pub struct Uninstalled {
    pub freed_bytes: u64,
}

/// What an installed Build launches from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledBuild {
    pub version: String,
    /// The image reference that was pulled and verified. For a tarball Build
    /// (29) this is the generic base image the Engine runs in.
    pub image: String,
    /// What the image itself declares it was built for (28), if the Build
    /// names a label for that and the image has it.
    pub gpu_architectures: Option<Vec<String>>,
    /// A tarball Build (29): the directory Dalinar unpacked the release
    /// archive into, and where the Engine Manifest says those files belong
    /// inside the container. Instances mount it read-only.
    pub archive_dir: Option<PathBuf>,
    pub archive_container_path: Option<String>,
}

/// An Engine Build, unique across the Catalog (engine id + Build id).
/// Ticket 58: replaces a bare `(String, String)` tuple carried through the
/// installer paths, so a mixed-up argument order is a compile error instead
/// of a silent swap.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct BuildKey {
    engine: String,
    build: String,
}

impl BuildKey {
    fn new(engine: &str, build: &str) -> Self {
        Self {
            engine: engine.to_owned(),
            build: build.to_owned(),
        }
    }
}

impl std::fmt::Display for BuildKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.engine, self.build)
    }
}

#[derive(Debug, Clone)]
enum Phase {
    Installing(InstallProgressView),
    Installed(InstallRecord),
    Uninstalling(InstallRecord),
}

#[derive(Debug, Default, Clone)]
struct Slot {
    phase: Option<Phase>,
    /// Versions installed earlier, newest first, kept on disk for one-click
    /// rollback (ticket 15).
    previous: Vec<InstallRecord>,
    last_error: Option<InstallFailure>,
}

impl Slot {
    /// Record the version an update just replaced, keeping the list newest
    /// first: `previous_version` and `rollback` both take `previous.first()`,
    /// and the version just replaced is the newest one kept. Appending would
    /// bury it behind an older kept version (two updates in one session).
    /// A version being reinstalled (rolled back and forward again) is not
    /// kept twice.
    fn keep_previous(&mut self, replaced: Option<InstallRecord>, new_version: &str) {
        if let Some(old) = replaced {
            self.previous.insert(0, old);
        }
        self.previous.retain(|p| p.version != new_version);
    }
}

#[derive(Clone)]
pub struct Installer {
    inner: Arc<Inner>,
}

struct Inner {
    catalog: Arc<Catalog>,
    runtime: Arc<dyn ContainerRuntime>,
    /// Where a tarball Build's release archive is downloaded from (29).
    source: Arc<dyn ModelSource>,
    /// Backoff between retries of an interrupted archive download, taken
    /// from the same setting the Model downloads use.
    retry_delays: Vec<Duration>,
    events: EventBus,
    store: RecordStore,
    slots: Mutex<BTreeMap<BuildKey, Slot>>,
    last_progress: Mutex<Option<Instant>>,
    /// The latest upstream-version check per Engine (engine-catalog-freshness
    /// 01). Empty until the checker runs (or the Engine declares no
    /// `[upstream_check]` block).
    upstream: Mutex<std::collections::HashMap<String, UpstreamCheckView>>,
}

/// The pinned image of a Build being installed.
struct Target {
    key: BuildKey,
    version: String,
    reference: String,
    digest: Option<String>,
    download_bytes: Option<u64>,
    /// The Build's `gpu_architectures_label` (28).
    architectures_label: Option<String>,
    /// A tarball Build (29): upstream's release archive to download and
    /// verify against the manifest's sha256, and where its files belong
    /// inside the container. `reference` is then the Build's declared generic
    /// base image rather than an Engine image.
    archive: Option<ArchivePin>,
    /// Set when updating (ticket 15): the version being replaced. Restored
    /// as active if the update fails, kept for rollback when it succeeds.
    old: Option<InstallRecord>,
}

impl Installer {
    /// Load the install records and publish the initial `engines` state.
    pub fn new(
        data_dir: &std::path::Path,
        catalog: Arc<Catalog>,
        runtime: Arc<dyn ContainerRuntime>,
        source: Arc<dyn ModelSource>,
        retry_delays: Vec<Duration>,
        events: EventBus,
    ) -> Self {
        let store = RecordStore::new(&data_dir.join("installer"));
        let mut slots: BTreeMap<BuildKey, Slot> = BTreeMap::new();
        for r in store.load() {
            let key = BuildKey::new(&r.engine_id, &r.build_id);
            let slot = slots.entry(key).or_default();
            if r.active && slot.phase.is_none() {
                slot.phase = Some(Phase::Installed(r));
            } else {
                slot.previous.push(r);
            }
        }
        for slot in slots.values_mut() {
            slot.previous
                .sort_by_key(|r| std::cmp::Reverse(r.installed_at));
            if slot.phase.is_none() && !slot.previous.is_empty() {
                // An installs.json from before updates: the newest version
                // is the one Instances launch from.
                slot.phase = Some(Phase::Installed(slot.previous.remove(0)));
            }
        }
        let installer = Self {
            inner: Arc::new(Inner {
                catalog,
                runtime,
                source,
                retry_delays,
                events,
                store,
                slots: Mutex::new(slots),
                last_progress: Mutex::new(None),
                upstream: Mutex::new(std::collections::HashMap::new()),
            }),
        };
        installer.publish();
        installer
    }

    /// `GET /api/engines` and the `engines` topic.
    pub fn engine_list(&self) -> EngineList {
        EngineList::new(&self.inner.catalog, self)
    }

    /// `GET /api/engines/{id}`.
    pub fn engine_detail(&self, entry: &CatalogEntry) -> EngineDetail {
        EngineDetail::new(entry, self)
    }

    /// The installed image of a Build, if it is installed (and not being
    /// uninstalled). Instances launch from this exact image, so an update
    /// never changes a running Instance (ticket 15).
    pub fn installed(&self, engine: &str, build: &str) -> Option<InstalledBuild> {
        let slots = self.inner.slots.lock().unwrap();
        match slots.get(&BuildKey::new(engine, build))?.phase.as_ref()? {
            Phase::Installed(r) => Some(InstalledBuild {
                version: r.version.clone(),
                image: r.image.clone(),
                gpu_architectures: r.gpu_architectures.clone(),
                archive_dir: archive_path(r, &self.inner.store.dir()),
                archive_container_path: r.archive_container_path.clone(),
            }),
            _ => None,
        }
    }

    /// `build` as it stands on this Host: once installed, with the GPU
    /// architectures its installed image declares (the Build's
    /// `gpu_architectures_label`) instead of the manifest's mirror of them,
    /// so an upstream image built for more GPUs is Compatible with them
    /// with no Dalinar change (28).
    pub fn effective_build(&self, engine: &str, build: &Build) -> Build {
        let mut b = build.clone();
        if let Some(archs) = self
            .installed(engine, &build.id)
            .and_then(|i| i.gpu_architectures)
        {
            b.gpu_architectures = archs;
        }
        b
    }

    /// Start installing a Build. Returns at once with the Build `installing`;
    /// progress and the outcome arrive on the `engines` topic.
    pub fn install(&self, engine: &str, build: &str) -> Result<BuildInstallView, InstallerError> {
        let target = self.target(engine, build)?;
        {
            let mut slots = self.inner.slots.lock().unwrap();
            let slot = slots.entry(target.key.clone()).or_default();
            match &slot.phase {
                Some(Phase::Installed(_)) => return Err(InstallerError::AlreadyInstalled),
                Some(Phase::Installing(_)) => {
                    return Err(InstallerError::Busy(InstallState::Installing));
                }
                Some(Phase::Uninstalling(_)) => {
                    return Err(InstallerError::Busy(InstallState::Uninstalling));
                }
                None => {}
            }
            slot.last_error = None;
            slot.phase = Some(Phase::Installing(InstallProgressView {
                step: InstallStep::Pulling,
                message: None,
                downloaded_bytes: 0,
                total_bytes: target.download_bytes.unwrap_or(0),
            }));
        }
        *self.inner.last_progress.lock().unwrap() = None;
        self.publish();
        let view = self.build_install(engine, build);
        let this = self.clone();
        tokio::spawn(async move { this.run_install(target).await });
        Ok(view)
    }

    /// Start installing the Build's newly pinned version (ticket 15). The
    /// previous version stays on disk for rollback, and running Instances
    /// keep their version until they restart. Returns at once with the
    /// Build `installing`; progress and the outcome arrive on the `engines`
    /// topic.
    pub fn update(&self, engine: &str, build: &str) -> Result<BuildInstallView, InstallerError> {
        let mut target = self.target(engine, build)?;
        {
            let mut slots = self.inner.slots.lock().unwrap();
            let slot = slots.entry(target.key.clone()).or_default();
            match slot.phase.take() {
                Some(Phase::Installed(r)) => {
                    if r.version == target.version {
                        slot.phase = Some(Phase::Installed(r));
                        return Err(InstallerError::UpdateNotAvailable);
                    }
                    target.old = Some(r);
                }
                Some(Phase::Installing(v)) => {
                    slot.phase = Some(Phase::Installing(v));
                    return Err(InstallerError::Busy(InstallState::Installing));
                }
                Some(Phase::Uninstalling(r)) => {
                    slot.phase = Some(Phase::Uninstalling(r));
                    return Err(InstallerError::Busy(InstallState::Uninstalling));
                }
                None => return Err(InstallerError::NotInstalled),
            }
            slot.last_error = None;
            slot.phase = Some(Phase::Installing(InstallProgressView {
                step: InstallStep::Pulling,
                message: None,
                downloaded_bytes: 0,
                total_bytes: target.download_bytes.unwrap_or(0),
            }));
        }
        *self.inner.last_progress.lock().unwrap() = None;
        self.publish();
        let view = self.build_install(engine, build);
        let this = self.clone();
        tokio::spawn(async move { this.run_install(target).await });
        Ok(view)
    }

    /// Switch back to the newest kept version (ticket 15). Its image is
    /// already local, so this is immediate; running Instances keep their
    /// version until they restart.
    pub fn rollback(&self, engine: &str, build: &str) -> Result<BuildInstallView, InstallerError> {
        let key: BuildKey = BuildKey::new(engine, build);
        {
            let mut slots = self.inner.slots.lock().unwrap();
            let slot = slots.entry(key.clone()).or_default();
            let active = match slot.phase.take() {
                Some(Phase::Installed(r)) => r,
                Some(Phase::Installing(v)) => {
                    slot.phase = Some(Phase::Installing(v));
                    return Err(InstallerError::Busy(InstallState::Installing));
                }
                Some(Phase::Uninstalling(r)) => {
                    slot.phase = Some(Phase::Uninstalling(r));
                    return Err(InstallerError::Busy(InstallState::Uninstalling));
                }
                None => return Err(InstallerError::NotInstalled),
            };
            if slot.previous.is_empty() {
                slot.phase = Some(Phase::Installed(active));
                return Err(InstallerError::RollbackNotAvailable);
            }
            let kept = slot.previous.remove(0);
            slot.previous.insert(0, active);
            slot.phase = Some(Phase::Installed(kept));
        }
        if let Err(e) = self.save() {
            tracing::warn!(
                "{engine}/{build} rolled back but the install records couldn't be saved: {e}"
            );
        }
        self.publish();
        tracing::info!("rolled {engine}/{build} back to the kept version");
        Ok(self.build_install(engine, build))
    }

    /// Remove an installed Build's image. Waits for the removal.
    pub async fn uninstall(
        &self,
        engine: &str,
        build: &str,
    ) -> Result<Uninstalled, InstallerError> {
        let key: BuildKey = BuildKey::new(engine, build);
        let (record, previous) = {
            let mut slots = self.inner.slots.lock().unwrap();
            let phase = slots.get(&key).and_then(|s| s.phase.clone());
            match phase {
                Some(Phase::Installed(r)) => {
                    let slot = slots.get_mut(&key).expect("slot exists");
                    slot.phase = Some(Phase::Uninstalling(r.clone()));
                    (r, slot.previous.clone())
                }
                Some(Phase::Installing(_)) => {
                    return Err(InstallerError::Busy(InstallState::Installing));
                }
                Some(Phase::Uninstalling(_)) => {
                    return Err(InstallerError::Busy(InstallState::Uninstalling));
                }
                None => {
                    drop(slots);
                    // Name the most specific problem.
                    self.target(engine, build)
                        .map(|_| ())
                        .or_else(|e| match e {
                            InstallerError::InstallStepsUnsupported => Ok(()),
                            e => Err(e),
                        })?;
                    return Err(InstallerError::NotInstalled);
                }
            }
        };
        self.publish();

        let mut freed_bytes = match self.inner.runtime.remove_image(&record.image).await {
            Ok(r) => r.freed_bytes,
            // Already gone (removed outside Dalinar): nothing left to free.
            Err(e) if e.kind == RuntimeErrorKind::NotFound => 0,
            Err(e) => {
                self.set_phase(&key, Some(Phase::Installed(record)));
                self.publish();
                return Err(InstallerError::Runtime(e));
            }
        };
        // Uninstalling removes every version on disk, kept ones too (ticket 15).
        for prev in &previous {
            match self.inner.runtime.remove_image(&prev.image).await {
                Ok(r) => freed_bytes += r.freed_bytes,
                Err(e) if e.kind == RuntimeErrorKind::NotFound => {}
                Err(e) => {
                    tracing::warn!("cannot remove {} during uninstall: {}", prev.image, e);
                }
            }
        }
        // A tarball Build's unpacked files (29) are Dalinar's own: removing
        // the install removes them too, and they count as freed space. A
        // staged archive from an interrupted install goes with them.
        let archives_root = self.archive_root();
        for r in std::iter::chain(std::iter::once(record.clone()), previous.iter().cloned()) {
            match archive_path(&r, &self.inner.store.dir()) {
                None => {}
                Some(dir) => {
                    freed_bytes += extracted_bytes(dir.clone());
                    match std::fs::remove_dir_all(&dir) {
                        Ok(()) => {}
                        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                        Err(e) => {
                            tracing::warn!("cannot remove {} during uninstall: {e}", dir.display())
                        }
                    }
                    let staged = dir
                        .parent()
                        .expect("archive dir has a parent")
                        .join(format!("{}.tar.gz.part", r.version));
                    match std::fs::remove_file(&staged) {
                        Ok(()) => {}
                        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                        Err(e) => tracing::warn!(
                            "cannot remove {} during uninstall: {e}",
                            staged.display()
                        ),
                    }
                    // The empty directories the version lived in go with it,
                    // so an uninstalled Build leaves no trace under installer/.
                    // Each removal only succeeds on an empty directory, so
                    // another Build's files keep their home.
                    let _ = std::fs::remove_dir(dir.parent().expect("archive dir has a parent"));
                    let _ = std::fs::remove_dir(archives_root.join(r.engine_id.clone()));
                    let _ = std::fs::remove_dir(&archives_root);
                }
            }
        }
        {
            let mut slots = self.inner.slots.lock().unwrap();
            slots.entry(key.clone()).or_default().previous.clear();
        }
        self.set_phase(&key, None);
        if let Err(e) = self.save() {
            tracing::warn!(
                "{engine}/{build} was uninstalled but the install records couldn't be saved: {e}"
            );
        }
        self.publish();
        tracing::info!("uninstalled {engine}/{build}, freed {freed_bytes} bytes");
        Ok(Uninstalled { freed_bytes })
    }

    /// Drop records whose image was removed outside Dalinar, and refresh
    /// disk sizes. Run once at startup.
    pub async fn reconcile(&self) {
        let installed: Vec<(BuildKey, InstallRecord)> = {
            let slots = self.inner.slots.lock().unwrap();
            slots
                .iter()
                .flat_map(|(k, s)| {
                    let active = match &s.phase {
                        Some(Phase::Installed(r)) => Some(r.clone()),
                        _ => None,
                    };
                    active
                        .into_iter()
                        .chain(s.previous.iter().cloned())
                        .map(|r| (k.clone(), r))
                })
                .collect()
        };
        let mut changed = false;
        for (key, record) in installed {
            let image = match self.inner.runtime.image(&record.image).await {
                Ok(found) => found,
                Err(e) => {
                    tracing::warn!("can't check installed Engine images: {e}");
                    return;
                }
            };
            // A tarball Build whose unpacked directory was removed outside
            // Dalinar (29) is not installed either.
            let archive_gone = match archive_path(&record, &self.inner.store.dir()) {
                None => false,
                Some(dir) => match std::fs::metadata(&dir) {
                    Ok(m) => !m.is_dir(),
                    Err(_) => true,
                },
            };
            let found = if archive_gone { None } else { image };
            let mut slots = self.inner.slots.lock().unwrap();
            let Some(slot) = slots.get_mut(&key) else {
                continue;
            };
            if let Some(Phase::Installed(r)) = &mut slot.phase
                && *r == record
            {
                match found {
                    None => {
                        tracing::info!(
                            "{}: image {} was removed outside Dalinar; marking it not installed",
                            key,
                            record.image
                        );
                        slot.phase = None;
                        changed = true;
                    }
                    Some(info) if info.size_bytes != r.disk_bytes || info.id != r.image_id => {
                        *r = InstallRecord {
                            disk_bytes: info.size_bytes,
                            image_id: info.id,
                            ..r.clone()
                        };
                        changed = true;
                    }
                    Some(_) => {}
                }
            } else if slot.previous.contains(&record) {
                match found {
                    None => {
                        tracing::info!(
                            "{}: kept image {} was removed outside Dalinar; dropping it",
                            key,
                            record.image
                        );
                        slot.previous.retain(|p| *p != record);
                        changed = true;
                    }
                    Some(info) => {
                        if let Some(p) = slot.previous.iter_mut().find(|p| **p == record)
                            && (info.size_bytes != p.disk_bytes || info.id != p.image_id)
                        {
                            *p = InstallRecord {
                                disk_bytes: info.size_bytes,
                                image_id: info.id,
                                ..p.clone()
                            };
                            changed = true;
                        }
                    }
                }
            }
        }
        // The active image is gone: the newest kept version becomes active,
        // so Instances keep launching from a version that is on disk.
        {
            let mut slots = self.inner.slots.lock().unwrap();
            for slot in slots.values_mut() {
                if slot.phase.is_none() && !slot.previous.is_empty() {
                    slot.phase = Some(Phase::Installed(slot.previous.remove(0)));
                    changed = true;
                }
            }
        }
        if changed {
            if let Err(e) = self.save() {
                tracing::warn!("cannot save install records: {e}");
            }
            self.publish();
        }
    }

    async fn run_install(self, t: Target) {
        let runtime = &self.inner.runtime;
        let reference = t.reference.as_str();
        // An image that was already there (pulled by hand, say) is never
        // removed by a failed install.
        let pre_existing = matches!(runtime.image(reference).await, Ok(Some(_)));
        let on_progress = |p: PullProgress| self.on_progress(&t, p);
        let pulled = runtime.pull_image(reference, &on_progress).await;
        let info = match pulled {
            Ok(info) => info,
            Err(e) => {
                let code = match e.kind {
                    RuntimeErrorKind::Unavailable => "container_runtime_unavailable",
                    RuntimeErrorKind::NotFound => "image_not_found",
                    RuntimeErrorKind::Failed => "image_pull_failed",
                };
                let message = format!("Pulling {reference} failed: {}", e.message);
                return self.fail(&t, pre_existing, code, message).await;
            }
        };

        self.set_step(&t, InstallStep::Verifying);
        // The registry digests (RepoDigests) the pulled image is known by;
        // a multi-arch pin is the index digest among them.
        if let Some(digest) = &t.digest
            && !info.digests.contains(digest)
        {
            let got = if info.digests.is_empty() {
                "no registry digest".to_owned()
            } else {
                format!("digest {}", info.digests.join(", "))
            };
            let message = format!(
                "{reference} has {got}, but its Engine Manifest pins {digest}. \
                 The registry served other content; nothing was installed."
            );
            return self
                .fail(&t, pre_existing, "digest_mismatch", message)
                .await;
        }

        // A tarball Build (29): the base image is only the runtime the Engine
        // runs in. The Engine itself is upstream's release archive, which
        // Dalinar downloads (resuming an interrupted transfer), checks
        // against the manifest's sha256 and unpacks into its own directory.
        // A checksum that doesn't match leaves nothing behind.
        let files = match &t.archive {
            None => None,
            Some(pin) => match self.fetch_archive(&t, pin).await {
                Ok(files) => Some(files),
                Err((code, message)) => {
                    return self.fail(&t, pre_existing, &code, message).await;
                }
            },
        };
        let archive_bytes = files.as_ref().map(|f| f.bytes).unwrap_or(0);
        self.set_step(&t, InstallStep::Finishing);
        let record = InstallRecord {
            engine_id: t.key.engine.clone(),
            build_id: t.key.build.clone(),
            version: t.version.clone(),
            image: t.reference.clone(),
            digest: t.digest.clone(),
            image_id: info.id,
            disk_bytes: info.size_bytes + archive_bytes,
            installed_at: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_secs()),
            active: true,
            gpu_architectures: t
                .architectures_label
                .as_ref()
                .and_then(|l| info.labels.get(l))
                .map(|v| parse_architectures(v))
                .filter(|a| !a.is_empty()),
            archive_dir: files.map(|f| f.dir),
            archive_container_path: t.archive.as_ref().map(|a| a.extract_to.clone()),
        };
        {
            let mut slots = self.inner.slots.lock().unwrap();
            let slot = slots.entry(t.key.clone()).or_default();
            slot.keep_previous(
                t.old.as_ref().map(|o| InstallRecord {
                    active: false,
                    ..o.clone()
                }),
                &record.version,
            );
            slot.phase = Some(Phase::Installed(record));
        }
        if let Err(e) = self.save() {
            self.set_phase(&t.key, Some(Phase::Installing(self.progress_of(&t))));
            let message = format!("Couldn't record the install: {e}");
            return self
                .fail(&t, pre_existing, "install_record_failed", message)
                .await;
        }
        self.publish();
        tracing::info!("installed {} ({reference})", t.key);
    }

    /// Undo a failed install and keep the reason on the Build.
    async fn fail(&self, t: &Target, pre_existing: bool, code: &str, message: String) {
        tracing::warn!("installing {} failed: {message}", t.key);
        if !pre_existing
            && let Ok(Some(_)) = self.inner.runtime.image(&t.reference).await
            && let Err(e) = self.inner.runtime.remove_image(&t.reference).await
        {
            tracing::warn!("cannot remove {} after a failed install: {e}", t.reference);
        }
        {
            let mut slots = self.inner.slots.lock().unwrap();
            let slot = slots.entry(t.key.clone()).or_default();
            // An update restores the version it replaced; a plain install
            // leaves the Build not installed.
            slot.phase = t.old.clone().map(Phase::Installed);
            slot.last_error = Some(InstallFailure {
                code: code.to_owned(),
                message,
            });
        }
        self.publish();
    }

    fn on_progress(&self, t: &Target, p: PullProgress) {
        {
            let mut slots = self.inner.slots.lock().unwrap();
            let Some(Some(Phase::Installing(view))) = slots.get_mut(&t.key).map(|s| &mut s.phase)
            else {
                return;
            };
            view.downloaded_bytes = p.downloaded_bytes;
            view.total_bytes = p.total_bytes.max(t.download_bytes.unwrap_or(0));
            if p.message.is_some() {
                view.message = p.message;
            }
        }
        let due = {
            let mut last = self.inner.last_progress.lock().unwrap();
            let due = last.is_none_or(|at| at.elapsed() >= PROGRESS_INTERVAL);
            if due {
                *last = Some(Instant::now());
            }
            due
        };
        if due {
            self.publish();
        }
    }

    /// Download a tarball Build's release archive (29) into Dalinar's own
    /// archive directory, resuming an interrupted transfer and retrying a
    /// transient one, then unpack it into the version's own directory.
    /// Returns the unpacked directory (relative to the record store's
    /// directory) and the bytes it takes on disk. Anything that goes wrong
    /// — a missing asset, a broken transfer, a checksum that doesn't match
    /// the manifest's — leaves nothing behind.
    async fn fetch_archive(
        &self,
        t: &Target,
        pin: &ArchivePin,
    ) -> Result<ArchiveFiles, (String, String)> {
        let dir = self
            .archive_root()
            .join(t.key.engine.clone())
            .join(t.key.build.clone());
        let version_dir = dir.join(&t.version);
        let staged = dir.join(format!("{}.tar.gz.part", t.version));
        let abandoned = |code: &str, message: String| {
            let _ = std::fs::remove_file(&staged);
            let _ = std::fs::remove_dir_all(&version_dir);
            // A failed attempt leaves no directory behind either, so the
            // Build's archive directory exists only when something is
            // installed. Each removal only succeeds on an empty directory,
            // so another Build's files keep their home.
            let root = self.archive_root();
            let _ = std::fs::remove_dir(&dir);
            let _ = std::fs::remove_dir(root.join(t.key.engine.clone()));
            let _ = std::fs::remove_dir(&root);
            Err((code.to_owned(), message))
        };
        // The base image is already pulled and verified; the Engine itself
        // now comes down as upstream's archive.
        // Dalinar's own archive directory for this Build, created on demand:
        // the staged download is written into it, so it must exist first.
        match tokio::fs::create_dir_all(&dir).await {
            Ok(()) => {}
            Err(e) => {
                return abandoned(
                    "archive_write_failed",
                    format!("Could not create {}: {e}", dir.display()),
                );
            }
        };
        self.set_step(t, InstallStep::Pulling);
        let size = match self.inner.source.url_file(&pin.url).await {
            Ok(f) => f.size_bytes,
            Err(e) => {
                let code = match e.kind {
                    SourceErrorKind::NotFound => "archive_not_found",
                    _ => "archive_unavailable",
                };
                return abandoned(
                    code,
                    format!("Looking up {} failed: {}", pin.url, e.message),
                );
            }
        };
        let out = match tokio::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&staged)
            .await
        {
            Ok(out) => out,
            Err(e) => {
                return abandoned(
                    "archive_write_failed",
                    format!("Could not stage {}: {e}", pin.url),
                );
            }
        };
        let mut out = out;
        let mut have = match out.metadata().await {
            Ok(m) => m.len(),
            Err(e) => {
                return abandoned(
                    "archive_write_failed",
                    format!("Could not stage {}: {e}", pin.url),
                );
            }
        };
        if have > size {
            // A shorter archive than the one an earlier attempt left on disk:
            // start over rather than trust the leftover bytes.
            match out.set_len(0).await {
                Ok(()) => {}
                Err(e) => {
                    return abandoned(
                        "archive_write_failed",
                        format!("Could not stage {}: {e}", pin.url),
                    );
                }
            }
            have = 0;
        }
        let mut hasher = Sha256::new();
        if have > 0 {
            // Re-hash what an earlier attempt left, so the check covers every
            // byte of the file, not just the bytes fetched now.
            match hash_prefix(&mut out, have, &mut hasher).await {
                Ok(()) => {}
                Err(e) => {
                    return abandoned(
                        "archive_write_failed",
                        format!("Could not re-read {}: {e}", staged.display()),
                    );
                }
            }
        }
        match out.seek(SeekFrom::Start(have)).await {
            Ok(_) => {}
            Err(e) => {
                return abandoned(
                    "archive_write_failed",
                    format!("Could not stage {}: {e}", staged.display()),
                );
            }
        }
        self.archive_progress(t, have, size, Some(format!("Downloading {}", pin.url)));

        let mut attempt = 0usize;
        while have < size {
            let opened = self.inner.source.download_url(&pin.url, have).await;
            let mut progressed = false;
            let error = match opened {
                Err(e) => e,
                Ok(stream) => {
                    if stream.offset != have {
                        if stream.offset != 0 {
                            return abandoned(
                                "archive_unavailable",
                                format!(
                                    "{} resumed at byte {} instead of {have}; nothing was installed",
                                    pin.url, stream.offset
                                ),
                            );
                        }
                        // The source can only send the whole file: start over.
                        match out.set_len(0).await {
                            Ok(()) => {}
                            Err(e) => {
                                return abandoned(
                                    "archive_write_failed",
                                    format!("Could not stage {}: {e}", pin.url),
                                );
                            }
                        }
                        match out.seek(SeekFrom::Start(0)).await {
                            Ok(_) => {}
                            Err(e) => {
                                return abandoned(
                                    "archive_write_failed",
                                    format!("Could not stage {}: {e}", pin.url),
                                );
                            }
                        }
                        hasher = Sha256::new();
                        have = 0;
                    }
                    let mut bytes = stream.bytes;
                    let mut last_push: Option<Instant> = None;
                    let ended = loop {
                        let next = bytes.next().await;
                        match next {
                            None if have < size => {
                                break Err(SourceError::unavailable(format!(
                                    "the transfer of {} ended after {have} of {size} bytes",
                                    pin.url
                                )));
                            }
                            None => break Ok(()),
                            Some(Err(e)) => break Err(e),
                            Some(Ok(chunk)) => {
                                if have + chunk.len() as u64 > size {
                                    return abandoned(
                                        "archive_too_large",
                                        format!(
                                            "{} sent more than the published {size} bytes",
                                            pin.url
                                        ),
                                    );
                                }
                                hasher.update(&chunk);
                                match out.write_all(&chunk).await {
                                    Ok(()) => {}
                                    Err(e) => {
                                        break Err(SourceError::unavailable(format!(
                                            "writing {} failed: {e}",
                                            staged.display()
                                        )));
                                    }
                                }
                                have += chunk.len() as u64;
                                progressed = true;
                                if last_push.is_none_or(|at| at.elapsed() >= PROGRESS_INTERVAL) {
                                    // On disk before it's reported, so a
                                    // restart resumes from at least here.
                                    match out.flush().await {
                                        Ok(()) => {}
                                        Err(e) => {
                                            break Err(SourceError::unavailable(format!(
                                                "writing {} failed: {e}",
                                                staged.display()
                                            )));
                                        }
                                    }
                                    last_push = Some(Instant::now());
                                    self.archive_progress(t, have, size, None);
                                }
                            }
                        }
                    };
                    match ended {
                        Ok(()) => break,
                        Err(e) => e,
                    }
                }
            };
            if !error.is_transient() {
                let code = match error.kind {
                    SourceErrorKind::NotFound => "archive_not_found",
                    _ => "archive_unavailable",
                };
                return abandoned(
                    code,
                    format!("Downloading {} failed: {}", pin.url, error.message),
                );
            }
            match out.flush().await {
                Ok(()) => {}
                Err(e) => {
                    return abandoned(
                        "archive_write_failed",
                        format!("Could not stage {}: {e}", staged.display()),
                    );
                }
            }
            self.archive_progress(t, have, size, None);
            if progressed {
                attempt = 0;
            }
            let Some(&delay) = self.inner.retry_delays.get(attempt) else {
                return abandoned(
                    "archive_interrupted",
                    format!(
                        "Downloading {} broke after {have} of {size} bytes; Dalinar retried {} times. {}",
                        pin.url,
                        self.inner.retry_delays.len(),
                        error.message
                    ),
                );
            };
            attempt += 1;
            tracing::info!(
                "downloading {} of {}: {error}; retrying in {delay:?} from byte {have}",
                pin.url,
                size
            );
            tokio::time::sleep(delay).await;
        }

        self.set_step(t, InstallStep::Verifying);
        let got = hex(&hasher.finalize());
        if got != pin.sha256 {
            return abandoned(
                "checksum_mismatch",
                format!(
                    "{} is sha256 {}, but its Engine Manifest pins {}. The archive may have been \
                     replaced upstream; nothing was installed.",
                    pin.url, got, pin.sha256
                ),
            );
        }

        // Unpack into the version's own directory. The archive is then
        // redundant and removed.
        let staged_copy = staged.clone();
        let version_copy = version_dir.clone();
        let unpacked =
            tokio::task::spawn_blocking(move || unpack_archive(staged_copy, version_copy));
        match unpacked.await {
            Ok(Ok(())) => {}
            Err(e) => {
                return abandoned(
                    "archive_unpack_failed",
                    format!("Unpacking {} failed: {}", staged.display(), e),
                );
            }
            Ok(Err(e)) => {
                return abandoned(
                    "archive_unpack_failed",
                    format!("Unpacking {} failed: {}", staged.display(), e),
                );
            }
        }
        match std::fs::remove_file(&staged) {
            Ok(()) => {}
            Err(e) => tracing::warn!("cannot remove the staged archive {}: {e}", staged.display()),
        }
        Ok(ArchiveFiles {
            dir: format!("archives/{}/{}/{}", t.key.engine, t.key.build, t.version),
            bytes: extracted_bytes(version_dir.clone()),
        })
    }

    /// Report archive download progress on the `engines` topic (29). The
    /// counter restarts at the archive's own size: the base image and the
    /// release archive are two separate transfers.
    fn archive_progress(&self, t: &Target, have: u64, total: u64, message: Option<String>) {
        {
            let mut slots = self.inner.slots.lock().unwrap();
            let Some(Some(Phase::Installing(view))) = slots.get_mut(&t.key).map(|s| &mut s.phase)
            else {
                return;
            };
            view.downloaded_bytes = have;
            view.total_bytes = total;
            if message.is_some() {
                view.message = message;
            }
        }
        let due = {
            let mut last = self.inner.last_progress.lock().unwrap();
            let due = last.is_none_or(|at| at.elapsed() >= PROGRESS_INTERVAL);
            if due {
                *last = Some(Instant::now());
            }
            due
        };
        if due {
            self.publish();
        }
    }

    /// Where a tarball Build's unpacked files live: Dalinar's own directory,
    /// under the install records'.
    fn archive_root(&self) -> PathBuf {
        self.inner.store.dir().join("archives")
    }

    fn progress_of(&self, t: &Target) -> InstallProgressView {
        let slots = self.inner.slots.lock().unwrap();
        match slots.get(&t.key).and_then(|s| s.phase.clone()) {
            Some(Phase::Installing(v)) => v,
            _ => InstallProgressView {
                step: InstallStep::Finishing,
                message: None,
                downloaded_bytes: 0,
                total_bytes: 0,
            },
        }
    }

    fn set_step(&self, t: &Target, step: InstallStep) {
        {
            let mut slots = self.inner.slots.lock().unwrap();
            if let Some(Some(Phase::Installing(view))) = slots.get_mut(&t.key).map(|s| &mut s.phase)
            {
                view.step = step;
                view.message = None;
                view.downloaded_bytes = view.downloaded_bytes.max(view.total_bytes);
                view.total_bytes = view.total_bytes.max(view.downloaded_bytes);
            }
        }
        self.publish();
    }

    fn set_phase(&self, key: &BuildKey, phase: Option<Phase>) {
        let mut slots = self.inner.slots.lock().unwrap();
        slots.entry(key.clone()).or_default().phase = phase;
    }

    /// Persist every version on disk: the active one and the kept ones.
    fn save(&self) -> std::io::Result<()> {
        let records: Vec<InstallRecord> = {
            let slots = self.inner.slots.lock().unwrap();
            slots
                .values()
                .flat_map(|s| {
                    let active = match &s.phase {
                        Some(Phase::Installed(r)) | Some(Phase::Uninstalling(r)) => {
                            Some(InstallRecord {
                                active: true,
                                ..r.clone()
                            })
                        }
                        _ => None,
                    };
                    active
                        .into_iter()
                        .chain(s.previous.iter().map(|r| InstallRecord {
                            active: false,
                            ..r.clone()
                        }))
                })
                .collect()
        };
        self.inner.store.save(records)
    }

    fn publish(&self) {
        self.inner
            .events
            .set_state(ENGINES_TOPIC, &self.engine_list());
    }

    /// Record (and publish) one Engine's upstream-version check.
    pub fn apply_upstream_check(&self, engine: &str, view: UpstreamCheckView) {
        self.inner
            .upstream
            .lock()
            .unwrap()
            .insert(engine.to_owned(), view);
        self.publish();
    }

    /// The pinned image of an installable Build, plus the release archive of
    /// a tarball Build (29).
    fn target(&self, engine: &str, build: &str) -> Result<Target, InstallerError> {
        let catalog = &self.inner.catalog;
        if catalog.engine(engine).is_none() {
            return Err(InstallerError::EngineNotFound);
        }
        let manifest = catalog
            .manifest(engine)
            .ok_or(InstallerError::EngineUnavailable)?;
        let b = manifest
            .builds
            .iter()
            .find(|b| b.id == build)
            .ok_or(InstallerError::BuildNotFound)?;
        // An image Build installs the image itself; a tarball Build installs
        // upstream's release archive on top of the generic base image its
        // manifest declares (ADR-0004: the base is generic, the archive is
        // upstream's, unmodified).
        let image = b
            .image
            .as_ref()
            .or_else(|| b.install.as_ref().map(|steps| &steps.base_image))
            .ok_or(InstallerError::InstallStepsUnsupported)?;
        // Dalinar runs the download step: fetch the asset, check it, unpack
        // it. A step that runs a command inside the base image would mean
        // executing code in a container, which Dalinar never does.
        let archive = match &b.install.as_ref() {
            None => None,
            Some(steps) => match &steps.steps[..] {
                [
                    ManifestStep::Download {
                        url,
                        sha256,
                        extract_to,
                    },
                ] => Some(ArchivePin {
                    url: url.clone(),
                    sha256: sha256.clone(),
                    extract_to: extract_to.clone(),
                }),
                _ => return Err(InstallerError::InstallStepsUnsupported),
            },
        };
        Ok(Target {
            key: BuildKey::new(engine, build),
            version: b.version.clone(),
            reference: pinned_reference(&image.reference, image.digest.as_deref()),
            digest: image.digest.clone(),
            download_bytes: image.download_bytes,
            architectures_label: b.gpu_architectures_label.clone(),
            archive,
            old: None,
        })
    }
}

/// What to pull for a Build's image: with a pinned digest, `name:tag@digest`,
/// so the registry serves exactly the pinned content (the tag is only a
/// label then) even after upstream moved the tag, and a multi-arch pin
/// (an index digest) resolves to this Host's platform. Podman stores and
/// finds the image under that reference; Instances launch from it.
fn pinned_reference(reference: &str, digest: Option<&str>) -> String {
    match digest {
        Some(d) if !reference.contains('@') => format!("{reference}@{d}"),
        _ => reference.to_owned(),
    }
}

/// The release archive a tarball Build installs (29), as its Engine Manifest
/// pins it.
struct ArchivePin {
    url: String,
    /// Hex SHA-256 the downloaded bytes are checked against.
    sha256: String,
    /// Absolute path inside the container the files are unpacked into; the
    /// same path the manifest's entrypoint and args use.
    extract_to: String,
}

/// What unpacking a release archive produced (29).
struct ArchiveFiles {
    /// The directory the files were unpacked into, relative to the record
    /// store's directory.
    dir: String,
    /// Bytes the unpacked files take on disk, counted into the install's
    /// `disk_bytes` and freed again by an uninstall.
    bytes: u64,
}

/// Unpack the staged archive into `dir`, keeping every entry inside it:
/// `unpack_in` refuses paths that escape `dir`, so an archive full of `..`
/// or absolute paths can't write outside Dalinar's own tree.
fn unpack_archive(staged: PathBuf, dir: PathBuf) -> Result<(), String> {
    match std::fs::create_dir_all(&dir) {
        Ok(()) => {}
        Err(e) => return Err(e.to_string()),
    }
    let file = match std::fs::File::open(&staged) {
        Ok(file) => file,
        Err(e) => return Err(e.to_string()),
    };
    let plain = match libflate::gzip::Decoder::new(file) {
        Ok(plain) => plain,
        Err(e) => return Err(e.to_string()),
    };
    let mut archive = tar::Archive::new(plain);
    archive.set_overwrite(true);
    archive.set_preserve_permissions(true);
    let entries = match archive.entries() {
        Ok(entries) => entries,
        Err(e) => return Err(e.to_string()),
    };
    for entry in entries {
        let mut entry = match entry {
            Ok(entry) => entry,
            Err(e) => return Err(e.to_string()),
        };
        match entry.unpack_in(&dir) {
            Ok(true) => {}
            // A symlink, device or other special file: upstream release
            // archives are plain directories of binaries and libraries.
            Ok(false) => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(())
}

/// Bytes the unpacked files take on disk, counted recursively.
fn extracted_bytes(dir: PathBuf) -> u64 {
    let mut total = 0;
    let mut stack: Vec<PathBuf> = vec![dir.clone()];
    while let Some(cur) = stack.pop() {
        for entry in std::fs::read_dir(&cur).into_iter().flatten().flatten() {
            let child = entry.path();
            match entry.metadata().ok() {
                None => {}
                Some(m) if m.is_dir() => stack.push(child.clone()),
                Some(m) => total += m.size(),
            }
        }
    }
    total
}

/// SHA-256 of the first `len` bytes of a staged archive, so a resumed
/// transfer's check still covers every byte on disk.
async fn hash_prefix(file: &mut tokio::fs::File, len: u64, hasher: &mut Sha256) -> io::Result<()> {
    file.seek(SeekFrom::Start(0)).await?;
    let mut left = len;
    let mut buf = vec![0u8; 1 << 20];
    while left > 0 {
        let want = buf.len().min(left as usize);
        let n = file.read(&mut buf[..want]).await?;
        if n == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        hasher.update(&buf[..n]);
        left -= n as u64;
    }
    Ok(())
}

/// `gfx1201;gfx11-generic;gfx1151` (or comma separated) → the list.
fn parse_architectures(label: &str) -> Vec<String> {
    label
        .split([';', ',', ' '])
        .map(str::trim)
        .filter(|a| !a.is_empty())
        .map(str::to_ascii_lowercase)
        .collect()
}

impl BuildInstalls for Installer {
    fn upstream_check(&self, engine: &str) -> Option<UpstreamCheckView> {
        self.inner.upstream.lock().unwrap().get(engine).cloned()
    }

    fn build_architectures(&self, engine: &str, build: &Build) -> Vec<String> {
        self.effective_build(engine, build).gpu_architectures
    }

    fn build_install(&self, engine: &str, build: &str) -> BuildInstallView {
        let slots = self.inner.slots.lock().unwrap();
        let Some(slot) = slots.get(&BuildKey::new(engine, build)) else {
            return BuildInstallView::not_installed();
        };
        let mut view = BuildInstallView::not_installed();
        view.error = slot.last_error.clone();
        match &slot.phase {
            None => {}
            Some(Phase::Installing(p)) => {
                view.state = InstallState::Installing;
                view.progress = Some(p.clone());
            }
            Some(Phase::Installed(r)) | Some(Phase::Uninstalling(r)) => {
                view.state = match slot.phase {
                    Some(Phase::Uninstalling(_)) => InstallState::Uninstalling,
                    _ => InstallState::Installed,
                };
                view.version = Some(r.version.clone());
                view.disk_bytes =
                    Some(r.disk_bytes + slot.previous.iter().map(|p| p.disk_bytes).sum::<u64>());
                view.versions = std::iter::once(view::InstalledVersion {
                    version: r.version.clone(),
                    disk_bytes: r.disk_bytes,
                    active: true,
                })
                .chain(slot.previous.iter().map(|p| view::InstalledVersion {
                    version: p.version.clone(),
                    disk_bytes: p.disk_bytes,
                    active: false,
                }))
                .collect();
                view.previous_version = slot.previous.first().map(|p| p.version.clone());
            }
        }
        // The Catalog's pinned version decides whether an update is indicated.
        let pinned = self
            .inner
            .catalog
            .manifest(engine)
            .and_then(|m| m.builds.iter().find(|b| b.id == build))
            .map(|b| b.version.clone());
        view.update_available =
            view.version.is_some() && pinned.is_some() && pinned != view.version;
        view.available_version = view.update_available.then_some(pinned).flatten();
        view
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(version: &str) -> InstallRecord {
        InstallRecord {
            engine_id: "fake-engine".to_owned(),
            build_id: "vulkan".to_owned(),
            version: version.to_owned(),
            image: "localhost/img".to_owned(),
            digest: None,
            image_id: "id".to_owned(),
            disk_bytes: 1,
            installed_at: 0,
            active: true,
            gpu_architectures: None,
            archive_dir: None,
            archive_container_path: None,
        }
    }

    #[test]
    fn the_version_just_replaced_is_the_rollback_target() {
        // 0.3.0 is active with 0.2.0 kept; updating to 0.4.0 replaces 0.3.0,
        // so 0.3.0 becomes the one-click rollback target, not the older 0.2.0.
        let mut slot = Slot {
            previous: vec![record("0.2.0")],
            ..Slot::default()
        };
        slot.keep_previous(Some(record("0.3.0")), "0.4.0");
        let versions: Vec<String> = slot.previous.iter().map(|p| p.version.clone()).collect();
        assert_eq!(versions, vec!["0.3.0", "0.2.0"]);
    }

    #[test]
    fn a_reinstalled_version_is_not_kept_twice() {
        // Rolled back to 0.1.0 with 0.2.0 kept, then updated forward to 0.2.0
        // again: only the version just replaced (0.1.0) stays kept.
        let mut slot = Slot {
            previous: vec![record("0.2.0")],
            ..Slot::default()
        };
        slot.keep_previous(Some(record("0.1.0")), "0.2.0");
        let versions: Vec<String> = slot.previous.iter().map(|p| p.version.clone()).collect();
        assert_eq!(versions, vec!["0.1.0"]);
    }

    #[test]
    fn a_first_install_keeps_nothing() {
        let mut slot = Slot { ..Slot::default() };
        slot.keep_previous(None, "0.1.0");
        assert!(slot.previous.is_empty());
    }

    #[test]
    fn build_key_identifies_an_engine_and_build_pair() {
        // Ticket 58: a struct, not a bare tuple, so the two fields read
        // by name and can't be swapped by mistake.
        let a = BuildKey::new("llama-cpp", "vulkan");
        let b = BuildKey::new("llama-cpp", "vulkan");
        let different_build = BuildKey::new("llama-cpp", "cuda");
        assert_eq!(a, b);
        assert_ne!(a, different_build);
        assert_eq!(a.to_string(), "llama-cpp/vulkan");
    }
}
