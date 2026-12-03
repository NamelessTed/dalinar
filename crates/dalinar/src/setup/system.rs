//! The real [`HostSystem`]: device nodes and `/proc/self/status` for
//! access, `id` for groups, `podman`, `systemctl --user` and the linger
//! directory, and `pkexec` for the one privileged run (ADR-0009). That run
//! goes through `systemd-run --user`, so `pkexec`, the helper and the
//! `pacman` it runs are never children of `dalinar.service` (ADR-0010).
//!
//! Reading is unprivileged and changes nothing. Every path and program is
//! a field, so `tests/host_system.rs` points them at a temp dir and stub
//! scripts.

use std::collections::BTreeMap;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use futures_util::future::BoxFuture;
use tokio::process::Command;

use super::host::{
    BootUnit, DeviceNode, Firewall, FirewallFacts, FixError, FixErrorKind, HostFacts, HostSystem,
    OpenPort, PodmanFact, PrivilegedAction,
};

/// How long reading one fact may take (`podman info` can be slow cold).
const READ_TIMEOUT: Duration = Duration::from_secs(30);
/// How long the user has to answer the authentication prompt.
const PROMPT_TIMEOUT: Duration = Duration::from_secs(5 * 60);

#[derive(Debug, Clone)]
pub struct SystemHost {
    /// `/dev`.
    pub dev: PathBuf,
    /// `/proc/self/status`: this process's uid and groups.
    pub proc_status: PathBuf,
    /// `/etc/group`: names for the nodes' group ids.
    pub group_file: PathBuf,
    /// `/var/lib/systemd/linger`: one file per lingering user.
    pub linger_dir: PathBuf,
    /// `/proc/self/limits`: this process's resource limits (locked memory).
    pub proc_limits: PathBuf,
    /// `/sys/class/drm`: the amdgpu cards' GTT limit (read only).
    pub drm: PathBuf,
    pub id: PathBuf,
    pub podman: PathBuf,
    pub systemctl: PathBuf,
    /// `pkexec`, by absolute path: the polkit rule names this action's
    /// program, and a PATH lookup could pick another one up.
    pub pkexec: PathBuf,
    /// Starts the privileged run in its own transient user unit (ADR-0010).
    pub systemd_run: PathBuf,
    /// `/etc/nftables.conf`: what `nftables.service` loads (39).
    pub nftables_conf: PathBuf,
    /// ufw's own rules (`/etc/ufw/user.rules`, `user6.rules`).
    pub ufw_rules: Vec<PathBuf>,
}

impl Default for SystemHost {
    fn default() -> Self {
        Self {
            dev: "/dev".into(),
            proc_status: "/proc/self/status".into(),
            group_file: "/etc/group".into(),
            linger_dir: "/var/lib/systemd/linger".into(),
            proc_limits: "/proc/self/limits".into(),
            drm: "/sys/class/drm".into(),
            id: "id".into(),
            podman: "podman".into(),
            systemctl: "systemctl".into(),
            pkexec: "/usr/bin/pkexec".into(),
            systemd_run: "/usr/bin/systemd-run".into(),
            nftables_conf: "/etc/nftables.conf".into(),
            ufw_rules: vec!["/etc/ufw/user.rules".into(), "/etc/ufw/user6.rules".into()],
        }
    }
}

struct Output {
    ok: bool,
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

enum RunError {
    NotFound,
    Other(String),
}

/// Milliseconds since the epoch: names one privileged run's transient unit.
fn millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis().try_into().unwrap_or(0))
        .unwrap_or(0)
}

async fn run(program: &Path, args: &[&str], limit: Duration) -> Result<Output, RunError> {
    let child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => RunError::NotFound,
            _ => RunError::Other(format!("cannot run {}: {e}", program.display())),
        })?;
    let out = tokio::time::timeout(limit, child.wait_with_output())
        .await
        .map_err(|_| {
            RunError::Other(format!(
                "{} took longer than {} s",
                program.display(),
                limit.as_secs()
            ))
        })?
        .map_err(|e| RunError::Other(format!("{}: {e}", program.display())))?;
    Ok(Output {
        ok: out.status.success(),
        code: out.status.code(),
        stdout: String::from_utf8_lossy(&out.stdout).trim().to_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).trim().to_owned(),
    })
}

/// The last ~400 characters of a command's complaint.
fn tail(s: &str) -> String {
    let s = s.trim();
    let start = s.len().saturating_sub(400);
    let start = (start..s.len())
        .find(|i| s.is_char_boundary(*i))
        .unwrap_or(0);
    s[start..].to_owned()
}

/// This process's uid and every group id it has.
fn process_ids(status: &str) -> (u32, Vec<u32>) {
    let field = |name: &str| {
        status
            .lines()
            .find_map(|l| l.strip_prefix(name))
            .map(|v| {
                v.split_whitespace()
                    .filter_map(|n| n.parse::<u32>().ok())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    };
    // Effective ids: the second column.
    let uid = field("Uid:").get(1).copied().unwrap_or(u32::MAX);
    let mut gids = field("Groups:");
    gids.extend(field("Gid:").get(1).copied());
    (uid, gids)
}

fn group_names(group_file: &str) -> BTreeMap<u32, String> {
    group_file
        .lines()
        .filter_map(|l| {
            let mut parts = l.split(':');
            let name = parts.next()?;
            let gid = parts.nth(1)?.parse().ok()?;
            Some((gid, name.to_owned()))
        })
        .collect()
}

impl SystemHost {
    fn node(
        &self,
        path: &Path,
        uid: u32,
        gids: &[u32],
        names: &BTreeMap<u32, String>,
    ) -> Option<DeviceNode> {
        let meta = std::fs::metadata(path).ok()?;
        let mode = meta.mode() & 0o7777;
        let accessible = if meta.uid() == uid {
            mode & 0o600 == 0o600
        } else if gids.contains(&meta.gid()) {
            mode & 0o060 == 0o060
        } else {
            mode & 0o006 == 0o006
        };
        Some(DeviceNode {
            path: Path::new("/dev")
                .join(path.strip_prefix(&self.dev).unwrap_or(path))
                .display()
                .to_string(),
            group: names
                .get(&meta.gid())
                .cloned()
                .unwrap_or_else(|| meta.gid().to_string()),
            mode,
            accessible,
        })
    }

    fn dri_nodes(
        &self,
        prefix: &str,
        uid: u32,
        gids: &[u32],
        names: &BTreeMap<u32, String>,
    ) -> Vec<DeviceNode> {
        let mut paths: Vec<PathBuf> = std::fs::read_dir(self.dev.join("dri"))
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(prefix))
            .map(|e| e.path())
            .collect();
        // renderD128 before renderD129, card0 before card1.
        paths.sort_by_key(|p| {
            let name = p.file_name().unwrap_or_default().to_string_lossy();
            name[prefix.len()..].parse::<u32>().unwrap_or(u32::MAX)
        });
        paths
            .iter()
            .filter_map(|p| self.node(p, uid, gids, names))
            .collect()
    }

    async fn groups(&self, user: Option<&str>) -> Vec<String> {
        let mut args = vec!["-Gn"];
        args.extend(user);
        match run(&self.id, &args, READ_TIMEOUT).await {
            Ok(o) if o.ok => o.stdout.split_whitespace().map(str::to_owned).collect(),
            _ => vec![],
        }
    }

    async fn podman(&self) -> PodmanFact {
        let version = match run(&self.podman, &["--version"], READ_TIMEOUT).await {
            Err(RunError::NotFound) => return PodmanFact::Missing,
            Err(RunError::Other(m)) => return PodmanFact::Broken { message: m },
            Ok(o) if !o.ok => {
                return PodmanFact::Broken {
                    message: tail(&o.stderr),
                };
            }
            Ok(o) => o.stdout.rsplit(' ').next().unwrap_or_default().to_owned(),
        };
        match run(&self.podman, &["info", "--format", "json"], READ_TIMEOUT).await {
            Ok(o) if o.ok => PodmanFact::Working { version },
            Ok(o) => PodmanFact::Broken {
                message: tail(if o.stderr.is_empty() {
                    &o.stdout
                } else {
                    &o.stderr
                }),
            },
            Err(RunError::NotFound) => PodmanFact::Missing,
            Err(RunError::Other(m)) => PodmanFact::Broken { message: m },
        }
    }

    async fn boot_unit(&self) -> BootUnit {
        let args = ["--user", "is-enabled", "dalinar.service"];
        match run(&self.systemctl, &args, READ_TIMEOUT).await {
            Err(RunError::NotFound) => BootUnit::Unknown("systemctl isn't installed".into()),
            Err(RunError::Other(m)) => BootUnit::Unknown(m),
            Ok(o) => {
                let state = o.stdout.lines().next().unwrap_or_default();
                match state {
                    "enabled" | "enabled-runtime" | "linked" | "linked-runtime" | "alias" => {
                        BootUnit::Enabled
                    }
                    "disabled" | "static" | "indirect" | "masked" | "masked-runtime" => {
                        BootUnit::Disabled
                    }
                    "not-found" => BootUnit::NotInstalled,
                    _ if o.stderr.contains("No such file") || o.stderr.contains("not found") => {
                        BootUnit::NotInstalled
                    }
                    _ => BootUnit::Unknown(tail(if o.stderr.is_empty() {
                        &o.stdout
                    } else {
                        &o.stderr
                    })),
                }
            }
        }
    }
}

/// The comment on the helper's ufw rules (hex-encoded in `user.rules`).
const DALINAR_COMMENT: &str = "dalinar network access";

/// `80`, `8000-8100` (nft) or `8000:8100` (ufw) → the range.
fn port_range(word: &str) -> Option<(u16, u16)> {
    let word = word.trim_matches(|c: char| c == ',' || c == '{' || c == '}');
    match word.split_once(['-', ':']) {
        Some((a, b)) => Some((a.parse().ok()?, b.parse().ok()?)),
        None => word.parse().ok().map(|p| (p, p)),
    }
}

/// The TCP ports `/etc/nftables.conf` accepts: `tcp dport ... accept`
/// lines (named services such as `ssh` aren't resolved). Lines inside the
/// helper's `# dalinar begin` / `# dalinar end` block are Dalinar's.
pub fn nftables_open_ports(conf: &str) -> Vec<OpenPort> {
    let mut ours = false;
    let mut found = vec![];
    for line in conf.lines() {
        let t = line.trim();
        if t.starts_with("# dalinar begin") {
            ours = true;
            continue;
        }
        if t.starts_with("# dalinar end") {
            ours = false;
            continue;
        }
        let rule = t.split('#').next().unwrap_or_default();
        let words: Vec<&str> = rule.split_whitespace().collect();
        if !words.contains(&"accept") {
            continue;
        }
        let Some(at) = words.windows(2).position(|w| w == ["tcp", "dport"]) else {
            continue;
        };
        let rest = &words[at + 2..];
        // One port / range, or a `{ a, b-c }` set.
        let ports: Vec<&str> = match rest.first() {
            Some(w) if w.starts_with('{') => {
                let end = rest.iter().position(|w| w.ends_with('}')).unwrap_or(0);
                rest[..=end].to_vec()
            }
            Some(w) => vec![*w],
            None => vec![],
        };
        for (first, last) in ports.into_iter().filter_map(port_range) {
            let open = OpenPort {
                firewall: Firewall::Nftables,
                first_port: first,
                last_port: last,
                by_dalinar: ours,
            };
            if !found.contains(&open) {
                found.push(open);
            }
        }
    }
    found
}

/// The TCP ports ufw's `user.rules` let in, from its `### tuple ###`
/// lines: `action proto dport dst sport src [dapp sapp] direction
/// [comment=<hex>]`.
pub fn ufw_open_ports(rules: &str) -> Vec<OpenPort> {
    let ours = hex_encode(DALINAR_COMMENT);
    rules
        .lines()
        .filter_map(|l| l.strip_prefix("### tuple ###"))
        .filter_map(|t| {
            let w: Vec<&str> = t.split_whitespace().collect();
            let (action, proto, dport) = (*w.first()?, *w.get(1)?, *w.get(2)?);
            let inbound = w.iter().skip(6).any(|x| *x == "in" || x.starts_with("in_"));
            if !(action.starts_with("allow") || action.starts_with("limit"))
                || !(proto == "tcp" || proto == "any")
                || !inbound
            {
                return None;
            }
            let by_dalinar = w
                .iter()
                .any(|x| x.strip_prefix("comment=") == Some(ours.as_str()));
            Some(
                dport
                    .split(',')
                    .filter_map(port_range)
                    .map(|(first, last)| OpenPort {
                        firewall: Firewall::Ufw,
                        first_port: first,
                        last_port: last,
                        by_dalinar,
                    })
                    .collect::<Vec<_>>(),
            )
        })
        .flatten()
        .collect()
}

fn hex_encode(s: &str) -> String {
    s.bytes().map(|b| format!("{b:02x}")).collect()
}

/// A config file's text: `Ok(None)` when there is none (nothing opened),
/// `Err` when it exists but this service may not read it.
fn read_config(path: &Path) -> Result<Option<String>, ()> {
    match std::fs::read_to_string(path) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(()),
    }
}

impl SystemHost {
    async fn firewall(&self) -> FirewallFacts {
        let mut args = vec!["is-active"];
        args.extend(Firewall::ALL.map(Firewall::unit));
        // One state per unit, in order; exit 3 when any isn't active.
        let active = match run(&self.systemctl, &args, READ_TIMEOUT).await {
            Err(RunError::NotFound) => Err("systemctl isn't installed".to_owned()),
            Err(RunError::Other(m)) => Err(m),
            Ok(o) => {
                let states: Vec<&str> = o.stdout.lines().map(str::trim).collect();
                if states.len() == Firewall::ALL.len() {
                    Ok(Firewall::ALL
                        .into_iter()
                        .zip(states)
                        .filter(|(_, s)| *s == "active" || *s == "reloading")
                        .map(|(f, _)| f)
                        .collect())
                } else {
                    Err(tail(if o.stderr.is_empty() {
                        &o.stdout
                    } else {
                        &o.stderr
                    }))
                }
            }
        };
        let mut open_ports = vec![];
        let mut readable = vec![];
        if let Ok(text) = read_config(&self.nftables_conf) {
            readable.push(Firewall::Nftables);
            open_ports.extend(nftables_open_ports(&text.unwrap_or_default()));
        }
        let ufw: Result<Vec<Option<String>>, ()> =
            self.ufw_rules.iter().map(|p| read_config(p)).collect();
        if let Ok(files) = ufw {
            readable.push(Firewall::Ufw);
            for text in files.into_iter().flatten() {
                for p in ufw_open_ports(&text) {
                    // user.rules and user6.rules repeat each rule.
                    if !open_ports.contains(&p) {
                        open_ports.push(p);
                    }
                }
            }
        }
        FirewallFacts {
            active,
            open_ports,
            readable,
        }
    }
}

/// The GPU-accessible system memory limit (GTT) the amdgpu driver publishes
/// for each card (`device/mem_info_gtt_total`, bytes; kernel docs:
/// drm/amdgpu, "mem_info_gtt_total"): the smallest reading of the amdgpu
/// cards under `drm` (`card<N>` only, so connectors are skipped). `None`
/// when no amdgpu card reports one. Reading only.
pub fn gtt_total_bytes(drm: &Path) -> Option<u64> {
    let entries = std::fs::read_dir(drm).ok()?;
    entries
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_str()
                .and_then(|n| n.strip_prefix("card"))
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        })
        .filter_map(|e| {
            let dev = e.path().join("device");
            let uevent = std::fs::read_to_string(dev.join("uevent")).ok()?;
            let amdgpu = uevent
                .lines()
                .any(|l| l.strip_prefix("DRIVER=") == Some("amdgpu"));
            if !amdgpu {
                return None;
            }
            std::fs::read_to_string(dev.join("mem_info_gtt_total"))
                .ok()?
                .trim()
                .parse::<u64>()
                .ok()
        })
        .min()
}

impl HostSystem for SystemHost {
    fn facts(&self) -> BoxFuture<'_, HostFacts> {
        Box::pin(async move {
            let status = std::fs::read_to_string(&self.proc_status).unwrap_or_default();
            let (uid, gids) = process_ids(&status);
            let names = group_names(&std::fs::read_to_string(&self.group_file).unwrap_or_default());
            let user = match run(&self.id, &["-un"], READ_TIMEOUT).await {
                Ok(o) if o.ok => o.stdout,
                _ => std::env::var("USER").unwrap_or_else(|_| uid.to_string()),
            };
            let (podman, account_groups, service_groups, boot_unit) = tokio::join!(
                self.podman(),
                self.groups(Some(&user)),
                self.groups(None),
                self.boot_unit(),
            );
            HostFacts {
                podman,
                kfd: self.node(&self.dev.join("kfd"), uid, &gids, &names),
                render_nodes: self.dri_nodes("renderD", uid, &gids, &names),
                card_nodes: self.dri_nodes("card", uid, &gids, &names),
                account_groups,
                service_groups,
                lingering: self.linger_dir.join(&user).exists(),
                boot_unit,
                memlock_limit_bytes: crate::containers::memlock_hard_limit(
                    &std::fs::read_to_string(&self.proc_limits).unwrap_or_default(),
                ),
                gtt_total_bytes: gtt_total_bytes(&self.drm),
                firewall: self.firewall().await,
                user,
            }
        })
    }

    fn run_privileged<'a>(
        &'a self,
        helper: &'a Path,
        actions: &'a [PrivilegedAction],
    ) -> BoxFuture<'a, Result<(), FixError>> {
        Box::pin(async move {
            if !helper.is_file() {
                return Err(FixError::new(
                    FixErrorKind::HelperMissing,
                    format!(
                        "the privileged helper {} isn't installed (it ships in the Dalinar \
                         package); run the commands shown in a terminal instead",
                        helper.display()
                    ),
                ));
            }
            if !self.pkexec.is_file() {
                return Err(FixError::new(
                    FixErrorKind::PkexecMissing,
                    "pkexec (polkit) isn't installed; run the commands shown in a terminal instead",
                ));
            }
            if !self.systemd_run.is_file() {
                return Err(FixError::new(
                    FixErrorKind::PkexecMissing,
                    "systemd-run isn't installed; run the commands shown in a terminal instead",
                ));
            }
            let helper_arg = helper.display().to_string();
            let words: Vec<String> = actions.iter().flat_map(|a| a.helper_args()).collect();
            // A transient systemd user unit, never a child of this service
            // (ADR-0010): the helper's pacman survives a restart of
            // `dalinar.service`. `--pipe` forwards the unit's output here,
            // waits for it, and passes its exit code (pkexec's 126/127) on.
            let unit = format!("dalinar-setup-{}", millis());
            let mut args: Vec<String> = vec![
                "--user".into(),
                "--pipe".into(),
                "--collect".into(),
                "--quiet".into(),
                "--service-type=exec".into(),
                format!("--unit={unit}"),
                "--description=Dalinar first-run setup".into(),
                "--".into(),
                self.pkexec.display().to_string(),
                helper_arg,
            ];
            args.extend(words);
            let argv: Vec<&str> = args.iter().map(String::as_str).collect();
            tracing::info!("asking for system authentication: {}", args.join(" "));
            match run(&self.systemd_run, &argv, PROMPT_TIMEOUT).await {
                Err(RunError::NotFound) => Err(FixError::new(
                    FixErrorKind::PkexecMissing,
                    "systemd-run isn't installed; run the commands shown in a terminal instead",
                )),
                Err(RunError::Other(m)) => Err(FixError::new(FixErrorKind::Failed, m)),
                Ok(o) if o.ok => Ok(()),
                // pkexec(1): 126 = the prompt was dismissed, 127 = not
                // authorized / couldn't authenticate (e.g. no agent).
                Ok(o) if o.code == Some(126) => Err(FixError::new(
                    FixErrorKind::Cancelled,
                    "the system authentication prompt was dismissed; nothing was changed",
                )),
                Ok(o) if o.code == Some(127) => Err(FixError::new(
                    FixErrorKind::NotAuthorized,
                    format!(
                        "system authentication didn't succeed{}",
                        if o.stderr.is_empty() {
                            String::new()
                        } else {
                            format!(": {}", tail(&o.stderr))
                        }
                    ),
                )),
                Ok(o) => Err(FixError::new(
                    FixErrorKind::Failed,
                    format!(
                        "the helper failed (exit {}): {}",
                        o.code.map_or("signal".into(), |c| c.to_string()),
                        tail(&o.stderr)
                    ),
                )),
            }
        })
    }

    fn enable_boot_service(&self) -> BoxFuture<'_, Result<(), FixError>> {
        Box::pin(async move {
            let args = ["--user", "enable", "dalinar.service"];
            match run(&self.systemctl, &args, READ_TIMEOUT).await {
                Ok(o) if o.ok => Ok(()),
                Ok(o) => Err(FixError::new(
                    FixErrorKind::Failed,
                    format!("systemctl --user enable failed: {}", tail(&o.stderr)),
                )),
                Err(RunError::NotFound) => Err(FixError::new(
                    FixErrorKind::Failed,
                    "systemctl isn't installed",
                )),
                Err(RunError::Other(m)) => Err(FixError::new(FixErrorKind::Failed, m)),
            }
        })
    }
}
