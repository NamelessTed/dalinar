//! The shell's service seam: read Instances, Kill All — through the public
//! HTTP interface, exactly as the tray does.

use std::time::Duration;

use dalinar_shell::service::{Instances, fetch_instances, kill_all};
use dalinar_testkit::fakes::devices::{fake_host, rx9060xt};
use dalinar_testkit::flows::{
    TINY_FILE, TINY_REPO, create_profile, download, install, start_instance, tiny_source,
    wait_state,
};
use dalinar_testkit::{FakeDeviceProbe, TestHarness};
use serde_json::json;

#[tokio::test]
async fn kill_all_from_the_tray_stops_every_running_instance() {
    let device = rx9060xt(0);
    let svc = TestHarness::builder()
        .fake_engine()
        .model_source(tiny_source())
        .device_probe(FakeDeviceProbe::new(fake_host(vec![device.clone()])))
        .start()
        .await;
    install(&svc, "fake-engine", "vulkan").await;
    let model = download(&svc, TINY_REPO, TINY_FILE).await;
    let profile = create_profile(
        &svc,
        json!({
            "name": "Aria",
            "engine_id": "fake-engine",
            "build_id": "vulkan",
            "model_id": model,
            "devices": [device.id],
            "context_length": 4096,
        }),
    )
    .await;
    let instance = start_instance(&svc, profile["id"].as_str().unwrap()).await;
    let id = instance["id"].as_str().unwrap().to_owned();
    let mut events = svc.events().await;
    wait_state(&mut events, &id, "ready").await;

    let base = svc.base_url().to_owned();
    let list = fetch_instances(&base).await.unwrap();
    assert_eq!(list["instances"][0]["name"], "Aria");

    kill_all(&base).await.unwrap();
    let stopped = wait_state(&mut events, &id, "stopped").await;
    assert_eq!(stopped["state"], "stopped");
}

/// The tray's live feed: the `instances` stream, not a polling loop.
#[tokio::test]
async fn the_tray_stream_sees_instances_start_and_stop() {
    let device = rx9060xt(0);
    let svc = TestHarness::builder()
        .fake_engine()
        .model_source(tiny_source())
        .device_probe(FakeDeviceProbe::new(fake_host(vec![device.clone()])))
        .start()
        .await;
    install(&svc, "fake-engine", "vulkan").await;
    let model = download(&svc, TINY_REPO, TINY_FILE).await;
    let profile = create_profile(
        &svc,
        json!({
            "name": "Aria",
            "engine_id": "fake-engine",
            "build_id": "vulkan",
            "model_id": model,
            "devices": [device.id],
            "context_length": 4096,
        }),
    )
    .await;
    let instance = start_instance(&svc, profile["id"].as_str().unwrap()).await;
    let id = instance["id"].as_str().unwrap().to_owned();
    let mut events = svc.events().await;
    wait_state(&mut events, &id, "ready").await;

    let base = svc.base_url().to_owned();
    let mut feed = Instances::open(&base).await.unwrap();
    // Connecting replays the retained state: the running Instance is there.
    let first = tokio::time::timeout(Duration::from_secs(5), feed.next_instances())
        .await
        .expect("no `instances` payload on connect")
        .expect("stream ended");
    assert_eq!(first["instances"][0]["name"], "Aria");
    assert_eq!(first["instances"][0]["state"], "ready");

    kill_all(&base).await.unwrap();
    // The stream carries the change without the shell asking again.
    let mut payload = first;
    for _ in 0..10 {
        payload = tokio::time::timeout(Duration::from_secs(5), feed.next_instances())
            .await
            .expect("no `instances` payload after kill-all")
            .expect("stream ended");
        if payload["instances"][0]["state"] == "stopped" {
            break;
        }
    }
    assert_eq!(payload["instances"][0]["state"], "stopped", "{payload}");
}
