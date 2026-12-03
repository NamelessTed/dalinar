//! Device Probe module: the Host's Devices and RAM.
//!
//! The outside world (sysfs, `/proc`) is reached only through the
//! [`DeviceProbe`] trait. The real adapter is [`sysfs::SysfsDeviceProbe`];
//! tests use `dalinar_testkit::FakeDeviceProbe`.

use serde::Serialize;

pub mod monitor;
pub mod sysfs;
pub mod view;

/// Event-bus topic carrying the current [`view::HostView`].
pub const HOST_TOPIC: &str = "host";

/// Whether a Device has its own VRAM or borrows it from system RAM.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DeviceKind {
    Discrete,
    Integrated,
}

/// One GPU on the Host, as seen at one moment.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Device {
    /// Stable identifier (the PCI address, e.g. `0000:03:00.0`).
    pub id: String,
    /// Marketing name, e.g. `AMD Radeon RX 9060 XT`.
    pub name: String,
    pub kind: DeviceKind,
    /// GPU architecture, e.g. `gfx1200`, when known.
    pub architecture: Option<String>,
    pub vram_total_bytes: u64,
    pub vram_used_bytes: u64,
    /// GPU load 0–100, when the driver reports it.
    pub load_percent: Option<u8>,
    /// Edge temperature in °C, when reported.
    pub temperature_c: Option<f32>,
    /// GPU power draw in watts, when known (never for integrated Devices,
    /// whose sensor covers the whole SoC).
    pub power_w: Option<f32>,
    /// The DRM render node (`/dev/dri/renderD128`) that gives a container
    /// this Device and no other. Card and render numbers don't line up, so
    /// it's found through the PCI device, never guessed from the card.
    pub render_node: Option<String>,
    /// The KFD topology's `unique_id`, the number ROCm reports as
    /// `GPU-<unique_id as 16 hex digits>` — the only stable name a ROCm
    /// container can be given for this GPU (43). `None` when the topology
    /// has no node for it or reports 0 (the integrated 610M has none),
    /// never a zero-filled guess.
    pub unique_id: Option<u64>,
}

impl Device {
    pub fn vram_free_bytes(&self) -> u64 {
        self.vram_total_bytes.saturating_sub(self.vram_used_bytes)
    }
}

/// System RAM of the Host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Ram {
    pub total_bytes: u64,
    /// Memory available for new allocations (`MemAvailable`).
    pub free_bytes: u64,
}

/// Everything the Device Probe knows about the Host at one moment.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HostSnapshot {
    pub hostname: String,
    pub ram: Ram,
    /// Devices in a stable order (the order the probe discovered them).
    pub devices: Vec<Device>,
}

#[derive(Debug)]
pub struct ProbeError(pub String);

impl std::fmt::Display for ProbeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "device probe failed: {}", self.0)
    }
}

impl std::error::Error for ProbeError {}

/// Outside-world seam for GPU and RAM discovery.
///
/// Implementations must be cheap enough to call about once a second; they
/// are called from blocking contexts (`spawn_blocking`).
pub trait DeviceProbe: Send + Sync + 'static {
    fn snapshot(&self) -> Result<HostSnapshot, ProbeError>;

    /// The VRAM the given Host processes currently hold, per Device (18).
    ///
    /// Honest absence: `vram_total_bytes == None` means the accounting
    /// could not be read (the processes belong to another user, e.g. a
    /// Podman run by someone else; the service's own rootless containers
    /// are readable, even on a subuid, since it owns their user namespace),
    /// *not* "zero".
    /// Implementations read `/proc/<pid>/fdinfo` DRM memory accounting.
    fn memory_used_by(&self, _pids: &[u32]) -> ProcessMemory {
        ProcessMemory::default()
    }

    /// The Host's own non-loopback network addresses (link-local left
    /// out), for the URLs and certificate names network access offers
    /// (STD-7). None by default.
    fn lan_addresses(&self) -> Vec<std::net::IpAddr> {
        Vec::new()
    }
}

/// What the Device Probe can attribute of VRAM use to a set of Host
/// processes, from the kernel's per-process DRM memory accounting.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ProcessMemory {
    /// Total across Devices; `None` when no process's accounting was
    /// readable (not: read as zero).
    pub vram_total_bytes: Option<u64>,
    /// Per Device (Device id = PCI address), Devices with a reading only.
    pub vram_by_device: std::collections::BTreeMap<String, u64>,
}
