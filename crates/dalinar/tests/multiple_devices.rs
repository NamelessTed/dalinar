//! Multiple Devices (10) through the control API: choosing one or several
//! Devices in priority order (the first is the Primary Device), the Split
//! Modes an Engine allows for that set of Devices, split proportions, the
//! per-Device Footprint Estimate, and what the Engine container receives.
//!
//! Two fake Hosts: 2x Radeon AI PRO R9700 (identical) and the desktop's
//! RX 9060 XT plus the integrated Radeon 610M. Expected numbers are worked by
//! hand from the fake Engine's manifest (`fake-engine.toml`).

use std::path::PathBuf;

use dalinar::containers::GpuDevice;
use dalinar::devices::Device;
use dalinar_testkit::fakes::container_runtime::FakeContainer;
use dalinar_testkit::fakes::devices::{GIB, MIB, fake_host, r9700, radeon_610m, rx9060xt};
use dalinar_testkit::fakes::engines::fake_engine_with;
use dalinar_testkit::flows::{
    TINY_FILE, TINY_REPO, create_profile, download, install, start_instance, tiny_source,
    wait_state,
};
use dalinar_testkit::{FakeContainerRuntime, FakeDeviceProbe, TestHarness, TestHarnessBuilder};
use serde_json::{Value, json};

const R9700_0: &str = "0000:03:00.0";
const R9700_1: &str = "0000:04:00.0";
const RX9060XT: &str = "0000:03:00.0";
const IGPU: &str = "0000:6d:00.0";

fn two_r9700() -> Vec<Device> {
    vec![r9700(0), r9700(1)]
}

fn desktop() -> Vec<Device> {
    vec![rx9060xt(0), radeon_610m(0)]
}

fn harness(devices: Vec<Device>) -> TestHarnessBuilder {
    TestHarness::builder()
        .fake_engine()
        .model_source(tiny_source())
        .device_probe(FakeDeviceProbe::new(fake_host(devices)))
}

async fn options(svc: &TestHarness, body: Value) -> Value {
    let resp = svc.post("/api/device-options", &body).await;
    let status = resp.status();
    let text = resp.text().await.unwrap();
    assert_eq!(status.as_u16(), 200, "device options for {body}: {text}");
    serde_json::from_str(&text).unwrap()
}

/// `(id, available, reasons)` of every Split Mode offered.
fn split_modes(o: &Value) -> Vec<(String, bool, Vec<String>)> {
    o["split_modes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| {
            (
                m["id"].as_str().unwrap().to_owned(),
                m["available"].as_bool().unwrap(),
                m["reasons"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|r| r.as_str().unwrap().to_owned())
                    .collect(),
            )
        })
        .collect()
}

/// Criterion 3 on 2x R9700: both Split Modes are valid on the ROCm Build
/// (tensor parallel wants 2/4/8 identical Devices and the ROCm Build); on
/// the Vulkan Build tensor parallel is greyed out with the reason.
#[tokio::test]
async fn two_identical_r9700s_allow_every_split_mode_their_build_has() {
    let svc = harness(two_r9700()).start().await;
    let o = options(
        &svc,
        json!({ "engine_id": "fake-engine", "build_id": "rocm", "devices": [R9700_0, R9700_1] }),
    )
    .await;
    assert_eq!(o["multiple_devices"]["supported"], true);
    assert_eq!(o["primary_device_id"], R9700_0);
    assert_eq!(
        split_modes(&o),
        [
            ("layer".to_owned(), true, vec![]),
            ("tensor".to_owned(), true, vec![]),
        ]
    );
    assert_eq!(o["split_mode"], "layer", "the manifest's first valid one");

    let o = options(
        &svc,
        json!({ "engine_id": "fake-engine", "build_id": "vulkan", "devices": [R9700_1, R9700_0] }),
    )
    .await;
    assert_eq!(o["primary_device_id"], R9700_1, "the first chosen leads");
    let modes = split_modes(&o);
    assert_eq!(modes[0], ("layer".to_owned(), true, vec![]));
    assert_eq!(modes[1].0, "tensor");
    assert!(!modes[1].1, "greyed out on the Vulkan Build");
    assert_eq!(modes[1].2, ["Only for the ROCm Build"]);
}

/// The bundled llama.cpp manifest on 2x R9700: layer, row and tensor are
/// all offered on the ROCm Build; on the Vulkan Build the deprecated row
/// split (ROCm only) is greyed out with its reason.
#[tokio::test]
async fn llama_cpp_offers_tensor_split_on_the_same_two_gpus() {
    let svc = TestHarness::builder()
        .device_probe(FakeDeviceProbe::new(fake_host(two_r9700())))
        .start()
        .await;

    let o = options(
        &svc,
        json!({ "engine_id": "llama-cpp", "build_id": "rocm", "devices": [R9700_0, R9700_1] }),
    )
    .await;
    assert_eq!(
        split_modes(&o),
        [
            ("layer".to_owned(), true, vec![]),
            ("row".to_owned(), true, vec![]),
            ("tensor".to_owned(), true, vec![]),
        ]
    );
    assert_eq!(o["split_mode"], "layer", "the manifest's first valid one");

    let o = options(
        &svc,
        json!({ "engine_id": "llama-cpp", "build_id": "vulkan", "devices": [R9700_0, R9700_1] }),
    )
    .await;
    let modes = split_modes(&o);
    assert_eq!(modes[0], ("layer".to_owned(), true, vec![]));
    assert_eq!(modes[1].0, "row");
    assert!(!modes[1].1, "row is ROCm only");
    assert_eq!(modes[1].2, ["Only for the ROCm Build"]);
    assert_eq!(modes[2], ("tensor".to_owned(), true, vec![]));
}

/// Criterion 3 on the desktop (9060 XT + integrated 610M): tensor parallel
/// is greyed out because the Devices differ, and the ROCm Build can't even
/// choose the 610M.
#[tokio::test]
async fn a_discrete_and_an_integrated_gpu_offer_only_layer_split() {
    let svc = harness(desktop()).start().await;

    let o = options(
        &svc,
        json!({ "engine_id": "fake-engine", "build_id": "vulkan", "devices": [RX9060XT, IGPU] }),
    )
    .await;
    let modes = split_modes(&o);
    assert_eq!(modes[0], ("layer".to_owned(), true, vec![]));
    assert_eq!(
        modes[1],
        (
            "tensor".to_owned(),
            false,
            vec![
                "Only for the ROCm Build".to_owned(),
                "Needs identical Devices (AMD Radeon RX 9060 XT, AMD Radeon 610M)".to_owned(),
            ]
        )
    );

    // Every Host Device is listed, with why it can't be chosen.
    let o = options(
        &svc,
        json!({ "engine_id": "fake-engine", "build_id": "rocm", "devices": [RX9060XT] }),
    )
    .await;
    let devices = o["devices"].as_array().unwrap();
    assert_eq!(devices.len(), 2);
    assert_eq!(devices[0]["device_id"], RX9060XT);
    assert_eq!(devices[0]["selectable"], true);
    assert_eq!(devices[1]["device_id"], IGPU);
    assert_eq!(devices[1]["selectable"], false);
    assert!(
        devices[1]["reason"].as_str().unwrap().contains("gfx1036"),
        "{o:#}"
    );
    // One Device: no Split Mode to choose.
    assert_eq!(o["split_modes"], json!([]));
    assert_eq!(o["split_mode"], Value::Null);
}

/// Criterion 3: a Device count outside the Split Mode's allowed counts is
/// greyed out with the counts it needs.
#[tokio::test]
async fn tensor_parallel_needs_two_four_or_eight_devices() {
    let svc = harness(vec![r9700(0), r9700(1), r9700(2)]).start().await;
    let o = options(
        &svc,
        json!({
            "engine_id": "fake-engine",
            "build_id": "rocm",
            "devices": [R9700_0, R9700_1, "0000:05:00.0"],
        }),
    )
    .await;
    assert_eq!(
        split_modes(&o)[1],
        (
            "tensor".to_owned(),
            false,
            vec!["Needs 2, 4 or 8 Devices".to_owned()]
        )
    );
}

/// A service with the fake Engine's Vulkan (and, when the Host can run it,
/// ROCm) Build installed and the tiny Model in the Library.
async fn ready(b: TestHarnessBuilder, rocm: bool) -> (TestHarness, String) {
    let svc = b.start().await;
    install(&svc, "fake-engine", "vulkan").await;
    if rocm {
        install(&svc, "fake-engine", "rocm").await;
    }
    let model = download(&svc, TINY_REPO, TINY_FILE).await;
    (svc, model)
}

fn profile(model: &str, build: &str, devices: &[&str]) -> Value {
    json!({
        "engine_id": "fake-engine",
        "build_id": build,
        "model_id": model,
        "devices": devices,
        "context_length": 4096,
    })
}

async fn refused(svc: &TestHarness, body: Value) -> Value {
    let resp = svc.post("/api/launch-profiles", &body).await;
    let status = resp.status().as_u16();
    let err: Value = resp.json().await.unwrap();
    assert_eq!(status, 422, "{body} was saved: {err}");
    err["error"].clone()
}

/// The fake Engine with `[multi_device]` saying it runs on one Device.
fn one_device_engine() -> dalinar::catalog::ManifestFile {
    fake_engine_with(|m| {
        let start = m.find("[multi_device]").unwrap();
        let end = m.find("[designed_offload]").unwrap();
        format!(
            "{}[multi_device]\nsupported = false\n\n{}",
            &m[..start],
            &m[end..]
        )
    })
}

/// Criteria 1 and 2: several Devices are saved in the order chosen (the
/// first is the Primary Device), with the Engine's first valid Split Mode
/// when none is named.
#[tokio::test]
async fn several_devices_are_saved_in_priority_order_with_a_split_mode() {
    let (svc, model) = ready(harness(desktop()), false).await;

    let p = create_profile(&svc, profile(&model, "vulkan", &[IGPU, RX9060XT])).await;
    assert_eq!(p["devices"], json!([IGPU, RX9060XT]), "the order is kept");
    assert_eq!(p["split_mode"], "layer");
    assert_eq!(p["split_percentages"], json!([]), "split by free VRAM");

    let mut b = profile(&model, "vulkan", &[RX9060XT, IGPU]);
    b["split_mode"] = json!("layer");
    b["split_percentages"] = json!([80, 20]);
    let p = create_profile(&svc, b).await;
    assert_eq!(p["split_percentages"], json!([80, 20]));

    // Back to one Device: nothing left to split.
    let resp = svc
        .put(
            &format!("/api/launch-profiles/{}", p["id"].as_str().unwrap()),
            &json!({ "devices": [IGPU] }),
        )
        .await;
    assert_eq!(resp.status(), 200);
    let edited: Value = resp.json().await.unwrap();
    assert_eq!(edited["devices"], json!([IGPU]));
    assert_eq!(edited["split_mode"], Value::Null);
    assert_eq!(edited["split_percentages"], json!([]));
}

/// Criterion 1: an Engine that runs on one Device refuses several, and the
/// editor is told why before it offers multi-select.
#[tokio::test]
async fn several_devices_are_refused_with_a_reason_when_the_engine_runs_on_one() {
    let (svc, model) = ready(
        harness(desktop()).engine_manifest(one_device_engine()),
        false,
    )
    .await;

    let o = options(
        &svc,
        json!({ "engine_id": "fake-engine", "build_id": "vulkan", "devices": [RX9060XT] }),
    )
    .await;
    assert_eq!(o["multiple_devices"]["supported"], false);
    assert_eq!(
        o["multiple_devices"]["reason"],
        "Fake Engine runs an Instance on one Device"
    );

    let err = refused(&svc, profile(&model, "vulkan", &[RX9060XT, IGPU])).await;
    assert_eq!(err["code"], "multiple_devices_unsupported");
    assert_eq!(err["message"], "Fake Engine runs an Instance on one Device");
    create_profile(&svc, profile(&model, "vulkan", &[RX9060XT])).await;
}

/// Criterion 3 on save: a Split Mode the set of Devices can't use is refused
/// with its reasons, and so are percentages that don't add up.
#[tokio::test]
async fn an_unusable_split_mode_or_bad_percentages_are_refused() {
    let (svc, model) = ready(harness(two_r9700()), true).await;

    let mut b = profile(&model, "vulkan", &[R9700_0, R9700_1]);
    b["split_mode"] = json!("tensor");
    let err = refused(&svc, b).await;
    assert_eq!(err["code"], "split_mode_unavailable");
    assert!(
        err["message"]
            .as_str()
            .unwrap()
            .contains("Only for the ROCm Build"),
        "{err}"
    );
    // The same on the ROCm Build is fine: two identical R9700s.
    let mut b = profile(&model, "rocm", &[R9700_0, R9700_1]);
    b["split_mode"] = json!("tensor");
    let p = create_profile(&svc, b).await;
    assert_eq!(p["split_mode"], "tensor");

    for (percentages, why) in [
        (json!([70, 20]), "add up to 90"),
        (json!([100]), "one percentage per Device"),
        (json!([100, 0]), "at least 1"),
    ] {
        let mut b = profile(&model, "vulkan", &[R9700_0, R9700_1]);
        b["split_percentages"] = percentages.clone();
        let err = refused(&svc, b).await;
        assert_eq!(err["code"], "invalid_split_percentages", "{percentages}");
        assert!(
            err["message"].as_str().unwrap().contains(why),
            "{percentages}: {err}"
        );
    }

    let err = refused(&svc, profile(&model, "vulkan", &[R9700_0, R9700_0])).await;
    assert_eq!(err["code"], "duplicate_device");
    let mut b = profile(&model, "vulkan", &[R9700_0, R9700_1]);
    b["split_mode"] = json!("diagonal");
    assert_eq!(refused(&svc, b).await["code"], "split_mode_not_found");
}

/// Start `profile_id` and wait until it serves; returns the Instance and
/// the container the fake runtime started for it.
async fn start_ready(
    svc: &TestHarness,
    rt: &FakeContainerRuntime,
    profile_id: &str,
) -> (Value, FakeContainer) {
    let mut events = svc.events().await;
    let i = start_instance(svc, profile_id).await;
    let id = i["id"].as_str().unwrap().to_owned();
    let ready = wait_state(&mut events, &id, "ready").await;
    let c = rt
        .containers()
        .into_iter()
        .find(|c| c.spec.labels.get("dalinar.instance") == Some(&id))
        .expect("a container for the Instance");
    (ready, c)
}

fn gpu(id: &str, minor: u32) -> GpuDevice {
    GpuDevice {
        id: id.into(),
        render_node: PathBuf::from(format!("/dev/dri/renderD{minor}")),
        render_minor: Some(minor),
        unique_id: None,
    }
}

/// The arguments after the settings: what the Split Mode added.
fn split_args(c: &FakeContainer) -> Vec<String> {
    let at = c.spec.args.iter().position(|a| a == "--split");
    at.map(|i| c.spec.args[i..].to_vec()).unwrap_or_default()
}

/// Criteria 2, 4 and 7 on the desktop: the container gets exactly the
/// chosen Devices' render nodes, in the Profile's order; the Engine is told
/// which of the Devices it sees is the Primary (inside the container the
/// discrete GPU always comes first) and the split by free VRAM, Primary
/// first.
#[tokio::test]
async fn the_engine_gets_exactly_the_chosen_devices_primary_first() {
    let rt = FakeContainerRuntime::new();
    let (svc, model) = ready(harness(desktop()).container_runtime(rt.clone()), false).await;

    // The 610M as the Primary Device, the 9060 XT second.
    let p = create_profile(&svc, profile(&model, "vulkan", &[IGPU, RX9060XT])).await;
    let (instance, c) = start_ready(&svc, &rt, p["id"].as_str().unwrap()).await;
    assert_eq!(
        c.spec.gpu.devices,
        [gpu(IGPU, 129), gpu(RX9060XT, 128)],
        "exactly the chosen Devices, Primary first"
    );
    // Free VRAM: 610M 512 - 16 = 496 MiB, 9060 XT 16384 - 1900 = 14484 MiB:
    // 3.3 % and 96.7 %.
    assert_eq!(
        split_args(&c),
        [
            "--split",
            "layer",
            "--devices",
            "fake1,fake0",
            "--proportions",
            "3,97"
        ]
    );
    // Inside the container the 9060 XT is Device 0 and the 610M Device 1,
    // so the Engine is told 1,0: by name for the split (the Build's
    // `device_name`) and as indices in its environment.
    assert_eq!(c.spec.env["FAKE_ENGINE_DEVICES"], "1,0");
    assert_eq!(instance["devices"], json!([IGPU, RX9060XT]));
    assert_eq!(instance["split_mode"], "layer");
    assert_eq!(instance["split_percentages"], json!([3, 97]));

    // The user's own percentages, the 9060 XT leading.
    let mut b = profile(&model, "vulkan", &[RX9060XT, IGPU]);
    b["name"] = json!("by hand");
    b["split_percentages"] = json!([80, 20]);
    let p = create_profile(&svc, b).await;
    let (_, c) = start_ready(&svc, &rt, p["id"].as_str().unwrap()).await;
    assert_eq!(c.spec.gpu.devices, [gpu(RX9060XT, 128), gpu(IGPU, 129)]);
    assert_eq!(
        split_args(&c),
        [
            "--split",
            "layer",
            "--devices",
            "fake0,fake1",
            "--proportions",
            "80,20"
        ]
    );
    assert_eq!(c.spec.env["FAKE_ENGINE_DEVICES"], "0,1");
}

/// Criterion 7 on 2x R9700: tensor parallel splits evenly (no proportions)
/// and the second card can lead.
#[tokio::test]
async fn tensor_parallel_on_two_r9700s_passes_both_cards_and_no_proportions() {
    let rt = FakeContainerRuntime::new();
    let (svc, model) = ready(harness(two_r9700()).container_runtime(rt.clone()), true).await;
    let mut b = profile(&model, "rocm", &[R9700_1, R9700_0]);
    b["split_mode"] = json!("tensor");
    let p = create_profile(&svc, b).await;

    let (instance, c) = start_ready(&svc, &rt, p["id"].as_str().unwrap()).await;
    assert_eq!(c.spec.gpu.devices, [gpu(R9700_1, 129), gpu(R9700_0, 128)]);
    assert_eq!(split_args(&c), ["--split", "tensor"]);
    // ROCm sees the cards in the order the container's
    // `ROCR_VISIBLE_DEVICES` lists them, the Profile's (40): the second
    // card is ROCm's Device 0.
    assert_eq!(c.spec.env["FAKE_ENGINE_DEVICES"], "0,1");
    assert_eq!(instance["split_percentages"], json!([50, 50]));
}

/// A ROCm Build's Devices are numbered in the Profile's order inside the
/// container (the adapter lists them so in `ROCR_VISIBLE_DEVICES`, 40),
/// not discrete-first-then-PCI as Vulkan numbers its render nodes.
#[tokio::test]
async fn a_rocm_build_names_its_devices_in_the_profile_order() {
    let rt = FakeContainerRuntime::new();
    let (svc, model) = ready(harness(two_r9700()).container_runtime(rt.clone()), true).await;
    let mut b = profile(&model, "rocm", &[R9700_1, R9700_0]);
    b["split_mode"] = json!("layer");
    b["split_percentages"] = json!([70, 30]);
    let p = create_profile(&svc, b).await;
    let (_, c) = start_ready(&svc, &rt, p["id"].as_str().unwrap()).await;
    assert_eq!(c.spec.gpu.devices, [gpu(R9700_1, 129), gpu(R9700_0, 128)]);
    assert_eq!(
        split_args(&c),
        [
            "--split",
            "layer",
            "--devices",
            "fake0,fake1",
            "--proportions",
            "70,30"
        ]
    );
    assert_eq!(c.spec.env["FAKE_ENGINE_DEVICES"], "0,1");
}

/// A single Device: no Split Mode arguments, and the Engine's only Device.
#[tokio::test]
async fn one_device_gets_no_split_arguments() {
    let rt = FakeContainerRuntime::new();
    let (svc, model) = ready(harness(desktop()).container_runtime(rt.clone()), false).await;
    let p = create_profile(&svc, profile(&model, "vulkan", &[IGPU])).await;
    let (instance, c) = start_ready(&svc, &rt, p["id"].as_str().unwrap()).await;
    assert_eq!(c.spec.gpu.devices, [gpu(IGPU, 129)]);
    assert_eq!(split_args(&c), Vec::<String>::new());
    assert_eq!(c.spec.env["FAKE_ENGINE_DEVICES"], "0");
    assert_eq!(instance["split_mode"], Value::Null);
}

async fn estimate(svc: &TestHarness, draft: Value) -> Value {
    let resp = svc.post("/api/footprint-estimates", &draft).await;
    let status = resp.status();
    let text = resp.text().await.unwrap();
    assert_eq!(status.as_u16(), 200, "estimating {draft}: {text}");
    serde_json::from_str(&text).unwrap()
}

async fn model_bytes(svc: &TestHarness) -> u64 {
    let library: Value = svc.get_json("/api/library").await;
    library["families"][0]["models"][0]["size_bytes"]
        .as_u64()
        .unwrap()
}

fn codes(e: &Value) -> Vec<(String, Option<String>)> {
    e["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| {
            (
                w["code"].as_str().unwrap().to_owned(),
                w["device_id"].as_str().map(str::to_owned),
            )
        })
        .collect()
}

/// The fake Engine's footprint at 4096 tokens: 256 MiB of context cache in
/// all, and per Device a 64 MiB compute buffer and 256 MiB of overhead.
const CACHE: u64 = 256 * MIB;
const PER_DEVICE: u64 = 64 * MIB + 256 * MIB;

/// Criteria 4 and 5: the default split follows each Device's free VRAM
/// (24 GiB and 16 GiB free: 60 % and 40 %), the user's percentages replace
/// it, and each Device's estimate holds its share of the weights and the
/// context cache plus its own compute buffer and overhead.
#[tokio::test]
async fn the_estimate_is_per_device_and_follows_the_split() {
    let devices = vec![
        Device {
            vram_used_bytes: 8 * GIB,
            ..r9700(0)
        },
        Device {
            vram_used_bytes: 16 * GIB,
            ..r9700(1)
        },
    ];
    let (svc, model) = ready(harness(devices), true).await;
    let weights = model_bytes(&svc).await;

    let e = estimate(&svc, profile(&model, "vulkan", &[R9700_0, R9700_1])).await;
    assert_eq!(e["split_mode"], "layer");
    let d = e["devices"].as_array().unwrap();
    assert_eq!(d[0]["device_id"], R9700_0, "Primary Device first");
    assert_eq!(d[0]["split_percent"], 60);
    assert_eq!(d[1]["split_percent"], 40);
    let cache: Vec<u64> = d
        .iter()
        .map(|x| x["context_cache_bytes"].as_u64().unwrap())
        .collect();
    assert_eq!(cache[0] + cache[1], CACHE);
    assert!(cache[0].abs_diff(CACHE * 6 / 10) <= 1, "{cache:?}");
    let w: Vec<u64> = d
        .iter()
        .map(|x| x["weights_bytes"].as_u64().unwrap())
        .collect();
    assert_eq!(w[0] + w[1], weights, "every weight placed once");
    for x in d {
        assert_eq!(x["compute_buffer_bytes"], 64 * MIB);
        assert_eq!(x["overhead_bytes"], 256 * MIB);
    }
    assert_eq!(e["vram_bytes"], weights + CACHE + 2 * PER_DEVICE);

    // 75 % / 25 % by hand, the second card leading this time.
    let mut b = profile(&model, "vulkan", &[R9700_1, R9700_0]);
    b["split_percentages"] = json!([75, 25]);
    let e = estimate(&svc, b).await;
    let d = e["devices"].as_array().unwrap();
    assert_eq!(d[0]["device_id"], R9700_1);
    assert_eq!(d[0]["split_percent"], 75);
    assert_eq!(d[0]["context_cache_bytes"], 192 * MIB);
    assert_eq!(d[1]["context_cache_bytes"], 64 * MIB);
    assert!(
        d[1]["weights_bytes"]
            .as_u64()
            .unwrap()
            .abs_diff(weights / 4)
            <= 1
    );

    // Tensor parallel splits evenly, whatever is free.
    let mut b = profile(&model, "rocm", &[R9700_0, R9700_1]);
    b["split_mode"] = json!("tensor");
    let e = estimate(&svc, b).await;
    assert_eq!(e["devices"][0]["split_percent"], 50);
    assert_eq!(e["devices"][0]["context_cache_bytes"], 128 * MIB);
    assert_eq!(e["devices"][1]["context_cache_bytes"], 128 * MIB);
}

/// Criterion 5: a Split Mode that keeps the context cache on the Primary
/// Device (`context_cache = "primary"`) puts all of it there.
#[tokio::test]
async fn a_split_mode_can_keep_the_whole_context_cache_on_the_primary_device() {
    let engine = fake_engine_with(|m| {
        m.replace(
            "name = \"Layer split\"\n",
            "name = \"Layer split\"\ncontext_cache = \"primary\"\n",
        )
    });
    let (svc, model) = ready(harness(two_r9700()).engine_manifest(engine), false).await;
    let mut b = profile(&model, "vulkan", &[R9700_1, R9700_0]);
    b["split_percentages"] = json!([50, 50]);
    let e = estimate(&svc, b).await;
    assert_eq!(e["devices"][0]["context_cache_bytes"], CACHE);
    assert_eq!(e["devices"][1]["context_cache_bytes"], 0);
}

/// Criterion 5 with the warning rules: only the Device whose share doesn't
/// fit is warned about, and an integrated Device's share counts against
/// system RAM.
#[tokio::test]
async fn each_device_is_held_against_its_own_free_memory() {
    let nearly_full = Device {
        vram_used_bytes: 32 * GIB - 100 * MIB,
        ..r9700(1)
    };
    let (svc, model) = ready(harness(vec![r9700(0), nearly_full]), false).await;
    let mut b = profile(&model, "vulkan", &[R9700_0, R9700_1]);
    b["split_percentages"] = json!([50, 50]);
    let e = estimate(&svc, b).await;
    assert_eq!(
        codes(&e),
        [("vram_exceeds_free".to_owned(), Some(R9700_1.to_owned()))]
    );

    let (svc, model) = ready(harness(desktop()), false).await;
    let e = estimate(&svc, profile(&model, "vulkan", &[RX9060XT, IGPU])).await;
    let d = e["devices"].as_array().unwrap();
    assert_eq!(d[0]["split_percent"], 97);
    assert_eq!(d[1]["split_percent"], 3);
    assert_eq!(d[0]["counts_against"], "vram");
    assert_eq!(d[1]["counts_against"], "system_ram");
    assert_eq!(e["ram"]["integrated_devices_bytes"], d[1]["vram_bytes"]);
}

/// Criterion 6: an Instance already on a Device doesn't stop another from
/// starting there, and the estimate shows it. An Instance still loading
/// across both R9700s is expected to take its own share on each of them.
#[tokio::test]
async fn a_device_shared_with_another_instance_is_allowed_and_in_the_estimate() {
    let rt = FakeContainerRuntime::new();
    let (svc, model) = ready(harness(two_r9700()).container_runtime(rt.clone()), false).await;
    let weights = model_bytes(&svc).await;

    // A: split 50/50 over both cards, held while loading.
    let mut a = profile(&model, "vulkan", &[R9700_0, R9700_1]);
    a["name"] = json!("split");
    a["split_percentages"] = json!([50, 50]);
    let a = create_profile(&svc, a).await;
    rt.hold_loading();
    let a_instance = start_instance(&svc, a["id"].as_str().unwrap()).await;
    assert_eq!(a_instance["state"], "starting");

    // B, on the second card alone.
    let mut b = profile(&model, "vulkan", &[R9700_1]);
    b["name"] = json!("alone");
    let e = estimate(&svc, b.clone()).await;
    let d = &e["devices"][0];
    let shared = d["shared_with"].as_array().unwrap();
    assert_eq!(shared.len(), 1);
    assert_eq!(shared[0]["launch_profile_id"], a["id"]);
    assert_eq!(shared[0]["state"], "starting");
    // A's half of the weights and of the 256 MiB cache, plus its own
    // compute buffer and overhead on this card.
    let expected = weights / 2 + 128 * MIB + PER_DEVICE;
    assert!(
        d["reserved_bytes"].as_u64().unwrap().abs_diff(expected) <= 1,
        "{d:#}"
    );
    assert_eq!(
        d["free_bytes"],
        32 * GIB - 300 * MIB - d["reserved_bytes"].as_u64().unwrap()
    );

    // Starting B there is allowed.
    let b = create_profile(&svc, b).await;
    let b_instance = start_instance(&svc, b["id"].as_str().unwrap()).await;
    assert_eq!(b_instance["state"], "starting");
    rt.finish_loading();
    let mut events = svc.events().await;
    wait_state(&mut events, a_instance["id"].as_str().unwrap(), "ready").await;
    let mut events = svc.events().await;
    wait_state(&mut events, b_instance["id"].as_str().unwrap(), "ready").await;
}

/// A Build's `env` may name the Devices' container indices, and nothing the
/// launch doesn't know: an unknown placeholder makes the Engine unavailable.
#[tokio::test]
async fn a_build_env_with_an_unknown_placeholder_is_a_manifest_problem() {
    let engine = fake_engine_with(|m| {
        m.replacen(
            "FAKE_ENGINE_DEVICES = \"{device_indices}\"",
            "FAKE_ENGINE_DEVICES = \"{device_ids}\"",
            1,
        )
    });
    let svc = harness(desktop()).engine_manifest(engine).start().await;
    let e: Value = svc.get_json("/api/engines/fake-engine").await;
    assert_eq!(e["available"], false);
    let problems: Vec<&str> = e["problems"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["path"].as_str().unwrap())
        .collect();
    assert_eq!(problems, ["builds.vulkan.env.FAKE_ENGINE_DEVICES"]);
}

/// A Split Mode naming the Devices (`{device_names}`) needs every Build it
/// applies to to say how the Engine names a Device (`device_name`).
#[tokio::test]
async fn naming_devices_in_a_split_mode_needs_a_device_name_on_the_build() {
    let engine = fake_engine_with(|m| m.replacen("device_name = \"fake{index}\"\n", "", 1));
    let svc = harness(desktop()).engine_manifest(engine).start().await;
    let e: Value = svc.get_json("/api/engines/fake-engine").await;
    assert_eq!(e["available"], false);
    let problems: Vec<&str> = e["problems"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["path"].as_str().unwrap())
        .collect();
    assert_eq!(problems, ["builds.vulkan.device_name"]);
}
