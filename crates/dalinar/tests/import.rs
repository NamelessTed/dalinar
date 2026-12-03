//! Import existing Models: point Dalinar at a folder, it detects each
//! Model's format, architecture and quantization from its contents and
//! guesses the Model Family; importing always copies into the Library,
//! detects duplicates, and deletes originals only when asked and only
//! after a verified copy.

use std::fs;
use std::path::Path;

use dalinar_testkit::TestHarness;
use dalinar_testkit::fakes::gguf::{gguf, rad_container};
use serde_json::{Value, json};

async fn scan(svc: &TestHarness, path: &Path) -> (u16, Value) {
    let resp = svc.post("/api/import/scan", &json!({ "path": path })).await;
    let status = resp.status().as_u16();
    let body = resp.json::<Value>().await.unwrap();
    (status, body)
}

/// `scan` returns the single found Model.
fn only_model(scan: &Value) -> &Value {
    let models = scan["models"].as_array().unwrap();
    assert_eq!(models.len(), 1, "{scan:#}");
    &models[0]
}

#[tokio::test]
async fn scan_finds_model_files_with_detected_metadata_and_a_family_guess() {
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
    fs::write(folder.path().join("notes.txt"), b"not a model").unwrap();

    let (status, body) = scan(&svc, folder.path()).await;
    assert_eq!(status, 200, "{body:#}");
    assert_eq!(body["root"], folder.path().to_str().unwrap());

    let m = only_model(&body);
    assert_eq!(m["files"], json!([model]));
    assert_eq!(m["format"], "gguf");
    // Architecture and quantization come from the GGUF header, not the name.
    assert_eq!(m["architecture"], "qwen3");
    assert_eq!(m["quantization"], "Q4_K_M");
    assert_eq!(m["name"], "Qwen3.6-27B-Q4_K_M");
    assert_eq!(m["size_bytes"], fs::metadata(&model).unwrap().len());
    // The Family is guessed from the metadata and the file name; a made-up
    // org means the guess is unconfirmed.
    assert_eq!(m["family"]["name"], "Qwen3.6-27B");
    assert_eq!(m["family"]["id"], "local/Qwen3.6-27B");
    assert_eq!(m["family"]["needs_confirmation"], true);
}

/// Radiance's `.rad` container (50): `scan` reads the header the way it reads
/// a GGUF header — `library/radfile.rs`, so the *file* states the
/// architecture — and the imported Library record carries it. A container
/// whose header Dalinar cannot read (here: a truncated file) is still a
/// Model, with no architecture: an honest unknown, never a guess from the
/// name or from a sibling Model.
#[tokio::test]
async fn scan_and_import_read_a_rad_container_header() {
    let svc = TestHarness::start().await;
    let folder = tempfile::tempdir().unwrap();
    let model = folder.path().join("qwen3.8-next-flash-iqr-v4.rad");
    fs::write(&model, rad_container("qwen4exp")).unwrap();
    // Cut off inside the fixed header: no `arch_id` can be read.
    let broken = folder.path().join("half-a-container.rad");
    let truncated = rad_container("qwen4exp");
    fs::write(&broken, &truncated[..40]).unwrap();

    let (status, body) = scan(&svc, folder.path()).await;
    assert_eq!(status, 200, "{body:#}");
    let models = body["models"].as_array().unwrap();
    assert_eq!(models.len(), 2, "{body:#}");
    let m = models
        .iter()
        .find(|m| m["name"] == "qwen3.8-next-flash-iqr-v4")
        .unwrap_or_else(|| panic!("{body:#}"));
    assert_eq!(m["format"], "rad", "{m:#}");
    assert_eq!(m["architecture"], "qwen4exp", "{m:#}");
    assert_eq!(m["files"], json!([model]));
    let half = models
        .iter()
        .find(|m| m["name"] == "half-a-container")
        .unwrap_or_else(|| panic!("{body:#}"));
    assert!(
        half["architecture"].is_null(),
        "an unreadable header: {half:#}"
    );

    // Import both as unverified: the architecture goes into the Library
    // record from the file, and stays absent for the unreadable one.
    let (status, done) = import(
        &svc,
        &json!({
            "models": [{
                "files": m["files"], "name": m["name"], "unverified": true,
            }, {
                "files": half["files"], "name": half["name"], "unverified": true,
            }],
        }),
    )
    .await;
    assert_eq!(status, 200, "{done:#}");
    let lib = library(&svc).await;
    assert_eq!(lib["model_count"], 2);
    let mut records: Vec<Value> = Vec::new();
    for fam in lib["families"].as_array().unwrap() {
        for m in fam["models"].as_array().unwrap() {
            records.push(m.clone());
        }
    }
    let good = records
        .iter()
        .find(|r| r["name"] == "qwen3.8-next-flash-iqr-v4")
        .cloned()
        .unwrap_or_else(|| panic!("{lib:#}"));
    assert_eq!(good["format"], "rad", "{good:#}");
    assert_eq!(good["architecture"], "qwen4exp", "{good:#}");
    let unknown = records
        .iter()
        .find(|r| r["name"] == "half-a-container")
        .cloned()
        .unwrap_or_else(|| panic!("{lib:#}"));
    assert_eq!(unknown["format"], "rad", "{unknown:#}");
    assert!(unknown["architecture"].is_null(), "{unknown:#}");
}

#[tokio::test]
async fn scan_of_a_missing_or_relative_path_is_a_400() {
    let svc = TestHarness::start().await;
    let (status, body) = scan(&svc, Path::new("/nonexistent/dalinar-folder")).await;
    assert_eq!(status, 400, "{body:#}");
    assert_eq!(body["error"]["code"], "invalid_scan_path");
    let (status, body) = scan(&svc, Path::new("relative")).await;
    assert_eq!(status, 400, "{body:#}");
    assert_eq!(body["error"]["code"], "invalid_scan_path");
}

#[tokio::test]
async fn scan_groups_shards_and_skips_sidecars_hidden_entries_and_non_models() {
    let svc = TestHarness::start().await;
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path();
    // A sharded Model: both shards are GGUF containers, but only the first
    // carries the metadata.
    let shard1 = root.join("DeepSeek-R1-00001-of-00002.gguf");
    let shard2 = root.join("DeepSeek-R1-00002-of-00002.gguf");
    fs::write(
        &shard1,
        gguf("deepseek2").file_type(15).filler(6_000).bytes(),
    )
    .unwrap();
    fs::write(
        &shard2,
        gguf("deepseek2").file_type(15).filler(7_000).bytes(),
    )
    .unwrap();
    // Sidecars are not Models of their own.
    let sidecar = root.join("mmproj-model-f16.gguf");
    fs::write(&sidecar, gguf("clip").filler(500).bytes()).unwrap();
    let draft = root.join("mtp-draft.gguf");
    fs::write(&draft, gguf("qwen3moe").filler(500).bytes()).unwrap();
    // Hidden entries, non-GGUF files and .gguf files that are not GGUF.
    fs::write(root.join(".hidden.gguf"), gguf("qwen3").bytes()).unwrap();
    fs::write(root.join("readme.md"), b"docs").unwrap();
    fs::write(root.join("corrupt.gguf"), b"not a gguf container").unwrap();
    // A nested folder is part of the chosen folder.
    fs::create_dir(root.join("nested")).unwrap();
    let nested = root.join("nested/Llama-3-8B-Q4_K_M.gguf");
    fs::write(&nested, gguf("llama").file_type(15).filler(4_000).bytes()).unwrap();

    let (status, body) = scan(&svc, root).await;
    assert_eq!(status, 200, "{body:#}");
    let models = body["models"].as_array().unwrap();
    assert_eq!(models.len(), 2, "{body:#}");

    let deepseek = models
        .iter()
        .find(|m| m["name"] == "DeepSeek-R1")
        .expect("sharded model");
    assert_eq!(deepseek["files"], json!([shard1, shard2]));
    assert_eq!(
        deepseek["size_bytes"],
        fs::metadata(&shard1).unwrap().len() + fs::metadata(&shard2).unwrap().len()
    );
    assert_eq!(deepseek["architecture"], "deepseek2");
    assert_eq!(deepseek["quantization"], "Q4_K_M");

    let llama = models
        .iter()
        .find(|m| m["name"] == "Llama-3-8B-Q4_K_M")
        .unwrap();
    assert_eq!(llama["files"], json!([nested]));
    assert_eq!(llama["family"]["id"], "local/Llama-3-8B");
}

/// STD-12: a sidecar is known by its GGUF header first (`general.type`
/// `mmproj` / `imatrix`, or a `clip` vision encoder), so another Engine's
/// projector is skipped whatever its file is called; llama.cpp's names
/// stay a fallback.
#[tokio::test]
async fn scan_skips_sidecars_by_their_header_whatever_their_name() {
    let svc = TestHarness::start().await;
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path();
    fs::write(
        root.join("vision-encoder-f16.gguf"),
        gguf("clip")
            .str("general.type", "mmproj")
            .filler(500)
            .bytes(),
    )
    .unwrap();
    fs::write(
        root.join("Qwen3-8B.importance.gguf"),
        gguf("qwen3")
            .str("general.type", "imatrix")
            .filler(500)
            .bytes(),
    )
    .unwrap();
    fs::write(
        root.join("Qwen3-8B-Q4_K_M.gguf"),
        gguf("qwen3")
            .str("general.type", "model")
            .file_type(15)
            .filler(4_000)
            .bytes(),
    )
    .unwrap();
    let (status, body) = scan(&svc, root).await;
    assert_eq!(status, 200, "{body:#}");
    let names: Vec<&str> = body["models"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Qwen3-8B-Q4_K_M"], "{body:#}");
}

/// `(status, body)`: a refusal, or 200 and the finished import (a failed
/// one answers 500 with its error, as the import itself failed).
async fn import(svc: &TestHarness, body: &Value) -> (u16, Value) {
    let (status, job) = dalinar_testkit::flows::import_and_wait(svc, body).await;
    if status == 200 && job["state"] == "failed" {
        return (
            500,
            json!({ "error": job["error"], "imported": job["imported"] }),
        );
    }
    (status, job)
}

async fn library(svc: &TestHarness) -> Value {
    svc.get("/api/library").await.json::<Value>().await.unwrap()
}

/// Find a Library family view by id.
fn family<'a>(lib: &'a Value, id: &str) -> &'a Value {
    lib["families"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["id"] == id)
        .unwrap_or_else(|| panic!("family {id} in {lib:#}"))
}

#[tokio::test]
async fn import_copies_the_model_into_the_library_and_keeps_originals() {
    let svc = TestHarness::start().await;
    let folder = tempfile::tempdir().unwrap();
    let model = folder.path().join("Qwen3.6-27B-Q4_K_M.gguf");
    let bytes = gguf("qwen3")
        .name("Qwen3.6-27B")
        .file_type(15)
        .filler(6_000)
        .bytes();
    let len = bytes.len() as u64;
    fs::write(&model, &bytes).unwrap();

    let (status, body) = import(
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
    assert_eq!(status, 200, "{body:#}");
    assert_eq!(body["imported"][0]["duplicate"], false);
    assert_eq!(body["imported"][0]["deleted_originals"], false);

    let lib = library(&svc).await;
    assert_eq!(lib["model_count"], 1);
    let qwen = family(&lib, "Qwen/Qwen3.6-27B");
    assert_eq!(qwen["models"][0]["name"], "Qwen3.6-27B-Q4_K_M");
    assert_eq!(qwen["models"][0]["verified"], true);
    assert_eq!(qwen["models"][0]["quantization"], "Q4_K_M");
    assert_eq!(qwen["models"][0]["provenance"]["source"], "imported");
    assert_eq!(
        qwen["models"][0]["provenance"]["path"],
        folder.path().to_str().unwrap()
    );

    // A full copy sits under the Library root; the original is untouched.
    let dir = svc
        .data_dir()
        .join("models")
        .join("Qwen")
        .join("Qwen3.6-27B");
    let copied = dir
        .join("Qwen3.6-27B-Q4_K_M")
        .join("Qwen3.6-27B-Q4_K_M.gguf");
    assert_eq!(fs::metadata(&copied).unwrap().len(), len, "{dir:#?}");
    assert_eq!(fs::read(&copied).unwrap(), bytes);
    assert!(model.exists(), "import must never move the original");

    // The Library push carries the imported Model.
    let event = svc.events().await.next_of("library").await;
    assert_eq!(event["model_count"], 1);
}

/// SPEC-B-10: a Family id is `org/Model` or `Model`. A deeper id would
/// put the Model below where the Library looks, so it would vanish after
/// the import (and its originals could be deleted).
#[tokio::test]
async fn a_family_id_must_be_one_or_two_components() {
    let svc = TestHarness::start().await;
    let folder = tempfile::tempdir().unwrap();
    let model = folder.path().join("Qwen3.6-27B-Q4_K_M.gguf");
    fs::write(&model, gguf("qwen3").file_type(15).filler(4_000).bytes()).unwrap();
    for bad in ["a/b/c", "a/b/c/d", "/", "", "Qwen//x", "Qwen/.."] {
        let (status, body) = import(
            &svc,
            &json!({
                "models": [{
                    "files": [model],
                    "name": "Qwen3.6-27B-Q4_K_M",
                    "family": { "id": bad, "name": "Qwen3.6-27B" },
                }],
                "delete_originals": true,
            }),
        )
        .await;
        assert_eq!(status, 400, "{bad}: {body:#}");
        assert_eq!(body["error"]["code"], "invalid_import_request", "{bad}");
    }
    assert!(model.exists());
    assert_eq!(library(&svc).await["model_count"], 0);
    // One component is fine.
    let (status, body) = import(
        &svc,
        &json!({
            "models": [{
                "files": [model],
                "name": "Qwen3.6-27B-Q4_K_M",
                "family": { "id": "Qwen3.6-27B", "name": "Qwen3.6-27B" },
            }],
        }),
    )
    .await;
    assert_eq!(status, 200, "{body:#}");
    assert_eq!(library(&svc).await["model_count"], 1);
}

#[tokio::test]
async fn import_without_confirming_an_unsure_family_guess_is_rejected() {
    let svc = TestHarness::start().await;
    let folder = tempfile::tempdir().unwrap();
    let model = folder.path().join("Mystery-7B-Q5_K_M.gguf");
    fs::write(&model, gguf("llama").file_type(17).filler(4_000).bytes()).unwrap();

    let (status, body) = import(
        &svc,
        &json!({
            "models": [{
                "files": [model],
                "name": "Mystery-7B-Q5_K_M",
            }],
        }),
    )
    .await;
    assert_eq!(status, 400, "{body:#}");
    assert_eq!(body["error"]["code"], "family_needs_confirmation");
    assert_eq!(library(&svc).await["model_count"], 0);
    assert!(model.exists());
}

#[tokio::test]
async fn skipping_confirmation_imports_the_model_as_unverified_but_usable() {
    let svc = TestHarness::start().await;
    let folder = tempfile::tempdir().unwrap();
    let model = folder.path().join("Mystery-7B-Q5_K_M.gguf");
    fs::write(&model, gguf("llama").file_type(17).filler(4_000).bytes()).unwrap();

    let (status, body) = import(
        &svc,
        &json!({
            "models": [{
                "files": [model],
                "name": "Mystery-7B-Q5_K_M",
                "unverified": true,
            }],
        }),
    )
    .await;
    assert_eq!(status, 200, "{body:#}");

    let lib = library(&svc).await;
    assert_eq!(lib["model_count"], 1);
    let mystery = family(&lib, "local/Mystery-7B");
    assert_eq!(mystery["name"], "Mystery-7B");
    assert_eq!(mystery["models"][0]["name"], "Mystery-7B-Q5_K_M");
    assert_eq!(mystery["models"][0]["verified"], false);
    // Still a full, listed Model with its detected metadata.
    assert_eq!(mystery["models"][0]["architecture"], "llama");
    assert_eq!(mystery["models"][0]["quantization"], "Q5_K_M");
    assert_eq!(
        mystery["models"][0]["size_bytes"],
        fs::metadata(&model).unwrap().len()
    );
}

#[tokio::test]
async fn files_already_in_the_library_are_detected_and_not_copied_again() {
    let svc = TestHarness::start().await;
    let folder = tempfile::tempdir().unwrap();
    let model = folder.path().join("Qwen3.6-27B-Q4_K_M.gguf");
    fs::write(&model, gguf("qwen3").file_type(15).filler(6_000).bytes()).unwrap();
    let req = json!({
        "models": [{
            "files": [model],
            "name": "Qwen3.6-27B-Q4_K_M",
            "family": { "id": "Qwen/Qwen3.6-27B", "name": "Qwen3.6-27B" },
        }],
    });

    let (status, first) = import(&svc, &req).await;
    assert_eq!(status, 200, "{first:#}");
    assert_eq!(first["imported"][0]["duplicate"], false);
    let usage_after_first = library(&svc).await["disk_usage_bytes"].clone();

    // Same bytes under a different file name in another folder: detected
    // as the same contents, not copied again.
    let other = tempfile::tempdir().unwrap();
    let renamed = other.path().join("copy-under-another-name.gguf");
    fs::copy(&model, &renamed).unwrap();
    let (status, second) = import(
        &svc,
        &json!({
            "models": [{
                "files": [renamed],
                "name": "copy-under-another-name",
                "family": { "id": "Qwen/Qwen3.6-27B", "name": "Qwen3.6-27B" },
            }],
            // No copy is made, so even asking must not delete anything.
            "delete_originals": true,
        }),
    )
    .await;
    assert_eq!(status, 200, "{second:#}");
    assert_eq!(second["imported"][0]["duplicate"], true);
    // The duplicate reports the existing Model's id…
    assert_eq!(second["imported"][0]["id"], first["imported"][0]["id"]);
    // …and the Library is byte-for-byte unchanged.
    let lib = library(&svc).await;
    assert_eq!(lib["model_count"], 1);
    assert_eq!(lib["disk_usage_bytes"], usage_after_first);
    // A duplicate's originals are not deleted either.
    assert!(renamed.exists());
}

#[tokio::test]
async fn delete_originals_removes_them_only_after_the_copy_is_in_the_library() {
    let svc = TestHarness::start().await;
    let folder = tempfile::tempdir().unwrap();
    let model = folder.path().join("Qwen3.6-27B-Q4_K_M.gguf");
    fs::write(&model, gguf("qwen3").file_type(15).filler(6_000).bytes()).unwrap();
    let len = fs::metadata(&model).unwrap().len();

    let (status, body) = import(
        &svc,
        &json!({
            "models": [{
                "files": [model],
                "name": "Qwen3.6-27B-Q4_K_M",
                "family": { "id": "Qwen/Qwen3.6-27B", "name": "Qwen3.6-27B" },
            }],
            "delete_originals": true,
        }),
    )
    .await;
    assert_eq!(status, 200, "{body:#}");
    assert_eq!(body["imported"][0]["deleted_originals"], true);
    assert!(!model.exists(), "the original should be gone");

    // The Library copy is intact and complete.
    let copied = svc
        .data_dir()
        .join("models/Qwen/Qwen3.6-27B/Qwen3.6-27B-Q4_K_M/Qwen3.6-27B-Q4_K_M.gguf");
    assert_eq!(
        fs::metadata(&copied).unwrap().len(),
        len,
        "the copy is complete"
    );
    let lib = library(&svc).await;
    assert_eq!(
        family(&lib, "Qwen/Qwen3.6-27B")["models"][0]["size_bytes"],
        fs::metadata(&copied).unwrap().len()
    );
}

/// SPEC-B-11: an original that can't be deleted fails the import, but the
/// Model that is already in the Library is still reported, with the
/// originals marked as kept, and no staging folder is left behind.
#[tokio::test]
async fn a_failed_delete_of_the_originals_still_reports_the_imported_model() {
    use std::os::unix::fs::PermissionsExt;
    let svc = TestHarness::start().await;
    let folder = tempfile::tempdir().unwrap();
    let model = folder.path().join("Qwen3.6-27B-Q4_K_M.gguf");
    fs::write(&model, gguf("qwen3").file_type(15).filler(6_000).bytes()).unwrap();
    // A folder the service may read but not change: the delete fails.
    fs::set_permissions(folder.path(), fs::Permissions::from_mode(0o555)).unwrap();

    let (status, body) = import(
        &svc,
        &json!({
            "models": [{
                "files": [model],
                "name": "Qwen3.6-27B-Q4_K_M",
                "family": { "id": "Qwen/Qwen3.6-27B", "name": "Qwen3.6-27B" },
            }],
            "delete_originals": true,
        }),
    )
    .await;
    fs::set_permissions(folder.path(), fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(status, 500, "{body:#}");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("could not be deleted"),
        "{body:#}"
    );
    assert_eq!(
        body["imported"][0]["name"], "Qwen3.6-27B-Q4_K_M",
        "{body:#}"
    );
    assert_eq!(body["imported"][0]["deleted_originals"], false, "{body:#}");
    assert!(model.exists());
    assert_eq!(library(&svc).await["model_count"], 1);
    let leftovers: Vec<_> = walk(svc.data_dir())
        .into_iter()
        .filter(|p| p.to_string_lossy().contains("/import-"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:#?}");
}

/// Every path below `dir`.
fn walk(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for e in fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(walk(&p));
        }
        out.push(p);
    }
    out
}

#[tokio::test]
async fn scan_guesses_a_family_already_in_the_library_without_asking() {
    let svc = TestHarness::start().await;
    // The Library already knows this Family.
    let source_folder = tempfile::tempdir().unwrap();
    let known = source_folder.path().join("Qwen3.6-27B-Q8_0.gguf");
    fs::write(&known, gguf("qwen3").file_type(7).filler(3_000).bytes()).unwrap();
    let (status, body) = import(
        &svc,
        &json!({
            "models": [{
                "files": [known],
                "name": "Qwen3.6-27B-Q8_0",
                "family": { "id": "Qwen/Qwen3.6-27B", "name": "Qwen3.6-27B" },
            }],
        }),
    )
    .await;
    assert_eq!(status, 200, "{body:#}");

    // A second quantization of the same base model is now a confident guess.
    let downloads = tempfile::tempdir().unwrap();
    let file = downloads.path().join("Qwen3.6-27B-IQ4_XS.gguf");
    fs::write(&file, gguf("qwen3").file_type(30).filler(2_000).bytes()).unwrap();
    let (status, body) = scan(&svc, downloads.path()).await;
    assert_eq!(status, 200, "{body:#}");
    let m = only_model(&body);
    assert_eq!(m["family"]["id"], "Qwen/Qwen3.6-27B");
    assert_eq!(m["family"]["name"], "Qwen3.6-27B");
    assert_eq!(m["family"]["needs_confirmation"], false);
}

/// STD-2: importing copies and re-hashes many GB, so it is a long
/// operation like a download: `POST /api/import` answers 202 at once with
/// the import's id, and its progress (bytes copied, then verified) and its
/// outcome go out on the `imports` topic (`GET /api/imports` for first
/// paint).
#[tokio::test]
async fn an_import_returns_at_once_and_reports_progress_on_the_imports_topic() {
    let svc = TestHarness::start().await;
    let folder = tempfile::tempdir().unwrap();
    let model = folder.path().join("Qwen3.6-27B-Q4_K_M.gguf");
    let bytes = gguf("qwen3")
        .name("Qwen3.6-27B")
        .file_type(15)
        .filler(300_000)
        .bytes();
    let len = bytes.len() as u64;
    fs::write(&model, &bytes).unwrap();

    let mut events = svc.events().await;
    let resp = svc
        .post(
            "/api/import",
            &json!({
                "models": [{
                    "files": [model],
                    "name": "Qwen3.6-27B-Q4_K_M",
                    "family": { "id": "Qwen/Qwen3.6-27B", "name": "Qwen3.6-27B" },
                }],
            }),
        )
        .await;
    assert_eq!(resp.status().as_u16(), 202);
    let started: Value = resp.json().await.unwrap();
    let id = started["id"].as_str().expect("an import id").to_owned();
    assert_eq!(started["total_bytes"], len, "{started:#}");

    let done = loop {
        let all = events.next_of("imports").await;
        let Some(job) = all["imports"]
            .as_array()
            .and_then(|js| js.iter().find(|j| j["id"] == id.as_str()))
        else {
            continue;
        };
        assert_ne!(job["state"], "failed", "{job:#}");
        if job["state"] == "completed" {
            break job.clone();
        }
    };
    assert_eq!(done["copied_bytes"], len);
    assert_eq!(done["verified_bytes"], len);
    assert_eq!(done["imported"][0]["duplicate"], false);
    assert_eq!(done["imported"][0]["name"], "Qwen3.6-27B-Q4_K_M");

    let listed: Value = svc.get_json("/api/imports").await;
    assert_eq!(listed["imports"][0]["id"], id.as_str());
    assert_eq!(listed["imports"][0]["state"], "completed");
}

/// SPEC-B-1: a Hugging Face cache keeps the files in `blobs/<sha>` and
/// symlinks them from `snapshots/<revision>/`. Those links are Models: the
/// scan follows them (one Model per blob, however many revisions link to
/// it), takes the Family from the `models--<org>--<name>` folder, and
/// deleting originals frees the blob itself, not just the link.
#[tokio::test]
async fn a_hugging_face_cache_is_imported_through_its_symlinks() {
    let svc = TestHarness::start().await;
    let hub = tempfile::tempdir().unwrap();
    let repo = hub.path().join("models--Qwen--Qwen3.6-27B-GGUF");
    fs::create_dir_all(repo.join("blobs")).unwrap();
    let blob = repo.join("blobs").join("9f2c1e");
    fs::write(&blob, gguf("qwen3").file_type(15).filler(6_000).bytes()).unwrap();
    for rev in ["0a1b2c", "3d4e5f"] {
        let snap = repo.join("snapshots").join(rev);
        fs::create_dir_all(&snap).unwrap();
        std::os::unix::fs::symlink("../../blobs/9f2c1e", snap.join("Qwen3.6-27B-Q4_K_M.gguf"))
            .unwrap();
    }

    let (status, body) = scan(&svc, hub.path()).await;
    assert_eq!(status, 200, "{body:#}");
    let m = only_model(&body);
    assert_eq!(m["size_bytes"], fs::metadata(&blob).unwrap().len());
    assert_eq!(m["family"]["id"], "Qwen/Qwen3.6-27B", "{m:#}");
    assert_eq!(m["family"]["needs_confirmation"], false);

    let (status, done) = import(
        &svc,
        &json!({
            "models": [{ "files": m["files"], "name": m["name"], "family": m["family"] }],
            "delete_originals": true,
        }),
    )
    .await;
    assert_eq!(status, 200, "{done:#}");
    assert_eq!(done["imported"][0]["deleted_originals"], true);
    assert!(!blob.exists(), "deleting the original frees the blob");
    let lib = library(&svc).await;
    assert_eq!(lib["model_count"], 1);
}

/// SPEC-B-3: a folder holding a safetensors Model (its `config.json` next
/// to the `*.safetensors` shards, as Hugging Face and vLLM lay it out) is
/// one Model: shards first, then the config and tokenizer files it needs to
/// load; the architecture comes from `config.json`.
#[tokio::test]
async fn a_safetensors_model_folder_is_found_and_imported_as_one_model() {
    let svc = TestHarness::start().await;
    let folder = tempfile::tempdir().unwrap();
    let dir = folder.path().join("Qwen3-0.6B");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("config.json"),
        r#"{"model_type":"qwen3","architectures":["Qwen3ForCausalLM"]}"#,
    )
    .unwrap();
    fs::write(
        dir.join("model-00002-of-00002.safetensors"),
        vec![2u8; 4_000],
    )
    .unwrap();
    fs::write(
        dir.join("model-00001-of-00002.safetensors"),
        vec![1u8; 4_000],
    )
    .unwrap();
    fs::write(dir.join("model.safetensors.index.json"), "{}").unwrap();
    fs::write(dir.join("tokenizer.json"), "{}").unwrap();
    fs::write(dir.join("README.md"), "# Qwen3").unwrap();
    // Safetensors without a config are not a loadable Model.
    let loose = folder.path().join("loose");
    fs::create_dir_all(&loose).unwrap();
    fs::write(loose.join("adapter.safetensors"), vec![3u8; 100]).unwrap();

    let (status, body) = scan(&svc, folder.path()).await;
    assert_eq!(status, 200, "{body:#}");
    let m = only_model(&body);
    assert_eq!(m["format"], "safetensors");
    assert_eq!(m["architecture"], "qwen3");
    assert_eq!(m["name"], "Qwen3-0.6B");
    let names: Vec<&str> = m["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f.as_str().unwrap().rsplit('/').next().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "model-00001-of-00002.safetensors",
            "model-00002-of-00002.safetensors",
            "config.json",
            "model.safetensors.index.json",
            "tokenizer.json",
        ]
    );

    let (status, done) = import(
        &svc,
        &json!({
            "models": [{
                "files": m["files"], "name": m["name"],
                "family": { "id": "Qwen/Qwen3-0.6B", "name": "Qwen3-0.6B" },
            }],
        }),
    )
    .await;
    assert_eq!(status, 200, "{done:#}");
    let lib = library(&svc).await;
    let model = &family(&lib, "Qwen/Qwen3-0.6B")["models"][0];
    assert_eq!(model["format"], "safetensors");
    assert_eq!(model["architecture"], "qwen3");
    assert_eq!(model["files"].as_array().unwrap().len(), 5);
    assert_eq!(
        model["files"][0]["name"],
        "model-00001-of-00002.safetensors"
    );
}
