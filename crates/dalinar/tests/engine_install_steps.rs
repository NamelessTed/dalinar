//! Installing Engine Builds whose source is upstream's own release archive
//! (29): download the pinned tarball (resumable, progress on the `engines`
//! topic), verify its sha256 against the Engine Manifest, and extract it
//! into a Dalinar-owned directory. ADR-0004: Dalinar never compiles, patches
//! or ports an Engine — the archive is upstream's, unmodified.

use std::path::PathBuf;

use dalinar::catalog::ManifestFile;
use dalinar::catalog::manifest::GpuStack;
use dalinar::containers::{GpuDevice, Mount};
use dalinar_testkit::fakes::container_runtime::host_path;
use dalinar_testkit::fakes::devices::{fake_host, r9700};
use dalinar_testkit::fakes::model_source::{FakeModelSource, sha256_hex};
use dalinar_testkit::fakes::tar::tar_gz;
use dalinar_testkit::flows::{
    TINY_FILE, TINY_REPO, create_profile, download, install, start_instance, tiny_source,
    wait_state,
};
use dalinar_testkit::sse::EventStream;
use dalinar_testkit::{FakeContainerRuntime, FakeDeviceProbe, TestHarness};
use serde_json::{Value, json};

const UNSLOTH: &str = "unsloth";
const ROCM: &str = "rocm";
const ROCM_INSTALL: &str = "/api/engines/unsloth/builds/rocm/install";
const ROCM_UPDATE: &str = "/api/engines/unsloth/builds/rocm/update";
const ROCM_ROLLBACK: &str = "/api/engines/unsloth/builds/rocm/rollback";
const ROCM_URL: &str = "https://github.com/unslothai/llama.cpp/releases/download/b12776-mix-ef2df21/app-b12776-mix-ef2df21-linux-x64-rocm-gfx120X.tar.gz";
/// The manifest's pin for the real 578 MB tarball; a test replaces it with
/// the checksum of the tiny archive its fake source serves, so the happy
/// path exercises a matching checksum and the failure path a mismatching
/// one.
const ROCM_SHA256: &str = "401a2df03dcb9924ea92e9a3ae1f9b597542cd87d5f97e65530c33fd51123ca2";
const BASE_IMAGE: &str = "docker.io/library/ubuntu:24.04";
/// The base image by its pinned index digest: what is pulled and run.
const BASE_PINNED: &str = "docker.io/library/ubuntu:24.04@sha256:562111b88caa79c71391c0c4d3c2114a7d5c35915c20561fd893cb1e07929e6b";
const VERSION: &str = "b12776-mix-ef2df21";
const NEW_VERSION: &str = "b999999-newversion";
const EXTRACT_TO: &str = "/opt/unsloth";
const UNSLOTH_TOML: &str = include_str!("../engines/unsloth.toml");

/// The release archive's flat directory: the binary plus the libraries it
/// loads through RUNPATH `$ORIGIN`. The libraries are large and incompressible
/// so the fake source streams the archive in several chunks and progress has
/// something to report.
fn tarball(seed: u64) -> Vec<(String, Vec<u8>)> {
    let filler = |n: usize, salt: u64| {
        let mut out: Vec<u8> = Vec::with_capacity(n);
        let mut x = salt;
        for _ in 0..n {
            x = x.wrapping_mul(1103515203).wrapping_add(12345);
            out.push((x >> 24) as u8);
        }
        out
    };
    vec![
        (
            "llama-server".to_string(),
            b"#!/bin/sh\nexec llama \"$@\"\n".to_vec(),
        ),
        ("libggml-hip.so".to_string(), filler(6000, seed)),
        ("libllama.so".to_string(), filler(4000, seed + 1)),
    ]
}

/// Bytes the unpacked files take on disk.
fn extracted_size(files: &[(String, Vec<u8>)]) -> u64 {
    files.iter().map(|(_, body)| body.len() as u64).sum()
}

/// The bundled Unsloth manifest with the ROCm tarball's pinned sha256
/// replaced by the checksum of the bytes the fake source serves.
fn unsloth_with_sha256(sha: String) -> ManifestFile {
    let edited = UNSLOTH_TOML.replace(ROCM_SHA256, &sha);
    assert_ne!(
        edited, UNSLOTH_TOML,
        "the manifest no longer pins that sha256"
    );
    ManifestFile::new("unsloth.toml", edited)
}

/// The same manifest pinned to `NEW_VERSION`: the version line and both URL
/// segments move with it, and the ROCm tarball's sha256 is the checksum of
/// the archive the fake source serves at the new URL.
fn unsloth_updated(sha: String) -> ManifestFile {
    let edited = UNSLOTH_TOML
        .replace(ROCM_SHA256, &sha)
        .replace(VERSION, NEW_VERSION);
    assert_ne!(
        edited, UNSLOTH_TOML,
        "the manifest no longer pins that sha256"
    );
    ManifestFile::new("unsloth.toml", edited)
}

fn build_of<'a>(list: &'a Value, engine: &str, id: &str) -> &'a Value {
    list["engines"]
        .as_array()
        .expect("engines array")
        .iter()
        .find(|e| e["id"] == engine)
        .and_then(|e| e["builds"].as_array()?.iter().find(|b| b["id"] == id))
        .unwrap_or_else(|| panic!("no Build {engine}/{id} in {list:#}"))
}

/// Read the `engines` topic until the Build matches `pred`; returns the
/// whole list at that point.
async fn wait_for_build(
    events: &mut EventStream,
    engine: &str,
    build_id: &str,
    pred: impl Fn(&Value) -> bool,
) -> Value {
    loop {
        let list = events.next_of("engines").await;
        if pred(build_of(&list, engine, build_id)) {
            return list;
        }
    }
}

fn state_is(state: &'static str) -> impl Fn(&Value) -> bool {
    move |b| b["install"]["state"] == state
}

/// Where a tarball Build's unpacked files live (29): Dalinar's own directory,
/// under the install records'.
fn extract_dir(svc: &TestHarness, version: &str) -> PathBuf {
    svc.data_dir()
        .join("installer/archives")
        .join(UNSLOTH)
        .join(ROCM)
        .join(version)
}

#[tokio::test]
async fn installing_a_tarball_build_downloads_verifies_and_extracts_it() {
    let files = tarball(7);
    let bytes = tar_gz(files.clone());
    let sha = sha256_hex(&bytes);
    let size = bytes.len() as u64;
    let extracted = extracted_size(&files);
    let source = FakeModelSource::new().with_url(ROCM_URL, bytes);
    // Several chunks, with a small pause between them, so progress has
    // time to be reported while the archive is still coming down.
    source.throttle(std::time::Duration::from_millis(30));
    let rt = FakeContainerRuntime::new();
    let svc = TestHarness::builder()
        .engine_manifest(unsloth_with_sha256(sha))
        .model_source(source.clone())
        .container_runtime(rt.clone())
        .start()
        .await;
    let mut events = svc.events().await;

    let resp = svc.post(ROCM_INSTALL, &json!({})).await;
    assert_eq!(resp.status(), 202);

    // Progress on the `engines` topic while the archive comes down: the
    // base image and the release archive are two separate transfers, so
    // the counter restarts at the archive's own size.
    let list = wait_for_build(&mut events, UNSLOTH, ROCM, |b| {
        b["install"]["progress"]["message"]
            .as_str()
            .unwrap_or("")
            .contains(ROCM_URL)
    })
    .await;
    let progress = build_of(&list, UNSLOTH, ROCM)["install"]["progress"].clone();
    assert_eq!(progress["step"], "pulling", "{progress:#}");
    assert_eq!(progress["total_bytes"], size, "{progress:#}");
    assert!(
        progress["downloaded_bytes"].as_u64().unwrap() < size,
        "{progress:#}"
    );

    let list = wait_for_build(&mut events, UNSLOTH, ROCM, state_is("installed")).await;
    let rocm = build_of(&list, UNSLOTH, ROCM);
    assert_eq!(rocm["install"]["version"], VERSION);
    assert_eq!(
        rocm["install"]["progress"],
        Value::Null,
        "the install is over"
    );
    assert_eq!(
        rt.pulls(),
        [BASE_PINNED],
        "the base image is pulled; nothing is built"
    );
    let downloads = source.downloads();
    assert_eq!(downloads.len(), 1, "{downloads:#?}");
    assert_eq!(downloads[0].path, ROCM_URL);
    assert_eq!(
        downloads[0].offset, 0,
        "one transfer of the manifest's URL, from byte 0"
    );

    // Extracted into Dalinar's own directory, per version, files intact.
    let dir = extract_dir(&svc, VERSION);
    assert!(dir.is_dir(), "nothing extracted under {dir:?}");
    for (name, body) in files.clone() {
        let path = dir.join(&name);
        assert_eq!(
            std::fs::read(&path).unwrap_or_default(),
            body,
            "extracted {name} differs"
        );
    }
    let mut paths: Vec<PathBuf> = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .collect();
    paths.sort();
    let mut expected: Vec<PathBuf> = ["llama-server", "libggml-hip.so", "libllama.so"]
        .map(|n| dir.join(n))
        .to_vec();
    expected.sort();
    assert_eq!(
        paths, expected,
        "the extracted directory holds exactly the archive's files"
    );
    let staged = dir
        .parent()
        .expect("archive dir has a parent")
        .join(format!("{VERSION}.tar.gz.part"));
    assert!(!staged.exists(), "a staged archive was left behind");

    // Disk space counts both the base image and the extracted files.
    let image = rt.published(BASE_IMAGE).unwrap().size_bytes;
    assert_eq!(rocm["install"]["disk_bytes"], image + extracted);
}

#[tokio::test]
async fn a_wrong_checksum_fails_cleanly_and_leaves_nothing_behind() {
    // The fake source serves a tiny archive where the bundled manifest pins
    // the real 578 MB tarball's sha256: the checksum cannot match.
    let bytes = tar_gz(tarball(7));
    let sha = sha256_hex(&bytes);
    let source = FakeModelSource::new().with_url(ROCM_URL, bytes);
    let rt = FakeContainerRuntime::new();
    let svc = TestHarness::builder()
        .model_source(source.clone())
        .container_runtime(rt.clone())
        .start()
        .await;
    let mut events = svc.events().await;

    svc.post_json::<Value>(ROCM_INSTALL, &json!({})).await;
    let list = wait_for_build(&mut events, UNSLOTH, ROCM, |b| {
        b["install"]["error"].is_object()
    })
    .await;
    let rocm = build_of(&list, UNSLOTH, ROCM);
    assert_eq!(rocm["install"]["state"], "not_installed");
    assert_eq!(rocm["installed"], false);
    assert_eq!(rocm["install"]["error"]["code"], "checksum_mismatch");
    assert!(
        rocm["install"]["error"]["message"]
            .as_str()
            .unwrap()
            .contains("nothing was installed"),
        "{rocm:#}"
    );

    // Nothing left on disk: no extracted directory, no staged archive.
    let archives = svc.data_dir().join("installer/archives");
    assert!(!archives.exists(), "the failed install left {archives:?}");
    assert!(rt.local_images().is_empty(), "{:?}", rt.local_images());

    // The reason clears when the archive finally matches.
    let svc = TestHarness::builder()
        .model_source(source.clone())
        .container_runtime(rt.clone())
        .engine_manifest(unsloth_with_sha256(sha))
        .start()
        .await;
    let mut events = svc.events().await;
    svc.post_json::<Value>(ROCM_INSTALL, &json!({})).await;
    let list = wait_for_build(&mut events, UNSLOTH, ROCM, state_is("installed")).await;
    assert_eq!(
        build_of(&list, UNSLOTH, ROCM)["install"]["error"],
        Value::Null
    );
}

#[tokio::test]
async fn an_instance_runs_in_the_base_image_with_the_extracted_dir_read_only() {
    let files = tarball(7);
    let bytes = tar_gz(files.clone());
    let sha = sha256_hex(&bytes);
    let source = tiny_source().with_url(ROCM_URL, bytes);
    let rt = FakeContainerRuntime::new();
    let probe = FakeDeviceProbe::new(fake_host(vec![r9700(0)]));
    let svc = TestHarness::builder()
        .engine_manifest(unsloth_with_sha256(sha))
        .model_source(source)
        .container_runtime(rt.clone())
        .device_probe(probe)
        .start()
        .await;
    install(&svc, UNSLOTH, ROCM).await;
    let model = download(&svc, TINY_REPO, TINY_FILE).await;
    let profile = create_profile(
        &svc,
        json!({
            "name": "inkling@unsloth",
            "engine_id": UNSLOTH,
            "build_id": ROCM,
            "model_id": model,
            "devices": ["0000:03:00.0"],
            "context_length": 4096,
        }),
    )
    .await;
    let mut events = svc.events().await;
    let instance = start_instance(&svc, profile["id"].as_str().unwrap()).await;
    let id = instance["id"].as_str().unwrap().to_owned();
    let ready = wait_state(&mut events, &id, "ready").await;
    assert_eq!(ready["build_version"], VERSION);

    let all = rt.running_containers();
    assert_eq!(all.len(), 1, "{all:#?}");
    let spec = all[0].spec.clone();
    // The Build's declared generic base image, not an Engine image.
    assert_eq!(spec.image, BASE_PINNED);
    assert_eq!(spec.gpu.stack, Some(GpuStack::Rocm));
    assert_eq!(
        spec.gpu.devices,
        vec![GpuDevice {
            id: "0000:03:00.0".into(),
            render_node: PathBuf::from("/dev/dri/renderD128"),
            render_minor: Some(128),
            unique_id: None,
        }]
    );

    // The Model Library mounts read-only, exactly as for an image Build.
    let library: Value = svc.get_json("/api/library").await;
    assert!(
        spec.mounts.contains(&Mount {
            host_path: PathBuf::from(library["root"].as_str().unwrap()),
            container_path: "/models".into(),
            read_only: true,
        }),
        "{0:#?}",
        spec.mounts
    );
    // The extracted directory mounts read-only where the manifest says the
    // Engine's files belong.
    let archive = spec.mounts.iter().find(|m| m.container_path == EXTRACT_TO);
    let archive = archive.expect("no mount at {EXTRACT_TO}: {spec.mounts:#?}");
    assert!(
        archive.read_only,
        "the Engine's own files must not be writable"
    );
    assert_eq!(archive.host_path, extract_dir(&svc, VERSION));

    // The manifest's entrypoint resolves inside the container through that
    // mount, onto a file that really is on the Host.
    let entry = format!("{EXTRACT_TO}/llama-server");
    assert_eq!(spec.entrypoint, Some(vec![entry.clone()]));
    let inside = host_path(&spec, &entry);
    let inside = inside.expect("the entrypoint is not behind a mount");
    assert!(inside.is_file(), "{inside:?} is not a file");
    assert_eq!(inside, extract_dir(&svc, VERSION).join("llama-server"));
    // The launch command is rendered from the manifest, as for image Builds.
    assert!(
        spec.args.iter().any(|a| a == "--model"),
        "{0:#?}",
        spec.args
    );
    assert!(
        spec.args.iter().any(|a| a.starts_with("/models/")),
        "{0:#?}",
        spec.args
    );
}

#[tokio::test]
async fn uninstalling_removes_the_extracted_files_and_reports_the_space_freed() {
    let files = tarball(7);
    let bytes = tar_gz(files.clone());
    let sha = sha256_hex(&bytes);
    let source = FakeModelSource::new().with_url(ROCM_URL, bytes);
    let rt = FakeContainerRuntime::new();
    let svc = TestHarness::builder()
        .engine_manifest(unsloth_with_sha256(sha))
        .model_source(source)
        .container_runtime(rt.clone())
        .start()
        .await;
    let mut events = svc.events().await;
    svc.post_json::<Value>(ROCM_INSTALL, &json!({})).await;
    wait_for_build(&mut events, UNSLOTH, ROCM, state_is("installed")).await;
    let dir = extract_dir(&svc, VERSION);
    assert!(dir.is_dir(), "nothing extracted under {dir:?}");
    let image = rt.published(BASE_IMAGE).unwrap().size_bytes;

    let resp = svc.delete(ROCM_INSTALL).await;
    assert_eq!(resp.status(), 200);
    let reply: Value = resp.json().await.unwrap();
    assert_eq!(reply["freed_bytes"], image + extracted_size(&files.clone()));
    assert!(!dir.exists(), "the extracted files are still under {dir:?}");
    assert!(!svc.data_dir().join("installer/archives").exists());
    assert!(rt.local_images().is_empty());

    let list: Value = svc.get_json("/api/engines").await;
    let rocm = build_of(&list, UNSLOTH, ROCM);
    assert_eq!(rocm["install"]["state"], "not_installed");
    assert_eq!(rocm["install"]["disk_bytes"], Value::Null);
}

#[tokio::test]
async fn a_tarball_build_updates_and_rolls_back_like_an_image_build() {
    let dir = tempfile::TempDir::new().unwrap();
    let old_files = tarball(7);
    let new_files = tarball(11);
    let old_bytes = tar_gz(old_files.clone());
    let new_bytes = tar_gz(new_files.clone());
    let new_url = ROCM_URL.replace(VERSION, NEW_VERSION);
    let source = FakeModelSource::new()
        .with_url(ROCM_URL, old_bytes.clone())
        .with_url(&new_url, new_bytes.clone());
    let rt = FakeContainerRuntime::new();
    let start = |manifest: ManifestFile| {
        TestHarness::builder()
            .engine_manifest(manifest)
            .model_source(source.clone())
            .container_runtime(rt.clone())
            .data_dir(dir.path())
            .start()
    };
    let svc = start(unsloth_with_sha256(sha256_hex(&old_bytes))).await;
    install(&svc, UNSLOTH, ROCM).await;
    svc.stop().await;

    // The Catalog now pins a new version of the same Build.
    let svc = start(unsloth_updated(sha256_hex(&new_bytes))).await;
    let engines = svc.get_json::<Value>("/api/engines").await;
    let rocm = build_of(&engines, UNSLOTH, ROCM);
    assert_eq!(rocm["install"]["update_available"], json!(true));
    assert_eq!(rocm["install"]["available_version"], json!(NEW_VERSION));

    // One click installs the new archive and keeps the old one for rollback.
    svc.post_json::<Value>(ROCM_UPDATE, &json!({})).await;
    let engines = wait_installed(&svc).await;
    let rocm = build_of(&engines, UNSLOTH, ROCM);
    assert_eq!(rocm["install"]["version"], json!(NEW_VERSION));
    assert_eq!(rocm["install"]["previous_version"], json!(VERSION));
    assert_eq!(rocm["install"]["versions"].as_array().unwrap().len(), 2);
    assert!(
        extract_dir(&svc, VERSION).is_dir(),
        "the kept version's files are gone"
    );
    assert!(
        extract_dir(&svc, NEW_VERSION).is_dir(),
        "the new version's files are gone"
    );

    // One click rolls back: the kept version is the one Instances launch
    // from again, and both archives stay on disk.
    let reply = svc.post_json::<Value>(ROCM_ROLLBACK, &json!({})).await;
    assert_eq!(reply["install"]["state"], json!("installed"));
    assert_eq!(reply["install"]["version"], json!(VERSION));
    let engines = svc.get_json::<Value>("/api/engines").await;
    let rocm = build_of(&engines, UNSLOTH, ROCM);
    assert_eq!(rocm["install"]["version"], json!(VERSION));
    assert_eq!(rocm["install"]["previous_version"], json!(NEW_VERSION));
    assert_eq!(
        rocm["install"]["update_available"],
        json!(true),
        "the Catalog still pins the new one"
    );
    assert!(extract_dir(&svc, VERSION).is_dir());
    assert!(extract_dir(&svc, NEW_VERSION).is_dir());

    // Uninstalling removes every version's files and counts them all as
    // freed space (the base image is shared, so it is freed once).
    let resp = svc.delete(ROCM_INSTALL).await;
    assert_eq!(resp.status(), 200);
    let reply: Value = resp.json().await.unwrap();
    let image = rt.published(BASE_IMAGE).unwrap().size_bytes;
    assert_eq!(
        reply["freed_bytes"],
        image + extracted_size(&old_files.clone()) + extracted_size(&new_files.clone())
    );
    assert!(!extract_dir(&svc, VERSION).exists());
    assert!(!extract_dir(&svc, NEW_VERSION).exists());
}

/// Poll `GET /api/engines` until the Build is `installed` again; returns the
/// list. (Same shape as the ticket-15 update tests.)
async fn wait_installed(svc: &TestHarness) -> Value {
    let mut engines = Value::Null;
    for _ in 0..200 {
        engines = svc.get_json::<Value>("/api/engines").await;
        if build_of(&engines, UNSLOTH, ROCM)["install"]["state"] == json!("installed") {
            return engines;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("the update never finished: {engines}");
}
