//! Settings → Downloads (34): how many downloads run at once (saved and
//! applied live, unless the CLI flag or `DALINAR_MAX_DOWNLOADS` wins), and
//! an optional bandwidth limit across every running download.

use std::time::Duration;

use dalinar::config::MaxDownloadsOverride;
use dalinar_testkit::fakes::gguf::gguf;
use dalinar_testkit::fakes::model_source::CHUNK;
use dalinar_testkit::sse::EventStream;
use dalinar_testkit::{FakeModelSource, FakeRepo, TestHarness};
use serde_json::{Value, json};

const QWEN: &str = "unsloth/Qwen3.6-27B-GGUF";
const Q4: &str = "Qwen3.6-27B-Q4_K_M.gguf";
const Q5: &str = "Qwen3.6-27B-Q5_K_M.gguf";
const Q6: &str = "Qwen3.6-27B-Q6_K.gguf";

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

fn states(view: &Value) -> Vec<String> {
    view["downloads"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["state"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn the_downloads_settings_default_to_two_at_once_and_unlimited_bandwidth() {
    let svc = harness(&FakeModelSource::new()).await;
    let settings: Value = svc.get_json("/api/downloads/settings").await;
    assert_eq!(settings["max_concurrent"], 2);
    assert_eq!(settings["max_concurrent_override"], Value::Null);
    assert_eq!(settings["bandwidth_limit_mbps"], Value::Null);
}

#[tokio::test]
async fn raising_downloads_at_once_live_starts_a_queued_download_without_a_restart() {
    let source = FakeModelSource::new().with(qwen());
    source.hold_downloads();
    let svc = TestHarness::builder()
        .model_source(source.clone())
        .config(|c| c.max_concurrent_downloads = 1)
        .start()
        .await;
    let mut events = svc.events().await;

    let a = start(&svc, Q4).await;
    let b = id(&start(&svc, Q5).await);
    assert_eq!(a["state"], "downloading");
    let view: Value = svc.get_json("/api/downloads").await;
    assert_eq!(states(&view), ["downloading", "queued"]);

    let updated: Value = svc
        .put("/api/downloads/settings", &json!({ "max_concurrent": 2 }))
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(updated["max_concurrent"], 2);

    // The previously-queued download starts without the service restarting.
    wait_for(&mut events, &b, |d| d["state"] == "downloading").await;
    let view: Value = svc.get_json("/api/downloads").await;
    assert_eq!(view["max_concurrent"], 2);
    source.release();
}

#[tokio::test]
async fn lowering_downloads_at_once_lets_a_running_download_finish_instead_of_killing_it() {
    let source = FakeModelSource::new().with(qwen());
    source.hold_downloads();
    let svc = harness(&source).await;
    let mut events = svc.events().await;

    let a = id(&start(&svc, Q4).await);
    let b = id(&start(&svc, Q5).await);
    wait_for(&mut events, &a, |d| d["downloaded_bytes"] == json!(CHUNK)).await;
    wait_for(&mut events, &b, |d| d["downloaded_bytes"] == json!(CHUNK)).await;

    let updated: Value = svc
        .put("/api/downloads/settings", &json!({ "max_concurrent": 1 }))
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(updated["max_concurrent"], 1);

    // Both already-running downloads keep going; a new one now waits.
    let view: Value = svc.get_json("/api/downloads").await;
    assert_eq!(states(&view), ["downloading", "downloading"]);
    let c = id(&start(&svc, Q6).await);
    let view: Value = svc.get_json("/api/downloads").await;
    assert_eq!(
        view["downloads"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["id"] == c)
            .unwrap()["state"],
        "queued"
    );

    source.release();
    wait_for(&mut events, &a, |d| d["state"] == "completed").await;
    wait_for(&mut events, &b, |d| d["state"] == "completed").await;
    wait_for(&mut events, &c, |d| d["state"] == "completed").await;
}

#[tokio::test]
async fn downloads_at_once_must_be_between_one_and_eight() {
    let svc = harness(&FakeModelSource::new()).await;
    for bad in [0, 9] {
        let resp = svc
            .put("/api/downloads/settings", &json!({ "max_concurrent": bad }))
            .await;
        assert_eq!(resp.status(), 422, "{bad}");
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body["error"]["code"], "invalid_max_concurrent");
    }
    // Nothing was saved.
    let settings: Value = svc.get_json("/api/downloads/settings").await;
    assert_eq!(settings["max_concurrent"], 2);
}

#[tokio::test]
async fn a_cli_override_wins_over_the_ui_and_is_named_in_the_settings() {
    let svc = TestHarness::builder()
        .model_source(FakeModelSource::new())
        .config(|c| {
            c.max_concurrent_downloads = 5;
            c.max_downloads_override = Some(MaxDownloadsOverride::Cli);
        })
        .start()
        .await;
    let settings: Value = svc.get_json("/api/downloads/settings").await;
    assert_eq!(settings["max_concurrent"], 5);
    assert_eq!(settings["max_concurrent_override"], "cli");

    // The UI's attempt to change it is accepted (so bandwidth can still be
    // saved alongside it) but the override value stays in effect.
    let updated: Value = svc
        .put("/api/downloads/settings", &json!({ "max_concurrent": 2 }))
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(updated["max_concurrent"], 5, "the override still wins");
    assert_eq!(updated["max_concurrent_override"], "cli");
}

#[tokio::test]
async fn an_env_override_wins_over_the_ui_and_is_named_in_the_settings() {
    let svc = TestHarness::builder()
        .model_source(FakeModelSource::new())
        .config(|c| {
            c.max_concurrent_downloads = 6;
            c.max_downloads_override = Some(MaxDownloadsOverride::Env);
        })
        .start()
        .await;
    let settings: Value = svc.get_json("/api/downloads/settings").await;
    assert_eq!(settings["max_concurrent"], 6);
    assert_eq!(settings["max_concurrent_override"], "env");
}

#[tokio::test]
async fn the_bandwidth_limit_is_saved_and_can_be_cleared() {
    let svc = harness(&FakeModelSource::new()).await;
    let updated: Value = svc
        .put(
            "/api/downloads/settings",
            &json!({ "max_concurrent": 2, "bandwidth_limit_mbps": 5.0 }),
        )
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(updated["bandwidth_limit_mbps"], 5.0);

    let settings: Value = svc.get_json("/api/downloads/settings").await;
    assert_eq!(settings["bandwidth_limit_mbps"], 5.0);

    let cleared: Value = svc
        .put(
            "/api/downloads/settings",
            &json!({ "max_concurrent": 2, "bandwidth_limit_mbps": null }),
        )
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(cleared["bandwidth_limit_mbps"], Value::Null);
}

#[tokio::test]
async fn a_non_positive_bandwidth_limit_is_refused() {
    let svc = harness(&FakeModelSource::new()).await;
    for bad in [0.0, -1.0] {
        let resp = svc
            .put(
                "/api/downloads/settings",
                &json!({ "max_concurrent": 2, "bandwidth_limit_mbps": bad }),
            )
            .await;
        assert_eq!(resp.status(), 422, "{bad}");
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body["error"]["code"], "invalid_bandwidth_limit");
    }
}

#[tokio::test]
async fn the_downloads_settings_survive_a_restart() {
    let data = tempfile::tempdir().unwrap();
    let svc = TestHarness::builder()
        .model_source(FakeModelSource::new())
        .data_dir(data.path())
        .start()
        .await;
    svc.put(
        "/api/downloads/settings",
        &json!({ "max_concurrent": 4, "bandwidth_limit_mbps": 12.5 }),
    )
    .await;
    svc.stop().await;

    let svc = TestHarness::builder()
        .model_source(FakeModelSource::new())
        .data_dir(data.path())
        .start()
        .await;
    let settings: Value = svc.get_json("/api/downloads/settings").await;
    assert_eq!(settings["max_concurrent"], 4);
    assert_eq!(settings["bandwidth_limit_mbps"], 12.5);
}

/// A bandwidth-limited download takes measurably longer than an unlimited
/// one. No sleeps are written in this test: the throttle itself (a rate
/// meter in [`dalinar::downloads`]) is what paces the chunks, and the test
/// only measures how long that naturally takes.
#[tokio::test]
async fn the_bandwidth_limit_throttles_the_total_download_rate() {
    const SMALL_FILE: usize = 500; // one chunk; fits in a single read
    const LIMIT_BYTES_PER_SEC: f64 = 800.0;

    let unlimited_source = FakeModelSource::new().with(
        FakeRepo::new(QWEN)
            .base_model("Qwen/Qwen3.6-27B")
            .gguf(Q4, gguf("qwen3").filler(SMALL_FILE)),
    );
    let svc = harness(&unlimited_source).await;
    let t0 = std::time::Instant::now();
    let d = id(&start(&svc, Q4).await);
    let mut events = svc.events().await;
    wait_for(&mut events, &d, |v| v["state"] == "completed").await;
    let unlimited_elapsed = t0.elapsed();
    drop(events);
    svc.stop().await;

    let limited_source = FakeModelSource::new().with(
        FakeRepo::new(QWEN)
            .base_model("Qwen/Qwen3.6-27B")
            .gguf(Q4, gguf("qwen3").filler(SMALL_FILE)),
    );
    let svc = TestHarness::builder()
        .model_source(limited_source)
        .start()
        .await;
    svc.put(
        "/api/downloads/settings",
        &json!({
            "max_concurrent": 2,
            "bandwidth_limit_mbps": LIMIT_BYTES_PER_SEC / 1_000_000.0,
        }),
    )
    .await;
    let t0 = std::time::Instant::now();
    let d = id(&start(&svc, Q4).await);
    let mut events = svc.events().await;
    wait_for(&mut events, &d, |v| v["state"] == "completed").await;
    let limited_elapsed = t0.elapsed();

    assert!(
        limited_elapsed >= Duration::from_millis(400),
        "a {SMALL_FILE}-byte download limited to {LIMIT_BYTES_PER_SEC} bytes/s should take \
         about {:?}, took {limited_elapsed:?}",
        Duration::from_secs_f64(SMALL_FILE as f64 / LIMIT_BYTES_PER_SEC)
    );
    assert!(
        limited_elapsed > unlimited_elapsed + Duration::from_millis(300),
        "limited {limited_elapsed:?} should be measurably longer than unlimited {unlimited_elapsed:?}"
    );
}
