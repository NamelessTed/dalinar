//! The Engine Catalog through the control API (`GET /api/engines`).

use dalinar::catalog::ManifestFile;
use dalinar_testkit::TestHarness;
use dalinar_testkit::fakes::engines::{FAKE_ENGINE_ID, fake_engine_with};
use serde_json::{Value, json};

fn engine<'a>(catalog: &'a Value, id: &str) -> &'a Value {
    catalog["engines"]
        .as_array()
        .expect("engines array")
        .iter()
        .find(|e| e["id"] == id)
        .unwrap_or_else(|| panic!("no engine `{id}` in {catalog:#}"))
}

#[tokio::test]
async fn lists_llama_cpp_with_its_vulkan_and_rocm_builds() {
    let svc = TestHarness::start().await;
    let catalog: Value = svc.get_json("/api/engines").await;

    let llama = engine(&catalog, "llama-cpp");
    assert_eq!(llama["name"], "llama.cpp");
    assert_eq!(llama["available"], true);
    assert_eq!(llama["support_level"], "supported");
    assert_eq!(llama["installed"], false);
    assert!(llama["description"].as_str().is_some_and(|d| !d.is_empty()));

    let builds = llama["builds"].as_array().expect("builds array");
    let ids: Vec<&str> = builds.iter().map(|b| b["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["vulkan", "rocm"]);
    let rocm = &builds[1];
    assert_eq!(rocm["gpu_stack"], "rocm");
    assert_eq!(rocm["installed"], false);
    assert_eq!(rocm["source"]["kind"], "image");
    assert!(
        rocm["gpu_architectures"]
            .as_array()
            .unwrap()
            .contains(&Value::from("gfx1200")),
        "the ROCm Build supports the RX 9060 XT: {rocm:#}"
    );
    assert!(rocm["version"].as_str().is_some_and(|v| !v.is_empty()));
}

#[tokio::test]
async fn lists_unsloth_with_its_rocm_and_vulkan_prebuilds() {
    let svc = TestHarness::start().await;
    let catalog: Value = svc.get_json("/api/engines").await;

    let unsloth = engine(&catalog, "unsloth");
    assert_eq!(unsloth["name"], "Unsloth llama.cpp");
    assert_eq!(
        unsloth["available"], true,
        "problems: {:#}",
        unsloth["problems"]
    );

    let builds = unsloth["builds"].as_array().expect("builds array");
    let ids: Vec<&str> = builds.iter().map(|b| b["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["vulkan", "rocm"]);
    for b in builds {
        // ADR-0004: no compiling. Unsloth publishes release tarballs, so
        // each Build runs upstream's own download step on a generic base.
        assert_eq!(b["source"]["kind"], "install_steps", "{b:#}");
        assert_eq!(b["version"], "b12776-mix-ef2df21", "{b:#}");
    }

    let vulkan = &builds[0];
    assert_eq!(vulkan["gpu_stack"], "vulkan");
    assert_eq!(
        vulkan["gpu_architectures"],
        json!(["any"]),
        "the Vulkan tarball runs on any AMD GPU with Mesa RADV: {vulkan:#}"
    );

    let rocm = &builds[1];
    assert_eq!(rocm["gpu_stack"], "rocm");
    assert!(
        rocm["gpu_architectures"]
            .as_array()
            .unwrap()
            .contains(&Value::from("gfx1200")),
        "the rocm-gfx120X bundle covers the RX 9060 XT: {rocm:#}"
    );
}

#[tokio::test]
async fn lists_strata_with_designed_offload() {
    let svc = TestHarness::start().await;
    let catalog: Value = svc.get_json("/api/engines").await;

    let strata = engine(&catalog, "strata");
    assert_eq!(strata["name"], "Strata");
    assert_eq!(
        strata["available"], true,
        "problems: {:#}",
        strata["problems"]
    );
    assert_eq!(strata["support_level"], "supported");
    assert_eq!(strata["installed"], false);

    let builds = strata["builds"].as_array().expect("builds array");
    let ids: Vec<&str> = builds.iter().map(|b| b["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["rocm"]);
    let rocm = &builds[0];
    assert_eq!(rocm["gpu_stack"], "rocm");
    assert_eq!(rocm["source"]["kind"], "image");
    assert!(
        rocm["gpu_architectures"]
            .as_array()
            .unwrap()
            .contains(&Value::from("gfx1200")),
        "the ROCm Build supports the RX 9060 XT: {rocm:#}"
    );
    assert!(
        rocm["version"]
            .as_str()
            .is_some_and(|v| !v.is_empty() && v != "latest")
    );

    // Strata plans its expert arena in system RAM on purpose, so its RAM
    // placement is Designed Offload and never a warning.
    assert_eq!(strata["features"]["designed_offload"], true, "{strata:#}");
}

/// Every manifest in `crates/dalinar/engines/` ships in the Catalog and is
/// valid. A manifest that fails here would show its Engine as unavailable.
#[tokio::test]
async fn every_bundled_engine_manifest_is_valid() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("engines");
    let mut files: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| n.ends_with(".toml"))
        .collect();
    files.sort();
    assert!(!files.is_empty(), "no manifests in {}", dir.display());

    let svc = TestHarness::start().await;
    let catalog: Value = svc.get_json("/api/engines").await;
    let engines = catalog["engines"].as_array().unwrap();

    let listed: Vec<&str> = engines
        .iter()
        .map(|e| e["manifest_file"].as_str().unwrap())
        .collect();
    assert_eq!(
        listed, files,
        "every bundled manifest is listed, in file order"
    );
    for e in engines {
        assert_eq!(
            e["available"], true,
            "{} is invalid: {:#}",
            e["manifest_file"], e["problems"]
        );
        assert_eq!(e["problems"], json!([]));
        assert!(!e["builds"].as_array().unwrap().is_empty());
    }
}

/// Start with the bundled manifests plus `extra`, and return the Catalog.
async fn catalog_with(extra: ManifestFile) -> (TestHarness, Value) {
    let svc = TestHarness::builder().engine_manifest(extra).start().await;
    let catalog = svc.get_json("/api/engines").await;
    (svc, catalog)
}

/// The problem paths reported for an unavailable Engine.
fn problem_paths(engine: &Value) -> Vec<String> {
    assert_eq!(
        engine["available"], false,
        "expected unavailable: {engine:#}"
    );
    engine["problems"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["path"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn a_broken_manifest_marks_only_its_engine_unavailable_with_the_reason() {
    let broken = fake_engine_with(|m| m.replace("version = \"0.1.0\"", "version = \"latest\""));
    let (svc, catalog) = catalog_with(broken).await;

    let fake = engine(&catalog, FAKE_ENGINE_ID);
    assert_eq!(fake["name"], "Fake Engine", "still named from its manifest");
    assert_eq!(fake["available"], false);
    assert_eq!(fake["builds"], json!([]));
    let problems = fake["problems"].as_array().unwrap();
    assert!(
        problems.iter().any(|p| p["path"] == "builds.vulkan.version"
            && p["message"].as_str().unwrap().contains("pinned")),
        "{problems:#?}"
    );

    // Other Engines and the rest of the service are unaffected.
    assert_eq!(engine(&catalog, "llama-cpp")["available"], true);
    let host: Value = svc.get_json("/api/host").await;
    assert!(host["devices"].is_array());
    let detail: Value = svc
        .get_json(&format!("/api/engines/{FAKE_ENGINE_ID}"))
        .await;
    assert_eq!(detail["available"], false);
    assert_eq!(detail["problems"], fake["problems"]);
}

#[tokio::test]
async fn a_manifest_that_is_not_toml_is_named_after_its_file_and_says_where_it_breaks() {
    let garbage = ManifestFile::new(
        "mystery-engine.toml",
        "schema_version = 1\n[engine\nid = 3\n",
    );
    let (_svc, catalog) = catalog_with(garbage).await;

    let e = engine(&catalog, "mystery-engine");
    assert_eq!(e["available"], false);
    assert_eq!(e["name"], "mystery-engine");
    assert_eq!(e["manifest_file"], "mystery-engine.toml");
    let msg = e["problems"][0]["message"].as_str().unwrap();
    assert!(msg.starts_with("line 2,"), "{msg}");
}

#[tokio::test]
async fn misspelled_and_missing_keys_are_reported() {
    let typo = fake_engine_with(|m| {
        m.replace(
            "tier = \"basic\"\ntype = \"toggle\"",
            "teir = \"basic\"\ntype = \"toggle\"",
        )
    });
    let (_svc, catalog) = catalog_with(typo).await;
    let msg = engine(&catalog, FAKE_ENGINE_ID)["problems"][0]["message"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(msg.contains("unknown field `teir`"), "{msg}");

    let missing = fake_engine_with(|m| m.replace("vram_overhead_bytes = 268435456\n", ""));
    let (_svc, catalog) = catalog_with(missing).await;
    let msg = engine(&catalog, FAKE_ENGINE_ID)["problems"][0]["message"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(msg.contains("missing field `vram_overhead_bytes`"), "{msg}");
}

#[tokio::test]
async fn reports_every_rule_violation_with_its_path() {
    let broken = fake_engine_with(|m| {
        m.replace("default = 4096", "default = 999999") // outside min..max
            .replace(
                "builds = [\"rocm\"]\nargs = [\"--split\", \"tensor\"]",
                "builds = [\"cuda\"]\nargs = [\"--split\", \"tensor\"]",
            ) // no such Build
            .replace("drafter_args = [\"--draft-model\", \"{drafter}\"]", "") // Drafter method without its Drafter
            .replace(
                "args = [\"--projector\", \"{vision_projector}\"]",
                "args = [\"--projector\", \"{projector}\"]",
            ) // unknown placeholder
            .replace(
                "speculative_method = \"draft\"",
                "speculative_method = \"mtp\"",
            ) // MTP has no Drafter
    });
    let (_svc, catalog) = catalog_with(broken).await;
    let paths = problem_paths(engine(&catalog, FAKE_ENGINE_ID));
    for expected in [
        "settings.context_length.default",
        "multi_device.split_modes.tensor.builds",
        "speculative_methods.draft.drafter_args",
        "vision.args",
        "paired_models.fake-tiny-q4.drafters.fake-tiny-draft.speculative_method",
    ] {
        assert!(
            paths.iter().any(|p| p == expected),
            "no problem at `{expected}`: {paths:#?}"
        );
    }
}

#[tokio::test]
async fn a_build_must_pin_an_upstream_image_tag() {
    for reference in [
        "localhost/dalinar-fake-engine",
        "localhost/dalinar-fake-engine:latest",
    ] {
        let broken = fake_engine_with(|m| {
            m.replace(
                "reference = \"localhost/dalinar-fake-engine:0.1.0-rocm\"",
                &format!("reference = \"{reference}\""),
            )
        });
        let (_svc, catalog) = catalog_with(broken).await;
        let paths = problem_paths(engine(&catalog, FAKE_ENGINE_ID));
        assert_eq!(paths, ["builds.rocm.image.reference"], "for `{reference}`");
    }
}

#[tokio::test]
async fn a_build_device_count_must_be_at_least_one() {
    let broken =
        fake_engine_with(|m| m.replace("id = \"rocm\"\n", "id = \"rocm\"\ndevice_counts = [0]\n"));
    let (_svc, catalog) = catalog_with(broken).await;
    assert_eq!(
        problem_paths(engine(&catalog, FAKE_ENGINE_ID)),
        ["builds.rocm.device_counts"]
    );
}

#[tokio::test]
async fn context_length_is_required_and_always_basic() {
    let advanced = fake_engine_with(|m| {
        m.replace(
            "role = \"context_length\"\nname = \"Context length\"\ndescription = \"Tokens of context per request.\"\ntier = \"basic\"",
            "role = \"context_length\"\nname = \"Context length\"\ndescription = \"Tokens of context per request.\"\ntier = \"advanced\"",
        )
    });
    let (_svc, catalog) = catalog_with(advanced).await;
    assert_eq!(
        problem_paths(engine(&catalog, FAKE_ENGINE_ID)),
        ["settings.context_length.tier"]
    );

    let none = fake_engine_with(|m| m.replace("role = \"context_length\"\n", ""));
    let (_svc, catalog) = catalog_with(none).await;
    assert_eq!(
        problem_paths(engine(&catalog, FAKE_ENGINE_ID)),
        ["settings"]
    );
}

#[tokio::test]
async fn a_code_hook_must_be_one_dalinar_has() {
    let hooked = fake_engine_with(|m| {
        m.replace(
            "schema_version = 1\n",
            "schema_version = 1\nhook = \"my-special-launcher\"\n",
        )
    });
    let (_svc, catalog) = catalog_with(hooked).await;
    let e = engine(&catalog, FAKE_ENGINE_ID);
    assert_eq!(problem_paths(e), ["hook"]);
}

#[tokio::test]
async fn the_file_name_must_match_the_engine_id() {
    let misnamed = ManifestFile::new(
        "other-name.toml",
        dalinar_testkit::fakes::engines::FAKE_ENGINE_MANIFEST,
    );
    let (_svc, catalog) = catalog_with(misnamed).await;
    let e = engine(&catalog, FAKE_ENGINE_ID);
    assert_eq!(e["manifest_file"], "other-name.toml");
    assert_eq!(problem_paths(e), ["engine.id"]);
}

#[tokio::test]
async fn the_fake_engine_is_available_to_tests_and_speaks_the_openai_api() {
    let plain = TestHarness::start().await;
    let catalog: Value = plain.get_json("/api/engines").await;
    assert!(
        !catalog.to_string().contains(FAKE_ENGINE_ID),
        "the fake Engine is never in the real Catalog"
    );

    let svc = TestHarness::builder().fake_engine().start().await;
    let fake: Value = svc
        .get_json(&format!("/api/engines/{FAKE_ENGINE_ID}"))
        .await;
    assert_eq!(fake["available"], true, "{:#}", fake["problems"]);
    assert_eq!(fake["launch"]["api"], "openai");
    assert_eq!(fake["launch"]["health_path"], "/health");
    let builds: Vec<&str> = fake["builds"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["id"].as_str().unwrap())
        .collect();
    assert_eq!(builds, ["vulkan", "rocm"]);
    assert_eq!(fake["builds"][1]["support_level"], "beta");
}

#[tokio::test]
async fn engine_detail_answers_settings_speculative_methods_and_multi_device_abilities() {
    let svc = TestHarness::builder().fake_engine().start().await;
    let e: Value = svc
        .get_json(&format!("/api/engines/{FAKE_ENGINE_ID}"))
        .await;

    let ctx = &e["settings"][0];
    assert_eq!(ctx["id"], "context_length");
    assert_eq!(ctx["role"], "context_length");
    assert_eq!(ctx["type"], "integer");
    assert_eq!(ctx["tier"], "basic");
    assert_eq!(
        (
            ctx["min"].clone(),
            ctx["max"].clone(),
            ctx["default"].clone()
        ),
        (json!(256), json!(131072), json!(4096))
    );
    assert!(ctx.get("args").is_none(), "launch templates stay internal");
    let types: Vec<&str> = e["settings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["type"].as_str().unwrap())
        .collect();
    assert_eq!(types, ["integer", "integer", "enum", "float", "toggle"]);
    assert_eq!(e["settings"][2]["options"][2]["value"], "auto");

    let spec: Vec<(&str, bool)> = e["speculative_methods"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| {
            (
                m["kind"].as_str().unwrap(),
                m["needs_drafter"].as_bool().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        spec,
        [("mtp", false), ("draft_model", true), ("ngram", false)]
    );

    assert_eq!(e["multi_device"]["supported"], true);
    let tensor = &e["multi_device"]["split_modes"][1];
    assert_eq!(tensor["id"], "tensor");
    assert_eq!(tensor["device_counts"], json!([2, 4, 8]));
    assert_eq!(tensor["identical_devices"], true);
    assert_eq!(tensor["builds"], json!(["rocm"]));

    assert_eq!(e["designed_offload"]["enabled"], false);
    assert_eq!(e["vision"]["supported"], true);
    assert_eq!(e["models"]["formats"], json!(["gguf", "safetensors"]));

    let offsite = &e["paired_models"][1];
    assert_eq!(offsite["support_level"], "beta");
    assert_eq!(offsite["source"]["kind"], "url");
    assert_eq!(
        e["paired_models"][0]["drafters"][0]["speculative_method"],
        "draft"
    );
    assert_eq!(e["features"]["paired_models"], 2);
    assert_eq!(
        e["features"]["split_modes"],
        json!([{"id": "layer", "name": "Layer split"}, {"id": "tensor", "name": "Tensor parallel"}])
    );
}

#[tokio::test]
async fn an_unknown_engine_is_a_json_404() {
    let svc = TestHarness::start().await;
    let resp = svc.get("/api/engines/no-such-engine").await;
    assert_eq!(resp.status(), 404);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["code"], "engine_not_found");
}

#[tokio::test]
async fn the_engines_page_reads_the_catalog_from_the_control_api() {
    let svc = TestHarness::start().await;
    let resp = svc.get("/js/pages/engines.js").await;
    assert_eq!(resp.status(), 200);
    let js = resp.text().await.unwrap();
    assert!(js.contains("export function mount"));
    assert!(js.contains("/api/engines"));
    assert_eq!(svc.get("/css/pages/engines.css").await.status(), 200);
}
