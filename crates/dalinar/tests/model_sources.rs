//! EC-01 / 59: Model Sources (`[sources]` in the manifest schema). Hugging
//! Face is the only Model Source Dalinar ships: the four non-canonical
//! sources researched for EC-01 (an Hugging Face mirror, ModelScope,
//! Civitai, OCI `ai/*` repos) were removed in ticket 59 because no
//! manifest ever bundled a reference to them. Selecting a source is still
//! data, not code (ADR-0002): a manifest names `huggingface` today, and a
//! future adapter would be added the same way.

use std::fs;

use dalinar_testkit::fakes::container_runtime::FakeContainerRuntime;
use dalinar_testkit::fakes::devices::{fake_host, radeon_610m, rx9060xt};
use dalinar_testkit::fakes::engines::{FAKE_ENGINE_ID, fake_engine_with};
use dalinar_testkit::fakes::gguf::gguf;
use dalinar_testkit::flows::import as import_;
use dalinar_testkit::flows::{
    TINY_FILE, TINY_REPO, create_profile, download, download_from, install, start_instance,
    tiny_source, wait_state,
};
use dalinar_testkit::{FakeDeviceProbe, TestHarness};
use serde_json::{Value, json};

fn engine(catalog: &Value, id: &str) -> Value {
    let engines = catalog["engines"].as_array().expect("engines array");
    for e in engines {
        if e["id"] == id {
            return e.clone();
        }
    }
    panic!("no engine `{id}` in {catalog:#}");
}

#[tokio::test]
async fn accepts_a_manifest_naming_huggingface_as_its_model_source() {
    let svc = TestHarness::builder()
        .engine_manifest(fake_engine_with(|m| {
            m + r#"

[[sources]]
source = "huggingface"
name_pattern = "unsloth/{model}-GGUF"
"#
        }))
        .start()
        .await;
    let catalog: Value = svc.get_json("/api/engines").await;
    let fake = engine(&catalog, FAKE_ENGINE_ID);
    assert_eq!(
        fake["available"], true,
        "a manifest naming Hugging Face as its Model Source is available: {fake:#}"
    );
    assert_eq!(
        fake["model_source_names"],
        json!(["huggingface"]),
        "{fake:#}"
    );
}

/// Ticket 59: the decision is enforced in the schema itself — a manifest
/// naming a removed source fails to load at all, the same as any other
/// unknown enum value, rather than quietly being ignored.
#[tokio::test]
async fn a_manifest_naming_a_removed_source_is_refused() {
    for removed in ["hf_mirror", "modelscope", "civitai", "oci"] {
        let svc = TestHarness::builder()
            .engine_manifest(fake_engine_with(|m| {
                m + &format!("\n\n[[sources]]\nsource = \"{removed}\"\n")
            }))
            .start()
            .await;
        let catalog: Value = svc.get_json("/api/engines").await;
        let fake = engine(&catalog, FAKE_ENGINE_ID);
        assert_eq!(
            fake["available"], false,
            "`{removed}` is no longer a valid Model Source: {fake:#}"
        );
    }
}

#[tokio::test]
async fn forced_off_self_download_switches_reach_the_launch() {
    let rt = FakeContainerRuntime::new();
    let svc = TestHarness::builder()
        .engine_manifest(fake_engine_with(|m| {
            m + r#"

[[sources]]
source = "huggingface"
self_download_off = { env = { "MODELSCOPE_ALLOW_DOWNLOAD" = "false" }, args = [ "--no-model-download" ] }
"#
        }))
        .model_source(tiny_source())
        .container_runtime(rt.clone())
        .device_probe(FakeDeviceProbe::new(fake_host(vec![rx9060xt(0), radeon_610m(0)])))
        .start()
        .await;
    install(&svc, "fake-engine", "vulkan").await;
    let model = download(&svc, TINY_REPO, TINY_FILE).await;
    let profile = create_profile(
        &svc,
        json!({
            "engine_id": "fake-engine",
            "build_id": "vulkan",
            "model_id": model,
            "devices": ["0000:03:00.0"],
            "context_length": 4096,
            "extra_args": "--user-flag",
        }),
    )
    .await;
    let mut events = svc.events().await;
    let inst = start_instance(&svc, profile["id"].as_str().unwrap()).await;
    wait_state(&mut events, inst["id"].as_str().unwrap(), "ready").await;
    let spec = rt
        .containers()
        .last()
        .expect("a container was started")
        .spec
        .clone();
    let envs = spec.env.clone();
    let args = spec.args.clone();
    assert_eq!(
        spec.env["MODELSCOPE_ALLOW_DOWNLOAD"], "false",
        "the Engine must not fetch Models itself: {envs:?}"
    );
    let at = args.iter().position(|a| *a == "--no-model-download");
    assert!(
        at.is_some(),
        "the self-download argument is missing: {args:?}"
    );
    assert_eq!(
        args.iter()
            .last()
            .map(|a| a.to_string())
            .unwrap_or("?".to_owned()),
        "--user-flag",
        "the user's own argument still comes last (07): {args:?}"
    );
}

#[tokio::test]
async fn rejects_a_manifest_with_broken_source_entries() {
    let svc = TestHarness::builder()
        .engine_manifest(fake_engine_with(|m| {
            m + r#"

[[sources]]
source = "huggingface"
default = true

[[sources]]
source = "huggingface"
default = true
base_url = "http://example.invalid"
name_pattern = "no-placeholder-here"
"#
        }))
        .start()
        .await;
    let catalog: Value = svc.get_json("/api/engines").await;
    let fake = engine(&catalog, FAKE_ENGINE_ID);
    assert_eq!(fake["available"], false, "broken [sources] must not load");
    let problems = fake["problems"]
        .as_array()
        .expect("problems")
        .iter()
        .map(|p| p["message"].as_str().unwrap_or("").to_owned())
        .collect::<Vec<String>>();
    let joined = problems.join("\n");
    for want in [
        "duplicate source `huggingface`",
        "at most one source may be the default",
        "must be an `https://` origin",
        "must use the `{model}` placeholder",
    ] {
        assert!(
            joined.contains(want),
            "problem mentioning `{want}` missing: {joined}"
        );
    }
}

#[tokio::test]
async fn downloads_record_which_model_source_they_came_from() {
    let svc = TestHarness::builder()
        .model_source(tiny_source())
        .start()
        .await;
    let model = download_from(&svc, TINY_REPO, TINY_FILE, Some("huggingface".to_string())).await;
    let library: Value = svc.get_json("/api/library").await;
    let mut found: Value = Value::Null;
    for family in library["families"].as_array().expect("families") {
        for m in family["models"].as_array().expect("models") {
            if m["id"] == model {
                found = m.clone();
            }
        }
    }
    assert_ne!(
        found,
        Value::Null,
        "the Model is in the Library: {library:#}"
    );
    assert_eq!(
        found["provenance"]["source"],
        json!("huggingface"),
        "{found:#}"
    );
    assert_eq!(
        found["provenance"]["repo_id"],
        json!(TINY_REPO),
        "{found:#}"
    );
}

#[tokio::test]
async fn every_download_row_names_its_model_source() {
    // Box d's data: the Downloader shows a Model Source per job, so both
    // `POST /api/downloads`'s answer and `GET /api/downloads` name it.
    let svc = TestHarness::builder()
        .model_source(tiny_source())
        .start()
        .await;
    let plain: Value = svc
        .post_json(
            "/api/downloads",
            &json!({ "repo_id": TINY_REPO, "file": TINY_FILE }),
        )
        .await;
    assert_eq!(
        plain["source"],
        json!("huggingface"),
        "a download that names no source is Hugging Face: {plain:#}"
    );
    let queue: Value = svc.get_json("/api/downloads").await;
    let rows = queue["downloads"].as_array().expect("downloads");
    assert_eq!(rows.len(), 1, "{queue:#}");
    assert_eq!(
        rows[0]["source"],
        json!("huggingface"),
        "the queue row keeps its Model Source: {queue:#}"
    );
}

#[tokio::test]
async fn a_search_answer_names_the_source_that_served_it() {
    // The Discover page labels its results from the reply, so the payload
    // says which Model Source answered — the question the user picked.
    let svc = TestHarness::builder()
        .model_source(tiny_source())
        .start()
        .await;
    let hf: Value = svc.get_json("/api/sources/huggingface/search?q=tiny").await;
    assert_eq!(hf["source"], json!("huggingface"), "{hf:#}");
    assert!(
        hf.to_string().contains(TINY_REPO),
        "the source answers its own search: {hf:#}"
    );
}

#[tokio::test]
async fn the_model_source_menu_lists_exactly_huggingface() {
    // `GET /api/sources` is what the UI offers search per source: ticket 59
    // left exactly one adapter, and every removed name is refused rather
    // than quietly served by Hugging Face.
    let svc = TestHarness::start().await;
    let menu: Value = svc.get_json("/api/sources").await;
    let options = menu["sources"].as_array().expect("sources");
    let names: Vec<String> = options
        .iter()
        .map(|s| s["name"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(names, ["huggingface".to_owned()], "{menu:#}");
    for removed in ["hf_mirror", "modelscope", "civitai", "oci"] {
        let absent = svc
            .get(&format!("/api/sources/{removed}/search?q=tiny"))
            .await;
        assert_eq!(
            absent.status().as_u16(),
            404,
            "`{removed}` must have no adapter left"
        );
        let absent_body: Value = absent.json().await.unwrap();
        assert_eq!(
            absent_body["error"]["code"],
            json!("unknown_source"),
            "{absent_body:#}"
        );
    }
}

#[tokio::test]
async fn an_import_claims_no_model_source() {
    // (EC-01 + 14's Provenance note) Honest absence: an imported Model
    // came from a folder, not a Model Source, and the Library says nothing
    // about one instead of naming Hugging Face for it.
    let svc = TestHarness::start().await;
    let folder = tempfile::tempdir().unwrap();
    let model = folder.path().join("Qwen3.6-27B-Q4_K_M.gguf");
    fs::write(
        &model,
        gguf("qwen3")
            .name("Qwen3.6-27B")
            .file_type(15)
            .filler(6_000)
            .bytes(),
    )
    .unwrap();
    import_(
        &svc,
        &json!({
            "models": [{
                "files": [model],
                "name": "Qwen3.6-27B-Q4_K_M",
                "family": { "id": "Qwen/Qwen3.6-27B", "name": "Qwen3.6-27B" },
            }],
        }),
    )
    .await;
    let library: Value = svc.get_json("/api/library").await;
    let models: Vec<&Value> = library["families"]
        .as_array()
        .expect("families")
        .iter()
        .flat_map(|f| f["models"].as_array().expect("models"))
        .collect();
    assert_eq!(models.len(), 1, "{library:#}");
    let m = models.first().expect("one imported Model");
    assert_eq!(m["provenance"]["source"], json!("imported"), "{m:#}");
    assert!(
        m["provenance"].get("model_source").is_none(),
        "an import names no Model Source: {m:#}"
    );
}
