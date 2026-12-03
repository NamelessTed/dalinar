//! Model Search Entry (engine-catalog-freshness 03): an optional
//! `[[model_searches]]` manifest block, rendered on the Engines page as a
//! Discover link rather than a pinned download.

use dalinar_testkit::TestHarness;
use dalinar_testkit::fakes::engines::{FAKE_ENGINE_ID, fake_engine_with};
use serde_json::{Value, json};

fn engine_with(block: &str) -> dalinar::catalog::ManifestFile {
    fake_engine_with(|m| {
        assert!(m.ends_with('\n'), "fake manifest ends with a newline");
        m + block
    })
}

#[tokio::test]
async fn valid_block_parses_and_is_exposed_on_the_api() {
    let manifest = engine_with(
        "[[model_searches]]\nfamily = \"Qwen\"\nquery = \"Qwen3\"\nformat = \"gguf\"\nlabel = \"Search Qwen3 GGUFs\"\n",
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
    assert_eq!(
        e["model_searches"],
        json!([{
            "family": "Qwen",
            "query": "Qwen3",
            "format": "gguf",
            "label": "Search Qwen3 GGUFs",
        }])
    );
}

#[tokio::test]
async fn missing_label_is_a_problem_not_a_panic() {
    let manifest = engine_with("[[model_searches]]\nfamily = \"Qwen\"\nquery = \"Qwen3\"\n");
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
        .unwrap();
    assert_eq!(e["available"], false);
    let problems = e["problems"].as_array().unwrap();
    assert!(
        problems
            .iter()
            .any(|p| p["path"] == "model_searches.0.label"),
        "problems: {problems:#?}"
    );
}

#[tokio::test]
async fn missing_query_is_a_problem_not_a_panic() {
    let manifest = engine_with("[[model_searches]]\nfamily = \"Qwen\"\nlabel = \"Search\"\n");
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
        .unwrap();
    assert_eq!(e["available"], false);
    let problems = e["problems"].as_array().unwrap();
    assert!(
        problems
            .iter()
            .any(|p| p["path"] == "model_searches.0.query"),
        "problems: {problems:#?}"
    );
}

#[tokio::test]
async fn the_engines_page_renders_a_discover_link_not_a_download_button() {
    let svc = TestHarness::start().await;
    let (status, _, js) = text(&svc, "/js/pages/engines.js").await;
    assert_eq!(status, 200);
    assert!(
        js.contains("data-model-search"),
        "the Model Search Entry rendering is not wired into the page"
    );
    assert!(
        js.contains("#/models-discover/"),
        "the entry must link to Discover"
    );
}

async fn text(svc: &TestHarness, path: &str) -> (u16, String, String) {
    let resp = svc.get(path).await;
    let status = resp.status().as_u16();
    let ct = resp
        .headers()
        .get("content-type")
        .map(|v| v.to_str().unwrap().to_owned())
        .unwrap_or_default();
    (status, ct, resp.text().await.unwrap())
}
