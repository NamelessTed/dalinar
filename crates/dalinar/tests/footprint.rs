//! The Footprint Estimate (09) through the control API: what a draft Launch
//! Profile is predicted to take on its Device and in system RAM, against the
//! memory that is free right now, and the warnings the Designed Offload rules
//! give. Warnings never block a launch.
//!
//! Expected numbers are worked by hand from the manifests' own footprint
//! parameters (`fake-engine.toml`, `llama-cpp.toml`) and the Models' GGUF
//! headers, never recomputed the way the service does.

use dalinar::catalog::ManifestFile;
use dalinar::containers::ContainerRuntime;
use dalinar::devices::Device;
use dalinar_testkit::fakes::devices::{GIB, MIB, fake_host, r9700, radeon_610m, rx9060xt};
use dalinar_testkit::fakes::engines::{fake_engine, fake_engine_with};
use dalinar_testkit::fakes::gguf::{Value as GgufValue, gguf};
use dalinar_testkit::flows::{
    TINY_FILE, TINY_REPO, create_profile, download, install, start_instance, tiny_source,
    wait_state,
};
use dalinar_testkit::{
    FakeContainerRuntime, FakeDeviceProbe, FakeModelSource, FakeRepo, TestHarness,
};
use serde_json::{Value, json};

/// The fake Engine's `[footprint]`: 256 MiB per Device, 128 MiB of RAM, a
/// fixed 64 KiB of context cache per token at the default `f16`, and a
/// compute buffer of 32 MiB plus 8 KiB per token of context.
const FAKE_VRAM_OVERHEAD: u64 = 256 * MIB;
const FAKE_RAM_OVERHEAD: u64 = 128 * MIB;

struct Setup {
    svc: TestHarness,
    model: String,
    model_bytes: u64,
}

impl Setup {
    async fn estimate(&self, draft: Value) -> Value {
        let resp = self.svc.post("/api/footprint-estimates", &draft).await;
        let status = resp.status();
        let text = resp.text().await.unwrap();
        assert_eq!(status.as_u16(), 200, "estimating {draft}: {text}");
        serde_json::from_str(&text).unwrap()
    }

    /// A draft for the fake Engine on `device` with these settings.
    fn fake_draft(&self, device: &str, context: u64, settings: Value) -> Value {
        json!({
            "engine_id": "fake-engine",
            "build_id": "vulkan",
            "model_id": self.model,
            "devices": [device],
            "context_length": context,
            "settings": settings,
        })
    }
}

async fn fake_setup(probe: FakeDeviceProbe) -> Setup {
    let svc = TestHarness::builder()
        .engine_manifest(fake_engine())
        .model_source(tiny_source())
        .device_probe(probe)
        .start()
        .await;
    install(&svc, "fake-engine", "vulkan").await;
    let model = download(&svc, TINY_REPO, TINY_FILE).await;
    let library: Value = svc.get_json("/api/library").await;
    let model_bytes = library["families"][0]["models"][0]["size_bytes"]
        .as_u64()
        .unwrap();
    Setup {
        svc,
        model,
        model_bytes,
    }
}

fn codes(estimate: &Value) -> Vec<String> {
    estimate["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w["code"].as_str().unwrap().to_owned())
        .collect()
}

/// Strata's Qwen3.8-Flash-Next Model: 48 layers, 4 KV heads of 128 each, so
/// a cell (one token, one layer) is 1,024 KV elements; int8 prices it at
/// upstream's 1,056 B.
const STRATA_REPO: &str = "dalinar-test/Qwen3.8-Flash-Next-GGUF";
const STRATA_FILE: &str = "qwen4exp-Q4_K_M.gguf";

fn strata_source() -> FakeModelSource {
    let layers = 48usize;
    FakeModelSource::new().with(
        FakeRepo::new(STRATA_REPO)
            .base_model("dalinar-test/Qwen3.8-Flash-Next")
            .gguf(
                STRATA_FILE,
                gguf("qwen4exp")
                    .u32("qwen4exp.block_count", 48)
                    .u32("qwen4exp.embedding_length", 4096)
                    .kv(
                        "qwen4exp.attention.head_count",
                        GgufValue::I32Array(vec![32; layers]),
                    )
                    .kv(
                        "qwen4exp.attention.head_count_kv",
                        GgufValue::I32Array(vec![4; layers]),
                    )
                    .u32("qwen4exp.attention.key_length", 128)
                    .u32("qwen4exp.attention.value_length", 128)
                    .file_type(15)
                    .filler(MIB as usize),
            ),
    )
}

async fn strata_setup(probe: FakeDeviceProbe) -> Setup {
    let svc = TestHarness::builder()
        .model_source(strata_source())
        .device_probe(probe)
        .start()
        .await;
    install(&svc, "strata", "rocm").await;
    let model = download(&svc, STRATA_REPO, STRATA_FILE).await;
    let library: Value = svc.get_json("/api/library").await;
    let model_bytes = library["families"][0]["models"][0]["size_bytes"]
        .as_u64()
        .unwrap();
    Setup {
        svc,
        model,
        model_bytes,
    }
}

fn strata_draft(model: &str, device: &str, settings: Value) -> Value {
    json!({
        "engine_id": "strata",
        "build_id": "rocm",
        "model_id": model,
        "devices": [device],
        "context_length": 32768,
        "settings": settings,
    })
}

/// Strata's settings for the estimate: int8 KV, one request, and a 34 GiB
/// resident expert arena — the upstream figure for a 16 GB card.
fn strata_settings() -> Value {
    json!({ "family": "qwen", "kv": "int8", "parallel": 1, "resident_budget": 34 })
}

/// Criterion 3: a Qwen3.8-Flash-Next Model on a fake 16 GB Device plus a
/// 64 GB RAM Host. The resident expert arena is system RAM by design, so the
/// RAM split shows up and nothing is warned about.
/// EC-07: a draft that activates both sides of a declared conflict can't
/// launch, and the Footprint Estimate ignores it: pricing is done along
/// the non-conflict path (the conflicted setting falls back to the
/// manifest default), with the ignored conflict said so.
#[tokio::test]
async fn the_estimate_prices_a_conflicted_draft_on_the_non_conflict_path() {
    let svc = TestHarness::builder()
        .engine_manifest(fake_engine_with(|m| {
            m + r#"
[[conflicts]]
reason = "Q8_0 cache and fast mode can't coexist"
a = { id = "cache_type", values = ["q8_0"] }
b = { id = "fast_mode", values = ["true"] }
"#
        }))
        .model_source(tiny_source())
        .device_probe(FakeDeviceProbe::new(fake_host(vec![rx9060xt(0)])))
        .start()
        .await;
    install(&svc, "fake-engine", "vulkan").await;
    let model = download(&svc, TINY_REPO, TINY_FILE).await;
    let library: Value = svc.get_json("/api/library").await;
    let model_bytes = library["families"][0]["models"][0]["size_bytes"]
        .as_u64()
        .unwrap();
    let s = Setup {
        svc,
        model,
        model_bytes,
    };

    // fast mode is the manifest default, so this draft sets both sides:
    // the estimate must price the cache at the default (f16), not at
    // q8_0's 0.53125 ratio.
    let e = s
        .estimate(s.fake_draft("0000:03:00.0", 4096, json!({ "cache_type": "q8_0" })))
        .await;
    assert_eq!(
        e["devices"][0]["context_cache_bytes"],
        65536 * 4096,
        "{e:#}"
    );
    assert!(
        codes(&e).contains(&"estimate_incomplete".to_string()),
        "{e:#}"
    );
}

/// EC-07: an `auto`-style sentinel — an enum option value the Engine
/// accepts as-is (`--cache-ram auto`, the llama.cpp fork's unslothai#429) —
/// renders as the literal flag value (already covered in
/// `settings_schema.rs`) and is priced in the Footprint Estimate at the
/// researched default; a numeric option value prices at itself.
#[tokio::test]
async fn an_auto_sentinel_option_is_priced_at_the_researched_default() {
    let svc = TestHarness::builder()
        .engine_manifest(fake_engine_with(|m|
            (
                m
                + r#"
[[settings]]
id = "cache_ram"
name = "Cache RAM"
description = "The prompt cache in system RAM, in MiB."
tier = "advanced"
type = "enum"
default = "8192"
options = [
  { value = "auto", label = "Auto", description = "Let the Engine choose." },
  { value = "8192", label = "8192" },
  { value = "1024", label = "1024" },
]
args = ["--cache-ram", "{value}"]
"#
            ).replacen(
                "[footprint]\nvram_overhead_bytes",
                "[footprint]\nram_settings = [{ setting = \"cache_ram\", bytes_per_unit = 1048576 }]\nvram_overhead_bytes",
                1,
            )
        ))
        .model_source(tiny_source())
        .device_probe(FakeDeviceProbe::new(fake_host(vec![rx9060xt(0)])))
        .start()
        .await;
    install(&svc, "fake-engine", "vulkan").await;
    let model = download(&svc, TINY_REPO, TINY_FILE).await;
    let library: Value = svc.get_json("/api/library").await;
    let model_bytes = library["families"][0]["models"][0]["size_bytes"]
        .as_u64()
        .unwrap();
    let s = Setup {
        svc,
        model,
        model_bytes,
    };

    // `auto`: the Engine sizes it itself — price at the manifest default,
    // the researched 8192 MiB.
    let e = s
        .estimate(s.fake_draft("0000:03:00.0", 4096, json!({ "cache_ram": "auto" })))
        .await;
    assert_eq!(e["ram"]["settings_bytes"], 8192 * MIB, "{e:#}");

    // A numeric option value prices at itself.
    let e = s
        .estimate(s.fake_draft("0000:03:00.0", 4096, json!({ "cache_ram": "1024" })))
        .await;
    assert_eq!(e["ram"]["settings_bytes"], 1024 * MIB, "{e:#}");
}

#[tokio::test]
async fn strata_estimates_the_ram_split_with_no_warning() {
    let s = strata_setup(FakeDeviceProbe::new(fake_host(vec![rx9060xt(0)]))).await;
    let e = s
        .estimate(strata_draft(&s.model, "0000:03:00.0", strata_settings()))
        .await;

    assert_eq!(e["designed_offload"], true, "{e:#}");
    assert_eq!(e["model_layers"], 48);

    let d = &e["devices"][0];
    assert_eq!(d["device_id"], "0000:03:00.0");
    assert_eq!(d["weights_bytes"], s.model_bytes);
    // 48 layers × 1,056 B per cell × 32,768 tokens (int8).
    let cache = 48 * 1056 * 32_768;
    assert_eq!(d["context_cache_bytes"], cache, "{d:#}");
    // 0.75 GiB base + 4 B × 4,096 embedding.
    let compute = 805_306_368 + 4 * 4096;
    assert_eq!(d["compute_buffer_bytes"], compute, "{d:#}");
    // The engine's own VRAM reserve (`--vram-reserve-mib 1536`).
    assert_eq!(d["overhead_bytes"], 1_610_612_736);
    let vram = s.model_bytes + cache + compute + 1_610_612_736;
    assert_eq!(d["vram_bytes"], vram, "{d:#}");
    assert_eq!(d["free_bytes"], 16 * GIB - 1900 * MIB);
    // It fits in the ~14 GiB of free VRAM, so nothing spills.
    assert_eq!(d["designed_offload_bytes"], 0);

    // The RAM split: the 34 GiB resident arena plus 2 GiB of engine RAM,
    // against a 64 GB Host with 48 GiB free.
    let ram = &e["ram"];
    assert_eq!(ram["settings_bytes"], 34 * GIB, "{ram:#}");
    assert_eq!(ram["overhead_bytes"], 2 * GIB);
    assert_eq!(ram["bytes"], 36 * GIB);
    assert_eq!(ram["free_bytes"], 48 * GIB);

    assert_eq!(codes(&e), Vec::<String>::new(), "no warnings: {e:#}");

    // A Device that cannot hold the Model: the spill to RAM is reported as
    // what the Engine plans, and still never a warning.
    let small = strata_setup(FakeDeviceProbe::new(fake_host(vec![small_gpu()]))).await;
    let e = small
        .estimate(strata_draft(
            &small.model,
            "0000:03:00.0",
            strata_settings(),
        ))
        .await;
    let d = &e["devices"][0];
    assert_eq!(
        d["designed_offload_bytes"].as_u64(),
        d["vram_bytes"].as_u64().map(|v| v - GIB),
        "everything past the 1 GiB that is free goes to RAM by design: {d:#}"
    );
    assert_eq!(e["ram"]["bytes"], 36 * GIB, "the arena is unchanged");
    assert_eq!(codes(&e), Vec::<String>::new(), "no warnings: {e:#}");
}

/// Criterion 2: weights, context cache and the Engine's overhead, each from
/// the manifest's footprint parameters, on the chosen Device and in RAM.
#[tokio::test]
async fn the_estimate_counts_weights_context_cache_and_engine_overhead() {
    let s = fake_setup(FakeDeviceProbe::new(fake_host(vec![rx9060xt(0)]))).await;
    let e = s
        .estimate(s.fake_draft("0000:03:00.0", 4096, json!({})))
        .await;

    let d = &e["devices"][0];
    assert_eq!(d["device_id"], "0000:03:00.0");
    assert_eq!(d["counts_against"], "vram");
    assert_eq!(
        d["weights_bytes"], s.model_bytes,
        "the whole Model on the GPU"
    );
    // 4096 tokens × 64 KiB = 256 MiB.
    assert_eq!(d["context_cache_bytes"], 256 * MIB);
    // 32 MiB + 4096 tokens × 8 KiB = 64 MiB.
    assert_eq!(d["compute_buffer_bytes"], 64 * MIB);
    assert_eq!(d["overhead_bytes"], FAKE_VRAM_OVERHEAD);
    let vram = s.model_bytes + 256 * MIB + 64 * MIB + FAKE_VRAM_OVERHEAD;
    assert_eq!(d["vram_bytes"], vram);
    // rx9060xt: 16 GiB with 1900 MiB in use.
    assert_eq!(d["free_bytes"], 16 * GIB - 1900 * MIB);

    assert_eq!(e["ram"]["overhead_bytes"], FAKE_RAM_OVERHEAD);
    assert_eq!(e["ram"]["bytes"], FAKE_RAM_OVERHEAD);
    assert_eq!(e["ram"]["free_bytes"], 48 * GIB);
    assert_eq!(e["vram_bytes"], vram);
    assert_eq!(e["total_bytes"], vram + FAKE_RAM_OVERHEAD);
    assert_eq!(codes(&e), Vec::<String>::new(), "it fits: {e:#}");
}

/// Criteria 1 and 2: the estimate follows every setting it depends on — the
/// context length, parallel requests (the fake Engine gives each request the
/// full context) and the context cache type's declared bytes per element.
#[tokio::test]
async fn the_estimate_follows_the_settings_as_they_change() {
    let s = fake_setup(FakeDeviceProbe::new(fake_host(vec![rx9060xt(0)]))).await;
    let dev = "0000:03:00.0";

    let e = s
        .estimate(s.fake_draft(dev, 8192, json!({ "parallel": 2, "cache_type": "q8_0" })))
        .await;
    // 8192 tokens × 2 requests × 64 KiB × (1.0625 / 2) = 544 MiB.
    assert_eq!(e["devices"][0]["context_cache_bytes"], 544 * MIB);
    // 32 MiB + 8192 × 8 KiB = 96 MiB.
    assert_eq!(e["devices"][0]["compute_buffer_bytes"], 96 * MIB);

    // An option without its own bytes per element costs what the default
    // (f16) costs.
    let e = s
        .estimate(s.fake_draft(dev, 4096, json!({ "cache_type": "auto" })))
        .await;
    assert_eq!(e["devices"][0]["context_cache_bytes"], 256 * MIB);
}

const LLAMA_REPO: &str = "dalinar-test/Llama-GGUF";

/// A Llama-3-8B-shaped header: 32 layers, 4096 wide, 32 heads of which 8
/// carry K/V (head size 4096 / 32 = 128), and a 32000-token vocabulary.
fn llama_shaped() -> dalinar_testkit::fakes::gguf::Gguf {
    gguf("llama")
        .file_type(15)
        .u32("llama.block_count", 32)
        .u32("llama.embedding_length", 4096)
        .u32("llama.attention.head_count", 32)
        .u32("llama.attention.head_count_kv", 8)
        .vocab(32000)
        .filler(10_000)
}

/// A Host with one 32 GiB R9700 and a Model Library holding `file`.
async fn llama_setup(file: &str, model: dalinar_testkit::fakes::gguf::Gguf) -> Setup {
    let source = FakeModelSource::new().with(
        FakeRepo::new(LLAMA_REPO)
            .base_model("dalinar-test/Llama")
            .gguf(file, model),
    );
    let svc = TestHarness::builder()
        .model_source(source)
        .device_probe(FakeDeviceProbe::new(fake_host(vec![r9700(0)])))
        .start()
        .await;
    install(&svc, "llama-cpp", "vulkan").await;
    let model = download(&svc, LLAMA_REPO, file).await;
    let library: Value = svc.get_json("/api/library").await;
    let model_bytes = library["families"][0]["models"][0]["size_bytes"]
        .as_u64()
        .unwrap();
    Setup {
        svc,
        model,
        model_bytes,
    }
}

impl Setup {
    fn llama_draft(&self, settings: Value) -> Value {
        json!({
            "engine_id": "llama-cpp",
            "build_id": "vulkan",
            "model_id": self.model,
            "devices": ["0000:03:00.0"],
            "settings": settings,
        })
    }
}

/// Criterion 2, `model_kv`: the context cache comes from the Model's own
/// GGUF header and the cache types' declared bytes per element; the compute
/// buffer scales with the micro-batch and the Model's vocabulary, and with
/// the context once flash attention is off.
#[tokio::test]
async fn the_context_cache_comes_from_the_models_own_attention_shape() {
    let s = llama_setup("llama-Q4_K_M.gguf", llama_shaped()).await;

    // llama.cpp's defaults: 32768 tokens, f16 K and V.
    let e = s.estimate(s.llama_draft(json!({}))).await;
    let d = &e["devices"][0];
    // 32 layers × (8 × 128 × 2 B for K + the same for V) × 32768 = 4 GiB,
    // the well-known figure for Llama-3-8B at 32k.
    assert_eq!(d["context_cache_bytes"], 4 * GIB);
    // 128 MiB + 512 (micro-batch) × 32000 (vocabulary) × 4 B of logits.
    assert_eq!(d["compute_buffer_bytes"], 128 * MIB + 65_536_000);
    assert_eq!(d["overhead_bytes"], 256 * MIB);
    assert_eq!(d["weights_bytes"], s.model_bytes);
    assert_eq!(
        (e["model_layers"].clone(), e["layers_on_gpu"].clone()),
        (json!(32), json!(32))
    );
    // The host prompt cache: 8192 MiB by default, plus 512 MiB of runtime.
    assert_eq!(e["ram"]["settings_bytes"], 8 * GIB);
    assert_eq!(e["ram"]["bytes"], 8 * GIB + 512 * MIB);

    // Q8_0 K: 32 × 1024 × 34/32 B × 32768 = 1088 MiB, V still 2 GiB.
    let e = s
        .estimate(s.llama_draft(json!({ "cache_type_k": "q8_0" })))
        .await;
    assert_eq!(e["devices"][0]["context_cache_bytes"], 1088 * MIB + 2 * GIB);

    // Flash attention off adds one layer's f32 attention scores:
    // 512 × 32768 × 32 heads × 4 B = 2 GiB.
    let e = s
        .estimate(s.llama_draft(json!({ "flash_attention": "off" })))
        .await;
    assert_eq!(
        e["devices"][0]["compute_buffer_bytes"],
        128 * MIB + 65_536_000 + 2 * GIB
    );
}

/// Hybrid Models list KV heads per layer; layers with none (recurrent) hold
/// no context cache.
#[tokio::test]
async fn per_layer_kv_heads_are_read_from_the_header() {
    let hybrid = gguf("llama")
        .u32("llama.block_count", 4)
        .u32("llama.embedding_length", 4096)
        .u32("llama.attention.head_count", 32)
        .kv(
            "llama.attention.head_count_kv",
            GgufValue::I32Array(vec![8, 0, 8, 0]),
        )
        .vocab(32000);
    let s = llama_setup("hybrid-Q4_K_M.gguf", hybrid).await;
    let e = s.estimate(s.llama_draft(json!({}))).await;
    // 2 attention layers × (1024 × 2 B + 1024 × 2 B) × 32768 = 256 MiB.
    assert_eq!(e["devices"][0]["context_cache_bytes"], 256 * MIB);
}

/// SPEC-A-1: hybrid Qwen3.5/3.6 GGUFs (`qwen35`, `qwen35moe`) give one
/// scalar `head_count_kv`, and `full_attention_interval` says only every
/// 4th layer is attention; the rest are recurrent (Gated DeltaNet) with no
/// KV cache. llama.cpp marks layer `i` recurrent unless `(i + 1) % interval
/// == 0`. The header below is the real Qwen3.6-35B-A3B one (Unsloth's
/// UD-Q6_K_XL): 41 blocks, the 41st being the MTP layer.
#[tokio::test]
async fn hybrid_qwen_models_count_only_their_full_attention_layers() {
    let qwen36 = gguf("qwen35moe")
        .file_type(18)
        .u32("qwen35moe.block_count", 41)
        .u32("qwen35moe.embedding_length", 2048)
        .u32("qwen35moe.attention.head_count", 16)
        .u32("qwen35moe.attention.head_count_kv", 2)
        .u32("qwen35moe.attention.key_length", 256)
        .u32("qwen35moe.attention.value_length", 256)
        .u32("qwen35moe.full_attention_interval", 4)
        .u32("qwen35moe.nextn_predict_layers", 1)
        .vocab(32000);
    let s = llama_setup("Qwen3.6-35B-A3B-UD-Q6_K_XL.gguf", qwen36).await;
    let e = s.estimate(s.llama_draft(json!({}))).await;
    // Layers 3, 7, ..., 39: 10 attention layers × (2 × 256 × 2 B for K +
    // the same for V) × 32768 tokens = 640 MiB (not 41 layers' 2624 MiB).
    assert_eq!(e["devices"][0]["context_cache_bytes"], 640 * MIB, "{e:#}");
}

/// The `gpu_layers` sentinel: anything at or above the Model's layer count
/// is the whole Model. Fewer layers leave their weights and context cache in
/// system RAM, which llama.cpp (no Designed Offload) gets a warning for.
#[tokio::test]
async fn gpu_layers_at_or_above_the_layer_count_mean_every_layer() {
    let s = llama_setup("llama-Q4_K_M.gguf", llama_shaped()).await;
    for all in [32, 999] {
        let e = s
            .estimate(s.llama_draft(json!({ "gpu_layers": all })))
            .await;
        assert_eq!(e["layers_on_gpu"], 32, "{all}");
        assert_eq!(e["devices"][0]["weights_bytes"], s.model_bytes, "{all}");
        assert_eq!(e["ram"]["weights_bytes"], 0, "{all}");
        assert_eq!(codes(&e), Vec::<String>::new(), "{all}: {e:#}");
    }

    let e = s.estimate(s.llama_draft(json!({ "gpu_layers": 16 }))).await;
    assert_eq!(e["layers_on_gpu"], 16);
    let (gpu, ram) = (
        e["devices"][0]["weights_bytes"].as_u64().unwrap(),
        e["ram"]["weights_bytes"].as_u64().unwrap(),
    );
    assert_eq!(gpu + ram, s.model_bytes);
    assert!(
        gpu.abs_diff(s.model_bytes / 2) <= 1,
        "half the layers: {gpu}"
    );
    assert_eq!(e["devices"][0]["context_cache_bytes"], 2 * GIB);
    assert_eq!(e["ram"]["context_cache_bytes"], 2 * GIB);
    // SPEC-A-10: partial offload chosen on purpose is a note, not a
    // warning (the spec's only rule here is VRAM over free VRAM).
    assert_eq!(codes(&e), Vec::<String>::new(), "{e:#}");
    let notes: Vec<&str> = e["notes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["code"].as_str().unwrap())
        .collect();
    assert_eq!(notes, ["offloaded_to_ram"], "{e:#}");
}

/// SPEC-A-8: llama.cpp keeps the input embeddings (`token_embd`) in system
/// RAM whatever `-ngl` says, and offloads the output layer only when
/// `-ngl` is above the layer count. Both are manifest data
/// (`[footprint] host_tensors`, `output_tensors`), sized from the Model's
/// own tensor index.
#[tokio::test]
async fn the_input_embeddings_stay_in_ram_and_the_output_layer_needs_one_more_gpu_layer() {
    const EMBD: u64 = 64_000;
    const OUT: u64 = 32_000;
    let mut model = llama_shaped()
        .tensor("token_embd.weight", EMBD as usize)
        .tensor("output.weight", OUT as usize);
    for i in 0..32 {
        model = model.tensor(&format!("blk.{i}.ffn_down.weight"), 8_000);
    }
    let s = llama_setup("llama-Q4_K_M.gguf", model).await;
    let weights = |e: &Value| {
        (
            e["devices"][0]["weights_bytes"].as_u64().unwrap(),
            e["ram"]["weights_bytes"].as_u64().unwrap(),
        )
    };

    // Above the layer count: everything but the embeddings on the GPU.
    let e = s
        .estimate(s.llama_draft(json!({ "gpu_layers": 999 })))
        .await;
    assert_eq!(weights(&e), (s.model_bytes - EMBD, EMBD), "{e:#}");
    assert!(
        e["notes"].as_array().unwrap().is_empty(),
        "no layer is in RAM: {e:#}"
    );

    // Exactly the layer count: the output layer stays in RAM too.
    let e = s.estimate(s.llama_draft(json!({ "gpu_layers": 32 }))).await;
    assert_eq!(
        weights(&e),
        (s.model_bytes - EMBD - OUT, EMBD + OUT),
        "{e:#}"
    );
    assert_eq!(e["layers_on_gpu"], 32);
}

/// Honest absence: a header without the attention shape gives no context
/// cache number (not a zero), and the estimate says what it couldn't count.
#[tokio::test]
async fn a_model_header_without_its_shape_makes_an_incomplete_estimate() {
    let s = llama_setup("bare-Q4_K_M.gguf", gguf("llama").file_type(15)).await;
    let e = s.estimate(s.llama_draft(json!({}))).await;
    assert_eq!(e["devices"][0]["context_cache_bytes"], Value::Null);
    assert_eq!(codes(&e), ["estimate_incomplete"]);
    let message = e["warnings"][0]["message"].as_str().unwrap();
    assert!(message.contains("context cache"), "{message}");
}

/// A 1 GiB discrete Device with nothing on it: the fake Engine's tiny Model
/// fits at 4096 tokens (about 576 MiB) but not at 16384 (1 GiB of context
/// cache alone).
fn small_gpu() -> Device {
    Device {
        vram_total_bytes: GIB,
        vram_used_bytes: 0,
        ..rx9060xt(0)
    }
}

fn host_with_ram_free(devices: Vec<Device>, free: u64) -> dalinar::devices::HostSnapshot {
    let mut host = fake_host(devices);
    host.ram.free_bytes = free;
    host
}

/// The fake Engine with Designed Offload, optionally limited to Families.
fn offloading_fake(families: &str) -> ManifestFile {
    fake_engine_with(|m| {
        m.replace(
            "[designed_offload]\nenabled = false",
            &format!("[designed_offload]\nenabled = true\nmodel_families = [{families}]"),
        )
    })
}

async fn setup_with(manifest: ManifestFile, probe: FakeDeviceProbe) -> Setup {
    let svc = TestHarness::builder()
        .engine_manifest(manifest)
        .model_source(tiny_source())
        .device_probe(probe)
        .start()
        .await;
    install(&svc, "fake-engine", "vulkan").await;
    let model = download(&svc, TINY_REPO, TINY_FILE).await;
    let library: Value = svc.get_json("/api/library").await;
    let model_bytes = library["families"][0]["models"][0]["size_bytes"]
        .as_u64()
        .unwrap();
    Setup {
        svc,
        model,
        model_bytes,
    }
}

/// Criterion 4: an Engine without Designed Offload warns when the Device's
/// predicted VRAM is over its free VRAM, naming the Device.
#[tokio::test]
async fn without_designed_offload_vram_over_free_vram_warns() {
    let s = fake_setup(FakeDeviceProbe::new(fake_host(vec![small_gpu()]))).await;
    let dev = "0000:03:00.0";

    let fits = s.estimate(s.fake_draft(dev, 4096, json!({}))).await;
    assert_eq!(fits["designed_offload"], false);
    assert_eq!(codes(&fits), Vec::<String>::new(), "{fits:#}");

    let over = s.estimate(s.fake_draft(dev, 16384, json!({}))).await;
    assert_eq!(codes(&over), ["vram_exceeds_free"]);
    assert_eq!(over["warnings"][0]["device_id"], dev);
    assert_eq!(over["devices"][0]["designed_offload_bytes"], 0);
}

/// Criterion 5: with Designed Offload, what doesn't fit in VRAM is expected
/// in system RAM — reported, never warned about.
#[tokio::test]
async fn with_designed_offload_ram_placement_is_not_a_warning() {
    let probe = FakeDeviceProbe::new(fake_host(vec![small_gpu()]));
    let s = setup_with(offloading_fake(""), probe).await;
    let e = s
        .estimate(s.fake_draft("0000:03:00.0", 16384, json!({})))
        .await;
    assert_eq!(e["designed_offload"], true);
    assert_eq!(codes(&e), Vec::<String>::new(), "{e:#}");
    let d = &e["devices"][0];
    assert_eq!(
        d["designed_offload_bytes"].as_u64().unwrap(),
        d["vram_bytes"].as_u64().unwrap() - GIB,
        "everything past the 1 GiB that is free goes to RAM by design"
    );
}

/// Criterion 5: Designed Offload still warns when VRAM and RAM together
/// can't hold it…
#[tokio::test]
async fn with_designed_offload_vram_and_ram_together_over_free_warns() {
    // 1 GiB of VRAM and 256 MiB of RAM free; about 1.4 GiB of VRAM wanted
    // plus 128 MiB of RAM: RAM alone fits, the two together don't.
    let probe = FakeDeviceProbe::new(host_with_ram_free(vec![small_gpu()], 256 * MIB));
    let s = setup_with(offloading_fake(""), probe).await;
    let e = s
        .estimate(s.fake_draft("0000:03:00.0", 16384, json!({})))
        .await;
    assert_eq!(codes(&e), ["total_exceeds_free"]);
}

/// …or when its RAM alone is over free RAM.
#[tokio::test]
async fn with_designed_offload_ram_alone_over_free_ram_warns() {
    // VRAM fits; 128 MiB of RAM wanted, 64 MiB free.
    let probe = FakeDeviceProbe::new(host_with_ram_free(vec![small_gpu()], 64 * MIB));
    let s = setup_with(offloading_fake(""), probe).await;
    let e = s
        .estimate(s.fake_draft("0000:03:00.0", 4096, json!({})))
        .await;
    assert_eq!(codes(&e), ["ram_exceeds_free"]);
}

/// Designed Offload limited to particular Model Families applies to those
/// only; any other Model is held to the rules for an Engine without it.
#[tokio::test]
async fn designed_offload_limited_to_model_families_applies_only_to_them() {
    let probe = FakeDeviceProbe::new(fake_host(vec![small_gpu()]));
    let other = setup_with(offloading_fake("\"Other/Family\""), probe.clone()).await;
    let e = other
        .estimate(other.fake_draft("0000:03:00.0", 16384, json!({})))
        .await;
    assert_eq!(e["designed_offload"], false);
    assert_eq!(codes(&e), ["vram_exceeds_free"]);

    // The tiny Model's Family is `dalinar-test/Tiny`.
    let own = setup_with(offloading_fake("\"dalinar-test/Tiny\""), probe).await;
    let e = own
        .estimate(own.fake_draft("0000:03:00.0", 16384, json!({})))
        .await;
    assert_eq!(e["designed_offload"], true);
    assert_eq!(codes(&e), Vec::<String>::new(), "{e:#}");
}

/// Criterion 6: an integrated Device's memory is system RAM, so it is held
/// against free RAM, not against its small carve-out.
#[tokio::test]
async fn an_integrated_devices_memory_counts_against_system_ram() {
    // The 610M has a 512 MiB carve-out; the fake Engine wants ~576 MiB.
    let probe = FakeDeviceProbe::new(fake_host(vec![radeon_610m(0)]));
    let s = fake_setup(probe.clone()).await;
    let igpu = "0000:6d:00.0";
    let e = s.estimate(s.fake_draft(igpu, 4096, json!({}))).await;
    let d = &e["devices"][0];
    assert_eq!(d["counts_against"], "system_ram");
    assert_eq!(d["free_bytes"], 48 * GIB, "the system RAM it draws from");
    assert_eq!(e["ram"]["integrated_devices_bytes"], d["vram_bytes"]);
    assert_eq!(codes(&e), Vec::<String>::new(), "{e:#}");

    // With 512 MiB of RAM free, the Device's ~576 MiB plus the Engine's own
    // 128 MiB don't fit.
    probe.update(|h| h.ram.free_bytes = 512 * MIB);
    let e = s.estimate(s.fake_draft(igpu, 4096, json!({}))).await;
    assert_eq!(codes(&e), ["ram_exceeds_free"]);
}

/// Criterion 3: free memory is the Device Probe's reading now (desktop use
/// and Instances that have loaded are in it), less what an Instance still
/// starting on the same Device is about to take.
#[tokio::test]
async fn free_memory_is_read_live_and_counts_other_instances() {
    let rt = FakeContainerRuntime::new();
    let probe = FakeDeviceProbe::new(fake_host(vec![rx9060xt(0)]));
    let svc = TestHarness::builder()
        .engine_manifest(fake_engine())
        .model_source(tiny_source())
        .device_probe(probe.clone())
        .container_runtime(rt.clone())
        .start()
        .await;
    install(&svc, "fake-engine", "vulkan").await;
    let model = download(&svc, TINY_REPO, TINY_FILE).await;
    let s = Setup {
        svc,
        model,
        model_bytes: 0,
    };
    let dev = "0000:03:00.0";
    let draft = s.fake_draft(dev, 4096, json!({}));

    let e = s.estimate(draft.clone()).await;
    assert_eq!(e["devices"][0]["free_bytes"], 16 * GIB - 1900 * MIB);

    // The desktop takes another 4 GiB.
    probe.update(|h| h.devices[0].vram_used_bytes += 4 * GIB);
    let e = s.estimate(draft.clone()).await;
    assert_eq!(e["devices"][0]["free_bytes"], 12 * GIB - 1900 * MIB);

    // Another Instance on the same Device, still loading.
    let other = create_profile(
        &s.svc,
        json!({
            "name": "other", "engine_id": "fake-engine", "build_id": "vulkan",
            "model_id": s.model, "devices": [dev], "context_length": 8192,
        }),
    )
    .await;
    let other_id = other["id"].as_str().unwrap();
    let other_vram = s
        .svc
        .get_json::<Value>(&format!(
            "/api/launch-profiles/{other_id}/footprint-estimate"
        ))
        .await["vram_bytes"]
        .as_u64()
        .unwrap();
    rt.hold_loading();
    let mut events = s.svc.events().await;
    let i = start_instance(&s.svc, other_id).await;
    let instance_id = i["id"].as_str().unwrap().to_owned();
    wait_state(&mut events, &instance_id, "starting").await;

    let e = s.estimate(draft.clone()).await;
    let d = &e["devices"][0];
    assert_eq!(d["reserved_bytes"], other_vram);
    assert_eq!(d["free_bytes"], 12 * GIB - 1900 * MIB - other_vram);
    assert_eq!(d["shared_with"][0]["instance_id"], instance_id.as_str());
    assert_eq!(d["shared_with"][0]["name"], "other");
    assert_eq!(d["shared_with"][0]["state"], "starting");

    // Loaded: its memory is now in the Device Probe's reading, not reserved
    // twice.
    rt.finish_loading();
    wait_state(&mut events, &instance_id, "ready").await;
    probe.update(|h| h.devices[0].vram_used_bytes += other_vram);
    let e = s.estimate(draft).await;
    let d = &e["devices"][0];
    assert_eq!(d["reserved_bytes"], 0);
    assert_eq!(d["free_bytes"], 12 * GIB - 1900 * MIB - other_vram);
    assert_eq!(d["shared_with"][0]["state"], "ready");

    // A Profile's own Instance is not "another Instance" when it is edited.
    let mut own = s.fake_draft(dev, 4096, json!({}));
    own["launch_profile_id"] = json!(other_id);
    let e = s.estimate(own).await;
    assert_eq!(e["devices"][0]["shared_with"], json!([]));
}

/// SPEC-A-2: editing a Profile whose Instance is serving (story 110:
/// change settings, then restart to apply them). The Device Probe's
/// reading already holds that Instance's VRAM, which the restart frees, so
/// it counts as free for the Profile's own estimate, never as used.
#[tokio::test]
async fn editing_a_running_profile_counts_its_own_instances_memory_as_free() {
    let rt = FakeContainerRuntime::new();
    let probe = FakeDeviceProbe::new(fake_host(vec![rx9060xt(0)]));
    let svc = TestHarness::builder()
        .engine_manifest(fake_engine())
        .model_source(tiny_source())
        .device_probe(probe.clone())
        .container_runtime(rt.clone())
        .start()
        .await;
    install(&svc, "fake-engine", "vulkan").await;
    let model = download(&svc, TINY_REPO, TINY_FILE).await;
    let s = Setup {
        svc,
        model,
        model_bytes: 0,
    };
    let dev = "0000:03:00.0";
    let free_before = 16 * GIB - 1900 * MIB;
    let mut body = s.fake_draft(dev, 8192, json!({}));
    body["name"] = json!("mine");
    let p = create_profile(&s.svc, body).await;
    let id = p["id"].as_str().unwrap();
    let mut events = s.svc.events().await;
    let i = start_instance(&s.svc, id).await;
    wait_state(&mut events, i["id"].as_str().unwrap(), "ready").await;
    let mine: Value = s
        .svc
        .get_json(&format!("/api/launch-profiles/{id}/footprint-estimate"))
        .await;
    let mine = mine["vram_bytes"].as_u64().unwrap();
    // Loaded: the Device now reads its VRAM as used.
    probe.update(|h| h.devices[0].vram_used_bytes += mine);

    let mut edit = s.fake_draft(dev, 8192, json!({}));
    edit["launch_profile_id"] = json!(id);
    let e = s.estimate(edit).await;
    assert_eq!(e["devices"][0]["free_bytes"], free_before, "{e:#}");
    // The saved Profile's own estimate (the editor's first paint) agrees.
    let saved: Value = s
        .svc
        .get_json(&format!("/api/launch-profiles/{id}/footprint-estimate"))
        .await;
    assert_eq!(saved["devices"][0]["free_bytes"], free_before, "{saved:#}");

    // Another Profile's estimate still sees that VRAM as used.
    let e = s.estimate(s.fake_draft(dev, 8192, json!({}))).await;
    assert_eq!(e["devices"][0]["free_bytes"], free_before - mine);
}

/// Criterion 7: warnings never block. A Profile whose estimate is over the
/// Device's free VRAM saves and starts like any other.
#[tokio::test]
async fn warnings_never_block_launching() {
    let s = fake_setup(FakeDeviceProbe::new(fake_host(vec![small_gpu()]))).await;
    let mut body = s.fake_draft("0000:03:00.0", 16384, json!({}));
    body["name"] = json!("too-big");
    let profile = create_profile(&s.svc, body).await;
    let id = profile["id"].as_str().unwrap();
    let e: Value = s
        .svc
        .get_json(&format!("/api/launch-profiles/{id}/footprint-estimate"))
        .await;
    assert_eq!(codes(&e), ["vram_exceeds_free"]);

    let mut events = s.svc.events().await;
    let i = start_instance(&s.svc, id).await;
    wait_state(&mut events, i["id"].as_str().unwrap(), "ready").await;
}

/// Extra arguments go after everything estimated and can override it
/// (`--ctx`, layers, cache types), so the estimate says so.
#[tokio::test]
async fn extra_arguments_warn_that_they_can_override_the_estimate() {
    let s = fake_setup(FakeDeviceProbe::new(fake_host(vec![rx9060xt(0)]))).await;
    let mut draft = s.fake_draft("0000:03:00.0", 4096, json!({}));
    draft["extra_args"] = json!("--ctx 65536");
    let e = s.estimate(draft).await;
    assert_eq!(codes(&e), ["extra_args_may_override"]);
}

/// A draft the Engine would refuse has no estimate, with the same codes as
/// saving it would give.
#[tokio::test]
async fn a_draft_the_engine_would_refuse_gets_no_estimate() {
    let s = fake_setup(FakeDeviceProbe::new(fake_host(vec![rx9060xt(0)]))).await;
    for (draft, code) in [
        (
            s.fake_draft("0000:03:00.0", 100, json!({})),
            "invalid_context_length",
        ),
        (
            s.fake_draft("0000:03:00.0", 4096, json!({ "cache_type": "f8" })),
            "invalid_setting",
        ),
        (
            s.fake_draft("0000:99:00.0", 4096, json!({})),
            "device_not_found",
        ),
    ] {
        let resp = s.svc.post("/api/footprint-estimates", &draft).await;
        assert_eq!(resp.status().as_u16(), 422);
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body["error"]["code"], code, "{body}");
    }
}

/// Criterion 8: a running Instance shows its actual memory next to the real
/// Footprint Estimate on the dashboard (`instance_metrics`, ticket 18's seam).
#[tokio::test]
async fn a_running_instance_shows_actual_memory_beside_its_estimate() {
    let rt = FakeContainerRuntime::new();
    let probe = FakeDeviceProbe::new(fake_host(vec![rx9060xt(0)]));
    let svc = TestHarness::builder()
        .engine_manifest(fake_engine())
        .model_source(tiny_source())
        .device_probe(probe.clone())
        .container_runtime(rt.clone())
        .start()
        .await;
    install(&svc, "fake-engine", "vulkan").await;
    let model = download(&svc, TINY_REPO, TINY_FILE).await;
    let profile = create_profile(
        &svc,
        json!({
            "engine_id": "fake-engine", "build_id": "vulkan", "model_id": model,
            "devices": ["0000:03:00.0"], "context_length": 4096,
        }),
    )
    .await;
    let id = profile["id"].as_str().unwrap();
    let estimate: Value = svc
        .get_json(&format!("/api/launch-profiles/{id}/footprint-estimate"))
        .await;
    let mut events = svc.events().await;
    let i = start_instance(&svc, id).await;
    let instance_id = i["id"].as_str().unwrap().to_owned();
    wait_state(&mut events, &instance_id, "ready").await;

    let cid = rt.containers().pop().unwrap().id;
    let pids = rt.container_pids(&cid).await.unwrap();
    probe.set_process_memory(pids[0], "0000:03:00.0", 700 * MIB);
    let mut events = svc.events().await;
    loop {
        let view = events.next_of("instance_metrics").await;
        let Some(row) = view["instances"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["instance_id"] == instance_id.as_str())
        else {
            continue;
        };
        if row["memory_actual_bytes"] == 700 * MIB {
            assert_eq!(row["memory_estimate_bytes"], estimate["vram_bytes"]);
            break;
        }
    }
}

/// The `[footprint.expert_tiering]` block is validated like the rest of
/// the footprint: an unknown mode, or `enabled` with no expert tensors,
/// makes the Engine unavailable with the path. A valid block is accepted.
#[tokio::test]
async fn expert_tiering_validation_uses_the_engines_error_surface() {
    let edit_valid = |m: String| {
        m.replace(
            "[footprint.context_cache]",
            "[footprint.expert_tiering]\nenabled = true\nexpert_tensors = [\"blk.0.ffn_up.weight\"]\nmode = \"fill_free_vram\"\nmin_gpu_bytes = 0\n\n[footprint.context_cache]",
        )
    };

    let svc = TestHarness::builder()
        .engine_manifest(fake_engine_with(edit_valid))
        .start()
        .await;
    let e: Value = svc.get_json("/api/engines/fake-engine").await;
    assert_eq!(e["available"], true, "{:#}", e);

    let edit_bad_mode = |m: String| edit_valid(m).replace("fill_free_vram", "black_magic");
    let svc = TestHarness::builder()
        .engine_manifest(fake_engine_with(edit_bad_mode))
        .start()
        .await;
    let e: Value = svc.get_json("/api/engines/fake-engine").await;
    assert_eq!(e["available"], false, "{:#}", e);
    let paths: Vec<&str> = e["problems"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, ["footprint.expert_tiering.mode"], "{:#}", e);

    let edit_no_tensors = |m: String| {
        m.replace(
            "expert_tensors = [\"blk.0.ffn_up.weight\"]",
            "expert_tensors = []",
        )
    };
    let svc = TestHarness::builder()
        .engine_manifest(fake_engine_with(|m| edit_no_tensors(edit_valid(m))))
        .start()
        .await;
    let e: Value = svc.get_json("/api/engines/fake-engine").await;
    assert_eq!(e["available"], false, "{:#}", e);
    let paths: Vec<&str> = e["problems"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["path"].as_str().unwrap())
        .collect();
    assert_eq!(
        paths,
        ["footprint.expert_tiering.expert_tensors"],
        "{:#}",
        e
    );
}

/// The footprint model is validated like the rest of the manifest: a cost
/// the Estimator couldn't use makes the Engine unavailable, with the path.
#[tokio::test]
async fn a_footprint_model_the_estimator_cannot_use_makes_the_engine_unavailable() {
    let f16 = "{ value = \"f16\", label = \"F16\", bytes_per_element = 2.0 }";
    type Edit = Box<dyn Fn(String) -> String>;
    let cases: [(Edit, &str); 4] = [
        (
            Box::new(move |m| m.replace(f16, &f16.replace("2.0", "0.0"))),
            "settings.cache_type.options.f16.bytes_per_element",
        ),
        (
            Box::new(move |m| m.replace(f16, "{ value = \"f16\", label = \"F16\" }")),
            "settings.cache_type.options",
        ),
        (
            Box::new(|m| {
                m.replace(
                    "per = [\"context_length\"]",
                    "per = [\"model.layer_count\"]",
                )
            }),
            "footprint.compute_buffer.terms[0].per",
        ),
        (
            Box::new(|m| {
                m.replace(
                    "ram_overhead_bytes = 134217728",
                    "ram_overhead_bytes = 134217728\ngpu_layers_setting = \"cache_type\"",
                )
            }),
            "footprint.gpu_layers_setting",
        ),
    ];
    for (edit, path) in cases {
        let svc = TestHarness::builder()
            .engine_manifest(fake_engine_with(edit))
            .start()
            .await;
        let e: Value = svc.get_json("/api/engines/fake-engine").await;
        assert_eq!(e["available"], false, "{path}");
        let paths: Vec<&str> = e["problems"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["path"].as_str().unwrap())
            .collect();
        assert_eq!(paths, [path], "{:#}", e["problems"]);
    }
}

/// The estimator fills the free VRAM left over after every other demand
/// with the Model's expert tensors; the remainder is reported as Designed
/// Offload into system RAM (reused field, no new concepts).
#[tokio::test]
async fn expert_tiering_fills_the_free_vram_and_spills_the_rest_to_ram() {
    let expert_source = FakeModelSource::new().with(
        FakeRepo::new(TINY_REPO)
            .base_model("dalinar-test/Tiny")
            .gguf(
                TINY_FILE,
                gguf("llama")
                    .file_type(15)
                    .tensor("blk.0.ffn_up.weight", (3 * MIB) as usize)
                    .tensor("blk.1.ffn_up.weight", (9 * MIB) as usize),
            ),
    );
    // 16 GiB card with 13.5 GiB already spoken for: 2.5 GiB free.
    let svc = TestHarness::builder()
        .engine_manifest(fake_engine_with(|m| {
            m.replace(
                "[footprint.context_cache]",
                "[footprint.expert_tiering]\nenabled = true\nexpert_tensors = [\"blk.0.ffn_up.weight\", \"blk.1.ffn_up.weight\"]\nmode = \"fill_free_vram\"\nmin_gpu_bytes = 0\n\n[footprint.context_cache]",
            )
        }))
        .model_source(expert_source)
        .device_probe(FakeDeviceProbe::new(fake_host(vec![
            Device { vram_used_bytes: 13 * GIB + 512 * MIB, ..rx9060xt(0) },
        ])))
        .start()
        .await;
    install(&svc, "fake-engine", "vulkan").await;
    let model = download(&svc, TINY_REPO, TINY_FILE).await;
    let library: Value = svc.get_json("/api/library").await;
    let model_bytes = library["families"][0]["models"][0]["size_bytes"]
        .as_u64()
        .unwrap();

    let draft = json!({
        "engine_id": "fake-engine",
        "build_id": "vulkan",
        "model_id": model,
        "devices": ["0000:03:00.0"],
        "context_length": 4096,
        "settings": {},
    });
    let e: Value = svc.post_json("/api/footprint-estimates", &draft).await;

    let d = &e["devices"][0];
    let free = d["free_bytes"].as_u64().unwrap();
    // Other demand, worked by hand: non-expert weights (the tiny header),
    // the context cache (4096 tokens x 64 KiB), the 256 MiB overhead, and
    // the compute buffer (32 MiB base + 8 KiB per token).
    let pool = 12 * MIB;
    let other =
        (model_bytes - pool) + 4096 * 64 * 1024 + FAKE_VRAM_OVERHEAD + (33554432 + 8192 * 4096);
    let remaining = free.saturating_sub(other);
    let on_gpu = pool.min(remaining);
    assert_eq!(d["vram_bytes"].as_u64().unwrap(), other + on_gpu, "{d:#}");
    let other_spill = other.saturating_sub(free);
    let spill = pool - on_gpu;
    assert_eq!(
        d["designed_offload_bytes"].as_u64().unwrap(),
        other_spill + spill,
        "{d:#}"
    );
}
