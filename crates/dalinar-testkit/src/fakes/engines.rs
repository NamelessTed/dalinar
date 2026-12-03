//! The test-only fake Engine: an Engine Manifest for an Engine that speaks
//! the OpenAI API (`crates/dalinar-testkit/engines/fake-engine.toml`).
//!
//! ```ignore
//! let svc = TestHarness::builder().fake_engine().start().await;
//! // or, to test a manifest rule, start from the fake and break one thing:
//! let broken = fake_engine_with(|m| m.replace("version = \"0.1.0\"", "version = \"latest\""));
//! let svc = TestHarness::builder().engine_manifest(broken).start().await;
//! ```

use dalinar::catalog::ManifestFile;

pub const FAKE_ENGINE_ID: &str = "fake-engine";

/// The fake Engine's manifest source.
pub const FAKE_ENGINE_MANIFEST: &str = include_str!("../../engines/fake-engine.toml");

/// The fake Engine's manifest as `fake-engine.toml`.
pub fn fake_engine() -> ManifestFile {
    ManifestFile::new(format!("{FAKE_ENGINE_ID}.toml"), FAKE_ENGINE_MANIFEST)
}

/// The fake Engine's manifest after a text edit, still as `fake-engine.toml`.
/// Panics if the edit changed nothing (a stale `replace` pattern would
/// otherwise make a validation test pass for the wrong reason).
pub fn fake_engine_with(edit: impl FnOnce(String) -> String) -> ManifestFile {
    let edited = edit(FAKE_ENGINE_MANIFEST.to_owned());
    assert_ne!(
        edited, FAKE_ENGINE_MANIFEST,
        "the edit didn't change the fake manifest"
    );
    ManifestFile::new(format!("{FAKE_ENGINE_ID}.toml"), edited)
}
