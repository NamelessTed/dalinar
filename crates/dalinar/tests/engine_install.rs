//! Installing and uninstalling Engine Builds through the control API, with
//! the fake Container Runtime.

use dalinar::containers::RuntimeError;
use dalinar_testkit::fakes::container_runtime::{FakeImage, RuntimeCall};
use dalinar_testkit::fakes::devices::MIB;
use dalinar_testkit::fakes::engines::fake_engine_with;
use dalinar_testkit::sse::EventStream;
use dalinar_testkit::{FakeContainerRuntime, TestHarness};
use serde_json::{Value, json};

const VULKAN_IMAGE: &str = "ghcr.io/ggml-org/llama.cpp:server-vulkan-b12808";
const ROCM_IMAGE: &str = "ghcr.io/ggml-org/llama.cpp:server-rocm-b12808";
const STRATA_IMAGE: &str = "ghcr.io/niko1221/strata:0.2.22-rocm-gfx120x";
/// The Vulkan Build's image by its pinned (index) digest: what is pulled.
const VULKAN_PINNED: &str = "ghcr.io/ggml-org/llama.cpp:server-vulkan-b12808@sha256:1ba441f2843f86e99ec64a218c427bd2d391393a73b39b9ec2c2e69a0ae9be4e";
const STRATA_DIGEST: &str =
    "sha256:091093e311d7fceb39fe93df3a7db3741b2d2cc6999d71a685441280437be18b";
const VULKAN_INSTALL: &str = "/api/engines/llama-cpp/builds/vulkan/install";
const ROCM_INSTALL: &str = "/api/engines/llama-cpp/builds/rocm/install";
const STRATA_INSTALL: &str = "/api/engines/strata/builds/rocm/install";

fn build<'a>(list: &'a Value, engine: &str, build: &str) -> &'a Value {
    list["engines"]
        .as_array()
        .expect("engines array")
        .iter()
        .find(|e| e["id"] == engine)
        .and_then(|e| e["builds"].as_array()?.iter().find(|b| b["id"] == build))
        .unwrap_or_else(|| panic!("no Build {engine}/{build} in {list:#}"))
}

/// Read the `engines` topic until the Build matches `pred`; returns the
/// whole list at that point.
async fn wait_for(
    events: &mut EventStream,
    engine: &str,
    build_id: &str,
    pred: impl Fn(&Value) -> bool,
) -> Value {
    loop {
        let list = events.next_of("engines").await;
        if pred(build(&list, engine, build_id)) {
            return list;
        }
    }
}

fn state_is(state: &'static str) -> impl Fn(&Value) -> bool {
    move |b| b["install"]["state"] == state
}

async fn start(rt: &FakeContainerRuntime) -> TestHarness {
    TestHarness::builder()
        .container_runtime(rt.clone())
        .start()
        .await
}

#[tokio::test]
async fn llama_cpp_builds_are_pinned_upstream_images_with_digests() {
    let svc = TestHarness::start().await;
    let list: Value = svc.get_json("/api/engines").await;
    for (id, image) in [("vulkan", VULKAN_IMAGE), ("rocm", ROCM_IMAGE)] {
        let b = build(&list, "llama-cpp", id);
        assert_eq!(b["source"]["kind"], "image", "{b:#}");
        assert_eq!(b["source"]["image"], image);
        assert_eq!(b["version"], "b12808");
        let digest = b["source"]["digest"].as_str().expect("a pinned digest");
        assert!(
            digest.starts_with("sha256:") && digest.len() == 71,
            "{digest}"
        );
        assert!(
            b["source"]["download_bytes"]
                .as_u64()
                .is_some_and(|n| n > 0)
        );
        assert_eq!(b["install"]["state"], "not_installed");
    }
}

#[tokio::test]
async fn installing_a_build_pulls_its_pinned_image_and_marks_it_installed() {
    let rt = FakeContainerRuntime::new();
    let svc = start(&rt).await;
    let mut events = svc.events().await;

    let resp = svc.post(VULKAN_INSTALL, &json!({})).await;
    assert_eq!(resp.status(), 202);
    let reply: Value = resp.json().await.unwrap();
    assert_eq!(reply["install"]["state"], "installing");

    wait_for(&mut events, "llama-cpp", "vulkan", state_is("installed")).await;
    assert_eq!(rt.pulls(), [VULKAN_PINNED]);
    assert_eq!(rt.local_images(), [VULKAN_PINNED]);

    let list: Value = svc.get_json("/api/engines").await;
    let vulkan = build(&list, "llama-cpp", "vulkan");
    assert_eq!(vulkan["installed"], true);
    assert_eq!(vulkan["install"]["version"], "b12808");
    let size = rt.published(VULKAN_IMAGE).unwrap().size_bytes;
    assert_eq!(vulkan["install"]["disk_bytes"], size);
    assert_eq!(build(&list, "llama-cpp", "rocm")["installed"], false);
    let llama = &list["engines"][0];
    assert_eq!(llama["installed"], true);
    assert_eq!(llama["disk_bytes"], size);

    // The detail view agrees.
    let detail: Value = svc.get_json("/api/engines/llama-cpp").await;
    assert_eq!(detail["builds"][0]["install"]["state"], "installed");
}

#[tokio::test]
async fn installing_strata_pulls_its_pinned_rocm_image() {
    let rt = FakeContainerRuntime::new();
    let svc = start(&rt).await;
    let mut events = svc.events().await;

    let resp = svc.post(STRATA_INSTALL, &json!({})).await;
    assert_eq!(resp.status(), 202);

    wait_for(&mut events, "strata", "rocm", state_is("installed")).await;
    assert_eq!(
        rt.pulls(),
        [format!("{STRATA_IMAGE}@{STRATA_DIGEST}")],
        "the pinned image, not a build"
    );

    let list: Value = svc.get_json("/api/engines").await;
    let strata = build(&list, "strata", "rocm");
    assert_eq!(strata["installed"], true);
    assert_eq!(strata["install"]["version"], "0.2.22");
    assert_eq!(
        strata["install"]["disk_bytes"],
        rt.published(STRATA_IMAGE).unwrap().size_bytes
    );
    assert_eq!(
        list["engines"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["id"] == "strata")
            .unwrap()["installed"],
        true
    );
}

#[tokio::test]
async fn install_progress_streams_bytes_and_the_current_step() {
    let rt = FakeContainerRuntime::new();
    rt.hold_pulls();
    let svc = start(&rt).await;
    let mut events = svc.events().await;

    svc.post_json::<Value>(VULKAN_INSTALL, &json!({})).await;
    let list = wait_for(&mut events, "llama-cpp", "vulkan", |b| {
        b["install"]["progress"]["downloaded_bytes"]
            .as_u64()
            .is_some_and(|n| n > 0)
    })
    .await;
    let install = &build(&list, "llama-cpp", "vulkan")["install"];
    assert_eq!(install["state"], "installing");
    assert_eq!(install["progress"]["step"], "pulling");
    let total = rt.published(VULKAN_IMAGE).unwrap().download_bytes();
    assert_eq!(install["progress"]["total_bytes"], total);
    assert!(install["progress"]["downloaded_bytes"].as_u64().unwrap() < total);
    assert!(
        install["progress"]["message"]
            .as_str()
            .is_some_and(|m| m.starts_with("Copying blob")),
        "{install:#}"
    );
    // The same state is in the control API while it runs.
    let now: Value = svc.get_json("/api/engines").await;
    assert_eq!(
        build(&now, "llama-cpp", "vulkan")["install"]["state"],
        "installing"
    );

    rt.release_pulls();
    let done = wait_for(&mut events, "llama-cpp", "vulkan", state_is("installed")).await;
    assert_eq!(
        build(&done, "llama-cpp", "vulkan")["install"]["progress"],
        Value::Null
    );
}

/// Tags move (Docker Hub's `ubuntu:24.04` does every few weeks), so a
/// pinned Build is pulled by its digest: the install gets exactly the
/// pinned content even after upstream pointed the tag elsewhere.
#[tokio::test]
async fn a_pinned_build_is_pulled_by_its_digest_even_after_its_tag_moved() {
    let rt = FakeContainerRuntime::new();
    let pinned = rt.published(VULKAN_IMAGE).unwrap();
    rt.publish(
        VULKAN_IMAGE,
        FakeImage::new("newer upstream", 100 * MIB)
            .with_digest(format!("sha256:{}", "ab".repeat(32))),
    );
    let svc = start(&rt).await;
    let mut events = svc.events().await;

    svc.post_json::<Value>(VULKAN_INSTALL, &json!({})).await;
    let list = wait_for(&mut events, "llama-cpp", "vulkan", |b| {
        b["install"]["state"] == "installed" || b["install"]["error"].is_object()
    })
    .await;
    let vulkan = build(&list, "llama-cpp", "vulkan");
    assert_eq!(vulkan["install"]["state"], "installed", "{vulkan:#}");
    assert_eq!(rt.pulls(), [VULKAN_PINNED]);
    assert_eq!(rt.local_images(), [VULKAN_PINNED]);
    assert_eq!(vulkan["install"]["disk_bytes"], pinned.size_bytes);
}

#[tokio::test]
async fn a_failed_pull_shows_the_reason_and_leaves_nothing_installed() {
    let rt = FakeContainerRuntime::new();
    rt.fail_pull(ROCM_IMAGE, RuntimeError::failed("connection reset by peer"));
    let svc = start(&rt).await;
    let mut events = svc.events().await;

    svc.post_json::<Value>(ROCM_INSTALL, &json!({})).await;
    let list = wait_for(&mut events, "llama-cpp", "rocm", |b| {
        b["install"]["error"].is_object()
    })
    .await;
    let rocm = build(&list, "llama-cpp", "rocm");
    assert_eq!(rocm["install"]["state"], "not_installed");
    assert_eq!(rocm["installed"], false);
    assert_eq!(rocm["install"]["error"]["code"], "image_pull_failed");
    let message = rocm["install"]["error"]["message"].as_str().unwrap();
    assert!(message.contains("connection reset by peer"), "{message}");
    assert!(rt.local_images().is_empty(), "{:?}", rt.local_images());
    assert!(
        !svc.data_dir().join("installer/installs.json").exists()
            || !std::fs::read_to_string(svc.data_dir().join("installer/installs.json"))
                .unwrap()
                .contains("rocm")
    );

    // Trying again works and clears the reason.
    rt.heal_pull(ROCM_IMAGE);
    svc.post_json::<Value>(ROCM_INSTALL, &json!({})).await;
    let list = wait_for(&mut events, "llama-cpp", "rocm", state_is("installed")).await;
    assert_eq!(
        build(&list, "llama-cpp", "rocm")["install"]["error"],
        Value::Null
    );
}

#[tokio::test]
async fn an_image_whose_digest_differs_from_the_pin_is_removed_and_not_installed() {
    let rt = FakeContainerRuntime::new();
    // A registry that serves other content for the pinned digest.
    rt.publish(
        VULKAN_PINNED,
        FakeImage::new("replaced upstream", 100 * MIB)
            .with_digest(format!("sha256:{}", "ab".repeat(32))),
    );
    let svc = start(&rt).await;
    let mut events = svc.events().await;

    svc.post_json::<Value>(VULKAN_INSTALL, &json!({})).await;
    let list = wait_for(&mut events, "llama-cpp", "vulkan", |b| {
        b["install"]["error"].is_object()
    })
    .await;
    let vulkan = build(&list, "llama-cpp", "vulkan");
    assert_eq!(vulkan["install"]["state"], "not_installed");
    assert_eq!(vulkan["install"]["error"]["code"], "digest_mismatch");
    let message = vulkan["install"]["error"]["message"].as_str().unwrap();
    assert!(
        message.contains(&format!("sha256:{}", "ab".repeat(32))),
        "names what the registry served: {message}"
    );
    assert_eq!(rt.pulls(), [VULKAN_PINNED]);
    assert!(
        rt.calls()
            .contains(&RuntimeCall::RemoveImage(VULKAN_PINNED.into()))
    );
    assert!(rt.local_images().is_empty());
}

#[tokio::test]
async fn a_failed_install_keeps_an_image_that_was_already_there() {
    let rt = FakeContainerRuntime::new();
    // `podman pull` of the tag by hand: the pinned content, under the tag.
    let pin = VULKAN_PINNED.split_once('@').unwrap().1;
    let mine = FakeImage::new("pulled by hand", 50 * MIB).with_digest(pin);
    rt.add_local(VULKAN_IMAGE, mine);
    rt.publish(VULKAN_PINNED, FakeImage::new("other", 50 * MIB));
    let svc = start(&rt).await;
    let mut events = svc.events().await;

    svc.post_json::<Value>(VULKAN_INSTALL, &json!({})).await;
    wait_for(&mut events, "llama-cpp", "vulkan", |b| {
        b["install"]["error"].is_object()
    })
    .await;
    assert!(
        !rt.calls()
            .iter()
            .any(|c| matches!(c, RuntimeCall::RemoveImage(_))),
        "{:?}",
        rt.calls()
    );
}

#[tokio::test]
async fn an_unknown_image_fails_the_install_as_not_found() {
    let rt = FakeContainerRuntime::new();
    let manifest = fake_engine_with(|m| {
        m.replace(
            "localhost/dalinar-fake-engine:0.1.0-vulkan",
            "localhost/dalinar-fake-engine:does-not-exist",
        )
    });
    let svc = TestHarness::builder()
        .engine_manifest(manifest)
        .container_runtime(rt.clone())
        .start()
        .await;
    let mut events = svc.events().await;

    svc.post_json::<Value>("/api/engines/fake-engine/builds/vulkan/install", &json!({}))
        .await;
    let list = wait_for(&mut events, "fake-engine", "vulkan", |b| {
        b["install"]["error"].is_object()
    })
    .await;
    let b = build(&list, "fake-engine", "vulkan");
    assert_eq!(b["install"]["error"]["code"], "image_not_found");
}

#[tokio::test]
async fn without_a_working_podman_the_install_fails_with_a_reason() {
    let rt = FakeContainerRuntime::new();
    rt.set_unavailable("Podman is not installed (no `podman` on PATH).");
    let svc = start(&rt).await;
    let mut events = svc.events().await;

    svc.post_json::<Value>(VULKAN_INSTALL, &json!({})).await;
    let list = wait_for(&mut events, "llama-cpp", "vulkan", |b| {
        b["install"]["error"].is_object()
    })
    .await;
    let vulkan = build(&list, "llama-cpp", "vulkan");
    assert_eq!(vulkan["install"]["state"], "not_installed");
    assert_eq!(
        vulkan["install"]["error"]["code"],
        "container_runtime_unavailable"
    );
    assert!(
        vulkan["install"]["error"]["message"]
            .as_str()
            .unwrap()
            .contains("Podman is not installed")
    );
}

#[tokio::test]
async fn uninstalling_removes_the_image_and_reports_the_space_freed() {
    let rt = FakeContainerRuntime::new();
    let svc = start(&rt).await;
    let mut events = svc.events().await;
    svc.post_json::<Value>(VULKAN_INSTALL, &json!({})).await;
    wait_for(&mut events, "llama-cpp", "vulkan", state_is("installed")).await;
    let size = rt.published(VULKAN_IMAGE).unwrap().size_bytes;

    let resp = svc.delete(VULKAN_INSTALL).await;
    assert_eq!(resp.status(), 200);
    let reply: Value = resp.json().await.unwrap();
    assert_eq!(reply["freed_bytes"], size);
    assert_eq!(reply["engine_id"], "llama-cpp");
    assert_eq!(reply["build_id"], "vulkan");
    assert!(
        rt.calls()
            .contains(&RuntimeCall::RemoveImage(VULKAN_PINNED.into()))
    );
    assert!(rt.local_images().is_empty());

    let list: Value = svc.get_json("/api/engines").await;
    let vulkan = build(&list, "llama-cpp", "vulkan");
    assert_eq!(vulkan["installed"], false);
    assert_eq!(vulkan["install"]["state"], "not_installed");
    assert_eq!(vulkan["install"]["disk_bytes"], Value::Null);
    assert_eq!(list["engines"][0]["disk_bytes"], 0);
    wait_for(
        &mut events,
        "llama-cpp",
        "vulkan",
        state_is("not_installed"),
    )
    .await;
}

#[tokio::test]
async fn a_failed_removal_keeps_the_build_installed() {
    let rt = FakeContainerRuntime::new();
    let svc = start(&rt).await;
    let mut events = svc.events().await;
    svc.post_json::<Value>(VULKAN_INSTALL, &json!({})).await;
    wait_for(&mut events, "llama-cpp", "vulkan", state_is("installed")).await;

    rt.fail_remove(RuntimeError::failed("image is in use by a container"));
    let resp = svc.delete(VULKAN_INSTALL).await;
    assert_eq!(resp.status(), 500);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["code"], "uninstall_failed");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("in use")
    );

    let list: Value = svc.get_json("/api/engines").await;
    assert_eq!(
        build(&list, "llama-cpp", "vulkan")["install"]["state"],
        "installed"
    );
}

#[tokio::test]
async fn install_and_uninstall_requests_that_cannot_apply_are_refused() {
    let rt = FakeContainerRuntime::new();
    rt.hold_pulls();
    let broken = fake_engine_with(|m| m.replace("version = \"0.1.0\"", "version = \"latest\""));
    let svc = TestHarness::builder()
        .engine_manifest(broken)
        .container_runtime(rt.clone())
        .start()
        .await;

    let code = |resp: reqwest::Response| async move {
        let status = resp.status().as_u16();
        let body: Value = resp.json().await.unwrap();
        (status, body["error"]["code"].as_str().unwrap().to_owned())
    };
    let cases = [
        (
            "/api/engines/nope/builds/vulkan/install",
            404,
            "engine_not_found",
        ),
        (
            "/api/engines/llama-cpp/builds/cuda/install",
            404,
            "build_not_found",
        ),
        (
            "/api/engines/fake-engine/builds/vulkan/install",
            409,
            "engine_unavailable",
        ),
    ];
    for (path, status, expected) in cases {
        assert_eq!(
            code(svc.post(path, &json!({})).await).await,
            (status, expected.into()),
            "POST {path}"
        );
        assert_eq!(
            code(svc.delete(path).await).await,
            (status, expected.into()),
            "DELETE {path}"
        );
    }
    assert_eq!(
        code(svc.delete(VULKAN_INSTALL).await).await,
        (409, "not_installed".into())
    );

    // While an install runs, a second install or an uninstall is refused.
    assert_eq!(svc.post(VULKAN_INSTALL, &json!({})).await.status(), 202);
    assert_eq!(
        code(svc.post(VULKAN_INSTALL, &json!({})).await).await,
        (409, "install_in_progress".into())
    );
    assert_eq!(
        code(svc.delete(VULKAN_INSTALL).await).await,
        (409, "install_in_progress".into())
    );

    rt.release_pulls();
    let mut events = svc.events().await;
    wait_for(&mut events, "llama-cpp", "vulkan", state_is("installed")).await;
    assert_eq!(
        code(svc.post(VULKAN_INSTALL, &json!({})).await).await,
        (409, "already_installed".into())
    );
    assert_eq!(rt.pulls().len(), 1);
}

#[tokio::test]
async fn installed_builds_survive_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let rt = FakeContainerRuntime::new();
    {
        let svc = TestHarness::builder()
            .data_dir(dir.path())
            .container_runtime(rt.clone())
            .start()
            .await;
        let mut events = svc.events().await;
        svc.post_json::<Value>(VULKAN_INSTALL, &json!({})).await;
        wait_for(&mut events, "llama-cpp", "vulkan", state_is("installed")).await;
    }
    let svc = TestHarness::builder()
        .data_dir(dir.path())
        .container_runtime(rt.clone())
        .start()
        .await;
    let list: Value = svc.get_json("/api/engines").await;
    let vulkan = build(&list, "llama-cpp", "vulkan");
    assert_eq!(vulkan["install"]["state"], "installed");
    assert_eq!(vulkan["install"]["version"], "b12808");
    assert_eq!(rt.pulls().len(), 1, "no second pull after a restart");
}

#[tokio::test]
async fn a_build_whose_image_was_removed_outside_dalinar_is_not_installed_after_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let rt = FakeContainerRuntime::new();
    {
        let svc = TestHarness::builder()
            .data_dir(dir.path())
            .container_runtime(rt.clone())
            .start()
            .await;
        let mut events = svc.events().await;
        svc.post_json::<Value>(VULKAN_INSTALL, &json!({})).await;
        wait_for(&mut events, "llama-cpp", "vulkan", state_is("installed")).await;
    }
    rt.remove_local(VULKAN_PINNED); // `podman rmi` by hand

    let svc = TestHarness::builder()
        .data_dir(dir.path())
        .container_runtime(rt.clone())
        .start()
        .await;
    let mut events = svc.events().await;
    wait_for(
        &mut events,
        "llama-cpp",
        "vulkan",
        state_is("not_installed"),
    )
    .await;
}
