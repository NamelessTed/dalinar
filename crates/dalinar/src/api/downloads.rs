//! The download queue.
//!
//! - `GET /api/downloads`: every download, oldest first.
//! - `POST /api/downloads` `{repo_id, file}`: queue a Model from Hugging Face
//!   (202; it starts when a slot is free; progress goes to the `downloads`
//!   topic). `{engine_id, paired_model_id, drafter_id?}` instead queues one
//!   of an Engine Manifest's Paired Models (or one of its Drafters) from
//!   wherever the manifest says it lives (16).
//! - `POST /api/downloads/{id}/pause|resume|cancel`: control one download
//!   (200 with its new state). Cancel deletes its partial files.
//! - `DELETE /api/downloads/{id}`: dismiss a finished download (204).

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::Deserialize;

use super::ApiError;
use super::sources::source_error;
use crate::downloads::{
    ControlError, DownloadSettingsView, DownloadView, DownloadsView, SettingsError, StartError,
};
use crate::state::AppState;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/downloads", get(list).post(start))
        .route(
            "/api/downloads/settings",
            get(get_settings).put(put_settings),
        )
        .route("/api/downloads/{id}", delete(dismiss))
        .route("/api/downloads/{id}/pause", post(pause))
        .route("/api/downloads/{id}/resume", post(resume))
        .route("/api/downloads/{id}/cancel", post(cancel))
}

/// Body of `PUT /api/downloads/settings` (34).
#[derive(Deserialize)]
struct UpdateSettings {
    max_concurrent: usize,
    #[serde(default)]
    bandwidth_limit_mbps: Option<f64>,
}

async fn get_settings(State(state): State<AppState>) -> Json<DownloadSettingsView> {
    Json(state.downloads.settings())
}

async fn put_settings(
    State(state): State<AppState>,
    Json(body): Json<UpdateSettings>,
) -> Result<Json<DownloadSettingsView>, ApiError> {
    state
        .downloads
        .update_settings(body.max_concurrent, body.bandwidth_limit_mbps)
        .map(Json)
        .map_err(|e| match e {
            SettingsError::InvalidMaxConcurrent => ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_max_concurrent",
                "Downloads at once must be a whole number from 1 to 8",
            ),
            SettingsError::InvalidBandwidthLimit => ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_bandwidth_limit",
                "the bandwidth limit must be a positive number of MB/s, or empty for unlimited",
            ),
        })
}

fn control_error(id: &str, action: &str, e: ControlError) -> ApiError {
    match e {
        ControlError::NotFound => ApiError::new(
            StatusCode::NOT_FOUND,
            "download_not_found",
            format!("there is no download {id}"),
        ),
        ControlError::InvalidState(state) => ApiError::new(
            StatusCode::CONFLICT,
            "invalid_download_state",
            format!(
                "download {id} is {} and can't be {action}",
                serde_json::to_value(state)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .unwrap_or_default()
            ),
        ),
    }
}

async fn pause(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<DownloadView>, ApiError> {
    state
        .downloads
        .pause(&id)
        .await
        .map(Json)
        .map_err(|e| control_error(&id, "paused", e))
}

async fn resume(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<DownloadView>, ApiError> {
    state
        .downloads
        .resume(&id)
        .map(Json)
        .map_err(|e| control_error(&id, "resumed", e))
}

async fn cancel(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<DownloadView>, ApiError> {
    state
        .downloads
        .cancel(&id)
        .await
        .map(Json)
        .map_err(|e| control_error(&id, "cancelled", e))
}

async fn dismiss(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    state
        .downloads
        .dismiss(&id)
        .await
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(|e| control_error(&id, "dismissed (cancel it first)", e))
}

async fn list(State(state): State<AppState>) -> Json<DownloadsView> {
    Json(state.downloads.view())
}

#[derive(Deserialize)]
#[serde(untagged)]
enum StartDownload {
    Repo {
        repo_id: String,
        /// Any file of the Model (search results give its first file).
        file: String,
        /// (EC-01) Which Model Source to download from; absent means
        /// Hugging Face, as before.
        #[serde(default)]
        source: Option<String>,
    },
    Paired {
        engine_id: String,
        paired_model_id: String,
        #[serde(default)]
        drafter_id: Option<String>,
    },
}

async fn start(
    State(state): State<AppState>,
    Json(body): Json<StartDownload>,
) -> Result<(StatusCode, Json<DownloadView>), ApiError> {
    let (started, what) = match &body {
        StartDownload::Repo {
            repo_id,
            file,
            source,
        } => (
            state.downloads.start(repo_id, file, source.clone()).await,
            format!("{repo_id} has no Model with the file {file}"),
        ),
        StartDownload::Paired {
            engine_id,
            paired_model_id,
            drafter_id,
        } => {
            let Some(m) = state.catalog.manifest(engine_id).cloned() else {
                return Err(ApiError::new(
                    StatusCode::NOT_FOUND,
                    "engine_not_found",
                    format!("No available Engine `{engine_id}` in the Engine Catalog"),
                ));
            };
            (
                state
                    .downloads
                    .start_paired(&m, paired_model_id, drafter_id.as_deref())
                    .await,
                format!("the file {paired_model_id} names is not at its source"),
            )
        }
    };
    let view = started.map_err(|e| match e {
        StartError::Source(e) => source_error(e),
        StartError::UnknownSource => ApiError::new(
            StatusCode::BAD_REQUEST,
            "unknown_source",
            "Dalinar has no Model Source adapter under that name",
        ),
        StartError::PairedModelNotFound(m) => {
            ApiError::new(StatusCode::NOT_FOUND, "paired_model_not_found", m)
        }
        StartError::DrafterNotFound(m) => {
            ApiError::new(StatusCode::NOT_FOUND, "drafter_not_found", m)
        }
        StartError::FormatUnsupported(m) => {
            ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, "format_unsupported", m)
        }
        StartError::ConversionRequired(m) => {
            ApiError::new(StatusCode::CONFLICT, "conversion_required", m)
        }
        StartError::ModelNotFound => {
            ApiError::new(StatusCode::NOT_FOUND, "model_not_found", what.clone())
        }
        StartError::ChecksumUnavailable => ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "checksum_unavailable",
            "the source publishes no checksum for this Model, so it can't be verified",
        ),
        StartError::ChecksumsDisagree(m) => {
            ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, "checksum_mismatch", m)
        }
        StartError::RevisionUnavailable(m) => {
            ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, "revision_unavailable", m)
        }
        StartError::AlreadyInLibrary { model_id } => ApiError::new(
            StatusCode::CONFLICT,
            "already_in_library",
            format!("this Model is already in the Library as {model_id}"),
        ),
        StartError::AlreadyDownloading { download_id } => ApiError::new(
            StatusCode::CONFLICT,
            "already_downloading",
            format!("this Model is already downloading ({download_id})"),
        ),
    })?;
    Ok((StatusCode::ACCEPTED, Json(view)))
}
