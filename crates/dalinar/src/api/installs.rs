//! Installing and uninstalling Engine Builds:
//! `POST /api/engines/{id}/builds/{build}/install` (202, progress on the
//! `engines` topic) and `DELETE /api/engines/{id}/builds/{build}/install`
//! (removes the image, returns the space freed).

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::post;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

use super::ApiError;
use super::deletion;
use super::deletion::Target;
use crate::installer::view::BuildInstallView;
use crate::profiles::view::AffectedProfile;
use crate::state::AppState;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/engines/{id}/builds/{build}/install",
            post(install).delete(uninstall),
        )
        .route("/api/engines/{id}/builds/{build}/update", post(update))
        .route("/api/engines/{id}/builds/{build}/rollback", post(rollback))
}

#[derive(Serialize)]
struct InstallReply {
    engine_id: String,
    build_id: String,
    install: BuildInstallView,
}

#[derive(Serialize)]
struct UninstallReply {
    engine_id: String,
    build_id: String,
    freed_bytes: u64,
    /// The Launch Profiles this uninstall left broken (14). They are still
    /// saved and heal themselves when the Build is installed again.
    broken_profiles: Vec<AffectedProfile>,
}

async fn install(
    State(state): State<AppState>,
    Path((id, build)): Path<(String, String)>,
) -> Result<(StatusCode, Json<InstallReply>), ApiError> {
    // A Build that doesn't run on this Host (wrong architecture, or the
    // wrong number of Devices) is refused before anything is pulled (ticket 02).
    let probe = state.device_probe.clone();
    let host = tokio::task::spawn_blocking(move || probe.snapshot())
        .await
        .map_err(|e| ApiError::internal("device_probe_failed", e.to_string()))?
        .map_err(|e| ApiError::internal("device_probe_failed", e.to_string()))?;
    if let Some(reason) = state.compatibility.build_refusal(&id, &build, &host) {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "build_unavailable",
            reason,
        ));
    }
    let install = state
        .installer
        .install(&id, &build)
        .map_err(|e| deletion::install_error(e, &id, &build))?;
    Ok((
        StatusCode::ACCEPTED,
        Json(InstallReply {
            engine_id: id,
            build_id: build,
            install,
        }),
    ))
}

/// `POST .../update`: install the newly pinned version, keeping the previous
/// one on disk (ticket 15).
async fn update(
    State(state): State<AppState>,
    Path((id, build)): Path<(String, String)>,
) -> Result<(StatusCode, Json<InstallReply>), ApiError> {
    let install = state
        .installer
        .update(&id, &build)
        .map_err(|e| deletion::install_error(e, &id, &build))?;
    Ok((
        StatusCode::ACCEPTED,
        Json(InstallReply {
            engine_id: id,
            build_id: build,
            install,
        }),
    ))
}

/// `POST .../rollback`: switch back to the newest kept version (ticket 15).
async fn rollback(
    State(state): State<AppState>,
    Path((id, build)): Path<(String, String)>,
) -> Result<Json<InstallReply>, ApiError> {
    let install = state
        .installer
        .rollback(&id, &build)
        .map_err(|e| deletion::install_error(e, &id, &build))?;
    Ok(Json(InstallReply {
        engine_id: id,
        build_id: build,
        install,
    }))
}

/// `?confirm=true`: uninstall even though Launch Profiles point at the Build.
#[derive(Deserialize)]
struct UninstallQuery {
    #[serde(default)]
    confirm: bool,
}

/// Uninstall an Engine Build (14).
///
/// Refused while an Instance runs on it, naming that Instance. Otherwise
/// every Launch Profile that points at the Build is listed first, so the
/// user knows what breaking it means; with `?confirm=true` the image really
/// goes and those Profiles are marked broken rather than deleted.
async fn uninstall(
    State(state): State<AppState>,
    Path((id, build)): Path<(String, String)>,
    Query(query): Query<UninstallQuery>,
) -> Result<Json<UninstallReply>, ApiError> {
    let removed = deletion::remove(
        state,
        Target::Build {
            engine: id.clone(),
            build: build.clone(),
        },
        query.confirm,
    )
    .await?;
    Ok(Json(UninstallReply {
        engine_id: id,
        build_id: build,
        freed_bytes: removed.freed_bytes,
        broken_profiles: AffectedProfile::all(&removed.affected),
    }))
}
