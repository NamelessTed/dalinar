//! Safe deletion (ticket 14): deleting a Model from the Library or
//! uninstalling an Engine Build is refused while an Instance runs on it,
//! warned about with the Launch Profiles it would otherwise break, and marks
//! those Profiles broken — never deleting them. A broken Profile can't be
//! started, and comes back on its own when the Model or Build it lost is
//! restored, whether it came back by download or by import.

use std::fs;
use std::time::Duration;

use dalinar_testkit::fakes::devices::{fake_host, radeon_610m, rx9060xt};
use dalinar_testkit::fakes::gguf::gguf;
use dalinar_testkit::flows::{
    TINY_FILE, TINY_REPO, create_profile, download, install, start_instance, tiny_source,
    wait_state,
};
use dalinar_testkit::{FakeDeviceProbe, TestHarness, TestHarnessBuilder};
use serde_json::{Value, json};

const ENGINE: &str = "fake-engine";
const BUILD: &str = "vulkan";
const VULKAN_INSTALL: &str = "/api/engines/fake-engine/builds/vulkan/install";

fn builder() -> TestHarnessBuilder {
    TestHarness::builder()
        .fake_engine()
        .model_source(tiny_source())
        .device_probe(FakeDeviceProbe::new(fake_host(vec![
            rx9060xt(0),
            radeon_610m(0),
        ])))
}

/// The fake Engine Build installed and the tiny Model in the Library.
async fn ready(b: TestHarnessBuilder) -> (TestHarness, String) {
    let svc = b.start().await;
    install(&svc, ENGINE, BUILD).await;
    let model = download(&svc, TINY_REPO, TINY_FILE).await;
    (svc, model)
}

fn body(model: &str) -> Value {
    json!({
        "engine_id": ENGINE,
        "build_id": BUILD,
        "model_id": model,
        "devices": ["0000:03:00.0"],
        "context_length": 8192,
    })
}

/// A saved Profile of `model`, named `name`.
async fn profile_named(svc: &TestHarness, model: &str, name: &str) -> Value {
    let mut b = body(model);
    b["name"] = json!(name);
    create_profile(svc, b).await
}

/// `DELETE path`; returns the status and body.
async fn delete(svc: &TestHarness, path: &str) -> (u16, Value) {
    let resp = svc.delete(path).await;
    let status = resp.status().as_u16();
    let body = resp.json::<Value>().await.unwrap_or(Value::Null);
    (status, body)
}

async fn profiles(svc: &TestHarness) -> Value {
    svc.get_json("/api/launch-profiles").await
}

/// `GET /api/launch-profiles` filtered to the Profiles marked broken.
async fn broken_names(svc: &TestHarness) -> Vec<String> {
    profiles(svc).await["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| p["broken"] == true)
        .map(|p| p["name"].as_str().unwrap().to_owned())
        .collect()
}

/// The saved Profile named `name`.
fn profile_named_in<'a>(all: &'a Value, name: &str) -> &'a Value {
    all["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == name)
        .unwrap_or_else(|| panic!("no Profile named {name} in {all:#}"))
}

/// Wait until Profile `name` is (or is no longer) broken; the repair happens
/// on its own, so this only waits for it.
async fn wait_broken(svc: &TestHarness, name: &str, broken: bool) -> Value {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        let all = profiles(svc).await;
        let p = profile_named_in(&all, name).clone();
        if p["broken"] == broken {
            return p;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "Profile {name} never became broken={broken}: {p:#}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn library(svc: &TestHarness) -> Value {
    svc.get_json("/api/library").await
}

/// The fake Engine Build as `GET /api/engines` describes it.
async fn fake_build(svc: &TestHarness) -> Value {
    let all: Value = svc.get_json("/api/engines").await;
    all["engines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["id"] == ENGINE)
        .and_then(|e| e["builds"].as_array()?.iter().find(|b| b["id"] == BUILD))
        .unwrap_or_else(|| panic!("no Build {ENGINE}/{BUILD} in {all:#}"))
        .clone()
}

/// Every Model id in the Library.
fn model_ids(lib: &Value) -> Vec<String> {
    lib["families"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|f| f["models"].as_array().unwrap())
        .map(|m| m["id"].as_str().unwrap().to_owned())
        .collect()
}

/// The `name` the Library gives the Model `id`.
fn model_name(lib: &Value, id: &str) -> String {
    lib["families"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|f| f["models"].as_array().unwrap())
        .find(|m| m["id"] == id)
        .unwrap_or_else(|| panic!("no Model {id} in {lib:#}"))["name"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// A tiny GGUF on disk named like the Library Model `id`, for re-importing.
fn gguf_on_disk(dir: &std::path::Path, name: &str) -> std::path::PathBuf {
    let file = dir.join(format!("{name}.gguf"));
    fs::write(
        &file,
        gguf("llama")
            .name("Tiny")
            .file_type(15)
            .filler(4_000)
            .bytes(),
    )
    .unwrap();
    file
}

/// Import `files` as one Model of Family `family`, asserting success.
async fn import(svc: &TestHarness, name: &str, family: &str, files: &[&std::path::Path]) -> Value {
    dalinar_testkit::flows::import(
        svc,
        &json!({
            "models": [{
                "files": files,
                "name": name,
                "family": { "id": family, "name": family.rsplit('/').next().unwrap() },
            }],
        }),
    )
    .await
}

/// A second Model in the Library, imported from `folder`, so a Profile can
/// exist that has nothing to do with the deleted one. Returns its id.
async fn second_model(svc: &TestHarness, folder: &tempfile::TempDir, name: &str) -> String {
    let file = gguf_on_disk(folder.path(), name);
    import(svc, name, "dalinar-test/Tiny", &[&file]).await;
    library(svc).await["families"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|f| f["models"].as_array().unwrap())
        .find(|m| m["name"] == name)
        .expect("the imported Model")["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

// --- blocked while an Instance runs on it ---

#[tokio::test]
async fn deleting_a_model_is_refused_while_an_instance_runs_on_it() {
    let (svc, model) = ready(builder()).await;
    let p = profile_named(&svc, &model, "Runs now").await;
    let instance = start_instance(&svc, p["id"].as_str().unwrap()).await;
    let mut events = svc.events().await;
    wait_state(&mut events, instance["id"].as_str().unwrap(), "ready").await;

    let (status, body) = delete(&svc, &format!("/api/library/models/{model}")).await;
    assert_eq!(status, 409, "{body:#}");
    assert_eq!(body["error"]["code"], "model_in_use");
    // The refusal names the running Instance, not just the Model.
    let message = body["error"]["message"].as_str().unwrap();
    assert!(message.contains("Runs now"), "{message}");
    assert!(message.contains("Instance"), "{message}");

    // Nothing was deleted and nothing was marked.
    assert_eq!(library(&svc).await["model_count"], 1);
    assert_eq!(
        profile_named_in(&profiles(&svc).await, "Runs now")["broken"],
        false
    );
}

#[tokio::test]
async fn uninstalling_a_build_is_refused_while_an_instance_runs_on_it() {
    let (svc, model) = ready(builder()).await;
    let p = profile_named(&svc, &model, "Serving").await;
    let instance = start_instance(&svc, p["id"].as_str().unwrap()).await;
    let mut events = svc.events().await;
    wait_state(&mut events, instance["id"].as_str().unwrap(), "ready").await;

    let (status, body) = delete(&svc, VULKAN_INSTALL).await;
    assert_eq!(status, 409, "{body:#}");
    assert_eq!(body["error"]["code"], "build_in_use");
    let message = body["error"]["message"].as_str().unwrap();
    assert!(message.contains("Serving"), "{message}");

    let engines = fake_build(&svc).await;
    assert_eq!(engines["installed"], true);
    assert_eq!(
        profile_named_in(&profiles(&svc).await, "Serving")["broken"],
        false
    );
}

// --- the warning: which Profiles this breaks ---

#[tokio::test]
async fn deleting_a_model_warns_with_every_profile_that_uses_it() {
    let (svc, model) = ready(builder()).await;
    let folder = tempfile::tempdir().unwrap();
    let other = second_model(&svc, &folder, "Not involved").await;
    profile_named(&svc, &model, "Breaks first").await;
    profile_named(&svc, &model, "Breaks second").await;
    profile_named(&svc, &other, "Unaffected").await;

    let (status, body) = delete(&svc, &format!("/api/library/models/{model}")).await;
    assert_eq!(status, 409, "{body:#}");
    assert_eq!(body["error"]["code"], "model_used_by_profiles");
    let message = body["error"]["message"].as_str().unwrap();
    assert!(
        message.contains("Breaks first") && message.contains("Breaks second"),
        "{message}"
    );
    assert!(!message.contains("Unaffected"), "{message}");
    let affected = body["error"]["affected_profiles"].as_array().unwrap();
    let names: Vec<&str> = affected
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Breaks first", "Breaks second"]);

    // A warning is only a warning: nothing changed yet.
    assert_eq!(library(&svc).await["model_count"], 2);
    assert_eq!(broken_names(&svc).await, Vec::<String>::new());
}

#[tokio::test]
async fn uninstalling_a_build_warns_with_every_profile_that_uses_it() {
    let (svc, model) = ready(builder()).await;
    profile_named(&svc, &model, "Needs the Build").await;

    let (status, body) = delete(&svc, VULKAN_INSTALL).await;
    assert_eq!(status, 409, "{body:#}");
    assert_eq!(body["error"]["code"], "build_used_by_profiles");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("Needs the Build")
    );
    let affected = body["error"]["affected_profiles"].as_array().unwrap();
    assert_eq!(affected[0]["name"], "Needs the Build");
    assert!(affected[0]["id"].is_string());

    let engines = fake_build(&svc).await;
    assert_eq!(engines["installed"], true);
    assert_eq!(broken_names(&svc).await, Vec::<String>::new());
}

// --- marked broken, never deleted, never startable ---

#[tokio::test]
async fn deleting_a_model_marks_the_profiles_broken_and_keeps_them() {
    let (svc, model) = ready(builder()).await;
    let first = profile_named(&svc, &model, "Breaks first").await;
    profile_named(&svc, &model, "Breaks second").await;

    let (status, reply) = delete(&svc, &format!("/api/library/models/{model}?confirm=true")).await;
    assert_eq!(status, 200, "{reply:#}");
    assert!(reply["freed_bytes"].as_u64().unwrap() > 0, "{reply:#}");
    let broken: Vec<&str> = reply["broken_profiles"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert_eq!(broken, ["Breaks first", "Breaks second"]);

    assert_eq!(library(&svc).await["model_count"], 0);
    let all = profiles(&svc).await;
    assert_eq!(
        all["profiles"].as_array().unwrap().len(),
        2,
        "never deleted"
    );
    let p = profile_named_in(&all, "Breaks first");
    assert_eq!(p["broken"], true);
    assert_eq!(p["missing"], json!(["model"]));
    // The Profile is untouched apart from the flag: same id and settings.
    assert_eq!(p["id"], first["id"]);
    assert_eq!(p["context_length"], first["context_length"]);
    assert_eq!(p["model_id"], first["model_id"]);
    // Its Model is gone, so the view can only name it by id.
    assert_eq!(p["model_name"], Value::Null);
}

#[tokio::test]
async fn a_broken_profile_cannot_be_started() {
    let (svc, model) = ready(builder()).await;
    let p = profile_named(&svc, &model, "Broken one").await;
    delete(&svc, &format!("/api/library/models/{model}?confirm=true")).await;
    assert_eq!(wait_broken(&svc, "Broken one", true).await["broken"], true);

    let resp = svc
        .post("/api/instances", &json!({ "launch_profile_id": p["id"] }))
        .await;
    let status = resp.status().as_u16();
    let body: Value = resp.json().await.unwrap();
    assert_eq!(status, 409, "{body:#}");
    assert_eq!(body["error"]["code"], "profile_broken");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("Broken one")
    );
}

#[tokio::test]
async fn a_model_nothing_uses_deletes_without_confirming() {
    let (svc, model) = ready(builder()).await;
    let (status, reply) = delete(&svc, &format!("/api/library/models/{model}")).await;
    assert_eq!(status, 200, "{reply:#}");
    assert_eq!(reply["broken_profiles"].as_array().unwrap().len(), 0);
    assert_eq!(library(&svc).await["model_count"], 0);
}

#[tokio::test]
async fn deleting_a_model_leaves_the_other_models_in_the_library() {
    let (svc, model) = ready(builder()).await;
    let folder = tempfile::tempdir().unwrap();
    let keep = gguf_on_disk(folder.path(), "Keep me");
    import(&svc, "Keep me", "dalinar-test/Tiny", &[&keep]).await;
    let lib = library(&svc).await;
    assert_eq!(model_ids(&lib).len(), 2, "{lib:#}");
    let kept = model_ids(&lib)
        .into_iter()
        .find(|id| id != &model)
        .expect("the imported Model");
    profile_named(&svc, &kept, "Stays fine").await;

    let (status, reply) = delete(&svc, &format!("/api/library/models/{model}")).await;
    assert_eq!(status, 200, "{reply:#}");
    let lib = library(&svc).await;
    assert_eq!(model_ids(&lib), vec![kept.clone()], "{lib:#}");
    let kept_dir = svc
        .data_dir()
        .join("models")
        .join("dalinar-test")
        .join("Tiny")
        .join("Keep me");
    assert!(
        kept_dir.is_dir(),
        "{kept_dir:?} still holds the other Model"
    );

    let all = profiles(&svc).await;
    assert_eq!(profile_named_in(&all, "Stays fine")["broken"], false);
    // Deleting that one warns first — and confirming never deletes the
    // Profile that points at it, it just marks it broken.
    let (status, body) = delete(&svc, &format!("/api/library/models/{kept}")).await;
    assert_eq!(status, 409, "{body:#}");
    assert_eq!(body["error"]["code"], "model_used_by_profiles");
    let (status, reply) = delete(&svc, &format!("/api/library/models/{kept}?confirm=true")).await;
    assert_eq!(status, 200, "{reply:#}");
    assert_eq!(library(&svc).await["model_count"], 0);
    assert_eq!(broken_names(&svc).await, ["Stays fine"]);
}

#[tokio::test]
async fn deleting_an_unknown_model_is_a_404() {
    let svc = builder().start().await;
    let (status, body) = delete(&svc, "/api/library/models/no-such-model").await;
    assert_eq!(status, 404, "{body:#}");
    assert_eq!(body["error"]["code"], "model_not_found");
}

// --- the broken flag clears by itself when what went missing comes back ---

#[tokio::test]
async fn re_downloading_a_deleted_model_repairs_the_profiles() {
    let (svc, model) = ready(builder()).await;
    let p = profile_named(&svc, &model, "Repaired by download").await;
    delete(&svc, &format!("/api/library/models/{model}?confirm=true")).await;
    assert_eq!(
        wait_broken(&svc, "Repaired by download", true).await["missing"],
        json!(["model"])
    );

    // The download manager brings the Model back; nothing else is touched.
    let again = download(&svc, TINY_REPO, TINY_FILE).await;
    assert_eq!(again, model, "the id is free again");
    let repaired = wait_broken(&svc, "Repaired by download", false).await;
    assert_eq!(repaired["missing"], json!([]));
    assert!(repaired["model_name"].is_string());

    // And it starts again, on its own.
    let instance = start_instance(&svc, p["id"].as_str().unwrap()).await;
    assert_eq!(instance["state"], "starting");
}

#[tokio::test]
async fn importing_a_deleted_model_repairs_the_profiles() {
    let (svc, model) = ready(builder()).await;
    let name = model_name(&library(&svc).await, &model);
    let p = profile_named(&svc, &model, "Repaired by import").await;
    delete(&svc, &format!("/api/library/models/{model}?confirm=true")).await;
    assert_eq!(
        wait_broken(&svc, "Repaired by import", true).await["broken"],
        true
    );

    // The same Model, back from a folder on disk instead of a download.
    let folder = tempfile::tempdir().unwrap();
    let file = gguf_on_disk(folder.path(), &name);
    import(&svc, &name, "dalinar-test/Tiny", &[&file]).await;

    let repaired = wait_broken(&svc, "Repaired by import", false).await;
    assert_eq!(repaired["missing"], json!([]));
    let instance = start_instance(&svc, p["id"].as_str().unwrap()).await;
    assert_eq!(instance["state"], "starting");
}

#[tokio::test]
async fn reinstalling_an_uninstalled_build_repairs_the_profiles() {
    let (svc, model) = ready(builder()).await;
    let p = profile_named(&svc, &model, "Needs a Build").await;

    let (status, reply) = delete(&svc, &format!("{VULKAN_INSTALL}?confirm=true")).await;
    assert_eq!(status, 200, "{reply:#}");
    assert!(reply["freed_bytes"].as_u64().unwrap() > 0);
    let broken = wait_broken(&svc, "Needs a Build", true).await;
    assert_eq!(broken["missing"], json!(["engine_build"]));
    let resp = svc
        .post("/api/instances", &json!({ "launch_profile_id": p["id"] }))
        .await;
    assert_eq!(resp.status().as_u16(), 409);

    install(&svc, ENGINE, BUILD).await;
    let repaired = wait_broken(&svc, "Needs a Build", false).await;
    assert_eq!(repaired["missing"], json!([]));
    let instance = start_instance(&svc, p["id"].as_str().unwrap()).await;
    assert_eq!(instance["state"], "starting");
}

#[tokio::test]
async fn a_profile_broken_by_a_missing_model_stays_broken_until_it_returns() {
    let (svc, model) = ready(builder()).await;
    profile_named(&svc, &model, "Still broken").await;
    delete(&svc, &format!("/api/library/models/{model}?confirm=true")).await;
    wait_broken(&svc, "Still broken", true).await;

    // Unrelated Library traffic (another Model arriving) doesn't repair it.
    let folder = tempfile::tempdir().unwrap();
    let file = gguf_on_disk(folder.path(), "Something else");
    import(&svc, "Something else", "dalinar-test/Other", &[&file]).await;
    tokio::time::sleep(Duration::from_millis(300)).await;

    let all = profiles(&svc).await;
    let p = profile_named_in(&all, "Still broken");
    assert_eq!(p["broken"], true);
    assert_eq!(p["missing"], json!(["model"]));
}
