//! Paired Models, Speculative Methods and Drafters (16): Paired Models and
//! their Drafters download from where the Engine Manifest says (Hugging
//! Face or a direct URL / release asset) through the download queue; a
//! Drafter is stored as a Model that drafts for a Model Family; the
//! speculative-decoding choice offers only what the Engine supports and the
//! Model allows; the chosen Method and Drafter reach the launch command and
//! the Footprint Estimate. All of it from manifest data, no Engine named in
//! Rust.

use dalinar_testkit::TestHarness;
use dalinar_testkit::fakes::devices::{fake_host, rx9060xt};
use dalinar_testkit::fakes::engines::fake_engine_with;
use dalinar_testkit::fakes::gguf::gguf;
use dalinar_testkit::fakes::model_source::{
    OFFSITE_URL, inkling_repo, paired_source, sample_source, sha256_hex,
};
use dalinar_testkit::flows::{create_profile, download, install, start_instance, wait_state};
use dalinar_testkit::{
    FakeContainerRuntime, FakeDeviceProbe, FakeModelSource, FakeRepo, TestHarnessBuilder,
};
use serde_json::{Value, json};

/// `POST /api/downloads` for a Paired Model (or one of its Drafters) and
/// wait for it to finish; returns the final download entry.
async fn download_paired(svc: &TestHarness, body: Value) -> Value {
    let mut events = svc.events().await;
    let resp = svc.post("/api/downloads", &body).await;
    let status = resp.status().as_u16();
    let started: Value = resp.json().await.unwrap();
    assert_eq!(status, 202, "{started:#}");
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
            return d.clone();
        }
    }
}

/// The Library Model with this id, as `GET /api/library` shows it.
async fn library_model(svc: &TestHarness, id: &str) -> Value {
    let lib: Value = svc.get_json("/api/library").await;
    lib["families"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|f| f["models"].as_array().unwrap().iter())
        .find(|m| m["id"] == id)
        .cloned()
        .unwrap_or_else(|| panic!("no Model {id} in {lib:#}"))
}

/// A Paired Model on Hugging Face downloads through the queue into the
/// Model Family its manifest names.
#[tokio::test]
async fn a_paired_model_downloads_from_hugging_face_into_its_family() {
    let source = paired_source();
    let svc = TestHarness::builder()
        .fake_engine()
        .model_source(source.clone())
        .start()
        .await;
    let d = download_paired(
        &svc,
        json!({ "engine_id": "fake-engine", "paired_model_id": "fake-tiny-q4" }),
    )
    .await;
    assert_eq!(d["state"], "completed", "{d:#}");
    let model = library_model(&svc, d["model_id"].as_str().unwrap()).await;
    assert_eq!(model["family_id"], "Fake-Tiny");
    assert_eq!(model["provenance"]["source"], "huggingface");
    assert_eq!(
        model["provenance"]["repo_id"],
        "dalinar-test/Fake-Tiny-GGUF"
    );
    assert_eq!(model["verified"], true);
    let calls = source.downloads();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0].path, "fake-tiny-Q4_K_M.gguf");
}

/// The fake manifest publishes a placeholder checksum for its off-site
/// Paired Model; tests that want it to verify put the real one in.
const PLACEHOLDER_SHA: &str = "0000000000000000000000000000000000000000000000000000000000000000";

/// A Paired Model hosted outside Hugging Face (a direct URL / release
/// asset) downloads through the same queue: it survives a dropped
/// connection by resuming where it stopped, is checked against the
/// manifest's checksum, and never gets the Hugging Face token.
#[tokio::test]
async fn a_paired_model_downloads_from_a_direct_url_and_resumes_after_a_drop() {
    let source = paired_source();
    let content = source.url_content(OFFSITE_URL);
    let sha = sha256_hex(&content);
    source.interrupt_url(OFFSITE_URL, 1500);
    let svc = TestHarness::builder()
        .engine_manifest(fake_engine_with(|m| m.replace(PLACEHOLDER_SHA, &sha)))
        .model_source(source.clone())
        .start()
        .await;
    svc.put(
        "/api/settings/huggingface-token",
        &json!({ "token": "hf_secret" }),
    )
    .await;
    let d = download_paired(
        &svc,
        json!({ "engine_id": "fake-engine", "paired_model_id": "fake-offsite" }),
    )
    .await;
    assert_eq!(d["state"], "completed", "{d:#}");
    assert_eq!(d["total_bytes"], content.len());
    let model = library_model(&svc, d["model_id"].as_str().unwrap()).await;
    assert_eq!(model["family_id"], "Fake-Offsite");
    assert_eq!(model["provenance"]["source"], "url");
    assert_eq!(model["provenance"]["url"], OFFSITE_URL);
    assert_eq!(model["files"][0]["name"], "fake-offsite.gguf");
    assert_eq!(model["files"][0]["sha256"], sha);

    let calls = source.downloads();
    assert_eq!(calls.len(), 2, "one drop, one resume: {calls:?}");
    assert!(calls.iter().all(|c| c.path == OFFSITE_URL));
    assert_eq!(calls[0].offset, 0);
    assert_eq!(calls[1].offset, 1500);
    assert!(
        calls.iter().all(|c| c.token.is_none()),
        "the Hugging Face token went to another site: {calls:?}"
    );
}

/// What a direct URL serves must match the checksum the manifest
/// publishes; otherwise nothing enters the Library.
#[tokio::test]
async fn a_direct_url_download_that_misses_the_manifest_checksum_fails() {
    let svc = TestHarness::builder()
        .fake_engine()
        .model_source(paired_source())
        .start()
        .await;
    let d = download_paired(
        &svc,
        json!({ "engine_id": "fake-engine", "paired_model_id": "fake-offsite" }),
    )
    .await;
    assert_eq!(d["state"], "failed", "{d:#}");
    assert_eq!(d["error"]["code"], "checksum_mismatch");
    let lib: Value = svc.get_json("/api/library").await;
    assert_eq!(lib["model_count"], 0);
}

/// A Paired Model's Drafter downloads like any Model and is stored as a
/// Model that drafts for the Paired Model's Family, for the kind of
/// Speculative Method the manifest pairs it with.
#[tokio::test]
async fn a_drafter_is_stored_as_a_model_that_drafts_for_its_family() {
    let svc = TestHarness::builder()
        .fake_engine()
        .model_source(paired_source())
        .start()
        .await;
    let d = download_paired(
        &svc,
        json!({
            "engine_id": "fake-engine",
            "paired_model_id": "fake-tiny-q4",
            "drafter_id": "fake-tiny-draft",
        }),
    )
    .await;
    assert_eq!(d["state"], "completed", "{d:#}");
    let drafter = library_model(&svc, d["model_id"].as_str().unwrap()).await;
    assert_eq!(drafter["family_id"], "Fake-Tiny");
    assert_eq!(drafter["drafter"]["family"]["id"], "Fake-Tiny");
    assert_eq!(drafter["drafter"]["kinds"], json!(["draft_model"]));
    assert_eq!(
        drafter["paired"],
        json!({
            "engine_id": "fake-engine",
            "paired_model_id": "fake-tiny-q4",
            "drafter_id": "fake-tiny-draft",
        })
    );

    // Unknown entries are refused with a reason.
    for (body, code) in [
        (
            json!({ "engine_id": "fake-engine", "paired_model_id": "nope" }),
            "paired_model_not_found",
        ),
        (
            json!({ "engine_id": "fake-engine", "paired_model_id": "fake-tiny-q4", "drafter_id": "nope" }),
            "drafter_not_found",
        ),
    ] {
        let resp = svc.post("/api/downloads", &body).await;
        assert_eq!(resp.status(), 404);
        let e: Value = resp.json().await.unwrap();
        assert_eq!(e["error"]["code"], code);
    }
}

/// `POST /api/speculative-options`, asserting 200.
async fn speculative_options(svc: &TestHarness, body: Value) -> Value {
    let resp = svc.post("/api/speculative-options", &body).await;
    let status = resp.status().as_u16();
    let v: Value = resp.json().await.unwrap();
    assert_eq!(status, 200, "{v:#}");
    v
}

fn method<'a>(options: &'a Value, id: &str) -> &'a Value {
    options["methods"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == id)
        .unwrap_or_else(|| panic!("no method {id} in {options:#}"))
}

/// A Library with a plain Model and one whose header declares MTP layers.
fn mtp_source() -> FakeModelSource {
    paired_source()
        .with(
            FakeRepo::new("dalinar-test/Plain-GGUF")
                .base_model("dalinar-test/Plain")
                .gguf(
                    "plain-Q4_K_M.gguf",
                    gguf("llama").file_type(15).filler(3_000),
                ),
        )
        .with(
            FakeRepo::new("dalinar-test/Mtp-GGUF")
                .base_model("dalinar-test/Mtp")
                .gguf(
                    "nextn-model-Q4_K_M.gguf",
                    gguf("glm4moe")
                        .u32("glm4moe.nextn_predict_layers", 1)
                        .file_type(15)
                        .filler(3_000),
                ),
        )
}

/// The speculative-decoding choice lists Off and exactly the Engine's own
/// Speculative Methods, each saying whether it's possible for this Model:
/// MTP only for a Model with MTP heads, a Drafter method only when some
/// Drafter for the Model's Family is known. Impossible ones carry a reason.
#[tokio::test]
async fn the_speculative_choice_offers_only_what_the_engine_and_model_allow() {
    let svc = TestHarness::builder()
        .fake_engine()
        .model_source(mtp_source())
        .start()
        .await;
    let plain = download(&svc, "dalinar-test/Plain-GGUF", "plain-Q4_K_M.gguf").await;
    let mtp = download(&svc, "dalinar-test/Mtp-GGUF", "nextn-model-Q4_K_M.gguf").await;

    let o = speculative_options(
        &svc,
        json!({ "engine_id": "fake-engine", "build_id": "vulkan", "model_id": plain }),
    )
    .await;
    let listed: Vec<Value> = o["methods"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].clone())
        .collect();
    assert_eq!(
        listed,
        [Value::Null, json!("mtp"), json!("draft"), json!("ngram")]
    );
    let off = &o["methods"][0];
    assert_eq!(off["name"], "Off");
    assert_eq!(off["available"], true);

    let m = method(&o, "mtp");
    assert_eq!(m["available"], false);
    assert!(m["reasons"][0].as_str().unwrap().contains("MTP"), "{m:#}");
    let d = method(&o, "draft");
    assert_eq!(d["needs_drafter"], true);
    assert_eq!(d["available"], false, "no Drafter for this Family: {d:#}");
    assert!(
        d["reasons"][0].as_str().unwrap().contains("Drafter"),
        "{d:#}"
    );
    let n = method(&o, "ngram");
    assert_eq!(n["available"], true);
    assert_eq!(n["support_level"], "beta");
    assert_eq!(n["reasons"], json!([]));

    let o = speculative_options(
        &svc,
        json!({ "engine_id": "fake-engine", "build_id": "vulkan", "model_id": mtp }),
    )
    .await;
    assert_eq!(method(&o, "mtp")["available"], true, "{o:#}");
}

/// The fake manifest with a Drafter for the Fake-Offsite Family too, so a
/// Drafter of another Family is in the Library.
fn with_offsite_drafter() -> dalinar::catalog::ManifestFile {
    let line = format!("sha256 = \"{PLACEHOLDER_SHA}\" }}");
    fake_engine_with(|m| {
        m.replace(
            &line,
            &format!(
                "{line}\ndrafters = [{{ id = \"other-draft\", name = \"Other Draft\", \
                 speculative_method = \"draft\", source = {{ kind = \"huggingface\", \
                 repo = \"dalinar-test/Other-GGUF\", path = \"other-draft-Q8_0.gguf\" }} }}]"
            ),
        )
    })
}

/// Choosing a Method that needs a Drafter shows only Drafters for the
/// Model's Family and that Method's kind: the manifest's paired Drafter
/// first as a download, then (once downloaded) as the Library Model, never
/// a Drafter of another Family.
#[tokio::test]
async fn the_drafter_picker_lists_drafters_for_the_models_family_with_a_download() {
    let source = paired_source().with(FakeRepo::new("dalinar-test/Other-GGUF").gguf(
        "other-draft-Q8_0.gguf",
        gguf("llama").file_type(7).filler(1_500),
    ));
    let svc = TestHarness::builder()
        .engine_manifest(with_offsite_drafter())
        .model_source(source)
        .start()
        .await;
    let tiny = download_paired(
        &svc,
        json!({ "engine_id": "fake-engine", "paired_model_id": "fake-tiny-q4" }),
    )
    .await;
    let tiny = tiny["model_id"].as_str().unwrap().to_owned();
    let other = download_paired(
        &svc,
        json!({ "engine_id": "fake-engine", "paired_model_id": "fake-offsite", "drafter_id": "other-draft" }),
    )
    .await;
    assert_eq!(other["state"], "completed", "{other:#}");

    let ask = json!({ "engine_id": "fake-engine", "model_id": tiny });
    let o = speculative_options(&svc, ask.clone()).await;
    let draft = method(&o, "draft");
    assert_eq!(draft["available"], true, "{draft:#}");
    let pickers = draft["drafters"].as_array().unwrap();
    assert_eq!(pickers.len(), 1, "only Fake-Tiny's Drafter: {draft:#}");
    let offer = &pickers[0];
    assert_eq!(offer["name"], "Fake Tiny Draft");
    assert_eq!(offer["installed"], false);
    assert_eq!(offer["model_id"], Value::Null);
    // Methods that need no Drafter have no picker.
    assert_eq!(method(&o, "ngram")["drafters"], json!([]));

    // The inline download is exactly a `POST /api/downloads` body.
    let done = download_paired(&svc, offer["download"].clone()).await;
    assert_eq!(done["state"], "completed", "{done:#}");
    let o = speculative_options(&svc, ask).await;
    let pickers = method(&o, "draft")["drafters"].as_array().unwrap().clone();
    assert_eq!(pickers.len(), 1, "{pickers:#?}");
    assert_eq!(pickers[0]["installed"], true);
    assert_eq!(pickers[0]["model_id"], done["model_id"]);
}

/// The fake manifest with a safetensors Drafter (vLLM-style, loaded by
/// folder) for Fake Tiny: a single named `path` plus `format =
/// "safetensors"`, like `paiton-inkling2mini.toml`'s real DFlash2 Drafter
/// for Inkling 2 Mini. Its repo has no root `SHA256SUMS` (same as that real
/// repo), so routing it into the whole-repo safetensors job (which demands
/// an empty `path`) would fail outright.
fn with_safetensors_drafter() -> dalinar::catalog::ManifestFile {
    let line = "{ id = \"fake-tiny-draft\", name = \"Fake Tiny Draft\", speculative_method = \"draft\", source = { kind = \"huggingface\", repo = \"dalinar-test/Fake-Tiny-GGUF\", path = \"fake-tiny-draft-Q8_0.gguf\" } },";
    fake_engine_with(|m| {
        m.replace(
            line,
            &format!(
                "{line}\n  {{ id = \"safetensors-draft\", name = \"Safetensors Draft\", \
                 speculative_method = \"draft\", format = \"safetensors\", source = {{ kind = \"huggingface\", \
                 repo = \"dalinar-test/Fake-Safetensors-Draft\", path = \"model.safetensors\" }} }},"
            ),
        )
    })
}

/// A safetensors Drafter that names a single `path` (vLLM-style, loaded by
/// folder) downloads just that file plus its repo's `config.json`, never
/// the whole-repo job a plain safetensors Paired Model uses — that job
/// demands an empty `path` and this repo publishes no `SHA256SUMS` for it
/// to check against anyway. Regression for the DFlash2 Drafter download
/// (Paiton `paiton-inkling2mini`) being misrouted there just because
/// `format` matched.
#[tokio::test]
async fn a_safetensors_drafter_with_a_path_downloads_the_file_not_the_whole_repo() {
    let source = paired_source().with(
        FakeRepo::new("dalinar-test/Fake-Safetensors-Draft")
            .file("config.json", "{\"model_type\": \"faketype\"}")
            .file("model.safetensors", vec![9u8; 50_000]),
    );
    let svc = TestHarness::builder()
        .engine_manifest(with_safetensors_drafter())
        .model_source(source)
        .start()
        .await;
    let d = download_paired(
        &svc,
        json!({
            "engine_id": "fake-engine",
            "paired_model_id": "fake-tiny-q4",
            "drafter_id": "safetensors-draft",
        }),
    )
    .await;
    assert_eq!(d["state"], "completed", "{d:#}");
    let drafter = library_model(&svc, d["model_id"].as_str().unwrap()).await;
    assert_eq!(drafter["family_id"], "Fake-Tiny");
    assert_eq!(drafter["drafter"]["family"]["id"], "Fake-Tiny");
}

/// Unsloth's manifest pairs Inkling 2 Mini; when DSpark is chosen, its
/// DSpark Drafter appears in the Drafter picker as a download, and after
/// the download as the installed Library Model.
#[tokio::test]
async fn unsloth_offers_inkling_2_mini_and_its_dspark_drafter() {
    let svc = TestHarness::builder()
        .model_source(FakeModelSource::new().with(inkling_repo()))
        .start()
        .await;

    let detail: Value = svc.get_json("/api/engines/unsloth").await;
    assert_eq!(
        detail["available"], true,
        "problems: {:#}",
        detail["problems"]
    );
    let inkling = detail["paired_models"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == "inkling-2-mini-ud-q4-k-xl")
        .expect("Inkling 2 Mini is a Paired Model")
        .clone();
    assert_eq!(inkling["family"], "Inkling-2-Mini");
    assert_eq!(inkling["drafters"][0]["speculative_method"], "draft-dspark");

    let done = download_paired(
        &svc,
        json!({ "engine_id": "unsloth", "paired_model_id": "inkling-2-mini-ud-q4-k-xl" }),
    )
    .await;
    assert_eq!(done["state"], "completed", "{done:#}");
    let ask = json!({
        "engine_id": "unsloth",
        "build_id": "rocm",
        "model_id": done["model_id"]
    });
    let o = speculative_options(&svc, ask.clone()).await;
    let dspark = method(&o, "draft-dspark");
    assert_eq!(dspark["available"], true, "{dspark:#}");
    let pickers = dspark["drafters"].as_array().unwrap();
    assert_eq!(
        pickers.len(),
        1,
        "only Inkling's DSpark Drafter: {dspark:#}"
    );
    assert_eq!(pickers[0]["name"], "DSpark Inkling 2 Mini Q8_0");
    assert_eq!(pickers[0]["installed"], false);

    let drafter = download_paired(&svc, pickers[0]["download"].clone()).await;
    assert_eq!(drafter["state"], "completed", "{drafter:#}");
    let o = speculative_options(&svc, ask).await;
    let pickers = method(&o, "draft-dspark")["drafters"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(pickers[0]["installed"], true, "{pickers:#?}");
    assert_eq!(pickers[0]["model_id"], drafter["model_id"]);
}

/// The `Mainline_Support/` copies of Inkling 2 Mini (27): each is listed as a
/// separate Paired Model in the Inkling-2-Mini Family, saved as `.gguf` after
/// download, and mainline llama.cpp is compatible with the downloaded Model.
/// The copies are byte-identical to the root quants (LFS oids match), so the
/// sha256 dedupe in `Downloads::enqueue` refuses a second pull of the same
/// bytes — that is correct, not a bug.
#[tokio::test]
async fn mainline_support_inkling_files_are_separate_models_for_mainline() {
    let source = sample_source();
    let svc = TestHarness::builder()
        .fake_engine()
        .model_source(source.clone())
        .start()
        .await;
    // The Unsloth Engine lists the Mainline_Support copies as separate Models
    // in the same Family.
    let detail: Value = svc.get_json("/api/engines/unsloth").await;
    let paired: Vec<(String, String)> = detail["paired_models"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            (
                p["id"].as_str().unwrap().to_owned(),
                p["family"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    for (id, family) in &paired {
        assert_eq!(family, "Inkling-2-Mini", "{id}");
    }
    assert_eq!(paired.len(), 4, "{paired:?}");
    assert!(paired.contains(&(
        "inkling-2-mini-mainline-ud-q4-k-xl".into(),
        "Inkling-2-Mini".into()
    )));
    assert!(paired.contains(&(
        "inkling-2-mini-mainline-ud-q3-k-xl".into(),
        "Inkling-2-Mini".into()
    )));
    // The Mainline_Support copy downloads as its own Model, renamed to `.gguf`.
    let d = download_paired(
        &svc,
        json!({ "engine_id": "unsloth", "paired_model_id": "inkling-2-mini-mainline-ud-q4-k-xl" }),
    )
    .await;
    assert_eq!(d["state"], "completed", "{d:#}");
    let mainline = library_model(&svc, d["model_id"].as_str().unwrap()).await;
    assert_eq!(mainline["family_id"], "Inkling-2-Mini");
    assert_eq!(
        mainline["files"][0]["name"],
        "Inkling-2-Mini-UD-Q4_K_XL-mainline.gguf"
    );
    assert_eq!(mainline["verified"], true);
    // Mainline llama.cpp can read it.
    let reply: Value = svc
        .post("/api/compatibility", &json!({ "model_id": d["model_id"] }))
        .await
        .json()
        .await
        .unwrap();
    let llama = reply["engines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["id"] == "llama-cpp")
        .unwrap();
    assert_eq!(llama["status"], "compatible", "{reply:#}");
}

const GPU: &str = "0000:03:00.0";

/// A service with the fake Engine's Vulkan Build installed, Fake Tiny and
/// its Drafter downloaded, and a plain Model of another Family.
struct Ready {
    svc: TestHarness,
    rt: FakeContainerRuntime,
    tiny: String,
    drafter: String,
    plain: String,
}

async fn ready(builder: TestHarnessBuilder) -> Ready {
    let rt = FakeContainerRuntime::new();
    let svc = builder
        .model_source(mtp_source())
        .container_runtime(rt.clone())
        .device_probe(FakeDeviceProbe::new(fake_host(vec![rx9060xt(0)])))
        .start()
        .await;
    install(&svc, "fake-engine", "vulkan").await;
    let id = |d: Value| d["model_id"].as_str().unwrap().to_owned();
    let tiny = id(download_paired(
        &svc,
        json!({ "engine_id": "fake-engine", "paired_model_id": "fake-tiny-q4" }),
    )
    .await);
    let drafter = id(download_paired(
        &svc,
        json!({ "engine_id": "fake-engine", "paired_model_id": "fake-tiny-q4", "drafter_id": "fake-tiny-draft" }),
    )
    .await);
    let plain = download(&svc, "dalinar-test/Plain-GGUF", "plain-Q4_K_M.gguf").await;
    Ready {
        svc,
        rt,
        tiny,
        drafter,
        plain,
    }
}

fn profile_body(model: &str, extra: Value) -> Value {
    let mut body = json!({
        "engine_id": "fake-engine",
        "build_id": "vulkan",
        "model_id": model,
        "devices": [GPU],
        "context_length": 4096,
    });
    body.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    body
}

/// Start the Profile and return the container's arguments and environment.
async fn launch(
    r: &Ready,
    profile_id: &str,
) -> (Vec<String>, std::collections::BTreeMap<String, String>) {
    let mut events = r.svc.events().await;
    let inst = start_instance(&r.svc, profile_id).await;
    wait_state(&mut events, inst["id"].as_str().unwrap(), "ready").await;
    let spec = r.rt.containers().last().unwrap().spec.clone();
    (spec.args, spec.env)
}

/// The Method and Drafter a Profile saves are rendered into the launch
/// command by the manifest: the Method's `args`, then its `drafter_args`
/// with `{drafter}` = the Drafter's file in the read-only Library mount,
/// after the settings and before the extra arguments.
#[tokio::test]
async fn the_chosen_method_and_drafter_are_rendered_into_the_launch_command() {
    let r = ready(TestHarness::builder().fake_engine()).await;
    let p = create_profile(
        &r.svc,
        profile_body(
            &r.tiny,
            json!({
                "speculative_method": "draft",
                "drafter_model_id": r.drafter,
                "extra_args": "--last",
            }),
        ),
    )
    .await;
    assert_eq!(p["speculative_method"], "draft");
    assert_eq!(p["drafter_model_id"], r.drafter.as_str());
    assert_eq!(p["drafter_name"], "fake-tiny-draft-Q8_0");

    let (args, _) = launch(&r, p["id"].as_str().unwrap()).await;
    let lib: Value = r.svc.get_json("/api/library").await;
    let drafter = lib["families"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|f| f["models"].as_array().unwrap().iter())
        .find(|m| m["id"] == r.drafter.as_str())
        .unwrap()
        .clone();
    let file = format!(
        "/models/{}/fake-tiny-draft-Q8_0.gguf",
        drafter["path"].as_str().unwrap()
    );
    let at = args
        .windows(2)
        .position(|w| w == ["--spec", "draft"])
        .unwrap_or_else(|| panic!("no --spec draft in {args:?}"));
    assert_eq!(
        args[at + 2..at + 4],
        ["--draft-model".to_owned(), file],
        "{args:?}"
    );
    let fast = args.iter().position(|a| a == "--fast").unwrap();
    assert!(fast < at, "the settings come first: {args:?}");
    assert_eq!(args.last().unwrap(), "--last", "{args:?}");

    // Off (no Method) renders nothing speculative.
    let off = create_profile(&r.svc, profile_body(&r.tiny, json!({ "name": "off" }))).await;
    assert_eq!(off["speculative_method"], Value::Null);
    let (args, _) = launch(&r, off["id"].as_str().unwrap()).await;
    assert!(!args.iter().any(|a| a == "--spec"), "{args:?}");
}

/// A Profile can't save a Method this Model can't use, a Drafter method
/// without a fitting Drafter, or a Drafter for a Method that needs none.
#[tokio::test]
async fn a_profile_refuses_a_method_or_drafter_that_does_not_fit() {
    let r = ready(TestHarness::builder().fake_engine()).await;
    let cases = [
        (
            json!({ "speculative_method": "nope" }),
            &r.tiny,
            "speculative_method_not_found",
        ),
        (
            json!({ "speculative_method": "mtp" }),
            &r.tiny,
            "speculative_method_unavailable",
        ),
        (
            json!({ "speculative_method": "draft" }),
            &r.tiny,
            "drafter_required",
        ),
        (
            json!({ "speculative_method": "draft", "drafter_model_id": "nope" }),
            &r.tiny,
            "drafter_not_found",
        ),
        (
            json!({ "speculative_method": "draft", "drafter_model_id": r.drafter }),
            &r.plain,
            "drafter_unsuitable",
        ),
        (
            json!({ "speculative_method": "draft", "drafter_model_id": r.plain }),
            &r.tiny,
            "drafter_unsuitable",
        ),
        (
            json!({ "speculative_method": "ngram", "drafter_model_id": r.drafter }),
            &r.tiny,
            "drafter_not_needed",
        ),
        (
            json!({ "drafter_model_id": r.drafter }),
            &r.tiny,
            "drafter_not_needed",
        ),
    ];
    for (extra, model, code) in cases {
        let resp = r
            .svc
            .post("/api/launch-profiles", &profile_body(model, extra.clone()))
            .await;
        let status = resp.status().as_u16();
        let e: Value = resp.json().await.unwrap();
        assert_eq!(
            (status, e["error"]["code"].as_str()),
            (422, Some(code)),
            "{extra}: {e:#}"
        );
    }

    // An edit is checked the same way, and can turn the Method off again.
    let p = create_profile(
        &r.svc,
        profile_body(&r.tiny, json!({ "speculative_method": "ngram" })),
    )
    .await;
    let path = format!("/api/launch-profiles/{}", p["id"].as_str().unwrap());
    let resp = r
        .svc
        .put(&path, &json!({ "speculative_method": "mtp" }))
        .await;
    assert_eq!(resp.status(), 422);
    let edited: Value = r
        .svc
        .put(&path, &json!({ "speculative_method": null }))
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(edited["speculative_method"], Value::Null, "{edited:#}");
}

/// An Engine set up through its environment: a Method's `env` and, with no
/// Method, the manifest's `speculative_off` reach the container.
#[tokio::test]
async fn method_environment_and_the_off_switch_come_from_the_manifest() {
    let manifest = fake_engine_with(|m| {
        m.replace(
            "args = [\"--spec\", \"ngram\"]",
            "args = [\"--spec\", \"ngram\"]\nenv = { FAKE_DRAFTING = \"ngram\" }",
        )
        .replace(
            "[multi_device]\nsupported = true",
            "[speculative_off]\nenv = { FAKE_DRAFTING = \"off\" }\n\n[multi_device]\nsupported = true",
        )
    });
    let r = ready(TestHarness::builder().engine_manifest(manifest)).await;
    let on = create_profile(
        &r.svc,
        profile_body(&r.tiny, json!({ "speculative_method": "ngram" })),
    )
    .await;
    let (_, env) = launch(&r, on["id"].as_str().unwrap()).await;
    assert_eq!(env.get("FAKE_DRAFTING").map(String::as_str), Some("ngram"));
    let off = create_profile(&r.svc, profile_body(&r.tiny, json!({ "name": "off" }))).await;
    let (_, env) = launch(&r, off["id"].as_str().unwrap()).await;
    assert_eq!(env.get("FAKE_DRAFTING").map(String::as_str), Some("off"));
}

async fn estimate(svc: &TestHarness, draft: Value) -> Value {
    let resp = svc.post("/api/footprint-estimates", &draft).await;
    let status = resp.status().as_u16();
    let v: Value = resp.json().await.unwrap();
    assert_eq!(status, 200, "{v:#}");
    v
}

/// A chosen Drafter counts in the Footprint Estimate, on the Primary
/// Device. The fake Engine's footprint model gives a fixed cache per token
/// for the target Model only, so the Drafter's own cache is reported as
/// not counted rather than guessed.
#[tokio::test]
async fn the_drafter_counts_in_the_footprint_estimate() {
    let r = ready(TestHarness::builder().fake_engine()).await;
    let lib: Value = r.svc.get_json("/api/library").await;
    let size = lib["families"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|f| f["models"].as_array().unwrap().iter())
        .find(|m| m["id"] == r.drafter.as_str())
        .unwrap()["size_bytes"]
        .as_u64()
        .unwrap();

    let without = estimate(&r.svc, profile_body(&r.tiny, json!({}))).await;
    let with = estimate(
        &r.svc,
        profile_body(
            &r.tiny,
            json!({ "speculative_method": "draft", "drafter_model_id": r.drafter }),
        ),
    )
    .await;
    assert_eq!(without["devices"][0]["drafter_bytes"], 0);
    assert_eq!(with["devices"][0]["drafter_bytes"], size);
    assert_eq!(
        with["devices"][0]["vram_bytes"].as_u64().unwrap(),
        without["devices"][0]["vram_bytes"].as_u64().unwrap() + size
    );
    let incomplete = with["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["code"] == "estimate_incomplete")
        .unwrap_or_else(|| panic!("{with:#}"));
    assert!(incomplete["message"].as_str().unwrap().contains("Drafter"));

    // A Method that needs no Drafter ignores one left in the draft.
    let ngram = estimate(
        &r.svc,
        profile_body(
            &r.tiny,
            json!({ "speculative_method": "ngram", "drafter_model_id": r.drafter }),
        ),
    )
    .await;
    assert_eq!(ngram["devices"][0]["drafter_bytes"], 0);
}

/// With a footprint model that reads the context cache from the Model's
/// shape (llama.cpp's), the Drafter's own cache is counted from its header
/// at the Profile's context length: its weights + 4 layers × 8 KV heads ×
/// 128 × 2 B (K and V each) × 32768 tokens = 512 MiB.
#[tokio::test]
async fn the_drafters_own_context_cache_comes_from_its_header() {
    const MIB: u64 = 1 << 20;
    let llama = include_str!("../engines/llama-cpp.toml").to_owned()
        + r#"
[[paired_models]]
id = "llama-test"
name = "Llama test"
family = "dalinar-test/Llama"
format = "gguf"
support_level = "supported"
source = { kind = "huggingface", repo = "dalinar-test/Llama-GGUF", path = "llama-Q4_K_M.gguf" }
drafters = [{ id = "llama-draft", name = "Llama draft", speculative_method = "draft-simple", source = { kind = "huggingface", repo = "dalinar-test/Llama-Draft-GGUF", path = "llama-draft-Q8_0.gguf" } }]
"#;
    let shaped = |layers: u32, width: u32, heads: u32| {
        gguf("llama")
            .u32("llama.block_count", layers)
            .u32("llama.embedding_length", width)
            .u32("llama.attention.head_count", heads)
            .u32("llama.attention.head_count_kv", 8)
            .vocab(32000)
            .filler(5_000)
    };
    let source = FakeModelSource::new()
        .with(
            FakeRepo::new("dalinar-test/Llama-GGUF")
                .gguf("llama-Q4_K_M.gguf", shaped(32, 4096, 32).file_type(15)),
        )
        .with(
            FakeRepo::new("dalinar-test/Llama-Draft-GGUF")
                .gguf("llama-draft-Q8_0.gguf", shaped(4, 1024, 8).file_type(7)),
        );
    let svc = TestHarness::builder()
        .engine_manifest(dalinar::catalog::ManifestFile::new("llama-cpp.toml", llama))
        .model_source(source)
        .device_probe(FakeDeviceProbe::new(fake_host(vec![rx9060xt(0)])))
        .start()
        .await;
    let id = |d: Value| d["model_id"].as_str().unwrap().to_owned();
    let model = id(download_paired(
        &svc,
        json!({ "engine_id": "llama-cpp", "paired_model_id": "llama-test" }),
    )
    .await);
    let drafter = id(download_paired(
        &svc,
        json!({ "engine_id": "llama-cpp", "paired_model_id": "llama-test", "drafter_id": "llama-draft" }),
    )
    .await);
    let size = library_model(&svc, &drafter).await["size_bytes"]
        .as_u64()
        .unwrap();
    let e = estimate(
        &svc,
        json!({
            "engine_id": "llama-cpp",
            "build_id": "vulkan",
            "model_id": model,
            "devices": [GPU],
            "speculative_method": "draft-simple",
            "drafter_model_id": drafter,
        }),
    )
    .await;
    assert_eq!(e["devices"][0]["drafter_bytes"], size + 512 * MIB, "{e:#}");
    assert!(
        !e["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["code"] == "estimate_incomplete"),
        "{e:#}"
    );
}

/// Insert Speculative Methods into the fake manifest, before `[multi_device]`.
fn with_methods(
    methods: &str,
    also: impl FnOnce(String) -> String,
) -> dalinar::catalog::ManifestFile {
    fake_engine_with(|m| {
        also(m.replace(
            "[multi_device]\nsupported = true",
            &format!("{methods}\n[multi_device]\nsupported = true"),
        ))
    })
}

/// The manifest says where each Method's drafter comes from, and the
/// Catalog flags declarations that contradict themselves.
#[tokio::test]
async fn speculative_method_declarations_are_validated() {
    let broken = with_methods(
        r#"
[[speculative_methods]]
id = "bad-dflash"
kind = "dflash"
name = "Bad DFlash"
needs_drafter = false
args = ["--x"]

[[speculative_methods]]
id = "bad-ngram"
kind = "ngram"
name = "Bad n-gram"
needs_drafter = false
drafter = "separate"
args = ["--x"]

[[speculative_methods]]
id = "bad-build"
kind = "ngram"
name = "Bad Build"
needs_drafter = false
builds = ["cuda"]
args = ["--x"]

[[speculative_methods]]
id = "silent"
kind = "ngram"
name = "Silent"
needs_drafter = false
"#,
        |m| {
            m.replace(
                "path = \"fake-tiny-draft-Q8_0.gguf\" }",
                "path = \"fake-tiny-draft-Q8_0.gguf\", save_as = \"../x.gguf\" }",
            )
        },
    );
    let svc = TestHarness::builder().engine_manifest(broken).start().await;
    let list: Value = svc.get_json("/api/engines").await;
    let fake = list["engines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["id"] == "fake-engine")
        .unwrap()
        .clone();
    let paths: Vec<&str> = fake["problems"]
        .as_array()
        .unwrap_or_else(|| panic!("{fake:#}"))
        .iter()
        .map(|p| p["path"].as_str().unwrap())
        .collect();
    for expected in [
        "speculative_methods.bad-dflash.needs_drafter",
        "speculative_methods.bad-ngram.drafter",
        "speculative_methods.bad-build.builds",
        "speculative_methods.silent.args",
        "paired_models.fake-tiny-q4.drafters.fake-tiny-draft.source.save_as",
    ] {
        assert!(
            paths.contains(&expected),
            "no problem at `{expected}`: {paths:#?}"
        );
    }
}

/// What the Engines after this ticket declare, all as data: a drafter
/// built into the Model's own file (a Radiance `.rad`), a drafter the
/// Engine fetches itself, turned on by environment and limited to a Family
/// and a Build (Strata), and a Drafter file renamed on download (Unsloth's
/// `*.gguf_file`).
#[tokio::test]
async fn built_in_and_engine_drafters_follow_the_manifest() {
    let source = paired_source().with(FakeRepo::new("dalinar-test/Renamed-GGUF").file(
        "Mainline_Support/renamed-draft.gguf_file",
        gguf("llama").filler(800).bytes(),
    ));
    let content = source.url_content(OFFSITE_URL);
    let manifest = with_methods(
        r#"
[[speculative_methods]]
id = "dflash-inside"
kind = "dflash"
name = "DFlash (in the Model)"
needs_drafter = false
drafter = "built_in"
args = ["--spec", "dflash"]

[[speculative_methods]]
id = "dspark-engine"
kind = "dspark"
name = "DSpark"
needs_drafter = false
drafter = "engine"
model_families = ["Fake-Tiny"]
builds = ["rocm"]
env = { FAKE_DRAFTING = "dspark" }
"#,
        |m| {
            m.replace(PLACEHOLDER_SHA, &sha256_hex(&content))
                .replace(
                    "builds = [\"rocm\"]\nsupport_level = \"beta\"",
                    "builds = [\"rocm\"]\nsupport_level = \"beta\"\nbuilt_in_speculative = [\"dflash\"]",
                )
                .replace(
                    "repo = \"dalinar-test/Fake-Tiny-GGUF\", path = \"fake-tiny-draft-Q8_0.gguf\" }",
                    "repo = \"dalinar-test/Renamed-GGUF\", path = \"Mainline_Support/renamed-draft.gguf_file\", save_as = \"renamed-draft.gguf\" }",
                )
        },
    );
    let svc = TestHarness::builder()
        .engine_manifest(manifest)
        .model_source(source)
        .start()
        .await;
    let detail: Value = svc.get_json("/api/engines/fake-engine").await;
    let declared = detail["speculative_methods"]
        .as_array()
        .unwrap_or_else(|| panic!("{detail:#}"))
        .iter()
        .find(|m| m["id"] == "dspark-engine")
        .unwrap()
        .clone();
    assert_eq!(declared["drafter"], "engine");
    assert_eq!(declared["model_families"], json!(["Fake-Tiny"]));

    let id = |d: Value| {
        assert_eq!(d["state"], "completed", "{d:#}");
        d["model_id"].as_str().unwrap().to_owned()
    };
    let tiny = id(download_paired(
        &svc,
        json!({ "engine_id": "fake-engine", "paired_model_id": "fake-tiny-q4" }),
    )
    .await);
    let offsite = id(download_paired(
        &svc,
        json!({ "engine_id": "fake-engine", "paired_model_id": "fake-offsite" }),
    )
    .await);
    assert_eq!(
        library_model(&svc, &offsite).await["built_in_speculative"],
        json!(["dflash"])
    );
    let renamed = id(download_paired(
        &svc,
        json!({ "engine_id": "fake-engine", "paired_model_id": "fake-tiny-q4", "drafter_id": "fake-tiny-draft" }),
    )
    .await);
    assert_eq!(
        library_model(&svc, &renamed).await["files"][0]["name"],
        "renamed-draft.gguf"
    );

    let ask = |model: &str, build: &str| json!({ "engine_id": "fake-engine", "build_id": build, "model_id": model });
    let o = speculative_options(&svc, ask(&tiny, "vulkan")).await;
    let inside = method(&o, "dflash-inside");
    assert_eq!(inside["available"], false);
    assert!(
        inside["reasons"][0].as_str().unwrap().contains("built-in"),
        "{inside:#}"
    );
    assert_eq!(inside["drafters"], json!([]));
    let engine = method(&o, "dspark-engine");
    assert_eq!(engine["available"], false);
    assert!(
        engine["reasons"][0].as_str().unwrap().contains("ROCm"),
        "{engine:#}"
    );

    let o = speculative_options(&svc, ask(&tiny, "rocm")).await;
    assert_eq!(method(&o, "dspark-engine")["available"], true, "{o:#}");

    let o = speculative_options(&svc, ask(&offsite, "rocm")).await;
    assert_eq!(method(&o, "dflash-inside")["available"], true, "{o:#}");
    let engine = method(&o, "dspark-engine");
    assert_eq!(engine["available"], false);
    assert!(
        engine["reasons"][0].as_str().unwrap().contains("Fake-Tiny"),
        "{engine:#}"
    );
}

/// The Engine's page lists its Paired Models with their Drafters, and
/// shows which are in the Library already, so each can be downloaded from
/// there.
#[tokio::test]
async fn the_engine_view_says_which_paired_models_and_drafters_are_downloaded() {
    let svc = TestHarness::builder()
        .fake_engine()
        .model_source(paired_source())
        .start()
        .await;
    let entry = |reply: &Value| {
        reply["models"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["id"] == "fake-tiny-q4")
            .unwrap()
            .clone()
    };
    let before: Value = svc
        .post_json("/api/compatibility", &json!({ "engine_id": "fake-engine" }))
        .await;
    let tiny = entry(&before);
    assert_eq!(tiny["installed"], false);
    assert_eq!(tiny["drafters"][0]["id"], "fake-tiny-draft");
    assert_eq!(tiny["drafters"][0]["installed"], false);

    let d = download_paired(
        &svc,
        json!({ "engine_id": "fake-engine", "paired_model_id": "fake-tiny-q4", "drafter_id": "fake-tiny-draft" }),
    )
    .await;
    let after: Value = svc
        .post_json("/api/compatibility", &json!({ "engine_id": "fake-engine" }))
        .await;
    let tiny = entry(&after);
    assert_eq!(tiny["installed"], false, "only the Drafter was downloaded");
    assert_eq!(tiny["drafters"][0]["installed"], true);
    assert_eq!(tiny["drafters"][0]["model_id"], d["model_id"]);
}

/// SPEC-B-4: a Drafter loaded by a running Instance is in use like its
/// Model: deleting it is refused (naming the Instance), not just warned
/// about, and the Instance's view says which Drafter it runs.
#[tokio::test]
async fn deleting_a_drafter_a_running_instance_uses_is_refused() {
    let r = ready(TestHarness::builder().fake_engine()).await;
    let p = create_profile(
        &r.svc,
        profile_body(
            &r.tiny,
            json!({ "name": "drafting", "speculative_method": "draft", "drafter_model_id": r.drafter }),
        ),
    )
    .await;
    let mut events = r.svc.events().await;
    let inst = start_instance(&r.svc, p["id"].as_str().unwrap()).await;
    let ready = wait_state(&mut events, inst["id"].as_str().unwrap(), "ready").await;
    assert_eq!(ready["drafter_model_id"], r.drafter.as_str(), "{ready:#}");

    let resp = r
        .svc
        .delete(&format!("/api/library/models/{}?confirm=true", r.drafter))
        .await;
    assert_eq!(resp.status().as_u16(), 409);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["code"], "model_in_use", "{body:#}");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("drafting"),
        "{body:#}"
    );
    assert!(library_model(&r.svc, &r.drafter).await["id"] == r.drafter.as_str());
}

/// SPEC-C-2: an Engine that loads a Drafter by its folder (vLLM's
/// `"model": "<dir>"`) says `{drafter_dir}`: the Drafter Model's folder in
/// the read-only Library mount, not its first file.
#[tokio::test]
async fn drafter_dir_is_the_drafter_models_folder() {
    let by_dir = dalinar_testkit::fakes::engines::fake_engine_with(|m| {
        m.replace(
            "drafter_args = [\"--draft-model\", \"{drafter}\"]",
            "drafter_args = [\"--draft-model-dir\", \"{drafter_dir}\"]",
        )
    });
    let r = ready(TestHarness::builder().engine_manifest(by_dir)).await;
    let p = create_profile(
        &r.svc,
        profile_body(
            &r.tiny,
            json!({ "speculative_method": "draft", "drafter_model_id": r.drafter }),
        ),
    )
    .await;
    let (args, _) = launch(&r, p["id"].as_str().unwrap()).await;
    let drafter = library_model(&r.svc, &r.drafter).await;
    let dir = format!("/models/{}", drafter["path"].as_str().unwrap());
    let at = args
        .iter()
        .position(|a| a == "--draft-model-dir")
        .unwrap_or_else(|| panic!("{args:?}"));
    assert_eq!(args[at + 1], dir, "{args:?}");
}
