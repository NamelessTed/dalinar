//! Paiton Build install and uninstall (ticket 02), through the control API
//! with the fake Container Runtime and fake Device Probe. The Build is
//! available only on exactly two R9700 Devices, so every install here runs
//! on such a Host unless the test is about refusal.

use dalinar::containers::RuntimeError;
use dalinar_testkit::fakes::container_runtime::{FakeImage, RuntimeCall};
use dalinar_testkit::fakes::devices::{MIB, fake_host, r9700, rx9060xt};
use dalinar_testkit::sse::EventStream;
use dalinar_testkit::{FakeContainerRuntime, FakeDeviceProbe, TestHarness};
use serde_json::{Value, json};

const PAITON_IMAGE: &str =
    "ghcr.io/eliovp/paiton-vllm-plugin:qwen38-flashnext-rocm10-vllm029-20261129-k5-v1";
const PAITON_DIGEST: &str =
    "sha256:1dbfaba0c47c7795b0569eb9510bf767366b891237eaee475f5bb908096c4ae2";
/// The image as it is pulled: by its pinned digest.
const PAITON_PINNED: &str = "ghcr.io/eliovp/paiton-vllm-plugin:qwen38-flashnext-rocm10-vllm029-20261129-k5-v1@sha256:1dbfaba0c47c7795b0569eb9510bf767366b891237eaee475f5bb908096c4ae2";
const INSTALL: &str = "/api/engines/paiton-flashnext/builds/rocm/install";

fn build(list: &Value) -> &Value {
    list["engines"]
        .as_array()
        .expect("engines array")
        .iter()
        .find(|e| e["id"] == "paiton-flashnext")
        .and_then(|e| e["builds"].as_array()?.iter().find(|b| b["id"] == "rocm"))
        .unwrap_or_else(|| panic!("no paiton rocm Build in {list:#}"))
}

/// Read the `engines` topic until the Paiton Build matches `pred`.
async fn wait_for(events: &mut EventStream, pred: impl Fn(&Value) -> bool) -> Value {
    loop {
        let list = events.next_of("engines").await;
        if pred(build(&list)) {
            return list;
        }
    }
}

fn state_is(state: &'static str) -> impl Fn(&Value) -> bool {
    move |b| b["install"]["state"] == state
}

/// A Host with exactly two R9700 Devices, the one the Build is available on.
async fn two_r9700(rt: &FakeContainerRuntime) -> TestHarness {
    TestHarness::builder()
        .device_probe(FakeDeviceProbe::new(fake_host(vec![r9700(0), r9700(1)])))
        .container_runtime(rt.clone())
        .start()
        .await
}

async fn host_with(
    rt: &FakeContainerRuntime,
    devices: Vec<dalinar::devices::Device>,
) -> TestHarness {
    TestHarness::builder()
        .device_probe(FakeDeviceProbe::new(fake_host(devices)))
        .container_runtime(rt.clone())
        .start()
        .await
}

#[tokio::test]
async fn installing_pulls_the_pinned_image_by_digest_and_records_it() {
    let rt = FakeContainerRuntime::new();
    let svc = two_r9700(&rt).await;
    let mut events = svc.events().await;

    let resp = svc.post(INSTALL, &json!({})).await;
    assert_eq!(resp.status(), 202);
    let reply: Value = resp.json().await.unwrap();
    assert_eq!(reply["install"]["state"], "installing");

    let list = wait_for(&mut events, state_is("installed")).await;
    assert_eq!(rt.pulls(), [PAITON_PINNED]);
    assert_eq!(rt.local_images(), [PAITON_PINNED]);

    let rocm = build(&list);
    assert_eq!(rocm["installed"], true);
    assert_eq!(rocm["install"]["error"], Value::Null);
    assert_eq!(rocm["source"]["digest"], PAITON_DIGEST);
    let version = rocm["install"]["version"].as_str().expect("a version");
    assert!(!version.is_empty() && version != "latest", "{rocm:#}");
    assert_eq!(
        rocm["install"]["disk_bytes"],
        rt.published(PAITON_IMAGE).unwrap().size_bytes
    );

    // The record survives in the control API too.
    let detail: Value = svc.get_json("/api/engines/paiton-flashnext").await;
    assert_eq!(detail["builds"][0]["install"]["state"], "installed");
}

#[tokio::test]
async fn install_progress_is_published_while_the_image_pulls() {
    let rt = FakeContainerRuntime::new();
    rt.hold_pulls();
    let svc = two_r9700(&rt).await;
    let mut events = svc.events().await;

    svc.post_json::<Value>(INSTALL, &json!({})).await;
    let list = wait_for(&mut events, |b| {
        b["install"]["progress"]["downloaded_bytes"]
            .as_u64()
            .is_some_and(|n| n > 0)
    })
    .await;
    let install = &build(&list)["install"];
    assert_eq!(install["state"], "installing");
    assert_eq!(install["progress"]["step"], "pulling");
    let total = rt.published(PAITON_IMAGE).unwrap().download_bytes();
    assert_eq!(install["progress"]["total_bytes"], total);

    rt.release_pulls();
    wait_for(&mut events, state_is("installed")).await;
}

#[tokio::test]
async fn a_pull_failure_is_published_on_the_engines_topic_with_its_reason() {
    let rt = FakeContainerRuntime::new();
    rt.fail_pull(
        PAITON_PINNED,
        RuntimeError::failed("connection reset by peer"),
    );
    let svc = two_r9700(&rt).await;
    let mut events = svc.events().await;

    svc.post_json::<Value>(INSTALL, &json!({})).await;
    let list = wait_for(&mut events, |b| b["install"]["error"].is_object()).await;
    let rocm = build(&list);
    assert_eq!(rocm["install"]["state"], "not_installed");
    assert_eq!(rocm["installed"], false);
    assert_eq!(rocm["install"]["error"]["code"], "image_pull_failed");
    let message = rocm["install"]["error"]["message"].as_str().unwrap();
    assert!(message.contains("connection reset by peer"), "{message}");
    assert!(rt.local_images().is_empty());
}

#[tokio::test]
async fn an_image_with_another_digest_is_removed_and_not_installed() {
    let rt = FakeContainerRuntime::new();
    let served = format!("sha256:{}", "ab".repeat(32));
    rt.publish(
        PAITON_PINNED,
        FakeImage::new("replaced upstream", 100 * MIB).with_digest(served.clone()),
    );
    let svc = two_r9700(&rt).await;
    let mut events = svc.events().await;

    svc.post_json::<Value>(INSTALL, &json!({})).await;
    let list = wait_for(&mut events, |b| b["install"]["error"].is_object()).await;
    let rocm = build(&list);
    assert_eq!(rocm["install"]["state"], "not_installed");
    assert_eq!(rocm["install"]["error"]["code"], "digest_mismatch");
    let message = rocm["install"]["error"]["message"].as_str().unwrap();
    assert!(
        message.contains(&served),
        "names what was served: {message}"
    );
    assert!(
        rt.calls()
            .contains(&RuntimeCall::RemoveImage(PAITON_PINNED.into()))
    );
    assert!(rt.local_images().is_empty());
}

#[tokio::test]
async fn uninstalling_removes_the_image_and_reports_the_bytes_freed() {
    let rt = FakeContainerRuntime::new();
    let svc = two_r9700(&rt).await;
    let mut events = svc.events().await;
    svc.post_json::<Value>(INSTALL, &json!({})).await;
    wait_for(&mut events, state_is("installed")).await;
    let size = rt.published(PAITON_IMAGE).unwrap().size_bytes;

    let resp = svc.delete(INSTALL).await;
    assert_eq!(resp.status(), 200);
    let reply: Value = resp.json().await.unwrap();
    assert_eq!(reply["freed_bytes"], size);
    assert_eq!(reply["engine_id"], "paiton-flashnext");
    assert_eq!(reply["build_id"], "rocm");
    assert!(rt.local_images().is_empty());

    let list: Value = svc.get_json("/api/engines").await;
    let rocm = build(&list);
    assert_eq!(rocm["installed"], false);
    assert_eq!(rocm["install"]["state"], "not_installed");
    wait_for(&mut events, state_is("not_installed")).await;
}

#[tokio::test]
async fn install_is_refused_with_one_r9700_and_nothing_is_pulled() {
    let rt = FakeContainerRuntime::new();
    let svc = host_with(&rt, vec![r9700(0)]).await;

    let resp = svc.post(INSTALL, &json!({})).await;
    assert_eq!(resp.status(), 409);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["code"], "build_unavailable", "{body:#}");
    let message = body["error"]["message"].as_str().unwrap();
    assert!(message.contains("2"), "{message}");
    assert!(message.contains("gfx1201"), "{message}");
    assert!(rt.pulls().is_empty());
    let list: Value = svc.get_json("/api/engines").await;
    assert_eq!(build(&list)["install"]["state"], "not_installed");
}

#[tokio::test]
async fn install_is_refused_with_three_r9700_devices() {
    // device_counts = [2]: a third card is not "exactly two", so it is refused
    // even though every Device runs the Build's architecture.
    let rt = FakeContainerRuntime::new();
    let svc = host_with(&rt, vec![r9700(0), r9700(1), r9700(2)]).await;

    let resp = svc.post(INSTALL, &json!({})).await;
    assert_eq!(resp.status(), 409);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["code"], "build_unavailable", "{body:#}");
    assert!(rt.pulls().is_empty());
}

#[tokio::test]
async fn install_is_refused_on_a_non_r9700_host() {
    let rt = FakeContainerRuntime::new();
    let svc = host_with(&rt, vec![rx9060xt(0), rx9060xt(1)]).await;

    let resp = svc.post(INSTALL, &json!({})).await;
    assert_eq!(resp.status(), 409);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["code"], "build_unavailable", "{body:#}");
    assert!(rt.pulls().is_empty());
}
