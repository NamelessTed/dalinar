//! Conversions (28): `GET /api/conversions`, `POST /api/conversions
//! {engine_id, paired_model_id}` (202: download the checkpoint and convert
//! it), `POST /api/conversions/{id}/source {keep, confirm?}` (the answer to
//! "keep the source checkpoint?"; deleting follows the Library's deletion
//! rules), `POST /api/conversions/{id}/cancel`, `DELETE
//! /api/conversions/{id}` (dismiss a finished one).

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;

use super::ApiError;
use crate::converter::{
    ControlError, ConversionState, ConversionView, ConversionsView, SourceDecision, StartError,
};
use crate::downloads::StartError as DownloadStartError;
use crate::state::AppState;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/conversions", get(list).post(start))
        .route("/api/conversions/{id}", axum::routing::delete(dismiss))
        .route("/api/conversions/{id}/cancel", post(cancel))
        .route("/api/conversions/{id}/source", post(source))
}

async fn list(State(state): State<AppState>) -> Json<ConversionsView> {
    Json(state.converter.view())
}

#[derive(Deserialize)]
struct Start {
    engine_id: String,
    paired_model_id: String,
}

async fn start(
    State(state): State<AppState>,
    Json(body): Json<Start>,
) -> Result<(StatusCode, Json<ConversionView>), ApiError> {
    let view = state
        .converter
        .start(&body.engine_id, &body.paired_model_id)
        .await
        .map_err(|e| match e {
            StartError::EngineNotFound(m) => {
                ApiError::new(StatusCode::NOT_FOUND, "engine_not_found", m)
            }
            StartError::PairedModelNotFound(m) => {
                ApiError::new(StatusCode::NOT_FOUND, "paired_model_not_found", m)
            }
            StartError::Preconverted(m) => {
                ApiError::new(StatusCode::CONFLICT, "preconverted_available", m)
            }
            StartError::BuildNotInstalled(m) => {
                ApiError::new(StatusCode::CONFLICT, "build_not_installed", m)
            }
            StartError::AlreadyConverting(id) => ApiError::new(
                StatusCode::CONFLICT,
                "already_converting",
                format!("this Model is already being converted ({id})"),
            ),
            StartError::Download(e) => download_error(e),
        })?;
    Ok((StatusCode::ACCEPTED, Json(view)))
}

fn download_error(e: DownloadStartError) -> ApiError {
    match e {
        DownloadStartError::Source(e) => super::sources::source_error(e),
        DownloadStartError::ChecksumUnavailable => ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "checksum_unavailable",
            "the source publishes no checksum for a file of the checkpoint, so it can't be verified",
        ),
        DownloadStartError::ModelNotFound => ApiError::new(
            StatusCode::NOT_FOUND,
            "model_not_found",
            "the checkpoint's repo has no files",
        ),
        DownloadStartError::FormatUnsupported(m) => {
            ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, "unsupported_source", m)
        }
        other => ApiError::internal("download_failed", format!("{other:?}")),
    }
}

#[derive(Deserialize)]
struct SourceAnswer {
    keep: bool,
    /// Delete the checkpoint even though Launch Profiles point at it.
    #[serde(default)]
    confirm: bool,
}

async fn source(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<SourceAnswer>,
) -> Result<Json<ConversionView>, ApiError> {
    let c = state.converter.get(&id).ok_or_else(|| not_found(&id))?;
    if c.state != ConversionState::Completed {
        return Err(invalid_state(c.state));
    }
    if !body.keep && c.source_decision != Some(SourceDecision::Deleted) {
        for s in &c.sources {
            let Some(model_id) = &s.model_id else {
                continue;
            };
            if state.library.model(model_id).is_none() {
                continue; // already gone (another conversion's answer)
            }
            super::deletion::remove(
                state.clone(),
                super::deletion::Target::Model {
                    id: model_id.clone(),
                },
                body.confirm,
            )
            .await?;
        }
    }
    state
        .converter
        .decide(&id, body.keep)
        .map(Json)
        .map_err(|e| control_error(&id, e))
}

async fn cancel(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<ConversionView>, ApiError> {
    state
        .converter
        .cancel(&id)
        .await
        .map(Json)
        .map_err(|e| control_error(&id, e))
}

async fn dismiss(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    state
        .converter
        .dismiss(&id)
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(|e| control_error(&id, e))
}

fn control_error(id: &str, e: ControlError) -> ApiError {
    match e {
        ControlError::NotFound => not_found(id),
        ControlError::InvalidState(s) => invalid_state(s),
    }
}

fn not_found(id: &str) -> ApiError {
    ApiError::new(
        StatusCode::NOT_FOUND,
        "conversion_not_found",
        format!("No conversion `{id}`"),
    )
}

fn invalid_state(s: ConversionState) -> ApiError {
    ApiError::new(
        StatusCode::CONFLICT,
        "invalid_state",
        format!("not possible while the conversion is {s:?}").to_lowercase(),
    )
}
