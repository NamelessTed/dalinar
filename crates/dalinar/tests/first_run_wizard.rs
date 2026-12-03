//! The first-run wizard (22): the Model Library folder (required), the Host
//! Checks (Podman, `/dev/kfd`, `/dev/dri`, `video`/`render`, Devices, boot
//! service) with their fixes behind one system authentication prompt, and
//! the optional network access / Hugging Face token steps.
//!
//! Every Host fact comes from `FakeHostSystem`, so each failure is faked;
//! the real adapter is exercised by `tests/host_system.rs`.

use std::path::PathBuf;

use dalinar::setup::{BootUnit, FixError, FixErrorKind, PodmanFact, PrivilegedAction};
use dalinar_testkit::fakes::devices::{fake_host, radeon_610m, rx9060xt};
use dalinar_testkit::fakes::host_system::{FakeHostSystem, PrivilegedRun};
use dalinar_testkit::{FakeDeviceProbe, TestHarness};
use reqwest::Method;
use serde_json::{Value, json};

const HELPER: &str = "/usr/lib/dalinar/dalinar-host-setup";
const PASSWORD: &str = "correct horse battery";

async fn harness(host: &FakeHostSystem) -> TestHarness {
    TestHarness::builder()
        .host_system(host.clone())
        .device_probe(FakeDeviceProbe::new(fake_host(vec![
            rx9060xt(0),
            radeon_610m(0),
        ])))
        .start()
        .await
}

async fn checks(svc: &TestHarness) -> Value {
    svc.get_json("/api/setup/checks").await
}

fn check<'a>(checks: &'a Value, id: &str) -> &'a Value {
    checks["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == id)
        .unwrap_or_else(|| panic!("no `{id}` check in {checks:#}"))
}

fn fix_ids(checks: &Value) -> Vec<String> {
    checks["fixes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["id"].as_str().unwrap().to_owned())
        .collect()
}

async fn status_of(resp: reqwest::Response) -> (u16, Value) {
    let status = resp.status().as_u16();
    let body: Value = resp.json().await.unwrap();
    (status, body)
}

#[tokio::test]
async fn a_fresh_service_asks_for_the_wizard_and_no_folder_is_chosen_yet() {
    let svc = TestHarness::start().await;
    let setup: Value = svc.get_json("/api/setup").await;
    assert_eq!(setup["completed"], false);
    assert_eq!(setup["library"]["chosen"], false);
    // The default folder is offered, but it isn't a choice until saved.
    let default = svc.data_dir().join("models");
    assert_eq!(setup["library"]["root"], default.to_str().unwrap());
}

#[tokio::test]
async fn the_wizard_cannot_finish_before_a_library_folder_is_chosen() {
    let svc = TestHarness::start().await;
    let (status, body) = status_of(svc.post("/api/setup/complete", &json!({})).await).await;
    assert_eq!(status, 409);
    assert_eq!(body["error"]["code"], "library_not_chosen");
    let setup: Value = svc.get_json("/api/setup").await;
    assert_eq!(setup["completed"], false);
}

#[tokio::test]
async fn choosing_the_folder_then_finishing_is_remembered_across_restarts() {
    let dir = tempfile::tempdir().unwrap();
    let library = dir.path().join("library");
    let svc = TestHarness::builder().data_dir(dir.path()).start().await;

    let _: Value = svc
        .put("/api/library/root", &json!({ "path": library }))
        .await
        .json()
        .await
        .unwrap();
    let setup: Value = svc.get_json("/api/setup").await;
    assert_eq!(setup["library"]["chosen"], true);
    assert_eq!(setup["library"]["root"], library.to_str().unwrap());

    let done: Value = svc.post_json("/api/setup/complete", &json!({})).await;
    assert_eq!(done["completed"], true);
    svc.stop().await;

    let svc = TestHarness::builder().data_dir(dir.path()).start().await;
    let setup: Value = svc.get_json("/api/setup").await;
    assert_eq!(setup["completed"], true);
    assert_eq!(setup["library"]["chosen"], true);
}

#[tokio::test]
async fn keeping_the_offered_default_folder_counts_as_a_choice() {
    let svc = TestHarness::start().await;
    let default = svc.data_dir().join("models");
    let resp = svc
        .put("/api/library/root", &json!({ "path": default }))
        .await;
    assert!(resp.status().is_success());
    let done: Value = svc.post_json("/api/setup/complete", &json!({})).await;
    assert_eq!(done["completed"], true);
}

// ---- Host Checks ---------------------------------------------------------

#[tokio::test]
async fn a_prepared_host_passes_every_check_and_needs_no_fix() {
    let host = FakeHostSystem::prepared();
    let svc = harness(&host).await;
    let c = checks(&svc).await;
    for id in [
        "podman",
        "kfd",
        "dri",
        "video_group",
        "render_group",
        "devices",
        "boot_service",
        "memlock",
    ] {
        assert_eq!(check(&c, id)["status"], "pass", "{id}: {c:#}");
    }
    assert!(fix_ids(&c).is_empty(), "{c:#}");
    assert_eq!(c["authentication_prompts"], 0);
}

#[tokio::test]
async fn the_desktops_missing_render_group_is_caught_even_though_its_nodes_are_world_accessible() {
    // The real desktop: in `video`, not in `render`; /dev/kfd and renderD*
    // are 0666 (systemd's default udev rule), so containers reach the GPUs
    // today. That's a udev policy, not a grant: it still needs the group.
    let host = FakeHostSystem::desktop();
    let svc = harness(&host).await;
    let c = checks(&svc).await;

    let render = check(&c, "render_group");
    assert_eq!(render["status"], "warn", "{render:#}");
    assert_eq!(render["code"], "group_missing");
    assert_eq!(render["fixes"], json!(["add_groups"]));
    let message = render["message"].as_str().unwrap();
    assert!(message.contains("render"), "{message}");
    assert!(message.contains("0666"), "{message}");

    assert_eq!(check(&c, "video_group")["status"], "pass");
    assert_eq!(check(&c, "kfd")["status"], "pass");
    assert_eq!(check(&c, "dri")["status"], "pass");

    assert_eq!(fix_ids(&c), ["add_groups"]);
    let fix = &c["fixes"][0];
    assert_eq!(fix["privileged"], true);
    assert_eq!(fix["groups"], json!(["render"]));
    assert_eq!(fix["command"], "sudo usermod -aG render nameless");
    assert_eq!(c["authentication_prompts"], 1);
}

#[tokio::test]
async fn a_missing_group_fails_when_the_nodes_are_not_world_accessible() {
    let host = FakeHostSystem::desktop();
    host.update(|f| {
        for n in f.render_nodes.iter_mut().chain(f.kfd.iter_mut()) {
            n.mode = 0o660;
            n.accessible = false;
        }
        f.account_groups.retain(|g| g != "video");
        f.service_groups.retain(|g| g != "video");
    });
    let svc = harness(&host).await;
    let c = checks(&svc).await;
    assert_eq!(check(&c, "render_group")["status"], "fail");
    assert_eq!(check(&c, "video_group")["status"], "fail");
    // The nodes themselves are there but closed to this user.
    let kfd = check(&c, "kfd");
    assert_eq!(kfd["status"], "fail");
    assert_eq!(kfd["code"], "not_accessible");
    assert_eq!(kfd["fixes"], json!(["add_groups"]));
    assert_eq!(check(&c, "dri")["code"], "not_accessible");
    // One fix adds both groups.
    assert_eq!(fix_ids(&c), ["add_groups"]);
    assert_eq!(c["fixes"][0]["groups"], json!(["video", "render"]));
    assert_eq!(
        c["fixes"][0]["command"],
        "sudo usermod -aG video,render nameless"
    );
}

#[tokio::test]
async fn a_group_added_but_not_yet_in_effect_asks_for_a_restart_not_another_fix() {
    let host = FakeHostSystem::desktop();
    host.update(|f| f.account_groups.push("render".into()));
    let svc = harness(&host).await;
    let c = checks(&svc).await;
    let render = check(&c, "render_group");
    assert_eq!(render["status"], "warn");
    assert_eq!(render["code"], "restart_needed");
    assert_eq!(render["fixes"], json!([]));
    assert!(fix_ids(&c).is_empty());
}

#[tokio::test]
async fn missing_podman_fails_and_is_offered_for_install() {
    let host = FakeHostSystem::prepared();
    host.update(|f| f.podman = PodmanFact::Missing);
    let svc = harness(&host).await;
    let c = checks(&svc).await;
    let podman = check(&c, "podman");
    assert_eq!(podman["status"], "fail");
    assert_eq!(podman["code"], "podman_missing");
    assert_eq!(podman["fixes"], json!(["install_podman"]));
    assert_eq!(fix_ids(&c), ["install_podman"]);
    assert_eq!(c["fixes"][0]["command"], "sudo pacman -S --needed podman");
}

#[tokio::test]
async fn podman_that_runs_but_fails_shows_why_without_a_fix() {
    let host = FakeHostSystem::prepared();
    host.update(|f| {
        f.podman = PodmanFact::Broken {
            message: "cannot find newuidmap: no such file".into(),
        }
    });
    let svc = harness(&host).await;
    let c = checks(&svc).await;
    let podman = check(&c, "podman");
    assert_eq!(podman["status"], "fail");
    assert_eq!(podman["code"], "podman_failing");
    assert!(podman["message"].as_str().unwrap().contains("newuidmap"));
    assert_eq!(podman["fixes"], json!([]));
}

#[tokio::test]
async fn a_missing_kfd_says_the_kernel_driver_is_needed_and_host_rocm_is_not() {
    let host = FakeHostSystem::prepared();
    host.update(|f| f.kfd = None);
    let svc = harness(&host).await;
    let c = checks(&svc).await;
    let kfd = check(&c, "kfd");
    assert_eq!(kfd["status"], "fail");
    assert_eq!(kfd["code"], "missing");
    let message = kfd["message"].as_str().unwrap();
    assert!(message.contains("amdgpu"), "{message}");
    assert!(message.contains("no ROCm install"), "{message}");
    assert_eq!(kfd["fixes"], json!([]));
    assert!(c["rocm_note"].as_str().unwrap().contains("ROCm"));
}

#[tokio::test]
async fn no_render_nodes_fails_the_dri_check() {
    let host = FakeHostSystem::prepared();
    host.update(|f| {
        f.render_nodes.clear();
        f.card_nodes.clear();
    });
    let svc = harness(&host).await;
    let dri = check(&checks(&svc).await, "dri").clone();
    assert_eq!(dri["status"], "fail");
    assert_eq!(dri["code"], "missing");
}

#[tokio::test]
async fn detected_devices_are_listed_and_none_is_a_failure() {
    let host = FakeHostSystem::prepared();
    let probe = FakeDeviceProbe::new(fake_host(vec![rx9060xt(0), radeon_610m(0)]));
    let svc = TestHarness::builder()
        .host_system(host.clone())
        .device_probe(probe.clone())
        .start()
        .await;
    let c = checks(&svc).await;
    let devices = check(&c, "devices");
    assert_eq!(devices["status"], "pass");
    let names: Vec<&str> = devices["devices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["AMD Radeon RX 9060 XT", "AMD Radeon 610M"]);
    assert_eq!(devices["devices"][0]["architecture"], "gfx1200");
    assert_eq!(devices["devices"][1]["kind"], "integrated");

    probe.set(fake_host(vec![]));
    let devices = check(&checks(&svc).await, "devices").clone();
    assert_eq!(devices["status"], "fail");
    assert_eq!(devices["code"], "no_devices");

    probe.fail("sysfs unreadable");
    let devices = check(&checks(&svc).await, "devices").clone();
    assert_eq!(devices["status"], "fail");
    assert_eq!(devices["code"], "probe_failed");
}

#[tokio::test]
async fn the_boot_service_check_offers_lingering_and_enabling_the_unit() {
    let host = FakeHostSystem::prepared();
    host.update(|f| {
        f.lingering = false;
        f.boot_unit = BootUnit::Disabled;
    });
    let svc = harness(&host).await;
    let c = checks(&svc).await;
    let boot = check(&c, "boot_service");
    assert_eq!(boot["status"], "warn");
    assert_eq!(fix_ids(&c), ["enable_lingering", "enable_boot_service"]);
    let fixes = c["fixes"].as_array().unwrap();
    assert_eq!(fixes[0]["privileged"], true);
    assert_eq!(fixes[0]["command"], "sudo loginctl enable-linger dalinar");
    // Enabling one's own user unit needs no authentication at all.
    assert_eq!(fixes[1]["privileged"], false);
    assert_eq!(
        fixes[1]["command"],
        "systemctl --user enable dalinar.service"
    );
    assert_eq!(c["authentication_prompts"], 1);
}

#[tokio::test]
async fn a_service_run_outside_the_package_has_no_boot_unit_to_enable() {
    let host = FakeHostSystem::prepared();
    host.update(|f| f.boot_unit = BootUnit::NotInstalled);
    let svc = harness(&host).await;
    let c = checks(&svc).await;
    let boot = check(&c, "boot_service");
    assert_eq!(boot["status"], "warn");
    assert_eq!(boot["code"], "unit_not_installed");
    assert_eq!(boot["fixes"], json!([]));
    assert!(fix_ids(&c).is_empty());
}

// ---- Fixes: one system authentication prompt ------------------------------

#[tokio::test]
async fn fixing_the_desktop_adds_render_with_one_prompt_and_then_asks_for_a_restart() {
    let host = FakeHostSystem::desktop();
    let svc = harness(&host).await;
    let reply: Value = svc.post_json("/api/setup/fixes", &json!({})).await;

    assert_eq!(
        host.privileged_runs(),
        [PrivilegedRun {
            helper: PathBuf::from(HELPER),
            actions: vec![PrivilegedAction::AddToGroup("render".into())],
        }]
    );
    assert_eq!(reply["applied"], json!(["add_groups"]));
    // The account has the group now; the running service gets it at the
    // next restart (ADR-0008), and nothing is left to fix.
    let render = check(&reply["checks"], "render_group");
    assert_eq!(render["status"], "warn");
    assert_eq!(render["code"], "restart_needed");
    assert!(fix_ids(&reply["checks"]).is_empty());
    assert_eq!(reply["restart_needed"], true);
}

#[tokio::test]
async fn a_client_that_hangs_up_mid_prompt_holds_the_fix_run_open() {
    // SPEC-C-15: the prompt is answered outside Dalinar, so a web client
    // that gives up mid-prompt must not clear the "fixes running" flag while
    // `pkexec` is still waiting for an answer — the next request would
    // open a second prompt. The run carries on in its own systemd unit
    // (ADR-0010) and the flag clears when the run itself ends.
    let host = FakeHostSystem::desktop();
    host.hold_privileged();
    let svc = harness(&host).await;

    // A client that gives up while the prompt is still open.
    let impatient = reqwest::ClientBuilder::new()
        .timeout(std::time::Duration::from_millis(300))
        .build()
        .unwrap();
    let hung = impatient
        .post(svc.url("/api/setup/fixes"))
        .json(&json!({}))
        .send();
    assert!(hung.await.is_err(), "the client hangs up mid-prompt");

    // The run is still going: a second request opens no second prompt.
    let (status, body) = status_of(svc.post("/api/setup/fixes", &json!({})).await).await;
    assert_eq!(
        (status, body["error"]["code"].as_str()),
        (409, Some("fixes_running"))
    );
    assert_eq!(host.privileged_runs().len(), 1, "one prompt so far");

    // The prompt is answered: the detached run finishes, then the flag clears.
    host.release_privileged();
    for _ in 1..50 {
        if host
            .facts_now()
            .account_groups
            .iter()
            .any(|g| g == "render")
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(
        host.facts_now()
            .account_groups
            .iter()
            .any(|g| g == "render"),
        "the run finished"
    );
    let (status, body) = status_of(svc.post("/api/setup/fixes", &json!({})).await).await;
    assert_eq!(
        (status, body["error"]["code"].as_str()),
        (409, Some("nothing_to_fix"))
    );
    assert_eq!(host.privileged_runs().len(), 1, "still one prompt");
}

#[tokio::test]
async fn every_privileged_fix_goes_through_a_single_prompt() {
    let host = FakeHostSystem::desktop();
    host.update(|f| {
        f.podman = PodmanFact::Missing;
        f.account_groups.retain(|g| g != "video");
        f.service_groups.retain(|g| g != "video");
        f.lingering = false;
        f.boot_unit = BootUnit::Disabled;
    });
    let svc = harness(&host).await;
    let before = checks(&svc).await;
    assert_eq!(before["authentication_prompts"], 1);
    assert_eq!(
        fix_ids(&before),
        [
            "install_podman",
            "add_groups",
            "enable_lingering",
            "enable_boot_service"
        ]
    );

    let reply: Value = svc.post_json("/api/setup/fixes", &json!({})).await;
    let runs = host.privileged_runs();
    assert_eq!(runs.len(), 1, "one authentication prompt: {runs:?}");
    assert_eq!(
        runs[0].actions,
        [
            PrivilegedAction::InstallPodman,
            PrivilegedAction::AddToGroup("video".into()),
            PrivilegedAction::AddToGroup("render".into()),
            PrivilegedAction::EnableLingering,
        ]
    );
    // Enabling one's own user unit needs no prompt.
    assert_eq!(host.boot_enables(), 1);
    assert_eq!(
        reply["applied"],
        json!([
            "install_podman",
            "add_groups",
            "enable_lingering",
            "enable_boot_service"
        ])
    );
    for id in ["podman", "boot_service"] {
        assert_eq!(check(&reply["checks"], id)["status"], "pass", "{id}");
    }
}

#[tokio::test]
async fn chosen_fixes_only_and_an_unprivileged_one_needs_no_prompt() {
    let host = FakeHostSystem::desktop();
    host.update(|f| f.boot_unit = BootUnit::Disabled);
    let svc = harness(&host).await;
    let reply: Value = svc
        .post_json(
            "/api/setup/fixes",
            &json!({ "fixes": ["enable_boot_service"] }),
        )
        .await;
    assert_eq!(reply["applied"], json!(["enable_boot_service"]));
    assert!(host.privileged_runs().is_empty());
    assert_eq!(host.boot_enables(), 1);
    // The group fix is still on offer.
    assert_eq!(fix_ids(&reply["checks"]), ["add_groups"]);
}

#[tokio::test]
async fn unknown_or_unneeded_fixes_are_refused_without_a_prompt() {
    let host = FakeHostSystem::prepared();
    let svc = harness(&host).await;
    let (status, body) = status_of(
        svc.post("/api/setup/fixes", &json!({ "fixes": ["format_disk"] }))
            .await,
    )
    .await;
    assert_eq!(
        (status, body["error"]["code"].as_str()),
        (400, Some("unknown_fix"))
    );

    let (status, body) = status_of(
        svc.post("/api/setup/fixes", &json!({ "fixes": ["add_groups"] }))
            .await,
    )
    .await;
    assert_eq!(
        (status, body["error"]["code"].as_str()),
        (409, Some("fix_not_needed"))
    );

    let (status, body) = status_of(svc.post("/api/setup/fixes", &json!({})).await).await;
    assert_eq!(
        (status, body["error"]["code"].as_str()),
        (409, Some("nothing_to_fix"))
    );
    assert!(host.privileged_runs().is_empty());
}

#[tokio::test]
async fn a_dismissed_prompt_changes_nothing_and_can_be_retried() {
    let host = FakeHostSystem::desktop();
    host.update(|f| f.boot_unit = BootUnit::Disabled);
    host.fail_privileged(FixError::new(FixErrorKind::Cancelled, "dismissed"));
    let svc = harness(&host).await;
    let (status, body) = status_of(svc.post("/api/setup/fixes", &json!({})).await).await;
    assert_eq!(status, 409);
    assert_eq!(body["error"]["code"], "authentication_cancelled");
    // Nothing after the refused prompt ran.
    assert_eq!(host.boot_enables(), 0);
    assert_eq!(
        fix_ids(&checks(&svc).await),
        ["add_groups", "enable_boot_service"]
    );
}

#[tokio::test]
async fn fix_failures_have_their_own_codes() {
    for (kind, status, code) in [
        (FixErrorKind::NotAuthorized, 403, "authentication_failed"),
        (FixErrorKind::HelperMissing, 500, "setup_helper_missing"),
        (FixErrorKind::PkexecMissing, 500, "pkexec_missing"),
        (FixErrorKind::Failed, 500, "fix_failed"),
    ] {
        let host = FakeHostSystem::desktop();
        host.fail_privileged(FixError::new(kind, "it went wrong"));
        let svc = harness(&host).await;
        let (got, body) = status_of(svc.post("/api/setup/fixes", &json!({})).await).await;
        assert_eq!((got, body["error"]["code"].as_str()), (status, Some(code)));
        assert!(
            body["error"]["message"]
                .as_str()
                .unwrap()
                .contains("it went wrong")
        );
    }
}

#[tokio::test]
async fn the_configured_helper_is_the_one_run() {
    let host = FakeHostSystem::desktop();
    let svc = TestHarness::builder()
        .host_system(host.clone())
        .config(|c| c.setup_helper = "/opt/dalinar/helper".into())
        .start()
        .await;
    let _: Value = svc.post_json("/api/setup/fixes", &json!({})).await;
    assert_eq!(
        host.privileged_runs()[0].helper,
        PathBuf::from("/opt/dalinar/helper")
    );
}

#[tokio::test]
async fn fixes_are_applied_only_from_the_host_itself() {
    // The prompt would appear on the Host's screen, not the remote browser.
    let host = FakeHostSystem::desktop();
    let svc = harness(&host).await;
    svc.put("/api/access/password", &json!({ "password": PASSWORD }))
        .await;
    svc.put("/api/access/network", &json!({ "enabled": true }))
        .await;
    let remote = svc.remote().login(PASSWORD).await;
    // A remote browser can still see the checks and the commands to run
    // (network access is on, so the desktop's ufw may block the port, 39).
    let c = remote.get_json("/api/setup/checks").await;
    assert_eq!(fix_ids(&c), ["add_groups", "open_firewall_port"]);
    let resp = remote
        .send(Method::POST, "/api/setup/fixes", Some(json!({})))
        .await;
    let (status, body) = status_of(resp).await;
    assert_eq!(
        (status, body["error"]["code"].as_str()),
        (403, Some("host_only"))
    );
    assert!(host.privileged_runs().is_empty());
}

// ---- Optional steps and the Dalinar password ------------------------------

#[tokio::test]
async fn local_first_run_never_needs_a_dalinar_password() {
    let host = FakeHostSystem::desktop();
    let svc = harness(&host).await;
    let library = svc.data_dir().join("my-models");
    assert!(
        svc.put("/api/library/root", &json!({ "path": library }))
            .await
            .status()
            .is_success()
    );
    let _: Value = checks(&svc).await;
    let _: Value = svc.post_json("/api/setup/fixes", &json!({})).await;
    // Both optional steps skipped.
    let done: Value = svc.post_json("/api/setup/complete", &json!({})).await;
    assert_eq!(done["completed"], true);
    assert_eq!(done["password_set"], false);
    assert_eq!(done["network_access"], false);
    assert_eq!(done["huggingface_token_set"], false);
}

#[tokio::test]
async fn the_network_step_is_the_only_one_that_asks_for_a_password() {
    let svc = TestHarness::start().await;
    let (status, body) = status_of(
        svc.put("/api/access/network", &json!({ "enabled": true }))
            .await,
    )
    .await;
    assert_eq!(
        (status, body["error"]["code"].as_str()),
        (409, Some("password_required"))
    );

    svc.put("/api/access/password", &json!({ "password": PASSWORD }))
        .await;
    let on = svc
        .put("/api/access/network", &json!({ "enabled": true }))
        .await;
    assert!(on.status().is_success());
    let setup: Value = svc.get_json("/api/setup").await;
    assert_eq!(setup["network_access"], true);
    assert_eq!(setup["password_set"], true);
}

#[tokio::test]
async fn the_hugging_face_token_step_is_optional_and_shows_when_done() {
    let svc = TestHarness::start().await;
    let setup: Value = svc.get_json("/api/setup").await;
    assert_eq!(setup["huggingface_token_set"], false);
    svc.put(
        "/api/settings/huggingface-token",
        &json!({ "token": "hf_wizard" }),
    )
    .await;
    let setup: Value = svc.get_json("/api/setup").await;
    assert_eq!(setup["huggingface_token_set"], true);
    assert!(!setup.to_string().contains("hf_wizard"));
}

#[tokio::test]
async fn the_wizard_can_be_run_again_after_it_was_finished() {
    let host = FakeHostSystem::desktop();
    let svc = harness(&host).await;
    let default = svc.data_dir().join("models");
    svc.put("/api/library/root", &json!({ "path": default }))
        .await;
    let _: Value = svc.post_json("/api/setup/complete", &json!({})).await;
    // Settings re-runs it: the checks and fixes keep working, and it stays
    // finished.
    assert_eq!(fix_ids(&checks(&svc).await), ["add_groups"]);
    let _: Value = svc.post_json("/api/setup/fixes", &json!({})).await;
    assert_eq!(host.privileged_runs().len(), 1);
    let done: Value = svc.post_json("/api/setup/complete", &json!({})).await;
    assert_eq!(done["completed"], true);
}

/// SPEC-C-10: Engines that pin host memory (Strata's expert arena,
/// Radiance's host pools) run with unlimited locked memory, which a
/// rootless container can't raise above the service's own hard limit, and
/// that is systemd's 8 MiB default for user services. The check says so and
/// what lifts it (the package's user@.service drop-in, then a restart of
/// the user manager); it never blocks finishing.
#[tokio::test]
async fn a_capped_locked_memory_limit_is_a_warning_with_the_way_out() {
    let host = FakeHostSystem::prepared();
    host.update(|f| f.memlock_limit_bytes = Some(8 * 1024 * 1024));
    let svc = harness(&host).await;
    let c = checks(&svc).await;
    let m = check(&c, "memlock");
    assert_eq!(m["status"], "warn", "{m:#}");
    assert_eq!(m["code"], "memlock_limited");
    let msg = m["message"].as_str().unwrap();
    assert!(msg.contains("8 MiB"), "{msg}");
    assert!(msg.contains("LimitMEMLOCK=infinity"), "{msg}");
    assert!(fix_ids(&c).is_empty(), "nothing Dalinar can apply: {c:#}");
}

const GIB: u64 = 1024 * 1024 * 1024;

/// GTT Host Check (Paiton, ticket 07): the Paiton native worker needs about
/// 60 GiB of GPU-accessible system memory. A smaller kernel limit warns with
/// the manual kernel fix; Dalinar never changes kernel parameters, so the
/// check offers no automated fix and runs no privileged step.
#[tokio::test]
async fn a_gtt_limit_below_60_gib_warns_with_the_manual_kernel_fix() {
    let host = FakeHostSystem::prepared();
    host.update(|f| f.gtt_total_bytes = Some(31 * GIB));
    let svc = harness(&host).await;
    let c = checks(&svc).await;
    let g = check(&c, "gtt");
    assert_eq!(g["status"], "warn", "{g:#}");
    assert_eq!(g["code"], "gtt_too_small", "{g:#}");
    let msg = g["message"].as_str().unwrap();
    assert!(msg.contains("31.00 GiB"), "{msg}");
    assert!(msg.contains("60 GiB"), "{msg}");
    assert!(msg.contains("amdgpu.gttsize="), "{msg}");
    assert!(msg.contains("reboot"), "{msg}");
    assert!(fix_ids(&c).is_empty(), "no automated fix: {c:#}");
    assert!(host.privileged_runs().is_empty(), "no kernel change");
}

#[tokio::test]
async fn a_gtt_limit_of_60_gib_or_more_passes() {
    let host = FakeHostSystem::prepared();
    host.update(|f| f.gtt_total_bytes = Some(60 * GIB));
    let svc = harness(&host).await;
    let c = checks(&svc).await;
    let g = check(&c, "gtt");
    assert_eq!(g["status"], "pass", "{g:#}");
    assert!(g["code"].is_null(), "{g:#}");
}

#[tokio::test]
async fn no_gtt_reading_is_not_a_warning() {
    let host = FakeHostSystem::prepared();
    host.update(|f| f.gtt_total_bytes = None);
    let svc = harness(&host).await;
    let c = checks(&svc).await;
    assert_eq!(check(&c, "gtt")["status"], "pass", "{c:#}");
}
