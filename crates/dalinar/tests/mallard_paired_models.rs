//! Mallard (ticket 03): the 9B and 27B GGUF quants download as Paired
//! Models into their own Model Families, verified against the fake
//! repositories' published checksums. Each repository also carries large
//! safetensors/other files next to its GGUF quants; only the named `.gguf`
//! file must ever be fetched.

use dalinar_testkit::fakes::gguf::gguf;
use dalinar_testkit::sse::EventStream;
use dalinar_testkit::{FakeModelSource, FakeRepo, TestHarness};
use serde_json::{Value, json};

const REPO_9B: &str = "obitresearch/Obit-Mallard-1.0-9B";
const REPO_27B: &str = "obitresearch/Obit-Mallard-1.0-27B";
const FAMILY_9B: &str = "obitresearch/Obit-Mallard-1.0-9B";
const FAMILY_27B: &str = "obitresearch/Obit-Mallard-1.0-27B";
const PAIRED_9B_Q4: &str = "obit-mallard-1-0-9b-ud-q4-k-xl";
const PAIRED_27B_Q4: &str = "obit-mallard-1-0-27b-ud-q4-k-xl";
const PAIRED_27B_Q3: &str = "obit-mallard-1-0-27b-ud-q3-k-xl";

/// The stand-in 9B repo: next to the one quant this ticket downloads, other
/// large files (safetensors weights, the reference implementation) that
/// must never be fetched by a Paired Model download. Each GGUF quant's
/// header states `general.architecture = "mallard"`, like the real repos'
/// files (the fork rejects anything else).
fn repo_9b() -> FakeRepo {
    FakeRepo::new(REPO_9B)
        .file("config.json", b"{\"model_type\":\"mallard\"}".to_vec())
        .file("model-00001-of-00005.safetensors", vec![7u8; 20_000])
        .file("modeling_mallard.py", b"# reference impl".to_vec())
        .gguf(
            "Obit-Mallard-1.0-9B-UD-Q4_K_XL.gguf",
            gguf("mallard").filler(6_000),
        )
}

/// The stand-in 27B repo: both pinned quants, plus the large files this
/// ticket must never fetch.
fn repo_27b() -> FakeRepo {
    FakeRepo::new(REPO_27B)
        .file("config.json", b"{\"model_type\":\"mallard\"}".to_vec())
        .file("model-00001-of-00014.safetensors", vec![7u8; 20_000])
        .file("modeling_mallard.py", b"# reference impl".to_vec())
        .gguf(
            "Obit-Mallard-1.0-27B-UD-Q4_K_XL.gguf",
            gguf("mallard").filler(9_000),
        )
        .gguf(
            "Obit-Mallard-1.0-27B-UD-Q3_K_XL.gguf",
            gguf("mallard").filler(7_000),
        )
}

fn source() -> FakeModelSource {
    FakeModelSource::new().with(repo_9b()).with(repo_27b())
}

#[tokio::test]
async fn the_engine_lists_both_families_pinned_quants() {
    let svc = TestHarness::start().await;
    let engine: Value = svc.get_json("/api/engines/mallard").await;
    let paired = engine["paired_models"].as_array().expect("paired_models");

    let find = |id: &str| -> &Value {
        paired
            .iter()
            .find(|p| p["id"] == id)
            .unwrap_or_else(|| panic!("no paired model `{id}` in {engine:#}"))
    };

    let nine_b = find(PAIRED_9B_Q4);
    assert_eq!(nine_b["family"], FAMILY_9B, "{nine_b:#}");
    assert_eq!(nine_b["architecture"], "mallard", "{nine_b:#}");
    assert_eq!(nine_b["format"], "gguf", "{nine_b:#}");
    assert_eq!(nine_b["source"]["kind"], "huggingface", "{nine_b:#}");
    assert_eq!(nine_b["source"]["repo"], REPO_9B, "{nine_b:#}");
    assert_eq!(
        nine_b["source"]["path"], "Obit-Mallard-1.0-9B-UD-Q4_K_XL.gguf",
        "{nine_b:#}"
    );

    let recommended = find(PAIRED_27B_Q4);
    assert_eq!(recommended["family"], FAMILY_27B, "{recommended:#}");
    assert_eq!(recommended["architecture"], "mallard", "{recommended:#}");
    assert_eq!(
        recommended["source"]["path"], "Obit-Mallard-1.0-27B-UD-Q4_K_XL.gguf",
        "{recommended:#}"
    );

    // The pinned 16 GB-card quant: its own entry, not just reachable
    // through a generic "pick any quant" list.
    let fits_16gb = find(PAIRED_27B_Q3);
    assert_eq!(fits_16gb["family"], FAMILY_27B, "{fits_16gb:#}");
    assert_eq!(fits_16gb["architecture"], "mallard", "{fits_16gb:#}");
    assert_eq!(
        fits_16gb["source"]["path"], "Obit-Mallard-1.0-27B-UD-Q3_K_XL.gguf",
        "{fits_16gb:#}"
    );
}

/// `POST /api/downloads` for a Paired Model and wait for it to end.
async fn download_paired(svc: &TestHarness, engine_id: &str, paired_model_id: &str) -> Value {
    let mut events = svc.events().await;
    let resp = svc
        .post(
            "/api/downloads",
            &json!({ "engine_id": engine_id, "paired_model_id": paired_model_id }),
        )
        .await;
    let status = resp.status().as_u16();
    let started: Value = resp.json().await.unwrap();
    assert_eq!(status, 202, "{started:#}");
    let id = started["id"].as_str().unwrap().to_owned();
    wait_for_end(&mut events, &id).await
}

async fn wait_for_end(events: &mut EventStream, id: &str) -> Value {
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

#[tokio::test]
async fn one_click_downloads_the_9b_quant_verified_into_its_own_family() {
    let src = source();
    let svc = TestHarness::builder()
        .model_source(src.clone())
        .start()
        .await;
    let d = download_paired(&svc, "mallard", PAIRED_9B_Q4).await;
    assert_eq!(d["state"], "completed", "{d:#}");

    let model = library_model(&svc, d["model_id"].as_str().unwrap()).await;
    assert_eq!(model["family_id"], FAMILY_9B, "{model:#}");
    assert_eq!(model["architecture"], "mallard", "{model:#}");
    assert_eq!(model["format"], "gguf", "{model:#}");
    assert_eq!(model["verified"], true, "{model:#}");
    assert_eq!(model["provenance"]["repo_id"], REPO_9B, "{model:#}");

    // Only the one named file was fetched: never the safetensors weights,
    // the reference implementation, or anything from the 27B repo.
    let calls = src.downloads();
    let fetched: Vec<&str> = calls
        .iter()
        .filter(|c| c.repo_id == REPO_9B)
        .map(|c| c.path.as_str())
        .collect();
    assert_eq!(
        fetched,
        ["Obit-Mallard-1.0-9B-UD-Q4_K_XL.gguf"],
        "{fetched:?}"
    );
    assert!(
        calls.iter().all(|c| c.repo_id != REPO_27B),
        "the 27B repo was never touched: {calls:?}"
    );
    assert!(calls.iter().all(|c| c.token.is_none()));
}

#[tokio::test]
async fn one_click_downloads_the_27b_recommended_quant_verified_into_its_family() {
    let src = source();
    let svc = TestHarness::builder()
        .model_source(src.clone())
        .start()
        .await;
    let d = download_paired(&svc, "mallard", PAIRED_27B_Q4).await;
    assert_eq!(d["state"], "completed", "{d:#}");

    let model = library_model(&svc, d["model_id"].as_str().unwrap()).await;
    assert_eq!(model["family_id"], FAMILY_27B, "{model:#}");
    assert_eq!(model["architecture"], "mallard", "{model:#}");
    assert_eq!(model["verified"], true, "{model:#}");

    let calls = src.downloads();
    let fetched: Vec<&str> = calls
        .iter()
        .filter(|c| c.repo_id == REPO_27B)
        .map(|c| c.path.as_str())
        .collect();
    assert_eq!(
        fetched,
        ["Obit-Mallard-1.0-27B-UD-Q4_K_XL.gguf"],
        "{fetched:?}"
    );
}

#[tokio::test]
async fn one_click_downloads_the_27b_pinned_16gb_quant_verified_into_its_family() {
    let src = source();
    let svc = TestHarness::builder()
        .model_source(src.clone())
        .start()
        .await;
    let d = download_paired(&svc, "mallard", PAIRED_27B_Q3).await;
    assert_eq!(d["state"], "completed", "{d:#}");

    let model = library_model(&svc, d["model_id"].as_str().unwrap()).await;
    assert_eq!(model["family_id"], FAMILY_27B, "{model:#}");
    assert_eq!(model["architecture"], "mallard", "{model:#}");
    assert_eq!(model["verified"], true, "{model:#}");

    let calls = src.downloads();
    let fetched: Vec<&str> = calls
        .iter()
        .filter(|c| c.repo_id == REPO_27B)
        .map(|c| c.path.as_str())
        .collect();
    assert_eq!(
        fetched,
        ["Obit-Mallard-1.0-27B-UD-Q3_K_XL.gguf"],
        "{fetched:?}"
    );

    // Both 27B Paired Models end up in the same Model Family.
    let lib: Value = svc.get_json("/api/library").await;
    let in_family: Vec<&Value> = lib["families"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|f| f["id"] == FAMILY_27B)
        .flat_map(|f| f["models"].as_array().unwrap().iter())
        .collect();
    assert_eq!(in_family.len(), 1, "{lib:#}");
}

#[tokio::test]
async fn a_corrupted_27b_quant_fails_verification_and_is_not_kept() {
    let src = source();
    src.corrupt(REPO_27B, "Obit-Mallard-1.0-27B-UD-Q3_K_XL.gguf");
    let svc = TestHarness::builder().model_source(src).start().await;
    let d = download_paired(&svc, "mallard", PAIRED_27B_Q3).await;
    assert_eq!(d["state"], "failed", "{d:#}");
    assert_eq!(d["error"]["code"], "checksum_mismatch", "{d:#}");

    let lib: Value = svc.get_json("/api/library").await;
    assert_eq!(lib["model_count"], 0, "{lib:#}");
}

#[tokio::test]
async fn an_interrupted_9b_download_resumes_from_the_bytes_on_disk() {
    let src = source();
    src.interrupt(REPO_9B, "Obit-Mallard-1.0-9B-UD-Q4_K_XL.gguf", 2_000);
    let svc = TestHarness::builder()
        .model_source(src.clone())
        .start()
        .await;
    let d = download_paired(&svc, "mallard", PAIRED_9B_Q4).await;
    assert_eq!(d["state"], "completed", "{d:#}");

    let calls: Vec<_> = src
        .downloads()
        .into_iter()
        .filter(|c| c.repo_id == REPO_9B && c.path == "Obit-Mallard-1.0-9B-UD-Q4_K_XL.gguf")
        .collect();
    assert_eq!(calls.len(), 2, "one drop, one resume: {calls:?}");
    assert_eq!(calls[0].offset, 0);
    assert_eq!(calls[1].offset, 2_000);
}
