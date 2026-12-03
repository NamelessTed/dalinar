//! Footprint Estimator (09): given a draft Launch Profile and the live Host
//! state, the predicted VRAM per Device and system RAM, the memory free right
//! now, and warnings. It never blocks anything.
//!
//! Everything Engine-specific comes from the Engine Manifest's `[footprint]`
//! section (ADR-0002) and everything Model-specific from the Model's own
//! header ([`shape::ModelShape`]); `demand.rs` does the arithmetic. Free
//! memory is the Device Probe's reading now, which already holds every
//! running Instance and the desktop, less what Instances still *starting*
//! are expected to take (they are loading and hold little yet).
//!
//! Warning rules (spec, Footprint Estimator):
//! - **without Designed Offload**: `vram_exceeds_free` per Device whose
//!   predicted VRAM is over its free VRAM. When the GPU-layers setting
//!   leaves layers in system RAM, that is a *note* (`offloaded_to_ram`), not
//!   a warning: the user chose it, and the spec warns on VRAM only.
//! - **with Designed Offload** (for this Model's Family): RAM placement is
//!   what the Engine is for, so neither of those; `total_exceeds_free` when
//!   predicted VRAM + RAM is over free VRAM + RAM.
//! - always: `ram_exceeds_free` when predicted RAM alone (integrated Devices
//!   included, their memory is system RAM) is over free RAM;
//!   `extra_args_may_override` when the Profile has extra arguments, which
//!   can override anything estimated here; `estimate_incomplete` when the
//!   Model's header doesn't say enough.
//!
//! The same estimate feeds the dashboard's "actual vs. estimated" through
//! [`FootprintEstimates`] (18).

pub mod demand;
pub mod shape;
pub mod view;

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use serde::Deserialize;

use crate::catalog::Catalog;
use crate::catalog::launch::{SettingValues, context_length_setting, resolve_settings};
use crate::catalog::manifest::{CachePlacement, EngineManifest};
use crate::devices::{DeviceKind, DeviceProbe, HostSnapshot};
use crate::instances::Supervisor;
use crate::instances::view::InstanceState;
use crate::library::{Format, Library, StoredModel, gguf};
use crate::monitoring::FootprintEstimates;
use crate::placement;
use crate::profiles::{LaunchProfile, Profiles};
use demand::Demand;
use shape::ModelShape;
use view::{DeviceEstimate, FootprintView, RamEstimate, SharedWith, Warning, size};

/// `POST /api/footprint-estimates`: a Launch Profile as the editor has it,
/// saved or not. Fields a Launch Profile has but the estimate doesn't need
/// (`name`, `autostart`) are accepted and ignored, so the editor can send the
/// body it would save.
#[derive(Debug, Clone, Deserialize)]
pub struct Draft {
    pub engine_id: String,
    /// Which Split Modes the Devices may use depends on the Build. Absent:
    /// the Engine's first Build.
    #[serde(default)]
    pub build_id: Option<String>,
    pub model_id: String,
    pub devices: Vec<String>,
    /// With several Devices; absent takes the first valid one (10).
    #[serde(default)]
    pub split_mode: Option<String>,
    /// Empty: split by free VRAM.
    #[serde(default)]
    pub split_percentages: Vec<u32>,
    /// Defaults to the Engine's recommended context length.
    #[serde(default)]
    pub context_length: Option<u64>,
    #[serde(default)]
    pub settings: SettingValues,
    #[serde(default)]
    pub extra_args: String,
    /// The speculative-decoding choice (16): a Drafter counts in the
    /// estimate when the Method needs one.
    #[serde(default)]
    pub speculative_method: Option<String>,
    #[serde(default)]
    pub drafter_model_id: Option<String>,
    /// "Read pictures" (17): the Vision Projector counts on the Primary
    /// Device when it is on.
    #[serde(default)]
    pub read_pictures: bool,
    /// The saved Profile being edited, if any: its own Instance is not
    /// "another Instance" on the Device.
    #[serde(default)]
    pub launch_profile_id: Option<String>,
}

impl From<&LaunchProfile> for Draft {
    fn from(p: &LaunchProfile) -> Self {
        Self {
            engine_id: p.engine_id.clone(),
            build_id: Some(p.build_id.clone()),
            model_id: p.model_id.clone(),
            devices: p.devices.clone(),
            split_mode: p.split_mode.clone(),
            split_percentages: p.split_percentages.clone(),
            context_length: Some(p.context_length),
            settings: p.settings.clone(),
            extra_args: p.extra_args.clone(),
            speculative_method: p.speculative_method.clone(),
            drafter_model_id: p.drafter_model_id.clone(),
            read_pictures: p.read_pictures,
            launch_profile_id: Some(p.id.clone()),
        }
    }
}

/// Why there is no estimate: the draft names something that doesn't exist
/// or a value its Engine doesn't accept. `code`s match the Launch Profile
/// ones, so the editor shows one vocabulary.
#[derive(Debug)]
pub enum EstimateError {
    Invalid { code: &'static str, message: String },
    Io(String),
}

fn invalid(code: &'static str, message: impl Into<String>) -> EstimateError {
    EstimateError::Invalid {
        code,
        message: message.into(),
    }
}

#[derive(Clone)]
pub struct Estimator {
    inner: Arc<Inner>,
}

struct Inner {
    catalog: Arc<Catalog>,
    library: Library,
    profiles: Profiles,
    instances: Supervisor,
    device_probe: Arc<dyn DeviceProbe>,
    /// Model headers already read, by file (path, size, modified time), so
    /// typing in the editor doesn't re-read several MB of header each time.
    shapes: Mutex<HashMap<PathBuf, CachedShape>>,
}

/// A Model file's shape, with the size and modified time it was read at.
type CachedShape = (u64, Option<SystemTime>, Arc<ModelShape>);

/// The pieces of one draft the arithmetic needs.
struct Resolved {
    manifest: Arc<EngineManifest>,
    model: StoredModel,
    demand: Demand,
    /// The manifest's `vram_fraction_setting` value (SPEC-C-3).
    vram_fraction: Option<f64>,
}

impl Resolved {
    /// What the Engine takes up front on a Device of `total` VRAM.
    fn engine_reserved(&self, total: u64) -> Option<u64> {
        self.vram_fraction
            .filter(|f| f.is_finite() && *f > 0.0)
            .map(|f| (f.min(1.0) * total as f64) as u64)
    }

    /// Predicted VRAM on a Device of `total`, given what is placed there.
    fn vram_on_device(&self, placed: u64, total: u64) -> u64 {
        self.engine_reserved(total)
            .map_or(placed, |r| r.max(placed))
    }
}

impl Estimator {
    pub fn new(
        catalog: Arc<Catalog>,
        library: Library,
        profiles: Profiles,
        instances: Supervisor,
        device_probe: Arc<dyn DeviceProbe>,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                catalog,
                library,
                profiles,
                instances,
                device_probe,
                shapes: Mutex::new(HashMap::new()),
            }),
        }
    }

    /// The estimate for a draft against the Host right now. Blocking (reads
    /// the Device Probe and the Model's header).
    pub fn estimate(&self, draft: &Draft) -> Result<FootprintView, EstimateError> {
        let host = self
            .inner
            .device_probe
            .snapshot()
            .map_err(|e| EstimateError::Io(e.to_string()))?;
        let r = self.resolve(draft)?;
        if draft.devices.is_empty() {
            return Err(invalid("no_devices", "Choose a Device to run on"));
        }
        let mut devices = Vec::new();
        for id in &draft.devices {
            let d = host.devices.iter().find(|d| &d.id == id).ok_or_else(|| {
                invalid("device_not_found", format!("No Device `{id}` on this Host"))
            })?;
            devices.push(d.clone());
        }
        let split = Split::of(draft, &r.manifest, &devices)?;
        Ok(self.compare(draft, &r, &devices, &split, &host))
    }

    fn resolve(&self, draft: &Draft) -> Result<Resolved, EstimateError> {
        let catalog = &self.inner.catalog;
        catalog.engine(&draft.engine_id).ok_or_else(|| {
            invalid(
                "engine_not_found",
                format!("No Engine `{}` in the Engine Catalog", draft.engine_id),
            )
        })?;
        let manifest = catalog.manifest(&draft.engine_id).cloned().ok_or_else(|| {
            invalid(
                "engine_unavailable",
                format!(
                    "Engine `{}` is unavailable: its manifest is invalid",
                    draft.engine_id
                ),
            )
        })?;
        let model = self.inner.library.model(&draft.model_id).ok_or_else(|| {
            invalid(
                "model_not_found",
                format!("No Model `{}` in the Model Library", draft.model_id),
            )
        })?;
        let ctx = context_length_setting(&manifest).ok_or_else(|| {
            invalid(
                "engine_unavailable",
                format!(
                    "Engine `{}` is unavailable: its manifest has no context-length setting",
                    draft.engine_id
                ),
            )
        })?;
        let context_length = draft
            .context_length
            .unwrap_or_else(|| ctx.default.as_u64().unwrap_or_default());
        let values = {
            // What the Model says (Strata's family and size, SPEC-C-5), then
            // the draft's choices, as the launch resolves them (38). The
            // estimate prices what the Profile asks for; it never blames
            // the user for a value that doesn't apply (45) — the launch is
            // where that is refused, so nothing here is attributed to a
            // pick.
            let mut chosen = crate::catalog::launch::model_defaults(&manifest, &model.record);
            chosen.extend(draft.settings.clone());
            let unpicked = SettingValues::new();
            resolve_settings(&manifest, context_length, &chosen, &unpicked)
        }
        .map_err(|e| {
            let code = if e.setting == ctx.id {
                "invalid_context_length"
            } else {
                "invalid_setting"
            };
            invalid(code, e.message)
        })?;
        // EC-07 (38): a draft that activates both sides of a declared
        // conflict can't launch; the estimate ignores it and prices the
        // non-conflict path (the conflicted settings fall back to their
        // manifest defaults), saying what it ignored. (EC-08) The Split
        // Mode the launch runs — the draft's, else the manifest's first —
        // judges `kind = "split_mode"` sides.
        let launch_split: Option<&str> = draft.split_mode.as_deref();
        let split = match &launch_split {
            Some(_) => launch_split,
            None => crate::catalog::launch::default_split_mode(&manifest),
        };
        let (values, ignored_conflicts) = crate::catalog::launch::neutralize_conflicts(
            &manifest,
            &values,
            draft.speculative_method.as_ref(),
            split,
            Some(&model.record),
        );
        let shape = self.shape_of(&model);
        let mut demand = demand::demand(&manifest, &values, model.record.size_bytes, &shape);
        demand.incomplete.extend(ignored_conflicts.iter().map(|r|
            format!("{r} (the Engine refuses this combination; the estimate priced the manifest default)")
        ));
        let needs_drafter = draft.speculative_method.as_deref().is_some_and(|id| {
            manifest
                .speculative_methods
                .iter()
                .any(|s| s.id == id && s.needs_drafter)
        });
        if needs_drafter
            && let Some(id) = &draft.drafter_model_id
            && let Some(drafter) = self.inner.library.model(id)
        {
            let shape = self.shape_of(&drafter);
            demand.add_drafter(&manifest, &values, drafter.record.size_bytes, &shape);
        }
        // "Read pictures" (17): the Vision Projector's weights, on the
        // Primary Device, like the Drafter's.
        // Only when the toggle could be on (SPEC-B-9): an Engine without
        // vision support drops the projector from the launch command.
        if draft.read_pictures
            && crate::compatibility::vision::options(&manifest, &model.record).enabled
            && let Some(p) = &model.record.vision_projector
        {
            demand.projector_weights += p.size_bytes;
        }
        let vram_fraction = manifest
            .footprint
            .vram_fraction_setting
            .as_ref()
            .and_then(|id| values.get(id))
            .and_then(serde_json::Value::as_f64);
        Ok(Resolved {
            manifest,
            model,
            demand,
            vram_fraction,
        })
    }

    /// The Model's shape from its first file's header (cached per file).
    fn shape_of(&self, model: &StoredModel) -> Arc<ModelShape> {
        let Some(first) = model.record.files.first() else {
            return Arc::default();
        };
        if model.record.format != Format::Gguf {
            // No header Dalinar reads (a `.rad`): the shape the Engine
            // Manifest declared for the Model, if it did (28).
            return Arc::new(
                model
                    .record
                    .kv_shape
                    .map(ModelShape::from_kv_shape)
                    .unwrap_or_default(),
            );
        }
        let path = self
            .inner
            .library
            .root()
            .join(&model.path)
            .join(&first.name);
        let meta = std::fs::metadata(&path).ok();
        let len = meta.as_ref().map_or(0, |m| m.len());
        let modified = meta.and_then(|m| m.modified().ok());
        let mut cache = self.inner.shapes.lock().unwrap();
        if let Some((l, t, shape)) = cache.get(&path)
            && *l == len
            && *t == modified
        {
            return shape.clone();
        }
        // The header, and the tensor index of every file (shards split
        // it) for the tensors an Engine places on its own (SPEC-A-8).
        let mut shape = match gguf::read_with_tensors(&path) {
            Ok((h, sizes)) => {
                let mut s = ModelShape::from_gguf(&h);
                s.tensor_bytes = sizes;
                s
            }
            Err(_) => gguf::read_file(&path)
                .map(|h| ModelShape::from_gguf(&h))
                .unwrap_or_default(),
        };
        let dir = self.inner.library.root().join(&model.path);
        for f in model.record.files.iter().skip(1) {
            if let Ok(sizes) = gguf::tensor_sizes(&dir.join(&f.name)) {
                shape.tensor_bytes.extend(sizes);
            }
        }
        let shape = Arc::new(shape);
        cache.insert(path, (len, modified, shape.clone()));
        shape
    }

    /// Place the demand on the Devices and hold it against what is free.
    fn compare(
        &self,
        draft: &Draft,
        r: &Resolved,
        devices: &[crate::devices::Device],
        split: &Split,
        host: &HostSnapshot,
    ) -> FootprintView {
        let m = &r.manifest;
        let d = &r.demand;
        let offload = designed_offload_applies(m, &r.model);
        let others = self.others(draft, host);
        let (own_vram, own_ram) = self.own_held(draft, host);
        let mut warnings = Vec::new();
        let mut notes = Vec::new();
        let placed = d.place(&split.shares, split.cache_on_primary);

        let mut ram_reserved = 0;
        let mut estimates = Vec::new();
        let mut expert_pool = d.expert_total_bytes;
        let expert_floor = d.expert_min_gpu_bytes;
        for (i, dev) in devices.iter().enumerate() {
            let mine = placed[i];
            let mut reserved = 0;
            let mut shared_with = Vec::new();
            for o in others.iter().filter(|o| o.devices.contains(&dev.id)) {
                let held = if o.state == InstanceState::Starting {
                    o.vram_on.get(&dev.id).copied().unwrap_or(0)
                } else {
                    0
                };
                reserved += held;
                shared_with.push(SharedWith {
                    instance_id: o.instance_id.clone(),
                    launch_profile_id: o.launch_profile_id.clone(),
                    name: o.name.clone(),
                    state: o.state,
                    reserved_bytes: held,
                });
            }
            let integrated = dev.kind == DeviceKind::Integrated;
            if integrated {
                ram_reserved += reserved;
            }
            let other_vram = r.vram_on_device(mine.vram(), dev.vram_total_bytes);
            let free = if integrated {
                0 // filled in below, once RAM reservations are known
            } else {
                // What the Profile's own serving Instance holds here is
                // freed by the restart that applies this draft.
                let own = own_vram.get(&dev.id).copied().unwrap_or(0);
                (dev.vram_free_bytes() + own)
                    .min(dev.vram_total_bytes)
                    .saturating_sub(reserved)
            };
            // The expert fill: every other per-Device demand is computed
            // first; whatever free VRAM remains takes the next slice of the
            // offloadable expert pool (down to the declared floor), and the
            // remainder stays for system RAM (Designed Offload).
            let mut vram = other_vram;
            if !integrated && expert_pool > 0 {
                let remaining = free.saturating_sub(other_vram);
                let cap = remaining.max(expert_floor);
                let expert_on_gpu = expert_pool.min(cap);
                expert_pool -= expert_on_gpu;
                vram += expert_on_gpu;
            }
            let other_spill = other_vram.saturating_sub(free);
            estimates.push(DeviceEstimate {
                device_id: dev.id.clone(),
                name: dev.name.clone(),
                kind: dev.kind,
                counts_against: if integrated { "system_ram" } else { "vram" },
                split_percent: split.percents.get(i).copied(),
                weights_bytes: mine.weights,
                context_cache_bytes: mine.cache,
                compute_buffer_bytes: mine.compute_buffer,
                overhead_bytes: mine.overhead,
                drafter_bytes: mine.drafter,
                projector_bytes: mine.projector,
                engine_reserved_bytes: r.engine_reserved(dev.vram_total_bytes),
                vram_bytes: vram,
                free_bytes: free,
                reserved_bytes: reserved,
                designed_offload_bytes: if offload && !integrated {
                    other_spill
                } else {
                    0
                },
                shared_with,
            });
        }

        // Expert bytes that did not fit anywhere are the Designed Offload
        // pool: they land in system RAM, not on any Device, so they are
        // attributed to the first discrete Device (the primary).
        if offload
            && expert_pool > 0
            && let Some(primary) = estimates.iter_mut().find(|e| e.counts_against == "vram")
        {
            primary.designed_offload_bytes += expert_pool;
        }

        // Instances still starting will take RAM too.
        ram_reserved += others
            .iter()
            .filter(|o| o.state == InstanceState::Starting)
            .filter_map(|o| o.demand.as_ref())
            .map(Demand::ram)
            .sum::<u64>();
        let ram_free = (host.ram.free_bytes + own_ram)
            .min(host.ram.total_bytes)
            .saturating_sub(ram_reserved);
        for e in estimates
            .iter_mut()
            .filter(|e| e.counts_against == "system_ram")
        {
            e.free_bytes = ram_free;
        }
        let integrated_bytes: u64 = estimates
            .iter()
            .filter(|e| e.counts_against == "system_ram")
            .map(|e| e.vram_bytes)
            .sum();
        let ram = RamEstimate {
            weights_bytes: d.weights_ram,
            context_cache_bytes: d.cache_ram,
            overhead_bytes: d.ram_overhead,
            settings_bytes: d.ram_settings,
            bytes: d.ram(),
            integrated_devices_bytes: integrated_bytes,
            free_bytes: ram_free,
            reserved_bytes: ram_reserved,
        };

        let engine = &m.engine.name;
        if !offload {
            for e in estimates.iter().filter(|e| e.counts_against == "vram") {
                if e.vram_bytes > e.free_bytes {
                    warnings.push(Warning {
                        code: "vram_exceeds_free",
                        message: format!(
                            "{} needs about {} on {}, but only {} is free there",
                            engine,
                            size(e.vram_bytes),
                            e.name,
                            size(e.free_bytes)
                        ),
                        device_id: Some(e.device_id.clone()),
                    });
                }
            }
            if d.weights_ram > 0
                && let (Some(on_gpu), Some(layers)) = (d.gpu_layers, d.layers)
                && on_gpu < layers
            {
                notes.push(Warning {
                    code: "offloaded_to_ram",
                    message: format!(
                        "{} of the Model's {layers} layers ({}) stay in system RAM; {engine} isn't designed to run from RAM, so expect it to be slow",
                        layers - on_gpu,
                        size(d.weights_ram + d.cache_ram.unwrap_or(0))
                    ),
                    device_id: None,
                });
            }
        }
        let ram_needed = ram.bytes + integrated_bytes;
        if ram_needed > ram_free {
            warnings.push(Warning {
                code: "ram_exceeds_free",
                message: format!(
                    "{engine} needs about {} of system RAM, but only {} is free",
                    size(ram_needed),
                    size(ram_free)
                ),
                device_id: None,
            });
        }
        let vram_bytes: u64 = estimates.iter().map(|e| e.vram_bytes).sum();
        if offload {
            let discrete_free: u64 = estimates
                .iter()
                .filter(|e| e.counts_against == "vram")
                .map(|e| e.free_bytes)
                .sum();
            let total = vram_bytes + ram.bytes;
            if total > discrete_free + ram_free {
                warnings.push(Warning {
                    code: "total_exceeds_free",
                    message: format!(
                        "{engine} needs about {} of VRAM and system RAM together, but only {} is free",
                        size(total),
                        size(discrete_free + ram_free)
                    ),
                    device_id: None,
                });
            }
        }
        if !draft.extra_args.trim().is_empty() {
            warnings.push(Warning {
                code: "extra_args_may_override",
                message: "The extra arguments are passed after these settings and can override them (context length, GPU layers, cache types…), so the real footprint may differ from this estimate".into(),
                device_id: None,
            });
        }
        if !d.incomplete.is_empty() {
            warnings.push(Warning {
                code: "estimate_incomplete",
                message: format!("Not counted: {}", d.incomplete.join("; ")),
                device_id: None,
            });
        }

        FootprintView {
            engine_id: m.engine.id.clone(),
            model_id: r.model.record.id.clone(),
            split_mode: split.mode.clone(),
            designed_offload: offload,
            model_layers: d.layers,
            layers_on_gpu: d.gpu_layers,
            total_bytes: vram_bytes + ram.bytes,
            vram_bytes,
            devices: estimates,
            ram,
            warnings,
            notes,
        }
    }

    /// Active Instances other than the draft's own, with what their
    /// Profiles are predicted to take on each of their Devices (split the
    /// way their own Profile splits, against the Host now).
    fn others(&self, draft: &Draft, host: &HostSnapshot) -> Vec<Other> {
        self.inner
            .instances
            .view()
            .instances
            .into_iter()
            .filter(|i| i.state.is_active())
            .filter(|i| draft.launch_profile_id.as_deref() != Some(i.launch_profile_id.as_str()))
            .map(|i| {
                let (demand, vram_on) = match self.inner.profiles.get(&i.launch_profile_id) {
                    Some(p) => self.placed_on(&Draft::from(&p), host),
                    None => (None, HashMap::new()),
                };
                Other {
                    demand,
                    vram_on,
                    instance_id: i.id,
                    launch_profile_id: i.launch_profile_id,
                    name: i.name,
                    state: i.state,
                    devices: i.devices,
                }
            })
            .collect()
    }

    /// What the draft's own Profile's Instance holds now, if it has loaded
    /// (`ready` or `stopping`): the Device Probe's reading includes it, and
    /// restarting to apply the edit frees it (SPEC-A-2). Its predicted VRAM
    /// per discrete Device, and the system RAM it holds (its RAM demand
    /// plus what it takes on integrated Devices).
    fn own_held(&self, draft: &Draft, host: &HostSnapshot) -> (HashMap<String, u64>, u64) {
        let Some(profile_id) = draft.launch_profile_id.as_deref() else {
            return (HashMap::new(), 0);
        };
        let loaded = self.inner.instances.view().instances.into_iter().any(|i| {
            i.launch_profile_id == profile_id
                && matches!(i.state, InstanceState::Ready | InstanceState::Stopping)
        });
        let Some(p) = loaded
            .then(|| self.inner.profiles.get(profile_id))
            .flatten()
        else {
            return (HashMap::new(), 0);
        };
        let (demand, mut vram_on) = self.placed_on(&Draft::from(&p), host);
        let mut ram = demand.as_ref().map_or(0, Demand::ram);
        for d in &host.devices {
            if d.kind == DeviceKind::Integrated
                && let Some(b) = vram_on.remove(&d.id)
            {
                ram += b;
            }
        }
        (vram_on, ram)
    }

    /// A saved Profile's demand and its VRAM per Device id.
    fn placed_on(
        &self,
        draft: &Draft,
        host: &HostSnapshot,
    ) -> (Option<Demand>, HashMap<String, u64>) {
        let Ok(r) = self.resolve(draft) else {
            return (None, HashMap::new());
        };
        let devices: Vec<_> = draft
            .devices
            .iter()
            .filter_map(|id| host.devices.iter().find(|d| &d.id == id).cloned())
            .collect();
        let vram_on = match Split::of(draft, &r.manifest, &devices) {
            Ok(split) if devices.len() == draft.devices.len() => r
                .demand
                .place(&split.shares, split.cache_on_primary)
                .iter()
                .zip(&devices)
                .map(|(p, d)| (d.id.clone(), r.vram_on_device(p.vram(), d.vram_total_bytes)))
                .collect(),
            // Its Devices changed under it: count all of it everywhere.
            _ => draft
                .devices
                .iter()
                .map(|id| (id.clone(), r.demand.vram_on(1)))
                .collect(),
        };
        (Some(r.demand), vram_on)
    }
}

struct Other {
    instance_id: String,
    launch_profile_id: String,
    name: String,
    state: InstanceState,
    devices: Vec<String>,
    demand: Option<Demand>,
    /// Predicted VRAM on each of its Devices.
    vram_on: HashMap<String, u64>,
}

/// How a draft's demand is divided over its Devices (10).
struct Split {
    mode: Option<String>,
    /// Fractions summing to 1, Primary Device first.
    shares: Vec<f64>,
    /// The same in whole percent; empty for one Device.
    percents: Vec<u32>,
    cache_on_primary: bool,
}

impl Split {
    fn of(
        draft: &Draft,
        m: &EngineManifest,
        devices: &[crate::devices::Device],
    ) -> Result<Self, EstimateError> {
        let build = match &draft.build_id {
            Some(id) => m.builds.iter().find(|b| &b.id == id).ok_or_else(|| {
                invalid(
                    "build_not_found",
                    format!("{} has no Build `{id}`", m.engine.name),
                )
            })?,
            None => m.builds.first().expect("a valid manifest has a Build"),
        };
        let placed = placement::resolve(
            m,
            build,
            devices,
            draft.split_mode.as_deref(),
            &draft.split_percentages,
        )
        .map_err(|e| invalid(e.code, e.message))?;
        let mode = placed
            .split_mode
            .as_deref()
            .and_then(|id| m.multi_device.split_modes.iter().find(|s| s.id == id));
        Ok(Self {
            mode: mode.map(|s| s.id.clone()),
            shares: placement::shares(mode, devices, &placed.split_percentages),
            percents: placement::split_percentages(mode, devices, &placed.split_percentages),
            cache_on_primary: mode.is_some_and(|s| s.context_cache == CachePlacement::Primary),
        })
    }
}

/// Designed Offload is on and, if the manifest limits it to Model
/// Families, this Model's Family is one of them: its name and, where the
/// manifest states the Families' architectures, its architecture too (41).
fn designed_offload_applies(m: &EngineManifest, model: &StoredModel) -> bool {
    let o = &m.designed_offload;
    let r = &model.record;
    o.enabled
        && (o.model_families.is_empty()
            || r.family.matches(
                &o.model_families,
                &o.model_architectures,
                r.architecture.as_deref(),
            ))
}

impl FootprintEstimates for Estimator {
    fn per_device(&self, launch_profile_id: &str) -> Option<BTreeMap<String, u64>> {
        let p = self.inner.profiles.get(launch_profile_id)?;
        let e = self.estimate(&Draft::from(&p)).ok()?;
        Some(
            e.devices
                .into_iter()
                .map(|d| (d.device_id, d.vram_bytes))
                .collect(),
        )
    }
}
