//! Launch Profiles: creating and saving a combination of Engine, Engine
//! Build, Model, one Device and a context length
//! (`/api/launch-profiles`, `launch_profiles` topic).

use dalinar_testkit::fakes::devices::{fake_host, r9700, radeon_610m, rx9060xt};
use dalinar_testkit::flows::{
    TINY_FILE, TINY_REPO, create_profile, download, install, start_instance, tiny_source,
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

/// A service with the fake Engine's Vulkan Build installed and the tiny
/// Model in the Library; returns it and the Model id.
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

async fn refused(svc: &TestHarness, body: Value) -> (u16, Value) {
    let resp = svc.post("/api/launch-profiles", &body).await;
    let status = resp.status().as_u16();
    (status, resp.json().await.unwrap())
}

#[tokio::test]
async fn a_launch_profile_is_saved_with_engine_build_model_device_and_context_length() {
    let dir = tempfile::tempdir().unwrap();
    let (svc, model) = ready_to_launch(builder().data_dir(dir.path())).await;

    let created = create_profile(
        &svc,
        json!({
            "name": "tiny for testing",
            "engine_id": "fake-engine",
            "build_id": "vulkan",
            "model_id": model,
            "devices": ["0000:03:00.0"],
            "context_length": 8192,
        }),
    )
    .await;
    let id = created["id"].as_str().unwrap().to_owned();
    assert_eq!(created["name"], "tiny for testing");
    assert_eq!(created["engine_id"], "fake-engine");
    assert_eq!(created["build_id"], "vulkan");
    assert_eq!(created["model_id"], model);
    assert_eq!(created["devices"], json!(["0000:03:00.0"]));
    assert_eq!(created["context_length"], 8192);
    // Display names for the UI.
    assert_eq!(created["engine_name"], "Fake Engine");
    assert_eq!(created["build_name"], "Vulkan");
    assert_eq!(created["model_name"], "tiny-Q4_K_M");

    let one: Value = svc.get_json(&format!("/api/launch-profiles/{id}")).await;
    assert_eq!(one, created);
    let all: Value = svc.get_json("/api/launch-profiles").await;
    assert_eq!(all["profiles"], json!([created.clone()]));

    // Saved: a restarted service still has it.
    drop(svc);
    let again = builder().data_dir(dir.path()).start().await;
    let all: Value = again.get_json("/api/launch-profiles").await;
    assert_eq!(all["profiles"][0]["id"], id);
    assert_eq!(all["profiles"][0]["context_length"], 8192);
}

#[tokio::test]
async fn the_default_name_is_model_at_engine_and_stays_unique() {
    let (svc, model) = ready_to_launch(builder()).await;

    let first = create_profile(&svc, body(&model)).await;
    let second = create_profile(&svc, body(&model)).await;

    assert_eq!(first["name"], "tiny-q4_k_m@fake-engine");
    assert_eq!(second["name"], "tiny-q4_k_m@fake-engine-2");
    assert_ne!(first["id"], second["id"]);
}

#[tokio::test]
async fn a_name_already_in_use_is_refused() {
    let (svc, model) = ready_to_launch(builder()).await;
    let mut b = body(&model);
    b["name"] = json!("mine");
    create_profile(&svc, b.clone()).await;

    let (status, err) = refused(&svc, b).await;
    assert_eq!(status, 409);
    assert_eq!(err["error"]["code"], "profile_name_taken");
}

#[tokio::test]
async fn the_context_length_defaults_to_the_engines_recommendation() {
    let (svc, model) = ready_to_launch(builder()).await;
    let mut b = body(&model);
    b.as_object_mut().unwrap().remove("context_length");

    let created = create_profile(&svc, b).await;
    // fake-engine.toml: context_length default = 4096.
    assert_eq!(created["context_length"], 4096);
}

#[tokio::test]
async fn a_context_length_outside_the_engines_range_is_refused() {
    let (svc, model) = ready_to_launch(builder()).await;
    let mut b = body(&model);
    b["context_length"] = json!(100);

    let (status, err) = refused(&svc, b).await;
    assert_eq!(status, 422);
    assert_eq!(err["error"]["code"], "invalid_context_length");
    assert!(
        err["error"]["message"].as_str().unwrap().contains("256"),
        "{err}"
    );
}

#[tokio::test]
async fn setting_values_are_checked_against_the_manifest() {
    let (svc, model) = ready_to_launch(builder()).await;

    let mut ok = body(&model);
    ok["settings"] = json!({ "cache_type": "q8_0", "fast_mode": false });
    let created = create_profile(&svc, ok).await;
    assert_eq!(
        created["settings"],
        json!({ "cache_type": "q8_0", "fast_mode": false })
    );

    for bad in [
        json!({ "cache_type": "q2_banana" }),
        json!({ "parallel": 99 }),
        json!({ "fast_mode": "yes" }),
        json!({ "no_such_setting": 1 }),
    ] {
        let mut b = body(&model);
        b["settings"] = bad.clone();
        let (status, err) = refused(&svc, b).await;
        assert_eq!(status, 422, "{bad}");
        assert_eq!(err["error"]["code"], "invalid_setting", "{bad}: {err}");
    }
}

#[tokio::test]
async fn a_build_that_is_not_installed_is_refused() {
    let (svc, model) = ready_to_launch(builder()).await;
    let mut b = body(&model);
    b["build_id"] = json!("rocm");

    let (status, err) = refused(&svc, b).await;
    assert_eq!(status, 422);
    assert_eq!(err["error"]["code"], "build_not_installed");
}

#[tokio::test]
async fn unknown_engines_builds_models_and_devices_are_refused() {
    let (svc, model) = ready_to_launch(builder()).await;
    let cases = [
        ("engine_id", json!("nope"), "engine_not_found"),
        ("build_id", json!("cuda"), "build_not_found"),
        ("model_id", json!("not-in-library"), "model_not_found"),
        ("devices", json!(["0000:99:00.0"]), "device_not_found"),
        ("devices", json!([]), "no_devices"),
    ];
    for (field, value, code) in cases {
        let mut b = body(&model);
        b[field] = value;
        let (status, err) = refused(&svc, b).await;
        assert_eq!(status, 422, "{field}");
        assert_eq!(err["error"]["code"], code, "{field}: {err}");
    }
}

#[tokio::test]
async fn a_device_the_build_does_not_run_on_is_refused() {
    let (svc, model) = ready_to_launch(builder()).await;
    install(&svc, "fake-engine", "rocm").await;
    let mut b = body(&model);
    // The ROCm Build lists gfx1200 and gfx1201, not the 610M's gfx1036.
    b["build_id"] = json!("rocm");
    b["devices"] = json!(["0000:6d:00.0"]);

    let (status, err) = refused(&svc, b.clone()).await;
    assert_eq!(status, 422);
    assert_eq!(err["error"]["code"], "device_unsuitable");
    assert!(
        err["error"]["message"]
            .as_str()
            .unwrap()
            .contains("gfx1036")
    );

    b["devices"] = json!(["0000:03:00.0"]);
    create_profile(&svc, b).await;
}

#[tokio::test]
async fn new_profiles_are_pushed_on_the_launch_profiles_topic() {
    let probe = FakeDeviceProbe::new(fake_host(vec![r9700(0)]));
    let (svc, model) = ready_to_launch(builder().device_probe(probe)).await;
    let mut events = svc.events().await;
    assert_eq!(
        events.next_of("launch_profiles").await["profiles"],
        json!([])
    );

    let created = create_profile(&svc, body(&model)).await;

    let pushed = events.next_of("launch_profiles").await;
    assert_eq!(pushed["profiles"], json!([created]));
}

// -------------------------------------------------------------------- pinned

#[tokio::test]
async fn a_profile_can_be_pinned_and_unpinned_without_revalidating() {
    let (svc, model) = ready_to_launch(builder()).await;
    let created = create_profile(&svc, body(&model)).await;
    let id = created["id"].as_str().unwrap().to_owned();
    assert_eq!(created["pinned"], false);

    let resp = svc
        .put(
            &format!("/api/launch-profiles/{id}/pinned"),
            &json!({ "pinned": true }),
        )
        .await;
    assert_eq!(resp.status().as_u16(), 200);
    let updated: Value = resp.json().await.unwrap();
    assert_eq!(updated["pinned"], true);
    assert_eq!(updated["name"], created["name"]);
    assert_eq!(updated["context_length"], 8192);

    let all: Value = svc.get_json("/api/launch-profiles").await;
    assert_eq!(all["profiles"][0]["pinned"], true);

    let resp = svc
        .put(
            &format!("/api/launch-profiles/{id}/pinned"),
            &json!({ "pinned": false }),
        )
        .await;
    assert_eq!(resp.status().as_u16(), 200);
    let updated: Value = resp.json().await.unwrap();
    assert_eq!(updated["pinned"], false);
}

#[tokio::test]
async fn the_list_sorts_pinned_first_alphabetically_within_each_group() {
    let (svc, model) = ready_to_launch(builder()).await;
    let mk = async |name: &str| {
        let mut b = body(&model);
        b["name"] = json!(name);
        create_profile(&svc, b).await
    };
    let charlie = mk("charlie").await;
    let alpha = mk("alpha").await;
    let mike = mk("mike").await;

    // Pin "mike" (creates middle alpha) — it should jump above unpinned.
    let resp = svc
        .put(
            &format!(
                "/api/launch-profiles/{}/pinned",
                mike["id"].as_str().unwrap()
            ),
            &json!({ "pinned": true }),
        )
        .await;
    assert_eq!(resp.status().as_u16(), 200);

    let all: Value = svc.get_json("/api/launch-profiles").await;
    let names: Vec<&str> = all["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["mike", "alpha", "charlie"]);
    let _ = charlie;
    let _ = alpha;

    // Pinning "alpha" too sorts pinned group alphabetically (alpha, mike).
    svc.put(
        &format!(
            "/api/launch-profiles/{}/pinned",
            alpha["id"].as_str().unwrap()
        ),
        &json!({ "pinned": true }),
    )
    .await;
    let all: Value = svc.get_json("/api/launch-profiles").await;
    let names: Vec<&str> = all["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["alpha", "mike", "charlie"]);
}

#[tokio::test]
async fn duplicating_a_pinned_profile_does_not_carry_the_pin() {
    let (svc, model) = ready_to_launch(builder()).await;
    let mut b = body(&model);
    b["name"] = json!("pinned source");
    let created = create_profile(&svc, b).await;
    let id = created["id"].as_str().unwrap().to_owned();
    svc.put(
        &format!("/api/launch-profiles/{id}/pinned"),
        &json!({ "pinned": true }),
    )
    .await;

    let resp = svc
        .post(&format!("/api/launch-profiles/{id}/duplicate"), &json!({}))
        .await;
    assert_eq!(resp.status().as_u16(), 201);
    let copy: Value = resp.json().await.unwrap();
    assert_eq!(copy["pinned"], false);
    assert_ne!(copy["id"], id);
}

#[tokio::test]
async fn a_pinned_profile_stays_saved_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let (svc, model) = ready_to_launch(builder().data_dir(dir.path())).await;
    let mut b = body(&model);
    b["name"] = json!("keeper");
    let created = create_profile(&svc, b).await;
    let id = created["id"].as_str().unwrap().to_owned();
    svc.put(
        &format!("/api/launch-profiles/{id}/pinned"),
        &json!({ "pinned": true }),
    )
    .await;
    drop(svc);
    let again = builder().data_dir(dir.path()).start().await;
    let p: Value = again.get_json(&format!("/api/launch-profiles/{id}")).await;
    assert_eq!(p["pinned"], true);
}

// ------------------------------------------------------------------------ locked

#[tokio::test]
async fn a_profile_can_be_locked_and_unlocked_without_revalidating() {
    let (svc, model) = ready_to_launch(builder()).await;
    let created = create_profile(&svc, body(&model)).await;
    let id = created["id"].as_str().unwrap().to_owned();
    assert_eq!(created["locked"], false);

    let resp = svc
        .put(
            &format!("/api/launch-profiles/{id}/locked"),
            &json!({ "locked": true }),
        )
        .await;
    assert_eq!(resp.status().as_u16(), 200);
    let updated: Value = resp.json().await.unwrap();
    assert_eq!(updated["locked"], true);
    assert_eq!(updated["name"], created["name"]);

    let resp = svc
        .put(
            &format!("/api/launch-profiles/{id}/locked"),
            &json!({ "locked": false }),
        )
        .await;
    assert_eq!(resp.status().as_u16(), 200);
    let updated: Value = resp.json().await.unwrap();
    assert_eq!(updated["locked"], false);
}

#[tokio::test]
async fn a_locked_profile_cannot_be_edited() {
    let (svc, model) = ready_to_launch(builder()).await;
    let created = create_profile(&svc, body(&model)).await;
    let id = created["id"].as_str().unwrap().to_owned();
    svc.put(
        &format!("/api/launch-profiles/{id}/locked"),
        &json!({ "locked": true }),
    )
    .await;

    let resp = svc
        .put(
            &format!("/api/launch-profiles/{id}"),
            &json!({ "context_length": 4096 }),
        )
        .await;
    assert_eq!(resp.status().as_u16(), 409);
    let err: Value = resp.json().await.unwrap();
    assert_eq!(err["error"]["code"], "profile_locked");
    assert!(
        err["error"]["message"]
            .as_str()
            .unwrap()
            .contains(&created["name"].as_str().unwrap().to_owned())
    );

    let after: Value = svc.get_json(&format!("/api/launch-profiles/{id}")).await;
    assert_eq!(after["context_length"], 8192);
}

#[tokio::test]
async fn a_locked_profile_cannot_be_deleted() {
    let (svc, model) = ready_to_launch(builder()).await;
    let created = create_profile(&svc, body(&model)).await;
    let id = created["id"].as_str().unwrap().to_owned();
    svc.put(
        &format!("/api/launch-profiles/{id}/locked"),
        &json!({ "locked": true }),
    )
    .await;

    let resp = svc.delete(&format!("/api/launch-profiles/{id}")).await;
    assert_eq!(resp.status().as_u16(), 409);
    let err: Value = resp.json().await.unwrap();
    assert_eq!(err["error"]["code"], "profile_locked");

    let after: Value = svc.get_json(&format!("/api/launch-profiles/{id}")).await;
    assert_eq!(after["id"], id);
}

#[tokio::test]
async fn duplicating_a_locked_profile_yields_an_unlocked_copy() {
    let (svc, model) = ready_to_launch(builder()).await;
    let mut b = body(&model);
    b["name"] = json!("locked source");
    let created = create_profile(&svc, b).await;
    let id = created["id"].as_str().unwrap().to_owned();
    svc.put(
        &format!("/api/launch-profiles/{id}/locked"),
        &json!({ "locked": true }),
    )
    .await;

    let resp = svc
        .post(&format!("/api/launch-profiles/{id}/duplicate"), &json!({}))
        .await;
    assert_eq!(resp.status().as_u16(), 201);
    let copy: Value = resp.json().await.unwrap();
    assert_eq!(copy["locked"], false);
    assert_ne!(copy["id"], id);

    let after: Value = svc.get_json(&format!("/api/launch-profiles/{id}")).await;
    assert_eq!(after["locked"], true);
}

#[tokio::test]
async fn a_locked_profile_still_starts_stops_and_toggles_autostart() {
    let (svc, model) = ready_to_launch(builder()).await;
    let created = create_profile(&svc, body(&model)).await;
    let id = created["id"].as_str().unwrap().to_owned();
    svc.put(
        &format!("/api/launch-profiles/{id}/locked"),
        &json!({ "locked": true }),
    )
    .await;

    let inst = start_instance(&svc, &id).await;
    assert_eq!(inst["launch_profile_id"], id);
    // Autostart toggle works on a locked Profile.
    let resp = svc
        .put(
            &format!("/api/launch-profiles/{id}/autostart"),
            &json!({ "autostart": true }),
        )
        .await;
    assert_eq!(resp.status().as_u16(), 200);

    // Stop works too.
    let resp = svc
        .post(
            &format!("/api/instances/{}/stop", inst["id"].as_str().unwrap()),
            &json!({}),
        )
        .await;
    assert!(resp.status().as_u16() < 400);
}

#[tokio::test]
async fn a_locked_profile_stays_saved_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let (svc, model) = ready_to_launch(builder().data_dir(dir.path())).await;
    let mut b = body(&model);
    b["name"] = json!("keeper");
    let created = create_profile(&svc, b).await;
    let id = created["id"].as_str().unwrap().to_owned();
    svc.put(
        &format!("/api/launch-profiles/{id}/locked"),
        &json!({ "locked": true }),
    )
    .await;
    drop(svc);
    let again = builder().data_dir(dir.path()).start().await;
    let p: Value = again.get_json(&format!("/api/launch-profiles/{id}")).await;
    assert_eq!(p["locked"], true);
}
