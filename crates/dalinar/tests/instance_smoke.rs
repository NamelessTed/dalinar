//! Real-hardware smoke tier for Instances: real Podman, real Devices
//! (opt-in: `cargo test -p dalinar --test instance_smoke -- --ignored --nocapture`).
//!
//! 1. The fake Engine image (`crates/dalinar-testkit/fake-engine-image`,
//!    built here with `podman build`) through the whole service: Launch
//!    Profile → Instance ready → test prompt → stop. The fake Engine reports
//!    what the container sees, so the test checks for real that only the
//!    chosen Device's render node is inside and the Library is read-only.
//!    A second run streams a chat completion through the Gateway the way a
//!    front-end does (`/v1/models`, then `"stream": true`), and checks the
//!    tokens arrive spread out in time, not in one buffered lump.
//! 2. llama.cpp (Vulkan Build, ~0.3 GB image) with `stories260K.gguf`
//!    (~1 MB, from huggingface.co) on a real Device.
//!
//! Real GPUs may be busy (the user's own model may fill one): the
//! llama.cpp run only uses a Device with at most half its VRAM in use, and
//! skips otherwise. `DALINAR_SMOKE_DEVICE=<pci address>` picks the Device.
//! Containers are removed even when a test fails.

use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use dalinar::containers::podman::Podman;
use dalinar::containers::{
    ContainerExit, ContainerRuntime, ContainerSpec, ImageInfo, LogStream, ProgressFn, RemovedImage,
    RuntimeError, StartedContainer,
};
use dalinar::devices::sysfs::SysfsDeviceProbe;
use dalinar::devices::{Device, DeviceProbe};
use dalinar::model_source::huggingface::HuggingFace;
use dalinar_testkit::flows::{
    TINY_FILE, TINY_REPO, create_profile, download, install, start_instance, tiny_source,
};
use dalinar_testkit::sse::EventStream;
use dalinar_testkit::{FakeDeviceProbe, TestHarness};
use futures_util::future::BoxFuture;
use serde_json::{Value, json};

const FAKE_IMAGE: &str = "localhost/dalinar-fake-engine:0.1.0-vulkan";

/// Real Podman, except that "pulling" an image that only exists locally
/// (the fake Engine image built by the test) just looks it up.
struct LocalImagesFirst(Podman);

impl ContainerRuntime for LocalImagesFirst {
    fn pull_image<'a>(
        &'a self,
        reference: &'a str,
        progress: ProgressFn<'a>,
    ) -> BoxFuture<'a, Result<ImageInfo, RuntimeError>> {
        Box::pin(async move {
            if reference.starts_with("localhost/")
                && let Some(info) = self.0.image(reference).await?
            {
                return Ok(info);
            }
            self.0.pull_image(reference, progress).await
        })
    }
    fn image<'a>(&'a self, r: &'a str) -> BoxFuture<'a, Result<Option<ImageInfo>, RuntimeError>> {
        self.0.image(r)
    }
    fn remove_image<'a>(&'a self, r: &'a str) -> BoxFuture<'a, Result<RemovedImage, RuntimeError>> {
        if r.starts_with("localhost/") {
            // Keep the test fixture image between runs.
            return Box::pin(async { Ok(RemovedImage::default()) });
        }
        self.0.remove_image(r)
    }
    fn start_container<'a>(
        &'a self,
        s: &'a ContainerSpec,
    ) -> BoxFuture<'a, Result<StartedContainer, RuntimeError>> {
        self.0.start_container(s)
    }
    fn container_logs<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<LogStream, RuntimeError>> {
        self.0.container_logs(id)
    }
    fn wait_container<'a>(
        &'a self,
        id: &'a str,
    ) -> BoxFuture<'a, Result<ContainerExit, RuntimeError>> {
        self.0.wait_container(id)
    }
    fn stop_container<'a>(
        &'a self,
        id: &'a str,
        grace: Duration,
    ) -> BoxFuture<'a, Result<(), RuntimeError>> {
        self.0.stop_container(id, grace)
    }
    fn remove_container<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<(), RuntimeError>> {
        self.0.remove_container(id)
    }
    fn containers_labelled<'a>(
        &'a self,
        k: &'a str,
        v: &'a str,
    ) -> BoxFuture<'a, Result<Vec<String>, RuntimeError>> {
        self.0.containers_labelled(k, v)
    }

    fn container_pids<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<Vec<u32>, RuntimeError>> {
        self.0.container_pids(id)
    }

    fn locked_memory_limit(&self) -> Option<u64> {
        self.0.locked_memory_limit()
    }
}

/// Removes every container of one service (by its data dir) on drop.
struct Cleanup(PathBuf);

impl Drop for Cleanup {
    fn drop(&mut self) {
        let filter = format!("label=dalinar.owner={}", self.0.display());
        if let Ok(out) = Command::new("podman")
            .args(["ps", "-aq", "--filter", &filter])
            .output()
        {
            for id in String::from_utf8_lossy(&out.stdout).split_whitespace() {
                let _ = Command::new("podman").args(["rm", "-f", id]).output();
            }
        }
    }
}

fn podman_containers(data_dir: &std::path::Path) -> Vec<String> {
    let filter = format!("label=dalinar.owner={}", data_dir.display());
    let out = Command::new("podman")
        .args(["ps", "-aq", "--filter", &filter])
        .output()
        .expect("podman ps");
    String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .map(str::to_owned)
        .collect()
}

fn build_fake_engine_image() {
    let dir = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../dalinar-testkit/fake-engine-image"
    );
    let status = Command::new("podman")
        .args(["build", "-q", "-t", FAKE_IMAGE, dir])
        .status()
        .expect("podman build");
    assert!(status.success(), "building {FAKE_IMAGE} failed");
}

/// Wait (up to `secs`) on the `instances` topic until `id` is `state`.
async fn wait_for(
    events: &mut EventStream,
    svc: &TestHarness,
    id: &str,
    state: &str,
    secs: u64,
) -> Value {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(secs);
    loop {
        let i: Value = svc.get_json(&format!("/api/instances/{id}")).await;
        if i["state"] == state {
            return i;
        }
        assert!(
            i["state"] != "crashed" && i["state"] != "stopped",
            "Instance ended as {} while waiting for {state}: {i:#}\nlog: {:#}",
            i["state"],
            svc.get_json::<Value>(&format!("/api/instances/{id}/log"))
                .await
        );
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {state}: {i:#}"
        );
        // Drain events so the stream doesn't back up; state comes from GET.
        let _ = tokio::time::timeout(Duration::from_millis(250), events.next()).await;
    }
}

fn real_devices() -> Vec<Device> {
    SysfsDeviceProbe::default()
        .snapshot()
        .expect("real Devices")
        .devices
}

/// The Device to use: `DALINAR_SMOKE_DEVICE`, else the first one with at
/// most half its VRAM in use. `None` = skip (every GPU is busy).
fn idle_device() -> Option<Device> {
    let devices = real_devices();
    if let Ok(id) = std::env::var("DALINAR_SMOKE_DEVICE") {
        return devices.into_iter().find(|d| d.id == id);
    }
    devices.into_iter().find(|d| {
        d.render_node.is_some() && d.vram_used_bytes.saturating_mul(2) <= d.vram_total_bytes
    })
}

#[tokio::test]
#[ignore = "needs real Podman and a GPU; builds a ~20 MB test image"]
async fn real_podman_runs_the_fake_engine_on_one_device_with_a_read_only_library() {
    build_fake_engine_image();
    // The fake Engine never touches the GPU (it only checks which render
    // nodes it can see), but prefer an idle Device anyway.
    let device = idle_device()
        .or_else(|| real_devices().into_iter().find(|d| d.render_node.is_some()))
        .expect("a Device with a render node");
    eprintln!(
        "Device: {} {} ({:?})",
        device.id, device.name, device.render_node
    );
    let dir = tempfile::tempdir().unwrap();
    let _cleanup = Cleanup(dir.path().to_owned());
    let host = SysfsDeviceProbe::default().snapshot().unwrap();
    let svc = TestHarness::builder()
        .fake_engine()
        .data_dir(dir.path())
        .container_runtime(LocalImagesFirst(Podman::new()))
        .device_probe(FakeDeviceProbe::new(host)) // the real Host, frozen
        .model_source(tiny_source())
        .start()
        .await;
    install(&svc, "fake-engine", "vulkan").await;
    let model = download(&svc, TINY_REPO, TINY_FILE).await;
    let profile = create_profile(
        &svc,
        json!({
            "name": "smoke@fake-engine",
            "engine_id": "fake-engine",
            "build_id": "vulkan",
            "model_id": model,
            "devices": [device.id],
            "context_length": 4096,
        }),
    )
    .await;
    let mut events = svc.events().await;

    let i = start_instance(&svc, profile["id"].as_str().unwrap()).await;
    let id = i["id"].as_str().unwrap().to_owned();
    let ready = wait_for(&mut events, &svc, &id, "ready", 60).await;
    eprintln!("ready: {ready:#}");
    let address = ready["address"].as_str().unwrap().to_owned();

    // What the container really sees.
    let seen: Value = reqwest::get(format!("{address}/dalinar/inspect"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    eprintln!("inside the container: {seen:#}");
    let node = device
        .render_node
        .as_deref()
        .unwrap()
        .trim_start_matches("/dev/dri/");
    assert_eq!(
        seen["dri"],
        json!([node]),
        "only the chosen Device's render node"
    );
    assert_eq!(seen["kfd"], false, "Vulkan Builds get no /dev/kfd");
    assert_eq!(seen["model_readable"], true);
    assert_eq!(seen["models_writable"], false, "the Library is read-only");

    let reply: Value = svc
        .post_json(&format!("/api/instances/{id}/test-prompt"), &json!({}))
        .await;
    eprintln!("test prompt: {reply:#}");
    assert_eq!(reply["ok"], true);
    assert_eq!(reply["reply"], "Hello from the fake Engine.");

    let log: Value = svc.get_json(&format!("/api/instances/{id}/log")).await;
    let texts: Vec<&str> = log["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["text"].as_str().unwrap())
        .collect();
    assert!(
        texts
            .iter()
            .any(|t| t.starts_with("loading model /models/")),
        "{texts:#?}"
    );

    svc.post(&format!("/api/instances/{id}/stop"), &json!({}))
        .await;
    let stopped = wait_for(&mut events, &svc, &id, "stopped", 30).await;
    eprintln!("stopped: exit {}", stopped["exit"]);
    assert!(
        podman_containers(dir.path()).is_empty(),
        "the container is removed"
    );
}

#[tokio::test]
#[ignore = "needs real Podman, a mostly idle GPU and the network (~0.3 GB image + 1 MB Model)"]
async fn real_llama_cpp_vulkan_serves_a_tiny_model_and_answers_the_test_prompt() {
    let Some(device) = idle_device() else {
        eprintln!(
            "SKIPPED: every Device has more than half its VRAM in use: {:#?}",
            real_devices()
                .iter()
                .map(|d| (
                    d.id.clone(),
                    d.name.clone(),
                    d.vram_used_bytes,
                    d.vram_total_bytes
                ))
                .collect::<Vec<_>>()
        );
        return;
    };
    eprintln!(
        "Device: {} {} ({} of {} bytes VRAM used)",
        device.id, device.name, device.vram_used_bytes, device.vram_total_bytes
    );
    let dir = tempfile::tempdir().unwrap();
    let _cleanup = Cleanup(dir.path().to_owned());
    let host = SysfsDeviceProbe::default().snapshot().unwrap();
    let svc = TestHarness::builder()
        .data_dir(dir.path())
        .container_runtime(Podman::new())
        .device_probe(FakeDeviceProbe::new(host))
        .model_source(HuggingFace::new())
        .start()
        .await;
    install(&svc, "llama-cpp", "vulkan").await;
    let model = download(&svc, "ggml-org/tiny-llamas", "stories260K.gguf").await;
    let profile = create_profile(
        &svc,
        json!({
            "engine_id": "llama-cpp",
            "build_id": "vulkan",
            "model_id": model,
            "devices": [device.id],
            "context_length": 512,
            // A 1 MB Model needs no 8 GiB host prompt cache.
            "settings": { "cache_ram": 0 },
        }),
    )
    .await;
    let mut events = svc.events().await;

    let i = start_instance(&svc, profile["id"].as_str().unwrap()).await;
    let id = i["id"].as_str().unwrap().to_owned();
    let ready = wait_for(&mut events, &svc, &id, "ready", 180).await;
    eprintln!("ready: {ready:#}");
    let log: Value = svc.get_json(&format!("/api/instances/{id}/log")).await;
    let texts: Vec<&str> = log["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["text"].as_str().unwrap())
        .collect();
    eprintln!("{} log lines:", texts.len());
    for t in texts.iter().take(80) {
        eprintln!("  {t}");
    }

    let reply: Value = svc
        .post_json(&format!("/api/instances/{id}/test-prompt"), &json!({}))
        .await;
    eprintln!("test prompt: {reply:#}");
    assert_eq!(reply["ok"], true, "{reply:#}");
    assert!(!reply["reply"].as_str().unwrap().is_empty());

    svc.post(&format!("/api/instances/{id}/stop"), &json!({}))
        .await;
    wait_for(&mut events, &svc, &id, "stopped", 60).await;
    assert!(podman_containers(dir.path()).is_empty());
}

/// One `data:` line of an SSE stream and when it arrived.
struct Arrival {
    at: Duration,
    data: String,
}

/// Read an SSE response like a front-end does: line by line as bytes come.
async fn read_sse(mut resp: reqwest::Response) -> Vec<Arrival> {
    let start = tokio::time::Instant::now();
    let mut pending = String::new();
    let mut out = Vec::new();
    while let Some(chunk) = tokio::time::timeout(Duration::from_secs(30), resp.chunk())
        .await
        .expect("the stream stalled for 30 s")
        .expect("reading the stream")
    {
        pending.push_str(std::str::from_utf8(&chunk).unwrap());
        while let Some(end) = pending.find('\n') {
            let line: String = pending.drain(..=end).collect();
            if let Some(data) = line.trim_end().strip_prefix("data: ") {
                out.push(Arrival {
                    at: start.elapsed(),
                    data: data.to_owned(),
                });
            }
        }
    }
    out
}

#[tokio::test]
#[ignore = "needs real Podman and a GPU; builds a ~20 MB test image"]
async fn real_podman_a_front_end_streams_a_chat_completion_through_the_gateway() {
    build_fake_engine_image();
    let device = idle_device()
        .or_else(|| real_devices().into_iter().find(|d| d.render_node.is_some()))
        .expect("a Device with a render node");
    let dir = tempfile::tempdir().unwrap();
    let _cleanup = Cleanup(dir.path().to_owned());
    let host = SysfsDeviceProbe::default().snapshot().unwrap();
    let svc = TestHarness::builder()
        .fake_engine()
        .data_dir(dir.path())
        .container_runtime(LocalImagesFirst(Podman::new()))
        .device_probe(FakeDeviceProbe::new(host))
        .model_source(tiny_source())
        .start()
        .await;
    install(&svc, "fake-engine", "vulkan").await;
    let model = download(&svc, TINY_REPO, TINY_FILE).await;
    let profile = create_profile(
        &svc,
        json!({
            "name": "gateway-smoke",
            "engine_id": "fake-engine",
            "build_id": "vulkan",
            "model_id": model,
            "devices": [device.id],
            "context_length": 4096,
        }),
    )
    .await;
    let mut events = svc.events().await;
    let i = start_instance(&svc, profile["id"].as_str().unwrap()).await;
    let id = i["id"].as_str().unwrap().to_owned();
    wait_for(&mut events, &svc, &id, "ready", 60).await;

    // A front-end: configured with the Gateway address only.
    let info: Value = svc.get_json("/api/service").await;
    let gateway = info["gateway_url"].as_str().unwrap().to_owned();
    let client = reqwest::Client::new();
    let models: Value = client
        .get(format!("{gateway}/models"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    eprintln!("models: {models:#}");
    assert_eq!(models["data"][0]["id"], "gateway-smoke");

    let resp = client
        .post(format!("{gateway}/chat/completions"))
        .header("accept", "text/event-stream")
        .json(&json!({
            "model": "gateway-smoke",
            "stream": true,
            "messages": [{ "role": "user", "content": "Say hello." }],
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert!(
        resp.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/event-stream")
    );
    let arrivals = read_sse(resp).await;
    for a in &arrivals {
        eprintln!("{:>6} ms  {}", a.at.as_millis(), a.data);
    }
    let last = arrivals.last().expect("some chunks");
    assert_eq!(last.data, "[DONE]");
    let text: String = arrivals[..arrivals.len() - 1]
        .iter()
        .map(|a| {
            let chunk: Value = serde_json::from_str(&a.data).unwrap();
            chunk["choices"][0]["delta"]["content"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    assert_eq!(text, "Hello from the fake Engine.");
    // The image's Engine waits 20 ms after each token: unbuffered, the
    // first token arrives well before [DONE].
    let spread = last.at - arrivals[0].at;
    assert!(
        spread >= Duration::from_millis(60),
        "tokens arrived in one lump ({spread:?} from first to last)"
    );

    svc.post(&format!("/api/instances/{id}/stop"), &json!({}))
        .await;
    wait_for(&mut events, &svc, &id, "stopped", 30).await;
}

/// Two Devices for the multi-Device run, Primary first:
/// `DALINAR_SMOKE_DEVICES=<pci>,<pci>`, else an integrated Device as the
/// Primary and a discrete one second (so the container's own order, which
/// lists the discrete GPU first, has to be overridden), each with at most
/// half its VRAM in use. `None` = skip.
fn two_idle_devices() -> Option<(Device, Device)> {
    let devices = real_devices();
    if let Ok(ids) = std::env::var("DALINAR_SMOKE_DEVICES") {
        let mut it = ids.split(',');
        let pick = |id: Option<&str>| devices.iter().find(|d| Some(d.id.as_str()) == id).cloned();
        return Some((pick(it.next())?, pick(it.next())?));
    }
    let idle = |d: &&Device| {
        d.render_node.is_some() && d.vram_used_bytes.saturating_mul(2) <= d.vram_total_bytes
    };
    let integrated = devices
        .iter()
        .filter(idle)
        .find(|d| d.kind == dalinar::devices::DeviceKind::Integrated)?;
    let discrete = devices
        .iter()
        .filter(idle)
        .find(|d| d.kind == dalinar::devices::DeviceKind::Discrete)?;
    Some((integrated.clone(), discrete.clone()))
}

/// Multiple Devices (10) for real: llama.cpp Vulkan splits `stories260K`
/// across two GPUs with the *second* one in the container's own order as
/// the Primary Device, and llama.cpp reports that Device as `Vulkan0`.
/// Also the `--userns` decision: the Engine runs as container root, which
/// rootless Podman maps to the service's own user, so the dashboard reads
/// the Instance's real GPU memory from its processes' fdinfo.
#[tokio::test]
#[ignore = "needs real Podman, two mostly idle GPUs and the network (~0.3 GB image + 1 MB Model)"]
async fn real_llama_cpp_vulkan_splits_a_tiny_model_across_two_devices_primary_first() {
    let Some((primary, second)) = two_idle_devices() else {
        eprintln!(
            "SKIPPED: no integrated + discrete pair with at most half its VRAM in use: {:#?}",
            real_devices()
                .iter()
                .map(|d| (
                    d.id.clone(),
                    d.name.clone(),
                    d.vram_used_bytes,
                    d.vram_total_bytes
                ))
                .collect::<Vec<_>>()
        );
        return;
    };
    eprintln!(
        "Primary: {} {}; second: {} {}",
        primary.id, primary.name, second.id, second.name
    );
    let dir = tempfile::tempdir().unwrap();
    let _cleanup = Cleanup(dir.path().to_owned());
    let svc = TestHarness::builder()
        .data_dir(dir.path())
        .container_runtime(Podman::new())
        .device_probe(SysfsDeviceProbe::default())
        .model_source(HuggingFace::new())
        .config(|c| c.metrics_poll_interval = Duration::from_millis(500))
        .start()
        .await;
    install(&svc, "llama-cpp", "vulkan").await;
    let model = download(&svc, "ggml-org/tiny-llamas", "stories260K.gguf").await;
    let profile = create_profile(
        &svc,
        json!({
            "engine_id": "llama-cpp",
            "build_id": "vulkan",
            "model_id": model,
            "devices": [primary.id, second.id],
            "split_percentages": [50, 50],
            "context_length": 512,
            "settings": { "cache_ram": 0 },
            // Info-level logging doesn't name the devices llama.cpp uses.
            "extra_args": "-lv 4",
        }),
    )
    .await;
    assert_eq!(profile["split_mode"], "layer");
    let mut events = svc.events().await;

    let i = start_instance(&svc, profile["id"].as_str().unwrap()).await;
    let id = i["id"].as_str().unwrap().to_owned();
    let ready = wait_for(&mut events, &svc, &id, "ready", 180).await;
    eprintln!("ready: {ready:#}");
    let log: Value = svc.get_json(&format!("/api/instances/{id}/log")).await;
    let texts: Vec<&str> = log["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["text"].as_str().unwrap())
        .collect();
    let using: Vec<&str> = texts
        .iter()
        .filter(|t| t.contains("using device"))
        .copied()
        .collect();
    for t in texts
        .iter()
        .filter(|t| t.contains("using device") || t.contains("buffer size"))
    {
        eprintln!("  {t}");
    }
    // llama.cpp names each device it uses with its PCI address, in the
    // order it uses them: the Primary Device first, then the second.
    assert_eq!(using.len(), 2, "both Devices used: {texts:#?}");
    assert!(using[0].contains(&primary.id), "first: {}", using[0]);
    assert!(using[1].contains(&second.id), "second: {}", using[1]);

    let reply: Value = svc
        .post_json(&format!("/api/instances/{id}/test-prompt"), &json!({}))
        .await;
    eprintln!("test prompt: {reply:#}");
    assert_eq!(reply["ok"], true, "{reply:#}");

    // The Engine's real GPU memory, read from its processes (no keep-id).
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    let row = loop {
        let m: Value = svc.get_json("/api/metrics").await;
        let row = m["instances"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["instance_id"] == id.as_str())
            .cloned();
        if let Some(r) = row.filter(|r| !r["memory_actual_bytes"].is_null()) {
            break r;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "no actual memory reading: {m:#}"
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    };
    eprintln!("metrics: {row:#}");
    assert!(row["memory_actual_bytes"].as_u64().unwrap() > 0);
    assert!(
        row["memory_by_device"].get(&second.id).is_some(),
        "a reading on {}: {row:#}",
        second.id
    );

    svc.post(&format!("/api/instances/{id}/stop"), &json!({}))
        .await;
    wait_for(&mut events, &svc, &id, "stopped", 60).await;
    assert!(podman_containers(dir.path()).is_empty());
}

/// Hermes Agent's custom-endpoint Test against a real Instance (36):
/// `GET {base}/models`, then a 1-token `POST {base}/chat/completions` for
/// the first model listed; 404/405/501 would mean "no Chat Completions API
/// here". Then its context-length read: `context_length` on the entry
/// (Hermes needs at least 64K).
#[tokio::test]
#[ignore = "needs real Podman and a GPU; builds a ~20 MB test image"]
async fn real_podman_hermes_agents_endpoint_probe_passes_and_reads_the_context_length() {
    build_fake_engine_image();
    let device = idle_device()
        .or_else(|| real_devices().into_iter().find(|d| d.render_node.is_some()))
        .expect("a Device with a render node");
    let dir = tempfile::tempdir().unwrap();
    let _cleanup = Cleanup(dir.path().to_owned());
    let host = SysfsDeviceProbe::default().snapshot().unwrap();
    let svc = TestHarness::builder()
        .fake_engine()
        .data_dir(dir.path())
        .container_runtime(LocalImagesFirst(Podman::new()))
        .device_probe(FakeDeviceProbe::new(host))
        .model_source(tiny_source())
        .start()
        .await;
    install(&svc, "fake-engine", "vulkan").await;
    let model = download(&svc, TINY_REPO, TINY_FILE).await;
    let profile = create_profile(
        &svc,
        json!({
            "name": "hermes-probe",
            "engine_id": "fake-engine",
            "build_id": "vulkan",
            "model_id": model,
            "devices": [device.id],
            "context_length": 65536,
        }),
    )
    .await;
    let info: Value = svc.get_json("/api/service").await;
    let base = info["gateway_url"].as_str().unwrap().to_owned();
    let client = reqwest::Client::new();
    let probe = |model: &str| json!({ "model": model, "max_tokens": 1, "messages": [{ "role": "user", "content": "hi" }] });

    // Before it runs: the route is there all the same.
    let status = client
        .post(format!("{base}/chat/completions"))
        .json(&probe("hermes-probe"))
        .send()
        .await
        .unwrap()
        .status();
    eprintln!("probe while stopped: {status}");
    assert_eq!(status, 503);

    let mut events = svc.events().await;
    let i = start_instance(&svc, profile["id"].as_str().unwrap()).await;
    let id = i["id"].as_str().unwrap().to_owned();
    wait_for(&mut events, &svc, &id, "ready", 60).await;

    let models: Value = client
        .get(format!("{base}/models"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    eprintln!("models: {models:#}");
    let entry = &models["data"][0];
    let first = entry["id"].as_str().unwrap();
    assert_eq!(entry["context_length"], 65536);
    assert_eq!(entry["max_model_len"], 65536);

    let resp = client
        .post(format!("{base}/chat/completions"))
        .json(&probe(first))
        .send()
        .await
        .unwrap();
    let status = resp.status();
    let reply = resp.text().await.unwrap();
    eprintln!("probe: {status} {reply}");
    assert!(![404, 405, 501].contains(&status.as_u16()), "{status}");
    assert_eq!(status, 200);

    svc.post(&format!("/api/instances/{id}/stop"), &json!({}))
        .await;
    wait_for(&mut events, &svc, &id, "stopped", 30).await;
}
