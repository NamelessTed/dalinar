//! The web UI is served by the service itself, next to the control API.

use dalinar_testkit::TestHarness;
use serde_json::{Value, json};

async fn text(svc: &TestHarness, path: &str) -> (u16, String, String) {
    let resp = svc.get(path).await;
    let status = resp.status().as_u16();
    let ct = resp
        .headers()
        .get("content-type")
        .map(|v| v.to_str().unwrap().to_owned())
        .unwrap_or_default();
    (status, ct, resp.text().await.unwrap())
}

#[tokio::test]
async fn the_root_serves_the_app_shell() {
    let svc = TestHarness::start().await;
    let (status, ct, body) = text(&svc, "/").await;
    assert_eq!(status, 200);
    assert!(ct.starts_with("text/html"), "{ct}");
    assert!(body.contains("<title>Dalinar</title>"));
    assert!(body.contains("/js/app.js"));
}

#[tokio::test]
async fn ui_scripts_and_styles_are_served_with_their_types() {
    let svc = TestHarness::start().await;

    let (status, ct, _) = text(&svc, "/js/app.js").await;
    assert_eq!(status, 200);
    assert!(ct.contains("javascript"), "{ct}");

    let (status, ct, css) = text(&svc, "/css/tokens.css").await;
    assert_eq!(status, 200);
    assert!(ct.starts_with("text/css"), "{ct}");
    // Design tokens from docs/design/visual-style.md.
    for token in [
        "--leather-950: #0d1115",
        "--gold-500: #c9a24a",
        "--storm-500: #2f6fe0",
        "--ember: #d9733a",
        "--crimson: #c8463d",
    ] {
        assert!(css.contains(token), "tokens.css lacks `{token}`");
    }
}

/// The Launch Profiles list renders a pin toggle per row (ui-polish-04).
#[tokio::test]
async fn the_launch_profiles_list_renders_a_pin_toggle_per_row() {
    let svc = TestHarness::start().await;
    let (status, _, js) = text(&svc, "/js/pages/launch-profiles.js").await;
    assert_eq!(status, 200);
    assert!(js.contains("data-action"), "no data-action hooks");
    assert!(js.contains("\"pin\""), "no pin action");
    assert!(
        js.contains("/api/launch-profiles/${p.id}/pinned"),
        "no pinned toggle route"
    );
}

#[tokio::test]
async fn the_dashboard_page_module_exists() {
    let svc = TestHarness::start().await;
    let (status, _, js) = text(&svc, "/js/pages/dashboard.js").await;
    assert_eq!(status, 200);
    assert!(js.contains("export function mount"));
}

/// The "read pictures" toggle (17) is always in the basics — rendered
/// unconditionally, greyed out with the reason from
/// `POST /api/vision-options` when the Model has no Vision Projector or the
/// Engine has no vision support.
#[tokio::test]
async fn the_read_pictures_toggle_is_always_in_the_basics() {
    let svc = TestHarness::start().await;
    let (status, _, js) = text(&svc, "/js/pages/launch-profiles.js").await;
    assert_eq!(status, 200);
    assert!(js.contains("\"Read pictures\""), "no read pictures toggle");
    assert!(js.contains("profile-vision"));
    assert!(js.contains("/api/vision-options"));
    // Greyed out with the reason, never hidden.
    assert!(js.contains("disabled"));
    assert!(js.contains("reason"));
}

/// The dashboard's Instances table (18) is fed by pushed topics — `instances`
/// for state and mapping, `instance_metrics` for live numbers — and reads the
/// `host` topic's Device vocabulary. It must know nothing about any Engine:
/// an Engine id or a raw metric name here would mean per-Engine front-end code.
#[tokio::test]
async fn the_dashboard_instances_table_reads_topics_not_engines() {
    let svc = TestHarness::start().await;
    let (status, _, js) = text(&svc, "/js/dashboard/instances.js").await;
    assert_eq!(status, 200);
    assert!(js.contains("export function mountInstances"));
    for word in ["\"instances\"", "\"instance_metrics\"", "\"host\""] {
        assert!(
            js.contains(word),
            "the dashboard table never subscribes to {word}"
        );
    }
    for forbidden in [
        "llama",
        "vulkan",
        "fakeengine",
        "fake-engine",
        "prometheus",
        "ctx-size",
    ] {
        assert!(
            !js.to_lowercase().contains(forbidden),
            "the dashboard table mentions `{forbidden}`: it must read topic vocabulary, not one Engine"
        );
    }
}

#[tokio::test]
async fn the_model_and_settings_page_modules_exist() {
    let svc = TestHarness::start().await;
    for page in [
        "models-library",
        "models-discover",
        "models-downloads",
        "settings",
    ] {
        let (status, _, js) = text(&svc, &format!("/js/pages/{page}.js")).await;
        assert_eq!(status, 200, "{page}");
        assert!(js.contains("export function mount"), "{page}");
    }
}

#[tokio::test]
async fn the_gateway_access_page_and_the_login_form_exist() {
    let svc = TestHarness::start().await;
    let (status, _, js) = text(&svc, "/js/pages/gateway-access.js").await;
    assert_eq!(status, 200);
    assert!(js.contains("export function mount"));
    assert!(
        js.contains("\"access\""),
        "the page never subscribes to `access`"
    );
    let (status, _, js) = text(&svc, "/js/login.js").await;
    assert_eq!(status, 200);
    assert!(js.contains("/api/session"));
    // The CSRF token rides on every change a remote browser makes.
    let (_, _, js) = text(&svc, "/js/lib/api.js").await;
    assert!(js.contains("x-csrf-token"));
}

#[tokio::test]
async fn the_gateway_access_page_reads_the_firewall_check_and_offers_its_fixes() {
    // 39: the Network Access card shows the `firewall` Host Check and its
    // open / close fixes, applied through the one privileged route.
    let svc = TestHarness::start().await;
    let (_, _, js) = text(&svc, "/js/pages/gateway-access.js").await;
    for needle in [
        "/api/setup/checks",
        "/api/setup/fixes",
        "\"firewall\"",
        "close_firewall_port",
        "sha256_fingerprint",
    ] {
        assert!(js.contains(needle), "the page never mentions {needle}");
    }
}

#[tokio::test]
async fn the_instance_and_launch_profile_page_modules_exist() {
    let svc = TestHarness::start().await;
    for page in ["instances", "launch-profiles"] {
        let (status, _, js) = text(&svc, &format!("/js/pages/{page}.js")).await;
        assert_eq!(status, 200, "{page}");
        assert!(js.contains("export function mount"), "{page}");
    }
}

/// The Settings form is generated from the Manifest's settings schema, so the
/// page module knows the *schema's* vocabulary and nothing about any particular
/// Engine: an Engine id, flag or setting id appearing here would mean someone
/// wrote per-Engine UI code.
#[tokio::test]
async fn the_launch_profile_settings_ui_knows_only_the_manifest_schema() {
    let svc = TestHarness::start().await;
    let (status, _, js) = text(&svc, "/js/pages/launch-profiles.js").await;
    assert_eq!(status, 200);
    for word in [
        "\"integer\"",
        "\"float\"",
        "\"enum\"",
        "\"toggle\"",
        "\"basic\"",
        "\"advanced\"",
        "tier",
        "role",
        "unit",
        "options",
        "extra_args",
        "range",
    ] {
        assert!(js.contains(word), "the generated form never reads {word}");
    }
    for forbidden in [
        "llama",
        "vulkan",
        "fake-engine",
        "ctx-size",
        "cache_type",
        "gpu_layers",
    ] {
        assert!(
            !js.to_lowercase().contains(forbidden),
            "the Settings form mentions `{forbidden}`: it must be driven by the Manifest, not one Engine"
        );
    }
}

/// SPEC-A-11: every setting's help line names the Engine's recommended
/// value, also on a fresh form where the value still is the recommendation
/// (ticket 07: "Each setting shows the Engine's recommended default").
#[tokio::test]
async fn every_setting_names_its_recommended_value_even_when_unchanged() {
    let svc = TestHarness::start().await;
    let (_, _, js) = text(&svc, "/js/pages/launch-profiles.js").await;
    let describe = &js[js.find("function describe(").expect("describe()")..];
    let describe = &describe[..describe.find("\n  }\n").unwrap()];
    assert!(describe.contains("Recommended: "), "{describe}");
    assert!(
        !describe.contains("if (!sameAsDefault"),
        "the recommendation is shown only after the value changed: {describe}"
    );
    assert!(describe.contains("(the current value)"), "{describe}");
}

/// The Footprint Estimate beside the Launch Profile editor (09) asks the
/// service for the draft it has, follows free memory through the `host` and
/// `instances` topics instead of a timer, and leaves every rule (Designed
/// Offload, integrated Devices) to the service: no Engine vocabulary here.
#[tokio::test]
async fn the_footprint_panel_asks_the_service_and_knows_no_engine() {
    let svc = TestHarness::start().await;
    let (status, _, page) = text(&svc, "/js/pages/launch-profiles.js").await;
    assert_eq!(status, 200);
    assert!(
        page.contains("mountFootprint"),
        "the editor shows the estimate"
    );
    let (status, _, js) = text(&svc, "/js/profiles/footprint.js").await;
    assert_eq!(status, 200);
    for word in [
        "/api/footprint-estimates",
        "\"host\"",
        "\"instances\"",
        "warnings",
        "e.notes",
    ] {
        assert!(js.contains(word), "the Footprint panel never uses {word}");
    }
    for forbidden in [
        "llama",
        "vulkan",
        "fake-engine",
        "cache_type",
        "gpu_layers",
        "setinterval",
    ] {
        assert!(
            !js.to_lowercase().contains(forbidden),
            "the Footprint panel mentions `{forbidden}`"
        );
    }
}

/// The Devices part of the editor (10) draws what `POST /api/device-options`
/// says (which Devices, whether several, which Split Modes and why not) and
/// names no Engine or Split Mode itself.
#[tokio::test]
async fn the_device_picker_asks_the_service_and_knows_no_split_mode() {
    let svc = TestHarness::start().await;
    let (status, _, page) = text(&svc, "/js/pages/launch-profiles.js").await;
    assert_eq!(status, 200);
    for word in [
        "/api/device-options",
        "devicePicker",
        "splitModeField",
        "split_mode",
    ] {
        assert!(page.contains(word), "the editor never uses {word}");
    }
    let (status, _, js) = text(&svc, "/js/profiles/devices.js").await;
    assert_eq!(status, 200);
    for word in [
        "multiple_devices",
        "split_modes",
        "reasons",
        "uses_proportions",
        "Primary",
    ] {
        assert!(js.contains(word), "the Device picker never uses {word}");
    }
    for forbidden in [
        "llama",
        "vulkan",
        "rocm",
        "tensor",
        "\"layer\"",
        "\"row\"",
        "setinterval",
    ] {
        assert!(
            !js.to_lowercase().contains(forbidden),
            "the Device picker mentions `{forbidden}`"
        );
    }
}

#[tokio::test]
async fn a_missing_asset_is_404_so_the_ui_can_show_a_placeholder_page() {
    let svc = TestHarness::start().await;
    let (status, _, _) = text(&svc, "/js/pages/no-such-page.js").await;
    assert_eq!(status, 404);
}

#[tokio::test]
async fn unknown_api_paths_are_json_404s_not_the_ui() {
    let svc = TestHarness::start().await;
    let resp = svc.get("/api/no-such-thing").await;
    assert_eq!(resp.status(), 404);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["code"], "not_found");
}

#[tokio::test]
async fn service_info_gives_the_gateway_address_for_the_top_bar() {
    let svc = TestHarness::start().await;
    let info: Value = svc.get_json("/api/service").await;
    assert_eq!(
        info["gateway_url"],
        format!("http://127.0.0.1:{}/v1", svc.addr().port())
    );
    assert_eq!(info["network_access"], false);
    assert!(info["version"].as_str().is_some_and(|v| !v.is_empty()));
}

/// Every UI script must at least parse. Uses Node if it is installed (the UI
/// itself needs no Node: there is no build step).
#[test]
fn every_ui_script_parses() {
    use std::path::Path;
    use std::process::Command;

    if Command::new("node").arg("--version").output().is_err() {
        eprintln!("node not found; skipping UI syntax check");
        return;
    }
    fn walk(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, out);
            } else if p.extension().is_some_and(|x| x == "js") {
                out.push(p);
            }
        }
    }
    let mut files = Vec::new();
    walk(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("ui"),
        &mut files,
    );
    assert!(!files.is_empty());
    for f in files {
        let out = Command::new("node")
            .args(["--input-type=module", "--check"])
            .stdin(std::fs::File::open(&f).unwrap())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{} does not parse:\n{}",
            f.display(),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

/// The compatibility panel (08) is fed by the control API and knows only the
/// Engine Manifest schema: an Engine id, a GPU id or an architecture name here
/// would mean per-Engine front-end code. It renders status, Support Level and
/// the human-readable reason of every option, greyed-out options included.
#[tokio::test]
async fn the_compatibility_panel_asks_the_service_and_knows_no_engine() {
    let svc = TestHarness::start().await;
    let (status, _, js) = text(&svc, "/js/models/compatibility.js").await;
    assert_eq!(status, 200);
    assert!(
        js.contains("export function"),
        "compatibility.js must export renderers"
    );
    assert!(
        js.contains("\"/api/compatibility\""),
        "the panel must ask the control API, not compute rules itself"
    );
    for word in ["status", "reason", "support_level", "incompatible"] {
        assert!(js.contains(word), "the panel must render `{word}`");
    }
    for forbidden in ["llama", "fake-engine", "vulkan", "gfx1030", "qwen", "gguf"] {
        assert!(
            !js.contains(forbidden),
            "the panel knows `{forbidden}`: per-Engine code"
        );
    }
}

/// The Engine page (08) lists, per Engine, the Models it can run — Paired
/// Models and Library Models — with Support Levels; Models it cannot run are
/// hidden entirely, not greyed out (ADR-0017).
#[tokio::test]
async fn the_engine_page_lists_the_models_the_engine_can_run() {
    let svc = TestHarness::start().await;
    let (status, _, js) = text(&svc, "/js/pages/engines.js").await;
    assert_eq!(status, 200);
    assert!(
        js.contains("compatibility"),
        "the Engine page must show compatibility"
    );
    assert!(
        js.contains("engine_id"),
        "the Engine page must ask the service for its own Engine's Models"
    );
    assert!(
        js.contains("hide"),
        "the Engine page must hide Models it cannot run"
    );
}

/// A Build's Install button (29) is offered whatever its source is: an image
/// Build pulls, an install-steps Build downloads upstream's archive and
/// unpacks it. The front end must not gate on the source kind — the service
/// decides what an install means.
#[tokio::test]
async fn the_engine_page_offers_install_for_any_build_source() {
    let svc = TestHarness::start().await;
    let (status, _, js) = text(&svc, "/js/pages/engines.js").await;
    assert_eq!(status, 200);
    assert!(
        js.contains("\"data-action\": \"install\""),
        "the Engine page has no Install button"
    );
    // Naming the source kind on the card is fine; gating the button on it
    // is not.
    for forbidden in ["canInstall", "not supported yet"] {
        assert!(
            !js.contains(forbidden),
            "the Engine page gates Install on the source kind: `{forbidden}`"
        );
    }
}

/// The Library page (08) shows, per Model, the Engines and Builds that run it
/// (installed and available), and per Family, the Engines that can run some
/// Model in it; Engines that can't are hidden entirely (ADR-0017).
#[tokio::test]
async fn the_library_page_shows_which_engines_run_each_model() {
    let svc = TestHarness::start().await;
    let (status, _, js) = text(&svc, "/js/pages/models-library.js").await;
    assert_eq!(status, 200);
    assert!(
        js.contains("model_id"),
        "each Model must ask the service which Engines run it"
    );
    assert!(
        js.contains("family_id"),
        "each Family must ask the service which Engines run it"
    );
    assert!(
        js.contains("compatBox"),
        "the Library page must render compatibility through compatBox"
    );
    for word in ["support_level", "installed"] {
        assert!(js.contains(word), "the Library page must render `{word}`");
    }
}

/// Incompatible options are greyed out, never hidden (08). The rule must cover
/// both row kinds: Engine rows (`.compat-option`) and the Build rows listed
/// under a Model (`.compat-build`), which carry `compat-<status>` straight
/// from the service. A rule scoped to `.compat-option` alone leaves the
/// incompatible Builds at full opacity.
#[tokio::test]
async fn incompatible_rows_are_greyed_out_in_both_pages() {
    let svc = TestHarness::start().await;
    for css in ["/css/pages/engines.css", "/css/pages/models.css"] {
        let (status, ct, body) = text(&svc, css).await;
        assert_eq!(status, 200);
        assert!(ct.starts_with("text/css"), "{ct}");
        assert!(
            body.contains(".compat-incompatible { opacity: .6; }"),
            "{css} must grey out every incompatible row, Build rows included"
        );
    }
    let (status, _, js) = text(&svc, "/js/pages/models-library.js").await;
    assert_eq!(status, 200);
    assert!(
        js.contains("compat-build compat-${b.status}"),
        "Build rows must carry the status class the CSS greys"
    );
}

/// An empty Library is exactly when the user needs the "why nothing here
/// runs" line (44): the editor gated the note on `models.length`, so the
/// `library_empty` note — the one the service sends precisely because the
/// Library is empty — could never appear in the one place it matters. The
/// render is guarded by the note alone; the reason text rides in the payload
/// (`POST /api/compatibility`), which the shared renderer prints verbatim.
#[tokio::test]
async fn the_profile_editor_shows_the_library_note_with_an_empty_library() {
    let svc = TestHarness::start().await;
    // The fakes' Library is empty, so the service explains the Engine's
    // answer instead of staying silent.
    let resp = svc
        .post("/api/compatibility", &json!({ "engine_id": "vllm" }))
        .await;
    assert_eq!(resp.status(), 200, "compatibility");
    let payload: Value = resp.json().await.unwrap();
    assert_eq!(
        payload["library_note"]["code"], "library_empty",
        "{payload}"
    );
    assert!(
        !payload["library_note"]["message"]
            .as_str()
            .unwrap_or("")
            .is_empty(),
        "the service must send the reason text: {payload}"
    );
    let (_, _, editor) = text(&svc, "/js/pages/launch-profiles.js").await;
    // Whitespace-insensitive: the note renders whenever the payload carries
    // one, whatever the Library's Model count.
    let flat = editor
        .split_whitespace()
        .map(|word| word.to_string())
        .collect::<Vec<String>>()
        .join(" ");
    const RENDER: &str = concat!(
        "compat?.library_note ? h(\"div\", { class: \"field\", ",
        "id: \"profile-library-note\" }, libraryNote(compat.library_note))"
    );
    assert!(
        flat.contains(RENDER),
        "the editor must render the note unconditionally"
    );
    assert!(
        !editor.contains("library_note && models.length"),
        "the note must not be gated on the Model count"
    );
    // The renderer prints that reason text, tagged with the note's code.
    let (_, _, panel) = text(&svc, "/js/models/compatibility.js").await;
    assert!(
        panel.contains("class: \"compat-library-note\", \"data-library-note\": note.code")
            && panel.contains("status(\"warn\", note.message)"),
        "the note element must carry the code and the reason text"
    );
}

/// One home for a shared class (44): the note is rendered by the shared
/// `js/models/compatibility.js`, so `.compat-library-note` is styled once, in
/// `css/components.css` — `css/pages/<page>.css` is reserved for page-specific
/// rules (`docs/dev/ARCHITECTURE.md`, "Web UI"). The app shell loads
/// `components.css` before any page, so the Engines page, the Launch Profiles
/// page (which loads `instances.css`) and the Models pages all get the styling
/// without a copy per sheet.
#[tokio::test]
async fn the_library_note_style_lives_once_in_the_shared_stylesheet() {
    let svc = TestHarness::start().await;
    const RULE: &str = ".compat-library-note";
    let mut homes = 0;
    for sheet in [
        "/css/base.css",
        "/css/tokens.css",
        "/css/components.css",
        "/css/pages/dashboard.css",
        "/css/pages/engines.css",
        "/css/pages/gateway-access.css",
        "/css/pages/instances.css",
        "/css/pages/models.css",
        "/css/pages/models-import.css",
        "/css/pages/settings.css",
        "/css/pages/setup.css",
    ] {
        let (status, ct, body) = text(&svc, sheet).await;
        assert_eq!(status, 200, "{sheet}");
        assert!(ct.starts_with("text/css"), "{sheet}: {ct}");
        homes += body.matches(RULE).count();
    }
    assert_eq!(
        homes, 1,
        "the class must be styled exactly once across the CSS tree"
    );
    let (_, _, shared) = text(&svc, "/css/components.css").await;
    assert!(
        shared.contains(".compat-library-note {"),
        "components.css must be the rule's home"
    );
    // Loaded on every page by the shell, so no page sheet needs the rule.
    let (_, ct, shell) = text(&svc, "/").await;
    assert!(ct.starts_with("text/html"), "{ct}");
    assert!(
        shell.contains("<link rel=\"stylesheet\" href=\"/css/components.css\">"),
        "the app shell must load components.css on every page"
    );
    // The note still renders through the shared renderer where it always did:
    // the Engines page's compat box and the Profile editor's note field.
    let (_, _, engines) = text(&svc, "/js/pages/engines.js").await;
    assert!(
        engines.contains("compatBox(api, { engine_id: e.id }"),
        "the Engines page lost its note"
    );
    let (_, _, editor) = text(&svc, "/js/pages/launch-profiles.js").await;
    assert!(
        editor.contains("libraryNote(compat.library_note)"),
        "the Profile editor lost its note"
    );
    for page in ["/js/pages/instances.js", "/js/pages/models-library.js"] {
        let (_, _, js) = text(&svc, page).await;
        assert!(
            !js.contains(".compat-library-note"),
            "{page} must not style the class itself"
        );
    }
}

/// The Import page (13) drives the Import API and nothing else: it asks for a
/// scan, shows what the scan detected (format, quantization, architecture,
/// size, the Family guess), confirms, corrects or skips an unsure Family, and
/// sends the import. The delete-originals box is off until the user ticks it,
/// and the page knows no Engine, Model, format or Family name — every word it
/// shows comes from the service.
#[tokio::test]
async fn the_import_page_drives_the_import_api() {
    let svc = TestHarness::start().await;
    let (status, _, js) = text(&svc, "/js/pages/models-import.js").await;
    assert_eq!(status, 200);
    assert!(js.contains("export function mount"));
    for word in [
        "/api/import/scan",
        "\"/api/import\"",
        "needs_confirmation",
        "unverified",
        "delete_originals",
        "import-delete-originals",
        "confirm-family",
        "skip-family",
        "invalid_scan_path",
        "invalid_import_request",
        "family_needs_confirmation",
        "import_failed",
        "duplicate",
        "formatName",
        "quantization",
        "architecture",
    ] {
        assert!(js.contains(word), "the Import page never uses `{word}`");
    }
    // Off by default: the box is never pre-ticked.
    assert!(
        !js.contains("checked: true"),
        "delete originals must default to off"
    );
    for forbidden in [
        "llama",
        "vulkan",
        "qwen",
        "gguf",
        "fake-engine",
        "setinterval",
    ] {
        assert!(
            !js.to_lowercase().contains(forbidden),
            "the Import page mentions `{forbidden}`: it must know no Engine, Model or format"
        );
    }
    let (status, ct, css) = text(&svc, "/css/pages/models-import.css").await;
    assert_eq!(status, 200);
    assert!(ct.starts_with("text/css"), "{ct}");
    assert!(
        css.contains("var(--"),
        "models-import.css must use the design tokens, not hard-coded colors"
    );
}

/// The Library's Provenance column (13) says where each Model came from: the
/// Hugging Face repo for a download, the folder for an import. An imported
/// Model's cell is never blank.
#[tokio::test]
async fn the_library_page_shows_where_imported_models_came_from() {
    let svc = TestHarness::start().await;
    let (status, _, js) = text(&svc, "/js/pages/models-library.js").await;
    assert_eq!(status, 200);
    for word in [
        "provenance",
        "\"imported\"",
        "source",
        "p.path",
        "data-provenance",
        "Hugging Face",
    ] {
        assert!(js.contains(word), "the Library page never renders `{word}`");
    }
}

/// EC-01 (box d): Model cards name their Model Source, the Downloader shows
/// one per job, and Discover offers a search per source — reading the list
/// and the answers from the service (`GET /api/sources`, `provenance.model_source`,
/// a download's `source`) instead of assuming Hugging Face.
#[tokio::test]
async fn the_model_pages_offer_and_show_the_model_source() {
    let svc = TestHarness::start().await;
    let (_, _, shared) = text(&svc, "/js/models/shared.js").await;
    for word in ["sourceBadge", "sourceLabel", "huggingface:"] {
        assert!(shared.contains(word), "shared.js must know `{word}`");
    }
    let (_, _, discover) = text(&svc, "/js/pages/models-discover.js").await;
    for word in [
        "api.get(\"/api/sources\")",
        "/api/sources/${encodeURIComponent(source)}/search",
        "data-source",
        "source-pick",
        "sourceBadge",
    ] {
        assert!(
            discover.contains(word),
            "Discover must offer search per source: `{word}`",
        );
    }
    assert!(
        !discover.contains("/api/sources/huggingface/search"),
        "Discover must not hard-code Hugging Face as the only source"
    );
    let (_, _, downloads) = text(&svc, "/js/pages/models-downloads.js").await;
    for word in ["Model Source", "d.source", "data-source", "sourceBadge"] {
        assert!(
            downloads.contains(word),
            "the Downloader must show a Model Source per job: `{word}`",
        );
    }
    let (_, _, library) = text(&svc, "/js/pages/models-library.js").await;
    for word in [
        "model_source",
        "sourceBadge",
        "data-model-source",
        "Direct URL",
    ] {
        assert!(
            library.contains(word),
            "the Library card must show its Model Source: `{word}`",
        );
    }
    let (status, ct, css) = text(&svc, "/css/pages/models.css").await;
    assert_eq!(status, 200);
    assert!(ct.starts_with("text/css"), "{ct}");
    for word in [".source-badge", ".source-pick.selected", "var(--storm-500)"] {
        assert!(
            css.contains(word),
            "models.css must style the Model Source chip: `{word}`",
        );
    }
}

/// The Engines page (15) shows an available update, one-click Update and
/// one-click Rollback using only the install vocabulary the control API
/// answers with (`update_available`, `available_version`, `previous_version`),
/// and asks the service to do the work: no Engine, no version number, no
/// comparison in the front-end.
#[tokio::test]
async fn the_engine_page_offers_one_click_update_and_rollback() {
    let svc = TestHarness::start().await;
    let (status, _, js) = text(&svc, "/js/pages/engines.js").await;
    assert_eq!(status, 200);
    for word in [
        "update_available",
        "available_version",
        "previous_version",
        "/builds/${b.id}/update",
        "/builds/${b.id}/rollback",
        "\"update\"",
        "\"rollback\"",
        "Update to",
        "Roll back to",
        "data-update-available",
        "inst.version ?? b.version",
    ] {
        assert!(js.contains(word), "the Engines page never uses `{word}`");
    }
    for forbidden in ["llama", "fake-engine", "gfx1200", "0.1.0", "0.2.0", "qwen"] {
        assert!(
            !js.to_lowercase().contains(forbidden),
            "the Engines page mentions `{forbidden}`: per-Engine code"
        );
    }
    let (status, ct, css) = text(&svc, "/css/pages/engines.css").await;
    assert_eq!(status, 200);
    assert!(ct.starts_with("text/css"), "{ct}");
    assert!(
        css.contains("[data-action=\"update\"]") && css.contains("[data-action=\"rollback\"]"),
        "the update and rollback buttons need a rule in engines.css"
    );
}

/// Self-update (23): Settings has a Dalinar updates card that shows the
/// release on offer and asks the service to install exactly that version;
/// the top bar shows the update notice on every page. Neither compares
/// versions or names a package: the service decides what is on offer.
#[tokio::test]
async fn settings_and_the_top_bar_show_the_self_update_notice() {
    let svc = TestHarness::start().await;
    let (status, _, settings) = text(&svc, "/js/pages/settings.js").await;
    assert_eq!(status, 200);
    assert!(
        settings.contains("mountSelfUpdateSettings"),
        "Settings never mounts the Dalinar updates card"
    );
    let (status, _, card) = text(&svc, "/js/settings/self-update.js").await;
    assert_eq!(status, 200);
    for word in [
        "\"self_update\"",
        "/api/self-update/install",
        "/api/self-update/check",
        "version: v.available.version",
        "update_available",
        "progress",
        "output",
        "/api/self-update/rollback",
        "Roll back to",
        "rollback_version",
    ] {
        assert!(
            card.contains(word),
            "the Dalinar updates card never uses `{word}`"
        );
    }
    let (status, _, topbar) = text(&svc, "/js/topbar.js").await;
    assert_eq!(status, 200);
    for word in ["\"self_update\"", "self-update-notice", "#/settings"] {
        assert!(topbar.contains(word), "the top bar never uses `{word}`");
    }
    for js in [&card, &topbar] {
        for forbidden in ["pkexec", ".pkg.tar", "vercmp", "/api/self-update/download"] {
            assert!(!js.contains(forbidden), "the UI mentions `{forbidden}`");
        }
    }
}

/// The speculative-decoding dropdown and Drafter picker (16) draw what
/// `POST /api/speculative-options` answers and know no Engine, Method or
/// flag by name, so an Engine's Methods need no UI code. The Engine page
/// downloads Paired Models and their Drafters through the download queue.
#[tokio::test]
async fn the_speculative_section_knows_only_the_manifest_schema() {
    let svc = TestHarness::start().await;
    let (status, _, page) = text(&svc, "/js/pages/launch-profiles.js").await;
    assert_eq!(status, 200);
    for word in [
        "/api/speculative-options",
        "speculative_method",
        "drafter_model_id",
    ] {
        assert!(page.contains(word), "the editor must use `{word}`");
    }
    let (status, _, js) = text(&svc, "/js/profiles/speculative.js").await;
    assert_eq!(status, 200);
    for word in [
        "needs_drafter",
        "drafters",
        "reasons",
        "available",
        "download",
        "support_level",
    ] {
        assert!(js.contains(word), "the section must render `{word}`");
    }
    for forbidden in [
        "llama",
        "fake-engine",
        "vulkan",
        "mtp",
        "eagle",
        "dflash",
        "dspark",
        "ngram",
        "n-gram",
        "draft_model",
        "--",
    ] {
        assert!(
            !js.to_lowercase().contains(forbidden),
            "the speculative section knows `{forbidden}`: per-Engine code"
        );
    }
    let (status, _, compat) = text(&svc, "/js/models/compatibility.js").await;
    assert_eq!(status, 200);
    for word in ["/api/downloads", "paired_model_id", "drafter_id"] {
        assert!(
            compat.contains(word),
            "the Engine page must download with `{word}`"
        );
    }
}

/// Convert-only Paired Models (28): the Engine page offers Convert (not
/// Download) when the service says `get: "convert"`; the Downloads page
/// shows conversions live from the `conversions` topic and asks whether to
/// keep the Source Checkpoint, Keep being the default. No Engine named.
#[tokio::test]
async fn conversions_are_offered_shown_and_ask_about_the_source() {
    let svc = TestHarness::start().await;
    let (_, _, compat) = text(&svc, "/js/models/compatibility.js").await;
    assert!(compat.contains("\"convert\"") && compat.contains("/api/conversions"));
    let (_, _, page) = text(&svc, "/js/pages/models-downloads.js").await;
    assert!(page.contains("mountConversions"));
    let (status, _, js) = text(&svc, "/js/models/conversions.js").await;
    assert_eq!(status, 200);
    for word in [
        "subscribe(\"conversions\"",
        "/source`",
        "keep-source",
        "delete-source",
        "last_line",
        "expected_output_bytes",
        "autofocus",
    ] {
        assert!(js.contains(word), "conversions.js must use `{word}`");
    }
    for engine in ["radiance", "Radiance", "rad-convert", "vLLM", "vllm"] {
        assert!(
            !js.contains(engine) && !compat.contains(engine),
            "names `{engine}`"
        );
    }
    // STD-13: the glossary's term is "Source Checkpoint", never a bare
    // "checkpoint" (GLOSSARY lists that under Avoid for Models).
    let (_, _, library) = text(&svc, "/js/pages/models-library.js").await;
    for (file, text) in [
        ("conversions.js", &js),
        ("compatibility.js", &compat),
        ("models-library.js", &library),
    ] {
        let bare = text.to_lowercase().matches("checkpoint").count();
        let termed = text.to_lowercase().matches("source checkpoint").count();
        assert_eq!(
            bare, termed,
            "{file} says \"checkpoint\" without \"Source\""
        );
    }
}

/// The editor greys out a setting that doesn't apply to the Model's family
/// and offers "<Engine> decides" for one the Engine plans itself (38),
/// from `POST /api/setting-options`; it names no Engine or family itself.
#[tokio::test]
async fn the_profile_editor_scopes_settings_from_the_service() {
    let svc = TestHarness::start().await;
    let (status, _, js) = text(&svc, "/js/pages/launch-profiles.js").await;
    assert_eq!(status, 200);
    for part in [
        "/api/setting-options",
        "engine_decides",
        "decides`",
        "data-applies",
        "applies === false",
    ] {
        assert!(js.contains(part), "the editor lacks {part:?}");
    }
    for forbidden in ["Strata", "inkling", "resident_budget"] {
        assert!(!js.contains(forbidden), "the editor knows `{forbidden}`");
    }
}

/// ui-polish-07: the Dashboard mounts the per-Instance throughput graph,
/// which fetches the backlog and layers live metrics, and the graph renders
/// its own styles.
#[tokio::test]
async fn the_dashboard_mounts_throughput_graphs() {
    let svc = TestHarness::start().await;
    let (status, _, js) = text(&svc, "/js/pages/dashboard.js").await;
    assert_eq!(status, 200);
    assert!(js.contains("mountGraph"), "dashboard.js lacks mountGraph");

    let (status, _, js) = text(&svc, "/js/dashboard/graph.js").await;
    assert_eq!(status, 200);
    for part in [
        "metrics-history",
        "instance_metrics",
        "graph-card",
        "encode",
        "decode",
        "median",
    ] {
        assert!(js.contains(part), "graph.js lacks {part:?}");
    }

    let (status, _, css) = text(&svc, "/css/pages/dashboard.css").await;
    assert_eq!(status, 200);
    for part in [".graph-grid", ".graph-line.enc", ".graph-line.dec"] {
        assert!(css.contains(part), "dashboard.css lacks {part:?}");
    }
}

/// ui-polish-08: the compatibility panel gains a caller-supplied `mode` —
/// "hide" (browsing pages) omits incompatible entries entirely, "grey" is
/// today's greyed-out-with-reason behavior. The panel must not learn any
/// per-Engine rules.
#[tokio::test]
async fn the_compatibility_panel_supports_a_hide_mode() {
    let svc = TestHarness::start().await;
    let (status, _, js) = text(&svc, "/js/models/compatibility.js").await;
    assert_eq!(status, 200);
    assert!(
        js.contains("mode = \"grey\""),
        "compatBox/optionRow must gain a mode parameter defaulting to grey"
    );
    assert!(
        js.contains("\"hide\""),
        "hide mode must be a caller-supplied option"
    );
    assert!(
        js.contains("status !== \"incompatible\""),
        "hide mode must omit incompatible entries"
    );
}

/// ui-polish-08: the Engines page hides incompatible Models.
#[tokio::test]
async fn the_engine_page_hides_incompatible_models() {
    let svc = TestHarness::start().await;
    let (status, _, js) = text(&svc, "/js/pages/engines.js").await;
    assert_eq!(status, 200);
    assert!(
        js.contains("\"hide\""),
        "the Engine page must render compatibility in hide mode"
    );
}

/// ui-polish-08: the Library page's both per-Model and per-Family boxes go
/// through the shared compatBox in hide mode, so incompatible Engines are
/// omitted from the browsing pages entirely, with no trace.
#[tokio::test]
async fn the_library_page_hides_incompatible_engines() {
    let svc = TestHarness::start().await;
    let (status, _, js) = text(&svc, "/js/pages/models-library.js").await;
    assert_eq!(status, 200);
    assert!(
        js.contains("compatBox"),
        "the Library page must render compatibility through compatBox"
    );
    assert!(
        js.contains("\"hide\""),
        "the Library page must render compatibility in hide mode"
    );
}

/// ui-polish-08 regression: the Launch Profile editor's own Engine/Model
/// pickers do not use compatBox and must keep greying incompatible choices
/// with their reason.
#[tokio::test]
async fn the_launch_profile_editor_keeps_greyed_rows() {
    let svc = TestHarness::start().await;
    let (status, _, js) = text(&svc, "/js/pages/launch-profiles.js").await;
    assert_eq!(status, 200);
    assert!(
        js.contains("greyed"),
        "the editor must still grey incompatible Engines/Models"
    );
    assert!(
        js.contains("reason"),
        "the editor must still show the reason for a greyed choice"
    );
}

/// ui-polish-09: each Model Family section renders collapsed by default —
/// Family name, Model count and disk usage visible, Model rows hidden until
/// expanded.
#[tokio::test]
async fn the_library_family_section_starts_collapsed() {
    let svc = TestHarness::start().await;
    let (status, _, js) = text(&svc, "/js/pages/models-library.js").await;
    assert_eq!(status, 200);
    assert!(
        js.contains("aria-expanded"),
        "the family toggle must expose aria-expanded"
    );
    assert!(
        js.contains("data-collapsed"),
        "the family section must carry a collapsed state"
    );
    assert!(
        js.contains("family-toggle"),
        "the family head must be expandable/collapsible"
    );
}

/// ui-polish-09: each Model row starts collapsed, expands to reveal its
/// compatible-Engines list, and keeps its actions in the collapsed row.
#[tokio::test]
async fn the_library_model_row_starts_collapsed_and_expands_to_compat() {
    let svc = TestHarness::start().await;
    let (status, _, js) = text(&svc, "/js/pages/models-library.js").await;
    assert_eq!(status, 200);
    assert!(
        js.contains("model-toggle"),
        "each Model row must have a collapse toggle"
    );
    assert!(
        js.contains("model-detail"),
        "the expanded Model detail must carry data-model-detail markup"
    );
    assert!(
        js.contains("data-action\": \"new-profile\""),
        "Create Launch Profile must stay reachable in the collapsed row"
    );
    assert!(
        js.contains("data-action\": \"delete-model\""),
        "Delete must stay reachable in the collapsed row"
    );
}

/// ui-polish-09: the Family section, when collapsed, hides its Model rows
/// and the Family-level Engines box (styling hook present).
#[tokio::test]
async fn the_library_family_section_hides_rows_when_collapsed() {
    let svc = TestHarness::start().await;
    let (status, _, css) = text(&svc, "/css/pages/models.css").await;
    assert_eq!(status, 200);
    assert!(
        css.contains(".family[data-collapsed") || css.contains(".family.collapsed"),
        "the stylesheet must hide collapsed family rows"
    );
    assert!(
        css.contains(".model-detail"),
        "the stylesheet must style the expanded model detail row"
    );
}

/// ui-polish-10: Discover groups search results Family (collapsed) → series
/// (collapsed) → exact file, and the file-list column headers (name,
/// quantization, size) toggle ascending/descending sort scoped to the
/// currently-expanded series node.
#[tokio::test]
async fn the_discover_page_groups_family_series_and_files_with_scoped_sort() {
    let svc = TestHarness::start().await;
    let (status, _, js) = text(&svc, "/js/pages/models-discover.js").await;
    assert_eq!(status, 200);
    for word in [
        "series",
        "data-org",
        "aria-expanded",
        "family-toggle",
        "series-toggle",
        "sort",
        "data-sort",
    ] {
        assert!(js.contains(word), "Discover must contain `{word}`");
    }
    // Sort headers must not live on the family/series level alone.
    assert!(
        js.contains("name") && js.contains("quantization") && js.contains("size_bytes"),
        "sortable headers must cover name, quantization and size"
    );
}

/// ui-polish-10: the search page must keep the existing `?format=` filter
/// untouched (format filtering is unaffected).
#[tokio::test]
async fn the_discover_page_keeps_the_format_filter_unaffected() {
    let svc = TestHarness::start().await;
    let (status, _, js) = text(&svc, "/js/pages/models-discover.js").await;
    assert_eq!(status, 200);
    assert!(js.contains("format"), "format filter must remain");
}

/// ui-polish-11: the Engines page's "Models this Engine runs" section renders
/// collapsed by default, expandable, with the service's rows grouped
/// Model Family -> exact file. Compatibility chrome stays hidden per ADR-0017.
#[tokio::test]
async fn the_engines_page_models_section_starts_collapsed_and_groups_by_family() {
    let svc = TestHarness::start().await;
    let (status, _, js) = text(&svc, "/js/pages/engines.js").await;
    assert_eq!(status, 200);
    assert!(
        js.contains("groupByFamily"),
        "the Models section must group rows by Family"
    );
    assert!(
        js.contains("collapse"),
        "the Models section must be collapsed by default"
    );
    let (_, _, panel) = text(&svc, "/js/models/compatibility.js").await;
    for word in ["collapse", "aria-expanded", "groupByFamily"] {
        assert!(panel.contains(word), "compatBox must support `{word}`");
    }
}

/// ui-polish-11: the Models section stylesheet must hide the body when collapsed.
#[tokio::test]
async fn the_engines_page_hides_collapsed_models_body() {
    let svc = TestHarness::start().await;
    let (status, ct, css) = text(&svc, "/css/pages/engines.css").await;
    assert_eq!(status, 200);
    assert!(ct.starts_with("text/css"), "{ct}");
    assert!(
        css.contains("[data-collapsed") && css.contains(".compat-body"),
        "engines.css must hide the collapsed Models body"
    );
}

/// ui-polish-11: the Engines page keeps the identity block, actions and the
/// compatBox call intact while the Models section collapses.
#[tokio::test]
async fn the_engines_page_identity_and_actions_stay_reachable() {
    let svc = TestHarness::start().await;
    let (_, _, js) = text(&svc, "/js/pages/engines.js").await;
    assert!(
        js.contains("Create Launch Profile"),
        "the new-profile action must remain"
    );
    assert!(
        js.contains("data-action\": \"install\""),
        "the install action must remain"
    );
    assert!(
        js.contains("compatBox(api, { engine_id: e.id }"),
        "the compat box must remain"
    );
}

/// ui-polish-11: Paired Model/Drafter download buttons show a size only when
/// the option carries one; the button must not invent one.
#[tokio::test]
async fn the_paired_download_button_shows_size_only_when_declared() {
    let svc = TestHarness::start().await;
    let (status, _, panel) = text(&svc, "/js/models/compatibility.js").await;
    assert_eq!(status, 200);
    assert!(
        panel.contains("download_bytes"),
        "paired download buttons must render a declared size"
    );
}

/// engine-catalog-freshness 01: the Engines page renders a non-blocking
/// upstream-check line (newer version + upstream link), never a button.
#[tokio::test]
async fn the_engines_page_renders_the_upstream_check_notice() {
    let svc = TestHarness::start().await;
    let (status, _, js) = text(&svc, "/js/pages/engines.js").await;
    assert_eq!(status, 200);
    assert!(
        js.contains("data-upstream-check"),
        "the upstream-check notice is not wired into the page"
    );
    assert!(js.contains("Check upstream"), "no upstream link");
    // Non-blocking: no install/update/rollback button may be named for the check.
    assert!(
        !js.contains("data-action\": \"check-upstream"),
        "the check must not be actionable"
    );

    let (status, _, css) = text(&svc, "/css/pages/engines.css").await;
    assert_eq!(status, 200);
    assert!(css.contains(".upstream-check"), "no upstream-check style");
}
