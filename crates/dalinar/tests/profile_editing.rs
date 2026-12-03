//! Editing, duplicating and deleting Launch Profiles (ticket 07).
//!
//! The rules the Control API enforces: names stay unique and are editable,
//! a Profile can be copied and removed, an edit is checked against the
//! Engine Manifest exactly like a new Profile, and a Profile whose Instance
//! still holds Devices can't be removed.

use dalinar_testkit::fakes::devices::{fake_host, radeon_610m, rx9060xt};
use dalinar_testkit::flows::{
    TINY_FILE, TINY_REPO, create_profile, download, install, start_instance, tiny_source,
    wait_state,
};
use dalinar_testkit::{FakeDeviceProbe, TestHarness, TestHarnessBuilder};
use serde_json::{Value, json};

fn builder() -> TestHarnessBuilder {
    TestHarness::builder()
        .fake_engine()
        .model_source(tiny_source())
        .device_probe(FakeDeviceProbe::new(fake_host(vec![
            rx9060xt(0),
            radeon_610m(0),
        ])))
}

/// An installed fake Engine Build and the tiny Model in the Library.
async fn ready_to_launch(b: TestHarnessBuilder) -> (TestHarness, String) {
    let svc = b.start().await;
    install(&svc, "fake-engine", "vulkan").await;
    let model = download(&svc, TINY_REPO, TINY_FILE).await;
    (svc, model)
}

fn body(model: &str) -> Value {
    json!({
        "engine_id": "fake-engine",
        "build_id": "vulkan",
        "model_id": model,
        "devices": ["0000:03:00.0"],
        "context_length": 8192,
    })
}

/// A saved Profile with a name of its own and two non-default settings.
async fn create_profile_named(svc: &TestHarness, model: &str, name: &str) -> Value {
    let mut b = body(model);
    b["name"] = json!(name);
    b["settings"] = json!({ "parallel": 4, "cache_type": "q8_0" });
    create_profile(svc, b).await
}

/// `PUT /api/launch-profiles/{id}`; returns the status and body.
async fn put(svc: &TestHarness, id: &str, patch: Value) -> (u16, Value) {
    let resp = svc.put(&format!("/api/launch-profiles/{id}"), &patch).await;
    (resp.status().as_u16(), resp.json().await.unwrap())
}

async fn get(svc: &TestHarness, id: &str) -> Value {
    svc.get_json(&format!("/api/launch-profiles/{id}")).await
}

#[tokio::test]
async fn a_profile_is_renamed_and_its_settings_and_context_length_edited() {
    let dir = tempfile::tempdir().unwrap();
    let (svc, model) = ready_to_launch(builder().data_dir(dir.path())).await;
    let profile = create_profile_named(&svc, &model, "Renamed later").await;
    let id = profile["id"].as_str().unwrap();

    let (status, edited) = put(
        &svc,
        id,
        json!({
            "name": "Renamed first",
            "context_length": 16384,
            "settings": { "parallel": 8 },
        }),
    )
    .await;
    assert_eq!(status, 200, "{edited}");
    assert_eq!(edited["name"], "Renamed first");
    assert_eq!(edited["context_length"], 16384);
    // The settings map is replaced: what the edit doesn't name goes back to
    // the Engine's recommended default.
    assert_eq!(edited["settings"], json!({ "parallel": 8 }));
    // Everything else in the Profile is untouched, including its id.
    assert_eq!(edited["id"], profile["id"]);
    assert_eq!(edited["model_id"], profile["model_id"]);
    assert_eq!(edited["engine_name"], "Fake Engine");

    assert_eq!(get(&svc, id).await["name"], "Renamed first");

    // Edits are saved: a restarted service still has them.
    svc.stop().await;
    let again = builder().data_dir(dir.path()).start().await;
    let kept = get(&again, id).await;
    assert_eq!(kept["name"], "Renamed first");
    assert_eq!(kept["context_length"], 16384);
    assert_eq!(kept["settings"], json!({ "parallel": 8 }));
}

#[tokio::test]
async fn an_edited_value_outside_the_manifest_range_is_refused() {
    let (svc, model) = ready_to_launch(builder()).await;
    let profile = create_profile_named(&svc, &model, "Checked on edit").await;
    let id = profile["id"].as_str().unwrap();

    // Out of range, the wrong type, not declared, and the context length:
    // the Control API rejects them all, so the Web UI is not the only thing
    // standing between a bad number and an Engine that dies at startup.
    let cases = [
        (json!({ "settings": { "parallel": 99 } }), "invalid_setting"),
        (
            json!({ "settings": { "temperature": "hot" } }),
            "invalid_setting",
        ),
        (
            json!({ "settings": { "no_such_setting": 1 } }),
            "invalid_setting",
        ),
        (
            json!({ "settings": { "cache_type": "nf4" } }),
            "invalid_setting",
        ),
        (json!({ "context_length": 100 }), "invalid_context_length"),
        (json!({ "model_id": "not-in-library" }), "model_not_found"),
        (json!({ "engine_id": "nope" }), "engine_not_found"),
        (json!({ "devices": ["0000:99:00.0"] }), "device_not_found"),
        (json!({ "name": "a\tcontrol" }), "invalid_name"),
    ];
    for (patch, code) in cases {
        let (status, err) = put(&svc, id, patch.clone()).await;
        assert_eq!(status, 422, "{patch} should not be accepted");
        assert_eq!(err["error"]["code"], code, "{patch} → {err}");
    }

    // The refused edits changed nothing.
    let still = get(&svc, id).await;
    assert_eq!(still["name"], "Checked on edit");
    assert_eq!(
        still["settings"],
        json!({ "parallel": 4, "cache_type": "q8_0" })
    );
    assert_eq!(still["context_length"], 8192);

    // A value the manifest accepts goes through, and replaces the settings
    // map wholesale: a `parallel` the Profile had and this request doesn't
    // mention goes back to the Engine's recommended default. The Web UI
    // always sends the whole map, so this is only visible to API clients.
    let (status, kept) = put(&svc, id, json!({ "settings": { "cache_type": "q8_0" } })).await;
    assert_eq!(status, 200, "{kept}");
    assert_eq!(kept["settings"], json!({ "cache_type": "q8_0" }));
}

#[tokio::test]
async fn a_renamed_profile_cannot_take_another_profiles_name() {
    let (svc, model) = ready_to_launch(builder()).await;
    let first = create_profile_named(&svc, &model, "Unique name").await;
    let second = create_profile_named(&svc, &model, "Second profile").await;

    let (status, err) = put(
        &svc,
        second["id"].as_str().unwrap(),
        json!({ "name": "Unique name" }),
    )
    .await;
    assert_eq!(status, 409);
    assert_eq!(err["error"]["code"], "profile_name_taken");
    assert!(
        err["error"]["message"]
            .as_str()
            .unwrap()
            .contains("Unique name"),
        "the message names the Profile: {err}"
    );
    assert_eq!(
        get(&svc, second["id"].as_str().unwrap()).await["name"],
        "Second profile"
    );

    // A Profile keeping its own name is not colliding with itself.
    let (status, kept) = put(
        &svc,
        first["id"].as_str().unwrap(),
        json!({ "name": "Unique name", "context_length": 6144 }),
    )
    .await;
    assert_eq!(status, 200, "{kept}");
    assert_eq!(kept["context_length"], 6144);
}

#[tokio::test]
async fn an_unknown_profile_answers_404() {
    let (svc, _model) = ready_to_launch(builder()).await;
    let path = "/api/launch-profiles/no-such-profile";

    let (status, err) = put(&svc, "no-such-profile", json!({ "name": "Whatever" })).await;
    assert_eq!(status, 404, "{err}");
    assert_eq!(err["error"]["code"], "profile_not_found");

    let resp = svc.post(&format!("{path}/duplicate"), &json!({})).await;
    let status = resp.status().as_u16();
    let err: Value = resp.json().await.unwrap();
    assert_eq!(status, 404, "{err}");
    assert_eq!(err["error"]["code"], "profile_not_found");

    let resp = svc.delete(path).await;
    let status = resp.status().as_u16();
    let err: Value = resp.json().await.unwrap();
    assert_eq!(status, 404, "{err}");
    assert_eq!(err["error"]["code"], "profile_not_found");
}

#[tokio::test]
async fn a_profile_is_duplicated_with_a_free_name() {
    let rt = dalinar_testkit::FakeContainerRuntime::new();
    let (svc, model) = ready_to_launch(builder().container_runtime(rt.clone())).await;
    let source = create_profile_named(&svc, &model, "Copy me").await;
    let id = source["id"].as_str().unwrap();

    let first = svc
        .post_json::<Value>(&format!("/api/launch-profiles/{id}/duplicate"), &json!({}))
        .await;
    assert_ne!(first["id"], source["id"], "a duplicate is its own Profile");
    assert_eq!(first["name"], "Copy me copy");
    for field in [
        "engine_id",
        "build_id",
        "model_id",
        "devices",
        "context_length",
        "settings",
    ] {
        assert_eq!(first[field], source[field], "{field} is copied");
    }

    // The next copy of the same Profile doesn't collide with the first.
    let second = svc
        .post_json::<Value>(&format!("/api/launch-profiles/{id}/duplicate"), &json!({}))
        .await;
    assert_eq!(second["name"], "Copy me copy-2");

    // Duplicates are listed and start on their own.
    let all: Value = svc.get_json("/api/launch-profiles").await;
    assert_eq!(all["profiles"].as_array().unwrap().len(), 3);

    let mut events = svc.events().await;
    let inst = start_instance(&svc, first["id"].as_str().unwrap()).await;
    wait_state(&mut events, inst["id"].as_str().unwrap(), "ready").await;
    assert_eq!(rt.running_containers().len(), 1);
}

#[tokio::test]
async fn a_profile_is_deleted_and_the_topic_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let (svc, model) = ready_to_launch(builder().data_dir(dir.path())).await;
    let kept = create_profile_named(&svc, &model, "Kept").await;
    let gone = create_profile_named(&svc, &model, "Deleted").await;
    let id = gone["id"].as_str().unwrap();

    let mut events = svc.events().await;
    events.next_of("launch_profiles").await;

    let resp = svc.delete(&format!("/api/launch-profiles/{id}")).await;
    let status = resp.status().as_u16();
    let body = resp.text().await.unwrap();
    assert_eq!(status, 204, "{body}");
    assert!(
        body.is_empty() || body == "null",
        "no Profile in the reply: {body}"
    );

    let all: Value = svc.get_json("/api/launch-profiles").await;
    let ids: Vec<&str> = all["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["id"].as_str().unwrap())
        .collect();
    assert!(!ids.contains(&id), "the Profile is gone: {all}");
    assert!(ids.contains(&kept["id"].as_str().unwrap()));

    let pushed = events.next_of("launch_profiles").await;
    assert!(
        !pushed["profiles"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["id"] == json!(id)),
        "{pushed}"
    );

    // It stays gone: the deletion is saved.
    drop(svc);
    let again = builder().data_dir(dir.path()).start().await;
    let all: Value = again.get_json("/api/launch-profiles").await;
    assert_eq!(all["profiles"].as_array().unwrap().len(), 1);
    assert_eq!(all["profiles"][0]["name"], "Kept");
}

#[tokio::test]
async fn a_profile_whose_instance_holds_devices_is_not_deleted() {
    let rt = dalinar_testkit::FakeContainerRuntime::new();
    let (svc, model) = ready_to_launch(builder().container_runtime(rt.clone())).await;
    let profile = create_profile_named(&svc, &model, "Running profile").await;
    let id = profile["id"].as_str().unwrap();

    let mut events = svc.events().await;
    let inst = start_instance(&svc, id).await;
    wait_state(&mut events, inst["id"].as_str().unwrap(), "ready").await;

    let resp = svc.delete(&format!("/api/launch-profiles/{id}")).await;
    let status = resp.status().as_u16();
    let err: Value = resp.json().await.unwrap();
    assert_eq!(status, 409, "{err}");
    assert_eq!(err["error"]["code"], "profile_in_use");
    assert_eq!(get(&svc, id).await["name"], "Running profile");

    // Once its Instance has ended, the Profile can go.
    let inst_id = inst["id"].as_str().unwrap();
    let resp = svc
        .post(&format!("/api/instances/{inst_id}/stop"), &json!({}))
        .await;
    assert_eq!(resp.status().as_u16(), 202);
    wait_state(&mut events, inst_id, "stopped").await;

    let resp = svc.delete(&format!("/api/launch-profiles/{id}")).await;
    assert_eq!(resp.status().as_u16(), 204);
}

#[tokio::test]
async fn a_name_a_running_instance_holds_cannot_be_taken() {
    let rt = dalinar_testkit::FakeContainerRuntime::new();
    let (svc, model) = ready_to_launch(builder().container_runtime(rt.clone())).await;
    let live = create_profile_named(&svc, &model, "Live name").await;
    let live_id = live["id"].as_str().unwrap();

    let mut events = svc.events().await;
    let inst = start_instance(&svc, live_id).await;
    wait_state(&mut events, inst["id"].as_str().unwrap(), "ready").await;

    // A new Profile cannot be created with the running Instance's name:
    // the Instance keeps that name as its Gateway model id until it ends.
    let mut taken_body = body(model.as_str());
    taken_body["name"] = json!("Live name");
    let taken = svc.post("/api/launch-profiles", &taken_body).await;
    let status = taken.status().as_u16();
    let err: Value = taken.json().await.unwrap();
    assert_eq!(status, 409, "{err}");
    assert_eq!(err["error"]["code"], "profile_name_in_use");
    assert!(
        err["error"]["message"]
            .as_str()
            .unwrap()
            .contains("Live name"),
        "the message names the name: {err}"
    );

    // A rename cannot take it either.
    let other = create_profile_named(&svc, &model, "Other profile").await;
    let other_id = other["id"].as_str().unwrap();
    let (status, err) = put(&svc, other_id, json!({ "name": "Live name" })).await;
    assert_eq!(status, 409, "{err}");
    assert_eq!(err["error"]["code"], "profile_name_in_use");
    assert_eq!(get(&svc, other_id).await["name"], "Other profile");

    // The Profile whose Instance is running can still be renamed: its
    // Instance keeps the name it started with, which stays taken.
    let (status, _) = put(&svc, live_id, json!({ "name": "Live name 2" })).await;
    assert_eq!(status, 200);
    let (status, err) = put(&svc, other_id, json!({ "name": "Live name" })).await;
    assert_eq!(status, 409, "{err}");
    assert_eq!(err["error"]["code"], "profile_name_in_use");
}
