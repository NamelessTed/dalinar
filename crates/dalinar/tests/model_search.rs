//! Searching Hugging Face from inside Dalinar
//! (`GET /api/sources/huggingface/search?q=...`), with the fake Model Source.

use dalinar_testkit::fakes::gguf::gguf;
use dalinar_testkit::{FakeModelSource, FakeRepo, TestHarness};
use serde_json::Value;

fn qwen_unsloth() -> FakeRepo {
    FakeRepo::new("unsloth/Qwen3.6-27B-GGUF")
        .base_model("Qwen/Qwen3.6-27B")
        .architecture("qwen3")
        .file("README.md", "# Qwen3.6-27B GGUF")
        .gguf("Qwen3.6-27B-Q4_K_M.gguf", gguf("qwen3").filler(4000))
        .gguf("Qwen3.6-27B-UD-Q3_K_XL.gguf", gguf("qwen3").filler(3000))
        .gguf(
            "Q8_0/Qwen3.6-27B-Q8_0-00001-of-00002.gguf",
            gguf("qwen3").filler(5000),
        )
        .gguf(
            "Q8_0/Qwen3.6-27B-Q8_0-00002-of-00002.gguf",
            gguf("qwen3").filler(5000),
        )
        .gguf("mmproj-F16.gguf", gguf("clip").filler(500))
}

fn qwen_bartowski() -> FakeRepo {
    FakeRepo::new("bartowski/Qwen_Qwen3.6-27B-GGUF")
        .base_model("Qwen/Qwen3.6-27B")
        .gguf("Qwen_Qwen3.6-27B-IQ4_XS.gguf", gguf("qwen3").filler(3500))
}

fn gemma() -> FakeRepo {
    FakeRepo::new("ggml-org/gemma-4-E2B-it-GGUF")
        .base_model("google/gemma-4-E2B-it")
        .gguf("gemma-4-E2B-it-Q8_0.gguf", gguf("gemma4").filler(2000))
}

async fn search(source: FakeModelSource, q: &str) -> Value {
    let svc = TestHarness::builder().model_source(source).start().await;
    svc.get_json(&format!("/api/sources/huggingface/search?q={q}"))
        .await
}

fn family<'a>(results: &'a Value, id: &str) -> &'a Value {
    results["families"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["id"] == id)
        .unwrap_or_else(|| panic!("no family {id} in {results:#}"))
}

fn model<'a>(family: &'a Value, name: &str) -> &'a Value {
    family["models"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["name"] == name)
        .unwrap_or_else(|| panic!("no model {name} in {family:#}"))
}

#[tokio::test]
async fn results_are_grouped_by_model_family_across_repos() {
    let source = FakeModelSource::new()
        .with(qwen_unsloth())
        .with(qwen_bartowski())
        .with(gemma());
    let results = search(source, "qwen").await;

    let families = results["families"].as_array().unwrap();
    assert_eq!(families.len(), 1, "{results:#}");
    let qwen = family(&results, "Qwen/Qwen3.6-27B");
    assert_eq!(qwen["name"], "Qwen3.6-27B");
    let repos: Vec<&str> = qwen["models"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["repo_id"].as_str().unwrap())
        .collect();
    assert!(repos.contains(&"unsloth/Qwen3.6-27B-GGUF"));
    assert!(repos.contains(&"bartowski/Qwen_Qwen3.6-27B-GGUF"));
}

#[tokio::test]
async fn each_model_shows_its_format_quantization_and_size() {
    let repo = qwen_unsloth();
    let q4_size = repo.content("Qwen3.6-27B-Q4_K_M.gguf").len() as u64;
    let results = search(FakeModelSource::new().with(repo), "Qwen3.6").await;
    let qwen = family(&results, "Qwen/Qwen3.6-27B");

    let q4 = model(qwen, "Qwen3.6-27B-Q4_K_M");
    assert_eq!(q4["format"], "gguf");
    assert_eq!(q4["quantization"], "Q4_K_M");
    assert_eq!(q4["size_bytes"], q4_size);
    assert_eq!(q4["file"], "Qwen3.6-27B-Q4_K_M.gguf");

    // Vendor prefixes from the filename are kept.
    assert_eq!(
        model(qwen, "Qwen3.6-27B-UD-Q3_K_XL")["quantization"],
        "UD-Q3_K_XL"
    );
}

#[tokio::test]
async fn a_sharded_gguf_is_one_model_with_the_size_of_all_its_shards() {
    let repo = qwen_unsloth();
    let total = (repo
        .content("Q8_0/Qwen3.6-27B-Q8_0-00001-of-00002.gguf")
        .len()
        + repo
            .content("Q8_0/Qwen3.6-27B-Q8_0-00002-of-00002.gguf")
            .len()) as u64;
    let results = search(FakeModelSource::new().with(repo), "qwen").await;
    let qwen = family(&results, "Qwen/Qwen3.6-27B");

    let q8 = model(qwen, "Qwen3.6-27B-Q8_0");
    assert_eq!(q8["quantization"], "Q8_0");
    assert_eq!(q8["size_bytes"], total);
    assert_eq!(q8["file_count"], 2);
    assert_eq!(q8["file"], "Q8_0/Qwen3.6-27B-Q8_0-00001-of-00002.gguf");
}

#[tokio::test]
async fn vision_projectors_and_other_files_are_not_listed_as_models() {
    let results = search(FakeModelSource::new().with(qwen_unsloth()), "qwen").await;
    let names: Vec<&str> = family(&results, "Qwen/Qwen3.6-27B")["models"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["name"].as_str().unwrap())
        .collect();
    let mut sorted = names.clone();
    sorted.sort();
    assert_eq!(
        sorted,
        [
            "Qwen3.6-27B-Q4_K_M",
            "Qwen3.6-27B-Q8_0",
            "Qwen3.6-27B-UD-Q3_K_XL"
        ]
    );
}

#[tokio::test]
async fn a_repo_without_a_base_model_is_its_own_family_named_after_the_repo() {
    let repo = FakeRepo::new("someone/Mystery-7B-GGUF")
        .gguf("mystery-7b.Q5_K_M.gguf", gguf("llama").filler(100));
    let results = search(FakeModelSource::new().with(repo), "mystery").await;

    let f = family(&results, "someone/Mystery-7B");
    assert_eq!(f["name"], "Mystery-7B");
    assert_eq!(model(f, "mystery-7b.Q5_K_M")["quantization"], "Q5_K_M");
}

#[tokio::test]
async fn the_query_is_passed_to_the_model_source() {
    let source = FakeModelSource::new().with(gemma());
    let svc = TestHarness::builder()
        .model_source(source.clone())
        .start()
        .await;
    let results: Value = svc
        .get_json("/api/sources/huggingface/search?q=gemma%204")
        .await;

    assert_eq!(source.searches(), ["gemma 4"]);
    assert_eq!(results["query"], "gemma 4");
}

#[tokio::test]
async fn a_search_needs_a_query() {
    let svc = TestHarness::start().await;
    let resp = svc.get("/api/sources/huggingface/search?q=%20").await;
    assert_eq!(resp.status(), 400);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["code"], "missing_query");
}

#[tokio::test]
async fn an_unreachable_model_source_is_a_json_error() {
    let source = FakeModelSource::new().with(gemma());
    source.go_offline("dns error: huggingface.co");
    let svc = TestHarness::builder().model_source(source).start().await;

    let resp = svc.get("/api/sources/huggingface/search?q=gemma").await;
    assert_eq!(resp.status(), 502);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["code"], "model_source_unavailable");
}

/// Discover filtered to one format (33): what an Engine that reads only
/// safetensors (vLLM) links to. Only Models of that format are listed.
#[tokio::test]
async fn a_search_can_be_limited_to_one_format() {
    let safetensors = FakeRepo::new("Qwen/Qwen3.6-27B")
        .file("README.md", "# Qwen3.6-27B")
        .file("config.json", "{\"model_type\": \"qwen3\"}")
        .file("model.safetensors", vec![7u8; 4_000]);
    let source = FakeModelSource::new()
        .with(qwen_unsloth())
        .with(safetensors);
    let results = search(source.clone(), "qwen3.6-27b&format=safetensors").await;
    let families = results["families"].as_array().unwrap();
    let formats: Vec<&Value> = families
        .iter()
        .flat_map(|f| f["models"].as_array().unwrap())
        .map(|m| &m["format"])
        .collect();
    assert!(!formats.is_empty(), "{results:#}");
    assert!(formats.iter().all(|f| *f == "safetensors"), "{results:#}");
    assert!(
        families
            .iter()
            .all(|f| !f["models"].as_array().unwrap().is_empty())
    );

    let all = search(source, "qwen3.6-27b").await;
    assert!(
        all["families"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|f| f["models"].as_array().unwrap())
            .any(|m| m["format"] == "gguf")
    );
}
