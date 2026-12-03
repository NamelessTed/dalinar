//! Multi-step flows through the HTTP interface that many feature tests
//! need as setup: install a Build, download a Model, create a Launch
//! Profile, wait for an Instance state. Each goes through the control API
//! and the streaming channel exactly like the UI, never around it.
//!
//! ```ignore
//! let svc = TestHarness::builder().fake_engine().model_source(tiny_source())
//!     .device_probe(probe).start().await;
//! install(&svc, "fake-engine", "vulkan").await;
//! let model = download(&svc, TINY_REPO, TINY_FILE).await;
//! let profile = create_profile(&svc, json!({ "engine_id": "fake-engine", ... })).await;
//! ```

use serde_json::{Value, json};

use crate::TestHarness;
use crate::fakes::gguf::gguf;
use crate::fakes::model_source::{FakeModelSource, FakeRepo};
use crate::sse::EventStream;

/// A tiny GGUF repo for Instance tests.
pub const TINY_REPO: &str = "dalinar-test/Tiny-GGUF";
pub const TINY_FILE: &str = "tiny-Q4_K_M.gguf";

/// A Model Source holding [`TINY_REPO`] (or serving it as another source).
pub fn tiny_source() -> FakeModelSource {
    tiny_source_named(dalinar::model_source::SourceName::Huggingface)
}

/// [`tiny_source`], serving as another Model Source (EC-01).
pub fn tiny_source_named(name: dalinar::model_source::SourceName) -> FakeModelSource {
    FakeModelSource::new().named(name).with(
        FakeRepo::new(TINY_REPO)
            .base_model("dalinar-test/Tiny")
            .gguf(TINY_FILE, gguf("llama").file_type(15).filler(4_000)),
    )
}

/// Install an Engine Build and wait until it's installed.
pub async fn install(svc: &TestHarness, engine: &str, build: &str) {
    let mut events = svc.events().await;
    svc.post_json::<Value>(
        &format!("/api/engines/{engine}/builds/{build}/install"),
        &json!({}),
    )
    .await;
    loop {
        let list = events.next_of("engines").await;
        let b = list["engines"]
            .as_array()
            .and_then(|es| es.iter().find(|e| e["id"] == engine))
            .and_then(|e| e["builds"].as_array())
            .and_then(|bs| bs.iter().find(|b| b["id"] == build))
            .cloned()
            .unwrap_or(Value::Null);
        assert!(b["install"]["error"].is_null(), "install failed: {b:#}");
        if b["install"]["state"] == "installed" {
            return;
        }
    }
}

/// Download one file of a repo into the Library; returns the Model id.
pub async fn download(svc: &TestHarness, repo_id: &str, file: &str) -> String {
    download_from(svc, repo_id, file, None).await
}

/// Like [`download`], naming which Model Source it comes from (EC-01).
pub async fn download_from(
    svc: &TestHarness,
    repo_id: &str,
    file: &str,
    source: Option<String>,
) -> String {
    let mut events = svc.events().await;
    let started: Value = svc
        .post_json(
            "/api/downloads",
            &json!({ "repo_id": repo_id, "file": file, "source": source }),
        )
        .await;
    let id = started["id"].as_str().expect("download id").to_owned();
    loop {
        let all = events.next_of("downloads").await;
        let Some(d) = all["downloads"]
            .as_array()
            .and_then(|ds| ds.iter().find(|d| d["id"] == id))
        else {
            continue;
        };
        assert_ne!(d["state"], "failed", "{d:#}");
        if d["state"] == "completed" {
            return d["model_id"].as_str().expect("model id").to_owned();
        }
    }
}

/// `POST /api/import` and wait for that import to end on the `imports`
/// topic. Returns `(status, body)`: a refusal's status and error, or 200
/// and the finished import (`state` `completed` or `failed`, `imported`).
pub async fn import_and_wait(svc: &TestHarness, body: &Value) -> (u16, Value) {
    let mut events = svc.events().await;
    let resp = svc.post("/api/import", body).await;
    let status = resp.status().as_u16();
    let started: Value = resp.json().await.unwrap();
    if status != 202 {
        return (status, started);
    }
    let id = started["id"].as_str().expect("import id").to_owned();
    loop {
        let all = events.next_of("imports").await;
        let Some(job) = all["imports"]
            .as_array()
            .and_then(|js| js.iter().find(|j| j["id"] == id.as_str()))
        else {
            continue;
        };
        if job["state"] != "running" {
            return (200, job.clone());
        }
    }
}

/// `POST /api/import`, asserting the import completes; returns it.
pub async fn import(svc: &TestHarness, body: &Value) -> Value {
    let (status, job) = import_and_wait(svc, body).await;
    assert_eq!(status, 200, "importing: {job:#}");
    assert_eq!(job["state"], "completed", "importing: {job:#}");
    job
}

/// `POST /api/launch-profiles`, asserting success; returns the Profile.
pub async fn create_profile(svc: &TestHarness, body: Value) -> Value {
    let resp = svc.post("/api/launch-profiles", &body).await;
    let status = resp.status();
    let text = resp.text().await.unwrap();
    assert_eq!(status.as_u16(), 201, "creating a Launch Profile: {text}");
    serde_json::from_str(&text).unwrap()
}

/// `POST /api/instances` for a Profile, asserting 202; returns the Instance.
pub async fn start_instance(svc: &TestHarness, profile_id: &str) -> Value {
    let resp = svc
        .post(
            "/api/instances",
            &json!({ "launch_profile_id": profile_id }),
        )
        .await;
    let status = resp.status();
    let text = resp.text().await.unwrap();
    assert_eq!(status.as_u16(), 202, "starting an Instance: {text}");
    serde_json::from_str(&text).unwrap()
}

/// The Instance `id` in an `instances` payload.
pub fn instance_in(list: &Value, id: &str) -> Option<Value> {
    list["instances"]
        .as_array()?
        .iter()
        .find(|i| i["id"] == id)
        .cloned()
}

/// Wait on the `instances` topic until Instance `id` is in `state`; returns
/// it. Panics if it reaches a different *ended* state first.
pub async fn wait_state(events: &mut EventStream, id: &str, state: &str) -> Value {
    loop {
        let list = events.next_of("instances").await;
        let Some(i) = instance_in(&list, id) else {
            continue;
        };
        if i["state"] == state {
            return i;
        }
        let ended = i["state"] == "stopped" || i["state"] == "crashed" || i["state"] == "failed";
        assert!(
            !ended,
            "Instance ended as {} while waiting for {state}: {i:#}",
            i["state"]
        );
    }
}
