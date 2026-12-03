//! Strata (25) as the review found it (round 1): the Instance runs the Model
//! the Launch Profile chose, its container gets what upstream's own
//! `podman run` line uses, and speculative decoding Off means off.

use dalinar_testkit::fakes::container_runtime::FakeContainer;
use dalinar_testkit::fakes::devices::{fake_host, r9700, rx9060xt};
use dalinar_testkit::fakes::gguf::gguf;
use dalinar_testkit::flows::{create_profile, download, install, start_instance, wait_state};
use dalinar_testkit::{
    FakeContainerRuntime, FakeDeviceProbe, FakeModelSource, FakeRepo, TestHarness,
};
use serde_json::{Value, json};

const GPU: &str = "0000:03:00.0";
const QWEN36_REPO: &str = "unsloth/Qwen3.6-35B-A3B-MTP-GGUF";
const QWEN36_FILE: &str = "Qwen3.6-35B-A3B-UD-Q4_K_XL.gguf";
const SWIFT_REPO: &str = "ukisai/Swift-1.5-Qwen3.8-Flash-Next-GSQ-RCO-GGUF";
const SWIFT_FILE: &str = "Swift-Qwen3.8-Flash-Next-GSQ-RCO-IQ2_XS.gguf";
const LLAMA_REPO: &str = "dalinar-test/Llama-GGUF";
const LLAMA_FILE: &str = "llama-Q4_K_M.gguf";

fn source() -> FakeModelSource {
    FakeModelSource::new()
        .with(
            FakeRepo::new(QWEN36_REPO)
                .base_model("Qwen/Qwen3.6-35B-A3B")
                .gguf(
                    QWEN36_FILE,
                    gguf("qwen35moe")
                        .u32("qwen35moe.block_count", 41)
                        .u32("qwen35moe.nextn_predict_layers", 1)
                        .file_type(15)
                        .filler(4_000),
                ),
        )
        .with(
            FakeRepo::new(SWIFT_REPO)
                .base_model("ukisai/Swift-1.5-Qwen3.8-Flash-Next")
                .gguf(SWIFT_FILE, gguf("qwen4exp").file_type(20).filler(4_000)),
        )
        .with(
            FakeRepo::new(LLAMA_REPO)
                .base_model("dalinar-test/Llama")
                .gguf(LLAMA_FILE, gguf("llama").file_type(15).filler(4_000)),
        )
}

struct Strata {
    svc: TestHarness,
    rt: FakeContainerRuntime,
}

async fn strata() -> Strata {
    let rt = FakeContainerRuntime::new();
    let svc = TestHarness::builder()
        .model_source(source())
        .container_runtime(rt.clone())
        .device_probe(FakeDeviceProbe::new(fake_host(vec![rx9060xt(0)])))
        .start()
        .await;
    install(&svc, "strata", "rocm").await;
    Strata { svc, rt }
}

impl Strata {
    /// Start a Profile for `model` and return its container.
    async fn launch(&self, model: &str, extra: Value) -> FakeContainer {
        let mut body = json!({
            "engine_id": "strata", "build_id": "rocm", "model_id": model,
            "devices": [GPU], "context_length": 32768,
        });
        body.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let p = create_profile(&self.svc, body).await;
        let mut events = self.svc.events().await;
        let i = start_instance(&self.svc, p["id"].as_str().unwrap()).await;
        let id = i["id"].as_str().unwrap().to_owned();
        wait_state(&mut events, &id, "ready").await;
        self.rt
            .containers()
            .into_iter()
            .rfind(|c| c.spec.labels.get("dalinar.instance") == Some(&id))
            .unwrap()
    }
}

fn values_of<'a>(args: &'a [String], flag: &str) -> Vec<&'a str> {
    args.windows(2)
        .filter(|w| w[0] == flag)
        .map(|w| w[1].as_str())
        .collect()
}

/// SPEC-C-7: with speculative decoding Off, Strata is told `--drafting
/// off` (it drafts on its own otherwise), and choosing MTP says so once.
#[tokio::test]
async fn speculative_decoding_off_turns_strata_drafting_off() {
    let s = strata().await;
    let model = download(&s.svc, QWEN36_REPO, QWEN36_FILE).await;
    let off = s.launch(&model, json!({ "name": "off" })).await;
    assert_eq!(
        values_of(&off.spec.args, "--drafting"),
        ["off"],
        "{:?}",
        off.spec.args
    );

    let mtp = s
        .launch(
            &model,
            json!({ "name": "mtp", "speculative_method": "mtp" }),
        )
        .await;
    assert_eq!(
        values_of(&mtp.spec.args, "--drafting"),
        ["mtp"],
        "{:?}",
        mtp.spec.args
    );
}

/// SPEC-C-5: the Instance runs the Model the Profile chose: only that
/// Model's folder is passed (not the whole Library), and Strata's family
/// and size come from the Model (its Family or architecture, its
/// quantization) unless the user picked them. A Model of an architecture
/// Strata doesn't run is refused, not offered.
#[tokio::test]
async fn strata_runs_the_model_the_profile_chose() {
    let s = strata().await;
    let qwen36 = download(&s.svc, QWEN36_REPO, QWEN36_FILE).await;
    let swift = download(&s.svc, SWIFT_REPO, SWIFT_FILE).await;
    let llama = download(&s.svc, LLAMA_REPO, LLAMA_FILE).await;
    let lib: Value = s.svc.get_json("/api/library").await;
    let path_of = |id: &str| {
        lib["families"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|f| f["models"].as_array().unwrap())
            .find(|m| m["id"] == id)
            .unwrap()["path"]
            .as_str()
            .unwrap()
            .to_owned()
    };

    let c = s.launch(&qwen36, json!({ "name": "qwen36" })).await;
    let args = &c.spec.args;
    assert_eq!(
        values_of(args, "--model-path"),
        [format!("/models/{}", path_of(&qwen36))]
    );
    assert_eq!(values_of(args, "--family"), ["qwen36"], "{args:?}");
    assert_eq!(values_of(args, "--model"), ["UD-Q4_K_XL"], "{args:?}");

    let c = s.launch(&swift, json!({ "name": "swift" })).await;
    assert_eq!(
        values_of(&c.spec.args, "--family"),
        ["swift"],
        "{:?}",
        c.spec.args
    );
    assert_eq!(
        values_of(&c.spec.args, "--model"),
        ["IQ2_XS"],
        "{:?}",
        c.spec.args
    );

    // What the user picks wins.
    let c = s
        .launch(
            &qwen36,
            json!({ "name": "picked", "settings": { "model_size": "Q8_0" } }),
        )
        .await;
    assert_eq!(values_of(&c.spec.args, "--model"), ["Q8_0"]);

    let resp = s
        .svc
        .post(
            "/api/launch-profiles",
            &json!({
                "engine_id": "strata", "build_id": "rocm", "model_id": llama,
                "devices": [GPU], "context_length": 32768,
            }),
        )
        .await;
    assert_eq!(resp.status().as_u16(), 422);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["code"], "model_incompatible", "{body:#}");
}

/// SPEC-C-6: the container gets what upstream's own `podman run` uses
/// (research/strata.md "Launch"): an init process (the image's tini is
/// replaced with `strata launch`), unlimited memlock for the pinned expert
/// arena, a 2 GiB /dev/shm, 120 s to drain on stop, and `/data` kept per
/// Engine so the MTP layer, packs and drafters aren't fetched on every
/// start. Strata always wants an API key, so Dalinar gives each Instance
/// one and sends it with every request it makes to it.
#[tokio::test]
async fn strata_gets_upstreams_container_options_state_and_an_api_key() {
    let s = strata().await;
    let model = download(&s.svc, QWEN36_REPO, QWEN36_FILE).await;
    let c = s.launch(&model, json!({ "name": "qwen36" })).await;
    let o = &c.spec.options;
    assert!(o.init, "{o:?}");
    assert!(o.unlimited_memlock, "{o:?}");
    assert_eq!(o.stop_grace, Some(std::time::Duration::from_secs(120)));
    assert_eq!(o.shm_size_bytes, Some(2 << 30));
    let data = c
        .spec
        .mounts
        .iter()
        .find(|m| m.container_path == "/data")
        .unwrap_or_else(|| panic!("no /data mount: {:#?}", c.spec.mounts));
    assert!(!data.read_only);
    assert!(data.host_path.starts_with(s.svc.data_dir()), "{data:?}");
    assert!(data.host_path.is_dir());

    let key = c
        .spec
        .env
        .get("STRATA_API_KEY")
        .expect("an API key in the environment")
        .clone();
    assert!(key.len() >= 32);
    assert_eq!(values_of(&c.spec.args, "--api-key-env"), ["STRATA_API_KEY"]);
    let resp = s
        .svc
        .post(
            "/v1/chat/completions",
            &json!({ "model": "qwen36", "messages": [{ "role": "user", "content": "hi" }] }),
        )
        .await;
    assert_eq!(resp.status().as_u16(), 200);
    let sent = s.rt.engine_requests();
    let chat = sent
        .iter()
        .rfind(|r| r.route == "POST /v1/chat/completions")
        .unwrap();
    assert_eq!(
        chat.authorization.as_deref(),
        Some(format!("Bearer {key}").as_str())
    );
}

/// SPEC-C-10: rootless Podman can't give a container more locked memory
/// than the service's own hard limit, and it doesn't fail either: it quietly
/// caps the Engine at systemd's 8 MiB default (checked on the Host with
/// `prlimit --memlock=8388608 podman run --ulimit memlock=-1:-1 …`, which
/// runs with `ulimit -l` = 8192). An Engine that needs it unlimited is
/// refused up front instead, saying what lifts the cap.
#[tokio::test]
async fn an_engine_that_needs_unlimited_locked_memory_is_refused_under_a_cap() {
    let s = strata().await;
    s.rt.set_locked_memory_limit(Some(8 * 1024 * 1024));
    let model = download(&s.svc, QWEN36_REPO, QWEN36_FILE).await;
    let p = create_profile(
        &s.svc,
        json!({
            "engine_id": "strata", "build_id": "rocm", "model_id": model,
            "devices": [GPU], "context_length": 32768,
        }),
    )
    .await;
    let resp = s
        .svc
        .post("/api/instances", &json!({ "launch_profile_id": p["id"] }))
        .await;
    assert_eq!(resp.status().as_u16(), 409);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["code"], "memlock_limited", "{body:#}");
    let msg = body["error"]["message"].as_str().unwrap();
    assert!(msg.contains("8 MiB"), "{msg}");
    assert!(msg.contains("LimitMEMLOCK=infinity"), "{msg}");
    assert!(s.rt.containers().is_empty(), "no container was created");
}

/// SPEC-C-18 (story 51): Strata names the Models its catalog runs as
/// Paired Models, with the Support Level research found on AMD: the Qwen3.6
/// sizes are supported, Inkling-2-Mini is beta (README offers it for rx9070,
/// the reference docs don't list it as public yet).
#[tokio::test]
async fn strata_pairs_its_catalog_models_with_their_support_levels() {
    let svc = TestHarness::start().await;
    let detail: Value = svc.get_json("/api/engines/strata").await;
    let paired = detail["paired_models"].as_array().unwrap();
    let level = |id: &str| {
        paired
            .iter()
            .find(|p| p["id"] == id)
            .unwrap_or_else(|| panic!("no `{id}` in {paired:#?}"))["support_level"]
            .clone()
    };
    for id in [
        "qwen3.6-35b-a3b-ud-q4-k-xl",
        "qwen3.6-35b-a3b-ud-q6-k-xl",
        "qwen3.6-35b-a3b-q8-0",
    ] {
        assert_eq!(level(id), "supported", "{id}");
    }
    for id in ["inkling-2-mini-ud-q4-k-xl", "inkling-2-mini-ud-q8-k-xl"] {
        assert_eq!(level(id), "beta", "{id}");
    }
    assert_eq!(detail["available"], true, "{:#}", detail["problems"]);
}

/// ec-04: the Build re-pins to upstream v0.2.22 (published 2026-11-25,
/// engine 0.1.69): the tag's digest, re-probed read-only on ghcr.io on
/// 2026-11-27 (the registry's Docker-Content-Digest for the tag, the sum
/// of the image's nine compressed layers), not the 0.2.21 pin.
#[tokio::test]
async fn the_bundled_strata_build_pins_upstreams_v0_2_22_image() {
    let d = strata().await;
    let list: Value = d.svc.get_json("/api/engines").await;
    let build = list["engines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["id"] == "strata")
        .unwrap()
        .clone()["builds"][0]
        .clone();
    assert_eq!(build["version"], "0.2.22");
    assert_eq!(
        build["source"]["image"],
        "ghcr.io/niko1221/strata:0.2.22-rocm-gfx120x"
    );
    assert_eq!(
        build["source"]["digest"],
        "sha256:091093e311d7fceb39fe93df3a7db3741b2d2cc6999d71a685441280437be18b"
    );
    assert_eq!(build["source"]["download_bytes"], 977758431);
}

/// ec-04: the Box's best settings (research/strata.md "Best settings",
/// cited per value): context up to 512K (`strata launch` offers 8K–512K,
/// TERMINAL_LAUNCH.md, v0.2.22), vision left to Strata (its own default:
/// on when the Model can read pictures; "on" is the CPU reader under 24 GB
/// cards, zero VRAM — cmd.py --vision, v0.2.22), and the resident budget
/// the upstream rule gives this 64 GB Host: RAM minus 17 GB = 47 GiB
/// (setup_config.py: "pinned within RAM less 17 GB").
#[tokio::test]
async fn the_box_receives_upstreams_best_settings_defaults() {
    let d = strata().await;
    let detail: Value = d.svc.get_json("/api/engines/strata").await;
    let setting = |id: &str| -> Value {
        detail["settings"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["id"] == id)
            .unwrap()
            .clone()
    };
    assert_eq!(setting("context_length")["max"], 524288);
    assert_eq!(setting("vision")["default"], "on");
    assert_eq!(setting("vision")["engine_decides"], true);
    assert_eq!(setting("resident_budget")["default"], 47);

    let swift = download(&d.svc, SWIFT_REPO, SWIFT_FILE).await;
    // 512K is accepted and reaches the engine; a plain launch sends no
    // --vision and no --set (the engine's own plan applies).
    let c = d
        .launch(
            &swift,
            json!({ "name": "half-mega", "context_length": 524288 }),
        )
        .await;
    let args = &c.spec.args;
    assert_eq!(values_of(args, "--context"), ["524288"], "{args:?}");
    assert!(values_of(args, "--vision").is_empty(), "{args:?}");
    assert!(values_of(args, "--set").is_empty(), "{args:?}");
    // A picked vision value is sent.
    let c = d
        .launch(
            &swift,
            json!({ "name": "vision-cpu", "settings": { "vision": "cpu" } }),
        )
        .await;
    assert_eq!(values_of(&c.spec.args, "--vision"), ["cpu"]);
}

/// ec-04: Multi-Device (research/strata.md "Multi-GPU", docs/MULTI_GPU.md,
/// v0.2.22): the container sees exactly the Profile's Devices, so the
/// engine's own `auto` rule places the layers across them (every
/// placement tried, proportional to free VRAM), each Device keeping the
/// context cache of its layers — the Split Mode's default. `--backend
/// auto` (its default: pick the backend for the card) is declared on
/// every launch. `--gpu`/`--gpu-roles` (one card per role) are not
/// renderable: Split Mode args carry no per-Device values.
#[tokio::test]
async fn strata_splits_across_the_profile_devices() {
    let rt = FakeContainerRuntime::new();
    let svc = TestHarness::builder()
        .model_source(source())
        .container_runtime(rt.clone())
        .device_probe(FakeDeviceProbe::new(fake_host(vec![rx9060xt(0), r9700(1)])))
        .start()
        .await;
    install(&svc, "strata", "rocm").await;
    let swift = download(&svc, SWIFT_REPO, SWIFT_FILE).await;

    // The editor is offered the Split Mode for the two Devices.
    let resp = svc
        .post(
            "/api/device-options",
            &json!({ "engine_id": "strata", "build_id": "rocm", "devices": [GPU, "0000:04:00.0"] }),
        )
        .await;
    assert_eq!(resp.status().as_u16(), 200);
    let o: Value = resp.json().await.unwrap();
    assert_eq!(o["multiple_devices"]["supported"], true);
    let modes = o["split_modes"].as_array().unwrap();
    assert_eq!(modes.len(), 1, "{o:#}");
    assert_eq!(modes[0]["id"], "layer-split");
    assert_eq!(modes[0]["available"], true);
    assert_eq!(o["split_mode"], "layer-split", "its first valid one");

    // A two-Device Profile: the engine is told to split, and the
    // container gets both Devices' render nodes.
    let p = create_profile(
        &svc,
        json!({
            "engine_id": "strata", "build_id": "rocm", "model_id": swift,
            "devices": [GPU, "0000:04:00.0"], "context_length": 32768,
            "split_mode": "layer-split",
        }),
    )
    .await;
    assert_eq!(p["devices"], json!([GPU, "0000:04:00.0"]));
    let mut events = svc.events().await;
    let i = start_instance(&svc, p["id"].as_str().unwrap()).await;
    let id = i["id"].as_str().unwrap().to_owned();
    wait_state(&mut events, &id, "ready").await;
    let c = rt
        .containers()
        .into_iter()
        .rfind(|c| c.spec.labels.get("dalinar.instance") == Some(&id))
        .unwrap();
    let args = &c.spec.args;
    assert_eq!(values_of(args, "--split-engine"), ["auto"], "{args:?}");
    assert_eq!(values_of(args, "--backend"), ["auto"], "{args:?}");
    assert_eq!(c.spec.gpu.devices.len(), 2);

    // One Device: nothing to split; `--backend auto` stays.
    let s = strata().await;
    let model = download(&s.svc, SWIFT_REPO, SWIFT_FILE).await;
    let c = s.launch(&model, json!({ "name": "one" })).await;
    let args = &c.spec.args;
    assert!(values_of(args, "--split-engine").is_empty(), "{args:?}");
    assert_eq!(values_of(args, "--backend"), ["auto"], "{args:?}");
}
