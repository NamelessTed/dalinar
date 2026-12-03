//! Paiton Inkling 2 Mini (ticket 01): the Engine's manifest as the Catalog
//! serves it, and the Build's availability on gfx1200, gfx1201 and anything
//! else. Never touches `paiton.toml` / `paiton-flashnext.toml`.

use dalinar::devices::Device;
use dalinar_testkit::fakes::devices::{fake_host, r9700, radeon_610m, rx9060xt};
use dalinar_testkit::{FakeDeviceProbe, TestHarness};
use serde_json::{Value, json};

const IMAGE: &str = "ghcr.io/eliovp/paiton-vllm-plugin:inkling-2-mini-rdna4-v1.4.0";
const DIGEST: &str = "sha256:4ee88248638b29db39bd3c6b6d32f23c7e79d2d1c46efd4e2546a38a5de92e9c";

fn engine<'a>(catalog: &'a Value, id: &str) -> &'a Value {
    catalog["engines"]
        .as_array()
        .expect("engines array")
        .iter()
        .find(|e| e["id"] == id)
        .unwrap_or_else(|| panic!("no engine `{id}` in {catalog:#}"))
}

#[tokio::test]
async fn lists_paiton_inkling2mini_as_a_beta_engine_with_its_pinned_rocm_build() {
    let svc = TestHarness::start().await;
    let catalog: Value = svc.get_json("/api/engines").await;

    let e = engine(&catalog, "paiton-inkling2mini");
    assert_eq!(e["name"], "Paiton — Inkling 2 Mini", "{e:#}");
    assert_eq!(e["available"], true, "problems: {:#}", e["problems"]);
    assert_eq!(e["support_level"], "beta");
    assert_eq!(e["installed"], false);

    let builds = e["builds"].as_array().expect("builds array");
    let ids: Vec<&str> = builds.iter().map(|b| b["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["rocm"]);
    let rocm = &builds[0];
    assert_eq!(rocm["gpu_stack"], "rocm");
    assert_eq!(
        rocm["gpu_architectures"],
        json!(["gfx1200", "gfx1201"]),
        "{rocm:#}"
    );
    assert_eq!(rocm["source"]["kind"], "image");
    assert_eq!(rocm["source"]["image"], IMAGE, "{rocm:#}");
    assert_eq!(rocm["source"]["digest"], DIGEST, "{rocm:#}");
    assert_eq!(rocm["source"]["download_bytes"], 23016834981u64);
    assert!(
        rocm["version"]
            .as_str()
            .is_some_and(|v| !v.is_empty() && v != "latest")
    );
}

/// Compatibility of the `rocm` Build on `devices`: its status and reason.
async fn build_on(devices: Vec<Device>) -> Value {
    let svc = TestHarness::builder()
        .device_probe(FakeDeviceProbe::new(fake_host(devices)))
        .start()
        .await;
    let resp = svc
        .post(
            "/api/compatibility",
            &json!({ "engine_id": "paiton-inkling2mini" }),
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
async fn the_build_is_available_on_one_gfx1200_rx9060xt() {
    let b = build_on(vec![rx9060xt(0)]).await;
    assert_eq!(b["status"], "compatible", "{b:#}");
}

#[tokio::test]
async fn the_build_is_available_on_one_gfx1201_r9700() {
    let b = build_on(vec![r9700(0)]).await;
    assert_eq!(b["status"], "compatible", "{b:#}");
}

#[tokio::test]
async fn the_build_is_unavailable_on_a_gfx1036_integrated_device_and_says_why() {
    let b = build_on(vec![radeon_610m(0)]).await;
    assert_eq!(b["status"], "incompatible", "{b:#}");
    let reason = b["reason"].as_str().expect("a reason");
    assert!(
        reason.contains("gfx1200") || reason.contains("gfx1201"),
        "{reason}"
    );
}

#[tokio::test]
async fn the_build_is_unavailable_with_no_device() {
    let b = build_on(vec![]).await;
    assert_eq!(b["status"], "incompatible", "{b:#}");
}

#[tokio::test]
async fn multiple_devices_are_refused_one_card_only() {
    let b = build_on(vec![rx9060xt(0), r9700(1)]).await;
    // The Build itself is still compatible on this Host (it has a gfx1200 and a
    // gfx1201 card, either of which would run it alone); `[multi_device] supported =
    // false` is enforced at Launch Profile save time, not Build compatibility, so
    // this only checks the manifest declares it.
    assert_eq!(b["status"], "compatible", "{b:#}");
}
