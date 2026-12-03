//! The Package Installer adapter: hands a verified package to the system
//! package manager (23).
//!
//! Real: [`SystemdPkexec`] runs `pkexec dalinar-update-helper <package>` in
//! its own transient systemd user unit, never as a child process in this
//! service's cgroup: the upgrade restarts `dalinar.service`
//! (`try-restart`), and `KillMode=mixed` would otherwise kill pacman
//! mid-transaction (ADR-0008, ADR-0010). The helper's output goes to a log
//! file that systemd opens, never to a pipe back to this process, so a
//! restarting service can't `SIGPIPE` pacman either. Tests use the
//! testkit's `FakePackageInstaller`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use dalinar_release::helper::{HELPER_PATH, HelperLine};
use futures_util::future::BoxFuture;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::sync::mpsc::UnboundedSender;

/// Why an install didn't happen or didn't finish.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallFailure {
    pub code: String,
    pub message: String,
}

impl InstallFailure {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
}

/// Outside-world seam: install a package with the system package manager.
pub trait PackageInstaller: Send + Sync + 'static {
    /// Install the verified `package` (a file in Self-Update's download
    /// dir), writing the install's output to `log` and sending each line
    /// to `output`. Returns the installed version.
    ///
    /// When the install upgrades the running service, this process may be
    /// stopped before it returns; the install must carry on regardless.
    fn install<'a>(
        &'a self,
        package: &'a Path,
        log: &'a Path,
        output: UnboundedSender<String>,
    ) -> BoxFuture<'a, Result<String, InstallFailure>>;

    /// The directory this installer's helper accepts a package from, or
    /// `None` when it accepts any path. Self-Update compares it with its
    /// own download dir and reports `self_update_unavailable` up front
    /// when they differ (SPEC-C-14).
    fn expected_downloads_dir(&self) -> Option<PathBuf>;

    /// The rollback action: reinstall the one package the service cached
    /// at update-start (ticket self-update-rollback/02), with the same
    /// one admin-password prompt. Returns the rolled-back version.
    fn rollback<'a>(
        &'a self,
        log: &'a Path,
        output: UnboundedSender<String>,
    ) -> BoxFuture<'a, Result<String, InstallFailure>>;
}

/// `systemd-run --user --wait … -- pkexec <helper> <package>`.
#[derive(Debug, Clone)]
pub struct SystemdPkexec {
    pub systemd_run: PathBuf,
    pub pkexec: PathBuf,
    pub helper: PathBuf,
}

impl Default for SystemdPkexec {
    fn default() -> Self {
        Self {
            systemd_run: "/usr/bin/systemd-run".into(),
            pkexec: "/usr/bin/pkexec".into(),
            helper: HELPER_PATH.into(),
        }
    }
}

/// The transient unit's name for this install.
fn unit_name() -> String {
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    format!("dalinar-self-update-{millis}")
}

impl SystemdPkexec {
    /// The exact argv (after the program) for one install. No shell: the
    /// package path is one argument of its own.
    pub fn args(&self, unit: &str, package: &Path, log: &Path) -> Vec<std::ffi::OsString> {
        let log = log.display();
        let mut args: Vec<std::ffi::OsString> = [
            "--user".to_owned(),
            "--wait".to_owned(),
            "--collect".to_owned(),
            "--quiet".to_owned(),
            "--service-type=exec".to_owned(),
            format!("--unit={unit}"),
            "--description=Dalinar self-update".to_owned(),
            format!("--property=StandardOutput=append:{log}"),
            format!("--property=StandardError=append:{log}"),
            "--".to_owned(),
        ]
        .into_iter()
        .map(Into::into)
        .collect();
        args.push(self.pkexec.clone().into());
        args.push(self.helper.clone().into());
        args.push(package.into());
        args
    }
}

impl SystemdPkexec {
    /// The exact argv for the rollback action. No path, no version: the
    /// helper only ever operates on its fixed rollback-cache location.
    pub fn rollback_args(&self, unit: &str, log: &Path) -> Vec<std::ffi::OsString> {
        let log = log.display();
        let mut args: Vec<std::ffi::OsString> = [
            "--user".to_owned(),
            "--wait".to_owned(),
            "--collect".to_owned(),
            "--quiet".to_owned(),
            "--service-type=exec".to_owned(),
            format!("--unit={unit}"),
            "--description=Dalinar self-update rollback".to_owned(),
            format!("--property=StandardOutput=append:{log}"),
            format!("--property=StandardError=append:{log}"),
            "--".to_owned(),
        ]
        .into_iter()
        .map(Into::into)
        .collect();
        args.push(self.pkexec.clone().into());
        args.push(self.helper.clone().into());
        args.push("--rollback".to_owned().into());
        args
    }
}

impl PackageInstaller for SystemdPkexec {
    /// The helper's own confinement: the invoking user's
    /// `~/.local/share/dalinar/self-update/downloads`, whatever data dir
    /// this service was pointed at (SPEC-C-14).
    fn expected_downloads_dir(&self) -> Option<PathBuf> {
        dalinar_release::helper::expected_download_dir()
    }

    fn rollback<'a>(
        &'a self,
        log: &'a Path,
        output: UnboundedSender<String>,
    ) -> BoxFuture<'a, Result<String, InstallFailure>> {
        Box::pin(async move {
            let fail = |e: std::io::Error| InstallFailure::new("install_failed", e.to_string());
            let log_file = std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(log)
                .map_err(fail)?;
            let unit = unit_name();
            let mut child = tokio::process::Command::new(&self.systemd_run)
                .args(self.rollback_args(&unit, log))
                .stdin(std::process::Stdio::null())
                .stdout(log_file.try_clone().map_err(fail)?)
                .stderr(log_file)
                .kill_on_drop(false)
                .spawn()
                .map_err(|e| {
                    InstallFailure::new(
                        "installer_unavailable",
                        format!("{}: {e}", self.systemd_run.display()),
                    )
                })?;
            let mut tail = LogTail::new(log);
            let status = loop {
                tokio::select! {
                    status = child.wait() => break status.map_err(fail)?,
                    _ = tokio::time::sleep(Duration::from_millis(100)) => {
                        tail.forward(&output).await;
                    }
                }
            };
            tail.forward(&output).await;
            tail.finish(&output);
            outcome(status.code(), &tail.lines)
        })
    }

    fn install<'a>(
        &'a self,
        package: &'a Path,
        log: &'a Path,
        output: UnboundedSender<String>,
    ) -> BoxFuture<'a, Result<String, InstallFailure>> {
        Box::pin(async move {
            let fail = |e: std::io::Error| InstallFailure::new("install_failed", e.to_string());
            // A fresh log: everything in it is this install's.
            let log_file = std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(log)
                .map_err(fail)?;
            let unit = unit_name();
            // systemd-run's own messages go to the log too: no pipe to us.
            let mut child = tokio::process::Command::new(&self.systemd_run)
                .args(self.args(&unit, package, log))
                .stdin(std::process::Stdio::null())
                .stdout(log_file.try_clone().map_err(fail)?)
                .stderr(log_file)
                .kill_on_drop(false)
                .spawn()
                .map_err(|e| {
                    InstallFailure::new(
                        "installer_unavailable",
                        format!("{}: {e}", self.systemd_run.display()),
                    )
                })?;

            let mut tail = LogTail::new(log);
            let status = loop {
                tokio::select! {
                    status = child.wait() => break status.map_err(fail)?,
                    _ = tokio::time::sleep(Duration::from_millis(100)) => {
                        tail.forward(&output).await;
                    }
                }
            };
            tail.forward(&output).await;
            tail.finish(&output);
            outcome(status.code(), &tail.lines)
        })
    }
}

/// What the exit code and the helper's lines mean. The helper may emit a
/// `restarted` / `restart_failed` line after `installed` (ticket
/// self-update-auto-restart/01): those are purely informational (already
/// forwarded to `output` line by line by [`LogTail`], so they reach the
/// Self-Update view regardless) and must not shadow the `installed` line
/// when deciding the outcome here.
fn outcome(code: Option<i32>, lines: &[String]) -> Result<String, InstallFailure> {
    let last = lines
        .iter()
        .rev()
        .find_map(|l| match HelperLine::parse(l)? {
            v @ (HelperLine::Installed(_)
            | HelperLine::Refused { .. }
            | HelperLine::Failed { .. }) => Some(v),
            HelperLine::Restarted
            | HelperLine::RestartFailed { .. }
            | HelperLine::Verifying(_)
            | HelperLine::Installing(_) => None,
        });
    match (code, last) {
        (Some(0), Some(HelperLine::Installed(v))) => Ok(v),
        (Some(0), _) => Ok(String::new()),
        (_, Some(HelperLine::Refused { code, message } | HelperLine::Failed { code, message })) => {
            Err(InstallFailure::new(code, message))
        }
        // pkexec: 126 = the authentication dialog was dismissed, 127 = not
        // authorized or no authorization possible (e.g. no polkit agent).
        (Some(126), _) => Err(InstallFailure::new(
            "authorization_dismissed",
            "The administrator authentication was cancelled. Nothing was installed.",
        )),
        (Some(127), _) => Err(InstallFailure::new(
            "authorization_failed",
            "Not authorized to install the update (wrong password, or no polkit \
             authentication agent is running, e.g. no one is logged in at the Host). \
             Nothing was installed.",
        )),
        (code, _) => Err(InstallFailure::new(
            "install_failed",
            format!(
                "The installer exited with {}: {}",
                code.map_or_else(|| "a signal".to_owned(), |c| c.to_string()),
                lines.last().map(String::as_str).unwrap_or("no output")
            ),
        )),
    }
}

/// Follows the log file and forwards complete lines.
struct LogTail<'a> {
    path: &'a Path,
    offset: u64,
    partial: String,
    lines: Vec<String>,
}

impl<'a> LogTail<'a> {
    fn new(path: &'a Path) -> Self {
        Self {
            path,
            offset: 0,
            partial: String::new(),
            lines: Vec::new(),
        }
    }

    async fn forward(&mut self, output: &UnboundedSender<String>) {
        let Ok(mut f) = tokio::fs::File::open(self.path).await else {
            return;
        };
        if f.seek(std::io::SeekFrom::Start(self.offset)).await.is_err() {
            return;
        }
        let mut buf = Vec::new();
        if let Ok(n) = f.read_to_end(&mut buf).await {
            self.offset += n as u64;
            self.partial.push_str(&String::from_utf8_lossy(&buf));
            while let Some(i) = self.partial.find('\n') {
                let line: String = self.partial.drain(..=i).collect();
                self.push(line.trim_end().to_owned(), output);
            }
        }
    }

    fn finish(&mut self, output: &UnboundedSender<String>) {
        let rest = std::mem::take(&mut self.partial);
        if !rest.trim().is_empty() {
            self.push(rest.trim_end().to_owned(), output);
        }
    }

    fn push(&mut self, line: String, output: &UnboundedSender<String>) {
        let _ = output.send(line.clone());
        self.lines.push(line);
    }
}
