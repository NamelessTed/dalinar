//! Instance dismiss (ticket ui-polish/03): DELETE /api/instances/{id} removes
//! a non-active (stopped/crashed/failed) Instance from the Supervisor's
//! in-memory list — log included — and refuses (409) on an active Instance.
//! A dismissed Instance cannot be brought back; starting its Profile again
//! creates a brand-new Instance.

use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use dalinar_testkit::fakes::devices::{fake_host, r9700};
use dalinar_testkit::flows::{
    TINY_FILE, TINY_REPO, create_profile, download, install, start_instance, tiny_source,
    wait_state,
};
use dalinar_testkit::{FakeContainerRuntime, FakeDeviceProbe, TestHarness, TestHarnessBuilder};
use serde_json::{Value, json};

fn builder(rt: &FakeContainerRuntime) -> TestHarnessBuilder {
    TestHarness::builder()
        .fake_engine()
        .model_source(tiny_source())
        .container_runtime(rt.clone())
        .device_probe(FakeDeviceProbe::new(fake_host(vec![r9700(0)])))
}

/// One stopped Instance pair: the older one (#1) and the newer one (#2).
async fn two_stopped(svc: &TestHarness) -> (String, String) {
    install(svc, "fake-engine", "vulkan").await;
    let model = download(svc, TINY_REPO, TINY_FILE).await;

    let prof_a = create_profile(
        svc,
        json!({
            "name": "dismiss-a",
            "engine_id": "fake-engine",
            "build_id": "vulkan",
            "model_id": model,
            "devices": ["0000:03:00.0"],
            "context_length": 8192,
        }),
    )
    .await;
    let a_id = prof_a["id"].as_str().unwrap().to_owned();

    let i1 = start_instance(svc, &a_id).await;
    let i1_id = i1["id"].as_str().unwrap().to_owned();
    let mut events = svc.events().await;
    wait_state(&mut events, &i1_id, "ready").await;
    svc.post(&format!("/api/instances/{i1_id}/stop"), &json!({}))
        .await;
    let mut events = svc.events().await;
    wait_state(&mut events, &i1_id, "stopped").await;

    // Stops are recorded in whole seconds; give the second Instance a later ended_at.
    tokio::time::sleep(Duration::from_millis(1100)).await;

    let prof_b = create_profile(
        svc,
        json!({
            "name": "dismiss-b",
            "engine_id": "fake-engine",
            "build_id": "vulkan",
            "model_id": model,
            "devices": ["0000:03:00.0"],
            "context_length": 8192,
        }),
    )
    .await;
    let b_id = prof_b["id"].as_str().unwrap().to_owned();

    let i2 = start_instance(svc, &b_id).await;
    let i2_id = i2["id"].as_str().unwrap().to_owned();
    let mut events = svc.events().await;
    wait_state(&mut events, &i2_id, "ready").await;
    svc.post(&format!("/api/instances/{i2_id}/stop"), &json!({}))
        .await;
    let mut events = svc.events().await;
    wait_state(&mut events, &i2_id, "stopped").await;

    (i1_id, i2_id)
}

#[tokio::test]
async fn dismissing_a_stopped_instance_removes_it_and_its_log() {
    let rt = FakeContainerRuntime::new();
    let svc = builder(&rt).start().await;
    let (old_id, new_id) = two_stopped(&svc).await;

    // Both are listed and both have logs.
    let view: Value = svc.get_json("/api/instances").await;
    let ids: Vec<&str> = view["instances"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].as_str().unwrap())
        .collect();
    assert!(ids.contains(&old_id.as_str()) && ids.contains(&new_id.as_str()));
    let log: Value = svc.get_json(&format!("/api/instances/{new_id}/log")).await;
    assert!(!log["lines"].as_array().unwrap().is_empty());

    // Dismiss the newer one.
    let resp = svc.delete(&format!("/api/instances/{new_id}")).await;
    assert_eq!(resp.status().as_u16(), 204, "{:?}", resp);

    // Gone from the list.
    let view: Value = svc.get_json("/api/instances").await;
    let ids: Vec<&str> = view["instances"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].as_str().unwrap())
        .collect();
    assert!(!ids.contains(&new_id.as_str()), "{ids:?}");
    assert!(ids.contains(&old_id.as_str()), "{ids:?}");

    // Its log 404s, as does the Instance itself.
    let resp = svc.get(&format!("/api/instances/{new_id}/log")).await;
    assert_eq!(resp.status().as_u16(), 404);
    let body = resp.text().await.unwrap();
    assert!(body.contains("instance_not_found"), "{body}");
    let resp = svc.get(&format!("/api/instances/{new_id}")).await;
    assert_eq!(resp.status().as_u16(), 404);

    // Starting the newer Instance's Profile again makes a brand-new Instance.
    let prof_b_id = {
        let v: Value = svc.get_json("/api/launch-profiles").await;
        // find by name to avoid depending on ordering
        v["profiles"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["name"] == "dismiss-b")
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let new_instance = start_instance(&svc, &prof_b_id).await;
    let new_id2 = new_instance["id"].as_str().unwrap().to_owned();
    assert_ne!(new_id2, new_id);

    svc.stop().await;
}

#[tokio::test]
async fn dismissing_an_active_instance_is_refused_with_409() {
    let rt = FakeContainerRuntime::new();
    let svc = builder(&rt).start().await;

    install(&svc, "fake-engine", "vulkan").await;
    let model = download(&svc, TINY_REPO, TINY_FILE).await;
    let prof = create_profile(
        &svc,
        json!({
            "name": "active-dismiss",
            "engine_id": "fake-engine",
            "build_id": "vulkan",
            "model_id": model,
            "devices": ["0000:03:00.0"],
            "context_length": 8192,
        }),
    )
    .await;
    let i = start_instance(&svc, prof["id"].as_str().unwrap()).await;
    let id = i["id"].as_str().unwrap().to_owned();
    let mut events = svc.events().await;
    wait_state(&mut events, &id, "ready").await;

    let resp = svc.delete(&format!("/api/instances/{id}")).await;
    assert_eq!(resp.status().as_u16(), 409, "{:?}", resp);
    let body = resp.text().await.unwrap();
    assert!(body.contains("instance_active"), "{body}");

    svc.stop().await;
}

#[tokio::test]
async fn after_dismissing_the_newest_stopped_instance_the_older_shows_on_the_dashboard() {
    if !node_available() {
        eprintln!("node not found; skipping the filter check");
        return;
    }
    let rt = FakeContainerRuntime::new();
    let svc = builder(&rt).start().await;
    let (old_id, new_id) = two_stopped(&svc).await;

    let view: Value = svc.get_json("/api/instances").await;
    let json_file = std::env::temp_dir().join(format!("dismiss-scope-{}.json", new_id));
    fs::write(&json_file, serde_json::to_string(&view).unwrap()).unwrap();

    // Before dismiss: the scope filter picks exactly the newer stopped Instance.
    let ids = scope_filter_ids(&json_file);
    assert_eq!(ids, vec![new_id.clone()], "{ids:?}");

    let resp = svc.delete(&format!("/api/instances/{new_id}")).await;
    assert_eq!(resp.status().as_u16(), 204);

    // After dismiss: the older stopped Instance is now the only one.
    let view: Value = svc.get_json("/api/instances").await;
    fs::write(&json_file, serde_json::to_string(&view).unwrap()).unwrap();
    let ids = scope_filter_ids(&json_file);
    assert_eq!(ids, vec![old_id.clone()], "{ids:?}");

    let _ = fs::remove_file(&json_file);
    svc.stop().await;
}

fn node_available() -> bool {
    Command::new("node").arg("--version").output().is_ok()
}

fn scope_filter_ids(json_file: &Path) -> Vec<String> {
    let scope = Path::new(env!("CARGO_MANIFEST_DIR")).join("ui/js/dashboard/scope.js");
    let tmp = std::env::temp_dir().join(format!("dismiss-scope-driver-{}.mjs", std::process::id()));
    fs::write(
        &tmp,
        format!(
            r#"
import {{ dashboardInstances }} from "{}";
import {{ readFile }} from "node:fs/promises";
const view = JSON.parse(await readFile(process.argv[2], "utf8"));
console.log(dashboardInstances(view.instances ?? view).map((i) => i.id).join("\n"));
"#,
            scope.display()
        ),
    )
    .unwrap();
    let out = Command::new("node")
        .arg(&tmp)
        .arg(json_file)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "node driver failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| l.trim().to_owned())
        .filter(|l| !l.is_empty())
        .collect()
}
