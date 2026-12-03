//! Downloading a Model from the (fake) Model Source into the Model Library:
//! `POST /api/downloads`, progress on the `downloads` topic, checksum
//! verification. The queue (concurrency, pause/resume/cancel, restarts,
//! network drops) is `download_queue.rs`; gated Models are
//! `gated_models.rs`.

use std::path::{Path, PathBuf};

use dalinar_testkit::fakes::gguf::gguf;
use dalinar_testkit::fakes::model_source::{DownloadCall, sha256_hex};
use dalinar_testkit::sse::EventStream;
use dalinar_testkit::{FakeModelSource, FakeRepo, TestHarness};
use serde_json::{Value, json};

const QWEN: &str = "unsloth/Qwen3.6-27B-GGUF";
const Q4: &str = "Qwen3.6-27B-Q4_K_M.gguf";
const Q8_1: &str = "Q8_0/Qwen3.6-27B-Q8_0-00001-of-00002.gguf";
const Q8_2: &str = "Q8_0/Qwen3.6-27B-Q8_0-00002-of-00002.gguf";

fn qwen() -> FakeRepo {
    FakeRepo::new(QWEN)
        .base_model("Qwen/Qwen3.6-27B")
        .gguf(Q4, gguf("qwen3").filler(10_000))
        .gguf(Q8_1, gguf("qwen3").filler(6_000))
        .gguf(Q8_2, gguf("qwen3").filler(6_000))
        .gguf("mmproj-F16.gguf", gguf("clip"))
}

async fn harness(source: &FakeModelSource) -> TestHarness {
    TestHarness::builder()
        .model_source(source.clone())
        .start()
        .await
}

/// Wait on the `downloads` topic until download `id` is completed or failed.
async fn finished(events: &mut EventStream, id: &str) -> Value {
    loop {
        let all = events.next_of("downloads").await;
        if let Some(d) = all["downloads"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["id"] == id)
            && (d["state"] == "completed" || d["state"] == "failed")
        {
            return d.clone();
        }
    }
}

async fn download(svc: &TestHarness, repo_id: &str, file: &str) -> Value {
    let mut events = svc.events().await;
    let started: Value = svc
        .post_json(
            "/api/downloads",
            &json!({ "repo_id": repo_id, "file": file }),
        )
        .await;
    finished(&mut events, started["id"].as_str().unwrap()).await
}

/// Every file below `dir`, relative to it.
fn files_under(dir: &Path) -> Vec<PathBuf> {
    fn walk(base: &Path, dir: &Path, out: &mut Vec<PathBuf>) {
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(base, &p, out);
            } else {
                out.push(p.strip_prefix(base).unwrap().to_owned());
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out);
    out.sort();
    out
}

fn library_root(library: &Value) -> PathBuf {
    PathBuf::from(library["root"].as_str().unwrap())
}

#[tokio::test]
async fn a_downloaded_model_is_stored_under_its_family_in_the_library() {
    let repo = qwen();
    let content = repo.content(Q4);
    let source = FakeModelSource::new().with(repo);
    let svc = harness(&source).await;

    let done = download(&svc, QWEN, Q4).await;
    assert_eq!(done["state"], "completed", "{done:#}");

    let library: Value = svc.get_json("/api/library").await;
    let stored = library_root(&library)
        .join("Qwen/Qwen3.6-27B/Qwen3.6-27B-Q4_K_M")
        .join(Q4);
    assert_eq!(std::fs::read(&stored).unwrap(), content);
    assert_eq!(done["model_id"], library["families"][0]["models"][0]["id"]);
}

#[tokio::test]
async fn downloads_come_from_the_revision_the_file_list_belongs_to() {
    let repo = qwen();
    let revision = repo.revision.clone();
    let source = FakeModelSource::new().with(repo);
    let svc = harness(&source).await;

    download(&svc, QWEN, Q4).await;

    assert_eq!(
        source.downloads(),
        [
            DownloadCall::new(QWEN, &revision, Q4),
            // The Vision Projector downloads with the Model (17).
            DownloadCall::new(QWEN, &revision, "mmproj-F16.gguf"),
        ]
    );
}

#[tokio::test]
async fn starting_a_download_returns_at_once_and_progress_is_streamed() {
    let repo = qwen();
    // Model plus its Vision Projector (17).
    let size = repo.content(Q4).len() as u64 + gguf("clip").bytes().len() as u64;
    let source = FakeModelSource::new().with(repo);
    source.hold_downloads();
    let svc = harness(&source).await;
    let mut events = svc.events().await;

    let resp = svc
        .post("/api/downloads", &json!({ "repo_id": QWEN, "file": Q4 }))
        .await;
    assert_eq!(resp.status(), 202);
    let started: Value = resp.json().await.unwrap();
    assert_eq!(started["state"], "downloading");
    assert_eq!(started["total_bytes"], size);
    assert_eq!(started["model_name"], "Qwen3.6-27B-Q4_K_M");
    assert_eq!(started["family"]["id"], "Qwen/Qwen3.6-27B");

    let listed: Value = svc.get_json("/api/downloads").await;
    assert_eq!(listed["downloads"][0]["state"], "downloading");

    source.release();
    let done = finished(&mut events, started["id"].as_str().unwrap()).await;
    assert_eq!(done["state"], "completed");
    assert_eq!(done["downloaded_bytes"], size);
}

#[tokio::test]
async fn a_checksum_mismatch_fails_the_download_and_nothing_enters_the_library() {
    let source = FakeModelSource::new().with(qwen());
    source.corrupt(QWEN, Q4);
    let svc = harness(&source).await;

    let done = download(&svc, QWEN, Q4).await;
    assert_eq!(done["state"], "failed");
    assert_eq!(done["error"]["code"], "checksum_mismatch");
    assert!(done["model_id"].is_null());

    let library: Value = svc.get_json("/api/library").await;
    assert_eq!(library["families"], json!([]));
    assert_eq!(library["model_count"], 0);
    assert_eq!(files_under(&library_root(&library)), Vec::<PathBuf>::new());
}

#[tokio::test]
async fn one_corrupt_shard_fails_the_whole_model() {
    let source = FakeModelSource::new().with(qwen());
    source.corrupt(QWEN, Q8_2);
    let svc = harness(&source).await;

    let done = download(&svc, QWEN, Q8_1).await;
    assert_eq!(done["error"]["code"], "checksum_mismatch");

    let library: Value = svc.get_json("/api/library").await;
    assert_eq!(library["model_count"], 0);
    assert_eq!(files_under(&library_root(&library)), Vec::<PathBuf>::new());
}

#[tokio::test]
async fn a_sharded_model_downloads_every_shard_into_one_model() {
    let repo = qwen();
    let (s1, s2) = (repo.content(Q8_1), repo.content(Q8_2));
    let source = FakeModelSource::new().with(repo);
    let svc = harness(&source).await;

    // Any shard names the Model.
    let done = download(&svc, QWEN, Q8_2).await;
    assert_eq!(done["state"], "completed", "{done:#}");
    assert_eq!(done["file"], Q8_1);

    let library: Value = svc.get_json("/api/library").await;
    let model = &library["families"][0]["models"][0];
    assert_eq!(model["name"], "Qwen3.6-27B-Q8_0");
    assert_eq!(model["size_bytes"], (s1.len() + s2.len()) as u64);
    let dir = library_root(&library).join(model["path"].as_str().unwrap());
    assert_eq!(
        std::fs::read(dir.join("Qwen3.6-27B-Q8_0-00001-of-00002.gguf")).unwrap(),
        s1
    );
    assert_eq!(
        std::fs::read(dir.join("Qwen3.6-27B-Q8_0-00002-of-00002.gguf")).unwrap(),
        s2
    );
}

#[tokio::test]
async fn a_model_already_in_the_library_is_not_downloaded_again() {
    let source = FakeModelSource::new().with(qwen());
    let svc = harness(&source).await;
    download(&svc, QWEN, Q4).await;

    let resp = svc
        .post("/api/downloads", &json!({ "repo_id": QWEN, "file": Q4 }))
        .await;
    assert_eq!(resp.status(), 409);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["code"], "already_in_library");
    // The first download fetched the Model and its projector (17).
    assert_eq!(source.downloads().len(), 2);
}

#[tokio::test]
async fn search_results_mark_models_already_in_the_library() {
    let source = FakeModelSource::new().with(qwen());
    let svc = harness(&source).await;
    download(&svc, QWEN, Q4).await;

    let results: Value = svc.get_json("/api/sources/huggingface/search?q=qwen").await;
    let models = results["families"][0]["models"].as_array().unwrap();
    let flag =
        |name: &str| models.iter().find(|m| m["name"] == name).unwrap()["in_library"].clone();
    assert_eq!(flag("Qwen3.6-27B-Q4_K_M"), true);
    assert_eq!(flag("Qwen3.6-27B-Q8_0"), false);
}

#[tokio::test]
async fn the_same_model_is_not_downloaded_twice_at_once() {
    let source = FakeModelSource::new().with(qwen());
    source.hold_downloads();
    let svc = harness(&source).await;
    let body = json!({ "repo_id": QWEN, "file": Q4 });
    assert_eq!(svc.post("/api/downloads", &body).await.status(), 202);

    let resp = svc.post("/api/downloads", &body).await;
    assert_eq!(resp.status(), 409);
    let err: Value = resp.json().await.unwrap();
    assert_eq!(err["error"]["code"], "already_downloading");
    source.release();
}

#[tokio::test]
async fn downloading_a_file_that_is_not_a_model_is_404() {
    let source = FakeModelSource::new().with(qwen().file("README.md", "hello"));
    let svc = harness(&source).await;

    for file in ["README.md", "mmproj-F16.gguf", "nope.gguf"] {
        let resp = svc
            .post("/api/downloads", &json!({ "repo_id": QWEN, "file": file }))
            .await;
        assert_eq!(resp.status(), 404, "{file}");
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body["error"]["code"], "model_not_found", "{file}");
    }
}

#[tokio::test]
async fn downloading_from_an_unknown_repo_is_404() {
    let svc = harness(&FakeModelSource::new()).await;
    let resp = svc
        .post(
            "/api/downloads",
            &json!({ "repo_id": "no/such-repo", "file": Q4 }),
        )
        .await;
    assert_eq!(resp.status(), 404);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["code"], "not_found_at_source");
}

#[tokio::test]
async fn a_model_without_a_published_checksum_is_refused() {
    // Small files on Hugging Face (not stored in LFS) have no sha256; the
    // fake treats dot-files that way.
    let repo = FakeRepo::new("odd/Repo-GGUF").gguf(".hidden-Q4_0.gguf", gguf("llama"));
    let svc = harness(&FakeModelSource::new().with(repo)).await;

    let resp = svc
        .post(
            "/api/downloads",
            &json!({ "repo_id": "odd/Repo-GGUF", "file": ".hidden-Q4_0.gguf" }),
        )
        .await;
    assert_eq!(resp.status(), 422);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["code"], "checksum_unavailable");
}

#[tokio::test]
async fn the_verified_checksum_is_recorded_with_the_model() {
    let repo = qwen();
    let sha = sha256_hex(&repo.content(Q4));
    let svc = harness(&FakeModelSource::new().with(repo)).await;
    download(&svc, QWEN, Q4).await;

    let library: Value = svc.get_json("/api/library").await;
    let model = &library["families"][0]["models"][0];
    assert_eq!(model["verified"], true);
    assert_eq!(model["files"][0]["sha256"], sha);
    assert_eq!(model["files"][0]["name"], Q4);
}

#[tokio::test]
async fn a_vision_model_download_brings_its_projector_into_the_library() {
    let repo = qwen();
    let model_size = repo.content(Q4).len() as u64;
    let projector_size = gguf("clip").bytes().len() as u64;
    let svc = harness(&FakeModelSource::new().with(repo)).await;

    let done = download(&svc, QWEN, Q4).await;
    assert_eq!(done["state"], "completed", "{done:#}");
    assert_eq!(done["total_bytes"], json!(model_size + projector_size));

    let library: Value = svc.get_json("/api/library").await;
    let model = &library["families"][0]["models"][0];
    assert_eq!(model["vision_projector"]["name"], "mmproj-F16.gguf");
    assert_eq!(
        model["vision_projector"]["size_bytes"],
        json!(projector_size)
    );
    let dir = library_root(&library).join(model["path"].as_str().unwrap());
    assert!(dir.join("mmproj-F16.gguf").is_file());
}

/// SPEC-B-5: a 100 GB download never starts over. When the source starts
/// refusing mid-download (a token revoked, the licence withdrawn, the file
/// gone), the download fails but keeps what it has, and resuming once
/// that is fixed continues from there. Only a checksum mismatch (or
/// cancelling) throws the bytes away.
#[tokio::test]
async fn a_download_the_source_starts_refusing_keeps_its_partial_files() {
    use dalinar::model_source::SourceErrorKind;
    let source = FakeModelSource::new().with(qwen());
    let svc = harness(&source).await;
    // The first transfer drops at byte 3000; every request after it is
    // refused, as if the token had been revoked meanwhile.
    source.interrupt(QWEN, Q4, 3000);
    source.fail_requests_from(QWEN, Q4, 2, SourceErrorKind::TokenRejected);
    let mut events = svc.events().await;
    let started: Value = svc
        .post_json("/api/downloads", &json!({ "repo_id": QWEN, "file": Q4 }))
        .await;
    let id = started["id"].as_str().unwrap().to_owned();
    let failed = finished(&mut events, &id).await;
    assert_eq!(failed["state"], "failed", "{failed:#}");
    assert_eq!(
        failed["error"]["code"], "gated_token_rejected",
        "{failed:#}"
    );
    assert_eq!(failed["downloaded_bytes"], 3000, "{failed:#}");

    source.clear_failures();
    let resp = svc
        .post(&format!("/api/downloads/{id}/resume"), &json!({}))
        .await;
    assert!(resp.status().is_success(), "{}", resp.text().await.unwrap());
    let done = finished(&mut events, &id).await;
    assert_eq!(done["state"], "completed", "{done:#}");
    assert_eq!(
        source
            .downloads()
            .iter()
            .rfind(|d| d.path == Q4)
            .unwrap()
            .offset,
        3000,
        "resumed where it stopped, not from byte 0"
    );
}
