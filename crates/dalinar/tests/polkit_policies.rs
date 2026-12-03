//! SPEC-C-13 (23, security): the polkit actions Dalinar authorises.
//!
//! pkexec's subject is its *parent* process, which for both Dalinar runs is
//! `systemd --user` (the service and the wizard's client). A kept
//! authorisation therefore covers every later pkexec of the action from the
//! user manager for minutes — far more than the one install or fix the
//! prompt was for — so every grant here is `auth_admin`.

use std::path::Path;

#[test]
fn polkit_policies_never_keep_an_authorisation() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging/arch");
    for name in [
        "org.dalinar.self-update.policy",
        "org.dalinar.host-setup.policy",
    ] {
        let text = std::fs::read_to_string(dir.join(name)).unwrap();
        for key in ["allow_any", "allow_inactive", "allow_active"] {
            let want = format!("<{key}>auth_admin</{key}>");
            assert!(text.contains(&want), "{name}: missing {want}");
            let kept = format!("<{key}>auth_admin_keep");
            assert!(
                !text.contains(&kept),
                "{name}: {kept} pre-authorises later runs"
            );
        }
    }
}

#[test]
fn each_policy_names_the_helper_it_authorises() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging/arch");
    let self_update = std::fs::read_to_string(dir.join("org.dalinar.self-update.policy")).unwrap();
    assert!(
        self_update.contains(
            "<annotate key=\"org.freedesktop.policykit.exec.path\">/usr/lib/dalinar/dalinar-update-helper"
        ),
        "the action authorizes exactly the packaged helper"
    );
    let host_setup = std::fs::read_to_string(dir.join("org.dalinar.host-setup.policy")).unwrap();
    assert!(
        host_setup.contains("/usr/lib/dalinar/dalinar-host-setup"),
        "the wizard's action authorizes exactly the packaged host helper"
    );
}
