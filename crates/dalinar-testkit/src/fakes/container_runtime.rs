//! A Container Runtime with an in-memory registry and image store.
//!
//! ```ignore
//! let rt = FakeContainerRuntime::new();          // knows every bundled Build image
//! let svc = TestHarness::builder().container_runtime(rt.clone()).start().await;
//! rt.hold_pulls();                               // pulls stop after their first progress
//! rt.fail_pull(LLAMA_VULKAN_IMAGE, RuntimeError::failed("connection reset"));
//! assert_eq!(rt.local_images(), Vec::<String>::new());
//! ```
//!
//! The registry starts with an image for every Build of the bundled Engine
//! Manifests and the fake Engine, carrying the manifest's pinned digest and
//! download size, so installs just work. [`FakeContainerRuntime::publish`]
//! replaces or adds images (e.g. one with a different digest).
//!
//! Like a real registry it keeps every digest it ever served: moving a tag
//! (publishing a new image under it) leaves the old content pullable as
//! `repo:tag@sha256:…` (any tag of the repo, or none). Publishing under such
//! a digest reference itself makes the registry serve that image for it,
//! whatever its digest: a registry that returns the wrong content.
//!
//! Containers: starting one (from a locally stored image) runs a real,
//! tiny OpenAI-speaking HTTP server on `127.0.0.1` in-process, whatever the
//! image, so health checks, test prompts and (later) the Gateway talk real
//! HTTP. `fake_engine.rs` says what it answers. Tests steer it:
//!
//! ```ignore
//! rt.hold_loading();                      // /health answers 503 until finish_loading()
//! rt.crash_on_start(ContainerExit { code: 1, oom_killed: false });
//! rt.crash(&id, ContainerExit { code: 137, oom_killed: true });
//! rt.fail_chat(500, "model exploded");
//! rt.hold_streams();                     // streamed replies stop after one chunk until release_streams()
//! let c = rt.running_containers();        // what was started: spec (devices, mounts, args)
//! ```
//!
//! A container with no port is a one-off job (a conversion, 28): it runs
//! the [`FakeJob`] registered for its entrypoint instead of an Engine,
//! prints its lines, and exits (after [`FakeContainerRuntime::release_jobs`]
//! when jobs are held).
//!
//! ```ignore
//! rt.on_job("rad-convert", FakeJob::writes_arg_file("-o", bytes));
//! rt.hold_jobs();                         // jobs stay running until release_jobs()
//! ```

use std::collections::BTreeMap;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dalinar::catalog::{Catalog, ManifestFile, bundled_manifests};
use dalinar::containers::{
    ContainerExit, ContainerRuntime, ContainerSpec, ImageInfo, LogLine, LogSource, LogStream,
    ProgressFn, PullProgress, RemovedImage, RuntimeError, StartedContainer,
};
use futures_util::StreamExt;
use futures_util::future::BoxFuture;
use tokio::sync::watch;

use super::fake_engine::{self, EngineControl};

use super::devices::MIB;
use super::engines::fake_engine;

/// One image in the fake registry or store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeImage {
    pub id: String,
    /// `sha256:<hex>`
    pub digest: String,
    /// Compressed layer sizes: what a pull downloads.
    pub layers: Vec<u64>,
    /// Disk space once pulled.
    pub size_bytes: u64,
    /// The image config's labels.
    pub labels: BTreeMap<String, String>,
}

impl FakeImage {
    /// An image named after `seed` downloading `download_bytes` in four
    /// layers, taking twice that on disk.
    pub fn new(seed: &str, download_bytes: u64) -> Self {
        let quarter = download_bytes / 4;
        let layers = vec![quarter, quarter, quarter, download_bytes - 3 * quarter];
        Self {
            id: fake_hex(&format!("id:{seed}")),
            digest: format!("sha256:{}", fake_hex(&format!("digest:{seed}"))),
            layers,
            size_bytes: download_bytes * 2,
            labels: BTreeMap::new(),
        }
    }

    pub fn with_label(mut self, key: &str, value: &str) -> Self {
        self.labels.insert(key.to_owned(), value.to_owned());
        self
    }

    pub fn with_digest(mut self, digest: impl Into<String>) -> Self {
        self.digest = digest.into();
        self
    }

    pub fn download_bytes(&self) -> u64 {
        self.layers.iter().sum()
    }

    fn info(&self) -> ImageInfo {
        ImageInfo {
            id: self.id.clone(),
            digests: vec![self.digest.clone()],
            size_bytes: self.size_bytes,
            labels: self.labels.clone(),
        }
    }
}

/// What a one-off job container does: given its spec, print these lines
/// and exit with this code. It may write files through the spec's mounts.
#[derive(Clone)]
pub struct FakeJob {
    run: Arc<JobFn>,
}

/// A job's spec → its output lines and exit code.
type JobFn = dyn Fn(&ContainerSpec) -> (Vec<String>, i32) + Send + Sync;

impl FakeJob {
    pub fn new(run: impl Fn(&ContainerSpec) -> (Vec<String>, i32) + Send + Sync + 'static) -> Self {
        Self { run: Arc::new(run) }
    }

    /// Write `content` to the file named by the argument after `flag`
    /// (a container path, mapped to the Host through the mounts), print
    /// what it did and exit 0, like a converter's `-o <file>`.
    pub fn writes_arg_file(flag: &str, content: Vec<u8>) -> Self {
        let flag = flag.to_owned();
        Self::new(move |spec| {
            let program = spec
                .entrypoint
                .as_ref()
                .and_then(|e| e.first().cloned())
                .unwrap_or_default();
            let Some(target) = spec
                .args
                .iter()
                .position(|a| *a == flag)
                .and_then(|i| spec.args.get(i + 1))
            else {
                return (vec![format!("{program}: missing {flag}")], 2);
            };
            let Some(host) = host_path(spec, target) else {
                return (vec![format!("{program}: {target}: no such directory")], 1);
            };
            std::fs::write(&host, &content).expect("the fake job writes its output");
            (
                vec![
                    format!("{program}: reading {}", spec.args[0]),
                    format!("{program}: writing {target} ({} bytes)", content.len()),
                ],
                0,
            )
        })
    }

    /// Print `line` and exit with `code`.
    pub fn fails(code: i32, line: &str) -> Self {
        let line = line.to_owned();
        Self::new(move |_| (vec![line.clone()], code))
    }
}

/// The Host path behind a container path, through the spec's mounts.
pub fn host_path(spec: &ContainerSpec, container_path: &str) -> Option<std::path::PathBuf> {
    spec.mounts.iter().find_map(|m| {
        let rest = container_path.strip_prefix(&m.container_path)?;
        let rest = rest.strip_prefix('/').unwrap_or(rest);
        Some(m.host_path.join(rest))
    })
}

/// What the service asked the runtime to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuntimeCall {
    PullImage(String),
    InspectImage(String),
    RemoveImage(String),
    /// The container name.
    StartContainer(String),
    /// Container ids from here on.
    ContainerLogs(String),
    WaitContainer(String),
    StopContainer(String),
    RemoveContainer(String),
    /// `key=value`
    ListContainers(String),
}

/// A container the service started, as the fake saw it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeContainer {
    pub id: String,
    pub spec: ContainerSpec,
    pub host_port: u16,
    /// How it ended, once it has.
    pub exit: Option<ContainerExit>,
    pub removed: bool,
}

#[derive(Clone)]
pub struct FakeContainerRuntime {
    state: Arc<Mutex<State>>,
    held: Arc<watch::Sender<bool>>,
    jobs_held: Arc<watch::Sender<bool>>,
    engine: EngineControl,
}

#[derive(Default)]
struct State {
    registry: BTreeMap<String, FakeImage>,
    /// (repository, digest) → content, for every image ever published.
    by_digest: BTreeMap<(String, String), FakeImage>,
    local: BTreeMap<String, FakeImage>,
    calls: Vec<RuntimeCall>,
    pull_failures: BTreeMap<String, RuntimeError>,
    all_pulls_fail: Option<RuntimeError>,
    remove_failure: Option<RuntimeError>,
    unavailable: Option<String>,
    pace: Duration,
    start_failure: Option<RuntimeError>,
    /// The cap on locked memory containers get (`None` = unlimited).
    memlock_limit: Option<u64>,
    crash_on_start: Option<ContainerExit>,
    stop_graces: Vec<Duration>,
    containers: Vec<Running>,
    next_container: u64,
    /// Entrypoint program → what its one-off containers do.
    jobs: BTreeMap<String, FakeJob>,
    /// How long a one-off job runs before it exits.
    job_time: Duration,
}

/// A started container: what the service gave, its live log and exit.
struct Running {
    info: FakeContainer,
    live: watch::Sender<Live>,
    server: Option<tokio::task::JoinHandle<()>>,
    /// The container's process, as a Host pid (18).
    pid: u32,
}

/// Everything a container printed so far, and its exit once it ended.
#[derive(Default, Clone)]
pub(crate) struct Live {
    pub lines: Vec<LogLine>,
    pub exit: Option<ContainerExit>,
}

impl Default for FakeContainerRuntime {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeContainerRuntime {
    /// A working runtime whose registry holds every bundled Build image and
    /// the fake Engine's, and whose store is empty.
    pub fn new() -> Self {
        let rt = Self {
            state: Arc::new(Mutex::new(State::default())),
            held: Arc::new(watch::channel(false).0),
            jobs_held: Arc::new(watch::channel(false).0),
            engine: EngineControl::default(),
        };
        let mut manifests = bundled_manifests();
        manifests.push(fake_engine());
        rt.publish_manifest_images(&manifests);
        rt
    }

    /// Put `image` in the registry under `reference` (replacing any).
    pub fn publish(&self, reference: &str, image: FakeImage) {
        let mut s = self.state.lock().unwrap();
        s.remember_digest(reference, &image);
        s.registry.insert(reference.to_owned(), image);
    }

    /// Publish an image for every Build of these manifests that has no image
    /// yet, with the manifest's digest and download size (default 300 MiB).
    pub fn publish_manifest_images(&self, manifests: &[ManifestFile]) {
        let catalog = Catalog::load(manifests);
        let mut s = self.state.lock().unwrap();
        for entry in catalog.engines() {
            let Some(m) = catalog.manifest(&entry.id) else {
                continue;
            };
            for b in &m.builds {
                // A tarball Build (29) has no Engine image of its own: the
                // image it runs in is the generic base image its manifest
                // declares, so that is what the registry needs.
                let img = match (&b.image, &b.install) {
                    (Some(img), _) => img,
                    (None, Some(steps)) => &steps.base_image,
                    _ => continue,
                };
                if s.registry.contains_key(&img.reference) {
                    continue;
                }
                let mut image =
                    FakeImage::new(&img.reference, img.download_bytes.unwrap_or(300 * MIB));
                if let Some(d) = &img.digest {
                    image.digest = d.clone();
                }
                // The label the manifest's `gpu_architectures` mirrors, as
                // upstream's image carries it.
                if let Some(label) = &b.gpu_architectures_label {
                    image = image.with_label(label, &b.gpu_architectures.join(";"));
                }
                s.remember_digest(&img.reference, &image);
                s.registry.insert(img.reference.clone(), image);
            }
        }
    }

    /// The registry's image for `reference`.
    pub fn published(&self, reference: &str) -> Option<FakeImage> {
        self.state.lock().unwrap().registry.get(reference).cloned()
    }

    /// From now on, every pull stops right after its first progress report
    /// until [`Self::release_pulls`].
    pub fn hold_pulls(&self) {
        self.held.send_replace(true);
    }

    pub fn release_pulls(&self) {
        self.held.send_replace(false);
    }

    /// Wait this long between progress reports (for watching the UI).
    pub fn set_pull_pace(&self, pace: Duration) {
        self.state.lock().unwrap().pace = pace;
    }

    /// Pulls of `reference` fail with `error` after the first layer, as if
    /// the connection broke mid-download.
    pub fn fail_pull(&self, reference: &str, error: RuntimeError) {
        let mut s = self.state.lock().unwrap();
        s.pull_failures.insert(reference.to_owned(), error);
    }

    /// Every pull fails with `error` after the first layer.
    pub fn fail_all_pulls(&self, error: RuntimeError) {
        self.state.lock().unwrap().all_pulls_fail = Some(error);
    }

    /// Pulls of `reference` work again.
    pub fn heal_pull(&self, reference: &str) {
        self.state.lock().unwrap().pull_failures.remove(reference);
    }

    /// Every later image removal fails with `error`.
    pub fn fail_remove(&self, error: RuntimeError) {
        self.state.lock().unwrap().remove_failure = Some(error);
    }

    /// Every later call fails as if Podman were missing.
    pub fn set_unavailable(&self, message: &str) {
        self.state.lock().unwrap().unavailable = Some(message.to_owned());
    }

    /// Put an image straight into the store (pulled outside Dalinar).
    pub fn add_local(&self, reference: &str, image: FakeImage) {
        let mut s = self.state.lock().unwrap();
        s.local.insert(reference.to_owned(), image);
    }

    /// Delete an image from the store behind Dalinar's back.
    pub fn remove_local(&self, reference: &str) {
        self.state.lock().unwrap().local.remove(reference);
    }

    /// References of every image in the store.
    pub fn local_images(&self) -> Vec<String> {
        self.state.lock().unwrap().local.keys().cloned().collect()
    }

    pub fn calls(&self) -> Vec<RuntimeCall> {
        self.state.lock().unwrap().calls.clone()
    }

    /// References pulled, in order.
    pub fn pulls(&self) -> Vec<String> {
        self.calls()
            .into_iter()
            .filter_map(|c| match c {
                RuntimeCall::PullImage(r) => Some(r),
                _ => None,
            })
            .collect()
    }

    /// One-off containers whose entrypoint is `program` run `job`.
    pub fn on_job(&self, program: &str, job: FakeJob) {
        self.state
            .lock()
            .unwrap()
            .jobs
            .insert(program.to_owned(), job);
    }

    /// From now on, one-off jobs keep running after their output until
    /// [`Self::release_jobs`].
    pub fn hold_jobs(&self) {
        self.jobs_held.send_replace(true);
    }

    pub fn release_jobs(&self) {
        self.jobs_held.send_replace(false);
    }

    /// One-off jobs take this long (for watching the UI).
    pub fn set_job_time(&self, t: Duration) {
        self.state.lock().unwrap().job_time = t;
    }

    /// From now on, started Engines keep loading (`/health` answers 503)
    /// until [`Self::finish_loading`].
    pub fn hold_loading(&self) {
        self.engine.hold_loading();
    }

    pub fn finish_loading(&self) {
        self.engine.finish_loading();
    }

    /// From now on, every Engine's streamed completion sends its first
    /// chunk only, and the rest once [`Self::release_streams`] is called
    /// (so a test can see whether chunks are passed on as they arrive).
    pub fn hold_streams(&self) {
        self.engine.hold_streams();
    }

    pub fn release_streams(&self) {
        self.engine.release_streams();
    }

    /// From now on, every Engine's streamed completion sends its first
    /// chunk, then `raw` as is, and ends (an Engine's mid-stream error).
    pub fn end_streams_with(&self, raw: &str) {
        self.engine.end_streams_with(raw);
    }

    /// From now on, every Engine's streamed completion sends its first
    /// chunk, then drops the connection.
    pub fn break_streams(&self) {
        self.engine.break_streams();
    }

    /// Started Engines take this long to load (for watching the UI).
    pub fn set_load_time(&self, load: Duration) {
        self.engine.set_load_time(load);
    }

    /// Every later container start fails with `error`
    /// ([`Self::heal_starts`] undoes it).
    pub fn fail_starts(&self, error: RuntimeError) {
        self.state.lock().unwrap().start_failure = Some(error);
    }

    pub fn heal_starts(&self) {
        self.state.lock().unwrap().start_failure = None;
    }

    /// Containers get at most `bytes` of locked memory, as under rootless
    /// Podman with a capped service (`None`, the default, = unlimited).
    pub fn set_locked_memory_limit(&self, bytes: Option<u64>) {
        self.state.lock().unwrap().memlock_limit = bytes;
    }

    /// Later containers start, print an error and exit with `exit` at once,
    /// as an Engine that can't load its Model does.
    pub fn crash_on_start(&self, exit: ContainerExit) {
        self.state.lock().unwrap().crash_on_start = Some(exit);
    }

    /// The running container `id` dies with `exit` (an Engine crash, or the
    /// OOM killer with `oom_killed`).
    pub fn crash(&self, id: &str, exit: ContainerExit) {
        let what = if exit.oom_killed {
            "Killed (out of memory)".to_owned()
        } else {
            format!("fake engine: fatal error, exiting with code {}", exit.code)
        };
        self.end(id, LogSource::Stderr, &what, exit);
    }

    /// Chat completions (test prompts) get this HTTP error from every Engine.
    pub fn fail_chat(&self, status: u16, message: &str) {
        self.engine.fail_chat(status, message);
    }

    /// The live numbers this runtime's fake Engine(s) report at
    /// `/metrics` (18).
    pub fn set_metrics(&self, tokens_per_second: f64, active_requests: u64) {
        self.engine.set_metrics(tokens_per_second, active_requests);
    }

    /// The encode (prompt-processing) tokens/sec this runtime's fake Engine(s) report.
    pub fn set_encode_metrics(&self, tokens_per_second: f64) {
        self.engine.set_encode_metrics(tokens_per_second);
    }

    /// From now on the fake Engine(s) generate `per_second` tokens a second
    /// (a counter at `/metrics`, SPEC-B-7).
    pub fn set_token_rate(&self, per_second: f64) {
        self.engine.set_token_rate(per_second);
    }

    /// The container `id` prints a line.
    pub fn emit_log(&self, id: &str, source: LogSource, text: &str) {
        let s = self.state.lock().unwrap();
        if let Some(c) = s.containers.iter().find(|c| c.info.id == id) {
            log_line(&c.live, source, text);
        }
    }

    /// Every container the service started, in order (removed ones too).
    pub fn containers(&self) -> Vec<FakeContainer> {
        let s = self.state.lock().unwrap();
        s.containers.iter().map(|c| c.info.clone()).collect()
    }

    /// Containers running now (started, not exited, not removed).
    pub fn running_containers(&self) -> Vec<FakeContainer> {
        self.containers()
            .into_iter()
            .filter(|c| c.exit.is_none() && !c.removed)
            .collect()
    }

    /// The grace period of every container stop, in order (Kill All
    /// stops with none).
    pub fn stop_graces(&self) -> Vec<Duration> {
        self.state.lock().unwrap().stop_graces.clone()
    }

    /// Requests the fake Engines received, in order.
    pub fn engine_requests(&self) -> Vec<fake_engine::EngineRequest> {
        self.engine.requests()
    }

    /// End a running container with a last log line.
    fn end(&self, id: &str, source: LogSource, last_line: &str, exit: ContainerExit) {
        let mut s = self.state.lock().unwrap();
        let Some(c) = s.containers.iter_mut().find(|c| c.info.id == id) else {
            return;
        };
        if c.info.exit.is_some() {
            return;
        }
        log_line(&c.live, source, last_line);
        c.info.exit = Some(exit);
        if let Some(server) = c.server.take() {
            server.abort();
        }
        c.live.send_modify(|l| l.exit = Some(exit));
    }

    async fn start(&self, spec: &ContainerSpec) -> Result<StartedContainer, RuntimeError> {
        self.begin(RuntimeCall::StartContainer(spec.name.clone()))?;
        let (id, pid) = {
            let mut s = self.state.lock().unwrap();
            if let Some(e) = &s.start_failure {
                return Err(e.clone());
            }
            if !s.local.contains_key(&spec.image) {
                return Err(RuntimeError::not_found(format!(
                    "{}: image not known",
                    spec.image
                )));
            }
            if s.containers
                .iter()
                .any(|c| !c.info.removed && c.info.spec.name == spec.name)
            {
                return Err(RuntimeError::failed(format!(
                    "the container name \"{}\" is already in use",
                    spec.name
                )));
            }
            s.next_container += 1;
            (
                fake_hex(&format!("container:{}:{}", spec.name, s.next_container)),
                // A stable Host pid for this container's process (18) —
                // fake, but a real enough key for per-process memory.
                900_000 + s.next_container as u32,
            )
        };
        let live = watch::channel(Live::default()).0;
        if spec.port.is_none() {
            return Ok(self.start_job(id, pid, spec, live));
        }
        let (host_port, server) =
            fake_engine::serve(self.engine.clone(), id.clone(), spec, live.clone()).await;
        let crash = {
            let mut s = self.state.lock().unwrap();
            s.containers.push(Running {
                info: FakeContainer {
                    id: id.clone(),
                    spec: spec.clone(),
                    host_port,
                    exit: None,
                    removed: false,
                },
                live,
                server: Some(server),
                pid,
            });
            s.crash_on_start
        };
        if let Some(exit) = crash {
            self.end(
                &id,
                LogSource::Stderr,
                "fake engine: error: failed to load model",
                exit,
            );
        }
        Ok(StartedContainer { id, host_port })
    }

    /// A one-off job: runs its [`FakeJob`] (none registered: exits 0 at
    /// once), prints its lines, waits while jobs are held, then exits.
    fn start_job(
        &self,
        id: String,
        pid: u32,
        spec: &ContainerSpec,
        live: watch::Sender<Live>,
    ) -> StartedContainer {
        let job = {
            let mut s = self.state.lock().unwrap();
            s.containers.push(Running {
                info: FakeContainer {
                    id: id.clone(),
                    spec: spec.clone(),
                    host_port: 0,
                    exit: None,
                    removed: false,
                },
                live: live.clone(),
                server: None,
                pid,
            });
            spec.entrypoint
                .as_ref()
                .and_then(|e| e.first())
                .and_then(|p| s.jobs.get(p).cloned())
        };
        let (lines, code) = job.map_or((vec![], 0), |j| (j.run)(spec));
        for l in &lines {
            log_line(&live, LogSource::Stdout, l);
        }
        let rt = self.clone();
        let job_id = id.clone();
        let job_time = self.state.lock().unwrap().job_time;
        tokio::spawn(async move {
            tokio::time::sleep(job_time).await;
            let mut held = rt.jobs_held.subscribe();
            let _ = held.wait_for(|h| !h).await;
            let exit = ContainerExit {
                code,
                oom_killed: false,
            };
            let mut s = rt.state.lock().unwrap();
            if let Some(c) = s.containers.iter_mut().find(|c| c.info.id == job_id)
                && c.info.exit.is_none()
            {
                c.info.exit = Some(exit);
                c.live.send_modify(|l| l.exit = Some(exit));
            }
        });
        StartedContainer { id, host_port: 0 }
    }

    fn live(&self, id: &str) -> Result<watch::Receiver<Live>, RuntimeError> {
        let s = self.state.lock().unwrap();
        s.containers
            .iter()
            .find(|c| c.info.id == id && !c.info.removed)
            .map(|c| c.live.subscribe())
            .ok_or_else(|| RuntimeError::not_found(format!("no container with ID {id} found")))
    }

    fn begin(&self, call: RuntimeCall) -> Result<(), RuntimeError> {
        let mut s = self.state.lock().unwrap();
        s.calls.push(call);
        match &s.unavailable {
            Some(m) => Err(RuntimeError::unavailable(m.clone())),
            None => Ok(()),
        }
    }

    async fn pull(
        &self,
        reference: &str,
        progress: ProgressFn<'_>,
    ) -> Result<ImageInfo, RuntimeError> {
        self.begin(RuntimeCall::PullImage(reference.to_owned()))?;
        let (image, failure, pace) = {
            let s = self.state.lock().unwrap();
            let image = s.resolve(reference).ok_or_else(|| {
                RuntimeError::not_found(format!("reading manifest {reference}: manifest unknown"))
            })?;
            let failure = s
                .pull_failures
                .get(reference)
                .or_else(|| s.pull_failures.get(without_digest(reference)))
                .or(s.all_pulls_fail.as_ref());
            (image, failure.cloned(), s.pace)
        };
        let steps: u64 = if pace.is_zero() { 2 } else { 10 };
        let total = image.download_bytes();
        let mut done = 0u64;
        let mut first = true;
        for (i, layer) in image.layers.iter().enumerate() {
            let message = format!(
                "Copying blob sha256:{}",
                fake_hex(&format!("{reference}#{i}"))
            );
            for step in 1..=steps {
                if !pace.is_zero() {
                    tokio::time::sleep(pace).await;
                }
                progress(PullProgress {
                    downloaded_bytes: done + layer * step / steps,
                    total_bytes: total,
                    message: Some(message.clone()),
                });
                if first {
                    first = false;
                    let mut rx = self.held.subscribe();
                    let _ = rx.wait_for(|held| !held).await;
                }
                tokio::task::yield_now().await;
            }
            done += layer;
            if let Some(e) = &failure {
                return Err(e.clone());
            }
        }
        let mut s = self.state.lock().unwrap();
        s.local.insert(reference.to_owned(), image.clone());
        Ok(image.info())
    }
}

impl ContainerRuntime for FakeContainerRuntime {
    fn pull_image<'a>(
        &'a self,
        reference: &'a str,
        progress: ProgressFn<'a>,
    ) -> BoxFuture<'a, Result<ImageInfo, RuntimeError>> {
        Box::pin(self.pull(reference, progress))
    }

    fn image<'a>(
        &'a self,
        reference: &'a str,
    ) -> BoxFuture<'a, Result<Option<ImageInfo>, RuntimeError>> {
        Box::pin(async move {
            self.begin(RuntimeCall::InspectImage(reference.to_owned()))?;
            let s = self.state.lock().unwrap();
            Ok(s.local_key(reference)
                .and_then(|k| s.local.get(&k))
                .map(FakeImage::info))
        })
    }

    fn remove_image<'a>(
        &'a self,
        reference: &'a str,
    ) -> BoxFuture<'a, Result<RemovedImage, RuntimeError>> {
        Box::pin(async move {
            self.begin(RuntimeCall::RemoveImage(reference.to_owned()))?;
            let mut s = self.state.lock().unwrap();
            if let Some(e) = &s.remove_failure {
                return Err(e.clone());
            }
            let key = s.local_key(reference).unwrap_or_default();
            match s.local.remove(&key) {
                Some(image) => Ok(RemovedImage {
                    freed_bytes: image.size_bytes,
                }),
                None => Err(RuntimeError::not_found(format!(
                    "{reference}: image not known"
                ))),
            }
        })
    }

    fn start_container<'a>(
        &'a self,
        spec: &'a ContainerSpec,
    ) -> BoxFuture<'a, Result<StartedContainer, RuntimeError>> {
        Box::pin(self.start(spec))
    }

    fn container_logs<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<LogStream, RuntimeError>> {
        Box::pin(async move {
            self.begin(RuntimeCall::ContainerLogs(id.to_owned()))?;
            let rx = self.live(id)?;
            let lines = futures_util::stream::unfold((rx, 0usize), |(mut rx, next)| async move {
                loop {
                    let (line, ended) = {
                        let live = rx.borrow_and_update();
                        (live.lines.get(next).cloned(), live.exit.is_some())
                    };
                    if let Some(line) = line {
                        return Some((line, (rx, next + 1)));
                    }
                    if ended || rx.changed().await.is_err() {
                        return None;
                    }
                }
            });
            Ok(lines.boxed())
        })
    }

    fn wait_container<'a>(
        &'a self,
        id: &'a str,
    ) -> BoxFuture<'a, Result<ContainerExit, RuntimeError>> {
        Box::pin(async move {
            self.begin(RuntimeCall::WaitContainer(id.to_owned()))?;
            let mut rx = self.live(id)?;
            let live = rx
                .wait_for(|l| l.exit.is_some())
                .await
                .map_err(|_| RuntimeError::failed("the container vanished"))?;
            Ok(live.exit.expect("waited for an exit"))
        })
    }

    fn stop_container<'a>(
        &'a self,
        id: &'a str,
        grace: Duration,
    ) -> BoxFuture<'a, Result<(), RuntimeError>> {
        Box::pin(async move {
            self.begin(RuntimeCall::StopContainer(id.to_owned()))?;
            self.state.lock().unwrap().stop_graces.push(grace);
            self.live(id)?;
            self.end(
                id,
                LogSource::Stdout,
                "fake engine: received SIGTERM, shutting down",
                ContainerExit {
                    code: 143,
                    oom_killed: false,
                },
            );
            Ok(())
        })
    }

    fn remove_container<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<(), RuntimeError>> {
        Box::pin(async move {
            self.begin(RuntimeCall::RemoveContainer(id.to_owned()))?;
            self.live(id)?;
            self.end(
                id,
                LogSource::Stdout,
                "fake engine: killed",
                ContainerExit {
                    code: 137,
                    oom_killed: false,
                },
            );
            let mut s = self.state.lock().unwrap();
            if let Some(c) = s.containers.iter_mut().find(|c| c.info.id == id) {
                c.info.removed = true;
            }
            Ok(())
        })
    }

    fn containers_labelled<'a>(
        &'a self,
        key: &'a str,
        value: &'a str,
    ) -> BoxFuture<'a, Result<Vec<String>, RuntimeError>> {
        Box::pin(async move {
            self.begin(RuntimeCall::ListContainers(format!("{key}={value}")))?;
            let s = self.state.lock().unwrap();
            Ok(s.containers
                .iter()
                .filter(|c| !c.info.removed)
                .filter(|c| c.info.spec.labels.get(key).map(String::as_str) == Some(value))
                .map(|c| c.info.id.clone())
                .collect())
        })
    }

    fn container_pids<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<Vec<u32>, RuntimeError>> {
        Box::pin(async move {
            let s = self.state.lock().unwrap();
            s.containers
                .iter()
                .find(|c| !c.info.removed && c.info.id == id)
                .map(|c| Ok(vec![c.pid]))
                .unwrap_or_else(|| {
                    Err(RuntimeError::not_found(format!(
                        "container {id} is not known to this runtime"
                    )))
                })
        })
    }

    fn locked_memory_limit(&self) -> Option<u64> {
        self.state.lock().unwrap().memlock_limit
    }
}

impl State {
    fn remember_digest(&mut self, reference: &str, image: &FakeImage) {
        if !reference.contains('@') {
            self.by_digest
                .insert((repository(reference), image.digest.clone()), image.clone());
        }
    }

    /// What the registry serves for `reference`: the image published under
    /// it, or for `repo[:tag]@digest` the repository's content with that
    /// digest.
    fn resolve(&self, reference: &str) -> Option<FakeImage> {
        if let Some(image) = self.registry.get(reference) {
            return Some(image.clone());
        }
        let (name, digest) = reference.split_once('@')?;
        self.by_digest
            .get(&(repository(name), digest.to_owned()))
            .cloned()
    }

    /// The stored image `reference` names: stored under it, or for
    /// `repo[:tag]@digest` a stored image of the repository with that
    /// digest (as Podman finds a tagged image by its digest too).
    fn local_key(&self, reference: &str) -> Option<String> {
        if self.local.contains_key(reference) {
            return Some(reference.to_owned());
        }
        let (name, digest) = reference.split_once('@')?;
        let repo = repository(name);
        self.local
            .iter()
            .find(|(k, i)| repository(without_digest(k)) == repo && i.digest == digest)
            .map(|(k, _)| k.clone())
    }
}

/// `reference` without its `@sha256:…` part.
fn without_digest(reference: &str) -> &str {
    reference.split_once('@').map_or(reference, |(n, _)| n)
}

/// The repository of `registry/repo[:tag]` (tag dropped; a registry port
/// is not a tag).
fn repository(name: &str) -> String {
    let name = without_digest(name);
    let last = name.rfind('/').map_or(0, |i| i + 1);
    match name[last..].rfind(':') {
        Some(i) => name[..last + i].to_owned(),
        None => name.to_owned(),
    }
}

fn log_line(live: &watch::Sender<Live>, source: LogSource, text: &str) {
    live.send_modify(|l| {
        if l.exit.is_none() {
            l.lines.push(LogLine {
                source,
                text: text.to_owned(),
            })
        }
    });
}

/// 64 deterministic hex digits derived from `seed`.
pub fn fake_hex(seed: &str) -> String {
    (0..4u8)
        .map(|salt| {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            (salt, seed).hash(&mut h);
            format!("{:016x}", h.finish())
        })
        .collect()
}
