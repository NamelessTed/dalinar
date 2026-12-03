//! SPEC-C-17 (24): vLLM's launch defaults. `--max-num-seqs` is the Engine's
//! concurrency knob; a default of 1 would serialise every request, so the
//! manifest ships a default that serves several requests at once, and the
//! Footprint Estimate's `parallel_setting` multiplies the context cache by
//! the same number.

use dalinar_testkit::fakes::devices::{fake_host, rx9060xt};
use dalinar_testkit::fakes::model_source::{FakeModelSource, FakeRepo};
use dalinar_testkit::flows::{create_profile, download, install, start_instance};
use dalinar_testkit::{FakeContainerRuntime, FakeDeviceProbe, TestHarness};
use serde_json::{Value, json};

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

#[tokio::test]
async fn the_parallel_setting_defaults_to_serving_several_requests() {
    let svc = TestHarness::builder().model_source(source()).start().await;
    let detail: Value = svc.get_json("/api/engines/vllm").await;
    let parallel = detail["settings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == "parallel")
        .unwrap_or_else(|| panic!("vLLM offers its concurrency setting: {detail:#}"));
    let default = parallel["default"].as_i64().unwrap();
    assert!(
        default > 1,
        "one request at a time serialises the Engine: {parallel:#}"
    );
    assert_eq!(
        parallel["tier"], "basic",
        "concurrency is a first-class knob: {parallel:#}"
    );
}

/// EC-03: v0.34.0 ships the extensible KV cache on by default on ROCm and
/// upstream says "in most cases it's now best to not set
/// gpu_memory_utilization" (vLLM docs, `configuration/optimization.md`;
/// release v0.34.0, #56492). The Engine therefore decides: a default
/// launch sends no `--gpu-memory-utilization` at all, the estimate still
/// assumes the Engine's own 1.0, and only a value the user picked is sent.
#[tokio::test]
async fn gpu_memory_utilization_is_left_to_the_engine_by_default() {
    let rt = FakeContainerRuntime::new();
    let svc = TestHarness::builder()
        .model_source(source())
        .container_runtime(rt.clone())
        .device_probe(FakeDeviceProbe::new(fake_host(vec![rx9060xt(0)])))
        .start()
        .await;
    install(&svc, "vllm", "rocm").await;
    let model = download(&svc, REPO, FILE).await;

    // The editor is told the Engine decides it, and that its own choice is 1.0.
    let opts: Value = svc
        .post_json("/api/setting-options", &json!({ "engine_id": "vllm" }))
        .await;
    let util = opts["settings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == "gpu_memory_utilization")
        .unwrap_or_else(|| panic!("vLLM declares its memory-fraction setting: {opts:#}"));
    assert_eq!(util["engine_decides"], true, "the Engine decides: {util:#}");
    assert_eq!(util["default"], 1.0, "v0.34.0's own default: {util:#}");

    // A default Profile sends no flag, so the Engine's own choice stands.
    let p = create_profile(
        &svc,
        json!({
            "name": "default",
            "engine_id": "vllm",
            "build_id": "rocm",
            "model_id": model,
            "devices": [ST],
        }),
    )
    .await;
    start_instance(&svc, p["id"].as_str().unwrap()).await;
    let args = rt.running_containers()[0].spec.args.join(" ");
    assert!(
        !args.contains("--gpu-memory-utilization"),
        "upstream: in most cases it's now best to not set it: {args}"
    );

    // A value the user picked is sent, to leave headroom on a shared GPU.
    let p = create_profile(
        &svc,
        json!({
            "name": "shared-gpu",
            "engine_id": "vllm",
            "build_id": "rocm",
            "model_id": model,
            "devices": [ST],
            "settings": { "gpu_memory_utilization": 0.85 },
        }),
    )
    .await;
    start_instance(&svc, p["id"].as_str().unwrap()).await;
    let args = rt.running_containers()[1].spec.args.join(" ");
    assert!(
        args.contains("--gpu-memory-utilization 0.85"),
        "the user's value wins: {args}"
    );
}

/// EC-03: `--dtype` is missing from the old manifest. The Engine's own
/// default is `auto` (the Model's own dtype, usually bfloat16); explicit
/// values are passed through (vLLM docs, `cli/serve` v0.34.0).
#[tokio::test]
async fn the_dtype_defaults_to_auto_and_an_explicit_value_is_sent() {
    let rt = FakeContainerRuntime::new();
    let svc = TestHarness::builder()
        .model_source(source())
        .container_runtime(rt.clone())
        .device_probe(FakeDeviceProbe::new(fake_host(vec![rx9060xt(0)])))
        .start()
        .await;
    install(&svc, "vllm", "rocm").await;
    let model = download(&svc, REPO, FILE).await;

    let opts: Value = svc
        .post_json("/api/setting-options", &json!({ "engine_id": "vllm" }))
        .await;
    let dtype = opts["settings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == "dtype")
        .unwrap_or_else(|| panic!("vLLM declares its dtype setting: {opts:#}"));
    assert_eq!(dtype["default"], "auto", "the Model's own dtype: {dtype:#}");
    let values: Vec<_> = dtype["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["value"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        values,
        ["auto", "bfloat16", "float16", "float32"],
        "{dtype:#}"
    );

    let p = create_profile(
        &svc,
        json!({
            "name": "default",
            "engine_id": "vllm",
            "build_id": "rocm",
            "model_id": model,
            "devices": [ST],
        }),
    )
    .await;
    start_instance(&svc, p["id"].as_str().unwrap()).await;
    let args = rt.running_containers()[0].spec.args.join(" ");
    assert!(
        args.contains("--dtype auto"),
        "auto: the Model's own dtype: {args}"
    );

    let p = create_profile(
        &svc,
        json!({
            "name": "bf16",
            "engine_id": "vllm",
            "build_id": "rocm",
            "model_id": model,
            "devices": [ST],
            "settings": { "dtype": "bfloat16" },
        }),
    )
    .await;
    start_instance(&svc, p["id"].as_str().unwrap()).await;
    let args = rt.running_containers()[1].spec.args.join(" ");
    assert!(
        args.contains("--dtype bfloat16"),
        "the user's value is sent: {args}"
    );
}

/// EC-03: `--quantization` was missing from the old manifest. On AMD the
/// only in-tree quantizations that work are llm-compressor FP8 (W8A8) and
/// Quark — AWQ, GPTQ, bitsandbytes and Marlin are ❌ in vLLM's own
/// hardware matrix, so they are not options at all (GGUF stays excluded:
/// out-of-tree plugin only). `auto` means "let vLLM read the checkpoint's
/// own quantization_config" and sends no flag (vLLM's `--quantization`
/// rejects the literal `auto`: model_executor/layers/quantization.py).
#[tokio::test]
async fn only_the_amd_viable_quantizations_are_offered_and_the_engine_decides() {
    let rt = FakeContainerRuntime::new();
    let svc = TestHarness::builder()
        .model_source(source())
        .container_runtime(rt.clone())
        .device_probe(FakeDeviceProbe::new(fake_host(vec![rx9060xt(0)])))
        .start()
        .await;
    install(&svc, "vllm", "rocm").await;
    let model = download(&svc, REPO, FILE).await;

    let opts: Value = svc
        .post_json("/api/setting-options", &json!({ "engine_id": "vllm" }))
        .await;
    let quant = opts["settings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == "quantization")
        .unwrap_or_else(|| panic!("vLLM declares its quantization setting: {opts:#}"));
    assert_eq!(
        quant["engine_decides"], true,
        "the checkpoint's own quantization_config wins unless the user picks: {quant:#}"
    );
    let values: Vec<_> = quant["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["value"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        values,
        ["auto", "fp8", "quark"],
        "only the AMD-viable in-tree methods are offered: {quant:#}"
    );

    // Default: nothing sent, vLLM reads the checkpoint.
    let p = create_profile(
        &svc,
        json!({
            "name": "default",
            "engine_id": "vllm",
            "build_id": "rocm",
            "model_id": model,
            "devices": [ST],
        }),
    )
    .await;
    start_instance(&svc, p["id"].as_str().unwrap()).await;
    let args = rt.running_containers()[0].spec.args.join(" ");
    assert!(
        !args.contains("--quantization"),
        "vLLM reads the checkpoint's own config: {args}"
    );

    // A value the user picked is sent.
    let p = create_profile(
        &svc,
        json!({
            "name": "fp8",
            "engine_id": "vllm",
            "build_id": "rocm",
            "model_id": model,
            "devices": [ST],
            "settings": { "quantization": "fp8" },
        }),
    )
    .await;
    start_instance(&svc, p["id"].as_str().unwrap()).await;
    let args = rt.running_containers()[1].spec.args.join(" ");
    assert!(
        args.contains("--quantization fp8"),
        "llm-compressor FP8 W8A8, the AMD-viable in-tree path: {args}"
    );

    // Picking `auto` explicitly also sends nothing: `--quantization auto`
    // is rejected upstream.
    let p = create_profile(
        &svc,
        json!({
            "name": "auto",
            "engine_id": "vllm",
            "build_id": "rocm",
            "model_id": model,
            "devices": [ST],
            "settings": { "quantization": "auto" },
        }),
    )
    .await;
    start_instance(&svc, p["id"].as_str().unwrap()).await;
    let args = rt.running_containers()[2].spec.args.join(" ");
    assert!(
        !args.contains("--quantization"),
        "the auto option is a no-flag sentinel: {args}"
    );
}

/// EC-03: the scheduler knobs v0.34.0 ships. `--max-num-batched-tokens`
/// defaults to 2048 (vllm/config/scheduler.py; the bigger defaults are for
/// Hopper/MI300X), prefix caching and chunked prefill are on by default in
/// the v1 scheduler (docs/configuration/optimization.md) so the manifest
/// declares them and can turn them off. `--block-size` and `--seed` are
/// the Engine's choice: v0.34.0's default block size is 64 but ROCm paged
/// attention still uses 16 (#63231), and no seed means a random one, so
/// both are engine_decides and sent only when the user picks.
#[tokio::test]
async fn the_scheduler_knobs_follow_the_upstream_defaults() {
    let rt = FakeContainerRuntime::new();
    let svc = TestHarness::builder()
        .model_source(source())
        .container_runtime(rt.clone())
        .device_probe(FakeDeviceProbe::new(fake_host(vec![rx9060xt(0)])))
        .start()
        .await;
    install(&svc, "vllm", "rocm").await;
    let model = download(&svc, REPO, FILE).await;

    let opts: Value = svc
        .post_json("/api/setting-options", &json!({ "engine_id": "vllm" }))
        .await;
    let setting = |id: &str| {
        opts["settings"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["id"] == id)
            .unwrap_or_else(|| panic!("vLLM declares its `{id}` setting: {opts:#}"))
            .clone()
    };
    assert_eq!(setting("max_num_batched_tokens")["default"], 2048);
    assert_eq!(setting("block_size")["engine_decides"], true);
    assert_eq!(
        setting("block_size")["default"],
        16,
        "ROCm paged attention, #63231"
    );
    assert_eq!(setting("seed")["engine_decides"], true);
    assert_eq!(
        setting("enable_prefix_caching")["default"],
        true,
        "on by default in v1"
    );
    assert_eq!(
        setting("enable_chunked_prefill")["default"],
        true,
        "on by default in v1"
    );

    // Default: the 2048 batch budget, both toggles on, no block size, no seed.
    let p = create_profile(
        &svc,
        json!({
            "name": "default",
            "engine_id": "vllm",
            "build_id": "rocm",
            "model_id": model,
            "devices": [ST],
        }),
    )
    .await;
    start_instance(&svc, p["id"].as_str().unwrap()).await;
    let args = rt.running_containers()[0].spec.args.join(" ");
    assert!(args.contains("--max-num-batched-tokens 2048"), "{args}");
    assert!(args.contains("--enable-prefix-caching"), "{args}");
    assert!(args.contains("--enable-chunked-prefill"), "{args}");
    assert!(
        !args.contains("--block-size"),
        "the Engine picks (ROCm PA: 16): {args}"
    );
    assert!(
        !args.contains("--seed"),
        "the Engine picks (random): {args}"
    );

    // Everything explicit: 8k batch, block size 64, a fixed seed, and both
    // toggles off (their `--no-…` forms).
    let p = create_profile(
        &svc,
        json!({
            "name": "explicit",
            "engine_id": "vllm",
            "build_id": "rocm",
            "model_id": model,
            "devices": [ST],
            "settings": {
                "max_num_batched_tokens": 8192,
                "block_size": 64,
                "seed": 42,
                "enable_prefix_caching": false,
                "enable_chunked_prefill": false,
            },
        }),
    )
    .await;
    start_instance(&svc, p["id"].as_str().unwrap()).await;
    let args = rt.running_containers()[1].spec.args.join(" ");
    assert!(args.contains("--max-num-batched-tokens 8192"), "{args}");
    assert!(args.contains("--block-size 64"), "{args}");
    assert!(args.contains("--seed 42"), "{args}");
    assert!(args.contains("--no-enable-prefix-caching"), "{args}");
    assert!(!args.contains(" --enable-prefix-caching"), "{args}");
    assert!(args.contains("--no-enable-chunked-prefill"), "{args}");
    assert!(!args.contains(" --enable-chunked-prefill"), "{args}");
}

/// EC-03: the tool-calling flags vLLM's README headlines, missing from the
/// old manifest. `--enable-auto-tool-choice`/`--disable-auto-tool-choice`
/// (BooleanOptionalAction, default off), `--tool-call-parser` (one of the
/// parsers the pinned v0.34.0 registers; `None` = no flag, and vLLM
/// refuses to start with auto tool choice on but no parser:
/// `vllm/entrypoints/common/cli_args.py`), and
/// `--structured-outputs-config backend=…` (the unified structured
/// outputs config; `auto` is the Engine's default, so it sends no flag;
/// xgrammar/guidance are the maintained backends, lm-format-enforcer is
/// deprecated for removal in v0.35).
#[tokio::test]
async fn tool_use_flags_render_and_auto_tool_choice_requires_a_parser() {
    let rt = FakeContainerRuntime::new();
    let svc = TestHarness::builder()
        .model_source(source())
        .container_runtime(rt.clone())
        .device_probe(FakeDeviceProbe::new(fake_host(vec![rx9060xt(0)])))
        .start()
        .await;
    install(&svc, "vllm", "rocm").await;
    let model = download(&svc, REPO, FILE).await;

    let opts: Value = svc
        .post_json("/api/setting-options", &json!({ "engine_id": "vllm" }))
        .await;
    let setting = |id: &str| {
        opts["settings"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["id"] == id)
            .unwrap_or_else(|| panic!("vLLM declares its `{id}` setting: {opts:#}"))
            .clone()
    };
    assert_eq!(setting("enable_auto_tool_choice")["default"], false);
    let parser = setting("tool_call_parser");
    assert_eq!(parser["engine_decides"], true, "{parser:#}");
    let values: Vec<_> = parser["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["value"].as_str().unwrap().to_owned())
        .collect();
    for expected in [
        "hermes",
        "qwen3_coder",
        "pythonic",
        "mistral",
        "llama4_pythonic",
    ] {
        assert!(
            values.contains(&expected.to_owned()),
            "{expected} is registered in v0.34.0: {values:#?}"
        );
    }
    let backend = setting("structured_outputs_backend");
    assert_eq!(backend["engine_decides"], true, "{backend:#}");
    let backends: Vec<_> = backend["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["value"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(backends, ["auto", "xgrammar", "guidance"], "{backend:#}");

    // Default: auto tool choice off (its --disable-… form), no parser, no
    // structured-outputs flag.
    let p = create_profile(
        &svc,
        json!({
            "name": "default",
            "engine_id": "vllm",
            "build_id": "rocm",
            "model_id": model,
            "devices": [ST],
        }),
    )
    .await;
    start_instance(&svc, p["id"].as_str().unwrap()).await;
    let args = rt.running_containers()[0].spec.args.join(" ");
    assert!(args.contains("--disable-auto-tool-choice"), "{args}");
    assert!(!args.contains(" --enable-auto-tool-choice"), "{args}");
    assert!(!args.contains("--tool-call-parser"), "{args}");
    assert!(!args.contains("structured-outputs"), "{args}");

    // Auto tool choice on with the Hermes parser (the format Qwen3-Coder
    // checkpoints emit), and a pinned structured-outputs backend.
    let p = create_profile(
        &svc,
        json!({
            "name": "tools",
            "engine_id": "vllm",
            "build_id": "rocm",
            "model_id": model,
            "devices": [ST],
            "settings": {
                "enable_auto_tool_choice": true,
                "tool_call_parser": "hermes",
                "structured_outputs_backend": "xgrammar",
            },
        }),
    )
    .await;
    start_instance(&svc, p["id"].as_str().unwrap()).await;
    let args = rt.running_containers()[1].spec.args.join(" ");
    assert!(args.contains("--enable-auto-tool-choice"), "{args}");
    assert!(args.contains("--tool-call-parser hermes"), "{args}");
    assert!(
        args.contains("--structured-outputs-config backend=xgrammar"),
        "{args}"
    );

    // Auto tool choice on with no parser: vLLM refuses to start
    // ("--enable-auto-tool-choice requires --tool-call-parser"), so
    // saving is refused as a setting conflict.
    let resp = svc
        .post(
            "/api/launch-profiles",
            &json!({
                "name": "broken",
                "engine_id": "vllm",
                "build_id": "rocm",
                "model_id": model,
                "devices": [ST],
                "settings": { "enable_auto_tool_choice": true },
            }),
        )
        .await;
    let status = resp.status();
    let text = resp.text().await.unwrap();
    assert_eq!(status.as_u16(), 422, "the combination vLLM refuses: {text}");
    let err: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(err["error"]["code"], "setting_conflict", "{err:#}");
    assert!(
        err["error"]["message"]
            .as_str()
            .unwrap()
            .contains("requires --tool-call-parser"),
        "{err:#}"
    );
}

/// EC-03: the quantization-vs-dtype rejects (ticket 07's wording). A
/// quantized checkpoint's activations run in bfloat16 or float16 — Fp8
/// and Quark accept only those, and vLLM raises at startup otherwise
/// (`vllm/config/vllm.py`, `_get_quantization_config`). float32 is the
/// only offered dtype vLLM rejects, so each method × float32 is a
/// setting conflict; bfloat16/float16 stay savable.
#[tokio::test]
async fn a_quantized_dtype_conflict_is_refused_with_vllms_words() {
    let rt = FakeContainerRuntime::new();
    let svc = TestHarness::builder()
        .model_source(source())
        .container_runtime(rt.clone())
        .device_probe(FakeDeviceProbe::new(fake_host(vec![rx9060xt(0)])))
        .start()
        .await;
    install(&svc, "vllm", "rocm").await;
    let model = download(&svc, REPO, FILE).await;

    for method in ["fp8", "quark"] {
        // The editor greys the pair out with the Engine's own wording.
        let opts: Value = svc
            .post_json(
                "/api/setting-options",
                &json!({
                    "engine_id": "vllm",
                    "settings": { "quantization": method, "dtype": "float32" },
                }),
            )
            .await;
        let dtype = opts["settings"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["id"] == "dtype")
            .unwrap();
        let float32 = dtype["options"]
            .as_array()
            .unwrap()
            .iter()
            .find(|o| o["value"] == "float32")
            .unwrap_or_else(|| panic!("the float32 option: {dtype:#}"));
        assert!(
            float32["conflict"]
                .as_str()
                .unwrap()
                .contains("is not supported for quantization method"),
            "greyed out with the Engine's words: {float32:#}"
        );
        // The other options stay clean.
        let bf16 = dtype["options"]
            .as_array()
            .unwrap()
            .iter()
            .find(|o| o["value"] == "bfloat16")
            .unwrap();
        assert_eq!(bf16["conflict"], Value::Null, "{bf16:#}");

        // And saving is refused.
        let resp = svc
            .post(
                "/api/launch-profiles",
                &json!({
                    "name": "broken",
                    "engine_id": "vllm",
                    "build_id": "rocm",
                    "model_id": model,
                    "devices": [ST],
                    "settings": { "quantization": method, "dtype": "float32" },
                }),
            )
            .await;
        let status = resp.status();
        let text = resp.text().await.unwrap();
        assert_eq!(status.as_u16(), 422, "the combination vLLM refuses: {text}");
        let err: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(err["error"]["code"], "setting_conflict", "{err:#}");
        assert!(
            err["error"]["message"]
                .as_str()
                .unwrap()
                .contains("is not supported for quantization method"),
            "{err:#}"
        );
    }

    // bfloat16 with either method is a valid combination.
    for method in ["fp8", "quark"] {
        let p = create_profile(
            &svc,
            json!({
                "name": format!("{method} bf16"),
                "engine_id": "vllm",
                "build_id": "rocm",
                "model_id": model,
                "devices": [ST],
                "settings": { "quantization": method, "dtype": "bfloat16" },
            }),
        )
        .await;
        assert_eq!(p["settings"]["dtype"], "bfloat16", "{p:#}");
    }
}

#[tokio::test]
async fn a_default_profile_launches_with_that_concurrency() {
    let rt = FakeContainerRuntime::new();
    let svc = TestHarness::builder()
        .model_source(source())
        .container_runtime(rt.clone())
        .device_probe(FakeDeviceProbe::new(fake_host(vec![rx9060xt(0)])))
        .start()
        .await;
    install(&svc, "vllm", "rocm").await;
    let model = download(&svc, REPO, FILE).await;
    let p = create_profile(
        &svc,
        json!({
            "name": "default",
            "engine_id": "vllm",
            "build_id": "rocm",
            "model_id": model,
            "devices": [ST],
        }),
    )
    .await;
    start_instance(&svc, p["id"].as_str().unwrap()).await;
    let args = rt.running_containers()[0].spec.args.join(" ");
    assert!(
        args.contains("--max-num-seqs 8"),
        "the default profile serves several requests at once: {args}"
    );
}
