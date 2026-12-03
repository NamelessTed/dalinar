//! EC-01 / 59 unit tests for the production Model Source adapter: Hugging
//! Face is the only one Dalinar ships. URL shapes are proven by the
//! integration tests' `provenance.url`, not here (no network in unit tests).

use dalinar::model_source::ModelSource;
use dalinar::model_source::SourceName;
use dalinar::model_source::huggingface::HuggingFace;

#[test]
fn hugging_face_is_the_only_source_name() {
    // Ticket 59: the four non-canonical sources researched for EC-01 (an
    // Hugging Face mirror, ModelScope, Civitai, OCI `ai/*` repos) were
    // removed — no manifest ever bundled a reference to them.
    assert_eq!(HuggingFace::new().source_name(), SourceName::Huggingface);
    assert_eq!(
        SourceName::parse("huggingface"),
        Some(SourceName::Huggingface)
    );
    for removed in ["hf_mirror", "modelscope", "civitai", "oci"] {
        assert_eq!(
            SourceName::parse(removed),
            None,
            "`{removed}` must no longer parse as a Model Source"
        );
    }
}

#[test]
fn the_hf_token_only_travels_to_the_hub() {
    assert!(SourceName::Huggingface.takes_huggingface_token());
}
