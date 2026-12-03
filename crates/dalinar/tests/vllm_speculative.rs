//! vLLM (24) Speculative Methods: `POST /api/speculative-options` lists
//! exactly the methods the pinned v0.34.0 ships, and the launcher renders
//! `--speculative-config` as one JSON argument (the manifest's `{{ }}`
//! escapes become literal braces).

use dalinar_testkit::fakes::devices::{fake_host, rx9060xt};
use dalinar_testkit::fakes::model_source::{FakeModelSource, FakeRepo};
use dalinar_testkit::flows::{create_profile, download, install, start_instance};
use dalinar_testkit::{FakeContainerRuntime, FakeDeviceProbe, TestHarness, TestHarnessBuilder};
use serde_json::json;

const ST: &str = "0000:03:00.0";
const REPO: &str = "dalinar-test/Qwen3.6-27B-Safetensors";
const FILE: &str = "model-00001-of-00002.safetensors";

fn source() -> FakeModelSource {
    FakeModelSource::new().with(
        FakeRepo::new(REPO)
            .architecture("qwen3")
            .file(FILE, vec![0u8; 4096]),
    )
}

fn builder() -> TestHarnessBuilder {
    TestHarness::builder()
        .model_source(source())
        .device_probe(FakeDeviceProbe::new(fake_host(vec![rx9060xt(0)])))
}

async fn setup(rt: FakeContainerRuntime) -> (TestHarness, String) {
    let svc = builder().container_runtime(rt).start().await;
    install(&svc, "vllm", "rocm").await;
    let model = download(&svc, REPO, FILE).await;
    (svc, model)
}

#[tokio::test]
async fn speculative_options_are_the_methods_the_pinned_version_ships() {
    let rt = FakeContainerRuntime::new();
    let (svc, model) = setup(rt).await;
    let opts: serde_json::Value = svc
        .post_json(
            "/api/speculative-options",
            &json!({ "engine_id": "vllm", "build_id": "rocm", "model_id": model }),
        )
        .await;
    let ids: Vec<_> = opts["methods"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].clone())
        .collect();
    assert_eq!(
        ids,
        vec![
            json!(null),
            json!("ngram"),
            json!("draft_model"),
            json!("eagle3"),
            json!("mtp"),
            json!("dflash"),
            json!("dspark")
        ],
        "Off first, then the v0.34.0 methods in manifest order: {opts:#}"
    );
    for m in opts["methods"].as_array().unwrap() {
        if m["id"] == json!(null) {
            assert_eq!(
                m["available"],
                json!(true),
                "Off is always available: {m:#}"
            );
        } else if m["id"] == json!("ngram") {
            assert_eq!(m["available"], json!(true), "{m:#}");
        } else {
            // Honest absence: Drafter Families and built-in MTP heads are
            // Model facts the safetensors Model can't prove.
            assert_eq!(m["available"], json!(false), "{m:#}");
            assert!(!m["reasons"].as_array().unwrap().is_empty(), "{m:#}");
        }
    }
}

#[tokio::test]
async fn ngram_speculative_config_renders_as_one_json_argument() {
    let rt = FakeContainerRuntime::new();
    let (svc, model) = setup(rt.clone()).await;
    let p = create_profile(
        &svc,
        json!({
            "name": "v",
            "engine_id": "vllm",
            "build_id": "rocm",
            "model_id": model,
            "devices": [ST],
            "context_length": 4096,
            "speculative_method": "ngram",
        }),
    )
    .await;
    start_instance(&svc, p["id"].as_str().unwrap()).await;
    let spec = &rt.running_containers()[0].spec;
    let args = spec.args.join(" ");
    assert!(
        args.contains(r#"--speculative-config {"method":"ngram","prompt_lookup_max":4}"#),
        "the JSON survives the {{ }} escapes: {args}"
    );
    assert!(
        args.contains("--max-model-len 4096"),
        "the context setting renders: {args}"
    );
    assert_eq!(
        spec.env.get("HIP_VISIBLE_DEVICES").map(String::as_str),
        Some("0"),
        "the Build env passes the chosen Device: {:#?}",
        spec.env
    );
    assert!(
        args.contains("/models/"),
        "the Model folder is the serve argument: {args}"
    );
}
