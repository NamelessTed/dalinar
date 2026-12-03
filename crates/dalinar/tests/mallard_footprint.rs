//! Mallard (ticket 06) Footprint Estimate: the context cache alone, at the
//! full 262,144-token context, matches the manifest's `fixed_per_token`
//! constant (GGUF.md's measured 9B default) independent of the still-
//! placeholder overhead/compute-buffer numbers, and `estimate_incomplete`
//! fires honestly given those placeholders.

use dalinar_testkit::fakes::devices::{MIB, fake_host, rx9060xt};
use dalinar_testkit::fakes::model_source::{FakeModelSource, FakeRepo};
use dalinar_testkit::flows::{download, install};
use dalinar_testkit::{FakeDeviceProbe, TestHarness};
use serde_json::{Value, json};

const ST: &str = "0000:03:00.0";
const REPO: &str = "dalinar-test/Obit-Mallard-1.0-9B-GGUF";
const FILE: &str = "mallard-1.0-9b-q4_k_xl.gguf";
const MODEL_BYTES: u64 = 512 * MIB;
/// GGUF.md's measured default for the 9B: 4-bit latent + 4-bit rope keys +
/// fp32 key-norm scales + 8-bit indexer keys.
const BYTES_PER_TOKEN: u64 = 6336;
const FULL_CONTEXT: u64 = 262_144;

async fn setup() -> (TestHarness, String) {
    let svc = TestHarness::builder()
        .model_source(
            FakeModelSource::new().with(
                FakeRepo::new(REPO)
                    .architecture("mallard")
                    .file(FILE, vec![0u8; MODEL_BYTES as usize]),
            ),
        )
        .device_probe(FakeDeviceProbe::new(fake_host(vec![rx9060xt(0)])))
        .start()
        .await;
    install(&svc, "mallard", "rocm").await;
    let model = download(&svc, REPO, FILE).await;
    (svc, model)
}

fn draft(model: &str, context_length: u64) -> Value {
    json!({
        "engine_id": "mallard",
        "build_id": "rocm",
        "model_id": model,
        "devices": [ST],
        "context_length": context_length,
        "settings": {},
    })
}

async fn estimate(svc: &TestHarness, draft: Value) -> Value {
    let resp = svc.post("/api/footprint-estimates", &draft).await;
    let status = resp.status();
    let text = resp.text().await.unwrap();
    assert_eq!(status.as_u16(), 200, "estimating: {text}");
    serde_json::from_str(&text).unwrap()
}

fn codes(e: &Value) -> Vec<String> {
    e["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w["code"].as_str().unwrap().to_string())
        .collect()
}

/// The context-cache number alone, at the full 262,144-token context,
/// matches `bytes_per_token × context` (~1.65 GB documented for the 9B)
/// regardless of the still-placeholder `vram_overhead_bytes` and compute
/// buffer — those are asserted separately below so a future calibration
/// of the placeholders can't silently also change this number.
#[tokio::test]
async fn the_context_cache_alone_matches_the_documented_9b_constant() {
    let (svc, model) = setup().await;
    let e = estimate(&svc, draft(&model, FULL_CONTEXT)).await;
    let d = &e["devices"][0];
    let expected_cache = BYTES_PER_TOKEN * FULL_CONTEXT;
    // 6336 * 262144 = 1,660,944,384 bytes ~= 1.66 GB (decimal), matching
    // GGUF.md's documented ~1.65 GB for the 9B at full context.
    assert_eq!(expected_cache, 1_660_944_384);
    assert_eq!(
        d["context_cache_bytes"],
        json!(expected_cache),
        "fixed_per_token: bytes_per_token (6336) * context (262144), {d:#}"
    );
}

/// The placeholder overhead/compute-buffer numbers are still the ones
/// reused from llama-cpp.toml, independent of the cache number above.
#[tokio::test]
async fn the_placeholder_overheads_are_llama_cpps_own_numbers() {
    let (svc, model) = setup().await;
    let e = estimate(&svc, draft(&model, FULL_CONTEXT)).await;
    let d = &e["devices"][0];
    assert_eq!(
        d["overhead_bytes"],
        json!(268_435_456u64),
        "manifest's placeholder vram_overhead_bytes (llama-cpp.toml's own): {d:#}"
    );
    assert_eq!(
        d["compute_buffer_bytes"],
        json!(134_217_728u64),
        "manifest's placeholder compute_buffer.base_bytes (llama-cpp.toml's own): {d:#}"
    );
    assert_eq!(
        e["ram"]["overhead_bytes"],
        json!(536_870_912u64),
        "manifest's placeholder ram_overhead_bytes (llama-cpp.toml's own): {e:#}"
    );
}

/// `estimate_incomplete` fires given the manifest's placeholders, with no
/// Rust code change needed: the mechanism already names whatever
/// `unsourced` lists (ticket 06's Comments).
#[tokio::test]
async fn estimate_incomplete_fires_for_the_placeholders() {
    let (svc, model) = setup().await;
    let e = estimate(&svc, draft(&model, FULL_CONTEXT)).await;
    assert!(
        codes(&e).contains(&"estimate_incomplete".to_string()),
        "{e:#}"
    );
    let msg = e["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["code"] == "estimate_incomplete")
        .unwrap_or_else(|| panic!("no estimate_incomplete in {e:#}"))["message"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(msg.contains("vram_overhead_bytes"), "{msg}");
    assert!(msg.contains("27B"), "{msg}");
}
