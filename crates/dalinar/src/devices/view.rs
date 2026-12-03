//! The JSON shape of the Host as seen by API and streaming clients.
//!
//! Used by `GET /api/host` and the `host` topic on `GET /api/events`, so both
//! always agree.

use serde::Serialize;

use super::{DeviceKind, HostSnapshot};

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HostView {
    pub hostname: String,
    pub ram: RamView,
    pub devices: Vec<DeviceView>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RamView {
    pub total_bytes: u64,
    pub free_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DeviceView {
    pub id: String,
    /// Position in the Device list, for short labels like `R9700 · 1`.
    pub index: usize,
    pub name: String,
    pub kind: DeviceKind,
    pub architecture: Option<String>,
    pub vram_total_bytes: u64,
    pub vram_used_bytes: u64,
    pub vram_free_bytes: u64,
    pub load_percent: Option<u8>,
    pub temperature_c: Option<f32>,
    pub power_w: Option<f32>,
}

impl From<&HostSnapshot> for HostView {
    fn from(s: &HostSnapshot) -> Self {
        Self {
            hostname: s.hostname.clone(),
            ram: RamView {
                total_bytes: s.ram.total_bytes,
                free_bytes: s.ram.free_bytes,
            },
            devices: s
                .devices
                .iter()
                .enumerate()
                .map(|(index, d)| DeviceView {
                    id: d.id.clone(),
                    index,
                    name: d.name.clone(),
                    kind: d.kind,
                    architecture: d.architecture.clone(),
                    vram_total_bytes: d.vram_total_bytes,
                    vram_used_bytes: d.vram_used_bytes,
                    vram_free_bytes: d.vram_free_bytes(),
                    load_percent: d.load_percent,
                    temperature_c: d.temperature_c,
                    power_w: d.power_w,
                })
                .collect(),
        }
    }
}
