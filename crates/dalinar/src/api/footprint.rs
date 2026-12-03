//! Footprint Estimates (09): `POST /api/footprint-estimates` for a draft
//! Launch Profile (what the editor has, saved or not) and
//! `GET /api/launch-profiles/{id}/footprint-estimate` for a saved one. Both
//! read the Host live; neither changes anything, and nothing here ever
//! refuses a launch — warnings are part of the answer.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};

use super::ApiError;
use crate::footprint::view::FootprintView;
use crate::footprint::{Draft, EstimateError};
use crate::state::AppState;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/footprint-estimates", post(estimate_draft))
        .route(
            "/api/launch-profiles/{id}/footprint-estimate",
            get(estimate_profile),
        )
}

async fn estimate_draft(
    State(state): State<AppState>,
    Json(draft): Json<Draft>,
) -> Result<Json<FootprintView>, ApiError> {
    estimate(&state, draft).await
}

async fn estimate_profile(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<FootprintView>, ApiError> {
    let profile = state.profiles.get(&id).ok_or_else(|| {
        ApiError::new(
            StatusCode::NOT_FOUND,
            "profile_not_found",
            format!("No Launch Profile `{id}`"),
        )
    })?;
    estimate(&state, Draft::from(&profile)).await
}

async fn estimate(state: &AppState, draft: Draft) -> Result<Json<FootprintView>, ApiError> {
    let estimator = state.footprint.clone();
    tokio::task::spawn_blocking(move || estimator.estimate(&draft))
        .await
        .map_err(|e| ApiError::internal("internal", e.to_string()))?
        .map(Json)
        .map_err(|e| match e {
            EstimateError::Invalid { code, message } => {
                ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, code, message)
            }
            EstimateError::Io(m) => ApiError::internal("device_probe_failed", m),
        })
}
