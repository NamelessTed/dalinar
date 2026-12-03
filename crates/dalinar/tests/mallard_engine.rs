//! Mallard (ticket 01): the Engine's manifest as the Catalog serves it, and
//! the Build's availability, gated by `gpu_architectures = ["gfx1200"]`
//! alone (no `device_counts`, unlike Paiton).

use dalinar::devices::Device;
use dalinar_testkit::fakes::devices::{fake_host, r9700, radeon_610m, rx9060xt};
use dalinar_testkit::{FakeDeviceProbe, TestHarness};
use serde_json::{Value, json};

fn engine<'a>(catalog: &'a Value, id: &str) -> &'a Value {
    catalog["engines"]
        .as_array()
        .expect("engines array")
        .iter()
        .find(|e| e["id"] == id)
        .unwrap_or_else(|| panic!("no engine `{id}` in {catalog:#}"))
}

#[tokio::test]
async fn lists_mallard_as_a_beta_engine_with_one_rocm_build() {
    let svc = TestHarness::start().await;
    let catalog: Value = svc.get_json("/api/engines").await;

    let mallard = engine(&catalog, "mallard");
    assert_eq!(mallard["name"], "Mallard", "{mallard:#}");
    assert_eq!(
        mallard["available"], true,
        "problems: {:#}",
        mallard["problems"]
    );
    assert_eq!(mallard["support_level"], "beta");
    assert_eq!(mallard["installed"], false);

    let builds = mallard["builds"].as_array().expect("builds array");
    let ids: Vec<&str> = builds.iter().map(|b| b["id"].as_str().unwrap()).collect();
    // Only the ROCm Build: no Vulkan Build exists (Mallard's ggml ops have
    // no Vulkan implementation, see the manifest's comment).
    assert_eq!(ids, ["rocm"]);
    let rocm = &builds[0];
    assert_eq!(rocm["gpu_stack"], "rocm");
    assert_eq!(rocm["gpu_architectures"], json!(["gfx1200"]), "{rocm:#}");
    assert!(
        rocm["version"]
            .as_str()
            .is_some_and(|v| !v.is_empty() && v != "latest")
    );
}

/// Compatibility of the Mallard ROCm Build on `devices`: its status and
/// reason.
async fn mallard_build_on(devices: Vec<Device>) -> Value {
    let svc = TestHarness::builder()
        .device_probe(FakeDeviceProbe::new(fake_host(devices)))
        .start()
        .await;
    let resp = svc
        .post("/api/compatibility", &json!({ "engine_id": "mallard" }))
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
async fn the_mallard_build_is_available_on_gfx1200() {
    let b = mallard_build_on(vec![rx9060xt(0)]).await;
    assert_eq!(b["status"], "compatible", "{b:#}");
}

#[tokio::test]
async fn the_mallard_build_is_unavailable_on_the_610m_igpu_and_says_why() {
    // gfx1036: deliberately excluded, like llama.cpp's ROCm Build.
    let b = mallard_build_on(vec![radeon_610m(0)]).await;
    assert_eq!(b["status"], "incompatible", "{b:#}");
    let reason = b["reason"].as_str().expect("a reason");
    assert!(reason.contains("gfx1200"), "{reason}");
}

#[tokio::test]
async fn the_mallard_build_is_unavailable_on_another_architecture_and_says_why() {
    // gfx1201 (R9700): a real discrete AMD GPU, still not gfx1200.
    let b = mallard_build_on(vec![r9700(0)]).await;
    assert_eq!(b["status"], "incompatible", "{b:#}");
    let reason = b["reason"].as_str().expect("a reason");
    assert!(reason.contains("gfx1200"), "{reason}");
}

#[tokio::test]
async fn the_mallard_build_is_unavailable_with_no_device() {
    let b = mallard_build_on(vec![]).await;
    assert_eq!(b["status"], "incompatible", "{b:#}");
    assert!(b["reason"].as_str().is_some_and(|r| !r.is_empty()), "{b:#}");
}
