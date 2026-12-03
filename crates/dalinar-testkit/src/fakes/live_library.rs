//! The user's real Model Library as `GET /api/library` answered it on
//! 2026-11-26 (`fixtures/live-library-2026-11-26.json`), laid out on disk
//! the way the Library stores Models: one folder per Model with its
//! `.dalinar-model.json` and its files. The files are tiny GGUFs whose
//! header carries the Model's real architecture, so anything that reads
//! the header sees what the real files say.
//!
//! ```ignore
//! let svc = TestHarness::start().await;
//! live_library::seed(&svc.data_dir().join("models")); // the default root
//! ```

use std::path::Path;

use serde_json::{Value, json};

use super::gguf::{gguf, rad_container};

/// The fixture, as the installed service answered `GET /api/library`.
pub const LIVE_LIBRARY_JSON: &str = include_str!("../../fixtures/live-library-2026-11-26.json");

/// Model ids in the fixture.
pub const SWIFT_FLASH_NEXT: &str = "swift-qwen3.8-flash-next-gsq-rco-iq2_xs";
pub const SWIFT_27B: &str = "swift-1.5-qwen3.8-27b-gsq-rco-iq2_xs-mtp";
pub const QWEN36: &str = "qwen3.6-35b-a3b-ud-q4_k_xl";
pub const INKLING: &str = "inkling-2-mini-ud-q4_k_xl";
pub const DSPARK_DRAFTER: &str = "dspark-inkling-2-mini-q8_0";

/// Write every Model of the fixture under the Library `root`.
pub fn seed(root: &Path) {
    let view: Value = serde_json::from_str(LIVE_LIBRARY_JSON).expect("fixture is JSON");
    for family in view["families"].as_array().expect("families") {
        for model in family["models"].as_array().expect("models") {
            write_model(root, family, model);
        }
    }
}

/// Write a fixture Model again as a same-named re-upload under another
/// org's Family (41): `family_id` is the new Family (e.g.
/// `someorg/Inkling-2-Mini`), `architecture` what its GGUF files declare —
/// the real one for a genuine re-upload, another for an unrelated Model
/// that only shares the name. Returns the new Model id.
pub fn seed_reupload(root: &Path, model_id: &str, family_id: &str, architecture: &str) -> String {
    let view: Value = serde_json::from_str(LIVE_LIBRARY_JSON).expect("fixture is JSON");
    let model = view["families"]
        .as_array()
        .expect("families")
        .iter()
        .flat_map(|f| f["models"].as_array().expect("models"))
        .find(|m| m["id"] == model_id)
        .unwrap_or_else(|| panic!("no fixture Model `{model_id}`"));
    let org = family_id.split('/').next().unwrap_or(family_id);
    let name = family_id.rsplit('/').next().unwrap_or(family_id);
    let new_id = format!("{org}-{model_id}").to_ascii_lowercase();
    let mut m = model.clone();
    m["id"] = json!(new_id);
    m["architecture"] = json!(architecture);
    m["path"] = json!(format!(
        "{family_id}/{}",
        m["name"].as_str().expect("model name")
    ));
    m["provenance"]["repo_id"] = json!(format!("{family_id}-GGUF"));
    // Its own files, not the original's: a re-upload is a separate Model.
    for f in m["files"].as_array_mut().expect("files") {
        let sha = f["sha256"].as_str().expect("sha256");
        f["sha256"] = json!(format!("41{}", &sha[2..]));
    }
    write_model(root, &json!({ "id": family_id, "name": name }), &m);
    new_id
}

/// A fixture Model re-uploaded as a `.rad` under another org's Family (49):
/// `architecture` is what the container header states — the Family's own
/// (`qwen4exp` for Flash-Next) for a genuine re-upload, another id (`llama`)
/// for an unrelated Model that only shares the name. Returns the new Model id.
pub fn seed_rad_reupload(
    root: &Path,
    model_id: &str,
    family_id: &str,
    architecture: &str,
) -> String {
    let view: Value = serde_json::from_str(LIVE_LIBRARY_JSON).expect("fixture is JSON");
    let model = view["families"]
        .as_array()
        .expect("families")
        .iter()
        .flat_map(|f| f["models"].as_array().expect("models"))
        .find(|m| m["id"] == model_id)
        .unwrap_or_else(|| panic!("no fixture Model `{model_id}`"));
    let org = family_id.split('/').next().unwrap_or(family_id);
    let name = family_id.rsplit('/').next().unwrap_or(family_id);
    let new_id = format!("{org}-{model_id}").to_ascii_lowercase();
    let mut m = model.clone();
    m["id"] = json!(new_id);
    m["architecture"] = json!(architecture);
    m["format"] = json!("rad");
    m["path"] = json!(format!("{family_id}/{name}"));
    m["provenance"]["repo_id"] = json!(family_id);
    // One `.rad` container named after the Family, its header carrying
    // `architecture` (write_model picks the bytes by extension).
    let first_sha = m["files"].as_array().expect("files")[0]["sha256"]
        .as_str()
        .expect("sha256")
        .to_owned();
    m["files"] = json!([json!({
        "name": format!("{name}.rad"),
        // rad_container pads to this; the sha is the original's (records
        // are not hash-checked on load, as for `seed_reupload`).
        "size_bytes": 6_000,
        "sha256": first_sha,
    })]);
    write_model(root, &json!({ "id": family_id, "name": name }), &m);
    new_id
}

fn write_model(root: &Path, family: &Value, model: &Value) {
    let dir = root.join(model["path"].as_str().expect("path"));
    std::fs::create_dir_all(&dir).expect("model dir");
    let arch = model["architecture"].as_str().unwrap_or("unknown");
    for f in model["files"].as_array().expect("files") {
        let name = f["name"].as_str().expect("file name");
        // `.rad` files are containers: their header carries the architecture (49).
        let bytes = if name.ends_with(".rad") {
            rad_container(arch)
        } else {
            gguf(arch).bytes()
        };
        std::fs::write(dir.join(name), bytes).expect("model file");
    }
    if let Some(p) = model["vision_projector"]["name"].as_str() {
        std::fs::write(dir.join(p), gguf("clip").bytes()).expect("projector file");
    }
    // The view's shape back into the stored record's: `family` instead of
    // `family_id`, and no view-only fields.
    let mut record = model.clone();
    let obj = record.as_object_mut().expect("model object");
    obj.remove("family_id");
    obj.remove("path");
    obj.remove("disk_usage_bytes");
    obj.insert(
        "family".into(),
        json!({ "id": family["id"], "name": family["name"] }),
    );
    if let Some(p) = obj.get_mut("provenance").and_then(Value::as_object_mut) {
        p.remove("url");
    }
    std::fs::write(
        dir.join(".dalinar-model.json"),
        serde_json::to_vec_pretty(&record).expect("record"),
    )
    .expect("metadata");
}
