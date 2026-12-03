//! Self-Update (23): `GET /api/self-update`, `POST /api/self-update/check`,
//! `POST /api/self-update/install {"version"}` (the user's approval),
//! `POST /api/self-update/rollback` (the user's approval).
//!
//! Only the Host may approve (403 `host_only`): the install raises an
//! administrator prompt on the Host's screen.
//!
//! The install route takes the version the user approved and nothing else:
//! no path, no file name, no argument reaches the installer from here.

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;

use crate::access::Peer;
use crate::api::ApiError;
use crate::self_update::{SelfUpdateError, SelfUpdateView};
use crate::state::AppState;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/self-update", get(get_view))
        .route("/api/self-update/check", post(check))
        .route("/api/self-update/install", post(install))
        .route("/api/self-update/rollback", post(rollback))
}

async fn get_view(State(state): State<AppState>) -> Json<SelfUpdateView> {
    Json(state.self_update.view())
}

async fn check(
    State(state): State<AppState>,
) -> Result<(StatusCode, Json<SelfUpdateView>), ApiError> {
    let view = state.self_update.check().map_err(refusal)?;
    Ok((StatusCode::ACCEPTED, Json(view)))
}

#[derive(Deserialize)]
struct Approval {
    version: Option<String>,
}

async fn install(
    State(state): State<AppState>,
    peer: Peer,
    body: Option<Json<Approval>>,
) -> Result<(StatusCode, Json<SelfUpdateView>), ApiError> {
    // The install asks for administrator authentication on the Host's own
    // screen: a prompt the person there didn't start would be phishing, so
    // only the Host approves (SPEC-C-12), as with the first-run fixes.
    if !peer.host {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "host_only",
            "installing an update asks for administrator authentication on the Host's own \
             screen: approve it from the Host",
        ));
    }
    let version = body
        .and_then(|Json(a)| a.version)
        .filter(|v| !v.is_empty())
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::BAD_REQUEST,
                "version_required",
                "name the version you approve: {\"version\": \"…\"}",
            )
        })?;
    let view = state.self_update.approve(&version).map_err(refusal)?;
    Ok((StatusCode::ACCEPTED, Json(view)))
}

async fn rollback(
    State(state): State<AppState>,
    peer: Peer,
) -> Result<(StatusCode, Json<SelfUpdateView>), ApiError> {
    // The rollback action raises the same administrator-authentication
    // prompt as a normal install: only the Host asks for it (SPEC-C-12).
    if !peer.host {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "host_only",
            "rolling back an update asks for administrator authentication on the Host's own \
             screen: approve it from the Host",
        ));
    }
    let view = state.self_update.rollback().map_err(refusal)?;
    Ok((StatusCode::ACCEPTED, Json(view)))
}

fn refusal(e: SelfUpdateError) -> ApiError {
    let conflict = |code, message: String| ApiError::new(StatusCode::CONFLICT, code, message);
    match e {
        SelfUpdateError::NotConfigured(why) => conflict(
            "self_update_not_configured",
            format!("Self-update is not set up: {why}"),
        ),
        SelfUpdateError::Busy(state) => conflict(
            "self_update_busy",
            format!("Self-update is busy ({state:?})"),
        ),
        SelfUpdateError::NoUpdate => conflict(
            "no_update_available",
            "No newer release is on offer; check first".to_owned(),
        ),
        SelfUpdateError::VersionMismatch { approved, offered } => conflict(
            "update_version_mismatch",
            format!("{approved} is not the release on offer ({offered})"),
        ),
        SelfUpdateError::NoRollback => conflict(
            "no_rollback_available",
            "No rollback generation is cached; the previous version was not kept".to_owned(),
        ),
        SelfUpdateError::RollbackWriteFailed(why) => conflict(
            "rollback_failed",
            format!("Could not write the resume file: {why}"),
        ),
    }
}
