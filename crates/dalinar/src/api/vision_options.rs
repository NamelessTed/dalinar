//! `POST /api/vision-options` (17): the "read pictures" toggle for a draft
//! Launch Profile `{engine_id, build_id?, model_id}` — whether the Model has
//! a Vision Projector and the Engine supports vision, with the reason the
//! toggle is greyed out. Changes nothing.

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::post;
use axum::{Json, Router};
use serde::Deserialize;

use super::ApiError;
use crate::compatibility::CompatError;
use crate::compatibility::vision::VisionOptions;
use crate::state::AppState;

pub fn routes() -> Router<AppState> {
    Router::new().route("/api/vision-options", post(options))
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
) -> Result<Json<VisionOptions>, ApiError> {
    let compat = state.compatibility.clone();
    tokio::task::spawn_blocking(move || {
        compat.vision_options(&req.engine_id, req.build_id.as_deref(), &req.model_id)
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
