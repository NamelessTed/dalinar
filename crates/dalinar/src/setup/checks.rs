//! The Host Checks: [`HostFacts`] (and the Device Probe's reading) in, one
//! pass / warn / fail per check plus the fixes that would clear them out.
//! Pure, so every rule is tested through the API with faked facts.
//!
//! Group membership is required even when the nodes are world-accessible
//! (ADR-0009): `0666` on `/dev/kfd` and `renderD*` is a udev policy
//! (systemd's default), not something granted to this user, so it is a
//! `warn` with the fix offered, never a `pass`.

use serde::ser::SerializeMap;
use serde::{Serialize, Serializer};

use super::host::{
    BootUnit, DeviceNode, Firewall, FirewallRule, HostFacts, PRIVATE_V4, PRIVATE_V6, PodmanFact,
    PrivilegedAction, manual_close, manual_open,
};
use crate::devices::view::{DeviceView, HostView};
use crate::devices::{HostSnapshot, ProbeError};

pub const ROCM_NOTE: &str = "Dalinar needs no ROCm (or any other GPU software) installed on the \
     Host: ROCm Engine Builds bring ROCm inside their containers, and every Build only needs the \
     amdgpu kernel driver's /dev/kfd and /dev/dri.";

/// The groups containers need, in the order fixes add them.
const GROUPS: [&str; 2] = ["video", "render"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Pass,
    /// Works now, but not as it should; the fix is still offered.
    Warn,
    Fail,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FixId {
    InstallPodman,
    AddGroups,
    EnableLingering,
    EnableBootService,
    /// Let Dalinar's port in from private LAN ranges (39).
    OpenFirewallPort,
    /// Take Dalinar's firewall rule out again (Network Access is off).
    CloseFirewallPort,
}

impl FixId {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "install_podman" => FixId::InstallPodman,
            "add_groups" => FixId::AddGroups,
            "enable_lingering" => FixId::EnableLingering,
            "enable_boot_service" => FixId::EnableBootService,
            "open_firewall_port" => FixId::OpenFirewallPort,
            "close_firewall_port" => FixId::CloseFirewallPort,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Check {
    pub id: &'static str,
    pub label: &'static str,
    pub status: Status,
    /// Why it isn't a pass (stable snake_case), `None` when it is.
    pub code: Option<&'static str>,
    pub message: String,
    /// The fixes that would clear it; empty when there's nothing Dalinar
    /// can do (a missing driver, a restart).
    pub fixes: Vec<FixId>,
    /// The `devices` check only: what the Device Probe found.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub devices: Option<Vec<DeviceView>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Fix {
    pub id: FixId,
    pub label: String,
    /// Needs root: goes through the one system authentication prompt.
    pub privileged: bool,
    /// The same thing as a terminal command, for a headless Host.
    pub command: String,
    /// What this fix kind carries, if anything (see [`FixPayload`]). Flattened,
    /// so the JSON keeps exactly the keys the API and UI already exchange
    /// (`groups`, `firewall_rules`), omitted when there is no payload.
    #[serde(flatten)]
    pub payload: FixPayload,
}

/// One fix kind's payload. A fix carries at most one payload, so the data
/// lives in exactly one place: a new fix kind never adds optional fields
/// to the other kinds' arms (this replaces the `groups` + `firewall_rules`
/// Option clump that made every arm write `firewall_rules: None`).
#[derive(Debug, Clone)]
pub enum FixPayload {
    /// Nothing to pass: the command and the helper action say everything.
    Nothing,
    /// `add_groups` only: which groups.
    Groups(Vec<String>),
    /// The firewall fixes only: which port in which firewalls.
    Rules(Vec<FirewallRule>),
}

// The wire shape stays byte-identical to what the checks API already answers
// with (ticket 48: no behaviour change): the payload appears under the one
// key its kind always used, or contributes no keys at all.
impl Serialize for FixPayload {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            FixPayload::Nothing => {
                let map = serializer.serialize_map(Some(0))?;
                map.end()
            }
            FixPayload::Groups(groups) => {
                let mut map = serializer.serialize_map(Some(1))?;
                map.serialize_entry("groups", groups)?;
                map.end()
            }
            FixPayload::Rules(rules) => {
                let mut map = serializer.serialize_map(Some(1))?;
                map.serialize_entry("firewall_rules", rules)?;
                map.end()
            }
        }
    }
}

/// What the `firewall` check needs to know about Network Access (39).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NetworkAccess {
    /// The port the service listens on (the one to open).
    pub port: u16,
    pub on: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ChecksView {
    pub checks: Vec<Check>,
    pub fixes: Vec<Fix>,
    /// How many system authentication prompts applying every fix takes:
    /// 1 when any fix is privileged, else 0. Never more.
    pub authentication_prompts: usize,
    pub rocm_note: &'static str,
}

impl ChecksView {
    pub fn fix(&self, id: FixId) -> Option<&Fix> {
        self.fixes.iter().find(|f| f.id == id)
    }
}

/// What applying `fix` asks the privileged helper to do. The payload (not
/// a per-kind optional field) says what to pass; the fix id says which way
/// round the firewall rules go.
pub fn privileged_actions(fix: &Fix) -> Vec<PrivilegedAction> {
    let closing = fix.id == FixId::CloseFirewallPort;
    match &fix.payload {
        FixPayload::Groups(groups) => groups
            .iter()
            .map(|g| PrivilegedAction::AddToGroup(g.clone()))
            .collect(),
        FixPayload::Rules(rules) => rules
            .iter()
            .map(|r| {
                if closing {
                    PrivilegedAction::ClosePort(*r)
                } else {
                    PrivilegedAction::OpenPort(*r)
                }
            })
            .collect(),
        FixPayload::Nothing => match fix.id {
            FixId::InstallPodman => vec![PrivilegedAction::InstallPodman],
            FixId::EnableLingering => vec![PrivilegedAction::EnableLingering],
            _ => vec![],
        },
    }
}

pub fn evaluate(
    facts: &HostFacts,
    devices: Result<HostSnapshot, ProbeError>,
    network: NetworkAccess,
) -> ChecksView {
    let missing_groups: Vec<String> = GROUPS
        .iter()
        .filter(|g| !has(&facts.account_groups, g))
        .map(|g| g.to_string())
        .collect();
    let checks = vec![
        podman(facts),
        kfd(facts),
        dri(facts),
        group(facts, "video", "Video group", &facts.card_nodes),
        group(facts, "render", "Render group", &render_guarded(facts)),
        devices_check(devices),
        boot_service(facts),
        memlock(facts),
        gtt(facts),
        firewall_check(facts, network),
    ];
    let to_open = closed_firewalls(facts, network);
    let to_close = dalinar_rules(facts, network);

    let mut wanted: Vec<FixId> = checks.iter().flat_map(|c| c.fixes.clone()).collect();
    wanted.sort();
    wanted.dedup();
    let user = &facts.user;
    let fixes: Vec<Fix> = wanted
        .into_iter()
        .map(|id| match id {
            FixId::InstallPodman => Fix {
                id,
                label: "Install Podman".into(),
                privileged: true,
                command: "sudo pacman -S --needed podman".into(),
                payload: FixPayload::Nothing,
            },
            FixId::AddGroups => Fix {
                id,
                label: format!("Add {user} to the {} group", missing_groups.join(" and ")),
                privileged: true,
                command: format!("sudo usermod -aG {} {user}", missing_groups.join(",")),
                payload: FixPayload::Groups(missing_groups.clone()),
            },
            FixId::EnableLingering => Fix {
                id,
                label: format!("Start {user}'s services at boot, before anyone logs in"),
                privileged: true,
                command: format!("sudo loginctl enable-linger {user}"),
                payload: FixPayload::Nothing,
            },
            FixId::EnableBootService => Fix {
                id,
                label: "Start Dalinar at boot".into(),
                privileged: false,
                command: "systemctl --user enable dalinar.service".into(),
                payload: FixPayload::Nothing,
            },
            FixId::OpenFirewallPort => Fix {
                id,
                label: format!(
                    "Let port {} in through {} from the local network only",
                    network.port,
                    names(to_open.iter().map(|r| r.firewall))
                ),
                privileged: true,
                command: to_open
                    .iter()
                    .map(|r| manual_open(*r))
                    .collect::<Vec<_>>()
                    .join("\n"),
                payload: FixPayload::Rules(to_open.clone()),
            },
            FixId::CloseFirewallPort => Fix {
                id,
                label: format!(
                    "Remove Dalinar's rule for port {} from {}",
                    to_close.first().map_or(network.port, |r| r.port),
                    names(to_close.iter().map(|r| r.firewall))
                ),
                privileged: true,
                command: to_close
                    .iter()
                    .map(|r| manual_close(*r))
                    .collect::<Vec<_>>()
                    .join("\n"),
                payload: FixPayload::Rules(to_close.clone()),
            },
        })
        .collect();
    let authentication_prompts = usize::from(fixes.iter().any(|f| f.privileged));
    ChecksView {
        checks,
        fixes,
        authentication_prompts,
        rocm_note: ROCM_NOTE,
    }
}

fn has(groups: &[String], g: &str) -> bool {
    groups.iter().any(|x| x == g)
}

fn render_guarded(facts: &HostFacts) -> Vec<DeviceNode> {
    facts
        .kfd
        .iter()
        .chain(&facts.render_nodes)
        .cloned()
        .collect()
}

fn pass(id: &'static str, label: &'static str, message: String) -> Check {
    Check {
        id,
        label,
        status: Status::Pass,
        code: None,
        message,
        fixes: vec![],
        devices: None,
    }
}

fn not_ok(
    id: &'static str,
    label: &'static str,
    status: Status,
    code: &'static str,
    message: String,
    fixes: Vec<FixId>,
) -> Check {
    Check {
        id,
        label,
        status,
        code: Some(code),
        message,
        fixes,
        devices: None,
    }
}

fn podman(facts: &HostFacts) -> Check {
    let (id, label) = ("podman", "Podman");
    match &facts.podman {
        PodmanFact::Working { version } => pass(
            id,
            label,
            format!(
                "Podman {version} runs rootless containers for {}.",
                facts.user
            ),
        ),
        PodmanFact::Missing => not_ok(
            id,
            label,
            Status::Fail,
            "podman_missing",
            "Podman isn't installed. Every Engine runs in a Podman container, so nothing can be \
             installed or started without it."
                .into(),
            vec![FixId::InstallPodman],
        ),
        PodmanFact::Broken { message } => not_ok(
            id,
            label,
            Status::Fail,
            "podman_failing",
            format!(
                "Podman is installed but podman info fails, so Engines won't install: {message}"
            ),
            vec![],
        ),
    }
}

/// The fix for a node closed to the user: the group, unless it's already
/// added and only waits for a restart.
fn node_fix(facts: &HostFacts, group: &str) -> (Vec<FixId>, String) {
    if has(&facts.account_groups, group) {
        (
            vec![],
            format!(
                "{} was added to {group}; restart the computer so Dalinar gets it.",
                facts.user
            ),
        )
    } else {
        (
            vec![FixId::AddGroups],
            format!("Adding {} to the {group} group fixes it.", facts.user),
        )
    }
}

fn describe(n: &DeviceNode) -> String {
    format!("{} ({}, {:04o})", n.path, n.group, n.mode)
}

fn kfd(facts: &HostFacts) -> Check {
    let (id, label) = ("kfd", "/dev/kfd");
    match &facts.kfd {
        None => not_ok(
            id,
            label,
            Status::Fail,
            "missing",
            "/dev/kfd is missing: the amdgpu kernel driver isn't loaded, or doesn't support this \
             GPU. That driver is the only GPU software the Host needs (no ROCm install: ROCm \
             Builds bring it in their containers). Vulkan Builds may still work."
                .into(),
            vec![],
        ),
        Some(n) if !n.accessible => {
            let (fixes, how) = node_fix(facts, &n.group);
            not_ok(
                id,
                label,
                Status::Fail,
                "not_accessible",
                format!("{} can't be opened by {}. {how}", describe(n), facts.user),
                fixes,
            )
        }
        Some(n) => pass(
            id,
            label,
            format!("{} is present; ROCm Builds can use it.", describe(n)),
        ),
    }
}

fn dri(facts: &HostFacts) -> Check {
    let (id, label) = ("dri", "/dev/dri");
    if facts.render_nodes.is_empty() {
        return not_ok(
            id,
            label,
            Status::Fail,
            "missing",
            "No render nodes in /dev/dri: the amdgpu kernel driver isn't loaded, so no Device \
             can be given to a container."
                .into(),
            vec![],
        );
    }
    let closed: Vec<&DeviceNode> = facts
        .render_nodes
        .iter()
        .filter(|n| !n.accessible)
        .collect();
    if let Some(first) = closed.first() {
        let (fixes, how) = node_fix(facts, &first.group);
        let list: Vec<String> = closed.iter().map(|n| describe(n)).collect();
        return not_ok(
            id,
            label,
            Status::Fail,
            "not_accessible",
            format!(
                "{} can't be opened by {}. {how}",
                list.join(", "),
                facts.user
            ),
            fixes,
        );
    }
    let list: Vec<&str> = facts.render_nodes.iter().map(|n| n.path.as_str()).collect();
    pass(
        id,
        label,
        format!("Render nodes present: {}.", list.join(", ")),
    )
}

fn group(facts: &HostFacts, g: &'static str, label: &'static str, guarded: &[DeviceNode]) -> Check {
    let id = if g == "video" {
        "video_group"
    } else {
        "render_group"
    };
    let user = &facts.user;
    if has(&facts.service_groups, g) {
        return pass(id, label, format!("{user} is in the {g} group."));
    }
    if has(&facts.account_groups, g) {
        return not_ok(
            id,
            label,
            Status::Warn,
            "restart_needed",
            format!(
                "{user} was added to {g}, but the Dalinar service started before that. Restart \
                 the computer so the service and its containers get the group."
            ),
            vec![],
        );
    }
    let open = !guarded.is_empty() && guarded.iter().all(DeviceNode::world_accessible);
    if open {
        let paths: Vec<&str> = guarded.iter().map(|n| n.path.as_str()).collect();
        not_ok(
            id,
            label,
            Status::Warn,
            "group_missing",
            format!(
                "{user} isn't in the {g} group. {} are world-accessible (0666, a udev default), \
                 so containers reach the GPUs today, but a udev rule or an update can close them. \
                 Add {user} to {g} so GPU access doesn't depend on it.",
                paths.join(", ")
            ),
            vec![FixId::AddGroups],
        )
    } else {
        not_ok(
            id,
            label,
            Status::Fail,
            "group_missing",
            format!(
                "{user} isn't in the {g} group, so containers can't reach the GPU nodes it \
                 owns. Add {user} to {g}."
            ),
            vec![FixId::AddGroups],
        )
    }
}

fn devices_check(devices: Result<HostSnapshot, ProbeError>) -> Check {
    let (id, label) = ("devices", "Devices");
    match devices {
        Err(e) => not_ok(
            id,
            label,
            Status::Fail,
            "probe_failed",
            format!("Couldn't detect Devices: {e}"),
            vec![],
        ),
        Ok(s) if s.devices.is_empty() => not_ok(
            id,
            label,
            Status::Fail,
            "no_devices",
            "No AMD GPU detected (amdgpu driver). Instances need at least one Device.".into(),
            vec![],
        ),
        Ok(s) => {
            let view = HostView::from(&s);
            let n = view.devices.len();
            Check {
                devices: Some(view.devices),
                ..pass(
                    id,
                    label,
                    format!(
                        "{n} {} detected.",
                        if n == 1 { "Device" } else { "Devices" }
                    ),
                )
            }
        }
    }
}

fn boot_service(facts: &HostFacts) -> Check {
    let (id, label) = ("boot_service", "Start at boot");
    let user = &facts.user;
    match &facts.boot_unit {
        BootUnit::NotInstalled => not_ok(
            id,
            label,
            Status::Warn,
            "unit_not_installed",
            "Dalinar isn't running from its package, so there's no boot service to enable. \
             Install the package to start Dalinar at boot."
                .into(),
            vec![],
        ),
        BootUnit::Unknown(m) => not_ok(
            id,
            label,
            Status::Warn,
            "unit_unknown",
            format!("Couldn't ask systemd about dalinar.service: {m}"),
            vec![],
        ),
        BootUnit::Enabled if facts.lingering => pass(
            id,
            label,
            format!("dalinar.service starts at boot, before {user} logs in."),
        ),
        unit => {
            let mut fixes = vec![];
            let mut why = vec![];
            if !facts.lingering {
                fixes.push(FixId::EnableLingering);
                why.push(format!("lingering is off for {user}"));
            }
            if *unit == BootUnit::Disabled {
                fixes.push(FixId::EnableBootService);
                why.push("dalinar.service isn't enabled".to_owned());
            }
            not_ok(
                id,
                label,
                Status::Warn,
                "not_at_boot",
                format!(
                    "Dalinar won't start at boot ({}), so autostart Instances wait until \
                     someone starts it.",
                    why.join(" and ")
                ),
                fixes,
            )
        }
    }
}

/// Unlimited locked memory for Engines that pin host memory (SPEC-C-10).
/// Only the system can lift the cap of the user's service manager, and only
/// once that manager restarts, so this warns and points the way; it never
/// blocks finishing (only those Engines' starts are refused).
fn memlock(facts: &HostFacts) -> Check {
    let (id, label) = ("memlock", "Locked memory");
    match facts.memlock_limit_bytes {
        None => pass(
            id,
            label,
            "Locked memory is unlimited, so Engines can pin host memory.".into(),
        ),
        Some(limit) => not_ok(
            id,
            label,
            Status::Warn,
            "memlock_limited",
            format!(
                "Locked memory is capped at {} for Dalinar, so it won't start Engines that pin \
                 host memory (Strata's expert arena, Radiance's host pools). \
                 The Dalinar package lifts it for user services with a user@.service drop-in \
                 (LimitMEMLOCK=infinity); it takes effect once {}'s service manager restarts: \
                 reboot, or log out everywhere and back in.",
                crate::containers::human_bytes(limit),
                facts.user
            ),
            vec![],
        ),
    }
}

/// What the Paiton native worker needs free of GPU-accessible system memory
/// (GTT), in bytes: about 60 GiB (`.scratch/paiton-engine/spec.md`).
pub const GTT_NEEDED_BYTES: u64 = 60 * 1024 * 1024 * 1024;

/// The manual fix for a small GTT limit. Dalinar never changes kernel
/// parameters; this text is the whole fix. Sources: the kernel's
/// `amdgpu.gttsize` (docs.kernel.org/gpu/amdgpu/module-parameters.html,
/// MiB, deprecated, default -1 = TTM's value) and the `ttm.pages_limit` rule
/// (pages of 4 KiB; at least the GTT size in pages), as the Strata project's
/// GRUB guide states it (github.com/vaskes/strata-780m, docs/GRUB.md).
const GTT_FIX: &str = "To raise the limit, set the kernel parameter amdgpu.gttsize=61440 (MiB, \
     60 GiB) on the kernel command line (for GRUB, GRUB_CMDLINE_LINUX_DEFAULT in /etc/default/grub, \
     then regenerate the GRUB config) and reboot. Also keep ttm.pages_limit x 4 KiB at or above \
     that size. Dalinar does not change kernel parameters.";

/// The GTT Host Check: warns when the amdgpu driver's GPU-accessible system
/// memory limit is below what the Paiton native worker needs. No reading
/// (no amdgpu card) passes; the check never offers a fix.
fn gtt(facts: &HostFacts) -> Check {
    let (id, label) = ("gtt", "GPU system memory");
    match facts.gtt_total_bytes {
        None => pass(
            id,
            label,
            "No amdgpu card reports a GPU system-memory limit, so none is checked.".into(),
        ),
        Some(limit) if limit >= GTT_NEEDED_BYTES => pass(
            id,
            label,
            format!(
                "The kernel lets GPUs use {:.2} GiB of system memory (GTT), enough for the \
                 Paiton native worker (60 GiB).",
                gib(limit)
            ),
        ),
        Some(limit) => not_ok(
            id,
            label,
            Status::Warn,
            "gtt_too_small",
            format!(
                "The kernel lets GPUs use only {:.2} GiB of system memory (GTT), but the Paiton \
                 native worker needs 60 GiB free. {GTT_FIX}",
                gib(limit)
            ),
            vec![],
        ),
    }
}

fn gib(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0 * 1024.0)
}

// ---- Firewall (39) ----------------------------------------------------------

fn active_firewalls(facts: &HostFacts) -> Vec<Firewall> {
    let mut list = facts.firewall.active.clone().unwrap_or_default();
    list.sort();
    list.dedup();
    list
}

fn lets_in(facts: &HostFacts, firewall: Firewall, port: u16) -> bool {
    facts
        .firewall
        .open_ports
        .iter()
        .any(|p| p.firewall == firewall && p.covers(port))
}

/// The active firewalls that may block the port while Network Access is
/// on: their config doesn't say they let it in.
fn closed_firewalls(facts: &HostFacts, network: NetworkAccess) -> Vec<FirewallRule> {
    if !network.on {
        return vec![];
    }
    active_firewalls(facts)
        .into_iter()
        .filter(|f| !lets_in(facts, *f, network.port))
        .map(|firewall| FirewallRule {
            firewall,
            port: network.port,
        })
        .collect()
}

/// Dalinar's own rules in active firewalls while Network Access is off:
/// what switching off offers to remove. A rule the user made is never
/// offered.
fn dalinar_rules(facts: &HostFacts, network: NetworkAccess) -> Vec<FirewallRule> {
    if network.on {
        return vec![];
    }
    let active = active_firewalls(facts);
    let mut rules: Vec<FirewallRule> = facts
        .firewall
        .open_ports
        .iter()
        .filter(|p| p.by_dalinar && active.contains(&p.firewall))
        .map(|p| FirewallRule {
            firewall: p.firewall,
            port: p.first_port,
        })
        .collect();
    rules.sort();
    rules.dedup();
    rules
}

fn names(firewalls: impl IntoIterator<Item = Firewall>) -> String {
    let mut list: Vec<&str> = firewalls.into_iter().map(Firewall::name).collect();
    list.dedup();
    match list.len() {
        0 => String::new(),
        1 => list[0].to_owned(),
        n => format!("{} and {}", list[..n - 1].join(", "), list[n - 1]),
    }
}

fn firewall_check(facts: &HostFacts, network: NetworkAccess) -> Check {
    let (id, label) = ("firewall", "Firewall");
    let port = network.port;
    let active = match &facts.firewall.active {
        Err(m) => {
            return not_ok(
                id,
                label,
                Status::Warn,
                "firewall_unknown",
                format!(
                    "Couldn't ask systemd whether nftables, firewalld or ufw is running ({m}). \
                     If one is, it may block port {port} from other devices on the network."
                ),
                vec![],
            );
        }
        Ok(_) => active_firewalls(facts),
    };
    if active.is_empty() {
        return pass(
            id,
            label,
            format!(
                "No firewall service is active (nftables, firewalld or ufw), so none of them \
                 blocks port {port}."
            ),
        );
    }
    let all = names(active.iter().copied());
    let verb = if active.len() == 1 { "is" } else { "are" };
    if network.on {
        let closed = closed_firewalls(facts, network);
        if closed.is_empty() {
            return pass(
                id,
                label,
                format!("{all} {verb} active and lets port {port} in from the network."),
            );
        }
        let which = names(closed.iter().map(|r| r.firewall));
        return not_ok(
            id,
            label,
            Status::Warn,
            "firewall_may_block",
            format!(
                "{which} {} active and may block port {port}, so other devices on the network \
                 may not reach Dalinar. The fix lets port {port} in from private network \
                 addresses only ({}, {}).",
                if closed.len() == 1 { "is" } else { "are" },
                PRIVATE_V4.join(", "),
                PRIVATE_V6.join(", "),
            ),
            vec![FixId::OpenFirewallPort],
        );
    }
    let ours = dalinar_rules(facts, network);
    if !ours.is_empty() {
        return not_ok(
            id,
            label,
            Status::Warn,
            "firewall_rule_unused",
            format!(
                "Network Access is off, but Dalinar's rule letting port {} in is still in {}. \
                 Remove it?",
                ours[0].port,
                names(ours.iter().map(|r| r.firewall))
            ),
            vec![FixId::CloseFirewallPort],
        );
    }
    pass(
        id,
        label,
        format!(
            "{all} {verb} active. Network Access is off; once it's on, {all} may block port \
             {port} and Dalinar offers to open it."
        ),
    )
}
