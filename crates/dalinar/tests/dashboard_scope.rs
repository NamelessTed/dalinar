//! The Dashboard's Instances scope filter and Device metric display
//! (ticket ui-polish/01): the Instances table shows every active Instance
//! plus at most the single most-recently-stopped Instance (globally, across
//! all Launch Profiles); crashed/failed Instances never appear; and Device
//! cards render Load/Temp/Power as separate labeled values.
//!
//! The filter is exercised against the actual dashboard JS
//! (`ui/js/dashboard/scope.js`) via Node, on the real `GET /api/instances`
//! payload from a seeded service — never against an imagined shape.

use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use dalinar::containers::ContainerExit;
use dalinar_testkit::fakes::container_runtime::FakeContainer;
use dalinar_testkit::fakes::devices::{fake_host, r9700};
use dalinar_testkit::flows::{
    TINY_FILE, TINY_REPO, create_profile, download, install, start_instance, tiny_source,
    wait_state,
};
use dalinar_testkit::{FakeContainerRuntime, FakeDeviceProbe, TestHarness, TestHarnessBuilder};
use serde_json::{Value, json};

const CRASH: ContainerExit = ContainerExit {
    code: 1,
    oom_killed: false,
};

fn builder(rt: &FakeContainerRuntime) -> TestHarnessBuilder {
    TestHarness::builder()
        .fake_engine()
        .model_source(tiny_source())
        .container_runtime(rt.clone())
        .device_probe(FakeDeviceProbe::new(fake_host(vec![r9700(0), r9700(1)])))
        .config(|c| c.instance_restart_delays = vec![Duration::from_millis(10)])
}

async fn seed(
    svc: &TestHarness,
    rt: &FakeContainerRuntime,
) -> (String, String, String, String, String, String) {
    install(svc, "fake-engine", "vulkan").await;
    let model = download(svc, TINY_REPO, TINY_FILE).await;

    // two stopped Instances: two different Profiles (the list keeps at
    // most one Instance per Profile).
    let recycle_a = create_profile(
        svc,
        json!({
            "name": "recycle-a",
            "engine_id": "fake-engine",
            "build_id": "vulkan",
            "model_id": model,
            "devices": ["0000:03:00.0"],
            "context_length": 8192,
        }),
    )
    .await;
    let recycle_a_id = recycle_a["id"].as_str().unwrap().to_owned();

    // stopped instance #1
    let i1 = start_instance(svc, &recycle_a_id).await;
    let mut events_fresh = svc.events().await;
    wait_state(&mut events_fresh, i1["id"].as_str().unwrap(), "ready").await;
    svc.post(
        &format!("/api/instances/{}/stop", i1["id"].as_str().unwrap()),
        &json!({}),
    )
    .await;
    let mut events_fresh = svc.events().await;
    wait_state(&mut events_fresh, i1["id"].as_str().unwrap(), "stopped").await;
    let i1_id = i1["id"].as_str().unwrap().to_owned();

    // Stops are recorded in whole seconds; give them distinct timestamps.
    tokio::time::sleep(Duration::from_millis(1100)).await;

    // stopped instance #2 (the newest stopped one)
    let recycle_b = create_profile(
        svc,
        json!({
            "name": "recycle-b",
            "engine_id": "fake-engine",
            "build_id": "vulkan",
            "model_id": model,
            "devices": ["0000:03:00.0"],
            "context_length": 8192,
        }),
    )
    .await;
    let recycle_b_id = recycle_b["id"].as_str().unwrap().to_owned();
    let i2 = start_instance(svc, &recycle_b_id).await;
    let mut events = svc.events().await;
    wait_state(&mut events, i2["id"].as_str().unwrap(), "ready").await;
    svc.post(
        &format!("/api/instances/{}/stop", i2["id"].as_str().unwrap()),
        &json!({}),
    )
    .await;
    let mut events = svc.events().await;
    wait_state(&mut events, i2["id"].as_str().unwrap(), "stopped").await;
    let i2_id = i2["id"].as_str().unwrap().to_owned();

    // crashed Instance: manual Profile, ready, then the container dies.
    let crashy = create_profile(
        svc,
        json!({
            "name": "crashy",
            "engine_id": "fake-engine",
            "build_id": "vulkan",
            "model_id": model,
            "devices": ["0000:03:00.0"],
            "context_length": 8192,
        }),
    )
    .await;
    let crashy_id = crashy["id"].as_str().unwrap().to_owned();
    let i3 = start_instance(svc, &crashy_id).await;
    let mut events = svc.events().await;
    wait_state(&mut events, i3["id"].as_str().unwrap(), "ready").await;
    let container: FakeContainer = rt
        .running_containers()
        .into_iter()
        .find(|c| {
            c.spec.labels.get("dalinar.instance").map(String::as_str)
                == Some(i3["id"].as_str().unwrap())
        })
        .expect("crashed Instance's container is running");
    rt.crash(&container.id, CRASH);
    let mut events = svc.events().await;
    wait_state(&mut events, i3["id"].as_str().unwrap(), "crashed").await;
    let i3_id = i3["id"].as_str().unwrap().to_owned();

    // live Instance: active, stays ready.
    let live = create_profile(
        svc,
        json!({
            "name": "live",
            "engine_id": "fake-engine",
            "build_id": "vulkan",
            "model_id": model,
            "devices": ["0000:04:00.0"],
            "context_length": 8192,
        }),
    )
    .await;
    let live_id = live["id"].as_str().unwrap().to_owned();
    let i5 = start_instance(svc, &live_id).await;
    let mut events = svc.events().await;
    wait_state(&mut events, i5["id"].as_str().unwrap(), "ready").await;
    let i5_id = i5["id"].as_str().unwrap().to_owned();

    // a second live Instance (same slot as the crashed one: it is freed), so
    // the filter keeps every active Instance, not just one.
    let live_b = create_profile(
        svc,
        json!({
            "name": "live-b",
            "engine_id": "fake-engine",
            "build_id": "vulkan",
            "model_id": model,
            "devices": ["0000:03:00.0"],
            "context_length": 8192,
        }),
    )
    .await;
    let live_b_id = live_b["id"].as_str().unwrap().to_owned();
    let i6 = start_instance(svc, &live_b_id).await;
    let mut events = svc.events().await;
    wait_state(&mut events, i6["id"].as_str().unwrap(), "ready").await;
    let i6_id = i6["id"].as_str().unwrap().to_owned();

    // failed Instance: autostart Profile, every start crashes.
    let failing = create_profile(
        svc,
        json!({
            "name": "failing",
            "engine_id": "fake-engine",
            "build_id": "vulkan",
            "model_id": model,
            "devices": ["0000:03:00.0"],
            "context_length": 8192,
            "autostart": true,
        }),
    )
    .await;
    let failing_id = failing["id"].as_str().unwrap().to_owned();
    rt.crash_on_start(CRASH);
    let i4 = start_instance(svc, &failing_id).await;
    let mut events = svc.events().await;
    wait_state(&mut events, i4["id"].as_str().unwrap(), "failed").await;
    let i4_id = i4["id"].as_str().unwrap().to_owned();

    (i1_id, i2_id, i3_id, i4_id, i5_id, i6_id)
}

/// Poll `GET /api/metrics` until every row belongs to `live` — the monitor
/// only re-reads state every `metrics_poll_interval` (default 2s), so the
/// first read can still carry a stale row for an Instance that just failed.
async fn wait_for_metrics(svc: &TestHarness, live: &[&str]) -> Value {
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        let metrics: Value = svc.get_json("/api/metrics").await;
        let rows = metrics["instances"].as_array().cloned().unwrap_or_default();
        if !rows.is_empty()
            && rows
                .iter()
                .all(|r| live.iter().any(|id| r["instance_id"] == *id))
        {
            return metrics;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "metrics never settled: {metrics:#}"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// The Node driver: prints the ids `scope.js`'s `dashboardInstances` picks
/// out of the given `GET /api/instances` JSON, one per line.
fn write_driver(tmp: &Path) -> std::path::PathBuf {
    let driver = tmp.join("scope-driver.mjs");
    let scope = Path::new(env!("CARGO_MANIFEST_DIR")).join("ui/js/dashboard/scope.js");
    let scope_str = scope.to_str().unwrap();
    fs::write(
        &driver,
        format!(
            r#"
import {{ dashboardInstances }} from "{scope_str}";
import {{ readFile }} from "node:fs/promises";
const view = JSON.parse(await readFile(process.argv[2], "utf8"));
console.log(dashboardInstances(view.instances ?? view).map((i) => i.id).join("\n"));
"#
        ),
    )
    .unwrap();
    driver
}

fn node_available() -> bool {
    Command::new("node").arg("--version").output().is_ok()
}

#[tokio::test]
async fn the_dashboard_scope_filter_keeps_active_and_the_newest_stopped() {
    let rt = FakeContainerRuntime::new();
    let svc = builder(&rt).start().await;
    let (i1, i2, i3, i4, i5, i6) = seed(&svc, &rt).await;

    // The service answers all five states, so the filter has something to work with.
    let view: Value = svc.get_json("/api/instances").await;
    let list = view["instances"].as_array().unwrap();
    assert_eq!(list.len(), 6, "{view:#}");
    let state = |id: &str| {
        list.iter().find(|i| i["id"] == id).unwrap()["state"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    assert_eq!(state(&i1), "stopped");
    assert_eq!(state(&i2), "stopped");
    assert_eq!(state(&i3), "crashed");
    assert_eq!(state(&i4), "failed");
    assert_eq!(state(&i5), "ready");
    assert_eq!(state(&i6), "ready");
    assert!(
        list.iter().find(|i| i["id"] == i1).unwrap()["ended_at"].is_u64()
            || list.iter().find(|i| i["id"] == i1).unwrap()["ended_at"].is_i64()
    );

    // The Dashboard's filter (the actual JS the served page loads), fed the
    // real payload, keeps exactly the active Instance and the newest stopped one.
    if !node_available() {
        eprintln!("node not found; skipping the filter check");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let json_file = tmp.path().join("instances.json");
    fs::write(&json_file, serde_json::to_string(&view).unwrap()).unwrap();
    let driver = write_driver(tmp.path());
    let out = Command::new("node")
        .arg(&driver)
        .arg(&json_file)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "node driver failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let ids: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| l.trim().to_owned())
        .filter(|l| !l.is_empty())
        .collect();
    assert_eq!(ids, vec![i5.clone(), i6.clone(), i2.clone()], "{view:#}");

    // /api/metrics answers the active Instance only, once the monitor has
    // re-read the state past the failing Instance's restart sequence.
    let metrics = wait_for_metrics(&svc, &[&i5, &i6]).await;
    let rows = metrics["instances"].as_array().unwrap();
    assert!(
        !rows.is_empty()
            && rows
                .iter()
                .all(|r| r["instance_id"] == i5 || r["instance_id"] == i6),
        "{metrics:#}"
    );

    svc.stop().await;
}

/// The Dashboard's Device cards render Load/Temp/Power as three separate
/// label+value pairs — not one combined "Load · temp · power" label.
#[tokio::test]
async fn the_dashboard_device_cards_label_each_sensor() {
    let svc = TestHarness::start().await;
    let (status, _, js) = {
        let resp = svc.get("/js/dashboard/devices.js").await;
        assert_eq!(resp.status().as_u16(), 200);
        (
            resp.status().as_u16(),
            String::new(),
            resp.text().await.unwrap(),
        )
    };
    assert_eq!(status, 200);
    assert!(
        js.contains("\"Load\"") && js.contains("\"Temp\"") && js.contains("\"Power\""),
        "device cards must label Load, Temp and Power separately:\n{js}"
    );
    assert!(
        !js.contains("Load · temp · power"),
        "the combined label is gone"
    );

    // Same for the Dashboard's Instances table source: it must apply the
    // scope filter, not the retired active-or-crashed rule.
    let resp = svc.get("/js/dashboard/instances.js").await;
    assert_eq!(resp.status().as_u16(), 200);
    let js = resp.text().await.unwrap();
    assert!(
        js.contains("dashboardInstances"),
        "the Instances table must import the scope filter:\n{js}"
    );
    for forbidden in ["\"crashed\"", "\"failed\""] {
        assert!(
            !js.contains(forbidden),
            "the Instances table must not render {forbidden} rows:\n{js}"
        );
    }
}
