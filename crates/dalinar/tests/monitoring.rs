//! The monitoring dashboard's data: per-Device live readings from the
//! Device Probe, per-Instance tokens/sec and active requests scraped from
//! the manifest-declared Engine metrics endpoint, actual memory read back
//! from the container's processes on the Host, and the Footprint Estimate
//! beside it (or the honest absence of one). All through the public HTTP
//! interface with fake probes; every number is PUSHED on the
//! `instance_metrics` topic, never polled by the dashboard.

use std::time::Duration;

use dalinar::containers::ContainerRuntime;
use dalinar_testkit::fakes::container_runtime::FakeContainer;
use dalinar_testkit::fakes::devices::{GIB, fake_host, radeon_610m, rx9060xt};
use dalinar_testkit::fakes::engines::{FAKE_ENGINE_MANIFEST, fake_engine};
use dalinar_testkit::flows::{
    TINY_FILE, TINY_REPO, create_profile, download, install, start_instance, tiny_source,
    wait_state,
};
use dalinar_testkit::sse::EventStream;
use dalinar_testkit::{FakeContainerRuntime, FakeDeviceProbe, TestHarness};
use serde_json::{Value, json};

/// The fake Engine declares its metrics endpoint (as llama.cpp's manifest
/// does); this removes that declaration for the "Engine without metrics"
/// test. The section is last in fake-engine.toml.
fn fake_engine_without_metrics() -> dalinar::catalog::ManifestFile {
    let stripped = FAKE_ENGINE_MANIFEST
        .split("[launch.metrics]")
        .next()
        .expect("the fake manifest declares [launch.metrics]");
    dalinar::catalog::ManifestFile::new("fake-engine.toml", stripped)
}

struct Dash {
    svc: TestHarness,
    rt: FakeContainerRuntime,
    profile: Value,
}

impl Dash {
    fn profile_id(&self) -> &str {
        self.profile["id"].as_str().unwrap()
    }

    /// Start the Profile and wait until it is ready.
    async fn start_ready(&self, events: &mut EventStream) -> String {
        let i = start_instance(&self.svc, self.profile_id()).await;
        let id = i["id"].as_str().unwrap().to_owned();
        wait_state(events, &id, "ready").await;
        // `set_state` dedupes, so the one `instance_metrics` event that first
        // carries this Instance's row can be swallowed while waiting for
        // readiness — and a row set that then stays unchanged (an Engine with
        // no declared metrics endpoint and no container memory) never repeats
        // it, which made `wait_row` time out under load. Re-subscribe:
        // `subscribe()` replays current retained state, so the caller always
        // gets the pushed row on a stream it has not already drained.
        *events = self.svc.events().await;
        id
    }

    fn container(&self) -> FakeContainer {
        let mut all = self.rt.containers();
        assert_eq!(all.len(), 1, "{all:#?}");
        all.remove(0)
    }

    /// The metrics view as `GET /api/metrics` answers it now.
    async fn metrics(&self) -> Value {
        self.svc.get_json("/api/metrics").await
    }

    /// Wait until the pushed `instance_metrics` state has a row for `id`
    /// where `done` is true, and return that row.
    async fn wait_row(events: &mut EventStream, id: &str, done: impl Fn(&Value) -> bool) -> Value {
        loop {
            let view = events.next_of("instance_metrics").await;
            if let Some(row) = view["instances"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["instance_id"] == id)
                .cloned()
                && done(&row)
            {
                return row;
            }
        }
    }
}

/// Fake Engine installed, tiny Model downloaded, and a Profile on both
/// fake Devices. `metrics` chooses whether the manifest declares a metrics
/// endpoint.
async fn dash(rt: FakeContainerRuntime, probe: FakeDeviceProbe, with_metrics: bool) -> Dash {
    let manifest = if with_metrics {
        fake_engine()
    } else {
        fake_engine_without_metrics()
    };
    let svc = TestHarness::builder()
        .engine_manifest(manifest)
        .model_source(tiny_source())
        .container_runtime(rt.clone())
        .device_probe(probe.clone())
        .start()
        .await;
    install(&svc, "fake-engine", "vulkan").await;
    let model = download(&svc, TINY_REPO, TINY_FILE).await;
    let profile = create_profile(
        &svc,
        json!({
            "name": "tiny@fake",
            "engine_id": "fake-engine",
            "build_id": "vulkan",
            "model_id": model,
            "devices": ["0000:06:00.0"],
            "context_length": 4096,
        }),
    )
    .await;
    Dash { svc, rt, profile }
}

fn two_devices() -> FakeDeviceProbe {
    FakeDeviceProbe::new(fake_host(vec![rx9060xt(3), radeon_610m(0)]))
}

/// Criterion 2: tokens per second and active requests, live, for every
/// Instance — from the endpoint the manifest declares, never from
/// engine-specific code in the service.
#[tokio::test]
async fn token_rate_and_active_requests_arrive_live_from_the_declared_metrics_endpoint() {
    let rt = FakeContainerRuntime::new();
    let d = dash(rt.clone(), two_devices(), true).await;
    let mut events = d.svc.events().await;
    let id = d.start_ready(&mut events).await;

    rt.set_metrics(41.2, 2);
    let row = Dash::wait_row(&mut events, &id, |r| {
        r["decode_tokens_per_second"] != Value::Null
    })
    .await;
    assert_eq!(row["decode_tokens_per_second"].as_f64().unwrap(), 41.2);
    assert_eq!(row["active_requests"], 2);
    // The same numbers `GET /api/metrics` answers.
    let api = d.metrics().await;
    let row = api["instances"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["instance_id"] == id)
        .unwrap();
    assert_eq!(row["decode_tokens_per_second"].as_f64().unwrap(), 41.2);
    assert_eq!(row["active_requests"], 2);

    // …and they keep updating without restarting anything.
    rt.set_metrics(12.5, 0);
    let row = Dash::wait_row(&mut events, &id, |r| r["decode_tokens_per_second"] == 12.5).await;
    assert_eq!(row["active_requests"], 0);
}

/// An Engine whose manifest declares no metrics endpoint shows absence —
/// not zeros, not an error.
#[tokio::test]
async fn an_engine_without_a_declared_metrics_endpoint_shows_no_token_rate() {
    let rt = FakeContainerRuntime::new();
    let d = dash(rt.clone(), two_devices(), false).await;
    let mut events = d.svc.events().await;
    let id = d.start_ready(&mut events).await;

    // The row exists (the Instance is there, mapped to its Devices), but
    // its performance numbers are unknown.
    let row = Dash::wait_row(&mut events, &id, |_| true).await;
    assert_eq!(row["decode_tokens_per_second"], Value::Null);
    assert_eq!(row["active_requests"], Value::Null);
}

/// Criterion 3 (actual side): the memory an Instance really holds, read
/// from the Host through the container's processes — never a number the
/// service computed itself.
#[tokio::test]
async fn actual_memory_is_read_from_the_devices_through_the_container_processes() {
    let rt = FakeContainerRuntime::new();
    let probe = two_devices();
    let d = dash(rt.clone(), probe.clone(), true).await;
    let mut events = d.svc.events().await;
    let id = d.start_ready(&mut events).await;

    // Before anything is readable, the dashboard gets an honest absence.
    let row = Dash::wait_row(&mut events, &id, |r| {
        r["memory_actual_bytes"] == Value::Null
    })
    .await;
    assert_eq!(row["memory_actual_bytes"], Value::Null);

    // The engine's process holds 7 GiB on the discrete Device.
    let cid = d.container().id;
    let pids = rt.container_pids(&cid).await.unwrap();
    assert!(!pids.is_empty());
    probe.set_process_memory(pids[0], "0000:06:00.0", 7 * GIB);

    let row = Dash::wait_row(&mut events, &id, |r| {
        r["memory_actual_bytes"] != Value::Null
    })
    .await;
    assert_eq!(row["memory_actual_bytes"], 7 * GIB);
    assert_eq!(row["memory_by_device"]["0000:06:00.0"], 7 * GIB);
    assert_eq!(
        d.metrics().await["instances"][0]["memory_actual_bytes"],
        7 * GIB
    );
}

/// Criterion 3 (comparison side): the Footprint Estimate is published
/// beside the actual number so the dashboard can show both. It comes from
/// the real Footprint Estimator (STD-6: no test-only override), so it is
/// the same number the Launch Profile editor shows.
#[tokio::test]
async fn the_footprint_estimate_sits_beside_the_actual_memory() {
    let rt = FakeContainerRuntime::new();
    let probe = two_devices();
    let d = dash(rt.clone(), probe.clone(), true).await;
    let editor: Value = d
        .svc
        .get_json(&format!(
            "/api/launch-profiles/{}/footprint-estimate",
            d.profile_id()
        ))
        .await;
    let predicted: u64 = editor["devices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["vram_bytes"].as_u64().unwrap())
        .sum();
    assert!(predicted > 0, "{editor:#}");

    let mut events = d.svc.events().await;
    let id = d.start_ready(&mut events).await;
    let row = Dash::wait_row(&mut events, &id, |r| {
        r["memory_estimate_bytes"] != Value::Null
    })
    .await;
    assert_eq!(row["memory_estimate_bytes"], predicted);
    assert_eq!(row["memory_actual_bytes"], Value::Null, "no reading yet");

    // Actual and estimated both present side by side.
    let cid = d.container().id;
    let pids = rt.container_pids(&cid).await.unwrap();
    probe.set_process_memory(pids[0], "0000:06:00.0", 32 * GIB / 10);
    let row = Dash::wait_row(&mut events, &id, |r| {
        r["memory_actual_bytes"] != Value::Null
    })
    .await;
    assert_eq!(row["memory_actual_bytes"], 32 * GIB / 10);
    assert_eq!(row["memory_estimate_bytes"], predicted);
}

/// SPEC-B-12: the comparison is the estimate made when the Instance
/// started, per Device. Editing the Profile while it runs changes what the
/// *next* start would take, not what this Instance was started with.
#[tokio::test]
async fn the_estimate_is_the_one_made_at_start_per_device() {
    let rt = FakeContainerRuntime::new();
    let d = dash(rt.clone(), two_devices(), true).await;
    let mut events = d.svc.events().await;
    let id = d.start_ready(&mut events).await;
    let row = Dash::wait_row(&mut events, &id, |r| {
        r["memory_estimate_bytes"] != Value::Null
    })
    .await;
    let at_start = row["memory_estimate_bytes"].as_u64().unwrap();
    assert_eq!(
        row["memory_estimate_by_device"],
        json!({ "0000:06:00.0": at_start }),
        "{row:#}"
    );

    // A much longer context: the editor's estimate grows...
    let resp = d
        .svc
        .put(
            &format!("/api/launch-profiles/{}", d.profile_id()),
            &json!({ "context_length": 32768 }),
        )
        .await;
    assert_eq!(resp.status().as_u16(), 200);
    let editor: Value = d
        .svc
        .get_json(&format!(
            "/api/launch-profiles/{}/footprint-estimate",
            d.profile_id()
        ))
        .await;
    assert!(editor["devices"][0]["vram_bytes"].as_u64().unwrap() > at_start);
    // ...but the running Instance keeps the estimate it started with.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let now = d.metrics().await;
    assert_eq!(
        now["instances"][0]["memory_estimate_bytes"], at_start,
        "{now:#}"
    );
}

/// Criterion 4: the pushed data maps every Instance to its Devices
/// (several Devices are covered in `multiple_devices.rs`), joinable to the
/// `host` topic's Device ids.
#[tokio::test]
async fn each_instance_is_mapped_to_its_devices_primary_first() {
    let rt = FakeContainerRuntime::new();
    let d = dash(rt.clone(), two_devices(), true).await;
    let mut events = d.svc.events().await;
    let id = d.start_ready(&mut events).await;

    let instance: Value = d.svc.get_json(&format!("/api/instances/{id}")).await;
    let host: Value = d.svc.get_json("/api/host").await;
    let device_ids: Vec<&str> = host["devices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        instance["devices"],
        json!(["0000:06:00.0"]),
        "the Instance names its Devices, Primary first"
    );
    for id in instance["devices"].as_array().unwrap() {
        assert!(device_ids.contains(&id.as_str().unwrap()));
    }
    // And the metrics rows carry the per-Device actual memory split.
    let row = Dash::wait_row(&mut events, &id, |_| true).await;
    assert!(row["memory_by_device"].is_object());
}

/// Criterion 1: a Device sensor this Host cannot read arrives as absence
/// (never a plausible zero) so the dashboard can say "unavailable".
#[tokio::test]
async fn an_unreadable_device_sensor_is_absence_not_a_zero() {
    let probe = FakeDeviceProbe::new(fake_host(vec![rx9060xt(3), radeon_610m(0)]));
    let svc = TestHarness::builder()
        .device_probe(probe.clone())
        .start()
        .await;
    let host: Value = svc.get_json("/api/host").await;
    let integrated = host["devices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["kind"] == "integrated")
        .unwrap();
    // The fake Host has no power sensor for the integrated Device.
    assert_eq!(integrated["power_w"], Value::Null);
    // The discrete Device does have one, and shows it.
    let discrete = host["devices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["kind"] == "discrete")
        .unwrap();
    assert_eq!(discrete["power_w"], 27.0);

    // The live `host` topic pushes the same shape when readings change.
    let mut events = svc.events().await;
    events.next_of("host").await; // the retained state
    probe.update(|h| {
        let d = &mut h.devices[0];
        d.load_percent = Some(85);
        d.temperature_c = Some(49.0);
        d.power_w = Some(32.0);
    });
    let host = tokio::time::timeout(Duration::from_secs(5), events.next_of("host"))
        .await
        .expect("the Host pushes its new readings");
    let discrete = host["devices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["kind"] == "discrete")
        .unwrap();
    assert_eq!(discrete["load_percent"], 85);
    assert_eq!(discrete["temperature_c"], 49.0);
    assert_eq!(discrete["power_w"], 32.0);
}

/// SPEC-B-7: an Engine that counts generated tokens instead of reporting a
/// rate (vLLM's `vllm:generation_tokens_total`) declares the counter, and
/// the dashboard shows its rate per second between two scrapes. The first
/// scrape has nothing to compare with, so it's absence, never a zero.
#[tokio::test]
async fn a_declared_token_counter_becomes_a_tokens_per_second_rate() {
    let counting = dalinar_testkit::fakes::engines::fake_engine_with(|m| {
        m.replace(
            "tokens_per_second = \"fakeengine:predicted_tokens_seconds\"",
            "generated_tokens_counter = \"fakeengine:generation_tokens_total\"",
        )
    });
    let rt = FakeContainerRuntime::new();
    let svc = TestHarness::builder()
        .engine_manifest(counting)
        .model_source(tiny_source())
        .container_runtime(rt.clone())
        .device_probe(two_devices())
        .config(|c| c.metrics_poll_interval = Duration::from_millis(200))
        .start()
        .await;
    install(&svc, "fake-engine", "vulkan").await;
    let model = download(&svc, TINY_REPO, TINY_FILE).await;
    let profile = create_profile(
        &svc,
        json!({
            "name": "tiny@fake", "engine_id": "fake-engine", "build_id": "vulkan",
            "model_id": model, "devices": ["0000:06:00.0"], "context_length": 4096,
        }),
    )
    .await;
    let mut events = svc.events().await;
    let i = start_instance(&svc, profile["id"].as_str().unwrap()).await;
    let id = i["id"].as_str().unwrap().to_owned();
    wait_state(&mut events, &id, "ready").await;
    // The Engine generates 500 tokens a second from now on.
    rt.set_token_rate(500.0);
    let mut events = svc.events().await;
    let row = Dash::wait_row(&mut events, &id, |r| {
        r["decode_tokens_per_second"]
            .as_f64()
            .is_some_and(|v| v > 0.0)
    })
    .await;
    let rate = row["decode_tokens_per_second"].as_f64().unwrap();
    assert!(
        (350.0..=650.0).contains(&rate),
        "about 500 tokens/s, got {rate}: {row:#}"
    );
    assert_eq!(row["active_requests"], 0);
}

/// Encode and decode arrive as two separate labeled numbers, each `Option`.
#[tokio::test]
async fn encode_and_decode_tokens_per_second_arrive_as_two_separate_numbers() {
    let rt = FakeContainerRuntime::new();
    let d = dash(rt.clone(), two_devices(), true).await;
    let mut events = d.svc.events().await;
    let id = d.start_ready(&mut events).await;

    rt.set_metrics(41.2, 2);
    rt.set_encode_metrics(120.0);
    let row = Dash::wait_row(&mut events, &id, |r| {
        r["encode_tokens_per_second"] != Value::Null
    })
    .await;
    assert_eq!(row["decode_tokens_per_second"].as_f64().unwrap(), 41.2);
    assert_eq!(row["encode_tokens_per_second"].as_f64().unwrap(), 120.0);
}

/// An Engine manifest declaring only one gauge keeps the other side `null`.
#[tokio::test]
async fn a_manifest_declaring_only_one_gauge_reports_null_for_the_other_side() {
    let one = dalinar_testkit::fakes::engines::fake_engine_with(|m| {
        m.replace(
            "encode_tokens_per_second = \"fakeengine:prompt_tokens_seconds\"\n",
            "",
        )
    });
    let rt = FakeContainerRuntime::new();
    let svc = TestHarness::builder()
        .engine_manifest(one)
        .model_source(tiny_source())
        .container_runtime(rt.clone())
        .device_probe(two_devices())
        .start()
        .await;
    install(&svc, "fake-engine", "vulkan").await;
    let model = download(&svc, TINY_REPO, TINY_FILE).await;
    let profile = create_profile(
        &svc,
        json!({
            "name": "tiny@fake", "engine_id": "fake-engine", "build_id": "vulkan",
            "model_id": model, "devices": ["0000:06:00.0"], "context_length": 4096,
        }),
    )
    .await;
    let mut events = svc.events().await;
    let i = start_instance(&svc, profile["id"].as_str().unwrap()).await;
    let id = i["id"].as_str().unwrap().to_owned();
    wait_state(&mut events, &id, "ready").await;
    events = svc.events().await;
    rt.set_metrics(41.2, 2);
    rt.set_encode_metrics(120.0);
    let row = Dash::wait_row(&mut events, &id, |r| {
        r["decode_tokens_per_second"] != Value::Null
    })
    .await;
    assert_eq!(row["decode_tokens_per_second"].as_f64().unwrap(), 41.2);
    assert_eq!(row["encode_tokens_per_second"], Value::Null);
}

/// A manifest declaring neither gauge reports `null` for both sides.
#[tokio::test]
async fn a_manifest_declaring_neither_gauge_reports_null_for_both_sides() {
    let neither = dalinar_testkit::fakes::engines::fake_engine_with(|m| {
        m.replace(
            "tokens_per_second = \"fakeengine:predicted_tokens_seconds\"\n",
            "",
        )
        .replace(
            "encode_tokens_per_second = \"fakeengine:prompt_tokens_seconds\"\n",
            "",
        )
    });
    let rt = FakeContainerRuntime::new();
    let svc = TestHarness::builder()
        .engine_manifest(neither)
        .model_source(tiny_source())
        .container_runtime(rt.clone())
        .device_probe(two_devices())
        .start()
        .await;
    install(&svc, "fake-engine", "vulkan").await;
    let model = download(&svc, TINY_REPO, TINY_FILE).await;
    let profile = create_profile(
        &svc,
        json!({
            "name": "tiny@fake", "engine_id": "fake-engine", "build_id": "vulkan",
            "model_id": model, "devices": ["0000:06:00.0"], "context_length": 4096,
        }),
    )
    .await;
    let mut events = svc.events().await;
    let i = start_instance(&svc, profile["id"].as_str().unwrap()).await;
    let id = i["id"].as_str().unwrap().to_owned();
    wait_state(&mut events, &id, "ready").await;
    events = svc.events().await;
    rt.set_metrics(41.2, 2);
    rt.set_encode_metrics(120.0);
    let row = Dash::wait_row(&mut events, &id, |_r| true).await;
    assert_eq!(row["decode_tokens_per_second"], Value::Null);
    assert_eq!(row["encode_tokens_per_second"], Value::Null);
}
