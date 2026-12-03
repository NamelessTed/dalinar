//! The JSON shape of a Footprint Estimate, as `POST /api/footprint-estimates`
//! and `GET /api/launch-profiles/{id}/footprint-estimate` answer it.
//!
//! Per Device from the start (ticket 10 adds several Devices and split
//! proportions), then system RAM, then warnings. Byte sizes are `*_bytes`.

use serde::Serialize;

use crate::devices::DeviceKind;
use crate::instances::view::InstanceState;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FootprintView {
    pub engine_id: String,
    pub model_id: String,
    /// With several Devices, the Split Mode the estimate divides by.
    pub split_mode: Option<String>,
    /// Whether the Engine's Designed Offload applies to this Model (its
    /// Family is one the manifest names, or it names none).
    pub designed_offload: bool,
    /// The Model's layer count, if its header says, and how many of them
    /// the estimate puts on the GPU.
    pub model_layers: Option<u64>,
    pub layers_on_gpu: Option<u64>,
    /// The Launch Profile's Devices, Primary Device first.
    pub devices: Vec<DeviceEstimate>,
    pub ram: RamEstimate,
    /// Predicted VRAM across the Devices (integrated ones included).
    pub vram_bytes: u64,
    /// `vram_bytes` + `ram.bytes`.
    pub total_bytes: u64,
    /// Never a refusal: a launch goes ahead whatever is listed here.
    pub warnings: Vec<Warning>,
    /// Facts worth knowing that aren't a problem, e.g. `offloaded_to_ram`
    /// when the GPU-layers setting leaves layers in system RAM on purpose
    /// (SPEC-A-10: the spec's rule without Designed Offload is VRAM only).
    pub notes: Vec<Warning>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DeviceEstimate {
    pub device_id: String,
    pub name: String,
    pub kind: DeviceKind,
    /// `vram`, or `system_ram` for an integrated Device, whose memory is
    /// system RAM.
    pub counts_against: &'static str,
    /// This Device's share of the Model in percent, with several Devices
    /// (`null` for one).
    pub split_percent: Option<u32>,
    pub weights_bytes: u64,
    /// `null` when the Model's header doesn't say enough to estimate it.
    pub context_cache_bytes: Option<u64>,
    pub compute_buffer_bytes: u64,
    pub overhead_bytes: u64,
    /// The Drafter's weights and its own context cache (Primary Device
    /// only; 0 without one, 16).
    pub drafter_bytes: u64,
    /// The Vision Projector, on the Primary Device only (17).
    pub projector_bytes: u64,
    /// What the Engine takes on this Device up front whatever the Model
    /// needs (its declared fraction of the Device's total VRAM), if it does.
    pub engine_reserved_bytes: Option<u64>,
    /// Predicted memory on this Device: the sum of the above, or what the
    /// Engine takes up front when that is more.
    pub vram_bytes: u64,
    /// Free right now: the Device's free VRAM (system RAM for an integrated
    /// Device) less `reserved_bytes`.
    pub free_bytes: u64,
    /// What Instances still loading on this Device are expected to take on
    /// top of what they already hold.
    pub reserved_bytes: u64,
    /// Designed Offload: what is expected to go to system RAM because it
    /// doesn't fit here. Normal for such an Engine, never a warning.
    pub designed_offload_bytes: u64,
    /// Other Instances on this Device.
    pub shared_with: Vec<SharedWith>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SharedWith {
    pub instance_id: String,
    pub launch_profile_id: String,
    pub name: String,
    pub state: InstanceState,
    /// Counted in the Device's `reserved_bytes` (non-zero only while it is
    /// still starting).
    pub reserved_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RamEstimate {
    /// Weights of the layers left off the GPU.
    pub weights_bytes: u64,
    /// Their context cache (`null` when not estimable).
    pub context_cache_bytes: Option<u64>,
    pub overhead_bytes: u64,
    /// Reserved by settings, e.g. a host prompt cache.
    pub settings_bytes: u64,
    /// Predicted system RAM: the sum of the above.
    pub bytes: u64,
    /// Integrated Devices' predicted memory, which is system RAM too.
    pub integrated_devices_bytes: u64,
    /// Free system RAM right now, less `reserved_bytes`.
    pub free_bytes: u64,
    /// What Instances still loading are expected to take.
    pub reserved_bytes: u64,
}

/// A reason to look twice. Never blocks a launch.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Warning {
    /// `vram_exceeds_free`, `ram_exceeds_free`, `total_exceeds_free`,
    /// `extra_args_may_override`, `estimate_incomplete`; as a note,
    /// `offloaded_to_ram`.
    pub code: &'static str,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
}

/// `12.3 GB` / `512 MB` (binary units, written as the web UI writes them),
/// for warning messages.
pub fn size(bytes: u64) -> String {
    const MIB: f64 = 1024.0 * 1024.0;
    let mib = bytes as f64 / MIB;
    if mib >= 1024.0 {
        format!("{:.1} GB", mib / 1024.0)
    } else {
        format!("{mib:.0} MB")
    }
}
