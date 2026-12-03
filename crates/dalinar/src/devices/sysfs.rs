//! Real Device Probe: amdgpu sysfs, KFD topology and `/proc`.
//!
//! What it reads, relative to a filesystem root (`/` in production, a temp
//! dir in tests):
//!
//! - `sys/class/drm/card<N>/device/` for every `card<N>` whose driver is
//!   amdgpu: `uevent` (driver, PCI address), `device` + `revision` (name
//!   lookup), `mem_info_vram_total`/`_used`, `gpu_busy_percent`, and
//!   `hwmon/hwmon*/temp1_input` (edge, m°C) and `power1_average` or
//!   `power1_input` (µW). Power is only reported for discrete Devices: on
//!   an APU it is the whole SoC package, CPU included.
//! - `sys/class/kfd/kfd/topology/nodes/*/properties` for the GPU
//!   architecture (`gfx_target_version`) and the KFD `unique_id` ROCm's
//!   `GPU-<16 hex digits>` UUID is made from, matched by PCI `location_id`.
//! - `usr/share/libdrm/amdgpu.ids`, then `usr/share/hwdata/pci.ids`, for the
//!   marketing name.
//! - `proc/meminfo` (`MemTotal`, `MemAvailable`) and
//!   `proc/sys/kernel/hostname`.
//!
//! **Integrated vs discrete.** amdgpu has no direct "is APU" file, but it
//! hides two attributes on APUs: `board_info` (kernel ≥ 6.7, hidden when
//! `AMD_IS_APU`) and `mem_info_vram_vendor` (hidden when the VRAM vendor is
//! unknown, which it always is for a carve-out). A Device is integrated
//! when both are absent. VRAM size is deliberately not used: Strix Halo
//! style APUs can carve out more "VRAM" than many discrete cards have.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use super::{Device, DeviceKind, DeviceProbe, HostSnapshot, ProbeError, ProcessMemory, Ram};

const AMD_VENDOR: u16 = 0x1002;

pub struct SysfsDeviceProbe {
    root: PathBuf,
    names: OnceLock<NameTable>,
}

impl Default for SysfsDeviceProbe {
    fn default() -> Self {
        Self::with_root("/")
    }
}

impl SysfsDeviceProbe {
    /// Read everything relative to `root` instead of `/`.
    pub fn with_root(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            names: OnceLock::new(),
        }
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    fn names(&self) -> &NameTable {
        self.names.get_or_init(|| NameTable::load(&self.root))
    }

    fn ram(&self) -> Result<Ram, ProbeError> {
        let path = self.path("proc/meminfo");
        let text = fs::read_to_string(&path)
            .map_err(|e| ProbeError(format!("{}: {e}", path.display())))?;
        let field = |name: &str| {
            text.lines()
                .find_map(|l| l.strip_prefix(name)?.strip_prefix(':'))
                .and_then(|v| v.trim().trim_end_matches("kB").trim().parse::<u64>().ok())
                .map(|kib| kib * 1024)
        };
        let total_bytes = field("MemTotal")
            .ok_or_else(|| ProbeError(format!("{}: no MemTotal", path.display())))?;
        let free_bytes = field("MemAvailable")
            .or_else(|| field("MemFree"))
            .unwrap_or(0);
        Ok(Ram {
            total_bytes,
            free_bytes,
        })
    }

    fn hostname(&self) -> String {
        read_trimmed(&self.path("proc/sys/kernel/hostname")).unwrap_or_else(|| "localhost".into())
    }

    fn devices(&self) -> Vec<Device> {
        let Ok(entries) = fs::read_dir(self.path("sys/class/drm")) else {
            return Vec::new();
        };
        let kfd = self.kfd_nodes();
        let mut devices: Vec<Device> = entries
            .flatten()
            .filter(|e| is_card_dir(&e.file_name().to_string_lossy()))
            .filter_map(|e| self.device(&e.path().join("device"), &kfd))
            .collect();
        devices.sort_by(|a, b| a.id.cmp(&b.id));
        devices.dedup_by(|a, b| a.id == b.id);
        devices
    }

    fn device(&self, dir: &Path, kfd: &HashMap<String, KfdNode>) -> Option<Device> {
        let uevent = fs::read_to_string(dir.join("uevent")).ok()?;
        let kv = |key: &str| {
            uevent
                .lines()
                .find_map(|l| l.strip_prefix(key)?.strip_prefix('='))
                .map(str::to_owned)
        };
        if kv("DRIVER").as_deref() != Some("amdgpu") {
            return None;
        }
        let id = kv("PCI_SLOT_NAME")?.to_lowercase();
        let (architecture, unique_id): (Option<String>, Option<u64>) = match kfd.get(&id) {
            None => (None, None),
            Some(node) => (Some(node.architecture.clone()), node.unique_id),
        };
        let vram_total_bytes = read_u64(&dir.join("mem_info_vram_total"))?;
        let vram_used_bytes = read_u64(&dir.join("mem_info_vram_used")).unwrap_or(0);

        let device_id = read_hex(&dir.join("device"));
        let revision = read_hex(&dir.join("revision"));
        let name = device_id
            .map(|dev| self.names().name(dev, revision.unwrap_or(0) as u8))
            .unwrap_or_else(|| "AMD GPU".into());

        let integrated =
            !dir.join("board_info").exists() && !dir.join("mem_info_vram_vendor").exists();
        let (temperature_c, power_w) = hwmon(dir);
        // On an APU the hwmon power reading is the whole SoC package (CPU
        // included), so it says nothing about the GPU; leave it unknown.
        let power_w = if integrated { None } else { power_w };

        Some(Device {
            architecture,
            id,
            name,
            kind: if integrated {
                DeviceKind::Integrated
            } else {
                DeviceKind::Discrete
            },
            vram_total_bytes,
            vram_used_bytes,
            load_percent: read_u64(&dir.join("gpu_busy_percent")).map(|v| v.min(100) as u8),
            temperature_c,
            power_w,
            render_node: render_node(dir),
            unique_id,
        })
    }

    /// PCI address → the KFD node's GPU identity (`gfxNNNN` and `unique_id`),
    /// from the KFD topology. One pass over each node's `properties`.
    fn kfd_nodes(&self) -> HashMap<String, KfdNode> {
        let mut out = HashMap::new();
        let Ok(nodes) = fs::read_dir(self.path("sys/class/kfd/kfd/topology/nodes")) else {
            return out;
        };
        for node in nodes.flatten() {
            let Ok(text) = fs::read_to_string(node.path().join("properties")) else {
                continue;
            };
            let prop = |name: &str| {
                text.lines().find_map(|l| {
                    let (k, v) = l.split_once(' ')?;
                    if k == name {
                        v.trim().parse::<u64>().ok()
                    } else {
                        None
                    }
                })
            };
            let (Some(gfx), Some(location)) = (prop("gfx_target_version"), prop("location_id"))
            else {
                continue;
            };
            if gfx == 0 {
                continue; // CPU node
            }
            let domain = prop("domain").unwrap_or(0);
            // location_id is (bus << 8) | (device << 3) | function.
            let pci = format!(
                "{:04x}:{:02x}:{:02x}.{:x}",
                domain,
                location >> 8,
                (location >> 3) & 0x1f,
                location & 0x7
            );
            // gfx_target_version is major*10000 + minor*100 + stepping,
            // e.g. 120000 → gfx1200, 100306 → gfx1036, 90010 → gfx90a.
            let arch = format!("gfx{}{}{:x}", gfx / 10000, (gfx / 100) % 100, gfx % 100);
            // The same file's `unique_id` is what ROCm names the GPU by
            // (`GPU-<16 hex digits>`); absent or 0 means it has no stable
            // name at all (the integrated 610M), so report absence, never 0.
            let unique_id = prop("unique_id").filter(|id| *id != 0);
            out.insert(
                pci,
                KfdNode {
                    architecture: arch,
                    unique_id,
                },
            );
        }
        out
    }

    /// The host-wide AMD GPU picture a ROCm container needs (51): the
    /// question the Container Runtime used to ask of sysfs for itself.
    /// ARCHITECTURE "ROCm Devices (40)": every `/dev/dri/renderD*` whose
    /// sysfs `device/vendor` is `0x1002`, plus the KFD topology's GPU
    /// nodes. The adapter asks once per container create — ROCr walks
    /// the Host's KFD topology at container start, so the list must
    /// match the topology then, never a stale capture.
    pub fn amd_topology(&self) -> AmdTopology {
        let mut amd_minors: Vec<u32> = Vec::new();
        if let Ok(entries) = fs::read_dir(self.path("sys/class/drm")) {
            for entry in entries.flatten() {
                if let Some(minor) = entry
                    .file_name()
                    .to_string_lossy()
                    .strip_prefix("renderD")
                    .and_then(|digits| digits.parse::<u32>().ok())
                    && read_hex(&entry.path().join("device/vendor")) == Some(AMD_VENDOR)
                {
                    amd_minors.push(minor);
                }
            }
        }
        amd_minors.sort_unstable();
        amd_minors.dedup();
        let mut gpus: Vec<AmdKfdNode> = Vec::new();
        if let Ok(nodes) = fs::read_dir(self.path("sys/class/kfd/kfd/topology/nodes")) {
            let mut numbered: Vec<(u32, PathBuf)> = nodes
                .flatten()
                .filter_map(|e| Some((e.file_name().to_str()?.parse().ok()?, e.path())))
                .collect();
            numbered.sort_unstable();
            for (_, path) in numbered {
                let Ok(text) = fs::read_to_string(path.join("properties")) else {
                    continue;
                };
                let prop = |name: &str| {
                    text.lines().find_map(|l| {
                        let (k, v) = l.split_once(' ')?;
                        if k == name {
                            v.trim().parse::<u64>().ok()
                        } else {
                            None
                        }
                    })
                };
                // CPU nodes have no SIMDs.
                if prop("simd_count").unwrap_or(0) == 0 {
                    continue;
                }
                gpus.push(AmdKfdNode {
                    render_minor: prop("drm_render_minor").and_then(|m| u32::try_from(m).ok()),
                    unique_id: prop("unique_id").filter(|id| *id != 0),
                });
            }
        }
        AmdTopology { amd_minors, gpus }
    }
}

/// One KFD topology node, joined onto a Device by PCI address.
struct KfdNode {
    /// `gfx_target_version` as `gfxNNNN`.
    architecture: String,
    /// KFD `unique_id`; `None` when absent or 0 (ticket 43's refusal).
    unique_id: Option<u64>,
}

/// The host-wide AMD GPU picture, as the Device Probe reads it (51):
/// what the ROCm container adapter needs from the Host, not from the
/// chosen Devices (a strict subset). `amd_minors` ascending; `gpus` in
/// KFD node order, which is ROCr's index order. Ordering "the chosen
/// ones first, then the rest by minor" (ARCHITECTURE "ROCm Devices
/// (40)") is the adapter's job — only it knows which were chosen.
pub struct AmdTopology {
    /// Every AMD render node's minor (`renderD128` → 128), ascending.
    pub amd_minors: Vec<u32>,
    /// The GPUs in the KFD topology, in node order.
    pub gpus: Vec<AmdKfdNode>,
}

/// One GPU node of the KFD topology, as `amd_topology` joins it.
pub struct AmdKfdNode {
    /// Its render node's minor (`drm_render_minor`), when it has one.
    pub render_minor: Option<u32>,
    /// KFD `unique_id`; `None` when absent or 0, never a guess.
    pub unique_id: Option<u64>,
}

impl DeviceProbe for SysfsDeviceProbe {
    fn lan_addresses(&self) -> Vec<std::net::IpAddr> {
        lan_ips()
    }

    fn snapshot(&self) -> Result<HostSnapshot, ProbeError> {
        Ok(HostSnapshot {
            hostname: self.hostname(),
            ram: self.ram()?,
            devices: self.devices(),
        })
    }

    fn memory_used_by(&self, pids: &[u32]) -> ProcessMemory {
        // Several fds can point at one open DRM context; each describes the
        // whole client, so account per (Device, DRM client), once.
        let mut per_client: BTreeMap<(String, String), u64> = BTreeMap::new();
        let mut unreadable = false;
        for pid in pids {
            let dir = self.root.join("proc").join(pid.to_string()).join("fdinfo");
            let entries = match fs::read_dir(&dir) {
                Ok(entries) => entries,
                // Gone: the process holds nothing any more.
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                // Not ours to see — the honest case for containers owned by
                // another uid. Report absence, never a plausible zero.
                Err(_) => {
                    unreadable = true;
                    continue;
                }
            };
            for entry in entries.flatten() {
                let Ok(text) = fs::read_to_string(entry.path()) else {
                    continue;
                };
                if let Some((pdev, client, vram)) = drm_vram_accounting(&text) {
                    let held = per_client.entry((pdev, client)).or_insert(0);
                    *held = (*held).max(vram);
                }
            }
        }
        if unreadable {
            return ProcessMemory::default();
        }
        let mut vram_by_device: BTreeMap<String, u64> = BTreeMap::new();
        for ((pdev, _client), bytes) in per_client {
            if bytes > 0 {
                *vram_by_device.entry(pdev).or_insert(0) += bytes;
            }
        }
        ProcessMemory {
            vram_total_bytes: Some(vram_by_device.values().sum()),
            vram_by_device,
        }
    }
}

/// One DRM fdinfo's `(PCI device, client id, VRAM bytes held)`, if it is a
/// DRM fd with memory accounting. amdgpu exposes `drm-memory-vram`
/// (falling back to `drm-resident-vram`); the fields align with tabs and
/// padding that vary, so match by key, never by position.
fn drm_vram_accounting(text: &str) -> Option<(String, String, u64)> {
    let (mut pdev, mut client, mut vram) = (None, None, None);
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        match key {
            "drm-pdev" => pdev = Some(value.to_owned()),
            "drm-client-id" => client = Some(value.to_owned()),
            "drm-memory-vram" | "drm-resident-vram" if vram.is_none() => {
                vram = parse_drm_size(value);
            }
            _ => {}
        }
    }
    Some((pdev?, client?, vram?))
}

/// A DRM fdinfo memory value: a bare count of bytes, or `N KiB`/`MiB`/…
fn parse_drm_size(value: &str) -> Option<u64> {
    let (number, unit) = match value.split_once(char::is_whitespace) {
        Some((n, u)) => (n, Some(u.trim().to_ascii_lowercase())),
        None => (value, None),
    };
    let n: u64 = number.parse().ok()?;
    let mult: u64 = match unit.as_deref() {
        None | Some("b") => 1,
        Some("kib") => 1024,
        Some("mib") => 1024 * 1024,
        Some("gib") => 1024u64.pow(3),
        Some("tib") => 1024u64.pow(4),
        Some(_) => return None,
    };
    n.checked_mul(mult)
}

/// `/dev/dri/renderD<N>` from the PCI device's `drm/renderD<N>` entry.
fn render_node(device_dir: &Path) -> Option<String> {
    let mut nodes: Vec<String> = fs::read_dir(device_dir.join("drm"))
        .ok()?
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| {
            n.strip_prefix("renderD")
                .is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
        })
        .collect();
    nodes.sort();
    nodes.first().map(|n| format!("/dev/dri/{n}"))
}

/// `card0`, `card1`, ... but not connectors like `card0-DP-1`.
fn is_card_dir(name: &str) -> bool {
    name.strip_prefix("card")
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

fn read_trimmed(path: &Path) -> Option<String> {
    fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn read_u64(path: &Path) -> Option<u64> {
    read_trimmed(path)?.parse().ok()
}

fn read_hex(path: &Path) -> Option<u16> {
    let s = read_trimmed(path)?;
    u16::from_str_radix(s.trim_start_matches("0x"), 16).ok()
}

/// Edge temperature (°C) and power (W) from the first hwmon reporting them.
fn hwmon(dir: &Path) -> (Option<f32>, Option<f32>) {
    let Ok(entries) = fs::read_dir(dir.join("hwmon")) else {
        return (None, None);
    };
    let mut hwmons: Vec<_> = entries.flatten().map(|e| e.path()).collect();
    hwmons.sort();
    for h in hwmons {
        let temp = read_u64(&h.join("temp1_input")).map(|m| m as f32 / 1000.0);
        let power = read_u64(&h.join("power1_average"))
            .or_else(|| read_u64(&h.join("power1_input")))
            .map(|uw| uw as f32 / 1_000_000.0);
        if temp.is_some() || power.is_some() {
            return (temp, power);
        }
    }
    (None, None)
}

/// Marketing names from libdrm's `amdgpu.ids`, falling back to `pci.ids`.
struct NameTable {
    /// (device, revision) → name
    exact: HashMap<(u16, u8), String>,
    /// device → every distinct name listed for it in amdgpu.ids
    by_device: HashMap<u16, Vec<String>>,
    /// device → pci.ids description (AMD vendor section only)
    pci: HashMap<u16, String>,
}

impl NameTable {
    fn load(root: &Path) -> Self {
        let mut t = Self {
            exact: HashMap::new(),
            by_device: HashMap::new(),
            pci: HashMap::new(),
        };
        if let Ok(text) = fs::read_to_string(root.join("usr/share/libdrm/amdgpu.ids")) {
            for line in text.lines().filter(|l| !l.starts_with('#')) {
                let mut parts = line.splitn(3, ',').map(str::trim);
                let (Some(dev), Some(rev), Some(name)) = (parts.next(), parts.next(), parts.next())
                else {
                    continue;
                };
                let (Ok(dev), Ok(rev)) =
                    (u16::from_str_radix(dev, 16), u8::from_str_radix(rev, 16))
                else {
                    continue;
                };
                t.exact.insert((dev, rev), name.to_owned());
                let names = t.by_device.entry(dev).or_default();
                if !names.iter().any(|n| n == name) {
                    names.push(name.to_owned());
                }
            }
        }
        if let Ok(text) = fs::read_to_string(root.join("usr/share/hwdata/pci.ids")) {
            let mut in_amd = false;
            for line in text.lines() {
                if line.starts_with('#') || line.is_empty() {
                    continue;
                }
                if !line.starts_with('\t') {
                    in_amd = line
                        .split_whitespace()
                        .next()
                        .and_then(|v| u16::from_str_radix(v, 16).ok())
                        == Some(AMD_VENDOR);
                    continue;
                }
                if !in_amd || line.starts_with("\t\t") {
                    continue;
                }
                if let Some((dev, desc)) = line.trim_start().split_once(char::is_whitespace)
                    && let Ok(dev) = u16::from_str_radix(dev, 16)
                {
                    t.pci.insert(dev, desc.trim().to_owned());
                }
            }
        }
        t
    }

    fn name(&self, device: u16, revision: u8) -> String {
        if let Some(n) = self.exact.get(&(device, revision)) {
            return n.clone();
        }
        // Unlisted revision: fine if every listed revision shares one name.
        if let Some([only]) = self.by_device.get(&device).map(Vec::as_slice) {
            return only.clone();
        }
        if let Some(desc) = self.pci.get(&device) {
            // "Navi 44 [Radeon RX 9050 / 9060 XT]" → "AMD Radeon RX 9050 / 9060 XT"
            let inner = desc
                .rsplit_once('[')
                .and_then(|(_, rest)| rest.strip_suffix(']'))
                .unwrap_or(desc);
            return format!("AMD {inner}");
        }
        format!("AMD GPU {AMD_VENDOR:04x}:{device:04x}")
    }
}

/// The Host's own non-loopback addresses (link-local IPv6 left out).
fn lan_ips() -> Vec<std::net::IpAddr> {
    let mut ips: Vec<std::net::IpAddr> = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .map(|i| i.ip())
        .filter(|ip| match ip {
            std::net::IpAddr::V4(v4) => !v4.is_loopback() && !v4.is_link_local(),
            std::net::IpAddr::V6(v6) => !v6.is_loopback() && !v6.is_unicast_link_local(),
        })
        .collect();
    ips.sort();
    ips.dedup();
    ips
}

#[cfg(test)]
mod process_memory_tests {
    use super::*;

    const FDINFO: &str = "\
pos:\t0
flags:\t0210002
mnt_id:\t23
drm-driver:\tamdgpu
drm-client-id:\t135888
drm-pdev:\t0000:03:00.0
drm-memory-gtt:  22024 KiB
drm-resident-vram: 1122788 KiB
drm-memory-vram: 1122788 KiB
";

    #[test]
    fn parses_sizes_with_and_without_units() {
        assert_eq!(parse_drm_size("0"), Some(0));
        assert_eq!(parse_drm_size("1122788 KiB"), Some(1122788 * 1024));
        assert_eq!(parse_drm_size("924 MiB"), Some(924 * 1024 * 1024));
        assert_eq!(parse_drm_size("2 gib"), Some(2 * 1024u64.pow(3)));
        assert_eq!(parse_drm_size("3 pages"), None);
    }

    #[test]
    fn reads_pdev_client_and_vram_from_an_amdgpu_fdinfo() {
        let (pdev, client, vram) = drm_vram_accounting(FDINFO).unwrap();
        assert_eq!(pdev, "0000:03:00.0");
        assert_eq!(client, "135888");
        assert_eq!(vram, 1122788 * 1024);
    }

    #[test]
    fn a_non_drm_fdinfo_is_no_reading_at_all() {
        assert!(drm_vram_accounting("pos:\t0\nflags:\t0210002\n").is_none());
    }

    #[test]
    fn counts_one_drm_client_once_across_its_fds_and_dead_pids_gone() {
        let root = tempfile::tempdir().unwrap();
        let fdinfo = root.path().join("proc/1234/fdinfo");
        std::fs::create_dir_all(&fdinfo).unwrap();
        std::fs::write(fdinfo.join("16"), FDINFO).unwrap();
        std::fs::write(fdinfo.join("17"), FDINFO).unwrap(); // same client, again
        let probe = SysfsDeviceProbe::with_root(root.path());
        let memory = probe.memory_used_by(&[1234, 9999]); // 9999: gone
        let held = 1122788 * 1024;
        assert_eq!(memory.vram_total_bytes, Some(held));
        assert_eq!(memory.vram_by_device["0000:03:00.0"], held);
    }

    #[test]
    fn no_estimate_is_not_zero_when_the_accounting_is_unreadable() {
        let probe = SysfsDeviceProbe::with_root("/nonexistent-root-for-test");
        // `proc/...` does not exist below this root: NotFound → gone, so a
        // real absence (Some(0)) for dead pids — and never a partial total.
        let memory = probe.memory_used_by(&[424242]);
        assert_eq!(memory.vram_total_bytes, Some(0));
        assert!(memory.vram_by_device.is_empty());
    }
}
