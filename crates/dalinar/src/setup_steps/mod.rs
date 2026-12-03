//! Setup Steps (ticket 04; glossary "Setup Step"): after a Paired Model
//! downloads, one run of its Engine's own image prepares what the Engine needs
//! from the files (Paiton's weight view). It is not a conversion: its output is
//! not a Library Model.
//!
//! 1. **Wait for the download.** The Model Library's change signal wakes the
//!    runner; a Model whose Engine Build is not installed yet waits for it (a
//!    30 s backstop rescans as well).
//! 2. **Fetch the base files** the step reads (config and tokenizer of the base
//!    model, which the Paired Model's repo does not carry), at the manifest's
//!    pinned revision, each verified against the source's published checksum.
//! 3. **Run** the Build's image once: the manifest's command, the Model's
//!    folder read-only at `/models/ck`, its `view` folder read-write at
//!    `/models/view`, the base folder at `/models/base`. No GPU is passed.
//! 4. **Record** success on the Library Model (`ModelRecord.setup_steps`), so
//!    a later start skips the step. A failure stays on the `setup_steps`
//!    topic with its reason; the Model is not ready (an Instance refuses it,
//!    see [`pending_step`]) and the step is tried again at the next start.
//!
//! Only manifest data is read: no Engine is named here.

use std::collections::{BTreeMap, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::StreamExt;
use serde::Serialize;
use sha1::Sha1;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

use crate::catalog::Catalog;
use crate::catalog::manifest::{EngineManifest, SetupBase, SetupStep};
use crate::containers::{ContainerOptions, ContainerRuntime, ContainerSpec, GpuAccess, Mount};
use crate::events::EventBus;
use crate::installer::Installer;
use crate::library::{Library, ModelRecord, SetupStepDone};
use crate::model_source::{FileRequest, ModelSource};

/// Event-bus topic carrying the current [`SetupStepsView`].
pub const SETUP_TOPIC: &str = "setup_steps";
/// Labels the step's container with the service that started it.
pub const SETUP_OWNER_LABEL: &str = "dalinar.setup_owner";
pub const SETUP_LABEL: &str = "dalinar.setup";

/// Where the Model's folder is mounted in the step's container (the launcher's
/// `checkpoint` mount, modes.json `common.mounts`).
pub const CHECKPOINT_DIR: &str = "/models/ck";
/// The view folder (modes.json `common.mounts.view`).
pub const VIEW_DIR: &str = "/models/view";
/// The base model's files.
pub const BASE_DIR: &str = "/models/base";
/// The Model folder's subfolders the step writes or reads.
const VIEW_FOLDER: &str = "view";
const BASE_FOLDER: &str = "base";
/// How often the runner rescans without a Library change.
const BACKSTOP: Duration = Duration::from_secs(30);
/// How many of the step's last log lines a failure quotes.
const TAIL_LINES: usize = 8;

/// One Setup Step as the topic shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StepView {
    pub model_id: String,
    pub step_id: String,
    /// `running` or `failed`. A finished step is not listed.
    pub state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<StepFailure>,
}

/// Why a Setup Step failed, for people and the API.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StepFailure {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SetupStepsView {
    pub steps: Vec<StepView>,
}

/// The Setup Step a Library Model still needs, if any: its Paired Model
/// declares one and no run has been recorded on the Model. `None` for a
/// Model that never came from a Paired Model, a drafter, or a step-less one.
pub fn pending_step<'a>(
    manifest: &'a EngineManifest,
    record: &ModelRecord,
) -> Option<&'a SetupStep> {
    let paired = record.paired.as_ref()?;
    if paired.drafter_id.is_some() {
        return None;
    }
    let step = manifest
        .paired_models
        .iter()
        .find(|p| p.id == paired.paired_model_id)?
        .setup
        .as_ref()?;
    (!record.setup_steps.iter().any(|d| d.id == step.id)).then_some(step)
}

/// The mounts an Instance of a Model whose Setup Step has succeeded needs
/// (ticket 05): the Model's folder at `/models/ck` and its `view` folder at
/// `/models/view`, the paths the view's links and the launch arguments name
/// (the same layout the step ran with). Empty for every other Model, and for a
/// Model whose step is still pending (an Instance refuses it anyway). Both are
/// read-only: the step wrote the view, the Instance only reads it.
pub fn launch_mounts(
    manifest: &EngineManifest,
    record: &ModelRecord,
    model_dir: &Path,
) -> Vec<Mount> {
    let has_step = record
        .paired
        .as_ref()
        .filter(|p| p.drafter_id.is_none())
        .and_then(|p| {
            manifest
                .paired_models
                .iter()
                .find(|m| m.id == p.paired_model_id)
        })
        .is_some_and(|p| p.setup.is_some());
    if !has_step || pending_step(manifest, record).is_some() {
        return Vec::new();
    }
    vec![
        Mount {
            host_path: model_dir.to_path_buf(),
            container_path: CHECKPOINT_DIR.to_owned(),
            read_only: true,
        },
        Mount {
            host_path: model_dir.join(VIEW_FOLDER),
            container_path: VIEW_DIR.to_owned(),
            read_only: true,
        },
    ]
}

/// The Setup Step runner. Cloning shares the runner.
#[derive(Clone)]
pub struct SetupSteps {
    inner: Arc<Inner>,
}

struct Inner {
    catalog: Arc<Catalog>,
    installer: Installer,
    library: Library,
    runtime: Arc<dyn ContainerRuntime>,
    source: Arc<dyn ModelSource>,
    events: EventBus,
    owner: String,
    /// Models with a step running or failed, by Model id. A failed step is
    /// not retried until the service starts again.
    states: Mutex<BTreeMap<String, StepView>>,
}

impl SetupSteps {
    pub fn new(
        data_dir: &Path,
        catalog: Arc<Catalog>,
        installer: Installer,
        library: Library,
        runtime: Arc<dyn ContainerRuntime>,
        source: Arc<dyn ModelSource>,
        events: EventBus,
    ) -> Self {
        let this = Self {
            inner: Arc::new(Inner {
                catalog,
                installer,
                library,
                runtime,
                source,
                events,
                owner: data_dir.display().to_string(),
                states: Mutex::new(BTreeMap::new()),
            }),
        };
        this.publish();
        this
    }

    pub fn view(&self) -> SetupStepsView {
        SetupStepsView {
            steps: self
                .inner
                .states
                .lock()
                .unwrap()
                .values()
                .cloned()
                .collect(),
        }
    }

    fn publish(&self) {
        self.inner.events.set_state(SETUP_TOPIC, &self.view());
    }

    fn set(&self, model_id: &str, view: Option<StepView>) {
        {
            let mut states = self.inner.states.lock().unwrap();
            match view {
                Some(v) => states.insert(model_id.to_owned(), v),
                None => states.remove(model_id),
            };
        }
        self.publish();
    }

    /// Start the step of every Library Model that needs one and whose Engine
    /// Build is installed.
    fn scan(&self) {
        let library = &self.inner.library;
        for stored in library.models() {
            let record = &stored.record;
            let Some(paired) = &record.paired else {
                continue;
            };
            let Some(manifest) = self.inner.catalog.manifest(&paired.engine_id) else {
                continue;
            };
            let Some(pm) = manifest
                .paired_models
                .iter()
                .find(|p| p.id == paired.paired_model_id)
            else {
                continue;
            };
            let Some(step) = pending_step(manifest, record).cloned() else {
                continue;
            };
            if self.inner.states.lock().unwrap().contains_key(&record.id) {
                continue;
            }
            let installed = manifest
                .builds
                .iter()
                .filter(|b| pm.builds.is_empty() || pm.builds.contains(&b.id))
                .find_map(|b| self.inner.installer.installed(&manifest.engine.id, &b.id));
            let Some(installed) = installed else {
                continue;
            };
            let model_id = record.id.clone();
            let dir = library.root().join(&stored.path);
            self.set(
                &model_id,
                Some(StepView {
                    model_id: model_id.clone(),
                    step_id: step.id.clone(),
                    state: "running",
                    error: None,
                }),
            );
            let this = self.clone();
            tokio::spawn(async move {
                let outcome = this.run_one(&model_id, &step, &installed.image, &dir).await;
                match outcome {
                    Ok(()) => this.set(&model_id, None),
                    Err(error) => {
                        tracing::warn!(
                            "setup step {} of {model_id} failed: {}",
                            step.id,
                            error.message
                        );
                        this.set(
                            &model_id,
                            Some(StepView {
                                model_id: model_id.clone(),
                                step_id: step.id.clone(),
                                state: "failed",
                                error: Some(error),
                            }),
                        );
                    }
                }
            });
        }
    }

    /// Fetch the base files, run the step once, record success.
    async fn run_one(
        &self,
        model_id: &str,
        step: &SetupStep,
        image: &str,
        dir: &Path,
    ) -> Result<(), StepFailure> {
        self.fetch_base(&step.base, &dir.join(BASE_FOLDER)).await?;
        let view = dir.join(VIEW_FOLDER);
        tokio::fs::create_dir_all(&view).await.map_err(|e| {
            failure(
                "setup_view_failed",
                format!("creating the view folder: {e}"),
            )
        })?;
        let spec = ContainerSpec {
            name: format!("dalinar-setup-{model_id}-{}", now()),
            image: image.to_owned(),
            entrypoint: Some(step.entrypoint.clone()),
            args: step.args.clone(),
            env: BTreeMap::new(),
            gpu: GpuAccess {
                stack: None,
                devices: Vec::new(),
            },
            mounts: vec![
                Mount {
                    host_path: dir.to_owned(),
                    container_path: CHECKPOINT_DIR.to_owned(),
                    read_only: true,
                },
                Mount {
                    host_path: view.clone(),
                    container_path: VIEW_DIR.to_owned(),
                    read_only: false,
                },
                Mount {
                    host_path: dir.join(BASE_FOLDER),
                    container_path: BASE_DIR.to_owned(),
                    read_only: true,
                },
            ],
            port: None,
            labels: BTreeMap::from([
                (SETUP_OWNER_LABEL.to_owned(), self.inner.owner.clone()),
                (SETUP_LABEL.to_owned(), model_id.to_owned()),
            ]),
            options: ContainerOptions::default(),
        };
        self.run_container(&spec).await?;
        if !view.join("config.json").is_file() {
            return Err(failure(
                "setup_failed",
                "The setup step exited 0 but left no config.json in the view folder.",
            ));
        }
        let done = SetupStepDone {
            id: step.id.clone(),
            image: image.to_owned(),
            completed_at: now(),
        };
        let library = self.inner.library.clone();
        let id = model_id.to_owned();
        tokio::task::spawn_blocking(move || library.record_setup_step(&id, done))
            .await
            .map_err(|e| failure("library_write_failed", e.to_string()))?
            .map_err(|e| failure("library_write_failed", e.to_string()))
    }

    /// Run the step's container to its exit. Non-zero exit is a failure that
    /// quotes the container's last lines.
    async fn run_container(&self, spec: &ContainerSpec) -> Result<(), StepFailure> {
        let runtime = self.inner.runtime.clone();
        let started = runtime.start_container(spec).await.map_err(|e| {
            failure(
                "setup_start_failed",
                format!("The setup step's container didn't start: {e}"),
            )
        })?;
        let cid = started.id;
        let tail: Arc<Mutex<VecDeque<String>>> = Arc::default();
        let logs = match runtime.container_logs(&cid).await {
            Ok(mut lines) => {
                let tail = tail.clone();
                Some(tokio::spawn(async move {
                    while let Some(line) = lines.next().await {
                        let mut t = tail.lock().unwrap();
                        t.push_back(line.text.clone());
                        if t.len() > TAIL_LINES {
                            t.pop_front();
                        }
                    }
                }))
            }
            Err(e) => {
                tracing::warn!("can't follow the setup step's log: {e}");
                None
            }
        };
        let exit = runtime.wait_container(&cid).await;
        if let Some(t) = logs {
            let _ = tokio::time::timeout(Duration::from_secs(2), t).await;
        }
        let _ = runtime.remove_container(&cid).await;
        let last = tail
            .lock()
            .unwrap()
            .iter()
            .cloned()
            .collect::<Vec<_>>()
            .join("\n");
        match exit {
            Ok(e) if e.code == 0 => Ok(()),
            Ok(e) => Err(failure(
                "setup_failed",
                format!(
                    "The setup step exited with code {}. Its last lines:\n{last}",
                    e.code
                ),
            )),
            Err(e) => Err(failure(
                "setup_failed",
                format!("Lost the setup step's container: {e}"),
            )),
        }
    }

    /// Fetch the base files the step reads into `dir`, each checked against
    /// the source's published checksum. A file already there is kept.
    async fn fetch_base(&self, base: &SetupBase, dir: &Path) -> Result<(), StepFailure> {
        let unavailable = |m: String| failure("setup_base_failed", m);
        let repo = self
            .inner
            .source
            .repo_at(&base.repo, &base.revision)
            .await
            .map_err(|e| {
                unavailable(format!(
                    "The base model {} at revision {} can't be listed: {e}",
                    base.repo, base.revision
                ))
            })?;
        tokio::fs::create_dir_all(dir)
            .await
            .map_err(|e| unavailable(format!("creating the base folder: {e}")))?;
        for name in &base.files {
            let target = dir.join(name);
            if tokio::fs::metadata(&target)
                .await
                .is_ok_and(|m| m.len() > 0)
            {
                continue;
            }
            let listed = repo
                .files
                .iter()
                .find(|f| f.path == *name)
                .ok_or_else(|| unavailable(format!("{} has no file {name}", base.repo)))?;
            let mut stream = self
                .inner
                .source
                .download(FileRequest {
                    repo_id: &base.repo,
                    revision: &base.revision,
                    path: name,
                    offset: 0,
                    token: None,
                })
                .await
                .map_err(|e| unavailable(format!("downloading {name}: {e}")))?;
            let part = dir.join(format!("{name}.part"));
            let mut out = tokio::fs::File::create(&part)
                .await
                .map_err(|e| unavailable(format!("creating {name}: {e}")))?;
            let mut sha256 = Sha256::new();
            // A git blob id hashes `blob <size>\0` first.
            let mut git = Sha1::new();
            git.update(format!("blob {}\0", listed.size_bytes).as_bytes());
            let mut size = 0u64;
            while let Some(chunk) = stream.bytes.next().await {
                let chunk = chunk.map_err(|e| unavailable(format!("downloading {name}: {e}")))?;
                sha256.update(&chunk);
                git.update(&chunk);
                size += chunk.len() as u64;
                out.write_all(&chunk)
                    .await
                    .map_err(|e| unavailable(format!("writing {name}: {e}")))?;
            }
            out.flush()
                .await
                .map_err(|e| unavailable(format!("writing {name}: {e}")))?;
            drop(out);
            let ok = size == listed.size_bytes
                && match (&listed.sha256, &listed.git_sha1) {
                    (Some(want), _) => hex(&sha256.finalize()) == *want,
                    (None, Some(want)) => hex(&git.finalize()) == *want,
                    (None, None) => false,
                };
            if !ok {
                let _ = tokio::fs::remove_file(&part).await;
                return Err(failure(
                    "setup_base_checksum",
                    format!(
                        "{name} of {} doesn't match its published checksum",
                        base.repo
                    ),
                ));
            }
            tokio::fs::rename(&part, &target)
                .await
                .map_err(|e| unavailable(format!("saving {name}: {e}")))?;
        }
        Ok(())
    }
}

/// Background task: scan the Library when it changes (and at least every
/// [`BACKSTOP`]), starting the steps that are due. The first scan is the
/// start-up one: a step that never finished runs again.
pub async fn run(steps: SetupSteps) {
    let changed = steps.inner.library.changed();
    loop {
        steps.scan();
        tokio::select! {
            () = changed.notified() => {}
            () = tokio::time::sleep(BACKSTOP) => {}
        }
    }
}

fn failure(code: &str, message: impl Into<String>) -> StepFailure {
    StepFailure {
        code: code.to_owned(),
        message: message.into(),
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}
