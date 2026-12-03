//! Instance Supervisor: starts Instances from Launch Profiles, watches
//! them, and stops them.
//!
//! Starting asks the Engine Manifest to render the launch command
//! (`catalog::launch`) and the Container Runtime to start a container that
//! gets only the Profile's Devices and the Model Library mounted read-only
//! at `/models`. The Engine port is published on `127.0.0.1` (the
//! Instance's *direct port*). Lifecycle:
//!
//! ```text
//! starting ──health check passes──▶ ready ──stop──▶ stopping ──▶ stopped
//!  ▲  │                               │
//!  │  └──exit / start failure / health timeout──┐
//!  │                                            ▼
//!  │                 Profile not autostart: crashed
//!  │                 autostart, restarts left: restarting ──delay──┐
//!  │                 autostart, none left:     failed              │
//!  └───────────────────────────────────────────────────────────────┘
//! ```
//!
//! `starting` becomes `ready` only once the manifest's health check answers
//! its expected status. An unexpected exit or a failed start is a crash,
//! with a reason (`crash.rs`) and the last log lines in `error`.
//!
//! Restart policy (decided at each crash from the Launch Profile's
//! `autostart` flag, so switching it off stops the restarts): an Instance
//! of a manual Profile stays `crashed`. An autostart one is `restarting`
//! for `ServiceConfig::instance_restart_delays[n]` (growing), then the same
//! Instance starts a new container, up to `delays.len()` (3) times; the
//! next crash leaves it `failed`. Serving for `instance_stable_after`
//! resets the count, so it never loops forever but survives rare crashes.
//! Stop (and Kill All) works in every active state, including during the
//! restart delay. Autostart Profiles are started by [`Supervisor::start_autostart`]
//! when the service starts; Kill All ([`Supervisor::kill_all`]) stops every
//! active Instance without the SIGTERM grace period.
//!
//! Each Instance's log is captured from the container's start into a ring
//! buffer (`GET /api/instances/{id}/log`) and pushed live on the
//! `instance_log` topic. Instance state is the `instances` state topic.
//!
//! Containers are labelled with this service's data dir, so on startup the
//! Supervisor removes containers a previous run of the same service left
//! behind (Instances never outlive the service that owns them). A marker
//! file `<data_dir>/instances/may-have-containers`, written before the first
//! container starts, keeps a service that never ran an Instance from
//! talking to Podman at startup.

mod crash;
pub mod engine_http;
mod log;
pub mod metrics_history;
pub mod view;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::StreamExt;
use tokio::sync::{Notify, watch};

use crate::catalog::Catalog;
use crate::catalog::launch::{self, LaunchInputs};
use crate::catalog::manifest::{HealthCheck, LogMarker};

/// What the Instance's task watches the Engine with, from its manifest.
struct Watch {
    health: HealthCheck,
    /// Log wording that means the Engine ran out of VRAM (STD-1).
    vram_oom_markers: Vec<LogMarker>,
    /// Log lines that say why the Engine stopped (38).
    error_markers: Vec<LogMarker>,
}
use crate::config::ServiceConfig;
use crate::containers::{
    ContainerExit, ContainerOptions, ContainerRuntime, ContainerSpec, GpuAccess, GpuDevice,
    LogStream, Mount, RuntimeError,
};
use crate::devices::DeviceProbe;
use crate::events::EventBus;
use crate::installer::Installer;
use crate::library::Library;
use crate::placement;
use crate::profiles::{Profiles, now_secs, short_random_hex};
use log::LogBuffer;
use metrics_history::{MetricSample, MetricsHistory, MetricsHistoryView};
use view::{
    ExitView, InstanceFailure, InstanceState, InstanceView, InstancesView, LogView, TestPromptReply,
};

/// Event-bus topic carrying the current [`InstancesView`].
pub const INSTANCES_TOPIC: &str = "instances";
/// One-off events: new log lines of one Instance ([`LogView`]).
pub const INSTANCE_LOG_TOPIC: &str = "instance_log";

/// Where the Model Library is mounted (read-only) in every container.
pub const MODELS_DIR: &str = "/models";

/// Container labels.
pub const OWNER_LABEL: &str = "dalinar.owner";
pub const INSTANCE_LABEL: &str = "dalinar.instance";
pub const PROFILE_LABEL: &str = "dalinar.launch_profile";

/// How long an Engine gets to exit after SIGTERM before it's killed.
const STOP_GRACE: Duration = Duration::from_secs(10);
/// Log lines in a crash report.
const LOG_TAIL_LINES: usize = 20;

/// Why an Instance request was refused.
#[derive(Debug)]
pub enum InstanceError {
    ProfileNotFound,
    /// The Profile already has a starting/ready/stopping Instance.
    AlreadyRunning(String),
    /// The Profile can't launch right now (`code` is for the API).
    CantLaunch {
        code: &'static str,
        message: String,
    },
    NotFound,
    /// Dismiss: it is still active.
    Active(InstanceState),
    /// Stop: it has already ended.
    NotRunning(InstanceState),
    /// Test prompt: it isn't ready.
    NotReady(InstanceState),
}

fn cant(code: &'static str, message: impl Into<String>) -> InstanceError {
    InstanceError::CantLaunch {
        code,
        message: message.into(),
    }
}

#[derive(Clone)]
pub struct Supervisor {
    inner: Arc<Inner>,
}

struct Inner {
    runtime: Arc<dyn ContainerRuntime>,
    catalog: Arc<Catalog>,
    installer: Installer,
    library: Library,
    profiles: Profiles,
    device_probe: Arc<dyn DeviceProbe>,
    events: EventBus,
    /// Value of [`OWNER_LABEL`]: this service's data dir.
    owner: String,
    /// Exists once this service (in any run) may have started a container.
    marker: PathBuf,
    /// `<data_dir>/engine-state`: each Engine's own state folder
    /// (`launch.container.state_dir`, SPEC-C-6) is `<engine id>` in it.
    engine_state: PathBuf,
    /// Set once leftovers from a previous run are gone; containers start
    /// only after that, so the cleanup never removes a new Instance.
    cleaned: watch::Sender<bool>,
    instances: Mutex<Vec<Arc<Slot>>>,
    http: reqwest::Client,
    /// Waits before each automatic restart; its length is how many.
    restart_delays: Vec<Duration>,
    /// Ready this long = a fresh set of restarts.
    stable_after: Duration,
    /// Set by [`Supervisor::shut_down`]: nothing starts any more.
    closing: AtomicBool,
    /// How many throughput samples to keep per Instance (~10 minutes,
    /// sized from `metrics_poll_interval`).
    history_capacity: usize,
}

/// One Instance: its record, its log, and how to ask it to stop.
struct Slot {
    id: String,
    stop: Notify,
    /// Kill All: stop without the SIGTERM grace period.
    kill: AtomicBool,
    record: Mutex<Record>,
    log: Mutex<LogBuffer>,
    /// The rolling throughput history (ui-polish-07).
    history: Mutex<MetricsHistory>,
}

#[derive(Clone)]
struct Record {
    view: InstanceView,
    container_id: Option<String>,
    /// The API key the Engine was started with (`launch.api_key_env`),
    /// never shown: Dalinar's own requests to the Instance carry it.
    engine_key: Option<String>,
}

impl Supervisor {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        config: &ServiceConfig,
        runtime: Arc<dyn ContainerRuntime>,
        catalog: Arc<Catalog>,
        installer: Installer,
        library: Library,
        profiles: Profiles,
        device_probe: Arc<dyn DeviceProbe>,
        events: EventBus,
    ) -> Self {
        let data_dir = &config.data_dir;
        let this = Self {
            inner: Arc::new(Inner {
                runtime,
                catalog,
                installer,
                library,
                profiles,
                device_probe,
                events,
                owner: data_dir.display().to_string(),
                marker: data_dir.join("instances").join("may-have-containers"),
                engine_state: data_dir.join("engine-state"),
                cleaned: watch::channel(false).0,
                instances: Mutex::new(Vec::new()),
                http: reqwest::Client::new(),
                restart_delays: config.instance_restart_delays.clone(),
                stable_after: config.instance_stable_after,
                closing: AtomicBool::new(false),
                history_capacity: history_capacity(config.metrics_poll_interval),
            }),
        };
        this.publish();
        this
    }

    /// `GET /api/instances` and the topic.
    pub fn view(&self) -> InstancesView {
        let slots = self.inner.instances.lock().unwrap().clone();
        InstancesView {
            instances: slots.iter().map(|s| s.view()).collect(),
        }
    }

    pub fn instance(&self, id: &str) -> Option<InstanceView> {
        self.slot(id).map(|s| s.view())
    }

    /// The buffered log of an Instance, oldest line first.
    pub fn log(&self, id: &str) -> Option<LogView> {
        let slot = self.slot(id)?;
        let lines = slot.log.lock().unwrap().entries();
        Some(LogView {
            instance_id: slot.id.clone(),
            lines,
        })
    }

    /// Append a throughput reading to the Instance's history. Called by
    /// the monitoring task at the same point it pushes the live row.
    pub fn record_metrics(&self, id: &str, encode: Option<f64>, decode: Option<f64>) {
        let Some(slot) = self.slot(id) else { return };
        slot.history.lock().unwrap().push(MetricSample {
            t: now_secs(),
            encode,
            decode,
        });
    }

    /// The rolling throughput history of an Instance, oldest sample first.
    pub fn metrics_history(&self, id: &str) -> Option<MetricsHistoryView> {
        let slot = self.slot(id)?;
        Some(MetricsHistoryView {
            instance_id: slot.id.clone(),
            samples: slot.history.lock().unwrap().samples(),
        })
    }

    /// Start an Instance of a Launch Profile. Returns at once with the
    /// Instance `starting`; state changes arrive on the `instances` topic.
    pub async fn start(&self, profile_id: &str) -> Result<InstanceView, InstanceError> {
        let inner = &self.inner;
        let profile = inner
            .profiles
            .get(profile_id)
            .ok_or(InstanceError::ProfileNotFound)?;
        if let Some(active) = self.active_for(profile_id) {
            return Err(InstanceError::AlreadyRunning(active));
        }
        // A broken Profile keeps its saved settings but can't launch until
        // what it lost comes back (14). The checks below would say the same
        // thing one at a time; this says it once, in the Profile's words.
        if profile.broken() {
            return Err(cant(
                "profile_broken",
                format!(
                    "Launch Profile `{}` is broken: {} is missing. Bring it back, or point the \
                     Profile at another one, then start again.",
                    profile.name,
                    profile.missing_words()
                ),
            ));
        }
        let manifest = inner.catalog.manifest(&profile.engine_id).ok_or_else(|| {
            cant(
                "engine_unavailable",
                format!("Engine `{}` is not available", profile.engine_id),
            )
        })?;
        let build = manifest
            .builds
            .iter()
            .find(|b| b.id == profile.build_id)
            .ok_or_else(|| {
                cant(
                    "build_not_found",
                    format!(
                        "{} has no Build `{}`",
                        manifest.engine.name, profile.build_id
                    ),
                )
            })?;
        let installed = inner
            .installer
            .installed(&profile.engine_id, &profile.build_id)
            .ok_or_else(|| {
                cant(
                    "build_not_installed",
                    format!("{} {} is not installed", manifest.engine.name, build.name),
                )
            })?;

        let (library, probe) = (inner.library.clone(), inner.device_probe.clone());
        let model_id = profile.model_id.clone();
        let (model, root, host) = tokio::task::spawn_blocking(move || {
            (library.model(&model_id), library.root(), probe.snapshot())
        })
        .await
        .map_err(|e| cant("internal", e.to_string()))?;
        let model = model.ok_or_else(|| {
            cant(
                "model_not_found",
                format!("Model `{}` is not in the Model Library", profile.model_id),
            )
        })?;
        // A Paired Model whose Setup Step (ticket 04) has not succeeded is not
        // ready to load: its weight view isn't built yet.
        if let Some(step) = crate::setup_steps::pending_step(manifest, &model.record) {
            return Err(cant(
                "setup_step_pending",
                format!(
                    "{} isn't ready: its Setup Step `{}` hasn't finished. It runs once after \
                     the download; see the setup_steps topic for a failure's reason.",
                    model.record.name, step.id
                ),
            ));
        }
        let host = host.map_err(|e| cant("device_probe_failed", e.to_string()))?;
        let mut devices = Vec::new();
        let mut on_host = Vec::new();
        for id in &profile.devices {
            let d = host.devices.iter().find(|d| &d.id == id).ok_or_else(|| {
                cant(
                    "device_not_found",
                    format!("Device `{id}` is not on this Host"),
                )
            })?;
            let node = d.render_node.as_ref().ok_or_else(|| {
                cant(
                    "device_unavailable",
                    format!("{} has no render node to pass to a container", d.name),
                )
            })?;
            // Both carried from the Probe (51 box 1): the KFD `drm_render_minor`
            // for this render node and the KFD `unique_id` the Probe read.
            // Nothing downstream re-derives them.
            let render_minor = render_minor(node);
            devices.push(GpuDevice {
                id: d.id.clone(),
                render_node: node.into(),
                render_minor,
                unique_id: d.unique_id,
            });
            on_host.push(d.clone());
        }
        // Checked again now: the Host may have changed since the save.
        let placed = placement::resolve(
            manifest,
            build,
            &on_host,
            profile.split_mode.as_deref(),
            &profile.split_percentages,
        )
        .map_err(|e| cant(e.code, e.message))?;
        let split_mode = placed.split_mode.as_deref().and_then(|id| {
            manifest
                .multi_device
                .split_modes
                .iter()
                .find(|s| s.id == id)
        });
        let split_percentages =
            placement::split_percentages(split_mode, &on_host, &placed.split_percentages);
        let device_indices = placement::container_indices(&on_host, build.gpu_stack);
        // What the Model says (Strata's family and size, SPEC-C-5) is judged
        // by resolve like the user's picks, but only the user's picks (profile.settings)
        // can make an `engine_decides` setting's value get sent (38):
        // a Model-stated default must never count as the user's choice.
        // The same signal decides who to blame when a value doesn't apply
        // to this Profile's Family: only a pick the user made is refused
        // (45), a Model-stated or manifest default is simply not sent.
        let mut merged = launch::model_defaults(manifest, &model.record);
        merged.extend(profile.settings.clone());
        let settings =
            launch::resolve_settings(manifest, profile.context_length, &merged, &profile.settings)
                .map_err(|e| cant("invalid_setting", e.message))?;
        // What the Engine decides itself, unless the user chose (38).
        let settings = launch::sent_settings(manifest, settings, &profile.settings);
        let extra_args = launch::split_extra_args(&profile.extra_args)
            .map_err(|m| cant("invalid_extra_args", m))?;
        let first_file = model
            .record
            .files
            .first()
            .ok_or_else(|| cant("model_not_found", "The Model has no files"))?;
        let model_path = container_path(&model.path.join(&first_file.name));
        let method = match &profile.speculative_method {
            None => None,
            Some(id) => Some(
                manifest
                    .speculative_methods
                    .iter()
                    .find(|s| &s.id == id)
                    .ok_or_else(|| {
                        cant(
                            "speculative_method_not_found",
                            format!("{} has no Speculative Method `{id}`", manifest.engine.name),
                        )
                    })?,
            ),
        };
        let drafter_path = match (&method, &profile.drafter_model_id) {
            (Some(m), Some(id)) if m.needs_drafter => {
                let (library, id) = (inner.library.clone(), id.clone());
                let drafter = tokio::task::spawn_blocking(move || library.model(&id))
                    .await
                    .map_err(|e| cant("internal", e.to_string()))?
                    .ok_or_else(|| {
                        cant(
                            "drafter_not_found",
                            "The Profile's Drafter is not in the Model Library",
                        )
                    })?;
                let file = drafter
                    .record
                    .files
                    .first()
                    .ok_or_else(|| cant("drafter_not_found", "The Drafter has no files"))?;
                Some(container_path(&drafter.path.join(&file.name)))
            }
            _ => None,
        };
        // A Model that reads pictures with its own files (28) needs none.
        let projector_path = if profile.read_pictures && !model.record.vision {
            let p = model.record.vision_projector.as_ref().ok_or_else(|| {
                cant(
                    "vision_projector_not_found",
                    "The Model has no Vision Projector to read pictures",
                )
            })?;
            Some(container_path(&model.path.join(&p.name)))
        } else {
            None
        };
        let mut cmd = launch::render(
            manifest,
            &LaunchInputs {
                model: &model_path,
                model_dir: &container_path(&model.path),
                models_dir: MODELS_DIR,
                name: &profile.name,
                settings: &settings,
                extra_args: &extra_args,
                build,
                device_indices: &device_indices,
                split: split_mode.map(|m| (m, split_percentages.as_slice())),
                speculative: method.map(|m| (m, drafter_path.as_deref())),
                projector: projector_path.as_deref(),
            },
        );

        // An Engine that always wants an API key gets a fresh one per
        // Instance (SPEC-C-6).
        let engine_key = manifest.launch.api_key_env.as_ref().map(|var| {
            let key = crate::access::random_hex(32);
            cmd.env.insert(var.clone(), key.clone());
            key
        });
        let id = format!("i-{}", short_random_hex());
        let labels = BTreeMap::from([
            (OWNER_LABEL.to_owned(), inner.owner.clone()),
            (INSTANCE_LABEL.to_owned(), id.clone()),
            (PROFILE_LABEL.to_owned(), profile.id.clone()),
        ]);
        if manifest.launch.container.unlimited_memlock
            && let Some(cap) = inner.runtime.locked_memory_limit()
        {
            // Rootless Podman would quietly cap the Engine instead (SPEC-C-10).
            return Err(cant(
                "memlock_limited",
                format!(
                    "{} needs unlimited locked memory, but Dalinar's is capped at {}. \
                     The Dalinar package lifts the cap for user services with a user@.service \
                     drop-in (LimitMEMLOCK=infinity); it takes effect once your service manager \
                     restarts: reboot, or log out everywhere and back in.",
                    manifest.engine.name,
                    crate::containers::human_bytes(cap)
                ),
            ));
        }
        // The Model's folder on this Host (`model.path` is relative to the Library root).
        let model_dir = root.join(&model.path);
        // A Build's image may declare its own `VOLUME` under `/models` (e.g.
        // `/models/cache`): Podman's mountpoint for that collides with the
        // read-only Library bind below unless the folder already exists on
        // the Host side, inherited read-only along with the rest of the
        // Library, instead of needing a `mkdir` the read-only bind refuses.
        for sub in &manifest.launch.container.reserve_library_subpaths {
            let rel = sub.strip_prefix("/models/").unwrap_or(sub);
            tokio::fs::create_dir_all(root.join(rel))
                .await
                .map_err(|e| {
                    cant(
                        "library_subpath_unavailable",
                        format!("Could not reserve `{sub}` in the Model Library: {e}"),
                    )
                })?;
        }
        let mut mounts = vec![Mount {
            host_path: root,
            container_path: MODELS_DIR.to_owned(),
            read_only: true,
        }];
        // A Setup Step's layout (ticket 05): the view's links name /models/ck.
        mounts.extend(crate::setup_steps::launch_mounts(
            manifest,
            &model.record,
            &model_dir,
        ));
        if let Some(dir) = &manifest.launch.container.state_dir {
            // The Engine's own state, kept across starts (SPEC-C-6).
            let host_path = inner.engine_state.join(&manifest.engine.id);
            tokio::fs::create_dir_all(&host_path).await.map_err(|e| {
                cant(
                    "engine_state_unavailable",
                    format!("Could not create the Engine's state folder: {e}"),
                )
            })?;
            mounts.push(Mount {
                host_path,
                container_path: dir.clone(),
                read_only: false,
            });
        }
        if let Some(config) = &cmd.config_file {
            // The Engine's config file (28): written for this Instance, then
            // mounted read-only where the manifest says the Engine reads it.
            let file_name = std::path::Path::new(&config.path)
                .file_name()
                .map_or_else(|| "config".into(), |n| n.to_owned());
            let host_path = inner.marker.with_file_name(&id).join(file_name);
            let text = config.text.clone();
            let written = host_path.clone();
            tokio::task::spawn_blocking(move || {
                crate::files::write_atomic(&written, text.as_bytes())
            })
            .await
            .map_err(|e| cant("internal", e.to_string()))?
            .map_err(|e| {
                cant(
                    "config_write_failed",
                    format!("Could not write the Engine's config file: {e}"),
                )
            })?;
            mounts.push(Mount {
                host_path,
                container_path: config.path.clone(),
                read_only: true,
            });
        }
        // A tarball Build (29): the Engine's files are Dalinar's own
        // directory, not part of the image. Mount it read-only where the
        // manifest says they belong, so the Engine's entrypoint and
        // libraries resolve inside the container.
        if let (Some(archive), Some(container_path)) =
            (&installed.archive_dir, &installed.archive_container_path)
        {
            mounts.push(Mount {
                host_path: archive.clone(),
                container_path: container_path.clone(),
                read_only: true,
            });
        }
        let c = &manifest.launch.container;
        let spec = ContainerSpec {
            name: format!("dalinar-{id}"),
            image: installed.image,
            entrypoint: cmd.entrypoint,
            args: cmd.args,
            env: cmd.env,
            gpu: GpuAccess {
                stack: Some(build.gpu_stack),
                devices,
            },
            mounts,
            port: Some(cmd.port),
            labels,
            options: ContainerOptions {
                init: c.init,
                unconfined_seccomp: c.unconfined_seccomp,
                unlimited_memlock: c.unlimited_memlock,
                stop_grace: c.stop_grace_s.map(Duration::from_secs),
                shm_size_bytes: c.shm_size_bytes,
            },
        };
        let view = InstanceView {
            id: id.clone(),
            launch_profile_id: profile.id.clone(),
            name: profile.name.clone(),
            engine_id: profile.engine_id.clone(),
            build_id: profile.build_id.clone(),
            build_version: installed.version,
            model_id: profile.model_id.clone(),
            drafter_model_id: drafter_path.as_ref().and(profile.drafter_model_id.clone()),
            devices: profile.devices.clone(),
            split_mode: split_mode.map(|m| m.id.clone()),
            split_percentages,
            context_length: profile.context_length,
            state: InstanceState::Starting,
            port: None,
            address: None,
            started_at: now_secs(),
            ready_at: None,
            ended_at: None,
            exit: None,
            error: None,
            autostart: profile.autostart,
            restarts: 0,
            max_restarts: inner.restart_delays.len() as u32,
            restart_delay_ms: None,
        };
        let slot = Arc::new(Slot {
            id: id.clone(),
            stop: Notify::new(),
            kill: AtomicBool::new(false),
            record: Mutex::new(Record {
                view: view.clone(),
                container_id: None,
                engine_key: engine_key.clone(),
            }),
            log: Mutex::new(LogBuffer::default()),
            history: Mutex::new(MetricsHistory::new(self.inner.history_capacity)),
        });
        {
            let mut slots = inner.instances.lock().unwrap();
            // Under the same lock `shut_down` sets it, so no Instance slips
            // in after the shutdown collected what to stop.
            if inner.closing.load(Ordering::SeqCst) {
                return Err(cant(
                    "service_shutting_down",
                    "The Dalinar service is shutting down",
                ));
            }
            // Checked again under the lock: two starts may race.
            if let Some(active) = slots
                .iter()
                .find(|s| s.profile_id() == profile.id && s.state().is_active())
            {
                return Err(InstanceError::AlreadyRunning(active.id.clone()));
            }
            // Keep at most the latest Active slot per Profile (enforced
            // above); stopped/crashed/failed slots persist so their logs
            // and history survive a restart of the Profile.
            slots.retain(|s| s.profile_id() != profile.id || !s.state().is_active());
            slots.push(slot.clone());
        }
        self.publish();
        tracing::info!(
            "starting Instance {id} of `{}` ({} {} on {})",
            profile.name,
            manifest.engine.name,
            build.name,
            profile.devices.join(", ")
        );
        let this = self.clone();
        let watch = Watch {
            health: manifest.launch.health.clone(),
            vram_oom_markers: manifest.launch.vram_oom_markers.clone(),
            error_markers: manifest.launch.error_markers.clone(),
        };
        tokio::spawn(async move { this.run(slot, spec, watch).await });
        Ok(view)
    }

    /// Ask an Instance to stop. Returns at once with it `stopping`.
    pub fn stop(&self, id: &str) -> Result<InstanceView, InstanceError> {
        let slot = self.slot(id).ok_or(InstanceError::NotFound)?;
        {
            let mut r = slot.record.lock().unwrap();
            match r.view.state {
                InstanceState::Starting | InstanceState::Ready | InstanceState::Restarting => {
                    r.view.state = InstanceState::Stopping;
                }
                InstanceState::Stopping => {}
                ended => return Err(InstanceError::NotRunning(ended)),
            }
        }
        slot.stop.notify_one();
        self.publish();
        Ok(slot.view())
    }

    /// Kill All: stop every active Instance at once (no SIGTERM grace),
    /// including those waiting to restart. Returns their ids; each goes
    /// `stopping` → `stopped` on the `instances` topic.
    pub fn kill_all(&self) -> Vec<String> {
        let slots = self.inner.instances.lock().unwrap().clone();
        let mut killed = Vec::new();
        for slot in slots {
            let stopping_already = slot.update(|r| match r.view.state {
                InstanceState::Starting | InstanceState::Ready | InstanceState::Restarting => {
                    r.view.state = InstanceState::Stopping;
                    Some(false)
                }
                InstanceState::Stopping => Some(true),
                _ => None,
            });
            let Some(stopping_already) = stopping_already else {
                continue;
            };
            slot.kill.store(true, Ordering::SeqCst);
            slot.stop.notify_one();
            if stopping_already {
                // Already in its SIGTERM grace period: cut it short.
                if let Some(cid) = slot.record.lock().unwrap().container_id.clone() {
                    let runtime = self.inner.runtime.clone();
                    tokio::spawn(async move {
                        let _ = runtime.stop_container(&cid, Duration::ZERO).await;
                    });
                }
            }
            killed.push(slot.id.clone());
        }
        self.publish();
        if !killed.is_empty() {
            tracing::info!("Kill All: stopping {}", killed.join(", "));
        }
        killed
    }

    /// Service shutdown (SIGTERM from systemd, package removal, reboot):
    /// refuse new starts, stop every active Instance with the normal SIGTERM
    /// grace (cancelling pending restarts), and return once all have ended
    /// and their containers are removed. Containers run outside the
    /// service's own process tree, so without this they'd outlive it.
    pub async fn shut_down(&self) {
        let slots = {
            let slots = self.inner.instances.lock().unwrap();
            self.inner.closing.store(true, Ordering::SeqCst);
            slots.clone()
        };
        for slot in &slots {
            if slot.state().is_active() {
                let _ = self.stop(&slot.id);
            }
        }
        while slots.iter().any(|s| s.state().is_active()) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        tracing::info!("shutdown: every Instance has stopped");
    }

    /// Start every autostart Launch Profile (at service start), plus the
    /// Profiles in `also` (those running before a self-update, 23). A
    /// Profile that can't launch is skipped with a warning.
    pub async fn start_autostart(&self, also: &[String]) {
        for p in self.inner.profiles.list() {
            if !p.autostart && !also.contains(&p.id) {
                continue;
            }
            match self.start(&p.id).await {
                Ok(i) => tracing::info!("autostart: `{}` is starting as {}", p.name, i.id),
                Err(InstanceError::AlreadyRunning(_)) => {}
                Err(e) => tracing::warn!("autostart: `{}` can't start: {e:?}", p.name),
            }
        }
    }

    /// Send a short chat completion to a ready Instance.
    pub async fn test_prompt(
        &self,
        id: &str,
        prompt: Option<String>,
    ) -> Result<TestPromptReply, InstanceError> {
        let slot = self.slot(id).ok_or(InstanceError::NotFound)?;
        let view = slot.view();
        let (InstanceState::Ready, Some(address)) = (view.state, view.address.clone()) else {
            return Err(InstanceError::NotReady(view.state));
        };
        let prompt = prompt
            .filter(|p| !p.trim().is_empty())
            .unwrap_or_else(|| engine_http::DEFAULT_TEST_PROMPT.to_owned());
        let key = slot.record.lock().unwrap().engine_key.clone();
        let (result, elapsed) = engine_http::test_prompt(
            &self.inner.http,
            &address,
            key.as_deref(),
            &view.name,
            &prompt,
        )
        .await;
        let elapsed_ms = elapsed.as_millis() as u64;
        Ok(match result {
            Ok(a) => TestPromptReply {
                instance_id: view.id,
                prompt,
                ok: true,
                reply: Some(a.reply),
                error: None,
                elapsed_ms,
                completion_tokens: a.completion_tokens,
            },
            Err(e) => TestPromptReply {
                instance_id: view.id,
                prompt,
                ok: false,
                reply: None,
                error: Some(e),
                elapsed_ms,
                completion_tokens: None,
            },
        })
    }

    /// Remove containers a previous run of this service left behind. Run
    /// once at startup; Instances start only after it.
    pub async fn remove_leftovers(&self) {
        let inner = &self.inner;
        if !inner.marker.exists() {
            inner.cleaned.send_replace(true);
            return;
        }
        match inner
            .runtime
            .containers_labelled(OWNER_LABEL, &inner.owner)
            .await
        {
            Ok(ids) => {
                for id in ids {
                    tracing::info!("removing container {id} left by a previous run");
                    if let Err(e) = inner.runtime.remove_container(&id).await {
                        tracing::warn!("cannot remove leftover container {id}: {e}");
                    }
                }
            }
            Err(e) => tracing::warn!("can't look for containers left by a previous run: {e}"),
        }
        inner.cleaned.send_replace(true);
    }

    /// The Instance's task: runs its container, and applies the restart
    /// policy when it crashes.
    async fn run(self, slot: Arc<Slot>, spec: ContainerSpec, watch: Watch) {
        let _ = self.inner.cleaned.subscribe().wait_for(|c| *c).await;
        let marker = &self.inner.marker;
        if let Err(e) = marker
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::write(marker, b""))
        {
            tracing::warn!("cannot write {}: {e}", marker.display());
        }

        let mut restarts: u32 = 0;
        loop {
            let crash = match self.run_container(&slot, &spec, &watch).await {
                Ended::Stopped => return,
                Ended::Crashed(c) => c,
            };
            if slot.state() == InstanceState::Stopping {
                // It ended on its own just as the user stopped it.
                return self.stopped(&slot, crash.exit);
            }
            let profile_id = slot.profile_id();
            let autostart = self
                .inner
                .profiles
                .get(&profile_id)
                .is_some_and(|p| p.autostart);
            if crash
                .ready_for
                .is_some_and(|d| d >= self.inner.stable_after)
            {
                restarts = 0;
            }
            let failure = self.failure(&slot, crash.code, crash.message);
            tracing::warn!("Instance {} crashed: {}", slot.id, failure.message);
            let delay = self.inner.restart_delays.get(restarts as usize).copied();
            let (state, delay) = match (autostart, delay) {
                (false, _) => (InstanceState::Crashed, None),
                (true, None) => (InstanceState::Failed, None),
                (true, Some(d)) => (InstanceState::Restarting, Some(d)),
            };
            if delay.is_some() {
                restarts += 1;
            }
            let proceeded = slot.update(|r| {
                if r.view.state == InstanceState::Stopping {
                    return false;
                }
                r.view.state = state;
                r.view.autostart = autostart;
                r.view.restarts = restarts;
                r.view.restart_delay_ms = delay.map(|d| d.as_millis() as u64);
                r.view.exit = crash.exit.map(exit_view);
                r.view.error = Some(failure);
                r.view.port = None;
                r.view.address = None;
                r.view.ready_at = None;
                r.container_id = None;
                if delay.is_none() {
                    r.view.ended_at = Some(now_secs());
                }
                true
            });
            if !proceeded {
                return self.stopped(&slot, crash.exit);
            }
            self.publish();
            let Some(delay) = delay else {
                if state == InstanceState::Failed {
                    tracing::warn!(
                        "Instance {} failed: it crashed again after {restarts} automatic restarts",
                        slot.id
                    );
                }
                return;
            };
            tracing::info!(
                "Instance {} restarts in {} ms (restart {restarts} of {})",
                slot.id,
                delay.as_millis(),
                self.inner.restart_delays.len()
            );
            tokio::select! {
                _ = tokio::time::sleep(delay) => {}
                _ = slot.stop.notified() => {}
            }
            let again = slot.update(|r| {
                if r.view.state != InstanceState::Restarting {
                    return false;
                }
                r.view.state = InstanceState::Starting;
                r.view.restart_delay_ms = None;
                true
            });
            if !again {
                return self.stopped(&slot, None);
            }
            self.publish();
        }
    }

    /// One container of the Instance, from start until it's stopped
    /// (`stopped` already published) or crashes (container removed).
    async fn run_container(&self, slot: &Arc<Slot>, spec: &ContainerSpec, watch: &Watch) -> Ended {
        let health = &watch.health;
        let runtime = self.inner.runtime.clone();
        let started = match runtime.start_container(spec).await {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!("Instance {} didn't start: {e}", slot.id);
                return Ended::Crashed(Crash {
                    code: "container_start_failed",
                    message: format!("The container didn't start: {}", e.message),
                    exit: None,
                    ready_for: None,
                });
            }
        };
        let cid = started.id.clone();
        slot.update(|r| {
            r.container_id = Some(cid.clone());
            r.view.port = Some(started.host_port);
            r.view.address = Some(format!("http://127.0.0.1:{}", started.host_port));
        });
        self.publish();

        let log_task = match runtime.container_logs(&cid).await {
            Ok(stream) => Some(tokio::spawn(self.clone().follow_log(slot.clone(), stream))),
            Err(e) => {
                tracing::warn!("can't follow the log of Instance {}: {e}", slot.id);
                None
            }
        };
        let mut exit = runtime.wait_container(&cid);
        let url = format!("http://127.0.0.1:{}{}", started.host_port, health.path);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(health.startup_timeout_s);
        let interval = Duration::from_millis(health.interval_ms.max(10));

        enum Outcome {
            Healthy,
            Exited(Result<ContainerExit, RuntimeError>),
            Stop,
            HealthTimeout,
        }
        let healthy = engine_http::wait_healthy(
            &self.inner.http,
            &url,
            health.expect_status,
            interval,
            deadline,
        );
        let mut ready_since = None;
        let outcome = tokio::select! {
            r = &mut exit => Outcome::Exited(r),
            _ = slot.stop.notified() => Outcome::Stop,
            ok = healthy => if ok { Outcome::Healthy } else { Outcome::HealthTimeout },
        };
        let outcome = match outcome {
            // A stop asked for while the health check passed wins.
            Outcome::Healthy if slot.state() != InstanceState::Starting => Outcome::Stop,
            Outcome::Healthy => {
                slot.update(|r| {
                    r.view.state = InstanceState::Ready;
                    r.view.ready_at = Some(now_secs());
                });
                ready_since = Some(tokio::time::Instant::now());
                self.publish();
                tracing::info!("Instance {} is ready", slot.id);
                tokio::select! {
                    r = &mut exit => Outcome::Exited(r),
                    _ = slot.stop.notified() => Outcome::Stop,
                }
            }
            other => other,
        };
        let ready_for = ready_since.map(|t| t.elapsed());

        match outcome {
            Outcome::Healthy => unreachable!("handled above"),
            Outcome::Exited(result) => {
                drain(log_task).await;
                remove(&runtime, &cid).await;
                let tail = slot.log.lock().unwrap().tail(LOG_TAIL_LINES);
                let (code, message) = crash::classify(
                    &result,
                    &tail,
                    &watch.vram_oom_markers,
                    &watch.error_markers,
                );
                Ended::Crashed(Crash {
                    code,
                    message,
                    exit: result.ok(),
                    ready_for,
                })
            }
            Outcome::HealthTimeout => {
                let grace = spec.options.stop_grace.unwrap_or(STOP_GRACE);
                let _ = runtime.stop_container(&cid, grace).await;
                let exit = tokio::time::timeout(grace, exit)
                    .await
                    .ok()
                    .and_then(Result::ok);
                drain(log_task).await;
                remove(&runtime, &cid).await;
                Ended::Crashed(Crash {
                    code: "health_check_timeout",
                    message: format!(
                        "The Engine didn't pass its health check ({}) within {} s.",
                        health.path, health.startup_timeout_s
                    ),
                    exit,
                    ready_for,
                })
            }
            Outcome::Stop => {
                slot.update(|r| r.view.state = InstanceState::Stopping);
                self.publish();
                let grace = if slot.kill.load(Ordering::SeqCst) {
                    Duration::ZERO
                } else {
                    spec.options.stop_grace.unwrap_or(STOP_GRACE)
                };
                if let Err(e) = runtime.stop_container(&cid, grace).await {
                    tracing::warn!("stopping Instance {} failed: {e}", slot.id);
                }
                let exit = tokio::time::timeout(grace + Duration::from_secs(5), exit)
                    .await
                    .ok()
                    .and_then(Result::ok);
                drain(log_task).await;
                remove(&runtime, &cid).await;
                self.stopped(slot, exit);
                Ended::Stopped
            }
        }
    }

    fn stopped(&self, slot: &Slot, exit: Option<ContainerExit>) {
        slot.update(|r| {
            r.view.state = InstanceState::Stopped;
            r.view.ended_at = Some(now_secs());
            r.view.exit = exit.map(exit_view);
            r.view.error = None;
            r.view.restart_delay_ms = None;
            r.container_id = None;
        });
        self.publish();
        tracing::info!("Instance {} stopped", slot.id);
    }

    /// The crash report: reason plus the Engine's last log lines.
    fn failure(&self, slot: &Slot, code: &str, message: String) -> InstanceFailure {
        InstanceFailure {
            code: code.to_owned(),
            message,
            log_tail: slot.log.lock().unwrap().tail(LOG_TAIL_LINES),
        }
    }

    /// Capture log lines and push them in small batches.
    async fn follow_log(self, slot: Arc<Slot>, mut stream: LogStream) {
        const FLUSH_AFTER: Duration = Duration::from_millis(50);
        const MAX_BATCH: usize = 200;
        let mut pending = Vec::new();
        let mut flush_at = tokio::time::Instant::now();
        loop {
            let next = if pending.is_empty() {
                Some(stream.next().await)
            } else {
                tokio::time::timeout_at(flush_at, stream.next()).await.ok()
            };
            match next {
                Some(Some(line)) => {
                    if pending.is_empty() {
                        flush_at = tokio::time::Instant::now() + FLUSH_AFTER;
                    }
                    pending.push(slot.log.lock().unwrap().push(line));
                    if pending.len() >= MAX_BATCH {
                        self.publish_log(&slot, &mut pending);
                    }
                }
                Some(None) => {
                    self.publish_log(&slot, &mut pending);
                    return;
                }
                None => self.publish_log(&slot, &mut pending),
            }
        }
    }

    fn publish_log(&self, slot: &Slot, pending: &mut Vec<view::LogEntry>) {
        if pending.is_empty() {
            return;
        }
        let lines = std::mem::take(pending);
        self.inner.events.publish(
            INSTANCE_LOG_TOPIC,
            &LogView {
                instance_id: slot.id.clone(),
                lines,
            },
        );
    }

    fn slot(&self, id: &str) -> Option<Arc<Slot>> {
        let slots = self.inner.instances.lock().unwrap();
        slots.iter().find(|s| s.id == id).cloned()
    }

    fn active_for(&self, profile_id: &str) -> Option<String> {
        let slots = self.inner.instances.lock().unwrap();
        slots
            .iter()
            .find(|s| s.profile_id() == profile_id && s.state().is_active())
            .map(|s| s.id.clone())
    }

    /// Dismiss a non-active Instance: remove it — and its log — from the
    /// in-memory list entirely. Cannot be brought back; starting its Launch
    /// Profile again creates an unrelated new Instance. Active Instances are
    /// refused with `Active`.
    pub fn dismiss(&self, id: &str) -> Result<(), InstanceError> {
        let mut slots = self.inner.instances.lock().unwrap();
        let Some(i) = slots.iter().position(|s| s.id == id) else {
            return Err(InstanceError::NotFound);
        };
        let state = slots[i].state();
        if state.is_active() {
            return Err(InstanceError::Active(state));
        }
        slots.retain(|s| s.id != id);
        drop(slots);
        self.publish();
        Ok(())
    }

    /// The Instances still holding Devices that launch from this Model, and
    /// from this Engine Build. Whoever deletes the Model or uninstalls the
    /// Build refuses while one of them lives, and names them, using the same
    /// "still running" rule as removing a Launch Profile (07, 14).
    pub fn running(&self) -> Vec<InstanceView> {
        self.view()
            .instances
            .into_iter()
            .filter(|i| i.state.is_active())
            .collect()
    }

    /// The API key Instance `id`'s Engine wants on every request, if its
    /// manifest gives it one (`launch.api_key_env`, SPEC-C-6).
    pub fn engine_key(&self, id: &str) -> Option<String> {
        self.slot(id)?.record.lock().unwrap().engine_key.clone()
    }

    /// The running Instances that use this Model (14), as their Model or as
    /// their Drafter (SPEC-B-4).
    pub fn running_on_model(&self, model_id: &str) -> Vec<InstanceView> {
        self.running()
            .into_iter()
            .filter(|i| i.model_id == model_id || i.drafter_model_id.as_deref() == Some(model_id))
            .collect()
    }

    /// The running Instances that use this Engine Build (14).
    pub fn running_on_build(&self, engine_id: &str, build_id: &str) -> Vec<InstanceView> {
        self.running()
            .into_iter()
            .filter(|i| i.engine_id == engine_id && i.build_id == build_id)
            .collect()
    }

    fn publish(&self) {
        self.inner.events.set_state(INSTANCES_TOPIC, &self.view());
    }
}

impl Slot {
    fn view(&self) -> InstanceView {
        self.record.lock().unwrap().view.clone()
    }

    fn state(&self) -> InstanceState {
        self.record.lock().unwrap().view.state
    }

    fn profile_id(&self) -> String {
        self.record.lock().unwrap().view.launch_profile_id.clone()
    }

    fn update<T>(&self, f: impl FnOnce(&mut Record) -> T) -> T {
        f(&mut self.record.lock().unwrap())
    }
}

/// ~10 minutes of `metrics_poll_interval`-spaced samples.
fn history_capacity(interval: Duration) -> usize {
    let secs = interval.as_secs_f64();
    ((600.0 / secs.max(0.001)).ceil()).max(1.0) as usize
}

/// How one container of an Instance ended.
enum Ended {
    /// Asked to stop; the Instance is `stopped`.
    Stopped,
    /// Ended on its own (or never got going); container removed.
    Crashed(Crash),
}

struct Crash {
    code: &'static str,
    message: String,
    exit: Option<ContainerExit>,
    /// How long it had been ready, if it got there.
    ready_for: Option<Duration>,
}

/// Let the log follower take in the container's last lines.
async fn drain(task: Option<tokio::task::JoinHandle<()>>) {
    if let Some(t) = task {
        let _ = tokio::time::timeout(Duration::from_secs(2), t).await;
    }
}

async fn remove(runtime: &Arc<dyn ContainerRuntime>, id: &str) {
    if let Err(e) = runtime.remove_container(id).await {
        tracing::warn!("cannot remove container {id}: {e}");
    }
}

fn exit_view(e: ContainerExit) -> ExitView {
    ExitView {
        code: e.code,
        oom_killed: e.oom_killed,
    }
}

/// `/models/<model dir>/<file>` from a path relative to the Library root.
fn container_path(relative: &Path) -> String {
    let mut out = String::from(MODELS_DIR);
    for c in relative.components() {
        out.push('/');
        out.push_str(&c.as_os_str().to_string_lossy());
    }
    out
}

/// `/dev/dri/renderD128` → 128, the number the KFD topology calls this GPU
/// by (`drm_render_minor`), read off the Probe's render node once at the
/// carry site (51 box 1). `podman.rs` has its own copy of this parse until
/// box 2 switches the Container Runtime onto the carried value.
fn render_minor(node: &str) -> Option<u32> {
    node.split("renderD")
        .nth(1)
        .and_then(|minor| minor.parse().ok())
}
