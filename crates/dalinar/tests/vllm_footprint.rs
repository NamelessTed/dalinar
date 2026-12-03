//! vLLM (24) footprint: the numbers researched from the vLLM docs
//! (`research/vllm-rocm.md`, vllm/config/cache.py, vllm/v1/worker/gpu_worker.py)
//! are in the manifest and drive the Footprint Estimate. A safetensors Model
//! has no header Dalinar can read, so the context cache is honest absence.

use dalinar_testkit::fakes::devices::{GIB, MIB, fake_host, rx9060xt};
use dalinar_testkit::fakes::model_source::{FakeModelSource, FakeRepo};
use dalinar_testkit::flows::{download, install};
use dalinar_testkit::{FakeDeviceProbe, TestHarness};
use serde_json::{Value, json};

const ST: &str = "0000:03:00.0";
const REPO: &str = "dalinar-test/Qwen3.6-27B-Safetensors";
const FILE: &str = "model-00001-of-00002.safetensors";
const MODEL_BYTES: u64 = 512 * MIB;

async fn setup() -> (TestHarness, String) {
    let svc = TestHarness::builder()
        .model_source(
            FakeModelSource::new().with(
                FakeRepo::new(REPO)
                    .architecture("qwen3")
                    .file(FILE, vec![0u8; MODEL_BYTES as usize]),
            ),
        )
        .device_probe(FakeDeviceProbe::new(fake_host(vec![rx9060xt(0)])))
        .start()
        .await;
    install(&svc, "vllm", "rocm").await;
    let model = download(&svc, REPO, FILE).await;
    (svc, model)
}

fn draft(model: &str, settings: Value) -> Value {
    json!({
        "engine_id": "vllm",
        "build_id": "rocm",
        "model_id": model,
        "devices": [ST],
        "context_length": 4096,
        "settings": settings,
    })
}

async fn estimate(svc: &TestHarness, draft: Value) -> Value {
    let resp = svc.post("/api/footprint-estimates", &draft).await;
    let status = resp.status();
    let text = resp.text().await.unwrap();
    assert_eq!(status.as_u16(), 200, "estimating: {text}");
    serde_json::from_str(&text).unwrap()
}

#[tokio::test]
async fn the_estimate_uses_the_manifests_overheads_and_flags_the_missing_shape() {
    let (svc, model) = setup().await;
    let e = estimate(&svc, draft(&model, json!({}))).await;
    let d = &e["devices"][0];
    assert_eq!(d["weights_bytes"], json!(MODEL_BYTES), "{d:#}");
    assert_eq!(
        d["overhead_bytes"],
        json!(GIB),
        "the manifest's per-Device engine overhead (vllm/v1/worker/gpu_worker.py)"
    );
    assert_eq!(
        d["compute_buffer_bytes"],
        json!(GIB),
        "the manifest's compute buffer base"
    );
    assert_eq!(
        d["context_cache_bytes"],
        Value::Null,
        "a safetensors Model has no header Dalinar can read"
    );
    let codes: Vec<_> = e["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w["code"].as_str().unwrap())
        .collect();
    assert!(codes.contains(&"estimate_incomplete"), "{e:#}");
    assert_eq!(
        e["ram"]["overhead_bytes"],
        json!(2 * GIB),
        "the manifest's RAM overhead"
    );
}

#[tokio::test]
async fn cpu_offload_gb_reserves_system_ram() {
    let (svc, model) = setup().await;
    let e = estimate(&svc, draft(&model, json!({ "cpu_offload_gb": 4 }))).await;
    assert_eq!(
        e["ram"]["settings_bytes"],
        json!(4 * GIB),
        "the manifest prices cpu_offload_gb at 1 GiB per unit: {:#}",
        e["ram"]
    );
}

/// SPEC-C-3: vLLM takes `--gpu-memory-utilization` × the Device's total
/// VRAM up front (weights, then the context cache fills the rest), so
/// that is what it predicts per Device, whatever the Model weighs; and it
/// refuses to start when less than that is free, which the estimate warns
/// about. EC-03: the Engine decides the fraction (v0.34.0's extensible KV
/// cache, default 1.0), so the estimate assumes 1.0 — the whole Device —
/// until the user picks a lower one.
#[tokio::test]
async fn vllm_takes_its_memory_fraction_of_each_devices_vram() {
    let (svc, model) = setup().await;
    // RX 9060 XT: 16 GiB, 1900 MiB used by the desktop.
    let e = estimate(&svc, draft(&model, json!({}))).await;
    let d = &e["devices"][0];
    assert_eq!(d["vram_bytes"], json!(16 * GIB), "{d:#}");
    assert_eq!(d["engine_reserved_bytes"], json!(16 * GIB), "{d:#}");
    let codes: Vec<_> = e["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w["code"].as_str().unwrap())
        .collect();
    assert!(
        codes.contains(&"vram_exceeds_free"),
        "the Engine's own 1.0 wants all 16 GiB, 14.1 GiB are free: {e:#}"
    );

    let e = estimate(
        &svc,
        draft(&model, json!({ "gpu_memory_utilization": 0.85 })),
    )
    .await;
    assert_eq!(
        e["devices"][0]["vram_bytes"],
        json!((0.85 * (16 * GIB) as f64) as u64),
        "{e:#}"
    );
    let codes: Vec<_> = e["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w["code"].as_str().unwrap())
        .collect();
    assert!(
        !codes.contains(&"vram_exceeds_free"),
        "13.6 GiB of 14.1 GiB free fits: {e:#}"
    );

    let e = estimate(
        &svc,
        draft(&model, json!({ "gpu_memory_utilization": 0.5 })),
    )
    .await;
    assert_eq!(e["devices"][0]["vram_bytes"], json!(8 * GIB), "{e:#}");

    let e = estimate(
        &svc,
        draft(&model, json!({ "gpu_memory_utilization": 0.95 })),
    )
    .await;
    let codes: Vec<_> = e["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w["code"].as_str().unwrap())
        .collect();
    assert!(
        codes.contains(&"vram_exceeds_free"),
        "15.2 GiB of 14.1 GiB free: {e:#}"
    );
}
