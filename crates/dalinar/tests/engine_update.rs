//! Ticket 15: Engine update and rollback.
//!
//! The Catalog pins a Build's version. When the pin moves, the Engines page
//! indicates an update; one click installs the new version and keeps the
//! previous one for one-click rollback. A running Instance keeps its version
//! until it restarts.

use dalinar::catalog::ManifestFile;
use dalinar_testkit::fakes::container_runtime::FakeImage;
use dalinar_testkit::fakes::devices::{fake_host, r9700};
use dalinar_testkit::fakes::engines::fake_engine_with;
use dalinar_testkit::flows::{
    TINY_FILE, TINY_REPO, create_profile, download, install, instance_in, start_instance,
    tiny_source, wait_state,
};
use dalinar_testkit::{FakeContainerRuntime, FakeDeviceProbe, TestHarness};
use serde_json::{Value, json};
use std::time::Duration;

const ENGINE: &str = "fake-engine";
const BUILD: &str = "vulkan";
const OLD_IMAGE: &str = "localhost/dalinar-fake-engine:0.1.0-vulkan";
const NEW_VERSION: &str = "0.2.0";
const NEW_IMAGE: &str = "localhost/dalinar-fake-engine:0.2.0-vulkan";
const UPDATE: &str = "/api/engines/fake-engine/builds/vulkan/update";
const ROLLBACK: &str = "/api/engines/fake-engine/builds/vulkan/rollback";

/// The fake Engine pinned to 0.2.0, with its image in the registry.
fn pinned(rt: &FakeContainerRuntime) -> ManifestFile {
    rt.publish(
        NEW_IMAGE,
        FakeImage::new("fake-engine-0.2.0", 314_572_800).with_digest("fake-sha256-1111111111"),
    );
    fake_engine_with(|m| {
        m.replace("version = \"0.1.0\"", "version = \"0.2.0\"")
            .replace(OLD_IMAGE, NEW_IMAGE)
    })
}

/// The install state for the fake Engine's Build.
fn install_state(engines: &Value) -> &Value {
    engines["engines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["id"] == json!(ENGINE))
        .unwrap()
        .get("builds")
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["id"] == json!(BUILD))
        .unwrap()
        .get("install")
        .unwrap()
}

/// Restart the service on the same data dir, with `manifest` in the Catalog.
async fn restart(
    svc: TestHarness,
    rt: &FakeContainerRuntime,
    dir: &std::path::Path,
    manifest: &ManifestFile,
) -> TestHarness {
    svc.stop().await;
    TestHarness::builder()
        .container_runtime(rt.clone())
        .engine_manifest(manifest.clone())
        .model_source(tiny_source())
        .data_dir(dir)
        .start()
        .await
}

/// Poll `GET /api/engines` until the Build is `installed` again.
async fn wait_installed(svc: &TestHarness) -> Value {
    let mut engines = Value::Null;
    for _ in 0..200 {
        engines = svc.get_json::<Value>("/api/engines").await;
        if install_state(&engines)["state"] == json!("installed") {
            return engines;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the update never finished: {engines}");
}

#[tokio::test]
async fn an_update_is_indicated_and_one_click_installs_the_new_version() {
    let dir = tempfile::TempDir::new().unwrap();
    let rt = FakeContainerRuntime::new();
    let svc = TestHarness::builder()
        .container_runtime(rt.clone())
        .fake_engine()
        .data_dir(dir.path())
        .start()
        .await;
    install(&svc, ENGINE, BUILD).await;

    // Nothing newer is pinned, so nothing is indicated.
    let engines = svc.get_json::<Value>("/api/engines").await;
    let v = install_state(&engines);
    assert_eq!(v["update_available"], json!(false));
    assert_eq!(v["available_version"], Value::Null);
    assert_eq!(v["previous_version"], Value::Null);

    // The Catalog pins 0.2.0.
    let manifest = pinned(&rt);
    let svc = restart(svc, &rt, dir.path(), &manifest).await;

    let engines = svc.get_json::<Value>("/api/engines").await;
    let v = install_state(&engines);
    assert_eq!(v["update_available"], json!(true));
    assert_eq!(v["available_version"], json!(NEW_VERSION));

    // One click: 0.2.0 is installed and 0.1.0 stays for rollback.
    let reply = svc.post_json::<Value>(UPDATE, &json!({})).await;
    assert_eq!(reply["install"]["state"], json!("installing"));
    let engines = wait_installed(&svc).await;
    let v = install_state(&engines);
    assert_eq!(v["version"], json!(NEW_VERSION));
    assert_eq!(v["update_available"], json!(false));
    assert_eq!(v["previous_version"], json!("0.1.0"));
    assert_eq!(v["versions"].as_array().unwrap().len(), 2);
    assert!(rt.local_images().contains(&OLD_IMAGE.to_owned()));
    assert!(rt.local_images().contains(&NEW_IMAGE.to_owned()));
}

#[tokio::test]
async fn one_click_rollback_switches_back_to_the_previous_version() {
    let dir = tempfile::TempDir::new().unwrap();
    let rt = FakeContainerRuntime::new();
    let svc = TestHarness::builder()
        .container_runtime(rt.clone())
        .fake_engine()
        .data_dir(dir.path())
        .start()
        .await;
    install(&svc, ENGINE, BUILD).await;

    // Nothing newer is pinned, and nothing older is kept: both are refused.
    let refusal = svc.post(UPDATE, &json!({})).await;
    assert_eq!(refusal.status(), 409);
    assert_eq!(
        refusal.json::<Value>().await.unwrap()["error"]["code"],
        json!("update_not_available")
    );
    let refusal = svc.post(ROLLBACK, &json!({})).await;
    assert_eq!(refusal.status(), 409);
    assert_eq!(
        refusal.json::<Value>().await.unwrap()["error"]["code"],
        json!("rollback_not_available")
    );

    // Update to 0.2.0, which keeps 0.1.0.
    let manifest = pinned(&rt);
    let svc = restart(svc, &rt, dir.path(), &manifest).await;
    svc.post_json::<Value>(UPDATE, &json!({})).await;
    wait_installed(&svc).await;

    // One click: the kept version becomes the one Instances launch from,
    // and the version just installed becomes the one to roll back to.
    let reply = svc.post_json::<Value>(ROLLBACK, &json!({})).await;
    assert_eq!(reply["install"]["state"], json!("installed"));
    assert_eq!(reply["install"]["version"], json!("0.1.0"));

    let engines = svc.get_json::<Value>("/api/engines").await;
    let v = install_state(&engines);
    assert_eq!(v["version"], json!("0.1.0"));
    assert_eq!(v["previous_version"], json!(NEW_VERSION));
    assert_eq!(v["versions"][0]["version"], json!("0.1.0"));
    assert_eq!(v["versions"][0]["active"], json!(true));
    assert_eq!(v["versions"][1]["version"], json!(NEW_VERSION));
    assert_eq!(v["versions"][1]["active"], json!(false));
    // The Catalog still pins 0.2.0, so the update is indicated again.
    assert_eq!(v["update_available"], json!(true));
    assert_eq!(v["available_version"], json!(NEW_VERSION));
    assert!(rt.local_images().contains(&OLD_IMAGE.to_owned()));
    assert!(rt.local_images().contains(&NEW_IMAGE.to_owned()));

    // The choice survives a restart of the service.
    let svc = restart(svc, &rt, dir.path(), &manifest).await;
    let engines = svc.get_json::<Value>("/api/engines").await;
    let v = install_state(&engines);
    assert_eq!(v["version"], json!("0.1.0"));
    assert_eq!(v["previous_version"], json!(NEW_VERSION));

    // Updating forward again must not leave two records of the same version.
    svc.post_json::<Value>(UPDATE, &json!({})).await;
    let engines = wait_installed(&svc).await;
    let v = install_state(&engines);
    assert_eq!(v["version"], json!(NEW_VERSION));
    assert_eq!(v["previous_version"], json!("0.1.0"));
    assert_eq!(v["versions"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn a_running_instance_keeps_its_version_until_it_restarts() {
    let dir = tempfile::TempDir::new().unwrap();
    let rt = FakeContainerRuntime::new();
    let probe = FakeDeviceProbe::new(fake_host(vec![r9700(0)]));
    let svc = TestHarness::builder()
        .container_runtime(rt.clone())
        .fake_engine()
        .model_source(tiny_source())
        .device_probe(probe.clone())
        .data_dir(dir.path())
        .start()
        .await;
    install(&svc, ENGINE, BUILD).await;
    svc.stop().await;

    // The Catalog now pins 0.2.0 while 0.1.0 is what is installed.
    let svc = TestHarness::builder()
        .container_runtime(rt.clone())
        .engine_manifest(pinned(&rt))
        .model_source(tiny_source())
        .device_probe(probe)
        .data_dir(dir.path())
        .start()
        .await;

    let model = download(&svc, TINY_REPO, TINY_FILE).await;
    let profile = create_profile(
        &svc,
        json!({
            "name": "tiny@fake",
            "engine_id": ENGINE,
            "build_id": BUILD,
            "model_id": model,
            "devices": ["0000:03:00.0"],
            "context_length": 8192,
        }),
    )
    .await;
    let profile_id = profile["id"].as_str().unwrap().to_owned();
    let mut events = svc.events().await;
    let instance = start_instance(&svc, &profile_id).await;
    let id = instance["id"].as_str().unwrap().to_owned();
    let ready = wait_state(&mut events, &id, "ready").await;
    assert_eq!(ready["build_version"], json!("0.1.0"));

    // One click updates the Build while the Instance runs.
    svc.post_json::<Value>(UPDATE, &json!({})).await;
    let engines = wait_installed(&svc).await;
    assert_eq!(install_state(&engines)["version"], json!(NEW_VERSION));

    // The running Instance is untouched: same version, same image.
    let instances = svc.get_json::<Value>("/api/instances").await;
    let running = instance_in(&instances, &id).expect("the Instance is listed");
    assert_eq!(running["state"], json!("ready"));
    assert_eq!(running["build_version"], json!("0.1.0"));
    assert_eq!(rt.running_containers()[0].spec.image, OLD_IMAGE);

    // It picks the new version up when it restarts.
    svc.post(&format!("/api/instances/{id}/stop"), &json!({}))
        .await;
    wait_state(&mut events, &id, "stopped").await;
    let again = start_instance(&svc, &profile_id).await;
    let id = again["id"].as_str().unwrap().to_owned();
    let ready = wait_state(&mut events, &id, "ready").await;
    assert_eq!(ready["build_version"], json!(NEW_VERSION));
    assert_eq!(rt.running_containers()[0].spec.image, NEW_IMAGE);
}
