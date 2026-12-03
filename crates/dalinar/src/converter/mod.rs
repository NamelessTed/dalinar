//! Converter (28): turns an Engine Manifest's `convert` Paired Model into a
//! Model, on this Host, with the Engine's own converter. Only manifest data
//! is read, so no Engine is named here:
//!
//! 1. **Download the source checkpoint** (and a drafter checkpoint the row
//!    merges in) through the Download Manager, as `safetensors` Models of
//!    the Library. A checkpoint already in the Library (an earlier
//!    conversion kept it) is reused, not downloaded again.
//! 2. **Convert** in a one-off container from the installed Build's image:
//!    the manifest's `[conversion]` entrypoint and arguments, the row's
//!    recipe and arguments, the checkpoint mounted read-only at `/source`
//!    (a drafter at `/draft`) and an empty folder at `/output`. Nothing is
//!    compiled (ADR-0004): it is upstream's converter in upstream's image.
//! 3. **Store** the output as a new Model in the Paired Model's Family.
//! 4. **Ask** whether to keep the source checkpoint: `source_decision` is
//!    `pending` until the user answers; the default is to keep it, so no
//!    answer keeps it.
//!
//! Progress (the checkpoint's bytes, then the converter's latest line and
//! the output's size against upstream's) goes out on the `conversions`
//! state topic. The list is saved to `<data_dir>/converter/conversions.json`.
//! After a restart, conversions still downloading carry on (the downloads
//! resume by themselves); one that was converting failed with
//! `conversion_interrupted` and can be started again.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::StreamExt;
use futures_util::future::BoxFuture;
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;

use crate::catalog::Catalog;
use crate::catalog::launch::fill;
use crate::catalog::manifest::{
    Conversion, ConversionCommand, EngineManifest, ModelLocation, PairedModel,
};
use crate::containers::{ContainerOptions, ContainerRuntime, ContainerSpec, GpuAccess, Mount};
use crate::downloads::{DownloadState, Downloads, StartError as DownloadStartError};
use crate::events::EventBus;
use crate::installer::Installer;
use crate::library::{Family, Library, ModelFile, NewModel, PairedRef, Provenance};

/// Event-bus topic carrying the current [`ConversionsView`].
pub const CONVERSIONS_TOPIC: &str = "conversions";
/// Labels a conversion container with the service that started it (its
/// data dir), apart from Instance containers.
pub const CONVERSION_OWNER_LABEL: &str = "dalinar.conversion_owner";
pub const CONVERSION_LABEL: &str = "dalinar.conversion";

const FILE: &str = "conversions.json";
/// How often the output's size is read while converting.
const OUTPUT_POLL: Duration = Duration::from_millis(200);
/// How many of the converter's last lines a failure quotes.
const TAIL_LINES: usize = 8;
const SOURCE_DIR: &str = "/source";
const DRAFT_DIR: &str = "/draft";
const OUTPUT_DIR: &str = "/output";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConversionState {
    /// Waiting for the source checkpoint(s) to download.
    Downloading,
    Converting,
    /// The converted Model is in the Library.
    Completed,
    Failed,
    Cancelled,
}

impl ConversionState {
    fn is_active(self) -> bool {
        matches!(self, Self::Downloading | Self::Converting)
    }
}

/// The answer to "keep the source checkpoint?" after a conversion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceDecision {
    /// Not answered yet: the checkpoint stays (the default is keep).
    Pending,
    Kept,
    Deleted,
}

/// One checkpoint a conversion starts from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SourceView {
    /// `checkpoint` or `draft_model`.
    pub role: String,
    pub repo_id: String,
    /// Its download, unless it was already in the Library.
    pub download_id: Option<String>,
    /// The Library Model once it is there.
    pub model_id: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ProgressView {
    /// `downloading_source`, `converting`, `storing`.
    pub step: String,
    /// The source checkpoints' bytes.
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    /// What the converter has written so far.
    pub output_bytes: u64,
    /// Upstream's size for the output, when the manifest states it.
    pub expected_output_bytes: Option<u64>,
    /// The converter's latest output line.
    pub last_line: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConversionFailure {
    /// `source_download_failed`, `conversion_failed`,
    /// `conversion_interrupted`, `container_start_failed`,
    /// `library_write_failed`.
    pub code: String,
    pub message: String,
}

/// A conversion, as `GET /api/conversions` and the topic show it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConversionView {
    pub id: String,
    pub engine_id: String,
    pub paired_model_id: String,
    /// The Paired Model's name.
    pub name: String,
    pub family: Family,
    pub state: ConversionState,
    /// The checkpoint first, then a drafter checkpoint.
    pub sources: Vec<SourceView>,
    pub progress: ProgressView,
    /// The converted Model, once `completed`.
    pub model_id: Option<String>,
    /// Set once `completed`.
    pub source_decision: Option<SourceDecision>,
    /// What happens without an answer: always `keep`.
    pub source_default: String,
    pub error: Option<ConversionFailure>,
    pub started_at: u64,
    pub ended_at: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ConversionsView {
    /// Oldest first.
    pub conversions: Vec<ConversionView>,
}

#[derive(Debug)]
pub enum StartError {
    EngineNotFound(String),
    PairedModelNotFound(String),
    /// The row has a preconverted download: download it instead.
    Preconverted(String),
    /// No Build the row may use is installed (its image holds the
    /// converter).
    BuildNotInstalled(String),
    AlreadyConverting(String),
    /// Queuing a source checkpoint failed.
    Download(DownloadStartError),
}

#[derive(Debug)]
pub enum ControlError {
    NotFound,
    InvalidState(ConversionState),
}

#[derive(Serialize, Deserialize, Default)]
struct SavedFile {
    next_id: u64,
    conversions: Vec<ConversionView>,
}

#[derive(Default)]
struct List {
    items: Vec<ConversionView>,
    next_id: u64,
}

#[derive(Clone)]
pub struct Converter {
    inner: Arc<Inner>,
}

struct Inner {
    catalog: Arc<Catalog>,
    installer: Installer,
    library: Library,
    downloads: Downloads,
    runtime: Arc<dyn ContainerRuntime>,
    events: EventBus,
    path: PathBuf,
    owner: String,
    list: Mutex<List>,
    /// Running conversions' cancel switches.
    cancels: Mutex<HashMap<String, watch::Sender<bool>>>,
    /// Conversions found `converting` at startup: their containers may
    /// still exist.
    interrupted: Mutex<Vec<String>>,
    /// Conversion tasks go to [`run`], which owns them, so they stop with
    /// the service.
    spawner: mpsc::UnboundedSender<BoxFuture<'static, ()>>,
    tasks: Mutex<Option<mpsc::UnboundedReceiver<BoxFuture<'static, ()>>>>,
}

impl Converter {
    pub fn new(
        data_dir: &Path,
        catalog: Arc<Catalog>,
        installer: Installer,
        library: Library,
        downloads: Downloads,
        runtime: Arc<dyn ContainerRuntime>,
        events: EventBus,
    ) -> Self {
        let path = data_dir.join("converter").join(FILE);
        let saved: SavedFile = std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let mut interrupted = Vec::new();
        let mut items = saved.conversions;
        for c in &mut items {
            if c.state == ConversionState::Converting {
                interrupted.push(c.id.clone());
                c.state = ConversionState::Failed;
                c.ended_at = Some(now());
                c.error = Some(failure(
                    "conversion_interrupted",
                    "The Dalinar service stopped while this was converting. Start the \
                     conversion again; the downloaded checkpoint is kept.",
                ));
                let _ = std::fs::remove_dir_all(library.conversion_area().join(&c.id));
            }
        }
        let (spawner, tasks) = mpsc::unbounded_channel();
        let converter = Self {
            inner: Arc::new(Inner {
                spawner,
                tasks: Mutex::new(Some(tasks)),
                catalog,
                installer,
                library,
                downloads,
                runtime,
                events,
                path,
                owner: data_dir.display().to_string(),
                list: Mutex::new(List {
                    items,
                    next_id: saved.next_id.max(1),
                }),
                cancels: Mutex::new(HashMap::new()),
                interrupted: Mutex::new(interrupted),
            }),
        };
        if !converter.inner.list.lock().unwrap().items.is_empty() {
            converter.inner.save();
        }
        converter.inner.publish();
        converter
    }

    pub fn view(&self) -> ConversionsView {
        self.inner.view()
    }

    pub fn get(&self, id: &str) -> Option<ConversionView> {
        self.inner.get(id)
    }

    /// Start converting a `convert` Paired Model: queue its checkpoint(s)
    /// and return at once (`downloading`). The rest runs in a task.
    pub async fn start(
        &self,
        engine_id: &str,
        paired_model_id: &str,
    ) -> Result<ConversionView, StartError> {
        let inner = &self.inner;
        let m = inner.catalog.manifest(engine_id).cloned().ok_or_else(|| {
            StartError::EngineNotFound(format!(
                "No available Engine `{engine_id}` in the Engine Catalog"
            ))
        })?;
        let pm = m
            .paired_models
            .iter()
            .find(|p| p.id == paired_model_id)
            .ok_or_else(|| {
                StartError::PairedModelNotFound(format!(
                    "{} has no Paired Model `{paired_model_id}`",
                    m.engine.name
                ))
            })?;
        let Some(Conversion::Convert {
            draft_model,
            output_bytes,
            ..
        }) = &pm.conversion
        else {
            return Err(StartError::Preconverted(format!(
                "{} is published preconverted; download it instead of converting it",
                pm.name
            )));
        };
        if m.conversion.is_none() {
            return Err(StartError::Preconverted(format!(
                "{} has no converter",
                m.engine.name
            )));
        }
        if self.build_for(&m, pm).is_none() {
            return Err(StartError::BuildNotInstalled(format!(
                "Install {} first: its converter runs inside its image",
                m.engine.name
            )));
        }
        if let Some(c) =
            inner.list.lock().unwrap().items.iter().find(|c| {
                c.state.is_active() && c.engine_id == engine_id && c.paired_model_id == pm.id
            })
        {
            return Err(StartError::AlreadyConverting(c.id.clone()));
        }

        let family = Family::from_id(&pm.family);
        // (EC-01, box e; 59) A conversion input is whatever Model Source the
        // manifest location names — Hugging Face feeds this pipeline, and
        // the Download Manager resolves the location (listing, checksums,
        // pinned revision), so nothing here matches a location shape. A
        // `url` location is refused there: its files can't be listed and
        // verified first.
        let mut wanted: Vec<(&str, &ModelLocation, Family)> =
            vec![("checkpoint", &pm.source, family.clone())];
        if let Some(d) = draft_model {
            wanted.push(("draft_model", d, Family::from_id(d.source_id())));
        }
        let mut sources = Vec::new();
        for (role, loc, fam) in wanted {
            let mut s = SourceView {
                role: role.into(),
                repo_id: loc.source_id().to_owned(),
                download_id: None,
                model_id: None,
            };
            if let Some(id) = inner.downloads.resume_repo(loc.source_id()) {
                s.download_id = Some(id);
            } else {
                match inner.downloads.start_checkpoint(loc, fam).await {
                    Ok(v) => s.download_id = Some(v.id),
                    Err(DownloadStartError::AlreadyInLibrary { model_id }) => {
                        s.model_id = Some(model_id)
                    }
                    Err(DownloadStartError::AlreadyDownloading { download_id }) => {
                        s.download_id = Some(download_id)
                    }
                    Err(e) => return Err(StartError::Download(e)),
                }
            }
            sources.push(s);
        }

        let view = {
            let mut list = inner.list.lock().unwrap();
            let id = format!("cv-{}", list.next_id);
            list.next_id += 1;
            let view = ConversionView {
                id,
                engine_id: m.engine.id.clone(),
                paired_model_id: pm.id.clone(),
                name: pm.name.clone(),
                family,
                state: ConversionState::Downloading,
                sources,
                progress: ProgressView {
                    step: "downloading_source".into(),
                    expected_output_bytes: *output_bytes,
                    ..ProgressView::default()
                },
                model_id: None,
                source_decision: None,
                source_default: "keep".into(),
                error: None,
                started_at: now(),
                ended_at: None,
            };
            list.items.push(view.clone());
            view
        };
        inner.save();
        inner.publish();
        self.spawn(&view.id);
        Ok(view)
    }

    /// Record the answer to "keep the source checkpoint?". Deleting the
    /// checkpoint itself is the caller's (the control API applies the
    /// Library's deletion rules first).
    pub fn decide(&self, id: &str, keep: bool) -> Result<ConversionView, ControlError> {
        let view = self.inner.update(id, |c| {
            if c.state != ConversionState::Completed {
                return Err(ControlError::InvalidState(c.state));
            }
            c.source_decision = Some(if keep {
                SourceDecision::Kept
            } else {
                SourceDecision::Deleted
            });
            Ok(())
        })?;
        Ok(view)
    }

    /// Stop a conversion that is downloading or converting (its downloads
    /// stay in the download queue).
    pub async fn cancel(&self, id: &str) -> Result<ConversionView, ControlError> {
        let c = self.get(id).ok_or(ControlError::NotFound)?;
        if !c.state.is_active() {
            return Err(ControlError::InvalidState(c.state));
        }
        if let Some(tx) = self.inner.cancels.lock().unwrap().get(id) {
            tx.send_replace(true);
        }
        let mut list = self.inner.events.subscribe().1;
        // Wait until the task has stored `cancelled` (or finished first).
        loop {
            let now = self.get(id).ok_or(ControlError::NotFound)?;
            if !now.state.is_active() {
                return Ok(now);
            }
            let _ = tokio::time::timeout(Duration::from_millis(100), list.recv()).await;
        }
    }

    /// Remove a finished conversion from the list.
    pub fn dismiss(&self, id: &str) -> Result<(), ControlError> {
        {
            let mut list = self.inner.list.lock().unwrap();
            let pos = list
                .items
                .iter()
                .position(|c| c.id == id)
                .ok_or(ControlError::NotFound)?;
            if list.items[pos].state.is_active() {
                return Err(ControlError::InvalidState(list.items[pos].state));
            }
            list.items.remove(pos);
        }
        self.inner.save();
        self.inner.publish();
        Ok(())
    }

    /// The installed Build whose image converts this Paired Model.
    fn build_for(&self, m: &EngineManifest, pm: &PairedModel) -> Option<(String, String)> {
        m.builds
            .iter()
            .filter(|b| pm.builds.is_empty() || pm.builds.contains(&b.id))
            .find_map(|b| {
                self.inner
                    .installer
                    .installed(&m.engine.id, &b.id)
                    .map(|i| (b.id.clone(), i.image))
            })
    }

    fn spawn(&self, id: &str) {
        let (tx, rx) = watch::channel(false);
        self.inner.cancels.lock().unwrap().insert(id.to_owned(), tx);
        let this = self.clone();
        let id = id.to_owned();
        let _ = self.inner.spawner.send(Box::pin(async move {
            let outcome = this.run_one(&id, rx).await;
            this.inner.cancels.lock().unwrap().remove(&id);
            let _ = this.inner.update(&id, |c| {
                c.ended_at = Some(now());
                match outcome {
                    Ok(model_id) => {
                        c.state = ConversionState::Completed;
                        c.model_id = Some(model_id);
                        c.source_decision = Some(SourceDecision::Pending);
                        c.progress.step = "completed".into();
                    }
                    Err(None) => c.state = ConversionState::Cancelled,
                    Err(Some(f)) => {
                        tracing::warn!("conversion {} failed: {}", c.id, f.message);
                        c.state = ConversionState::Failed;
                        c.error = Some(f);
                    }
                }
                Ok::<_, ControlError>(())
            });
        }));
    }

    /// Download, convert, store. `Err(None)`: cancelled.
    async fn run_one(
        &self,
        id: &str,
        mut cancel: watch::Receiver<bool>,
    ) -> Result<String, Option<ConversionFailure>> {
        let inner = &self.inner;
        let Some(c) = inner.get(id) else {
            return Err(None);
        };
        // 1. The source checkpoints.
        let sources = tokio::select! {
            s = self.wait_sources(id) => s?,
            () = cancelled(&mut cancel) => return Err(None),
        };

        // 2. Convert.
        let m = inner
            .catalog
            .manifest(&c.engine_id)
            .cloned()
            .ok_or_else(|| Some(failure("conversion_failed", "the Engine is gone")))?;
        let pm = m
            .paired_models
            .iter()
            .find(|p| p.id == c.paired_model_id)
            .ok_or_else(|| Some(failure("conversion_failed", "the Paired Model is gone")))?;
        let (
            Some(cmd),
            Some(Conversion::Convert {
                recipe,
                output,
                args,
                ..
            }),
        ) = (&m.conversion, &pm.conversion)
        else {
            return Err(Some(failure("conversion_failed", "nothing to convert")));
        };
        let (_build, image) = self.build_for(&m, pm).ok_or_else(|| {
            Some(failure(
                "conversion_failed",
                format!("{} is no longer installed", m.engine.name),
            ))
        })?;
        let root = inner.library.root();
        let mut mounts = Vec::new();
        for (s, dir) in sources.iter().zip([SOURCE_DIR, DRAFT_DIR]) {
            let model = library_model(&inner.library, &s.1).await.ok_or_else(|| {
                Some(failure(
                    "source_download_failed",
                    format!("the checkpoint {} left the Model Library", s.0),
                ))
            })?;
            mounts.push(Mount {
                host_path: root.join(&model.path),
                container_path: dir.into(),
                read_only: true,
            });
        }
        let out_dir = inner.library.conversion_area().join(id);
        let _ = tokio::fs::remove_dir_all(&out_dir).await;
        tokio::fs::create_dir_all(&out_dir)
            .await
            .map_err(|e| Some(failure("library_write_failed", e.to_string())))?;
        mounts.push(Mount {
            host_path: out_dir.clone(),
            container_path: OUTPUT_DIR.into(),
            read_only: false,
        });
        let spec = ContainerSpec {
            name: format!("dalinar-{id}"),
            image,
            entrypoint: Some(cmd.entrypoint.clone()),
            args: conversion_args(cmd, output, recipe.as_deref(), args, sources.len() > 1),
            env: BTreeMap::new(),
            // A converter needs no GPU: no Device is passed in.
            gpu: GpuAccess {
                stack: None,
                devices: vec![],
            },
            mounts,
            port: None,
            labels: BTreeMap::from([
                (CONVERSION_OWNER_LABEL.to_owned(), inner.owner.clone()),
                (CONVERSION_LABEL.to_owned(), id.to_owned()),
            ]),
            options: ContainerOptions::default(),
        };
        let _ = inner.update(id, |c| {
            c.state = ConversionState::Converting;
            c.progress.step = "converting".into();
            Ok::<_, ControlError>(())
        });
        let result = self
            .convert(id, &spec, &out_dir.join(output), &mut cancel)
            .await;
        if result.is_err() {
            let _ = tokio::fs::remove_dir_all(&out_dir).await;
        }
        let output_size = result?;

        // 3. Store it as a new Model of the Family.
        let _ = inner.update(id, |c| {
            c.progress.step = "storing".into();
            c.progress.output_bytes = output_size;
            Ok::<_, ControlError>(())
        });
        let file = out_dir.join(output);
        let sha256 = tokio::task::spawn_blocking(move || sha256_hex(&file))
            .await
            .map_err(|e| Some(failure("library_write_failed", e.to_string())))?
            .map_err(|e| Some(failure("library_write_failed", e.to_string())))?;
        let new = NewModel {
            name: crate::library::naming::model_name(output),
            family: Family::from_id(&pm.family),
            format: pm.format,
            quantization: None,
            architecture: None,
            files: vec![ModelFile {
                name: output.clone(),
                size_bytes: output_size,
                sha256,
            }],
            provenance: Provenance::Converted {
                engine_id: m.engine.id.clone(),
                from_model_ids: sources.iter().map(|s| s.1.clone()).collect(),
                from_repos: sources.iter().map(|s| s.0.clone()).collect(),
                recipe: recipe.clone(),
            },
            // Converted by upstream's own converter from verified sources.
            verified: true,
            drafter: None,
            built_in_speculative: pm.built_in_speculative.clone(),
            paired: Some(PairedRef {
                engine_id: m.engine.id.clone(),
                paired_model_id: pm.id.clone(),
                drafter_id: None,
            }),
            vision: pm.vision,
            kv_shape: pm.kv_shape,
            vision_projector: None,
        };
        let library = inner.library.clone();
        let staged = out_dir.clone();
        let record = tokio::task::spawn_blocking(move || library.add(&staged, new))
            .await
            .map_err(|e| Some(failure("library_write_failed", e.to_string())))?
            .map_err(|e| Some(failure("library_write_failed", e.to_string())));
        if record.is_err() {
            let _ = tokio::fs::remove_dir_all(&out_dir).await;
        }
        Ok(record?.id)
    }

    /// Wait for every source to be in the Library, publishing their bytes;
    /// `(repo, model id)` in order.
    async fn wait_sources(
        &self,
        id: &str,
    ) -> Result<Vec<(String, String)>, Option<ConversionFailure>> {
        let inner = &self.inner;
        let mut changes = inner.downloads.changes();
        loop {
            let c = inner.get(id).ok_or(None)?;
            let downloads = inner.downloads.view();
            let (mut done, mut total) = (0, 0);
            let mut sources = c.sources.clone();
            let mut ready = Vec::new();
            for s in &mut sources {
                if let Some(mid) = &s.model_id {
                    if let Some(m) = library_model(&inner.library, mid).await {
                        done += m.record.size_bytes;
                        total += m.record.size_bytes;
                    }
                    ready.push((s.repo_id.clone(), mid.clone()));
                    continue;
                }
                let dl = s
                    .download_id
                    .as_deref()
                    .and_then(|d| downloads.downloads.iter().find(|x| x.id == d));
                let Some(dl) = dl else {
                    return Err(Some(failure(
                        "source_download_failed",
                        format!("the download of {} was removed", s.repo_id),
                    )));
                };
                done += dl.downloaded_bytes;
                total += dl.total_bytes;
                match dl.state {
                    DownloadState::Completed => {
                        if let Some(mid) = &dl.model_id {
                            s.model_id = Some(mid.clone());
                            ready.push((s.repo_id.clone(), mid.clone()));
                        }
                    }
                    DownloadState::Failed | DownloadState::Cancelled => {
                        let why = dl
                            .error
                            .as_ref()
                            .map_or_else(|| "it was cancelled".to_owned(), |e| e.message.clone());
                        return Err(Some(failure(
                            "source_download_failed",
                            format!(
                                "The checkpoint {} didn't download: {why} Start the conversion \
                                 again to resume it.",
                                s.repo_id
                            ),
                        )));
                    }
                    _ => {}
                }
            }
            let _ = inner.update(id, |c| {
                c.sources = sources.clone();
                c.progress.downloaded_bytes = done;
                c.progress.total_bytes = total;
                Ok::<_, ControlError>(())
            });
            if ready.len() == c.sources.len() {
                return Ok(ready);
            }
            if changes.changed().await.is_err() {
                return Err(None);
            }
        }
    }

    /// Run the converter container to its end; the output's size.
    async fn convert(
        &self,
        id: &str,
        spec: &ContainerSpec,
        output: &Path,
        cancel: &mut watch::Receiver<bool>,
    ) -> Result<u64, Option<ConversionFailure>> {
        let runtime = self.inner.runtime.clone();
        let started = runtime.start_container(spec).await.map_err(|e| {
            Some(failure(
                "container_start_failed",
                format!("The converter's container didn't start: {e}"),
            ))
        })?;
        let cid = started.id;
        let tail: Arc<Mutex<VecDeque<String>>> = Arc::default();
        let logs = match runtime.container_logs(&cid).await {
            Ok(mut lines) => {
                let (this, id, tail) = (self.clone(), id.to_owned(), tail.clone());
                Some(tokio::spawn(async move {
                    while let Some(line) = lines.next().await {
                        {
                            let mut t = tail.lock().unwrap();
                            t.push_back(line.text.clone());
                            if t.len() > TAIL_LINES {
                                t.pop_front();
                            }
                        }
                        let _ = this.inner.update(&id, |c| {
                            c.progress.last_line = Some(line.text.clone());
                            Ok::<_, ControlError>(())
                        });
                    }
                }))
            }
            Err(e) => {
                tracing::warn!("can't follow conversion {id}'s log: {e}");
                None
            }
        };
        let exit = runtime.wait_container(&cid);
        tokio::pin!(exit);
        let mut tick = tokio::time::interval(OUTPUT_POLL);
        let ended = loop {
            tokio::select! {
                e = &mut exit => break Some(e),
                () = cancelled(cancel) => break None,
                _ = tick.tick() => {
                    let size = tokio::fs::metadata(output).await.map_or(0, |m| m.len());
                    let _ = self.inner.update(id, |c| {
                        if c.progress.output_bytes != size {
                            c.progress.output_bytes = size;
                        }
                        Ok::<_, ControlError>(())
                    });
                }
            }
        };
        if ended.is_none() {
            let _ = runtime.stop_container(&cid, Duration::from_secs(10)).await;
        }
        if let Some(t) = logs {
            let _ = tokio::time::timeout(Duration::from_secs(2), t).await;
        }
        let _ = runtime.remove_container(&cid).await;
        let Some(exit) = ended else {
            return Err(None);
        };
        let last = tail
            .lock()
            .unwrap()
            .iter()
            .cloned()
            .collect::<Vec<_>>()
            .join("\n");
        let code = match exit {
            Ok(e) => e.code,
            Err(e) => {
                return Err(Some(failure(
                    "conversion_failed",
                    format!("Lost the converter's container: {e}"),
                )));
            }
        };
        let size = tokio::fs::metadata(output).await.map_or(0, |m| m.len());
        if code != 0 || size == 0 {
            let program = spec.entrypoint.as_ref().and_then(|e| e.first()).cloned();
            return Err(Some(failure(
                "conversion_failed",
                format!(
                    "{} exited with code {code}{}. Its last lines:\n{last}",
                    program.unwrap_or_default(),
                    if size == 0 {
                        " and wrote no output"
                    } else {
                        ""
                    }
                ),
            )));
        }
        Ok(size)
    }
}

/// Background task: carry on with conversions that were downloading when
/// the service stopped, and remove converter containers a previous run
/// left (only when one was converting, so a service that never converted
/// never calls the Container Runtime at startup).
pub async fn run(converter: Converter) {
    let Some(mut tasks) = converter.inner.tasks.lock().unwrap().take() else {
        return;
    };
    let mut running = JoinSet::new();
    running.spawn(resume(converter.clone()));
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

async fn resume(converter: Converter) {
    let interrupted = std::mem::take(&mut *converter.inner.interrupted.lock().unwrap());
    if !interrupted.is_empty() {
        let inner = &converter.inner;
        match inner
            .runtime
            .containers_labelled(CONVERSION_OWNER_LABEL, &inner.owner)
            .await
        {
            Ok(ids) => {
                for id in ids {
                    let _ = inner.runtime.remove_container(&id).await;
                }
            }
            Err(e) => tracing::warn!("can't look for leftover converter containers: {e}"),
        }
    }
    let downloading: Vec<String> = converter
        .inner
        .list
        .lock()
        .unwrap()
        .items
        .iter()
        .filter(|c| c.state == ConversionState::Downloading)
        .map(|c| c.id.clone())
        .collect();
    for id in downloading {
        converter.spawn(&id);
    }
}

impl Inner {
    fn view(&self) -> ConversionsView {
        ConversionsView {
            conversions: self.list.lock().unwrap().items.clone(),
        }
    }

    fn get(&self, id: &str) -> Option<ConversionView> {
        self.list
            .lock()
            .unwrap()
            .items
            .iter()
            .find(|c| c.id == id)
            .cloned()
    }

    /// Change one conversion; save and publish when it changed.
    fn update<E>(
        &self,
        id: &str,
        f: impl FnOnce(&mut ConversionView) -> Result<(), E>,
    ) -> Result<ConversionView, E>
    where
        E: From<ControlError>,
    {
        let (view, changed) = {
            let mut list = self.list.lock().unwrap();
            let c = list
                .items
                .iter_mut()
                .find(|c| c.id == id)
                .ok_or(ControlError::NotFound)?;
            let before = c.clone();
            f(c)?;
            (c.clone(), *c != before)
        };
        if changed {
            self.save();
            self.publish();
        }
        Ok(view)
    }

    fn save(&self) {
        let list = self.list.lock().unwrap();
        let file = SavedFile {
            next_id: list.next_id,
            conversions: list.items.clone(),
        };
        let data = serde_json::to_vec_pretty(&file).expect("conversions serialize");
        if let Err(e) = crate::files::write_atomic(&self.path, &data) {
            tracing::warn!("cannot save the conversions: {e}");
        }
    }

    fn publish(&self) {
        self.events.set_state(CONVERSIONS_TOPIC, &self.view());
    }
}

/// The converter's arguments: `[conversion].args`, the recipe's and the
/// drafter's when the row has them, then the row's own.
fn conversion_args(
    cmd: &ConversionCommand,
    output: &str,
    recipe: Option<&str>,
    row_args: &[String],
    with_draft: bool,
) -> Vec<String> {
    let output_path = format!("{OUTPUT_DIR}/{output}");
    let value = |name: &str| -> Option<String> {
        Some(match name {
            "checkpoint" => SOURCE_DIR.to_owned(),
            "output" => output_path.clone(),
            "recipe" => recipe?.to_owned(),
            "draft_model" => DRAFT_DIR.to_owned(),
            _ => return None,
        })
    };
    let mut args: Vec<String> = cmd.args.iter().map(|a| fill(a, &value)).collect();
    if recipe.is_some() {
        args.extend(cmd.recipe_args.iter().map(|a| fill(a, &value)));
    }
    if with_draft {
        args.extend(cmd.draft_model_args.iter().map(|a| fill(a, &value)));
    }
    args.extend(row_args.iter().cloned());
    args
}

/// Resolves once the cancel switch is on (never, if its sender is gone).
async fn cancelled(rx: &mut watch::Receiver<bool>) {
    if rx.wait_for(|c| *c).await.is_err() {
        std::future::pending::<()>().await;
    }
}

fn failure(code: &str, message: impl Into<String>) -> ConversionFailure {
    ConversionFailure {
        code: code.to_owned(),
        message: message.into(),
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// A Library Model, looked up off the async threads: the Library is read
/// from disk (STD-3).
async fn library_model(library: &Library, id: &str) -> Option<crate::library::StoredModel> {
    let (library, id) = (library.clone(), id.to_owned());
    tokio::task::spawn_blocking(move || library.model(&id))
        .await
        .ok()
        .flatten()
}

fn sha256_hex(path: &Path) -> std::io::Result<String> {
    crate::files::sha256_file(path, &mut |_| {}).map(|(_, sha)| sha)
}
