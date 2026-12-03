//! `POST /api/device-options` (10): which Devices the Launch Profile editor
//! may choose for an Engine Build, whether several may be chosen, and the
//! Split Modes valid for the chosen set (the rest with the reasons they are
//! greyed out). Reads the Host live; changes nothing.

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::post;
use axum::{Json, Router};

use super::ApiError;
use crate::placement::view::{DeviceChoice, DeviceOptions};
use crate::state::AppState;

pub fn routes() -> Router<AppState> {
    Router::new().route("/api/device-options", post(device_options))
}

async fn device_options(
    State(state): State<AppState>,
    Json(choice): Json<DeviceChoice>,
) -> Result<Json<DeviceOptions>, ApiError> {
    let invalid =
        |code, message: String| ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, code, message);
    state.catalog.engine(&choice.engine_id).ok_or_else(|| {
        invalid(
            "engine_not_found",
            format!("No Engine `{}` in the Engine Catalog", choice.engine_id),
        )
    })?;
    let m = state.catalog.manifest(&choice.engine_id).ok_or_else(|| {
        invalid(
            "engine_unavailable",
            format!(
                "Engine `{}` is unavailable: its manifest is invalid",
                choice.engine_id
            ),
        )
    })?;
    let build = m
        .builds
        .iter()
        .find(|b| b.id == choice.build_id)
        .ok_or_else(|| {
            invalid(
                "build_not_found",
                format!("{} has no Build `{}`", m.engine.name, choice.build_id),
            )
        })?;
    let build = &state.installer.effective_build(&m.engine.id, build);
    let probe = state.device_probe.clone();
    let host = tokio::task::spawn_blocking(move || probe.snapshot())
        .await
        .map_err(|e| ApiError::internal("device_probe_failed", e.to_string()))?
        .map_err(|e| ApiError::internal("device_probe_failed", e.to_string()))?;
    let mut chosen = Vec::new();
    for id in &choice.devices {
        let d =
            host.devices.iter().find(|d| &d.id == id).ok_or_else(|| {
                invalid("device_not_found", format!("No Device `{id}` on this Host"))
            })?;
        chosen.push(d.clone());
    }
    Ok(Json(DeviceOptions::new(
        m,
        build,
        &host,
        &chosen,
        choice.split_mode.as_deref(),
    )))
}
