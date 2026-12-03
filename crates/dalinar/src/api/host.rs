//! `GET /api/host`: the Host's Devices and RAM.

use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};

use super::ApiError;
use crate::devices::view::HostView;
use crate::state::AppState;

pub fn routes() -> Router<AppState> {
    Router::new().route("/api/host", get(get_host))
}

async fn get_host(State(state): State<AppState>) -> Result<Json<HostView>, ApiError> {
    let probe = state.device_probe.clone();
    let snapshot = tokio::task::spawn_blocking(move || probe.snapshot())
        .await
        .map_err(|e| ApiError::internal("device_probe_failed", e.to_string()))?
        .map_err(|e| ApiError::internal("device_probe_failed", e.to_string()))?;
    Ok(Json(HostView::from(&snapshot)))
}
