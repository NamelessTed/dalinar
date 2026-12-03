//! `packaging/nas/publish-from-desktop.sh`: the one desktop command for
//! steps 2+3 of `packaging/README.md`'s pipeline (ticket
//! release-publish-automation/01). This exercises only the wrapper's own
//! logic — file-name validation and that it calls rsync then `ssh -t` in
//! the right order with the right arguments — with `rsync`/`ssh` replaced
//! by stubs on `PATH` that log their arguments, mirroring
//! `install_script.rs`'s stubbing approach. The real end-to-end run
//! (actual rsync to the NAS, actual interactive ssh, the actual password
//! prompt reaching the owner) is not automatable and stays a human-verified
//! step (see the ticket and `## Comments` there).

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn script() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging/nas/publish-from-desktop.sh")
}

const NAME: &str = "dalinar-0.1.0.r356.g568828a-1-x86_64.pkg.tar.zst";

/// A desktop-side run: a temp dir holding the "built" package, stub
/// `rsync`/`ssh` on `PATH` that log their arguments instead of touching a
/// network, and env seams for the NAS host/paths so nothing here names the
/// real NAS.
struct Desktop {
    dir: tempfile::TempDir,
    stubs: PathBuf,
    log: PathBuf,
}

impl Desktop {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let stubs = dir.path().join("bin");
        std::fs::create_dir(&stubs).unwrap();
        let log = dir.path().join("calls.log");
        Self { dir, stubs, log }
    }

    fn stub(&self, name: &str, exit_code: i32) {
        let path = self.stubs.join(name);
        std::fs::write(
            &path,
            format!(
                "#!/usr/bin/env bash\necho \"{name} $*\" >> \"{}\"\nexit {exit_code}\n",
                self.log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn package(&self, name: &str) -> PathBuf {
        let pkg = self.dir.path().join(name);
        std::fs::write(&pkg, b"not really a package").unwrap();
        pkg
    }

    fn run(&self, args: &[&str]) -> Output {
        let path = format!(
            "{}:{}",
            self.stubs.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        Command::new("bash")
            .arg(script())
            .args(args)
            .env("PATH", path)
            .env("DALINAR_NAS_HOST", "test@nas.invalid")
            .env("DALINAR_NAS_STAGING_DIR", "/staging")
            .env("DALINAR_NAS_PUBLISH_SCRIPT", "/remote/publish.sh")
            .output()
            .expect("bash runs the script")
    }

    fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

#[test]
fn it_rsyncs_then_runs_ssh_t_with_the_right_arguments_in_order() {
    let desk = Desktop::new();
    desk.stub("rsync", 0);
    desk.stub("ssh", 0);
    let pkg = desk.package(NAME);
    let out = desk.run(&[pkg.to_str().unwrap()]);
    assert!(out.status.success(), "{}{}", stdout(&out), stderr(&out));
    let calls = desk.calls();
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert_eq!(
        calls[0],
        format!("rsync -av {} test@nas.invalid:/staging/", pkg.display())
    );
    assert_eq!(
        calls[1],
        format!("ssh -t test@nas.invalid bash /remote/publish.sh /staging/{NAME}")
    );
}

#[test]
fn it_refuses_a_name_that_is_not_a_dalinar_package_file_name_before_touching_the_network() {
    let desk = Desktop::new();
    desk.stub("rsync", 0);
    desk.stub("ssh", 0);
    let pkg = desk.package("notes.txt");
    let out = desk.run(&[pkg.to_str().unwrap()]);
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("not a dalinar package file name"),
        "{}",
        stderr(&out)
    );
    assert_eq!(desk.calls(), Vec::<String>::new());
}

#[test]
fn it_refuses_a_near_miss_name_no_pkgrel_number() {
    let desk = Desktop::new();
    desk.stub("rsync", 0);
    desk.stub("ssh", 0);
    let pkg = desk.package("dalinar-1.0-x86_64.pkg.tar.zst");
    let out = desk.run(&[pkg.to_str().unwrap()]);
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("not a dalinar package file name"),
        "{}",
        stderr(&out)
    );
    assert_eq!(desk.calls(), Vec::<String>::new());
}

#[test]
fn it_refuses_a_package_that_does_not_exist_locally() {
    let desk = Desktop::new();
    desk.stub("rsync", 0);
    desk.stub("ssh", 0);
    let missing = desk.dir.path().join(NAME);
    let out = desk.run(&[missing.to_str().unwrap()]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("not found"), "{}", stderr(&out));
    assert_eq!(desk.calls(), Vec::<String>::new());
}

#[test]
fn it_requires_exactly_one_argument() {
    let desk = Desktop::new();
    desk.stub("rsync", 0);
    desk.stub("ssh", 0);
    let out = desk.run(&[]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("usage:"), "{}", stderr(&out));
    assert_eq!(desk.calls(), Vec::<String>::new());
}

#[test]
fn an_rsync_failure_aborts_before_ssh_runs() {
    let desk = Desktop::new();
    desk.stub("rsync", 1);
    desk.stub("ssh", 0);
    let pkg = desk.package(NAME);
    let out = desk.run(&[pkg.to_str().unwrap()]);
    assert!(!out.status.success());
    let calls = desk.calls();
    assert_eq!(
        calls.len(),
        1,
        "{calls:?} — ssh must not run after rsync fails"
    );
    assert!(calls[0].starts_with("rsync "), "{calls:?}");
}

#[test]
fn the_ssh_exit_code_and_output_pass_straight_through() {
    // publish.sh's own refusals and the interactive password prompt must
    // reach the caller's terminal unmodified: the wrapper must not swallow
    // ssh's exit code or buffer its output.
    let desk = Desktop::new();
    desk.stub("rsync", 0);
    let ssh_stub = desk.stubs.join("ssh");
    std::fs::write(
        &ssh_stub,
        format!(
            "#!/usr/bin/env bash\necho \"ssh $*\" >> \"{}\"\necho 'remote stdout line'\necho 'remote stderr line' >&2\nexit 7\n",
            desk.log.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&ssh_stub, std::fs::Permissions::from_mode(0o755)).unwrap();
    let pkg = desk.package(NAME);
    let out = desk.run(&[pkg.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(7));
    assert!(
        stdout(&out).contains("remote stdout line"),
        "{}",
        stdout(&out)
    );
    assert!(
        stderr(&out).contains("remote stderr line"),
        "{}",
        stderr(&out)
    );
}
