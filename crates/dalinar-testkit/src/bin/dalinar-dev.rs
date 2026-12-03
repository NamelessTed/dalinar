//! `dalinar-dev`: run the real service with a fake Host, for UI work and
//! browser smoke tests on any machine.
//!
//! ```text
//! cargo run -p dalinar-testkit --bin dalinar-dev -- [--port 8401] [--host desktop|2x-r9700|4x-r9700|none] [--animate] [--broken-engine] [--failing-pulls] [--huggingface] [--slow-downloads] [--ready-to-launch] [--update-available] [--crash-after SECS] [--self-update-available] [--first-run] [--firewall ufw|nftables|firewalld]
//! ```
//!
//! `--animate` makes VRAM use drift so live updates are visible in the UI.
//! Engine installs go to a fake Container Runtime whose pulls take a few
//! seconds, so install progress is visible; `--failing-pulls` makes every
//! pull fail halfway.
//! The Engine Catalog holds the bundled manifests plus the fake Engine;
//! `--broken-engine` adds an invalid manifest to see an unavailable Engine.
//! The Model Source is a fake with a few small repos (search e.g. `qwen`,
//! `gemma`, `bad`, `llama`); `--huggingface` uses the real Hugging Face
//! instead. `meta-llama/...` is gated: Settings → Hugging Face token
//! `hf_dalinar_dev` has its licence, `hf_dalinar_nolicence` doesn't, any
//! other token is rejected. `--slow-downloads` throttles the fake (a few
//! seconds per Model) so the queue, pause and cancel can be watched.
//! Instances run the fake container runtime's in-process fake Engine,
//! which takes 2 s to load. `--ready-to-launch` installs the fake Engine's
//! Vulkan Build and downloads a small Model at startup, so a Launch Profile
//! can be created right away. `--update-available` keeps the Vulkan Build
//! installed at 0.1.0 while the Catalog pins 0.2.0, so the Engines page shows
//! the update indicator and one-click Update (15). `--crash-after SECS` makes
//! every Instance's Engine log a VRAM allocation failure and exit SECS seconds
//! after it started, to watch the crash notice and the restart policy (11).
//! `--self-update-available` configures Self-Update with a fake release
//! location holding a newer signed release (23); approving it "installs"
//! through a fake installer that holds for a few seconds. Nothing real is
//! installed.
//! The first-run wizard (22) is finished at startup (Library folder in the
//! throwaway data dir) on a prepared fake Host; `--first-run` leaves it to
//! do, on a Host shaped like the desktop (not in `render`, 0666 nodes).
//! Its fixes change the fake Host; nothing runs pkexec.

use std::sync::Arc;
use std::time::Duration;

use dalinar::catalog::ManifestFile;
use dalinar::containers::RuntimeError;
use dalinar::model_source::ModelSource;
use dalinar::model_source::huggingface::HuggingFace;
use dalinar::setup::Firewall;
use dalinar::{Adapters, Service, ServiceConfig};
use dalinar_testkit::fakes::container_runtime::FakeImage;
use dalinar_testkit::fakes::container_runtime::FakeJob;
use dalinar_testkit::fakes::devices::{GIB, MIB, fake_host, r9700, radeon_610m, rx9060xt};
use dalinar_testkit::fakes::engines::FAKE_ENGINE_MANIFEST;
use dalinar_testkit::fakes::model_source::{fake_tiny_repo, radiance_repos, sample_source};
use dalinar_testkit::fakes::releases;
use dalinar_testkit::{
    FakeContainerRuntime, FakeDeviceProbe, FakeHostSystem, FakePackageInstaller, FakeReleases,
};

#[tokio::main]
async fn main() {
    let mut port = 8401u16;
    let mut preset = String::from("desktop");
    let mut animate = false;
    let mut broken_engine = false;
    let mut failing_pulls = false;
    let mut huggingface = false;
    let mut ready_to_launch = false;
    let mut update_available = false;
    let mut self_update_available = false;
    let mut slow_downloads = false;
    let mut crash_after: Option<Duration> = None;
    let mut first_run = false;
    let mut firewall: Option<Firewall> = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--port" => port = args.next().and_then(|v| v.parse().ok()).expect("--port N"),
            "--host" => preset = args.next().expect("--host NAME"),
            "--animate" => animate = true,
            "--broken-engine" => broken_engine = true,
            "--failing-pulls" => failing_pulls = true,
            "--huggingface" => huggingface = true,
            "--ready-to-launch" => ready_to_launch = true,
            "--update-available" => update_available = true,
            "--slow-downloads" => slow_downloads = true,
            "--self-update-available" => self_update_available = true,
            "--first-run" => first_run = true,
            // The fake Host runs this firewall service (39); its fixes
            // "open" the port like the real helper would.
            "--firewall" => {
                firewall = Some(match args.next().as_deref() {
                    Some("ufw") => Firewall::Ufw,
                    Some("nftables") => Firewall::Nftables,
                    Some("firewalld") => Firewall::Firewalld,
                    other => panic!("--firewall ufw|nftables|firewalld, not {other:?}"),
                })
            }
            "--crash-after" => {
                let secs: f64 = args
                    .next()
                    .and_then(|v| v.parse().ok())
                    .expect("--crash-after SECS");
                crash_after = Some(Duration::from_secs_f64(secs));
            }
            other => panic!("unknown argument {other}"),
        }
    }
    let devices = match preset.as_str() {
        "desktop" => vec![rx9060xt(0), radeon_610m(0)],
        "2x-r9700" => vec![r9700(0), r9700(1)],
        "4x-r9700" => (0..4).map(r9700).collect(),
        "none" => vec![],
        other => panic!("unknown --host {other}"),
    };
    let probe = FakeDeviceProbe::new(fake_host(devices));
    let runtime = FakeContainerRuntime::new();
    runtime.set_pull_pace(Duration::from_millis(150));
    runtime.set_load_time(Duration::from_secs(2));
    // Radiance's converter (28): writes its `-o` file, taking a while.
    let mut converted = b"RAD\0stand-in converted container".to_vec();
    converted.resize(250_000, 0x5a);
    runtime.on_job("rad-convert", FakeJob::writes_arg_file("-o", converted));
    runtime.set_job_time(Duration::from_secs(4));
    let model_source: Arc<dyn ModelSource> = if huggingface {
        Arc::new(HuggingFace::new())
    } else {
        let source = sample_source();
        // The fake Engine's Paired Model and its Drafter (16), so they can
        // be downloaded from the Engines page.
        source.add(fake_tiny_repo());
        // Two Radiance Paired Models: one to download, one to convert (28).
        for repo in radiance_repos() {
            source.add(repo);
        }
        if slow_downloads {
            source.throttle(Duration::from_millis(8));
        }
        Arc::new(source)
    };
    let adapters = Adapters {
        container_runtime: Arc::new(runtime.clone()),
        device_probe: Arc::new(probe.clone()),
        host_system: Arc::new({
            let host = if first_run {
                FakeHostSystem::desktop()
            } else {
                FakeHostSystem::prepared()
            };
            if let Some(f) = firewall {
                host.update(|facts| facts.firewall.active = Ok(vec![f]));
            }
            host
        }),
        model_source,
        model_sources: std::collections::BTreeMap::new(),
        // The real Footprint Estimator, as in the real service.
        // Never the real installer here: nothing may run pkexec.
        package_installer: Arc::new({
            let installer = FakePackageInstaller::new();
            installer.hold();
            let i = installer.clone();
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(Duration::from_secs(4)).await;
                    i.release();
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    i.hold();
                }
            });
            installer
        }),
        upstream_source: Some(Arc::new(dalinar::upstream_check::HttpUpstreamSource::new())),
        release_source: self_update_available.then(|| {
            let r = FakeReleases::new();
            r.publish("9.9.9-1");
            Arc::new(r) as Arc<dyn dalinar::self_update::source::ReleaseSource>
        }),
    };
    // State goes to a throwaway dir, never the user's real data dir.
    let data_dir = tempfile::tempdir().expect("temp data dir");
    let mut config = ServiceConfig::loopback(port);
    config.data_dir = data_dir.path().to_owned();
    if self_update_available {
        config.self_update = releases::configured();
    }
    // Ticket 15: `--update-available` pins 0.2.0 in the Catalog while 0.1.0 is
    // installed, so the Engines page shows the update indicator and the
    // one-click Update; the old image stays in the registry for rollback.
    let fake_manifest = if update_available {
        FAKE_ENGINE_MANIFEST.replace("version = \"0.1.0\"", "version = \"0.2.0\"")
    } else {
        FAKE_ENGINE_MANIFEST.to_string()
    };
    config
        .engine_manifests
        .push(ManifestFile::new("fake-engine.toml", fake_manifest));
    if update_available {
        let old = "localhost/dalinar-fake-engine:0.1.0-vulkan";
        runtime.publish(old, FakeImage::new(old, 300 * MIB));
        runtime.add_local(old, FakeImage::new(old, 300 * MIB));
        let image = runtime.published(old).expect("the kept image is published");
        let seeded = serde_json::json!({
            "installs": [{
                "engine_id": "fake-engine",
                "build_id": "vulkan",
                "version": "0.1.0",
                "image": old,
                "digest": image.digest,
                "image_id": image.id,
                "disk_bytes": image.size_bytes,
                "installed_at": 0u64,
                "active": true,
            }]
        });
        let dir = data_dir.path().join("installer");
        std::fs::create_dir_all(&dir).expect("installer dir");
        std::fs::write(
            dir.join("installs.json"),
            serde_json::to_vec_pretty(&seeded).expect("records serialize"),
        )
        .expect("seed the install record");
    }
    if broken_engine {
        let broken = FAKE_ENGINE_MANIFEST
            .replace("id = \"fake-engine\"", "id = \"broken-engine\"")
            .replace("name = \"Fake Engine\"", "name = \"Broken Engine\"")
            .replace("version = \"0.1.0\"", "version = \"latest\"");
        config
            .engine_manifests
            .push(ManifestFile::new("broken-engine.toml", broken));
    }
    if failing_pulls {
        runtime.fail_all_pulls(RuntimeError::failed("connection reset by peer"));
    }
    let service = Service::start(config, adapters).await.expect("bind");
    println!("dalinar-dev ({preset}) on http://{}", service.local_addr());
    if !first_run {
        let base = format!("http://{}", service.local_addr());
        let client = reqwest::Client::new();
        let root = serde_json::json!({ "path": data_dir.path().join("models") });
        let _ = client
            .put(format!("{base}/api/library/root"))
            .json(&root)
            .send()
            .await;
        let _ = client
            .post(format!("{base}/api/setup/complete"))
            .send()
            .await;
    }
    if ready_to_launch {
        let base = format!("http://{}", service.local_addr());
        tokio::spawn(async move {
            let client = reqwest::Client::new();
            let install = format!("{base}/api/engines/fake-engine/builds/vulkan/install");
            if !update_available {
                let _ = client.post(install).send().await;
            }
            let body = serde_json::json!({
                "repo_id": "ggml-org/gemma-4-E2B-it-GGUF",
                "file": "gemma-4-E2B-it-Q8_0.gguf",
            });
            let _ = client
                .post(format!("{base}/api/downloads"))
                .json(&body)
                .send()
                .await;
        });
    }

    if let Some(after) = crash_after {
        let runtime = runtime.clone();
        tokio::spawn(async move {
            let mut seen: std::collections::HashMap<String, tokio::time::Instant> =
                std::collections::HashMap::new();
            loop {
                tokio::time::sleep(Duration::from_millis(200)).await;
                let now = tokio::time::Instant::now();
                for c in runtime.running_containers() {
                    let since = *seen.entry(c.id.clone()).or_insert(now);
                    if now.duration_since(since) >= after {
                        runtime.emit_log(
                            &c.id,
                            dalinar::containers::LogSource::Stderr,
                            "ggml_vulkan: Device memory allocation of size 4294967296 failed.",
                        );
                        runtime.emit_log(
                            &c.id,
                            dalinar::containers::LogSource::Stderr,
                            "ggml_vulkan: vk::Device::allocateMemory: ErrorOutOfDeviceMemory",
                        );
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        runtime.crash(
                            &c.id,
                            dalinar::containers::ContainerExit {
                                code: 1,
                                oom_killed: false,
                            },
                        );
                    }
                }
            }
        });
    }

    if animate {
        tokio::spawn(async move {
            let mut step = 0u64;
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                step += 1;
                probe.update(|h| {
                    for (i, d) in h.devices.iter_mut().enumerate() {
                        let span = (d.vram_total_bytes / 2).max(1);
                        d.vram_used_bytes = (step * GIB / 2 + i as u64 * GIB) % span;
                    }
                });
            }
        });
    }
    service.wait().await;
}
