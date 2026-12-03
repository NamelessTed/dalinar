//! Model Family identity (41): a Family match needs the GGUF architecture
//! *and* the normalized family name. A Model that only shares the name with
//! a known Family — a same-named upload from an unrelated org — is not that
//! Family, so it never inherits its settings defaults, Speculative Methods
//! or Designed Offload. A genuine re-upload (another org, same name, same
//! architecture) still is.
//!
//! The Library is the user's real one (`live_library`), plus the extra
//! Model each test seeds; Strata's manifest states the Inkling-2-Mini
//! family's architectures (`inkling2`, `inkling2_loop`).

use std::fs;

use dalinar_testkit::fakes::devices::{fake_host, r9700, rx9060xt};
use dalinar_testkit::fakes::engines::fake_engine_with;
use dalinar_testkit::fakes::gguf::rad_container;
use dalinar_testkit::fakes::live_library::SWIFT_FLASH_NEXT;
use dalinar_testkit::fakes::live_library::{self, INKLING};
use dalinar_testkit::flows::{TINY_FILE, TINY_REPO, download, install, tiny_source};
use dalinar_testkit::{
    FakeContainerRuntime, FakeDeviceProbe, FakeModelSource, FakeRepo, TestHarness,
};
use serde_json::{Value, json};

/// The real Library with one more Model: the fixture's Inkling-2-Mini
/// re-uploaded under `family_id` with GGUF architecture `architecture`.
/// Returns the harness and the new Model's id.
async fn library_with_reupload(family_id: &str, architecture: &str) -> (TestHarness, String) {
    let svc = TestHarness::start().await;
    let root = svc.data_dir().join("models");
    live_library::seed(&root);
    let id = live_library::seed_reupload(&root, INKLING, family_id, architecture);
    (svc, id)
}

async fn setting_options(svc: &TestHarness, model_id: &str) -> Value {
    let resp = svc
        .post(
            "/api/setting-options",
            &json!({ "engine_id": "strata", "model_id": model_id }),
        )
        .await;
    assert_eq!(resp.status(), 200);
    resp.json().await.unwrap()
}

fn state<'a>(o: &'a Value, id: &str) -> &'a Value {
    o["settings"]
        .as_array()
        .expect("settings")
        .iter()
        .find(|s| s["id"] == id)
        .unwrap_or_else(|| panic!("no {id} in {o:#}"))
}

/// A Model whose name matches a known Family but whose GGUF architecture
/// doesn't gets no Family: Strata's `family` setting falls back to the
/// manifest's own default instead of the Inkling family's engine.
#[tokio::test]
async fn a_same_named_model_of_another_architecture_gets_no_family_defaults() {
    let (svc, id) = library_with_reupload("someorg/Inkling-2-Mini", "llama").await;
    let o = setting_options(&svc, &id).await;
    let family = state(&o, "family");
    assert_eq!(family["default"], "qwen36", "{family:#}");
    assert_eq!(family["from_model"], false, "{family:#}");

    // The real Inkling Model still gets its own family.
    let own = setting_options(&svc, INKLING).await;
    assert_eq!(state(&own, "family")["default"], "inkling-2-mini");
    assert_eq!(state(&own, "family")["from_model"], true);
}

/// A genuine re-upload — another org, same name, the same GGUF
/// architecture — is still that Family and keeps its settings defaults.
#[tokio::test]
async fn a_genuine_re_upload_under_another_org_still_resolves_to_the_family() {
    let (svc, id) = library_with_reupload("otherorg/Inkling-2-Mini", "inkling2_loop").await;
    let family = state(&setting_options(&svc, &id).await, "family").clone();
    assert_eq!(family["default"], "inkling-2-mini", "{family:#}");
    assert_eq!(family["from_model"], true, "{family:#}");
}

/// The tiny Model's Family is `dalinar-test/Tiny`, its GGUF architecture
/// `llama`. The fake Engine, with a Speculative Method and Designed Offload
/// limited to the bare Family name `Tiny` of `architectures`: a Model whose
/// architecture isn't one of them isn't that Family.
async fn tiny_with_family_limits(architectures: &str) -> (TestHarness, String) {
    let manifest = fake_engine_with(|m| {
        m.replace(
            "[[speculative_methods]]\nid = \"mtp\"",
            &format!(
                "[[speculative_methods]]\n\
                 id = \"ngram-41\"\n\
                 kind = \"ngram\"\n\
                 name = \"N-gram\"\n\
                 needs_drafter = false\n\
                 model_families = [\"Tiny\"]\n\
                 model_architectures = [{architectures}]\n\
                 args = [\"--spec\", \"ngram\"]\n\n\
                 [[speculative_methods]]\nid = \"mtp\""
            ),
        )
        .replace(
            "[designed_offload]\nenabled = false",
            &format!(
                "[designed_offload]\nenabled = true\n\
                 model_families = [\"Tiny\"]\n\
                 model_architectures = [{architectures}]"
            ),
        )
    });
    let svc = TestHarness::builder()
        .engine_manifest(manifest)
        .model_source(tiny_source())
        .device_probe(FakeDeviceProbe::new(fake_host(vec![rx9060xt(0)])))
        .start()
        .await;
    install(&svc, "fake-engine", "vulkan").await;
    let model = download(&svc, TINY_REPO, TINY_FILE).await;
    (svc, model)
}

/// Whether the `ngram-41` Method is offered for `model_id`, and why not.
async fn ngram_method(svc: &TestHarness, model_id: &str) -> Value {
    let o: Value = svc
        .post_json(
            "/api/speculative-options",
            &json!({ "engine_id": "fake-engine", "build_id": "vulkan", "model_id": model_id }),
        )
        .await;
    o["methods"]
        .as_array()
        .expect("methods")
        .iter()
        .find(|m| m["id"] == "ngram-41")
        .unwrap_or_else(|| panic!("no ngram-41 in {o:#}"))
        .clone()
}

/// Whether the estimate for `model_id` counts on Designed Offload.
async fn designed_offload(svc: &TestHarness, model_id: &str) -> Value {
    let e: Value = svc
        .post_json(
            "/api/footprint-estimates",
            &json!({
                "engine_id": "fake-engine", "build_id": "vulkan", "model_id": model_id,
                "devices": ["0000:03:00.0"], "context_length": 4096, "settings": {},
            }),
        )
        .await;
    e["designed_offload"].clone()
}

/// A Model whose name matches the limited Family but whose architecture
/// doesn't gets neither the Family's Speculative Method nor its Designed
/// Offload.
#[tokio::test]
async fn a_same_named_model_of_another_architecture_gets_no_family_speculation_or_offload() {
    let (svc, model) = tiny_with_family_limits("\"mistral\"").await;
    let ngram = ngram_method(&svc, &model).await;
    assert_eq!(ngram["available"], false, "{ngram:#}");
    let why = ngram["reasons"][0].as_str().unwrap_or_default();
    assert!(why.contains("Model Families"), "{ngram:#}");
    assert_eq!(designed_offload(&svc, &model).await, false);
}

/// The same limits, with the Model's own architecture: the Family matches
/// on name and architecture, so both apply.
#[tokio::test]
async fn the_family_limits_still_apply_to_a_model_of_that_architecture() {
    let (svc, model) = tiny_with_family_limits("\"llama\"").await;
    let ngram = ngram_method(&svc, &model).await;
    assert_eq!(ngram["available"], true, "{ngram:#}");
    assert_eq!(designed_offload(&svc, &model).await, true);
}

// ---- Radiance (49) ----------------------------------------------------------

/// Radiance, installed (rocm) on two fake R9700s, with the official Flash-Next
/// `.rad` downloaded — its container header states `qwen4exp` — plus a same-named
/// `.rad` re-upload under `family_id` whose header states `architecture`:
/// the Family's own id for a genuine re-upload, `llama` for an unrelated
/// Model that only shares the name (`radiance.toml` states the Families'
/// `model_architectures`, 49). Returns the harness and both Model ids.
async fn radiance_flash_with_re_upload(
    family_id: &str,
    architecture: &str,
) -> (TestHarness, String, String) {
    let rt = FakeContainerRuntime::new();
    let mut repo = FakeRepo::new("StillDeadcode/qwen3.8-next-flash-iqr-v4");
    repo.revision = "679c943216e5a33da5f458b5da378586219e874b".to_owned();
    let source = FakeModelSource::new().with(
        repo.base_model("Qwen/Qwen3.8-Flash-Next")
            .file("qwen3.8-next-flash-iqr-v4.rad", rad_container("qwen4exp")),
    );
    let svc = TestHarness::builder()
        .container_runtime(rt.clone())
        .device_probe(FakeDeviceProbe::new(fake_host(vec![r9700(0), r9700(1)])))
        .model_source(source)
        .start()
        .await;
    install(&svc, "radiance", "rocm").await;
    let flash = download_paired(&svc, "qwen3.8-next-flash-iqr-v4").await["model_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let reupload = live_library::seed_rad_reupload(
        &svc.data_dir().join("models"),
        SWIFT_FLASH_NEXT,
        family_id,
        architecture,
    );
    (svc, flash, reupload)
}

/// `POST /api/downloads` for a Paired Model and wait until it finishes.
async fn download_paired(svc: &TestHarness, paired_model_id: &str) -> Value {
    let mut events = svc.events().await;
    let resp = svc
        .post(
            "/api/downloads",
            &json!({ "engine_id": "radiance", "paired_model_id": paired_model_id }),
        )
        .await;
    assert_eq!(resp.status().as_u16(), 202, "download must start");
    let started: Value = resp.json().await.unwrap();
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

/// Whether Radiance's Footprint Estimate for `model_id` counts on Designed
/// Offload (its two-R9700 tensor split, the placement Flash-Next tiers for).
async fn radiance_designed_offload(svc: &TestHarness, model_id: &str) -> bool {
    let host: Value = svc.get_json("/api/host").await;
    let devices: Vec<Value> = host["devices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["id"].clone())
        .collect();
    let e: Value = svc
        .post_json(
            "/api/footprint-estimates",
            &json!({
                "engine_id": "radiance",
                "build_id": "rocm",
                "model_id": model_id,
                "devices": devices,
                "context_length": 4096,
                "settings": {},
            }),
        )
        .await;
    e["designed_offload"].as_bool().unwrap()
}

/// The Radiance setting-options body for `model_id` (the `placement` setting
/// is the Family-defaulted one: its computed `default` and `from_model`).
async fn radiance_setting_options(svc: &TestHarness, model_id: &str) -> Value {
    let resp = svc
        .post(
            "/api/setting-options",
            &json!({ "engine_id": "radiance", "model_id": model_id }),
        )
        .await;
    assert_eq!(resp.status(), 200);
    resp.json().await.unwrap()
}

/// A same-named `.rad` re-upload from an unrelated org — its container header
/// states `llama`, not the Family's `qwen4exp` — is **not** the Family:
/// no Designed Offload, no Expert placement family default (49). The genuine
/// download (header read from the `.rad` itself, like GGUF's from its header)
/// is the positive control: it still gets both.
#[tokio::test]
async fn a_same_named_rad_from_an_unrelated_org_inherits_nothing() {
    let (svc, flash, reup) =
        radiance_flash_with_re_upload("someorg/Qwen3.8-Flash-Next", "llama").await;
    // The genuine `.rad`: its header's `arch_id` (qwen4exp) is read (49).
    assert!(
        radiance_designed_offload(&svc, &flash).await,
        "the genuine container is the Family"
    );
    let own = radiance_setting_options(&svc, &flash).await;
    assert_eq!(state(&own, "placement")["default"], "24576", "{own:#}");
    assert_eq!(state(&own, "placement")["from_model"], true, "{own:#}");

    // The re-upload shares only the name: nothing is inherited.
    assert!(
        !radiance_designed_offload(&svc, &reup).await,
        "no Designed Offload"
    );
    let other = radiance_setting_options(&svc, &reup).await;
    assert_eq!(state(&other, "placement")["default"], "gpu", "{other:#}");
    assert_eq!(state(&other, "placement")["from_model"], false, "{other:#}");
}

/// Radiance, installed (rocm) on two fake R9700s, with an **imported** `.rad`
/// under `family_id` whose container header states `architecture` (50):
/// `importer::detect` reads that header the way it reads a GGUF header, so
/// the imported record carries the architecture the file states and 41's
/// rule bites for imports too. Returns the harness and the Model id.
async fn radiance_imported_rad(
    family_id: &str,
    model_name: &str,
    architecture: &str,
) -> (TestHarness, String) {
    let rt = FakeContainerRuntime::new();
    let svc = TestHarness::builder()
        .container_runtime(rt.clone())
        .device_probe(FakeDeviceProbe::new(fake_host(vec![r9700(0), r9700(1)])))
        .start()
        .await;
    install(&svc, "radiance", "rocm").await;
    let folder = tempfile::tempdir().unwrap();
    let rad = folder.path().join(format!("{model_name}.rad"));
    fs::write(&rad, rad_container(architecture)).unwrap();
    let family_name = family_id.rsplit('/').next().unwrap_or(family_id).to_owned();
    let job = dalinar_testkit::flows::import(
        &svc,
        &json!({
            "models": [{
                "files": [rad],
                "name": model_name,
                "family": { "id": family_id, "name": family_name },
            }],
        }),
    )
    .await;
    (svc, job["imported"][0]["id"].as_str().unwrap().to_owned())
}

/// An **imported** `.rad` from an unrelated org — the file states `llama`,
/// not the Family's `qwen4exp` — inherits nothing (50): the architecture
/// came from the container header during import, so 49's rule applies to
/// imports as it does to downloads. The genuine container (header `qwen4exp`)
/// imported under another org is the positive control: name plus agreeing
/// architecture is still that Family.
#[tokio::test]
async fn an_imported_rad_from_an_unrelated_org_inherits_nothing() {
    let (svc, reup) =
        radiance_imported_rad("someorg/Qwen3.8-Flash-Next", "qwen3.8-flash-next", "llama").await;
    assert!(
        !radiance_designed_offload(&svc, &reup).await,
        "an imported `.rad` of another architecture: no Designed Offload"
    );
    let other = radiance_setting_options(&svc, &reup).await;
    assert_eq!(state(&other, "placement")["default"], "gpu", "{other:#}");
    assert_eq!(state(&other, "placement")["from_model"], false, "{other:#}");

    let (svc, genuine) = radiance_imported_rad(
        "genuineorg/Qwen3.8-Flash-Next",
        "qwen3.8-flash-next",
        "qwen4exp",
    )
    .await;
    assert!(radiance_designed_offload(&svc, &genuine).await, "{genuine}");
    let own = radiance_setting_options(&svc, &genuine).await;
    assert_eq!(state(&own, "placement")["default"], "24576", "{own:#}");
    assert_eq!(state(&own, "placement")["from_model"], true, "{own:#}");
}

/// MiniCPM5-2B, the case ticket 49 owed and 50 decides (see
/// `docs/dev/ARCHITECTURE.md`, "Model Family identity"): Radiance's own plugin
/// id for it **is** `llama` (`docs/ARCHITECTURES.md`'s plugin table, row 11:
/// `llama`, quant `llama_dense_fp8` → `openbmb/MiniCPM5-2B`), so
/// `radiance.toml` states `llama` on the small-Models fleet options. An
/// imported MiniCPM5 container under another org, declaring its own
/// architecture, therefore still resolves to the Family and keeps the fleet's
/// 16 sequences / 512 batched tokens; a same-named Model of an architecture
/// Radiance never uses for it still gets the generic defaults.
#[tokio::test]
async fn minicpm5_with_its_stated_architecture_still_matches_the_fleet() {
    let (svc, mine) =
        radiance_imported_rad("someorg/MiniCPM5-2B", "minicpm5-2b-iq8r", "llama").await;
    let own = radiance_setting_options(&svc, &mine).await;
    assert_eq!(state(&own, "max_num_seqs")["default"], "16", "{own:#}");
    assert_eq!(state(&own, "max_num_seqs")["from_model"], true, "{own:#}");
    assert_eq!(
        state(&own, "max_num_batched_tokens")["default"],
        "512",
        "{own:#}"
    );

    let (svc, other) =
        radiance_imported_rad("someorg/MiniCPM5-2B", "minicpm5-2b-iq8r", "mistral").await;
    let not = radiance_setting_options(&svc, &other).await;
    assert_eq!(state(&not, "max_num_seqs")["default"], "8", "{not:#}");
    assert_eq!(state(&not, "max_num_seqs")["from_model"], false, "{not:#}");
}

/// The same re-upload with the Family's own architecture (`qwen4exp`): the
/// org-less name plus agreeing architecture still resolves to the Family.
#[tokio::test]
async fn a_genuine_rad_re_upload_under_another_org_still_resolves_to_the_family() {
    let (svc, _, reup) =
        radiance_flash_with_re_upload("genuineorg/Qwen3.8-Flash-Next", "qwen4exp").await;
    assert!(radiance_designed_offload(&svc, &reup).await, "{reup}");
    let o = radiance_setting_options(&svc, &reup).await;
    assert_eq!(state(&o, "placement")["default"], "24576", "{o:#}");
    assert_eq!(state(&o, "placement")["from_model"], true, "{o:#}");
}
