//! The Advanced extra-arguments field (ticket 07).
//!
//! Some llama.cpp flags matter and are not in any manifest. A Launch Profile
//! carries them as a free-text field, the Control API splits them the way a
//! shell would, and the launcher appends them to the rendered command last.

use dalinar_testkit::fakes::devices::{fake_host, radeon_610m, rx9060xt};
use dalinar_testkit::flows::{
    TINY_FILE, TINY_REPO, create_profile, download, install, start_instance, tiny_source,
    wait_state,
};
use dalinar_testkit::{FakeContainerRuntime, FakeDeviceProbe, TestHarness};
use serde_json::{Value, json};

async fn ready() -> (TestHarness, FakeContainerRuntime, String) {
    let rt = FakeContainerRuntime::new();
    let svc = TestHarness::builder()
        .fake_engine()
        .model_source(tiny_source())
        .container_runtime(rt.clone())
        .device_probe(FakeDeviceProbe::new(fake_host(vec![
            rx9060xt(0),
            radeon_610m(0),
        ])))
        .start()
        .await;
    install(&svc, "fake-engine", "vulkan").await;
    let model = download(&svc, TINY_REPO, TINY_FILE).await;
    (svc, rt, model)
}

async fn launched(rt: &FakeContainerRuntime, svc: &TestHarness, profile_id: &str) -> Vec<String> {
    let mut events = svc.events().await;
    let inst = start_instance(svc, profile_id).await;
    wait_state(&mut events, inst["id"].as_str().unwrap(), "ready").await;
    rt.containers().last().unwrap().spec.args.clone()
}

#[tokio::test]
async fn extra_arguments_are_added_to_the_rendered_launch_command() {
    let (svc, rt, model) = ready().await;
    let profile = create_profile(
        &svc,
        json!({
            "engine_id": "fake-engine",
            "build_id": "vulkan",
            "model_id": model,
            "devices": ["0000:03:00.0"],
            "context_length": 4096,
            "extra_args": "--top-k 5 --override-tensor \"expert.A,expert.B=CPU\" --rope-scaling linear",
        }),
    )
    .await;

    let args = launched(&rt, &svc, profile["id"].as_str().unwrap()).await;
    // The manifest's own settings still render; the extra arguments come last.
    let tail = &args[args.len() - 6..];
    assert_eq!(
        tail,
        [
            "--top-k",
            "5",
            "--override-tensor",
            "expert.A,expert.B=CPU",
            "--rope-scaling",
            "linear"
        ],
        "{args:?}"
    );
    assert!(
        args.windows(2)
            .any(|w| w == ["--ctx", "4096"] || w == ["--ctx-size", "4096"]),
        "the manifest settings are still there: {args:?}"
    );
}

#[tokio::test]
async fn extra_arguments_are_replaced_and_cleared_by_an_edit() {
    let dir = tempfile::tempdir().unwrap();
    let rt = FakeContainerRuntime::new();
    let svc = TestHarness::builder()
        .fake_engine()
        .model_source(tiny_source())
        .container_runtime(rt.clone())
        .data_dir(dir.path())
        .device_probe(FakeDeviceProbe::new(fake_host(vec![
            rx9060xt(0),
            radeon_610m(0),
        ])))
        .start()
        .await;
    install(&svc, "fake-engine", "vulkan").await;
    let model = download(&svc, TINY_REPO, TINY_FILE).await;
    let profile = create_profile(
        &svc,
        json!({
            "engine_id": "fake-engine",
            "build_id": "vulkan",
            "model_id": model,
            "devices": ["0000:03:00.0"],
            "context_length": 4096,
            "extra_args": "--top-k 5",
        }),
    )
    .await;
    let id = profile["id"].as_str().unwrap();
    assert_eq!(profile["extra_args"], "--top-k 5");

    let resp = svc
        .put(
            &format!("/api/launch-profiles/{id}"),
            &json!({ "extra_args": "--top-p 0.9" }),
        )
        .await;
    assert_eq!(resp.status().as_u16(), 200);

    // Saved: a restarted service shows the edit, not the original.
    svc.stop().await;
    let again = TestHarness::builder()
        .fake_engine()
        .model_source(tiny_source())
        .container_runtime(rt.clone())
        .data_dir(dir.path())
        .device_probe(FakeDeviceProbe::new(fake_host(vec![
            rx9060xt(0),
            radeon_610m(0),
        ])))
        .start()
        .await;
    let kept: Value = again.get_json(&format!("/api/launch-profiles/{id}")).await;
    assert_eq!(kept["extra_args"], "--top-p 0.9");
    // The Build is still installed, so the edited Profile launches as saved.
    let args = launched(&rt, &again, id).await;
    assert_eq!(args[args.len() - 2..], ["--top-p", "0.9"], "{args:?}");
}

#[tokio::test]
async fn unparsable_extra_arguments_are_refused() {
    let (svc, _rt, model) = ready().await;
    let base = json!({
        "engine_id": "fake-engine",
        "build_id": "vulkan",
        "model_id": model,
        "devices": ["0000:03:00.0"],
        "context_length": 4096,
    });

    let mut bad = base.clone();
    bad["extra_args"] = json!("--top-k 5 --override-tensor \"unclosed");
    let resp = svc.post("/api/launch-profiles", &bad).await;
    let status = resp.status().as_u16();
    let err: Value = resp.json().await.unwrap();
    assert_eq!(status, 422, "{err}");
    assert_eq!(err["error"]["code"], "invalid_extra_args");
    assert!(
        err["error"]["message"].as_str().unwrap().contains("quote"),
        "the message says what is wrong: {err}"
    );

    // The same rule applies to an edit, and the Profile is left alone.
    let profile = create_profile(&svc, base).await;
    let id = profile["id"].as_str().unwrap();
    let resp = svc
        .put(
            &format!("/api/launch-profiles/{id}"),
            &json!({ "extra_args": "--temp \"2" }),
        )
        .await;
    let status = resp.status().as_u16();
    let err: Value = resp.json().await.unwrap();
    assert_eq!(status, 422, "{err}");
    assert_eq!(err["error"]["code"], "invalid_extra_args");
    let still: Value = svc.get_json(&format!("/api/launch-profiles/{id}")).await;
    assert_eq!(still["extra_args"], "");
}

#[tokio::test]
async fn a_profile_without_extra_arguments_launches_exactly_the_manifest_command() {
    let (svc, rt, model) = ready().await;
    let profile = create_profile(
        &svc,
        json!({
            "engine_id": "fake-engine",
            "build_id": "vulkan",
            "model_id": model,
            "devices": ["0000:03:00.0"],
            "context_length": 4096,
        }),
    )
    .await;
    assert_eq!(
        profile["extra_args"], "",
        "a fresh Profile has an empty Advanced field"
    );
    let args = launched(&rt, &svc, profile["id"].as_str().unwrap()).await;
    assert_eq!(args[args.len() - 1], "--fast", "{args:?}");
    assert!(
        !args.iter().any(|a| a.contains('"') || a.contains('\'')),
        "no stray quoting reaches the Engine: {args:?}"
    );
}
