//! `packaging/nas/dalinar-publish-gui.sh`: the double-click launcher
//! (ticket release-publish-automation/02) built on ticket 01's `ssh -t` +
//! `publish.sh` flow. This exercises only the wrapper's own logic — picker
//! behavior with 0/1/many staged-but-unpublished packages, that the
//! minisign key password is piped to the remote `ssh -t` session's stdin
//! and never appears as an argv/env/file, and that `publish.sh`'s own
//! refusal reaches a `zenity --error` popup — with `zenity`/`ssh` replaced
//! by stubs on `PATH` that log their arguments, mirroring
//! `publish_from_desktop_script.rs`'s stubbing approach. The real GUI
//! popup, the real password entry and the real end-to-end publish are
//! `ready-for-human` (see the ticket's `## Comments`).

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn script() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging/nas/dalinar-publish-gui.sh")
}

const NAME_R1: &str = "dalinar-0.1.0.r1-1-x86_64.pkg.tar.zst";
const NAME_R2: &str = "dalinar-0.1.0.r2-1-x86_64.pkg.tar.zst";
const PASSWORD: &str = "s3cr3t-test-password";

/// A desktop-side run: a temp dir, stub `zenity`/`ssh` on `PATH`, and env
/// seams for the NAS host/paths/staging listing so nothing here names the
/// real NAS or needs a real display server.
struct Desktop {
    dir: tempfile::TempDir,
    stubs: PathBuf,
    zenity_log: PathBuf,
    ssh_log: PathBuf,
}

impl Desktop {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let stubs = dir.path().join("bin");
        std::fs::create_dir(&stubs).unwrap();
        let zenity_log = dir.path().join("zenity_calls.log");
        let ssh_log = dir.path().join("ssh_calls.log");
        Self {
            dir,
            stubs,
            zenity_log,
            ssh_log,
        }
    }

    fn write_exec(&self, name: &str, body: &str) {
        let path = self.stubs.join(name);
        std::fs::write(&path, body).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// Stub `zenity`: `--password` prints the fixed test password,
    /// `--list` prints `$ZENITY_PICK`, `--error`/`--info` are no-ops. Every
    /// call is logged (args only — the stub never echoes the password it
    /// was told to emit into any file, matching the real tool's behavior
    /// of only ever putting the password on its own stdout to the caller).
    fn stub_zenity(&self) {
        self.write_exec(
            "zenity",
            &format!(
                "#!/usr/bin/env bash\n\
                 echo \"zenity $*\" >> \"{log}\"\n\
                 case \"$1\" in\n\
                 --password) echo \"{password}\" ;;\n\
                 --list) echo \"${{ZENITY_PICK:-}}\" ;;\n\
                 --question) exit \"${{ZENITY_QUESTION_EXIT:-1}}\" ;;\n\
                 esac\n\
                 exit \"${{ZENITY_EXIT:-0}}\"\n",
                log = self.zenity_log.display(),
                password = PASSWORD
            ),
        );
    }

    fn stub_zenity_missing_password(&self) {
        // Simulates the owner hitting Cancel in the password dialog:
        // zenity exits non-zero and prints nothing.
        self.write_exec(
            "zenity",
            &format!(
                "#!/usr/bin/env bash\n\
                 echo \"zenity $*\" >> \"{log}\"\n\
                 case \"$1\" in\n\
                 --password) exit 1 ;;\n\
                 --list) echo \"${{ZENITY_PICK:-}}\" ;;\n\
                 esac\n\
                 exit 0\n",
                log = self.zenity_log.display()
            ),
        );
    }

    /// Stub `ssh`: the first call (`ls -1 ...`) prints `$STAGED_LISTING`;
    /// any other call is the publish call — it reads one line from stdin
    /// (mirroring minisign's own `get_password()`, which `fgets(stdin)`s
    /// regardless of whether a pty exists — see `src/get_line.c` upstream)
    /// and records what it received, so the test can assert the password
    /// actually arrived over the piped stdin channel and nowhere else.
    fn stub_ssh(&self, publish_exit: i32, publish_stderr: &str) {
        self.write_exec(
            "ssh",
            &format!(
                "#!/usr/bin/env bash\n\
                 echo \"ssh $*\" >> \"{log}\"\n\
                 if [[ \"$*\" == *'ls -1'* ]]; then\n\
                 printf '%s\\n' \"${{STAGED_LISTING:-}}\"\n\
                 exit 0\n\
                 fi\n\
                 read -r pw\n\
                 echo \"received-on-stdin:$pw\" >> \"{received}\"\n\
                 if [[ -n '{stderr}' ]]; then echo '{stderr}' >&2; fi\n\
                 exit {code}\n",
                log = self.ssh_log.display(),
                received = self.dir.path().join("ssh_received_password.log").display(),
                stderr = publish_stderr,
                code = publish_exit
            ),
        );
    }

    fn received_password_file(&self) -> PathBuf {
        self.dir.path().join("ssh_received_password.log")
    }

    /// Stub for the public-mirror script: logs one line per invocation,
    /// including any non-interactive seam the launcher passes through.
    fn stub_mirror_script(&self) {
        let path = self.dir.path().join("public-mirror.sh");
        std::fs::write(
            &path,
            format!(
                "#!/usr/bin/env bash\n\
                 echo \"mirror-stub-ran ASSUME_YES=${{DALINAR_PUBLIC_MIRROR_ASSUME_YES:-unset}}\" >> \"{log}\"\n",
                log = self.dir.path().join("mirror_calls.log").display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn mirror_log(&self) -> PathBuf {
        self.dir.path().join("mirror_calls.log")
    }

    fn run_with_question_exit(&self, staged_listing: &str, question_exit: i32) -> Output {
        self.run_inner(staged_listing, None, Some(question_exit))
    }

    fn run_inner(
        &self,
        staged_listing: &str,
        pick: Option<&str>,
        question_exit: Option<i32>,
    ) -> Output {
        let path = format!(
            "{}:{}",
            self.stubs.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let mut cmd = Command::new("bash");
        cmd.arg(script())
            .env("PATH", path)
            .env("DALINAR_NAS_HOST", "test@nas.invalid")
            .env("DALINAR_NAS_STAGING_DIR", "/staging")
            .env("DALINAR_NAS_PUBLISH_SCRIPT", "/remote/publish.sh")
            .env("STAGED_LISTING", staged_listing);
        let mirror_path = self.dir.path().join("public-mirror.sh");
        if mirror_path.exists() {
            cmd.env("DALINAR_PUBLIC_MIRROR_SCRIPT", mirror_path);
        }
        if let Some(p) = pick {
            cmd.env("ZENITY_PICK", p);
        }
        if let Some(qe) = question_exit {
            cmd.env("ZENITY_QUESTION_EXIT", qe.to_string());
        }
        cmd.output().expect("bash runs the script")
    }

    fn run(&self, staged_listing: &str) -> Output {
        let path = format!(
            "{}:{}",
            self.stubs.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        Command::new("bash")
            .arg(script())
            .env("PATH", path)
            .env("DALINAR_NAS_HOST", "test@nas.invalid")
            .env("DALINAR_NAS_STAGING_DIR", "/staging")
            .env("DALINAR_NAS_PUBLISH_SCRIPT", "/remote/publish.sh")
            .env("STAGED_LISTING", staged_listing)
            .output()
            .expect("bash runs the script")
    }

    fn run_with_pick(&self, staged_listing: &str, pick: &str) -> Output {
        let path = format!(
            "{}:{}",
            self.stubs.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        Command::new("bash")
            .arg(script())
            .env("PATH", path)
            .env("DALINAR_NAS_HOST", "test@nas.invalid")
            .env("DALINAR_NAS_STAGING_DIR", "/staging")
            .env("DALINAR_NAS_PUBLISH_SCRIPT", "/remote/publish.sh")
            .env("STAGED_LISTING", staged_listing)
            .env("ZENITY_PICK", pick)
            .output()
            .expect("bash runs the script")
    }

    fn zenity_calls(&self) -> String {
        std::fs::read_to_string(&self.zenity_log).unwrap_or_default()
    }

    fn ssh_calls(&self) -> String {
        std::fs::read_to_string(&self.ssh_log).unwrap_or_default()
    }
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}
fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

#[test]
fn zero_staged_packages_refuses_with_a_popup_and_never_calls_the_password_dialog() {
    let desk = Desktop::new();
    desk.stub_zenity();
    desk.stub_ssh(0, "");
    let out = desk.run("");
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("no staged, unpublished packages"),
        "{}",
        stderr(&out)
    );
    assert!(
        desk.zenity_calls().contains("--error"),
        "{}",
        desk.zenity_calls()
    );
    assert!(
        !desk.zenity_calls().contains("--password"),
        "must not prompt for a password when there is nothing to publish: {}",
        desk.zenity_calls()
    );
}

#[test]
fn exactly_one_staged_unpublished_package_is_used_automatically_no_picker() {
    let desk = Desktop::new();
    desk.stub_zenity();
    desk.stub_ssh(0, "");
    let out = desk.run(NAME_R1);
    assert!(out.status.success(), "{}{}", stdout(&out), stderr(&out));
    assert!(
        !desk.zenity_calls().contains("--list"),
        "a single candidate must not pop a picker: {}",
        desk.zenity_calls()
    );
    assert!(desk.ssh_calls().contains(&format!(
        "ssh -t test@nas.invalid bash /remote/publish.sh /staging/{NAME_R1}"
    )));
}

#[test]
fn an_already_signed_staged_package_is_excluded_from_the_candidate_list() {
    // dalinar-...r2...minisig sits next to r2: r2 is "staged but already
    // signed", the same signal publish.sh itself refuses on. Only r1 is a
    // real candidate, so it must be used automatically, no picker.
    let desk = Desktop::new();
    desk.stub_zenity();
    desk.stub_ssh(0, "");
    let listing = format!("{NAME_R1}\n{NAME_R2}\n{NAME_R2}.minisig\nREADME.txt");
    let out = desk.run(&listing);
    assert!(out.status.success(), "{}{}", stdout(&out), stderr(&out));
    assert!(
        !desk.zenity_calls().contains("--list"),
        "{}",
        desk.zenity_calls()
    );
    assert!(desk.ssh_calls().contains(&format!(
        "ssh -t test@nas.invalid bash /remote/publish.sh /staging/{NAME_R1}"
    )));
}

#[test]
fn more_than_one_unpublished_package_pops_a_picker_and_publishes_only_the_pick() {
    let desk = Desktop::new();
    desk.stub_zenity();
    desk.stub_ssh(0, "");
    let listing = format!("{NAME_R1}\n{NAME_R2}");
    let out = desk.run_with_pick(&listing, NAME_R2);
    assert!(out.status.success(), "{}{}", stdout(&out), stderr(&out));
    assert!(
        desk.zenity_calls().contains("--list"),
        "{}",
        desk.zenity_calls()
    );
    let ssh_calls = desk.ssh_calls();
    assert!(ssh_calls.contains(&format!(
        "ssh -t test@nas.invalid bash /remote/publish.sh /staging/{NAME_R2}"
    )));
    assert!(
        !ssh_calls.contains(NAME_R1),
        "must publish only the picked package: {ssh_calls}"
    );
}

#[test]
fn cancelling_the_picker_aborts_without_publishing_anything() {
    let desk = Desktop::new();
    desk.stub_zenity();
    // zenity --list with no ZENITY_PICK set prints an empty line, which
    // the script must treat as "nothing selected" and abort.
    desk.stub_ssh(0, "");
    let listing = format!("{NAME_R1}\n{NAME_R2}");
    let out = desk.run(&listing);
    assert!(!out.status.success());
    let ssh_calls = desk.ssh_calls();
    assert!(
        !ssh_calls.contains("-t test@nas.invalid bash"),
        "must not run publish.sh when nothing was picked: {ssh_calls}"
    );
}

#[test]
fn cancelling_the_password_dialog_aborts_without_publishing_anything() {
    let desk = Desktop::new();
    desk.stub_zenity_missing_password();
    desk.stub_ssh(0, "");
    let out = desk.run(NAME_R1);
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("password entry cancelled"),
        "{}",
        stderr(&out)
    );
    let ssh_calls = desk.ssh_calls();
    assert!(
        !ssh_calls.contains("-t test@nas.invalid bash"),
        "must not run publish.sh without a password: {ssh_calls}"
    );
}

#[test]
fn the_password_reaches_the_remote_publish_call_over_piped_stdin_only() {
    // The core risk the ticket flags: does a piped-stdin `ssh -t` actually
    // deliver the password to the remote process? Verified against a real
    // (non-stub) `ssh -t <unreachable host>` separately (see the ticket's
    // `## Comments`): the client prints "Pseudo-terminal will not be
    // allocated because stdin is not a terminal." and proceeds without a
    // pty, but minisign's own `get_password()` reads via `fgets(stdin)`
    // regardless of tty-ness, so the piped bytes still arrive. This test
    // pins the script's own contract — stdin, not argv/env — against a
    // stub that mimics that same read-one-line-from-stdin behavior.
    let desk = Desktop::new();
    desk.stub_zenity();
    desk.stub_ssh(0, "");
    let out = desk.run(NAME_R1);
    assert!(out.status.success(), "{}{}", stdout(&out), stderr(&out));
    let received = std::fs::read_to_string(desk.received_password_file()).unwrap();
    assert_eq!(received.trim(), format!("received-on-stdin:{PASSWORD}"));
    // And never anywhere else: not in the ssh argv log, not in the zenity
    // call log (only the stub's own emitted line on *its* stdout carries
    // it, which is piped straight to ssh's stdin, never to a file).
    assert!(!desk.ssh_calls().contains(PASSWORD), "{}", desk.ssh_calls());
    assert!(
        !desk.zenity_calls().contains(PASSWORD),
        "{}",
        desk.zenity_calls()
    );
    assert!(
        !stdout(&out).contains(PASSWORD) && !stderr(&out).contains(PASSWORD),
        "password must never be echoed to the script's own stdout/stderr: {}{}",
        stdout(&out),
        stderr(&out)
    );
}

#[test]
fn a_publish_refusal_is_surfaced_in_a_zenity_error_with_the_real_message() {
    let desk = Desktop::new();
    desk.stub_zenity();
    desk.stub_ssh(
        1,
        "publish: signing failed (key password missing or wrong) -- nothing uploaded",
    );
    let out = desk.run(NAME_R1);
    assert!(!out.status.success());
    assert!(
        desk.zenity_calls()
            .contains("signing failed (key password missing or wrong)"),
        "the popup must carry publish.sh's real refusal, not a generic message: {}",
        desk.zenity_calls()
    );
}

#[test]
fn it_refuses_with_a_clear_message_when_zenity_itself_is_missing() {
    let desk = Desktop::new();
    desk.stub_ssh(0, "");
    // No zenity stub written, and DALINAR_ZENITY points at a name that
    // resolves nowhere, so the real system zenity (present on this dev
    // box) is never reached either.
    let path = format!(
        "{}:{}",
        desk.stubs.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let out = Command::new("bash")
        .arg(script())
        .env("PATH", path)
        .env("DALINAR_NAS_HOST", "test@nas.invalid")
        .env("DALINAR_NAS_STAGING_DIR", "/staging")
        .env("DALINAR_NAS_PUBLISH_SCRIPT", "/remote/publish.sh")
        .env("STAGED_LISTING", NAME_R1)
        .env("DALINAR_ZENITY", "dalinar-publish-gui-test-no-such-zenity")
        .output()
        .expect("bash runs the script");
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("zenity not found"),
        "{}",
        stderr(&out)
    );
    assert!(
        desk.ssh_calls().is_empty(),
        "must not touch the network when zenity is missing: {}",
        desk.ssh_calls()
    );
}

#[test]
fn the_script_never_runs_with_xtrace() {
    // set -x would print the password to the terminal/log the owner is
    // watching -- grep the script's own source for the literal guard.
    let src = std::fs::read_to_string(script()).unwrap();
    assert!(
        !src.lines()
            .any(|l| l.trim_start().starts_with("set -x") && !l.trim_start().starts_with('#')),
        "dalinar-publish-gui.sh must never enable xtrace"
    );
}

// --- ticket release-publish-automation/04: public source mirror offer ---

#[test]
fn a_successful_publish_offers_the_public_mirror_and_confirming_runs_it_once() {
    let desk = Desktop::new();
    desk.stub_zenity();
    desk.stub_ssh(0, "");
    desk.stub_mirror_script();
    let out = desk.run_with_question_exit(NAME_R1, 0);
    assert!(out.status.success(), "{}{}", stdout(&out), stderr(&out));
    assert!(
        desk.zenity_calls().contains("--question"),
        "must offer the public-mirror confirmation after a successful publish: {}",
        desk.zenity_calls()
    );
    let mirror_calls = std::fs::read_to_string(desk.mirror_log()).unwrap();
    assert_eq!(
        mirror_calls.matches("mirror-stub-ran").count(),
        1,
        "confirming must call the mirror script exactly once: {mirror_calls}"
    );
    assert!(
        mirror_calls.contains("ASSUME_YES=1"),
        "the launcher must pass the non-interactive seam through to the mirror script: {mirror_calls}"
    );
}

#[test]
fn declining_the_public_mirror_offer_never_runs_the_mirror_script() {
    let desk = Desktop::new();
    desk.stub_zenity();
    desk.stub_ssh(0, "");
    desk.stub_mirror_script();
    let out = desk.run_with_question_exit(NAME_R1, 1);
    assert!(out.status.success(), "{}{}", stdout(&out), stderr(&out));
    assert!(desk.zenity_calls().contains("--question"));
    let mirror_calls = std::fs::read_to_string(desk.mirror_log()).unwrap_or_default();
    assert!(
        !mirror_calls.contains("mirror-stub-ran"),
        "declining must never run the mirror script: {mirror_calls}"
    );
}

#[test]
fn a_failed_publish_never_offers_the_public_mirror_dialog() {
    let desk = Desktop::new();
    desk.stub_zenity();
    desk.stub_ssh(1, "publish: boom");
    desk.stub_mirror_script();
    let out = desk.run_with_question_exit(NAME_R1, 0);
    assert!(!out.status.success());
    assert!(
        !desk.zenity_calls().contains("--question"),
        "a failed publish must never offer the mirror dialog: {}",
        desk.zenity_calls()
    );
    let mirror_calls = std::fs::read_to_string(desk.mirror_log()).unwrap_or_default();
    assert!(!mirror_calls.contains("mirror-stub-ran"));
}
