//! Starting a stopped Instance (ticket ui-polish/02): the Start button on
//! the Dashboard and the Instances page always creates a brand-new Instance
//! — never resumes the stopped one — confirmed at the HTTP level: the old
//! id's log is untouched, and the new id appears with a fresh log (seq
//! reset).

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

#[tokio::test]
async fn starting_a_stopped_instance_creates_a_new_instance_with_a_fresh_log() {
    let rt = FakeContainerRuntime::new();
    let svc = builder(&rt).start().await;
    install(&svc, "fake-engine", "vulkan").await;
    let model = download(&svc, TINY_REPO, TINY_FILE).await;

    let profile = create_profile(
        &svc,
        json!({
            "name": "restartable",
            "engine_id": "fake-engine",
            "build_id": "vulkan",
            "model_id": model,
            "devices": ["0000:03:00.0"],
            "context_length": 8192,
        }),
    )
    .await;
    let profile_id = profile["id"].as_str().unwrap().to_owned();

    // First run: start, become ready, stop, wait stopped.
    let i1 = start_instance(&svc, &profile_id).await;
    let i1_id = i1["id"].as_str().unwrap().to_owned();
    let mut events = svc.events().await;
    wait_state(&mut events, &i1_id, "ready").await;
    svc.post(&format!("/api/instances/{i1_id}/stop"), &json!({}))
        .await;
    let mut events = svc.events().await;
    wait_state(&mut events, &i1_id, "stopped").await;

    let old_log: Value = svc.get_json(&format!("/api/instances/{i1_id}/log")).await;

    // Restart from the stopped Instance's page: POST /api/instances.
    let i2 = start_instance(&svc, &profile_id).await;
    let i2_id = i2["id"].as_str().unwrap().to_owned();
    assert_ne!(i1_id, i2_id, "restarting must create a new Instance id");

    // The stopped Instance stays in the list (it shows on Dashboard/Instances),
    // and the new one appears.
    let view: Value = svc.get_json("/api/instances").await;
    let ids: Vec<&str> = view["instances"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].as_str().unwrap())
        .collect();
    assert!(
        ids.contains(&i1_id.as_str()),
        "old Instance stays visible: {ids:?}"
    );
    assert!(
        ids.contains(&i2_id.as_str()),
        "new Instance appears: {ids:?}"
    );

    let mut events = svc.events().await;
    wait_state(&mut events, &i2_id, "ready").await;

    // Fresh log: seq starts at 1 again.
    let new_log: Value = svc.get_json(&format!("/api/instances/{i2_id}/log")).await;
    let new_lines = new_log["lines"].as_array().unwrap();
    assert!(!new_lines.is_empty(), "new Instance has a log");
    assert_eq!(
        new_lines[0]["seq"].as_u64().unwrap(),
        1,
        "fresh log starts at seq 1"
    );

    // The old Instance's log is untouched.
    let old_log_after: Value = svc.get_json(&format!("/api/instances/{i1_id}/log")).await;
    assert_eq!(old_log, old_log_after, "old Instance's log must not change");
}
