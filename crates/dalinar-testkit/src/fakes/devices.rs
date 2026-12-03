//! Ready-made Devices and Hosts for fakes.
//!
//! Presets return plain structs, so tests tweak them with struct update
//! syntax: `Device { vram_used_bytes: 12 * GIB, ..r9700(1) }`.

use dalinar::devices::{Device, DeviceKind, HostSnapshot, Ram};

pub const GIB: u64 = 1024 * 1024 * 1024;
pub const MIB: u64 = 1024 * 1024;

fn pci(slot: usize) -> String {
    format!("0000:{:02x}:00.0", 3 + slot)
}

/// `/dev/dri/renderD<minor>`. Presets use 128 + slot (discrete) and
/// 129 + slot (integrated), like the desktop Host.
pub fn render_node(minor: usize) -> String {
    format!("/dev/dri/renderD{minor}")
}

/// Radeon AI PRO R9700, 32 GB, idle. `slot` makes the id unique.
pub fn r9700(slot: usize) -> Device {
    Device {
        id: pci(slot),
        name: "AMD Radeon AI PRO R9700".into(),
        kind: DeviceKind::Discrete,
        architecture: Some("gfx1201".into()),
        vram_total_bytes: 32 * GIB,
        vram_used_bytes: 300 * MIB,
        load_percent: Some(0),
        temperature_c: Some(35.0),
        power_w: Some(20.0),
        render_node: Some(render_node(128 + slot)),
        // No KFD `unique_id` reported by the fake Probe.
        unique_id: None,
    }
}

/// Radeon RX 9060 XT, 16 GB, idle.
pub fn rx9060xt(slot: usize) -> Device {
    Device {
        id: pci(slot),
        name: "AMD Radeon RX 9060 XT".into(),
        kind: DeviceKind::Discrete,
        architecture: Some("gfx1200".into()),
        vram_total_bytes: 16 * GIB,
        vram_used_bytes: 1900 * MIB,
        load_percent: Some(5),
        temperature_c: Some(37.0),
        power_w: Some(27.0),
        render_node: Some(render_node(128 + slot)),
        // No KFD `unique_id` reported by the fake Probe.
        unique_id: None,
    }
}

/// Integrated Radeon 610M with a 512 MB carve-out.
pub fn radeon_610m(slot: usize) -> Device {
    Device {
        id: format!("0000:{:02x}:00.0", 0x6d + slot),
        name: "AMD Radeon 610M".into(),
        kind: DeviceKind::Integrated,
        architecture: Some("gfx1036".into()),
        vram_total_bytes: 512 * MIB,
        vram_used_bytes: 16 * MIB,
        load_percent: Some(0),
        temperature_c: Some(38.0),
        power_w: None,
        render_node: Some(render_node(129 + slot)),
        // No KFD `unique_id` reported by the fake Probe.
        unique_id: None,
    }
}

/// A Host named `test-host` with 64 GiB RAM (48 GiB free) and `devices`.
pub fn fake_host(devices: Vec<Device>) -> HostSnapshot {
    HostSnapshot {
        hostname: "test-host".into(),
        ram: Ram {
            total_bytes: 64 * GIB,
            free_bytes: 48 * GIB,
        },
        devices,
    }
}
