//! The real Container Runtime: rootless Podman through its libpod REST API.
//!
//! Every call goes over a Unix socket. By default the adapter runs its own
//! `podman system service` child on a private socket under
//! `$XDG_RUNTIME_DIR/dalinar/`, so it needs neither `podman.socket` nor any
//! setup beyond Podman itself. The child exits after a few idle minutes and
//! is restarted on the next call. [`Podman::with_socket`] uses an existing
//! socket instead (the user's `podman.socket`, or a test server).
//!
//! REST rather than the CLI because only `POST /libpod/images/pull` with
//! `pullProgress=true` reports pull progress as bytes (research/podman.md §4).
//!
//! Containers (research/podman.md §1–3): a Vulkan Build gets only the
//! chosen Devices' render nodes, never all of `/dev/dri`. A ROCm Build gets
//! `/dev/kfd` and every AMD render node (ROCm finds no GPU unless each GPU
//! in the KFD topology has its node), and `ROCR_VISIBLE_DEVICES` picks the
//! chosen Devices, in order (ticket 40);
//! the user's groups are kept (`keep-groups`) so rootless device access
//! works; mounts are binds; the Engine port is published on `127.0.0.1`
//! only, on a host port Podman picks; logs use `k8s-file` so they outlive
//! journald access.

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use futures_util::StreamExt;
use futures_util::future::BoxFuture;
use serde::Deserialize;
use serde_json::json;
use tokio::io::AsyncReadExt;
use tokio::process::{Child, Command};
use tokio::sync::Mutex;

use super::{
    ContainerExit, ContainerRuntime, ContainerSpec, ImageInfo, LogLine, LogSource, LogStream,
    ProgressFn, PullProgress, RemovedImage, RuntimeError, RuntimeErrorKind, StartedContainer,
};
use crate::catalog::manifest::GpuStack;
use crate::devices::sysfs::{AmdTopology, SysfsDeviceProbe};

/// libpod API version in request paths (Podman 5 and 6 both serve it).
const API: &str = "http://podman/v5.0.0/libpod";

/// The Host's mount table.
const MOUNTINFO: &str = "/proc/self/mountinfo";

/// How long the private service stays up without requests.
const SERVICE_IDLE_SECS: u32 = 300;

/// How long to wait for a freshly started service's socket.
const SERVICE_START_TIMEOUT: Duration = Duration::from_secs(10);

pub struct Podman {
    socket: PathBuf,
    /// `None` when using a given socket; otherwise the private service.
    service: Option<Mutex<Option<Child>>>,
    podman_bin: PathBuf,
    client: reqwest::Client,
    /// The Host's mount table, for the filesystems mounted inside a
    /// read-only bind (SPEC-A-9).
    mountinfo: PathBuf,
    /// The Device Probe the GPU topology is read through (`/` in
    /// production), for the GPUs a ROCm container must see (40). The
    /// adapter asks it the host-wide AMD list once per create; it
    /// parses no sysfs of its own (51).
    probe: SysfsDeviceProbe,
}

impl Default for Podman {
    fn default() -> Self {
        Self::new()
    }
}

impl Podman {
    /// Podman on this Host, through a private `podman system service`
    /// started on first use.
    pub fn new() -> Self {
        let dir = std::env::var_os("XDG_RUNTIME_DIR")
            .filter(|d| !d.is_empty())
            .map(|d| PathBuf::from(d).join("dalinar"))
            .unwrap_or_else(|| std::env::temp_dir().join("dalinar"));
        let socket = dir.join(format!("podman-{}.sock", std::process::id()));
        Self {
            client: client_for(&socket),
            socket,
            service: Some(Mutex::new(None)),
            podman_bin: PathBuf::from("podman"),
            mountinfo: PathBuf::from(MOUNTINFO),
            probe: SysfsDeviceProbe::with_root("/"),
        }
    }

    /// A libpod API server already listening on `socket`.
    pub fn with_socket(socket: impl Into<PathBuf>) -> Self {
        let socket = socket.into();
        Self {
            client: client_for(&socket),
            socket,
            service: None,
            podman_bin: PathBuf::from("podman"),
            mountinfo: PathBuf::from(MOUNTINFO),
            probe: SysfsDeviceProbe::with_root("/"),
        }
    }

    /// Read the mount table from `path` instead of `/proc/self/mountinfo`.
    pub fn with_mountinfo(mut self, path: impl Into<PathBuf>) -> Self {
        self.mountinfo = path.into();
        self
    }

    /// Read the GPU topology from `root/sys/...` instead of `/sys/...`:
    /// this roots the Device Probe the adapter asks for the host-wide
    /// AMD list, so a fake tree (holes in its KFD topology included)
    /// stays the only trigger for what a ROCm start may see (51).
    pub fn with_sysfs_root(mut self, root: impl Into<PathBuf>) -> Self {
        self.probe = SysfsDeviceProbe::with_root(root);
        self
    }

    /// Make sure the private service is running (no-op for a given socket).
    async fn ensure_service(&self, restart: bool) -> Result<(), RuntimeError> {
        let Some(service) = &self.service else {
            return Ok(());
        };
        let mut child = service.lock().await;
        if let Some(c) = child.as_mut() {
            let alive = matches!(c.try_wait(), Ok(None));
            if alive && !restart {
                return Ok(());
            }
            let _ = c.kill().await;
            *child = None;
        }
        if let Some(dir) = self.socket.parent() {
            create_private_dir(dir).map_err(|e| {
                RuntimeError::unavailable(format!(
                    "cannot create {} for the Podman socket: {e}",
                    dir.display()
                ))
            })?;
        }
        let _ = std::fs::remove_file(&self.socket);
        let mut c = Command::new(&self.podman_bin)
            .arg("system")
            .arg("service")
            .arg(format!("--time={SERVICE_IDLE_SECS}"))
            .arg(format!("unix://{}", self.socket.display()))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| match e.kind() {
                std::io::ErrorKind::NotFound => RuntimeError::unavailable(
                    "Podman is not installed (no `podman` on PATH). Dalinar runs every Engine in a Podman container.",
                ),
                _ => RuntimeError::unavailable(format!("cannot start Podman: {e}")),
            })?;
        let deadline = tokio::time::Instant::now() + SERVICE_START_TIMEOUT;
        loop {
            if tokio::net::UnixStream::connect(&self.socket).await.is_ok() {
                break;
            }
            if let Ok(Some(status)) = c.try_wait() {
                let mut err = String::new();
                if let Some(mut stderr) = c.stderr.take() {
                    let _ = stderr.read_to_string(&mut err).await;
                }
                return Err(RuntimeError::unavailable(format!(
                    "Podman doesn't work for this user ({status}): {}",
                    err.trim()
                )));
            }
            if tokio::time::Instant::now() >= deadline {
                let _ = c.kill().await;
                return Err(RuntimeError::unavailable(
                    "Podman's API service didn't start within 10 s",
                ));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        *child = Some(c);
        Ok(())
    }

    /// Send a request, (re)starting the private service if needed. A
    /// request that can't connect restarts the service and is retried once
    /// (the service may have just timed out).
    async fn send(
        &self,
        build: impl Fn(&reqwest::Client) -> reqwest::RequestBuilder,
    ) -> Result<reqwest::Response, RuntimeError> {
        self.ensure_service(false).await?;
        match build(&self.client).send().await {
            Ok(r) => Ok(r),
            Err(e) if e.is_connect() && self.service.is_some() => {
                self.ensure_service(true).await?;
                build(&self.client).send().await.map_err(transport_error)
            }
            Err(e) => Err(transport_error(e)),
        }
    }

    async fn inspect(&self, reference: &str) -> Result<Option<ImageInfo>, RuntimeError> {
        let resp = self
            .send(|c| c.get(format!("{API}/images/{reference}/json")))
            .await?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let image: InspectReply = json_reply(resp).await?;
        // The digests the registry knows the image by. `Digest` is left
        // out: for a multi-arch image it is the platform manifest Podman
        // picked, never what a tag (or a pin) names, and RepoDigests lists
        // it anyway when the registry served it on its own.
        let mut digests: Vec<String> = Vec::new();
        for d in image
            .repo_digests
            .iter()
            .filter_map(|r| r.split_once('@').map(|(_, d)| d.to_owned()))
        {
            if !d.is_empty() && !digests.contains(&d) {
                digests.push(d);
            }
        }
        Ok(Some(ImageInfo {
            id: image.id,
            digests,
            size_bytes: image.size.max(0) as u64,
            labels: image.labels.unwrap_or_default(),
        }))
    }

    async fn pull(
        &self,
        reference: &str,
        progress: ProgressFn<'_>,
    ) -> Result<ImageInfo, RuntimeError> {
        let resp = self
            .send(|c| {
                c.post(format!(
                    "{API}/images/pull?reference={}&pullProgress=true",
                    query_escape(reference)
                ))
            })
            .await?;
        let resp = ok_or_error(resp).await?;

        let mut tracker = PullTracker::default();
        let mut body = resp.bytes_stream();
        let mut buf: Vec<u8> = Vec::new();
        let mut pulled: Option<String> = None;
        loop {
            let chunk = match body.next().await {
                Some(Ok(c)) => c,
                Some(Err(e)) => {
                    return Err(RuntimeError::failed(format!(
                        "the pull was interrupted: {e}"
                    )));
                }
                None => break,
            };
            buf.extend_from_slice(&chunk);
            while let Some(nl) = buf.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = buf.drain(..=nl).collect();
                let line = String::from_utf8_lossy(&line);
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                let Ok(report) = serde_json::from_str::<PullReport>(line) else {
                    tracing::debug!("unparsed pull report: {line}");
                    continue;
                };
                if let Some(e) = report.error.filter(|e| !e.is_empty()) {
                    return Err(pull_error(e));
                }
                if report.status.as_deref() == Some("success") {
                    pulled = report.id.or(Some(String::new()));
                }
                if tracker.update(report.stream, report.pull_progress) {
                    progress(tracker.progress());
                }
            }
        }
        if pulled.is_none() {
            return Err(RuntimeError::failed(
                "the pull ended before Podman reported success",
            ));
        }
        self.inspect(reference).await?.ok_or_else(|| {
            RuntimeError::failed(format!("Podman pulled {reference} but can't find it"))
        })
    }

    async fn remove_img(&self, reference: &str) -> Result<RemovedImage, RuntimeError> {
        // Unique sizes before removal: what deleting each image frees.
        let df: DfReply = json_reply(self.send(|c| c.get(format!("{API}/system/df"))).await?)
            .await
            .unwrap_or_default();
        let resp = self
            .send(|c| c.delete(format!("{API}/images/{reference}")))
            .await?;
        let reply: RemoveReply = json_reply(resp).await?;
        if let Some(e) = reply.errors.first() {
            let message = match e {
                serde_json::Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            return Err(RuntimeError::failed(message));
        }
        let freed_bytes = reply
            .deleted
            .iter()
            .filter_map(|id| df.images.iter().find(|i| &i.image_id == id))
            .map(|i| i.unique_size.max(0) as u64)
            .sum();
        Ok(RemovedImage { freed_bytes })
    }

    async fn create_and_start(
        &self,
        spec: &ContainerSpec,
    ) -> Result<StartedContainer, RuntimeError> {
        let mounts = std::fs::read_to_string(&self.mountinfo).unwrap_or_default();
        // One host-wide read per create, through the Probe (51): ROCr
        // walks the Host's KFD topology at container start, so the list
        // must match it then, never a capture frozen earlier.
        let access = devices_and_env(spec, &self.probe.amd_topology())?;
        let body = create_body(spec, &mounts, &access);
        let resp = self
            .send(|c| c.post(format!("{API}/containers/create")).json(&body))
            .await?;
        let created: CreateReply = json_reply(resp).await.map_err(|e| match e.kind {
            RuntimeErrorKind::NotFound => RuntimeError::not_found(format!(
                "image {} is not stored locally: {}",
                spec.image, e.message
            )),
            _ => e,
        })?;
        let id = created.id;
        let started = async {
            let resp = self
                .send(|c| c.post(format!("{API}/containers/{id}/start")))
                .await?;
            ok_or_error(resp).await?;
            let info: ContainerInspect = json_reply(
                self.send(|c| c.get(format!("{API}/containers/{id}/json")))
                    .await?,
            )
            .await?;
            let Some(port) = spec.port else {
                return Ok(0);
            };
            info.host_port(port).ok_or_else(|| {
                RuntimeError::failed(format!(
                    "Podman published no host port for container port {port}"
                ))
            })
        }
        .await;
        match started {
            Ok(host_port) => Ok(StartedContainer { id, host_port }),
            Err(e) => {
                // Never leave a half-started container behind.
                let _ = self.remove(&id).await;
                Err(e)
            }
        }
    }

    async fn logs(&self, id: &str) -> Result<LogStream, RuntimeError> {
        let resp = self
            .send(|c| {
                c.get(format!(
                    "{API}/containers/{id}/logs?follow=true&stdout=true&stderr=true"
                ))
            })
            .await?;
        let resp = ok_or_error(resp).await?;
        let state = (resp.bytes_stream().boxed(), LogDecoder::default(), false);
        let lines =
            futures_util::stream::unfold(state, |(mut body, mut dec, mut done)| async move {
                loop {
                    if let Some(line) = dec.ready.pop_front() {
                        return Some((line, (body, dec, done)));
                    }
                    if done {
                        return None;
                    }
                    match body.next().await {
                        Some(Ok(chunk)) => dec.push(&chunk),
                        Some(Err(e)) => {
                            tracing::debug!("container log stream ended: {e}");
                            dec.finish();
                            done = true;
                        }
                        None => {
                            dec.finish();
                            done = true;
                        }
                    }
                }
            });
        Ok(lines.boxed())
    }

    async fn wait(&self, id: &str) -> Result<ContainerExit, RuntimeError> {
        // A long wait can outlive the private service (or a hiccup); the
        // container itself keeps running under conmon, so ask again.
        let mut attempt = 0;
        let code = loop {
            attempt += 1;
            let result = async {
                let resp = self
                    .send(|c| {
                        c.post(format!(
                            "{API}/containers/{id}/wait?condition=stopped&condition=exited"
                        ))
                    })
                    .await?;
                let resp = ok_or_error(resp).await?;
                let text = resp.text().await.map_err(transport_error)?;
                text.trim().parse::<i32>().map_err(|_| {
                    RuntimeError::failed(format!("unexpected wait reply from Podman: {text}"))
                })
            }
            .await;
            match result {
                Ok(code) => break code,
                Err(e) if e.kind != RuntimeErrorKind::NotFound && attempt < 3 => {
                    tracing::debug!("waiting for container {id} failed ({e}); retrying");
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
                Err(e) => return Err(e),
            }
        };
        let oom_killed = match self
            .send(|c| c.get(format!("{API}/containers/{id}/json")))
            .await
        {
            Ok(resp) => json_reply::<ContainerInspect>(resp)
                .await
                .map(|i| i.state.oom_killed)
                .unwrap_or(false),
            Err(_) => false,
        };
        Ok(ContainerExit { code, oom_killed })
    }

    async fn stop(&self, id: &str, grace: Duration) -> Result<(), RuntimeError> {
        // 0 = SIGKILL at once (Kill All); a sub-second grace rounds up.
        let secs = if grace.is_zero() {
            0
        } else {
            grace.as_secs().max(1)
        };
        let resp = self
            .send(|c| c.post(format!("{API}/containers/{id}/stop?timeout={secs}")))
            .await?;
        if resp.status() == reqwest::StatusCode::NOT_MODIFIED {
            return Ok(()); // already stopped
        }
        ok_or_error(resp).await.map(|_| ())
    }

    async fn remove(&self, id: &str) -> Result<(), RuntimeError> {
        let resp = self
            .send(|c| c.delete(format!("{API}/containers/{id}?force=true&v=true")))
            .await?;
        ok_or_error(resp).await.map(|_| ())
    }

    async fn labelled(&self, key: &str, value: &str) -> Result<Vec<String>, RuntimeError> {
        let filters = json!({ "label": [format!("{key}={value}")] }).to_string();
        let resp = self
            .send(|c| {
                c.get(format!(
                    "{API}/containers/json?all=true&filters={}",
                    query_escape(&filters)
                ))
            })
            .await?;
        let list: Vec<ContainerListEntry> = json_reply(resp).await?;
        Ok(list.into_iter().map(|c| c.id).collect())
    }
}

/// The device nodes and the whole environment one container gets, as the
/// create body needs them: every `spec.env` entry plus the GPU runtime's
/// variables, and the chosen Devices' node paths. It is not GPU-only: the
/// Engine's own environment (`spec.env`) passes through it untouched, so
/// the name says what it carries rather than what is special about it.
struct DevicesAndEnv {
    devices: Vec<PathBuf>,
    env: BTreeMap<String, String>,
}

/// What `spec`'s GPUs need. Vulkan: exactly the chosen render nodes. ROCm:
/// ROCr walks every GPU in the KFD topology and fails ("no ROCm-capable
/// device is detected") if one has no render node in the container, so
/// it gets every AMD render node plus `/dev/kfd`, and
/// `ROCR_VISIBLE_DEVICES` lists the chosen Devices in their order (ROCr
/// numbers them in that order: `ROCm0` is the first). Each is named by its
/// GPU UUID, never an index (43): a Device whose KFD node has no
/// `unique_id` is refused. The list is always set for ROCm — empty when
/// nothing is chosen — so an Engine's "all visible GPUs" never takes an
/// unchosen one. `host_wide` is the Device Probe's host-wide AMD read
/// (`AmdTopology`, 51): the adapter parses no sysfs for itself, and
/// `host_wide.gpus` — not the spec's carried fields — decides who is
/// refused, keeping the refusals' trigger on the sysfs side.
fn devices_and_env(
    spec: &ContainerSpec,
    host_wide: &AmdTopology,
) -> Result<DevicesAndEnv, RuntimeError> {
    let chosen: Vec<PathBuf> = spec
        .gpu
        .devices
        .iter()
        .map(|d| d.render_node.clone())
        .collect();
    let mut env = spec.env.clone();
    if spec.gpu.stack != Some(GpuStack::Rocm) {
        return Ok(DevicesAndEnv {
            devices: chosen,
            env,
        });
    }
    if chosen.is_empty() {
        // No Device chosen: an empty list hides every GPU, so there is no
        // ROCm start with the variable unset (43) and an Engine's "every
        // visible GPU" can't take an unchosen one.
        env.insert("ROCR_VISIBLE_DEVICES".into(), String::new());
        return Ok(DevicesAndEnv {
            devices: vec!["/dev/kfd".into()],
            env,
        });
    }
    // The identity ROCm names a GPU by comes from the Probe's read,
    // joined by the carried render minor (51): a hole in the Host's
    // topology is what refuses the start, never a spec field.
    let mut visible = Vec::new();
    for d in &spec.gpu.devices {
        let gpu = d
            .render_minor
            .and_then(|m| {
                host_wide
                    .gpus
                    .iter()
                    .position(|g| g.render_minor == Some(m))
            })
            .ok_or_else(|| {
                RuntimeError::failed(format!(
                    "ROCm can't use Device {} ({}): the Host's KFD topology \
                     (/sys/class/kfd) lists no GPU with that render node",
                    d.id,
                    d.render_node.display()
                ))
            })?;
        // The UUID ROCm reports (`GPU-<unique_id as hex>`). A GPU with no
        // KFD `unique_id` (the 610M iGPU) has no stable name, and an index
        // would shift (43), so it can't be a ROCm target.
        let Some(id) = host_wide.gpus[gpu].unique_id else {
            return Err(RuntimeError::failed(format!(
                "ROCm can't use Device {} ({}): the Host's KFD topology \
                 (/sys/class/kfd) gives it no unique_id, so there is no \
                 stable way to make only that GPU visible (an index would \
                 shift when a GPU is hidden). Integrated GPUs have none; \
                 pick a discrete AMD Device, or use the Vulkan Build.",
                d.id,
                d.render_node.display()
            )));
        };
        visible.push(format!("GPU-{id:016x}"));
    }
    let mut devices = chosen;
    // ARCHITECTURE "ROCm Devices (40)": the chosen ones first, then
    // every AMD render node the Probe saw, by minor.
    for minor in &host_wide.amd_minors {
        let node = PathBuf::from(format!("/dev/dri/renderD{minor}"));
        if !devices.contains(&node) {
            devices.push(node);
        }
    }
    devices.push("/dev/kfd".into());
    env.insert("ROCR_VISIBLE_DEVICES".into(), visible.join(","));
    Ok(DevicesAndEnv { devices, env })
}

/// The libpod `SpecGenerator` for `POST /libpod/containers/create`.
/// `mountinfo` is the Host's mount table (`/proc/self/mountinfo`).
fn create_body(spec: &ContainerSpec, mountinfo: &str, access: &DevicesAndEnv) -> serde_json::Value {
    let devices: Vec<serde_json::Value> = access
        .devices
        .iter()
        .map(|d| json!({ "path": d }))
        .collect();
    let bind = |source: &Path, destination: &Path, mode: &str| {
        json!({
            "type": "bind",
            "source": source,
            "destination": destination,
            "options": [mode, "rbind"],
        })
    };
    let mut mounts: Vec<serde_json::Value> = Vec::new();
    for m in &spec.mounts {
        let mode = if m.read_only { "ro" } else { "rw" };
        let container_path = Path::new(&m.container_path);
        mounts.push(bind(&m.host_path, container_path, mode));
        // `ro` on a recursive bind covers only its top mount, and Podman
        // refuses crun's `rro`: every filesystem mounted below a read-only
        // mount gets its own read-only bind (SPEC-A-9, spec 40).
        if m.read_only {
            for sub in mounted_below(mountinfo, &m.host_path) {
                let rel = sub.strip_prefix(&m.host_path).unwrap_or(&sub);
                mounts.push(bind(&sub, &container_path.join(rel), "ro"));
            }
        }
    }
    let mut body = json!({
        "name": spec.name,
        "image": spec.image,
        "command": spec.args,
        "env": access.env,
        "labels": spec.labels,
        // `--group-add keep-groups`: rootless device access through the
        // user's video/render groups (crun).
        "annotations": { "run.oci.keep_original_groups": "1" },
        "devices": devices,
        "mounts": mounts,
        "log_configuration": { "driver": "k8s-file" },
        "stop_timeout": spec.options.stop_grace.map_or(10, |g| g.as_secs().max(1)),
    });
    if let Some(port) = spec.port {
        body["portmappings"] = json!([{
            "host_ip": "127.0.0.1",
            "container_port": port,
            "protocol": "tcp",
        }]);
    }
    if let Some(ep) = &spec.entrypoint {
        body["entrypoint"] = json!(ep);
    }
    let o = &spec.options;
    if o.init {
        body["init"] = json!(true);
    }
    if o.unconfined_seccomp {
        body["seccomp_profile_path"] = json!("unconfined");
    }
    if let Some(bytes) = o.shm_size_bytes {
        // `--shm-size`.
        body["shm_size"] = json!(bytes);
    }
    if o.unlimited_memlock {
        // `--ulimit memlock=-1`. The type is Podman's short name: it adds
        // the `RLIMIT_` prefix itself, and runc refuses a doubled
        // `RLIMIT_RLIMIT_MEMLOCK`. -1 is the largest rlimit (unlimited).
        body["r_limits"] = json!([{ "type": "memlock", "hard": u64::MAX, "soft": u64::MAX }]);
    }
    body
}

/// Splits libpod's log stream into lines. Without a TTY it is Docker's
/// multiplexed format: 8-byte frame headers (`[source, 0, 0, 0, len BE]`)
/// before each chunk. A stream that doesn't start like that is read raw.
#[derive(Default)]
struct LogDecoder {
    buf: Vec<u8>,
    raw: Option<bool>,
    partial: BTreeMap<u8, Vec<u8>>,
    ready: VecDeque<LogLine>,
}

impl LogDecoder {
    fn push(&mut self, chunk: &[u8]) {
        self.buf.extend_from_slice(chunk);
        if self.raw.is_none() && self.buf.len() >= 8 {
            let b = &self.buf;
            self.raw = Some(!(b[0] <= 2 && b[1] == 0 && b[2] == 0 && b[3] == 0));
        }
        match self.raw {
            None => {}
            Some(true) => {
                let data = std::mem::take(&mut self.buf);
                self.text(1, &data);
            }
            Some(false) => {
                while self.buf.len() >= 8 {
                    let len =
                        u32::from_be_bytes([self.buf[4], self.buf[5], self.buf[6], self.buf[7]])
                            as usize;
                    if self.buf.len() < 8 + len {
                        break;
                    }
                    let source = self.buf[0];
                    let frame: Vec<u8> = self.buf.drain(..8 + len).skip(8).collect();
                    self.text(source, &frame);
                }
            }
        }
    }

    fn text(&mut self, source: u8, data: &[u8]) {
        let pending = self.partial.entry(source).or_default();
        pending.extend_from_slice(data);
        while let Some(nl) = pending.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = pending.drain(..=nl).collect();
            let text = String::from_utf8_lossy(&line[..line.len() - 1])
                .trim_end_matches('\r')
                .to_owned();
            self.ready.push_back(LogLine {
                source: log_source(source),
                text,
            });
        }
    }

    /// The stream ended: flush unterminated lines.
    fn finish(&mut self) {
        if self.raw.is_none() && !self.buf.is_empty() {
            let data = std::mem::take(&mut self.buf);
            self.text(1, &data);
        }
        for (source, rest) in std::mem::take(&mut self.partial) {
            if !rest.is_empty() {
                self.ready.push_back(LogLine {
                    source: log_source(source),
                    text: String::from_utf8_lossy(&rest).into_owned(),
                });
            }
        }
    }
}

fn log_source(source: u8) -> LogSource {
    if source == 2 {
        LogSource::Stderr
    } else {
        LogSource::Stdout
    }
}

impl Drop for Podman {
    /// The private service dies with us (`kill_on_drop`); tidy its socket.
    fn drop(&mut self) {
        if self.service.is_some() {
            let _ = std::fs::remove_file(&self.socket);
        }
    }
}

impl ContainerRuntime for Podman {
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
        Box::pin(self.inspect(reference))
    }

    fn remove_image<'a>(
        &'a self,
        reference: &'a str,
    ) -> BoxFuture<'a, Result<RemovedImage, RuntimeError>> {
        Box::pin(self.remove_img(reference))
    }

    fn start_container<'a>(
        &'a self,
        spec: &'a ContainerSpec,
    ) -> BoxFuture<'a, Result<StartedContainer, RuntimeError>> {
        Box::pin(self.create_and_start(spec))
    }

    fn container_logs<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<LogStream, RuntimeError>> {
        Box::pin(self.logs(id))
    }

    fn wait_container<'a>(
        &'a self,
        id: &'a str,
    ) -> BoxFuture<'a, Result<ContainerExit, RuntimeError>> {
        Box::pin(self.wait(id))
    }

    fn stop_container<'a>(
        &'a self,
        id: &'a str,
        grace: Duration,
    ) -> BoxFuture<'a, Result<(), RuntimeError>> {
        Box::pin(self.stop(id, grace))
    }

    fn remove_container<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<(), RuntimeError>> {
        Box::pin(self.remove(id))
    }

    fn containers_labelled<'a>(
        &'a self,
        key: &'a str,
        value: &'a str,
    ) -> BoxFuture<'a, Result<Vec<String>, RuntimeError>> {
        Box::pin(self.labelled(key, value))
    }

    fn container_pids<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<Vec<u32>, RuntimeError>> {
        Box::pin(async move {
            let resp = self
                .send(|c| c.get(format!("{API}/containers/{id}/json")))
                .await?;
            let info: ContainerInspect = json_reply(resp).await?;
            // `Pid` is 0 while the container is not running: no process,
            // which is the truth rather than an error.
            Ok(if info.state.pid > 0 {
                vec![info.state.pid as u32]
            } else {
                Vec::new()
            })
        })
    }

    fn locked_memory_limit(&self) -> Option<u64> {
        // The Podman service is this process's child, so it has its limits.
        super::memlock_hard_limit(&std::fs::read_to_string("/proc/self/limits").unwrap_or_default())
    }
}

fn client_for(socket: &Path) -> reqwest::Client {
    reqwest::Client::builder()
        .unix_socket(socket)
        .build()
        .expect("HTTP client over a Unix socket")
}

/// Percent-encode a query value (everything but unreserved characters).
fn query_escape(v: &str) -> String {
    v.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
}

fn transport_error(e: reqwest::Error) -> RuntimeError {
    if e.is_connect() {
        RuntimeError::unavailable(format!("cannot reach Podman's API: {e}"))
    } else {
        RuntimeError::failed(format!("talking to Podman failed: {e}"))
    }
}

/// libpod's error body: `{"cause", "message", "response"}`.
#[derive(Deserialize)]
struct ErrorReply {
    #[serde(default)]
    message: String,
}

async fn ok_or_error(resp: reqwest::Response) -> Result<reqwest::Response, RuntimeError> {
    let status = resp.status();
    if status.is_success() {
        return Ok(resp);
    }
    let body = resp.text().await.unwrap_or_default();
    let message = serde_json::from_str::<ErrorReply>(&body)
        .map(|e| e.message)
        .ok()
        .filter(|m| !m.is_empty())
        .unwrap_or_else(|| format!("Podman answered {status}: {}", body.trim()));
    let kind = match status {
        reqwest::StatusCode::NOT_FOUND => RuntimeErrorKind::NotFound,
        _ => RuntimeErrorKind::Failed,
    };
    Err(RuntimeError::new(kind, message))
}

async fn json_reply<T: for<'de> Deserialize<'de>>(
    resp: reqwest::Response,
) -> Result<T, RuntimeError> {
    let resp = ok_or_error(resp).await?;
    let body = resp.text().await.map_err(transport_error)?;
    serde_json::from_str(&body)
        .map_err(|e| RuntimeError::failed(format!("unexpected reply from Podman ({e}): {body}")))
}

/// An error reported inside the pull stream.
fn pull_error(message: String) -> RuntimeError {
    let lower = message.to_lowercase();
    let not_found = ["manifest unknown", "not found", "name unknown"]
        .iter()
        .any(|p| lower.contains(p));
    let kind = if not_found {
        RuntimeErrorKind::NotFound
    } else {
        RuntimeErrorKind::Failed
    };
    RuntimeError::new(kind, message)
}

/// One line of the pull stream (`ImagePullReport`).
#[derive(Deserialize)]
struct PullReport {
    status: Option<String>,
    stream: Option<String>,
    error: Option<String>,
    id: Option<String>,
    #[serde(rename = "pullProgress")]
    pull_progress: Option<BlobProgress>,
}

#[derive(Deserialize)]
struct BlobProgress {
    status: Option<String>,
    current: Option<i64>,
    total: Option<i64>,
    #[serde(rename = "progressComponentID")]
    component: Option<String>,
}

/// Sums per-blob progress into one [`PullProgress`].
#[derive(Default)]
struct PullTracker {
    /// blob id → (current, total)
    blobs: BTreeMap<String, (u64, u64)>,
    message: Option<String>,
}

impl PullTracker {
    /// Fold one report in; true if anything changed.
    fn update(&mut self, stream: Option<String>, blob: Option<BlobProgress>) -> bool {
        let mut changed = false;
        if let Some(s) = stream.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
            // libpod repeats these two on every blob event; keep the
            // more useful "Copying blob …" line.
            && !matches!(s.as_str(), "Starting to pull artifact" | "Artifact pulled successfully")
        {
            changed |= self.message.as_ref() != Some(&s);
            self.message = Some(s);
        }
        if let Some(b) = blob {
            let id = b.component.unwrap_or_default();
            let total = b.total.unwrap_or(0).max(0) as u64;
            let current = match b.status.as_deref() {
                Some("success") | Some("skipped") => {
                    total.max(b.current.unwrap_or(0).max(0) as u64)
                }
                _ => b.current.unwrap_or(0).max(0) as u64,
            };
            let entry = self.blobs.entry(id).or_default();
            let new = (current.max(entry.0), total.max(entry.1));
            changed |= *entry != new;
            *entry = new;
        }
        changed
    }

    fn progress(&self) -> PullProgress {
        PullProgress {
            downloaded_bytes: self.blobs.values().map(|(c, t)| (*c).min(*t)).sum(),
            total_bytes: self.blobs.values().map(|(_, t)| *t).sum(),
            message: self.message.clone(),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct InspectReply {
    id: String,
    /// `repo@sha256:…` for every manifest the image was pulled by.
    #[serde(default)]
    repo_digests: Vec<String>,
    #[serde(default)]
    size: i64,
    /// `null` for an image without labels.
    #[serde(default)]
    labels: Option<BTreeMap<String, String>>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "PascalCase")]
struct DfReply {
    #[serde(default)]
    images: Vec<DfImage>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct DfImage {
    #[serde(rename = "ImageID")]
    image_id: String,
    #[serde(default)]
    unique_size: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RemoveReply {
    #[serde(default)]
    deleted: Vec<String>,
    /// Go `error` values; their JSON shape varies, so keep them raw.
    #[serde(default)]
    errors: Vec<serde_json::Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct CreateReply {
    id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ContainerListEntry {
    id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ContainerInspect {
    #[serde(default)]
    state: ContainerState,
    #[serde(default)]
    network_settings: NetworkSettings,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "PascalCase")]
struct ContainerState {
    #[serde(default, rename = "OOMKilled")]
    oom_killed: bool,
    /// The container's main process, as a Host pid (0 while not running).
    #[serde(default, rename = "Pid")]
    pid: i64,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "PascalCase")]
struct NetworkSettings {
    /// `"8080/tcp" -> [{"HostIp", "HostPort"}]`
    #[serde(default)]
    ports: BTreeMap<String, Option<Vec<PortBinding>>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct PortBinding {
    #[serde(default)]
    host_port: String,
}

impl ContainerInspect {
    fn host_port(&self, container_port: u16) -> Option<u16> {
        self.network_settings
            .ports
            .get(&format!("{container_port}/tcp"))?
            .as_ref()?
            .iter()
            .find_map(|b| b.host_port.parse().ok())
    }
}

/// The mount points strictly below `root` in a `/proc/self/mountinfo` text,
/// parents before children. Field 5 is the mount point, with spaces, tabs,
/// newlines and backslashes octal-escaped (`\040`).
fn mounted_below(mountinfo: &str, root: &Path) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = mountinfo
        .lines()
        .filter_map(|line| line.split(' ').nth(4))
        .map(|field| PathBuf::from(unescape_mount_path(field)))
        .filter(|p| p != root && p.starts_with(root))
        .collect();
    found.sort();
    found.dedup();
    found
}

fn unescape_mount_path(field: &str) -> String {
    let bytes = field.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let octal = bytes
            .get(i + 1..i + 4)
            .filter(|d| bytes[i] == b'\\' && d.iter().all(|c| (b'0'..=b'7').contains(c)));
        match octal {
            Some(d) => {
                out.push((d[0] - b'0') * 64 + (d[1] - b'0') * 8 + (d[2] - b'0'));
                i += 4;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}
