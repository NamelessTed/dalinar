//! The Hugging Face token (Settings), used only for downloads from Hugging
//! Face. The API never returns the token, only whether one is saved.
//!
//! - `GET /api/settings/huggingface-token` → `{"set": bool}`
//! - `PUT /api/settings/huggingface-token` `{"token": "hf_..."}` → `{"set": true}`
//! - `DELETE /api/settings/huggingface-token` → `{"set": false}`

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

use super::ApiError;
use crate::secrets::SecretsError;
use crate::state::AppState;

const PATH: &str = "/api/settings/huggingface-token";

pub fn routes() -> Router<AppState> {
    Router::new().route(PATH, get(status).put(set).delete(clear))
}

#[derive(Serialize)]
struct TokenStatus {
    set: bool,
}

/// Not `Debug`: the body holds the token.
#[derive(Deserialize)]
struct SetToken {
    token: String,
}

async fn status(State(state): State<AppState>) -> Json<TokenStatus> {
    Json(TokenStatus {
        set: state.secrets.has_huggingface_token(),
    })
}

async fn set(
    State(state): State<AppState>,
    Json(body): Json<SetToken>,
) -> Result<Json<TokenStatus>, ApiError> {
    let secrets = state.secrets.clone();
    tokio::task::spawn_blocking(move || secrets.set_huggingface_token(&body.token))
        .await
        .map_err(|e| ApiError::internal("secrets_io", e.to_string()))?
        .map_err(secrets_error)?;
    Ok(Json(TokenStatus { set: true }))
}

async fn clear(State(state): State<AppState>) -> Result<Json<TokenStatus>, ApiError> {
    let secrets = state.secrets.clone();
    tokio::task::spawn_blocking(move || secrets.clear_huggingface_token())
        .await
        .map_err(|e| ApiError::internal("secrets_io", e.to_string()))?
        .map_err(secrets_error)?;
    Ok(Json(TokenStatus { set: false }))
}

fn secrets_error(e: SecretsError) -> ApiError {
    match e {
        SecretsError::Invalid(m) => ApiError::new(StatusCode::BAD_REQUEST, "invalid_token", m),
        SecretsError::Io(m) => ApiError::internal("secrets_io", m),
    }
}
