//! `POST /api/setting-options` (38): how each of an Engine's settings
//! stands for a draft Launch Profile `{engine_id, model_id?, settings?}`:
//! the value it takes from the Model (Strata's family and size), whether
//! it applies to the family the Profile runs (`applies_to`), which enum
//! options do, and whether the Engine decides it when left alone
//! (`engine_decides`). The editor greys out what doesn't apply; the launch
//! never sends it. Changes nothing.

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::post;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

use super::ApiError;
use crate::catalog::launch::{self, SettingValues};
use crate::catalog::view::{SettingOptionView, SplitModeOptionView};
use crate::state::AppState;

pub fn routes() -> Router<AppState> {
    Router::new().route("/api/setting-options", post(options))
}

/// Other fields of a draft Launch Profile are accepted and ignored, so the
/// editor can send the body it would save.
#[derive(Deserialize)]
struct Request {
    engine_id: String,
    #[serde(default)]
    model_id: Option<String>,
    #[serde(default)]
    settings: SettingValues,
    /// The editor's placement answer (the Split Mode `POST /api/device-options`
    /// returned), if any; the manifest's first answers when unset (EC-08).
    /// It must name one of the manifest's Split Modes (400 otherwise).
    #[serde(default)]
    split_mode: Option<String>,
}

#[derive(Serialize)]
struct Reply {
    engine_id: String,
    model_id: Option<String>,
    /// The route's shape lives in `catalog/view.rs` (48, ARCHITECTURE
    /// "Adding a route group" step 4); `launch.rs` only renders it.
    settings: Vec<SettingOptionView>,
    /// EC-08: every Split Mode with the conflict reason choosing it would
    /// hit, so the editor can grey the row out too.
    split_modes: Vec<SplitModeOptionView>,
}

async fn options(
    State(state): State<AppState>,
    Json(req): Json<Request>,
) -> Result<Json<Reply>, ApiError> {
    let m = state
        .catalog
        .manifest(&req.engine_id)
        .cloned()
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::NOT_FOUND,
                "engine_not_found",
                format!("No available Engine `{}`", req.engine_id),
            )
        })?;
    // Spec review (the ec-08 area): the editor's Split Mode answer must
    // name one of the Engine's declared Split Modes — the manifest's strict
    // style, like the conflict sides. An unknown id is refused instead of
    // being read as "no split-mode conflict side active".
    if let Some(asked) = req.split_mode.as_deref()
        && !m.multi_device.split_modes.iter().any(|s| s.id == asked)
    {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid_split_mode",
            format!("{} has no Split Mode `{asked}`", m.engine.name),
        ));
    }
    // (EC-08 batch 2a) The Model the editor is judging: its own stated
    // architecture and quantization make a `kind = "model"` conflict side
    // active or not, so the record is kept, not just its defaults.
    let model = match &req.model_id {
        None => None,
        Some(id) => {
            let (library, id) = (state.library.clone(), id.clone());
            let model = tokio::task::spawn_blocking(move || library.model(&id))
                .await
                .map_err(|e| ApiError::internal("internal", e.to_string()))?
                .ok_or_else(|| {
                    ApiError::new(
                        StatusCode::NOT_FOUND,
                        "model_not_found",
                        "No such Model in the Model Library",
                    )
                })?;
            Some(model.record)
        }
    };
    let from_model = match &model {
        None => SettingValues::new(),
        Some(record) => launch::model_defaults(&m, record),
    };
    // EC-08: the Split Mode the launch would run — the editor's answer,
    // else the manifest's first — judges `kind = "split_mode"` sides.
    let asked_split: Option<&str> = req.split_mode.as_deref();
    let split = match &asked_split {
        Some(_) => asked_split,
        None => launch::default_split_mode(&m),
    };
    Ok(Json(Reply {
        settings: launch::setting_states(&m, &from_model, &req.settings, split, model.as_ref())
            .iter()
            .map(SettingOptionView::from)
            .collect(),
        split_modes: launch::split_mode_states(&m, &from_model, &req.settings, model.as_ref())
            .iter()
            .map(SplitModeOptionView::from)
            .collect(),
        engine_id: req.engine_id,
        model_id: req.model_id,
    }))
}
