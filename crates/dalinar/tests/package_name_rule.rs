//! The Dalinar release package file-name rule (ticket 58): one script is
//! the source, the other consumes it, so the regex can never drift between
//! the two Publish paths (`packaging/arch/publish.sh`,
//! `packaging/nas/publish.sh`).

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

/// Run `bash -c "source <lib>; is_dalinar_package_name '<name>' && echo yes || echo no"`
fn check_via_shared_lib(name: &str) -> Output {
    let lib = repo_root().join("packaging/release-package-name.sh");
    Command::new("bash")
        .arg("-c")
        .arg(format!(
            "source {} && is_dalinar_package_name {} && echo yes || echo no",
            shell_quote(lib.to_str().unwrap()),
            shell_quote(name),
        ))
        .output()
        .unwrap()
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

#[test]
fn shared_lib_accepts_a_well_formed_package_name() {
    let out = check_via_shared_lib("dalinar-0.1.0.r429.gcff5a81-1-x86_64.pkg.tar.zst");
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "yes");
}

#[test]
fn shared_lib_rejects_a_malformed_package_name() {
    let out = check_via_shared_lib("not-a-dalinar-package.zip");
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "no");
}

/// Both publish scripts source the same file (grep, not duplicated regex).
#[test]
fn both_publish_scripts_source_the_shared_rule() {
    let arch = std::fs::read_to_string(repo_root().join("packaging/arch/publish.sh")).unwrap();
    let nas = std::fs::read_to_string(repo_root().join("packaging/nas/publish.sh")).unwrap();
    assert!(
        arch.contains("release-package-name.sh"),
        "packaging/arch/publish.sh must source the shared rule"
    );
    assert!(
        nas.contains("release-package-name.sh"),
        "packaging/nas/publish.sh must source the shared rule"
    );
    // Neither script hand-writes the regex literal itself any more.
    assert!(
        !arch.contains(r"^dalinar-"),
        "packaging/arch/publish.sh must not inline the regex"
    );
    assert!(
        !nas.contains(r"^dalinar-"),
        "packaging/nas/publish.sh must not inline the regex"
    );
}

/// `packaging/arch/publish.sh` refuses a bad name before touching minisign.
#[test]
fn arch_publish_refuses_a_bad_package_name() {
    let out = Command::new("bash")
        .arg(repo_root().join("packaging/arch/publish.sh"))
        .arg(std::env::temp_dir())
        .arg("not-a-dalinar-package.zip")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("is not a dalinar package file name"),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}
