//! The download queue: about two downloads at once, pause / resume / cancel,
//! and resuming after network drops and service restarts, all through
//! `/api/downloads` with the fake Model Source.

use std::path::{Path, PathBuf};

use dalinar_testkit::fakes::gguf::gguf;
use dalinar_testkit::fakes::model_source::CHUNK;
use dalinar_testkit::sse::EventStream;
use dalinar_testkit::{FakeModelSource, FakeRepo, TestHarness};
use serde_json::{Value, json};

const QWEN: &str = "unsloth/Qwen3.6-27B-GGUF";
const Q4: &str = "Qwen3.6-27B-Q4_K_M.gguf";
const Q5: &str = "Qwen3.6-27B-Q5_K_M.gguf";
const Q6: &str = "Qwen3.6-27B-Q6_K.gguf";
const Q4_DIR: &str = "Qwen/Qwen3.6-27B/Qwen3.6-27B-Q4_K_M";

fn qwen() -> FakeRepo {
    FakeRepo::new(QWEN)
        .base_model("Qwen/Qwen3.6-27B")
        .gguf(Q4, gguf("qwen3").filler(10_000))
        .gguf(Q5, gguf("qwen3").filler(11_000))
        .gguf(Q6, gguf("qwen3").filler(12_000))
}

async fn harness(source: &FakeModelSource) -> TestHarness {
    TestHarness::builder()
        .model_source(source.clone())
        .start()
        .await
}

async fn start(svc: &TestHarness, file: &str) -> Value {
    let resp = svc
        .post("/api/downloads", &json!({ "repo_id": QWEN, "file": file }))
        .await;
    assert_eq!(resp.status(), 202);
    resp.json().await.unwrap()
}

fn id(download: &Value) -> String {
    download["id"].as_str().unwrap().to_owned()
}

/// Wait on the `downloads` topic until download `id` matches `pred`.
async fn wait_for(events: &mut EventStream, id: &str, pred: impl Fn(&Value) -> bool) -> Value {
    loop {
        let all = events.next_of("downloads").await;
        if let Some(d) = all["downloads"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["id"] == id)
            && pred(d)
        {
            return d.clone();
        }
    }
}

async fn finished(events: &mut EventStream, id: &str) -> Value {
    wait_for(events, id, |d| {
        d["state"] == "completed" || d["state"] == "failed"
    })
    .await
}

async fn control(svc: &TestHarness, id: &str, action: &str) -> reqwest::Response {
    svc.post(&format!("/api/downloads/{id}/{action}"), &json!({}))
        .await
}

async fn control_ok(svc: &TestHarness, id: &str, action: &str) -> Value {
    let resp = control(svc, id, action).await;
    assert_eq!(resp.status(), 200, "{action} {id}");
    resp.json().await.unwrap()
}

fn states(view: &Value) -> Vec<String> {
    view["downloads"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["state"].as_str().unwrap().to_owned())
        .collect()
}

/// Every file below `dir`, relative to it (hidden ones included).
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

async fn library_root(svc: &TestHarness) -> PathBuf {
    let library: Value = svc.get_json("/api/library").await;
    PathBuf::from(library["root"].as_str().unwrap())
}

/// Offsets the fake was asked to start `path` at, in order.
fn offsets(source: &FakeModelSource, path: &str) -> Vec<u64> {
    source
        .downloads()
        .into_iter()
        .filter(|c| c.path == path)
        .map(|c| c.offset)
        .collect()
}

#[tokio::test]
async fn two_downloads_run_at_once_and_the_rest_wait_in_the_queue() {
    let source = FakeModelSource::new().with(qwen());
    source.hold_downloads();
    let svc = harness(&source).await;
    let mut events = svc.events().await;

    let a = start(&svc, Q4).await;
    let b = start(&svc, Q5).await;
    let c = start(&svc, Q6).await;
    assert_eq!(a["state"], "downloading");
    assert_eq!(b["state"], "downloading");
    assert_eq!(c["state"], "queued");

    let view: Value = svc.get_json("/api/downloads").await;
    assert_eq!(view["max_concurrent"], 2);
    assert_eq!(states(&view), ["downloading", "downloading", "queued"]);
    // Both have their first bytes (one view: messages carry the whole list).
    loop {
        let view = events.next_of("downloads").await;
        let bytes: Vec<_> = view["downloads"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| d["downloaded_bytes"].as_u64().unwrap())
            .collect();
        if bytes.len() == 3 && bytes[..2] == [CHUNK as u64; 2] {
            break;
        }
    }
    assert_eq!(source.downloads().len(), 2, "the queued one hasn't started");

    source.release();
    loop {
        let view = events.next_of("downloads").await;
        if states(&view) == ["completed"; 3] {
            break;
        }
        assert!(!states(&view).iter().any(|s| s == "failed"), "{view:#}");
    }
    let library: Value = svc.get_json("/api/library").await;
    assert_eq!(library["model_count"], 3, "{library:#}");
}

#[tokio::test]
async fn how_many_downloads_run_at_once_is_configurable() {
    let source = FakeModelSource::new().with(qwen());
    source.hold_downloads();
    let svc = TestHarness::builder()
        .model_source(source.clone())
        .config(|c| c.max_concurrent_downloads = 1)
        .start()
        .await;

    start(&svc, Q4).await;
    let second = start(&svc, Q5).await;
    assert_eq!(second["state"], "queued");
    let view: Value = svc.get_json("/api/downloads").await;
    assert_eq!(view["max_concurrent"], 1);
    assert_eq!(states(&view), ["downloading", "queued"]);
    source.release();
}

#[tokio::test]
async fn pausing_a_running_download_lets_the_next_queued_one_start() {
    let source = FakeModelSource::new().with(qwen());
    source.hold_downloads();
    let svc = TestHarness::builder()
        .model_source(source.clone())
        .config(|c| c.max_concurrent_downloads = 1)
        .start()
        .await;
    let mut events = svc.events().await;

    let first = start(&svc, Q4).await;
    let second = id(&start(&svc, Q5).await);
    let paused = control_ok(&svc, &id(&first), "pause").await;
    assert_eq!(paused["state"], "paused");

    let view: Value = svc.get_json("/api/downloads").await;
    assert_eq!(states(&view), ["paused", "downloading"]);
    wait_for(&mut events, &second, |d| d["downloaded_bytes"] == CHUNK).await;
    assert_eq!(offsets(&source, Q5), [0]);
    source.release();
}

#[tokio::test]
async fn a_paused_download_resumes_from_where_it_stopped() {
    let repo = qwen();
    let content = repo.content(Q4);
    let source = FakeModelSource::new().with(repo);
    source.hold_downloads();
    let svc = harness(&source).await;
    let mut events = svc.events().await;

    let d = id(&start(&svc, Q4).await);
    wait_for(&mut events, &d, |d| d["downloaded_bytes"] == CHUNK).await;
    let paused = control_ok(&svc, &d, "pause").await;
    assert_eq!(paused["state"], "paused");
    assert_eq!(paused["downloaded_bytes"], CHUNK);

    // Nothing moves while paused.
    source.release();
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let view: Value = svc.get_json("/api/downloads").await;
    assert_eq!(view["downloads"][0]["state"], "paused");
    assert_eq!(offsets(&source, Q4), [0]);

    let resumed = control_ok(&svc, &d, "resume").await;
    assert_eq!(resumed["state"], "downloading");
    let done = finished(&mut events, &d).await;
    assert_eq!(done["state"], "completed", "{done:#}");
    assert_eq!(offsets(&source, Q4), [0, CHUNK as u64]);

    let stored = library_root(&svc).await.join(Q4_DIR).join(Q4);
    assert_eq!(std::fs::read(stored).unwrap(), content);
}

#[tokio::test]
async fn a_paused_download_can_be_resumed_before_it_ever_started() {
    let source = FakeModelSource::new().with(qwen());
    source.hold_downloads();
    let svc = TestHarness::builder()
        .model_source(source.clone())
        .config(|c| c.max_concurrent_downloads = 1)
        .start()
        .await;
    let mut events = svc.events().await;

    start(&svc, Q4).await;
    let queued = id(&start(&svc, Q5).await);
    assert_eq!(control_ok(&svc, &queued, "pause").await["state"], "paused");
    assert_eq!(control_ok(&svc, &queued, "resume").await["state"], "queued");

    source.release();
    let done = finished(&mut events, &queued).await;
    assert_eq!(done["state"], "completed");
}

#[tokio::test]
async fn cancelling_a_download_deletes_its_partial_files() {
    let source = FakeModelSource::new().with(qwen());
    source.hold_downloads();
    let svc = harness(&source).await;
    let mut events = svc.events().await;

    let d = id(&start(&svc, Q4).await);
    wait_for(&mut events, &d, |d| d["downloaded_bytes"] == CHUNK).await;
    let root = library_root(&svc).await;
    assert_ne!(
        files_under(&root),
        Vec::<PathBuf>::new(),
        "partial file exists"
    );

    let cancelled = control_ok(&svc, &d, "cancel").await;
    assert_eq!(cancelled["state"], "cancelled");
    assert_eq!(cancelled["downloaded_bytes"], 0);
    assert_eq!(files_under(&root), Vec::<PathBuf>::new());

    source.release();
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let library: Value = svc.get_json("/api/library").await;
    assert_eq!(library["model_count"], 0);
    assert_eq!(files_under(&root), Vec::<PathBuf>::new());
    assert_eq!(offsets(&source, Q4), [0]);
}

#[tokio::test]
async fn cancelling_a_paused_download_deletes_its_partial_files() {
    let source = FakeModelSource::new().with(qwen());
    source.hold_downloads();
    let svc = harness(&source).await;
    let mut events = svc.events().await;

    let d = id(&start(&svc, Q4).await);
    wait_for(&mut events, &d, |d| d["downloaded_bytes"] == CHUNK).await;
    control_ok(&svc, &d, "pause").await;
    let root = library_root(&svc).await;
    assert_ne!(files_under(&root), Vec::<PathBuf>::new());

    assert_eq!(control_ok(&svc, &d, "cancel").await["state"], "cancelled");
    assert_eq!(files_under(&root), Vec::<PathBuf>::new());
    source.release();
}

#[tokio::test]
async fn a_cancelled_queued_download_never_starts() {
    let source = FakeModelSource::new().with(qwen());
    source.hold_downloads();
    let svc = TestHarness::builder()
        .model_source(source.clone())
        .config(|c| c.max_concurrent_downloads = 1)
        .start()
        .await;
    let mut events = svc.events().await;

    let first = id(&start(&svc, Q4).await);
    let queued = id(&start(&svc, Q5).await);
    assert_eq!(
        control_ok(&svc, &queued, "cancel").await["state"],
        "cancelled"
    );

    source.release();
    finished(&mut events, &first).await;
    let view: Value = svc.get_json("/api/downloads").await;
    assert_eq!(states(&view), ["completed", "cancelled"]);
    assert_eq!(offsets(&source, Q5), Vec::<u64>::new());
}

#[tokio::test]
async fn a_cancelled_or_completed_download_cannot_be_resumed_or_paused() {
    let source = FakeModelSource::new().with(qwen());
    let svc = harness(&source).await;
    let mut events = svc.events().await;
    let done = id(&start(&svc, Q4).await);
    finished(&mut events, &done).await;

    for action in ["pause", "resume", "cancel"] {
        let resp = control(&svc, &done, action).await;
        assert_eq!(resp.status(), 409, "{action}");
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body["error"]["code"], "invalid_download_state");
    }
    let resp = control(&svc, "dl-404", "pause").await;
    assert_eq!(resp.status(), 404);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["code"], "download_not_found");
}

#[tokio::test]
async fn a_finished_download_can_be_dismissed_but_a_running_one_cannot() {
    let source = FakeModelSource::new().with(qwen());
    let svc = harness(&source).await;
    let mut events = svc.events().await;
    let done = id(&start(&svc, Q4).await);
    finished(&mut events, &done).await;

    source.hold_downloads();
    let running = id(&start(&svc, Q5).await);
    let resp = svc.delete(&format!("/api/downloads/{running}")).await;
    assert_eq!(resp.status(), 409);

    let resp = svc.delete(&format!("/api/downloads/{done}")).await;
    assert_eq!(resp.status(), 204);
    let view: Value = svc.get_json("/api/downloads").await;
    assert_eq!(view["downloads"].as_array().unwrap().len(), 1);
    assert_eq!(view["downloads"][0]["id"], running.as_str());
    // The Model itself stays in the Library.
    let library: Value = svc.get_json("/api/library").await;
    assert_eq!(library["model_count"], 1);
    source.release();
}

#[tokio::test]
async fn a_dropped_connection_resumes_where_it_stopped() {
    let repo = qwen();
    let content = repo.content(Q4);
    let source = FakeModelSource::new().with(repo);
    source.interrupt(QWEN, Q4, 3000);
    let svc = harness(&source).await;
    let mut events = svc.events().await;

    let d = id(&start(&svc, Q4).await);
    let done = finished(&mut events, &d).await;
    assert_eq!(done["state"], "completed", "{done:#}");
    assert_eq!(offsets(&source, Q4), [0, 3000]);

    let stored = library_root(&svc).await.join(Q4_DIR).join(Q4);
    assert_eq!(std::fs::read(stored).unwrap(), content);
}

#[tokio::test]
async fn a_download_that_cannot_reconnect_fails_but_keeps_what_it_has() {
    let repo = qwen();
    let content = repo.content(Q4);
    let source = FakeModelSource::new().with(repo);
    source.hold_downloads();
    let svc = harness(&source).await;
    let mut events = svc.events().await;

    let d = id(&start(&svc, Q4).await);
    wait_for(&mut events, &d, |d| d["downloaded_bytes"] == CHUNK).await;
    source.go_offline("network is unreachable");
    source.release();
    let failed = finished(&mut events, &d).await;
    assert_eq!(failed["state"], "failed");
    assert_eq!(failed["error"]["code"], "download_interrupted");
    assert_eq!(failed["downloaded_bytes"], CHUNK);

    source.go_online();
    assert_eq!(control_ok(&svc, &d, "resume").await["state"], "downloading");
    let done = finished(&mut events, &d).await;
    assert_eq!(done["state"], "completed", "{done:#}");
    assert_eq!(offsets(&source, Q4).last(), Some(&(CHUNK as u64)));
    let stored = library_root(&svc).await.join(Q4_DIR).join(Q4);
    assert_eq!(std::fs::read(stored).unwrap(), content);
}

#[tokio::test]
async fn downloads_resume_after_the_service_restarts() {
    let data = tempfile::tempdir().unwrap();
    let repo = qwen();
    let revision = repo.revision.clone();
    let content = repo.content(Q4);
    let source = FakeModelSource::new().with(repo);
    source.hold_downloads();

    let svc = TestHarness::builder()
        .model_source(source.clone())
        .data_dir(data.path())
        .start()
        .await;
    let mut events = svc.events().await;
    let d = id(&start(&svc, Q4).await);
    wait_for(&mut events, &d, |d| d["downloaded_bytes"] == CHUNK).await;
    drop(events);
    svc.stop().await;

    source.release();
    let svc = TestHarness::builder()
        .model_source(source.clone())
        .data_dir(data.path())
        .start()
        .await;
    let mut events = svc.events().await;
    let done = finished(&mut events, &d).await;
    assert_eq!(done["state"], "completed", "{done:#}");

    let calls: Vec<_> = source
        .downloads()
        .into_iter()
        .filter(|c| c.path == Q4)
        .collect();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[1].offset, CHUNK as u64, "resumed, not restarted");
    assert_eq!(calls[1].revision, revision, "same pinned revision");
    let stored = library_root(&svc).await.join(Q4_DIR).join(Q4);
    assert_eq!(std::fs::read(stored).unwrap(), content);
}

#[tokio::test]
async fn the_queue_survives_a_restart_with_paused_and_queued_downloads_in_order() {
    let data = tempfile::tempdir().unwrap();
    let source = FakeModelSource::new().with(qwen());
    source.hold_downloads();
    let svc = TestHarness::builder()
        .model_source(source.clone())
        .data_dir(data.path())
        .config(|c| c.max_concurrent_downloads = 1)
        .start()
        .await;
    let mut events = svc.events().await;
    let a = id(&start(&svc, Q4).await);
    let b = id(&start(&svc, Q5).await);
    let c = id(&start(&svc, Q6).await);
    wait_for(&mut events, &a, |d| d["downloaded_bytes"] == CHUNK).await;
    control_ok(&svc, &a, "pause").await;
    drop(events);
    svc.stop().await;

    let svc = TestHarness::builder()
        .model_source(source.clone())
        .data_dir(data.path())
        .config(|c| c.max_concurrent_downloads = 1)
        .start()
        .await;
    let view: Value = svc.get_json("/api/downloads").await;
    let ids: Vec<&str> = view["downloads"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, [a.as_str(), b.as_str(), c.as_str()]);
    assert_eq!(states(&view), ["paused", "downloading", "queued"]);
    assert_eq!(view["downloads"][0]["downloaded_bytes"], CHUNK);

    source.release();
    let resp = svc
        .post("/api/downloads", &json!({ "repo_id": QWEN, "file": Q4 }))
        .await;
    assert_eq!(resp.status(), 409, "Q4 is still in the queue (paused)");
}

#[tokio::test]
async fn a_resumed_file_is_verified_including_the_bytes_from_before() {
    let data = tempfile::tempdir().unwrap();
    let source = FakeModelSource::new().with(qwen());
    source.hold_downloads();
    let svc = TestHarness::builder()
        .model_source(source.clone())
        .data_dir(data.path())
        .start()
        .await;
    let mut events = svc.events().await;
    let d = id(&start(&svc, Q4).await);
    wait_for(&mut events, &d, |d| d["downloaded_bytes"] == CHUNK).await;
    let root = library_root(&svc).await;
    drop(events);
    svc.stop().await;

    // The disk mangles the partial file while the service is down.
    let partial = files_under(&root)
        .into_iter()
        .find(|p| p.to_string_lossy().ends_with(".part"))
        .expect("a partial file");
    let partial = root.join(partial);
    let mut bytes = std::fs::read(&partial).unwrap();
    bytes[10] ^= 0xff;
    std::fs::write(&partial, bytes).unwrap();

    source.release();
    let svc = TestHarness::builder()
        .model_source(source.clone())
        .data_dir(data.path())
        .start()
        .await;
    let mut events = svc.events().await;
    let done = finished(&mut events, &d).await;
    assert_eq!(done["state"], "failed");
    assert_eq!(done["error"]["code"], "checksum_mismatch");
    let library: Value = svc.get_json("/api/library").await;
    assert_eq!(library["model_count"], 0);
    assert_eq!(files_under(&root), Vec::<PathBuf>::new());
}

#[tokio::test]
async fn progress_is_streamed_while_bytes_arrive() {
    let source = FakeModelSource::new().with(qwen());
    source.hold_downloads();
    let svc = harness(&source).await;
    let mut events = svc.events().await;

    let d = id(&start(&svc, Q4).await);
    let first = wait_for(&mut events, &d, |d| {
        d["downloaded_bytes"].as_u64() > Some(0)
    })
    .await;
    assert_eq!(first["state"], "downloading");
    assert_eq!(first["downloaded_bytes"], CHUNK);
    source.release();
    let done = finished(&mut events, &d).await;
    assert_eq!(done["downloaded_bytes"], done["total_bytes"]);
}

#[tokio::test]
async fn the_library_folder_cannot_change_while_a_download_is_paused() {
    let source = FakeModelSource::new().with(qwen());
    source.hold_downloads();
    let svc = harness(&source).await;
    let d = id(&start(&svc, Q4).await);
    control_ok(&svc, &d, "pause").await;

    let elsewhere = tempfile::tempdir().unwrap();
    let resp = svc
        .put("/api/library/root", &json!({ "path": elsewhere.path() }))
        .await;
    assert_eq!(resp.status(), 409);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["code"], "downloads_active");

    control_ok(&svc, &d, "cancel").await;
    let resp = svc
        .put("/api/library/root", &json!({ "path": elsewhere.path() }))
        .await;
    assert_eq!(resp.status(), 200);
}
