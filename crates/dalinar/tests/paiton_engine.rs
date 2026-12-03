//! Paiton (ticket 01): the Engine's manifest as the Catalog serves it, and
//! the Build's availability, which needs exactly two R9700 Devices.

use dalinar::devices::Device;
use dalinar_testkit::fakes::devices::{fake_host, r9700, rx9060xt};
use dalinar_testkit::{FakeDeviceProbe, TestHarness};
use serde_json::{Value, json};

const PAITON_IMAGE: &str =
    "ghcr.io/eliovp/paiton-vllm-plugin:qwen38-flashnext-rocm10-vllm029-20261129-k5-v1";
const PAITON_DIGEST: &str =
    "sha256:1dbfaba0c47c7795b0569eb9510bf767366b891237eaee475f5bb908096c4ae2";

fn engine<'a>(catalog: &'a Value, id: &str) -> &'a Value {
    catalog["engines"]
        .as_array()
        .expect("engines array")
        .iter()
        .find(|e| e["id"] == id)
        .unwrap_or_else(|| panic!("no engine `{id}` in {catalog:#}"))
}

#[tokio::test]
async fn lists_paiton_as_a_beta_engine_with_its_pinned_rocm_build() {
    let svc = TestHarness::start().await;
    let catalog: Value = svc.get_json("/api/engines").await;

    let paiton = engine(&catalog, "paiton-flashnext");
    assert_eq!(paiton["name"], "Paiton", "{paiton:#}");
    assert_eq!(
        paiton["available"], true,
        "problems: {:#}",
        paiton["problems"]
    );
    assert_eq!(paiton["support_level"], "beta");
    assert_eq!(paiton["installed"], false);

    let builds = paiton["builds"].as_array().expect("builds array");
    let ids: Vec<&str> = builds.iter().map(|b| b["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["rocm"]);
    let rocm = &builds[0];
    assert_eq!(rocm["gpu_stack"], "rocm");
    assert_eq!(rocm["gpu_architectures"], json!(["gfx1201"]), "{rocm:#}");
    assert_eq!(rocm["source"]["kind"], "image");
    assert_eq!(rocm["source"]["image"], PAITON_IMAGE, "{rocm:#}");
    assert_eq!(rocm["source"]["digest"], PAITON_DIGEST, "{rocm:#}");
    assert_eq!(rocm["source"]["download_bytes"], 22082238556u64);
    assert!(
        rocm["version"]
            .as_str()
            .is_some_and(|v| !v.is_empty() && v != "latest")
    );
}

/// Compatibility of the Paiton Build on `devices`: its status and reason.
async fn paiton_build_on(devices: Vec<Device>) -> Value {
    let svc = TestHarness::builder()
        .device_probe(FakeDeviceProbe::new(fake_host(devices)))
        .start()
        .await;
    let resp = svc
        .post(
            "/api/compatibility",
            &json!({ "engine_id": "paiton-flashnext" }),
        )
        .await;
    assert_eq!(resp.status().as_u16(), 200);
    let body: Value = resp.json().await.unwrap();
    let builds = body["engine"]["builds"].as_array().expect("builds");
    builds
        .iter()
        .find(|b| b["id"] == "rocm")
        .unwrap_or_else(|| panic!("no rocm build in {body:#}"))
        .clone()
}

#[tokio::test]
async fn the_paiton_build_is_available_with_two_r9700_devices() {
    let b = paiton_build_on(vec![r9700(0), r9700(1)]).await;
    assert_eq!(b["status"], "compatible", "{b:#}");
}

#[tokio::test]
async fn the_paiton_build_is_unavailable_with_one_r9700_and_says_why() {
    let b = paiton_build_on(vec![r9700(0)]).await;
    assert_eq!(b["status"], "incompatible", "{b:#}");
    let reason = b["reason"].as_str().expect("a reason");
    assert!(reason.contains("2"), "{reason}");
    assert!(reason.contains("gfx1201"), "{reason}");
}

#[tokio::test]
async fn the_paiton_build_is_unavailable_on_a_non_r9700_device() {
    let b = paiton_build_on(vec![rx9060xt(0), rx9060xt(1)]).await;
    assert_eq!(b["status"], "incompatible", "{b:#}");
    assert!(b["reason"].as_str().is_some_and(|r| !r.is_empty()), "{b:#}");
}

#[tokio::test]
async fn the_paiton_build_is_unavailable_with_a_mix_of_one_r9700_and_one_other() {
    let b = paiton_build_on(vec![r9700(0), rx9060xt(1)]).await;
    assert_eq!(b["status"], "incompatible", "{b:#}");
}

#[tokio::test]
async fn the_paiton_build_is_unavailable_with_three_r9700_devices() {
    // The Engine needs exactly two (tensor parallel 2 on the published mode).
    let b = paiton_build_on(vec![r9700(0), r9700(1), r9700(2)]).await;
    assert_eq!(b["status"], "incompatible", "{b:#}");
}
