//! The first-run wizard (22).
//!
//! - `GET /api/setup` → whether the wizard is finished, the Library folder
//!   (and whether it was chosen), and the optional steps' state.
//! - `GET /api/setup/checks` → every Host Check (pass / warn / fail, with
//!   a `code` and the fixes that clear it), the fixes themselves (with the
//!   equivalent terminal command) and how many authentication prompts
//!   applying them takes (0 or 1). Read-only.
//! - `POST /api/setup/fixes` `{"fixes"?: [id, ...]}` (default: every fix
//!   on offer) → `{applied, checks, restart_needed}`. Every privileged fix
//!   goes into one `pkexec` run of the packaged helper: one system
//!   authentication prompt, shown and answered outside Dalinar (ADR-0009).
//!   It waits for that answer. Only from the Host (403 `host_only`): the
//!   prompt appears on the Host's screen.
//! - `POST /api/setup/complete` → finish it (409 `library_not_chosen` until
//!   a folder is saved with `PUT /api/library/root`).

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

use super::ApiError;
use crate::access::Peer;
use crate::setup::{ChecksView, FixErrorKind, FixReply, FixRunError, SetupError};
use crate::state::AppState;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/setup", get(status))
        .route("/api/setup/checks", get(checks))
        .route("/api/setup/complete", post(complete))
        .route("/api/setup/fixes", post(fixes))
}

#[derive(Serialize)]
struct SetupView {
    completed: bool,
    library: LibraryStep,
    /// The optional steps: done or not, never required.
    network_access: bool,
    /// Whether a Dalinar password exists. Only network access needs one.
    password_set: bool,
    huggingface_token_set: bool,
}

#[derive(Serialize)]
struct LibraryStep {
    root: String,
    /// False while `root` is only the offered default.
    chosen: bool,
}

fn view(state: &AppState) -> SetupView {
    SetupView {
        completed: state.setup.completed(),
        library: LibraryStep {
            root: state.setup.library_root().display().to_string(),
            chosen: state.setup.library_chosen(),
        },
        network_access: state.access.network_on(),
        password_set: state.access.password_set(),
        huggingface_token_set: state.secrets.has_huggingface_token(),
    }
}

async fn status(State(state): State<AppState>) -> Json<SetupView> {
    Json(view(&state))
}

async fn checks(State(state): State<AppState>) -> Json<ChecksView> {
    Json(state.setup.checks().await)
}

#[derive(Deserialize, Default)]
struct FixRequest {
    fixes: Option<Vec<String>>,
}

async fn fixes(
    State(state): State<AppState>,
    peer: Peer,
    body: Option<Json<FixRequest>>,
) -> Result<Json<FixReply>, ApiError> {
    if !peer.host {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "host_only",
            "fixes ask for system authentication on the Host's own screen: apply them from the \
             Host, or run the commands shown in a terminal there",
        ));
    }
    let Json(body) = body.unwrap_or_default();
    state
        .setup
        .apply_fixes(body.fixes)
        .await
        .map(Json)
        .map_err(fix_error)
}

fn fix_error(e: FixRunError) -> ApiError {
    match e {
        FixRunError::UnknownFix(id) => ApiError::new(
            StatusCode::BAD_REQUEST,
            "unknown_fix",
            format!("there is no fix `{id}`"),
        ),
        FixRunError::NotNeeded(id) => ApiError::new(
            StatusCode::CONFLICT,
            "fix_not_needed",
            format!("no Host Check needs `{}` right now", fix_name(id)),
        ),
        FixRunError::NothingToFix => ApiError::new(
            StatusCode::CONFLICT,
            "nothing_to_fix",
            "every Host Check that Dalinar can fix already passes",
        ),
        FixRunError::AlreadyRunning => ApiError::new(
            StatusCode::CONFLICT,
            "fixes_running",
            "fixes are already being applied: answer the authentication prompt on the Host",
        ),
        FixRunError::Fix(e) => {
            let (status, code) = match e.kind {
                FixErrorKind::Cancelled => (StatusCode::CONFLICT, "authentication_cancelled"),
                FixErrorKind::NotAuthorized => (StatusCode::FORBIDDEN, "authentication_failed"),
                FixErrorKind::HelperMissing => {
                    (StatusCode::INTERNAL_SERVER_ERROR, "setup_helper_missing")
                }
                FixErrorKind::PkexecMissing => {
                    (StatusCode::INTERNAL_SERVER_ERROR, "pkexec_missing")
                }
                FixErrorKind::Failed => (StatusCode::INTERNAL_SERVER_ERROR, "fix_failed"),
            };
            ApiError::new(status, code, e.message)
        }
    }
}

fn fix_name(id: crate::setup::FixId) -> String {
    serde_json::to_value(id)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

async fn complete(State(state): State<AppState>) -> Result<Json<SetupView>, ApiError> {
    let setup = state.setup.clone();
    tokio::task::spawn_blocking(move || setup.complete())
        .await
        .map_err(|e| ApiError::internal("setup_io", e.to_string()))?
        .map_err(setup_error)?;
    Ok(Json(view(&state)))
}

pub(super) fn setup_error(e: SetupError) -> ApiError {
    match e {
        SetupError::LibraryNotChosen => ApiError::new(
            StatusCode::CONFLICT,
            "library_not_chosen",
            "choose the Model Library folder first: every Model is stored there",
        ),
        SetupError::Io(m) => ApiError::internal("setup_io", m),
    }
}
