//! `GET /api/library`: every Model in the Model Library, by Model Family,
//! with disk usage. `PUT /api/library/root`: choose the Library folder
//! (Settings). `DELETE /api/library/models/{id}`: delete one Model (14).

use std::path::PathBuf;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{delete, get, put};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

use super::ApiError;
use super::deletion;
use super::deletion::Target;
use super::deletion::library_error;
use crate::library::view::LibraryView;
use crate::profiles::view::AffectedProfile;
use crate::state::AppState;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/library", get(get_library))
        .route("/api/library/root", put(set_root))
        .route("/api/library/models/{id}", delete(delete_model))
}

async fn get_library(State(state): State<AppState>) -> Result<Json<LibraryView>, ApiError> {
    let library = state.library.clone();
    tokio::task::spawn_blocking(move || library.view())
        .await
        .map(Json)
        .map_err(|e| ApiError::internal("library_io", e.to_string()))
}

#[derive(Deserialize)]
struct SetRoot {
    path: PathBuf,
}

async fn set_root(
    State(state): State<AppState>,
    Json(body): Json<SetRoot>,
) -> Result<Json<LibraryView>, ApiError> {
    if state.downloads.any_unfinished() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "downloads_active",
            "downloads keep their partial files in the Library folder: let them finish, \
             or cancel or dismiss them, before changing it",
        ));
    }
    let library = state.library.clone();
    tokio::task::spawn_blocking(move || {
        library.set_root(&body.path)?;
        Ok(library.view())
    })
    .await
    .map_err(|e| ApiError::internal("library_io", e.to_string()))?
    .map(Json)
    .map_err(library_error)
}

/// `?confirm=true`: delete even though Launch Profiles point at the Model.
#[derive(Deserialize)]
struct DeleteQuery {
    #[serde(default)]
    confirm: bool,
}

#[derive(Serialize)]
pub(super) struct DeleteReply {
    model_id: String,
    freed_bytes: u64,
    /// The Launch Profiles this deletion left broken (14). They are still
    /// saved, exactly as the user set them, and heal themselves when a Model
    /// with this id comes back — downloaded or imported.
    broken_profiles: Vec<AffectedProfile>,
}

/// Delete a Model from the Model Library (14).
///
/// Refused while an Instance runs on it, naming that Instance, because it
/// holds the Device it was launched on. Otherwise, every Launch Profile that
/// points at the Model is listed first so the user knows what breaking it
/// means; with `?confirm=true` the Model really goes, those Profiles are
/// marked broken rather than deleted, and nothing else about them changes.
async fn delete_model(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<DeleteQuery>,
) -> Result<Json<DeleteReply>, ApiError> {
    let removed = deletion::remove(state, Target::Model { id: id.clone() }, query.confirm).await?;
    Ok(Json(DeleteReply {
        model_id: id,
        freed_bytes: removed.freed_bytes,
        broken_profiles: AffectedProfile::all(&removed.affected),
    }))
}
