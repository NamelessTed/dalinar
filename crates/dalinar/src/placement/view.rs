//! `POST /api/device-options`: what the Launch Profile editor may offer for
//! a set of Devices on one Engine Build. Every Host Device (and whether this
//! Build can use it), whether several may be chosen, and, for more than
//! one, every Split Mode with the reasons it is greyed out, the default
//! Split Mode, and the split by free VRAM the Engine gets unless the user
//! sets percentages.

use serde::{Deserialize, Serialize};

use super::{
    device_reason, multiple_devices_reason, percentages, split_mode_reasons, uses_proportions,
    valid_split_modes,
};
use crate::catalog::manifest::{Build, EngineManifest, SupportLevel};
use crate::devices::{Device, DeviceKind, HostSnapshot};

/// The editor's current choice.
#[derive(Debug, Clone, Deserialize)]
pub struct DeviceChoice {
    pub engine_id: String,
    pub build_id: String,
    /// The chosen Devices in priority order (may be empty).
    #[serde(default)]
    pub devices: Vec<String>,
    /// The Split Mode the editor has picked, if any; answered as
    /// `split_mode` when it is still valid.
    #[serde(default)]
    pub split_mode: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DeviceOptions {
    pub engine_id: String,
    pub build_id: String,
    pub multiple_devices: MultipleDevices,
    /// Every Host Device, in the Host's order.
    pub devices: Vec<DeviceOption>,
    /// The first chosen Device.
    pub primary_device_id: Option<String>,
    /// Every Split Mode of the Engine when more than one Device is chosen
    /// (empty otherwise), in manifest order.
    pub split_modes: Vec<SplitModeOption>,
    /// The asked-for Split Mode if valid, else the first valid one.
    pub split_mode: Option<String>,
    /// The default split, chosen Devices in order: each one's free VRAM
    /// now. Empty for fewer than two Devices.
    pub default_split_percentages: Vec<DefaultShare>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MultipleDevices {
    pub supported: bool,
    /// Why several Devices can't be chosen.
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DeviceOption {
    pub device_id: String,
    pub name: String,
    pub kind: DeviceKind,
    pub selectable: bool,
    pub reason: Option<String>,
    /// Position in the chosen list (0 = Primary Device), if chosen.
    pub chosen_at: Option<usize>,
    pub free_bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct SplitModeOption {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub support_level: SupportLevel,
    pub available: bool,
    /// Why it is greyed out (empty when available).
    pub reasons: Vec<String>,
    /// Whether per-Device percentages apply (otherwise it splits evenly).
    pub uses_proportions: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct DefaultShare {
    pub device_id: String,
    pub percent: u32,
}

impl DeviceOptions {
    /// `chosen` are the chosen Devices found on the Host, in order (unknown
    /// ids are left out by the caller).
    pub fn new(
        m: &EngineManifest,
        build: &Build,
        host: &HostSnapshot,
        chosen: &[Device],
        asked: Option<&str>,
    ) -> Self {
        let reason = multiple_devices_reason(m);
        let devices = host
            .devices
            .iter()
            .map(|d| {
                let why = device_reason(m, build, d);
                DeviceOption {
                    device_id: d.id.clone(),
                    name: d.name.clone(),
                    kind: d.kind,
                    selectable: why.is_none(),
                    reason: why,
                    chosen_at: chosen.iter().position(|c| c.id == d.id),
                    free_bytes: d.vram_free_bytes(),
                }
            })
            .collect();
        let several = chosen.len() > 1;
        let split_modes = if several {
            m.multi_device
                .split_modes
                .iter()
                .map(|s| {
                    let reasons = split_mode_reasons(m, build, s, chosen);
                    SplitModeOption {
                        id: s.id.clone(),
                        name: s.name.clone(),
                        description: s.description.clone(),
                        support_level: s.support_level.unwrap_or(m.engine.support_level),
                        available: reasons.is_empty(),
                        reasons,
                        uses_proportions: uses_proportions(s),
                    }
                })
                .collect()
        } else {
            vec![]
        };
        let valid = if several {
            valid_split_modes(m, build, chosen)
        } else {
            vec![]
        };
        let split_mode = asked
            .and_then(|a| valid.iter().find(|s| s.id == a))
            .or(valid.first())
            .map(|s| s.id.clone());
        let default_split_percentages = if several {
            chosen
                .iter()
                .zip(percentages(chosen, &[]))
                .map(|(d, percent)| DefaultShare {
                    device_id: d.id.clone(),
                    percent,
                })
                .collect()
        } else {
            vec![]
        };
        Self {
            engine_id: m.engine.id.clone(),
            build_id: build.id.clone(),
            multiple_devices: MultipleDevices {
                supported: reason.is_none(),
                reason,
            },
            devices,
            primary_device_id: chosen.first().map(|d| d.id.clone()),
            split_modes,
            split_mode,
            default_split_percentages,
        }
    }
}
