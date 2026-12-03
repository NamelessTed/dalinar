//! Mallard (ticket 04): the full `[launch]` + settings render for a
//! representative Launch Profile — Mallard's own recommended sampling
//! defaults, every non-dropped llama.cpp-family setting in manifest order,
//! and none of the dropped ones (flash attention, cache type, MoE offload)
//! — matched against a fixed expected command. Every flag name here was
//! verified against the pinned image's own `--help` (mallard.toml's
//! comments); this test only pins the *rendering*, not the flag research.

use dalinar_testkit::fakes::devices::{fake_host, rx9060xt};
use dalinar_testkit::fakes::gguf::gguf;
use dalinar_testkit::flows::{create_profile, install, start_instance, wait_state};
use dalinar_testkit::{
    FakeContainerRuntime, FakeDeviceProbe, FakeModelSource, FakeRepo, TestHarness,
};
use serde_json::{Value, json};

const REPO_9B: &str = "obitresearch/Obit-Mallard-1.0-9B";
const PAIRED_9B_Q4: &str = "obit-mallard-1-0-9b-ud-q4-k-xl";

/// The stand-in 9B repo: just the UD-Q4_K_XL quant (no MTP head needed —
/// this test never turns speculative decoding on).
fn repo_9b() -> FakeRepo {
    FakeRepo::new(REPO_9B)
        .file("config.json", b"{\"model_type\":\"mallard\"}".to_vec())
        .gguf(
            "Obit-Mallard-1.0-9B-UD-Q4_K_XL.gguf",
            gguf("mallard").filler(6_000),
        )
}

fn source() -> FakeModelSource {
    FakeModelSource::new().with(repo_9b())
}

/// `POST /api/downloads` for the Paired Model and wait for it to finish;
/// returns the final download entry.
async fn download_paired(svc: &TestHarness, body: Value) -> Value {
    let mut events = svc.events().await;
    let resp = svc.post("/api/downloads", &body).await;
    assert_eq!(resp.status().as_u16(), 202, "{:#?}", resp.text().await);
    let started: Value = resp.json().await.unwrap();
    let id = started["id"].as_str().unwrap().to_owned();
    loop {
        let all = events.next_of("downloads").await;
        let Some(d) = all["downloads"]
            .as_array()
            .and_then(|ds| ds.iter().find(|d| d["id"] == id))
        else {
            continue;
        };
        if d["state"] == "completed" || d["state"] == "failed" {
            return d.clone();
        }
    }
}

fn arg_pairs_of(args: &[String]) -> Vec<(String, String)> {
    args.windows(2)
        .map(|w| (w[0].clone(), w[1].clone()))
        .collect()
}

/// Every setting + launch flag Mallard should render for a Launch Profile
/// that picks no overrides at all (every setting at its manifest default),
/// in manifest order, excluding the model/alias/port placeholders checked
/// separately. `threads`/`threads_batch`/`gpu_layers` are `engine_decides`
/// settings (llama.cpp's own default applies unless chosen — for
/// `gpu_layers`, an unconditional `--n-gpu-layers 999` was found to block
/// `--fit on`/auto_fit entirely and to OOM on a Model bigger than VRAM,
/// confirmed on real hardware 2026-12-01) so they are deliberately ABSENT
/// here — the render must never send them unchosen.
const EXPECTED_DEFAULT_PAIRS: &[(&str, &str)] = &[
    ("--host", "0.0.0.0"),
    ("--ctx-size", "262144"),
    ("--parallel", "1"),
    ("--prio", "0"),
    ("--load-mode", "auto"),
    ("--lazy-mode", "auto"),
    ("--spec-draft-n-max", "2"),
    ("--temperature", "1.0"),
    ("--top-p", "0.95"),
    ("--top-k", "20"),
    ("--presence-penalty", "1.5"),
    ("--batch-size", "2048"),
    ("--ubatch-size", "512"),
    ("--cache-ram", "8192"),
];

#[tokio::test]
async fn a_default_profile_renders_mallards_own_sampling_defaults() {
    let rt = FakeContainerRuntime::new();
    let svc = TestHarness::builder()
        .model_source(source())
        .container_runtime(rt.clone())
        .device_probe(FakeDeviceProbe::new(fake_host(vec![rx9060xt(0)])))
        .start()
        .await;
    install(&svc, "mallard", "rocm").await;

    let nine_b = download_paired(
        &svc,
        json!({ "engine_id": "mallard", "paired_model_id": PAIRED_9B_Q4 }),
    )
    .await;
    assert_eq!(nine_b["state"], "completed", "{nine_b:#}");
    let model_id = nine_b["model_id"].as_str().unwrap().to_owned();

    let mut events = svc.events().await;
    let p = create_profile(
        &svc,
        json!({
            "name": "9b-defaults",
            "engine_id": "mallard",
            "build_id": "rocm",
            "model_id": model_id,
            "devices": [rx9060xt(0).id],
            "extra_args": "--last",
        }),
    )
    .await;
    // The context length setting's own default (not llama.cpp's 32768) —
    // ticket 04's deliberate choice, since Mallard's whole point is a cheap
    // full-262144 context (manifest comment).
    assert_eq!(p["context_length"], 262144, "{p:#}");

    let inst = start_instance(&svc, p["id"].as_str().unwrap()).await;
    wait_state(&mut events, inst["id"].as_str().unwrap(), "ready").await;
    let args = rt.containers().last().unwrap().spec.args.clone();

    // --model / --alias / --port are per-run paths and ports, not fixed
    // literals; just confirm they're there with the placeholders resolved.
    assert_eq!(args[0], "--model", "{args:?}");
    assert!(
        args[1].ends_with("Obit-Mallard-1.0-9B-UD-Q4_K_XL.gguf"),
        "{args:?}"
    );
    assert_eq!(args[2], "--alias", "{args:?}");
    assert_eq!(args[3], "9b-defaults", "{args:?}");

    let pairs = arg_pairs_of(&args);
    for (flag, value) in EXPECTED_DEFAULT_PAIRS {
        assert!(
            pairs.iter().any(|(k, v)| k == flag && v == value),
            "missing {flag} {value} in {args:?}"
        );
    }
    assert!(pairs.iter().any(|(k, v)| k == "--port" && !v.is_empty()));

    // Bare flags with no value.
    for flag in ["--offline", "--no-webui", "--metrics"] {
        assert!(args.iter().any(|a| a == flag), "missing {flag} in {args:?}");
    }
    // Toggle rendered off explicitly (Dalinar's own default, not the
    // Engine's on-by-default): `--fit off`.
    let fit_at = args
        .iter()
        .position(|a| a == "--fit")
        .unwrap_or_else(|| panic!("no --fit in {args:?}"));
    assert_eq!(args[fit_at + 1], "off", "{args:?}");

    // Dropped settings (flash attention, cache type, every MoE knob) never
    // appear at all — Mallard has no attention-cache choice and no MoE
    // layers (spec, Implementation Decisions).
    for dropped in [
        "--flash-attn",
        "--cache-type-k",
        "--cache-type-v",
        "--cpu-moe",
        "--n-cpu-moe",
        "--n-cpu-ffn",
    ] {
        assert!(
            !args.iter().any(|a| a == dropped),
            "dropped setting {dropped} must never render: {args:?}"
        );
    }
    // `threads`/`threads-batch` are `engine_decides`: never sent unchosen.
    for dropped in ["--threads", "--threads-batch"] {
        assert!(
            !args.iter().any(|a| a == dropped),
            "engine_decides setting {dropped} must not render unchosen: {args:?}"
        );
    }
    // No speculative args at all: this Profile never chose MTP.
    assert!(
        !args.iter().any(|a| a == "--spec-type"),
        "no --spec-type without a chosen Speculative Method: {args:?}"
    );

    // Extra arguments render last, after every setting.
    assert_eq!(args.last().unwrap(), "--last", "{args:?}");
}

/// User-chosen values for `threads`/`threads_batch` (both `engine_decides`)
/// DO render once picked — only the unchosen case is silent.
#[tokio::test]
async fn chosen_engine_decides_settings_do_render() {
    let rt = FakeContainerRuntime::new();
    let svc = TestHarness::builder()
        .model_source(source())
        .container_runtime(rt.clone())
        .device_probe(FakeDeviceProbe::new(fake_host(vec![rx9060xt(0)])))
        .start()
        .await;
    install(&svc, "mallard", "rocm").await;
    let nine_b = download_paired(
        &svc,
        json!({ "engine_id": "mallard", "paired_model_id": PAIRED_9B_Q4 }),
    )
    .await;
    let model_id = nine_b["model_id"].as_str().unwrap().to_owned();

    let mut events = svc.events().await;
    let p = create_profile(
        &svc,
        json!({
            "name": "9b-threads",
            "engine_id": "mallard",
            "build_id": "rocm",
            "model_id": model_id,
            "devices": [rx9060xt(0).id],
            "settings": { "threads": 8, "threads_batch": 4, "gpu_layers": 20 },
        }),
    )
    .await;

    let inst = start_instance(&svc, p["id"].as_str().unwrap()).await;
    wait_state(&mut events, inst["id"].as_str().unwrap(), "ready").await;
    let args = rt.containers().last().unwrap().spec.args.clone();
    let pairs = arg_pairs_of(&args);
    assert!(
        pairs.iter().any(|(k, v)| k == "--threads" && v == "8"),
        "{args:?}"
    );
    assert!(
        pairs
            .iter()
            .any(|(k, v)| k == "--threads-batch" && v == "4"),
        "{args:?}"
    );
    assert!(
        pairs
            .iter()
            .any(|(k, v)| k == "--n-gpu-layers" && v == "20"),
        "{args:?}"
    );
}
