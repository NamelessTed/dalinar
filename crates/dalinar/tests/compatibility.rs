//! Compatibility both ways (08): the resolver answers "what can this Engine
//! run" and "what can run this Model" from the Engine Manifest schema alone
//! — no per-Engine code. Incompatible options come back greyed-out with a
//! human-readable reason, never hidden; every pairing carries its Support
//! Level; unverified Models are uncertain, not blocked.

use dalinar_testkit::TestHarness;
use dalinar_testkit::fakes::engines::fake_engine_with;
use dalinar_testkit::fakes::gguf::gguf;
use dalinar_testkit::{FakeModelSource, FakeRepo};
use serde_json::{Value, json};

async fn compat(svc: &TestHarness, body: &Value) -> (u16, Value) {
    let resp = svc.post("/api/compatibility", body).await;
    (resp.status().as_u16(), resp.json::<Value>().await.unwrap())
}

async fn download(svc: &TestHarness, repo_id: &str, file: &str) {
    let mut events = svc.events().await;
    let started: Value = svc
        .post_json(
            "/api/downloads",
            &json!({ "repo_id": repo_id, "file": file }),
        )
        .await;
    let id = started["id"].as_str().unwrap().to_owned();
    loop {
        let all = events.next_of("downloads").await;
        let d = all["downloads"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["id"] == id)
            .cloned();
        if let Some(d) = d {
            assert_ne!(d["state"], "failed", "{d:#}");
            if d["state"] == "completed" {
                return;
            }
        }
    }
}

fn entry(models: &Value, id: &str) -> Value {
    models
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == id)
        .unwrap_or_else(|| panic!("no `{id}` in {models:#}"))
        .clone()
}

/// The Engine view lists its Paired Models, each with its own Support
/// Level, and a Paired Model limited to Builds says which.
#[tokio::test]
async fn engine_view_lists_paired_models_with_their_support_levels() {
    let svc = TestHarness::builder().fake_engine().start().await;
    let (status, body) = compat(&svc, &json!({ "engine_id": "fake-engine" })).await;
    assert_eq!(status, 200, "{body:#}");
    assert_eq!(body["direction"], "engine");
    assert_eq!(body["engine"]["id"], "fake-engine");
    assert_eq!(body["engine"]["support_level"], "supported");
    let models = body["models"].as_array().unwrap();
    assert_eq!(models.iter().filter(|m| m["kind"] == "paired").count(), 2);

    // Fake Tiny: supported, runs on every Build (empty list).
    let tiny = entry(&body["models"], "fake-tiny-q4");
    assert_eq!(tiny["kind"], "paired");
    assert_eq!(tiny["status"], "compatible");
    assert_eq!(tiny["support_level"], "supported");
    assert_eq!(tiny["builds"].as_array().unwrap().len(), 0);

    // Fake Off-site: beta, limited to the ROCm Build.
    let offsite = entry(&body["models"], "fake-offsite");
    assert_eq!(offsite["support_level"], "beta");
    assert_eq!(offsite["builds"], json!(["rocm"]));
}

/// The Engine view also lists the Library Models it can run: kind
/// `library`, installed, with the Engine's Support Level.
#[tokio::test]
async fn engine_view_lists_compatible_library_models() {
    let source = FakeModelSource::new();
    source.add(
        FakeRepo::new("Qwen/ChatSailor-7B-GGUF")
            .base_model("Qwen/ChatSailor-7B")
            .architecture("qwen2")
            .gguf(
                "chat-sailor-7b-q4.gguf",
                gguf("qwen2").file_type(15).filler(8_000),
            ),
    );
    let svc = TestHarness::builder()
        .fake_engine()
        .model_source(source.clone())
        .start()
        .await;
    download(&svc, "Qwen/ChatSailor-7B-GGUF", "chat-sailor-7b-q4.gguf").await;

    let (status, body) = compat(&svc, &json!({ "engine_id": "fake-engine" })).await;
    assert_eq!(status, 200, "{body:#}");
    let lib: Value = svc.get_json("/api/library").await;
    let id = lib["families"][0]["models"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let qwen = entry(&body["models"], &id);
    assert_eq!(qwen["kind"], "library");
    assert_eq!(qwen["status"], "compatible");
    assert_eq!(qwen["support_level"], "supported");
    assert_eq!(qwen["installed"], true);
    assert_eq!(qwen["family"], "Qwen/ChatSailor-7B");
}

/// A Model the Engine can't read comes back greyed out with a
/// human-readable reason, not hidden.
#[tokio::test]
async fn engine_view_greys_out_models_the_engine_cannot_read() {
    let source = FakeModelSource::new();
    source.add(
        FakeRepo::new("Qwen/ChatSailor-7B-GGUF")
            .base_model("Qwen/ChatSailor-7B")
            .architecture("qwen2")
            .gguf(
                "chat-sailor-7b-q4.gguf",
                gguf("qwen2").file_type(15).filler(8_000),
            ),
    );
    let safetensors_only = fake_engine_with(|m| {
        let mut m = m.replace(
            "formats = [\"gguf\", \"safetensors\"]",
            "formats = [\"safetensors\"]",
        );
        while m.contains("format = \"gguf\"") {
            m = m.replace("format = \"gguf\"", "format = \"safetensors\"");
        }
        m
    });
    let svc = TestHarness::builder()
        .engine_manifest(safetensors_only)
        .model_source(source.clone())
        .start()
        .await;
    download(&svc, "Qwen/ChatSailor-7B-GGUF", "chat-sailor-7b-q4.gguf").await;

    let (status, body) = compat(&svc, &json!({ "engine_id": "fake-engine" })).await;
    assert_eq!(status, 200, "{body:#}");
    let lib: Value = svc.get_json("/api/library").await;
    let id = lib["families"][0]["models"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let qwen = entry(&body["models"], &id);
    assert_eq!(qwen["status"], "incompatible");
    assert_eq!(
        qwen["reason"],
        "Fake Engine can't run chat-sailor-7b-q4: it reads SAFETENSORS Models"
    );
}

/// An Engine that names architectures greys out Models of other
/// architectures, with a reason.
#[tokio::test]
async fn engine_view_greys_out_models_of_other_architectures() {
    let source = FakeModelSource::new();
    source.add(
        FakeRepo::new("Qwen/ChatSailor-7B-GGUF")
            .base_model("Qwen/ChatSailor-7B")
            .architecture("qwen2")
            .gguf(
                "chat-sailor-7b-q4.gguf",
                gguf("qwen2").file_type(15).filler(8_000),
            ),
    );
    let qwen3_only = fake_engine_with(|m| {
        m.replace(
            "formats = [\"gguf\", \"safetensors\"]",
            "formats = [\"gguf\", \"safetensors\"]\narchitectures = [\"qwen3\"]",
        )
    });
    let svc = TestHarness::builder()
        .engine_manifest(qwen3_only)
        .model_source(source.clone())
        .start()
        .await;
    download(&svc, "Qwen/ChatSailor-7B-GGUF", "chat-sailor-7b-q4.gguf").await;

    let (status, body) = compat(&svc, &json!({ "engine_id": "fake-engine" })).await;
    assert_eq!(status, 200, "{body:#}");
    let lib: Value = svc.get_json("/api/library").await;
    let id = lib["families"][0]["models"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let qwen = entry(&body["models"], &id);
    assert_eq!(qwen["status"], "incompatible");
    assert_eq!(
        qwen["reason"],
        "Fake Engine accepts Models of architecture qwen3; chat-sailor-7b-q4 is qwen2"
    );
}

/// An unverified Model is uncertain, not blocked: the Engine view lists it
/// with an `uncertain` status and a reason.
#[tokio::test]
async fn engine_view_marks_unverified_models_uncertain() {
    let svc = TestHarness::builder().fake_engine().start().await;
    let folder = tempfile::tempdir().unwrap();
    let model = folder.path().join("Mystery-7B-Q5_K_M.gguf");
    std::fs::write(&model, gguf("llama").file_type(17).filler(4_000).bytes()).unwrap();
    dalinar_testkit::flows::import(
        &svc,
        &json!({
            "models": [{ "files": [model], "name": "Mystery-7B-Q5_K_M", "unverified": true }],
        }),
    )
    .await;

    let lib: Value = svc.get_json("/api/library").await;
    let id = lib["families"][0]["models"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (status, body) = compat(&svc, &json!({ "engine_id": "fake-engine" })).await;
    assert_eq!(status, 200, "{body:#}");
    let mystery = entry(&body["models"], &id);
    assert_eq!(mystery["status"], "uncertain");
    assert_eq!(
        mystery["reason"],
        "This Model's identity is unverified, so compatibility can't be confirmed"
    );
}

fn engine(engines: &Value, id: &str) -> Value {
    engines
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["id"] == id)
        .unwrap_or_else(|| panic!("no engine `{id}` in {engines:#}"))
        .clone()
}

fn build(builds: &Value, id: &str) -> Value {
    builds
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["id"] == id)
        .unwrap_or_else(|| panic!("no build `{id}` in {builds:#}"))
        .clone()
}

/// The Model view lists every Engine and Build, installed and available,
/// each with its Support Level; a Build no Device on this Host runs is
/// greyed out with a reason.
#[tokio::test]
async fn model_view_lists_engines_and_builds_with_support_levels() {
    let source = FakeModelSource::new();
    source.add(
        FakeRepo::new("Qwen/ChatSailor-7B-GGUF")
            .base_model("Qwen/ChatSailor-7B")
            .architecture("qwen2")
            .gguf(
                "chat-sailor-7b-q4.gguf",
                gguf("qwen2").file_type(15).filler(8_000),
            ),
    );
    let svc = TestHarness::builder()
        .fake_engine()
        .model_source(source.clone())
        .start()
        .await;
    download(&svc, "Qwen/ChatSailor-7B-GGUF", "chat-sailor-7b-q4.gguf").await;
    // Wait for it: an install finishes in the background.
    dalinar_testkit::flows::install(&svc, "fake-engine", "vulkan").await;

    let lib: Value = svc.get_json("/api/library").await;
    let id = lib["families"][0]["models"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (status, body) = compat(&svc, &json!({ "model_id": id })).await;
    assert_eq!(status, 200, "{body:#}");
    assert_eq!(body["direction"], "model");
    assert_eq!(body["model"]["id"], id);
    assert_eq!(body["model"]["family_id"], "Qwen/ChatSailor-7B");
    assert_eq!(body["model"]["verified"], true);

    let fake = engine(&body["engines"], "fake-engine");
    assert_eq!(fake["available"], true);
    assert_eq!(fake["status"], "compatible");
    assert_eq!(fake["support_level"], "supported");

    let vulkan = build(&fake["builds"], "vulkan");
    assert_eq!(vulkan["installed"], true);
    assert_eq!(vulkan["status"], "compatible");
    assert_eq!(vulkan["support_level"], "supported");

    // The Host has no gfx1200/gfx1201 Device: the ROCm Build is greyed
    // out with the reason, not hidden.
    let rocm = build(&fake["builds"], "rocm");
    assert_eq!(rocm["installed"], false);
    assert_eq!(rocm["support_level"], "beta");
    assert_eq!(rocm["status"], "incompatible");
    assert_eq!(
        rocm["reason"],
        "Fake Engine ROCm doesn't run on any Device on this Host (needs gfx1200, gfx1201)"
    );
}

/// The Family view shows every Engine that can run some Model in the
/// Family, naming the Models it can run; Engines that can't are greyed
/// out with a reason, not hidden.
#[tokio::test]
async fn family_view_shows_engines_that_can_run_some_model_in_the_family() {
    let source = FakeModelSource::new();
    source.add(
        FakeRepo::new("Qwen/ChatSailor-7B-GGUF")
            .base_model("Qwen/ChatSailor-7B")
            .architecture("qwen3")
            .gguf(
                "chat-sailor-7b-q4.gguf",
                gguf("qwen3").file_type(15).filler(8_000),
            ),
    );
    source.add(
        FakeRepo::new("ggml-org/gemma-4-E2B-it-GGUF")
            .base_model("google/gemma-4-E2B-it")
            .architecture("gemma4")
            .gguf("gemma-4-E2B-it-Q8_0.gguf", gguf("gemma4").filler(5_000)),
    );
    let qwen3_only = fake_engine_with(|m| {
        m.replace(
            "formats = [\"gguf\", \"safetensors\"]",
            "formats = [\"gguf\", \"safetensors\"]\narchitectures = [\"qwen3\"]",
        )
    });
    let svc = TestHarness::builder()
        .engine_manifest(qwen3_only)
        .model_source(source.clone())
        .start()
        .await;
    download(&svc, "Qwen/ChatSailor-7B-GGUF", "chat-sailor-7b-q4.gguf").await;
    download(
        &svc,
        "ggml-org/gemma-4-E2B-it-GGUF",
        "gemma-4-E2B-it-Q8_0.gguf",
    )
    .await;

    // The Qwen family: Fake Engine can run its Model.
    let (status, body) = compat(&svc, &json!({ "family_id": "Qwen/ChatSailor-7B" })).await;
    assert_eq!(status, 200, "{body:#}");
    assert_eq!(body["direction"], "family");
    assert_eq!(body["family"]["id"], "Qwen/ChatSailor-7B");
    let fake = engine(&body["engines"], "fake-engine");
    assert_eq!(fake["status"], "compatible");
    assert_eq!(fake["models"].as_array().unwrap().len(), 1);

    // The Gemma family: Fake Engine can't run it, greyed out with a reason.
    let (status, body) = compat(&svc, &json!({ "family_id": "google/gemma-4-E2B-it" })).await;
    assert_eq!(status, 200, "{body:#}");
    let fake = engine(&body["engines"], "fake-engine");
    assert_eq!(fake["status"], "incompatible");
    assert_eq!(
        fake["reason"],
        "Fake Engine accepts Models of architecture qwen3; gemma-4-E2B-it-Q8_0 is gemma4"
    );
    assert_eq!(fake["models"].as_array().unwrap().len(), 0);
}

/// An unverified Model is uncertain from the Model side too: its Engines
/// are listed as uncertain, not blocked.
#[tokio::test]
async fn model_view_marks_unverified_models_uncertain() {
    let svc = TestHarness::builder().fake_engine().start().await;
    let folder = tempfile::tempdir().unwrap();
    let model = folder.path().join("Mystery-7B-Q5_K_M.gguf");
    std::fs::write(&model, gguf("llama").file_type(17).filler(4_000).bytes()).unwrap();
    dalinar_testkit::flows::import(
        &svc,
        &json!({
            "models": [{ "files": [model], "name": "Mystery-7B-Q5_K_M", "unverified": true }],
        }),
    )
    .await;

    let lib: Value = svc.get_json("/api/library").await;
    let id = lib["families"][0]["models"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (status, body) = compat(&svc, &json!({ "model_id": id })).await;
    assert_eq!(status, 200, "{body:#}");
    assert_eq!(body["model"]["verified"], false);
    let fake = engine(&body["engines"], "fake-engine");
    assert_eq!(fake["status"], "uncertain");
    assert_eq!(
        fake["reason"],
        "This Model's identity is unverified, so compatibility can't be confirmed"
    );
}

/// SPEC-A-3: saving a Launch Profile asks the same question the resolver
/// answers, so a Model the resolver calls Incompatible (its architecture
/// isn't one the Engine accepts) can't be saved or launched either.
#[tokio::test]
async fn a_profile_with_a_model_of_an_architecture_the_engine_refuses_is_not_saved() {
    let source = FakeModelSource::new().with(
        FakeRepo::new("Qwen/ChatSailor-7B-GGUF")
            .architecture("qwen2")
            .gguf(
                "chat-sailor-7b-q4.gguf",
                gguf("qwen2").file_type(15).filler(8_000),
            ),
    );
    let qwen3_only = fake_engine_with(|m| {
        m.replace(
            "formats = [\"gguf\", \"safetensors\"]",
            "formats = [\"gguf\", \"safetensors\"]\narchitectures = [\"qwen3\"]",
        )
    });
    let svc = TestHarness::builder()
        .engine_manifest(qwen3_only)
        .model_source(source)
        .device_probe(dalinar_testkit::FakeDeviceProbe::new(
            dalinar_testkit::fakes::devices::fake_host(vec![
                dalinar_testkit::fakes::devices::r9700(0),
            ]),
        ))
        .start()
        .await;
    dalinar_testkit::flows::install(&svc, "fake-engine", "vulkan").await;
    download(&svc, "Qwen/ChatSailor-7B-GGUF", "chat-sailor-7b-q4.gguf").await;
    let lib: Value = svc.get_json("/api/library").await;
    let model = lib["families"][0]["models"][0]["id"].as_str().unwrap();
    let host: Value = svc.get_json("/api/host").await;
    let device = host["devices"][0]["id"].as_str().unwrap();

    let resp = svc
        .post(
            "/api/launch-profiles",
            &json!({
                "name": "sailor", "engine_id": "fake-engine", "build_id": "vulkan",
                "model_id": model, "devices": [device], "context_length": 4096,
            }),
        )
        .await;
    assert_eq!(resp.status().as_u16(), 422);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["code"], "model_incompatible", "{body:#}");
    assert_eq!(
        body["error"]["message"],
        "Fake Engine accepts Models of architecture qwen3; chat-sailor-7b-q4 is qwen2"
    );
}

/// SPEC-A-4: on a Host where the ROCm Build runs on no Device, the Engine
/// view says so for the Build and for the Paired Model limited to it.
#[tokio::test]
async fn engine_view_greys_out_builds_and_paired_models_this_host_cannot_run() {
    use dalinar_testkit::FakeDeviceProbe;
    use dalinar_testkit::fakes::devices::{fake_host, radeon_610m};
    let svc = TestHarness::builder()
        .fake_engine()
        .device_probe(FakeDeviceProbe::new(fake_host(vec![radeon_610m(0)])))
        .start()
        .await;
    let (status, body) = compat(&svc, &json!({ "engine_id": "fake-engine" })).await;
    assert_eq!(status, 200, "{body:#}");
    let builds = &body["engine"]["builds"];
    assert_eq!(
        entry(builds, "vulkan")["status"],
        "compatible",
        "{builds:#}"
    );
    let rocm = entry(builds, "rocm");
    assert_eq!(rocm["status"], "incompatible", "{rocm:#}");
    assert!(
        rocm["reason"].as_str().unwrap().contains("doesn't run"),
        "{rocm:#}"
    );

    assert_eq!(
        entry(&body["models"], "fake-tiny-q4")["status"],
        "compatible"
    );
    let offsite = entry(&body["models"], "fake-offsite");
    assert_eq!(offsite["status"], "incompatible", "{offsite:#}");
    assert!(
        offsite["reason"].as_str().unwrap().contains("ROCm"),
        "{offsite:#}"
    );
}

/// SPEC-A-4: an unverified Model is uncertain, but a Build that runs on no
/// Device is still incompatible: the worse of the two statuses wins.
#[tokio::test]
async fn model_view_keeps_a_build_that_cannot_run_incompatible_for_an_unverified_model() {
    use dalinar_testkit::FakeDeviceProbe;
    use dalinar_testkit::fakes::devices::{fake_host, radeon_610m};
    let svc = TestHarness::builder()
        .fake_engine()
        .device_probe(FakeDeviceProbe::new(fake_host(vec![radeon_610m(0)])))
        .start()
        .await;
    let folder = tempfile::tempdir().unwrap();
    let model = folder.path().join("Mystery-7B-Q5_K_M.gguf");
    std::fs::write(&model, gguf("llama").file_type(17).filler(4_000).bytes()).unwrap();
    dalinar_testkit::flows::import(
        &svc,
        &json!({
            "models": [{ "files": [model], "name": "Mystery-7B-Q5_K_M", "unverified": true }],
        }),
    )
    .await;
    let lib: Value = svc.get_json("/api/library").await;
    let id = lib["families"][0]["models"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (_, body) = compat(&svc, &json!({ "model_id": id })).await;
    let fake = engine(&body["engines"], "fake-engine");
    assert_eq!(fake["status"], "uncertain", "{fake:#}");
    assert_eq!(
        entry(&fake["builds"], "vulkan")["status"],
        "uncertain",
        "{fake:#}"
    );
    assert_eq!(
        entry(&fake["builds"], "rocm")["status"],
        "incompatible",
        "{fake:#}"
    );
}

/// SPEC-A-4: a downloaded Paired Model keeps the Paired Model's Support
/// Level in the Library rows, not the Engine's.
#[tokio::test]
async fn a_downloaded_beta_paired_model_is_beta_in_the_library_rows() {
    let beta = fake_engine_with(|m| {
        m.replacen(
            "family = \"Fake-Tiny\"\nformat = \"gguf\"\nsupport_level = \"supported\"",
            "family = \"Fake-Tiny\"\nformat = \"gguf\"\nsupport_level = \"beta\"",
            1,
        )
    });
    let svc = TestHarness::builder()
        .engine_manifest(beta)
        .model_source(dalinar_testkit::fakes::model_source::paired_source())
        .start()
        .await;
    let mut events = svc.events().await;
    let started: Value = svc
        .post_json(
            "/api/downloads",
            &json!({ "engine_id": "fake-engine", "paired_model_id": "fake-tiny-q4" }),
        )
        .await;
    let id = started["id"].as_str().unwrap().to_owned();
    let model_id = loop {
        let all = events.next_of("downloads").await;
        if let Some(d) = all["downloads"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["id"] == id)
            && d["state"] == "completed"
        {
            break d["model_id"].as_str().unwrap().to_owned();
        }
    };
    let (_, body) = compat(&svc, &json!({ "engine_id": "fake-engine" })).await;
    assert_eq!(
        entry(&body["models"], "fake-tiny-q4")["support_level"],
        "beta"
    );
    let row = entry(&body["models"], &model_id);
    assert_eq!(row["kind"], "library");
    assert_eq!(row["support_level"], "beta", "{row:#}");
}

/// The fake Engine plus llama.cpp's DFlash Drafter Method (`kind = "dflash"`,
/// as `crates/dalinar/engines/llama-cpp.toml` declares it), so a Drafter
/// recognised only by its GGUF architecture has a Method to be chosen for.
fn with_dflash_method() -> dalinar::catalog::ManifestFile {
    fake_engine_with(|m| {
        m.replace(
            "[[speculative_methods]]\nid = \"ngram\"",
            "[[speculative_methods]]\nid = \"draft-dflash\"\nkind = \"dflash\"\nname = \"DFlash Draft\"\nneeds_drafter = true\nargs = [\"--spec\", \"dflash\"]\ndrafter_args = [\"--dflash-model\", \"{drafter}\"]\n\n[[speculative_methods]]\nid = \"ngram\"",
        )
    })
}

/// Every Library Model, as `GET /api/library` shows it.
async fn library_rows(svc: &TestHarness) -> Vec<Value> {
    let lib: Value = svc.get_json("/api/library").await;
    lib["families"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|f| f["models"].as_array().unwrap().iter())
        .cloned()
        .collect()
}

/// `POST /api/speculative-options` for a Model, asserting 200.
async fn speculative_options(svc: &TestHarness, body: Value) -> Value {
    let resp = svc.post("/api/speculative-options", &body).await;
    let status = resp.status().as_u16();
    let v: Value = resp.json().await.unwrap();
    assert_eq!(status, 200, "{v:#}");
    v
}

/// 42: the GGUF architecture is a fallback signal for a Drafter. A bare
/// `dflash` GGUF with no `drafter` metadata is greyed out in the main-Model
/// offering (with the architecture as the reason), saving a Profile with it
/// as the Model is refused, and it is still offered in the Drafter picker.
#[tokio::test]
async fn a_bare_dflash_model_is_offered_only_as_a_drafter() {
    let source = FakeModelSource::new()
        .with(
            FakeRepo::new("dalinar-test/Inkling-Pro-GGUF")
                .base_model("dalinar-test/Inkling-Pro")
                .gguf(
                    "inkling-pro-Q4_K_M.gguf",
                    gguf("qwen3").file_type(15).filler(6_000),
                ),
        )
        .with(
            FakeRepo::new("dalinar-test/Inkling-Pro-Draft-GGUF")
                .base_model("dalinar-test/Inkling-Pro")
                .gguf(
                    "inkling-pro-draft-Q8_0.gguf",
                    gguf("dflash").file_type(10).filler(2_000),
                ),
        );
    let svc = TestHarness::builder()
        .engine_manifest(with_dflash_method())
        .model_source(source)
        .device_probe(dalinar_testkit::FakeDeviceProbe::new(
            dalinar_testkit::fakes::devices::fake_host(vec![
                dalinar_testkit::fakes::devices::r9700(0),
            ]),
        ))
        .start()
        .await;
    dalinar_testkit::flows::install(&svc, "fake-engine", "vulkan").await;
    download(
        &svc,
        "dalinar-test/Inkling-Pro-GGUF",
        "inkling-pro-Q4_K_M.gguf",
    )
    .await;
    download(
        &svc,
        "dalinar-test/Inkling-Pro-Draft-GGUF",
        "inkling-pro-draft-Q8_0.gguf",
    )
    .await;

    // The fixture really carries no `drafter` metadata: only its header does.
    let rows = library_rows(&svc).await;
    let draft = rows
        .iter()
        .find(|m| m["architecture"] == "dflash")
        .unwrap_or_else(|| panic!("no dflash Model in {rows:?}"));
    assert!(
        draft["drafter"].is_null(),
        "the fixture must have no drafter metadata: {draft:#}"
    );
    let draft_id = draft["id"].as_str().unwrap().to_owned();
    let model = rows.iter().find(|m| m["architecture"] == "qwen3").unwrap();
    let model_id = model["id"].as_str().unwrap().to_owned();
    assert_eq!(
        model["family_id"], draft["family_id"],
        "same Family: {rows:?}"
    );

    // The main-Model offering greys it out, naming the architecture.
    let (status, body) = compat(&svc, &json!({ "engine_id": "fake-engine" })).await;
    assert_eq!(status, 200, "{body:#}");
    let row = entry(&body["models"], &draft_id);
    assert_eq!(row["status"], "incompatible", "{row:#}");
    let reason = row["reason"].as_str().unwrap();
    assert!(reason.contains("Drafter"), "{reason}");
    assert!(reason.contains("dflash"), "{reason}");
    assert_eq!(
        entry(&body["models"], &model_id)["status"],
        "compatible",
        "{body:#}"
    );

    // Still a Drafter for the DFlash method of the Family's Model.
    let spec = speculative_options(
        &svc,
        json!({ "engine_id": "fake-engine", "build_id": "vulkan", "model_id": model_id }),
    )
    .await;
    let method = spec["methods"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == "draft-dflash")
        .unwrap_or_else(|| panic!("no draft-dflash method in {spec:#}"));
    assert_eq!(method["available"], true, "{method:#}");
    assert!(
        method["drafters"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["model_id"] == draft_id),
        "{method:#}"
    );

    // Ticket 33's refusal, now asked against the same signal.
    let host: Value = svc.get_json("/api/host").await;
    let device = host["devices"][0]["id"].as_str().unwrap();
    let resp = svc
        .post(
            "/api/launch-profiles",
            &json!({
                "name": "draft", "engine_id": "fake-engine", "build_id": "vulkan",
                "model_id": draft_id, "devices": [device], "context_length": 4096,
            }),
        )
        .await;
    assert_eq!(resp.status().as_u16(), 422, "{draft_id}");
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["code"], "model_incompatible", "{body:#}");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("Drafter"),
        "{body:#}"
    );
}

/// The controls: a Model with no `drafter` metadata and a runnable
/// architecture is still offered as a main Model and can anchor a Profile,
/// and a Model that carries `drafter` metadata keeps behaving as before.
#[tokio::test]
async fn ordinary_models_and_drafter_metadata_keep_behaving_as_before() {
    use dalinar_testkit::flows::{create_profile, install};

    let svc = TestHarness::builder()
        .fake_engine()
        .model_source(dalinar_testkit::fakes::model_source::paired_source())
        .device_probe(dalinar_testkit::FakeDeviceProbe::new(
            dalinar_testkit::fakes::devices::fake_host(vec![
                dalinar_testkit::fakes::devices::r9700(0),
            ]),
        ))
        .start()
        .await;
    install(&svc, "fake-engine", "vulkan").await;
    let paired = download_paired(
        &svc,
        json!({ "engine_id": "fake-engine", "paired_model_id": "fake-tiny-q4" }),
    )
    .await;
    let plain_id = paired["model_id"].as_str().unwrap().to_owned();
    let drafter_row = download_paired(&svc, json!({ "engine_id": "fake-engine", "paired_model_id": "fake-tiny-q4", "drafter_id": "fake-tiny-draft" })).await;
    let drafter_id = drafter_row["model_id"].as_str().unwrap().to_owned();

    let (status, body) = compat(&svc, &json!({ "engine_id": "fake-engine" })).await;
    assert_eq!(status, 200, "{body:#}");
    assert_eq!(
        entry(&body["models"], &plain_id)["status"],
        "compatible",
        "{body:#}"
    );
    let row = entry(&body["models"], &drafter_id);
    assert_eq!(row["status"], "incompatible", "{row:#}");
    assert!(
        row["reason"]
            .as_str()
            .unwrap()
            .contains("Drafter for Fake-Tiny"),
        "{row:#}"
    );

    // The metadata Drafter is still the Drafter the `draft` method offers.
    let spec = speculative_options(
        &svc,
        json!({ "engine_id": "fake-engine", "build_id": "vulkan", "model_id": plain_id }),
    )
    .await;
    let method = spec["methods"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == "draft")
        .unwrap_or_else(|| panic!("no draft method in {spec:#}"));
    assert!(
        method["drafters"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["model_id"] == drafter_id),
        "{method:#}"
    );

    // The plain Model anchors a Profile.
    let host: Value = svc.get_json("/api/host").await;
    let device = host["devices"][0]["id"].as_str().unwrap();
    let profile = create_profile(
        &svc,
        json!({
            "name": "tiny", "engine_id": "fake-engine", "build_id": "vulkan",
            "model_id": plain_id, "devices": [device], "context_length": 4096,
        }),
    )
    .await;
    assert_eq!(
        profile["model_id"].as_str().unwrap(),
        plain_id,
        "{profile:#}"
    );
}

/// `POST /api/downloads` for a Paired Model (or its Drafter) and wait for
/// it to finish; returns the final download entry.
async fn download_paired(svc: &TestHarness, body: Value) -> Value {
    let mut events = svc.events().await;
    let started: Value = svc.post_json("/api/downloads", &body).await;
    assert!(
        started["id"].is_string(),
        "expected a queued download, got {started:#}"
    );
    let id = started["id"].as_str().unwrap().to_owned();
    loop {
        let all = events.next_of("downloads").await;
        let Some(d) = all["downloads"]
            .as_array()
            .and_then(|ds| ds.iter().find(|d| d["id"] == id))
        else {
            continue;
        };
        if d["state"] == "completed" || d["state"] == "failed" {
            assert_ne!(d["state"], "failed", "{d:#}");
            return d.clone();
        }
    }
}
