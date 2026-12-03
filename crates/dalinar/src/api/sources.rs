//! Model Source search and its menu (EC-01).
//!
//! - `GET /api/sources`: the Model Sources this Dalinar can search and
//!   download from — every adapter registered, plus the primary one under
//!   its own name. The UI offers search per source from this list, so it
//!   never invents a source the service has no adapter for.
//! - `GET /api/sources/{source}/search?q=...`: find Models at that source,
//!   grouped by Model Family. Hugging Face is the only shipped Model
//!   Source (59); a name with no adapter is refused.

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

use super::ApiError;
use crate::model_source::search::SearchView;
use crate::model_source::{SourceError, SourceErrorKind, SourceName};
use crate::state::AppState;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/sources", get(sources))
        .route("/api/sources/{source}/search", get(search))
}

/// One Model Source the service can search and download from.
#[derive(Serialize)]
struct SourceOption {
    /// The name a search route and `POST /api/downloads`'s `source` use.
    name: String,
    /// Where the source's Models live: its built-in origin.
    base_url: &'static str,
}

#[derive(Serialize)]
struct SourcesView {
    pub sources: Vec<SourceOption>,
}

async fn sources(State(state): State<AppState>) -> Json<SourcesView> {
    // The registry decides what the UI may offer: an adapter present here
    // answers both its search and its downloads, one absent is refused.
    // The adapter's own identity names it, so the menu and the search
    // route can never disagree about which source answers.
    let options = state
        .model_sources
        .values()
        .map(|adapter| {
            let name = adapter.source_name();
            SourceOption {
                name: name.as_str().to_string(),
                base_url: name.built_in_base_url(),
            }
        })
        .collect();
    Json(SourcesView { sources: options })
}

#[derive(Deserialize)]
struct SearchQuery {
    #[serde(default)]
    q: String,
    /// Only Models of this format (`gguf`, `safetensors`), e.g. Discover
    /// linked from an Engine that reads only safetensors (33).
    #[serde(default)]
    format: Option<crate::library::Format>,
}

async fn search(
    State(state): State<AppState>,
    Path(source): Path<String>,
    Query(params): Query<SearchQuery>,
) -> Result<Json<SearchView>, ApiError> {
    let missing = |s: String| {
        ApiError::new(
            StatusCode::NOT_FOUND,
            "unknown_source",
            format!("Dalinar has no Model Source adapter named `{s}`",),
        )
    };
    // (EC-01) The named Model Source answers; an unknown name is refused.
    let name = match SourceName::parse(source.as_str()) {
        None => return Err(missing(source)),
        Some(parsed) => parsed,
    };
    let adapter = state
        .model_sources
        .get(name.as_str())
        .cloned()
        .ok_or(missing(source))?;
    let q = params.q.trim();
    if q.is_empty() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "missing_query",
            "type something to search for",
        ));
    }
    let repos = adapter
        .search(q, params.format)
        .await
        .map_err(source_error)?;
    let library = state.library.clone();
    let mut view = SearchView::new(q, name.as_str(), &repos, |m| {
        library.contains_any_sha256(m.files.iter().filter_map(|f| f.sha256.as_deref()))
    });
    if let Some(f) = params.format {
        view.keep_format(f);
    }
    Ok(Json(view))
}

/// How a Model Source failure looks to API clients.
pub(super) fn source_error(e: SourceError) -> ApiError {
    match e.kind {
        SourceErrorKind::NotFound => {
            ApiError::new(StatusCode::NOT_FOUND, "not_found_at_source", e.message)
        }
        SourceErrorKind::TokenRequired => {
            ApiError::new(StatusCode::FORBIDDEN, "gated_token_required", e.message)
        }
        SourceErrorKind::TokenRejected => {
            ApiError::new(StatusCode::FORBIDDEN, "gated_token_rejected", e.message)
        }
        SourceErrorKind::LicenseRequired => {
            ApiError::new(StatusCode::FORBIDDEN, "gated_license_required", e.message)
        }
        SourceErrorKind::Unavailable => ApiError::new(
            StatusCode::BAD_GATEWAY,
            "model_source_unavailable",
            e.message,
        ),
    }
}
