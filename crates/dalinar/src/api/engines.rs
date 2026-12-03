//! `GET /api/engines` and `GET /api/engines/{id}`: the Engine Catalog.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};

use super::ApiError;
use crate::catalog::view::{EngineDetail, EngineList};
use crate::state::AppState;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/engines", get(list_engines))
        .route("/api/engines/{id}", get(get_engine))
}

async fn list_engines(State(state): State<AppState>) -> Json<EngineList> {
    Json(state.installer.engine_list())
}

async fn get_engine(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<EngineDetail>, ApiError> {
    let entry = state.catalog.engine(&id).ok_or_else(|| {
        ApiError::new(
            StatusCode::NOT_FOUND,
            "engine_not_found",
            format!("no Engine `{id}` in the Engine Catalog"),
        )
    })?;
    Ok(Json(state.installer.engine_detail(entry)))
}
