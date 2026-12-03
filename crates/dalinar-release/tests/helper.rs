//! The root helper's rules (`dalinar-update-helper`), exercised with a fake
//! `pacman` and temp dirs standing in for `/etc`, `/var/cache` and the
//! user's home. The test runs as the user, so "root-owned" means "owned by
//! this test's uid" here; `main` uses uid 0.

use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use dalinar_release::helper::{
    self, EXIT_INSTALLED, EXIT_PACMAN_FAILED, EXIT_REFUSED, HelperSetup, Invoker,
};
use dalinar_release::sign::ReleaseSigner;

const NEW: &str = "dalinar-0.2.0-1-x86_64.pkg.tar.zst";
const OLD: &str = "dalinar-0.1.0-1-x86_64.pkg.tar.zst";

struct World {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    setup: HelperSetup,
    invoker: Invoker,
    signer: ReleaseSigner,
}

fn uid() -> u32 {
    // SAFETY: no preconditions.
    unsafe { libc::getuid() }
}

/// A fake `systemctl` that records its argv and exits 0, for the common
/// case (restart succeeds). `set_systemctl` rewrites it per-test.
fn systemctl(root: &Path) -> PathBuf {
    write_systemctl(root, 0, "");
    root.join("systemctl")
}

fn write_systemctl(root: &Path, code: i32, stderr: &str) {
    let path = root.join("systemctl");
    let record = root.join("systemctl.calls");
    fs::write(
        &path,
        format!(
            "#!/bin/sh\n\
             echo \"$*\" >> '{record}'\n\
             if [ -n '{stderr}' ]; then echo '{stderr}' >&2; fi\n\
             exit {code}\n",
            record = record.display(),
        ),
    )
    .unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
}

impl World {
    /// Installed version 0.1.0-1; pacman exits with `pacman_exit` on -U.
    fn new() -> Self {
        Self::with_pacman("0.1.0-1", 0)
    }

    fn with_pacman(installed: &str, pacman_exit: i32) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_owned();
        let signer = ReleaseSigner::from_seed([1; 32], [1; 8]);
        let etc = root.join("etc/dalinar");
        fs::create_dir_all(&etc).unwrap();
        fs::set_permissions(&etc, fs::Permissions::from_mode(0o755)).unwrap();
        let config = etc.join("self-update.toml");
        fs::write(
            &config,
            format!(
                "location = \"/srv/releases\"\npublic_key = \"{}\"\n",
                signer.public_key()
            ),
        )
        .unwrap();
        fs::set_permissions(&config, fs::Permissions::from_mode(0o644)).unwrap();

        let home = root.join("home/user");
        fs::create_dir_all(home.join(".local/share/dalinar/self-update/downloads")).unwrap();
        fs::create_dir_all(root.join("var/cache")).unwrap();

        // The fake pacman records each call and keeps a copy of what -U got.
        let pacman = root.join("pacman");
        let record = root.join("pacman.calls");
        fs::write(
            &pacman,
            format!(
                "#!/bin/sh\n\
                 echo \"$*\" >> '{record}'\n\
                 if [ \"$1\" = -Q ]; then echo 'dalinar {installed}'; exit 0; fi\n\
                 if [ \"$1\" = -U ]; then cp \"$4\" '{root}/installed.pkg'; echo \"env:$(env | sort | tr '\\n' ' ')\" >> '{record}'; exit {pacman_exit}; fi\n\
                 exit 9\n",
                record = record.display(),
                root = root.display(),
            ),
        )
        .unwrap();
        fs::set_permissions(&pacman, fs::Permissions::from_mode(0o755)).unwrap();

        let setup = HelperSetup {
            config_path: config,
            staging_dir: root.join("var/cache/dalinar-update"),
            pacman,
            systemctl: systemctl(&root),
            trusted_uid: uid(),
            max_package_bytes: 1 << 20,
        };
        let invoker = Invoker { uid: uid(), home };
        World {
            _tmp: tmp,
            root,
            setup,
            invoker,
            signer,
        }
    }

    fn downloads(&self) -> PathBuf {
        self.invoker.download_dir()
    }

    /// A signed package (and its `.minisig`) in the download dir.
    fn download(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.downloads().join(name);
        fs::write(&path, bytes).unwrap();
        fs::write(
            self.downloads().join(format!("{name}.minisig")),
            self.signer.sign(name, bytes),
        )
        .unwrap();
        path
    }

    fn run(&self, args: &[&Path]) -> (i32, String) {
        let args: Vec<OsString> = args.iter().map(|p| p.as_os_str().to_owned()).collect();
        let mut out = Vec::new();
        let code = helper::run(&self.setup, &self.invoker, &args, &mut out);
        (code, String::from_utf8(out).unwrap())
    }

    fn pacman_calls(&self) -> Vec<String> {
        fs::read_to_string(self.root.join("pacman.calls"))
            .unwrap_or_default()
            .lines()
            .filter(|l| !l.starts_with("env:"))
            .map(str::to_owned)
            .collect()
    }

    fn installed(&self) -> Option<Vec<u8>> {
        fs::read(self.root.join("installed.pkg")).ok()
    }

    /// The fake systemctl's recorded calls, one argv per line.
    fn systemctl_calls(&self) -> Vec<String> {
        fs::read_to_string(self.root.join("systemctl.calls"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// Rewrite the fake systemctl to exit with `code`, optionally printing
    /// `stderr` first (still recording its call like the default stub).
    fn set_systemctl(&self, code: i32, stderr: &str) {
        write_systemctl(&self.root, code, stderr);
    }

    fn rollback_dir(&self) -> PathBuf {
        self.invoker
            .home
            .join(".local/share/dalinar/self-update/rollback")
    }

    /// A cached rollback generation: the package file (name/version given)
    /// plus the `version` marker, owned by the invoker.
    fn cache_rollback(&self, version: &str, file_name: &str, bytes: &[u8]) -> PathBuf {
        let dir = self.rollback_dir();
        fs::create_dir_all(&dir).unwrap();
        let pkg = dir.join(file_name);
        fs::write(&pkg, bytes).unwrap();
        fs::write(dir.join("version"), format!("{version}\n")).unwrap();
        pkg
    }

    fn assert_refused(&self, args: &[&Path], code: &str) {
        let (exit, out) = self.run(args);
        assert_eq!(exit, EXIT_REFUSED, "{out}");
        assert!(
            out.lines()
                .last()
                .unwrap()
                .starts_with(&format!("dalinar-update: refused {code}:")),
            "expected refusal {code}, got:\n{out}"
        );
        assert!(
            !self.pacman_calls().iter().any(|c| c.starts_with("-U")),
            "pacman -U must not run"
        );
        assert_eq!(self.installed(), None);
    }
}

#[test]
fn installs_a_signed_newer_package_with_pacman_u() {
    let w = World::new();
    let pkg = w.download(NEW, b"new dalinar");
    let (code, out) = w.run(&[&pkg]);
    assert_eq!(code, EXIT_INSTALLED, "{out}");
    assert_eq!(
        out.lines().collect::<Vec<_>>(),
        [
            format!("dalinar-update: verifying {NEW}"),
            "dalinar-update: installing 0.2.0-1".to_owned(),
            "dalinar-update: installed 0.2.0-1".to_owned(),
            "dalinar-update: restarted".to_owned(),
        ]
    );
    let staged = w.setup.staging_dir.join(NEW);
    assert_eq!(
        w.pacman_calls(),
        [
            "-Q -- dalinar".to_owned(),
            format!("-U --noconfirm -- {}", staged.display())
        ]
    );
    assert_eq!(w.installed().as_deref(), Some(&b"new dalinar"[..]));
    // The staged copy is gone, and the staging dir is root-only.
    assert!(!staged.exists());
    let mode = fs::metadata(&w.setup.staging_dir)
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o700);
}

#[test]
fn pacman_runs_with_a_cleared_environment() {
    let w = World::new();
    let pkg = w.download(NEW, b"new dalinar");
    assert_eq!(w.run(&[&pkg]).0, EXIT_INSTALLED);
    let calls = fs::read_to_string(w.root.join("pacman.calls")).unwrap();
    let env = calls.lines().find(|l| l.starts_with("env:")).unwrap();
    let names: Vec<&str> = env["env:".len()..]
        .split_whitespace()
        .filter_map(|kv| kv.split_once('=').map(|(k, _)| k))
        .collect();
    assert!(
        env.contains("PATH=/usr/local/sbin:/usr/local/bin:/usr/bin"),
        "{env}"
    );
    // Only what /bin/sh adds by itself besides PATH: HOME, USER etc. of
    // the caller never reach pacman.
    for name in names {
        assert!(
            ["PATH", "PWD", "SHLVL", "_", "OLDPWD"].contains(&name),
            "{name} leaked: {env}"
        );
    }
}

#[test]
fn accepts_exactly_one_argument() {
    let w = World::new();
    let pkg = w.download(NEW, b"new dalinar");
    w.assert_refused(&[], "usage");
    w.assert_refused(&[&pkg, &pkg], "usage");
    w.assert_refused(&[Path::new("--noconfirm"), &pkg], "usage");
}

#[test]
fn refuses_paths_outside_the_download_dir() {
    let w = World::new();
    let elsewhere = w.root.join(NEW);
    fs::write(&elsewhere, b"x").unwrap();
    w.assert_refused(&[&elsewhere], "path_not_allowed");
    // Relative, traversing, and nested paths.
    w.assert_refused(&[Path::new(NEW)], "path_not_allowed");
    let sneaky = w.downloads().join("..").join(NEW);
    fs::write(w.downloads().parent().unwrap().join(NEW), b"x").unwrap();
    w.assert_refused(&[&sneaky], "path_not_allowed");
    let nested = w.downloads().join("sub");
    fs::create_dir(&nested).unwrap();
    fs::write(nested.join(NEW), b"x").unwrap();
    w.assert_refused(&[&nested.join(NEW)], "path_not_allowed");
}

#[test]
fn refuses_a_package_that_is_a_symlink() {
    let w = World::new();
    let target = w.root.join("evil.pkg");
    fs::write(&target, b"evil").unwrap();
    let link = w.downloads().join(NEW);
    std::os::unix::fs::symlink(&target, &link).unwrap();
    fs::write(
        w.downloads().join(format!("{NEW}.minisig")),
        w.signer.sign(NEW, b"evil"),
    )
    .unwrap();
    w.assert_refused(&[&link], "path_not_allowed");
}

#[test]
fn refuses_names_that_are_not_dalinar_packages() {
    let w = World::new();
    for name in [
        "glibc-2.40-1-x86_64.pkg.tar.zst",
        "dalinar-0.2.0-1-x86_64.pkg.tar.xz",
        "pkg",
    ] {
        let p = w.download(name, b"x");
        w.assert_refused(&[&p], "not_a_package");
    }
}

#[test]
fn refuses_a_package_changed_after_signing() {
    let w = World::new();
    let pkg = w.download(NEW, b"new dalinar");
    fs::write(&pkg, b"new dalinar, plus a backdoor").unwrap();
    w.assert_refused(&[&pkg], "signature_invalid");
    assert!(!w.setup.staging_dir.join(NEW).exists());
}

#[test]
fn refuses_a_package_signed_by_another_key() {
    let w = World::new();
    let pkg = w.download(NEW, b"new dalinar");
    let other = ReleaseSigner::from_seed([2; 32], [2; 8]);
    fs::write(
        w.downloads().join(format!("{NEW}.minisig")),
        other.sign(NEW, b"new dalinar"),
    )
    .unwrap();
    w.assert_refused(&[&pkg], "signature_wrong_key");
}

#[test]
fn refuses_an_old_signed_package_renamed_as_a_new_one() {
    let w = World::new();
    // A genuinely signed old release, renamed to look newer.
    let old_sig = w.signer.sign(OLD, b"old dalinar");
    fs::write(w.downloads().join(NEW), b"old dalinar").unwrap();
    fs::write(w.downloads().join(format!("{NEW}.minisig")), old_sig).unwrap();
    w.assert_refused(&[&w.downloads().join(NEW)], "signature_wrong_file");
}

#[test]
fn refuses_a_missing_signature() {
    let w = World::new();
    let pkg = w.download(NEW, b"new dalinar");
    fs::remove_file(w.downloads().join(format!("{NEW}.minisig"))).unwrap();
    w.assert_refused(&[&pkg], "file_unreadable");
}

#[test]
fn refuses_versions_that_are_not_newer_than_installed() {
    for installed in ["0.2.0-1", "0.3.0-1"] {
        let w = World::with_pacman(installed, 0);
        let pkg = w.download(NEW, b"new dalinar");
        w.assert_refused(&[&pkg], "not_newer");
    }
}

#[test]
fn refuses_a_config_anyone_but_root_can_change() {
    let w = World::new();
    let pkg = w.download(NEW, b"new dalinar");
    fs::set_permissions(&w.setup.config_path, fs::Permissions::from_mode(0o666)).unwrap();
    w.assert_refused(&[&pkg], "config_untrusted");

    let w = World::new();
    let pkg = w.download(NEW, b"new dalinar");
    let mut setup = w.setup.clone();
    setup.trusted_uid = uid() + 1; // "not owned by root"
    let mut out = Vec::new();
    let code = helper::run(&setup, &w.invoker, &[pkg.into_os_string()], &mut out);
    assert_eq!(code, EXIT_REFUSED);
    assert!(
        String::from_utf8(out)
            .unwrap()
            .contains("refused config_untrusted:")
    );
}

#[test]
fn refuses_a_config_that_is_a_symlink() {
    let w = World::new();
    let pkg = w.download(NEW, b"new dalinar");
    let real = w.root.join("my-config.toml");
    fs::rename(&w.setup.config_path, &real).unwrap();
    std::os::unix::fs::symlink(&real, &w.setup.config_path).unwrap();
    w.assert_refused(&[&pkg], "config_untrusted");
}

#[test]
fn refuses_a_staging_dir_others_can_use() {
    let w = World::new();
    let pkg = w.download(NEW, b"new dalinar");
    fs::create_dir(&w.setup.staging_dir).unwrap();
    fs::set_permissions(&w.setup.staging_dir, fs::Permissions::from_mode(0o777)).unwrap();
    w.assert_refused(&[&pkg], "staging_unsafe");
}

#[test]
fn refuses_packages_over_the_size_limit() {
    let w = World::new();
    let pkg = w.download(NEW, &vec![0u8; (1 << 20) + 1]);
    w.assert_refused(&[&pkg], "too_large");
}

#[test]
fn reports_a_failed_pacman_transaction() {
    let w = World::with_pacman("0.1.0-1", 1);
    let pkg = w.download(NEW, b"new dalinar");
    let (code, out) = w.run(&[&pkg]);
    assert_eq!(code, EXIT_PACMAN_FAILED);
    assert_eq!(
        out.lines().last().unwrap(),
        "dalinar-update: failed pacman_failed: pacman exited with 1"
    );
    assert!(!w.setup.staging_dir.join(NEW).exists());
}

// -------------------------------------------- restart (ticket self-update-auto-restart/01)

#[test]
fn a_successful_pacman_u_restarts_the_invoking_users_service_by_uid() {
    let w = World::new();
    let pkg = w.download(NEW, b"new dalinar");
    let (code, out) = w.run(&[&pkg]);
    assert_eq!(code, EXIT_INSTALLED, "{out}");
    assert_eq!(out.lines().last().unwrap(), "dalinar-update: restarted");
    let calls = w.systemctl_calls();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert!(
        calls[0].contains("--user") && calls[0].contains("try-restart dalinar.service"),
        "{calls:?}"
    );
    // Targets exactly the invoking user, by name, not every active session.
    let name = username_of_this_process();
    assert!(
        calls[0].contains(&format!("--machine={name}@.host")),
        "{calls:?}"
    );
}

/// The root cause this ticket fixes: a failed restart used to be
/// `2>/dev/null || true`'d away with no trace anywhere. Now it is a
/// protocol line like any other, so the service's install log / the
/// Self-Update view's `output` shows exactly what happened — and the
/// install itself (which already succeeded) is not retroactively failed
/// by a restart that didn't work.
#[test]
fn a_failed_restart_is_reported_not_swallowed_and_the_install_still_succeeds() {
    let w = World::new();
    w.set_systemctl(1, "Failed to connect to bus: No such file or directory");
    let pkg = w.download(NEW, b"new dalinar");
    let (code, out) = w.run(&[&pkg]);
    // The package install itself is unaffected by the restart failing.
    assert_eq!(code, EXIT_INSTALLED, "{out}");
    assert!(
        out.lines()
            .any(|l| l == "dalinar-update: installed 0.2.0-1"),
        "{out}"
    );
    let last = out.lines().last().unwrap();
    assert!(
        last.starts_with("dalinar-update: restart_failed: ")
            && last.contains("Failed to connect to bus"),
        "the restart failure must be visible, not discarded: {out}"
    );
}

fn username_of_this_process() -> String {
    // The same lookup the helper does (uid -> passwd name), not $USER
    // (which could be unset or stale under some test runners).
    String::from_utf8(
        std::process::Command::new("id")
            .arg("-un")
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_owned()
}

// -------------------------------------------- rollback (ticket self-update-rollback/02)

#[test]
fn rollback_installs_the_cached_older_package_via_pacman_u() {
    let w = World::with_pacman("0.2.0-1", 0);
    w.cache_rollback(
        "0.1.0-1",
        "dalinar-0.1.0-1-x86_64.pkg.tar.zst",
        b"old dalinar",
    );
    let (code, out) = w.run(&[Path::new("--rollback")]);
    assert_eq!(code, EXIT_INSTALLED, "{out}");
    assert!(out.contains("installing 0.1.0-1"), "{out}");
    assert!(out.contains("installed 0.1.0-1"), "{out}");
    let staged = w.rollback_dir().join("dalinar-0.1.0-1-x86_64.pkg.tar.zst");
    assert_eq!(
        w.pacman_calls(),
        [
            "-Q -- dalinar".to_owned(),
            format!("-U --noconfirm -- {}", staged.display())
        ]
    );
    assert_eq!(w.installed().as_deref(), Some(&b"old dalinar"[..]));
}

#[test]
fn rollback_refuses_when_no_generation_is_cached() {
    let w = World::new();
    w.assert_refused(&[Path::new("--rollback")], "no_rollback_available");
    // No marker file.
    let w = World::new();
    let dir = w.rollback_dir();
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("dalinar-0.1.0-1-x86_64.pkg.tar.zst"),
        b"old dalinar",
    )
    .unwrap();
    w.assert_refused(&[Path::new("--rollback")], "no_rollback_available");
}

#[test]
fn rollback_refuses_when_the_marker_does_not_match_the_package_name() {
    let w = World::with_pacman("0.2.0-1", 0);
    w.cache_rollback(
        "0.0.9-9",
        "dalinar-0.1.0-1-x86_64.pkg.tar.zst",
        b"old dalinar",
    );
    w.assert_refused(&[Path::new("--rollback")], "rollback_version_mismatch");
}

#[test]
fn rollback_refuses_a_cached_version_that_is_not_older_than_installed() {
    // Same version as what's installed.
    let w = World::with_pacman("0.1.0-1", 0);
    w.cache_rollback(
        "0.1.0-1",
        "dalinar-0.1.0-1-x86_64.pkg.tar.zst",
        b"old dalinar",
    );
    w.assert_refused(&[Path::new("--rollback")], "stale_rollback");
    // Cached "newer" than what's installed.
    let w = World::with_pacman("0.1.0-1", 0);
    w.cache_rollback(
        "0.2.0-1",
        "dalinar-0.2.0-1-x86_64.pkg.tar.zst",
        b"new dalinar",
    );
    w.assert_refused(&[Path::new("--rollback")], "stale_rollback");
}

#[test]
fn rollback_refuses_a_symlink() {
    let w = World::with_pacman("0.2.0-1", 0);
    let dir = w.rollback_dir();
    fs::create_dir_all(&dir).unwrap();
    let target = w.root.join("evil.pkg");
    fs::write(&target, b"evil").unwrap();
    std::os::unix::fs::symlink(&target, dir.join("dalinar-0.1.0-1-x86_64.pkg.tar.zst")).unwrap();
    fs::write(dir.join("version"), "0.1.0-1\n").unwrap();
    w.assert_refused(&[Path::new("--rollback")], "path_not_allowed");
}

#[test]
fn rollback_refuses_a_file_not_owned_by_the_invoker() {
    let w = World::with_pacman("0.2.0-1", 0);
    let dir = w.rollback_dir();
    fs::create_dir_all(&dir).unwrap();
    let pkg = dir.join("dalinar-0.1.0-1-x86_64.pkg.tar.zst");
    fs::write(&pkg, b"old dalinar").unwrap();
    fs::write(dir.join("version"), "0.1.0-1\n").unwrap();
    // A different invoker uid: the file is not theirs.
    let mut invoker = w.invoker.clone();
    invoker.uid = uid() + 1;
    let args = vec![OsString::from("--rollback")];
    let mut out = Vec::new();
    let code = helper::run(&w.setup, &invoker, &args, &mut out);
    assert_eq!(code, EXIT_REFUSED);
    assert!(String::from_utf8(out).unwrap().contains("path_not_allowed"));
}

#[test]
fn rollback_refuses_a_rollback_dir_that_is_a_symlink_or_not_a_directory() {
    let w = World::with_pacman("0.2.0-1", 0);
    let base = w.rollback_dir().parent().unwrap().to_owned();
    fs::create_dir_all(&base).unwrap();
    let target = w.root.join("real-cache");
    fs::create_dir_all(&target).unwrap();
    std::os::unix::fs::symlink(&target, w.rollback_dir()).unwrap();
    w.assert_refused(&[Path::new("--rollback")], "path_not_allowed");
}

#[test]
fn normal_install_path_still_refuses_an_older_version_after_rollback_is_added() {
    // Parallel to the install-path rule this ticket must not weaken.
    let w = World::with_pacman("0.2.0-1", 0);
    let pkg = w.download(OLD, b"old dalinar");
    w.assert_refused(&[&pkg], "not_newer");
}
