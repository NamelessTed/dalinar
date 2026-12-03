//! `POST /api/speculative-options` (16): the speculative-decoding dropdown
//! for a draft Launch Profile `{engine_id, build_id?, model_id}`. Off, then
//! each of the Engine's Speculative Methods with whether this Model can use
//! it (and why not), and for Methods that need a Drafter, the Drafters for
//! the Model's Family: in the Library, or downloadable from the manifest.
//! Changes nothing.

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::post;
use axum::{Json, Router};
use serde::Deserialize;

use super::ApiError;
use crate::compatibility::CompatError;
use crate::compatibility::speculative::SpeculativeOptions;
use crate::state::AppState;

pub fn routes() -> Router<AppState> {
    Router::new().route("/api/speculative-options", post(options))
}

/// Other fields of a draft Launch Profile are accepted and ignored, so the
/// editor can send the body it would save.
#[derive(Deserialize)]
struct Request {
    engine_id: String,
    #[serde(default)]
    build_id: Option<String>,
    model_id: String,
}

async fn options(
    State(state): State<AppState>,
    Json(req): Json<Request>,
) -> Result<Json<SpeculativeOptions>, ApiError> {
    let compat = state.compatibility.clone();
    tokio::task::spawn_blocking(move || {
        compat.speculative_options(&req.engine_id, req.build_id.as_deref(), &req.model_id)
    })
    .await
    .map_err(|e| ApiError::internal("internal", e.to_string()))?
    .map(Json)
    .map_err(|e| match e {
        CompatError::NotFound(code, message) => ApiError::new(StatusCode::NOT_FOUND, code, message),
        CompatError::Unprocessable(code, message) => {
            ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, code, message)
        }
        CompatError::Probe(message) => ApiError::internal("device_probe_failed", message),
    })
}
