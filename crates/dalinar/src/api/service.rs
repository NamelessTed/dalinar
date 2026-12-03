//! `GET /api/service`: facts about this Dalinar service for the top bar.

use axum::extract::State;
use axum::http::{HeaderMap, Uri};
use axum::routing::get;
use axum::{Json, Router};
use serde::Serialize;

use crate::access::Peer;
use crate::access::guard::addressed_as;
use crate::state::AppState;

pub fn routes() -> Router<AppState> {
    Router::new().route("/api/service", get(get_service))
}

#[derive(Serialize)]
struct ServiceInfo {
    version: String,
    /// Base URL of the OpenAI-compatible Gateway, as the asker reaches it:
    /// `http://127.0.0.1:<port>/v1` on the Host, `https://<address the
    /// browser used>/v1` from the network.
    gateway_url: String,
    /// Whether the service accepts connections from other machines (19).
    network_access: bool,
    /// How many API keys exist (the top bar shows it).
    api_keys: usize,
}

async fn get_service(
    State(state): State<AppState>,
    peer: Peer,
    uri: Uri,
    headers: HeaderMap,
) -> Json<ServiceInfo> {
    let addr = state.local_addr;
    // Display only: the address a remote browser typed. Never trusted for
    // anything (see access::guard).
    let remote_authority = (!peer.host)
        .then(|| addressed_as(&uri, &headers))
        .flatten()
        .filter(|h| {
            h.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-:[]".contains(&b))
        });
    let gateway_url = match remote_authority {
        Some(h) => format!("https://{h}/v1"),
        None => format!("http://{addr}/v1"),
    };
    Json(ServiceInfo {
        version: state.config.version.clone(),
        gateway_url,
        network_access: state.access.network_on(),
        api_keys: state.access.api_keys().len(),
    })
}
