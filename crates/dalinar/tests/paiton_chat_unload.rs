//! Paiton chat, unload and delete protection (ticket 06): a chat request through
//! the Gateway (model = the Launch Profile name) is answered and streamed; stopping
//! the Instance releases both GPUs and keeps the weights in the Library; deleting
//! the Model is refused with 409 `model_in_use` while the Instance runs.
//!
//! Same setup as `paiton_launch.rs` (fake Container Runtime, fake Model Source,
//! fake Device Probe with two R9700s). The real image and weights are never fetched.

use std::path::{Path, PathBuf};
use std::time::Duration;

use dalinar_testkit::fakes::container_runtime::{FakeJob, host_path};
use dalinar_testkit::fakes::devices::{fake_host, r9700};
use dalinar_testkit::fakes::fake_engine::FAKE_REPLY;
use dalinar_testkit::fakes::model_source::sha256_hex;
use dalinar_testkit::flows::{create_profile, install, start_instance, wait_state};
use dalinar_testkit::sse::EventStream;
use dalinar_testkit::{
    FakeContainerRuntime, FakeDeviceProbe, FakeModelSource, FakeRepo, TestHarness,
};
use serde_json::{Value, json};

const REPO: &str = "EliovpAI/Qwen3.8-Flash-Next-W3A8-Paiton-RDNA4";
const PINNED: &str = "a100b3aee53b2cf2c9636650387936aab22dd5d7";
const BASE_REPO: &str = "Qwen/Qwen3.8-Flash-Next";
const BASE_PINNED: &str = "de4b8e4d43b917e7706784d8bb445c9af86a3540";
const PAIRED: &str = "qwen3.8-flash-next-w3a8-paiton";
const DRAFTER_LINK: &str = "/opt/paiton/drafter/d3s";
const PROFILE_NAME: &str = "Flash Next";

fn content(name: &str, size: usize) -> Vec<u8> {
    name.bytes().cycle().take(size).collect()
}

fn repo_files() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        (".gitattributes", content("attrs", 120)),
        ("README.md", content("readme", 300)),
        (
            "config.json",
            br#"{"paiton_release": "Qwen3.8-Flash-Next-W3A8-Paiton-RDNA4"}"#.to_vec(),
        ),
        ("manifest.json", content("manifest", 400)),
        ("model.safetensors", content("model", 3000)),
        ("layers/L00.safetensors", content("layer0", 2000)),
        ("layers/L01.safetensors", content("layer1", 2000)),
        ("common/ple-e4m3", content("ple", 1000)),
        (
            "common/bf16-mtp-vision.safetensors",
            content("vision", 1000),
        ),
        ("common/routing-counts.json", content("counts", 100)),
        ("mtp/mtp-draft-e4m3.safetensors", content("draft", 1500)),
        ("mtp/mtp-experts.safetensors", content("experts", 1500)),
        ("mtp/draft-head-int2.safetensors", content("head", 1000)),
        ("mtp/draft-head-int2.json", content("head-json", 200)),
    ]
}

fn root_sums(files: &[(&str, Vec<u8>)]) -> String {
    files
        .iter()
        .filter(|(p, _)| !matches!(*p, ".gitattributes" | "README.md"))
        .map(|(p, c)| format!("{}  ./{p}\n", sha256_hex(c)))
        .collect()
}

fn paiton_repo() -> FakeRepo {
    let files = repo_files();
    let sums = root_sums(&files);
    let mut repo = FakeRepo::new(REPO);
    repo.revision = PINNED.into();
    repo.tags = vec!["paiton".into(), "safetensors".into()];
    for (path, bytes) in files {
        repo = repo.file(path, bytes);
    }
    repo.file("SHA256SUMS", sums)
}

fn base_repo() -> FakeRepo {
    let mut repo = FakeRepo::new(BASE_REPO);
    repo.revision = BASE_PINNED.into();
    repo.tags = vec!["qwen".into()];
    repo.file(
        "config.json",
        br#"{"model_type": "qwen4exp", "text_config": {}}"#.to_vec(),
    )
    .file("tokenizer.json", content("tokenizer", 600))
    .file("tokenizer_config.json", content("tokenizer-config", 200))
    .file("vocab.json", content("vocab", 300))
    .file("merges.txt", content("merges", 300))
    .file("chat_template.jinja", content("template", 200))
    .file("generation_config.json", content("generation", 100))
    .file("preprocessor_config.json", content("preprocessor", 100))
    .file("video_preprocessor_config.json", content("video", 100))
}

fn source() -> FakeModelSource {
    FakeModelSource::new().with(paiton_repo()).with(base_repo())
}

/// The drafter folder the image carries (the D3s files, by weights path).
fn image_drafter(dir: &Path) -> PathBuf {
    let drafter = dir.join("drafter-d3s");
    for (rel, bytes) in [
        ("mtp/mtp-draft-e4m3.safetensors", content("d3s-draft", 1500)),
        ("mtp/mtp-experts.safetensors", content("d3s-experts", 1500)),
        (
            "common/bf16-mtp-vision.safetensors",
            content("d3s-vision", 1000),
        ),
        ("w3a8/manifest.json", content("d3s-manifest", 400)),
    ] {
        let p = drafter.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, bytes).unwrap();
    }
    drafter
}

/// The one-off Setup Step container runs the manifest's script on the host.
fn run_script(drafter: PathBuf) -> FakeJob {
    FakeJob::new(move |spec| {
        let entrypoint = spec.entrypoint.clone().unwrap_or_default();
        let mut cmd = std::process::Command::new(&entrypoint[0]);
        cmd.args(&entrypoint[1..]);
        for arg in &spec.args {
            let host = if arg == DRAFTER_LINK {
                drafter.clone()
            } else {
                host_path(spec, arg).unwrap_or_else(|| panic!("{arg} is not mounted"))
            };
            cmd.arg(host);
        }
        let out = cmd.output().expect("python3 runs the Setup Step");
        let mut lines: Vec<String> = String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(str::to_owned)
            .collect();
        lines.extend(
            String::from_utf8_lossy(&out.stderr)
                .lines()
                .map(str::to_owned),
        );
        (lines, out.status.code().unwrap_or(1))
    })
}

async fn two_r9700(data_dir: &Path, rt: &FakeContainerRuntime) -> TestHarness {
    TestHarness::builder()
        .data_dir(data_dir)
        .model_source(source())
        .device_probe(FakeDeviceProbe::new(fake_host(vec![r9700(0), r9700(1)])))
        .container_runtime(rt.clone())
        .start()
        .await
}

/// Every Library record file under `dir`, parsed.
fn records(dir: &Path) -> Vec<Value> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            out.extend(records(&path));
        } else if path.file_name().is_some_and(|n| n == ".dalinar-model.json") {
            out.push(serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap());
        }
    }
    out
}

async fn wait_for_record(svc: &TestHarness, pred: impl Fn(&Value) -> bool) -> Value {
    for _ in 0..600 {
        if let Some(found) = records(svc.data_dir()).into_iter().find(|r| pred(r)) {
            return found;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!(
        "no Library record matched in time: {:#?}",
        records(svc.data_dir())
    );
}

fn scratch(name: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("paiton-chat-{name}-{nanos}"));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Install Paiton, download its Paired Model, and wait for the Setup Step to
/// record its run. Returns the Harness, the Model id and its folder.
async fn paiton_model_ready(
    dir: &Path,
    rt: &FakeContainerRuntime,
) -> (TestHarness, String, PathBuf) {
    rt.on_job("python3", run_script(image_drafter(dir)));
    let svc = two_r9700(&dir.join("data"), rt).await;
    install(&svc, "paiton-flashnext", "rocm").await;
    let resp = svc
        .post(
            "/api/downloads",
            &json!({ "engine_id": "paiton-flashnext", "paired_model_id": PAIRED }),
        )
        .await;
    assert_eq!(
        resp.status().as_u16(),
        202,
        "{}",
        resp.text().await.unwrap()
    );
    let record = wait_for_record(&svc, |r| !r["setup_steps"].is_null()).await;
    let id = record["id"].as_str().unwrap().to_owned();
    let folder = records_folder(svc.data_dir(), &id);
    (svc, id, folder)
}

/// The folder of the Library record with `id`.
fn records_folder(dir: &Path, id: &str) -> PathBuf {
    fn walk(dir: &Path, id: &str) -> Option<PathBuf> {
        for entry in std::fs::read_dir(dir).ok()?.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if let Some(found) = walk(&path, id) {
                    return Some(found);
                }
            } else if path.file_name().is_some_and(|n| n == ".dalinar-model.json") {
                let v: Value = serde_json::from_slice(&std::fs::read(&path).ok()?).ok()?;
                if v["id"] == id {
                    return path.parent().map(Path::to_path_buf);
                }
            }
        }
        None
    }
    walk(dir, id).expect("the Model's folder")
}

/// Create the Flash Next Profile on both R9700s, start it, wait until ready.
async fn ready_instance(
    svc: &TestHarness,
    events: &mut EventStream,
    model: &str,
) -> (String, String) {
    let p = create_profile(
        svc,
        json!({
            "name": PROFILE_NAME,
            "engine_id": "paiton-flashnext",
            "build_id": "rocm",
            "model_id": model,
            "devices": [r9700(0).id, r9700(1).id],
            "split_mode": "tensor",
        }),
    )
    .await;
    let instance = start_instance(svc, p["id"].as_str().unwrap()).await;
    let id = instance["id"].as_str().unwrap().to_owned();
    wait_state(events, &id, "ready").await;
    (p["id"].as_str().unwrap().to_owned(), id)
}

/// The Instance's containers still running (labelled with its id).
fn running_for(rt: &FakeContainerRuntime, instance_id: &str) -> usize {
    rt.running_containers()
        .iter()
        .filter(|c| c.spec.labels.get("dalinar.instance").map(String::as_str) == Some(instance_id))
        .count()
}

/// Read from a streaming response until `want` has arrived (5 s timeout).
async fn read_until(resp: &mut reqwest::Response, got: &mut String, want: &str) {
    while !got.contains(want) {
        let chunk = tokio::time::timeout(Duration::from_secs(5), resp.chunk())
            .await
            .unwrap_or_else(|_| panic!("no {want:?} within 5 s; got so far: {got:?}"))
            .expect("reading the stream")
            .unwrap_or_else(|| panic!("the stream ended before {want:?}; got: {got:?}"));
        got.push_str(std::str::from_utf8(&chunk).unwrap());
    }
}

#[tokio::test]
async fn a_chat_request_through_the_gateway_is_answered_and_streamed() {
    let dir = scratch("chat");
    let rt = FakeContainerRuntime::new();
    let (svc, model, _folder) = paiton_model_ready(&dir, &rt).await;
    let mut events = svc.events().await;
    let (_profile, _instance) = ready_instance(&svc, &mut events, &model).await;

    // The Gateway lists the Instance by its Launch Profile name.
    let list: Value = svc.get_json("/v1/models").await;
    let names: Vec<&str> = list["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap())
        .collect();
    assert_eq!(names, [PROFILE_NAME], "{list:#}");

    // Streamed: the first token arrives while the Engine is still going.
    rt.hold_streams();
    let mut resp = tokio::time::timeout(
        Duration::from_secs(5),
        svc.post(
            "/v1/chat/completions",
            &json!({
                "model": PROFILE_NAME,
                "stream": true,
                "messages": [{ "role": "user", "content": "Hi" }],
            }),
        ),
    )
    .await
    .expect("the Gateway answered while the Engine was still streaming");
    assert_eq!(resp.status(), 200);
    assert!(
        resp.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/event-stream")
    );
    let mut got = String::new();
    read_until(&mut resp, &mut got, "\n\n").await;
    let first = FAKE_REPLY.split_inclusive(' ').next().unwrap();
    assert!(got.contains(first), "first token in {got:?}");
    assert!(!got.contains("[DONE]"));

    rt.release_streams();
    read_until(&mut resp, &mut got, "[DONE]").await;
    let text: String = got
        .lines()
        .filter_map(|l| l.strip_prefix("data: "))
        .filter(|d| *d != "[DONE]")
        .filter_map(|d| serde_json::from_str::<Value>(d).ok())
        .filter_map(|c| {
            c["choices"][0]["delta"]["content"]
                .as_str()
                .map(str::to_owned)
        })
        .collect();
    assert_eq!(text, FAKE_REPLY);
}

#[tokio::test]
async fn stopping_the_instance_releases_both_gpus_and_keeps_the_weights() {
    let dir = scratch("unload");
    let rt = FakeContainerRuntime::new();
    let (svc, model, folder) = paiton_model_ready(&dir, &rt).await;
    let mut events = svc.events().await;
    let (profile_id, instance) = ready_instance(&svc, &mut events, &model).await;
    assert_eq!(running_for(&rt, &instance), 1);

    let resp = svc
        .post(&format!("/api/instances/{instance}/stop"), &json!({}))
        .await;
    assert_eq!(
        resp.status().as_u16(),
        202,
        "{}",
        resp.text().await.unwrap()
    );
    wait_state(&mut events, &instance, "stopped").await;

    // The GPUs are released: no container of the Instance is left running.
    assert_eq!(running_for(&rt, &instance), 0);
    // The weights stay in the Library: the Model's record and its files are still there.
    assert!(
        records(svc.data_dir())
            .iter()
            .any(|r| r["id"] == model.as_str()),
        "the Model is still in the Library"
    );
    assert!(folder.join("layers/L00.safetensors").exists());
    assert!(folder.join("view").exists(), "the weight view is kept too");

    // Both cards are free: a new Instance of the same Profile reaches ready.
    let again = start_instance(&svc, &profile_id).await;
    wait_state(&mut events, again["id"].as_str().unwrap(), "ready").await;
}

#[tokio::test]
async fn deleting_the_model_is_refused_while_its_instance_runs() {
    let dir = scratch("delete");
    let rt = FakeContainerRuntime::new();
    let (svc, model, folder) = paiton_model_ready(&dir, &rt).await;
    let mut events = svc.events().await;
    let (_profile, instance) = ready_instance(&svc, &mut events, &model).await;

    let resp = svc.delete(&format!("/api/library/models/{model}")).await;
    assert_eq!(resp.status().as_u16(), 409);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["code"], "model_in_use", "{body:#}");
    let message = body["error"]["message"].as_str().unwrap();
    assert!(message.contains(PROFILE_NAME), "{message}");
    // Nothing was deleted.
    assert!(folder.join("layers/L00.safetensors").exists());
    assert_eq!(running_for(&rt, &instance), 1);
}
