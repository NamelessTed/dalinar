//! Device placement (10): how one Instance sits on its Devices.
//!
//! A Launch Profile names its Devices in priority order; the first is the
//! **Primary Device**. With more than one, it also names a **Split Mode**
//! from the Engine Manifest's `[multi_device]` and, optionally, per-Device
//! percentages. Everything here is pure: the Engine Manifest, the chosen
//! Build and a Device Probe snapshot in, decisions out. Profiles (saving),
//! the Footprint Estimator (per-Device estimates) and the Instance
//! Supervisor (the container's Devices and the Engine's arguments) all ask
//! the same functions, so they can't disagree.
//!
//! - [`split_mode_reasons`]: why a Split Mode can't be used for this Build
//!   and set of Devices (empty = it can). The manifest's constraints are
//!   `builds`, `min_devices`/`max_devices`, `device_counts` and
//!   `identical_devices`, so "tensor parallel needs 2, 4 or 8 identical
//!   Devices" is data, never code.
//! - [`resolve`]: check a Profile's Devices, Split Mode and percentages,
//!   filling the defaults (the first valid Split Mode; no percentages = split
//!   by free VRAM at launch).
//! - [`percentages`]: the split actually used, Primary first.
//! - [`container_indices`]: where each chosen Device lands in the
//!   container's own Device list. The Engine is told the Profile's order
//!   from these: by name in Split Mode arguments (`{device_names}`, the
//!   Build's `device_name`) or as indices in its Build's `env`
//!   (`{device_indices}`), so the Primary Device leads.

pub mod view;

use crate::catalog::manifest::{Build, EngineManifest, GpuStack, SplitMode};
use crate::devices::{Device, DeviceKind};

/// A Profile's placement, checked.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Placement {
    /// Set exactly when there is more than one Device.
    pub split_mode: Option<String>,
    /// The user's per-Device percentages (Primary first), only when the
    /// Split Mode takes proportions. Empty: split by free VRAM at launch.
    pub split_percentages: Vec<u32>,
}

/// Why a placement can't be saved. `code` is the stable API code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlacementError {
    pub code: &'static str,
    pub message: String,
}

fn error(code: &'static str, message: impl Into<String>) -> PlacementError {
    PlacementError {
        code,
        message: message.into(),
    }
}

/// Why `build` can't run on `d`, or `None` if it can. Pass the Build as
/// `Installer::effective_build` gives it, so an installed image's own GPU
/// targets count (28).
pub fn device_reason(m: &EngineManifest, build: &Build, d: &Device) -> Option<String> {
    let any = build.gpu_architectures.iter().any(|a| a == "any");
    let fits = d
        .architecture
        .as_deref()
        .is_some_and(|a| runs_on(&build.gpu_architectures, a));
    (!any && !fits).then(|| {
        format!(
            "{} {} doesn't run on {} ({}): it is built for {} only",
            m.engine.name,
            build.name,
            d.name,
            d.architecture.as_deref().unwrap_or("unknown architecture"),
            build.gpu_architectures.join(", ")
        )
    })
}

/// Whether a Build made for `targets` (`gfx1201`, LLVM generic targets such
/// as `gfx11-generic`, or `any`) runs on a GPU of architecture `arch`.
pub fn runs_on(targets: &[String], arch: &str) -> bool {
    targets
        .iter()
        .any(|t| t == "any" || t == arch || generic_members(t).contains(&arch))
}

/// The processors an LLVM AMDGPU generic target covers (LLVM's
/// AMDGPUUsage "Generic processors" table).
fn generic_members(target: &str) -> &'static [&'static str] {
    match target {
        "gfx9-generic" => &["gfx900", "gfx902", "gfx904", "gfx906", "gfx909", "gfx90c"],
        "gfx9-4-generic" => &["gfx940", "gfx941", "gfx942", "gfx950"],
        "gfx10-1-generic" => &["gfx1010", "gfx1011", "gfx1012", "gfx1013"],
        "gfx10-3-generic" => &[
            "gfx1030", "gfx1031", "gfx1032", "gfx1033", "gfx1034", "gfx1035", "gfx1036",
        ],
        "gfx11-generic" => &[
            "gfx1100", "gfx1101", "gfx1102", "gfx1103", "gfx1150", "gfx1151", "gfx1152", "gfx1153",
        ],
        "gfx12-generic" => &["gfx1200", "gfx1201"],
        _ => &[],
    }
}

/// Why one Instance of this Engine can't use several Devices, or `None`
/// if it can.
pub fn multiple_devices_reason(m: &EngineManifest) -> Option<String> {
    (!m.multi_device.supported).then(|| format!("{} runs an Instance on one Device", m.engine.name))
}

/// Why `mode` can't split a Model across `devices` on `build`. Empty: it
/// can.
pub fn split_mode_reasons(
    m: &EngineManifest,
    build: &Build,
    mode: &SplitMode,
    devices: &[Device],
) -> Vec<String> {
    let mut reasons = Vec::new();
    if !mode.builds.is_empty() && !mode.builds.contains(&build.id) {
        let names: Vec<&str> = m
            .builds
            .iter()
            .filter(|b| mode.builds.contains(&b.id))
            .map(|b| b.name.as_str())
            .collect();
        let what = if names.len() == 1 { "Build" } else { "Builds" };
        reasons.push(format!("Only for the {} {what}", or_list(&names)));
    }
    let n = devices.len() as u32;
    if !mode.device_counts.is_empty() {
        if !mode.device_counts.contains(&n) {
            let counts: Vec<String> = mode.device_counts.iter().map(u32::to_string).collect();
            let counts: Vec<&str> = counts.iter().map(String::as_str).collect();
            reasons.push(format!("Needs {} Devices", or_list(&counts)));
        }
    } else if n < mode.min_devices {
        reasons.push(format!("Needs at least {} Devices", mode.min_devices));
    } else if let Some(max) = mode.max_devices
        && n > max
    {
        reasons.push(format!("Takes at most {max} Devices"));
    }
    if mode.identical_devices && !identical(devices) {
        let mut names: Vec<&str> = Vec::new();
        for d in devices {
            if !names.contains(&d.name.as_str()) {
                names.push(&d.name);
            }
        }
        reasons.push(format!("Needs identical Devices ({})", names.join(", ")));
    }
    reasons
}

/// The same model of GPU: name, architecture, kind and VRAM size.
fn identical(devices: &[Device]) -> bool {
    devices.windows(2).all(|w| {
        let (a, b) = (&w[0], &w[1]);
        a.name == b.name
            && a.architecture == b.architecture
            && a.kind == b.kind
            && a.vram_total_bytes == b.vram_total_bytes
    })
}

/// `a`, `a or b`, `a, b or c`.
fn or_list(items: &[&str]) -> String {
    match items {
        [] => String::new(),
        [one] => (*one).to_owned(),
        [init @ .., last] => format!("{} or {last}", init.join(", ")),
    }
}

/// Whether the Split Mode divides the Model by proportions (its arguments
/// use `{proportions}`). One that doesn't splits evenly, so per-Device
/// percentages mean nothing for it.
pub fn uses_proportions(mode: &SplitMode) -> bool {
    mode.args.iter().any(|a| a.contains("{proportions}"))
}

/// The Split Modes valid for this set of Devices, in manifest order.
pub fn valid_split_modes<'m>(
    m: &'m EngineManifest,
    build: &Build,
    devices: &[Device],
) -> Vec<&'m SplitMode> {
    m.multi_device
        .split_modes
        .iter()
        .filter(|s| split_mode_reasons(m, build, s, devices).is_empty())
        .collect()
}

/// Check a Profile's Devices (already looked up on the Host, in the
/// Profile's order), Split Mode and percentages, and fill the defaults.
///
/// One Device: any Split Mode or percentages are dropped (there is nothing
/// to split). Several: the Engine must support it, the Split Mode must be
/// valid for them (`None` takes the first valid one), and percentages, if
/// any, are one per Device, each at least 1, summing to 100. Percentages
/// for a Split Mode that splits evenly are dropped.
pub fn resolve(
    m: &EngineManifest,
    build: &Build,
    devices: &[Device],
    split_mode: Option<&str>,
    split_percentages: &[u32],
) -> Result<Placement, PlacementError> {
    for (i, d) in devices.iter().enumerate() {
        if devices[..i].iter().any(|e| e.id == d.id) {
            return Err(error(
                "duplicate_device",
                format!("{} ({}) is chosen twice", d.name, d.id),
            ));
        }
    }
    if devices.len() < 2 {
        // A Split Mode marked `refuse_on_one_device` is refused with its reason (ticket 05:
        // Paiton's tensor parallel); other Split Modes are dropped, as before.
        if let Some(mode) = split_mode
            .and_then(|id| m.multi_device.split_modes.iter().find(|s| s.id == id))
            .filter(|mode| mode.refuse_on_one_device)
        {
            let reasons = split_mode_reasons(m, build, mode, devices);
            if !reasons.is_empty() {
                return Err(error(
                    "split_mode_unavailable",
                    format!("{} can't be used here: {}", mode.name, reasons.join("; ")),
                ));
            }
        }
        return Ok(Placement::default());
    }
    if let Some(reason) = multiple_devices_reason(m) {
        return Err(error("multiple_devices_unsupported", reason));
    }
    let mode = match split_mode {
        Some(id) => {
            let mode = m
                .multi_device
                .split_modes
                .iter()
                .find(|s| s.id == id)
                .ok_or_else(|| {
                    error(
                        "split_mode_not_found",
                        format!("{} has no Split Mode `{id}`", m.engine.name),
                    )
                })?;
            let reasons = split_mode_reasons(m, build, mode, devices);
            if !reasons.is_empty() {
                return Err(error(
                    "split_mode_unavailable",
                    format!("{} can't be used here: {}", mode.name, reasons.join("; ")),
                ));
            }
            mode
        }
        None => valid_split_modes(m, build, devices)
            .into_iter()
            .next()
            .ok_or_else(|| {
                error(
                    "no_split_mode_available",
                    format!(
                        "None of {}'s Split Modes can use these {} Devices",
                        m.engine.name,
                        devices.len()
                    ),
                )
            })?,
    };
    let split_percentages = if uses_proportions(mode) {
        check_percentages(devices, split_percentages)?;
        split_percentages.to_vec()
    } else {
        vec![]
    };
    Ok(Placement {
        split_mode: Some(mode.id.clone()),
        split_percentages,
    })
}

fn check_percentages(devices: &[Device], p: &[u32]) -> Result<(), PlacementError> {
    if p.is_empty() {
        return Ok(());
    }
    let bad = |m: String| Err(error("invalid_split_percentages", m));
    if p.len() != devices.len() {
        return bad(format!(
            "Give one percentage per Device ({} Devices, {} percentages)",
            devices.len(),
            p.len()
        ));
    }
    if p.contains(&0) {
        return bad("Every Device needs at least 1 %".into());
    }
    let sum: u32 = p.iter().sum();
    if sum != 100 {
        return bad(format!("The percentages add up to {sum} %, not 100 %"));
    }
    Ok(())
}

/// The split in percent, Primary first: the user's, or else each Device's
/// free VRAM right now (an integrated Device's own carve-out, not system
/// RAM). Whole numbers summing to 100, at least 1 each.
pub fn percentages(devices: &[Device], chosen: &[u32]) -> Vec<u32> {
    if chosen.len() == devices.len() && !chosen.is_empty() {
        return chosen.to_vec();
    }
    let free: Vec<u64> = devices.iter().map(Device::vram_free_bytes).collect();
    by_weight(&free)
}

/// Whole percentages proportional to `weights` (largest remainder), at
/// least 1 each, summing to 100. All-zero weights split evenly.
fn by_weight(weights: &[u64]) -> Vec<u32> {
    let n = weights.len();
    if n == 0 {
        return vec![];
    }
    let total: u128 = weights.iter().map(|&w| w as u128).sum();
    let weights: Vec<u128> = if total == 0 {
        vec![1; n]
    } else {
        weights.iter().map(|&w| w as u128).collect()
    };
    let total: u128 = weights.iter().sum();
    let mut out: Vec<u32> = Vec::with_capacity(n);
    let mut rest: Vec<(u128, usize)> = Vec::with_capacity(n);
    for (i, w) in weights.iter().enumerate() {
        let exact = w * 100;
        out.push((exact / total) as u32);
        rest.push((exact % total, i));
    }
    let given: u32 = out.iter().sum();
    rest.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    for (_, i) in rest.into_iter().take(100u32.saturating_sub(given) as usize) {
        out[i] += 1;
    }
    // A chosen Device never gets 0 %: take it from the largest share.
    while let Some(zero) = out.iter().position(|&p| p == 0) {
        let Some(big) = (0..n).max_by_key(|&i| (out[i], std::cmp::Reverse(i))) else {
            break;
        };
        if out[big] <= 1 {
            break;
        }
        out[big] -= 1;
        out[zero] = 1;
    }
    out
}

/// The split in percent an Instance starts with, Primary first: by
/// [`percentages`] for a Split Mode that takes proportions, even for one
/// that doesn't, and nothing for a single Device.
pub fn split_percentages(mode: Option<&SplitMode>, devices: &[Device], chosen: &[u32]) -> Vec<u32> {
    match mode {
        _ if devices.len() < 2 => vec![],
        None => vec![],
        Some(m) if uses_proportions(m) => percentages(devices, chosen),
        Some(_) => by_weight(&vec![1; devices.len()]),
    }
}

/// The share of the Model each Device holds (fractions summing to 1),
/// Primary first: the percentages for a Split Mode that takes
/// proportions, an even split otherwise, and everything for one Device.
pub fn shares(mode: Option<&SplitMode>, devices: &[Device], chosen: &[u32]) -> Vec<f64> {
    match (devices.len(), mode) {
        (0, _) => vec![],
        (1, _) | (_, None) => {
            let mut v = vec![0.0; devices.len()];
            v[0] = 1.0;
            v
        }
        (n, Some(mode)) if !uses_proportions(mode) => vec![1.0 / n as f64; n],
        (_, Some(_)) => percentages(devices, chosen)
            .into_iter()
            .map(|p| p as f64 / 100.0)
            .collect(),
    }
}

/// Where each chosen Device (in the Profile's order) sits in the Device
/// list the Engine sees inside its container.
///
/// Vulkan: the container gets only the chosen Devices' render nodes, and
/// the Vulkan loader lists them in its own order, *not* the order the
/// nodes were passed: discrete GPUs before integrated ones, then by PCI
/// address (verified on the desktop Host with llama.cpp Vulkan: the RX
/// 9060 XT is `Vulkan0` and the 610M `Vulkan1` whichever order the nodes
/// are passed in).
///
/// ROCm: the container adapter lists the Devices in the Profile's order in
/// `ROCR_VISIBLE_DEVICES`, and ROCr numbers them in exactly that order
/// (verified on the desktop Host: `ROCR_VISIBLE_DEVICES=1,GPU-<9060 XT>`
/// gives `ROCm0` = 610M, `ROCm1` = 9060 XT), so the indices are the
/// Profile's (ticket 40).
///
/// Naming the Devices by these indices in this order (`--device
/// Vulkan1,Vulkan0`), or handing them to a visible-devices variable, puts
/// the Primary Device first for the Engine.
pub fn container_indices(devices: &[Device], stack: GpuStack) -> Vec<usize> {
    if stack == GpuStack::Rocm {
        return (0..devices.len()).collect();
    }
    let mut order: Vec<&Device> = devices.iter().collect();
    order.sort_by(|a, b| {
        let rank = |d: &Device| u8::from(d.kind == DeviceKind::Integrated);
        rank(a).cmp(&rank(b)).then_with(|| a.id.cmp(&b.id))
    });
    devices
        .iter()
        .map(|d| order.iter().position(|o| o.id == d.id).unwrap_or(0))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentages_follow_the_weights_and_sum_to_100() {
        assert_eq!(by_weight(&[24, 16]), [60, 40]);
        assert_eq!(by_weight(&[1, 1, 1]), [34, 33, 33]);
        assert_eq!(
            by_weight(&[100, 0]),
            [99, 1],
            "never 0 % on a chosen Device"
        );
        assert_eq!(by_weight(&[0, 0]), [50, 50]);
        assert_eq!(by_weight(&[14484, 496]), [97, 3]);
    }

    #[test]
    fn or_lists_read_as_english() {
        assert_eq!(or_list(&["2", "4", "8"]), "2, 4 or 8");
        assert_eq!(or_list(&["ROCm"]), "ROCm");
    }
}
