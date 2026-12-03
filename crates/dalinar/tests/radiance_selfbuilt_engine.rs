//! Radiance (self-built) (radiance-selfbuilt ticket 01): the new, additive
//! Engine's manifest as the Catalog serves it, and the one Build's
//! availability, gated by `gpu_architectures = ["gfx1200", "gfx1201",
//! "gfx12-generic", "gfx11-generic", "gfx1151"]` — the superset of the
//! official `radiance` Engine's own gfx1201;gfx12-generic;gfx11-generic;
//! gfx1151 coverage, plus gfx1200.
//! Mirrors `mallard_engine.rs`'s shape, retargeted at the new Engine id.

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
async fn lists_radiance_selfbuilt_as_a_distinct_beta_engine_with_one_rocm_build() {
    let svc = TestHarness::start().await;
    let catalog: Value = svc.get_json("/api/engines").await;

    // The existing, official Radiance Engine is still present and unchanged
    // (spec, Out of Scope: no ticket in this batch touches radiance.toml).
    let radiance = engine(&catalog, "radiance");
    assert_eq!(radiance["name"], "Radiance", "{radiance:#}");

    let selfbuilt = engine(&catalog, "radiance-selfbuilt");
    assert_eq!(
        selfbuilt["available"], true,
        "problems: {:#}",
        selfbuilt["problems"]
    );
    assert_eq!(selfbuilt["support_level"], "beta");
    assert_eq!(selfbuilt["installed"], false);
    assert_ne!(
        selfbuilt["name"], radiance["name"],
        "the two Engines must read as distinct in the UI"
    );

    let builds = selfbuilt["builds"].as_array().expect("builds array");
    let ids: Vec<&str> = builds.iter().map(|b| b["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["rocm"]);
    let rocm = &builds[0];
    assert_eq!(rocm["gpu_stack"], "rocm");
    assert_eq!(
        rocm["gpu_architectures"],
        json!([
            "gfx1200",
            "gfx1201",
            "gfx12-generic",
            "gfx11-generic",
            "gfx1151"
        ]),
        "{rocm:#}"
    );
    assert!(
        rocm["version"].as_str().is_some_and(|v| !v.is_empty()),
        "{rocm:#}"
    );
}

/// Compatibility of the `radiance-selfbuilt` ROCm Build on `devices`: its
/// status and reason.
async fn selfbuilt_build_on(devices: Vec<dalinar::devices::Device>) -> Value {
    let svc = TestHarness::builder()
        .device_probe(FakeDeviceProbe::new(fake_host(devices)))
        .start()
        .await;
    let resp = svc
        .post(
            "/api/compatibility",
            &json!({ "engine_id": "radiance-selfbuilt" }),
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
async fn the_build_is_available_on_gfx1200() {
    // The owner's own RX 9060 XT: the whole point of this second Engine.
    let b = selfbuilt_build_on(vec![rx9060xt(0)]).await;
    assert_eq!(b["status"], "compatible", "{b:#}");
}

#[tokio::test]
async fn the_build_is_available_on_gfx1201() {
    // The brother's R9700: already covered by the official image, and
    // still covered here (never a narrower list than upstream's own).
    let b = selfbuilt_build_on(vec![r9700(0)]).await;
    assert_eq!(b["status"], "compatible", "{b:#}");
}

#[tokio::test]
async fn the_build_is_available_on_gfx11_generic() {
    let device = dalinar::devices::Device {
        architecture: Some("gfx11-generic".into()),
        ..rx9060xt(0)
    };
    let b = selfbuilt_build_on(vec![device]).await;
    assert_eq!(b["status"], "compatible", "{b:#}");
}

#[tokio::test]
async fn the_build_is_available_on_gfx12_generic() {
    let device = dalinar::devices::Device {
        architecture: Some("gfx12-generic".into()),
        ..rx9060xt(0)
    };
    let b = selfbuilt_build_on(vec![device]).await;
    assert_eq!(b["status"], "compatible", "{b:#}");
}

#[tokio::test]
async fn the_build_is_available_on_gfx1151() {
    let device = dalinar::devices::Device {
        architecture: Some("gfx1151".into()),
        ..rx9060xt(0)
    };
    let b = selfbuilt_build_on(vec![device]).await;
    assert_eq!(b["status"], "compatible", "{b:#}");
}

#[tokio::test]
async fn the_build_is_unavailable_on_the_610m_igpu_and_says_why() {
    // gfx1036: not in the superset, same exclusion as the official image.
    let b = selfbuilt_build_on(vec![radeon_610m(0)]).await;
    assert_eq!(b["status"], "incompatible", "{b:#}");
    let reason = b["reason"].as_str().expect("a reason");
    assert!(reason.contains("gfx1200"), "{reason}");
}

#[tokio::test]
async fn the_build_is_unavailable_on_another_architecture_and_says_why() {
    let device = dalinar::devices::Device {
        architecture: Some("gfx900".into()),
        ..rx9060xt(0)
    };
    let b = selfbuilt_build_on(vec![device]).await;
    assert_eq!(b["status"], "incompatible", "{b:#}");
    let reason = b["reason"].as_str().expect("a reason");
    assert!(reason.contains("gfx1200"), "{reason}");
}

#[tokio::test]
async fn the_build_is_unavailable_with_no_device() {
    let b = selfbuilt_build_on(vec![]).await;
    assert_eq!(b["status"], "incompatible", "{b:#}");
    assert!(b["reason"].as_str().is_some_and(|r| !r.is_empty()), "{b:#}");
}

/// radiance.toml itself must be byte-for-byte untouched by this batch (the
/// hard constraint; also checked manually with `git diff`, see ticket 01's
/// Comments). This is a same-binary content check, not a git check: it
/// catches an accidental source edit even without running git.
#[test]
fn radiance_toml_still_declares_the_narrower_official_coverage() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("engines/radiance.toml");
    let source = std::fs::read_to_string(path).unwrap();
    assert!(
        source.contains("gpu_architectures = [\"gfx1201\", \"gfx11-generic\", \"gfx1151\"]"),
        "radiance.toml's own Build coverage changed — it must stay untouched"
    );
    assert!(
        source.contains("id = \"radiance\"\nname = \"Radiance\""),
        "radiance.toml's own Engine identity changed — it must stay untouched"
    );
}
