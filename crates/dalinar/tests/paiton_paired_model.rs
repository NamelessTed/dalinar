//! Paiton (ticket 03): the recommended 3-bit Paired Model downloads with one
//! click from the Engine's Model list. Every file is verified against the
//! repository's `SHA256SUMS`, an interrupted download resumes from the bytes
//! on disk, and the Model lands under the Qwen3.8 Flash Next Family.
//!
//! The repository is a stand-in with the real layout (nested folders, nested
//! `SHA256SUMS` files, `./`-prefixed checksum lines). The real 116 GB is never
//! fetched by these tests.

use dalinar_testkit::fakes::model_source::sha256_hex;
use dalinar_testkit::sse::EventStream;
use dalinar_testkit::{FakeModelSource, FakeRepo, TestHarness};
use serde_json::{Value, json};

const REPO: &str = "EliovpAI/Qwen3.8-Flash-Next-W3A8-Paiton-RDNA4";
const PINNED: &str = "a100b3aee53b2cf2c9636650387936aab22dd5d7";
const PAIRED: &str = "qwen3.8-flash-next-w3a8-paiton";
const FAMILY: &str = "Qwen/Qwen3.8-Flash-Next";

/// Stand-in content for a repo path: `size` bytes derived from the name.
fn content(path: &str, size: usize) -> Vec<u8> {
    path.bytes().cycle().take(size).collect()
}

/// The stand-in repo's files, in the real layout.
fn stand_in_files() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        (".gitattributes", content(".gitattributes", 120)),
        ("README.md", content("README.md", 300)),
        ("config.json", content("config.json", 200)),
        ("layers/L00.safetensors", content("layers/L00", 5000)),
        ("layers/L01.safetensors", content("layers/L01", 5000)),
        ("layers/L02.safetensors", content("layers/L02", 5000)),
        (
            "common/ple-e4m3/shard_000.safetensors",
            content("ple0", 3000),
        ),
        (
            "common/ple-e4m3/shard_001.safetensors",
            content("ple1", 3000),
        ),
        ("mtp/draft.safetensors", content("mtp/draft", 2000)),
        ("mtp/mtp-manifest.json", content("mtp-manifest", 150)),
    ]
}

/// The root `SHA256SUMS` the publisher would list: every file except the
/// checksum files themselves and `.gitattributes` / `README.md`, as `sha  ./path`.
fn root_sums(files: &[(&str, Vec<u8>)]) -> String {
    files
        .iter()
        .filter(|(p, _)| !matches!(*p, ".gitattributes" | "README.md"))
        .map(|(p, c)| format!("{}  ./{p}\n", sha256_hex(c)))
        .collect()
}

/// The stand-in repo at the pinned revision. `sums_override` replaces one
/// checksum line's hash, to publish a wrong checksum for `path`.
fn paiton_source(wrong_sum_for: Option<&str>) -> FakeModelSource {
    let files = stand_in_files();
    let mut sums = root_sums(&files);
    if let Some(path) = wrong_sum_for {
        let good = sha256_hex(&files.iter().find(|(p, _)| *p == path).unwrap().1);
        let bad = format!("0{}", &good[1..]);
        sums = sums.replace(&good, &bad);
    }
    repo_with_sums(files, sums, PINNED)
}

/// The stand-in repo with `sums` as its root `SHA256SUMS`, at `revision`.
fn repo_with_sums(
    files: Vec<(&'static str, Vec<u8>)>,
    sums: String,
    revision: &str,
) -> FakeModelSource {
    let mut repo = FakeRepo::new(REPO);
    repo.revision = revision.into();
    repo.tags = vec!["paiton".into(), "safetensors".into()];
    for (path, bytes) in files {
        repo = repo.file(path, bytes);
    }
    repo = repo
        .file("SHA256SUMS", sums)
        .file("mtp/SHA256SUMS", "e3b0c442  ./mtp/draft.safetensors\n");
    FakeModelSource::new().with(repo)
}

/// `POST /api/downloads` for the Paiton Paired Model; returns the response.
async fn post_paiton(svc: &TestHarness) -> (u16, Value) {
    let resp = svc
        .post(
            "/api/downloads",
            &json!({ "engine_id": "paiton-flashnext", "paired_model_id": PAIRED }),
        )
        .await;
    let status = resp.status().as_u16();
    (status, resp.json().await.unwrap())
}

#[tokio::test]
async fn a_pinned_revision_the_source_has_never_had_is_refused() {
    // The fake's only stored revision for this repo ("0"*40) is not the
    // manifest's pinned commit, and the fake has no entry at that pinned
    // revision either (unlike the real world, where an old-but-still-real
    // HF commit stays fetchable even after the repo's own `main` moves on
    // — see the success case below). This is "the source genuinely never
    // had this commit", a distinct, still-real failure from a repo simply
    // moving forward.
    let source = repo_with_sums(
        stand_in_files(),
        root_sums(&stand_in_files()),
        "0".repeat(40).as_str(),
    );
    let svc = TestHarness::builder()
        .model_source(source.clone())
        .start()
        .await;
    let (status, body) = post_paiton(&svc).await;
    assert_eq!(status, 404, "{body:#}");
    assert_eq!(body["error"]["code"], "not_found_at_source", "{body:#}");
    assert!(source.downloads().is_empty(), "{:?}", source.downloads());
}

#[tokio::test]
async fn a_pinned_revision_older_than_the_sources_current_latest_still_downloads() {
    // The real-world bug this guards: a repo's `main` moves forward after a
    // manifest pins an exact commit (happened for real with
    // thinkingmachines/Inkling-2-Mini, 2026-12-02) — the pinned commit is
    // still a real, fetchable revision at the source, and Dalinar must keep
    // fetching it directly (repo_at) rather than refusing just because it
    // isn't the source's current latest.
    let files = stand_in_files();
    let sums = root_sums(&files);
    let mut newer_latest = FakeRepo::new(REPO);
    newer_latest.revision = "1".repeat(40);
    newer_latest.tags = vec!["paiton".into(), "safetensors".into()];
    let source = repo_with_sums(files, sums, PINNED).with(newer_latest);
    let svc = TestHarness::builder()
        .model_source(source.clone())
        .start()
        .await;
    let result = download_paiton(&svc).await;
    assert_eq!(result["state"], "completed", "{result:#}");
}

#[tokio::test]
async fn a_malformed_or_duplicate_checksums_line_refuses_the_whole_download() {
    let files = stand_in_files();
    let good = root_sums(&files);
    let not_a_hash = format!("{good}not-a-sha256  ./layers/L00.safetensors\n");
    let duplicate = format!("{good}{good}");
    for sums in [not_a_hash, duplicate] {
        let svc = TestHarness::builder()
            .model_source(repo_with_sums(stand_in_files(), sums, PINNED))
            .start()
            .await;
        let (status, body) = post_paiton(&svc).await;
        assert_eq!(status, 422, "{body:#}");
        assert_eq!(body["error"]["code"], "checksum_mismatch", "{body:#}");
    }
}

/// `POST /api/downloads` for the Paiton Paired Model and wait for it to end.
async fn download_paiton(svc: &TestHarness) -> Value {
    let mut events = svc.events().await;
    let resp = svc
        .post(
            "/api/downloads",
            &json!({ "engine_id": "paiton-flashnext", "paired_model_id": PAIRED }),
        )
        .await;
    let status = resp.status().as_u16();
    let started: Value = resp.json().await.unwrap();
    assert_eq!(status, 202, "{started:#}");
    let id = started["id"].as_str().unwrap().to_owned();
    wait_for_end(&mut events, &id).await
}

async fn wait_for_end(events: &mut EventStream, id: &str) -> Value {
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
async fn the_engine_lists_the_pinned_3bit_paired_model() {
    let svc = TestHarness::start().await;
    let engine: Value = svc.get_json("/api/engines/paiton-flashnext").await;
    let pm = engine["paired_models"]
        .as_array()
        .expect("paired_models")
        .iter()
        .find(|p| p["id"] == PAIRED)
        .unwrap_or_else(|| panic!("no paired model in {engine:#}"));
    assert_eq!(pm["family"], FAMILY, "{pm:#}");
    assert_eq!(pm["architecture"], "qwen4exp", "{pm:#}");
    assert_eq!(pm["format"], "safetensors", "{pm:#}");
    assert_eq!(pm["source"]["kind"], "huggingface", "{pm:#}");
    assert_eq!(pm["source"]["repo"], REPO, "{pm:#}");
    assert_eq!(pm["source"]["revision"], PINNED, "{pm:#}");
    assert_eq!(pm["source"]["path"], "", "whole repository: {pm:#}");
}

#[tokio::test]
async fn one_click_downloads_every_file_verified_into_the_flash_next_family() {
    let source = paiton_source(None);
    let svc = TestHarness::builder()
        .model_source(source.clone())
        .start()
        .await;
    let d = download_paiton(&svc).await;
    assert_eq!(d["state"], "completed", "{d:#}");

    let model = library_model(&svc, d["model_id"].as_str().unwrap()).await;
    assert_eq!(model["family_id"], FAMILY, "{model:#}");
    assert_eq!(model["architecture"], "qwen4exp", "{model:#}");
    assert_eq!(model["format"], "safetensors", "{model:#}");
    assert_eq!(model["verified"], true, "{model:#}");
    assert_eq!(model["provenance"]["repo_id"], REPO);
    assert_eq!(model["provenance"]["revision"], PINNED);

    // Every repo file, in its folder, except the hidden `.gitattributes`.
    let mut names: Vec<String> = model["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["name"].as_str().unwrap().to_owned())
        .collect();
    names.sort();
    let mut expected: Vec<String> = stand_in_files()
        .iter()
        .map(|(p, _)| p.to_string())
        .filter(|p| !p.starts_with('.'))
        .chain(["SHA256SUMS".to_string(), "mtp/SHA256SUMS".to_string()])
        .collect();
    expected.sort();
    assert_eq!(names, expected);

    // Each file was fetched from the pinned revision with no token. The root
    // SHA256SUMS is read once to verify the rest, then fetched with them.
    let calls = source.downloads();
    let mut fetched: Vec<&str> = calls.iter().map(|c| c.path.as_str()).collect();
    fetched.sort();
    fetched.dedup();
    assert_eq!(
        fetched,
        expected.iter().map(String::as_str).collect::<Vec<_>>()
    );
    assert!(calls.iter().all(|c| c.revision == PINNED && c.offset == 0));
    assert!(calls.iter().all(|c| c.token.is_none()));
}

#[tokio::test]
async fn a_file_that_fails_its_published_checksum_fails_the_download_and_stays_out() {
    let source = paiton_source(None);
    source.corrupt(REPO, "layers/L01.safetensors");
    let svc = TestHarness::builder().model_source(source).start().await;
    let d = download_paiton(&svc).await;
    assert_eq!(d["state"], "failed", "{d:#}");
    assert_eq!(d["error"]["code"], "checksum_mismatch", "{d:#}");
    assert!(
        d["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("layers/L01.safetensors")),
        "{d:#}"
    );
    let lib: Value = svc.get_json("/api/library").await;
    assert_eq!(lib["model_count"], 0, "{lib:#}");
    let left = files_starting_with(svc.data_dir(), "L01.safetensors");
    assert!(
        left.is_empty(),
        "the failed file's bytes were kept: {left:?}"
    );
}

/// Every file under `dir` whose name starts with `prefix` (final or `.part`).
fn files_starting_with(dir: &std::path::Path, prefix: &str) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return found;
    };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            found.extend(files_starting_with(&p, prefix));
        } else if p
            .file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with(prefix))
        {
            found.push(p);
        }
    }
    found
}

#[tokio::test]
async fn a_checksum_line_that_disagrees_with_the_listing_refuses_the_download() {
    let source = paiton_source(Some("layers/L02.safetensors"));
    let svc = TestHarness::builder()
        .model_source(source.clone())
        .start()
        .await;
    let resp = svc
        .post(
            "/api/downloads",
            &json!({ "engine_id": "paiton-flashnext", "paired_model_id": PAIRED }),
        )
        .await;
    assert_eq!(resp.status().as_u16(), 422);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["code"], "checksum_mismatch", "{body:#}");
    assert!(
        body["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("SHA256SUMS")),
        "{body:#}"
    );
    assert!(
        source.downloads().iter().all(|c| c.path == "SHA256SUMS"),
        "only the checksums were read: {:?}",
        source.downloads()
    );
}

#[tokio::test]
async fn an_interrupted_download_resumes_from_the_bytes_on_disk() {
    let source = paiton_source(None);
    source.interrupt(REPO, "layers/L00.safetensors", 2000);
    let svc = TestHarness::builder()
        .model_source(source.clone())
        .start()
        .await;
    let d = download_paiton(&svc).await;
    assert_eq!(d["state"], "completed", "{d:#}");

    let calls: Vec<_> = source
        .downloads()
        .into_iter()
        .filter(|c| c.path == "layers/L00.safetensors")
        .collect();
    assert_eq!(calls.len(), 2, "one drop, one resume: {calls:?}");
    assert_eq!(calls[0].offset, 0);
    assert_eq!(calls[1].offset, 2000);
}
