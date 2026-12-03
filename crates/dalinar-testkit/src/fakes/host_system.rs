//! A Host System for the first-run wizard (22): every fact settable, and
//! fixes that change the facts the way the real Host would.
//!
//! - `add-group` adds to the *account's* groups only: the running service
//!   keeps its old groups until a restart, like the real one (ADR-0008).
//! - Every privileged run is recorded (helper path + actions), so a test
//!   can count authentication prompts.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use dalinar::setup::{
    BootUnit, DeviceNode, Firewall, FirewallFacts, FixError, HostFacts, HostSystem, OpenPort,
    PodmanFact, PrivilegedAction,
};
use futures_util::future::BoxFuture;
use tokio::sync::watch;

/// One `pkexec <helper> ...` run: one system authentication prompt.
#[derive(Debug, Clone, PartialEq)]
pub struct PrivilegedRun {
    pub helper: PathBuf,
    pub actions: Vec<PrivilegedAction>,
}

#[derive(Clone)]
pub struct FakeHostSystem {
    inner: Arc<Mutex<Inner>>,
    /// While held, a privileged run (its authentication prompt) waits here.
    gate: Arc<watch::Sender<bool>>,
}

struct Inner {
    facts: HostFacts,
    privileged_runs: Vec<PrivilegedRun>,
    boot_enables: usize,
    privileged_error: Option<FixError>,
    boot_error: Option<FixError>,
}

fn node(path: &str, group: &str, mode: u32) -> DeviceNode {
    DeviceNode {
        path: path.into(),
        group: group.into(),
        mode,
        accessible: true,
    }
}

fn groups(names: &[&str]) -> Vec<String> {
    names.iter().map(|g| g.to_string()).collect()
}

impl FakeHostSystem {
    pub fn new(facts: HostFacts) -> Self {
        Self {
            inner: Arc::new(Mutex::new(Inner {
                facts,
                privileged_runs: vec![],
                boot_enables: 0,
                privileged_error: None,
                boot_error: None,
            })),
            gate: Arc::new(watch::channel(false).0),
        }
    }

    /// Everything ready: Podman works, the nodes are there and the user
    /// (`dalinar`) is in `video` and `render`, Dalinar starts at boot.
    pub fn prepared() -> Self {
        let both = groups(&["dalinar", "video", "render"]);
        Self::new(HostFacts {
            user: "dalinar".into(),
            podman: PodmanFact::Working {
                version: "6.2.0".into(),
            },
            kfd: Some(node("/dev/kfd", "render", 0o660)),
            render_nodes: vec![
                node("/dev/dri/renderD128", "render", 0o660),
                node("/dev/dri/renderD129", "render", 0o660),
            ],
            card_nodes: vec![
                node("/dev/dri/card0", "video", 0o660),
                node("/dev/dri/card1", "video", 0o660),
            ],
            account_groups: both.clone(),
            service_groups: both,
            lingering: true,
            boot_unit: BootUnit::Enabled,
            memlock_limit_bytes: None,
            // A 64 GiB GTT: enough for the Paiton native worker.
            gtt_total_bytes: Some(64 * 1024 * 1024 * 1024),
            firewall: FirewallFacts::default(),
        })
    }

    /// The real desktop Host: `nameless` is in `video` but not `render`;
    /// `/dev/kfd` and `renderD*` are 0666 (systemd's udev default), so they
    /// open anyway; ufw is active (as on the real desktop, 2026-11-26).
    /// Everything else is ready.
    pub fn desktop() -> Self {
        let host = Self::prepared();
        host.update(|f| {
            // The live reading (mem_info_gtt_total, 2026-11-29): 30.97 GiB.
            f.gtt_total_bytes = Some(33_255_931_904);
            f.user = "nameless".into();
            f.kfd = Some(node("/dev/kfd", "render", 0o666));
            f.render_nodes = vec![
                node("/dev/dri/renderD128", "render", 0o666),
                node("/dev/dri/renderD129", "render", 0o666),
            ];
            let g = groups(&["nameless", "wheel", "video"]);
            f.account_groups = g.clone();
            f.service_groups = g;
            f.firewall.active = Ok(vec![Firewall::Ufw]);
        });
        host
    }

    pub fn update(&self, f: impl FnOnce(&mut HostFacts)) {
        f(&mut self.inner.lock().unwrap().facts);
    }

    pub fn facts_now(&self) -> HostFacts {
        self.inner.lock().unwrap().facts.clone()
    }

    /// Make the next privileged runs fail (e.g. a dismissed prompt). They
    /// are still recorded: the prompt was shown.
    pub fn fail_privileged(&self, error: FixError) {
        self.inner.lock().unwrap().privileged_error = Some(error);
    }

    /// Leave the authentication prompt open: every privileged run prints
    /// nothing and waits here until [`Self::release_privileged`]. Models a
    /// `pkexec` still waiting for an answer when the caller gives up.
    pub fn hold_privileged(&self) {
        self.gate.send_replace(true);
    }

    pub fn release_privileged(&self) {
        self.gate.send_replace(false);
    }

    pub fn fail_boot_enable(&self, error: FixError) {
        self.inner.lock().unwrap().boot_error = Some(error);
    }

    /// Every privileged run so far, oldest first.
    pub fn privileged_runs(&self) -> Vec<PrivilegedRun> {
        self.inner.lock().unwrap().privileged_runs.clone()
    }

    /// How often `systemctl --user enable dalinar.service` ran.
    pub fn boot_enables(&self) -> usize {
        self.inner.lock().unwrap().boot_enables
    }
}

impl HostSystem for FakeHostSystem {
    fn facts(&self) -> BoxFuture<'_, HostFacts> {
        let facts = self.facts_now();
        Box::pin(async move { facts })
    }

    fn run_privileged<'a>(
        &'a self,
        helper: &'a Path,
        actions: &'a [PrivilegedAction],
    ) -> BoxFuture<'a, Result<(), FixError>> {
        Box::pin(async move {
            {
                let mut inner = self.inner.lock().unwrap();
                inner.privileged_runs.push(PrivilegedRun {
                    helper: helper.to_owned(),
                    actions: actions.to_vec(),
                });
                if let Some(e) = inner.privileged_error.clone() {
                    return Err(e);
                }
            }
            // The prompt stays open while the gate is held: the run is
            // recorded, then waits, like a `pkexec` awaiting an answer.
            let mut gate = self.gate.subscribe();
            let _ = gate.wait_for(|held| !held).await;
            let mut inner = self.inner.lock().unwrap();
            let f = &mut inner.facts;
            for a in actions {
                match a {
                    PrivilegedAction::AddToGroup(g) => {
                        if !f.account_groups.contains(g) {
                            f.account_groups.push(g.clone());
                        }
                    }
                    PrivilegedAction::EnableLingering => f.lingering = true,
                    PrivilegedAction::InstallPodman => {
                        f.podman = PodmanFact::Working {
                            version: "6.2.0".into(),
                        }
                    }
                    // Like the real Host: a rule only shows in the facts
                    // when this service can read that firewall's config.
                    PrivilegedAction::OpenPort(r) => {
                        let readable = f.firewall.readable.contains(&r.firewall);
                        let ours = OpenPort::single(r.firewall, r.port, true);
                        if readable && !f.firewall.open_ports.contains(&ours) {
                            f.firewall.open_ports.push(ours);
                        }
                    }
                    PrivilegedAction::ClosePort(r) => f.firewall.open_ports.retain(|p| {
                        !(p.by_dalinar && p.firewall == r.firewall && p.covers(r.port))
                    }),
                }
            }
            Ok(())
        })
    }

    fn enable_boot_service(&self) -> BoxFuture<'_, Result<(), FixError>> {
        Box::pin(async move {
            let mut inner = self.inner.lock().unwrap();
            inner.boot_enables += 1;
            if let Some(e) = inner.boot_error.clone() {
                return Err(e);
            }
            inner.facts.boot_unit = BootUnit::Enabled;
            Ok(())
        })
    }
}
