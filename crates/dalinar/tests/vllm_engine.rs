//! Ticket 24: vLLM as a manifest-driven Engine, on AMD's official ROCm image.

use dalinar_testkit::flows::install;
use dalinar_testkit::{FakeContainerRuntime, TestHarness};
use serde_json::Value;

const VLLM_IMAGE: &str = "docker.io/vllm/vllm-openai-rocm:v0.34.0";
const VLLM_DIGEST: &str = "sha256:3cb773d23f063afa86291ef75773cdd486154ddea94c213300f4ed7cc42b7af1";

fn engine<'a>(catalog: &'a Value, id: &str) -> &'a Value {
    catalog["engines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["id"] == id)
        .unwrap_or_else(|| panic!("no Engine `{id}` in the Catalog: {catalog:#}"))
}

fn build<'a>(list: &'a Value, engine_id: &str, build_id: &str) -> &'a Value {
    engine(list, engine_id)["builds"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["id"] == build_id)
        .unwrap_or_else(|| panic!("no Build {engine_id}/{build_id} in {list:#}"))
}

/// Criterion 1: the manifest validates, the Catalog lists the pinned official
/// AMD ROCm image for gfx1200/gfx1201 (and not the iGPU's gfx1036), and
/// installing pulls exactly that image through the fake Container Runtime.
#[tokio::test]
async fn the_catalog_lists_the_pinned_rocm_image_and_install_pulls_it() {
    let rt = FakeContainerRuntime::new();
    let svc = TestHarness::builder()
        .container_runtime(rt.clone())
        .start()
        .await;
    let list: Value = svc.get_json("/api/engines").await;
    let vllm = engine(&list, "vllm");
    assert_eq!(vllm["available"], true, "problems: {:#}", vllm["problems"]);
    assert_eq!(vllm["name"], "vLLM");

    let rocm = build(&list, "vllm", "rocm");
    assert_eq!(rocm["version"], "0.34.0", "pinned, never `latest`");
    assert_eq!(rocm["gpu_stack"], "rocm");
    assert_eq!(rocm["source"]["kind"], "image");
    assert_eq!(rocm["source"]["image"], VLLM_IMAGE);
    assert_eq!(rocm["source"]["digest"], VLLM_DIGEST);
    assert_eq!(
        rocm["source"]["download_bytes"].as_u64(),
        Some(8_984_147_291)
    );
    let archs: Vec<String> = rocm["gpu_architectures"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap().to_owned())
        .collect();
    assert!(archs.contains(&"gfx1200".to_owned()), "the RX 9060 XT");
    assert!(archs.contains(&"gfx1201".to_owned()), "the R9700");
    assert!(
        !archs.contains(&"gfx1036".to_owned()),
        "the image carries no kernels for the iGPU"
    );

    install(&svc, "vllm", "rocm").await;
    let list: Value = svc.get_json("/api/engines").await;
    assert_eq!(build(&list, "vllm", "rocm")["installed"], true);
    assert_eq!(
        rt.pulls(),
        [
            "docker.io/vllm/vllm-openai-rocm:v0.34.0@sha256:3cb773d23f063afa86291ef75773cdd486154ddea94c213300f4ed7cc42b7af1"
        ]
    );
}

/// SPEC-C-1: vLLM serves `{model_dir}` and needs the repo's config and
/// tokenizer files there, so a safetensors Model downloads with the small
/// files next to its shards (but not another format's weights, nor the
/// README). Like on Hugging Face, the small text files have only a git
/// blob id, no sha256.
#[tokio::test]
async fn a_safetensors_model_downloads_with_its_config_and_tokenizer_files() {
    use dalinar_testkit::fakes::model_source::{FakeModelSource, FakeRepo};
    const REPO: &str = "dalinar-test/Tiny-Safetensors";
    let source = FakeModelSource::new().with(
        FakeRepo::new(REPO)
            .architecture("qwen3")
            .file("model-00001-of-00002.safetensors", vec![1u8; 64])
            .file("model-00002-of-00002.safetensors", vec![2u8; 64])
            .file("model.safetensors.index.json", "{\"weight_map\":{}}")
            .file("config.json", "{\"architectures\":[\"Qwen3ForCausalLM\"]}")
            .file("generation_config.json", "{}")
            .file("tokenizer.json", "{\"model\":{}}")
            .file("tokenizer_config.json", "{}")
            .file("special_tokens_map.json", "{}")
            .file("merges.txt", "a b")
            .file("chat_template.jinja", "{{ messages }}")
            .file("README.md", "# Tiny")
            .file(".gitattributes", "*.safetensors filter=lfs")
            .file("Tiny-Q4_K_M.gguf", vec![3u8; 64])
            .file("pytorch_model.bin", vec![4u8; 64]),
    );
    let svc = TestHarness::builder().model_source(source).start().await;
    let model =
        dalinar_testkit::flows::download(&svc, REPO, "model-00001-of-00002.safetensors").await;

    let lib: Value = svc.get_json("/api/library").await;
    let m = lib["families"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|f| f["models"].as_array().unwrap())
        .find(|m| m["id"] == model.as_str())
        .unwrap();
    let mut files: Vec<&str> = m["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        files[0], "model-00001-of-00002.safetensors",
        "the first shard still identifies the Model"
    );
    files.sort();
    assert_eq!(
        files,
        [
            "chat_template.jinja",
            "config.json",
            "generation_config.json",
            "merges.txt",
            "model-00001-of-00002.safetensors",
            "model-00002-of-00002.safetensors",
            "model.safetensors.index.json",
            "special_tokens_map.json",
            "tokenizer.json",
            "tokenizer_config.json",
        ]
    );
    let dir =
        std::path::PathBuf::from(lib["root"].as_str().unwrap()).join(m["path"].as_str().unwrap());
    assert_eq!(
        std::fs::read_to_string(dir.join("config.json")).unwrap(),
        "{\"architectures\":[\"Qwen3ForCausalLM\"]}"
    );
    assert_eq!(m["format"], "safetensors");
}
