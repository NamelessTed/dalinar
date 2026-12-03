//! Self-Update (23) through the control API and the `self_update` topic,
//! against a fake release location (`FakeReleases`, signed with the test
//! release key) and a fake Package Installer. The harness plays Dalinar
//! `0.1.0-1`.

use std::time::Duration;

use dalinar::catalog::ManifestFile;
use dalinar_testkit::fakes::devices::{fake_host, r9700};
use dalinar_testkit::fakes::engines::FAKE_ENGINE_MANIFEST;
use dalinar_testkit::fakes::releases::{
    package_bytes, package_name, release_signer, stranger_signer,
};
use dalinar_testkit::flows::{
    TINY_FILE, TINY_REPO, create_profile, download, install, start_instance, tiny_source,
    wait_state,
};
use dalinar_testkit::sse::EventStream;
use dalinar_testkit::{
    FakeContainerRuntime, FakeDeviceProbe, FakePackageInstaller, FakeReleases, TestHarness,
};
use serde_json::{Value, json};

/// Wait on the `self_update` topic for a view `pred` accepts.
async fn wait_update(events: &mut EventStream, pred: impl Fn(&Value) -> bool) -> Value {
    loop {
        let v = events.next_of("self_update").await;
        if pred(&v) {
            return v;
        }
    }
}

async fn wait_state_is(svc: &TestHarness, state: &str) -> Value {
    // A fresh subscription replays the retained view first.
    let mut events = svc.events().await;
    wait_update(&mut events, |v| v["state"] == state).await
}

async fn offered(releases: &FakeReleases, installer: &FakePackageInstaller) -> TestHarness {
    let svc = TestHarness::builder()
        .releases(releases.clone())
        .package_installer(installer.clone())
        .start()
        .await;
    wait_state_is(&svc, "update_available").await;
    svc
}

// ------------------------------------------------------------------ notice

#[tokio::test]
async fn a_newer_signed_release_shows_an_update_notice() {
    let releases = FakeReleases::new();
    let file = releases.publish("0.2.0-1");
    let svc = TestHarness::builder().releases(releases).start().await;

    let v = wait_state_is(&svc, "update_available").await;
    assert_eq!(v["current_version"], "0.1.0-1");
    assert_eq!(v["available"]["version"], "0.2.0-1");
    assert_eq!(v["available"]["file"], file.as_str());
    assert_eq!(v["location"], "/srv/dalinar-releases");
    assert!(v["checked_at"].is_u64());
    // The same view on the control API.
    let got: Value = svc.get_json("/api/self-update").await;
    assert_eq!(got["available"]["version"], "0.2.0-1");
}

#[tokio::test]
async fn no_notice_when_the_latest_release_is_not_newer() {
    for version in ["0.1.0-1", "0.0.9-3"] {
        let releases = FakeReleases::new();
        releases.publish(version);
        let svc = TestHarness::builder().releases(releases).start().await;
        let v = wait_state_is(&svc, "up_to_date").await;
        assert!(v["available"].is_null(), "{v}");
    }
}

#[tokio::test]
async fn checking_again_finds_a_release_published_later() {
    let releases = FakeReleases::new();
    releases.publish("0.1.0-1");
    let svc = TestHarness::builder()
        .releases(releases.clone())
        .start()
        .await;
    wait_state_is(&svc, "up_to_date").await;

    releases.publish("0.1.1-1");
    let resp = svc.post("/api/self-update/check", &json!({})).await;
    assert_eq!(resp.status(), 202);
    let v = wait_state_is(&svc, "update_available").await;
    assert_eq!(v["available"]["version"], "0.1.1-1");
}

#[tokio::test]
async fn a_release_signed_by_another_key_is_never_offered() {
    let releases = FakeReleases::new();
    releases.publish_signed_by(&stranger_signer(), "0.2.0-1");
    let svc = TestHarness::builder().releases(releases).start().await;
    let v = wait_state_is(&svc, "check_failed").await;
    assert_eq!(v["error"]["code"], "signature_wrong_key", "{v}");
    assert!(v["available"].is_null());
}

#[tokio::test]
async fn an_old_signed_release_renamed_as_newer_is_never_offered() {
    let releases = FakeReleases::new();
    // A genuine signature of an old release, copied onto a newer name.
    let old = package_name("0.0.5-1");
    let old_sig = release_signer().sign(&old, &package_bytes("0.0.5-1"));
    let new = package_name("0.9.0-1");
    releases.put(&format!("{new}.minisig"), old_sig.into_bytes());
    releases.put(&new, package_bytes("0.0.5-1"));
    releases.put("latest", new.as_bytes().to_vec());
    let svc = TestHarness::builder().releases(releases).start().await;
    let v = wait_state_is(&svc, "check_failed").await;
    assert_eq!(v["error"]["code"], "signature_wrong_file", "{v}");
    assert!(v["available"].is_null());
}

#[tokio::test]
async fn an_unreachable_location_is_reported_not_offered() {
    let releases = FakeReleases::new();
    releases.set_unavailable(Some("connection refused"));
    let svc = TestHarness::builder().releases(releases).start().await;
    let v = wait_state_is(&svc, "check_failed").await;
    assert_eq!(v["error"]["code"], "release_location_unavailable");
}

#[tokio::test]
async fn without_a_config_self_update_is_off() {
    let svc = TestHarness::start().await;
    let v: Value = svc.get_json("/api/self-update").await;
    assert_eq!(v["state"], "not_configured");
    for path in ["/api/self-update/check", "/api/self-update/install"] {
        let resp = svc.post(path, &json!({ "version": "0.2.0-1" })).await;
        assert_eq!(resp.status(), 409);
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body["error"]["code"], "self_update_not_configured");
    }
}

// --------------------------------------------------------------- approval

#[tokio::test]
async fn nothing_downloads_or_installs_without_approval() {
    let releases = FakeReleases::new();
    let file = releases.publish("0.2.0-1");
    let installer = FakePackageInstaller::new();
    let svc = offered(&releases, &installer).await;
    // Checking again doesn't download either.
    svc.post("/api/self-update/check", &json!({})).await;
    wait_state_is(&svc, "update_available").await;
    tokio::time::sleep(Duration::from_millis(100)).await;

    let fetched = releases.requests();
    assert!(
        !fetched.contains(&file),
        "the package was fetched: {fetched:?}"
    );
    assert!(
        fetched
            .iter()
            .all(|f| f == "latest" || f.ends_with(".minisig")),
        "{fetched:?}"
    );
    assert!(installer.calls().is_empty());
    assert!(!svc.data_dir().join("self-update/downloads").exists());
}

#[tokio::test]
async fn approval_must_name_the_version_on_offer() {
    let releases = FakeReleases::new();
    releases.publish("0.2.0-1");
    let installer = FakePackageInstaller::new();
    let svc = offered(&releases, &installer).await;

    let resp = svc.post("/api/self-update/install", &json!({})).await;
    assert_eq!(resp.status(), 400);
    let resp = svc
        .post("/api/self-update/install", &json!({ "version": "0.3.0-1" }))
        .await;
    assert_eq!(resp.status(), 409);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["code"], "update_version_mismatch");
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(installer.calls().is_empty());
}

#[tokio::test]
async fn approving_with_nothing_on_offer_is_refused() {
    let releases = FakeReleases::new();
    releases.publish("0.1.0-1");
    let svc = TestHarness::builder().releases(releases).start().await;
    wait_state_is(&svc, "up_to_date").await;
    let resp = svc
        .post("/api/self-update/install", &json!({ "version": "0.1.0-1" }))
        .await;
    assert_eq!(resp.status(), 409);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["code"], "no_update_available");
}

#[tokio::test]
async fn approval_downloads_verifies_and_installs_with_progress() {
    let releases = FakeReleases::new();
    let file = releases.publish("0.2.0-1");
    let installer = FakePackageInstaller::new();
    let svc = offered(&releases, &installer).await;
    releases.hold_downloads();
    installer.hold();

    let mut events = svc.events().await;
    let resp = svc
        .post("/api/self-update/install", &json!({ "version": "0.2.0-1" }))
        .await;
    assert_eq!(resp.status(), 202);

    // Download progress: some bytes of a known total, before it finishes.
    let total = package_bytes("0.2.0-1").len() as u64;
    let v = wait_update(&mut events, |v| {
        v["state"] == "downloading" && v["progress"]["received_bytes"].as_u64() > Some(0)
    })
    .await;
    assert_eq!(v["progress"]["total_bytes"], total);
    assert!(v["progress"]["received_bytes"].as_u64().unwrap() < total);
    assert!(
        installer.calls().is_empty(),
        "installed before the download finished"
    );
    releases.release_downloads();

    // Then the installer's output, live.
    let v = wait_update(&mut events, |v| {
        v["state"] == "installing"
            && v["output"].as_array().is_some_and(|o| {
                o.iter()
                    .any(|l| l.as_str().unwrap().contains("installing 0.2.0-1"))
            })
    })
    .await;
    assert_eq!(v["progress"]["received_bytes"], total);
    installer.release();
    let v = wait_update(&mut events, |v| v["state"] == "installed").await;
    assert!(v["error"].is_null(), "{v}");
    assert!(
        v["output"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l == "(1/1) upgrading dalinar")
    );

    // Exactly the signed bytes, from Dalinar's download dir, with the
    // signature beside them for the root helper to check again.
    let calls = installer.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].package,
        svc.data_dir().join("self-update/downloads").join(&file)
    );
    assert_eq!(calls[0].bytes, package_bytes("0.2.0-1"));
    assert!(
        calls[0]
            .signature
            .as_deref()
            .unwrap()
            .contains(&format!("file:{file}"))
    );

    // Installed: no second install, no further checks.
    let resp = svc
        .post("/api/self-update/install", &json!({ "version": "0.2.0-1" }))
        .await;
    assert_eq!(resp.status(), 409);
}

#[tokio::test]
async fn a_package_that_fails_verification_is_never_installed() {
    let releases = FakeReleases::new();
    let file = releases.publish("0.2.0-1");
    let installer = FakePackageInstaller::new();
    let svc = offered(&releases, &installer).await;
    releases.tamper(&file);

    svc.post("/api/self-update/install", &json!({ "version": "0.2.0-1" }))
        .await;
    let v = wait_state_is(&svc, "failed").await;
    assert_eq!(v["error"]["code"], "signature_invalid", "{v}");
    assert!(installer.calls().is_empty());
    // The bad download is gone.
    assert!(!svc.data_dir().join("self-update/downloads").exists());
    // It's still on offer: the user may retry (e.g. after a re-upload).
    assert_eq!(v["available"]["version"], "0.2.0-1");
}

#[tokio::test]
async fn a_failed_install_is_reported_and_can_be_retried() {
    let releases = FakeReleases::new();
    releases.publish("0.2.0-1");
    let installer = FakePackageInstaller::new();
    installer.fail(
        "authorization_dismissed",
        "The administrator authentication was cancelled.",
    );
    let svc = offered(&releases, &installer).await;

    svc.post("/api/self-update/install", &json!({ "version": "0.2.0-1" }))
        .await;
    let v = wait_state_is(&svc, "failed").await;
    assert_eq!(v["error"]["code"], "authorization_dismissed");
    assert!(!svc.data_dir().join("self-update/resume.json").exists());

    let resp = svc
        .post("/api/self-update/install", &json!({ "version": "0.2.0-1" }))
        .await;
    assert_eq!(resp.status(), 202);
    wait_state_is(&svc, "failed").await;
    assert_eq!(installer.calls().len(), 2);
}

// ------------------------------------------------------- after the update

fn fake_engine_v(description: &str) -> ManifestFile {
    let source = FAKE_ENGINE_MANIFEST.replacen(
        "description = \"",
        &format!("description = \"{description} "),
        1,
    );
    assert_ne!(source, FAKE_ENGINE_MANIFEST);
    ManifestFile::new("fake-engine.toml", source)
}

#[tokio::test]
async fn after_the_update_the_new_bundled_engine_catalog_is_in_effect() {
    let dir = tempfile::tempdir().unwrap();
    let releases = FakeReleases::new();
    releases.publish("0.2.0-1");
    let installer = FakePackageInstaller::new();
    let rt = FakeContainerRuntime::new();
    // 0.1.0-1 bundles fake-engine "v1".
    let svc = TestHarness::builder()
        .engine_manifest(fake_engine_v("[v1]"))
        .container_runtime(rt.clone())
        .releases(releases.clone())
        .package_installer(installer.clone())
        .data_dir(dir.path())
        .start()
        .await;
    install(&svc, "fake-engine", "vulkan").await;
    wait_state_is(&svc, "update_available").await;
    svc.post("/api/self-update/install", &json!({ "version": "0.2.0-1" }))
        .await;
    wait_state_is(&svc, "installed").await;
    // pacman's post_upgrade restarts the service: a clean stop, then the
    // new binary, whose bundled manifests are the new ones.
    svc.shut_down().await;

    let v2 = TestHarness::builder()
        .version("0.2.0-1")
        .engine_manifest(fake_engine_v("[v2]"))
        .container_runtime(rt.clone())
        .releases(releases)
        .package_installer(installer)
        .data_dir(dir.path())
        .start()
        .await;
    let engine: Value = v2.get_json("/api/engines/fake-engine").await;
    let description = engine["description"].as_str().unwrap();
    assert!(description.starts_with("[v2] "), "{description}");
    // The install made under the old version is still known.
    let build = engine["builds"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["id"] == "vulkan")
        .unwrap()
        .clone();
    assert_eq!(build["install"]["state"], "installed", "{build:#}");
    let v = wait_state_is(&v2, "up_to_date").await;
    assert_eq!(v["current_version"], "0.2.0-1");
    assert_eq!(v["updated_from"], "0.1.0-1");
}

/// Ticket self-update-auto-restart/01: the real restart (either
/// `post_upgrade`'s pacman hook or the helper itself, see
/// `dalinar_release::helper::restart_user_service`) kills the *old*
/// process, including its own waiting `systemd-run --user --wait` client
/// — the install task updating `self.inner.view` never gets to run its
/// `Ok(installed) => ...` branch, so this process never reaches
/// `Installed` itself. `resume.json` is written *before* the installer is
/// even invoked, specifically so a process that dies mid-restart still
/// leaves the right breadcrumb: the terminal state is reached by the
/// *new* process reading it at startup, not by the old one finishing its
/// future. Simulated here by never releasing the held installer (the old
/// process's install task is left permanently pending, as a kill would
/// leave it) and starting the next version directly.
#[tokio::test]
async fn updated_from_is_set_even_when_the_old_process_is_killed_mid_install() {
    let dir = tempfile::tempdir().unwrap();
    let releases = FakeReleases::new();
    releases.publish("0.2.0-1");
    let installer = FakePackageInstaller::new();
    installer.hold();
    let svc = TestHarness::builder()
        .releases(releases.clone())
        .package_installer(installer.clone())
        .data_dir(dir.path())
        .start()
        .await;
    wait_state_is(&svc, "update_available").await;
    svc.post("/api/self-update/install", &json!({ "version": "0.2.0-1" }))
        .await;
    // Wait until resume.json exists: it's written before the installer
    // ever runs, so this is reachable well before (and regardless of
    // whether) the install call itself ever returns.
    let resume = dir.path().join("self-update/resume.json");
    for _ in 0..200 {
        if resume.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(resume.exists(), "resume.json was never written");
    // The old process is "killed" here: its install task stays blocked on
    // `installer.hold()` forever (never releases, never reaches
    // `Installed`), exactly as a real kill would leave it. A new process
    // starts straight from the restart, same data dir.
    let v2 = TestHarness::builder()
        .version("0.2.0-1")
        .releases(releases)
        .package_installer(installer)
        .data_dir(dir.path())
        .start()
        .await;
    let v = wait_state_is(&v2, "up_to_date").await;
    assert_eq!(v["current_version"], "0.2.0-1");
    assert_eq!(v["updated_from"], "0.1.0-1", "{v}");
    v2.shut_down().await;
}

#[tokio::test]
async fn only_instances_running_before_the_update_come_back_with_the_autostart_ones() {
    let dir = tempfile::tempdir().unwrap();
    let releases = FakeReleases::new();
    releases.publish("0.2.0-1");
    let installer = FakePackageInstaller::new();
    let rt = FakeContainerRuntime::new();
    let builder = |version: &str| {
        TestHarness::builder()
            .version(version)
            .fake_engine()
            .model_source(tiny_source())
            .container_runtime(rt.clone())
            .device_probe(FakeDeviceProbe::new(fake_host(vec![r9700(0), r9700(1)])))
            .releases(releases.clone())
            .package_installer(installer.clone())
            .data_dir(dir.path())
    };
    let svc = builder("0.1.0-1").start().await;
    install(&svc, "fake-engine", "vulkan").await;
    let model = download(&svc, TINY_REPO, TINY_FILE).await;
    let profile = |name: &'static str, device: u8, autostart: bool| {
        let (svc, model) = (&svc, model.clone());
        async move {
            let p = create_profile(
                svc,
                json!({
                    "name": name,
                    "engine_id": "fake-engine",
                    "build_id": "vulkan",
                    "model_id": model,
                    "devices": [format!("0000:0{}:00.0", device + 3)],
                    "context_length": 2048,
                    "autostart": autostart,
                }),
            )
            .await;
            p["id"].as_str().unwrap().to_owned()
        }
    };
    let running = profile("running", 0, false).await;
    let stopped = profile("stopped", 1, false).await;
    let auto = profile("auto", 1, true).await;
    let mut events = svc.events().await;
    let i = start_instance(&svc, &running).await;
    wait_state(&mut events, i["id"].as_str().unwrap(), "ready").await;
    drop(events);

    wait_state_is(&svc, "update_available").await;
    svc.post("/api/self-update/install", &json!({ "version": "0.2.0-1" }))
        .await;
    wait_state_is(&svc, "installed").await;
    svc.shut_down().await;
    assert!(rt.running_containers().is_empty());

    let v2 = builder("0.2.0-1").start().await;
    let mut events = v2.events().await;
    let mut started = std::collections::BTreeSet::new();
    while started.len() < 2 {
        let list = events.next_of("instances").await;
        for i in list["instances"].as_array().unwrap() {
            if i["state"] == "ready" {
                started.insert(i["launch_profile_id"].as_str().unwrap().to_owned());
            }
        }
    }
    assert_eq!(
        started,
        [running.clone(), auto.clone()].into_iter().collect()
    );
    tokio::time::sleep(Duration::from_millis(200)).await;
    let list: Value = v2.get_json("/api/instances").await;
    assert!(
        !list["instances"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["launch_profile_id"] == stopped.as_str()),
        "{list:#}"
    );
    v2.shut_down().await;

    // A later, ordinary restart is back to autostart only.
    let again = builder("0.2.0-1").start().await;
    // Wait for the autostart Instance itself (STD-4), then check that it
    // is the only one: a short pause covers anything starting late.
    let mut events = again.events().await;
    loop {
        let list = events.next_of("instances").await;
        if list["instances"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["launch_profile_id"] == auto.as_str())
        {
            break;
        }
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    let list: Value = again.get_json("/api/instances").await;
    let profiles: Vec<&str> = list["instances"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["launch_profile_id"].as_str().unwrap())
        .collect();
    assert_eq!(profiles, [auto.as_str()], "{list:#}");
}

/// SPEC-C-12: approving an update raises an administrator prompt on the
/// Host's own screen (pkexec), so like the first-run fixes only the Host
/// may ask: a network browser gets 403 `host_only` and nothing is fetched
/// or installed.
#[tokio::test]
async fn only_the_host_can_approve_an_update() {
    let releases = FakeReleases::new();
    let file = releases.publish("0.2.0-1");
    let installer = FakePackageInstaller::new();
    let svc = offered(&releases, &installer).await;
    let password = "correct horse battery";
    let resp = svc
        .put("/api/access/password", &json!({ "password": password }))
        .await;
    assert!(resp.status().is_success());
    let resp = svc
        .put("/api/access/network", &json!({ "enabled": true }))
        .await;
    assert!(resp.status().is_success());
    let session = svc.remote().login(password).await;

    let resp = session
        .send(
            reqwest::Method::POST,
            "/api/self-update/install",
            Some(json!({ "version": "0.2.0-1" })),
        )
        .await;
    assert_eq!(resp.status().as_u16(), 403);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["code"], "host_only", "{body:#}");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!releases.requests().contains(&file));
    assert!(installer.calls().is_empty());
    // The notice is still on offer for the Host to approve.
    let v: Value = svc.get_json("/api/self-update").await;
    assert_eq!(v["state"], "update_available");
}

// ---------------------------------- rollback cache (self-update-rollback/01)

/// A directory standing in for pacman's own cache, holding the package for
/// `version`.
fn fake_pacman_cache(dir: &std::path::Path, version: &str) {
    let name = format!("dalinar-{version}-x86_64.pkg.tar.zst");
    std::fs::write(dir.join(&name), format!("package-bytes-{version}")).unwrap();
}

fn rollback_files(dir: &std::path::Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir.join("self-update/rollback"))
        .map(|rd| {
            rd.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

#[tokio::test]
async fn a_successful_update_caches_the_superseded_package_at_update_start() {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    fake_pacman_cache(cache.path(), "0.1.0-1");
    let releases = FakeReleases::new();
    releases.publish("0.2.0-1");
    let installer = FakePackageInstaller::new();
    let svc = TestHarness::builder()
        .releases(releases)
        .package_installer(installer)
        .pacman_cache_dir(cache.path())
        .data_dir(dir.path())
        .start()
        .await;
    wait_state_is(&svc, "update_available").await;

    svc.post("/api/self-update/install", &json!({ "version": "0.2.0-1" }))
        .await;
    wait_state_is(&svc, "installed").await;

    let files = rollback_files(dir.path());
    assert_eq!(files.len(), 2, "{files:?}");
    assert!(files.contains(&"version".to_owned()), "{files:?}");
    let cached = files.iter().find(|f| f.ends_with(".pkg.tar.zst")).unwrap();
    assert_eq!(cached, "dalinar-0.1.0-1-x86_64.pkg.tar.zst");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("self-update/rollback/version")).unwrap(),
        "0.1.0-1\n"
    );
    // The cached file is the package that was about to be replaced, not the
    // one just installed.
    let content =
        std::fs::read_to_string(dir.path().join("self-update/rollback").join(cached)).unwrap();
    assert_eq!(content, "package-bytes-0.1.0-1");
}

#[tokio::test]
async fn a_failed_install_still_caches_the_superseded_package() {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    fake_pacman_cache(cache.path(), "0.1.0-1");
    let releases = FakeReleases::new();
    releases.publish("0.2.0-1");
    let installer = FakePackageInstaller::new();
    installer.fail("authorization_dismissed", "cancelled");
    let svc = TestHarness::builder()
        .releases(releases)
        .package_installer(installer)
        .pacman_cache_dir(cache.path())
        .data_dir(dir.path())
        .start()
        .await;
    wait_state_is(&svc, "update_available").await;

    svc.post("/api/self-update/install", &json!({ "version": "0.2.0-1" }))
        .await;
    wait_state_is(&svc, "failed").await;

    // The downloads dir is still removed, as today...
    assert!(!dir.path().join("self-update/downloads").exists());
    // ...and the superseded package was still captured at update start.
    let files = rollback_files(dir.path());
    assert!(
        files.contains(&"dalinar-0.1.0-1-x86_64.pkg.tar.zst".to_owned()),
        "{files:?}"
    );
}

#[tokio::test]
async fn a_second_successful_update_replaces_the_cached_generation() {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    fake_pacman_cache(cache.path(), "0.1.0-1");
    fake_pacman_cache(cache.path(), "0.2.0-1");
    let releases = FakeReleases::new();
    releases.publish("0.2.0-1");
    let installer = FakePackageInstaller::new();
    let svc = TestHarness::builder()
        .releases(releases.clone())
        .package_installer(installer.clone())
        .pacman_cache_dir(cache.path())
        .data_dir(dir.path())
        .start()
        .await;
    wait_state_is(&svc, "update_available").await;
    svc.post("/api/self-update/install", &json!({ "version": "0.2.0-1" }))
        .await;
    wait_state_is(&svc, "installed").await;
    svc.shut_down().await;

    // The restart: the now-running version is 0.2.0-1.
    releases.publish("0.3.0-1");
    let svc2 = TestHarness::builder()
        .version("0.2.0-1")
        .releases(releases)
        .package_installer(installer)
        .pacman_cache_dir(cache.path())
        .data_dir(dir.path())
        .start()
        .await;
    wait_state_is(&svc2, "update_available").await;
    svc2.post("/api/self-update/install", &json!({ "version": "0.3.0-1" }))
        .await;
    wait_state_is(&svc2, "installed").await;

    let files = rollback_files(dir.path());
    assert_eq!(files.len(), 2, "{files:?}");
    assert!(
        files.contains(&"dalinar-0.2.0-1-x86_64.pkg.tar.zst".to_owned()),
        "{files:?}"
    );
    assert!(
        !files.contains(&"dalinar-0.1.0-1-x86_64.pkg.tar.zst".to_owned()),
        "{files:?}"
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("self-update/rollback/version")).unwrap(),
        "0.2.0-1\n"
    );
    svc2.shut_down().await;
}

#[tokio::test]
async fn a_missing_cached_package_does_not_block_the_update() {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap(); // empty: nothing cached
    let releases = FakeReleases::new();
    releases.publish("0.2.0-1");
    let installer = FakePackageInstaller::new();
    let svc = TestHarness::builder()
        .releases(releases)
        .package_installer(installer)
        .pacman_cache_dir(cache.path())
        .data_dir(dir.path())
        .start()
        .await;
    wait_state_is(&svc, "update_available").await;

    svc.post("/api/self-update/install", &json!({ "version": "0.2.0-1" }))
        .await;
    wait_state_is(&svc, "installed").await;
    // Nothing cached, and the update still went through.
    assert!(!dir.path().join("self-update/rollback").exists());
}

// ---------------------------- rollback route (self-update-rollback/03)

/// A rollback cache holding `version` (the superseded generation).
fn fake_rollback_cache(dir: &std::path::Path, version: &str) {
    let r = dir.join("self-update/rollback");
    std::fs::create_dir_all(&r).unwrap();
    std::fs::write(
        r.join(format!("dalinar-{version}-x86_64.pkg.tar.zst")),
        format!("package-bytes-{version}"),
    )
    .unwrap();
    std::fs::write(r.join("version"), format!("{version}\n")).unwrap();
}

#[tokio::test]
async fn the_rollback_route_refuses_a_non_host_peer() {
    let dir = tempfile::tempdir().unwrap();
    fake_rollback_cache(dir.path(), "0.1.0-1");
    let installer = FakePackageInstaller::new();
    let svc = TestHarness::builder()
        .package_installer(installer.clone())
        .version("0.2.0-1")
        .data_dir(dir.path())
        .start()
        .await;
    let password = "correct horse battery";
    let resp = svc
        .put("/api/access/password", &json!({ "password": password }))
        .await;
    assert!(resp.status().is_success());
    let resp = svc
        .put("/api/access/network", &json!({ "enabled": true }))
        .await;
    assert!(resp.status().is_success());
    let session = svc.remote().login(password).await;

    let resp = session
        .send(reqwest::Method::POST, "/api/self-update/rollback", None)
        .await;
    assert_eq!(resp.status().as_u16(), 403, "{resp:?}");
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["code"], "host_only", "{body:#}");
    assert_eq!(installer.rollback_calls(), 0);
}

#[tokio::test]
async fn the_rollback_route_refuses_when_the_cache_is_empty() {
    let dir = tempfile::tempdir().unwrap();
    let installer = FakePackageInstaller::new();
    let releases = FakeReleases::new();
    let svc = TestHarness::builder()
        .releases(releases.clone())
        .package_installer(installer.clone())
        .version("0.2.0-1")
        .data_dir(dir.path())
        .start()
        .await;

    let resp = svc.post("/api/self-update/rollback", &json!({})).await;
    assert_eq!(resp.status().as_u16(), 409, "{resp:?}");
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["code"], "no_rollback_available", "{body:#}");
    assert_eq!(installer.rollback_calls(), 0);
}

#[tokio::test]
async fn a_rollback_triggers_the_helper_and_reports_it() {
    let dir = tempfile::tempdir().unwrap();
    fake_rollback_cache(dir.path(), "0.1.0-1");
    let installer = FakePackageInstaller::new();
    let releases = FakeReleases::new();
    let svc = TestHarness::builder()
        .releases(releases.clone())
        .package_installer(installer.clone())
        .version("0.2.0-1")
        .data_dir(dir.path())
        .start()
        .await;

    let resp = svc.post("/api/self-update/rollback", &json!({})).await;
    assert_eq!(resp.status().as_u16(), 202, "{resp:?}");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(installer.rollback_calls(), 1);
}

#[tokio::test]
async fn rollback_reports_the_cached_generation_in_the_view() {
    let dir = tempfile::tempdir().unwrap();
    fake_rollback_cache(dir.path(), "0.1.0-1");
    let installer = FakePackageInstaller::new();
    let svc = TestHarness::builder()
        .package_installer(installer)
        .version("0.2.0-1")
        .data_dir(dir.path())
        .start()
        .await;

    let v: Value = svc.get_json("/api/self-update").await;
    assert_eq!(v["rollback_version"], "0.1.0-1", "{v:#}");
}

#[tokio::test]
async fn rollback_writes_a_resume_file_for_the_rolled_back_version() {
    let dir = tempfile::tempdir().unwrap();
    fake_rollback_cache(dir.path(), "0.1.0-1");
    let installer = FakePackageInstaller::new();
    let releases = FakeReleases::new();
    let svc = TestHarness::builder()
        .releases(releases.clone())
        .package_installer(installer.clone())
        .version("0.2.0-1")
        .data_dir(dir.path())
        .start()
        .await;

    svc.post("/api/self-update/rollback", &json!({})).await;
    // The rollback runs in the background; wait for resume.json to land.
    let text = loop {
        if let Ok(text) = std::fs::read_to_string(dir.path().join("self-update/resume.json")) {
            break text;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    let resume: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(resume["from_version"], "0.2.0-1", "{resume:#}");
    assert_eq!(resume["target_version"], "0.1.0-1", "{resume:#}");
}
