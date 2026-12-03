//! Mallard (ticket 05): MTP speculative decoding for the 9B Family only.
//! The MTP head downloads as a Drafter the same way any other Drafter
//! does; the 9B Launch Profile can choose it and the rendered
//! `drafter_args` match a fixed expected command; the 27B Family (no
//! Drafter exists for it) never offers the Method, and a Profile that
//! tries anyway is refused, not crashed.

use dalinar_testkit::fakes::devices::{fake_host, rx9060xt};
use dalinar_testkit::fakes::gguf::gguf;
use dalinar_testkit::flows::{create_profile, install, start_instance, wait_state};
use dalinar_testkit::{
    FakeContainerRuntime, FakeDeviceProbe, FakeModelSource, FakeRepo, TestHarness,
};
use serde_json::{Value, json};

const REPO_9B: &str = "obitresearch/Obit-Mallard-1.0-9B";
const REPO_27B: &str = "obitresearch/Obit-Mallard-1.0-27B";
const FAMILY_9B: &str = "obitresearch/Obit-Mallard-1.0-9B";
const PAIRED_9B_Q4: &str = "obit-mallard-1-0-9b-ud-q4-k-xl";
const PAIRED_27B_Q4: &str = "obit-mallard-1-0-27b-ud-q4-k-xl";
const DRAFTER_MTP: &str = "mtp-qwen3-5-9b-q8-0";
const GPU: &str = "0000:03:00.0";

/// The stand-in 9B repo: the UD-Q4_K_XL quant plus its own MTP head file,
/// both stating `general.architecture = "mallard"` like the real repo's
/// files.
fn repo_9b() -> FakeRepo {
    FakeRepo::new(REPO_9B)
        .file("config.json", b"{\"model_type\":\"mallard\"}".to_vec())
        .gguf(
            "Obit-Mallard-1.0-9B-UD-Q4_K_XL.gguf",
            gguf("mallard").filler(6_000),
        )
        .gguf("mtp-Qwen3.5-9B-Q8_0.gguf", gguf("mallard").filler(2_000))
}

/// The stand-in 27B repo: no MTP head at all (the real repo ships none —
/// spec, "Solution": "the 27B does not").
fn repo_27b() -> FakeRepo {
    FakeRepo::new(REPO_27B)
        .file("config.json", b"{\"model_type\":\"mallard\"}".to_vec())
        .gguf(
            "Obit-Mallard-1.0-27B-UD-Q4_K_XL.gguf",
            gguf("mallard").filler(9_000),
        )
}

fn source() -> FakeModelSource {
    FakeModelSource::new().with(repo_9b()).with(repo_27b())
}

/// `POST /api/downloads` for a Paired Model (or one of its Drafters) and
/// wait for it to finish; returns the final download entry.
async fn download_paired(svc: &TestHarness, body: Value) -> Value {
    let mut events = svc.events().await;
    let resp = svc.post("/api/downloads", &body).await;
    assert_eq!(resp.status().as_u16(), 202, "{:#?}", resp.text().await);
    let started: Value = resp.json().await.unwrap();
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

/// The 9B's Paired Model lists the MTP head as a Drafter for `draft-mtp`.
#[tokio::test]
async fn the_9b_paired_model_pairs_the_mtp_head_as_a_drafter() {
    let svc = TestHarness::builder().model_source(source()).start().await;
    let engine: Value = svc.get_json("/api/engines/mallard").await;
    let nine_b = engine["paired_models"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == PAIRED_9B_Q4)
        .unwrap_or_else(|| panic!("no {PAIRED_9B_Q4} in {engine:#}"));
    let drafters = nine_b["drafters"].as_array().expect("drafters array");
    assert_eq!(drafters.len(), 1, "{nine_b:#}");
    assert_eq!(drafters[0]["id"], DRAFTER_MTP, "{nine_b:#}");
    assert_eq!(drafters[0]["speculative_method"], "draft-mtp", "{nine_b:#}");
}

/// `draft-mtp` is offered and available for a 9B Launch Profile, with the
/// MTP head listed in its Drafter picker as a download, then as the
/// Library Model once downloaded.
#[tokio::test]
async fn draft_mtp_is_offered_for_the_9b_family() {
    let svc = TestHarness::builder().model_source(source()).start().await;
    let nine_b = download_paired(
        &svc,
        json!({ "engine_id": "mallard", "paired_model_id": PAIRED_9B_Q4 }),
    )
    .await;
    let model_id = nine_b["model_id"].as_str().unwrap().to_owned();

    let ask = json!({ "engine_id": "mallard", "build_id": "rocm", "model_id": model_id });
    let o = speculative_options(&svc, ask.clone()).await;
    let m = method(&o, "draft-mtp");
    assert_eq!(m["available"], true, "{m:#}");
    assert_eq!(m["needs_drafter"], true, "{m:#}");
    let pickers = m["drafters"].as_array().unwrap();
    assert_eq!(pickers.len(), 1, "{m:#}");
    assert_eq!(pickers[0]["installed"], false, "{m:#}");

    let drafter = download_paired(&svc, pickers[0]["download"].clone()).await;
    assert_eq!(drafter["state"], "completed", "{drafter:#}");
    let drafter_model = library_model(&svc, drafter["model_id"].as_str().unwrap()).await;
    assert_eq!(drafter_model["family_id"], FAMILY_9B, "{drafter_model:#}");
    assert_eq!(
        drafter_model["drafter"]["family"]["id"], FAMILY_9B,
        "{drafter_model:#}"
    );
    assert_eq!(
        drafter_model["drafter"]["kinds"],
        json!(["mtp"]),
        "{drafter_model:#}"
    );

    let o = speculative_options(&svc, ask).await;
    let pickers = method(&o, "draft-mtp")["drafters"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(pickers[0]["installed"], true, "{pickers:#?}");
    assert_eq!(pickers[0]["model_id"], drafter["model_id"]);
}

/// `draft-mtp` is listed (every manifest Method always is) but unavailable
/// for a 27B Launch Profile: the 27B Family has no MTP head and no Drafter
/// exists for it (spec), enforced by the Family-match check in
/// `compatibility/speculative.rs`, not a crash.
#[tokio::test]
async fn draft_mtp_is_refused_for_the_27b_family() {
    let svc = TestHarness::builder().model_source(source()).start().await;
    let twenty_seven_b = download_paired(
        &svc,
        json!({ "engine_id": "mallard", "paired_model_id": PAIRED_27B_Q4 }),
    )
    .await;
    let model_id = twenty_seven_b["model_id"].as_str().unwrap().to_owned();

    let o = speculative_options(
        &svc,
        json!({ "engine_id": "mallard", "build_id": "rocm", "model_id": model_id }),
    )
    .await;
    let m = method(&o, "draft-mtp");
    assert_eq!(m["available"], false, "{m:#}");
    let reasons = m["reasons"].as_array().unwrap();
    assert!(!reasons.is_empty(), "{m:#}");
    assert!(
        reasons[0]
            .as_str()
            .unwrap()
            .contains("obitresearch/Obit-Mallard-1.0-9B"),
        "the reason names the Families it does support: {m:#}"
    );
    // No Drafter picker for a Method that can't be used at all.
    assert_eq!(m["drafters"], json!([]), "{m:#}");
}

/// Saving a 27B Launch Profile that tries `draft-mtp` is refused with a
/// speculative-decoding error code, never a crash: the Family-match check
/// in `method_reasons` runs before any Drafter lookup, so the refusal is
/// `speculative_method_unavailable` (the same code the Engine's own
/// `mtp`-on-wrong-Model case already uses, see
/// `compatibility.rs::a_profile_refuses_a_method_or_drafter_that_does_not_fit`).
#[tokio::test]
async fn a_27b_profile_cannot_save_draft_mtp() {
    let svc = TestHarness::builder()
        .model_source(source())
        .device_probe(FakeDeviceProbe::new(fake_host(vec![rx9060xt(0)])))
        .start()
        .await;
    install(&svc, "mallard", "rocm").await;
    let twenty_seven_b = download_paired(
        &svc,
        json!({ "engine_id": "mallard", "paired_model_id": PAIRED_27B_Q4 }),
    )
    .await;
    let model_id = twenty_seven_b["model_id"].as_str().unwrap().to_owned();

    let resp = svc
        .post(
            "/api/launch-profiles",
            &json!({
                "name": "27b-mtp",
                "engine_id": "mallard",
                "build_id": "rocm",
                "model_id": model_id,
                "devices": [GPU],
                "context_length": 4096,
                "speculative_method": "draft-mtp",
            }),
        )
        .await;
    assert_eq!(resp.status().as_u16(), 422);
    let e: Value = resp.json().await.unwrap();
    assert_eq!(
        e["error"]["code"], "speculative_method_unavailable",
        "{e:#}"
    );
}

/// The chosen MTP Method and Drafter render into the launch command
/// exactly: `--spec-type draft-mtp` (the Method's own `args`), then
/// `--model-draft {drafter}` and `--n-gpu-layers-draft 99` (`drafter_args`),
/// after the settings and before any extra arguments.
#[tokio::test]
async fn draft_mtp_renders_the_expected_drafter_args() {
    let rt = FakeContainerRuntime::new();
    let svc = TestHarness::builder()
        .model_source(source())
        .container_runtime(rt.clone())
        .device_probe(FakeDeviceProbe::new(fake_host(vec![rx9060xt(0)])))
        .start()
        .await;
    svc.post_json::<Value>("/api/engines/mallard/builds/rocm/install", &json!({}))
        .await;
    let mut events = svc.events().await;
    loop {
        let list = events.next_of("engines").await;
        let b = list["engines"]
            .as_array()
            .and_then(|es| es.iter().find(|e| e["id"] == "mallard"))
            .and_then(|e| e["builds"].as_array())
            .and_then(|bs| bs.iter().find(|b| b["id"] == "rocm"))
            .cloned()
            .unwrap_or(Value::Null);
        if b["install"]["state"] == "installed" {
            break;
        }
    }

    let nine_b = download_paired(
        &svc,
        json!({ "engine_id": "mallard", "paired_model_id": PAIRED_9B_Q4 }),
    )
    .await;
    let model_id = nine_b["model_id"].as_str().unwrap().to_owned();
    let drafter = download_paired(
        &svc,
        json!({
            "engine_id": "mallard",
            "paired_model_id": PAIRED_9B_Q4,
            "drafter_id": DRAFTER_MTP,
        }),
    )
    .await;
    let drafter_id = drafter["model_id"].as_str().unwrap().to_owned();

    let p = create_profile(
        &svc,
        json!({
            "name": "9b-mtp",
            "engine_id": "mallard",
            "build_id": "rocm",
            "model_id": model_id,
            "devices": [GPU],
            "context_length": 4096,
            "speculative_method": "draft-mtp",
            "drafter_model_id": drafter_id,
            "extra_args": "--last",
        }),
    )
    .await;
    assert_eq!(p["speculative_method"], "draft-mtp", "{p:#}");

    let inst = start_instance(&svc, p["id"].as_str().unwrap()).await;
    wait_state(&mut events, inst["id"].as_str().unwrap(), "ready").await;
    let args = rt.containers().last().unwrap().spec.args.clone();

    let drafter_model = library_model(&svc, &drafter_id).await;
    let drafter_file = format!(
        "/models/{}/mtp-Qwen3.5-9B-Q8_0.gguf",
        drafter_model["path"].as_str().unwrap()
    );
    let at = args
        .windows(2)
        .position(|w| w == ["--spec-type".to_owned(), "draft-mtp".to_owned()])
        .unwrap_or_else(|| panic!("no --spec-type draft-mtp in {args:?}"));
    assert_eq!(
        args[at + 2..at + 6],
        [
            "--model-draft".to_owned(),
            drafter_file,
            "--n-gpu-layers-draft".to_owned(),
            "99".to_owned(),
        ],
        "{args:?}"
    );
    assert_eq!(args.last().unwrap(), "--last", "{args:?}");
}
