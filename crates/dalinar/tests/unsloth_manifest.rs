//! ec-06: the bundled Unsloth manifest (the unslothai/llama.cpp FORK) closes
//! the researched gaps, pinned to the re-verified latest mix release.
//! Ticket: `.scratch/engine-catalog/issues/06-unsloth-manifest-close-researched-gaps.md`;
//! values: `.scratch/engine-catalog/research/unsloth.md`.
//!
//! Seams (spec Testing Decisions): the public pure functions
//! (`Catalog::load`, `model_defaults`, `resolve_settings`, `sent_settings`,
//! `render`) and the control API (`TestHarness`); no Engine-specific code.
//!
//! Re-pin probe (2026-11-27, read-only, GitHub release API):
//! `GET https://api.github.com/repos/unslothai/llama.cpp/releases` →
//! `b12776-mix-ef2df21` (published 2026-11-27, upstream b12776, fork commit
//! 5a0c0de) is the newest mix release; it supersedes the ticket's expected
//! `b12722-mix-f1c70ea`. The release's `llama-prebuilt-sha256.json`
//! (asset, read-only fetch) gives the two tarballs' sha256; the release
//! source `llama.cpp-source-b12776-mix-ef2df21.tar.gz` (14.2 MB text) was
//! fetched and checked sha256 `9c23e123e1c7c61f76cd58915db371273906f078080be61d1ccaa170faae4189`
//! (== the manifest's value) and grepped to verify the fork flag set: as of
//! b12776 the b12676-era upstream-only gaps (`--ple`/`--shard`, `--tts-*`,
//! `--ui-agent`, `--models-memory-margin`, `--moe-cache-cpu-share`,
//! `--allow-unauthenticated-tools`) are merged in, the old fork-only
//! `--defrag-thold` is gone, and the fork adds `--moe-cache-mib auto`
//! (unslothai#251) and `--cache-ram auto` (unslothai#429) as values.

use std::collections::BTreeMap;

use dalinar::catalog::launch::{
    LaunchInputs, SettingValues, model_defaults, render, resolve_settings, sent_settings,
};
use dalinar::catalog::{Catalog, EngineManifest, bundled_manifests};
use dalinar::library::{Family, Format, ModelRecord, Provenance};
use dalinar_testkit::TestHarness;
use serde_json::{Value, json};

/// The newest mix release, probed 2026-11-27 (see the module probe note).
const PIN: &str = "b12776-mix-ef2df21";
const VULKAN_SHA: &str = "4da1294619ba5091c0494ed962544af4598df1510e5e2cc20e013f3d88fc6d56";
const ROCM_SHA: &str = "401a2df03dcb9924ea92e9a3ae1f9b597542cd87d5f97e65530c33fd51123ca2";

/// The bundled Unsloth manifest, loaded through the real Catalog path.
fn manifest() -> EngineManifest {
    let catalog = Catalog::load(&bundled_manifests());
    let m = catalog
        .manifest("unsloth")
        .expect("the unsloth manifest is available (valid)");
    m.as_ref().clone()
}

fn setting<'a>(m: &'a EngineManifest, id: &str) -> &'a dalinar::catalog::manifest::Setting {
    m.settings
        .iter()
        .find(|s| s.id == id)
        .unwrap_or_else(|| panic!("no setting `{id}` in the unsloth manifest"))
}

/// Render the launch args for `settings` (already resolved) as a single
/// Device launch without speculative decoding — the instances/mod.rs path:
/// resolve, then sent (engine_decides gate), then render.
fn render_args(m: &EngineManifest, settings: &SettingValues) -> Vec<String> {
    let sent = sent_settings(m, settings.clone(), &BTreeMap::new());
    render_with(m, &sent, None)
}

/// Render with an explicit `chosen` (the Profile's own picks) and an
/// optional Speculative Method + Drafter container path.
fn render_with(
    m: &EngineManifest,
    resolved: &SettingValues,
    speculative: Option<(&dalinar::catalog::manifest::SpeculativeMethod, Option<&str>)>,
) -> Vec<String> {
    let inputs = LaunchInputs {
        model: "/models/model.gguf",
        model_dir: "/models",
        models_dir: "/models",
        name: "test",
        settings: resolved,
        extra_args: &[],
        build: &m.builds[0],
        device_indices: &[0],
        split: None,
        speculative,
        projector: None,
    };
    render(m, &inputs).args
}

/// Resolve `chosen` against the schema (defaults filled in). The test's
/// `chosen` values are what the Profile picked, so they are also `picked`
/// (45: only a user's pick can be refused for not applying).
fn resolved(m: &EngineManifest, chosen: &SettingValues) -> SettingValues {
    resolve_settings(m, 4096, chosen, chosen).expect("the chosen values are valid")
}

/// `--flag value` appears next to each other.
fn has_pair(args: &[String], flag: &str, value: &str) -> bool {
    args.iter()
        .position(|a| a == flag)
        .is_some_and(|i| args.get(i + 1).is_some_and(|v| v == value))
}

fn record(family_id: &str, arch: &str, name: &str, quant: Option<&str>) -> ModelRecord {
    ModelRecord {
        id: "test-model".into(),
        name: name.into(),
        family: Family::from_id(family_id),
        format: Format::Gguf,
        quantization: quant.map(str::to_owned),
        architecture: Some(arch.into()),
        size_bytes: 1024,
        files: vec![],
        provenance: Provenance::HuggingFace {
            repo_id: "unsloth/test".into(),
            revision: "abc123".into(),
            paths: vec!["model.gguf".into()],
        },
        verified: true,
        added_at: 0,
        drafter: None,
        built_in_speculative: vec![],
        paired: None,
        vision: false,
        kv_shape: None,
        vision_projector: None,
        setup_steps: Vec::new(),
    }
}

/// Box 8: both Builds re-pinned to the probed release, sha256 re-verified
/// from the release's llama-prebuilt-sha256.json (module probe note).
#[test]
fn both_builds_pin_the_reverified_latest_mix_release() {
    let m = manifest();
    let builds = m.builds.as_slice();
    assert_eq!(builds.len(), 2);
    for b in builds {
        assert_eq!(b.version, PIN, "build {} — {b:#?}", b.id);
    }
    let download = |id: &str| -> (String, String) {
        let b = builds.iter().find(|b| b.id == id).unwrap();
        match b.install.as_ref().and_then(|i| {
            i.steps
                .iter()
                .find(|s| matches!(s, dalinar::catalog::manifest::InstallStep::Download { .. }))
        }) {
            Some(dalinar::catalog::manifest::InstallStep::Download { url, sha256, .. }) => {
                (url.clone(), sha256.clone())
            }
            _ => panic!("build {id} has a download step"),
        }
    };
    let (vulkan_url, vulkan_sha) = download("vulkan");
    assert_eq!(
        vulkan_url,
        format!(
            "https://github.com/unslothai/llama.cpp/releases/download/{PIN}/app-{PIN}-linux-x64-vulkan.tar.gz"
        )
    );
    assert_eq!(vulkan_sha, VULKAN_SHA);
    let (rocm_url, rocm_sha) = download("rocm");
    assert_eq!(
        rocm_url,
        format!(
            "https://github.com/unslothai/llama.cpp/releases/download/{PIN}/app-{PIN}-linux-x64-rocm-gfx120X.tar.gz"
        )
    );
    assert_eq!(rocm_sha, ROCM_SHA);
}

/// The whole manifest still loads as an available Engine (the schema gate),
/// and every setting is describable: a name, a description, a default that
/// is one of the options for an enum.
#[test]
fn the_manifest_is_available_and_every_setting_is_describable() {
    let catalog = Catalog::load(&bundled_manifests());
    let entry = catalog
        .engine("unsloth")
        .expect("the unsloth Engine exists");
    match &entry.status {
        dalinar::catalog::EntryStatus::Available(_) => {}
        dalinar::catalog::EntryStatus::Unavailable(u) => {
            let reasons: Vec<String> = u
                .problems
                .iter()
                .map(|p| format!("{}: {}", p.path, p.message))
                .collect();
            panic!(
                "the unsloth manifest is unavailable: {}",
                reasons.join("; ")
            );
        }
    }
    let m = catalog.manifest("unsloth").unwrap();
    for s in &m.settings {
        assert!(
            !s.name.is_empty() && !s.description.is_empty(),
            "setting {}",
            s.id
        );
        if s.kind == dalinar::catalog::manifest::SettingType::Enum {
            assert!(!s.options.is_empty(), "enum {} has options", s.id);
            assert!(
                s.options
                    .iter()
                    .any(|o| o.value == s.default.as_str().unwrap_or("")),
                "setting {}'s default is an option",
                s.id
            );
        }
    }
}

/// Box 1: the per-Family sampling defaults from Unsloth's guides
/// (research/unsloth.md "Best settings per model class"): Inkling 2 Mini
/// temp 1.0 / top-p 1.0 / top-k 0 / min-p 0.0, presence 1.5; Qwen3.8-
/// Flash-Next (and the Swift qwen4exp family) thinking temp 1.0 / top-p
/// 0.95 / top-k 20 / min-p 0.0, presence at the Engine default (0.0 = the
/// guide's thinking value) with 1.5 offered for instruct.
#[test]
fn sampling_defaults_follow_the_model_family() {
    let m = manifest();
    let expected = |family: &str, arch: &str, quant: &str| {
        let rec = record(family, arch, &format!("{family}-{quant}"), Some(quant));
        let d = model_defaults(&m, &rec);
        d.into_iter()
            .filter(|(id, _)| {
                [
                    "temperature",
                    "top_p",
                    "top_k",
                    "min_p",
                    "presence_penalty",
                    "reasoning_effort",
                ]
                .contains(&id.as_str())
            })
            .collect::<BTreeMap<_, _>>()
    };

    let inkling = expected("Inkling-2-Mini", "inkling2", "UD-Q4_K_XL");
    assert_eq!(
        inkling.get("temperature"),
        Some(&json!("1.0")),
        "{inkling:#?}"
    );
    assert_eq!(inkling.get("top_p"), Some(&json!("1.0")), "{inkling:#?}");
    assert_eq!(inkling.get("top_k"), Some(&json!("0")), "{inkling:#?}");
    assert_eq!(inkling.get("min_p"), Some(&json!("0.0")), "{inkling:#?}");
    assert_eq!(
        inkling.get("presence_penalty"),
        Some(&json!("1.5")),
        "presence 1.5 (the guide's value, scoped to the Family: the schema has no quant-scoped default for its below-UD-Q2_K_XL condition): {inkling:#?}"
    );
    assert_eq!(
        inkling.get("reasoning_effort"),
        Some(&json!("off")),
        "Inkling's template takes no reasoning effort: {inkling:#?}"
    );

    for (family, arch) in [
        ("Qwen/Qwen3.8-Flash-Next", "qwen4exp"),
        ("ukisai/Swift-1.5-Qwen3.8-Flash-Next", "qwen4exp"),
    ] {
        let qwen = expected(family, arch, "UD-Q4_K_XL");
        assert_eq!(
            qwen.get("temperature"),
            Some(&json!("1.0")),
            "{family}: {qwen:#?}"
        );
        assert_eq!(
            qwen.get("top_p"),
            Some(&json!("0.95")),
            "{family}: {qwen:#?}"
        );
        assert_eq!(qwen.get("top_k"), Some(&json!("20")), "{family}: {qwen:#?}");
        assert_eq!(
            qwen.get("min_p"),
            Some(&json!("0.0")),
            "{family}: {qwen:#?}"
        );
        assert_eq!(
            qwen.get("reasoning_effort"),
            Some(&json!("xhigh")),
            "xhigh is the guide's default budget: {family}: {qwen:#?}"
        );
        // presence: the guide's thinking value is 0.0 = the Engine's own
        // default, so no family default is needed (1.5 is a manual pick).
        assert!(
            !qwen.contains_key("presence_penalty"),
            "{family}: {qwen:#?}"
        );
    }

    // An unrelated family gets no sampling defaults at all.
    let other = expected("moonshotai/Kimi-K3", "kimi-k3", "UD-Q4_K_XL");
    assert!(other.is_empty(), "{other:#?}");

    // And the values render as the fork's flags.
    let inkling_values = resolved(
        &m,
        &model_defaults(
            &m,
            &record(
                "Inkling-2-Mini",
                "inkling2",
                "Inkling-2-Mini-UD-Q4_K_XL",
                Some("UD-Q4_K_XL"),
            ),
        ),
    );
    let args = render_args(&m, &inkling_values);
    for (flag, value) in [
        ("--temperature", "1.0"),
        ("--top-p", "1.0"),
        ("--top-k", "0"),
        ("--min-p", "0.0"),
        ("--presence-penalty", "1.5"),
    ] {
        assert!(has_pair(&args, flag, value), "{flag} {value} in: {args:?}");
    }
    assert!(
        !args.iter().any(|a| a == "--chat-template-kwargs"),
        "no template kwargs for Inkling: {args:?}"
    );
}

/// Box 5: `--chat-template-kwargs` for the Qwen3.8 thinking budget
/// (`reasoning_effort` xhigh per the guide, medium/low/none offered; off
/// sends nothing).
#[test]
fn the_reasoning_effort_kwarg_renders_for_qwen_and_not_elsewhere() {
    let m = manifest();
    let qwen = resolved(
        &m,
        &model_defaults(
            &m,
            &record(
                "Qwen/Qwen3.8-Flash-Next",
                "qwen4exp",
                "Qwen3.8-Flash-Next-UD-Q4_K_XL",
                Some("UD-Q4_K_XL"),
            ),
        ),
    );
    let args = render_args(&m, &qwen);
    assert!(
        has_pair(
            &args,
            "--chat-template-kwargs",
            r#"{"reasoning_effort":"xhigh"}"#
        ),
        "the guide's xhigh default budget: {args:?}"
    );

    // A manual pick renders the picked value.
    let manual = resolved(
        &m,
        &json!({ "reasoning_effort": "medium" })
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect::<BTreeMap<_, _>>(),
    );
    let args = render_args(&m, &manual);
    assert!(
        has_pair(
            &args,
            "--chat-template-kwargs",
            r#"{"reasoning_effort":"medium"}"#
        ),
        "{args:?}"
    );

    // Off (the default for non-Qwen families) sends no flag at all.
    let off = resolved(&m, &BTreeMap::new());
    let args = render_args(&m, &off);
    assert!(
        !args.iter().any(|a| a == "--chat-template-kwargs"),
        "{args:?}"
    );
}

/// Box 6 (the fork `auto` half): `--cache-ram auto` (fork #429) and
/// `--moe-cache-mib auto` (fork #251) are expressible through the EC-07
/// auto sentinel: an enum option the Engine accepts as-is, rendered as the
/// literal value. `cache_ram` (the estimate's own input) is priced at the
/// setting's numeric manifest default (demand.rs: an `auto`-style option is
/// priced at the default) — the worked example ec-07's last box waits on.
#[test]
fn the_fork_auto_sentinels_render_and_cache_ram_is_priced_at_the_default() {
    let m = manifest();
    for id in ["cache_ram", "moe_cache_mib"] {
        let s = setting(&m, id);
        assert_eq!(
            s.kind,
            dalinar::catalog::manifest::SettingType::Enum,
            "{id}"
        );
        assert!(
            s.options.iter().any(|o| o.value == "auto"),
            "{id} offers auto"
        );
        // The default is the researched number the estimate assumes (the
        // auto formula's own cap is 8192 for cache-ram).
        assert!(
            s.default
                .as_str()
                .and_then(|d| d.parse::<f64>().ok())
                .is_some(),
            "{id}'s default is numeric so `auto` is priced (EC-07)"
        );
    }
    // The estimate prices cache_ram at its numeric default — the EC-07
    // auto sentinel the fork's `auto` option rides on. moe_cache_mib is
    // VRAM (the expert cache sits in the GPU); the schema has no
    // per-setting VRAM slot, so it is not priced — the same treatment as
    // llama-cpp.toml.
    let fp = &m.footprint;
    assert!(
        fp.ram_settings
            .iter()
            .any(|r| r.setting == "cache_ram" && r.bytes_per_unit == 1048576),
        "cache_ram is priced per MiB"
    );
    assert!(
        !fp.ram_settings.iter().any(|r| r.setting == "moe_cache_mib"),
        "moe_cache_mib is VRAM, not priced in RAM"
    );

    let chosen: SettingValues = json!({
        "cache_ram": "auto",
        "moe_cache_mib": "auto",
    })
    .as_object()
    .unwrap()
    .iter()
    .map(|(k, v)| (k.clone(), v.clone()))
    .collect();
    let args = render_args(&m, &resolved(&m, &chosen));
    assert!(has_pair(&args, "--cache-ram", "auto"), "{args:?}");
    assert!(has_pair(&args, "--moe-cache-mib", "auto"), "{args:?}");
}

/// Box 3: the MoE expert offload recipe for MoE bigger than the card
/// (research/unsloth.md "Best settings per model class", MoE section):
/// `--override-tensor .ffn_.*_exps.=CPU` plus a VRAM expert cache
/// (`--moe-cache-mib`, default 2048 MiB as in the sibling llama-cpp
/// manifest; the fork's `auto` sizes it from the fit) and quantized KV
/// (`q8_0`) with flash attention — the latter enforced as a conflict.
#[test]
fn the_moe_expert_offload_renders() {
    let m = manifest();
    let off = resolved(&m, &BTreeMap::new());
    let args = render_args(&m, &off);
    assert!(
        !args.iter().any(|a| a == "--override-tensor"),
        "off by default (dense Models must keep experts on the GPU): {args:?}"
    );

    let chosen: SettingValues = json!({ "moe_experts_cpu": true })
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let args = render_args(&m, &resolved(&m, &chosen));
    assert!(
        has_pair(&args, "--override-tensor", ".ffn_.*_exps.=CPU"),
        "{args:?}"
    );

    let s = setting(&m, "moe_cache_mib");
    assert_eq!(
        s.default.as_str(),
        Some("2048"),
        "the researched 16 GB starting point"
    );
    let s = setting(&m, "moe_experts_cpu");
    assert_eq!(
        s.kind,
        dalinar::catalog::manifest::SettingType::Toggle,
        "{s:#?}"
    );
}

/// Box 4 (the fork's shape of the SSD trio): `--load-mode mmap` and
/// `--lazy-mode on` keep the PLE/Ngram table shard (and DeepSeek's Engram
/// table) on the SSD. The third flag of the researched trio, `--engram`
/// (the b12676-era fork), is gone as of b12776 — the pinned fork loads
/// extra table shards through `--ple`/`--shard` instead (arg.cpp, pinned
/// tree), which takes a file path the schema has no slot for yet (recorded
/// in the ticket Comments); the table that ships as a Model shard arrives
/// with `--model` and is governed by exactly these two settings.
#[test]
fn the_ssd_trio_settings_render_and_conflict_correctly() {
    let m = manifest();
    for id in ["load_mode", "lazy_mode"] {
        assert_eq!(
            setting(&m, id).kind,
            dalinar::catalog::manifest::SettingType::Enum,
            "{id}"
        );
    }
    let chosen: SettingValues = [("load_mode", "mmap")]
        .map(|(k, v)| (k.to_owned(), json!(v)))
        .into_iter()
        .collect();
    let args = render_args(&m, &resolved(&m, &chosen));
    assert!(has_pair(&args, "--load-mode", "mmap"), "{args:?}");
    assert_eq!(setting(&m, "lazy_mode").default.as_str(), Some("auto"));
    let lazy_on: SettingValues = [("lazy_mode", "on")]
        .map(|(k, v)| (k.to_owned(), json!(v)))
        .into_iter()
        .collect();
    let args = render_args(&m, &resolved(&m, &lazy_on));
    assert!(has_pair(&args, "--lazy-mode", "on"), "{args:?}");
}

/// EC-09: the standalone-table slot — `--ple FNAME` (alias `--shard`),
/// b12233+ (ggml-org/llama.cpp#31185), takes the table file path from the
/// Model. Re-probed 2026-11-27 (read-only) for the pinned
/// b12776-mix-ef2df21 before wiring: upstream b12776's common/arg.cpp (the
/// pinned build's arg file — the release body's merged PRs touch no arg
/// parsing) defines `{"--ple", "--shard"}, "FNAME,..."` — "extra GGUF
/// shards for the model, comma separated; may be given more than once;
/// paths may live anywhere, including on different drives; --ple is an
/// alias for --shard". The Qwen3.8-Flash-Next repo ships the standalone
/// tables in engram/ (https://huggingface.co/unsloth/Qwen3.8-Flash-Next-
/// GGUF, engram/README.md): lossless BF16 102.4 GB / Q8_0 54.4 GB (RMSE
/// 0.0053) / Q5_1 38.4 GB (0.0376) / IQ4_NL 28.8 GB (0.0757).
#[test]
fn the_ple_table_slot_offers_the_standalone_tables() {
    let m = manifest();
    let s = setting(&m, "ple_table");
    assert_eq!(
        s.kind,
        dalinar::catalog::manifest::SettingType::Enum,
        "{s:#?}"
    );
    // Off by default: the quant's own table shard.
    assert_eq!(s.default.as_str(), Some("off"), "{s:#?}");

    // Off renders nothing.
    let args = render_args(&m, &resolved(&m, &BTreeMap::new()));
    assert!(!args.iter().any(|a| a == "--ple"), "{args:?}");

    // Every offered table is a file of the Model's directory, rendered
    // as `{file}` after `--ple`.
    let mut tables = Vec::new();
    for o in &s.options {
        let Some(f) = o.file.as_deref() else {
            continue;
        };
        tables.push(f.to_string());
        let chosen: SettingValues = [(s.id.clone(), json!(o.value.clone()))]
            .into_iter()
            .collect();
        let args = render_args(&m, &resolved(&m, &chosen));
        assert!(
            has_pair(&args, "--ple", &format!("/models/{f}")),
            "{f}: {args:?}"
        );
    }
    assert_eq!(
        tables,
        vec![
            "engram/Qwen3.8-Flash-Next-engram-BF16.gguf_file",
            "engram/Qwen3.8-Flash-Next-engram-Q8_0.gguf_file",
            "engram/Qwen3.8-Flash-Next-engram-Q5_1.gguf_file",
            "engram/Qwen3.8-Flash-Next-engram-IQ4_NL.gguf_file",
        ],
        "the repo's engram/ tables, in the README's order"
    );
}

/// EC-07 conflicts for the fork build: a quantized V cache refuses to start
/// without flash attention, and `--lazy-mode on` needs a mapped load.
async fn unsloth_options(svc: &TestHarness, settings: Value) -> Value {
    let resp = svc
        .post(
            "/api/setting-options",
            &json!({ "engine_id": "unsloth", "settings": settings }),
        )
        .await;
    assert_eq!(resp.status().as_u16(), 200);
    resp.json().await.unwrap()
}

fn state<'a>(r: &'a Value, id: &str) -> &'a Value {
    r["settings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == id)
        .unwrap_or_else(|| panic!("no {id} state: {r:#?}"))
}

#[tokio::test]
async fn the_bundled_unsloth_manifest_encodes_the_rejected_combos() {
    let svc = TestHarness::start().await;

    let r = unsloth_options(&svc, json!({ "flash_attention": "off" })).await;
    let quantized = ["q8_0", "q5_1", "q5_0", "q4_1", "q4_0", "iq4_nl"];
    for o in state(&r, "cache_type_v")["options"].as_array().unwrap() {
        let value = o["value"].as_str().unwrap();
        assert_eq!(
            o["conflict"].is_null(),
            !quantized.contains(&value),
            "cache_type_v {value}: {o}"
        );
    }

    let r = unsloth_options(&svc, json!({ "lazy_mode": "on" })).await;
    for o in state(&r, "load_mode")["options"].as_array().unwrap() {
        let value = o["value"].as_str().unwrap();
        assert_eq!(
            o["conflict"].is_null(),
            !["none", "mlock", "dio"].contains(&value),
            "load_mode {value}: {o}"
        );
    }
}

/// Box 2: `--spec-draft-n-max` (DSpark clamps to 7; Unsloth Studio uses 2)
/// and the drafter-module slot: a Speculative Method for the shared MTP
/// module file (e.g. Qwen3.8's `-shared-Q8_0` GGUF), which the fork loads
/// through `--spec-type draft-mtp --spec-draft-model` (arg.cpp +
/// common/speculative.cpp, pinned tree: with a draft model, the MTP
/// context is created against that file; without one, against the target's
/// own heads — so the built-in `draft-mtp` method stays for those).
#[test]
fn the_spec_draft_length_and_the_mtp_module_slot_exist() {
    let m = manifest();
    let s = setting(&m, "spec_draft_n_max");
    assert_eq!(
        s.kind,
        dalinar::catalog::manifest::SettingType::Integer,
        "{s:#?}"
    );
    assert_eq!(s.default.as_u64(), Some(3), "the Engine's default");
    assert_eq!(s.min.as_ref().and_then(|v| v.as_u64()), Some(1));
    let chosen: SettingValues = json!({ "spec_draft_n_max": 2 })
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let args = render_args(&m, &resolved(&m, &chosen));
    assert!(has_pair(&args, "--spec-draft-n-max", "2"), "{args:?}");

    let mod_slot = m
        .speculative_methods
        .iter()
        .find(|x| x.id == "draft-mtp-module")
        .expect("the MTP module method exists");
    assert!(mod_slot.needs_drafter, "{mod_slot:#?}");
    assert!(
        mod_slot.model_architectures.iter().any(|a| a == "qwen4exp"),
        "scoped to the shared-MTP architecture: {mod_slot:#?}"
    );
    let built_in = m
        .speculative_methods
        .iter()
        .find(|x| x.id == "draft-mtp")
        .expect("the built-in MTP method stays");
    assert!(!built_in.needs_drafter, "{built_in:#?}");

    // The module renders as the draft model for draft-mtp.
    let chosen = resolved(&m, &BTreeMap::new());
    let args = render_with(
        &m,
        &chosen,
        Some((mod_slot, Some("/models/mtp-shared.gguf"))),
    );
    assert!(has_pair(&args, "--spec-type", "draft-mtp"), "{args:?}");
    assert!(
        has_pair(&args, "--spec-draft-model", "/models/mtp-shared.gguf"),
        "{args:?}"
    );
}
