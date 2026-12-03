//! The Model Library: choosing its root (Settings), and listing Models by
//! Model Family with metadata and disk usage (`GET /api/library`, `library`
//! topic).

use std::path::{Path, PathBuf};

use dalinar_testkit::fakes::gguf::gguf;
use dalinar_testkit::sse::EventStream;
use dalinar_testkit::{FakeModelSource, FakeRepo, TestHarness};
use serde_json::{Value, json};

const QWEN: &str = "unsloth/Qwen3.6-27B-GGUF";

fn qwen() -> FakeRepo {
    FakeRepo::new(QWEN)
        .base_model("Qwen/Qwen3.6-27B")
        .architecture("from-repo-metadata")
        .gguf(
            "Qwen3.6-27B-Q4_K_M.gguf",
            gguf("qwen3").file_type(15).filler(8_000),
        )
        .gguf(
            "Qwen3.6-27B-Q8_0.gguf",
            gguf("qwen3").file_type(7).filler(12_000),
        )
        // No quantization in the name: the GGUF header says Q6_K (18).
        .gguf(
            "qwen-custom.gguf",
            gguf("qwen3").file_type(18).filler(3_000),
        )
}

fn gemma() -> FakeRepo {
    FakeRepo::new("ggml-org/gemma-4-E2B-it-GGUF")
        .base_model("google/gemma-4-E2B-it")
        .gguf("gemma-4-E2B-it-Q8_0.gguf", gguf("gemma4").filler(5_000))
}

async fn harness(source: &FakeModelSource) -> TestHarness {
    TestHarness::builder()
        .model_source(source.clone())
        .start()
        .await
}

async fn download(svc: &TestHarness, repo_id: &str, file: &str) {
    let mut events = svc.events().await;
    let started: Value = svc
        .post_json(
            "/api/downloads",
            &json!({ "repo_id": repo_id, "file": file }),
        )
        .await;
    wait_finished(&mut events, started["id"].as_str().unwrap()).await;
}

async fn wait_finished(events: &mut EventStream, id: &str) {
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

fn family<'a>(library: &'a Value, id: &str) -> &'a Value {
    library["families"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["id"] == id)
        .unwrap_or_else(|| panic!("no family {id} in {library:#}"))
}

fn model<'a>(library: &'a Value, name: &str) -> &'a Value {
    library["families"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|f| f["models"].as_array().unwrap())
        .find(|m| m["name"] == name)
        .unwrap_or_else(|| panic!("no model {name} in {library:#}"))
}

/// Apparent size of every file in `dir` (recursively).
fn du(dir: &Path) -> u64 {
    std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| {
            let m = e.metadata().unwrap();
            if m.is_dir() { du(&e.path()) } else { m.len() }
        })
        .sum()
}

#[tokio::test]
async fn the_library_root_defaults_to_a_folder_in_the_data_dir_and_starts_empty() {
    let svc = TestHarness::start().await;
    let library: Value = svc.get_json("/api/library").await;

    assert_eq!(
        library["root"],
        svc.data_dir().join("models").to_str().unwrap()
    );
    assert_eq!(library["families"], json!([]));
    assert_eq!(library["model_count"], 0);
    assert_eq!(library["disk_usage_bytes"], 0);
}

#[tokio::test]
async fn the_library_root_can_be_set_and_downloads_go_there() {
    let source = FakeModelSource::new().with(qwen());
    let svc = harness(&source).await;
    let chosen = tempfile::tempdir().unwrap();
    let root = chosen.path().join("AI Models"); // created on demand

    let resp = svc.put("/api/library/root", &json!({ "path": root })).await;
    assert_eq!(resp.status(), 200);
    let library: Value = resp.json().await.unwrap();
    assert_eq!(library["root"], root.to_str().unwrap());

    download(&svc, QWEN, "Qwen3.6-27B-Q4_K_M.gguf").await;
    assert!(
        root.join("Qwen/Qwen3.6-27B/Qwen3.6-27B-Q4_K_M/Qwen3.6-27B-Q4_K_M.gguf")
            .is_file()
    );
    assert!(!svc.data_dir().join("models/Qwen").exists());
}

#[tokio::test]
async fn the_library_root_survives_a_service_restart() {
    let data = tempfile::tempdir().unwrap();
    let chosen = tempfile::tempdir().unwrap();
    {
        let svc = TestHarness::builder().data_dir(data.path()).start().await;
        let resp = svc
            .put("/api/library/root", &json!({ "path": chosen.path() }))
            .await;
        assert_eq!(resp.status(), 200);
    }
    let svc = TestHarness::builder().data_dir(data.path()).start().await;
    let library: Value = svc.get_json("/api/library").await;
    assert_eq!(library["root"], chosen.path().to_str().unwrap());
}

#[tokio::test]
async fn models_already_under_a_chosen_root_are_listed() {
    let source = FakeModelSource::new().with(qwen());
    let first = harness(&source).await;
    download(&first, QWEN, "Qwen3.6-27B-Q4_K_M.gguf").await;
    let old_root: Value = first.get_json("/api/library").await;

    // Another Dalinar (fresh data dir) pointed at the same folder sees it.
    let second = TestHarness::start().await;
    let library: Value = second
        .put("/api/library/root", &json!({ "path": old_root["root"] }))
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(
        model(&library, "Qwen3.6-27B-Q4_K_M")["family_id"],
        "Qwen/Qwen3.6-27B"
    );
}

#[tokio::test]
async fn a_relative_or_unwritable_library_root_is_rejected() {
    let svc = TestHarness::start().await;
    for path in ["models/here", "/proc/dalinar-cannot-write-here"] {
        let resp = svc.put("/api/library/root", &json!({ "path": path })).await;
        assert_eq!(resp.status(), 400, "{path}");
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body["error"]["code"], "invalid_library_root", "{path}");
    }
    let library: Value = svc.get_json("/api/library").await;
    assert_eq!(
        library["root"],
        svc.data_dir().join("models").to_str().unwrap()
    );
}

#[tokio::test]
async fn the_library_root_cannot_move_while_a_download_runs() {
    let source = FakeModelSource::new().with(qwen());
    source.hold_downloads();
    let svc = harness(&source).await;
    let resp = svc
        .post(
            "/api/downloads",
            &json!({ "repo_id": QWEN, "file": "Qwen3.6-27B-Q4_K_M.gguf" }),
        )
        .await;
    assert_eq!(resp.status(), 202);

    let elsewhere = tempfile::tempdir().unwrap();
    let resp = svc
        .put("/api/library/root", &json!({ "path": elsewhere.path() }))
        .await;
    assert_eq!(resp.status(), 409);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["code"], "downloads_active");
    source.release();
}

#[tokio::test]
async fn each_model_is_listed_with_family_format_quantization_architecture_size_and_provenance() {
    let repo = qwen();
    let size = repo.content("Qwen3.6-27B-Q4_K_M.gguf").len() as u64;
    let revision = repo.revision.clone();
    let svc = harness(&FakeModelSource::new().with(repo)).await;
    download(&svc, QWEN, "Qwen3.6-27B-Q4_K_M.gguf").await;

    let library: Value = svc.get_json("/api/library").await;
    let f = family(&library, "Qwen/Qwen3.6-27B");
    assert_eq!(f["name"], "Qwen3.6-27B");
    let m = model(&library, "Qwen3.6-27B-Q4_K_M");
    assert_eq!(m["family_id"], "Qwen/Qwen3.6-27B");
    assert_eq!(m["format"], "gguf");
    assert_eq!(m["quantization"], "Q4_K_M");
    // Read from the file's GGUF header, not the repo metadata.
    assert_eq!(m["architecture"], "qwen3");
    assert_eq!(m["size_bytes"], size);
    assert_eq!(m["path"], "Qwen/Qwen3.6-27B/Qwen3.6-27B-Q4_K_M");
    assert_eq!(
        m["provenance"],
        json!({
            "source": "huggingface",
            // (EC-01) Every download also names its Model Source, so the
            // Library card can show which source a Model came from.
            "model_source": "huggingface",
            "repo_id": QWEN,
            "revision": revision,
            "url": format!("https://huggingface.co/{QWEN}"),
            "paths": ["Qwen3.6-27B-Q4_K_M.gguf"],
        })
    );
    assert!(m["added_at"].as_u64().unwrap() > 1_700_000_000);
}

#[tokio::test]
async fn a_quantization_missing_from_the_file_name_comes_from_the_gguf_header() {
    let svc = harness(&FakeModelSource::new().with(qwen())).await;
    download(&svc, QWEN, "qwen-custom.gguf").await;

    let library: Value = svc.get_json("/api/library").await;
    assert_eq!(model(&library, "qwen-custom")["quantization"], "Q6_K");
}

#[tokio::test]
async fn disk_usage_is_reported_per_model_per_family_and_in_total() {
    let svc = harness(&FakeModelSource::new().with(qwen()).with(gemma())).await;
    download(&svc, QWEN, "Qwen3.6-27B-Q4_K_M.gguf").await;
    download(&svc, QWEN, "Qwen3.6-27B-Q8_0.gguf").await;
    download(
        &svc,
        "ggml-org/gemma-4-E2B-it-GGUF",
        "gemma-4-E2B-it-Q8_0.gguf",
    )
    .await;

    let library: Value = svc.get_json("/api/library").await;
    let root = PathBuf::from(library["root"].as_str().unwrap());
    let q4 = du(&root.join("Qwen/Qwen3.6-27B/Qwen3.6-27B-Q4_K_M"));
    let q8 = du(&root.join("Qwen/Qwen3.6-27B/Qwen3.6-27B-Q8_0"));
    let gemma = du(&root.join("google/gemma-4-E2B-it/gemma-4-E2B-it-Q8_0"));

    assert_eq!(
        model(&library, "Qwen3.6-27B-Q4_K_M")["disk_usage_bytes"],
        q4
    );
    assert_eq!(model(&library, "Qwen3.6-27B-Q8_0")["disk_usage_bytes"], q8);
    assert_eq!(
        family(&library, "Qwen/Qwen3.6-27B")["disk_usage_bytes"],
        q4 + q8
    );
    assert_eq!(
        family(&library, "google/gemma-4-E2B-it")["disk_usage_bytes"],
        gemma
    );
    assert_eq!(library["disk_usage_bytes"], q4 + q8 + gemma);
    assert_eq!(library["model_count"], 3);
    // Every Model's files count, so usage is at least the Model's size.
    assert!(
        q4 >= model(&library, "Qwen3.6-27B-Q4_K_M")["size_bytes"]
            .as_u64()
            .unwrap()
    );
}

#[tokio::test]
async fn families_are_listed_by_name_with_their_models_by_name() {
    let svc = harness(&FakeModelSource::new().with(qwen()).with(gemma())).await;
    download(&svc, QWEN, "Qwen3.6-27B-Q8_0.gguf").await;
    download(
        &svc,
        "ggml-org/gemma-4-E2B-it-GGUF",
        "gemma-4-E2B-it-Q8_0.gguf",
    )
    .await;
    download(&svc, QWEN, "Qwen3.6-27B-Q4_K_M.gguf").await;

    let library: Value = svc.get_json("/api/library").await;
    let names: Vec<&str> = library["families"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["gemma-4-E2B-it", "Qwen3.6-27B"]);
    let qwen_models: Vec<&str> = family(&library, "Qwen/Qwen3.6-27B")["models"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["name"].as_str().unwrap())
        .collect();
    assert_eq!(qwen_models, ["Qwen3.6-27B-Q4_K_M", "Qwen3.6-27B-Q8_0"]);
}

#[tokio::test]
async fn a_new_model_is_pushed_on_the_library_topic() {
    let svc = harness(&FakeModelSource::new().with(qwen())).await;
    let mut events = svc.events().await;
    let initial = events.next_of("library").await;
    assert_eq!(initial["model_count"], 0);

    svc.post_json::<Value>(
        "/api/downloads",
        &json!({ "repo_id": QWEN, "file": "Qwen3.6-27B-Q4_K_M.gguf" }),
    )
    .await;
    let updated = events.next_of("library").await;
    assert_eq!(updated["model_count"], 1);
    assert_eq!(updated, svc.get_json::<Value>("/api/library").await);
}
