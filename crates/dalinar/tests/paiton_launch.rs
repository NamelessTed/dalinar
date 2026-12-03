//! Paiton launch (ticket 05): the published native 3-bit decode mode rendered into
//! an Instance and started with the fake Container Runtime, the fake Model Source
//! and the fake Device Probe (the Setup Step runs as in `paiton_setup_step.rs`).
//! The expected arguments and environment are the release's values, fixed here.
//! The real image (56 GB) and the real weights are never fetched.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use dalinar_testkit::fakes::container_runtime::{FakeContainer, FakeJob, host_path};
use dalinar_testkit::fakes::devices::{fake_host, r9700};
use dalinar_testkit::fakes::model_source::sha256_hex;
use dalinar_testkit::flows::{create_profile, install, start_instance, wait_state};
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

fn scratch(name: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("paiton-setup-{name}-{nanos}"));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}
/// The published mode's environment (modes.json `3bit-mtp-native`: `env`, then
/// `native.env_native`, then `common.host_pools.env`), plus the launcher's container
/// variables and the native worker's init values, as the Build and the TOML set them.
const MODE_ENV: &[(&str, &str)] = &[
    ("GPU_MAX_HW_QUEUES", "2"),
    ("HF_HUB_OFFLINE", "1"),
    ("HOME", "/tmp"),
    ("HSA_USERPTR_FOR_PAGED_MEM", "0"),
    ("LOGNAME", "paiton"),
    ("NCCL_PROTO", "Simple"),
    ("PAITON_FN_A4", "1"),
    ("PAITON_FN_A4_SAMPLED", "1"),
    ("PAITON_FN_A5", "sample"),
    ("PAITON_FN_ADMIT", "finish"),
    ("PAITON_FN_ADMIT_MARGIN_MS", "5"),
    ("PAITON_FN_ASYNC", "1"),
    ("PAITON_FN_ATTEND_FUSE", "0"),
    ("PAITON_FN_BIND_SKINNY", "1"),
    ("PAITON_FN_CARD_BUDGET_GIB", "31.55"),
    ("PAITON_FN_DRAFT_FUSED", "1"),
    ("PAITON_FN_DRAFT_PREP_FUSED", "1"),
    ("PAITON_FN_DROP_DEAD_ROWS", "1"),
    ("PAITON_FN_EARLY_EMIT", "1"),
    ("PAITON_FN_EARLY_TOKENS", "1"),
    (
        "PAITON_FN_FNEXEC_LIB",
        "/opt/paiton/runtime/fnexec-k5/libpaiton_fnexec.so",
    ),
    ("PAITON_FN_GDN_ANCHOR", "1"),
    ("PAITON_FN_GDN_PF_FUSED", "1"),
    ("PAITON_FN_GDN_PF_NATIVE", "1"),
    ("PAITON_FN_GDN_PF_RS", "1"),
    ("PAITON_FN_GDN_RS_FMA", "0"),
    ("PAITON_FN_GDN_RS_NATIVE", "1"),
    ("PAITON_FN_GUARD", "enforce"),
    ("PAITON_FN_HC_CHAIN", "1"),
    ("PAITON_FN_HC_FUSE", "1"),
    ("PAITON_FN_HC_V3A", "1"),
    ("PAITON_FN_HOST_LAYOUT", "pinned"),
    ("PAITON_FN_KV_LEASE", "off"),
    ("PAITON_FN_MALL_PF", "d1:mlp:4:41,d2:mlp:4,d3-8:win:4"),
    (
        "PAITON_FN_MIXERS_PATH",
        "/opt/paiton/runtime/fn-mixers-k5/fn_mixers.so",
    ),
    ("PAITON_FN_MODE_NAME", "3bit"),
    ("PAITON_FN_MOE_FIN", "1"),
    ("PAITON_FN_MOE_FIN_MAX_M", "8"),
    ("PAITON_FN_MOE_FUSED", "1"),
    ("PAITON_FN_MOE_GRAPH", "1"),
    ("PAITON_FN_MOE_HC_FUSE", "1"),
    ("PAITON_FN_MOE_PF_DOWN_FUSED", "1"),
    ("PAITON_FN_MOE_PF_GLUE", "1"),
    ("PAITON_FN_NATIVE", "1"),
    ("PAITON_FN_NATIVE_GDN", "1"),
    ("PAITON_FN_NATIVE_HC", "1"),
    ("PAITON_FN_NATIVE_LOG", "/cache/native-log"),
    ("PAITON_FN_NATIVE_PLE_CONV", "1"),
    ("PAITON_FN_NATIVE_QSA", "all"),
    ("PAITON_FN_NATIVE_QSA_MTP", "1"),
    ("PAITON_FN_NATIVE_SHARED", "1"),
    ("PAITON_FN_NATIVE_TRUNK", "2"),
    ("PAITON_FN_PF_MALL", "2"),
    ("PAITON_FN_PF_MALL_SET", "all"),
    ("PAITON_FN_PF_MIXED_MTP", "1"),
    ("PAITON_FN_PF_R2", "1"),
    ("PAITON_FN_PF_R2_MIXED", "1"),
    ("PAITON_FN_PF_RS_LL", "1"),
    (
        "PAITON_FN_PLACEMENT",
        "counts:/models/ck/common/routing-counts.json",
    ),
    ("PAITON_FN_PLE_GATHER_AR", "1"),
    ("PAITON_FN_PLE_LEAN_PREFILL", "1"),
    ("PAITON_FN_PLE_PREFILL", "1"),
    ("PAITON_FN_PLE_PREFILL_RS", "1"),
    ("PAITON_FN_PLE_QSL_PAD", "1"),
    ("PAITON_FN_PLE_RS", "1"),
    ("PAITON_FN_PREFILL_AR", "native"),
    ("PAITON_FN_QSA_DENSE", "1"),
    ("PAITON_FN_RECOVERSSM", "1"),
    ("PAITON_FN_ROPE_TRIM", "1"),
    ("PAITON_FN_ROUTE_PLAN", "1"),
    ("PAITON_FN_RUNTIME_DIR", "/opt/paiton/runtime-k5"),
    ("PAITON_FN_SCORE_LAYOUT", "3"),
    ("PAITON_FN_SPEC_HOST", "0.9,0.9"),
    ("PAITON_FN_SPEC_K", "4,3,3,3,3,3,3,3"),
    ("PAITON_FN_SPEC_STATE_FIX", "1"),
    ("PAITON_FN_SPHC", "2"),
    ("PAITON_FN_STEP_PREP", "1"),
    ("PAITON_FN_SUBCHUNK", "4"),
    ("PAITON_FN_TAIL_BYPASS", "1"),
    ("PAITON_FN_TIER_DYNAMIC", "0"),
    ("PAITON_FN_TRUNK_ACT", "bf16"),
    ("PAITON_FN_W8A8_PROMPT", "1"),
    (
        "PAITON_MOE_GROUPED_PATH",
        "/opt/paiton/runtime/moe-grouped-k5/moe_grouped.so",
    ),
    ("PAITON_MOE_PF_W3", "down162+gu"),
    ("PAITON_PLUGIN_MODE", "flashnext"),
    ("PAITON_RUNTIME_COMPAT_FLOW", "0"),
    ("PAITON_TP_AR_MAX_ROWS", "2048"),
    (
        "PAITON_TP_COLLECTIVE_PATH",
        "/opt/paiton/runtime/tp-collective-k5/tp_collective.so",
    ),
    ("PAITON_TP_NATIVE_AR", "1"),
    (
        "PYTORCH_ALLOC_CONF",
        "max_split_size_mb:64,per_process_memory_fraction:0.95",
    ),
    ("USER", "paiton"),
    ("VLLM_CACHE_ROOT", "/cache"),
    ("VLLM_DISABLE_PAITON_PLATFORM", "1"),
    ("VLLM_ENABLE_V1_MULTIPROCESSING", "1"),
    ("VLLM_PLUGINS", "register_paiton_models"),
    ("VLLM_ROCM_USE_AITER", "0"),
    ("VLLM_ROCM_USE_AITER_UNIFIED_ATTENTION", "0"),
    ("VLLM_USE_V2_MODEL_RUNNER", "0"),
];

/// The Model's folder (the Library record's own folder) of the record with `id`.
fn model_folder(dir: &Path, id: &str) -> PathBuf {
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

/// Install Paiton, download its Paired Model, and wait for the Setup Step to
/// record its run. Returns the Harness, the Model id and its folder.
async fn paiton_model_ready(
    dir: &Path,
    rt: &FakeContainerRuntime,
) -> (TestHarness, String, PathBuf) {
    rt.on_job("python3", run_script(image_drafter(dir)));
    let svc = two_r9700(&dir.join("data"), rt, source()).await;
    install(&svc, "paiton-flashnext", "rocm").await;
    download_paiton(&svc).await;
    let record = wait_for_record(&svc, |r| !r["setup_steps"].is_null()).await;
    let id = record["id"].as_str().unwrap().to_owned();
    let folder = model_folder(svc.data_dir(), &id);
    (svc, id, folder)
}

/// A Launch Profile body for Paiton on the given Devices.
fn profile_body(model: &str, devices: &[String]) -> Value {
    json!({
        "name": "Flash Next",
        "engine_id": "paiton-flashnext",
        "build_id": "rocm",
        "model_id": model,
        "devices": devices,
        "split_mode": "tensor",
    })
}

/// The Instance container the runtime started for the Profile.
fn instance_container(rt: &FakeContainerRuntime) -> FakeContainer {
    let mut found: Vec<FakeContainer> = rt
        .containers()
        .into_iter()
        .filter(|c| c.spec.name.starts_with("dalinar-i-"))
        .collect();
    assert_eq!(found.len(), 1, "one Instance container");
    found.remove(0)
}

fn arg_pairs_of(args: &[String]) -> Vec<(String, String)> {
    args.windows(2)
        .map(|w| (w[0].clone(), w[1].clone()))
        .collect()
}

#[tokio::test]
async fn an_instance_renders_the_published_native_3bit_decode_mode() {
    let dir = scratch("launch");
    let rt = FakeContainerRuntime::new();
    let (svc, model, folder) = paiton_model_ready(&dir, &rt).await;
    let devices = vec![r9700(0).id, r9700(1).id];
    let mut body = profile_body(&model, &devices);
    body["speculative_method"] = json!("mtp");
    let p = create_profile(&svc, body).await;
    assert_eq!(p["context_length"], 98304, "{p:#}");

    let mut events = svc.events().await;
    let instance = start_instance(&svc, p["id"].as_str().unwrap()).await;
    let id = instance["id"].as_str().unwrap().to_owned();
    wait_state(&mut events, &id, "ready").await;

    let c = instance_container(&rt);
    let spec = &c.spec;
    assert_eq!(spec.image, IMAGE);

    // The entrypoint: the launcher's container command, through bash.
    let ep = spec.entrypoint.clone().expect("an entrypoint");
    assert_eq!(ep[..2], ["bash".to_owned(), "-c".to_owned()]);
    let script = &ep[2];
    assert!(script.contains("exec python3 -m vllm.entrypoints.openai.api_server \"$@\""));
    assert!(script.contains("zzzz_paiton_fn_native_guard.pth"));
    assert!(script.contains("zzzzz_paiton_fn_admit.pth"));
    assert!(script.contains("/opt/paiton/cache-seed/a8"));

    // Arguments: the mode's engine args, the settings, the speculative method
    // and the Split Mode (tensor parallel 2).
    let args = &spec.args;
    assert_eq!(
        args[..4],
        ["--model", "/models/view", "--tokenizer", "/models/view"]
    );
    let pairs = arg_pairs_of(args);
    for want in [
        ("--dtype", "bfloat16"),
        ("--max-num-seqs", "8"),
        ("--max-num-batched-tokens", "2048"),
        ("--kv-cache-memory-bytes", "4831838208"),
        ("--reasoning-parser", "qwen3"),
        ("--tool-call-parser", "qwen3_xml"),
        ("--seed", "0"),
        ("--max-model-len", "98304"),
        ("--tensor-parallel-size", "2"),
        (
            "--speculative-config",
            "{\"method\": \"mtp\", \"num_speculative_tokens\": 5}",
        ),
        (
            "--worker-cls",
            "paiton_vllm_plugin.flashnext.fnworker.PaitonFNWorker",
        ),
        ("--served-model-name", "Flash Next"),
        ("--host", "0.0.0.0"),
        ("--port", "8000"),
    ] {
        assert!(
            pairs.iter().any(|(k, v)| k == want.0 && v == want.1),
            "missing {} {} in {args:?}",
            want.0,
            want.1
        );
    }
    for flag in [
        "--no-enable-prefix-caching",
        "--language-model-only",
        "--enable-auto-tool-choice",
        "--enforce-eager",
        "--async-scheduling",
    ] {
        assert!(args.iter().any(|a| a == flag), "missing {flag} in {args:?}");
    }
    // Every flag of the mode is rendered once.
    assert_eq!(
        args.iter()
            .filter(|a| *a == "--tensor-parallel-size")
            .count(),
        1
    );

    // Environment: the mode's, the native worker's, the common host pools, the
    // container variables, and the Build's visible-device variables.
    let mut want: BTreeMap<String, String> = MODE_ENV
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    for (k, v) in [
        ("ROCR_VISIBLE_DEVICES", "99,98"),
        ("HIP_VISIBLE_DEVICES", "0,1"),
        ("CUDA_VISIBLE_DEVICES", "0,1"),
        ("PAITON_FN_GPU_MASK", "0,1"),
    ] {
        want.insert(k.to_owned(), v.to_owned());
    }
    assert_eq!(spec.env, want, "the environment of the published mode");

    // Devices: both R9700 cards; mounts: the Model at /models/ck, its view at /models/view.
    assert_eq!(spec.gpu.devices.len(), 2, "{:?}", spec.gpu);
    let mounts: BTreeMap<&str, (&Path, bool)> = spec
        .mounts
        .iter()
        .map(|m| {
            (
                m.container_path.as_str(),
                (m.host_path.as_path(), m.read_only),
            )
        })
        .collect();
    assert_eq!(mounts["/models/ck"], (folder.as_path(), true));
    assert_eq!(
        mounts["/models/view"],
        (folder.join("view").as_path(), true)
    );
    assert!(spec.options.unconfined_seccomp);
    assert_eq!(spec.options.shm_size_bytes, Some(16 << 30));
}

#[tokio::test]
async fn split_mode_tensor_is_refused_with_one_device_and_says_why() {
    let dir = scratch("one-device");
    let rt = FakeContainerRuntime::new();
    let (svc, model, _folder) = paiton_model_ready(&dir, &rt).await;
    let resp = svc
        .post(
            "/api/launch-profiles",
            &profile_body(&model, &[r9700(0).id]),
        )
        .await;
    let status = resp.status().as_u16();
    let body: Value = resp.json().await.unwrap();
    assert_eq!(status, 422, "saved with one Device: {body:#}");
    let message = body["error"]["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("2") && message.to_lowercase().contains("device"),
        "the reason names the count: {message}"
    );
}

#[tokio::test]
async fn the_context_length_defaults_to_98304_and_is_capped_there() {
    let dir = scratch("context");
    let rt = FakeContainerRuntime::new();
    let (svc, model, _folder) = paiton_model_ready(&dir, &rt).await;
    let mut body = profile_body(&model, &[r9700(0).id, r9700(1).id]);
    body.as_object_mut().unwrap().remove("context_length");
    let p = create_profile(&svc, body).await;
    assert_eq!(p["context_length"], 98304, "{p:#}");

    let mut over = profile_body(&model, &[r9700(0).id, r9700(1).id]);
    over["context_length"] = json!(98305);
    let resp = svc.post("/api/launch-profiles", &over).await;
    assert_eq!(
        resp.status().as_u16(),
        422,
        "{:#}",
        resp.text().await.unwrap()
    );
}

#[test]
fn the_startup_timeout_covers_the_first_start() {
    let manifest = dalinar::catalog::bundled_manifests()
        .into_iter()
        .find(|m| m.file_name == "paiton-flashnext.toml")
        .expect("paiton-flashnext.toml");
    let text = manifest.source;
    let parsed: toml::Table = toml::from_str(&text).unwrap();
    let timeout = parsed["launch"]["health"]["startup_timeout_s"]
        .as_integer()
        .unwrap();
    // About five to six minutes on the first start (the spec); 1800 s is the margin.
    assert!(timeout >= 6 * 60, "startup_timeout_s = {timeout}");
}

#[tokio::test]
async fn the_editor_starts_on_the_multi_token_method_the_engine_recommends() {
    let dir = scratch("recommended");
    let rt = FakeContainerRuntime::new();
    let (svc, model, _folder) = paiton_model_ready(&dir, &rt).await;
    let o: Value = svc
        .post_json(
            "/api/speculative-options",
            &json!({ "engine_id": "paiton-flashnext", "build_id": "rocm", "model_id": model }),
        )
        .await;
    let methods = o["methods"].as_array().expect("methods");
    let mtp = methods
        .iter()
        .find(|m| m["id"] == "mtp")
        .unwrap_or_else(|| panic!("no mtp method in {o:#}"));
    assert_eq!(mtp["available"], true, "{mtp:#}");
    assert_eq!(mtp["recommended"], true, "{mtp:#}");
    let off = methods.iter().find(|m| m["id"].is_null()).expect("Off");
    assert_eq!(off["recommended"], false, "{off:#}");
}
