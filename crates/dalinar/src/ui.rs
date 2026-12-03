//! Web UI assets (`crates/dalinar/ui/`), embedded into the binary.
//!
//! Release builds embed the files at compile time; debug builds read them
//! from disk on every request (rust-embed's default), so editing UI files
//! needs no rebuild while developing. There is no UI build step: the UI is
//! plain ES modules and CSS.

use axum::http::{StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use rust_embed::Embed;

#[derive(Embed)]
#[folder = "ui/"]
struct Assets;

/// Serve `uri` from the embedded UI; `/` is `index.html`.
pub async fn serve(uri: Uri) -> Response {
    let path = uri.path().trim_start_matches('/');
    let path = if path.is_empty() { "index.html" } else { path };
    match Assets::get(path) {
        Some(file) => (
            [
                (header::CONTENT_TYPE, file.metadata.mimetype().to_owned()),
                // The UI is small and served from the Host itself; always
                // revalidate so an updated service never shows stale UI.
                (header::CACHE_CONTROL, "no-cache".to_owned()),
            ],
            file.data,
        )
            .into_response(),
        None => (StatusCode::NOT_FOUND, "not found").into_response(),
    }
}
