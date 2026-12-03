//! The Host System adapter: what the first-run wizard reads about the Host
//! and the two ways it changes it. Facts are plain data so a fake can set
//! each one; turning them into pass / warn / fail is `checks.rs`.

use std::path::Path;

use futures_util::future::BoxFuture;
use serde::{Deserialize, Serialize};

/// Everything the Host Checks look at, read in one go.
#[derive(Debug, Clone, PartialEq)]
pub struct HostFacts {
    /// The account the service runs as (the one fixes apply to).
    pub user: String,
    pub podman: PodmanFact,
    /// `/dev/kfd` (ROCm's compute node); `None` when absent.
    pub kfd: Option<DeviceNode>,
    /// `/dev/dri/renderD*`: what containers get for each Device.
    pub render_nodes: Vec<DeviceNode>,
    /// `/dev/dri/card*`: the display nodes (`video` group).
    pub card_nodes: Vec<DeviceNode>,
    /// The groups the account is a member of in the group database: what
    /// the next login (or reboot, for the boot service) will have.
    pub account_groups: Vec<String>,
    /// The groups this service process has right now: what containers get
    /// (`keep-groups`), fixed when the user's systemd manager started.
    pub service_groups: Vec<String>,
    /// `loginctl enable-linger`: the user's systemd manager starts at boot.
    pub lingering: bool,
    pub boot_unit: BootUnit,
    /// This service's hard limit on locked memory (`/proc/self/limits`),
    /// which its rootless containers can't go above; `None` = unlimited
    /// (SPEC-C-10).
    pub memlock_limit_bytes: Option<u64>,
    /// The GPU-accessible system memory limit (GTT) the amdgpu driver
    /// reports, in bytes: the smallest `mem_info_gtt_total` of the amdgpu
    /// cards. `None` when no amdgpu card reports one (no reading, no warning).
    pub gtt_total_bytes: Option<u64>,
    /// The firewall services running and what their configs (where this
    /// service may read them) let in (39).
    pub firewall: FirewallFacts,
}

/// A firewall service Dalinar can open a port in (39).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Firewall {
    /// `nftables.service` loading `/etc/nftables.conf` (Arch's stock one).
    Nftables,
    Firewalld,
    Ufw,
}

/// The only sources Dalinar's firewall rule lets in: private IPv4 ranges,
/// IPv6 link-local and unique-local. The helper has the same list.
pub const PRIVATE_V4: [&str; 3] = ["10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16"];
pub const PRIVATE_V6: [&str; 2] = ["fe80::/10", "fc00::/7"];

/// One firewall's rule commands, as terminal commands, for a rule's port
/// (`manual_open` and `manual_close` are a row's `open`/`close`).
pub type RuleCommand = fn(FirewallRule) -> String;

/// One row of the firewall table (39): what the checks call this firewall,
/// the systemd unit that says whether it's running, and its two rule
/// commands. `name()`, `unit()`, `manual_open()` and `manual_close()` all
/// read this one table, so nothing outside it switches on `Firewall`.
pub struct FirewallRow {
    pub firewall: Firewall,
    pub name: &'static str,
    pub unit: &'static str,
    /// What the helper's `open-port` does, as terminal commands.
    pub open: RuleCommand,
    /// What the helper's `close-port` does, as terminal commands.
    pub close: RuleCommand,
}

impl Firewall {
    /// In the order the checks name them.
    pub const ALL: [Firewall; 3] = [Firewall::Nftables, Firewall::Firewalld, Firewall::Ufw];

    const NFTABLES: FirewallRow = FirewallRow {
        firewall: Firewall::Nftables,
        name: "nftables",
        unit: "nftables.service",
        open: nftables_open,
        close: nftables_close,
    };
    const FIREWALLD: FirewallRow = FirewallRow {
        firewall: Firewall::Firewalld,
        name: "firewalld",
        unit: "firewalld.service",
        open: firewalld_open,
        close: firewalld_close,
    };
    const UFW: FirewallRow = FirewallRow {
        firewall: Firewall::Ufw,
        name: "ufw",
        unit: "ufw.service",
        open: ufw_open,
        close: ufw_close,
    };

    /// The table: one row per firewall, in `ALL` order.
    pub const TABLE: [FirewallRow; 3] = [Firewall::NFTABLES, Firewall::FIREWALLD, Firewall::UFW];

    /// This firewall's row — the single lookup every reader shares; an
    /// exhaustive match so a new firewall must say what its row is.
    pub fn row(self) -> FirewallRow {
        match self {
            Firewall::Nftables => Firewall::NFTABLES,
            Firewall::Firewalld => Firewall::FIREWALLD,
            Firewall::Ufw => Firewall::UFW,
        }
    }

    pub fn name(self) -> &'static str {
        self.row().name
    }

    /// The systemd system unit that says whether it's running.
    pub fn unit(self) -> &'static str {
        self.row().unit
    }
}

/// One TCP port in one firewall.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct FirewallRule {
    pub firewall: Firewall,
    pub port: u16,
}

/// TCP ports a firewall's config lets in (a single port or a range).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenPort {
    pub firewall: Firewall,
    pub first_port: u16,
    pub last_port: u16,
    /// Dalinar's own rule (the helper's): the only kind it offers to remove.
    pub by_dalinar: bool,
}

impl OpenPort {
    pub fn single(firewall: Firewall, port: u16, by_dalinar: bool) -> Self {
        Self {
            firewall,
            first_port: port,
            last_port: port,
            by_dalinar,
        }
    }

    pub fn covers(&self, port: u16) -> bool {
        (self.first_port..=self.last_port).contains(&port)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct FirewallFacts {
    /// The firewall services systemd reports active (`systemctl
    /// is-active`, no root needed), or why it couldn't say.
    pub active: Result<Vec<Firewall>, String>,
    /// Ports the readable configs let in. The live ruleset needs root to
    /// read, so this is what the config says, never what the kernel does.
    pub open_ports: Vec<OpenPort>,
    /// The firewalls whose config this service could read: for the others,
    /// `open_ports` knows nothing (firewalld's zones are root-only).
    pub readable: Vec<Firewall>,
}

impl Default for FirewallFacts {
    /// No firewall service running.
    fn default() -> Self {
        Self {
            active: Ok(vec![]),
            open_ports: vec![],
            readable: vec![Firewall::Nftables, Firewall::Ufw],
        }
    }
}

/// What the helper's `open-port` does, as terminal commands: the table
/// row's `open` command for the rule's firewall (39).
pub fn manual_open(r: FirewallRule) -> String {
    (r.firewall.row().open)(r)
}

/// What the helper's `close-port` does, as terminal commands: the row's
/// `close`.
pub fn manual_close(r: FirewallRule) -> String {
    (r.firewall.row().close)(r)
}

fn ufw_open(r: FirewallRule) -> String {
    let port = r.port;
    all_ranges()
        .map(|(_, range)| {
            format!(
                "sudo ufw allow from {range} to any port {port} proto tcp comment \
                     'dalinar network access'"
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn firewalld_open(r: FirewallRule) -> String {
    let port = r.port;
    all_ranges()
        .map(|(family, range)| {
            format!(
                "sudo firewall-cmd --permanent --add-rich-rule='{}'",
                rich_rule(family, range, port)
            )
        })
        .chain(["sudo firewall-cmd --reload".to_owned()])
        .collect::<Vec<_>>()
        .join("\n")
}

fn nftables_open(r: FirewallRule) -> String {
    let port = r.port;
    format!(
        "sudo cp /etc/nftables.conf /etc/nftables.conf.dalinar-backup\n\
             sudoedit /etc/nftables.conf   # in `chain input`, before its reject rule, add:\n\
             #   tcp dport {port} ip saddr {{ {} }} accept\n\
             #   tcp dport {port} ip6 saddr {{ {} }} accept\n\
             sudo nft -c -f /etc/nftables.conf && sudo nft -f /etc/nftables.conf",
        PRIVATE_V4.join(", "),
        PRIVATE_V6.join(", "),
    )
}

fn ufw_close(r: FirewallRule) -> String {
    let port = r.port;
    all_ranges()
        .map(|(_, range)| {
            // ufw's delete matches a rule's full tuple, comment included:
            // the open command above adds the Dalinar comment, so the
            // close command must repeat it exactly or the rule it wrote
            // silently survives (ticket 39's own implementer flagged
            // this; the helper's close path also verifies afterwards
            // that nothing with this comment is left, see the helper).
            format!(
                "sudo ufw delete allow from {range} to any port {port} proto tcp comment \
                     'dalinar network access'"
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn firewalld_close(r: FirewallRule) -> String {
    let port = r.port;
    all_ranges()
        .map(|(family, range)| {
            format!(
                "sudo firewall-cmd --permanent --remove-rich-rule='{}'",
                rich_rule(family, range, port)
            )
        })
        .chain(["sudo firewall-cmd --reload".to_owned()])
        .collect::<Vec<_>>()
        .join("\n")
}

fn nftables_close(_r: FirewallRule) -> String {
    "sudo cp /etc/nftables.conf /etc/nftables.conf.dalinar-backup\n\
             sudoedit /etc/nftables.conf   # delete the lines from `# dalinar begin` to `# dalinar end`\n\
             sudo nft -c -f /etc/nftables.conf && sudo nft -f /etc/nftables.conf"
        .to_owned()
}

fn all_ranges() -> impl Iterator<Item = (&'static str, &'static str)> {
    PRIVATE_V4
        .iter()
        .map(|r| ("ipv4", *r))
        .chain(PRIVATE_V6.iter().map(|r| ("ipv6", *r)))
}

fn rich_rule(family: &str, range: &str, port: u16) -> String {
    format!(
        r#"rule family="{family}" source address="{range}" port port="{port}" protocol="tcp" accept"#
    )
}

#[derive(Debug, Clone, PartialEq)]
pub enum PodmanFact {
    /// No `podman` on the `PATH`.
    Missing,
    /// `podman` is there but `podman info` fails.
    Broken {
        message: String,
    },
    Working {
        version: String,
    },
}

/// A device node and whether this service may open it read-write.
#[derive(Debug, Clone, PartialEq)]
pub struct DeviceNode {
    pub path: String,
    /// The owning group's name (e.g. `render`).
    pub group: String,
    /// Permission bits, e.g. `0o666`.
    pub mode: u32,
    /// Read-write for this process, by owner, group or world bits.
    pub accessible: bool,
}

impl DeviceNode {
    /// Read-write for everyone, whatever their groups.
    pub fn world_accessible(&self) -> bool {
        self.mode & 0o006 == 0o006
    }
}

/// The packaged `dalinar.service` user unit (21, ADR-0008).
#[derive(Debug, Clone, PartialEq)]
pub enum BootUnit {
    /// No such unit: the service runs from a build, not the package.
    NotInstalled,
    Disabled,
    Enabled,
    /// `systemctl --user` couldn't tell (e.g. no user bus).
    Unknown(String),
}

/// One thing the privileged helper does. All of a fix run's actions go to
/// one helper run, so there is one authentication prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrivilegedAction {
    /// Add the invoking user to this group (only `video` / `render`).
    AddToGroup(String),
    /// `loginctl enable-linger` for the invoking user.
    EnableLingering,
    /// Install the `podman` package.
    InstallPodman,
    /// Let TCP to this port in from private LAN ranges only (39).
    OpenPort(FirewallRule),
    /// Take Dalinar's rule for this port out again.
    ClosePort(FirewallRule),
}

impl PrivilegedAction {
    /// The helper's command-line words for this action.
    pub fn helper_args(&self) -> Vec<String> {
        match self {
            PrivilegedAction::AddToGroup(g) => vec!["add-group".into(), g.clone()],
            PrivilegedAction::EnableLingering => vec!["enable-linger".into()],
            PrivilegedAction::InstallPodman => vec!["install-podman".into()],
            PrivilegedAction::OpenPort(r) => vec![
                "open-port".into(),
                r.firewall.name().into(),
                r.port.to_string(),
            ],
            PrivilegedAction::ClosePort(r) => vec![
                "close-port".into(),
                r.firewall.name().into(),
                r.port.to_string(),
            ],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FixErrorKind {
    /// The user dismissed the authentication prompt.
    Cancelled,
    /// Authentication failed or no authentication agent could ask.
    NotAuthorized,
    /// The privileged helper isn't installed at the configured path.
    HelperMissing,
    /// `pkexec` itself is missing.
    PkexecMissing,
    /// The helper (or `systemctl`) ran and failed.
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FixError {
    pub kind: FixErrorKind,
    pub message: String,
}

impl FixError {
    pub fn new(kind: FixErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

/// Outside-world seam for the first-run wizard (22).
pub trait HostSystem: Send + Sync + 'static {
    /// Read the Host's facts. Read-only; may run short commands.
    fn facts(&self) -> BoxFuture<'_, HostFacts>;

    /// Run `helper` once through `pkexec` with every action: exactly one
    /// system authentication prompt, answered outside Dalinar.
    fn run_privileged<'a>(
        &'a self,
        helper: &'a Path,
        actions: &'a [PrivilegedAction],
    ) -> BoxFuture<'a, Result<(), FixError>>;

    /// `systemctl --user enable dalinar.service` (no authentication).
    fn enable_boot_service(&self) -> BoxFuture<'_, Result<(), FixError>>;
}
