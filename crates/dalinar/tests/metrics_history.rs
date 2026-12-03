//! ui-polish-07: the rolling throughput history. A per-Instance ring buffer
//! of encode/decode tokens/sec samples (sized from `metrics_poll_interval`
//! to hold ~10 minutes), kept live by `monitoring::task`, seeded on Dashboard
//! load by `GET /api/instances/{id}/metrics-history`, and dropped when the
//! Instance is dismissed.

use std::time::Duration;

use dalinar_testkit::fakes::devices::{fake_host, radeon_610m, rx9060xt};
use dalinar_testkit::flows::{
    TINY_FILE, TINY_REPO, create_profile, download, install, start_instance, tiny_source,
    wait_state,
};
use dalinar_testkit::{FakeContainerRuntime, FakeDeviceProbe, TestHarness};
use serde_json::{Value, json};

fn two_devices() -> FakeDeviceProbe {
    FakeDeviceProbe::new(fake_host(vec![rx9060xt(3), radeon_610m(0)]))
}

async fn dash(svc: &TestHarness, rt: &FakeContainerRuntime) -> (String, String) {
    let profile = create_profile(
        svc,
        json!({
            "name": "tiny@fake",
            "engine_id": "fake-engine",
            "build_id": "vulkan",
            "model_id": download(svc, TINY_REPO, TINY_FILE).await,
            "devices": ["0000:06:00.0"],
            "context_length": 4096,
        }),
    )
    .await;
    let mut events = svc.events().await;
    let i = start_instance(svc, profile["id"].as_str().unwrap()).await;
    let id = i["id"].as_str().unwrap().to_owned();
    wait_state(&mut events, &id, "ready").await;
    let _ = rt;
    (id, profile["id"].as_str().unwrap().to_owned())
}

#[tokio::test]
async fn the_history_endpoint_returns_samples_in_order_after_live_ticks() {
    let rt = FakeContainerRuntime::new();
    let svc = TestHarness::builder()
        .fake_engine()
        .model_source(tiny_source())
        .container_runtime(rt.clone())
        .device_probe(two_devices())
        .config(|c| c.metrics_poll_interval = Duration::from_millis(50))
        .start()
        .await;
    install(&svc, "fake-engine", "vulkan").await;
    let (id, _profile_id) = dash(&svc, &rt).await;

    // Give the monitor a few ticks to land samples.
    rt.set_metrics(41.2, 2);
    rt.set_encode_metrics(120.0);
    tokio::time::sleep(Duration::from_millis(400)).await;

    let history: Value = svc
        .get_json(&format!("/api/instances/{id}/metrics-history"))
        .await;
    assert_eq!(history["instance_id"], id);
    let samples = history["samples"].as_array().unwrap();
    assert!(
        samples.len() >= 2,
        "expected at least a couple of samples: {history:#}"
    );
    // In order (oldest first) and present.
    let mut last_t = 0;
    for s in samples {
        let t = s["t"].as_u64().unwrap();
        assert!(t >= last_t, "samples are not in order: {history:#}");
        last_t = t;
    }
    // The fake Engine declares both gauges, so both sides report values.
    let last = samples.last().unwrap();
    assert!(
        last["encode"].as_f64().is_some_and(|v| v > 0.0),
        "last sample lacks encode: {last:#}"
    );
    assert!(
        last["decode"].as_f64().is_some_and(|v| v > 0.0),
        "last sample lacks decode: {last:#}"
    );
    // ~10 minutes of 50 ms samples is 12000 samples; the ring must not exceed
    // its configured capacity (600 s / 0.05 s = 12000).
    let capacity = 12000usize;
    assert!(samples.len() <= capacity, "{} samples", samples.len());
}

#[tokio::test]
async fn the_history_is_absent_for_a_dismissed_instance() {
    let rt = FakeContainerRuntime::new();
    let svc = TestHarness::builder()
        .fake_engine()
        .model_source(tiny_source())
        .container_runtime(rt.clone())
        .device_probe(two_devices())
        .config(|c| c.metrics_poll_interval = Duration::from_millis(50))
        .start()
        .await;
    install(&svc, "fake-engine", "vulkan").await;
    let (id, _profile_id) = dash(&svc, &rt).await;

    // Stop it, then dismiss it.
    svc.post(&format!("/api/instances/{id}/stop"), &json!({}))
        .await;
    let mut events = svc.events().await;
    wait_state(&mut events, &id, "stopped").await;
    let resp = svc.delete(&format!("/api/instances/{id}")).await;
    assert_eq!(resp.status().as_u16(), 204, "dismiss failed");

    let resp = svc
        .get(&format!("/api/instances/{id}/metrics-history"))
        .await;
    assert_eq!(resp.status().as_u16(), 404);
    let body: Value = serde_json::from_str(&resp.text().await.unwrap()).unwrap();
    assert_eq!(body["error"]["code"], "instance_not_found", "{body:#}");
}

#[tokio::test]
async fn the_route_answers_404_for_an_unknown_instance() {
    let rt = FakeContainerRuntime::new();
    let svc = TestHarness::builder()
        .fake_engine()
        .model_source(tiny_source())
        .container_runtime(rt.clone())
        .device_probe(two_devices())
        .start()
        .await;
    install(&svc, "fake-engine", "vulkan").await;

    let resp = svc.get("/api/instances/no-such-id/metrics-history").await;
    assert_eq!(resp.status().as_u16(), 404);
    let body: Value = serde_json::from_str(&resp.text().await.unwrap()).unwrap();
    assert_eq!(body["error"]["code"], "instance_not_found", "{body:#}");
}
