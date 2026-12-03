//! `POST /api/compatibility` (08): the Compatibility Resolver in both
//! directions — Engine → Models, Model → Engines, Family → Engines. Reads
//! the Engine Catalog, the Model Library and the Host live; changes
//! nothing. Incompatible options come back with reasons, never hidden.

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::post;
use axum::{Json, Router};

use super::ApiError;
use crate::compatibility::CompatError;
use crate::compatibility::view::{CompatRequest, CompatibilityReply};
use crate::state::AppState;

pub fn routes() -> Router<AppState> {
    Router::new().route("/api/compatibility", post(compatibility))
}

async fn compatibility(
    State(state): State<AppState>,
    Json(req): Json<CompatRequest>,
) -> Result<Json<CompatibilityReply>, ApiError> {
    let probe = state.device_probe.clone();
    let host = tokio::task::spawn_blocking(move || probe.snapshot())
        .await
        .map_err(|e| ApiError::internal("device_probe_failed", e.to_string()))?
        .map_err(|e| ApiError::internal("device_probe_failed", e.to_string()))?;
    state
        .compatibility
        .reply(&req, &host)
        .map(Json)
        .map_err(|e| match e {
            CompatError::NotFound(code, message) => {
                ApiError::new(StatusCode::NOT_FOUND, code, message)
            }
            CompatError::Unprocessable(code, message) => {
                ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, code, message)
            }
            CompatError::Probe(message) => ApiError::internal("device_probe_failed", message),
        })
}
