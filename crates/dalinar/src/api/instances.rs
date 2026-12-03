//! Instances: `GET /api/instances`, `POST /api/instances` (start a Launch
//! Profile, 202), `GET /api/instances/{id}`, `POST .../stop` (202),
//! `GET .../log`, `POST .../test-prompt`, `POST /api/instances/kill-all`
//! (202, stops every active Instance). State is live on the `instances`
//! topic, new log lines on `instance_log`.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

use super::ApiError;
use crate::instances::InstanceError;
use crate::instances::metrics_history::MetricsHistoryView;
use crate::instances::view::{InstanceView, InstancesView, LogView, TestPromptReply};
use crate::state::AppState;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/instances", get(list).post(start))
        .route("/api/instances/kill-all", post(kill_all))
        .route("/api/instances/{id}", get(one).delete(dismiss))
        .route("/api/instances/{id}/stop", post(stop))
        .route("/api/instances/{id}/log", get(log))
        .route("/api/instances/{id}/metrics-history", get(metrics_history))
        .route("/api/instances/{id}/test-prompt", post(test_prompt))
}

async fn list(State(state): State<AppState>) -> Json<InstancesView> {
    Json(state.instances.view())
}

#[derive(Serialize)]
struct KillAllReply {
    /// The Instances being stopped.
    instance_ids: Vec<String>,
}

async fn kill_all(State(state): State<AppState>) -> (StatusCode, Json<KillAllReply>) {
    let instance_ids = state.instances.kill_all();
    (StatusCode::ACCEPTED, Json(KillAllReply { instance_ids }))
}

async fn one(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<InstanceView>, ApiError> {
    state
        .instances
        .instance(&id)
        .map(Json)
        .ok_or_else(|| api_error(InstanceError::NotFound))
}

async fn dismiss(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    state.instances.dismiss(&id).map_err(api_error)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StartRequest {
    launch_profile_id: String,
}

async fn start(
    State(state): State<AppState>,
    Json(req): Json<StartRequest>,
) -> Result<(StatusCode, Json<InstanceView>), ApiError> {
    let view = state
        .instances
        .start(&req.launch_profile_id)
        .await
        .map_err(api_error)?;
    Ok((StatusCode::ACCEPTED, Json(view)))
}

async fn stop(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<(StatusCode, Json<InstanceView>), ApiError> {
    let view = state.instances.stop(&id).map_err(api_error)?;
    Ok((StatusCode::ACCEPTED, Json(view)))
}

async fn log(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<LogView>, ApiError> {
    state
        .instances
        .log(&id)
        .map(Json)
        .ok_or_else(|| api_error(InstanceError::NotFound))
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct TestPromptRequest {
    #[serde(default)]
    prompt: Option<String>,
}

async fn metrics_history(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<MetricsHistoryView>, ApiError> {
    state
        .instances
        .metrics_history(&id)
        .map(Json)
        .ok_or_else(|| api_error(InstanceError::NotFound))
}

async fn test_prompt(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Option<Json<TestPromptRequest>>,
) -> Result<Json<TestPromptReply>, ApiError> {
    let prompt = body.and_then(|Json(b)| b.prompt);
    state
        .instances
        .test_prompt(&id, prompt)
        .await
        .map(Json)
        .map_err(api_error)
}

fn api_error(e: InstanceError) -> ApiError {
    use StatusCode as S;
    match e {
        InstanceError::ProfileNotFound => {
            ApiError::new(S::NOT_FOUND, "profile_not_found", "No such Launch Profile")
        }
        InstanceError::AlreadyRunning(id) => ApiError::new(
            S::CONFLICT,
            "already_running",
            format!("This Launch Profile is already running as Instance {id}"),
        ),
        InstanceError::CantLaunch { code, message } => ApiError::new(S::CONFLICT, code, message),
        InstanceError::NotFound => {
            ApiError::new(S::NOT_FOUND, "instance_not_found", "No such Instance")
        }
        InstanceError::Active(state) => ApiError::new(
            S::CONFLICT,
            "instance_active",
            format!(
                "The Instance is {}; stop it before dismissing",
                state_name(state)
            ),
        ),
        InstanceError::NotRunning(state) => ApiError::new(
            S::CONFLICT,
            "not_running",
            format!("The Instance has already ended ({})", state_name(state)),
        ),
        InstanceError::NotReady(state) => ApiError::new(
            S::CONFLICT,
            "instance_not_ready",
            format!(
                "The Instance is {}; a test prompt needs it ready",
                state_name(state)
            ),
        ),
    }
}

fn state_name(s: crate::instances::view::InstanceState) -> String {
    serde_json::to_value(s)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}
