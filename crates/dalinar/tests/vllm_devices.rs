//! vLLM (24) on the Device picker: Tensor parallel is offered only on
//! identical Devices at the counts its Build allows, Pipeline parallel is
//! offered wherever enough Devices are chosen, and the integrated 610M is
//! not offered at all — the pinned image has no gfx1036 kernels.
//!
//! Two fake Hosts: 2x Radeon AI PRO R9700 (identical) and the desktop's
//! RX 9060 XT plus the integrated Radeon 610M.

use dalinar::devices::Device;
use dalinar_testkit::fakes::devices::{fake_host, r9700, radeon_610m, rx9060xt};
use dalinar_testkit::flows::tiny_source;
use dalinar_testkit::{FakeDeviceProbe, TestHarness, TestHarnessBuilder};
use serde_json::{Value, json};

const R9700_0: &str = "0000:03:00.0";
const R9700_1: &str = "0000:04:00.0";
const R9700_2: &str = "0000:05:00.0";
const RX9060XT: &str = "0000:03:00.0";
const IGPU: &str = "0000:6d:00.0";

fn harness(devices: Vec<Device>) -> TestHarnessBuilder {
    TestHarness::builder()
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

/// Criterion 2 on 2x R9700: Tensor parallel (2 identical Devices, a
/// allowed count) and Pipeline parallel are both offered, Tensor first.
#[tokio::test]
async fn tensor_parallel_is_offered_on_two_identical_rocm_gpus() {
    let svc = harness(vec![r9700(0), r9700(1)]).start().await;

    let o = options(
        &svc,
        json!({ "engine_id": "vllm", "build_id": "rocm", "devices": [R9700_0, R9700_1] }),
    )
    .await;
    assert_eq!(o["multiple_devices"]["supported"], true);
    assert_eq!(o["primary_device_id"], R9700_0);
    assert_eq!(
        split_modes(&o),
        [
            ("tensor".to_owned(), true, vec![]),
            ("pipeline".to_owned(), true, vec![]),
        ]
    );
    assert_eq!(o["split_mode"], "tensor", "the manifest's first valid one");
    assert_eq!(
        o["split_modes"][0]["uses_proportions"], false,
        "the split is the Device count, not proportions"
    );
}

/// Criterion 2 on the desktop (9060 XT + integrated 610M): Tensor parallel
/// is greyed out because the Devices differ, Pipeline parallel stays valid
/// (uneven splits are fine), and the 610M can't be chosen at all.
#[tokio::test]
async fn tensor_parallel_is_greyed_out_on_a_9060_xt_and_an_igpu() {
    let svc = harness(vec![rx9060xt(0), radeon_610m(0)]).start().await;

    let o = options(
        &svc,
        json!({ "engine_id": "vllm", "build_id": "rocm", "devices": [RX9060XT, IGPU] }),
    )
    .await;
    let modes = split_modes(&o);
    assert_eq!(
        modes[0],
        (
            "tensor".to_owned(),
            false,
            vec!["Needs identical Devices (AMD Radeon RX 9060 XT, AMD Radeon 610M)".to_owned()],
        )
    );
    assert_eq!(
        modes[1],
        ("pipeline".to_owned(), true, vec![]),
        "Pipeline parallel splits whole layers, so a small iGPU is allowed"
    );

    // Every Host Device is listed, with why it can't be chosen.
    let o = options(
        &svc,
        json!({ "engine_id": "vllm", "build_id": "rocm", "devices": [RX9060XT] }),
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

/// A Device count outside the Split Mode's allowed counts is greyed out
/// with the counts it needs.
#[tokio::test]
async fn tensor_parallel_needs_two_four_or_eight_devices() {
    let svc = harness(vec![r9700(0), r9700(1), r9700(2)]).start().await;

    let o = options(
        &svc,
        json!({ "engine_id": "vllm", "build_id": "rocm", "devices": [R9700_0, R9700_1, R9700_2] }),
    )
    .await;
    let modes = split_modes(&o);
    assert_eq!(
        modes[0],
        (
            "tensor".to_owned(),
            false,
            vec!["Needs 2, 4 or 8 Devices".to_owned()]
        )
    );
    assert_eq!(modes[1], ("pipeline".to_owned(), true, vec![]));
}

/// Criterion: TP>1/PP>1 on one GPU. vLLM's Split Modes never allow one
/// Device (Tensor: 2, 4 or 8; Pipeline: at least 2), so on a single
/// Device the picker offers no Split Mode, a Profile is stored without
/// one, and the rendered launch carries neither `--tensor-parallel-size`
/// nor `--pipeline-parallel-size` — vLLM can't be asked to split across
/// one GPU. Where a Split Mode *is* expressible but invalid (3 Devices,
/// Tensor wants 2/4/8), the API refuses with `split_mode_unavailable`.
#[tokio::test]
async fn a_split_mode_on_one_device_is_refused() {
    use dalinar_testkit::FakeContainerRuntime;
    use dalinar_testkit::fakes::model_source::{FakeModelSource, FakeRepo};
    use dalinar_testkit::flows::{create_profile, download, install, start_instance};
    let rt = FakeContainerRuntime::new();
    let source = || {
        FakeModelSource::new().with(
            FakeRepo::new("dalinar-test/Tiny-Safetensors")
                .architecture("qwen3")
                .file("model.safetensors", vec![1u8; 256])
                .file("config.json", "{}"),
        )
    };

    // One Device: no Split Mode in the picker; a forced one is stored
    // without, and the launch splits nothing.
    let svc = TestHarness::builder()
        .model_source(source())
        .container_runtime(rt.clone())
        .device_probe(FakeDeviceProbe::new(fake_host(vec![r9700(0)])))
        .start()
        .await;
    install(&svc, "vllm", "rocm").await;
    let model = download(&svc, "dalinar-test/Tiny-Safetensors", "model.safetensors").await;
    let o = options(
        &svc,
        json!({ "engine_id": "vllm", "build_id": "rocm", "devices": [R9700_0] }),
    )
    .await;
    assert_eq!(o["split_modes"], json!([]), "{o:#}");
    let p = create_profile(
        &svc,
        json!({
            "name": "one",
            "engine_id": "vllm",
            "build_id": "rocm",
            "model_id": model,
            "devices": [R9700_0],
            "split_mode": "tensor",
        }),
    )
    .await;
    assert_eq!(p["split_mode"], Value::Null, "one Device: no split: {p:#}");
    start_instance(&svc, p["id"].as_str().unwrap()).await;
    let args = rt.running_containers()[0].spec.args.join(" ");
    assert!(!args.contains("--tensor-parallel-size"), "{args}");
    assert!(!args.contains("--pipeline-parallel-size"), "{args}");

    // Three Devices: Tensor is expressible but 3 is not one of its counts,
    // so saving is refused with the Mode's own reason.
    let svc = TestHarness::builder()
        .model_source(source())
        .device_probe(FakeDeviceProbe::new(fake_host(vec![
            r9700(0),
            r9700(1),
            r9700(2),
        ])))
        .start()
        .await;
    install(&svc, "vllm", "rocm").await;
    let model = download(&svc, "dalinar-test/Tiny-Safetensors", "model.safetensors").await;
    let resp = svc
        .post(
            "/api/launch-profiles",
            &json!({
                "name": "three",
                "engine_id": "vllm",
                "build_id": "rocm",
                "model_id": model,
                "devices": [R9700_0, R9700_1, R9700_2],
                "split_mode": "tensor",
            }),
        )
        .await;
    let status = resp.status().as_u16();
    let err: Value = resp.json().await.unwrap();
    assert_eq!(status, 422, "tensor on 3 Devices was saved: {err}");
    assert_eq!(err["error"]["code"], "split_mode_unavailable", "{err}");
    assert!(
        err["error"]["message"]
            .as_str()
            .unwrap()
            .contains("Needs 2, 4 or 8 Devices"),
        "{err}"
    );
}

/// SPEC-C-4: tensor and pipeline parallel run one PyTorch process per
/// Device, which share tensors through `/dev/shm`; Podman's default 64 MB
/// breaks RCCL. vLLM's container gets the large `/dev/shm` and the
/// unconfined seccomp of AMD's own `docker run` line, and the Engine is
/// told the split.
#[tokio::test]
async fn a_vllm_instance_gets_shared_memory_for_its_parallel_workers() {
    use dalinar_testkit::FakeContainerRuntime;
    use dalinar_testkit::fakes::model_source::{FakeModelSource, FakeRepo};
    use dalinar_testkit::flows::{create_profile, download, install, start_instance, wait_state};
    let rt = FakeContainerRuntime::new();
    let svc = TestHarness::builder()
        .model_source(
            FakeModelSource::new().with(
                FakeRepo::new("dalinar-test/Tiny-Safetensors")
                    .architecture("qwen3")
                    .file("model.safetensors", vec![1u8; 256])
                    .file("config.json", "{}"),
            ),
        )
        .device_probe(FakeDeviceProbe::new(fake_host(vec![r9700(0), r9700(1)])))
        .container_runtime(rt.clone())
        .start()
        .await;
    install(&svc, "vllm", "rocm").await;
    let model = download(&svc, "dalinar-test/Tiny-Safetensors", "model.safetensors").await;
    let p = create_profile(
        &svc,
        json!({
            "engine_id": "vllm", "build_id": "rocm", "model_id": model,
            "devices": [R9700_0, R9700_1], "split_mode": "tensor", "context_length": 4096,
        }),
    )
    .await;
    let mut events = svc.events().await;
    let i = start_instance(&svc, p["id"].as_str().unwrap()).await;
    wait_state(&mut events, i["id"].as_str().unwrap(), "ready").await;
    let spec = rt.containers().last().unwrap().spec.clone();
    assert_eq!(
        spec.options.shm_size_bytes,
        Some(8 * 1024 * 1024 * 1024),
        "{spec:#?}"
    );
    assert!(spec.options.unconfined_seccomp, "{spec:#?}");
    let at = spec
        .args
        .iter()
        .position(|a| a == "--tensor-parallel-size")
        .unwrap();
    assert_eq!(spec.args[at + 1], "2");
}
