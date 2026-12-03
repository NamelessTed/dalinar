//! One desktop shell per user session (SPEC-C-19). A second shell would put
//! a second window and tray icon up; instead, a second launch (the app menu
//! entry while the autostarted shell sits in the tray) asks the running
//! shell to show its window, then exits.
//!
//! The claim is an advisory lock (`flock`) on `dalinar-shell.lock` in the
//! session's runtime dir. The kernel drops it when the shell exits, crashed
//! or not, so there is no stale-pid guessing. The running shell also listens
//! on `dalinar-shell.sock` there; a later launch connects and writes `show`.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

const LOCK: &str = "dalinar-shell.lock";
const SOCKET: &str = "dalinar-shell.sock";

/// The outcome of a launch's claim.
pub enum Claim {
    /// This is the only shell: keep the guard for as long as it runs.
    First(Guard),
    /// Another shell holds the claim: call [`show_running`] and exit.
    Running,
}

/// Held by the running shell. Dropping it releases the claim.
pub struct Guard {
    _lock: File,
    listener: UnixListener,
    socket: PathBuf,
}

impl Guard {
    /// Call `show` (on a background thread) each time a later launch asks
    /// this shell to show its window.
    pub fn on_show(&self, show: impl Fn() + Send + 'static) {
        let Ok(listener) = self.listener.try_clone() else {
            return;
        };
        std::thread::spawn(move || {
            for conn in listener.incoming() {
                let Ok(mut conn) = conn else { continue };
                conn.set_read_timeout(Some(Duration::from_secs(1))).ok();
                let mut word = [0u8; 4];
                if conn.read_exact(&mut word).is_ok() && &word == b"show" {
                    show();
                }
            }
        });
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        fs::remove_file(&self.socket).ok();
    }
}

/// Take the session's shell claim in `dir` (created if missing).
pub fn claim(dir: &Path) -> io::Result<Claim> {
    fs::create_dir_all(dir)?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(LOCK))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(fs::TryLockError::WouldBlock) => return Ok(Claim::Running),
        Err(fs::TryLockError::Error(e)) => return Err(e),
    }
    // Holding the lock, any socket file left here is a dead shell's.
    let socket = dir.join(SOCKET);
    fs::remove_file(&socket).ok();
    let listener = UnixListener::bind(&socket)?;
    Ok(Claim::First(Guard {
        _lock: lock,
        listener,
        socket,
    }))
}

/// Ask the running shell to show its window. It may still be starting
/// (it holds the lock before its socket exists), so connecting is retried
/// for a moment.
pub fn show_running(dir: &Path) -> io::Result<()> {
    let socket = dir.join(SOCKET);
    let mut last = None;
    for _ in 0..20 {
        match UnixStream::connect(&socket) {
            Ok(mut conn) => return conn.write_all(b"show"),
            Err(e) => last = Some(e),
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(last.unwrap_or_else(|| io::Error::other("no running shell")))
}

/// Where the claim lives: the session's `XDG_RUNTIME_DIR`, else
/// `~/.cache/dalinar`.
pub fn runtime_dir() -> PathBuf {
    runtime_dir_from(&|name| std::env::var(name).ok())
}

/// The same, reading the environment through `get` (testable).
pub fn runtime_dir_from(get: &dyn Fn(&str) -> Option<String>) -> PathBuf {
    let set = |name| get(name).filter(|v| !v.is_empty());
    match set("XDG_RUNTIME_DIR") {
        Some(dir) => PathBuf::from(dir),
        None => PathBuf::from(set("HOME").unwrap_or_else(|| ".".to_owned())).join(".cache/dalinar"),
    }
}
