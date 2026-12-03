//! `POST /api/import/scan`: look at a folder of existing Models and report
//! what is in it, without copying anything.
//! `POST /api/import`: copy chosen files into the Library. Validated at
//! once (400s), then 202 with the import; progress and the outcome go to
//! the `imports` topic, and `GET /api/imports` lists them (STD-2).

use std::path::PathBuf;

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::post;
use axum::{Json, Router};
use serde::Deserialize;

use super::ApiError;
use crate::importer::ImportError;
use crate::importer::view::{FamilyGuess, ImportJobView, ImportRequest, ImportsView, ScanView};
use crate::state::AppState;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/import/scan", post(scan))
        .route("/api/import", post(import))
        .route("/api/imports", axum::routing::get(imports))
}

#[derive(Deserialize)]
struct ScanRequest {
    path: PathBuf,
}

async fn scan(
    State(state): State<AppState>,
    Json(body): Json<ScanRequest>,
) -> Result<Json<ScanView>, ApiError> {
    let importer = state.importer.clone();
    let known: Vec<FamilyGuess> = state
        .library
        .view()
        .families
        .iter()
        .map(|f| FamilyGuess {
            id: f.id.clone(),
            name: f.name.clone(),
            needs_confirmation: false,
        })
        .collect();
    tokio::task::spawn_blocking(move || importer.scan(&body.path, &known))
        .await
        .map_err(|e| ApiError::internal("import_failed", e.to_string()))?
        .map(Json)
        .map_err(import_error)
}

async fn import(
    State(state): State<AppState>,
    Json(body): Json<ImportRequest>,
) -> Result<(StatusCode, Json<ImportJobView>), ApiError> {
    let importer = state.importer.clone();
    let library = state.library.clone();
    let prepared = tokio::task::spawn_blocking(move || importer.prepare(&library, &body))
        .await
        .map_err(|e| ApiError::internal("import_failed", e.to_string()))?
        .map_err(import_error)?;
    let job = state.importer.start(state.library.clone(), prepared);
    Ok((StatusCode::ACCEPTED, Json(job)))
}

async fn imports(State(state): State<AppState>) -> Json<ImportsView> {
    Json(state.importer.view())
}

fn import_error(e: ImportError) -> ApiError {
    match e {
        ImportError::InvalidScanPath(m) => {
            ApiError::new(StatusCode::BAD_REQUEST, "invalid_scan_path", m)
        }
        ImportError::InvalidRequest(m) => {
            ApiError::new(StatusCode::BAD_REQUEST, "invalid_import_request", m)
        }
        ImportError::FamilyNeedsConfirmation(m) => {
            ApiError::new(StatusCode::BAD_REQUEST, "family_needs_confirmation", m)
        }
        ImportError::Failed(m) => ApiError::internal("import_failed", m),
    }
}
