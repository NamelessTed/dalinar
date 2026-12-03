//! Read pictures (17): a vision-capable Model's Vision Projector downloads
//! with it, the "read pictures" toggle is offered when both the Model and
//! the Engine support it, the projector reaches the Engine through the
//! manifest's vision mechanism, its memory counts in the Footprint Estimate,
//! and OpenAI-style image content passes through the Gateway to the Instance.

use dalinar_testkit::fakes::devices::{fake_host, r9700};
use dalinar_testkit::fakes::engines::fake_engine_with;
use dalinar_testkit::fakes::gguf::gguf;
use dalinar_testkit::fakes::model_source::paired_source;
use dalinar_testkit::flows::{create_profile, download, install, start_instance, wait_state};
use dalinar_testkit::{
    FakeContainerRuntime, FakeDeviceProbe, FakeModelSource, FakeRepo, TestHarness,
};
use serde_json::{Value, json};

/// Fake Tiny (with its Vision Projector) and Tiny (without one).
fn vision_source() -> FakeModelSource {
    paired_source().with(
        FakeRepo::new("dalinar-test/Tiny-GGUF")
            .base_model("dalinar-test/Tiny")
            .gguf(
                "tiny-Q4_K_M.gguf",
                gguf("llama").file_type(15).filler(4_000),
            ),
    )
}

/// `POST /api/vision-options` for a draft Launch Profile.
async fn vision_options(svc: &TestHarness, body: Value) -> (u16, Value) {
    let resp = svc.post("/api/vision-options", &body).await;
    (resp.status().as_u16(), resp.json().await.unwrap())
}

/// The toggle is on when the Model has a Vision Projector and the Engine
/// supports vision; it is greyed out with a reason when either is missing.
#[tokio::test]
async fn the_read_pictures_toggle_follows_the_model_and_the_engine() {
    let svc = TestHarness::builder()
        .fake_engine()
        .model_source(vision_source())
        .start()
        .await;
    install(&svc, "fake-engine", "vulkan").await;
    let model = download(&svc, "dalinar-test/Fake-Tiny-GGUF", "fake-tiny-Q4_K_M.gguf").await;

    // Model with a projector, Engine with vision support: the toggle is on.
    let (status, v) = vision_options(
        &svc,
        json!({ "engine_id": "fake-engine", "build_id": "vulkan", "model_id": model }),
    )
    .await;
    assert_eq!(status, 200, "{v:#}");
    assert_eq!(v["enabled"], json!(true), "{v:#}");
    assert!(v["reason"].is_null(), "{v:#}");

    // A Model with no Vision Projector: greyed out, reason names the Model.
    let plain = download(&svc, "dalinar-test/Tiny-GGUF", "tiny-Q4_K_M.gguf").await;
    let (status, v) = vision_options(
        &svc,
        json!({ "engine_id": "fake-engine", "build_id": "vulkan", "model_id": plain }),
    )
    .await;
    assert_eq!(status, 200, "{v:#}");
    assert_eq!(v["enabled"], json!(false), "{v:#}");
    let reason = v["reason"].as_str().unwrap_or_default();
    assert!(
        reason.to_ascii_lowercase().contains("projector"),
        "{reason}"
    );

    // An Engine with no vision support: greyed out, reason names the Engine.
    let no_vision = fake_engine_with(|m| {
        m.replace(
            "supported = true\nargs = [\"--projector\", \"{vision_projector}\"]",
            "supported = false",
        )
        .replace(
            "vision_projectors = [\n  { id = \"fake-tiny-mmproj\", name = \"Fake Tiny projector\", source = { kind = \"huggingface\", repo = \"dalinar-test/Fake-Tiny-GGUF\", path = \"mmproj-F16.gguf\" } },\n]",
            "vision_projectors = []",
        )
    });
    let svc2 = TestHarness::builder()
        .engine_manifest(no_vision)
        .model_source(vision_source())
        .start()
        .await;
    install(&svc2, "fake-engine", "vulkan").await;
    let model2 = download(
        &svc2,
        "dalinar-test/Fake-Tiny-GGUF",
        "fake-tiny-Q4_K_M.gguf",
    )
    .await;
    let (status, v) = vision_options(
        &svc2,
        json!({ "engine_id": "fake-engine", "build_id": "vulkan", "model_id": model2 }),
    )
    .await;
    assert_eq!(status, 200, "{v:#}");
    assert_eq!(v["enabled"], json!(false), "{v:#}");
    let reason = v["reason"].as_str().unwrap_or_default();
    assert!(reason.contains("Engine"), "{reason}");
}

/// Toggle on: the launch command gets the manifest's vision args with
/// `{vision_projector}` filled to the projector's path in the container.
#[tokio::test]
async fn read_pictures_on_passes_the_projector_to_the_engine() {
    let rt = FakeContainerRuntime::new();
    let svc = TestHarness::builder()
        .fake_engine()
        .model_source(vision_source())
        .container_runtime(rt.clone())
        .device_probe(FakeDeviceProbe::new(fake_host(vec![r9700(0)])))
        .start()
        .await;
    install(&svc, "fake-engine", "vulkan").await;
    let model = download(&svc, "dalinar-test/Fake-Tiny-GGUF", "fake-tiny-Q4_K_M.gguf").await;
    let p = create_profile(
        &svc,
        json!({
            "engine_id": "fake-engine",
            "build_id": "vulkan",
            "model_id": model,
            "devices": ["0000:03:00.0"],
            "context_length": 8192,
            "read_pictures": true,
        }),
    )
    .await;
    let mut events = svc.events().await;
    let i = start_instance(&svc, p["id"].as_str().unwrap()).await;
    wait_state(&mut events, i["id"].as_str().unwrap(), "ready").await;

    let c = rt.containers().pop().unwrap();
    let idx = c
        .spec
        .args
        .iter()
        .position(|a| a == "--projector")
        .unwrap_or_else(|| panic!("no --projector in {:#?}", c.spec.args));
    assert_eq!(
        c.spec.args[idx + 1],
        "/models/dalinar-test/Fake-Tiny/fake-tiny-Q4_K_M/mmproj-F16.gguf"
    );
}

/// SPEC-A-7: extra arguments come last, after the vision args too, so a
/// flag the user typed wins over the one Dalinar renders.
#[tokio::test]
async fn extra_arguments_come_after_the_vision_args() {
    let rt = FakeContainerRuntime::new();
    let svc = TestHarness::builder()
        .fake_engine()
        .model_source(vision_source())
        .container_runtime(rt.clone())
        .device_probe(FakeDeviceProbe::new(fake_host(vec![r9700(0)])))
        .start()
        .await;
    install(&svc, "fake-engine", "vulkan").await;
    let model = download(&svc, "dalinar-test/Fake-Tiny-GGUF", "fake-tiny-Q4_K_M.gguf").await;
    let p = create_profile(
        &svc,
        json!({
            "engine_id": "fake-engine",
            "build_id": "vulkan",
            "model_id": model,
            "devices": ["0000:03:00.0"],
            "context_length": 8192,
            "read_pictures": true,
            "extra_args": "--projector /models/mine.gguf",
        }),
    )
    .await;
    let mut events = svc.events().await;
    let i = start_instance(&svc, p["id"].as_str().unwrap()).await;
    wait_state(&mut events, i["id"].as_str().unwrap(), "ready").await;

    let args = rt.containers().pop().unwrap().spec.args;
    assert_eq!(
        &args[args.len() - 2..],
        ["--projector", "/models/mine.gguf"],
        "the user's flag is last: {args:#?}"
    );
    assert_eq!(args.iter().filter(|a| *a == "--projector").count(), 2);
}

/// The projector's memory counts on the Primary Device of the Footprint
/// Estimate when the toggle is on.
#[tokio::test]
async fn the_estimate_counts_the_projector_on_the_primary_device() {
    let svc = TestHarness::builder()
        .fake_engine()
        .model_source(vision_source())
        .device_probe(FakeDeviceProbe::new(fake_host(vec![r9700(0)])))
        .start()
        .await;
    install(&svc, "fake-engine", "vulkan").await;
    let model = download(&svc, "dalinar-test/Fake-Tiny-GGUF", "fake-tiny-Q4_K_M.gguf").await;
    let library: Value = svc.get_json("/api/library").await;
    let projector = library["families"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|f| f["models"].as_array().unwrap().iter())
        .find(|m| m["id"] == json!(model))
        .unwrap()["vision_projector"]["size_bytes"]
        .as_u64()
        .unwrap();
    assert!(projector > 0);

    let resp = svc
        .post(
            "/api/footprint-estimates",
            &json!({
                "engine_id": "fake-engine",
                "build_id": "vulkan",
                "model_id": model,
                "devices": ["0000:03:00.0"],
                "context_length": 8192,
                "read_pictures": true,
            }),
        )
        .await;
    let status = resp.status().as_u16();
    let est: Value = resp.json().await.unwrap();
    assert_eq!(status, 200, "{est:#}");
    assert_eq!(
        est["devices"][0]["projector_bytes"],
        json!(projector),
        "{est:#}"
    );
}

/// OpenAI-style image content in a chat request passes through the Gateway
/// to the Instance unchanged.
#[tokio::test]
async fn a_chat_request_with_an_image_reaches_the_instance_through_the_gateway() {
    let rt = FakeContainerRuntime::new();
    let svc = TestHarness::builder()
        .fake_engine()
        .model_source(vision_source())
        .container_runtime(rt.clone())
        .device_probe(FakeDeviceProbe::new(fake_host(vec![r9700(0)])))
        .start()
        .await;
    install(&svc, "fake-engine", "vulkan").await;
    let model = download(&svc, "dalinar-test/Fake-Tiny-GGUF", "fake-tiny-Q4_K_M.gguf").await;
    let p = create_profile(
        &svc,
        json!({
            "name": "vision",
            "engine_id": "fake-engine",
            "build_id": "vulkan",
            "model_id": model,
            "devices": ["0000:03:00.0"],
            "context_length": 8192,
            "read_pictures": true,
        }),
    )
    .await;
    let mut events = svc.events().await;
    let i = start_instance(&svc, p["id"].as_str().unwrap()).await;
    wait_state(&mut events, i["id"].as_str().unwrap(), "ready").await;

    let request = json!({
        "model": "vision",
        "messages": [{ "role": "user", "content": [
            { "type": "text", "text": "What is in this picture?" },
            { "type": "image_url", "image_url": { "url": "data:image/png;base64,AAAA" } },
        ] }],
    });
    let reply: Value = svc.post_json("/v1/chat/completions", &request).await;
    assert_eq!(reply["object"], "chat.completion", "{reply:#}");

    let reqs = rt.engine_requests();
    assert_eq!(reqs.len(), 1, "{reqs:#?}");
    assert_eq!(
        reqs[0].body, request,
        "the image content reaches the Instance unchanged"
    );
}

/// SPEC-B-9: saving holds "read pictures" to the same rules as
/// `/api/vision-options`, and the estimate counts a projector only when the
/// toggle could be on.
#[tokio::test]
async fn read_pictures_is_refused_on_save_and_not_estimated_when_unavailable() {
    let svc = TestHarness::builder()
        .fake_engine()
        .model_source(vision_source())
        .device_probe(FakeDeviceProbe::new(fake_host(vec![r9700(0)])))
        .start()
        .await;
    install(&svc, "fake-engine", "vulkan").await;
    let with_projector =
        download(&svc, "dalinar-test/Fake-Tiny-GGUF", "fake-tiny-Q4_K_M.gguf").await;
    let plain = download(&svc, "dalinar-test/Tiny-GGUF", "tiny-Q4_K_M.gguf").await;
    let draft = |model: &str, read: bool| {
        json!({
            "engine_id": "fake-engine",
            "build_id": "vulkan",
            "model_id": model,
            "devices": ["0000:03:00.0"],
            "context_length": 8192,
            "read_pictures": read,
        })
    };

    // Create: refused with the vision-options reason.
    let resp = svc.post("/api/launch-profiles", &draft(&plain, true)).await;
    let status = resp.status().as_u16();
    let err: Value = resp.json().await.unwrap();
    assert_eq!(status, 422, "{err:#}");
    assert_eq!(err["error"]["code"], "read_pictures_unavailable", "{err:#}");
    assert!(
        err["error"]["message"]
            .as_str()
            .unwrap()
            .contains("Vision Projector"),
        "{err:#}"
    );

    // Edit: switching read pictures on for a Model without a projector is
    // refused; switching the Model under a kept toggle turns it off.
    let p = create_profile(&svc, draft(&with_projector, true)).await;
    let id = p["id"].as_str().unwrap();
    let off = create_profile(&svc, draft(&plain, false)).await;
    let resp = svc
        .put(
            &format!("/api/launch-profiles/{}", off["id"].as_str().unwrap()),
            &json!({ "read_pictures": true }),
        )
        .await;
    assert_eq!(resp.status().as_u16(), 422);
    let resp = svc
        .put(
            &format!("/api/launch-profiles/{id}"),
            &json!({ "model_id": plain }),
        )
        .await;
    let status = resp.status().as_u16();
    let edited: Value = resp.json().await.unwrap();
    assert_eq!(status, 200, "{edited:#}");
    assert_eq!(edited["read_pictures"], false, "{edited:#}");

    // The estimate: no projector for a Model that can't read pictures.
    let resp = svc
        .post("/api/footprint-estimates", &draft(&plain, true))
        .await;
    let est: Value = resp.json().await.unwrap();
    assert_eq!(est["devices"][0]["projector_bytes"], json!(0), "{est:#}");
}
