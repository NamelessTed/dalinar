//! Settings scoped to the values of another setting (38): a manifest says
//! which Model families (the values of a setting such as Strata's
//! `family`) a setting, an enum option or a Speculative Method applies to,
//! and a setting whose default only mirrors the Engine's own sends nothing
//! unless the user picks a value.

use dalinar::catalog::ManifestFile;
use dalinar::catalog::launch::{
    LaunchInputs, SettingValues, render, resolve_settings, sent_settings,
};
use dalinar::catalog::manifest::{AppliesTo, Setting};
use dalinar::catalog::{EngineManifest, validate};
use dalinar::compatibility::speculative;
use dalinar::library;
use dalinar_testkit::TestHarness;
use dalinar_testkit::fakes::engines::{FAKE_ENGINE_ID, FAKE_ENGINE_MANIFEST, fake_engine_with};
use serde_json::{Value, json};

async fn engine_with(manifest: ManifestFile) -> Value {
    let svc = TestHarness::builder()
        .engine_manifest(manifest)
        .start()
        .await;
    svc.get_json(&format!("/api/engines/{FAKE_ENGINE_ID}"))
        .await
}

/// `parallel` applies only when `cache_type` is one of `values`.
fn parallel_applies_to(applies_to: &str) -> ManifestFile {
    fake_engine_with(|m| {
        m.replacen(
            "args = [\"--parallel\", \"{value}\"]",
            &format!("args = [\"--parallel\", \"{{value}}\"]\napplies_to = {applies_to}"),
            1,
        )
    })
}

fn problems(engine: &Value) -> Vec<(String, String)> {
    engine["problems"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            (
                p["path"].as_str().unwrap().to_owned(),
                p["message"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

#[tokio::test]
async fn a_setting_scoped_to_values_of_an_enum_setting_is_valid_and_shown() {
    let e = engine_with(parallel_applies_to(
        "{ setting = \"cache_type\", values = [\"f16\", \"q8_0\"] }",
    ))
    .await;
    assert_eq!(e["available"], true, "{:#}", e["problems"]);
    let parallel = e["settings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == "parallel")
        .unwrap();
    assert_eq!(parallel["applies_to"]["setting"], "cache_type");
    assert_eq!(parallel["applies_to"]["values"][1], "q8_0");
}

#[tokio::test]
async fn a_scope_must_name_options_of_another_enum_setting() {
    for (applies_to, path, says) in [
        (
            "{ setting = \"nope\", values = [\"f16\"] }",
            "settings.parallel.applies_to.setting",
            "no setting `nope`",
        ),
        (
            "{ setting = \"temperature\", values = [\"f16\"] }",
            "settings.parallel.applies_to.setting",
            "must be an enum setting",
        ),
        (
            "{ setting = \"parallel\", values = [\"1\"] }",
            "settings.parallel.applies_to.setting",
            "itself",
        ),
        (
            "{ setting = \"cache_type\", values = [\"f32\"] }",
            "settings.parallel.applies_to.values",
            "`f32` is not an option of `cache_type`",
        ),
        (
            "{ setting = \"cache_type\", values = [] }",
            "settings.parallel.applies_to.values",
            "at least one",
        ),
        (
            "{ setting = \"cache_type\", values = [\"f16\", \"f16\"] }",
            "settings.parallel.applies_to.values",
            "repeated",
        ),
    ] {
        let e = engine_with(parallel_applies_to(applies_to)).await;
        assert_eq!(e["available"], false, "{applies_to} should be refused");
        let found = problems(&e);
        assert!(
            found.iter().any(|(p, m)| p == path && m.contains(says)),
            "{applies_to}: want {path} saying {says:?}, got {found:#?}"
        );
    }
}

#[tokio::test]
async fn a_scope_cannot_hang_on_a_setting_that_is_scoped_itself() {
    let chained = fake_engine_with(|m| {
        m.replacen(
            "args = [\"--parallel\", \"{value}\"]",
            "args = [\"--parallel\", \"{value}\"]\napplies_to = { setting = \"cache_type\", values = [\"f16\"] }",
            1,
        )
        .replacen(
            "default = \"f16\"",
            "default = \"f16\"\napplies_to = { setting = \"mode\", values = [\"a\"] }",
            1,
        )
        .replacen(
            "[[speculative_methods]]",
            "[[settings]]\nid = \"mode\"\nname = \"Mode\"\ndescription = \"A mode.\"\n\
             tier = \"advanced\"\ntype = \"enum\"\ndefault = \"a\"\nargs = [\"--mode\", \"{value}\"]\n\
             options = [{ value = \"a\", label = \"A\" }, { value = \"b\", label = \"B\" }]\n\n\
             [[speculative_methods]]",
            1,
        )
    });
    let e = engine_with(chained).await;
    let found = problems(&e);
    assert!(
        found
            .iter()
            .any(|(p, m)| p == "settings.parallel.applies_to.setting" && m.contains("scoped")),
        "{found:#?}"
    );
}

#[tokio::test]
async fn the_context_length_is_never_left_to_the_engine() {
    let e = engine_with(fake_engine_with(|m| {
        m.replacen(
            "args = [\"--ctx\", \"{value}\"]",
            "args = [\"--ctx\", \"{value}\"]\nengine_decides = true",
            1,
        )
    }))
    .await;
    let found = problems(&e);
    assert!(
        found.iter().any(
            |(p, m)| p == "settings.context_length.engine_decides" && m.contains("always sent")
        ),
        "{found:#?}"
    );
}

/// An `engine_decides` enum whose default also comes from the Model (EC-07,
/// ticket 45 follow-up): the Model's value is judged by resolve and the
/// estimate, but must never be sent to the Engine as if the user picked it.
const MODEL_SIZE: &str = r#"
[[settings]]
id = "model_size"
name = "Model Size"
description = "Which size the Model says it is."
tier = "advanced"
type = "enum"
default = "small"
default_from_model = "quantization"
engine_decides = true
options = [
  { value = "small", label = "Small" },
  { value = "q4_k_m", label = "Q4_K_M" },
]
args = ["--size", "{value}"]

"#;

#[tokio::test]
async fn the_model_default_of_an_engine_decides_setting_is_never_sent() {
    use dalinar_testkit::FakeContainerRuntime;
    use dalinar_testkit::FakeDeviceProbe;
    use dalinar_testkit::fakes::devices::{fake_host, r9700};
    use dalinar_testkit::flows::{
        TINY_FILE, TINY_REPO, create_profile, download, install, start_instance, tiny_source,
        wait_state,
    };
    use serde_json::json;

    let rt = FakeContainerRuntime::new();
    let svc = TestHarness::builder()
        .engine_manifest(fake_engine_with(|m| {
            m.replacen(
                "[[speculative_methods]]",
                &(MODEL_SIZE.to_owned() + "[[speculative_methods]]"),
                1,
            )
        }))
        .model_source(tiny_source())
        .container_runtime(rt.clone())
        .device_probe(FakeDeviceProbe::new(fake_host(vec![r9700(0)])))
        .start()
        .await;
    install(&svc, "fake-engine", "vulkan").await;
    let model = download(&svc, TINY_REPO, TINY_FILE).await;
    let draft = |name: &str, settings: Value| {
        json!({
            "name": name,
            "engine_id": "fake-engine",
            "build_id": "vulkan",
            "model_id": model,
            "devices": ["0000:03:00.0"],
            "context_length": 2048,
            "settings": settings,
        })
    };

    // The Model says `q4_k_m`; the Profile picked nothing: send nothing.
    let profile = create_profile(&svc, draft("model-default@fake", json!({}))).await;
    let mut events = svc.events().await;
    let i = start_instance(&svc, profile["id"].as_str().unwrap()).await;
    wait_state(&mut events, i["id"].as_str().unwrap(), "ready").await;
    let args: Vec<String> = rt.containers().pop().unwrap().spec.args.to_vec();
    assert!(
        !args.contains(&"--size".to_string()),
        "the Model's default leaked into the launch: {args:?}"
    );

    // The user's own pick is still sent.
    let profile = create_profile(
        &svc,
        draft("user-pick@fake", json!({ "model_size": "small" })),
    )
    .await;
    let i = start_instance(&svc, profile["id"].as_str().unwrap()).await;
    wait_state(&mut events, i["id"].as_str().unwrap(), "ready").await;
    let args: Vec<String> = rt.containers().pop().unwrap().spec.args.to_vec();
    let idx = args.iter().position(|a| *a == "--size").unwrap();
    assert_eq!(args[idx + 1], "small".to_string(), "{args:?}");
}

#[tokio::test]
async fn an_option_scope_is_checked_like_a_setting_scope() {
    let e = engine_with(fake_engine_with(|m| {
        m.replacen(
            "{ value = \"q8_0\", label = \"Q8_0\", bytes_per_element = 1.0625 }",
            "{ value = \"q8_0\", label = \"Q8_0\", bytes_per_element = 1.0625, \
             applies_to = { setting = \"cache_type\", values = [\"f16\"] } }",
            1,
        )
    }))
    .await;
    let found = problems(&e);
    assert!(
        found.iter().any(
            |(p, m)| p == "settings.cache_type.options.q8_0.applies_to.setting"
                && m.contains("itself")
        ),
        "{found:#?}"
    );
}

// --- Ticket 45, batch B: who to blame when a value doesn't apply ---------

/// One setting declaring BOTH keys at once (45, gap 2): the Model states
/// the value (`default_from_model`) and the Engine answers it itself
/// (`engine_decides`). Such a value is judged by resolve and priced by
/// the estimate, but only the user's own pick may reach the command line.
const MODEL_SIZE_BOTH: &str = r#"
[[settings]]
id = "model_size"
name = "Model Size"
description = "Which size the Model says it is."
tier = "advanced"
type = "enum"
default = "small"
default_from_model = "quantization"
engine_decides = true
options = [
  { value = "small", label = "Small" },
  { value = "q4_k_m", label = "Q4_K_M" },
]
args = ["--size", "{value}"]
"#;

/// A Family enum plus three scoped controls (45, gap 3): `kv` is
/// Engine-decided with a Flash-Next-only option (the strata `kv` shapes),
/// `arena` is an Engine-decided Flash-Next-only setting (Strata's
/// `resident_budget`), and `kv2`/`slots` are settings Dalinar always
/// sends — for those, silently swallowing a value the user picked would
/// hide the mistake.
const SCOPED_FAMILIES: &str = r#"
[[settings]]
id = "family"
name = "Model Family"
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
id = "kv"
name = "KV format"
description = "How the context cache is stored."
tier = "advanced"
type = "enum"
default = "f16"
engine_decides = true
args = ["--kv", "{value}"]

[[settings.options]]
value = "f16"
label = "F16"

[[settings.options]]
value = "q8_0"
label = "Q8_0"
applies_to = { setting = "family", values = ["flash"] }

[[settings]]
id = "kv2"
name = "KV2 format"
description = "A second cache format this engine's family takes."
tier = "advanced"
type = "enum"
default = "f16"
args = ["--kv2", "{value}"]

[[settings.options]]
value = "f16"
label = "F16"

[[settings.options]]
value = "q8_0"
label = "Q8_0"
applies_to = { setting = "family", values = ["flash"] }

[[settings]]
id = "arena"
name = "Resident arena"
description = "GiB the Flash-Next engine keeps resident."
tier = "advanced"
type = "integer"
min = 1
max = 128
default = 47
engine_decides = true
args = ["--arena", "{value}"]
applies_to = { setting = "family", values = ["flash"] }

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
applies_to = { setting = "family", values = ["flash"] }
"#;

fn parsed(extra: &str) -> EngineManifest {
    toml::from_str(&(FAKE_ENGINE_MANIFEST.to_string() + extra)).unwrap()
}

/// The fake Engine's manifest with its context-length setting's `role`
/// stripped, as if a manifest (hand-edited, or from a future format the
/// validator doesn't know yet) shipped without one. `Catalog::load` would
/// reject this (`catalog/validate.rs`), but `resolve_settings` is also
/// reachable directly, so it must refuse rather than panic (54).
fn parsed_without_context_role() -> EngineManifest {
    let text = FAKE_ENGINE_MANIFEST.replacen("role = \"context_length\"\n", "", 1);
    assert_ne!(text, FAKE_ENGINE_MANIFEST, "the edit changed nothing");
    toml::from_str(&text).unwrap()
}

fn picks(items: &[(&str, Value)]) -> SettingValues {
    let mut out = SettingValues::new();
    for (id, v) in items {
        out.insert(id.to_string(), v.clone());
    }
    out
}

fn has_pair(args: &[String], flag: &str, value: &str) -> bool {
    args.iter()
        .position(|a| a == flag)
        .is_some_and(|i| args.get(i + 1).is_some_and(|v| v == value))
}

/// The command line the instances path renders: resolve (Model values merged
/// under the Profile's own picks, `picked` carried separately), then send
/// (the `engine_decides` gate), then render.
fn launch_args(m: &EngineManifest, merged: &SettingValues, picked: &SettingValues) -> Vec<String> {
    let resolved = resolve_settings(m, 4096, merged, picked).expect("the values are judged");
    let sent = sent_settings(m, resolved, picked);
    let inputs = LaunchInputs {
        model: "/models/tiny.gguf",
        model_dir: "/models",
        models_dir: "/models",
        name: "seam-test",
        settings: &sent,
        extra_args: &[],
        build: &m.builds[0],
        device_indices: &[0],
        split: None,
        speculative: None,
        projector: None,
    };
    render(m, &inputs).args
}

#[test]
fn a_manifest_can_declare_engine_decides_and_default_from_model_together() {
    let m = parsed(MODEL_SIZE_BOTH);
    let problems = validate::validate(&m, "fake-engine");
    assert!(
        problems.is_empty(),
        "{problems:?}: the fixture declares both keys"
    );
}

#[test]
fn a_model_stated_engine_decides_value_is_rendered_only_when_the_user_picked_it() {
    // Gap 2 (45), on the rendered command line: `chosen` = what the Model
    // says (`model_defaults` merges these in), `picked` = the Profile's own
    // settings — a Model-stated default is never the user's pick.
    let m = parsed(MODEL_SIZE_BOTH);
    let untouched = launch_args(&m, &picks(&[("model_size", json!("q4_k_m"))]), &picks(&[]));
    assert!(
        !untouched.iter().any(|a| *a == "--size"),
        "{untouched:?}: the Model's default reached the command line"
    );

    let touched = launch_args(
        &m,
        &picks(&[("model_size", json!("small"))]),
        &picks(&[("model_size", json!("small"))]),
    );
    assert!(
        has_pair(&touched, "--size", "small"),
        "{touched:?}: the user's own pick was swallowed"
    );
}

#[test]
fn a_chosen_option_that_does_not_apply_to_the_family_is_refused() {
    // Gap 3 (45): a value the user picked that this Family's engine doesn't
    // take is refused like every other invalid value, with the words the
    // editor greys the control out with — not swallowed.
    let m = parsed(SCOPED_FAMILIES);
    let chosen = picks(&[("family", json!("inkling")), ("kv2", json!("q8_0"))]);
    let err = resolve_settings(&m, 4096, &chosen, &chosen)
        .expect_err("a chosen option that doesn't apply must not vanish silently");
    assert_eq!(err.setting, "kv2");
    assert_eq!(
        err.message, "KV2 format: Only for Flash-Next (Model Family); this Profile runs Inkling.",
        "{err:?}"
    );

    // A chosen value of a whole scoped setting: refused the same way.
    let chosen = picks(&[("family", json!("inkling")), ("slots", json!(32))]);
    let err = resolve_settings(&m, 4096, &chosen, &chosen).expect_err("slots is not sent either");
    assert_eq!(err.setting, "slots");
    assert_eq!(
        err.message, "Slots: Only for Flash-Next (Model Family); this Profile runs Inkling.",
        "{err:?}"
    );
}

#[test]
fn a_manifest_missing_the_context_length_setting_is_refused_not_panicked() {
    // The context-length lookup used to `expect()` on a runtime path; a
    // manifest built directly (bypassing `Catalog::load`'s validation)
    // must instead get a typed, readable refusal (54).
    let m = parsed_without_context_role();
    let empty = SettingValues::new();
    let err = resolve_settings(&m, 4096, &empty, &empty)
        .expect_err("a manifest with no context-length setting can't resolve");
    assert_eq!(err.setting, "context_length");
    assert!(
        err.message.contains("context_length"),
        "{err:?}: the reason should name the missing role"
    );

    // The same lookup `context_length_setting` itself (the UI-facing
    // path's own call site in `footprint`/`profiles`) is `None`, not a
    // panic.
    assert!(dalinar::catalog::launch::context_length_setting(&m).is_none());
}

#[test]
fn a_defaulted_value_that_does_not_apply_resolves_quietly() {
    // The same shapes stay silent when nobody picked them: the manifest's
    // default (and, at the launch, the Model's `default_from_model`) is
    // judged but never the user's mistake — the setting simply isn't sent.
    let m = parsed(SCOPED_FAMILIES);
    let family_only = picks(&[("family", json!("inkling"))]);
    let values =
        resolve_settings(&m, 4096, &family_only, &family_only).expect("defaults resolve quietly");
    // Scoped whole settings the Inkling engine doesn't take: dropped, quietly.
    for id in ["arena", "slots"].iter().map(|s| s.to_string()) {
        assert!(
            !values.contains_key(&id),
            "{values:?}: `{id}` does not apply to this Family, so nothing is sent"
        );
    }
    // Options whose default the Family does take stay at their default.
    assert_eq!(values.get("kv"), Some(json!("f16")).as_ref(), "{values:?}");
    assert_eq!(values.get("kv2"), Some(json!("f16")).as_ref(), "{values:?}");

    // A value merged in from the Model, untouched by the user, likewise:
    // judged, and not sent when its scope doesn't hold.
    let merged = picks(&[
        ("family", json!("inkling")),
        ("kv2", json!("q8_0")),
        ("slots", json!(32)),
    ]);
    let values = resolve_settings(&m, 4096, &merged, &family_only).expect("not the user's picks");
    assert_eq!(values.get("kv2"), None, "{values:?}");
    assert_eq!(values.get("slots"), None, "{values:?}");
}

#[test]
fn an_engine_decides_pick_the_family_does_not_take_is_still_dropped() {
    // 38's mechanism stays: for a setting the Engine decides itself, a
    // Family whose engine doesn't take the flag must not get it (the user's
    // Inkling start died on `unknown option: --resident-budget-gib`), so
    // such a pick is dropped, not refused — the criterion ec-04 pinned in
    // `the_resident_budget_reaches_only_the_flash_next_engine` and
    // `every_library_model_gets_a_command_line_its_engine_takes`.
    let m = parsed(SCOPED_FAMILIES);
    let chosen = picks(&[
        ("family", json!("inkling")),
        ("kv", json!("q8_0")),
        ("arena", json!(40)),
    ]);
    let args = launch_args(&m, &chosen, &chosen);
    assert!(!args.iter().any(|a| *a == "--kv"), "{args:?}");
    assert!(!args.iter().any(|a| *a == "--arena"), "{args:?}");
    assert!(has_pair(&args, "--family", "inkling"), "{args:?}");
}

#[tokio::test]
async fn a_chosen_option_that_stops_applying_is_refused_at_launch() {
    use dalinar_testkit::FakeContainerRuntime;
    use dalinar_testkit::FakeDeviceProbe;
    use dalinar_testkit::fakes::devices::{fake_host, rx9060xt};
    use dalinar_testkit::flows::{
        TINY_FILE, TINY_REPO, create_profile, download, install, start_instance, tiny_source,
        wait_state,
    };

    let rt = FakeContainerRuntime::new();
    let svc = TestHarness::builder()
        .engine_manifest(fake_engine_with(|m| m + SCOPED_FAMILIES))
        .model_source(tiny_source())
        .container_runtime(rt.clone())
        .device_probe(FakeDeviceProbe::new(fake_host(vec![rx9060xt(0)])))
        .start()
        .await;
    install(&svc, "fake-engine", "vulkan").await;
    let model = download(&svc, TINY_REPO, TINY_FILE).await;
    let draft = |name: &str, settings: Value| {
        json!({
            "name": name,
            "engine_id": "fake-engine",
            "build_id": "vulkan",
            "model_id": model,
            "devices": ["0000:03:00.0"],
            "context_length": 2048,
            "settings": settings,
        })
    };

    // The save keeps its own check as it was (45): it can't yet know the
    // Family the Model will state, so the guard rides the launch.
    let profile = create_profile(
        &svc,
        draft("guard@fake", json!({ "family": "inkling", "kv2": "q8_0" })),
    )
    .await;
    let resp = svc
        .post(
            "/api/instances",
            &json!({ "launch_profile_id": profile["id"].as_str().unwrap() }),
        )
        .await;
    let status = resp.status().as_u16();
    let body = resp.json::<Value>().await.unwrap();
    assert_eq!(status, 409, "{body:#}");
    assert_eq!(body["error"]["code"], "invalid_setting", "{body:#}");
    assert_eq!(
        body["error"]["message"],
        "KV2 format: Only for Flash-Next (Model Family); this Profile runs Inkling.",
        "{body:#}"
    );

    // A Family-defaulted option still starts: the settings Inkling's engine
    // doesn't take are not sent, and `kv2` rides at the option the Family
    // does take.
    let profile = create_profile(&svc, draft("quiet@fake", json!({ "family": "inkling" }))).await;
    let mut events = svc.events().await;
    let i = start_instance(&svc, profile["id"].as_str().unwrap()).await;
    wait_state(&mut events, i["id"].as_str().unwrap(), "ready").await;
    let args: Vec<String> = rt.containers().pop().unwrap().spec.args.to_vec();
    assert!(has_pair(&args, "--family", "inkling"), "{args:?}");
    assert!(has_pair(&args, "--kv2", "f16"), "{args:?}");
    for flag in ["--arena", "--slots", "q8_0"].iter().map(|s| s.to_owned()) {
        assert!(
            !args.iter().any(|a| *a == flag),
            "{args:?}: Inkling's engine would reject `{flag}`"
        );
    }
}

// --- Ticket 52: one owner for the "why does this not apply" sentence,
// pinned at BOTH render sites ------------------------------------------

/// Three `applies_to` shapes on two enums. `labelled`'s options carry
/// Labels (the words the user sees); `bare` declares no option table, so
/// `why_not` falls back to the raw values. `validate.rs` refuses a
/// `values` entry that is not an option of a shipped manifest's enum,
/// so `raw_scope` exists to pin the owner's fallback wording, not to
/// describe a real Engine.
const SCOPE_SHAPES: &str = r#"
[[settings]]
id = "labelled"
name = "Labelled switch"
description = "An enum whose options carry Labels."
tier = "basic"
type = "enum"
default = "inkling"
args = ["--labelled", "{value}"]

[[settings.options]]
value = "flash"
label = "Flash-Next"

[[settings.options]]
value = "inkling"
label = "Inkling"

[[settings]]
id = "bare"
name = "Bare enum"
description = "An enum with no option table."
tier = "basic"
type = "enum"
default = "keep"
args = ["--bare", "{value}"]

[[settings]]
id = "multi_scope"
name = "Multi scope"
description = "A scope naming two options of `labelled`."
tier = "advanced"
type = "integer"
min = 1
max = 8
default = 1
args = ["--multi", "{value}"]
applies_to = { setting = "labelled", values = ["flash", "inkling"] }

[[settings]]
id = "single_scope"
name = "Single scope"
description = "A scope naming one option of `labelled`."
tier = "advanced"
type = "integer"
min = 1
max = 8
default = 1
args = ["--single", "{value}"]
applies_to = { setting = "labelled", values = ["flash"] }

[[settings]]
id = "raw_scope"
name = "Raw scope"
description = "A scope on an enum with no option table."
tier = "advanced"
type = "integer"
min = 1
max = 8
default = 1
args = ["--raw", "{value}"]
applies_to = { setting = "bare", values = ["keep", "drop"] }
"#;

/// The SAME scope (`family` is Inkling-only) carried twice, so the two
/// render sites quote one owner: on a setting (`drift_slots`, whose user
/// pick the launch refuses) and on a Speculative Method (`lookup`, the
/// Library's greyed-out dropdown row). Before this ticket no fixture
/// anywhere put `applies_to` on a Speculative Method, so site 2 never
/// rendered in any test.
const SETTING_AND_METHOD_SCOPED: &str = r#"
[[settings]]
id = "drift_slots"
name = "Drift slots"
description = "Requests the Inkling-family engine serves at once."
tier = "advanced"
type = "integer"
min = 1
max = 64
default = 1
args = ["--drift-slots", "{value}"]
applies_to = { setting = "family", values = ["inkling"] }

[[speculative_methods]]
id = "lookup"
kind = "ngram"
name = "Lookup"
needs_drafter = false
args = ["--spec", "lookup"]
applies_to = { setting = "family", values = ["inkling"] }
"#;

/// The fake Engine plus `SCOPED_FAMILIES` (the Family enum both scopes
/// hang on) plus one more manifest section.
fn parsed_scoped(extra: &str) -> EngineManifest {
    toml::from_str(&(FAKE_ENGINE_MANIFEST.to_string() + SCOPED_FAMILIES + extra)).unwrap()
}

/// A setting of a fixture manifest, and one of its carriers' scope, so the
/// wording is pinned through real manifest keys rather than hand-built
/// structs.
fn setting_of(m: &EngineManifest, id: &str) -> Setting {
    m.settings.iter().find(|s| s.id == id).unwrap().clone()
}

fn scope_of(m: &EngineManifest, id: &str) -> AppliesTo {
    m.settings
        .iter()
        .find(|s| s.id == id)
        .unwrap()
        .applies_to
        .as_ref()
        .unwrap()
        .clone()
}

/// A Library record for the site-2 seam: only its name enters the
/// sentence (`not_applying` judges the scope on the Model's value for the
/// setting, else the manifest default).
fn library_record(name: &str) -> library::ModelRecord {
    library::ModelRecord {
        id: "tiny-q4".to_string(),
        name: name.to_string(),
        family: library::Family::from_id("dalinar-test/Tiny"),
        format: library::Format::Gguf,
        quantization: Some("Q4_K_M".to_string()),
        architecture: None,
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

#[test]
fn why_not_owns_the_wanted_and_current_words_for_every_shape() {
    let m = parsed(SCOPE_SHAPES);
    let labelled = setting_of(&m, "labelled");
    let bare = setting_of(&m, "bare");

    // Several values: each by its option Label, `', '`-joined, then the
    // scoped setting's own Label in parentheses; `current` is that
    // setting's value now, by Label.
    let w =
        scope_of(&m, "multi_scope").why_not(&labelled, &picks(&[("labelled", json!("inkling"))]));
    assert_eq!(
        w.wanted,
        "Flash-Next, Inkling (Labelled switch)",
        "{wanted} / {current}",
        wanted = w.wanted,
        current = w.current
    );
    assert_eq!(
        w.current,
        "Inkling",
        "{wanted} / {current}",
        wanted = w.wanted,
        current = w.current
    );

    // One value, and no value at all for the scoped setting: `current`
    // empty (it does not apply either).
    let w = scope_of(&m, "single_scope").why_not(&labelled, &picks(&[]));
    assert_eq!(
        w.wanted,
        "Flash-Next (Labelled switch)",
        "{wanted} / {current}",
        wanted = w.wanted,
        current = w.current
    );
    assert_eq!(
        w.current,
        "",
        "{wanted} / {current}",
        wanted = w.wanted,
        current = w.current
    );

    // No option table: the RAW values are the words.
    let w = scope_of(&m, "raw_scope").why_not(&bare, &picks(&[("bare", json!("keep"))]));
    assert_eq!(
        w.wanted,
        "keep, drop (Bare enum)",
        "{wanted} / {current}",
        wanted = w.wanted,
        current = w.current
    );
    assert_eq!(
        w.current,
        "keep",
        "{wanted} / {current}",
        wanted = w.wanted,
        current = w.current
    );

    // A current value that matches no option falls back to the raw value
    // too.
    let w = scope_of(&m, "multi_scope").why_not(&labelled, &picks(&[("labelled", json!("other"))]));
    assert_eq!(
        w.current,
        "other",
        "{wanted} / {current}",
        wanted = w.wanted,
        current = w.current
    );
}

#[test]
fn a_speculative_method_scoped_to_a_family_says_why_it_is_out() {
    // Site 2, through the production entry the Library dropdown and the
    // Profile save both call (`speculative::method_reasons`): a scope
    // the Model's Family does not satisfy renders the full sentence.
    let m = parsed_scoped(SETTING_AND_METHOD_SCOPED);
    let problems = validate::validate(&m, "fake-engine");
    assert!(
        problems.is_empty(),
        "{problems:?}: a Speculative Method scope is a valid manifest"
    );
    let method = m
        .speculative_methods
        .iter()
        .find(|s| s.id == "lookup")
        .unwrap();
    let reasons = speculative::method_reasons(&m, method, None, &library_record("Tiny Q4_K_M"));
    assert_eq!(reasons.len(), 1, "{reasons:?}");
    assert_eq!(
        reasons[0],
        "Lookup on Fake Engine is only for Inkling (Model Family); Tiny Q4_K_M runs as Flash-Next"
            .to_string(),
        "{reasons:?}"
    );
}

#[test]
fn both_render_sites_quote_the_owners_words_whole() {
    // One owner, one scope, two sentences: a wording change in
    // `AppliesTo::why_not` has to break BOTH assertions here, on top of
    // the site-1 pins above (`a_chosen_option_that_does_not_apply_to_the
    // family_is_refused`) and the site-2 test.
    let m = parsed_scoped(SETTING_AND_METHOD_SCOPED);
    let family = setting_of(&m, "family");
    let shared = scope_of(&m, "drift_slots");
    let w = shared.why_not(&family, &picks(&[("family", json!("flash"))]));
    assert_eq!(
        w.wanted,
        "Inkling (Model Family)",
        "{wanted} / {current}",
        wanted = w.wanted,
        current = w.current
    );

    // Site 1: the grey-out payload / the launch refusal (`scope_reason`).
    let chosen = picks(&[("family", json!("flash")), ("drift_slots", json!(4))]);
    let err = resolve_settings(&m, 4096, &chosen, &chosen)
        .expect_err("drift_slots is Inkling-only, so the pick is refused");
    assert_eq!(
        err.message,
        "Drift slots: Only for Inkling (Model Family); this Profile runs Flash-Next.".to_string(),
        "{err:?}"
    );

    // Site 2: the Library's Speculative Drafter reason (`not_applying`).
    let method = m
        .speculative_methods
        .iter()
        .find(|s| s.id == "lookup")
        .unwrap();
    let reasons = speculative::method_reasons(&m, method, None, &library_record("Tiny Q4_K_M"));
    assert_eq!(reasons.len(), 1, "{reasons:?}");
    assert_eq!(
        reasons[0],
        "Lookup on Fake Engine is only for Inkling (Model Family); Tiny Q4_K_M runs as Flash-Next"
            .to_string(),
        "{reasons:?}"
    );

    // The shared fragment rides into both sentences word for word.
    assert!(
        err.message.contains(w.wanted.as_str()) && reasons[0].contains(w.wanted.as_str()),
        "{err:?} / {reasons:?}"
    );
}

/// The same sentence as it reaches the Library: `POST
/// /api/speculative-options` for a downloaded Model, through a fixture
/// manifest that puts `applies_to` on the fake Engine's own n-gram Method
/// (the Library's Speculative Drafter dropdown).
#[tokio::test]
async fn the_speculative_dropdown_carries_the_scoped_method_reason() {
    use dalinar_testkit::FakeContainerRuntime;
    use dalinar_testkit::FakeDeviceProbe;
    use dalinar_testkit::fakes::devices::{fake_host, rx9060xt};
    use dalinar_testkit::flows::{TINY_FILE, TINY_REPO, download, install, tiny_source};

    let rt = FakeContainerRuntime::new();
    let svc = TestHarness::builder()
        .engine_manifest(fake_engine_with(|m|
            m.replacen(
                "args = [\"--spec\", \"ngram\"]",
                "args = [\"--spec\", \"ngram\"]\napplies_to = { setting = \"cache_type\", values = [\"q8_0\", \"auto\"] }",
                1,
            )
        ))
        .model_source(tiny_source())
        .container_runtime(rt.clone())
        .device_probe(FakeDeviceProbe::new(fake_host(vec![rx9060xt(0)])))
        .start()
        .await;
    install(&svc, "fake-engine", "vulkan").await;
    let model = download(&svc, TINY_REPO, TINY_FILE).await;
    let lib: Value = svc.get_json("/api/library").await;
    let name = lib["families"][0]["models"][0]["name"]
        .as_str()
        .unwrap()
        .to_owned();
    let body: Value = svc
        .post_json(
            "/api/speculative-options",
            &json!({ "engine_id": "fake-engine", "build_id": "vulkan", "model_id": model }),
        )
        .await;
    let ngram = body["methods"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == "ngram")
        .unwrap();
    assert_eq!(ngram["available"], json!(false), "{ngram:#}");
    let reasons = ngram["reasons"].as_array().unwrap();
    assert_eq!(reasons.len(), 1, "{ngram:#}");
    let expected = "n-gram on Fake Engine is only for Q8_0, Auto (Context cache type); "
        .to_string()
        + name.as_str()
        + " runs as F16";
    assert_eq!(reasons[0], json!(expected), "{ngram:#}");
}
