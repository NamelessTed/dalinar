//! Strata starts every Model family (38): a setting only reaches the
//! family engines that accept it. Checked against the user's real Library
//! (`fixtures/live-library-2026-11-26.json`) and Strata 0.2.21's own
//! `--help` output (`fixtures/strata-0.2.21/`).

use dalinar::containers::podman::Podman;
use dalinar::containers::{ContainerExit, ContainerRuntime, GpuDevice, LogSource};
use dalinar::devices::DeviceProbe;
use dalinar::devices::sysfs::SysfsDeviceProbe;
use dalinar_testkit::fakes::container_runtime::FakeContainer;
use dalinar_testkit::fakes::devices::{fake_host, radeon_610m, rx9060xt};
use dalinar_testkit::fakes::live_library::{self, INKLING, QWEN36, SWIFT_27B, SWIFT_FLASH_NEXT};
use dalinar_testkit::flows::{create_profile, install, start_instance, wait_state};
use dalinar_testkit::{FakeContainerRuntime, FakeDeviceProbe, TestHarness};
use serde_json::{Value, json};

const GPU: &str = "0000:03:00.0";

struct Desktop {
    svc: TestHarness,
    rt: FakeContainerRuntime,
}

/// The desktop Host (RX 9060 XT + Radeon 610M), the live Library, Strata
/// installed.
async fn desktop() -> Desktop {
    let rt = FakeContainerRuntime::new();
    let svc = TestHarness::builder()
        .container_runtime(rt.clone())
        .device_probe(FakeDeviceProbe::new(fake_host(vec![
            rx9060xt(0),
            radeon_610m(1),
        ])))
        .start()
        .await;
    live_library::seed(&svc.data_dir().join("models"));
    install(&svc, "strata", "rocm").await;
    Desktop { svc, rt }
}

impl Desktop {
    /// Start a Strata Profile for `model` with `extra` profile fields and
    /// return its container's arguments.
    async fn launch(&self, model: &str, extra: Value) -> Vec<String> {
        let mut body = json!({
            "engine_id": "strata", "build_id": "rocm", "model_id": model,
            "devices": [GPU], "context_length": 71680,
        });
        body.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let p = create_profile(&self.svc, body).await;
        let mut events = self.svc.events().await;
        let i = start_instance(&self.svc, p["id"].as_str().unwrap()).await;
        let id = i["id"].as_str().unwrap().to_owned();
        wait_state(&mut events, &id, "ready").await;
        let c: FakeContainer = self
            .rt
            .containers()
            .into_iter()
            .rfind(|c| c.spec.labels.get("dalinar.instance") == Some(&id))
            .unwrap();
        c.spec.args
    }
}

fn values_of<'a>(args: &'a [String], flag: &str) -> Vec<&'a str> {
    args.windows(2)
        .filter(|w| w[0] == flag)
        .map(|w| w[1].as_str())
        .collect()
}

/// The user's Inkling start died on `unknown option: --resident-budget-gib`:
/// the resident expert arena is a Qwen3.8-Flash-Next engine option, so
/// even a budget the user chose is never sent to another family's engine.
#[tokio::test]
async fn the_resident_budget_reaches_only_the_flash_next_engine() {
    let d = desktop().await;
    let budget = json!({ "settings": { "resident_budget": 40 } });
    let with = |name: &str| {
        let mut b = budget.clone();
        b["name"] = json!(name);
        b
    };
    let inkling = d.launch(INKLING, with("inkling")).await;
    assert_eq!(values_of(&inkling, "--family"), ["inkling-2-mini"]);
    assert!(values_of(&inkling, "--set").is_empty(), "{inkling:?}");

    let qwen36 = d.launch(QWEN36, with("qwen36")).await;
    assert_eq!(values_of(&qwen36, "--family"), ["qwen36"]);
    assert!(values_of(&qwen36, "--set").is_empty(), "{qwen36:?}");

    let swift = d.launch(SWIFT_FLASH_NEXT, with("swift")).await;
    assert_eq!(values_of(&swift, "--family"), ["swift"]);
    assert_eq!(values_of(&swift, "--set"), ["resident-budget-gib=40"]);
}

/// ec-04: the box-relevant `--set` levers (research/strata.md "Levers"),
/// each cited in the manifest. prefill is the prompt chunk both Qwen
/// engines take (Qwen3.6: 1024 in this box's hybrid band, 512
/// bit-exact — QWEN36.md "Prompt chunk", v0.2.22); kv-resident,
/// vram-reserve-mib and expert-cache are Qwen3.8-Flash-Next engine
/// options (its `--help`, 0.2.21 image). All four are engine-decided, and
/// never reach the families whose engines don't take them —
/// strata-inkling exits on an unknown option.
#[tokio::test]
async fn the_box_levers_reach_only_the_engines_that_take_them() {
    let d = desktop().await;
    let schema: Value = d.svc.get_json("/api/engines/strata").await;
    let setting = |id: &str| -> Value {
        schema["settings"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["id"] == id)
            .unwrap_or_else(|| panic!("no `{id}` in {schema:#}"))
            .clone()
    };
    for id in ["prefill", "kv_resident", "vram_reserve", "expert_cache"] {
        assert_eq!(setting(id)["engine_decides"], true, "{id}");
    }
    assert_eq!(setting("prefill")["min"], 512);
    assert_eq!(setting("prefill")["max"], 4096);
    assert_eq!(setting("kv_resident")["step"], 20480);
    assert_eq!(setting("vram_reserve")["default"], 1536);
    assert_eq!(setting("expert_cache")["max"], 512);

    let levers = json!({
        "prefill": 1024, "kv_resident": 20480, "vram_reserve": 2048, "expert_cache": 128,
    });
    let pick = |name: &str| json!({ "name": name, "settings": levers.clone() });

    // The Qwen3.8-Flash-Next engine (Swift) takes all four.
    let swift = d.launch(SWIFT_FLASH_NEXT, pick("swift")).await;
    let mut s = values_of(&swift, "--set");
    s.sort();
    assert_eq!(
        s,
        [
            "expert-cache=128",
            "kv-resident=20480",
            "prefill=1024",
            "vram-reserve-mib=2048",
        ],
        "{swift:?}"
    );
    // The Qwen3.6 engine takes only the prompt chunk.
    let q36 = d.launch(QWEN36, pick("q36")).await;
    assert_eq!(values_of(&q36, "--set"), ["prefill=1024"], "{q36:?}");
    // Inkling-2-Mini: none of them.
    let inkling = d.launch(INKLING, pick("inkling")).await;
    assert!(values_of(&inkling, "--set").is_empty(), "{inkling:?}");
}

async fn estimate(svc: &TestHarness, model: &str) -> Value {
    let draft = json!({
        "engine_id": "strata", "build_id": "rocm", "model_id": model,
        "devices": [GPU], "context_length": 71680, "settings": {},
    });
    let resp = svc.post("/api/footprint-estimates", &draft).await;
    assert_eq!(resp.status(), 200, "estimating {draft}");
    resp.json().await.unwrap()
}

/// The Footprint Estimate follows the family the Model runs as, like the
/// launch: Inkling-2-Mini and Qwen3.6 have no resident arena to count,
/// Swift (Qwen3.8-Flash-Next) does.
#[tokio::test]
async fn the_estimate_counts_the_resident_arena_only_where_it_applies() {
    let d = desktop().await;
    const GIB: u64 = 1 << 30;
    for (model, arena) in [(INKLING, 0), (QWEN36, 0), (SWIFT_FLASH_NEXT, 47 * GIB)] {
        let e = estimate(&d.svc, model).await;
        assert_eq!(e["ram"]["settings_bytes"], arena, "{model}: {:#}", e["ram"]);
    }
}

/// Strata plans the VRAM/RAM split, KV format, parallel requests and
/// tuning itself: a setting the user hasn't changed sends nothing and the
/// engine's own plan applies. A value the user picks is sent, even the one
/// Dalinar shows as the default.
#[tokio::test]
async fn an_unchanged_advanced_setting_leaves_it_to_strata() {
    let d = desktop().await;
    let schema: Value = d.svc.get_json("/api/engines/strata").await;
    for id in [
        "kv",
        "parallel",
        "resident_budget",
        "prefill",
        "kv_resident",
        "vram_reserve",
        "expert_cache",
        "tune",
    ] {
        let s = schema["settings"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["id"] == id)
            .unwrap();
        assert_eq!(s["engine_decides"], true, "{id}: {s:#}");
    }
    for model in [INKLING, QWEN36, SWIFT_FLASH_NEXT] {
        let args = d
            .launch(model, json!({ "name": format!("plain-{model}") }))
            .await;
        for flag in ["--kv", "--parallel", "--set", "--tune"] {
            assert!(
                values_of(&args, flag).is_empty(),
                "{model} {flag}: {args:?}"
            );
        }
    }
    let chosen = d
        .launch(
            SWIFT_FLASH_NEXT,
            json!({ "name": "chosen", "settings": {
                "kv": "int8", "parallel": 1, "resident_budget": 34,
                "prefill": 1024, "kv_resident": 20480, "vram_reserve": 2048, "expert_cache": 128,
            } }),
        )
        .await;
    assert_eq!(values_of(&chosen, "--kv"), ["int8"]);
    assert_eq!(values_of(&chosen, "--parallel"), ["1"]);
    let mut s = values_of(&chosen, "--set");
    s.sort();
    assert_eq!(
        s,
        [
            "expert-cache=128",
            "kv-resident=20480",
            "prefill=1024",
            "resident-budget-gib=34",
            "vram-reserve-mib=2048",
        ],
        "{chosen:?}"
    );
}

/// KV formats differ by engine (`strata launch --help`, setup.py 0.2.21):
/// int8, q4_0 and k8v4 are Qwen3.8-Flash-Next's, Qwen3.6 and
/// Inkling-2-Mini take fp16 or fp8 on AMD. A format the family's engine
/// doesn't take is not sent, so Strata's own default applies.
#[tokio::test]
async fn a_kv_format_reaches_only_the_engines_that_take_it() {
    let d = desktop().await;
    let kv = |name: &str, kv: &str| json!({ "name": name, "settings": { "kv": kv } });
    let ink_int8 = d.launch(INKLING, kv("ink-int8", "int8")).await;
    assert!(values_of(&ink_int8, "--kv").is_empty(), "{ink_int8:?}");
    let ink_fp8 = d.launch(INKLING, kv("ink-fp8", "fp8")).await;
    assert_eq!(values_of(&ink_fp8, "--kv"), ["fp8"]);
    let q36_q4 = d.launch(QWEN36, kv("q36-q4", "q4_0")).await;
    assert!(values_of(&q36_q4, "--kv").is_empty(), "{q36_q4:?}");
    let q36_fp16 = d.launch(QWEN36, kv("q36-fp16", "fp16")).await;
    assert_eq!(values_of(&q36_fp16, "--kv"), ["fp16"]);
    let swift_fp8 = d.launch(SWIFT_FLASH_NEXT, kv("swift-fp8", "fp8")).await;
    assert!(values_of(&swift_fp8, "--kv").is_empty(), "{swift_fp8:?}");
    let swift_k8v4 = d.launch(SWIFT_FLASH_NEXT, kv("swift-k8v4", "k8v4")).await;
    assert_eq!(values_of(&swift_k8v4, "--kv"), ["k8v4"]);
}

/// Tuning measures the Qwen engines' hipBLASLt tables; Strata skips it for
/// its native Inkling-2-Mini and Hy4-Flash engines, so it's not offered
/// there.
#[tokio::test]
async fn tuning_reaches_only_the_qwen_engines() {
    let d = desktop().await;
    let tune = |name: &str| json!({ "name": name, "settings": { "tune": "quick" } });
    let inkling = d.launch(INKLING, tune("ink")).await;
    assert!(values_of(&inkling, "--tune").is_empty(), "{inkling:?}");
    for model in [QWEN36, SWIFT_FLASH_NEXT] {
        let args = d.launch(model, tune(model)).await;
        assert_eq!(values_of(&args, "--tune"), ["quick"], "{model}");
    }
}

async fn methods(svc: &TestHarness, model: &str) -> Vec<(String, bool)> {
    let body = json!({ "engine_id": "strata", "build_id": "rocm", "model_id": model });
    let resp = svc.post("/api/speculative-options", &body).await;
    assert_eq!(resp.status(), 200, "speculative options for {model}");
    let o: Value = resp.json().await.unwrap();
    o["methods"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| !m["id"].is_null())
        .map(|m| (m["id"].as_str().unwrap().to_owned(), m["available"] == true))
        .collect()
}

/// Strata's drafters per family (`strata launch --help`, `--plan` on each
/// Library Model): Qwen3.6 drafts with its file's MTP block,
/// Qwen3.8-Flash-Next and its fine-tunes with the MTP draft layer Strata
/// downloads, DFlash2 is for Qwen3.8-Flash-Next itself only (Swift falls
/// back to MTP), and Inkling-2-Mini's DSpark is what `--drafting auto` turns
/// on. Only the methods a family's engine runs are offered.
#[tokio::test]
async fn each_family_is_offered_the_drafting_its_engine_runs() {
    let d = desktop().await;
    let available = |list: Vec<(String, bool)>| -> Vec<String> {
        list.into_iter()
            .filter(|(_, ok)| *ok)
            .map(|(id, _)| id)
            .collect()
    };
    assert_eq!(available(methods(&d.svc, INKLING).await), ["dspark"]);
    assert_eq!(available(methods(&d.svc, QWEN36).await), ["mtp"]);
    assert_eq!(
        available(methods(&d.svc, SWIFT_FLASH_NEXT).await),
        ["mtp-layer"]
    );
    let all: Vec<String> = methods(&d.svc, INKLING)
        .await
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert_eq!(all, ["mtp", "mtp-layer", "dflash2", "dspark"]);

    let inkling = d
        .launch(
            INKLING,
            json!({ "name": "dspark", "speculative_method": "dspark" }),
        )
        .await;
    assert_eq!(values_of(&inkling, "--drafting"), ["auto"]);
    let swift = d
        .launch(
            SWIFT_FLASH_NEXT,
            json!({ "name": "layer", "speculative_method": "mtp-layer" }),
        )
        .await;
    assert_eq!(values_of(&swift, "--drafting"), ["mtp"]);
}

/// The user's Inkling Instance said only "exited with code 6"; the reason
/// was Strata's own last line. A crashed Instance quotes the line the
/// manifest marks as the Engine's error (`launch.error_markers`).
#[tokio::test]
async fn a_crashed_strata_instance_says_what_strata_said() {
    let d = desktop().await;
    d.rt.hold_loading();
    let p = create_profile(
        &d.svc,
        json!({
            "engine_id": "strata", "build_id": "rocm", "model_id": INKLING,
            "devices": [GPU], "context_length": 71680,
        }),
    )
    .await;
    let mut events = d.svc.events().await;
    let i = start_instance(&d.svc, p["id"].as_str().unwrap()).await;
    let id = i["id"].as_str().unwrap().to_owned();
    let c = loop {
        if let Some(c) =
            d.rt.running_containers()
                .into_iter()
                .find(|c| c.spec.labels.get("dalinar.instance") == Some(&id))
        {
            break c;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    };
    let said = "strata: The engine stopped while it was loading the model (exit code 1): \
                unknown option: --resident-budget-gib. Run it again; if it repeats, report the log. \
                The engine's log: /data/state/strata/launch/ud-q4_k_xl-70k.engine.log";
    d.rt.emit_log(
        &c.id,
        LogSource::Stdout,
        "    Starting the engine and loading the model.",
    );
    d.rt.emit_log(&c.id, LogSource::Stderr, said);
    d.rt.crash(
        &c.id,
        ContainerExit {
            code: 6,
            oom_killed: false,
        },
    );
    let crashed = wait_state(&mut events, &id, "crashed").await;
    let message = crashed["error"]["message"].as_str().unwrap();
    assert_eq!(crashed["error"]["code"], "exited");
    assert!(message.contains("code 6"), "{message}");
    assert!(
        message.contains("unknown option: --resident-budget-gib"),
        "{message}"
    );
}

// ------------------------------------------------- against Strata's own --help

const LAUNCH_HELP: &str =
    include_str!("../../dalinar-testkit/fixtures/strata-0.2.21/strata-launch-help.txt");
const INKLING_HELP: &str =
    include_str!("../../dalinar-testkit/fixtures/strata-0.2.21/strata-inkling-help.txt");
const ENGINE_HELP: &str =
    include_str!("../../dalinar-testkit/fixtures/strata-0.2.21/strata-engine-help.txt");
const SOURCE: &str =
    include_str!("../../dalinar-testkit/fixtures/strata-0.2.21/source-excerpts.txt");

/// `--flag` words in `text`.
fn flags_in(text: &str) -> std::collections::BTreeSet<String> {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
        .filter(|w| w.starts_with("--") && w.len() > 2)
        .map(str::to_owned)
        .collect()
}

/// `[--flag a|b|c]` in a usage block: the flag's choices.
fn choices_in(usage: &str) -> std::collections::BTreeMap<String, Vec<String>> {
    let mut out = std::collections::BTreeMap::new();
    for part in usage.split('[').skip(1) {
        let inner = part.split(']').next().unwrap_or_default();
        let mut words = inner.split_whitespace();
        if let (Some(flag), Some(values)) = (words.next(), words.next())
            && flag.starts_with("--")
            && values.contains('|')
        {
            out.insert(
                flag.to_owned(),
                values.split('|').map(str::to_owned).collect(),
            );
        }
    }
    out
}

/// A quoted Python tuple on the excerpt line containing `marker`.
fn tuple_after(marker: &str) -> Vec<String> {
    let line = SOURCE.lines().find(|l| l.contains(marker)).unwrap();
    let tuple = &line[line.find('(').unwrap() + 1..line.find(')').unwrap()];
    tuple
        .split(',')
        .map(|w| w.trim().trim_matches('"').to_owned())
        .filter(|w| !w.is_empty())
        .collect()
}

/// One `== <header>` section of the source excerpts, up to the next one.
fn excerpt<'a>(text: &'a str, header: &str) -> &'a str {
    let rest = text.split(header).nth(1).unwrap();
    rest.split("\n== ").next().unwrap()
}

/// What each family's engine takes, from the recorded help and source.
struct Accepts {
    /// `--kv` values.
    kv: Vec<String>,
    /// `--set KEY=...`: the engine options KEY may name.
    set_keys: std::collections::BTreeSet<String>,
}

fn accepts(family: &str) -> Accepts {
    let launch_kv = tuple_after("KV_MODES = (");
    match family {
        "inkling-2-mini" => {
            let serve = INKLING_HELP
                .lines()
                .find(|l| l.contains("--serve"))
                .unwrap();
            let kv_on_hip = tuple_after("INKLING_KV_MODES_SAFE = (");
            let serve_kv = choices_in(serve)["--kv"].clone();
            Accepts {
                kv: kv_on_hip
                    .into_iter()
                    .filter(|k| serve_kv.contains(k))
                    .collect(),
                set_keys: flags_in(serve),
            }
        }
        "qwen36" => Accepts {
            // q36's own widths that `strata launch --kv` lets through.
            kv: tuple_after("kv = a.kv if a.kv in (")
                .into_iter()
                .filter(|k| launch_kv.contains(k))
                .collect(),
            // Its prompt chunk: the engine flag `strata launch --set`
            // writes into its config (docs/QWEN36.md, v0.2.22).
            set_keys: flags_in(excerpt(SOURCE, "docs/QWEN36.md (tag v0.2.22")),
        },
        _ => {
            // The Qwen3.8-Flash-Next engine: its `--kv` lines, and the
            // options its help lists plus those Strata's own setup writes.
            let kv = ENGINE_HELP
                .lines()
                .filter_map(|l| l.trim().strip_prefix("--kv "))
                .flat_map(|rest| rest.split_whitespace().next().unwrap().split('|'))
                .map(str::to_owned)
                .collect();
            let mut set_keys = flags_in(ENGINE_HELP);
            set_keys.extend(
                flags_in(SOURCE.split("setup_config.py (Flash-Next)").nth(1).unwrap())
                    .into_iter()
                    .filter(|f| f == "--resident-budget-gib"),
            );
            // The levers the engine lists in its own `--help` read by
            // Strata's Terminal (params.py PLAIN, v0.2.22).
            set_keys.extend(flags_in(excerpt(
                SOURCE,
                "strata_cli/launch/params.py (PLAIN",
            )));
            Accepts { kv, set_keys }
        }
    }
}

/// Every option in `args` is one `strata launch` takes, with a value it
/// offers, and what reaches the family's engine (`--kv`, `--set`) is what
/// that engine takes.
fn assert_accepted(family: &str, args: &[String]) {
    let usage = LAUNCH_HELP.split("\n\n").next().unwrap();
    let launch_flags = flags_in(usage);
    let choices = choices_in(usage);
    let engine = accepts(family);
    let mut i = 0;
    while i < args.len() {
        let flag = &args[i];
        assert!(
            flag.starts_with("--"),
            "{family}: stray `{flag}` in {args:?}"
        );
        assert!(
            launch_flags.contains(flag),
            "{family}: `strata launch` has no {flag}: {args:?}"
        );
        let value = args.get(i + 1).filter(|v| !v.starts_with("--"));
        if let (Some(v), Some(allowed)) = (value, choices.get(flag)) {
            assert!(
                allowed.contains(v),
                "{family}: {flag} {v} not in {allowed:?}"
            );
        }
        match (flag.as_str(), value) {
            ("--kv", Some(v)) => {
                assert!(
                    engine.kv.contains(v),
                    "{family}: its engine takes --kv {:?}, not {v}",
                    engine.kv
                )
            }
            ("--set", Some(kv)) => {
                let key = format!("--{}", kv.split('=').next().unwrap());
                assert!(
                    engine.set_keys.contains(&key),
                    "{family}: its engine rejects {key}: {args:?}"
                );
            }
            ("--parallel", Some(n)) => assert!(n.parse::<u32>().unwrap() <= 64),
            _ => {}
        }
        i += if value.is_some() { 2 } else { 1 };
    }
}

/// Criterion 2: a Strata launch of each Library Model on this Host builds a
/// command line its engine takes: plain, with every advanced setting
/// chosen (each KV format in turn), and with each drafting method it is
/// offered. Swift-1.5 Qwen3.8-27B is a dense `qwen35` Model Strata doesn't
/// run, so no Profile for it is accepted at all.
#[tokio::test]
async fn every_library_model_gets_a_command_line_its_engine_takes() {
    let d = desktop().await;
    for (model, family) in [
        (INKLING, "inkling-2-mini"),
        (QWEN36, "qwen36"),
        (SWIFT_FLASH_NEXT, "swift"),
    ] {
        let mut runs = vec![json!({})];
        for kv in ["int8", "k8v4", "q4_0", "fp16", "fp8"] {
            runs.push(json!({ "settings": {
                "kv": kv, "parallel": 2, "resident_budget": 40, "tune": "quick", "vision": "cpu",
                "prefill": 1024, "kv_resident": 20480, "vram_reserve": 2048, "expert_cache": 128,
            } }));
        }
        for (id, ok) in methods(&d.svc, model).await {
            if ok {
                runs.push(json!({ "speculative_method": id }));
            }
        }
        for (n, mut run) in runs.into_iter().enumerate() {
            run["name"] = json!(format!("{model}-{n}"));
            let args = d.launch(model, run.clone()).await;
            assert_eq!(values_of(&args, "--family"), [family], "{model}");
            assert_accepted(family, &args);
        }
    }
    let resp = d
        .svc
        .post(
            "/api/launch-profiles",
            &json!({
                "engine_id": "strata", "build_id": "rocm", "model_id": SWIFT_27B,
                "devices": [GPU], "context_length": 32768,
            }),
        )
        .await;
    assert_eq!(resp.status(), 422, "Strata doesn't run the dense Swift 27B");
}

// ------------------------------------------------- opt-in: the real Strata image

const STRATA_IMAGE: &str = "ghcr.io/niko1221/strata:0.2.22-rocm-gfx120x";

/// Criterion 3 (opt-in): `strata launch --plan` in the installed Strata
/// image passes for every Library Model on this Host, with the command line
/// Dalinar builds for it and the Model's real files mounted where the
/// Instance would see them. Nothing is loaded on a GPU (`--plan` changes
/// nothing) and nothing is pulled: it skips without the image or the files.
#[tokio::test]
#[ignore = "real Podman, the installed Strata image and the user's Model Library"]
async fn real_strata_plans_every_library_model() {
    let have_image = std::process::Command::new("podman")
        .args(["image", "exists", STRATA_IMAGE])
        .status()
        .is_ok_and(|s| s.success());
    if !have_image {
        eprintln!("skipped: {STRATA_IMAGE} is not installed");
        return;
    }
    let lib: Value = serde_json::from_str(live_library::LIVE_LIBRARY_JSON).unwrap();
    let root = std::path::PathBuf::from(lib["root"].as_str().unwrap());
    let path_of = |id: &str| -> String {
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
    let d = desktop().await;
    let mut planned = 0;
    for (model, family) in [
        (INKLING, "inkling-2-mini"),
        (QWEN36, "qwen36"),
        (SWIFT_FLASH_NEXT, "swift"),
    ] {
        let path = path_of(model);
        if !root.join(&path).is_dir() {
            eprintln!(
                "skipped {model}: {} is not on this Host",
                root.join(&path).display()
            );
            continue;
        }
        let args = d
            .launch(model, json!({ "name": format!("plan-{model}") }))
            .await;
        let data = tempfile::tempdir().unwrap();
        let out = std::process::Command::new("podman")
            .args([
                "run", "--rm", "--device", "/dev/kfd", "--device", "/dev/dri",
            ])
            .args(["--group-add", "keep-groups", "--ulimit", "memlock=-1:-1"])
            .args(["-e", "STRATA_API_KEY=dalinar-plan-check-0123456789abcdef"])
            .arg("-v")
            .arg(format!("{}:/data", data.path().display()))
            .arg("-v")
            .arg(format!("{}:/models/{path}:ro", root.join(&path).display()))
            .args(["--entrypoint", "strata", STRATA_IMAGE, "launch"])
            .args(&args)
            .args(["--plan", "--output", "json"])
            .output()
            .expect("podman runs");
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        let plan: Value = serde_json::from_str(&stdout)
            .unwrap_or_else(|e| panic!("{model}: no JSON plan ({e}): {stdout}\n{stderr}"));
        eprintln!("{model}: {args:?}\n  plan: {}", plan["plan"]["flags"]);
        assert!(out.status.success(), "{model}: {stdout}\n{stderr}");
        assert_eq!(plan["ok"], true, "{model}: {plan:#}");
        assert_eq!(plan["plan"]["settings"]["family"], family, "{model}");
        // What `--set` passes straight to the engine is what it takes.
        let engine = accepts(family);
        for key in plan["plan"]["settings"]["extra"]
            .as_object()
            .unwrap()
            .keys()
        {
            assert!(
                engine.set_keys.contains(key),
                "{model}: engine rejects {key}"
            );
        }
        planned += 1;
    }
    assert!(planned > 0, "no Library Model was found on this Host");
}

/// Found by a real Inkling start (38): `strata launch --no-tui` returns
/// once the server answers, so the container must stay up after it (as
/// upstream's entrypoint does, while `strata launch --status` says ready,
/// and `strata launch --stop` on SIGTERM); Strata's derived files go under
/// `/data` (`--data-dir`, else the tokenizer lands in the container's own
/// `/packs` and the next start fails); and the server listens beyond the
/// container's loopback (`--access lan`) so the published port reaches it.
#[tokio::test]
async fn a_strata_container_keeps_serving_after_strata_launch_returns() {
    let d = desktop().await;
    let args = d.launch(INKLING, json!({ "name": "stays" })).await;
    assert_eq!(values_of(&args, "--data-dir"), ["/data/Strata-data"]);
    assert_eq!(values_of(&args, "--access"), ["lan"]);
    let c = d.rt.containers().pop().unwrap();
    let ep = c.spec.entrypoint.expect("an entrypoint");
    assert_eq!(&ep[..2], ["sh", "-c"], "{ep:?}");
    let script = &ep[2];
    for part in [
        "strata launch \"$@\"",
        "strata launch --status",
        "trap",
        "strata launch --stop",
        "/data/install/strata-",
    ] {
        assert!(
            script.contains(part),
            "the wrapper lacks {part:?}:\n{script}"
        );
    }
}

/// Opt-in (`DALINAR_STRATA_REAL_START=1`, a free 9060 XT): the container
/// Dalinar builds for the user's Inkling-2-Mini, started by Dalinar's own
/// Podman adapter (its device list, 40) in the installed Strata image on
/// the real GPU: it serves, answers a prompt, stays up
/// after `strata launch` returns, stops on SIGTERM, and starts again on the
/// same `/data`.
#[tokio::test]
#[ignore = "real GPU load: Inkling-2-Mini on the Host's RX 9060 XT (DALINAR_STRATA_REAL_START=1)"]
async fn real_strata_serves_the_users_inkling_2_mini() {
    if std::env::var("DALINAR_STRATA_REAL_START").as_deref() != Ok("1") {
        eprintln!("skipped: set DALINAR_STRATA_REAL_START=1 (loads ~15 GB onto the GPU)");
        return;
    }
    let lib: Value = serde_json::from_str(live_library::LIVE_LIBRARY_JSON).unwrap();
    let dir = std::path::Path::new(lib["root"].as_str().unwrap())
        .join("Inkling-2-Mini/Inkling-2-Mini-UD-Q4_K_XL");
    assert!(dir.is_dir(), "{} is not on this Host", dir.display());
    // GET only: the GPU must be free (the user's own model may be loaded).
    let host = SysfsDeviceProbe::default().snapshot().unwrap();
    let gpu = host
        .devices
        .iter()
        .find(|g| g.id == GPU)
        .expect("the 9060 XT");
    assert!(
        gpu.vram_used_bytes < 2 << 30,
        "the GPU is busy ({} bytes of VRAM in use)",
        gpu.vram_used_bytes
    );
    let d = desktop().await;
    d.launch(INKLING, json!({ "name": "real" })).await;
    // The spec Dalinar built, started by Dalinar's own Podman adapter (40:
    // `/dev/kfd`, every AMD render node, ROCR_VISIBLE_DEVICES = the 9060
    // XT), on the real Model and a scratch `/data`.
    let mut spec = d.rt.containers().pop().unwrap().spec;
    let key = "dalinar-real-start-0123456789abcdef";
    let data = tempfile::tempdir().unwrap();
    let seeded = d.svc.data_dir().join("models");
    let real_root = std::path::Path::new(lib["root"].as_str().unwrap());
    for m in &mut spec.mounts {
        if m.container_path == "/data" {
            m.host_path = data.path().into();
        } else if let Ok(rel) = m.host_path.strip_prefix(&seeded) {
            m.host_path = real_root.join(rel);
        } else {
            panic!("unexpected mount {m:?}");
        }
        assert!(m.host_path.is_dir(), "{m:?}");
    }
    spec.name = format!("dalinar-test-strata-{}", std::process::id());
    spec.image = STRATA_IMAGE.into();
    spec.env.insert("STRATA_API_KEY".into(), key.into());
    let node = gpu.render_node.clone().unwrap();
    spec.gpu.devices = vec![GpuDevice {
        id: gpu.id.clone(),
        render_minor: node.split("renderD").nth(1).and_then(|m| m.parse().ok()),
        render_node: node.into(),
        unique_id: gpu.unique_id,
    }];
    let podman = Podman::new();
    let http = reqwest::Client::new();
    let wait_healthy = async |base: &str| {
        for _ in 0..240 {
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            if let Ok(r) = http.get(format!("{base}/health")).send().await
                && r.status() == 200
            {
                return;
            }
        }
        panic!("Strata didn't answer /health in 20 minutes");
    };
    let started = podman.start_container(&spec).await.expect("starts");
    let base = format!("http://127.0.0.1:{}", started.host_port);
    wait_healthy(&base).await;
    // Well after `strata launch` returned: still up, still answering.
    tokio::time::sleep(std::time::Duration::from_secs(30)).await;
    let reply: Value = http
        .post(format!("{base}/v1/chat/completions"))
        .bearer_auth(key)
        .json(&json!({ "model": "x", "max_tokens": 16,
            "messages": [{ "role": "user", "content": "Say hi in three words." }] }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    eprintln!("Inkling said: {}", reply["choices"][0]["message"]);
    assert!(reply["choices"][0]["message"].is_object(), "{reply:#}");
    podman
        .stop_container(&started.id, std::time::Duration::from_secs(120))
        .await
        .unwrap();
    let exit = podman.wait_container(&started.id).await.unwrap();
    eprintln!("stopped: {exit:?}");
    podman.remove_container(&started.id).await.unwrap();
    // The same /data again: the derived files were kept there.
    let started = podman.start_container(&spec).await.expect("starts again");
    let base = format!("http://127.0.0.1:{}", started.host_port);
    wait_healthy(&base).await;
    podman.remove_container(&started.id).await.unwrap();
}

async fn setting_options(svc: &TestHarness, body: Value) -> Value {
    let resp = svc.post("/api/setting-options", &body).await;
    assert_eq!(resp.status(), 200, "{body}");
    resp.json().await.unwrap()
}

fn state<'a>(o: &'a Value, id: &str) -> &'a Value {
    o["settings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == id)
        .unwrap_or_else(|| panic!("no {id} in {o:#}"))
}

fn option_applies(s: &Value, value: &str) -> bool {
    s["options"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["value"] == value)
        .unwrap()["applies"]
        == true
}

/// What the Profile editor draws from: each setting's standing for the
/// family the Model runs as, so it greys out what the launch won't send.
#[tokio::test]
async fn the_editor_learns_which_settings_apply_to_the_models_family() {
    let d = desktop().await;
    let ink = setting_options(
        &d.svc,
        json!({ "engine_id": "strata", "model_id": INKLING }),
    )
    .await;
    let family = state(&ink, "family");
    assert_eq!(family["default"], "inkling-2-mini");
    assert_eq!(family["from_model"], true);
    assert_eq!(state(&ink, "model_size")["default"], "UD-Q4_K_XL");
    let budget = state(&ink, "resident_budget");
    assert_eq!(budget["applies"], false);
    assert_eq!(budget["engine_decides"], true);
    let why = budget["reason"].as_str().unwrap();
    assert!(
        why.contains("Qwen3.8-Flash-Next") && why.contains("Inkling-2-Mini"),
        "{why}"
    );
    assert_eq!(state(&ink, "tune")["applies"], false);
    let kv = state(&ink, "kv");
    assert_eq!(kv["applies"], true);
    assert!(
        !option_applies(kv, "int8") && option_applies(kv, "fp8"),
        "{kv:#}"
    );
    assert_eq!(state(&ink, "vision")["applies"], true);

    let swift = setting_options(
        &d.svc,
        json!({ "engine_id": "strata", "model_id": SWIFT_FLASH_NEXT }),
    )
    .await;
    assert_eq!(state(&swift, "family")["default"], "swift");
    assert_eq!(state(&swift, "resident_budget")["applies"], true);
    assert!(option_applies(state(&swift, "kv"), "int8"));

    // The user's own family choice counts, as at launch.
    let as_qwen = setting_options(
        &d.svc,
        json!({ "engine_id": "strata", "model_id": INKLING, "settings": { "family": "qwen" } }),
    )
    .await;
    assert_eq!(state(&as_qwen, "resident_budget")["applies"], true);
}
