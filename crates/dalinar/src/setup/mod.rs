//! Setup (22): the backend of the first-run wizard.
//!
//! - Whether the wizard was finished (`<data_dir>/setup/state.json`). It
//!   can't be finished before the Model Library folder is chosen.
//! - The Host Checks: Podman, `/dev/kfd`, `/dev/dri`, `video` / `render`
//!   group membership, Device detection and the boot service, each pass /
//!   warn / fail with the fix that would clear it (`checks.rs`).
//! - Applying the fixes: every privileged one in **one** run of the
//!   packaged helper under `pkexec` (one system authentication prompt, ADR-0009),
//!   then the unprivileged ones. Dalinar never asks for or sees a password.
//!
//! Everything it learns about the Host comes through the [`HostSystem`]
//! adapter, so tests fake each failure. The real adapter is `system.rs`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use crate::access::Access;
use crate::adapters::Adapters;
use crate::config::ServiceConfig;
use crate::devices::DeviceProbe;
use crate::files::write_atomic;
use crate::library::Library;

pub mod checks;
pub mod host;
pub mod system;

pub use checks::{ChecksView, FixId, NetworkAccess};
pub use host::{
    BootUnit, DeviceNode, Firewall, FirewallFacts, FirewallRule, FixError, FixErrorKind, HostFacts,
    HostSystem, OpenPort, PodmanFact, PrivilegedAction,
};

const STATE_FILE: &str = "state.json";

#[derive(Clone)]
pub struct Setup {
    inner: Arc<Inner>,
}

struct Inner {
    state_path: PathBuf,
    state: Mutex<State>,
    library: Library,
    host: Arc<dyn HostSystem>,
    device_probe: Arc<dyn DeviceProbe>,
    /// The port and the Network Access switch, for the `firewall` check.
    access: Access,
    /// The packaged privileged helper `pkexec` runs (ADR-0009).
    helper: PathBuf,
    /// A fix run is in progress (its prompt may be open on the screen).
    fixing: AtomicBool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct State {
    /// When the wizard was finished (Unix seconds); `None` until then.
    completed_at: Option<u64>,
    /// Ports the helper opened in a firewall whose config this service
    /// can't read (firewalld): what the `firewall` check trusts for it (39).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    firewall_rules: Vec<FirewallRule>,
}

/// What a fix run did.
#[derive(Debug, Clone, Serialize)]
pub struct FixReply {
    /// The fixes applied, in the order they ran.
    pub applied: Vec<FixId>,
    /// The Host Checks again, after the fixes.
    pub checks: ChecksView,
    /// A fix only takes effect after the computer restarts (a new group).
    pub restart_needed: bool,
}

#[derive(Debug)]
pub enum FixRunError {
    UnknownFix(String),
    /// Asked for a fix no check offers right now.
    NotNeeded(FixId),
    NothingToFix,
    /// Another fix run (and maybe its prompt) is still going.
    AlreadyRunning,
    Fix(FixError),
}

#[derive(Debug)]
pub enum SetupError {
    /// The Model Library folder hasn't been chosen yet.
    LibraryNotChosen,
    Io(String),
}

impl Setup {
    pub fn new(
        config: &ServiceConfig,
        adapters: &Adapters,
        library: &Library,
        access: &Access,
    ) -> Self {
        let state_path = config.data_dir.join("setup").join(STATE_FILE);
        let state = std::fs::read(&state_path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        Self {
            inner: Arc::new(Inner {
                state_path,
                state: Mutex::new(state),
                library: library.clone(),
                host: adapters.host_system.clone(),
                device_probe: adapters.device_probe.clone(),
                access: access.clone(),
                helper: config.setup_helper.clone(),
                fixing: AtomicBool::new(false),
            }),
        }
    }

    pub fn completed(&self) -> bool {
        self.inner.state.lock().unwrap().completed_at.is_some()
    }

    pub fn library_root(&self) -> PathBuf {
        self.inner.library.root()
    }

    pub fn library_chosen(&self) -> bool {
        self.inner.library.root_chosen()
    }

    /// Run every Host Check now. Read-only.
    pub async fn checks(&self) -> ChecksView {
        let mut facts = self.inner.host.facts().await;
        let recorded = self.inner.state.lock().unwrap().firewall_rules.clone();
        for r in recorded {
            if !facts.firewall.readable.contains(&r.firewall) {
                facts
                    .firewall
                    .open_ports
                    .push(OpenPort::single(r.firewall, r.port, true));
            }
        }
        let view = self.inner.access.view();
        let network = NetworkAccess {
            port: view.port,
            on: view.network_access,
        };
        let probe = self.inner.device_probe.clone();
        let devices = tokio::task::spawn_blocking(move || probe.snapshot())
            .await
            .unwrap_or_else(|e| Err(crate::devices::ProbeError(e.to_string())));
        checks::evaluate(&facts, devices, network)
    }

    /// Apply the chosen fixes (`None`: every fix on offer). All privileged
    /// ones go to **one** helper run, so the user sees one system
    /// authentication prompt; the unprivileged ones run after it. The first
    /// failure stops the run.
    pub async fn apply_fixes(&self, chosen: Option<Vec<String>>) -> Result<FixReply, FixRunError> {
        let chosen = chosen
            .map(|ids| {
                ids.iter()
                    .map(|id| FixId::parse(id).ok_or_else(|| FixRunError::UnknownFix(id.clone())))
                    .collect::<Result<Vec<_>, _>>()
            })
            .transpose()?;
        if self.inner.fixing.swap(true, Ordering::SeqCst) {
            return Err(FixRunError::AlreadyRunning);
        }
        // The run owns the flag until its last child exits. A client that
        // hangs up mid-prompt drops this future, but the privileged run
        // carries on in its own systemd unit (ADR-0010) — and `pkexec` is
        // setuid, so this process could not stop it anyway. Clearing the
        // flag on drop would let the next request open a second prompt
        // while the first is still unanswered, so the run is detached
        // (`tokio::spawn`) and the flag clears when the run itself ends.
        struct Running<'a>(&'a AtomicBool);
        impl Drop for Running<'_> {
            fn drop(&mut self) {
                self.0.store(false, Ordering::SeqCst);
            }
        }
        let me = self.clone();
        let run = tokio::spawn(async move {
            let _running = Running(&me.inner.fixing);
            me.run_fixes(chosen).await
        });
        // Dropping this await leaves the task running; its guard clears the
        // flag when the fix run finishes. A task that stopped early (runtime
        // shutdown) reports a failed fix rather than a lost reply.
        match run.await {
            Ok(reply) => reply,
            Err(e) => Err(FixRunError::Fix(FixError::new(
                FixErrorKind::Failed,
                format!("the fix run stopped early: {e}"),
            ))),
        }
    }

    async fn run_fixes(&self, chosen: Option<Vec<FixId>>) -> Result<FixReply, FixRunError> {
        let before = self.checks().await;
        if let Some(missing) = chosen
            .iter()
            .flatten()
            .find(|id| before.fix(**id).is_none())
        {
            return Err(FixRunError::NotNeeded(*missing));
        }
        let selected: Vec<&checks::Fix> = before
            .fixes
            .iter()
            .filter(|f| chosen.as_ref().is_none_or(|c| c.contains(&f.id)))
            .collect();
        if selected.is_empty() {
            return Err(FixRunError::NothingToFix);
        }
        let (privileged, plain): (Vec<&checks::Fix>, Vec<&checks::Fix>) =
            selected.into_iter().partition(|f| f.privileged);
        let actions: Vec<PrivilegedAction> = privileged
            .iter()
            .flat_map(|f| checks::privileged_actions(f))
            .collect();
        let mut applied = vec![];
        if !actions.is_empty() {
            self.inner
                .host
                .run_privileged(&self.inner.helper, &actions)
                .await
                .map_err(FixRunError::Fix)?;
            applied.extend(privileged.iter().map(|f| f.id));
            self.record_firewall_rules(&actions);
        }
        for fix in plain {
            match fix.id {
                FixId::EnableBootService => self
                    .inner
                    .host
                    .enable_boot_service()
                    .await
                    .map_err(FixRunError::Fix)?,
                other => unreachable!("{other:?} is privileged"),
            }
            applied.push(fix.id);
        }
        tracing::info!("first-run wizard applied {applied:?}");
        let checks = self.checks().await;
        let restart_needed = checks
            .checks
            .iter()
            .any(|c| c.code == Some("restart_needed"));
        Ok(FixReply {
            applied,
            checks,
            restart_needed,
        })
    }

    /// Remember the ports the helper just opened or closed (39).
    fn record_firewall_rules(&self, actions: &[PrivilegedAction]) {
        let mut state = self.inner.state.lock().unwrap();
        let mut next = state.clone();
        for a in actions {
            match a {
                PrivilegedAction::OpenPort(r) => {
                    if !next.firewall_rules.contains(r) {
                        next.firewall_rules.push(*r);
                    }
                }
                PrivilegedAction::ClosePort(r) => next.firewall_rules.retain(|x| x != r),
                _ => {}
            }
        }
        if next.firewall_rules != state.firewall_rules {
            // Kept in memory even if saving fails: the run did happen.
            if let Err(SetupError::Io(m)) = save(&self.inner.state_path, &next) {
                tracing::warn!("{m}");
            }
            *state = next;
        }
    }

    /// Finish the wizard. Only the Library folder is required; failing
    /// Host Checks and skipped optional steps never block it.
    pub fn complete(&self) -> Result<(), SetupError> {
        if !self.library_chosen() {
            return Err(SetupError::LibraryNotChosen);
        }
        let mut state = self.inner.state.lock().unwrap();
        if state.completed_at.is_none() {
            let next = State {
                completed_at: Some(unix_now()),
                ..state.clone()
            };
            save(&self.inner.state_path, &next)?;
            *state = next;
        }
        Ok(())
    }
}

fn save(path: &Path, state: &State) -> Result<(), SetupError> {
    let data = serde_json::to_vec_pretty(state).expect("setup state serializes");
    write_atomic(path, &data).map_err(|e| SetupError::Io(format!("cannot save setup state: {e}")))
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
