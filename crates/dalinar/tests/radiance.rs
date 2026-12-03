//! Radiance (28): the official `stilldeadcode/radiance` image, its official
//! language-Model list as Paired Models (preconverted `.rad` downloads, or a
//! download-and-convert pipeline running upstream `rad-convert` inside the
//! Radiance container), Compatibility from the image's declared GPU targets,
//! and one Model per Instance through a YAML config file. All through the
//! control API with the testkit fakes; nothing real is pulled or converted.

use dalinar_testkit::fakes::container_runtime::{FakeImage, FakeJob};
use dalinar_testkit::fakes::devices::{fake_host, r9700, rx9060xt};
use dalinar_testkit::fakes::gguf::rad_container;
use dalinar_testkit::flows::{create_profile, install, start_instance, wait_state};
use dalinar_testkit::{
    FakeContainerRuntime, FakeDeviceProbe, FakeModelSource, FakeRepo, TestHarness,
};
use serde_json::{Value, json};

const RADIANCE_IMAGE: &str = "docker.io/stilldeadcode/radiance:2.2.0";
/// The Radiance image by its pinned index digest: what is pulled and run.
const RADIANCE_PINNED: &str = "docker.io/stilldeadcode/radiance:2.2.0@sha256:a70008971617b615ab01cca61d856003160b52c1d73866b0b88420af634cefa2";

#[tokio::test]
async fn radiance_installs_from_the_official_stilldeadcode_image() {
    let rt = FakeContainerRuntime::new();
    let svc = TestHarness::builder()
        .container_runtime(rt.clone())
        .start()
        .await;
    let e: Value = svc.get_json("/api/engines/radiance").await;
    assert_eq!(e["available"], true, "{e:#}");
    assert_eq!(e["name"], "Radiance");
    let build = &e["builds"][0];
    assert_eq!(build["source"]["image"], RADIANCE_IMAGE, "{build:#}");
    assert_eq!(build["gpu_stack"], "rocm");

    install(&svc, "radiance", "rocm").await;
    assert_eq!(rt.pulls(), [RADIANCE_PINNED]);
}

/// Radiance's official model list (radiance.stilldeadco.de/models, the 14
/// "Language" rows, 26 quants; research/radiance.md): Paired Model id →
/// (Model Family, how it is obtained). The 15 IQR-V4 sizes of Qwen3.8-27B
/// are one quant row on the site but 15 `.rad` files, so 15 Paired Models.
fn official_language_models() -> Vec<(String, &'static str, &'static str)> {
    let mut list: Vec<(String, &str, &str)> = [
        (
            "qwen3.8-next-flash-iqr-v4",
            "Qwen/Qwen3.8-Flash-Next",
            "preconverted",
        ),
        (
            "qwen3.8-flash-next-bf16",
            "Qwen/Qwen3.8-Flash-Next",
            "convert",
        ),
        (
            "qwen3.8-flash-next-uncensored-iqr-v4",
            "orcarouter/Qwen3.8-Flash-Next-Uncensored",
            "preconverted",
        ),
        (
            "qwen3.8-27b-iq8r-dflash",
            "Qwen/Qwen3.8-27B",
            "preconverted",
        ),
        ("qwen3.8-27b-bf16", "Qwen/Qwen3.8-27B", "convert"),
        (
            "qwen3.6-35b-a3b-iq8r",
            "Qwen/Qwen3.6-35B-A3B",
            "preconverted",
        ),
        ("minicpm5-2b-iq8r", "openbmb/MiniCPM5-2B", "preconverted"),
        ("minicpm5-2b-bf16", "openbmb/MiniCPM5-2B", "preconverted"),
        ("spark-x2.6-4b-bf16", "XHToken/Spark-X2.6-4B", "convert"),
        ("gemma4-31b-a4", "google/gemma-4-31B-it", "preconverted"),
        ("gemma4-31b-w5", "google/gemma-4-31B-it", "preconverted"),
        ("gemma4-31b-i8g", "google/gemma-4-31B-it", "preconverted"),
        ("gemma4-31b-dense-q8-df", "google/gemma-4-31B-it", "convert"),
        (
            "gemma4-31b-heretic-ara-a4",
            "keptn/gemma4-31b-heretic-ara",
            "preconverted",
        ),
        (
            "gemma4-31b-heretic-ara-i8g",
            "keptn/gemma4-31b-heretic-ara",
            "preconverted",
        ),
        ("gemma4-12b-bf16", "google/gemma-4-12B-it", "preconverted"),
        ("gemma4-12b-i8g", "google/gemma-4-12B-it", "preconverted"),
        (
            "translategemma-27b-i8",
            "google/translategemma-27b-it",
            "preconverted",
        ),
        ("lfm3-1.7b-iq8r", "LiquidAI/LFM3-1.7B", "convert"),
        ("lfm3-1.7b-bf16", "LiquidAI/LFM3-1.7B", "convert"),
        (
            "muse-glimmer-30b-bf16",
            "meta-models/Muse-Glimmer-30B",
            "convert",
        ),
        (
            "muse-glimmer-30b-w4a8",
            "meta-models/Muse-Glimmer-30B",
            "convert",
        ),
        (
            "muse-glimmer-30b-iq8r-dflash",
            "meta-models/Muse-Glimmer-30B",
            "preconverted",
        ),
        ("flint-iq8r", "RecursiveSI/flint", "preconverted"),
        (
            "ling-3.0-tiny-iq8r",
            "inclusionAI/Ling-3.0-tiny",
            "preconverted",
        ),
    ]
    .into_iter()
    .map(|(id, f, k)| (id.to_owned(), f, k))
    .collect();
    for size in [
        "iq2r", "iq2r-l", "iq3r-s", "iq3r", "iq3r-l", "iq4r-s", "iq4r", "iq4r-l", "iq5r-s", "iq5r",
        "iq6r-s", "iq6r", "iq6r-l", "iq7r", "iq8r",
    ] {
        list.push((
            format!("qwen3.8-27b-{size}-v4"),
            "Qwen/Qwen3.8-27B",
            "preconverted",
        ));
    }
    list
}

/// Only the official language Models are offered: no image, video, speech
/// or music Model (ADR-0003), nothing from outside the list.
#[tokio::test]
async fn offers_exactly_radiance_s_official_language_models() {
    let svc = TestHarness::start().await;
    let e: Value = svc.get_json("/api/engines/radiance").await;
    let mut offered: Vec<(String, String, String)> = e["paired_models"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            assert_eq!(p["format"], "rad", "{p:#}");
            (
                p["id"].as_str().unwrap().to_owned(),
                p["family"].as_str().unwrap().to_owned(),
                p["conversion"]["kind"]
                    .as_str()
                    .unwrap_or("none")
                    .to_owned(),
            )
        })
        .collect();
    let mut expected: Vec<(String, String, String)> = official_language_models()
        .into_iter()
        .map(|(id, f, k)| (id, f.to_owned(), k.to_owned()))
        .collect();
    offered.sort();
    expected.sort();
    assert_eq!(offered, expected);
    assert_eq!(offered.len(), 40);
}

/// A RAD2 container whose header states architecture `arch` (49): Dalinar
/// now reads it (`library/radfile.rs`), so the fakes carry the real ids —
/// the values docs/ARCHITECTURES.md gives each Model family (see
/// research/radiance-rad-container-architecture.md).
fn rad_bytes(arch: &str) -> Vec<u8> {
    rad_container(arch)
}

/// The manifest pins every Paired Model's source to the probed commit sha
/// (Hugging Face API, 2026-11-27); the fake repos stand in at those commits.
fn at_commit(mut repo: FakeRepo) -> FakeRepo {
    let sha = match repo.id.as_str() {
        "StillDeadcode/minicpm5-2b-iq8r" => "5fdbcc99560829da68659bf4fa6cbf1f356ccfc1",
        "LiquidAI/LFM3-1.7B" => "1da06bec6a819da10b54c67e5c90972b46d81871",
        "google/gemma-4-31B-it" => "842da3794eaa0b77d5f08bae87a17459d91ff475",
        "z-lab/gemma-4-31B-it-DFlash" => "eabd648301ce28583cc14757912e5e0f84e152e1",
        "XHToken/Spark-X2.6-4B" => "64ca8f2a295b8ceb2757b9d4749a6558c4759e5b",
        "keptn/gemma4-12b-i8g" => "57aaf8285ba2180c41493cde90ac14c333ba7954",
        "StillDeadcode/qwen3.8-next-flash-iqr-v4" => "679c943216e5a33da5f458b5da378586219e874b",
        "StillDeadcode/qwen3.8-27b-iqr-v4" => "e5f1b3ef70741d705a64a28b852acf3fcefcead7",
        other => panic!("no probed revision for {other}"),
    };
    repo.revision = sha.to_owned();
    repo
}

/// Hugging Face as Radiance needs it: the preconverted MiniCPM5-2B IQ8R and
/// the LFM3-1.7B checkpoint its "Convert" rows start from.
fn radiance_source() -> FakeModelSource {
    FakeModelSource::new()
        .with(
            at_commit(FakeRepo::new("StillDeadcode/minicpm5-2b-iq8r"))
                .base_model("openbmb/MiniCPM5-2B")
                .file("README.md", "# MiniCPM5-2B IQ8R for Radiance")
                .file("minicpm5-2b-iq8r.rad", rad_bytes("llama"))
                .file("minicpm5-2b-iq8r.recipe", "recipe"),
        )
        .with(lfm3_checkpoint())
}

fn lfm3_checkpoint() -> FakeRepo {
    at_commit(FakeRepo::new("LiquidAI/LFM3-1.7B"))
        .file("README.md", "# LFM3-1.7B")
        .file("model.safetensors", vec![7u8; 9_000])
}

/// `POST /api/downloads` and wait until it finishes; the final entry.
async fn download_paired(svc: &TestHarness, paired_model_id: &str) -> Value {
    let mut events = svc.events().await;
    let resp = svc
        .post(
            "/api/downloads",
            &json!({ "engine_id": "radiance", "paired_model_id": paired_model_id }),
        )
        .await;
    let status = resp.status().as_u16();
    let started: Value = resp.json().await.unwrap();
    assert_eq!(status, 202, "{started:#}");
    let id = started["id"].as_str().unwrap().to_owned();
    loop {
        let all = events.next_of("downloads").await;
        let Some(d) = all["downloads"]
            .as_array()
            .and_then(|ds| ds.iter().find(|d| d["id"] == id))
        else {
            continue;
        };
        if d["state"] == "completed" || d["state"] == "failed" {
            return d.clone();
        }
    }
}

/// The Library Model with this id, as `GET /api/library` shows it.
async fn library_model(svc: &TestHarness, id: &str) -> Value {
    let lib: Value = svc.get_json("/api/library").await;
    lib["families"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|f| f["models"].as_array().unwrap().iter())
        .find(|m| m["id"] == id)
        .cloned()
        .unwrap_or_else(|| panic!("no Model {id} in {lib:#}"))
}

#[tokio::test]
async fn a_preconverted_rad_downloads_as_is_into_its_family() {
    let rt = FakeContainerRuntime::new();
    let svc = TestHarness::builder()
        .container_runtime(rt.clone())
        .model_source(radiance_source())
        .start()
        .await;
    let d = download_paired(&svc, "minicpm5-2b-iq8r").await;
    assert_eq!(d["state"], "completed", "{d:#}");
    let model = library_model(&svc, d["model_id"].as_str().unwrap()).await;
    assert_eq!(model["format"], "rad", "{model:#}");
    assert_eq!(model["family_id"], "openbmb/MiniCPM5-2B");
    assert_eq!(model["name"], "minicpm5-2b-iq8r");
    assert_eq!(model["files"][0]["name"], "minicpm5-2b-iq8r.rad");
    assert_eq!(model["verified"], true);
    assert!(rt.containers().is_empty(), "nothing was converted");
}

#[tokio::test]
async fn a_model_only_offered_as_convert_is_not_a_plain_download() {
    let svc = TestHarness::builder()
        .model_source(radiance_source())
        .start()
        .await;
    let resp = svc
        .post(
            "/api/downloads",
            &json!({ "engine_id": "radiance", "paired_model_id": "lfm3-1.7b-iq8r" }),
        )
        .await;
    assert_eq!(resp.status(), 409);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["code"], "conversion_required", "{body:#}");
}

/// `POST /api/device-options` for Radiance's one Build: device id → reason
/// (`None` = selectable).
async fn radiance_devices(svc: &TestHarness) -> Vec<(String, Option<String>)> {
    let opts: Value = svc
        .post_json(
            "/api/device-options",
            &json!({ "engine_id": "radiance", "build_id": "rocm" }),
        )
        .await;
    opts["devices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| {
            assert_eq!(d["selectable"], d["reason"].is_null(), "{d:#}");
            (
                d["name"].as_str().unwrap().to_owned(),
                d["reason"].as_str().map(str::to_owned),
            )
        })
        .collect()
}

/// The published image has kernels for gfx1201 (R9700), not gfx1200 (RX
/// 9060 XT): the 9060 XT is Incompatible, saying which targets the image
/// has, and nothing is compiled to change that (ADR-0004).
#[tokio::test]
async fn an_rx_9060_xt_is_incompatible_and_says_which_gpus_the_image_supports() {
    let probe = FakeDeviceProbe::new(fake_host(vec![rx9060xt(0), r9700(1)]));
    let svc = TestHarness::builder().device_probe(probe).start().await;
    let devices = radiance_devices(&svc).await;
    let (name, why) = &devices[0];
    assert!(name.contains("9060"), "{devices:?}");
    let why = why.as_deref().expect("the 9060 XT is not selectable");
    assert!(why.contains("gfx1200") && why.contains("gfx1201"), "{why}");
    assert_eq!(devices[1].1, None, "the R9700 runs Radiance: {devices:?}");
}

/// Compatibility follows the installed image's own `radiance.gpu-targets`
/// label: an upstream image that adds gfx1200 makes the 9060 XT
/// Compatible with no change to Dalinar.
#[tokio::test]
async fn an_image_declaring_gfx1200_makes_the_rx_9060_xt_compatible() {
    let rt = FakeContainerRuntime::new();
    let published = rt.published(RADIANCE_IMAGE).unwrap();
    rt.publish(
        RADIANCE_IMAGE,
        published.with_label(
            "radiance.gpu-targets",
            "gfx1200;gfx1201;gfx11-generic;gfx1151",
        ),
    );
    let probe = FakeDeviceProbe::new(fake_host(vec![rx9060xt(0)]));
    let svc = TestHarness::builder()
        .container_runtime(rt)
        .device_probe(probe)
        .start()
        .await;
    assert!(
        radiance_devices(&svc).await[0].1.is_some(),
        "not before the install"
    );
    install(&svc, "radiance", "rocm").await;
    assert_eq!(radiance_devices(&svc).await[0].1, None);
}

/// The fake registry's Radiance image carries the label the real one has.
#[test]
fn the_fake_radiance_image_carries_the_real_gpu_targets_label() {
    let image: FakeImage = FakeContainerRuntime::new()
        .published(RADIANCE_IMAGE)
        .unwrap();
    assert_eq!(
        image.labels.get("radiance.gpu-targets").map(String::as_str),
        Some("gfx1201;gfx11-generic;gfx1151")
    );
}

/// A Host with one R9700, Radiance installed and MiniCPM5-2B IQ8R in the
/// Library; returns the service, the runtime and the Model id.
async fn radiance_ready() -> (TestHarness, FakeContainerRuntime, String) {
    let rt = FakeContainerRuntime::new();
    let probe = FakeDeviceProbe::new(fake_host(vec![r9700(0)]));
    let svc = TestHarness::builder()
        .container_runtime(rt.clone())
        .device_probe(probe)
        .model_source(radiance_source())
        .start()
        .await;
    install(&svc, "radiance", "rocm").await;
    let d = download_paired(&svc, "minicpm5-2b-iq8r").await;
    let model = d["model_id"].as_str().unwrap().to_owned();
    (svc, rt, model)
}

/// Radiance takes only `--config <yaml>`: the Instance's settings go into
/// a YAML file mounted read-only into its container, and that file names
/// exactly one Model (one Model per Instance), served under the Launch
/// Profile's name.
#[tokio::test]
async fn a_radiance_instance_serves_one_model_from_its_own_yaml_config() {
    let (svc, rt, model) = radiance_ready().await;
    let host: Value = svc.get_json("/api/host").await;
    let device = host["devices"][0]["id"].as_str().unwrap().to_owned();
    let profile = create_profile(
        &svc,
        json!({
            "name": "minicpm",
            "engine_id": "radiance",
            "build_id": "rocm",
            "model_id": model,
            "devices": [device],
            "context_length": 65536,
        }),
    )
    .await;
    let mut events = svc.events().await;
    let inst = start_instance(&svc, profile["id"].as_str().unwrap()).await;
    wait_state(&mut events, inst["id"].as_str().unwrap(), "ready").await;

    let spec = rt.running_containers().remove(0).spec;
    assert_eq!(spec.image, RADIANCE_PINNED);
    assert_eq!(spec.port, Some(8000));
    assert_eq!(spec.args, ["--config", "/etc/dalinar/radiance.yaml"]);
    let config = spec
        .mounts
        .iter()
        .find(|m| m.container_path == "/etc/dalinar/radiance.yaml")
        .unwrap_or_else(|| panic!("no config mount: {:#?}", spec.mounts));
    assert!(config.read_only);
    let yaml = std::fs::read_to_string(&config.host_path).unwrap();
    assert_eq!(
        yaml,
        "memory:\n  gpu-headroom-mib: 160\nmodels:\n  minicpm:\n    checkpoint-interval: 2048\n    draft-window: \"adaptive\"\n    kv-cache-dtype: \"i8\"\n    max-model-len: 65536\n    max-num-batched-tokens: 512\n    max-num-seqs: 16\n    model: \"/models/openbmb/MiniCPM5-2B/minicpm5-2b-iq8r/minicpm5-2b-iq8r.rad\"\n    num-speculative-tokens: 0\n    prefix-cache-mib: 0\nscheduler:\n  load-timeout: \"600s\"\nserver:\n  host: \"0.0.0.0\"\n  port: 8000\n"
    );
    // What upstream's own compose file runs the server with: an init that
    // passes SIGTERM on, no seccomp filter (io_uring, NUMA mbind) and
    // unlimited locked memory (host pools).
    assert!(spec.options.init, "{spec:#?}");
    assert!(spec.options.unconfined_seccomp);
    assert!(spec.options.unlimited_memlock);

    let models: Value = svc.get_json("/v1/models").await;
    assert_eq!(models["data"][0]["id"], "minicpm", "{models:#}");
}

/// The list's Drafter column and vision, per Model: the drafter (MTP,
/// DFlash/DFlash2, DSpark) is inside the `.rad`, so it is a built-in
/// Speculative Method of the Model, and vision is the Model's own.
#[tokio::test]
async fn drafters_and_vision_are_declared_per_radiance_s_model_list() {
    let svc = TestHarness::start().await;
    let e: Value = svc.get_json("/api/engines/radiance").await;
    let pm = |id: &str| {
        e["paired_models"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == id)
            .cloned()
            .unwrap_or_else(|| panic!("no Paired Model {id}"))
    };
    for (id, drafter, vision) in [
        ("qwen3.8-next-flash-iqr-v4", Some("mtp"), true),
        ("qwen3.8-27b-iq4r-v4", Some("dflash"), true),
        ("qwen3.8-27b-iq8r-dflash", Some("dflash"), true),
        ("minicpm5-2b-iq8r", Some("dspark"), false),
        ("minicpm5-2b-bf16", None, false),
        ("gemma4-12b-i8g", Some("mtp"), true),
        ("gemma4-31b-dense-q8-df", Some("dflash"), true),
        ("muse-glimmer-30b-w4a8", None, true),
        ("muse-glimmer-30b-iq8r-dflash", Some("dflash"), true),
        ("ling-3.0-tiny-iq8r", None, false),
        ("lfm3-1.7b-iq8r", None, false),
    ] {
        let p = pm(id);
        let kinds: Vec<&str> = p["built_in_speculative"]
            .as_array()
            .map(|a| a.iter().map(|k| k.as_str().unwrap()).collect())
            .unwrap_or_default();
        assert_eq!(kinds, drafter.into_iter().collect::<Vec<_>>(), "{p:#}");
        assert_eq!(p["vision"], vision, "{p:#}");
    }
    assert_eq!(
        e["features"]["vision"], true,
        "some of its Models read pictures"
    );
    let methods: Vec<&str> = e["speculative_methods"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["kind"].as_str().unwrap())
        .collect();
    assert_eq!(methods, ["mtp", "dflash", "dspark", "ngram"]);
}

/// `POST /api/speculative-options` for a Library Model: id → reasons
/// (empty = available).
async fn speculative(svc: &TestHarness, model: &str) -> Vec<(Option<String>, Vec<String>)> {
    let opts: Value = svc
        .post_json(
            "/api/speculative-options",
            &json!({ "engine_id": "radiance", "build_id": "rocm", "model_id": model }),
        )
        .await;
    opts["methods"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| {
            (
                m["id"].as_str().map(str::to_owned),
                m["reasons"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|r| r.as_str().unwrap().to_owned())
                    .collect(),
            )
        })
        .collect()
}

/// A downloaded `.rad` keeps the drafter and vision its list row declares;
/// only the drafter it carries can be turned on, and prompt lookup only
/// for a Model without one (upstream refuses `spec-ngram` next to a head).
#[tokio::test]
async fn a_downloaded_rad_offers_only_the_drafter_it_carries() {
    let (svc, _rt, model) = radiance_ready().await;
    let m = library_model(&svc, &model).await;
    assert_eq!(m["built_in_speculative"], json!(["dspark"]), "{m:#}");
    assert_eq!(m["vision"], false);

    let opts = speculative(&svc, &model).await;
    let reasons = |id: &str| {
        opts.iter()
            .find(|(m, _)| m.as_deref() == Some(id))
            .map(|(_, r)| r.clone())
            .unwrap()
    };
    assert!(reasons("dspark").is_empty(), "{opts:?}");
    assert!(!reasons("mtp").is_empty());
    assert!(!reasons("dflash").is_empty());
    assert!(!reasons("ngram").is_empty(), "{opts:?}");
}

/// The chosen Speculative Method (or Off) goes into the config file.
#[tokio::test]
async fn the_speculative_choice_goes_into_the_config_file() {
    let (svc, rt, model) = radiance_ready().await;
    let host: Value = svc.get_json("/api/host").await;
    let device = host["devices"][0]["id"].as_str().unwrap().to_owned();
    for (name, method, line) in [
        (
            "with-dspark",
            json!("dspark"),
            "num-speculative-tokens: \"auto\"",
        ),
        ("plain", Value::Null, "num-speculative-tokens: 0"),
    ] {
        let profile = create_profile(
            &svc,
            json!({
                "name": name,
                "engine_id": "radiance",
                "build_id": "rocm",
                "model_id": model,
                "devices": [device],
                "speculative_method": method,
            }),
        )
        .await;
        let mut events = svc.events().await;
        let inst = start_instance(&svc, profile["id"].as_str().unwrap()).await;
        wait_state(&mut events, inst["id"].as_str().unwrap(), "ready").await;
        let c = rt
            .running_containers()
            .into_iter()
            .find(|c| {
                c.spec
                    .labels
                    .values()
                    .any(|v| v == profile["id"].as_str().unwrap())
            })
            .unwrap();
        let config = c
            .spec
            .mounts
            .iter()
            .find(|m| m.container_path == "/etc/dalinar/radiance.yaml")
            .unwrap();
        let yaml = std::fs::read_to_string(&config.host_path).unwrap();
        assert!(yaml.contains(line), "{name}: {yaml}");
    }
}

/// The Footprint Estimate is the `.rad` file's size plus the context cache
/// (from the Model's attention shape the manifest declares, at the chosen
/// KV cache type), not the list's VRAM column. MiniCPM5-2B: 42 attention
/// layers × 2 KV heads × (128 + 128) per token, i8 = 1 byte each.
#[tokio::test]
async fn the_footprint_is_the_rad_file_plus_its_context_cache() {
    let (svc, _rt, model) = radiance_ready().await;
    let host: Value = svc.get_json("/api/host").await;
    let device = host["devices"][0]["id"].as_str().unwrap().to_owned();
    let draft = |settings: Value| {
        json!({
            "engine_id": "radiance",
            "build_id": "rocm",
            "model_id": model,
            "devices": [device],
            "context_length": 65536,
            "settings": settings,
        })
    };
    let est: Value = svc
        .post_json("/api/footprint-estimates", &draft(json!({})))
        .await;
    let d = &est["devices"][0];
    let rad = library_model(&svc, &model).await["size_bytes"]
        .as_u64()
        .unwrap();
    assert_eq!(d["weights_bytes"], rad, "{est:#}");
    assert_eq!(d["context_cache_bytes"], 42 * 2 * 256 * 65536u64, "{est:#}");
    let incomplete = est["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|w| w["code"] == "estimate_incomplete");
    assert!(!incomplete, "{est:#}");

    let bf16: Value = svc
        .post_json(
            "/api/footprint-estimates",
            &draft(json!({ "kv_cache_dtype": "bf16" })),
        )
        .await;
    assert_eq!(
        bf16["devices"][0]["context_cache_bytes"],
        2 * 42 * 2 * 256 * 65536u64,
        "{bf16:#}"
    );
}

// ---- download-and-convert ------------------------------------------------

/// What the fake `rad-convert` writes as its output `.rad`.
fn converted_bytes() -> Vec<u8> {
    rad_bytes("lfm3")
}

/// A runtime whose `rad-convert` jobs print a line and write their `-o`
/// file, as upstream's converter does.
fn converting_runtime() -> FakeContainerRuntime {
    let rt = FakeContainerRuntime::new();
    rt.on_job(
        "rad-convert",
        FakeJob::writes_arg_file("-o", converted_bytes()),
    );
    rt
}

async fn radiance_converting(rt: &FakeContainerRuntime, source: FakeModelSource) -> TestHarness {
    let svc = TestHarness::builder()
        .container_runtime(rt.clone())
        .model_source(source)
        .start()
        .await;
    install(&svc, "radiance", "rocm").await;
    svc
}

/// `POST /api/conversions`, asserting 202; the new conversion.
async fn start_conversion(svc: &TestHarness, paired_model_id: &str) -> Value {
    let resp = svc
        .post(
            "/api/conversions",
            &json!({ "engine_id": "radiance", "paired_model_id": paired_model_id }),
        )
        .await;
    let status = resp.status().as_u16();
    let body: Value = resp.json().await.unwrap();
    assert_eq!(status, 202, "{body:#}");
    body
}

/// Wait on the `conversions` topic until conversion `id` satisfies `done`.
async fn wait_conversion(svc: &TestHarness, id: &str, done: impl Fn(&Value) -> bool) -> Value {
    let mut events = svc.events().await;
    loop {
        let all = events.next_of("conversions").await;
        let Some(c) = all["conversions"]
            .as_array()
            .and_then(|cs| cs.iter().find(|c| c["id"] == id))
        else {
            continue;
        };
        if done(c) {
            return c.clone();
        }
        assert_ne!(c["state"], "failed", "{c:#}");
    }
}

async fn converted(svc: &TestHarness, paired_model_id: &str) -> Value {
    let c = start_conversion(svc, paired_model_id).await;
    wait_conversion(svc, c["id"].as_str().unwrap(), |c| {
        c["state"] == "completed"
    })
    .await
}

/// A "Convert" row: its checkpoint downloads (every top-level file,
/// verified), then upstream `rad-convert` runs with upstream's recipe
/// inside the installed Radiance image, with the checkpoint mounted
/// read-only, and the output becomes a new Model in the same Family.
#[tokio::test]
async fn a_convert_model_downloads_its_checkpoint_and_converts_it_in_the_radiance_image() {
    let rt = converting_runtime();
    let source = radiance_source();
    let svc = radiance_converting(&rt, source.clone()).await;
    let c = converted(&svc, "lfm3-1.7b-iq8r").await;

    let checkpoint = library_model(&svc, c["sources"][0]["model_id"].as_str().unwrap()).await;
    assert_eq!(checkpoint["format"], "safetensors", "{checkpoint:#}");
    assert_eq!(checkpoint["family_id"], "LiquidAI/LFM3-1.7B");
    assert_eq!(checkpoint["verified"], true);
    let mut files: Vec<&str> = checkpoint["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["name"].as_str().unwrap())
        .collect();
    files.sort();
    assert_eq!(files, ["README.md", "model.safetensors"]);

    let rad = library_model(&svc, c["model_id"].as_str().unwrap()).await;
    assert_eq!(rad["format"], "rad", "{rad:#}");
    assert_eq!(rad["family_id"], "LiquidAI/LFM3-1.7B", "same Family");
    assert_eq!(rad["name"], "lfm3-1.7b-iq8r");
    assert_eq!(rad["files"][0]["name"], "lfm3-1.7b-iq8r.rad");
    assert_eq!(rad["size_bytes"], converted_bytes().len());
    assert_eq!(rad["provenance"]["source"], "converted");
    assert_eq!(rad["paired"]["paired_model_id"], "lfm3-1.7b-iq8r");
    let on_disk = svc
        .data_dir()
        .join("models")
        .join(rad["path"].as_str().unwrap())
        .join("lfm3-1.7b-iq8r.rad");
    assert_eq!(std::fs::read(on_disk).unwrap(), converted_bytes());

    let job = rt.containers().remove(0);
    let spec = job.spec;
    assert_eq!(spec.image, RADIANCE_PINNED);
    assert_eq!(spec.entrypoint, Some(vec!["rad-convert".to_owned()]));
    assert_eq!(
        spec.args,
        [
            "/source",
            "-o",
            "/output/lfm3-1.7b-iq8r.rad",
            "--recipe",
            "/opt/radiance/share/radiance/recipes/lfm3-1.7b-iq8r.recipe",
        ]
    );
    assert_eq!(spec.port, None, "a converter serves nothing");
    assert!(spec.gpu.devices.is_empty(), "rad-convert needs no GPU");
    assert_eq!(spec.gpu.stack, None, "and says so (STD-11), not \"Vulkan\"");
    let mount = |at: &str| spec.mounts.iter().find(|m| m.container_path == at).unwrap();
    assert!(mount("/source").read_only);
    assert!(
        mount("/source")
            .host_path
            .ends_with(checkpoint["path"].as_str().unwrap())
    );
    assert!(!mount("/output").read_only);
    assert!(job.removed, "the one-off container is removed");
}

/// The convert-vs-download choice: a row with a preconverted `.rad` is
/// downloaded, never converted.
#[tokio::test]
async fn a_model_with_a_preconverted_rad_is_never_converted() {
    let rt = converting_runtime();
    let svc = radiance_converting(&rt, radiance_source()).await;
    let resp = svc
        .post(
            "/api/conversions",
            &json!({ "engine_id": "radiance", "paired_model_id": "minicpm5-2b-iq8r" }),
        )
        .await;
    assert_eq!(resp.status(), 409);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["code"], "preconverted_available", "{body:#}");
    assert!(rt.containers().is_empty());
}

/// `rad-convert` runs inside the Radiance image, so Radiance must be
/// installed first.
#[tokio::test]
async fn converting_needs_radiance_installed() {
    let svc = TestHarness::builder()
        .container_runtime(converting_runtime())
        .model_source(radiance_source())
        .start()
        .await;
    let resp = svc
        .post(
            "/api/conversions",
            &json!({ "engine_id": "radiance", "paired_model_id": "lfm3-1.7b-iq8r" }),
        )
        .await;
    assert_eq!(resp.status(), 409);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["code"], "build_not_installed", "{body:#}");
}

/// Progress is shown all the way: the checkpoint's bytes while it
/// downloads, then the converter's latest output line and how much of the
/// `.rad` it has written (against upstream's size for it).
#[tokio::test]
async fn conversion_progress_is_shown() {
    let rt = converting_runtime();
    rt.hold_jobs();
    let svc = radiance_converting(&rt, radiance_source()).await;
    let c = start_conversion(&svc, "lfm3-1.7b-iq8r").await;
    assert_eq!(c["state"], "downloading", "{c:#}");
    let id = c["id"].as_str().unwrap().to_owned();
    let converting = wait_conversion(&svc, &id, |c| {
        c["state"] == "converting" && c["progress"]["output_bytes"].as_u64() > Some(0)
    })
    .await;
    let p = &converting["progress"];
    assert_eq!(p["downloaded_bytes"], p["total_bytes"], "{converting:#}");
    assert!(p["total_bytes"].as_u64().unwrap() > 9_000);
    assert_eq!(
        p["expected_output_bytes"], 2684354560u64,
        "2.5 GiB upstream"
    );
    assert!(
        p["last_line"]
            .as_str()
            .is_some_and(|l| l.contains("rad-convert")),
        "{converting:#}"
    );
    rt.release_jobs();
    wait_conversion(&svc, &id, |c| c["state"] == "completed").await;
}

/// A converter that fails leaves no `.rad` Model, says why (with its last
/// output lines) and keeps the downloaded checkpoint.
#[tokio::test]
async fn a_failed_conversion_says_why_and_keeps_the_checkpoint() {
    let rt = FakeContainerRuntime::new();
    rt.on_job(
        "rad-convert",
        FakeJob::fails(2, "rad-convert: unsupported tensor layout"),
    );
    let svc = radiance_converting(&rt, radiance_source()).await;
    let c = start_conversion(&svc, "lfm3-1.7b-iq8r").await;
    let mut events = svc.events().await;
    let failed = loop {
        let all = events.next_of("conversions").await;
        let c = all["conversions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["id"] == c["id"])
            .cloned()
            .unwrap();
        if c["state"] == "failed" {
            break c;
        }
        assert_ne!(c["state"], "completed");
    };
    assert_eq!(failed["error"]["code"], "conversion_failed", "{failed:#}");
    let message = failed["error"]["message"].as_str().unwrap();
    assert!(message.contains("unsupported tensor layout"), "{message}");
    let lib: Value = svc.get_json("/api/library").await;
    let formats: Vec<&str> = lib["families"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|f| f["models"].as_array().unwrap().iter())
        .map(|m| m["format"].as_str().unwrap())
        .collect();
    assert_eq!(formats, ["safetensors"], "{lib:#}");
}

/// After converting, Dalinar asks whether to keep the source checkpoint;
/// until the user answers, and by default, it is kept.
#[tokio::test]
async fn after_converting_the_source_checkpoint_is_kept_unless_the_user_deletes_it() {
    let rt = converting_runtime();
    let svc = radiance_converting(&rt, radiance_source()).await;
    let c = converted(&svc, "lfm3-1.7b-iq8r").await;
    assert_eq!(c["source_decision"], "pending", "{c:#}");
    assert_eq!(c["source_default"], "keep");
    let checkpoint = c["sources"][0]["model_id"].as_str().unwrap().to_owned();
    library_model(&svc, &checkpoint).await;

    let id = c["id"].as_str().unwrap();
    let kept: Value = svc
        .post_json(
            &format!("/api/conversions/{id}/source"),
            &json!({ "keep": true }),
        )
        .await;
    assert_eq!(kept["source_decision"], "kept", "{kept:#}");
    library_model(&svc, &checkpoint).await;

    // The same checkpoint is reused for the other LFM3 row, not downloaded
    // again; this time the user lets it go.
    let before: Value = svc.get_json("/api/downloads").await;
    let c2 = converted(&svc, "lfm3-1.7b-bf16").await;
    let after: Value = svc.get_json("/api/downloads").await;
    assert_eq!(
        after["downloads"].as_array().unwrap().len(),
        before["downloads"].as_array().unwrap().len(),
        "the checkpoint was reused"
    );
    assert_eq!(c2["sources"][0]["model_id"], checkpoint.as_str());
    let id2 = c2["id"].as_str().unwrap();
    let deleted: Value = svc
        .post_json(
            &format!("/api/conversions/{id2}/source"),
            &json!({ "keep": false }),
        )
        .await;
    assert_eq!(deleted["source_decision"], "deleted", "{deleted:#}");
    let lib: Value = svc.get_json("/api/library").await;
    let models: Vec<&str> = lib["families"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|f| f["models"].as_array().unwrap().iter())
        .map(|m| m["format"].as_str().unwrap())
        .collect();
    assert_eq!(models, ["rad", "rad"], "both conversions stay: {lib:#}");
}

/// A row that merges a drafter checkpoint in (Gemma 4 31B INT8 + DFlash)
/// downloads both and passes the drafter with upstream's own extra
/// arguments.
#[tokio::test]
async fn a_row_with_a_drafter_checkpoint_downloads_both_and_merges_the_drafter() {
    let rt = converting_runtime();
    let source = radiance_source()
        .with(
            at_commit(FakeRepo::new("google/gemma-4-31B-it"))
                .file("config.json", "{}")
                .file("model-00001-of-00002.safetensors", vec![1u8; 3_000])
                .file("model-00002-of-00002.safetensors", vec![2u8; 3_000])
                .file(".eval_results/mmmu_pro.yaml", "not a checkpoint file"),
        )
        .with(
            at_commit(FakeRepo::new("z-lab/gemma-4-31B-it-DFlash"))
                .file("config.json", "{}")
                .file("model.safetensors", vec![3u8; 2_000])
                .file("assets/speedup.png", vec![0u8; 100]),
        );
    let svc = radiance_converting(&rt, source).await;
    let c = converted(&svc, "gemma4-31b-dense-q8-df").await;
    assert_eq!(c["sources"].as_array().unwrap().len(), 2, "{c:#}");
    assert_eq!(c["sources"][1]["role"], "draft_model");
    let drafter = library_model(&svc, c["sources"][1]["model_id"].as_str().unwrap()).await;
    assert_eq!(
        drafter["files"].as_array().unwrap().len(),
        2,
        "no sub-folders: {drafter:#}"
    );

    let spec = rt.containers().remove(0).spec;
    assert_eq!(
        spec.args,
        [
            "/source",
            "-o",
            "/output/gemma4-31b-dense-q8-df.rad",
            "--recipe",
            "/opt/radiance/share/radiance/recipes/gemma4-31b-dense-bf16-q8-df.recipe",
            "--draft-model",
            "/draft",
            "--set",
            "quantization_config.quant_method=compressed-tensors",
        ]
    );
    assert!(
        spec.mounts
            .iter()
            .any(|m| m.container_path == "/draft" && m.read_only)
    );
    let rad = library_model(&svc, c["model_id"].as_str().unwrap()).await;
    assert_eq!(rad["family_id"], "google/gemma-4-31B-it");
    assert_eq!(rad["built_in_speculative"], json!(["dflash"]));
    assert_eq!(rad["vision"], true);
}

/// Every file of a checkpoint is verified, the small non-LFS ones by their
/// git blob id: a corrupted config fails the download, so nothing is
/// converted from it.
#[tokio::test]
async fn a_corrupted_checkpoint_file_fails_verification_and_nothing_is_converted() {
    let rt = converting_runtime();
    let source = radiance_source();
    source.corrupt("LiquidAI/LFM3-1.7B", "README.md");
    let svc = radiance_converting(&rt, source).await;
    let c = start_conversion(&svc, "lfm3-1.7b-iq8r").await;
    let mut events = svc.events().await;
    let failed = loop {
        let all = events.next_of("conversions").await;
        let x = all["conversions"][0].clone();
        if x["state"] == "failed" {
            break x;
        }
        assert_eq!(x["id"], c["id"]);
        assert_ne!(x["state"], "completed");
    };
    assert_eq!(
        failed["error"]["code"], "source_download_failed",
        "{failed:#}"
    );
    assert!(
        failed["error"]["message"]
            .as_str()
            .unwrap()
            .contains("git blob id"),
        "{failed:#}"
    );
    assert!(rt.containers().is_empty());
}

/// A conversion cut short by a service restart fails as interrupted (the
/// checkpoint stays); a conversion still downloading carries on.
#[tokio::test]
async fn after_a_restart_an_interrupted_conversion_says_so_and_a_downloading_one_carries_on() {
    let dir = tempfile::tempdir().unwrap();
    let rt = converting_runtime();
    rt.hold_jobs();
    let source = radiance_source();
    let svc = TestHarness::builder()
        .container_runtime(rt.clone())
        .model_source(source.clone())
        .data_dir(dir.path())
        .start()
        .await;
    install(&svc, "radiance", "rocm").await;
    let c = start_conversion(&svc, "lfm3-1.7b-iq8r").await;
    let id = c["id"].as_str().unwrap().to_owned();
    wait_conversion(&svc, &id, |c| c["state"] == "converting").await;
    source.hold_downloads();
    let spark = at_commit(FakeRepo::new("XHToken/Spark-X2.6-4B"))
        .file("model.safetensors", vec![9u8; 4_000]);
    source.add(spark);
    let s = start_conversion(&svc, "spark-x2.6-4b-bf16").await;
    let spark_id = s["id"].as_str().unwrap().to_owned();
    svc.stop().await;

    source.release();
    let svc = TestHarness::builder()
        .container_runtime(rt.clone())
        .model_source(source.clone())
        .data_dir(dir.path())
        .start()
        .await;
    let all: Value = svc.get_json("/api/conversions").await;
    let first = all["conversions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == id.as_str())
        .unwrap();
    assert_eq!(first["state"], "failed", "{all:#}");
    assert_eq!(first["error"]["code"], "conversion_interrupted");
    // The converter container the stopped service left is removed.
    let leftover = || {
        rt.containers()
            .into_iter()
            .find(|c| c.spec.labels.get("dalinar.conversion") == Some(&id))
            .unwrap()
    };
    for _ in 0..100 {
        if leftover().removed {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(leftover().removed, "{:#?}", leftover());
    rt.release_jobs();
    wait_conversion(&svc, &spark_id, |c| c["state"] == "completed").await;
}

/// The Engine page's Models list says how each Paired Model is obtained,
/// so it offers "Download" for a preconverted `.rad` and "Convert" for a
/// row that has none.
#[tokio::test]
async fn the_engine_page_offers_download_or_convert_per_model() {
    let svc = TestHarness::start().await;
    let reply: Value = svc
        .post_json("/api/compatibility", &json!({ "engine_id": "radiance" }))
        .await;
    let get = |id: &str| {
        reply["models"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["id"] == id)
            .unwrap_or_else(|| panic!("no {id}: {reply:#}"))["get"]
            .clone()
    };
    assert_eq!(get("minicpm5-2b-iq8r"), "download");
    assert_eq!(get("lfm3-1.7b-iq8r"), "convert");
    assert_eq!(get("gemma4-31b-dense-q8-df"), "convert");
}

// ---- manifest rules (28) ------------------------------------------------

/// The Radiance manifest with one edit; panics if the edit changed nothing.
fn radiance_with(edit: impl FnOnce(&str) -> String) -> dalinar::catalog::ManifestFile {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("engines/radiance.toml");
    let source = std::fs::read_to_string(path).unwrap();
    let edited = edit(&source);
    assert_ne!(edited, source, "the edit changed nothing");
    dalinar::catalog::ManifestFile::new("radiance.toml", edited)
}

async fn problems(file: dalinar::catalog::ManifestFile) -> Vec<String> {
    let svc = TestHarness::builder().engine_manifest(file).start().await;
    let e: Value = svc.get_json("/api/engines/radiance").await;
    e["problems"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            format!(
                "{}: {}",
                p["path"].as_str().unwrap(),
                p["message"].as_str().unwrap()
            )
        })
        .collect()
}

#[tokio::test]
async fn config_entries_need_a_config_file() {
    let p = problems(radiance_with(|m| {
        let start = m.find("[launch.config_file]").unwrap();
        let end = m.find("[launch.container]").unwrap();
        format!("{}{}", &m[..start], &m[end..]).replace("\"{config_file}\"", "\"/x.yaml\"")
    }))
    .await;
    assert!(
        p.iter()
            .any(|x| x.starts_with("settings.context_length.config: config entries need")),
        "{p:#?}"
    );
}

#[tokio::test]
async fn a_rad_paired_model_must_say_preconverted_or_convert() {
    let p = problems(radiance_with(|m| {
        m.replacen("conversion = { kind = \"preconverted\" }\n", "", 1)
    }))
    .await;
    assert!(
        p.iter()
            .any(|x| x.starts_with("paired_models.qwen3.8-next-flash-iqr-v4.conversion:")),
        "{p:#?}"
    );
}

#[tokio::test]
async fn converting_needs_the_engine_s_conversion_command() {
    let p = problems(radiance_with(|m| {
        let start = m.find("\n[conversion]\n").unwrap();
        let end = m.find("\n[footprint]\n").unwrap();
        format!("{}{}", &m[..start], &m[end..])
    }))
    .await;
    assert!(
        p.iter()
            .any(|x| x.contains("lfm3-1.7b-iq8r.conversion: converting needs")),
        "{p:#?}"
    );
}

#[tokio::test]
async fn a_checkpoint_to_convert_is_a_whole_hugging_face_repo() {
    let p = problems(radiance_with(|m| {
        m.replace(
            "source = { kind = \"huggingface\", repo = \"LiquidAI/LFM3-1.7B\", revision = \"1da06bec6a819da10b54c67e5c90972b46d81871\" }",
            "source = { kind = \"huggingface\", repo = \"LiquidAI/LFM3-1.7B\", path = \"model.safetensors\", revision = \"1da06bec6a819da10b54c67e5c90972b46d81871\" }",
        )
    }))
    .await;
    assert!(
        p.iter()
            .any(|x| x.contains("lfm3-1.7b-iq8r.source.path: a checkpoint is the whole repo")),
        "{p:#?}"
    );
}

// ---- vision (28 × 17) --------------------------------------------------

/// A Radiance Model on the list's vision rows reads pictures with its own
/// `.rad` (no Vision Projector), so the read-pictures toggle (17) is on
/// for it and its Instance starts with it; a text-only one is greyed out.
#[tokio::test]
async fn a_radiance_model_that_reads_pictures_needs_no_vision_projector() {
    let rt = FakeContainerRuntime::new();
    let probe = FakeDeviceProbe::new(fake_host(vec![r9700(0)]));
    let svc = TestHarness::builder()
        .container_runtime(rt.clone())
        .device_probe(probe)
        .model_source(
            radiance_source().with(
                at_commit(FakeRepo::new("keptn/gemma4-12b-i8g"))
                    .base_model("google/gemma-4-12B-it")
                    .file("gemma4-12b-i8g.rad", rad_bytes("gemma4")),
            ),
        )
        .start()
        .await;
    install(&svc, "radiance", "rocm").await;
    let gemma = download_paired(&svc, "gemma4-12b-i8g").await;
    assert_eq!(gemma["state"], "completed", "{gemma:#}");
    let gemma = gemma["model_id"].as_str().unwrap().to_owned();
    let minicpm = download_paired(&svc, "minicpm5-2b-iq8r").await["model_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let options = |model: String| {
        let svc = &svc;
        async move {
            svc.post_json::<Value>(
                "/api/vision-options",
                &json!({ "engine_id": "radiance", "build_id": "rocm", "model_id": model }),
            )
            .await
        }
    };
    let v = options(gemma.clone()).await;
    assert_eq!(v["enabled"], true, "{v:#}");
    let v = options(minicpm).await;
    assert_eq!(v["enabled"], false, "{v:#}");
    assert!(
        v["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("can't read pictures"),
        "{v:#}"
    );

    let host: Value = svc.get_json("/api/host").await;
    let device = host["devices"][0]["id"].as_str().unwrap().to_owned();
    let profile = create_profile(
        &svc,
        json!({
            "name": "gemma",
            "engine_id": "radiance",
            "build_id": "rocm",
            "model_id": gemma,
            "devices": [device],
            "read_pictures": true,
        }),
    )
    .await;
    let mut events = svc.events().await;
    let inst = start_instance(&svc, profile["id"].as_str().unwrap()).await;
    wait_state(&mut events, inst["id"].as_str().unwrap(), "ready").await;
    let spec = rt.running_containers().remove(0).spec;
    assert_eq!(spec.args, ["--config", "/etc/dalinar/radiance.yaml"]);
}

/// The YAML config an Instance of `profile` was started with.
fn instance_yaml(rt: &FakeContainerRuntime, profile_id: &str) -> String {
    let c = rt
        .running_containers()
        .into_iter()
        .find(|c| c.spec.labels.values().any(|v| v == profile_id))
        .unwrap();
    let config = c
        .spec
        .mounts
        .iter()
        .find(|m| m.container_path == "/etc/dalinar/radiance.yaml")
        .unwrap();
    std::fs::read_to_string(&config.host_path).unwrap()
}

/// SPEC-C-9: Radiance targets the 2x R9700 Host, and most of its list runs
/// with `tp: 2`; Qwen3.8-Flash-Next (113 GiB) runs with its experts tiered
/// into a host pool in RAM — Designed Offload for that Family only.
#[tokio::test]
async fn radiance_splits_across_two_r9700s_and_offloads_flash_next_experts() {
    let rt = FakeContainerRuntime::new();
    let source = radiance_source();
    source.add(
        at_commit(FakeRepo::new("StillDeadcode/qwen3.8-next-flash-iqr-v4"))
            .base_model("Qwen/Qwen3.8-Flash-Next")
            .file("qwen3.8-next-flash-iqr-v4.rad", rad_bytes("qwen4exp")),
    );
    let svc = TestHarness::builder()
        .container_runtime(rt.clone())
        .device_probe(FakeDeviceProbe::new(fake_host(vec![r9700(0), r9700(1)])))
        .model_source(source)
        .start()
        .await;
    install(&svc, "radiance", "rocm").await;
    let minicpm = download_paired(&svc, "minicpm5-2b-iq8r").await["model_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let flash = download_paired(&svc, "qwen3.8-next-flash-iqr-v4").await["model_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let host: Value = svc.get_json("/api/host").await;
    let (a, b) = (
        host["devices"][0]["id"].as_str().unwrap().to_owned(),
        host["devices"][1]["id"].as_str().unwrap().to_owned(),
    );

    let options: Value = svc
        .post_json(
            "/api/device-options",
            &json!({ "engine_id": "radiance", "build_id": "rocm", "devices": [a, b] }),
        )
        .await;
    assert_eq!(
        options["multiple_devices"]["supported"], true,
        "{options:#}"
    );
    let p = create_profile(
        &svc,
        json!({
            "name": "minicpm-tp2", "engine_id": "radiance", "build_id": "rocm",
            "model_id": minicpm, "devices": [a, b], "split_mode": "tensor",
        }),
    )
    .await;
    let mut events = svc.events().await;
    let i = start_instance(&svc, p["id"].as_str().unwrap()).await;
    wait_state(&mut events, i["id"].as_str().unwrap(), "ready").await;
    let yaml = instance_yaml(&rt, p["id"].as_str().unwrap());
    assert!(yaml.contains("tp: 2"), "{yaml}");
    assert!(
        !yaml.contains("placement"),
        "only Flash-Next tiers experts: {yaml}"
    );

    let p = create_profile(
        &svc,
        json!({
            "name": "flash", "engine_id": "radiance", "build_id": "rocm",
            "model_id": flash, "devices": [a, b], "split_mode": "tensor",
        }),
    )
    .await;
    let mut events = svc.events().await;
    let i = start_instance(&svc, p["id"].as_str().unwrap()).await;
    wait_state(&mut events, i["id"].as_str().unwrap(), "ready").await;
    let yaml = instance_yaml(&rt, p["id"].as_str().unwrap());
    assert!(yaml.contains("placement: \"expert_tiered\""), "{yaml}");
    assert!(yaml.contains("host-pool-mib: 24576"), "{yaml}");

    let draft = |model: &str| {
        json!({ "engine_id": "radiance", "build_id": "rocm", "model_id": model,
                "devices": [a.clone(), b.clone()], "split_mode": "tensor" })
    };
    let e: Value = svc
        .post_json("/api/footprint-estimates", &draft(&flash))
        .await;
    assert_eq!(e["designed_offload"], true, "{e:#}");
    let e: Value = svc
        .post_json("/api/footprint-estimates", &draft(&minicpm))
        .await;
    assert_eq!(e["designed_offload"], false, "{e:#}");
}

/// STD-5: converting is the manifest's to declare (a `convert` Paired Model
/// plus the Engine's `[conversion]`), not something only `rad` can do: an
/// Engine that converts into another format needs no Rust change.
#[tokio::test]
async fn any_format_can_be_converted_when_the_manifest_says_how() {
    let p = problems(radiance_with(|m| {
        m.replacen("formats = [\"rad\"]", "formats = [\"rad\", \"gguf\"]", 1)
            .replacen(
                "family = \"LiquidAI/LFM3-1.7B\"\nformat = \"rad\"",
                "family = \"LiquidAI/LFM3-1.7B\"\nformat = \"gguf\"",
                1,
            )
    }))
    .await;
    assert!(
        !p.iter().any(|x| x.contains("lfm3-1.7b-iq8r.conversion")),
        "{p:#?}"
    );
}

// ---- researched gaps closed (ticket ec-05; research/radiance.md) ---------

/// Every researched key is exposed with its researched value: the fleet
/// defaults from upstream's own compose files (gpu-headroom 160, the
/// scheduler load-timeout, the small-Models' 16/512 concurrency) and the
/// GUIDE defaults for the rest; the placement option keeps the researched
/// pool sizes; and every Paired Model's source revision is pinned —
/// Radiance itself never gets a repo id (the Model is a local file), so
/// the revision pin is where this Engine's `model-revision` key stands.
#[tokio::test]
async fn the_researched_settings_are_served_with_their_researched_defaults() {
    let svc = TestHarness::start().await;
    let e: Value = svc.get_json("/api/engines/radiance").await;
    assert_eq!(e["available"], true, "{:#}", e["problems"]);
    let s = |id: &str| -> &Value {
        e["settings"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["id"] == id)
            .unwrap_or_else(|| panic!("radiance declares no `{id}` setting"))
    };
    assert_eq!(s("gpu_headroom_mib")["default"], 160);
    assert_eq!(s("queue_reserve")["default"], 8);
    assert_eq!(s("queue_reserve")["min"], 1);
    assert_eq!(s("queue_reserve")["max"], 24);
    // the fleet's per-model concurrency for the small-Models' Families
    let seqs = s("max_num_seqs");
    assert_eq!(seqs["default"], "8");
    let small: Vec<String> = seqs["options"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["value"] == "16")
        .unwrap()["model_families"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f.as_str().unwrap().to_owned())
        .collect();
    for f in [
        "openbmb/MiniCPM5-2B",
        "google/gemma-4-12B-it",
        "LiquidAI/LFM3-1.7B",
        "XHToken/Spark-X2.6-4B",
    ] {
        assert!(small.contains(&f.to_owned()), "{small:#?}");
    }
    let batched = s("max_num_batched_tokens");
    assert_eq!(batched["default"], "2048");
    assert!(
        batched["options"]
            .as_array()
            .unwrap()
            .iter()
            .any(|o| o["value"] == "512"),
        "{batched:#}"
    );
    // the placement option keeps the researched pool sizes, Flash-Next only
    let two = s("placement")["options"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["value"] == "24576")
        .unwrap();
    assert!(two["label"].as_str().unwrap().contains("24 GiB"), "{two:#}");
    let fams: Vec<String> = two["model_families"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f.as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        fams,
        [
            "Qwen/Qwen3.8-Flash-Next",
            "orcarouter/Qwen3.8-Flash-Next-Uncensored"
        ]
    );
    assert_eq!(s("embedding_placement")["default"], "ram");
    assert_eq!(s("vision_tower_placement")["default"], "vram");
    assert_eq!(s("prefix_cache_mib")["default"], "0");
    assert_eq!(s("prefix_cache_ttl")["default"], 3600);
    assert_eq!(s("checkpoint_interval")["default"], "2048");
    assert_eq!(s("tp_wire")["default"], "exact");
    assert_eq!(s("p2p")["default"], "auto");
    assert_eq!(s("draft_window")["default"], "adaptive");
    // `max-model-len: 0` is the training context, not a limit: the cap is
    // the largest value upstream's own fleet files run, not 1048576.
    assert_eq!(s("context_length")["max"], 131072);
    // every Paired Model's source is pinned to a probed commit sha
    for p in e["paired_models"].as_array().unwrap() {
        let rev = p["source"]["revision"].as_str().unwrap_or("main");
        assert_eq!(
            rev.len(),
            40,
            "{}'s source is not pinned to a sha: {rev:?}",
            p["id"]
        );
    }
}

/// A Model that is not in the small-Models' Families keeps the manifest's
/// defaults: 8 concurrent sequences, 2048 batched tokens.
#[tokio::test]
async fn a_mid_model_keeps_the_manifest_defaults_in_the_yaml() {
    let rt = FakeContainerRuntime::new();
    let source = radiance_source().with(
        at_commit(FakeRepo::new("StillDeadcode/qwen3.8-27b-iqr-v4"))
            .base_model("Qwen/Qwen3.8-27B")
            .file("qwen3.8-27b-iq4r-v4.rad", rad_bytes("qwen35")),
    );
    let svc = TestHarness::builder()
        .container_runtime(rt.clone())
        .device_probe(FakeDeviceProbe::new(fake_host(vec![r9700(0)])))
        .model_source(source)
        .start()
        .await;
    install(&svc, "radiance", "rocm").await;
    let model = download_paired(&svc, "qwen3.8-27b-iq4r-v4").await["model_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let host: Value = svc.get_json("/api/host").await;
    let device = host["devices"][0]["id"].as_str().unwrap().to_owned();
    let profile = create_profile(
        &svc,
        json!({
            "name": "qwen3.8-27b",
            "engine_id": "radiance",
            "build_id": "rocm",
            "model_id": model,
            "devices": [device],
            "context_length": 32768,
        }),
    )
    .await;
    let mut events = svc.events().await;
    let inst = start_instance(&svc, profile["id"].as_str().unwrap()).await;
    wait_state(&mut events, inst["id"].as_str().unwrap(), "ready").await;
    let yaml = instance_yaml(&rt, profile["id"].as_str().unwrap());
    assert_eq!(
        yaml,
        "memory:\n  gpu-headroom-mib: 160\nmodels:\n  qwen3.8-27b:\n    checkpoint-interval: 4096\n    draft-window: \"adaptive\"\n    kv-cache-dtype: \"i8\"\n    max-model-len: 32768\n    max-num-batched-tokens: 4096\n    max-num-seqs: 8\n    model: \"/models/Qwen/Qwen3.8-27B/qwen3.8-27b-iq4r-v4/qwen3.8-27b-iq4r-v4.rad\"\n    num-speculative-tokens: 0\n    prefix-cache-mib: 1024\nscheduler:\n  load-timeout: \"600s\"\nserver:\n  host: \"0.0.0.0\"\n  port: 8000\n"
    );
}

/// The Flash-Next expert pool is a reservation in system RAM: the Footprint
/// Estimate prices the 24 GiB `host-pool-mib` into `ram.settings_bytes`,
/// and a Model with no offload prices none.
#[tokio::test]
async fn the_flash_next_expert_pool_is_priced_in_ram() {
    let rt = FakeContainerRuntime::new();
    let source = radiance_source().with(
        at_commit(FakeRepo::new("StillDeadcode/qwen3.8-next-flash-iqr-v4"))
            .base_model("Qwen/Qwen3.8-Flash-Next")
            .file("qwen3.8-next-flash-iqr-v4.rad", rad_bytes("qwen4exp")),
    );
    let svc = TestHarness::builder()
        .container_runtime(rt.clone())
        .device_probe(FakeDeviceProbe::new(fake_host(vec![r9700(0), r9700(1)])))
        .model_source(source)
        .start()
        .await;
    install(&svc, "radiance", "rocm").await;
    let minicpm = download_paired(&svc, "minicpm5-2b-iq8r").await["model_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let flash = download_paired(&svc, "qwen3.8-next-flash-iqr-v4").await["model_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let host: Value = svc.get_json("/api/host").await;
    let (a, b) = (
        host["devices"][0]["id"].as_str().unwrap().to_owned(),
        host["devices"][1]["id"].as_str().unwrap().to_owned(),
    );
    let draft = |model: &str| {
        json!({ "engine_id": "radiance", "build_id": "rocm", "model_id": model,
                "devices": [a.clone(), b.clone()], "split_mode": "tensor" })
    };
    let est: Value = svc
        .post_json("/api/footprint-estimates", &draft(&flash))
        .await;
    assert_eq!(est["ram"]["settings_bytes"], 24576u64 * 1048576, "{est:#}");
    let est: Value = svc
        .post_json(
            "/api/footprint-estimates",
            &json!({ "engine_id": "radiance", "build_id": "rocm", "model_id": flash.clone(),
                 "devices": [a.clone(), b.clone()], "split_mode": "tensor",
                 "settings": { "placement": "43000" } }),
        )
        .await;
    assert_eq!(est["ram"]["settings_bytes"], 43000u64 * 1048576, "{est:#}");
    let p = create_profile(
        &svc,
        json!({ "name": "flash-1card", "engine_id": "radiance", "build_id": "rocm",
                "model_id": flash, "devices": [a.clone(), b.clone()],
                "split_mode": "tensor", "settings": { "placement": "43000" } }),
    )
    .await;
    let mut events = svc.events().await;
    let i = start_instance(&svc, p["id"].as_str().unwrap()).await;
    wait_state(&mut events, i["id"].as_str().unwrap(), "ready").await;
    let yaml = instance_yaml(&rt, p["id"].as_str().unwrap());
    assert!(yaml.contains("host-pool-mib: 43000"), "{yaml}");
    let est: Value = svc
        .post_json("/api/footprint-estimates", &draft(&minicpm))
        .await;
    assert_eq!(est["ram"]["settings_bytes"], 0, "{est:#}");
}

// ---- conversion inputs restricted to Hugging Face (EC-01, box e; 59) ----

#[tokio::test]
async fn a_conversion_input_from_an_unsupported_source_is_refused() {
    // A direct URL is not a Model Source whose files Dalinar can list,
    // so a `convert` row may not take one: the row is refused, not quietly
    // downgraded to a download.
    let p = problems(radiance_with(|m|
        m.replacen(
            "source = { kind = \"huggingface\", repo = \"LiquidAI/LFM3-1.7B\", revision = \"1da06bec6a819da10b54c67e5c90972b46d81871\" }\nconversion = { kind = \"convert\", recipe",
            "source = { kind = \"url\", url = \"https://example.invalid/lfm3.safetensors\", sha256 = \"0000000000000000000000000000000000000000000000000000f4a2b7c1\" }\nconversion = { kind = \"convert\", recipe",
            1,
        )
    ))
    .await;
    assert!(
        p.iter()
            .any(|x| x.starts_with("paired_models.lfm3-1.7b-iq8r.source:")
                && x.contains("a checkpoint to convert must be"))
            || p.iter()
                .any(|x| x.contains("checkpoint to convert must be")),
        "{p:#?}"
    );
}

#[tokio::test]
async fn a_draft_checkpoint_is_a_hugging_face_repo() {
    // `rad-convert` merges a drafter checkpoint in; upstream ships those on
    // Hugging Face (radiance.toml's DFlash row). Ticket 59 removed every
    // other Model Source kind, so a `url` drafter is refused rather than
    // guessed at, same as before.
    let p = problems(radiance_with(|m|
        m.replacen(
            "draft_model = { kind = \"huggingface\", repo = \"z-lab/gemma-4-31B-it-DFlash\", revision = \"eabd648301ce28583cc14757912e5e0f84e152e1\" }",
            "draft_model = { kind = \"url\", url = \"https://example.invalid/dflash.safetensors\", sha256 = \"0000000000000000000000000000000000000000000000000000f4a2b7c1\" }",
            1,
        )
    ))
    .await;
    assert!(
        p.iter()
            .any(|x| x.contains("draft_model") && x.contains("a drafter checkpoint is")),
        "{p:#?}"
    );
}
