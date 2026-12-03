//! Paiton (ticket 08) Footprint Estimate: the sourced RAM overhead and the
//! n-gram table show in the estimate, the unsourced parts are named as not
//! counted, and warnings never block the estimate.

use dalinar_testkit::fakes::devices::{GIB, MIB, fake_host, r9700};
use dalinar_testkit::fakes::model_source::{FakeModelSource, FakeRepo};
use dalinar_testkit::flows::{download, install};
use dalinar_testkit::{FakeDeviceProbe, TestHarness};
use serde_json::{Value, json};

const REPO: &str = "dalinar-test/Qwen3.8-Flash-Next-W3A8-Paiton-RDNA4";
const FILE: &str = "model-00001-of-00002.safetensors";
const MODEL_BYTES: u64 = 512 * MIB;
/// 55 GiB of other host tables over both cards (HF card, Hardware requirements).
const HOST_TABLES: u64 = 59_055_800_320;

async fn setup(probe: FakeDeviceProbe) -> (TestHarness, String, String, String) {
    let svc = TestHarness::builder()
        .model_source(
            FakeModelSource::new().with(
                FakeRepo::new(REPO)
                    .architecture("qwen4exp")
                    .file(FILE, vec![0u8; MODEL_BYTES as usize]),
            ),
        )
        .device_probe(probe)
        .start()
        .await;
    install(&svc, "paiton-flashnext", "rocm").await;
    let model = download(&svc, REPO, FILE).await;
    let (a, b) = (r9700(0).id, r9700(1).id);
    (svc, model, a, b)
}

async fn estimate(svc: &TestHarness, model: &str, devices: &[&str]) -> Value {
    let resp = svc
        .post(
            "/api/footprint-estimates",
            &json!({
                "engine_id": "paiton-flashnext",
                "build_id": "rocm",
                "model_id": model,
                "devices": devices,
                "context_length": 98304,
                "settings": {},
            }),
        )
        .await;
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

fn message(e: &Value, code: &str) -> String {
    e["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["code"] == code)
        .unwrap_or_else(|| panic!("no {code} in {e:#}"))["message"]
        .as_str()
        .unwrap()
        .to_string()
}

#[tokio::test]
async fn the_estimate_shows_the_sourced_host_tables_as_ram_demand() {
    let probe = FakeDeviceProbe::new(fake_host(vec![r9700(0), r9700(1)]));
    let (svc, model, a, b) = setup(probe).await;
    let e = estimate(&svc, &model, &[a.as_str(), b.as_str()]).await;
    assert_eq!(e["ram"]["overhead_bytes"], json!(HOST_TABLES), "{e:#}");
    assert_eq!(e["devices"].as_array().unwrap().len(), 2, "{e:#}");
}

#[tokio::test]
async fn the_estimate_names_the_unsourced_parts_as_not_counted() {
    let probe = FakeDeviceProbe::new(fake_host(vec![r9700(0), r9700(1)]));
    let (svc, model, a, b) = setup(probe).await;
    let e = estimate(&svc, &model, &[a.as_str(), b.as_str()]).await;
    assert!(
        codes(&e).contains(&"estimate_incomplete".to_string()),
        "{e:#}"
    );
    let msg = message(&e, "estimate_incomplete");
    assert!(msg.contains("per-Device"), "{msg}");
    assert!(msg.contains("compute buffer"), "{msg}");
}

#[tokio::test]
async fn warnings_never_block_the_estimate() {
    // 2 GiB of system RAM is free, far less than the ~55 GiB of host tables
    // plus the n-gram table: the estimate still answers 200 with the warning.
    let mut host = fake_host(vec![r9700(0), r9700(1)]);
    host.ram.free_bytes = 2 * GIB;
    let probe = FakeDeviceProbe::new(host);
    let (svc, model, a, b) = setup(probe).await;
    let e = estimate(&svc, &model, &[a.as_str(), b.as_str()]).await;
    assert!(codes(&e).contains(&"ram_exceeds_free".to_string()), "{e:#}");
}
