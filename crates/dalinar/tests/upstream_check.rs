//! The upstream-version check (engine-catalog-freshness 01) through the
//! control API and the `engines` topic.
//!
//! The bundled manifests declare `[upstream_check]` blocks (spec: every
//! bundled Engine), so the check runs in the default harness; the seam is
//! the fake installed via `.upstream_source(...)`.

use dalinar::upstream_check::UpstreamCheckView;
use dalinar_testkit::TestHarness;
use dalinar_testkit::fakes::engines::{FAKE_ENGINE_ID, fake_engine_with};
use dalinar_testkit::fakes::upstream_source::FakeUpstreamSource;
use serde_json::{Value, json};

fn engine_checker_manifest(block: &str) -> dalinar::catalog::ManifestFile {
    fake_engine_with(|m| {
        assert!(m.ends_with('\n'), "fake manifest ends with a newline");
        m + block
    })
}

/// Wait for the `engines` topic to carry the fake's check result.
async fn wait_for_check(svc: &TestHarness, id: &str, status: &str) -> Value {
    let mut events = svc.events().await;
    loop {
        let list = events.next_of("engines").await;
        let e = list["engines"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["id"] == id)
            .unwrap_or_else(|| panic!("no engine {id} in {list:#}"));
        let check = &e["upstream_check"];
        if check["status"] == status {
            return e.clone();
        }
    }
}

#[tokio::test]
async fn valid_block_parses_with_no_problems() {
    let manifest = engine_checker_manifest(
        "[upstream_check]\nkind = \"github_tag\"\nreference = \"ggml-org/llama.cpp\"\n",
    );
    let svc = TestHarness::builder()
        .engine_manifest(manifest)
        .start()
        .await;

    let list: Value = svc.get_json("/api/engines").await;
    let e = list["engines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["id"] == FAKE_ENGINE_ID)
        .expect("the fake Engine");
    assert_eq!(e["available"], true, "problems: {:#}", e["problems"]);
    assert_eq!(e["problems"], json!([]));
}

#[tokio::test]
async fn invalid_kind_is_a_problem_not_a_panic() {
    use dalinar_testkit::fakes::engines::fake_engine_with;
    let manifest = fake_engine_with(|m| {
        m + "[upstream_check]\nkind = \"bogus\"\nreference = \"ggml-org/llama.cpp\"\n"
    });
    let svc = TestHarness::builder()
        .engine_manifest(manifest)
        .start()
        .await;

    let list: Value = svc.get_json("/api/engines").await;
    let e = list["engines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["id"] == FAKE_ENGINE_ID)
        .expect("the fake Engine");
    assert_eq!(e["available"], false);
    let problems = e["problems"].as_array().unwrap();
    assert!(
        problems.iter().any(|p| p["path"] == "upstream_check.kind"),
        "problems: {problems:#?}"
    );
}

#[tokio::test]
async fn missing_reference_is_a_problem_not_a_panic() {
    use dalinar_testkit::fakes::engines::fake_engine_with;
    let manifest = fake_engine_with(|m| m + "[upstream_check]\nkind = \"github_tag\"\n");
    let svc = TestHarness::builder()
        .engine_manifest(manifest)
        .start()
        .await;

    let list: Value = svc.get_json("/api/engines").await;
    let e = list["engines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["id"] == FAKE_ENGINE_ID)
        .expect("the fake Engine");
    assert_eq!(e["available"], false);
    let problems = e["problems"].as_array().unwrap();
    assert!(
        problems
            .iter()
            .any(|p| p["path"] == "upstream_check.reference"),
        "problems: {problems:#?}"
    );
}

#[tokio::test]
async fn newer_available_is_on_the_topic_and_the_api() {
    let fake = FakeUpstreamSource::with(UpstreamCheckView::newer_available("b13800"));
    let kept = fake.clone();
    let svc = TestHarness::builder().upstream_source(fake).start().await;

    let e = wait_for_check(&svc, "llama-cpp", "newer_available").await;
    assert_eq!(e["upstream_check"]["status"], "newer_available");
    assert_eq!(e["upstream_check"]["version"], "b13800");
    assert!(e["upstream_check"].get("reason").is_none());

    // The same result is on the raw API.
    let list: Value = svc.get_json("/api/engines").await;
    let api = list["engines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["id"] == "llama-cpp")
        .unwrap()
        .clone();
    assert_eq!(api["upstream_check"]["status"], "newer_available");
    assert_eq!(api["upstream_check"]["version"], "b13800");

    // The fake was asked for the llama-cpp Engine (kind, repo, pinned).
    let seen = kept.seen();
    assert!(
        seen.iter().any(|(kind, reference, pinned)| {
            *kind == dalinar::upstream_check::UpstreamCheckKind::GithubTag
                && reference == "ggml-org/llama.cpp"
                && pinned == "b12808"
        }),
        "seen: {seen:#?}"
    );
}

#[tokio::test]
async fn up_to_date_and_unreachable_are_on_the_topic() {
    // Up to date.
    let fake = FakeUpstreamSource::up_to_date();
    let svc = TestHarness::builder().upstream_source(fake).start().await;
    let e = wait_for_check(&svc, "llama-cpp", "up_to_date").await;
    assert_eq!(e["upstream_check"]["status"], "up_to_date");

    // Unreachable (after the default harness was stopped): a fresh harness
    // with an unreachable fake shows the reason and no version.
    let svc = TestHarness::builder()
        .upstream_source(FakeUpstreamSource::with(UpstreamCheckView::unreachable(
            "HTTP 500",
        )))
        .start()
        .await;
    let e = wait_for_check(&svc, "llama-cpp", "unreachable").await;
    assert_eq!(e["upstream_check"]["status"], "unreachable");
    assert_eq!(e["upstream_check"]["reason"], "HTTP 500");
    assert_eq!(e["upstream_check"].get("version"), None);
}

#[tokio::test]
async fn check_is_scoped_to_engines_with_a_block() {
    // The fake Engine has no [upstream_check] (the fake manifest doesn't
    // declare one): it gets no check even when the fake reports everything.
    let kept = FakeUpstreamSource::with(UpstreamCheckView::newer_available("v9"));
    let svc = TestHarness::builder()
        .upstream_source(kept)
        .fake_engine()
        .start()
        .await;

    let e = wait_for_check(&svc, "llama-cpp", "newer_available").await;
    assert_eq!(e["upstream_check"]["version"], "v9");

    // The fake Engine declares no [upstream_check] block: no check for it.
    let list: Value = svc.get_json("/api/engines").await;
    let fake = list["engines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["id"] == FAKE_ENGINE_ID)
        .expect("the fake Engine");
    assert_eq!(fake["upstream_check"], Value::Null);
}

// Opt-in, needs the network: one real Engine's upstream API shape.
//
// ```sh
// cargo test -p dalinar --test upstream_check -- --ignored --nocapture
// ```
#[tokio::test]
#[ignore = "needs the network — run with --ignored"]
async fn real_github_api_shape_for_llama_cpp() {
    use dalinar::upstream_check::{
        HttpUpstreamSource, UpstreamCheckKind, UpstreamCheckState, UpstreamSource,
    };
    let source = HttpUpstreamSource::new();
    let view = source
        .check(
            UpstreamCheckKind::GithubTag,
            "ggml-org/llama.cpp",
            "b12808",
            None,
        )
        .await;
    assert!(
        matches!(
            view.status,
            UpstreamCheckState::UpToDate | UpstreamCheckState::NewerAvailable
        ),
        "unreachable: {view:?}"
    );
    if matches!(view.status, UpstreamCheckState::NewerAvailable) {
        assert!(view.version.as_deref().unwrap_or_default().len() >= 5);
    }
    println!("llama-cpp upstream: {view:?}");
}
