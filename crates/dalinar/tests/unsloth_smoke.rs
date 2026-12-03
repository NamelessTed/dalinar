//! Real-hardware tier for the Unsloth llama.cpp fork (27), opt-in:
//! `cargo test -p dalinar --test unsloth_smoke -- --ignored --nocapture`
//!
//! Installs the pinned `b12776-mix-ef2df21` ROCm prebuilt (578 MB tarball,
//! sha256-verified, extracted, bind-mounted — ADR-0004, no compiling),
//! downloads Inkling 2 Mini `UD-Q4_K_XL` (~17.6 GB), serves it on a gfx1200
//! Device, and streams a chat completion through the Gateway. Needs a mostly
//! idle GPU and a lot of bandwidth; skips otherwise. Containers are removed
//! even when a test fails.

use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use dalinar::containers::podman::Podman;
use dalinar::devices::sysfs::SysfsDeviceProbe;
use dalinar::devices::{Device, DeviceProbe};
use dalinar::model_source::huggingface::HuggingFace;
use dalinar_testkit::flows::{create_profile, start_instance};
use dalinar_testkit::sse::EventStream;
use dalinar_testkit::{FakeDeviceProbe, TestHarness};
use serde_json::{Value, json};

const REPO: &str = "unsloth/Inkling-2-Mini-GGUF";
const FILE: &str = "Inkling-2-Mini-UD-Q4_K_XL.gguf";

/// Like `dalinar_testkit::flows::install`, but polls the HTTP endpoint
/// directly instead of pacing on the `engines` SSE event — see `wait_for`'s
/// doc comment: a real 578 MB tarball install can go quiet on that topic
/// for longer than `EventStream`'s 5s timeout.
async fn install_real(svc: &TestHarness, engine: &str, build: &str, secs: u64) {
    svc.post_json::<Value>(
        &format!("/api/engines/{engine}/builds/{build}/install"),
        &json!({}),
    )
    .await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(secs);
    loop {
        let list: Value = svc.get_json("/api/engines").await;
        let b = list["engines"]
            .as_array()
            .and_then(|es| es.iter().find(|e| e["id"] == engine))
            .and_then(|e| e["builds"].as_array())
            .and_then(|bs| bs.iter().find(|b| b["id"] == build))
            .cloned()
            .unwrap_or(Value::Null);
        assert!(b["install"]["error"].is_null(), "install failed: {b:#}");
        if b["install"]["state"] == "installed" {
            return;
        }
        if tokio::time::Instant::now() > deadline {
            panic!("install never finished within {secs} s; last: {b:#}");
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

/// Like `dalinar_testkit::flows::download`, but polls the HTTP endpoint
/// directly instead of pacing on the `downloads` SSE event (same reason as
/// `install_real`; a ~17.6 GB download goes quiet on that topic for much
/// longer than 5s between progress ticks that happen to coincide with an
/// SSE flush).
async fn download_real(svc: &TestHarness, repo_id: &str, file: &str, secs: u64) -> String {
    let started: Value = svc
        .post_json(
            "/api/downloads",
            &json!({ "repo_id": repo_id, "file": file, "source": Value::Null }),
        )
        .await;
    let id = started["id"].as_str().expect("download id").to_owned();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(secs);
    loop {
        let all: Value = svc.get_json("/api/downloads").await;
        if let Some(d) = all["downloads"]
            .as_array()
            .and_then(|ds| ds.iter().find(|d| d["id"] == id))
        {
            assert_ne!(d["state"], "failed", "{d:#}");
            if d["state"] == "completed" {
                return d["model_id"].as_str().expect("model id").to_owned();
            }
        }
        if tokio::time::Instant::now() > deadline {
            panic!("download never finished within {secs} s; last: {all:#}");
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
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

fn gfx1200_device() -> Option<Device> {
    let devices = SysfsDeviceProbe::default()
        .snapshot()
        .expect("real Devices")
        .devices;
    if let Ok(id) = std::env::var("DALINAR_SMOKE_DEVICE") {
        return devices.into_iter().find(|d| d.id == id);
    }
    devices.into_iter().find(|d| {
        d.architecture.as_deref() == Some("gfx1200")
            && d.render_node.is_some()
            && d.vram_used_bytes.saturating_mul(2) <= d.vram_total_bytes
    })
}

/// Wait (up to `secs`) until the Instance reports `state`. Polls the HTTP
/// endpoint directly on a short interval rather than pacing on an SSE event
/// — `EventStream::next_of`'s own timeout (`dalinar_testkit::sse::EVENT_TIMEOUT`,
/// 5s) is meant for hermetic tests where nothing ever takes that long; a real
/// tarball install, multi-GB Model download or first model load routinely
/// goes quiet on the `instances` topic for minutes, so waiting on that event
/// here would panic long before this function's own, much longer `secs`
/// deadline ever has a chance to fire.
async fn wait_for(_events: &mut EventStream, svc: &TestHarness, id: &str, state: &str, secs: u64) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(secs);
    loop {
        let i: Value = svc.get_json(&format!("/api/instances/{id}")).await;
        if i["state"] == state {
            return;
        }
        assert!(
            i["state"] != "crashed" && i["state"] != "stopped",
            "Instance ended as {} while waiting for {state}: {i:#}\nlog: {:#}",
            i["state"],
            svc.get_json::<Value>(&format!("/api/instances/{id}/log"))
                .await
        );
        if tokio::time::Instant::now() > deadline {
            panic!("Instance never reached {state} within {secs} s; last: {i:#}");
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

#[tokio::test]
#[ignore = "needs real Podman, a mostly idle gfx1200 Device, and the network (578 MB tarball + ~17.6 GB Model)"]
async fn real_unsloth_serves_inkling_2_mini_through_the_gateway() {
    let Some(device) = gfx1200_device() else {
        eprintln!("SKIPPED: no gfx1200 Device with at most half its VRAM in use");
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
    install_real(&svc, "unsloth", "rocm", 600).await;
    let model = download_real(&svc, REPO, FILE, 3600).await;
    // UD-Q4_K_XL is 17.6 GB, more than a 16 GB card: llama.cpp offloads the
    // layers that don't fit, so a modest context keeps the run inside RAM+VRAM.
    let profile = create_profile(
        &svc,
        json!({
            "name": "unsloth-smoke",
            "engine_id": "unsloth",
            "build_id": "rocm",
            "model_id": model,
            "devices": [device.id],
            "context_length": 8192,
            // The 17.6 GB UD-Q4_K_XL does not fit a 16 GB card at the
            // manifest's own gpu_layers default (999 = "as many as fit the
            // Engine's own per-layer compute", NOT "shrink to fit the whole
            // Model" — confirmed to OOM at load without this, 2026-12-01).
            // auto_fit is llama.cpp's own `--fit on`, which does the shrink.
            "settings": { "auto_fit": true },
        }),
    )
    .await;
    let mut events = svc.events().await;
    let i = start_instance(&svc, profile["id"].as_str().unwrap()).await;
    let id = i["id"].as_str().unwrap().to_owned();
    // The tarball pull + extraction, then the 17.6 GB Model, then model load.
    wait_for(&mut events, &svc, &id, "ready", 3600).await;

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
    assert_eq!(models["data"][0]["id"], "unsloth-smoke");

    let reply: Value = client
        .post(format!("{gateway}/chat/completions"))
        .json(&json!({
            "model": "unsloth-smoke",
            "messages": [{ "role": "user", "content": "Say hello." }],
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    eprintln!("chat completion: {reply:#}");
    let text = reply["choices"][0]["message"]["content"]
        .as_str()
        .unwrap_or_default();
    assert!(!text.is_empty(), "no completion: {reply:#}");

    svc.post(&format!("/api/instances/{id}/stop"), &json!({}))
        .await;
    wait_for(&mut events, &svc, &id, "stopped", 120).await;
}
