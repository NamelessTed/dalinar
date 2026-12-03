//! Compatibility against the user's real Model Library (33): the Models
//! `GET /api/library` listed on the desktop Host on 2026-11-26, asked
//! through `POST /api/compatibility` as the Engine page, the Library page
//! and the Launch Profile editor ask it.

use dalinar_testkit::fakes::devices::{fake_host, radeon_610m, rx9060xt};
use dalinar_testkit::fakes::live_library::{
    self, DSPARK_DRAFTER, INKLING, QWEN36, SWIFT_27B, SWIFT_FLASH_NEXT,
};
use dalinar_testkit::flows::{create_profile, install, start_instance, wait_state};
use dalinar_testkit::{FakeContainerRuntime, FakeDeviceProbe, TestHarness};
use serde_json::{Value, json};

const GPU: &str = "0000:03:00.0";

/// The desktop Host (RX 9060 XT + Radeon 610M) with the live Library.
async fn desktop() -> TestHarness {
    desktop_with(FakeContainerRuntime::new()).await
}

async fn desktop_with(rt: FakeContainerRuntime) -> TestHarness {
    let svc = TestHarness::builder()
        .container_runtime(rt)
        .device_probe(FakeDeviceProbe::new(fake_host(vec![
            rx9060xt(0),
            radeon_610m(1),
        ])))
        .start()
        .await;
    live_library::seed(&svc.data_dir().join("models"));
    svc
}

async fn compat(svc: &TestHarness, body: Value) -> Value {
    let resp = svc.post("/api/compatibility", &body).await;
    assert_eq!(resp.status(), 200, "compatibility {body}");
    resp.json().await.unwrap()
}

fn option<'a>(list: &'a Value, id: &str) -> &'a Value {
    list.as_array()
        .unwrap()
        .iter()
        .find(|o| o["id"] == id)
        .unwrap_or_else(|| panic!("no `{id}` in {list}"))
}

#[tokio::test]
async fn the_fixture_is_the_users_library() {
    let svc = desktop().await;
    let lib: Value = svc.get_json("/api/library").await;
    let mut ids: Vec<&str> = lib["families"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|f| f["models"].as_array().unwrap())
        .map(|m| m["id"].as_str().unwrap())
        .collect();
    ids.sort();
    let mut want = vec![SWIFT_FLASH_NEXT, SWIFT_27B, QWEN36, INKLING, DSPARK_DRAFTER];
    want.sort();
    assert_eq!(ids, want);
}

/// Strata's verdict on a Library Model, from the Engine page (engine
/// direction) and from the Model's side (what the Profile editor asks when
/// started from a Model).
async fn strata_says(svc: &TestHarness, model: &str) -> (Value, Value) {
    let by_engine = compat(svc, json!({ "engine_id": "strata" })).await;
    let by_model = compat(svc, json!({ "model_id": model })).await;
    (
        option(&by_engine["models"], model).clone(),
        option(&by_model["engines"], "strata").clone(),
    )
}

#[tokio::test]
async fn strata_runs_the_users_inkling_2_mini() {
    let svc = desktop().await;
    // The GGUF says `inkling2_loop`: the layout mainline llama.cpp reads and
    // strata-inkling reports for this very file (Strata issue #6852).
    let (row, engine) = strata_says(&svc, INKLING).await;
    assert_eq!(row["status"], "compatible", "{row}");
    assert_eq!(engine["status"], "compatible", "{engine}");
}

#[tokio::test]
async fn strata_runs_the_users_swift_qwen3_8_flash_next() {
    let svc = desktop().await;
    let (row, engine) = strata_says(&svc, SWIFT_FLASH_NEXT).await;
    assert_eq!(row["status"], "compatible", "{row}");
    assert_eq!(engine["status"], "compatible", "{engine}");
    let family = compat(
        &svc,
        json!({ "family_id": "ukisai/Swift1.5-Qwen3.8-Flash-Next" }),
    )
    .await;
    let strata = option(&family["engines"], "strata");
    assert_eq!(strata["status"], "compatible", "{strata}");
    assert_eq!(strata["models"], json!([SWIFT_FLASH_NEXT]));
}

#[tokio::test]
async fn strata_greys_out_the_dense_swift_27b_with_a_reason() {
    let svc = desktop().await;
    // Qwen3.8-27B (`qwen35`) is a dense Model; Strata's catalog runs only
    // its MoE Families (research/strata.md "Models").
    let (row, _) = strata_says(&svc, SWIFT_27B).await;
    assert_eq!(row["status"], "incompatible", "{row}");
    assert!(row["reason"].as_str().unwrap().contains("qwen35"), "{row}");
}

/// Start a Profile of `model` on `engine`/`build` with nothing else
/// chosen, and return the args its container got.
async fn launched_args(
    svc: &TestHarness,
    rt: &FakeContainerRuntime,
    engine: &str,
    build: &str,
    model: &str,
) -> Vec<String> {
    let p = create_profile(
        svc,
        json!({
            "engine_id": engine, "build_id": build, "model_id": model,
            "devices": [GPU], "context_length": 32768, "name": model,
        }),
    )
    .await;
    let mut events = svc.events().await;
    let i = start_instance(svc, p["id"].as_str().unwrap()).await;
    let id = i["id"].as_str().unwrap().to_owned();
    wait_state(&mut events, &id, "ready").await;
    rt.containers()
        .into_iter()
        .rfind(|c| c.spec.labels.get("dalinar.instance") == Some(&id))
        .unwrap()
        .spec
        .args
}

fn values_of<'a>(args: &'a [String], flag: &str) -> Vec<&'a str> {
    args.windows(2)
        .filter(|w| w[0] == flag)
        .map(|w| w[1].as_str())
        .collect()
}

/// Strata's family and size follow the Model. The Library's Family id is
/// the GGUF's `base_model` (`ukisai/Swift1.5-Qwen3.8-Flash-Next`), a near
/// miss of the repo name Strata's catalog uses (`Swift-1.5-...`): it is
/// still Swift 1.5, not plain Qwen3.8-Flash-Next by architecture.
#[tokio::test]
async fn strata_launches_the_users_models_as_their_own_family_and_size() {
    let rt = FakeContainerRuntime::new();
    let svc = desktop_with(rt.clone()).await;
    install(&svc, "strata", "rocm").await;

    let args = launched_args(&svc, &rt, "strata", "rocm", SWIFT_FLASH_NEXT).await;
    assert_eq!(values_of(&args, "--family"), ["swift"], "{args:?}");
    assert_eq!(values_of(&args, "--model"), ["IQ2_XS"], "{args:?}");

    let args = launched_args(&svc, &rt, "strata", "rocm", INKLING).await;
    assert_eq!(values_of(&args, "--family"), ["inkling-2-mini"], "{args:?}");
    assert_eq!(values_of(&args, "--model"), ["UD-Q4_K_XL"], "{args:?}");

    let args = launched_args(&svc, &rt, "strata", "rocm", QWEN36).await;
    assert_eq!(values_of(&args, "--family"), ["qwen36"], "{args:?}");
    assert_eq!(values_of(&args, "--model"), ["UD-Q4_K_XL"], "{args:?}");
}

/// A Drafter is a Library Model, but it only proposes tokens for its
/// Family's Models: no Engine offers it as the Model to run (the Engine
/// page, the Model's own page and the Profile editor all grey it out, with
/// the reason), and saving a Profile with it as the Model is refused. It
/// stays in the Drafter picker.
#[tokio::test]
async fn the_dspark_drafter_is_offered_only_as_a_drafter() {
    let rt = FakeContainerRuntime::new();
    let svc = desktop_with(rt).await;
    install(&svc, "llama-cpp", "vulkan").await;

    for engine in ["llama-cpp", "unsloth", "strata"] {
        let reply = compat(&svc, json!({ "engine_id": engine })).await;
        let row = option(&reply["models"], DSPARK_DRAFTER);
        assert_eq!(row["status"], "incompatible", "{engine}: {row}");
        let reason = row["reason"].as_str().unwrap();
        assert!(reason.contains("Drafter"), "{engine}: {reason}");
        assert!(reason.contains("Inkling-2-Mini"), "{engine}: {reason}");
    }
    let reply = compat(&svc, json!({ "model_id": DSPARK_DRAFTER })).await;
    for e in reply["engines"].as_array().unwrap() {
        assert_eq!(e["status"], "incompatible", "{e}");
    }
    let family = compat(&svc, json!({ "family_id": "Inkling-2-Mini" })).await;
    let unsloth = option(&family["engines"], "unsloth");
    assert_eq!(unsloth["models"], json!([INKLING]), "{unsloth}");
    // An Engine that runs nothing in the Family says why for the Model, not
    // that the Drafter is a Drafter.
    let vllm = option(&family["engines"], "vllm");
    let reason = vllm["reason"].as_str().unwrap();
    assert!(reason.contains("Inkling-2-Mini-UD-Q4_K_XL"), "{reason}");

    let resp = svc
        .post(
            "/api/launch-profiles",
            &json!({
                "name": "drafter", "engine_id": "llama-cpp", "build_id": "vulkan",
                "model_id": DSPARK_DRAFTER, "devices": [GPU], "context_length": 4096,
            }),
        )
        .await;
    assert_eq!(resp.status().as_u16(), 422);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["code"], "model_incompatible", "{body:#}");

    // Still the Drafter for Inkling-2-Mini's DSpark.
    let spec: Value = svc
        .post(
            "/api/speculative-options",
            &json!({ "engine_id": "llama-cpp", "build_id": "vulkan", "model_id": INKLING }),
        )
        .await
        .json()
        .await
        .unwrap();
    let dspark = option(&spec["methods"], "draft-dspark");
    assert_eq!(dspark["available"], true, "{dspark}");
    assert!(
        dspark["drafters"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["model_id"] == DSPARK_DRAFTER),
        "{dspark}"
    );
}

/// Every Engine's answer for every Model of the live Library, against what
/// the pinned Engine really loads: mainline llama.cpp b12808 and the
/// Unsloth fork (b12676) read `qwen4exp` (since 2026-08-27), `qwen35`,
/// `qwen35moe` and `inkling2_loop` (>= b12611); Strata runs its MoE
/// catalog only; vLLM reads safetensors and Radiance `.rad`. The Drafter
/// runs nowhere on its own.
#[tokio::test]
async fn every_engine_answers_for_every_model_as_it_really_loads() {
    let svc = desktop().await;
    let runs = |engine: &str| -> Vec<&str> {
        match engine {
            "llama-cpp" | "unsloth" => vec![SWIFT_FLASH_NEXT, SWIFT_27B, QWEN36, INKLING],
            "strata" => vec![SWIFT_FLASH_NEXT, QWEN36, INKLING],
            _ => vec![],
        }
    };
    for engine in ["llama-cpp", "unsloth", "strata", "vllm", "radiance"] {
        let reply = compat(&svc, json!({ "engine_id": engine })).await;
        for model in [SWIFT_FLASH_NEXT, SWIFT_27B, QWEN36, INKLING, DSPARK_DRAFTER] {
            let row = option(&reply["models"], model);
            let want = if runs(engine).contains(&model) {
                "compatible"
            } else {
                "incompatible"
            };
            assert_eq!(row["status"], want, "{engine} × {model}: {row}");
            if want == "incompatible" {
                assert!(row["reason"].is_string(), "{engine} × {model}: {row}");
            }
        }
    }
}

/// vLLM can't run anything here, correctly: the Library is all GGUF. The
/// Engine's answer says so in one line, with the format to look for in
/// Discover, so the Engine page and the Profile editor can say why.
#[tokio::test]
async fn an_engine_that_runs_none_of_the_library_says_why() {
    let svc = desktop().await;
    let vllm = compat(&svc, json!({ "engine_id": "vllm" })).await;
    assert_eq!(
        vllm["library_note"],
        json!({
            "code": "no_model_in_format",
            "message": "vLLM needs safetensors Models; your Library has none",
            "discover_format": "safetensors",
        })
    );
    // Radiance's `.rad` Models come from its own Paired Models, not Discover.
    let radiance = compat(&svc, json!({ "engine_id": "radiance" })).await;
    assert_eq!(radiance["library_note"]["code"], "no_model_in_format");
    assert_eq!(radiance["library_note"]["discover_format"], Value::Null);
    // An Engine that runs some Library Model has nothing to explain.
    let llama = compat(&svc, json!({ "engine_id": "llama-cpp" })).await;
    assert_eq!(
        llama["library_note"],
        Value::Null,
        "{}",
        llama["library_note"]
    );
}

#[tokio::test]
async fn an_empty_library_points_at_discover() {
    let svc = TestHarness::start().await;
    let vllm = compat(&svc, json!({ "engine_id": "vllm" })).await;
    assert_eq!(vllm["library_note"]["code"], "library_empty");
    assert_eq!(vllm["library_note"]["discover_format"], "safetensors");
}

async fn ui_text(svc: &TestHarness, path: &str) -> String {
    let resp = svc.get(path).await;
    assert_eq!(resp.status(), 200, "{path}");
    resp.text().await.unwrap()
}

/// The Engine page and the Profile editor show the Engine's `library_note`
/// (why nothing in the Library runs) and link to Discover filtered to the
/// format it names; Discover reads that filter from its address. None of
/// them names an Engine or a format itself.
#[tokio::test]
async fn the_engine_page_and_the_profile_editor_say_why_nothing_runs() {
    let svc = TestHarness::start().await;
    let panel = ui_text(&svc, "/js/models/compatibility.js").await;
    let editor = ui_text(&svc, "/js/pages/launch-profiles.js").await;
    assert!(
        panel.contains("library_note"),
        "the panel must show library_note"
    );
    assert!(
        panel.contains("discover_format"),
        "the panel must link to Discover"
    );
    assert!(
        panel.contains("#/models-discover/?format="),
        "the panel must link to Discover"
    );
    // The editor shows the same note, through the panel's renderer.
    assert!(editor.contains("library_note") && editor.contains("libraryNote"));
    for (what, js) in [
        ("the Engine page panel", &panel),
        ("the Profile editor", &editor),
    ] {
        for forbidden in ["vllm", "vLLM", "\"safetensors\""] {
            assert!(!js.contains(forbidden), "{what} knows `{forbidden}`");
        }
    }
    let discover = ui_text(&svc, "/js/pages/models-discover.js").await;
    assert!(
        discover.contains("format="),
        "Discover must pass the format filter"
    );
    assert!(
        discover.contains("URLSearchParams"),
        "Discover must read ?format= from its address"
    );
}
