//! The "read pictures" toggle (17): a Launch Profile can read pictures when
//! the Engine supports vision (its manifest's `[vision]`) and the Model has
//! a Vision Projector in the Library, or when the Model reads pictures with
//! its own files as its Engine's Paired Model declares (Radiance, 28). The same rules back
//! `POST /api/vision-options` and the editor's greyed-out toggle, so the UI
//! and the save can't disagree.

use serde::Serialize;

use crate::catalog::manifest::EngineManifest;
use crate::library::ModelRecord;

/// What `POST /api/vision-options` answers for a draft Launch Profile.
#[derive(Serialize)]
pub struct VisionOptions {
    pub engine_id: String,
    pub model_id: String,
    /// The toggle is usable: both sides support reading pictures.
    pub enabled: bool,
    /// Why it is greyed out; absent when it is enabled.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

pub fn options(m: &EngineManifest, model: &ModelRecord) -> VisionOptions {
    // A Model that reads pictures with its own files, as this Engine's
    // Paired Model declares (Radiance's vision rows, 28): no projector.
    let own_vision = model.vision
        && model
            .paired
            .as_ref()
            .is_some_and(|p| p.engine_id == m.engine.id);
    let (enabled, reason) = if own_vision {
        (true, None)
    } else if !m.vision.supported && m.paired_models.iter().any(|p| p.vision) {
        (
            false,
            Some(format!(
                "{} can't read pictures: {} reads pictures only with its Models that have vision",
                model.name, m.engine.name
            )),
        )
    } else if !m.vision.supported {
        (
            false,
            Some(format!(
                "{} can't read pictures: its Engine has no vision support",
                model.name
            )),
        )
    } else if model.vision_projector.is_none() {
        (
            false,
            Some(format!(
                "{name} has no Vision Projector, so it can't read pictures",
                name = model.name
            )),
        )
    } else {
        (true, None)
    };
    VisionOptions {
        engine_id: m.engine.id.clone(),
        model_id: model.id.clone(),
        enabled,
        reason,
    }
}
