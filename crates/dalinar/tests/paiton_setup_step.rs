//! Paiton Setup Step (ticket 04), through the control API with the fake
//! Container Runtime, the fake Model Source and the fake Device Probe.
//!
//! The step's container runs the manifest's own command, `python3 -c <script>`.
//! The fake runtime executes that script locally, with each container path
//! mapped to a folder of the test, so the script that ships in
//! `engines/paiton-flashnext.toml` is what gets exercised. The Paiton repo and its base
//! model are stand-ins with the real layout; the real 116 GB is never fetched.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use dalinar_testkit::fakes::container_runtime::{FakeJob, RuntimeCall, host_path};
use dalinar_testkit::fakes::devices::{fake_host, r9700};
use dalinar_testkit::fakes::model_source::sha256_hex;
use dalinar_testkit::flows::{create_profile, install};
use dalinar_testkit::{
    FakeContainerRuntime, FakeDeviceProbe, FakeModelSource, FakeRepo, TestHarness,
};
use serde_json::{Value, json};

const REPO: &str = "EliovpAI/Qwen3.8-Flash-Next-W3A8-Paiton-RDNA4";
const PINNED: &str = "a100b3aee53b2cf2c9636650387936aab22dd5d7";
const BASE_REPO: &str = "Qwen/Qwen3.8-Flash-Next";
const BASE_PINNED: &str = "de4b8e4d43b917e7706784d8bb445c9af86a3540";
const PAIRED: &str = "qwen3.8-flash-next-w3a8-paiton";
const IMAGE: &str = "ghcr.io/eliovp/paiton-vllm-plugin:qwen38-flashnext-rocm10-vllm029-20261129-k5-v1@sha256:1dbfaba0c47c7795b0569eb9510bf767366b891237eaee475f5bb908096c4ae2";
const STEP: &str = "weight-view";
const DRAFTER_LINK: &str = "/opt/paiton/drafter/d3s";

/// Stand-in content for a path: `size` bytes derived from the name.
fn content(name: &str, size: usize) -> Vec<u8> {
    name.bytes().cycle().take(size).collect()
}

/// The stand-in repo's files: the layout the launcher's view reads.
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

/// The publisher's root `SHA256SUMS`: every file but the two it leaves out.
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

/// The base model's config and tokenizer files at the pinned revision.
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

/// The drafter folder the image carries (ticket 04: the D3s files at the
/// paths the launcher's `weights_3bit_d3s.baked.files` names).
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

/// The one-off container runs its own command: the manifest's script, run
/// here with the container paths mapped to the test's folders.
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

/// A Host with exactly two R9700 Devices, the one the Build runs on.
async fn two_r9700(
    data_dir: &Path,
    rt: &FakeContainerRuntime,
    source: FakeModelSource,
) -> TestHarness {
    TestHarness::builder()
        .data_dir(data_dir)
        .model_source(source)
        .device_probe(FakeDeviceProbe::new(fake_host(vec![r9700(0), r9700(1)])))
        .container_runtime(rt.clone())
        .start()
        .await
}

/// `POST /api/downloads` for the Paiton Paired Model.
async fn download_paiton(svc: &TestHarness) {
    let resp = svc
        .post(
            "/api/downloads",
            &json!({ "engine_id": "paiton-flashnext", "paired_model_id": PAIRED }),
        )
        .await;
    assert_eq!(
        resp.status().as_u16(),
        202,
        "{:#}",
        resp.text().await.unwrap()
    );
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

/// Wait until a Library record satisfies `pred`; returns it.
async fn wait_for_record(svc: &TestHarness, pred: impl Fn(&Value) -> bool) -> Value {
    for _ in 0..600 {
        if let Some(found) = records(svc.data_dir()).into_iter().find(|r| pred(r)) {
            return found;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!(
        "no Library record matched in time: {:#?}",
        records(svc.data_dir())
    );
}

/// The Setup Step containers the runtime started.
fn setup_containers(
    rt: &FakeContainerRuntime,
) -> Vec<dalinar_testkit::fakes::container_runtime::FakeContainer> {
    rt.containers()
        .into_iter()
        .filter(|c| c.spec.name.starts_with("dalinar-setup-"))
        .collect()
}

fn scratch(name: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("paiton-setup-{name}-{nanos}"));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[tokio::test]
async fn the_setup_step_runs_once_after_the_download_and_is_recorded() {
    let dir = scratch("runs");
    let rt = FakeContainerRuntime::new();
    rt.on_job("python3", run_script(image_drafter(&dir)));
    let svc = two_r9700(&dir.join("data"), &rt, source()).await;
    install(&svc, "paiton-flashnext", "rocm").await;
    download_paiton(&svc).await;

    let record = wait_for_record(&svc, |r| !r["setup_steps"].is_null()).await;
    assert_eq!(
        record["setup_steps"],
        json!([{ "id": STEP, "image": IMAGE, "completed_at": record["setup_steps"][0]["completed_at"] }]),
        "{record:#}"
    );
    assert_eq!(
        records(svc.data_dir()).len(),
        1,
        "the step creates no Library Model"
    );

    // One container, from the installed image, with the three mounts.
    let containers = setup_containers(&rt);
    assert_eq!(containers.len(), 1);
    let spec = &containers[0].spec;
    assert_eq!(spec.image, IMAGE);
    assert_eq!(
        spec.entrypoint.as_ref().unwrap()[..2],
        ["python3".to_owned(), "-c".to_owned()]
    );
    assert!(
        spec.gpu.devices.is_empty() && spec.gpu.stack.is_none(),
        "no GPU for the step"
    );
    let mounts: BTreeMap<&str, bool> = spec
        .mounts
        .iter()
        .map(|m| (m.container_path.as_str(), m.read_only))
        .collect();
    assert_eq!(
        mounts,
        BTreeMap::from([
            ("/models/base", true),
            ("/models/ck", true),
            ("/models/view", false)
        ])
    );

    // The view matches the launcher's links for the native 3-bit decode mode:
    // the four drafter files come from the image, the rest from the checkpoint.
    let view = find_view(&dir.join("data"));
    let link = |name: &str| {
        std::fs::read_link(view.join(name))
            .unwrap()
            .to_string_lossy()
            .into_owned()
    };
    // The launcher links every layer at the view's top level (ensure_view: links[n] = ck/layers/n).
    assert_eq!(link("L00.safetensors"), "/models/ck/layers/L00.safetensors");
    assert_eq!(link("model.safetensors"), "/models/ck/model.safetensors");
    assert_eq!(link("ple-e4m3"), "/models/ck/common/ple-e4m3");
    assert_eq!(
        link("manifest.json"),
        format!("{DRAFTER_LINK}/w3a8/manifest.json")
    );
    assert_eq!(
        link("mtp-draft-e4m3.safetensors"),
        format!("{DRAFTER_LINK}/mtp/mtp-draft-e4m3.safetensors")
    );
    assert_eq!(
        link("mtp-experts.safetensors"),
        format!("{DRAFTER_LINK}/mtp/mtp-experts.safetensors")
    );
    assert_eq!(
        link("mtp-vision.safetensors"),
        format!("{DRAFTER_LINK}/common/bf16-mtp-vision.safetensors")
    );
    assert_eq!(
        link("mtp-draft-int2/draft-head-int2.json"),
        "/models/ck/mtp/draft-head-int2.json"
    );
    let cfg: Value =
        serde_json::from_slice(&std::fs::read(view.join("config.json")).unwrap()).unwrap();
    assert_eq!(cfg["language_model_only"], true);
    assert_eq!(
        cfg["quantization_config"],
        json!({ "quant_method": "paiton_fnq", "view_dir": "/models/view" })
    );
    assert_eq!(
        cfg["model_type"], "qwen4exp",
        "the base model's config is the one the view reads"
    );
    assert!(
        view.join("tokenizer.json").is_file(),
        "base tokenizer copied into the view"
    );

    svc.stop().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn the_base_files_come_from_the_pinned_revision_or_the_step_says_why() {
    // The base repo's latest commit is not the pinned one: the step lists the
    // pinned commit, which this source does not have, and fails with a reason.
    let dir = scratch("base-revision");
    let rt = FakeContainerRuntime::new();
    rt.on_job("python3", run_script(image_drafter(&dir)));
    let mut latest = base_repo();
    latest.revision = "812d96e10a0dd82b69d749e68693698cf6c36daa".into();
    let svc = two_r9700(
        &dir.join("data"),
        &rt,
        FakeModelSource::new().with(paiton_repo()).with(latest),
    )
    .await;
    install(&svc, "paiton-flashnext", "rocm").await;
    let mut events = svc.events().await;
    download_paiton(&svc).await;
    let failed = loop {
        let steps = events.next_of("setup_steps").await;
        let steps = steps["steps"].as_array().unwrap().clone();
        if let Some(s) = steps.into_iter().find(|s| s["state"] == "failed") {
            break s;
        }
    };
    assert_eq!(failed["error"]["code"], "setup_base_failed", "{failed:#}");
    assert!(
        failed["error"]["message"]
            .as_str()
            .unwrap()
            .contains(BASE_PINNED),
        "the reason names the pinned revision: {failed:#}"
    );
    assert!(
        setup_containers(&rt).is_empty(),
        "no container without the base files"
    );
    svc.stop().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_second_start_does_not_run_the_recorded_setup_step_again() {
    let dir = scratch("restart");
    let rt = FakeContainerRuntime::new();
    rt.on_job("python3", run_script(image_drafter(&dir)));
    let svc = two_r9700(&dir.join("data"), &rt, source()).await;
    install(&svc, "paiton-flashnext", "rocm").await;
    download_paiton(&svc).await;
    wait_for_record(&svc, |r| !r["setup_steps"].is_null()).await;
    svc.stop().await;
    assert_eq!(setup_containers(&rt).len(), 1);

    let svc = two_r9700(&dir.join("data"), &rt, source()).await;
    // Give the runner its first scan after the start.
    let _ = svc.get_json::<Value>("/api/library").await;
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert_eq!(setup_containers(&rt).len(), 1, "a recorded step is skipped");
    svc.stop().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_failed_setup_step_says_why_and_the_model_is_not_ready() {
    let dir = scratch("fails");
    let rt = FakeContainerRuntime::new();
    rt.on_job(
        "python3",
        FakeJob::fails(1, "weights incomplete, missing: ['layers/L01.safetensors']"),
    );
    let svc = two_r9700(&dir.join("data"), &rt, source()).await;
    install(&svc, "paiton-flashnext", "rocm").await;
    let mut events = svc.events().await;
    download_paiton(&svc).await;

    let failed = loop {
        let steps = events.next_of("setup_steps").await;
        let steps = steps["steps"].as_array().unwrap().clone();
        if let Some(s) = steps.into_iter().find(|s| s["state"] == "failed") {
            break s;
        }
    };
    assert_eq!(failed["step_id"], STEP);
    assert_eq!(failed["error"]["code"], "setup_failed");
    assert!(
        failed["error"]["message"]
            .as_str()
            .unwrap()
            .contains("weights incomplete, missing: ['layers/L01.safetensors']"),
        "{failed:#}"
    );
    let record = wait_for_record(&svc, |_| true).await;
    assert!(
        record["setup_steps"].is_null(),
        "a failed step records nothing: {record:#}"
    );
    assert_eq!(
        records(svc.data_dir()).len(),
        1,
        "the step creates no Library Model"
    );

    // The Model is not ready: a Launch Profile on it can't start.
    let model_id = record["id"].as_str().unwrap().to_owned();
    let profile = create_profile(
        &svc,
        json!({
            "engine_id": "paiton-flashnext",
            "build_id": "rocm",
            "model_id": model_id,
            "devices": [r9700(0).id, r9700(1).id],
            "context_length": 98304,
            "name": "Flash Next on Paiton",
        }),
    )
    .await;
    let resp = svc
        .post(
            "/api/instances",
            &json!({ "launch_profile_id": profile["id"] }),
        )
        .await;
    let status = resp.status().as_u16();
    let body: Value = resp.json().await.unwrap();
    assert_eq!(
        body["error"]["code"], "setup_step_pending",
        "{status} {body:#}"
    );
    assert!(
        rt.calls().iter().all(|c| !matches!(c, RuntimeCall::StartContainer(n) if n.starts_with("dalinar-") && !n.starts_with("dalinar-setup-"))),
        "no Instance container started"
    );
    svc.stop().await;
    let _ = std::fs::remove_dir_all(&dir);
}

/// The one view folder a Model's folder holds.
fn find_view(model_dir: &Path) -> PathBuf {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let p = e.path();
            if p.file_name().is_some_and(|n| n == "view") && p.is_dir() {
                out.push(p);
            } else if p.is_dir() {
                walk(&p, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(model_dir, &mut out);
    assert_eq!(out.len(), 1, "one view folder in {model_dir:?}: {out:?}");
    out.remove(0)
}
