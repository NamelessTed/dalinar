//! Download Manager: a persistent queue that fetches Models from their Model
//! Source into the Model Library.
//!
//! - **Queue.** Downloads wait as `queued` and run in order, at most
//!   `config.max_concurrent_downloads` at once (default 2).
//! - **Control.** Each download can be paused (its partial files stay),
//!   resumed (it continues where it stopped) and cancelled (its partial
//!   files are deleted). Finished downloads can be dismissed from the list.
//! - **Persistence.** The queue is saved to `<data_dir>/downloads/queue.json`
//!   on every state change. After a restart or reboot, downloads that were
//!   running or queued are queued again and resume from the bytes already on
//!   disk.
//! - **Network drops.** A broken transfer is retried after each of
//!   `config.download_retry_delays`, resuming from the last byte received.
//!   When the delays run out the download fails with `download_interrupted`
//!   but keeps its partial files, so resuming it continues.
//! - **Verification.** Each file streams into the Library's staging area as
//!   `<name>.part` while it is hashed (on resume, the bytes already on disk
//!   are hashed first). The SHA-256 must match the one the source published;
//!   only then is the file renamed to `<name>`. When every file of the Model
//!   is verified, the Library moves the folder into place in one rename. A
//!   mismatch fails the download and deletes its files, so nothing corrupt
//!   ever enters the Library.
//! - **Gated repos.** The Hugging Face token from [`Secrets`] is passed with
//!   each file request (and nowhere else). Gated failures say whether a
//!   token is missing, was rejected, or the licence must be accepted.
//!
//! Progress is pushed on the `downloads` state topic.

use std::collections::HashMap;
use std::io::SeekFrom;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use futures_util::future::BoxFuture;
use serde::{Deserialize, Serialize};
use sha1::Sha1;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;

use crate::adapters::Adapters;
use crate::catalog::manifest::{EngineManifest, KvShape, ModelLocation, SpeculativeKind};
use crate::config::{MaxDownloadsOverride, ServiceConfig};
use crate::events::EventBus;
use crate::files::write_atomic;
use crate::library::{
    DrafterOf, Family, Format, Library, ModelFile, ModelRecord, NewModel, PairedRef, Provenance,
};
use crate::model_source::models::models_in;
use crate::model_source::{FileRequest, ModelSource, SourceError, SourceErrorKind, SourceName};
use crate::secrets::Secrets;

mod paired;
mod settings;

use settings::{BandwidthLimiter, DownloadSettings, SETTINGS_FILE as SETTINGS_FILENAME};
pub use settings::{DownloadSettingsView, SettingsError};

/// Event-bus topic carrying the current [`DownloadSettingsView`] (34).
pub const DOWNLOAD_SETTINGS_TOPIC: &str = "download_settings";

/// Event-bus topic carrying the current [`DownloadsView`].
pub const DOWNLOADS_TOPIC: &str = "downloads";

/// How often progress is pushed while bytes flow.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(200);

const QUEUE_FILE: &str = "queue.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DownloadState {
    /// Waiting for a free slot.
    Queued,
    Downloading,
    /// Stopped by the user; partial files kept.
    Paused,
    /// Verified and in the Library.
    Completed,
    /// See `error`. Resuming tries again (from the partial files, if the
    /// failure kept them).
    Failed,
    /// Stopped by the user; partial files deleted.
    Cancelled,
}

impl DownloadState {
    /// Whether the download still wants to transfer (or will, once resumed).
    fn is_unfinished(self) -> bool {
        matches!(
            self,
            DownloadState::Queued | DownloadState::Downloading | DownloadState::Paused
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloadFailure {
    /// Stable code: `checksum_mismatch`, `download_interrupted`,
    /// `gated_token_required`, `gated_token_rejected`,
    /// `gated_license_required`, `not_found_at_source`,
    /// `model_source_unavailable`, `library_write_failed`.
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DownloadView {
    pub id: String,
    pub repo_id: String,
    /// (EC-01) Which Model Source this job downloads from (`huggingface`
    /// unless another is named), so the Downloader can show and pick it.
    pub source: String,
    /// The Model's first file in the repo.
    pub file: String,
    pub model_name: String,
    pub family: Family,
    pub quantization: Option<String>,
    pub state: DownloadState,
    pub total_bytes: u64,
    pub downloaded_bytes: u64,
    pub error: Option<DownloadFailure>,
    /// The Library Model once `completed`.
    pub model_id: Option<String>,
}

/// `GET /api/downloads` and the `downloads` topic.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DownloadsView {
    /// Oldest first (queue order).
    pub downloads: Vec<DownloadView>,
    /// How many downloads may run at once.
    pub max_concurrent: usize,
}

#[derive(Debug)]
pub enum StartError {
    Source(SourceError),
    /// (EC-01) A Model Source name Dalinar has no adapter for.
    UnknownSource,
    /// The Engine Manifest has no Paired Model with that id.
    PairedModelNotFound(String),
    /// The Paired Model has no Drafter with that id.
    DrafterNotFound(String),
    /// The Model Library can't hold this format yet.
    FormatUnsupported(String),
    /// A Paired Model only offered as a checkpoint to convert (28).
    ConversionRequired(String),
    /// The repo has no Model with that file.
    ModelNotFound,
    /// The source publishes no checksum for a file, so it can't be verified.
    ChecksumUnavailable,
    /// The repo's published checksums disagree with each other or with its
    /// listing, so nothing is downloaded (ticket 03).
    ChecksumsDisagree(String),
    /// The Engine Manifest pins a revision the source doesn't list as its
    /// latest, and Dalinar can only list the latest (ticket 03).
    RevisionUnavailable(String),
    AlreadyInLibrary {
        model_id: String,
    },
    AlreadyDownloading {
        download_id: String,
    },
}

#[derive(Debug)]
pub enum ControlError {
    NotFound,
    /// The action doesn't apply in the download's current state.
    InvalidState(DownloadState),
}

/// One download, as saved in the queue file.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Job {
    id: String,
    repo_id: String,
    /// Pinned at start, so files can't change between resumes.
    revision: String,
    /// (EC-01) The name of the Model Source this downloads from. Old
    /// queue files without it mean Hugging Face, as before.
    #[serde(default = "hf_source")]
    source: SourceName,
    architecture: Option<String>,
    model_name: String,
    family: Family,
    format: Format,
    quantization: Option<String>,
    files: Vec<JobFile>,
    state: DownloadState,
    error: Option<DownloadFailure>,
    model_id: Option<String>,
    /// Recomputed from disk at startup.
    #[serde(skip)]
    downloaded_bytes: u64,
    /// A Paired Model (or one of its Drafters) named by an Engine Manifest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    paired: Option<PairedRef>,
    /// A Drafter: the Family it drafts for (16).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    drafter: Option<DrafterOf>,
    /// Speculative Methods the manifest says the Model carries itself.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    built_in_speculative: Vec<SpeculativeKind>,
    /// The manifest says the Model reads pictures with its own files (28).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    vision: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    kv_shape: Option<KvShape>,
    /// The Vision Projector downloaded with the Model (17). It is in
    /// `files` too, so it transfers and verifies like every other file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    projector: Option<JobFile>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct JobFile {
    /// Path in the repo; for a direct URL, the URL.
    path: String,
    size_bytes: u64,
    /// Empty for a non-LFS file, which `git_sha1` verifies instead.
    sha256: String,
    /// A non-LFS file's git blob id (28: a checkpoint's configs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    git_sha1: Option<String>,
    /// Set for a file at a direct URL instead of a Hugging Face repo (16).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    direct_url: bool,
    /// The file's name in the Library, when the manifest renames it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    save_as: Option<String>,
}

/// (EC-01) The default Model Source for queue files written before the
/// `[sources]` key existed.
fn hf_source() -> SourceName {
    SourceName::Huggingface
}

/// Every file with its published checksum, or `ChecksumUnavailable`.
fn job_files(files: &[crate::model_source::SourceFile]) -> Result<Vec<JobFile>, StartError> {
    files
        .iter()
        .map(|f| {
            Some(JobFile {
                path: f.path.clone(),
                size_bytes: f.size_bytes,
                sha256: f.sha256.as_deref()?.to_ascii_lowercase(),
                git_sha1: None,
                direct_url: false,
                save_as: None,
            })
        })
        .collect::<Option<_>>()
        .ok_or(StartError::ChecksumUnavailable)
}

/// A repo file verified by SHA-256 when it's an LFS file, else by its git
/// blob id (small text files have only that on Hugging Face).
fn any_checksum_file(f: &crate::model_source::SourceFile) -> Option<JobFile> {
    let sha256 = f.sha256.as_deref().map(str::to_ascii_lowercase);
    (sha256.is_some() || f.git_sha1.is_some()).then(|| JobFile {
        path: f.path.clone(),
        size_bytes: f.size_bytes,
        sha256: sha256.unwrap_or_default(),
        git_sha1: f.git_sha1.clone(),
        direct_url: false,
        save_as: None,
    })
}

impl Job {
    fn total_bytes(&self) -> u64 {
        self.files.iter().map(|f| f.size_bytes).sum()
    }

    fn view(&self) -> DownloadView {
        DownloadView {
            id: self.id.clone(),
            repo_id: self.repo_id.clone(),
            source: self.source.as_str().to_string(),
            file: self.files[0].path.clone(),
            model_name: self.model_name.clone(),
            family: self.family.clone(),
            quantization: self.quantization.clone(),
            state: self.state,
            total_bytes: self.total_bytes(),
            downloaded_bytes: self.downloaded_bytes,
            error: self.error.clone(),
            model_id: self.model_id.clone(),
        }
    }
}

#[derive(Serialize, Deserialize, Default)]
struct QueueFile {
    next_id: u64,
    downloads: Vec<Job>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stop {
    Pause,
    Cancel,
}

/// Handle on a running download's task.
struct Running {
    stop: watch::Sender<Option<Stop>>,
    /// Becomes `true` once the task has stored its outcome.
    done: watch::Receiver<bool>,
}

#[derive(Default)]
struct Jobs {
    list: Vec<Job>,
    next_id: u64,
    running: HashMap<String, Running>,
}

enum Outcome {
    Completed(Box<ModelRecord>),
    Failed {
        failure: DownloadFailure,
        /// Keep partial files so resuming continues (network trouble).
        keep_files: bool,
    },
    Stopped(Stop),
}

type Task = BoxFuture<'static, ()>;

#[derive(Clone)]
pub struct Downloads {
    inner: Arc<Inner>,
}

struct Inner {
    source: Arc<dyn ModelSource>,
    /// (EC-01) Every adapter by source name; a job's `source` picks
    /// which one fetches its files (falling back to `source` itself).
    sources: std::collections::BTreeMap<String, Arc<dyn ModelSource>>,
    library: Library,
    secrets: Secrets,
    events: EventBus,
    queue_path: PathBuf,
    /// How many downloads run at once right now (34): the CLI/env override
    /// when `max_downloads_override` is set, else Settings → Downloads'
    /// saved value. Changing it (live, no restart) only ever starts more
    /// queued downloads or lets the running count drain down; it never
    /// stops one already running.
    max_running: AtomicUsize,
    /// Set when `--max-downloads` or `DALINAR_MAX_DOWNLOADS` chose
    /// `max_running`, which then wins over Settings → Downloads (34).
    max_downloads_override: Option<MaxDownloadsOverride>,
    settings_path: PathBuf,
    /// The Settings card's own saved values (34): kept even while
    /// `max_downloads_override` makes `max_concurrent` take no effect, so
    /// it applies again once the override is gone.
    settings: Mutex<DownloadSettings>,
    /// Shared by every running transfer: the limit (if any) is on their
    /// combined bytes/second, not each one's (34).
    limiter: BandwidthLimiter,
    retry_delays: Vec<Duration>,
    jobs: Mutex<Jobs>,
    /// Download tasks go to [`run`], which owns them, so they stop with the
    /// service.
    spawner: mpsc::UnboundedSender<Task>,
    /// Bumped on every published change, for [`Downloads::finished`].
    changes: watch::Sender<u64>,
    tasks: Mutex<Option<mpsc::UnboundedReceiver<Task>>>,
}

impl Downloads {
    /// Load the saved queue. Downloads that were running are queued again;
    /// they start once [`run`] runs.
    pub fn new(
        config: &ServiceConfig,
        adapters: &Adapters,
        sources: std::collections::BTreeMap<String, Arc<dyn ModelSource>>,
        library: &Library,
        secrets: &Secrets,
        events: &EventBus,
    ) -> Self {
        let queue_path = config.data_dir.join("downloads").join(QUEUE_FILE);
        let saved: QueueFile = std::fs::read(&queue_path)
            .ok()
            .and_then(|b| match serde_json::from_slice(&b) {
                Ok(q) => Some(q),
                Err(e) => {
                    tracing::warn!("ignoring unreadable download queue: {e}");
                    None
                }
            })
            .unwrap_or_default();
        let settings_path = config.data_dir.join("downloads").join(SETTINGS_FILENAME);
        let saved_settings: DownloadSettings = std::fs::read(&settings_path)
            .ok()
            .and_then(|b| match serde_json::from_slice(&b) {
                Ok(s) => Some(s),
                Err(e) => {
                    tracing::warn!("ignoring unreadable download settings: {e}");
                    None
                }
            })
            .unwrap_or(DownloadSettings {
                max_concurrent: config.max_concurrent_downloads,
                bandwidth_limit_mbps: None,
            });
        let max_running = match config.max_downloads_override {
            Some(_) => config.max_concurrent_downloads,
            None => saved_settings.max_concurrent,
        }
        .max(1);
        let (spawner, tasks) = mpsc::unbounded_channel();
        let d = Self {
            inner: Arc::new(Inner {
                source: adapters.model_source.clone(),
                sources: sources.clone(),
                library: library.clone(),
                secrets: secrets.clone(),
                events: events.clone(),
                queue_path,
                max_running: AtomicUsize::new(max_running),
                max_downloads_override: config.max_downloads_override,
                settings_path,
                limiter: BandwidthLimiter::new(saved_settings.bandwidth_limit_mbps),
                settings: Mutex::new(saved_settings),
                retry_delays: config.download_retry_delays.clone(),
                jobs: Mutex::new(Jobs {
                    list: saved.downloads,
                    next_id: saved.next_id.max(1),
                    running: HashMap::new(),
                }),
                spawner,
                tasks: Mutex::new(Some(tasks)),
                changes: watch::channel(0).0,
            }),
        };
        d.inner.restore();
        d.inner.pump();
        d.inner.publish();
        d.inner.publish_settings();
        d
    }

    pub fn view(&self) -> DownloadsView {
        self.inner.view()
    }

    /// Settings → Downloads' current effective values (34).
    pub fn settings(&self) -> DownloadSettingsView {
        self.inner.settings_view()
    }

    /// Save Settings → Downloads (34): `max_concurrent` (1-8) takes effect
    /// live (raising it starts queued downloads at once; lowering it only
    /// ever lets the running count drain down, never stopping one running)
    /// unless the CLI flag or `DALINAR_MAX_DOWNLOADS` set it, in which case
    /// it is still saved for later but the override's value stays in
    /// effect. `bandwidth_limit_mbps` (`None` = unlimited) always takes
    /// effect live; it has no CLI/env override.
    pub fn update_settings(
        &self,
        max_concurrent: usize,
        bandwidth_limit_mbps: Option<f64>,
    ) -> Result<DownloadSettingsView, SettingsError> {
        if !(1..=8).contains(&max_concurrent) {
            return Err(SettingsError::InvalidMaxConcurrent);
        }
        if let Some(v) = bandwidth_limit_mbps
            && !(v.is_finite() && v > 0.0)
        {
            return Err(SettingsError::InvalidBandwidthLimit);
        }
        self.inner
            .update_settings(max_concurrent, bandwidth_limit_mbps);
        self.inner.pump();
        self.inner.publish_settings();
        Ok(self.inner.settings_view())
    }

    /// Whether any download is unfinished: queued, running, paused, or
    /// failed (possibly with its partial files kept). Their files live in
    /// the Library's staging area, so the Library root must not change.
    pub fn any_unfinished(&self) -> bool {
        self.inner
            .jobs
            .lock()
            .unwrap()
            .list
            .iter()
            .any(|j| j.state.is_unfinished() || j.state == DownloadState::Failed)
    }

    /// Queue the Model of `repo_id` that `file` belongs to (any of its
    /// shards). Returns at once; it starts when a slot is free, and
    /// progress goes to the `downloads` topic.
    pub async fn start(
        &self,
        repo_id: &str,
        file: &str,
        source: Option<String>,
    ) -> Result<DownloadView, StartError> {
        // (EC-01) Route to the named Model Source; no name means the
        // primary, as before. A name with no adapter is refused, not
        // silently answered by another source.
        let name: SourceName = match &source {
            None => self.inner.source.source_name(),
            Some(given) => SourceName::parse(given.as_str()).ok_or(StartError::UnknownSource)?,
        };
        let src: Arc<dyn ModelSource> = match &source {
            None => self.inner.source.clone(),
            Some(_) => self
                .inner
                .sources
                .get(name.as_str())
                .cloned()
                .ok_or(StartError::UnknownSource)?,
        };
        let repo = src.repo(repo_id).await.map_err(StartError::Source)?;
        let model = models_in(&repo)
            .into_iter()
            .find(|m| m.files.iter().any(|f| f.path == file))
            .ok_or(StartError::ModelNotFound)?;
        let files = job_files(&model.files)?;
        // A vision Model's Vision Projector downloads with it (17).
        let projector = model
            .projector
            .as_ref()
            .map(|p| job_files(std::slice::from_ref(p)))
            .transpose()?
            .map(|p| p[0].clone());
        // A safetensors Model's config and tokenizer files (SPEC-C-1).
        let support = crate::model_source::models::support_files(&repo, &model)
            .iter()
            .map(any_checksum_file)
            .collect::<Option<Vec<_>>>()
            .ok_or(StartError::ChecksumUnavailable)?;
        let files = files
            .into_iter()
            .chain(projector.clone())
            .chain(support)
            .collect();
        self.enqueue(Job {
            id: String::new(),
            repo_id: repo.id.clone(),
            revision: repo.revision.clone(),
            source: name,
            architecture: repo.architecture.clone(),
            model_name: model.name.clone(),
            family: model.family.clone(),
            format: model.format,
            quantization: model.quantization.clone(),
            files,
            state: DownloadState::Queued,
            error: None,
            model_id: None,
            downloaded_bytes: 0,
            paired: None,
            drafter: None,
            built_in_speculative: vec![],
            vision: false,
            kv_shape: None,
            projector,
        })
        .await
    }

    /// Queue one of an Engine Manifest's Paired Models, or (with
    /// `drafter_id`) one of its Drafters, from the location the manifest
    /// declares (16). It lands in the Model Family the manifest names; a
    /// Drafter is stored as a Model that drafts for that Family. (EC-01)
    /// the location's `kind` picks which Model Source adapter fetches it.
    pub async fn start_paired(
        &self,
        m: &EngineManifest,
        paired_model_id: &str,
        drafter_id: Option<&str>,
    ) -> Result<DownloadView, StartError> {
        let want = paired::wanted(m, paired_model_id, drafter_id)?;
        let src = match want.source() {
            None => self.inner.source.clone(),
            Some(name) => self.inner.source_for(name),
        };
        let job = paired::job(&*src, want).await?;
        self.enqueue(job).await
    }

    /// Queue a checkpoint to convert (28) from the Model Source its manifest
    /// location names (EC-01, box e; 59): a Hugging Face repo (the whole
    /// repo's top-level files — not hidden ones; sub-folders hold images and
    /// evaluation files — each verified by the SHA-256 the source
    /// publishes, the rest by their git blob id). A direct URL is refused:
    /// its files can't be listed first, so nothing can be verified. It lands
    /// in `family` under the repo's name.
    pub async fn start_checkpoint(
        &self,
        loc: &ModelLocation,
        family: Family,
    ) -> Result<DownloadView, StartError> {
        let (source, pinned) = match loc {
            ModelLocation::Huggingface { revision, .. } => (SourceName::Huggingface, revision),
            ModelLocation::Url { .. } => {
                return Err(StartError::FormatUnsupported(
                    "a checkpoint to convert must be a Hugging Face repo: a checkpoint's files have to be listed and verified, which a direct URL gives no way to do".into(),
                ));
            }
        };
        let src = self.inner.source_for(source);
        let repo = src
            .repo(loc.source_id())
            .await
            .map_err(StartError::Source)?;
        let files = repo
            .files
            .iter()
            .filter(|f| !f.path.contains('/') && !f.path.starts_with('.'))
            .map(any_checksum_file)
            .collect::<Option<Vec<_>>>()
            .ok_or(StartError::ChecksumUnavailable)?;
        if files.is_empty() {
            return Err(StartError::ModelNotFound);
        }
        let name = repo.id.rsplit('/').next().unwrap_or(&repo.id).to_owned();
        self.enqueue(Job {
            id: String::new(),
            repo_id: repo.id.clone(),
            source,
            revision: if pinned.as_str() == "main" {
                repo.revision.clone()
            } else {
                pinned.to_owned()
            },
            architecture: repo.architecture.clone(),
            model_name: name,
            family,
            format: Format::Safetensors,
            quantization: None,
            files,
            state: DownloadState::Queued,
            error: None,
            model_id: None,
            downloaded_bytes: 0,
            paired: None,
            drafter: None,
            built_in_speculative: vec![],
            vision: false,
            kv_shape: None,
            projector: None,
        })
        .await
    }

    /// Changes whenever the downloads view does (a counter), for a module
    /// that waits on a download (the Converter, 28).
    pub fn changes(&self) -> watch::Receiver<u64> {
        self.inner.changes.subscribe()
    }

    /// Wait until download `id` has ended: the Library Model once it is
    /// `completed`, or its state and error when it failed or was cancelled
    /// (or dismissed: `None`). A paused download is still waited for.
    pub async fn finished(
        &self,
        id: &str,
    ) -> Result<String, (Option<DownloadState>, Option<DownloadFailure>)> {
        let mut changes = self.inner.changes.subscribe();
        loop {
            match self.inner.job_view(id) {
                None => return Err((None, None)),
                Some(v) => match v.state {
                    DownloadState::Completed => {
                        return v.model_id.ok_or((Some(v.state), None));
                    }
                    s @ (DownloadState::Failed | DownloadState::Cancelled) => {
                        return Err((Some(s), v.error));
                    }
                    _ => {}
                },
            }
            if changes.changed().await.is_err() {
                return Err((None, None));
            }
        }
    }

    /// Resume a failed or paused download of `repo_id`, if there is one:
    /// its id.
    pub fn resume_repo(&self, repo_id: &str) -> Option<String> {
        let id = {
            let jobs = self.inner.jobs.lock().unwrap();
            jobs.list
                .iter()
                .rev()
                .find(|j| {
                    j.repo_id == repo_id
                        && matches!(j.state, DownloadState::Failed | DownloadState::Paused)
                })
                .map(|j| j.id.clone())?
        };
        self.resume(&id).ok().map(|v| v.id)
    }

    /// Refuse what is already in the Library or already queued, then add
    /// the job to the queue.
    async fn enqueue(&self, mut job: Job) -> Result<DownloadView, StartError> {
        let library = self.inner.library.clone();
        let shas: Vec<String> = job
            .files
            .iter()
            .map(|f| f.sha256.clone())
            .filter(|s| !s.is_empty())
            .collect();
        let existing = tokio::task::spawn_blocking(move || {
            library.model_with_any_sha256(shas.iter().map(String::as_str))
        })
        .await
        .unwrap_or(None);
        if let Some(model_id) = existing {
            return Err(StartError::AlreadyInLibrary { model_id });
        }

        let id = {
            let mut jobs = self.inner.jobs.lock().unwrap();
            if let Some(j) = jobs.list.iter().find(|j| {
                j.state.is_unfinished()
                    && j.repo_id == job.repo_id
                    && j.files[0].path == job.files[0].path
            }) {
                return Err(StartError::AlreadyDownloading {
                    download_id: j.id.clone(),
                });
            }
            let id = format!("dl-{}", jobs.next_id);
            jobs.next_id += 1;
            job.id = id.clone();
            jobs.list.push(job);
            self.inner.save(&jobs);
            id
        };
        self.inner.pump();
        self.inner.publish();
        Ok(self.inner.job_view(&id).expect("just added"))
    }

    /// Stop a download and keep its partial files. A queued download just
    /// won't start.
    pub async fn pause(&self, id: &str) -> Result<DownloadView, ControlError> {
        self.inner.stop(id, Stop::Pause).await
    }

    /// Stop a download and delete its partial files.
    pub async fn cancel(&self, id: &str) -> Result<DownloadView, ControlError> {
        self.inner.stop(id, Stop::Cancel).await
    }

    /// Queue a paused or failed download again; it continues from the bytes
    /// already on disk.
    pub fn resume(&self, id: &str) -> Result<DownloadView, ControlError> {
        {
            let mut jobs = self.inner.jobs.lock().unwrap();
            let job = jobs
                .list
                .iter_mut()
                .find(|j| j.id == id)
                .ok_or(ControlError::NotFound)?;
            match job.state {
                DownloadState::Queued | DownloadState::Downloading => {}
                DownloadState::Paused | DownloadState::Failed => {
                    job.state = DownloadState::Queued;
                    job.error = None;
                    self.inner.save(&jobs);
                }
                s @ (DownloadState::Completed | DownloadState::Cancelled) => {
                    return Err(ControlError::InvalidState(s));
                }
            }
        }
        self.inner.pump();
        self.inner.publish();
        self.inner.job_view(id).ok_or(ControlError::NotFound)
    }

    /// Remove a completed, failed or cancelled download from the list (a
    /// failed one's partial files are deleted).
    pub async fn dismiss(&self, id: &str) -> Result<(), ControlError> {
        let job = {
            let mut jobs = self.inner.jobs.lock().unwrap();
            let pos = jobs
                .list
                .iter()
                .position(|j| j.id == id)
                .ok_or(ControlError::NotFound)?;
            let state = jobs.list[pos].state;
            if state.is_unfinished() {
                return Err(ControlError::InvalidState(state));
            }
            let job = jobs.list.remove(pos);
            self.inner.save(&jobs);
            job
        };
        let _ = tokio::fs::remove_dir_all(self.inner.staging_dir(&job.id)).await;
        self.inner.publish();
        Ok(())
    }
}

/// Background task (one per service): runs the download tasks, and stops
/// them when the service stops.
pub async fn run(downloads: Downloads) {
    let Some(mut tasks) = downloads.inner.tasks.lock().unwrap().take() else {
        return;
    };
    let mut running = JoinSet::new();
    loop {
        tokio::select! {
            task = tasks.recv() => match task {
                Some(task) => {
                    running.spawn(task);
                }
                None => return,
            },
            Some(_) = running.join_next(), if !running.is_empty() => {}
        }
    }
}

impl Inner {
    /// (EC-01) The adapter for a job's source: the named one, falling
    /// back to the primary if the map lacks it (a saved queue job whose
    /// source lost its adapter).
    fn source_for(&self, name: SourceName) -> Arc<dyn ModelSource> {
        self.sources
            .get(name.as_str())
            .cloned()
            .unwrap_or(self.source.clone())
    }

    fn view(&self) -> DownloadsView {
        DownloadsView {
            downloads: self
                .jobs
                .lock()
                .unwrap()
                .list
                .iter()
                .map(Job::view)
                .collect(),
            max_concurrent: self.max_running.load(Ordering::SeqCst),
        }
    }

    /// Settings → Downloads' current effective values (34).
    fn settings_view(&self) -> DownloadSettingsView {
        DownloadSettingsView {
            max_concurrent: self.max_running.load(Ordering::SeqCst),
            max_concurrent_override: self
                .max_downloads_override
                .map(MaxDownloadsOverride::as_str),
            bandwidth_limit_mbps: self.settings.lock().unwrap().bandwidth_limit_mbps,
        }
    }

    /// Apply and persist a Settings → Downloads change (34). `max_running`
    /// only moves when no override wins over it; the chosen value is
    /// still saved either way, so it applies once the override is gone.
    fn update_settings(&self, max_concurrent: usize, bandwidth_limit_mbps: Option<f64>) {
        if self.max_downloads_override.is_none() {
            self.max_running.store(max_concurrent, Ordering::SeqCst);
        }
        self.limiter.set_limit(bandwidth_limit_mbps);
        let settings = DownloadSettings {
            max_concurrent,
            bandwidth_limit_mbps,
        };
        self.save_settings(&settings);
        *self.settings.lock().unwrap() = settings;
    }

    fn save_settings(&self, settings: &DownloadSettings) {
        let data = serde_json::to_vec_pretty(settings).expect("settings serialize");
        if let Err(e) = write_atomic(&self.settings_path, &data) {
            tracing::warn!("cannot save the download settings: {e}");
        }
    }

    fn publish_settings(&self) {
        self.events
            .set_state(DOWNLOAD_SETTINGS_TOPIC, &self.settings_view());
    }

    fn job_view(&self, id: &str) -> Option<DownloadView> {
        self.jobs
            .lock()
            .unwrap()
            .list
            .iter()
            .find(|j| j.id == id)
            .map(Job::view)
    }

    fn publish(&self) {
        self.events.set_state(DOWNLOADS_TOPIC, &self.view());
        self.changes.send_modify(|n| *n += 1);
    }

    fn staging_dir(&self, id: &str) -> PathBuf {
        self.library.staging_area().join(id)
    }

    /// Save the queue (call with the lock held, so saves happen in order).
    fn save(&self, jobs: &Jobs) {
        let file = QueueFile {
            next_id: jobs.next_id,
            downloads: jobs.list.clone(),
        };
        let data = serde_json::to_vec_pretty(&file).expect("queue serializes");
        if let Err(e) = write_atomic(&self.queue_path, &data) {
            tracing::warn!("cannot save the download queue: {e}");
        }
    }

    /// After loading: re-queue what was running, measure what is on disk,
    /// and delete staging folders no download owns.
    fn restore(&self) {
        let mut jobs = self.jobs.lock().unwrap();
        let mut keep = Vec::new();
        for job in &mut jobs.list {
            if job.state == DownloadState::Downloading {
                job.state = DownloadState::Queued;
            }
            match job.state {
                DownloadState::Completed => job.downloaded_bytes = job.total_bytes(),
                DownloadState::Cancelled => {}
                _ => {
                    job.downloaded_bytes = staged_bytes(&self.staging_dir(&job.id));
                    keep.push(std::ffi::OsString::from(&job.id));
                }
            }
        }
        clear_stale_staging_dirs(&self.library.staging_area(), &keep);
        if !jobs.list.is_empty() {
            self.save(&jobs);
        }
    }

    /// Start queued downloads, oldest first, while slots are free.
    fn pump(self: &Arc<Self>) {
        let mut jobs = self.jobs.lock().unwrap();
        let running = jobs
            .list
            .iter()
            .filter(|j| j.state == DownloadState::Downloading)
            .count();
        let mut free = self
            .max_running
            .load(Ordering::SeqCst)
            .saturating_sub(running);
        let mut started = Vec::new();
        for job in jobs.list.iter_mut() {
            if free == 0 {
                break;
            }
            if job.state == DownloadState::Queued {
                job.state = DownloadState::Downloading;
                job.error = None;
                started.push(job.clone());
                free -= 1;
            }
        }
        if started.is_empty() {
            return;
        }
        for job in started {
            let (stop, stop_rx) = watch::channel(None);
            let (done_tx, done) = watch::channel(false);
            jobs.running.insert(job.id.clone(), Running { stop, done });
            let inner = self.clone();
            let task = Box::pin(async move {
                let staged = inner.staging_dir(&job.id);
                let outcome = inner.transfer(&job, &staged, stop_rx).await;
                inner.finish(&job.id, &staged, outcome).await;
                let _ = done_tx.send(true);
            });
            let _ = self.spawner.send(task);
        }
        self.save(&jobs);
    }

    /// Store a task's outcome, then start whatever is queued next.
    async fn finish(self: &Arc<Self>, id: &str, staged: &Path, outcome: Outcome) {
        let delete = matches!(
            outcome,
            Outcome::Stopped(Stop::Cancel)
                | Outcome::Failed {
                    keep_files: false,
                    ..
                }
        );
        if delete {
            let _ = tokio::fs::remove_dir_all(staged).await;
        }
        {
            let mut jobs = self.jobs.lock().unwrap();
            jobs.running.remove(id);
            if let Some(job) = jobs.list.iter_mut().find(|j| j.id == id) {
                match outcome {
                    Outcome::Completed(record) => {
                        job.state = DownloadState::Completed;
                        job.downloaded_bytes = job.total_bytes();
                        job.model_id = Some(record.id);
                    }
                    Outcome::Failed { failure, .. } => {
                        tracing::warn!(
                            "download {id} of {} failed: {}",
                            job.repo_id,
                            failure.message
                        );
                        job.state = DownloadState::Failed;
                        job.error = Some(failure);
                        if delete {
                            job.downloaded_bytes = 0;
                        }
                    }
                    Outcome::Stopped(Stop::Pause) => job.state = DownloadState::Paused,
                    Outcome::Stopped(Stop::Cancel) => {
                        job.state = DownloadState::Cancelled;
                        job.downloaded_bytes = 0;
                    }
                }
            }
            self.save(&jobs);
        }
        self.pump();
        self.publish();
    }

    /// Pause or cancel: stop the task (if running) and wait for it to
    /// store its outcome.
    async fn stop(self: &Arc<Self>, id: &str, how: Stop) -> Result<DownloadView, ControlError> {
        let mut delete_files = false;
        let waiting = {
            let mut jobs = self.jobs.lock().unwrap();
            let job = jobs
                .list
                .iter_mut()
                .find(|j| j.id == id)
                .ok_or(ControlError::NotFound)?;
            match (job.state, how) {
                (DownloadState::Downloading, _) => {
                    let running = &jobs.running[id];
                    let _ = running.stop.send(Some(how));
                    Some(running.done.clone())
                }
                (DownloadState::Paused, Stop::Pause) | (DownloadState::Cancelled, Stop::Cancel) => {
                    None
                }
                (DownloadState::Queued, Stop::Pause) => {
                    job.state = DownloadState::Paused;
                    self.save(&jobs);
                    None
                }
                (
                    DownloadState::Queued | DownloadState::Paused | DownloadState::Failed,
                    Stop::Cancel,
                ) => {
                    job.state = DownloadState::Cancelled;
                    job.error = None;
                    job.downloaded_bytes = 0;
                    self.save(&jobs);
                    delete_files = true;
                    None
                }
                (s, _) => return Err(ControlError::InvalidState(s)),
            }
        };
        if delete_files {
            let _ = tokio::fs::remove_dir_all(self.staging_dir(id)).await;
        }
        if let Some(mut done) = waiting {
            let _ = done.wait_for(|d| *d).await;
        }
        self.publish();
        self.job_view(id).ok_or(ControlError::NotFound)
    }

    fn progress(&self, id: &str, bytes: u64) {
        if let Some(j) = self
            .jobs
            .lock()
            .unwrap()
            .list
            .iter_mut()
            .find(|j| j.id == id)
        {
            j.downloaded_bytes = bytes;
        }
        self.publish();
    }

    async fn transfer(
        &self,
        job: &Job,
        staged: &Path,
        mut stop: watch::Receiver<Option<Stop>>,
    ) -> Outcome {
        if let Err(e) = tokio::fs::create_dir_all(staged).await {
            return failed(write_failed("creating the staging folder", e));
        }
        let mut files = Vec::new();
        let mut done_before = 0u64;
        for f in &job.files {
            match self
                .fetch_file(job, staged, f, done_before, &mut stop)
                .await
            {
                Ok(file) => {
                    done_before += file.size_bytes;
                    files.push(file);
                }
                Err(outcome) => return outcome,
            }
        }
        if let Some(how) = *stop.borrow() {
            return Outcome::Stopped(how);
        }

        // The Vision Projector is one of the fetched files (17).
        let projector = job.projector.as_ref().and_then(|pj| {
            let name = pj.save_as.clone().unwrap_or_else(|| file_name(&pj.path));
            files.iter().find(|f| f.name == name).cloned()
        });

        let new = NewModel {
            name: job.model_name.clone(),
            family: job.family.clone(),
            format: job.format,
            quantization: job.quantization.clone(),
            architecture: job.architecture.clone(),
            files,
            provenance: if job.files[0].direct_url {
                Provenance::Url {
                    url: job.files[0].path.clone(),
                }
            } else if job.source == SourceName::Huggingface {
                Provenance::HuggingFace {
                    repo_id: job.repo_id.clone(),
                    revision: job.revision.clone(),
                    paths: job.files.iter().map(|f| f.path.clone()).collect(),
                }
            } else {
                // (EC-01) Every other source records which it was.
                Provenance::Sourced {
                    source: job.source.as_str().to_string(),
                    repo_id: job.repo_id.clone(),
                    revision: job.revision.clone(),
                    paths: job.files.iter().map(|f| f.path.clone()).collect(),
                }
            },
            verified: true,
            drafter: job.drafter.clone(),
            built_in_speculative: job.built_in_speculative.clone(),
            paired: job.paired.clone(),
            vision: job.vision,
            kv_shape: job.kv_shape,
            vision_projector: projector,
        };
        let library = self.library.clone();
        let staged = staged.to_owned();
        match tokio::task::spawn_blocking(move || library.add(&staged, new)).await {
            Ok(Ok(record)) => Outcome::Completed(Box::new(record)),
            Ok(Err(e)) => failed(failure("library_write_failed", e.to_string())),
            Err(e) => failed(failure("library_write_failed", e.to_string())),
        }
    }

    /// Fetch one file into `staged` (resuming a `.part` file if there is
    /// one), verify it and give it its final name.
    async fn fetch_file(
        &self,
        job: &Job,
        staged: &Path,
        f: &JobFile,
        done_before: u64,
        stop: &mut watch::Receiver<Option<Stop>>,
    ) -> Result<ModelFile, Outcome> {
        let name = f.save_as.clone().unwrap_or_else(|| file_name(&f.path));
        let verified = staged.join(&name);
        if tokio::fs::metadata(&verified)
            .await
            .is_ok_and(|m| m.len() == f.size_bytes)
        {
            // Verified in an earlier run: files only get their final name
            // after the check.
            return Ok(ModelFile {
                name,
                size_bytes: f.size_bytes,
                sha256: f.sha256.clone(),
            });
        }

        let werr = |what: &'static str| move |e: std::io::Error| failed(write_failed(what, e));
        let part = staged.join(format!("{name}.part"));
        // A file kept in a folder of the Model (ticket 03) needs its folder.
        if let Some(parent) = part.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(werr("creating a folder"))?;
        }
        let mut out = tokio::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&part)
            .await
            .map_err(werr("creating a file"))?;
        let mut have = out.metadata().await.map_err(werr("reading a file"))?.len();
        if have > f.size_bytes {
            out.set_len(0).await.map_err(werr("writing a file"))?;
            have = 0;
        }
        // Re-hash what an earlier run left, so the check covers every byte.
        let mut hasher = Sha256::new();
        let new_git = || {
            f.git_sha1.as_ref().map(|_| {
                let mut h = Sha1::new();
                h.update(format!("blob {}\0", f.size_bytes).as_bytes());
                h
            })
        };
        let mut git = new_git();
        if have > 0 {
            hash_prefix(&mut out, have, &mut hasher, &mut git)
                .await
                .map_err(werr("reading a file"))?;
        }
        out.seek(SeekFrom::Start(have))
            .await
            .map_err(werr("writing a file"))?;
        self.progress(&job.id, done_before + have);

        let mut attempt = 0usize;
        while have < f.size_bytes {
            // (EC-01) The job's own Model Source fetches its files.
            let src = self.source_for(job.source);
            let opened = if f.direct_url {
                // Never the Hugging Face token: it is for Hugging Face only.
                tokio::select! {
                    how = stopped(stop) => return Err(Outcome::Stopped(how)),
                    opened = src.download_url(&f.path, have) => opened,
                }
            } else {
                // Only Hugging Face itself gets the saved token (EC-01).
                let token = if job.source.takes_huggingface_token() {
                    self.secrets.huggingface_token()
                } else {
                    None
                };
                let request = FileRequest {
                    repo_id: &job.repo_id,
                    revision: &job.revision,
                    path: &f.path,
                    offset: have,
                    token: token.as_deref(),
                };
                tokio::select! {
                    how = stopped(stop) => return Err(Outcome::Stopped(how)),
                    opened = src.download(request) => opened,
                }
            };
            let mut progressed = false;
            let error = match opened {
                Err(e) => e,
                Ok(stream) => {
                    if stream.offset != have {
                        if stream.offset != 0 {
                            return Err(failed(failure(
                                "model_source_unavailable",
                                format!(
                                    "the source resumed {} at byte {} instead of {have}",
                                    f.path, stream.offset
                                ),
                            )));
                        }
                        // The source can't resume: start the file over.
                        out.set_len(0).await.map_err(werr("writing a file"))?;
                        out.seek(SeekFrom::Start(0))
                            .await
                            .map_err(werr("writing a file"))?;
                        hasher = Sha256::new();
                        git = new_git();
                        have = 0;
                    }
                    let mut bytes = stream.bytes;
                    let mut last_push: Option<Instant> = None;
                    let ended = loop {
                        let next = tokio::select! {
                            how = stopped(stop) => {
                                let _ = out.flush().await;
                                return Err(Outcome::Stopped(how));
                            }
                            next = bytes.next() => next,
                        };
                        match next {
                            None if have < f.size_bytes => {
                                break Err(SourceError::unavailable(format!(
                                    "the transfer of {} ended after {have} of {} bytes",
                                    f.path, f.size_bytes
                                )));
                            }
                            None => break Ok(()),
                            Some(Err(e)) => break Err(e),
                            Some(Ok(chunk)) => {
                                if have + chunk.len() as u64 > f.size_bytes {
                                    return Err(discarded(mismatch(
                                        &f.path,
                                        format!(
                                            "the source sent more than the published {} bytes",
                                            f.size_bytes
                                        ),
                                    )));
                                }
                                // The bandwidth limit (34) paces every
                                // running download's combined rate, not
                                // just this one's.
                                tokio::select! {
                                    how = stopped(stop) => {
                                        let _ = out.flush().await;
                                        return Err(Outcome::Stopped(how));
                                    }
                                    () = self.limiter.take(chunk.len() as u64) => {}
                                }
                                hasher.update(&chunk);
                                if let Some(g) = git.as_mut() {
                                    g.update(&chunk);
                                }
                                out.write_all(&chunk)
                                    .await
                                    .map_err(werr("writing a file"))?;
                                have += chunk.len() as u64;
                                progressed = true;
                                if last_push.is_none_or(|t| t.elapsed() >= PROGRESS_INTERVAL) {
                                    // On disk before it's reported, so a
                                    // restart resumes from at least here.
                                    out.flush().await.map_err(werr("writing a file"))?;
                                    last_push = Some(Instant::now());
                                    self.progress(&job.id, done_before + have);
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
                return Err(failed(source_failure(&job.repo_id, error)));
            }
            out.flush().await.map_err(werr("writing a file"))?;
            self.progress(&job.id, done_before + have);
            if progressed {
                attempt = 0;
            }
            let Some(&delay) = self.retry_delays.get(attempt) else {
                let code = if done_before + have > 0 {
                    "download_interrupted"
                } else {
                    "model_source_unavailable"
                };
                return Err(Outcome::Failed {
                    failure: failure(
                        code,
                        format!(
                            "{error}. Dalinar retried {} times; what was downloaded is kept, \
                             resume to continue.",
                            self.retry_delays.len()
                        ),
                    ),
                    keep_files: true,
                });
            };
            attempt += 1;
            tracing::info!(
                "download {} of {}: {error}; retrying in {delay:?} from byte {have}",
                job.id,
                f.path
            );
            tokio::select! {
                how = stopped(stop) => return Err(Outcome::Stopped(how)),
                _ = tokio::time::sleep(delay) => {}
            }
        }

        out.flush().await.map_err(werr("writing a file"))?;
        out.sync_all().await.map_err(werr("writing a file"))?;
        drop(out);
        let actual = crate::files::hex(&hasher.finalize());
        match (&f.git_sha1, git) {
            (Some(want), Some(g)) if f.sha256.is_empty() => {
                let got = crate::files::hex(&g.finalize());
                if &got != want {
                    return Err(discarded(mismatch(
                        &f.path,
                        format!("its git blob id is {got}, but the source published {want}"),
                    )));
                }
            }
            _ => {
                if actual != f.sha256 {
                    return Err(discarded(mismatch(
                        &f.path,
                        format!(
                            "its SHA-256 is {actual}, but the source published {}",
                            f.sha256
                        ),
                    )));
                }
            }
        }
        tokio::fs::rename(&part, &verified)
            .await
            .map_err(werr("finishing a file"))?;
        Ok(ModelFile {
            name,
            size_bytes: have,
            sha256: actual,
        })
    }
}

/// Resolves when the download is asked to stop.
async fn stopped(stop: &mut watch::Receiver<Option<Stop>>) -> Stop {
    let how = stop.wait_for(Option::is_some).await.map(|how| *how);
    match how {
        Ok(how) => how.expect("checked"),
        // The controller is gone (service stopping): never resolve.
        Err(_) => std::future::pending().await,
    }
}

async fn hash_prefix(
    file: &mut tokio::fs::File,
    len: u64,
    hasher: &mut Sha256,
    git: &mut Option<Sha1>,
) -> std::io::Result<()> {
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
        if let Some(g) = git.as_mut() {
            g.update(&buf[..n]);
        }
        left -= n as u64;
    }
    Ok(())
}

/// Bytes a download has on disk (verified files and `.part` files), including
/// those in the Model's folders (ticket 03).
fn staged_bytes(dir: &Path) -> u64 {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| match e.metadata() {
            Ok(m) if m.is_dir() => staged_bytes(&e.path()),
            Ok(m) if m.is_file() => m.len(),
            _ => 0,
        })
        .sum()
}

/// `Q8_0/Qwen-Q8_0-00001-of-00002.gguf` → `Qwen-Q8_0-00001-of-00002.gguf`;
/// `https://host/releases/download/v1/x.gguf?raw=1` → `x.gguf`.
fn file_name(path: &str) -> String {
    let path = path.split(['?', '#']).next().unwrap_or(path);
    let base = path.rsplit('/').next().unwrap_or(path);
    // Never a hidden file or `..`: Library listings skip dot-entries.
    match base.trim_start_matches('.') {
        "" => "model.gguf".to_owned(),
        name => name.to_owned(),
    }
}

fn failure(code: &str, message: impl Into<String>) -> DownloadFailure {
    DownloadFailure {
        code: code.to_owned(),
        message: message.into(),
    }
}

/// A failure that keeps what was downloaded, so resuming continues from
/// there once the cause is fixed: a refused or revoked token, a licence, a
/// file gone at the source, a full disk (SPEC-B-5). A 100 GB download
/// never starts over.
fn failed(failure: DownloadFailure) -> Outcome {
    Outcome::Failed {
        failure,
        keep_files: true,
    }
}

/// A failure that deletes the download's files: their bytes are wrong
/// (checksum mismatch), so nothing of them is worth resuming.
fn discarded(failure: DownloadFailure) -> Outcome {
    Outcome::Failed {
        failure,
        keep_files: false,
    }
}

fn mismatch(path: &str, why: String) -> DownloadFailure {
    failure(
        "checksum_mismatch",
        format!("{path} failed verification: {why}"),
    )
}

fn write_failed(what: &str, e: std::io::Error) -> DownloadFailure {
    failure(
        "library_write_failed",
        format!("{what} in the Library failed: {e}"),
    )
}

/// A source answer that won't change by itself, in words the user can act
/// on.
fn source_failure(repo_id: &str, e: SourceError) -> DownloadFailure {
    match e.kind {
        SourceErrorKind::NotFound => failure("not_found_at_source", e.message),
        SourceErrorKind::TokenRequired => failure(
            "gated_token_required",
            format!(
                "{repo_id} is gated on Hugging Face and needs a Hugging Face token. \
                 Add your token in Settings, then resume this download."
            ),
        ),
        SourceErrorKind::TokenRejected => failure(
            "gated_token_rejected",
            format!(
                "Hugging Face did not accept your token for {repo_id}: it may be mistyped, \
                 expired or revoked. Change it in Settings, then resume this download."
            ),
        ),
        SourceErrorKind::LicenseRequired => failure(
            "gated_license_required",
            format!(
                "Your Hugging Face account has no access to {repo_id} yet. Accept its licence \
                 (or request access) at https://huggingface.co/{repo_id}, then resume this \
                 download."
            ),
        ),
        SourceErrorKind::Unavailable => failure("model_source_unavailable", e.message),
    }
}

/// Delete every staging folder no queued or running download owns (ticket
/// 57): a folder that can't be removed is named in a warning, per folder,
/// rather than the failure vanishing silently.
fn clear_stale_staging_dirs(staging_area: &Path, keep: &[std::ffi::OsString]) {
    let Ok(entries) = std::fs::read_dir(staging_area) else {
        return;
    };
    for e in entries.flatten() {
        if keep.contains(&e.file_name()) {
            continue;
        }
        if let Err(err) = std::fs::remove_dir_all(e.path()) {
            tracing::warn!(
                "cannot remove stale download staging directory {}: {err}",
                e.path().display()
            );
        }
    }
}

#[cfg(test)]
mod stale_staging_tests {
    use super::clear_stale_staging_dirs;

    #[derive(Clone, Default)]
    struct CapturedLogs(std::sync::Arc<std::sync::Mutex<String>>);

    impl std::io::Write for CapturedLogs {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0
                .lock()
                .unwrap()
                .push_str(&String::from_utf8_lossy(buf));
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for CapturedLogs {
        type Writer = Self;
        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    fn capture_logs(f: impl FnOnce()) -> String {
        let captured = CapturedLogs::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(captured.clone())
            .with_ansi(false)
            .finish();
        tracing::subscriber::with_default(subscriber, f);
        captured.0.lock().unwrap().clone()
    }

    #[test]
    fn a_stale_directory_not_owned_by_any_job_is_removed() {
        let dir = tempfile::tempdir().unwrap();
        let stale = dir.path().join("stale-job-id");
        std::fs::create_dir(&stale).unwrap();
        std::fs::write(stale.join("part"), b"junk").unwrap();

        clear_stale_staging_dirs(dir.path(), &[]);

        assert!(
            !stale.exists(),
            "the stale staging directory should be gone"
        );
    }

    #[test]
    fn a_kept_job_s_staging_directory_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let kept = dir.path().join("kept-job-id");
        std::fs::create_dir(&kept).unwrap();

        clear_stale_staging_dirs(dir.path(), &[std::ffi::OsString::from("kept-job-id")]);

        assert!(
            kept.exists(),
            "a download's own staging directory must survive"
        );
    }

    #[test]
    fn a_removal_failure_is_logged_per_entry_instead_of_swallowed() {
        let dir = tempfile::tempdir().unwrap();
        // A plain file (not a directory) in the staging area: remove_dir_all
        // on it fails deterministically (ENOTDIR), standing in for a real
        // permission or busy-file failure without needing root.
        let unremovable = dir.path().join("not-a-directory");
        std::fs::write(&unremovable, b"not a directory").unwrap();

        let logs = capture_logs(|| clear_stale_staging_dirs(dir.path(), &[]));

        assert!(
            unremovable.exists(),
            "the failed removal must not be hidden by deleting anyway"
        );
        assert!(
            logs.contains("cannot remove stale download staging directory"),
            "{logs}"
        );
        assert!(logs.contains("not-a-directory"), "{logs}");
    }
}
