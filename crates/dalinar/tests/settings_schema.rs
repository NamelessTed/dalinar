//! The manifest's settings schema, as the Control API serves it — this is the
//! whole input to the generated Settings UI (ticket 07), so what the UI needs
//! has to be in this JSON, and what it must not use must not be.
//!
//! The rules are per Engine but never per Engine id: every declared setting
//! describes its own control, and the same assertions hold for the test
//! fixture and for the bundled llama.cpp manifest.

use dalinar::catalog::EngineManifest;
use dalinar::catalog::launch::{
    LaunchInputs, SettingValues, conflict_for, missing_setting_files, neutralize_conflicts, render,
    setting_states,
};
use dalinar::catalog::validate;
use dalinar::library;
use dalinar_testkit::TestHarness;
use dalinar_testkit::fakes::engines::{FAKE_ENGINE_MANIFEST, fake_engine_with};
use dalinar_testkit::fakes::gguf::{gguf, gguf_without_architecture};
use dalinar_testkit::fakes::model_source::{FakeModelSource, FakeRepo};
use dalinar_testkit::flows::{TINY_FILE, TINY_REPO};
use serde_json::{Value, json};

async fn settings_for(svc: &TestHarness, engine_id: &str) -> Vec<Value> {
    let detail: Value = svc.get_json(&format!("/api/engines/{engine_id}")).await;
    assert_eq!(detail["available"], true, "{engine_id} is in the Catalog");
    detail["settings"]
        .as_array()
        .unwrap_or_else(|| panic!("{engine_id} serves a settings schema: {detail}"))
        .clone()
}

/// Every setting says enough to draw a control without knowing the Engine.
fn assert_describable(settings: &[Value]) {
    assert!(!settings.is_empty(), "an Engine declares settings");
    let mut context_length = Vec::new();
    let mut tiers = Vec::new();

    for s in settings {
        let id = s["id"].as_str().unwrap();
        assert!(
            !s["name"].as_str().unwrap().trim().is_empty(),
            "{id} is labelled"
        );
        assert!(
            !s["description"].as_str().unwrap().trim().is_empty(),
            "{id} explains itself to the user"
        );
        assert!(
            s.get("args").is_none() && s.get("args_off").is_none(),
            "the flag template stays in the backend: {s}"
        );
        if let Some(options) = s["options"].as_array() {
            for o in options {
                assert!(o.get("args").is_none(), "and so does an option's: {o}");
                assert!(!o["label"].as_str().unwrap().trim().is_empty(), "{o}");
            }
        }

        match s["type"].as_str().expect("a setting type") {
            // a switch
            "toggle" => assert!(s["default"].is_boolean(), "{id} defaults on or off: {s}"),
            // a dropdown
            "enum" => {
                let options = s["options"]
                    .as_array()
                    .unwrap_or_else(|| panic!("{id} lists its choices: {s}"));
                assert!(!options.is_empty(), "{id}");
                let values: Vec<&str> = options
                    .iter()
                    .map(|o| o["value"].as_str().unwrap())
                    .collect();
                assert_eq!(values.len(), values.to_vec().len(), "{id} repeats a choice");
                assert!(
                    values.contains(&s["default"].as_str().unwrap_or_default()),
                    "{id} defaults to one of its choices: {s}"
                );
            }
            // a number field, or a slider when there is a step
            kind @ ("integer" | "float") => {
                let (min, max) = (&s["min"], &s["max"]);
                let (min, max) = (
                    min.as_f64()
                        .unwrap_or_else(|| panic!("{id} declares a range: {s}")),
                    max.as_f64()
                        .unwrap_or_else(|| panic!("{id} declares a range: {s}")),
                );
                assert!(min < max, "{id} range {min}..{max}");
                assert!(
                    (min..=max).contains(&s["default"].as_f64().unwrap_or(f64::NAN)),
                    "{id} default is inside its range: {s}"
                );
                if let Some(step) = s["step"].as_f64() {
                    assert!(step > 0.0, "{id} step {step}");
                }
                if kind == "integer" {
                    assert!(
                        s["default"].is_i64() || s["default"].is_u64(),
                        "{id} is a whole number: {s}"
                    );
                }
            }
            other => panic!("{id} has type `{other}` — the UI can't draw that"),
        }

        assert!(
            ["basic", "advanced"].contains(&s["tier"].as_str().expect("a tier")),
            "{id}"
        );
        tiers.push(s["tier"].as_str().unwrap());
        if s["role"].as_str() == Some("context_length") {
            context_length.push(id.to_string());
        }
    }

    // The context length is a setting like any other, but always a basic one.
    assert_eq!(
        context_length.len(),
        1,
        "exactly one setting is the context length"
    );
    let ctx = settings
        .iter()
        .find(|s| s["role"].as_str() == Some("context_length"))
        .unwrap();
    assert_eq!(ctx["tier"], "basic", "the context length is never hidden");
    assert_eq!(ctx["type"], "integer");
    assert!(
        ctx["unit"].as_str().is_some_and(|u| !u.is_empty()),
        "a token count says so: {ctx}"
    );
    // Both tiers are used, so the UI's split has something to split.
    assert!(
        tiers.contains(&"basic") && tiers.contains(&"advanced"),
        "{tiers:?}"
    );
}

#[tokio::test]
async fn every_declared_setting_describes_its_own_control() {
    let svc = TestHarness::builder().fake_engine().start().await;
    assert_describable(&settings_for(&svc, "fake-engine").await);
}

#[tokio::test]
async fn the_bundled_llama_cpp_settings_are_all_describable() {
    let svc = TestHarness::start().await;
    let settings = settings_for(&svc, "llama-cpp").await;
    assert_describable(&settings);

    // The values the Footprint Estimate (ticket 09) reads: their units are
    // what the memory maths multiplies by, so they are pinned here.
    let by_id = |id: &str| {
        settings
            .iter()
            .find(|s| s["id"] == id)
            .unwrap_or_else(|| panic!("llama.cpp declares a `{id}` setting"))
            .clone()
    };
    assert_eq!(by_id("context_length")["unit"], "tokens");
    assert_eq!(by_id("context_length")["default"], 32768);
    assert_eq!(by_id("cache_ram")["unit"], "MiB");
    assert_eq!(by_id("cache_ram")["default"], 8192);
    assert_eq!(by_id("gpu_layers")["unit"], "layers");
    assert_eq!(by_id("auto_fit")["type"], "toggle");
    assert_eq!(by_id("auto_fit")["tier"], "advanced");
    assert_eq!(by_id("parallel")["tier"], "basic");

    // The researched gaps closed on b12808 (research/llama-cpp.md): MoE
    // offload, CPU knobs, load modes, the spec-draft depth and sampling.
    // Every default is the upstream default or the researched value for
    // the 16 GB VRAM / 64 GB RAM class; the Engine decides what it would
    // decide anyway, so those are sent only when the user picks.
    let engine_default = |id: &str| {
        assert!(
            by_id(id)["engine_decides"].as_bool() == Some(true),
            "{id} mirrors the Engine's own default: {:#}",
            by_id(id)
        )
    };

    // MoE offload (docs/moe-cache.md): essential on a 16 GB card.
    assert_eq!(by_id("cpu_moe")["type"], "toggle");
    assert_eq!(by_id("cpu_moe")["default"], false);
    assert_eq!(by_id("n_cpu_moe")["type"], "integer");
    assert_eq!(by_id("n_cpu_moe")["default"], 0);
    assert_eq!(by_id("n_cpu_moe")["max"], 999);
    assert_eq!(by_id("n_cpu_ffn")["type"], "integer");
    assert_eq!(by_id("n_cpu_ffn")["default"], 0);
    assert_eq!(by_id("moe_cache_mib")["unit"], "MiB");
    // The researched band is 2048–8192 (docs/moe-cache.md + the upstream
    // tune script); a 16 GB card starts at the bottom of it.
    assert_eq!(by_id("moe_cache_mib")["default"], 2048);
    assert_eq!(by_id("moe_cache_cpu_share")["type"], "float");
    assert_eq!(by_id("moe_cache_cpu_share")["min"], 0.0);
    assert_eq!(by_id("moe_cache_cpu_share")["max"], 1.0);
    // The tune script sweeps shares 0/0.5/0.95 and the host experts are
    // not pinned under the default mmap load, so the middle share is the
    // researched starting point (docs/moe-cache.md).
    assert_eq!(by_id("moe_cache_cpu_share")["default"], 0.5);

    // CPU knobs: the Engine's own choice is to use all cores, so Dalinar
    // sends nothing unless the user picks (16 = what `auto` resolves to on
    // the desktop Host).
    assert_eq!(by_id("threads")["type"], "integer");
    engine_default("threads");
    assert_eq!(by_id("threads")["default"], 16);
    assert_eq!(by_id("threads_batch")["type"], "integer");
    engine_default("threads_batch");
    // --prio: low(-1) normal(0) medium(1) high(2) realtime(3), default 0.
    assert_eq!(by_id("prio")["type"], "integer");
    assert_eq!(by_id("prio")["min"], -1);
    assert_eq!(by_id("prio")["max"], 3);
    assert_eq!(by_id("prio")["default"], 0);

    // Loading/RAM (tools/server/README.md CLI table).
    let options_of = |id: &str| -> Vec<String> {
        by_id(id)["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|o| o["value"].as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(by_id("load_mode")["type"], "enum");
    assert_eq!(by_id("load_mode")["default"], "auto");
    assert_eq!(
        options_of("load_mode"),
        ["auto", "none", "mmap", "mlock", "mmap+mlock", "dio"]
            .map(str::to_string)
            .to_vec()
    );
    assert_eq!(by_id("lazy_mode")["type"], "enum");
    assert_eq!(by_id("lazy_mode")["default"], "auto");
    assert_eq!(
        options_of("lazy_mode"),
        ["on", "auto", "off"].map(str::to_string).to_vec()
    );

    // Speculative depth: default 3, DFlash-style drafts want 15
    // (docs/speculative.md; tools/server/README.md).
    assert_eq!(by_id("spec_draft_n_max")["type"], "integer");
    assert_eq!(by_id("spec_draft_n_max")["default"], 3);

    // Sampling: upstream defaults (tools/server/README.md), per-Model
    // values come from the Model's guide, so the Engine decides unless the
    // user picks.
    let sampling = [
        ("temperature", "float", 0.8),
        ("top_p", "float", 0.95),
        ("top_k", "integer", 40.0),
        ("min_p", "float", 0.05),
        ("repeat_penalty", "float", 1.0),
        ("presence_penalty", "float", 0.0),
        ("frequency_penalty", "float", 0.0),
    ];
    for (id, kind, default) in sampling {
        assert_eq!(by_id(id)["type"], kind, "{id}");
        assert_eq!(by_id(id)["default"].as_f64(), Some(default), "{id}");
        engine_default(id);
    }

    // The full upstream cache-type list (tools/server/README.md): the
    // quantized types plus f8_e4m3 (1 byte per element).
    for id in ["cache_type_k", "cache_type_v"] {
        let s = by_id(id);
        let f8 = s["options"]
            .as_array()
            .unwrap()
            .iter()
            .find(|o| o["value"] == "f8_e4m3")
            .unwrap_or_else(|| panic!("{id} offers f8_e4m3: {s:#}"));
        assert_eq!(f8["bytes_per_element"], 1.0, "{id}");
    }

    // The full b12808 --spec-type list: 13 engine values minus none (that
    // is "no speculative decoding", not a method).
    let detail: Value = svc.get_json("/api/engines/llama-cpp").await;
    let methods = detail["speculative_methods"].as_array().unwrap();
    assert_eq!(methods.len(), 12, "{detail:#}");
    let method = |id: &str| {
        methods
            .iter()
            .find(|m| m["id"] == id)
            .unwrap_or_else(|| panic!("no speculative method {id}: {detail:#}"))
    };
    // (id, kind, needs_drafter, support_level — the key is only sent for
    // anything but stable).
    let expected: [(&str, &str, bool, Option<&str>); 12] = [
        ("draft-mtp", "mtp", false, None),
        ("draft-simple", "draft_model", true, None),
        ("draft-eagle3", "eagle3", true, None),
        ("draft-dflash", "dflash", true, Some("beta")),
        ("draft-dflash2", "dflash", true, Some("beta")),
        ("draft-dspark", "dspark", true, Some("beta")),
        ("draft-lilicorr", "draft_model", true, Some("beta")),
        ("ngram-simple", "ngram", false, None),
        ("ngram-map-k", "ngram", false, None),
        ("ngram-map-k4v", "ngram", false, None),
        ("ngram-mod", "ngram", false, None),
        ("ngram-cache", "ngram", false, None),
    ];
    for (id, kind, drafter, level) in expected {
        let m = method(id);
        assert_eq!(m["kind"], kind, "{id}");
        assert_eq!(m["needs_drafter"].as_bool().unwrap(), drafter, "{id}");
        assert_eq!(m["support_level"].as_str(), level, "{id} ({m:#})");
    }
}

fn state<'a>(r: &'a Value, id: &str) -> &'a Value {
    r["settings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == id)
        .unwrap_or_else(|| panic!("no {id} state: {r:#}"))
}

async fn llama_options(svc: &TestHarness, settings: Value) -> Value {
    let resp = svc
        .post(
            "/api/setting-options",
            &json!({ "engine_id": "llama-cpp", "settings": settings }),
        )
        .await;
    assert_eq!(resp.status().as_u16(), 200);
    resp.json().await.unwrap()
}

/// The combinations llama.cpp refuses to start with are encoded as
/// conflicts (EC-07): a quantized V cache needs flash attention, and
/// lazy loading on needs a mapped load (docs/multi-gpu.md,
/// tools/server/README.md, both @ b12808).
#[tokio::test]
async fn the_bundled_llama_cpp_manifest_encodes_the_rejected_combos() {
    let svc = TestHarness::start().await;

    // Flash attention off: every quantized V choice carries the reason,
    // the floating-point ones don't.
    let r = llama_options(&svc, json!({ "flash_attention": "off" })).await;
    let quantized = ["q8_0", "q5_1", "q5_0", "q4_1", "q4_0", "iq4_nl"];
    for o in state(&r, "cache_type_v")["options"].as_array().unwrap() {
        let value = o["value"].as_str().unwrap();
        assert_eq!(
            o["conflict"].is_null(),
            !quantized.contains(&value),
            "cache_type_v {value}: {o}"
        );
        if quantized.contains(&value) {
            assert!(
                o["conflict"].as_str().unwrap().contains("flash attention"),
                "{o}"
            );
        }
    }
    // And the other direction: with a quantized V cache, only "off"
    // conflicts.
    let r = llama_options(&svc, json!({ "cache_type_v": "q8_0" })).await;
    for o in state(&r, "flash_attention")["options"].as_array().unwrap() {
        assert_eq!(o["conflict"].is_null(), o["value"] != "off", "{o}");
    }
    // The defaults (auto / f16) conflict with nothing.
    let r = llama_options(&svc, json!({})).await;
    for id in ["flash_attention", "cache_type_v"] {
        for o in state(&r, id)["options"].as_array().unwrap() {
            assert!(o["conflict"].is_null(), "{id} {o}");
        }
    }

    // Lazy loading on: the non-mapped load modes carry the reason.
    let r = llama_options(&svc, json!({ "lazy_mode": "on" })).await;
    for o in state(&r, "load_mode")["options"].as_array().unwrap() {
        let value = o["value"].as_str().unwrap();
        let mapped = value == "auto" || value == "mmap" || value == "mmap+mlock";
        assert_eq!(o["conflict"].is_null(), mapped, "load_mode {value}: {o}");
    }
    let r = llama_options(&svc, json!({ "load_mode": "dio" })).await;
    for o in state(&r, "lazy_mode")["options"].as_array().unwrap() {
        assert_eq!(o["conflict"].is_null(), o["value"] != "on", "{o}");
    }
}

#[tokio::test]
async fn the_context_length_is_named_by_the_profile_not_the_settings_map() {
    use dalinar_testkit::FakeDeviceProbe;
    use dalinar_testkit::fakes::devices::{fake_host, rx9060xt};
    use dalinar_testkit::flows::{TINY_FILE, TINY_REPO, download, install, tiny_source};
    let svc = TestHarness::builder()
        .fake_engine()
        .model_source(tiny_source())
        .device_probe(FakeDeviceProbe::new(fake_host(vec![rx9060xt(0)])))
        .start()
        .await;
    install(&svc, "fake-engine", "vulkan").await;
    let model = download(&svc, TINY_REPO, TINY_FILE).await;
    let resp = svc
        .post(
            "/api/launch-profiles",
            &serde_json::json!({
                "engine_id": "fake-engine",
                "build_id": "vulkan",
                "model_id": model,
                "devices": ["0000:03:00.0"],
                "context_length": 4096,
                "settings": { "context_length": 8192 },
            }),
        )
        .await;
    let status = resp.status().as_u16();
    let err: Value = resp.json().await.unwrap();
    assert_eq!(status, 422, "{err}");
    // Its own code, the same one an out-of-range context length gets.
    assert_eq!(err["error"]["code"], "invalid_context_length");
    assert!(
        err["error"]["message"]
            .as_str()
            .unwrap()
            .contains("context_length"),
        "{err}"
    );
}

/// Extra settings appended to the fake manifest by the conflict tests.
const TOGGLE_B_SETTINGS: &str = r#"
[[settings]]
id = "toggle_b"
name = "Toggle B"
description = "A second toggle."
tier = "advanced"
type = "toggle"
default = false
args = ["--toggle-b"]
"#;

const ENUM_B_SETTINGS: &str = r#"
[[settings]]
id = "enum_b"
name = "Enum B"
description = "A second enum."
tier = "advanced"
type = "enum"
default = "x"
options = [
  { value = "x", label = "X" },
  { value = "y", label = "Y" },
]
args = ["--enum-b", "{value}"]
"#;

/// The `auto` sentinel: an enum option whose value the engine accepts as-is,
/// rendered as the literal flag value.
const AUTO_CACHE_RAM: &str = r#"
[[settings]]
id = "cache_ram"
name = "Cache RAM"
description = "The KV cache in RAM."
tier = "advanced"
type = "enum"
default = "auto"
options = [
  { value = "auto", label = "Auto", args = ["--cache-ram", "{value}"] },
]
args = []
"#;

/// Conflict snippets appended to the fake manifest.
const VALID_CONFLICT: &str = r#"
[[conflicts]]
reason = "n-gram needs fast mode off"
a = { id = "fast_mode", values = ["false"] }
b = { id = "ngram", values = [] }
"#;

const CONFLICT_UNKNOWN_SETTING: &str = r#"
[[conflicts]]
reason = "x"
a = { id = "nope", values = ["true"] }
b = { id = "fast_mode", values = ["true"] }
"#;

const CONFLICT_METHOD_WITH_VALUES: &str = r#"
[[conflicts]]
reason = "x"
a = { id = "fast_mode", values = ["true"] }
b = { id = "ngram", values = ["1"] }
"#;

const CONFLICT_EMPTY_REASON: &str = r#"
[[conflicts]]
reason = ""
a = { id = "fast_mode", values = ["true"] }
b = { id = "cache_type", values = ["f16"] }
"#;

const CONFLICT_BAD_ENUM_VALUE: &str = r#"
[[conflicts]]
reason = "x"
a = { id = "cache_type", values = ["q4_0"] }
b = { id = "fast_mode", values = ["true"] }
"#;

/// The fake manifest plus an appended block.
fn parse_manifest(extra: &str) -> EngineManifest {
    toml::from_str(&(FAKE_ENGINE_MANIFEST.to_string() + extra)).unwrap()
}

#[test]
fn the_conflict_list_is_validated_with_the_manifest() {
    // A valid conflict is accepted: a setting side and a method side.
    let m = parse_manifest(VALID_CONFLICT);
    assert!(validate::validate(&m, "fake-engine").is_empty());

    // A conflict naming no setting or method is rejected with its path.
    let m = parse_manifest(CONFLICT_UNKNOWN_SETTING);
    assert!(
        validate::validate(&m, "fake-engine")
            .iter()
            .any(|p| p.path == "conflicts[0].a.id")
    );

    // A method side has no values.
    let m = parse_manifest(CONFLICT_METHOD_WITH_VALUES);
    assert!(
        validate::validate(&m, "fake-engine")
            .iter()
            .any(|p| p.path == "conflicts[0].b.values")
    );

    // An empty reason is rejected.
    let m = parse_manifest(CONFLICT_EMPTY_REASON);
    assert!(
        validate::validate(&m, "fake-engine")
            .iter()
            .any(|p| p.path == "conflicts[0].reason")
    );

    // An enum side must name one of the setting's options.
    let m = parse_manifest(CONFLICT_BAD_ENUM_VALUE);
    assert!(
        validate::validate(&m, "fake-engine")
            .iter()
            .any(|p| p.path == "conflicts[0].a.values")
    );
}

#[tokio::test]
async fn a_toggle_conflict_greys_out_the_value_the_launch_uses() {
    let svc = TestHarness::builder()
        .engine_manifest(fake_engine_with(|m| {
            m + TOGGLE_B_SETTINGS
                + r#"
[[conflicts]]
reason = "fast mode and toggle B can't both be on"
a = { id = "fast_mode", values = ["true"] }
b = { id = "toggle_b", values = ["true"] }
"#
        }))
        .start()
        .await;
    let resp = svc
        .post(
            "/api/setting-options",
            &serde_json::json!({
                "engine_id": "fake-engine",
                "settings": { "fast_mode": true, "toggle_b": true },
            }),
        )
        .await;
    let body: Value = resp.json().await.unwrap();
    let by_id = |id: &str| {
        body["settings"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["id"] == id)
            .unwrap()
    };
    // Both settings conflict, on the value the launch uses.
    assert_eq!(
        by_id("fast_mode")["conflict"],
        "fast mode and toggle B can't both be on"
    );
    assert_eq!(
        by_id("toggle_b")["conflict"],
        "fast mode and toggle B can't both be on"
    );
    // An unrelated setting is untouched.
    assert!(by_id("cache_type").get("conflict").is_none(), "{body}");
}

#[tokio::test]
async fn an_enum_conflict_greys_out_the_matching_option() {
    let svc = TestHarness::builder()
        .engine_manifest(fake_engine_with(|m| {
            m + ENUM_B_SETTINGS
                + r#"
[[conflicts]]
reason = "Q8_0 cache and enum B Y can't coexist"
a = { id = "cache_type", values = ["q8_0"] }
b = { id = "enum_b", values = ["y"] }
"#
        }))
        .start()
        .await;
    let resp = svc
        .post(
            "/api/setting-options",
            &serde_json::json!({
                "engine_id": "fake-engine",
                "settings": { "cache_type": "q8_0", "enum_b": "y" },
            }),
        )
        .await;
    let body: Value = resp.json().await.unwrap();
    let by_id = |id: &str| {
        body["settings"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["id"] == id)
            .unwrap()
    };
    // The setting's conflict is on the value the launch uses.
    assert_eq!(
        by_id("cache_type")["conflict"],
        "Q8_0 cache and enum B Y can't coexist"
    );
    assert_eq!(
        by_id("enum_b")["conflict"],
        "Q8_0 cache and enum B Y can't coexist"
    );
    // Each option is judged on its own value.
    let opt = |id: &str, value: &str| {
        by_id(id)["options"]
            .as_array()
            .unwrap()
            .iter()
            .find(|o| o["value"] == value)
            .unwrap()
    };
    assert_eq!(
        opt("cache_type", "q8_0")["conflict"],
        "Q8_0 cache and enum B Y can't coexist"
    );
    assert!(opt("cache_type", "f16").get("conflict").is_none(), "{body}");
    assert_eq!(
        opt("enum_b", "y")["conflict"],
        "Q8_0 cache and enum B Y can't coexist"
    );
    assert!(opt("enum_b", "x").get("conflict").is_none(), "{body}");
}

#[test]
fn a_method_conflict_only_flags_while_the_method_runs() {
    let m = parse_manifest(VALID_CONFLICT);
    // The values the launch would use.
    let mut now = SettingValues::new();
    now.insert("fast_mode".to_string(), serde_json::json!(false));
    now.insert("cache_type".to_string(), serde_json::json!("f16"));
    // fast_mode off + n-gram running -> the conflict.
    assert_eq!(
        conflict_for(
            &m,
            "fast_mode",
            &serde_json::json!(false),
            &now,
            Some("ngram"),
            None,
            None
        ),
        Some("n-gram needs fast mode off".to_string())
    );
    // The same setting on -> no conflict.
    assert_eq!(
        conflict_for(
            &m,
            "fast_mode",
            &serde_json::json!(true),
            &now,
            Some("ngram"),
            None,
            None
        ),
        None
    );
    // fast_mode off but the method is off -> no conflict.
    assert_eq!(
        conflict_for(
            &m,
            "fast_mode",
            &serde_json::json!(false),
            &now,
            None,
            None,
            None
        ),
        None
    );
}

/// EC-07 (ticket 45 follow-up): the grey-out is judged on the value the
/// launch uses — the user's, else the Model's `default_from_model`, else
/// the manifest default — not on the user's settings alone.
const QUANT_FROM_MODEL_CACHE: &str = "default_from_model = \"quantization\"";

#[tokio::test]
async fn a_conflict_greys_out_on_the_value_the_launch_uses_not_the_users_settings() {
    use dalinar_testkit::flows::{TINY_FILE, TINY_REPO, download, tiny_source};
    let svc = TestHarness::builder()
        .engine_manifest(fake_engine_with(|m|
            // The Model's quantization decides `cache_type`; its value
            // conflicts with the manifest default of `fast_mode`,
            // though no user setting names either.
            m.replacen(
                "id = \"cache_type\"",
                &("id = \"cache_type\"\n".to_owned() + QUANT_FROM_MODEL_CACHE),
                1,
            )
            .replacen(
                "{ value = \"auto\", label = \"Auto\", description = \"Let the Engine choose.\", args = [] },",
                &("{ value = \"auto\", label = \"Auto\", description = \"Let the Engine choose.\", args = [] },"
                    .to_owned() + " { value = \"q4_k_m\", label = \"Q4_K_M\" },"),
                1,
            )
            + r#"
[[conflicts]]
reason = "Q4 cache and fast mode can't coexist"
a = { id = "cache_type", values = ["q4_k_m"] }
b = { id = "fast_mode", values = ["true"] }
"#
        ))
        .model_source(tiny_source())
        .start()
        .await;
    let model = download(&svc, TINY_REPO, TINY_FILE).await;
    let body: Value = svc
        .post(
            "/api/setting-options",
            &serde_json::json!({
                "engine_id": "fake-engine",
                "model_id": model,
                "settings": {},
            }),
        )
        .await
        .json()
        .await
        .unwrap();
    let by_id = |id: &str| {
        body["settings"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["id"] == id)
            .unwrap()
    };
    // The Model's q4_k_m + the manifest's fast mode = the conflict,
    // even though the Profile set nothing.
    assert_eq!(
        by_id("cache_type")["conflict"],
        "Q4 cache and fast mode can't coexist"
    );
    assert_eq!(
        by_id("fast_mode")["conflict"],
        "Q4 cache and fast mode can't coexist"
    );
    let opt = |id: &str, value: &str| {
        by_id(id)["options"]
            .as_array()
            .unwrap()
            .iter()
            .find(|o| o["value"] == value)
            .unwrap()
    };
    assert_eq!(
        opt("cache_type", "q4_k_m")["conflict"],
        "Q4 cache and fast mode can't coexist"
    );
    assert!(opt("cache_type", "f16").get("conflict").is_none(), "{body}");
}

#[tokio::test]
async fn saving_a_profile_that_activates_both_sides_of_a_conflict_is_refused() {
    use dalinar_testkit::FakeDeviceProbe;
    use dalinar_testkit::fakes::devices::{fake_host, rx9060xt};
    use dalinar_testkit::flows::{TINY_FILE, TINY_REPO, download, install, tiny_source};
    let svc = TestHarness::builder()
        .engine_manifest(fake_engine_with(|m| {
            m + TOGGLE_B_SETTINGS
                + r#"
[[conflicts]]
reason = "fast mode and toggle B can't both be on"
a = { id = "fast_mode", values = ["true"] }
b = { id = "toggle_b", values = ["true"] }

[[conflicts]]
reason = "n-gram needs fast mode off"
a = { id = "fast_mode", values = ["false"] }
b = { id = "ngram", values = [] }
"#
        }))
        .model_source(tiny_source())
        .device_probe(FakeDeviceProbe::new(fake_host(vec![rx9060xt(0)])))
        .start()
        .await;
    install(&svc, "fake-engine", "vulkan").await;
    let model = download(&svc, TINY_REPO, TINY_FILE).await;
    let resp = svc
        .post(
            "/api/launch-profiles",
            &serde_json::json!({
                "engine_id": "fake-engine",
                "build_id": "vulkan",
                "model_id": model,
                "devices": ["0000:03:00.0"],
                "context_length": 4096,
                "settings": { "fast_mode": true, "toggle_b": true },
            }),
        )
        .await;
    let status = resp.status().as_u16();
    let err: Value = resp.json().await.unwrap();
    assert_eq!(status, 422, "{err}");
    // Its own code, and the reason the Engine gives.
    assert_eq!(err["error"]["code"], "setting_conflict");
    assert_eq!(
        err["error"]["message"],
        "fast mode and toggle B can't both be on"
    );

    // One side alone (toggle B's default is off) saves fine.
    let resp = svc
        .post(
            "/api/launch-profiles",
            &serde_json::json!({
                "engine_id": "fake-engine",
                "build_id": "vulkan",
                "model_id": model,
                "devices": ["0000:03:00.0"],
                "context_length": 4096,
                "settings": { "fast_mode": true },
            }),
        )
        .await;
    let status = resp.status().as_u16();
    let body: Value = resp.json().await.unwrap();
    assert_eq!(status, 201, "{body}");
}

#[test]
fn an_auto_sentinel_renders_as_the_literal_flag_value() {
    let m = parse_manifest(AUTO_CACHE_RAM);
    let mut settings = SettingValues::new();
    settings.insert("cache_ram".to_string(), serde_json::json!("auto"));
    let inputs = LaunchInputs {
        model: "/models/m.gguf",
        model_dir: "/models",
        models_dir: "/models",
        name: "test",
        settings: &settings,
        extra_args: &[],
        build: &m.builds[0],
        device_indices: &[],
        split: None,
        speculative: None,
        projector: None,
    };
    let cmd = render(&m, &inputs);
    assert!(
        cmd.args.contains(&"--cache-ram".to_string()),
        "{:?}",
        cmd.args
    );
    assert!(cmd.args.contains(&"auto".to_string()), "{:?}", cmd.args);
}

// --- EC-08: a conflict side may be a Split Mode --------------------------

/// A Split Mode side: `kind = "split_mode"`, the id names one of the
/// Engine's `multi_device.split_modes`, and it has no values (it is the
/// Split Mode the launch runs, or not).
const SPLIT_MODE_CONFLICT: &str = r#"
[[conflicts]]
reason = "tensor split needs flash attention on"
a = { id = "tensor", kind = "split_mode", values = [] }
b = { id = "fast_mode", values = ["false"] }
"#;

const SPLIT_MODE_UNKNOWN_ID: &str = r#"
[[conflicts]]
reason = "x"
a = { id = "column", kind = "split_mode", values = [] }
b = { id = "fast_mode", values = ["true"] }
"#;

const SPLIT_MODE_WITH_VALUES: &str = r#"
[[conflicts]]
reason = "x"
a = { id = "tensor", kind = "split_mode", values = ["layer"] }
b = { id = "fast_mode", values = ["true"] }
"#;

const SPLIT_MODE_BAD_KIND: &str = r#"
[[conflicts]]
reason = "x"
a = { id = "tensor", kind = "setting", values = [] }
b = { id = "fast_mode", values = ["true"] }
"#;

#[test]
fn split_mode_sides_are_validated_against_the_engines_split_modes() {
    // The fake Engine splits `layer` and `tensor`; the conflict is accepted.
    let m = parse_manifest(SPLIT_MODE_CONFLICT);
    let problems = validate::validate(&m, "fake-engine");
    assert!(problems.is_empty(), "{problems:?}");

    // A Split Mode id outside multi_device.split_modes is rejected, with
    // the manifest path.
    let m = parse_manifest(SPLIT_MODE_UNKNOWN_ID);
    assert!(
        validate::validate(&m, "fake-engine")
            .iter()
            .any(|p| p.path == "conflicts[0].a.id"),
        "{m:?}"
    );

    // A Split Mode side has no values.
    let m = parse_manifest(SPLIT_MODE_WITH_VALUES);
    assert!(
        validate::validate(&m, "fake-engine")
            .iter()
            .any(|p| p.path == "conflicts[0].a.values"),
        "{m:?}"
    );

    // `kind` only ever says "split_mode".
    let m = parse_manifest(SPLIT_MODE_BAD_KIND);
    assert!(
        validate::validate(&m, "fake-engine")
            .iter()
            .any(|p| p.path == "conflicts[0].a.kind"),
        "{m:?}"
    );
}

/// Spec review (the ec-08 area): the editor's Split Mode answer must name
/// one of the Engine's declared Split Modes — an unknown id is refused
/// instead of being read as "no split-mode conflict side active".
#[tokio::test]
async fn an_unknown_split_mode_in_setting_options_is_refused() {
    let svc = TestHarness::builder().fake_engine().start().await;
    let resp = svc
        .post(
            "/api/setting-options",
            &serde_json::json!({
                "engine_id": "fake-engine",
                "split_mode": "bogus",
            }),
        )
        .await;
    assert_eq!(resp.status().as_u16(), 400);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["code"], "invalid_split_mode", "{body}");
    assert_eq!(
        body["error"]["message"], "Fake Engine has no Split Mode `bogus`",
        "{body}"
    );
}

/// (EC-09) An enum option's Model file: `file` names a file in the
/// Model's directory (a relative path); `{file}` in the args that render
/// for the option carries the Model's copy of it as a container path.
const FILE_SETTING: &str = r#"
[[settings]]
id = "table_file"
name = "Table file"
description = "A standalone table the Model's directory carries."
tier = "advanced"
type = "enum"
default = "off"
options = [
  { value = "off", label = "Off", args = [] },
  { value = "q8", label = "Q8_0 table", file = "engram/table-Q8_0.gguf_file" },
]
args = ["--ple", "{file}"]
"#;

const FILE_IN_TOGGLE_ARGS: &str = r#"
[[settings]]
id = "ft_toggle"
name = "File toggle"
description = "x"
tier = "advanced"
type = "toggle"
default = false
args = ["--ple", "{file}"]
"#;

const FILE_IN_ARGS_OFF: &str = r#"
[[settings]]
id = "ft_off"
name = "File off"
description = "x"
tier = "advanced"
type = "toggle"
default = true
args = ["--on"]
args_off = ["--off", "{file}"]
"#;

const FILE_IN_OPTION_ARGS_WITHOUT_FILE: &str = r#"
[[settings]]
id = "ft_no_file"
name = "File without"
description = "x"
tier = "advanced"
type = "enum"
default = "a"
options = [
  { value = "a", label = "A", args = ["--ple", "{file}"] },
]
"#;

const FILE_NOT_RENDERED: &str = r#"
[[settings]]
id = "ft_unrendered"
name = "File unrendered"
description = "x"
tier = "advanced"
type = "enum"
default = "a"
options = [
  { value = "a", label = "A", file = "engram/t.gguf_file" },
]
args = ["--ple"]
"#;

const FILE_MISSING_ON_OPTION: &str = r#"
[[settings]]
id = "ft_missing"
name = "File missing"
description = "x"
tier = "advanced"
type = "enum"
default = "a"
options = [
  { value = "a", label = "A" },
]
args = ["--ple", "{file}"]
"#;

const FILE_ABSOLUTE_PATH: &str = r#"
[[settings]]
id = "ft_abs"
name = "File abs"
description = "x"
tier = "advanced"
type = "enum"
default = "a"
options = [
  { value = "a", label = "A", file = "/engram/t.gguf_file" },
]
args = ["--ple", "{file}"]
"#;

const FILE_PARENT_SEGMENT: &str = r#"
[[settings]]
id = "ft_dotdot"
name = "File dotdot"
description = "x"
tier = "advanced"
type = "enum"
default = "a"
options = [
  { value = "a", label = "A", file = "a/../t.gguf_file" },
]
args = ["--ple", "{file}"]
"#;

#[test]
fn an_enum_option_carries_a_model_file() {
    let m = parse_manifest(FILE_SETTING);
    assert!(validate::validate(&m, "fake-engine").is_empty());

    // The chosen table renders as `{file}`: the container path in the
    // Model's folder.
    let mut chosen = SettingValues::new();
    chosen.insert("table_file".to_string(), serde_json::json!("q8"));
    let inputs = LaunchInputs {
        model: "/models/m.gguf",
        model_dir: "/models",
        models_dir: "/models",
        name: "test",
        settings: &chosen,
        extra_args: &[],
        build: &m.builds[0],
        device_indices: &[],
        split: None,
        speculative: None,
        projector: None,
    };
    let cmd = render(&m, &inputs);
    let i = cmd
        .args
        .iter()
        .position(|a| a == "--ple")
        .unwrap_or_else(|| panic!("--ple renders: {:?}", cmd.args));
    assert_eq!(
        cmd.args[i + 1],
        "/models/engram/table-Q8_0.gguf_file",
        "{:?}",
        cmd.args
    );

    // Off (the default) sends no flag at all.
    let mut off = SettingValues::new();
    off.insert("table_file".to_string(), serde_json::json!("off"));
    let inputs = LaunchInputs {
        model: "/models/m.gguf",
        model_dir: "/models",
        models_dir: "/models",
        name: "test",
        settings: &off,
        extra_args: &[],
        build: &m.builds[0],
        device_indices: &[],
        split: None,
        speculative: None,
        projector: None,
    };
    let cmd = render(&m, &inputs);
    assert!(!cmd.args.iter().any(|a| a == "--ple"), "{:?}", cmd.args);
}

#[test]
fn the_option_file_is_validated_strictly() {
    // A toggle's args (or args_off) never render a Model file.
    let m = parse_manifest(FILE_IN_TOGGLE_ARGS);
    assert!(
        validate::validate(&m, "fake-engine")
            .iter()
            .any(|p| p.path == "settings.ft_toggle.args"),
        "{m:?}"
    );
    let m = parse_manifest(FILE_IN_ARGS_OFF);
    assert!(
        validate::validate(&m, "fake-engine")
            .iter()
            .any(|p| p.path == "settings.ft_off.args_off"),
        "{m:?}"
    );
    // An option's own `{file}` without a declared file.
    let m = parse_manifest(FILE_IN_OPTION_ARGS_WITHOUT_FILE);
    assert!(
        validate::validate(&m, "fake-engine")
            .iter()
            .any(|p| p.path == "settings.ft_no_file.options.a.file"),
        "{m:?}"
    );
    // A declared file the option's rendered args never use.
    let m = parse_manifest(FILE_NOT_RENDERED);
    assert!(
        validate::validate(&m, "fake-engine")
            .iter()
            .any(|p| p.path == "settings.ft_unrendered.options.a.file"),
        "{m:?}"
    );
    // The setting's args use `{file}`: every option without its own args
    // declares a file.
    let m = parse_manifest(FILE_MISSING_ON_OPTION);
    assert!(
        validate::validate(&m, "fake-engine")
            .iter()
            .any(|p| p.path == "settings.ft_missing.options.a.file"),
        "{m:?}"
    );
    // A Model file path is relative to the Model's directory: no absolute
    // paths, no `..`.
    let m = parse_manifest(FILE_ABSOLUTE_PATH);
    assert!(
        validate::validate(&m, "fake-engine")
            .iter()
            .any(|p| p.path == "settings.ft_abs.options.a.file"),
        "{m:?}"
    );
    let m = parse_manifest(FILE_PARENT_SEGMENT);
    assert!(
        validate::validate(&m, "fake-engine")
            .iter()
            .any(|p| p.path == "settings.ft_dotdot.options.a.file"),
        "{m:?}"
    );
}

/// A Library record whose files are `files` (EC-09's file checks).
fn record_with_files(files: &[&str]) -> library::ModelRecord {
    let mut rec = model_record("Tiny F16", Some("F16"), Some("llama"));
    rec.files = files
        .iter()
        .map(|name| library::ModelFile {
            name: (*name).to_string(),
            size_bytes: 1,
            sha256: "0".repeat(64),
        })
        .collect();
    rec
}

/// The Profile save's check: the files the chosen options need from the
/// Model, that the Model does not have.
#[test]
fn the_save_check_names_the_model_files_a_choice_needs() {
    let m = parse_manifest(FILE_SETTING);
    let values = |v: &str| {
        let mut s = SettingValues::new();
        s.insert("table_file".to_string(), serde_json::json!(v));
        s
    };
    let have = record_with_files(&["engram/table-Q8_0.gguf_file"]);
    assert!(
        missing_setting_files(&m, &values("q8"), &have).is_empty(),
        "the Model carries the table"
    );
    let lack = record_with_files(&["other.gguf"]);
    let problems = missing_setting_files(&m, &values("q8"), &lack);
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(
        problems[0].contains("engram/table-Q8_0.gguf_file"),
        "{problems:?}"
    );
    // Off needs no file.
    assert!(
        missing_setting_files(&m, &values("off"), &lack).is_empty(),
        "off loads nothing"
    );
}

/// The editor's half of the same check: with a Model in the draft, an
/// option whose file the Model lacks is greyed out with the file named;
/// without a Model the option stays available (the save checks it).
#[test]
fn the_editor_greys_out_an_option_whose_file_the_model_lacks() {
    let m = parse_manifest(FILE_SETTING);
    let empty = SettingValues::new();
    let option_state = |rec: Option<&library::ModelRecord>| {
        let states = setting_states(&m, &empty, &empty, None, rec);
        let st = states
            .iter()
            .find(|s| s.id == "table_file")
            .unwrap_or_else(|| panic!("no table_file state: {states:?}"));
        st.options
            .iter()
            .find(|o| o.value == "q8")
            .unwrap_or_else(|| panic!("no q8 option: {st:?}"))
            .clone()
    };
    let lack = record_with_files(&["other.gguf"]);
    let o = option_state(Some(&lack));
    assert!(!o.applies, "{o:?}");
    assert!(
        o.reason
            .as_deref()
            .unwrap()
            .contains("engram/table-Q8_0.gguf_file"),
        "{o:?}"
    );
    let have = record_with_files(&["engram/table-Q8_0.gguf_file"]);
    assert!(
        option_state(Some(&have)).applies,
        "{:?}",
        option_state(Some(&have))
    );
    assert!(option_state(None).applies, "{:?}", option_state(None));
}

#[tokio::test]
async fn a_model_without_the_option_file_greys_the_option_out() {
    use dalinar_testkit::flows::{download, tiny_source};
    let svc = TestHarness::builder()
        .engine_manifest(fake_engine_with(|m| m + FILE_SETTING))
        .model_source(tiny_source())
        .start()
        .await;
    let model = download(&svc, TINY_REPO, TINY_FILE).await;
    let body: Value = svc
        .post(
            "/api/setting-options",
            &serde_json::json!({
                "engine_id": "fake-engine",
                "model_id": model,
            }),
        )
        .await
        .json()
        .await
        .unwrap();
    let st = body["settings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == "table_file")
        .unwrap_or_else(|| panic!("no table_file state: {body:#?}"));
    let option = |v: &str| {
        st["options"]
            .as_array()
            .unwrap()
            .iter()
            .find(|o| o["value"] == v)
            .unwrap_or_else(|| panic!("no option {v}: {st:#?}"))
    };
    // The downloaded Model has no engram table: the option is greyed with
    // the missing file named...
    assert_eq!(option("q8")["applies"], false, "{st:#?}");
    assert!(
        option("q8")["reason"]
            .as_str()
            .unwrap()
            .contains("engram/table-Q8_0.gguf_file"),
        "{st:#?}"
    );
    // ...and the file-less option stays available.
    assert_eq!(option("off")["applies"], true, "{st:#?}");
}

#[tokio::test]
async fn a_split_mode_conflict_greys_out_the_setting_and_the_split_mode_row() {
    let svc = TestHarness::builder()
        .engine_manifest(fake_engine_with(|m| m + SPLIT_MODE_CONFLICT))
        .start()
        .await;
    let body: Value = svc
        .post(
            "/api/setting-options",
            &serde_json::json!({
                "engine_id": "fake-engine",
                "settings": { "fast_mode": false },
                "split_mode": "tensor",
            }),
        )
        .await
        .json()
        .await
        .unwrap();
    let by_id = |id: &str| {
        body["settings"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["id"] == id)
            .unwrap()
    };
    let row = |id: &str| {
        body["split_modes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["id"] == id)
            .unwrap_or_else(|| panic!("no split mode row {id}: {body:#}"))
    };
    // The draft runs the tensor split: the setting carries the reason...
    assert_eq!(
        by_id("fast_mode")["conflict"],
        "tensor split needs flash attention on"
    );
    // ...and the Split Mode rows carry it: `tensor` (choosing it hits
    // the conflict), `layer` not.
    assert_eq!(
        row("tensor")["conflict"],
        "tensor split needs flash attention on"
    );
    assert!(row("layer").get("conflict").is_none(), "{body:#}");

    // The other direction: the draft splits `layer` — nothing greys out
    // the setting.
    let body: Value = svc
        .post(
            "/api/setting-options",
            &serde_json::json!({
                "engine_id": "fake-engine",
                "settings": { "fast_mode": false },
                "split_mode": "layer",
            }),
        )
        .await
        .json()
        .await
        .unwrap();
    let by_id = |id: &str| {
        body["settings"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["id"] == id)
            .unwrap()
    };
    assert!(by_id("fast_mode").get("conflict").is_none(), "{body:#}");

    // Unset: the manifest default (the first Split Mode, `layer`) answers,
    // so the setting stays clean.
    let body: Value = svc
        .post(
            "/api/setting-options",
            &serde_json::json!({ "engine_id": "fake-engine", "settings": { "fast_mode": false } }),
        )
        .await
        .json()
        .await
        .unwrap();
    let by_id = |id: &str| {
        body["settings"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["id"] == id)
            .unwrap()
    };
    assert!(by_id("fast_mode").get("conflict").is_none(), "{body:#}");
}

#[tokio::test]
async fn saving_a_profile_whose_split_mode_conflicts_is_refused() {
    use dalinar_testkit::FakeDeviceProbe;
    use dalinar_testkit::fakes::devices::{fake_host, rx9060xt};
    use dalinar_testkit::flows::{TINY_FILE, TINY_REPO, download, install, tiny_source};
    let svc = TestHarness::builder()
        .engine_manifest(fake_engine_with(|m| m + SPLIT_MODE_CONFLICT))
        .model_source(tiny_source())
        .device_probe(FakeDeviceProbe::new(fake_host(vec![
            rx9060xt(0),
            rx9060xt(1),
        ])))
        .start()
        .await;
    install(&svc, "fake-engine", "rocm").await;
    let model = download(&svc, TINY_REPO, TINY_FILE).await;
    let resp = svc
        .post(
            "/api/launch-profiles",
            &serde_json::json!({
                "engine_id": "fake-engine",
                "build_id": "rocm",
                "model_id": model,
                "devices": ["0000:03:00.0", "0000:04:00.0"],
                "split_mode": "tensor",
                "context_length": 4096,
                "settings": { "fast_mode": false },
            }),
        )
        .await;
    let status = resp.status().as_u16();
    let err: Value = resp.json().await.unwrap();
    assert_eq!(status, 422, "{err}");
    assert_eq!(err["error"]["code"], "setting_conflict");
    assert_eq!(
        err["error"]["message"],
        "tensor split needs flash attention on"
    );

    // The same Profile splitting `layer` saves fine.
    let resp = svc
        .post(
            "/api/launch-profiles",
            &serde_json::json!({
                "engine_id": "fake-engine",
                "build_id": "rocm",
                "model_id": model,
                "devices": ["0000:03:00.0", "0000:04:00.0"],
                "split_mode": "layer",
                "context_length": 4096,
                "settings": { "fast_mode": false },
            }),
        )
        .await;
    let status = resp.status().as_u16();
    let body: Value = resp.json().await.unwrap();
    assert_eq!(status, 201, "{body}");
}

#[test]
fn the_footprint_estimate_ignores_a_split_mode_conflict() {
    let m = parse_manifest(SPLIT_MODE_CONFLICT);
    let mut values = SettingValues::new();
    values.insert("fast_mode".to_string(), serde_json::json!(false));
    // The launch runs the conflicting split: the estimate prices the
    // non-conflict path (the setting falls back to its default) and says
    // what it ignored.
    let (out, ignored) = neutralize_conflicts(&m, &values, None, Some("tensor"), None);
    assert_eq!(
        ignored,
        vec!["tensor split needs flash attention on".to_string()]
    );
    assert_eq!(
        out.get("fast_mode"),
        Some(&serde_json::json!(true)),
        "{out:?}"
    );
    // The manifest-default split `layer` (unset) conflicts with nothing.
    let (out, ignored) = neutralize_conflicts(&m, &values, None, None, None);
    assert!(ignored.is_empty(), "{ignored:?}");
    assert_eq!(
        out.get("fast_mode"),
        Some(&serde_json::json!(false)),
        "{out:?}"
    );
}

// --- EC-08 batch 2a: a conflict side may be a Model predicate ----------------

/// A Model-predicate side: `kind = "model"`, `attr` names the Model's own
/// stated attribute (`architecture` = the GGUF `general.architecture` its
/// Library record carries, `quantization` = the label in its name or header),
/// and `values` are the values the Engine refuses next to the other side.
/// The reason is llama.cpp's own (docs/multi-gpu.md @ b12679:
/// `LLAMA_SPLIT_MODE_TENSOR not implemented for architecture`, which it
/// reports for MoE/hybrid/state-space Models — DeepSeek2, Jamba, Mamba2,
/// Grok, MPT, OLMoE, Nemotron-H, Granite-Hybrid, Minimax-M2, Mistral4, …)
/// (https://github.com/ggml-org/llama.cpp/blob/b12679/docs/multi-gpu.md).
const MODEL_ARCH_CONFLICT: &str = r#"
[[conflicts]]
reason = "tensor split is not implemented for this architecture"
a = { id = "tensor", kind = "split_mode", values = [] }
b = { kind = "model", attr = "architecture", values = ["deepseek2", "jamba", "mamba2"] }
"#;

/// The same shape on the Model's quantization: llama.cpp's `--fit`/KV rules
/// show the Engine judging a Model's quantization next to a cache setting
/// (tools/server/README.md @ b12808); the fake Engine's wording stands in.
const MODEL_QUANT_CONFLICT: &str = r#"
[[conflicts]]
reason = "a q8_0 cache needs a quantized Model"
a = { id = "cache_type", values = ["q8_0"] }
b = { kind = "model", attr = "quantization", values = ["f16"] }
"#;

const MODEL_SIDE_UNKNOWN_ATTR: &str = r#"
[[conflicts]]
reason = "x"
a = { id = "fast_mode", values = ["true"] }
b = { kind = "model", attr = "family", values = ["qwen"] }
"#;

const MODEL_SIDE_WITH_ID: &str = r#"
[[conflicts]]
reason = "x"
a = { id = "fast_mode", values = ["true"] }
b = { id = "cache_type", kind = "model", attr = "architecture", values = ["moe"] }
"#;

const MODEL_SIDE_WITHOUT_VALUES: &str = r#"
[[conflicts]]
reason = "x"
a = { id = "fast_mode", values = ["true"] }
b = { kind = "model", attr = "architecture", values = [] }
"#;

const MODEL_SIDE_BAD_VALUE: &str = r#"
[[conflicts]]
reason = "x"
a = { id = "fast_mode", values = ["true"] }
b = { kind = "model", attr = "architecture", values = ["Deep Seek"] }
"#;

const ATTR_ON_A_SETTING_SIDE: &str = r#"
[[conflicts]]
reason = "x"
a = { id = "fast_mode", attr = "architecture", values = ["true"] }
b = { id = "cache_type", values = ["f16"] }
"#;

const MODEL_SIDE_ARCH_UNAVAILABLE: &str = r#"
[[conflicts]]
reason = "x"
a = { id = "fast_mode", values = ["true"] }
b = { kind = "model", attr = "architecture", values = ["jamba"] }
"#;

#[test]
fn model_predicate_sides_are_validated_against_the_model_vocabulary() {
    // A Model side naming architectures the Engine could meet is accepted.
    let m = parse_manifest(MODEL_ARCH_CONFLICT);
    let problems = validate::validate(&m, "fake-engine");
    assert!(problems.is_empty(), "{problems:?}");
    let m = parse_manifest(MODEL_QUANT_CONFLICT);
    assert!(validate::validate(&m, "fake-engine").is_empty(), "{m:?}");

    // An unknown attribute is a manifest error naming the path, not a
    // TOML parse failure.
    let m = parse_manifest(MODEL_SIDE_UNKNOWN_ATTR);
    assert!(
        validate::validate(&m, "fake-engine")
            .iter()
            .any(|p| p.path == "conflicts[0].b.attr"),
        "{m:?}"
    );

    // A Model side names no setting/method id.
    let m = parse_manifest(MODEL_SIDE_WITH_ID);
    assert!(
        validate::validate(&m, "fake-engine")
            .iter()
            .any(|p| p.path == "conflicts[0].b.id"),
        "{m:?}"
    );

    // It needs the values of the attribute that trigger it.
    let m = parse_manifest(MODEL_SIDE_WITHOUT_VALUES);
    assert!(
        validate::validate(&m, "fake-engine")
            .iter()
            .any(|p| p.path == "conflicts[0].b.values"),
        "{m:?}"
    );

    // Values are plain lowercase names (a Model name spelled with spaces
    // or capitals could never be met).
    let m = parse_manifest(MODEL_SIDE_BAD_VALUE);
    assert!(
        validate::validate(&m, "fake-engine")
            .iter()
            .any(|p| p.path == "conflicts[0].b.values"),
        "{m:?}"
    );

    // `attr` only belongs on a Model side.
    let m = parse_manifest(ATTR_ON_A_SETTING_SIDE);
    assert!(
        validate::validate(&m, "fake-engine")
            .iter()
            .any(|p| p.path == "conflicts[0].a.attr"),
        "{m:?}"
    );

    // An architecture this Engine never accepts can never fire.
    let m = parse_manifest_with_models(MODEL_SIDE_ARCH_UNAVAILABLE);
    assert!(
        validate::validate(&m, "fake-engine")
            .iter()
            .any(|p| p.path == "conflicts[0].b.values"),
        "{m:?}"
    );
}

/// The fake manifest, its `[models]` restricted to two architectures.
fn parse_manifest_with_models(extra: &str) -> EngineManifest {
    toml::from_str(
        &(FAKE_ENGINE_MANIFEST
            .to_string()
            .replace(
                "[models]\nformats = [\"gguf\", \"safetensors\"]",
                "[models]\nformats = [\"gguf\", \"safetensors\"]\narchitectures = [\"llama\", \"qwen3\"]",
            )
        + extra)
    )
    .unwrap()
}

/// The Model shapes a Model-predicate side judges, each in its own repo
/// (the Library keys Models by Family, so one repo serves one Model):
/// dense + quantized (`llama`/Q4_K_M, the tiny one), a MoE/hybrid
/// architecture the Engine refuses tensor split for (`jamba`), an
/// unquantized one (an F16 header), and one whose header states no
/// architecture and no quantization at all.
const JAMBA_REPO: &str = "dalinar-test/Jamba-GGUF";
const JAMBA_FILE: &str = "jamba-Q4_K_M.gguf";
const F16_REPO: &str = "dalinar-test/F16-GGUF";
const F16_FILE: &str = "tiny-F16.gguf";
const BARE_REPO: &str = "dalinar-test/Bare-GGUF";
const BARE_FILE: &str = "tiny-bare.gguf";

fn shaped_source() -> FakeModelSource {
    FakeModelSource::new()
        .with(
            FakeRepo::new(TINY_REPO)
                .base_model("dalinar-test/Tiny")
                .gguf(TINY_FILE, gguf("llama").file_type(15).filler(4_000)),
        )
        .with(
            FakeRepo::new(JAMBA_REPO)
                .base_model("dalinar-test/Jamba")
                .gguf(JAMBA_FILE, gguf("jamba").file_type(15).filler(4_000)),
        )
        .with(
            FakeRepo::new(F16_REPO)
                .base_model("dalinar-test/F16")
                .gguf(F16_FILE, gguf("llama").file_type(1).filler(4_000)),
        )
        .with(
            FakeRepo::new(BARE_REPO)
                .base_model("dalinar-test/Bare")
                .gguf(BARE_FILE, gguf_without_architecture()),
        )
}

/// The `split_modes` row for an id, from a setting-options reply.
fn split_row(body: &Value, id: &str) -> Value {
    body["split_modes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == id)
        .cloned()
        .unwrap_or_else(|| panic!("no split mode row {id}: {body:#}"))
}

async fn options_body(svc: &TestHarness, body: &Value) -> Value {
    svc.post("/api/setting-options", body)
        .await
        .json()
        .await
        .unwrap()
}

#[tokio::test]
async fn a_model_architecture_conflict_greys_out_the_split_mode_row_and_refuses_the_save() {
    use dalinar_testkit::FakeDeviceProbe;
    use dalinar_testkit::fakes::devices::{fake_host, rx9060xt};
    use dalinar_testkit::flows::download;
    use dalinar_testkit::flows::install;
    let svc = TestHarness::builder()
        .engine_manifest(fake_engine_with(|m| m + MODEL_ARCH_CONFLICT))
        .model_source(shaped_source())
        .device_probe(FakeDeviceProbe::new(fake_host(vec![
            rx9060xt(0),
            rx9060xt(1),
        ])))
        .start()
        .await;
    install(&svc, "fake-engine", "rocm").await;
    let hybrid = download(&svc, JAMBA_REPO, JAMBA_FILE).await;

    // The editor judges the Model being edited: choosing the tensor split
    // for a `jamba` Model hits the conflict, so the row carries the Engine's
    // reason (no setting is involved on either side).
    let body = options_body(
        &svc,
        &serde_json::json!({
            "engine_id": "fake-engine",
            "model_id": hybrid,
            "settings": {},
            "split_mode": "tensor",
        }),
    )
    .await;
    assert_eq!(
        split_row(&body, "tensor")["conflict"],
        "tensor split is not implemented for this architecture",
        "{body:#}"
    );
    assert!(
        split_row(&body, "layer").get("conflict").is_none(),
        "{body:#}"
    );

    // The save refuses it too, with the same reason.
    let resp = svc
        .post(
            "/api/launch-profiles",
            &serde_json::json!({
                "engine_id": "fake-engine",
                "build_id": "rocm",
                "model_id": hybrid,
                "devices": ["0000:03:00.0", "0000:04:00.0"],
                "split_mode": "tensor",
                "context_length": 4096,
            }),
        )
        .await;
    let status = resp.status().as_u16();
    let err: Value = resp.json().await.unwrap();
    assert_eq!(status, 422, "{err}");
    assert_eq!(err["error"]["code"], "setting_conflict");
    assert_eq!(
        err["error"]["message"],
        "tensor split is not implemented for this architecture"
    );
}

#[tokio::test]
async fn a_dense_model_does_not_grey_out_the_split_the_conflict_names() {
    use dalinar_testkit::flows::{TINY_FILE, download, tiny_source};
    let svc = TestHarness::builder()
        .engine_manifest(fake_engine_with(|m| m + MODEL_ARCH_CONFLICT))
        .model_source(tiny_source())
        .start()
        .await;
    // The same manifest, a `llama` (dense) Model: nothing to grey out.
    let dense = download(&svc, TINY_REPO, TINY_FILE).await;
    let body = options_body(
        &svc,
        &serde_json::json!({
            "engine_id": "fake-engine",
            "model_id": dense,
            "settings": {},
            "split_mode": "tensor",
        }),
    )
    .await;
    assert!(
        split_row(&body, "tensor").get("conflict").is_none(),
        "{body:#}"
    );
}

#[tokio::test]
async fn a_model_that_states_no_architecture_is_left_un_greyed() {
    use dalinar_testkit::FakeDeviceProbe;
    use dalinar_testkit::fakes::devices::{fake_host, rx9060xt};
    use dalinar_testkit::flows::{download, install};
    let svc = TestHarness::builder()
        .engine_manifest(fake_engine_with(|m| m + MODEL_ARCH_CONFLICT))
        .model_source(shaped_source())
        .device_probe(FakeDeviceProbe::new(fake_host(vec![
            rx9060xt(0),
            rx9060xt(1),
        ])))
        .start()
        .await;
    install(&svc, "fake-engine", "rocm").await;
    let bare = download(&svc, BARE_REPO, BARE_FILE).await;
    // Honest uncertainty: the Engine's own startup error stays the backstop,
    // so the row is not greyed and the Profile still saves.
    let body = options_body(
        &svc,
        &serde_json::json!({
            "engine_id": "fake-engine",
            "model_id": bare,
            "settings": {},
            "split_mode": "tensor",
        }),
    )
    .await;
    assert!(
        split_row(&body, "tensor").get("conflict").is_none(),
        "{body:#}"
    );

    let resp = svc
        .post(
            "/api/launch-profiles",
            &serde_json::json!({
                "engine_id": "fake-engine",
                "build_id": "rocm",
                "model_id": bare,
                "devices": ["0000:03:00.0"],
                "split_mode": "tensor",
                "context_length": 4096,
            }),
        )
        .await;
    let status = resp.status().as_u16();
    let body: Value = resp.json().await.unwrap();
    assert_eq!(status, 201, "{body}");
}

#[tokio::test]
async fn a_model_quantization_conflict_fires_for_an_unquantized_model_only() {
    use dalinar_testkit::FakeDeviceProbe;
    use dalinar_testkit::fakes::devices::{fake_host, rx9060xt};
    use dalinar_testkit::flows::download;
    use dalinar_testkit::flows::install;
    let svc = TestHarness::builder()
        .engine_manifest(fake_engine_with(|m| m + MODEL_QUANT_CONFLICT))
        .model_source(shaped_source())
        .device_probe(FakeDeviceProbe::new(fake_host(vec![
            rx9060xt(0),
            rx9060xt(1),
        ])))
        .start()
        .await;
    install(&svc, "fake-engine", "rocm").await;
    let setting_by_id = |body: &Value, id: &str| -> Value {
        body["settings"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["id"] == id)
            .cloned()
            .unwrap_or_else(|| panic!("no {id} state: {body:#}"))
    };
    let option_by_value = |body: &Value, id: &str, value: &str| -> Value {
        setting_by_id(body, id)["options"]
            .as_array()
            .unwrap()
            .iter()
            .find(|o| o["value"] == value)
            .cloned()
            .unwrap_or_else(|| panic!("no {id} option {value}: {body:#}"))
    };

    // An unquantized (F16) Model + the q8_0 cache option: the Engine's
    // reason lands on the setting and on that option.
    let unquantized = download(&svc, F16_REPO, F16_FILE).await;
    let body = options_body(
        &svc,
        &serde_json::json!({
            "engine_id": "fake-engine",
            "model_id": unquantized,
            "settings": { "cache_type": "q8_0" },
        }),
    )
    .await;
    assert_eq!(
        setting_by_id(&body, "cache_type")["conflict"],
        "a q8_0 cache needs a quantized Model",
        "{body:#}"
    );
    assert_eq!(
        option_by_value(&body, "cache_type", "q8_0")["conflict"],
        "a q8_0 cache needs a quantized Model",
        "{body:#}"
    );
    assert!(
        option_by_value(&body, "cache_type", "f16")
            .get("conflict")
            .is_none(),
        "{body:#}"
    );

    // The same draft with a quantized (Q4_K_M) Model: nothing to refuse.
    let quantized = download(&svc, TINY_REPO, TINY_FILE).await;
    let body = options_body(
        &svc,
        &serde_json::json!({
            "engine_id": "fake-engine",
            "model_id": quantized,
            "settings": { "cache_type": "q8_0" },
        }),
    )
    .await;
    assert!(
        setting_by_id(&body, "cache_type").get("conflict").is_none(),
        "{body:#}"
    );

    // Saving a Profile that puts the q8_0 cache next to an unquantized
    // Model is refused with the same reason; the quantized Model's copy
    // of the Profile saves.
    let resp = svc
        .post(
            "/api/launch-profiles",
            &serde_json::json!({
                "engine_id": "fake-engine",
                "build_id": "rocm",
                "model_id": unquantized,
                "devices": ["0000:03:00.0", "0000:04:00.0"],
                "split_mode": "layer",
                "context_length": 4096,
                "settings": { "cache_type": "q8_0" },
            }),
        )
        .await;
    let status = resp.status().as_u16();
    let err: Value = resp.json().await.unwrap();
    assert_eq!(status, 422, "{err}");
    assert_eq!(err["error"]["code"], "setting_conflict");
    assert_eq!(
        err["error"]["message"],
        "a q8_0 cache needs a quantized Model",
    );
    let resp = svc
        .post(
            "/api/launch-profiles",
            &serde_json::json!({
                "engine_id": "fake-engine",
                "build_id": "rocm",
                "model_id": quantized,
                "devices": ["0000:03:00.0", "0000:04:00.0"],
                "split_mode": "layer",
                "context_length": 4096,
                "settings": { "cache_type": "q8_0" },
            }),
        )
        .await;
    let status = resp.status().as_u16();
    let body: Value = resp.json().await.unwrap();
    assert_eq!(status, 201, "{body}");

    // A Model that states no quantization at all, and no Model at all:
    // the Footprint Estimate ignores nothing it can't judge — it prices
    // the q8_0 cache rather than silently falling back to the default.
    let m = parse_manifest(MODEL_QUANT_CONFLICT);
    let mut values = SettingValues::new();
    values.insert("cache_type".to_string(), serde_json::json!("q8_0"));
    let (out, ignored) = neutralize_conflicts(&m, &values, None, None, None);
    assert!(ignored.is_empty(), "{ignored:?}");
    assert_eq!(
        out.get("cache_type"),
        Some(&serde_json::json!("q8_0")),
        "{out:?}"
    );
    let stated_nothing = model_record("Tiny Bare", None, None);
    let (out, ignored) = neutralize_conflicts(&m, &values, None, None, Some(&stated_nothing));
    assert!(ignored.is_empty(), "{ignored:?}");
    assert_eq!(
        out.get("cache_type"),
        Some(&serde_json::json!("q8_0")),
        "{out:?}"
    );
    // The unquantized Model's draft prices the non-conflict path (the
    // manifest default f16) and says what it ignored.
    let unquantized_record = model_record("Tiny F16", Some("F16"), Some("llama"));
    let (out, ignored) = neutralize_conflicts(&m, &values, None, None, Some(&unquantized_record));
    assert_eq!(
        ignored,
        vec!["a q8_0 cache needs a quantized Model".to_string()]
    );
    assert_eq!(
        out.get("cache_type"),
        Some(&serde_json::json!("f16")),
        "{out:?}"
    );
}

/// A Library record for the unit-level checks: the stated quantization
/// and architecture are what a Model-predicate side judges.
fn model_record(
    name: &str,
    quantization: Option<&str>,
    architecture: Option<&str>,
) -> library::ModelRecord {
    library::ModelRecord {
        id: "tiny-f16".to_string(),
        name: name.to_string(),
        family: library::Family::from_id("dalinar-test/Tiny"),
        format: library::Format::Gguf,
        quantization: quantization.map(str::to_string),
        architecture: architecture.map(str::to_string),
        size_bytes: 4096,
        files: vec![],
        provenance: library::Provenance::Url {
            url: "https://example.invalid/tiny.gguf".to_string(),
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

// --- EC-08 batch 2b: the bundled llama.cpp manifest encodes the
// tensor-split preconditions ---------------------------------------------

/// The Engine's own refusals around `--split-mode tensor` (docs/multi-gpu.md
/// @ b12808, https://github.com/ggml-org/llama.cpp/blob/b12808/docs/multi-gpu.md
/// §4): flash attention off, a quantized KV cache (only f32/f16/bf16 are
/// implemented), `--fit` on, and the 22 architectures it has not implemented
/// tensor split for. The architecture ids are the Engine's own
/// `general.architecture` strings from `src/llama-arch.cpp` @ b12808.
const TENSOR_FA_REASON: &str = "A tensor split needs flash attention: llama.cpp refuses --split-mode tensor with --flash-attn off.";
const TENSOR_K_K_REASON: &str = "A tensor split needs a non-quantized K cache: only f32, f16 and bf16 are implemented for --cache-type-k with --split-mode tensor.";
const TENSOR_K_V_REASON: &str = "A tensor split needs a non-quantized V cache: only f32, f16 and bf16 are implemented for --cache-type-v with --split-mode tensor.";
const TENSOR_FIT_REASON: &str = "Auto-fit is not supported with a tensor split: llama.cpp refuses --fit on with --split-mode tensor — set the sizes manually instead.";
const TENSOR_ARCH_REASON: &str = "llama.cpp has not implemented a tensor split for this architecture (LLAMA_SPLIT_MODE_TENSOR not implemented for architecture): choose a layer or row split.";

const LLAMA_PRIMARY: &str = "0000:03:00.0";
const LLAMA_SECONDARY: &str = "0000:04:00.0";

/// (status, error code, message) for saving a tensor-split llama.cpp
/// Profile for `model` on the 2-GPU Host with `settings` chosen.
async fn save_tensor(svc: &TestHarness, model: String, settings: Value) -> (u16, String, String) {
    let resp = svc
        .post(
            "/api/launch-profiles",
            &json!({
                "engine_id": "llama-cpp",
                "build_id": "rocm",
                "model_id": model,
                "devices": [LLAMA_PRIMARY, LLAMA_SECONDARY],
                "split_mode": "tensor",
                "context_length": 4096,
                "settings": settings,
            }),
        )
        .await;
    let status = resp.status().as_u16();
    let body: Value = resp.json().await.unwrap();
    (
        status,
        body["error"]["code"].as_str().unwrap_or("saved").to_owned(),
        body["error"]["message"].as_str().unwrap_or("").to_owned(),
    )
}

#[tokio::test]
async fn the_bundled_llama_cpp_manifest_encodes_the_tensor_split_preconditions() {
    use dalinar_testkit::FakeDeviceProbe;
    use dalinar_testkit::fakes::devices::{fake_host, rx9060xt};
    use dalinar_testkit::flows::{TINY_FILE, download, install};
    // The REAL bundled manifest (no fixture conflicts appended): TestHarness::start()
    // ships the Catalog as it is on disk.
    let svc = TestHarness::builder()
        .model_source(shaped_source())
        .device_probe(FakeDeviceProbe::new(fake_host(vec![
            rx9060xt(0),
            rx9060xt(1),
        ])))
        .start()
        .await;
    install(&svc, "llama-cpp", "rocm").await;
    let hybrid = download(&svc, JAMBA_REPO, JAMBA_FILE).await;
    let dense = download(&svc, TINY_REPO, TINY_FILE).await;

    // The editor judges the Model being edited: for a `jamba` Model
    // (docs/multi-gpu.md names it as refused for tensor split) the `tensor`
    // row carries the Engine's reason, and `layer` stays clean.
    let body = options_body(
        &svc,
        &json!({
            "engine_id": "llama-cpp",
            "model_id": hybrid,
            "settings": {},
            "split_mode": "tensor",
        }),
    )
    .await;
    assert_eq!(
        split_row(&body, "tensor")["conflict"],
        TENSOR_ARCH_REASON,
        "{body:#}"
    );
    assert!(
        split_row(&body, "layer").get("conflict").is_none(),
        "{body:#}"
    );

    // Saves: each precondition pair on its own is refused with the Engine's
    // reason (the dense `llama` Model so only the setting pair can fire).
    let (status, code, message) =
        save_tensor(&svc, dense.clone(), json!({ "flash_attention": "off" })).await;
    assert_eq!(
        (status, code),
        (422, "setting_conflict".to_string()),
        "{message}"
    );
    assert_eq!(message, TENSOR_FA_REASON);
    let (status, code, message) =
        save_tensor(&svc, dense.clone(), json!({ "cache_type_v": "q8_0" })).await;
    assert_eq!(
        (status, code),
        (422, "setting_conflict".to_string()),
        "{message}"
    );
    assert_eq!(message, TENSOR_K_V_REASON);
    let (status, code, message) =
        save_tensor(&svc, dense.clone(), json!({ "cache_type_k": "f8_e4m3" })).await;
    assert_eq!(
        (status, code),
        (422, "setting_conflict".to_string()),
        "{message}"
    );
    assert_eq!(message, TENSOR_K_K_REASON);
    let (status, code, message) =
        save_tensor(&svc, dense.clone(), json!({ "auto_fit": true })).await;
    assert_eq!(
        (status, code),
        (422, "setting_conflict".to_string()),
        "{message}"
    );
    assert_eq!(message, TENSOR_FIT_REASON);
    // The architecture itself refuses the save, no setting needed.
    let (status, code, message) = save_tensor(&svc, hybrid.clone(), json!({})).await;
    assert_eq!(
        (status, code),
        (422, "setting_conflict".to_string()),
        "{message}"
    );
    assert_eq!(message, TENSOR_ARCH_REASON);

    // Positive controls: the SAME `jamba` Model splitting `layer` saves,
    // and a dense Model on `tensor` with the manifest defaults saves and
    // greys nothing out.
    let resp = svc
        .post(
            "/api/launch-profiles",
            &json!({
                "engine_id": "llama-cpp",
                "build_id": "rocm",
                "model_id": hybrid,
                "devices": [LLAMA_PRIMARY, LLAMA_SECONDARY],
                "split_mode": "layer",
                "context_length": 4096,
            }),
        )
        .await;
    let status = resp.status().as_u16();
    let body: Value = resp.json().await.unwrap();
    assert_eq!(status, 201, "{body}");
    let (status, code, message) = save_tensor(&svc, dense.clone(), json!({})).await;
    assert_eq!((status, code), (201, "saved".to_string()), "{message}");
    let body = options_body(
        &svc,
        &json!({
            "engine_id": "llama-cpp",
            "model_id": dense,
            "settings": {},
            "split_mode": "tensor",
        }),
    )
    .await;
    assert!(
        split_row(&body, "tensor").get("conflict").is_none(),
        "{body:#}"
    );
}

// --- Ticket 45, Batch A: per-Family integer ranges --------------------

/// An integer setting the Engine caps per Family (45): `ranges` reuses
/// 38's `applies_to` scoping, and while it holds the accepted range is
/// narrowed. The fixture mirrors Strata's `parallel`: 1–64 for the
/// Inkling engine, but the Flash-Next engine keeps 16
/// (research/strata.md "Family parallel caps are enforced").
const FAMILY_RANGE_SETTINGS: &str = r#"
[[settings]]
id = "family"
name = "Model family"
description = "Which engine binary runs the Model."
tier = "basic"
type = "enum"
default = "flash"
args = ["--family", "{value}"]

[[settings.options]]
value = "flash"
label = "Flash-Next"

[[settings.options]]
value = "inkling"
label = "Inkling"

[[settings]]
id = "slots"
name = "Slots"
description = "Requests served at once."
tier = "advanced"
type = "integer"
min = 1
max = 64
default = 1
args = ["--slots", "{value}"]
ranges = [{ applies_to = { setting = "family", values = ["flash"] }, min = 1, max = 16 }]
"#;

const FAMILY_RANGE_TOGGLE: &str = r#"
[[settings]]
id = "wide"
name = "Wide"
description = "A toggle with a range: malformed."
tier = "advanced"
type = "toggle"
default = false
args = ["--wide"]
ranges = [{ applies_to = { setting = "cache_type", values = ["f16"] }, min = 1, max = 2 }]
"#;

const FAMILY_ENUM_ONLY: &str = r#"
[[settings]]
id = "family"
name = "Model family"
description = "Which engine binary runs the Model."
tier = "basic"
type = "enum"
default = "flash"
args = ["--family", "{value}"]

[[settings.options]]
value = "flash"
label = "Flash-Next"

[[settings.options]]
value = "inkling"
label = "Inkling"
"#;

/// The fake manifest plus the Family enum and a `slots` integer carrying
/// one `ranges` entry, given verbatim.
fn manifest_with_range(range: &str) -> EngineManifest {
    parse_manifest(&format!(
        r#"
{FAMILY_ENUM_ONLY}
[[settings]]
id = "slots"
name = "Slots"
description = "Requests served at once."
tier = "advanced"
type = "integer"
min = 1
max = 64
default = 1
args = ["--slots", "{{value}}"]
{range}
"#
    ))
}

#[test]
fn per_family_ranges_are_validated_in_the_manifest() {
    // A well-formed narrowing: a clean manifest.
    let m = manifest_with_range(
        r#"ranges = [{ applies_to = { setting = "family", values = ["flash"] }, min = 1, max = 16 }]"#,
    );
    let problems = validate::validate(&m, "fake-engine");
    assert!(problems.is_empty(), "{problems:?}");

    let paths = |range: &str| {
        validate::validate(&manifest_with_range(range), "fake-engine")
            .iter()
            .map(|p| p.path.to_owned())
            .collect::<Vec<String>>()
    };
    let flash = r#"applies_to = { setting = "family", values = ["flash"] }"#;
    // A range whose min is above its max is rejected, naming the path.
    let bad = paths(&format!("ranges = [{{ {flash}, min = 20, max = 16 }}]"));
    assert!(
        bad.iter().any(|p| p == "settings.slots.ranges[0].min"),
        "{bad:?}"
    );
    // A range that widens the setting's own (1..64) instead of narrowing
    // it is rejected naming the entry.
    let bad = paths(&format!("ranges = [{{ {flash}, min = 1, max = 128 }}]"));
    assert!(
        bad.iter()
            .any(|p| p.starts_with("settings.slots.ranges[0]")),
        "{bad:?}"
    );
    // A non-integer bound on an integer setting.
    let bad = paths(&format!("ranges = [{{ {flash}, min = 1.5, max = 16 }}]"));
    assert!(
        bad.iter().any(|p| p == "settings.slots.ranges[0].min"),
        "{bad:?}"
    );
    // The `applies_to` scoping follows 38's rules: an unknown setting
    // and an unknown option value are both rejected naming their path.
    let bad = paths(
        r#"ranges = [{ applies_to = { setting = "nope", values = ["flash"] }, min = 1, max = 16 }]"#,
    );
    assert!(
        bad.iter()
            .any(|p| p == "settings.slots.ranges[0].applies_to.setting"),
        "{bad:?}"
    );
    let bad = paths(
        r#"ranges = [{ applies_to = { setting = "family", values = ["mint"] }, min = 1, max = 16 }]"#,
    );
    assert!(
        bad.iter()
            .any(|p| p == "settings.slots.ranges[0].applies_to.values"),
        "{bad:?}"
    );
    // Ranges only belong to numeric settings.
    let problems = validate::validate(&parse_manifest(FAMILY_RANGE_TOGGLE), "fake-engine");
    assert!(
        problems.iter().any(|p| p.path == "settings.wide.ranges"),
        "{problems:?}: a toggle cannot carry ranges"
    );
}

async fn save_fake_slots(
    svc: &TestHarness,
    model: String,
    settings: serde_json::Value,
) -> (u16, Value) {
    let resp = svc
        .post(
            "/api/launch-profiles",
            &json!({
                "engine_id": "fake-engine",
                "build_id": "vulkan",
                "model_id": model,
                "devices": ["0000:03:00.0"],
                "context_length": 4096,
                "settings": settings,
            }),
        )
        .await;
    (resp.status().as_u16(), resp.json().await.unwrap())
}

#[tokio::test]
async fn saving_a_profile_over_the_familys_range_is_refused() {
    use dalinar_testkit::FakeDeviceProbe;
    use dalinar_testkit::fakes::devices::{fake_host, rx9060xt};
    use dalinar_testkit::flows::{TINY_FILE, TINY_REPO, download, install, tiny_source};
    let svc = TestHarness::builder()
        .engine_manifest(fake_engine_with(|m| m + FAMILY_RANGE_SETTINGS))
        .model_source(tiny_source())
        .device_probe(FakeDeviceProbe::new(fake_host(vec![rx9060xt(0)])))
        .start()
        .await;
    install(&svc, "fake-engine", "vulkan").await;
    let model = download(&svc, TINY_REPO, TINY_FILE).await;
    // 32 is inside the manifest's 1..64, but the flash Family's engine
    // caps it at 16: the save refuses, quoting the family's bounds.
    let (status, err) = save_fake_slots(
        &svc,
        model.clone(),
        json!({ "family": "flash", "slots": 32 }),
    )
    .await;
    assert_eq!(status, 422, "{err}");
    assert_eq!(err["error"]["code"], "invalid_setting", "{err}");
    assert_eq!(
        err["error"]["message"], "Slots: 32 is out of range (must be between 1 and 16)",
        "{err}"
    );
    // The cap's own boundary saves.
    let (status, body) = save_fake_slots(
        &svc,
        model.clone(),
        json!({ "family": "flash", "slots": 16 }),
    )
    .await;
    assert_eq!(status, 201, "{body}");
    // The same value is accepted for a Family whose cap allows it.
    let (status, body) = save_fake_slots(
        &svc,
        model.clone(),
        json!({ "family": "inkling", "slots": 32 }),
    )
    .await;
    assert_eq!(status, 201, "{body}");
}

async fn fake_setting_options(svc: &TestHarness, settings: serde_json::Value) -> Value {
    let resp = svc
        .post(
            "/api/setting-options",
            &json!({ "engine_id": "fake-engine", "settings": settings }),
        )
        .await;
    assert_eq!(resp.status().as_u16(), 200);
    resp.json().await.unwrap()
}

#[tokio::test]
async fn the_editor_shows_the_familys_range_not_the_global_one() {
    let svc = TestHarness::builder()
        .engine_manifest(fake_engine_with(|m| m + FAMILY_RANGE_SETTINGS))
        .start()
        .await;
    let slot_state = |r: &Value| {
        r["settings"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["id"] == "slots")
            .unwrap_or_else(|| panic!("no slots state: {r:#}"))
            .clone()
    };
    // The flash draft: the payload carries the family's 1..16, not 1..64.
    let r = fake_setting_options(&svc, json!({ "family": "flash" })).await;
    assert_eq!(slot_state(&r)["min"], 1, "{r:#}");
    assert_eq!(slot_state(&r)["max"], 16, "{r:#}");
    // The inkling draft: the global 1..64 stands.
    let r = fake_setting_options(&svc, json!({ "family": "inkling" })).await;
    assert_eq!(slot_state(&r)["min"], 1, "{r:#}");
    assert_eq!(slot_state(&r)["max"], 64, "{r:#}");
    // Family unset takes the enum's default ("flash"), and the cap follows.
    let r = fake_setting_options(&svc, json!({})).await;
    assert_eq!(slot_state(&r)["max"], 16, "{r:#}");
    // An unrelated numeric keeps its manifest range.
    let parallel = r["settings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == "parallel")
        .unwrap_or_else(|| panic!("no parallel state: {r:#}"));
    assert_eq!(parallel["max"], 16, "{r:#}");
}

#[test]
fn the_shipped_strata_manifest_caps_parallel_per_family() {
    // Box 2 (45) against the shipped manifest: the Qwen engine (Flash-Next
    // and its fine-tunes) keeps 16 on AMD, Qwen3.6 maxes at 8, Hy4
    // answers one, Inkling still runs up to 64 — per research/strata.md
    // "Family parallel caps are enforced" (`cmd.py --parallel` help +
    // QWEN36.md "Limits"); strata.toml's comment cites the source.
    use dalinar::catalog::bundled_manifests;
    let files = bundled_manifests();
    let file = files
        .iter()
        .find(|f| f.file_name == "strata.toml")
        .unwrap_or_else(|| panic!("strata.toml is not bundled"));
    let m: EngineManifest = toml::from_str(&file.source).expect("strata.toml parses");
    let parallel = m
        .settings
        .iter()
        .find(|s| s.id == "parallel")
        .unwrap_or_else(|| panic!("strata has no parallel setting"));
    let caps = parallel
        .ranges
        .iter()
        .map(|r| r.applies_to.values.join(",") + "=" + &r.max.to_string())
        .collect::<Vec<String>>();
    assert_eq!(
        caps,
        vec!["qwen,swift,coder,gyro=16", "qwen36=8", "hy4-flash=1"],
        "{caps:?}"
    );
    // The editor seam on the shipped manifest: a qwen draft shows 1..16;
    // the inkling draft keeps the global 1..64.
    let draft = |family: &str| {
        let mut chosen: SettingValues = SettingValues::new();
        chosen.insert("family".to_string(), json!(family));
        let states = setting_states(&m, &SettingValues::new(), &chosen, None, None);
        let par = states
            .iter()
            .find(|s| s.id == "parallel")
            .unwrap_or_else(|| panic!("no parallel state for {family}"));
        (par.min.clone(), par.max.clone())
    };
    assert_eq!(draft("qwen"), (Some(json!(1)), Some(json!(16))));
    assert_eq!(draft("gyro"), (Some(json!(1)), Some(json!(16))));
    assert_eq!(draft("qwen36"), (Some(json!(1)), Some(json!(8))));
    assert_eq!(draft("inkling-2-mini"), (Some(json!(1)), Some(json!(64))));
}
