//! Gated Hugging Face Models and the Hugging Face token (Settings): clear
//! messages for a missing token, a rejected token and a licence not yet
//! accepted; the token is stored user-only, never returned, and sent with
//! downloads only.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use dalinar_testkit::fakes::gguf::gguf;
use dalinar_testkit::sse::EventStream;
use dalinar_testkit::{FakeModelSource, FakeRepo, TestHarness};
use serde_json::{Value, json};

const LLAMA: &str = "meta-llama/Llama-3.2-1B-Instruct-GGUF";
const FILE: &str = "Llama-3.2-1B-Instruct-Q4_K_M.gguf";
const TOKEN_PATH: &str = "/api/settings/huggingface-token";
const GOOD: &str = "hf_GoodTokenWithAccessAbc123";

fn llama() -> FakeRepo {
    FakeRepo::new(LLAMA)
        .base_model("meta-llama/Llama-3.2-1B-Instruct")
        .gated()
        .gguf(FILE, gguf("llama").filler(5_000))
}

async fn harness(source: &FakeModelSource) -> TestHarness {
    TestHarness::builder()
        .model_source(source.clone())
        .start()
        .await
}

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

async fn download(svc: &TestHarness, events: &mut EventStream) -> Value {
    let started: Value = svc
        .post_json("/api/downloads", &json!({ "repo_id": LLAMA, "file": FILE }))
        .await;
    finished(events, started["id"].as_str().unwrap()).await
}

async fn set_token(svc: &TestHarness, token: &str) -> reqwest::Response {
    svc.put(TOKEN_PATH, &json!({ "token": token })).await
}

/// Every file below `dir` whose content contains `needle`.
fn files_containing(dir: &Path, needle: &str) -> Vec<PathBuf> {
    fn walk(dir: &Path, needle: &[u8], out: &mut Vec<PathBuf>) {
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, needle, out);
            } else if std::fs::read(&p).is_ok_and(|b| b.windows(needle.len()).any(|w| w == needle))
            {
                out.push(p);
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, needle.as_bytes(), &mut out);
    out
}

fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[tokio::test]
async fn a_gated_model_without_a_token_says_a_token_is_needed() {
    let source = FakeModelSource::new().with(llama());
    let svc = harness(&source).await;
    let mut events = svc.events().await;

    let done = download(&svc, &mut events).await;
    assert_eq!(done["state"], "failed");
    assert_eq!(done["error"]["code"], "gated_token_required");
    let message = done["error"]["message"].as_str().unwrap();
    assert!(message.contains("token"), "{message}");
    assert!(message.contains("Settings"), "{message}");
    assert_eq!(source.downloads()[0].token, None);
}

#[tokio::test]
async fn a_token_hugging_face_does_not_accept_is_reported_as_rejected() {
    let source = FakeModelSource::new().with(llama());
    let svc = harness(&source).await;
    let mut events = svc.events().await;
    set_token(&svc, "hf_Mistyped").await;

    let done = download(&svc, &mut events).await;
    assert_eq!(done["error"]["code"], "gated_token_rejected");
    let message = done["error"]["message"].as_str().unwrap();
    assert!(message.contains("Settings"), "{message}");
}

#[tokio::test]
async fn a_valid_token_without_the_licence_says_to_accept_it_on_hugging_face() {
    let source = FakeModelSource::new().with(llama());
    source.valid_token(GOOD);
    let svc = harness(&source).await;
    let mut events = svc.events().await;
    set_token(&svc, GOOD).await;

    let done = download(&svc, &mut events).await;
    assert_eq!(done["error"]["code"], "gated_license_required");
    let message = done["error"]["message"].as_str().unwrap();
    assert!(
        message.contains(&format!("https://huggingface.co/{LLAMA}")),
        "{message}"
    );
    assert!(message.contains("licence"), "{message}");
}

#[tokio::test]
async fn with_the_licence_accepted_the_gated_model_downloads_using_the_token() {
    let source = FakeModelSource::new().with(llama().license_accepted_by(GOOD));
    let svc = harness(&source).await;
    let mut events = svc.events().await;
    set_token(&svc, GOOD).await;

    let done = download(&svc, &mut events).await;
    assert_eq!(done["state"], "completed", "{done:#}");
    assert_eq!(source.downloads()[0].token.as_deref(), Some(GOOD));
    let library: Value = svc.get_json("/api/library").await;
    assert_eq!(library["model_count"], 1);
}

#[tokio::test]
async fn after_adding_the_token_a_failed_gated_download_can_be_resumed() {
    let source = FakeModelSource::new().with(llama().license_accepted_by(GOOD));
    let svc = harness(&source).await;
    let mut events = svc.events().await;

    let failed = download(&svc, &mut events).await;
    assert_eq!(failed["error"]["code"], "gated_token_required");
    let id = failed["id"].as_str().unwrap();

    set_token(&svc, GOOD).await;
    let resumed: Value = svc
        .post_json(&format!("/api/downloads/{id}/resume"), &json!({}))
        .await;
    assert_eq!(resumed["state"], "downloading");
    assert!(resumed["error"].is_null());
    let done = finished(&mut events, id).await;
    assert_eq!(done["state"], "completed", "{done:#}");
}

#[tokio::test]
async fn no_token_is_set_at_first() {
    let svc = TestHarness::start().await;
    let status: Value = svc.get_json(TOKEN_PATH).await;
    assert_eq!(status, json!({ "set": false }));
}

#[tokio::test]
async fn the_token_is_never_returned_by_the_api() {
    let source = FakeModelSource::new().with(llama().license_accepted_by(GOOD));
    let svc = harness(&source).await;
    let mut events = svc.events().await;

    let resp = set_token(&svc, GOOD).await;
    assert_eq!(resp.status(), 200);
    let body = resp.text().await.unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap(),
        json!({ "set": true })
    );
    download(&svc, &mut events).await;

    for path in [TOKEN_PATH, "/api/downloads", "/api/library", "/api/service"] {
        let body = svc.get(path).await.text().await.unwrap();
        assert!(!body.contains(GOOD), "{path} leaks the token: {body}");
        assert!(
            !body.contains("GoodToken"),
            "{path} leaks part of the token"
        );
    }
}

#[tokio::test]
async fn the_token_is_stored_on_the_host_readable_by_the_user_only() {
    let svc = TestHarness::start().await;
    set_token(&svc, GOOD).await;

    let files = files_containing(svc.data_dir(), GOOD);
    assert_eq!(files.len(), 1, "stored exactly once: {files:?}");
    assert_eq!(mode(&files[0]), 0o600, "{:?}", files[0]);
    assert_eq!(mode(files[0].parent().unwrap()), 0o700);
}

#[tokio::test]
async fn the_token_can_be_changed_and_removed() {
    let source = FakeModelSource::new().with(llama().license_accepted_by(GOOD));
    let svc = harness(&source).await;
    let mut events = svc.events().await;

    set_token(&svc, "hf_OldToken").await;
    set_token(&svc, GOOD).await;
    download(&svc, &mut events).await;
    assert_eq!(source.downloads()[0].token.as_deref(), Some(GOOD));
    assert_eq!(
        files_containing(svc.data_dir(), "hf_OldToken"),
        Vec::<PathBuf>::new()
    );

    let resp = svc.delete(TOKEN_PATH).await;
    assert_eq!(resp.status(), 200);
    let status: Value = svc.get_json(TOKEN_PATH).await;
    assert_eq!(status, json!({ "set": false }));
    assert_eq!(
        files_containing(svc.data_dir(), GOOD),
        Vec::<PathBuf>::new()
    );
}

#[tokio::test]
async fn the_token_survives_a_restart() {
    let data = tempfile::tempdir().unwrap();
    let svc = TestHarness::builder().data_dir(data.path()).start().await;
    set_token(&svc, GOOD).await;
    svc.stop().await;

    let source = FakeModelSource::new().with(llama().license_accepted_by(GOOD));
    let svc = TestHarness::builder()
        .model_source(source.clone())
        .data_dir(data.path())
        .start()
        .await;
    let status: Value = svc.get_json(TOKEN_PATH).await;
    assert_eq!(status, json!({ "set": true }));
    let mut events = svc.events().await;
    assert_eq!(download(&svc, &mut events).await["state"], "completed");
}

#[tokio::test]
async fn a_blank_or_malformed_token_is_refused() {
    let svc = TestHarness::start().await;
    for bad in ["", "   ", "hf_has a space", "hf_\u{7}bell"] {
        let resp = set_token(&svc, bad).await;
        assert_eq!(resp.status(), 400, "{bad:?}");
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body["error"]["code"], "invalid_token");
    }
    let status: Value = svc.get_json(TOKEN_PATH).await;
    assert_eq!(status, json!({ "set": false }));
}

#[tokio::test]
async fn surrounding_whitespace_from_a_paste_is_dropped() {
    let source = FakeModelSource::new().with(llama().license_accepted_by(GOOD));
    let svc = harness(&source).await;
    let mut events = svc.events().await;
    set_token(&svc, &format!("  {GOOD}\n")).await;

    assert_eq!(download(&svc, &mut events).await["state"], "completed");
    assert_eq!(source.downloads()[0].token.as_deref(), Some(GOOD));
}
