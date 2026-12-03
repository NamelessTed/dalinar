//! Mallard (ticket 02): the real, self-built ROCm image is pinned — not a
//! placeholder. ADR-0014 is the exception that licenses this.

use dalinar_testkit::TestHarness;
use serde_json::Value;

#[tokio::test]
async fn the_rocm_build_is_pinned_to_the_real_published_image() {
    let svc = TestHarness::start().await;
    let catalog: Value = svc.get_json("/api/engines").await;
    let mallard = catalog["engines"]
        .as_array()
        .expect("engines array")
        .iter()
        .find(|e| e["id"] == "mallard")
        .expect("mallard engine");

    let builds = mallard["builds"].as_array().expect("builds array");
    let rocm = builds
        .iter()
        .find(|b| b["id"] == "rocm")
        .expect("rocm build");

    // Not the ticket-01 placeholder string.
    assert_eq!(
        rocm["version"], "84b3623f1836ec3f1a58fdce261e90e4ba1d9498",
        "{rocm:#}"
    );
}
