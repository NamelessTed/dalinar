//! Container Runtime adapter: the only module that talks to Podman.
//!
//! The outside world (rootless Podman) is reached only through the
//! [`ContainerRuntime`] trait. The real adapter is [`podman::Podman`]; tests
//! use `dalinar_testkit::FakeContainerRuntime`.
//!
//! The trait speaks in images and containers, never in Podman commands or
//! HTTP. Images serve the Engine Installer: pulling with byte progress,
//! looking an image up, removing it. Containers serve the Instance
//! Supervisor: start one from a [`ContainerSpec`] (only the given Devices
//! usable inside, the given mounts, one port published on loopback), follow
//! its log, wait for its exit, stop and remove it.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use futures_util::future::BoxFuture;
use futures_util::stream::BoxStream;

use crate::catalog::manifest::GpuStack;

pub mod podman;

/// A locally stored image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageInfo {
    /// The runtime's image id (hex).
    pub id: String,
    /// Every registry digest the image is known by (`sha256:<hex>`, its
    /// RepoDigests): the index (manifest-list) digest it was pulled by, and
    /// the per-platform manifest's when the registry served that on its
    /// own. A pin names one of these.
    pub digests: Vec<String>,
    /// Disk space the image takes (uncompressed), shared layers included.
    pub size_bytes: u64,
    /// The image's labels (OCI config `Labels`), e.g. the GPU targets an
    /// Engine image declares (28).
    pub labels: BTreeMap<String, String>,
}

/// Pull progress so far, summed over every layer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PullProgress {
    /// Bytes downloaded so far (layers already present count as done).
    pub downloaded_bytes: u64,
    /// Total bytes of the layers the pull has seen so far. It can grow while
    /// the pull discovers more layers.
    pub total_bytes: u64,
    /// The runtime's latest human-readable line, e.g. `Copying blob sha256:…`.
    pub message: Option<String>,
}

/// What removing an image freed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RemovedImage {
    /// Disk space freed: the image's layers no other image uses.
    pub freed_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeErrorKind {
    /// Podman isn't installed or doesn't work for this user.
    Unavailable,
    /// The image doesn't exist (at the registry, or locally).
    NotFound,
    /// Anything else: network failure, registry error, disk full, ...
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeError {
    pub kind: RuntimeErrorKind,
    pub message: String,
}

impl RuntimeError {
    pub fn new(kind: RuntimeErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    pub fn unavailable(message: impl Into<String>) -> Self {
        Self::new(RuntimeErrorKind::Unavailable, message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(RuntimeErrorKind::NotFound, message)
    }

    pub fn failed(message: impl Into<String>) -> Self {
        Self::new(RuntimeErrorKind::Failed, message)
    }
}

impl std::fmt::Display for RuntimeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for RuntimeError {}

/// Everything needed to start one Engine container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerSpec {
    /// Container name, unique on the Host (`dalinar-<instance id>`).
    pub name: String,
    /// A locally stored image (the installed Build's).
    pub image: String,
    /// Overrides the image's entrypoint.
    pub entrypoint: Option<Vec<String>>,
    /// Arguments after the image (or entrypoint).
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    /// The GPUs the container may use. No other Device is reachable inside.
    pub gpu: GpuAccess,
    pub mounts: Vec<Mount>,
    /// The container port the Engine listens on. It is published on
    /// `127.0.0.1` only, on a host port the runtime picks. `None`: a
    /// one-off job that serves nothing (a conversion, 28).
    pub port: Option<u16>,
    /// Labels to find Dalinar's containers again (e.g. after a restart).
    pub labels: BTreeMap<String, String>,
    /// What the Engine Manifest asks of the container beyond the defaults.
    pub options: ContainerOptions,
}

/// Container settings an Engine's upstream run instructions need (28),
/// from the manifest's `[launch.container]`. All off by default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ContainerOptions {
    /// Run an init process as PID 1 (`--init`), so signals reach the
    /// Engine.
    pub init: bool,
    /// No seccomp filter (`--security-opt seccomp=unconfined`), for an
    /// Engine whose syscalls (io_uring, NUMA `mbind`) the default blocks.
    pub unconfined_seccomp: bool,
    /// No limit on locked memory (`--ulimit memlock=-1`), for pinned host
    /// memory pools.
    pub unlimited_memlock: bool,
    /// How long `stop` waits after SIGTERM before killing; `None`: the
    /// runtime's default.
    pub stop_grace: Option<Duration>,
    /// Size of the container's `/dev/shm` (`--shm-size`); `None`: the
    /// runtime's default (64 MB), too small for PyTorch workers sharing
    /// tensors (SPEC-C-4).
    pub shm_size_bytes: Option<u64>,
}

/// GPU passthrough for one container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpuAccess {
    /// Vulkan Builds get exactly the Devices' render nodes. ROCm Builds get
    /// the compute interface (`/dev/kfd`) and every AMD render node (ROCm
    /// finds no GPU otherwise), and see only the Devices, through
    /// `ROCR_VISIBLE_DEVICES` (40). `None`: no GPU at all (a converter run,
    /// 28), so nothing is passed through (STD-11).
    pub stack: Option<GpuStack>,
    /// The Devices, in the Launch Profile's order (Primary Device first).
    /// A ROCm Engine sees them in this order (`ROCm0` is the first).
    pub devices: Vec<GpuDevice>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpuDevice {
    /// The Device id (PCI address).
    pub id: String,
    /// Its render node, e.g. `/dev/dri/renderD128`.
    pub render_node: PathBuf,
    /// The render node's minor (`renderD128` → 128) — the number the KFD
    /// topology also calls this GPU by (`drm_render_minor`). Carried from the
    /// Device Probe so the Container Runtime can look the GPU up without
    /// re-parsing sysfs (51).
    pub render_minor: Option<u32>,
    /// The KFD `unique_id` the Probe read for this Device: the number in
    /// the GPU UUID ROCm reports (`GPU-<16 hex digits>`), the only stable
    /// name for it (43). `None` when the Device has none (the 610M iGPU)
    /// or the topology lists no node for it — never a guess.
    pub unique_id: Option<u64>,
}

/// A host directory bind-mounted into the container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mount {
    pub host_path: PathBuf,
    pub container_path: String,
    pub read_only: bool,
}

/// A container that was created and started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartedContainer {
    pub id: String,
    /// The host port (on `127.0.0.1`) forwarding to [`ContainerSpec::port`]
    /// (0 when it publishes none).
    pub host_port: u16,
}

/// How a container ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContainerExit {
    /// The process's exit code; 137 = SIGKILL, 143 = SIGTERM.
    pub code: i32,
    /// The kernel's OOM killer ended it (system RAM, not VRAM).
    pub oom_killed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LogSource {
    Stdout,
    Stderr,
}

/// One line the container printed (without its newline).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogLine {
    pub source: LogSource,
    pub text: String,
}

/// A container's log from its start, following new lines until it exits.
pub type LogStream = BoxStream<'static, LogLine>;

/// Called with the latest [`PullProgress`] while a pull runs.
pub type ProgressFn<'a> = &'a (dyn Fn(PullProgress) + Send + Sync);

/// Outside-world seam for running Engines in containers.
pub trait ContainerRuntime: Send + Sync + 'static {
    /// Pull `reference` (`registry/repo:tag`, or `registry/repo:tag@sha256:…`
    /// for exactly that content whatever the tag points at now; the tag is
    /// then only a label) from its registry, reporting
    /// progress as bytes arrive, and return the stored image. A failed pull
    /// leaves no image behind under `reference`.
    fn pull_image<'a>(
        &'a self,
        reference: &'a str,
        progress: ProgressFn<'a>,
    ) -> BoxFuture<'a, Result<ImageInfo, RuntimeError>>;

    /// The locally stored image `reference` names, if any.
    fn image<'a>(
        &'a self,
        reference: &'a str,
    ) -> BoxFuture<'a, Result<Option<ImageInfo>, RuntimeError>>;

    /// Remove the local image `reference`. `NotFound` if there is none.
    fn remove_image<'a>(
        &'a self,
        reference: &'a str,
    ) -> BoxFuture<'a, Result<RemovedImage, RuntimeError>>;

    /// Create and start a container. `NotFound` if the image isn't stored
    /// locally (this never pulls).
    fn start_container<'a>(
        &'a self,
        spec: &'a ContainerSpec,
    ) -> BoxFuture<'a, Result<StartedContainer, RuntimeError>>;

    /// The container's log (stdout and stderr) from its start, following
    /// it until the container exits. Call once per container.
    fn container_logs<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<LogStream, RuntimeError>>;

    /// Wait until the container exits (at once if it already has).
    fn wait_container<'a>(
        &'a self,
        id: &'a str,
    ) -> BoxFuture<'a, Result<ContainerExit, RuntimeError>>;

    /// Ask the container to stop (SIGTERM), killing it after `grace`.
    /// Returns once it has stopped. Stopping a stopped container is fine.
    fn stop_container<'a>(
        &'a self,
        id: &'a str,
        grace: Duration,
    ) -> BoxFuture<'a, Result<(), RuntimeError>>;

    /// Remove the container (killing it if it still runs). `NotFound` if
    /// there is none.
    fn remove_container<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<(), RuntimeError>>;

    /// Ids of every container (running or not) labelled `key=value`.
    fn containers_labelled<'a>(
        &'a self,
        key: &'a str,
        value: &'a str,
    ) -> BoxFuture<'a, Result<Vec<String>, RuntimeError>>;

    /// The Host process ids of the processes running inside this container
    /// (`NotFound` if there is no such container). The monitoring task uses
    /// these to ask the Device Probe what an Instance's Engine really
    /// holds on the Devices (18).
    fn container_pids<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<Vec<u32>, RuntimeError>>;

    /// The most locked memory a container can get, in bytes; `None` =
    /// unlimited. Rootless Podman can't go above the service's own hard
    /// limit and quietly caps `--ulimit memlock=-1` at it (SPEC-C-10).
    fn locked_memory_limit(&self) -> Option<u64>;
}

/// The hard limit on locked memory in `/proc/<pid>/limits` text
/// (`Max locked memory  <soft> <hard> bytes`); `None` when unlimited or
/// unreadable (absence is not a cap).
pub fn memlock_hard_limit(limits: &str) -> Option<u64> {
    let line = limits
        .lines()
        .find(|l| l.starts_with("Max locked memory"))?;
    let mut fields = line["Max locked memory".len()..].split_whitespace();
    let _soft = fields.next()?;
    fields.next()?.parse().ok()
}

/// Bytes in the unit a person reads them in (`8 MiB`).
pub fn human_bytes(bytes: u64) -> String {
    const MIB: u64 = 1024 * 1024;
    if bytes >= MIB && bytes.is_multiple_of(MIB) {
        format!("{} MiB", bytes / MIB)
    } else if bytes >= 1024 && bytes.is_multiple_of(1024) {
        format!("{} KiB", bytes / 1024)
    } else {
        format!("{bytes} bytes")
    }
}
