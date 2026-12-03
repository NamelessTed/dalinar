//! The real Device Probe (amdgpu sysfs + /proc) against fake filesystem roots.
//!
//! The tree written here mirrors what the real desktop Host exposes
//! (RX 9060 XT on card1, integrated Radeon 610M on card0), trimmed to the
//! files the probe reads.

use std::fs;
use std::path::{Path, PathBuf};

use dalinar::devices::sysfs::SysfsDeviceProbe;
use dalinar::devices::{DeviceKind, DeviceProbe};
use tempfile::TempDir;

const MIB: u64 = 1024 * 1024;

struct FakeRoot {
    dir: TempDir,
}

impl FakeRoot {
    fn new() -> Self {
        let r = Self {
            dir: tempfile::tempdir().unwrap(),
        };
        r.write("proc/sys/kernel/hostname", "NamelessPC\n");
        r.write(
            "proc/meminfo",
            "MemTotal:       64953224 kB\nMemFree:        35093100 kB\nMemAvailable:   51645144 kB\nBuffers:          123 kB\n",
        );
        r.write(
            "usr/share/libdrm/amdgpu.ids",
            "# List of AMDGPU IDs\n#\n1.0.0\n164E,\tD8,\tAMD Radeon 610M\n164E,\tDB,\tAMD Radeon 610M\n7590,\tC0,\tAMD Radeon RX 9060 XT\n7590,\tC1,\tAMD Radeon RX 9060 XT LP\n7590,\tC7,\tAMD Radeon RX 9060\n",
        );
        r.write(
            "usr/share/hwdata/pci.ids",
            "# pci.ids\n1000  Broadcom / LSI\n\t164e  Not an AMD GPU\n1002  Advanced Micro Devices, Inc. [AMD/ATI]\n\t164e  Raphael [Radeon 610M]\n\t7550  Navi 48 [Radeon RX 9070/9070 XT/9070 GRE]\n\t\t1002 0000  subsystem line\n\t7590  Navi 44 [Radeon RX 9050 / 9060 XT]\n\t7777  Some Codename\n1003  ULSI Systems\n",
        );
        r
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn write(&self, rel: &str, contents: &str) {
        let p: PathBuf = self.dir.path().join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, contents).unwrap();
    }

    fn rm(&self, rel: &str) {
        fs::remove_file(self.dir.path().join(rel)).unwrap();
    }

    /// The RX 9060 XT as card1 at 0000:03:00.0.
    fn add_rx9060xt(&self) {
        let d = "sys/class/drm/card1/device/";
        self.write(
            &format!("{d}uevent"),
            "DRIVER=amdgpu\nPCI_CLASS=30000\nPCI_ID=1002:7590\nPCI_SLOT_NAME=0000:03:00.0\n",
        );
        self.write(&format!("{d}vendor"), "0x1002\n");
        self.write(&format!("{d}device"), "0x7590\n");
        self.write(&format!("{d}revision"), "0xc0\n");
        self.write(&format!("{d}mem_info_vram_total"), "17095983104\n");
        self.write(&format!("{d}mem_info_vram_used"), "1951703040\n");
        self.write(&format!("{d}mem_info_vis_vram_total"), "17095983104\n");
        self.write(&format!("{d}mem_info_vram_vendor"), "samsung\n");
        self.write(&format!("{d}board_info"), "type : oam\n");
        self.write(&format!("{d}gpu_busy_percent"), "7\n");
        self.write(&format!("{d}hwmon/hwmon2/name"), "amdgpu\n");
        self.write(&format!("{d}hwmon/hwmon2/temp1_input"), "37000\n");
        self.write(&format!("{d}hwmon/hwmon2/power1_average"), "27000000\n");
        // Card and render numbering don't line up (research/podman.md §2).
        self.write(&format!("{d}drm/card1/dev"), "226:1\n");
        self.write(&format!("{d}drm/renderD128/dev"), "226:128\n");
        self.write("sys/class/drm/card1-DP-1/status", "connected\n");
        self.write(
            "sys/class/kfd/kfd/topology/nodes/1/properties",
            "cpu_cores_count 0\nsimd_count 64\ngfx_target_version 120000\nvendor_id 4098\ndevice_id 30096\nlocation_id 768\ndomain 0\n",
        );
    }

    /// The integrated Radeon 610M as card0 at 0000:6d:00.0 (revision CB is
    /// not listed in amdgpu.ids, as on the real Host).
    fn add_radeon_610m(&self) {
        let d = "sys/class/drm/card0/device/";
        self.write(
            &format!("{d}uevent"),
            "DRIVER=amdgpu\nPCI_CLASS=30000\nPCI_ID=1002:164E\nPCI_SLOT_NAME=0000:6d:00.0\n",
        );
        self.write(&format!("{d}vendor"), "0x1002\n");
        self.write(&format!("{d}device"), "0x164e\n");
        self.write(&format!("{d}revision"), "0xcb\n");
        self.write(&format!("{d}mem_info_vram_total"), "536870912\n");
        self.write(&format!("{d}mem_info_vram_used"), "16736256\n");
        self.write(&format!("{d}mem_info_vis_vram_total"), "536870912\n");
        self.write(&format!("{d}gpu_busy_percent"), "0\n");
        self.write(&format!("{d}hwmon/hwmon3/name"), "amdgpu\n");
        self.write(&format!("{d}hwmon/hwmon3/temp1_input"), "38000\n");
        self.write(&format!("{d}hwmon/hwmon3/power1_input"), "44835000\n");
        self.write(&format!("{d}drm/card0/dev"), "226:0\n");
        self.write(&format!("{d}drm/renderD129/dev"), "226:129\n");
        self.write("sys/class/drm/card0-HDMI-A-2/status", "connected\n");
        self.write(
            "sys/class/kfd/kfd/topology/nodes/2/properties",
            "cpu_cores_count 0\nsimd_count 4\ngfx_target_version 100306\nvendor_id 4098\ndevice_id 5710\nlocation_id 27904\ndomain 0\n",
        );
    }

    fn probe(&self) -> SysfsDeviceProbe {
        SysfsDeviceProbe::with_root(self.path())
    }
}

#[test]
fn finds_the_desktop_rx_9060_xt_and_integrated_610m() {
    let root = FakeRoot::new();
    root.add_radeon_610m();
    root.add_rx9060xt();
    root.write(
        "sys/class/kfd/kfd/topology/nodes/0/properties",
        "cpu_cores_count 16\nsimd_count 0\n",
    );

    let host = root.probe().snapshot().unwrap();

    assert_eq!(host.hostname, "NamelessPC");
    assert_eq!(host.ram.total_bytes, 64953224 * 1024);
    assert_eq!(host.ram.free_bytes, 51645144 * 1024);
    assert_eq!(host.devices.len(), 2, "{:#?}", host.devices);

    // Ordered by PCI address, so the order survives card renumbering.
    let dgpu = &host.devices[0];
    assert_eq!(dgpu.id, "0000:03:00.0");
    assert_eq!(dgpu.name, "AMD Radeon RX 9060 XT");
    assert_eq!(dgpu.kind, DeviceKind::Discrete);
    assert_eq!(dgpu.architecture.as_deref(), Some("gfx1200"));
    assert_eq!(dgpu.vram_total_bytes, 17095983104);
    assert_eq!(dgpu.vram_used_bytes, 1951703040);
    assert_eq!(dgpu.load_percent, Some(7));
    assert_eq!(dgpu.temperature_c, Some(37.0));
    assert_eq!(dgpu.power_w, Some(27.0));
    assert_eq!(dgpu.render_node.as_deref(), Some("/dev/dri/renderD128"));

    let igpu = &host.devices[1];
    assert_eq!(igpu.id, "0000:6d:00.0");
    assert_eq!(igpu.name, "AMD Radeon 610M");
    assert_eq!(igpu.kind, DeviceKind::Integrated);
    assert_eq!(igpu.architecture.as_deref(), Some("gfx1036"));
    assert_eq!(igpu.vram_total_bytes, 512 * MIB);
    assert_eq!(igpu.temperature_c, Some(38.0));
    // APU hwmon power is the whole SoC package, not the GPU.
    assert_eq!(igpu.power_w, None);
    assert_eq!(igpu.render_node.as_deref(), Some("/dev/dri/renderD129"));
}

#[test]
fn a_host_without_gpus_has_no_devices_but_still_reports_ram() {
    let root = FakeRoot::new();
    let host = root.probe().snapshot().unwrap();
    assert!(host.devices.is_empty());
    assert_eq!(host.ram.total_bytes, 64953224 * 1024);
}

#[test]
fn ignores_non_amdgpu_cards_and_connectors() {
    let root = FakeRoot::new();
    root.add_rx9060xt();
    root.write(
        "sys/class/drm/card2/device/uevent",
        "DRIVER=i915\nPCI_SLOT_NAME=0000:00:02.0\n",
    );
    root.write("sys/class/drm/card2/device/mem_info_vram_total", "1\n");

    let host = root.probe().snapshot().unwrap();
    let ids: Vec<_> = host.devices.iter().map(|d| d.id.as_str()).collect();
    assert_eq!(ids, ["0000:03:00.0"]);
}

#[test]
fn falls_back_to_pci_ids_then_to_the_pci_id_for_the_name() {
    let root = FakeRoot::new();
    root.add_rx9060xt();
    // A Navi 48 card (not in our trimmed amdgpu.ids) and an unknown one.
    for (card, dev, slot) in [
        ("card2", "0x7550", "0000:04:00.0"),
        ("card3", "0x7777", "0000:05:00.0"),
        ("card4", "0x9999", "0000:06:00.0"),
    ] {
        let d = format!("sys/class/drm/{card}/device/");
        root.write(
            &format!("{d}uevent"),
            &format!("DRIVER=amdgpu\nPCI_SLOT_NAME={slot}\n"),
        );
        root.write(&format!("{d}vendor"), "0x1002\n");
        root.write(&format!("{d}device"), &format!("{dev}\n"));
        root.write(&format!("{d}revision"), "0xc0\n");
        root.write(&format!("{d}mem_info_vram_total"), "17095983104\n");
        root.write(&format!("{d}mem_info_vram_used"), "0\n");
        root.write(&format!("{d}mem_info_vram_vendor"), "hynix\n");
    }

    let host = root.probe().snapshot().unwrap();
    let names: Vec<_> = host.devices.iter().map(|d| d.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "AMD Radeon RX 9060 XT",
            "AMD Radeon RX 9070/9070 XT/9070 GRE",
            "AMD Some Codename",
            "AMD GPU 1002:9999",
        ]
    );
}

#[test]
fn a_device_missing_optional_sensors_still_appears() {
    let root = FakeRoot::new();
    root.add_rx9060xt();
    root.rm("sys/class/drm/card1/device/gpu_busy_percent");
    root.rm("sys/class/drm/card1/device/hwmon/hwmon2/temp1_input");
    root.rm("sys/class/drm/card1/device/hwmon/hwmon2/power1_average");
    root.rm("sys/class/kfd/kfd/topology/nodes/1/properties");

    let d = &root.probe().snapshot().unwrap().devices[0];
    assert_eq!(d.name, "AMD Radeon RX 9060 XT");
    assert_eq!(
        (d.load_percent, d.temperature_c, d.power_w),
        (None, None, None)
    );
    assert_eq!(d.architecture, None);
}

/// The KFD topology's `unique_id` is the number ROCm's GPU UUID is made
/// from (`GPU-<unique_id as 16 hex digits>`, ARCHITECTURE "ROCm Devices (40)"),
/// so the Probe must read it off the same `properties` file it already opens
/// for the architecture — the carried identity `GpuDevice` needs (51).
#[test]
fn reads_the_kfd_unique_id_from_the_properties_it_already_walks_past() {
    let root = FakeRoot::new();
    root.add_radeon_610m();
    root.add_rx9060xt();
    // Same node bytes the fixtures write, with `unique_id` added: the 9060
    // XT reports one, the 610M reports 0 (no stable name, ticket 43).
    root.write(
        "sys/class/kfd/kfd/topology/nodes/1/properties",
        "cpu_cores_count 0\nsimd_count 64\ngfx_target_version 120000\nvendor_id 4098\ndevice_id 30096\nlocation_id 768\ndomain 0\nunique_id 12230068713968684094\n",
    );
    root.write(
        "sys/class/kfd/kfd/topology/nodes/2/properties",
        "cpu_cores_count 0\nsimd_count 4\ngfx_target_version 100306\nvendor_id 4098\ndevice_id 5710\nlocation_id 27904\ndomain 0\nunique_id 0\n",
    );

    let host = root.probe().snapshot().unwrap();
    let dgpu = &host.devices[0];
    assert_eq!(dgpu.unique_id, Some(0xa9b9_eeb2_9ab8_cc3e), "the 9060 XT");
    let igpu = &host.devices[1];
    assert_eq!(
        igpu.unique_id, None,
        "0 means no unique_id, not GPU-0000000000000000"
    );
}

/// Honest absence: no `unique_id` key, and no KFD node at all, both give no
/// id — never a zero-filled guess that would name a GPU ROCm cannot see.
#[test]
fn a_card_with_no_kfd_unique_id_reports_no_id_never_a_zero_guess() {
    let root = FakeRoot::new();
    root.add_rx9060xt();
    // The fixture's topology node has no `unique_id` line at all.
    let host = root.probe().snapshot().unwrap();
    let without_key = &host.devices[0];
    assert_eq!(without_key.unique_id, None);

    // And a card the KFD topology does not list at all: still a Device,
    // still no id.
    root.rm("sys/class/kfd/kfd/topology/nodes/1/properties");
    let without_node = &root.probe().snapshot().unwrap().devices[0];
    assert_eq!(without_node.unique_id, None);
    assert_eq!(without_node.name, "AMD Radeon RX 9060 XT");
}

#[test]
fn unreadable_meminfo_is_an_error() {
    let root = FakeRoot::new();
    root.rm("proc/meminfo");
    assert!(root.probe().snapshot().is_err());
}

/// Run on the real Host with `cargo test -p dalinar --test sysfs_probe -- --ignored --nocapture`.
#[test]
#[ignore = "reads the real Host's sysfs"]
fn real_host() {
    let host = SysfsDeviceProbe::default().snapshot().unwrap();
    println!("{host:#?}");
    assert!(host.ram.total_bytes > 0);
}
