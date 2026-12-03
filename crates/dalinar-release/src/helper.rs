//! The privileged install helper's logic (`dalinar-update-helper`, run as
//! root through `pkexec`). See `docs/adr/0010-self-update-signed-packages-root-helper.md`.
//!
//! It takes exactly one argument, the path of a downloaded package, and
//! installs it only if all of these hold, in this order:
//!
//! 1. The path is a release package name (`dalinar-<ver>-<rel>-<arch>.pkg.tar.zst`)
//!    directly inside the invoking user's Dalinar download dir
//!    (`~/.local/share/dalinar/self-update/downloads`), not a symlink.
//! 2. `/etc/dalinar/self-update.toml` is a regular file owned by root and
//!    writable only by root; its `public_key` is the only trusted key.
//! 3. The `<package>.minisig` next to it is signed by that key, for exactly
//!    this file name.
//! 4. A copy into a root-only staging dir verifies against that signature
//!    (the copy is what gets installed, so swapping the user's file after
//!    the check changes nothing).
//! 5. The version is newer than the installed `dalinar` (`pacman -Q`).
//!
//! Then it runs `pacman -U --noconfirm -- <staged copy>`: an argv, never a
//! shell, with a cleared environment. Its output protocol is one line per
//! step, prefixed [`LINE_PREFIX`]; the service reads them from the install
//! log.
//!
//! There is also a second, narrow action: `--rollback`, which reinstalls
//! only the one file the service cached at update-start in the fixed
//! rollback-cache location. No path or version comes from a caller, no
//! fresh download is trusted, and the signature is not re-checked (the file
//! was verified once, by pacman itself, during the original forward
//! install). It refuses a cached generation whose recorded version is not
//! exactly the one immediately before the currently running one.

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

use crate::config::{SYSTEM_CONFIG_PATH, UpdateConfig};
use crate::package::{PACKAGE_NAME, PackageFile};
use crate::signature::{MAX_SIGNATURE_BYTES, ReleaseSignature};
use crate::version::vercmp;

/// Every protocol line starts with this.
pub const LINE_PREFIX: &str = "dalinar-update: ";

/// Where the helper is installed (the polkit action names this path).
pub const HELPER_PATH: &str = "/usr/lib/dalinar/dalinar-update-helper";

/// Dalinar's data dir below the user's home (the service's default).
pub const DATA_DIR_IN_HOME: &str = ".local/share/dalinar";

/// The download dir below Dalinar's data dir. The service downloads here;
/// the helper accepts packages only from here.
pub const DOWNLOADS_IN_DATA_DIR: &str = "self-update/downloads";

/// The one-slot rollback cache below Dalinar's data dir. The service caches
/// the superseded package here at update-start (ticket self-update-rollback/01);
/// the rollback action installs only what lives here.
pub const ROLLBACK_IN_DATA_DIR: &str = "self-update/rollback";

/// The marker file inside the rollback cache recording the cached version.
pub const ROLLBACK_VERSION_MARKER: &str = "version";

/// A package larger than this is refused (and never downloaded).
pub const MAX_PACKAGE_BYTES: u64 = 1 << 30;

const SAFE_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/bin";

/// Exit codes.
pub const EXIT_INSTALLED: i32 = 0;
pub const EXIT_PACMAN_FAILED: i32 = 1;
pub const EXIT_REFUSED: i32 = 2;

/// One protocol line of the helper's output, as the service reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HelperLine {
    Verifying(String),
    Installing(String),
    Installed(String),
    /// Refused (nothing installed) or failed (pacman ran and failed).
    Refused {
        code: String,
        message: String,
    },
    Failed {
        code: String,
        message: String,
    },
    /// The post-install `systemctl --user try-restart` succeeded. Purely
    /// informational: the install already succeeded (see the module doc
    /// and [`restart_user_service`]'s doc comment for why this is the
    /// helper's job now, not a pacman hook's).
    Restarted,
    /// The restart attempt itself failed; the install is still done
    /// (`Installed` already happened). Never silently discarded: this
    /// line reaches the service's install log / Self-Update output
    /// exactly like every other line.
    RestartFailed {
        message: String,
    },
}

impl HelperLine {
    pub fn parse(line: &str) -> Option<Self> {
        let rest = line.strip_prefix(LINE_PREFIX)?;
        let (word, arg) = rest.split_once(' ').unwrap_or((rest, ""));
        let coded = || {
            let (code, message) = arg.split_once(": ").unwrap_or((arg, ""));
            (code.to_owned(), message.to_owned())
        };
        Some(match word {
            "verifying" => Self::Verifying(arg.to_owned()),
            "installing" => Self::Installing(arg.to_owned()),
            "installed" => Self::Installed(arg.to_owned()),
            "refused" => {
                let (code, message) = coded();
                Self::Refused { code, message }
            }
            "failed" => {
                let (code, message) = coded();
                Self::Failed { code, message }
            }
            "restarted" => Self::Restarted,
            "restart_failed" => Self::RestartFailed {
                message: arg.to_owned(),
            },
            _ => return None,
        })
    }
}

/// The fixed places the helper uses. [`HelperSetup::system`] in production;
/// tests point them into a temp dir.
#[derive(Debug, Clone)]
pub struct HelperSetup {
    pub config_path: PathBuf,
    /// Root-only dir the verified copy is made in.
    pub staging_dir: PathBuf,
    pub pacman: PathBuf,
    /// `systemctl`, for the post-install restart trigger (see
    /// [`restart_user_service`]). Not part of the security boundary: a
    /// wrong or missing binary here only means a failed restart, never a
    /// wrong install.
    pub systemctl: PathBuf,
    /// Who must own the config and the staging dir (root).
    pub trusted_uid: u32,
    pub max_package_bytes: u64,
}

impl HelperSetup {
    pub fn system() -> Self {
        Self {
            config_path: SYSTEM_CONFIG_PATH.into(),
            staging_dir: "/var/cache/dalinar-update".into(),
            pacman: "/usr/bin/pacman".into(),
            systemctl: "/usr/bin/systemctl".into(),
            trusted_uid: 0,
            max_package_bytes: MAX_PACKAGE_BYTES,
        }
    }
}

/// The user who ran `pkexec`.
#[derive(Debug, Clone)]
pub struct Invoker {
    pub uid: u32,
    pub home: PathBuf,
}

impl Invoker {
    /// `pkexec` sets `PKEXEC_UID`; the home dir comes from the user
    /// database, never from the environment.
    pub fn from_pkexec_env() -> Result<Self, Refusal> {
        let uid: u32 = std::env::var("PKEXEC_UID")
            .ok()
            .and_then(|v| v.parse().ok())
            .ok_or_else(|| Refusal::new("not_pkexec", "run this through pkexec"))?;
        let home = home_of(uid).ok_or_else(|| {
            Refusal::new("unknown_user", format!("no home directory for uid {uid}"))
        })?;
        Ok(Self { uid, home })
    }

    pub fn download_dir(&self) -> PathBuf {
        self.home.join(DATA_DIR_IN_HOME).join(DOWNLOADS_IN_DATA_DIR)
    }
}

/// The download dir the helper will accept a package from, for the user
/// running this process: their home from the user database (never `$HOME`,
/// `$XDG_DATA_HOME` or `$DALINAR_DATA_DIR`), plus the fixed path below it.
/// Self-Update compares this with its own download dir and reports
/// `self_update_unavailable` before asking the user to authenticate
/// (SPEC-C-14) — the confinement is the helper's, so a service pointed at
/// another data dir could only fail after the password was entered.
pub fn expected_download_dir() -> Option<PathBuf> {
    // SAFETY: `getuid` takes no arguments and cannot fail.
    let uid = unsafe { libc::getuid() };
    home_of(uid).map(|home| home.join(DATA_DIR_IN_HOME).join(DOWNLOADS_IN_DATA_DIR))
}

fn home_of(uid: u32) -> Option<PathBuf> {
    use std::ffi::CStr;
    use std::os::unix::ffi::OsStrExt;
    let mut buf = vec![0 as libc::c_char; 16 * 1024];
    let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
    let mut result: *mut libc::passwd = std::ptr::null_mut();
    // SAFETY: every pointer is valid for the call; `buf` outlives `pwd`.
    let rc = unsafe { libc::getpwuid_r(uid, &mut pwd, buf.as_mut_ptr(), buf.len(), &mut result) };
    if rc != 0 || result.is_null() || pwd.pw_dir.is_null() {
        return None;
    }
    // SAFETY: getpwuid_r succeeded, so pw_dir is a C string inside `buf`.
    let dir = unsafe { CStr::from_ptr(pwd.pw_dir) };
    let path = PathBuf::from(std::ffi::OsStr::from_bytes(dir.to_bytes()));
    path.is_absolute().then_some(path)
}

/// The invoking user's login name, for `systemctl --machine=<name>@.host`
/// (which names a user, not a uid).
fn username_of(uid: u32) -> Option<String> {
    let mut buf = vec![0 as libc::c_char; 16 * 1024];
    let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
    let mut result: *mut libc::passwd = std::ptr::null_mut();
    // SAFETY: every pointer is valid for the call; `buf` outlives `pwd`.
    let rc = unsafe { libc::getpwuid_r(uid, &mut pwd, buf.as_mut_ptr(), buf.len(), &mut result) };
    if rc != 0 || result.is_null() || pwd.pw_name.is_null() {
        return None;
    }
    // SAFETY: getpwuid_r succeeded, so pw_name is a C string inside `buf`.
    let name = unsafe { std::ffi::CStr::from_ptr(pwd.pw_name) };
    Some(name.to_string_lossy().into_owned())
}

/// Why the helper refused (exit [`EXIT_REFUSED`], nothing installed).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub code: &'static str,
    pub message: String,
}

impl Refusal {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

/// Run the helper; writes the protocol lines to `out`, returns the exit code.
pub fn run(setup: &HelperSetup, invoker: &Invoker, args: &[OsString], out: &mut dyn Write) -> i32 {
    let result = if args == [OsString::from("--rollback")] {
        rollback(setup, invoker, out)
    } else {
        install(setup, invoker, args, out)
    };
    match result {
        Ok(Installed::Done(version)) => {
            line(out, &format!("installed {version}"));
            // self-update-auto-restart ticket 01: after the "installed"
            // line, not before — see `restart_user_service`'s doc
            // comment for why this runs at all.
            restart_user_service(setup, invoker, out);
            EXIT_INSTALLED
        }
        Ok(Installed::PacmanFailed(status)) => {
            line(
                out,
                &format!("failed pacman_failed: pacman exited with {status}"),
            );
            EXIT_PACMAN_FAILED
        }
        Err(r) => {
            refuse(out, &r);
            EXIT_REFUSED
        }
    }
}

/// The rollback action (ticket self-update-rollback/02): reinstall the one
/// file the service cached at update-start, in the fixed rollback-cache
/// location. No path or version comes from a caller, nothing is fetched, and
/// the signature is not re-checked — the file is byte-identical to a package
/// pacman itself verified and installed once. It refuses a cached generation
/// whose recorded version is not exactly the one immediately before the
/// currently running one.
fn rollback(
    setup: &HelperSetup,
    invoker: &Invoker,
    out: &mut dyn Write,
) -> Result<Installed, Refusal> {
    let dir = invoker
        .home
        .join(DATA_DIR_IN_HOME)
        .join(ROLLBACK_IN_DATA_DIR);
    let bad = |why: &str| Refusal::new("path_not_allowed", format!("{}: {why}", dir.display()));
    let meta = fs::symlink_metadata(&dir)
        .map_err(|_| Refusal::new("no_rollback_available", "no rollback cache"))?;
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        return Err(bad("is not a directory"));
    }
    if meta.uid() != invoker.uid {
        return Err(bad("is not the invoking user's"));
    }
    let home_canon = fs::canonicalize(&invoker.home).map_err(|_| bad("home is unreadable"))?;
    let canon = fs::canonicalize(&dir).map_err(|_| bad("is unreadable"))?;
    let expected = home_canon.join(DATA_DIR_IN_HOME).join(ROLLBACK_IN_DATA_DIR);
    if canon != expected {
        return Err(bad("is not the fixed rollback-cache directory"));
    }

    // Exactly one package file in the dir, directly inside it. The marker
    // is not a package; anything else alongside the package is refused.
    let mut packages: Vec<(String, PathBuf)> = Vec::new();
    for entry in fs::read_dir(&dir)
        .map_err(|e| bad(&e.to_string()))?
        .flatten()
    {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == ROLLBACK_VERSION_MARKER {
            continue;
        }
        if name.ends_with(".pkg.tar.zst") {
            packages.push((name, entry.path()));
        } else {
            return Err(bad(&format!("unexpected file {name}")));
        }
    }
    if packages.len() != 1 {
        return Err(Refusal::new(
            "no_rollback_available",
            "the rollback cache does not hold exactly one package",
        ));
    }
    let (package_name, package_path) = packages.pop().unwrap();
    let package = PackageFile::parse(&package_name)
        .map_err(|e| Refusal::new("not_a_package", e.to_string()))?;

    // The marker records the cached version; it must match the file name
    // and must be older than the running one.
    let marker_path = dir.join(ROLLBACK_VERSION_MARKER);
    if !marker_path.exists() {
        return Err(Refusal::new(
            "no_rollback_available",
            "the rollback cache has no version marker",
        ));
    }
    let mut marker = String::new();
    open_user_file(&marker_path, invoker.uid, 256)?
        .take(256)
        .read_to_string(&mut marker)
        .map_err(|e| Refusal::new("file_unreadable", format!("{ROLLBACK_VERSION_MARKER}: {e}")))?;
    let recorded = marker.trim().to_owned();
    if recorded.is_empty() {
        return Err(Refusal::new(
            "no_rollback_available",
            "the rollback cache has no version marker",
        ));
    }
    if package.version() != recorded {
        return Err(Refusal::new(
            "rollback_version_mismatch",
            format!(
                "the cached package is {version} but the marker says {recorded}",
                version = package.version()
            ),
        ));
    }
    let installed = installed_version(setup)?;
    if vercmp(&recorded, &installed) != std::cmp::Ordering::Less {
        return Err(Refusal::new(
            "stale_rollback",
            format!("the cached {recorded} is not the version immediately before {installed}"),
        ));
    }

    // No signature check: the file is byte-identical to a package pacman
    // already verified and installed once. Trust basis is the cache itself.
    open_user_file(&package_path, invoker.uid, setup.max_package_bytes)?;
    line(out, &format!("installing {}", recorded));
    let status = Command::new(&setup.pacman)
        .args(["-U", "--noconfirm", "--"])
        .arg(&package_path)
        .env_clear()
        .env("PATH", SAFE_PATH)
        .stdin(Stdio::null())
        .status()
        .map_err(|e| Refusal::new("pacman_unavailable", e.to_string()))?;
    if status.success() {
        Ok(Installed::Done(recorded))
    } else {
        Ok(Installed::PacmanFailed(
            status
                .code()
                .map_or_else(|| "a signal".to_owned(), |c| c.to_string()),
        ))
    }
}

/// Print a refusal in the protocol (also used by `main` before [`run`]).
pub fn refuse(out: &mut dyn Write, r: &Refusal) {
    let message = r.message.replace(['\n', '\r'], " ");
    line(out, &format!("refused {}: {message}", r.code));
}

fn line(out: &mut dyn Write, text: &str) {
    let _ = writeln!(out, "{LINE_PREFIX}{text}");
    let _ = out.flush();
}

enum Installed {
    Done(String),
    PacmanFailed(String),
}

fn install(
    setup: &HelperSetup,
    invoker: &Invoker,
    args: &[OsString],
    out: &mut dyn Write,
) -> Result<Installed, Refusal> {
    let [arg] = args else {
        return Err(Refusal::new(
            "usage",
            "expected exactly one argument: the downloaded package's path",
        ));
    };
    let (path, package) = check_path(arg, invoker)?;
    let key = read_trusted_config(setup)?.public_key;

    line(out, &format!("verifying {}", package.file_name()));
    let mut source = open_user_file(&path, invoker.uid, setup.max_package_bytes)?;
    let sig_path = path.with_file_name(package.signature_name());
    let mut sig_text = String::new();
    open_user_file(&sig_path, invoker.uid, MAX_SIGNATURE_BYTES as u64)?
        .take(MAX_SIGNATURE_BYTES as u64)
        .read_to_string(&mut sig_text)
        .map_err(|e| Refusal::new("signature_unreadable", e.to_string()))?;
    let sig =
        ReleaseSignature::parse(&sig_text).map_err(|e| Refusal::new(e.code(), e.to_string()))?;
    let mut verifier = key
        .verify_file(&sig, package.file_name())
        .map_err(|e| Refusal::new(e.code(), e.to_string()))?;

    let staged = prepare_staging(setup)?.join(package.file_name());
    let result = (|| {
        copy_verified(&mut source, &staged, setup.max_package_bytes, |b| {
            verifier.update(b)
        })?;
        verifier
            .finish()
            .map_err(|e| Refusal::new(e.code(), e.to_string()))?;

        let installed = installed_version(setup)?;
        if vercmp(package.version(), &installed) != std::cmp::Ordering::Greater {
            return Err(Refusal::new(
                "not_newer",
                format!(
                    "{} is not newer than the installed {installed}",
                    package.version()
                ),
            ));
        }
        line(out, &format!("installing {}", package.version()));
        let status = Command::new(&setup.pacman)
            .args(["-U", "--noconfirm", "--"])
            .arg(&staged)
            .env_clear()
            .env("PATH", SAFE_PATH)
            .stdin(Stdio::null())
            .status()
            .map_err(|e| Refusal::new("pacman_unavailable", e.to_string()))?;
        if status.success() {
            Ok(Installed::Done(package.version().to_owned()))
        } else {
            Ok(Installed::PacmanFailed(
                status
                    .code()
                    .map_or_else(|| "a signal".to_owned(), |c| c.to_string()),
            ))
        }
    })();
    let _ = fs::remove_file(&staged);
    result
}

/// Ticket self-update-auto-restart/01: the pacman transaction that just
/// installed the new package ran as root, but we already know exactly
/// which user asked for this update (`invoker`, from `PKEXEC_UID`). This
/// is more robust than the Arch package's own `post_upgrade()` hook,
/// which has to enumerate every uid with a running `systemd --user`
/// manager (`_dalinar_users()` in `dalinar.install`) and try each one:
/// that is not necessarily the uid that approved the update, and a
/// failure there can only be logged (no path back to the UI). Here, the
/// result reaches the install log / Self-Update output directly, through
/// the same protocol every other line of this helper uses, and it never
/// changes the exit code: the package is installed either way, this is
/// strictly a best-effort convenience on top of that.
///
/// The hook stays in `dalinar.install` as a fallback for upgrades that
/// don't go through this helper at all (`pacman -Syu`, an AUR helper).
fn restart_user_service(setup: &HelperSetup, invoker: &Invoker, out: &mut dyn Write) {
    let Some(username) = username_of(invoker.uid) else {
        line(
            out,
            &format!("restart_failed: no user name for uid {}", invoker.uid),
        );
        return;
    };
    let machine = format!("--machine={username}@.host");
    let result = Command::new(&setup.systemctl)
        .args(["--user", &machine, "try-restart", "dalinar.service"])
        .env_clear()
        .env("PATH", SAFE_PATH)
        .stdin(Stdio::null())
        .output();
    match result {
        Ok(output) if output.status.success() => line(out, "restarted"),
        Ok(output) => {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            let code = output
                .status
                .code()
                .map_or_else(|| "a signal".to_owned(), |c| c.to_string());
            line(
                out,
                &format!("restart_failed: systemctl try-restart exited with {code}: {stderr}"),
            );
        }
        Err(e) => line(out, &format!("restart_failed: {e}")),
    }
}

/// Rule 1: a package name directly inside the invoker's download dir.
fn check_path(arg: &OsString, invoker: &Invoker) -> Result<(PathBuf, PackageFile), Refusal> {
    let outside = || {
        Refusal::new(
            "path_not_allowed",
            format!(
                "only packages directly inside {} are installed",
                invoker.download_dir().display()
            ),
        )
    };
    let path = Path::new(arg);
    if !path.is_absolute()
        || path
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return Err(outside());
    }
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(outside)?;
    let package =
        PackageFile::parse(name).map_err(|e| Refusal::new("not_a_package", e.to_string()))?;
    let parent = path.parent().ok_or_else(outside)?;
    let allowed = fs::canonicalize(invoker.download_dir()).map_err(|_| outside())?;
    if fs::canonicalize(parent).map_err(|_| outside())? != allowed {
        return Err(outside());
    }
    Ok((allowed.join(name), package))
}

/// Rule 2: root-owned, root-only-writable config.
fn read_trusted_config(setup: &HelperSetup) -> Result<UpdateConfig, Refusal> {
    let untrusted = |why: &str| {
        Refusal::new(
            "config_untrusted",
            format!("{}: {why}", setup.config_path.display()),
        )
    };
    let meta = fs::symlink_metadata(&setup.config_path).map_err(|_| {
        Refusal::new(
            "not_configured",
            format!("{} is missing", setup.config_path.display()),
        )
    })?;
    if !meta.file_type().is_file() {
        return Err(untrusted("not a regular file"));
    }
    if meta.uid() != setup.trusted_uid || meta.mode() & 0o022 != 0 {
        return Err(untrusted("must be owned by root and writable only by root"));
    }
    if let Some(dir) = setup.config_path.parent() {
        let d = fs::metadata(dir).map_err(|_| untrusted("its directory is unreadable"))?;
        if d.uid() != setup.trusted_uid || d.mode() & 0o022 != 0 {
            return Err(untrusted(
                "its directory must be owned by root and writable only by root",
            ));
        }
    }
    let mut text = String::new();
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&setup.config_path)
        .and_then(|f| f.take(64 * 1024).read_to_string(&mut text))
        .map_err(|e| untrusted(&e.to_string()))?;
    UpdateConfig::parse(&text).map_err(|e| Refusal::new("config_invalid", e))
}

/// A regular file of the invoker's, opened without following a symlink.
fn open_user_file(path: &Path, uid: u32, max: u64) -> Result<File, Refusal> {
    let name = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
        .map_err(|e| match e.raw_os_error() {
            Some(libc::ELOOP) => Refusal::new("path_not_allowed", format!("{name} is a symlink")),
            _ => Refusal::new("file_unreadable", format!("{name}: {e}")),
        })?;
    let meta = file
        .metadata()
        .map_err(|e| Refusal::new("file_unreadable", format!("{name}: {e}")))?;
    if !meta.file_type().is_file() {
        return Err(Refusal::new(
            "path_not_allowed",
            format!("{name} is not a regular file"),
        ));
    }
    if meta.uid() != uid {
        return Err(Refusal::new(
            "path_not_allowed",
            format!("{name} is not the invoking user's"),
        ));
    }
    if meta.len() > max {
        return Err(Refusal::new(
            "too_large",
            format!("{name} is larger than {max} bytes"),
        ));
    }
    Ok(file)
}

/// The root-only staging dir, created if missing, emptied of leftovers.
fn prepare_staging(setup: &HelperSetup) -> Result<&Path, Refusal> {
    let dir = setup.staging_dir.as_path();
    let bad = |why: String| Refusal::new("staging_unsafe", format!("{}: {why}", dir.display()));
    match fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(bad(e.to_string())),
    }
    let meta = fs::symlink_metadata(dir).map_err(|e| bad(e.to_string()))?;
    if !meta.file_type().is_dir() || meta.uid() != setup.trusted_uid || meta.mode() & 0o077 != 0 {
        return Err(bad("must be a directory only root can use".into()));
    }
    for entry in fs::read_dir(dir).map_err(|e| bad(e.to_string()))?.flatten() {
        let _ = fs::remove_file(entry.path());
    }
    Ok(dir)
}

/// Rule 4: copy into the staging dir, feeding every byte to `verify`.
fn copy_verified(
    source: &mut File,
    staged: &Path,
    max: u64,
    mut verify: impl FnMut(&[u8]),
) -> Result<(), Refusal> {
    let fail = |e: io::Error| Refusal::new("staging_failed", e.to_string());
    let mut dest = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(staged)
        .map_err(fail)?;
    let mut buf = vec![0u8; 256 * 1024];
    let mut total = 0u64;
    loop {
        let n = match source.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(fail(e)),
        };
        total += n as u64;
        if total > max {
            return Err(Refusal::new(
                "too_large",
                format!("larger than {max} bytes"),
            ));
        }
        verify(&buf[..n]);
        dest.write_all(&buf[..n]).map_err(fail)?;
    }
    dest.sync_all().map_err(fail)
}

/// Rule 5's other side: what pacman has installed now.
fn installed_version(setup: &HelperSetup) -> Result<String, Refusal> {
    let out = Command::new(&setup.pacman)
        .args(["-Q", "--", PACKAGE_NAME])
        .env_clear()
        .env("PATH", SAFE_PATH)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map_err(|e| Refusal::new("pacman_unavailable", e.to_string()))?;
    let text = String::from_utf8_lossy(&out.stdout);
    let mut words = text.split_whitespace();
    match (out.status.success(), words.next(), words.next()) {
        (true, Some(PACKAGE_NAME), Some(v)) => Ok(v.to_owned()),
        _ => Err(Refusal::new(
            "not_installed",
            "the dalinar package is not installed; Self-Update only upgrades it",
        )),
    }
}
