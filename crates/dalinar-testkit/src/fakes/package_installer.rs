//! Fake Package Installer (23): records what it was asked to install
//! (and the bytes of that file at the time), and plays pacman's output.
//! Nothing is installed.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use dalinar::self_update::install::{InstallFailure, PackageInstaller};
use dalinar_release::PackageFile;
use futures_util::future::BoxFuture;
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::watch;

/// One install the service asked for.
#[derive(Debug, Clone)]
pub struct InstallCall {
    pub package: PathBuf,
    /// The package file's bytes when the install started.
    pub bytes: Vec<u8>,
    /// The `.minisig` beside it, if any.
    pub signature: Option<String>,
}

#[derive(Clone)]
pub struct FakePackageInstaller {
    state: Arc<Mutex<State>>,
    hold: Arc<watch::Sender<bool>>,
}

#[derive(Default)]
struct State {
    calls: Vec<InstallCall>,
    fail: Option<InstallFailure>,
    /// The dir this fake would accept a package from, if it confined the
    /// path like the real helper does (`None`: any path).
    accepts: Option<PathBuf>,
    /// The number of rollback actions the service asked for.
    rollback_calls: usize,
}

impl Default for FakePackageInstaller {
    fn default() -> Self {
        Self::new()
    }
}

impl FakePackageInstaller {
    pub fn new() -> Self {
        Self {
            state: Arc::default(),
            hold: Arc::new(watch::channel(false).0),
        }
    }

    pub fn calls(&self) -> Vec<InstallCall> {
        self.state.lock().unwrap().calls.clone()
    }

    /// Every later install fails like this (e.g. `authorization_dismissed`).
    pub fn fail(&self, code: &str, message: &str) {
        self.state.lock().unwrap().fail = Some(InstallFailure::new(code, message));
    }

    /// Confine this fake to one download dir, like the real helper: the
    /// service compares it with its own and reports
    /// `self_update_unavailable` up front when they differ (SPEC-C-14).
    pub fn accepts_only(&self, dir: PathBuf) {
        self.state.lock().unwrap().accepts = Some(dir);
    }

    /// How many times the service asked for a rollback.
    pub fn rollback_calls(&self) -> usize {
        self.state.lock().unwrap().rollback_calls
    }

    /// Installs print their first lines, then wait for [`Self::release`].
    pub fn hold(&self) {
        self.hold.send_replace(true);
    }

    pub fn release(&self) {
        self.hold.send_replace(false);
    }
}

impl PackageInstaller for FakePackageInstaller {
    fn expected_downloads_dir(&self) -> Option<PathBuf> {
        self.state.lock().unwrap().accepts.clone()
    }

    fn rollback<'a>(
        &'a self,
        _log: &'a Path,
        output: UnboundedSender<String>,
    ) -> BoxFuture<'a, Result<String, InstallFailure>> {
        Box::pin(async move {
            let fail = {
                let mut s = self.state.lock().unwrap();
                s.rollback_calls += 1;
                s.fail.clone()
            };
            let _ = output.send("dalinar-update: installing cached-version".to_owned());
            let mut hold = self.hold.subscribe();
            let _ = hold.wait_for(|held| !held).await;
            if let Some(f) = fail {
                let _ = output.send(format!("dalinar-update: refused {}: {}", f.code, f.message));
                return Err(f);
            }
            let _ = output.send("(1/1) downgrading dalinar".to_owned());
            let _ = output.send("dalinar-update: installed cached-version".to_owned());
            Ok(String::new())
        })
    }

    fn install<'a>(
        &'a self,
        package: &'a Path,
        _log: &'a Path,
        output: UnboundedSender<String>,
    ) -> BoxFuture<'a, Result<String, InstallFailure>> {
        Box::pin(async move {
            let name = package.file_name().unwrap().to_string_lossy().into_owned();
            let sig = package.with_file_name(format!("{name}.minisig"));
            let fail = {
                let mut s = self.state.lock().unwrap();
                s.calls.push(InstallCall {
                    package: package.to_owned(),
                    bytes: std::fs::read(package).unwrap_or_default(),
                    signature: std::fs::read_to_string(sig).ok(),
                });
                s.fail.clone()
            };
            let version = PackageFile::parse(&name)
                .map(|p| p.version().to_owned())
                .unwrap_or_default();
            let _ = output.send(format!("dalinar-update: verifying {name}"));
            let _ = output.send(format!("dalinar-update: installing {version}"));
            let mut hold = self.hold.subscribe();
            let _ = hold.wait_for(|held| !held).await;
            if let Some(f) = fail {
                let _ = output.send(format!("dalinar-update: refused {}: {}", f.code, f.message));
                return Err(f);
            }
            let _ = output.send("(1/1) upgrading dalinar".to_owned());
            let _ = output.send(format!("dalinar-update: installed {version}"));
            Ok(version)
        })
    }
}
