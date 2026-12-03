//! Control API (`/api/...`).
//!
//! One file per route group. Each exposes `pub fn routes() -> Router<AppState>`
//! and is merged below, one line each, in alphabetical order.

use axum::Router;
use axum::http::StatusCode;
use axum::routing::any;
use serde_json::json;

use crate::instances::view::InstanceView;
use crate::state::AppState;

mod access;
mod compatibility;
mod conversions;
mod deletion;
mod device_options;
mod downloads;
mod engines;
mod error;
mod events;
mod footprint;
mod host;
mod huggingface_token;
mod importer;
mod installs;
mod instances;
mod launch_profiles;
mod library;
mod metrics;
mod self_update;
mod service;
mod setting_options;
mod setup;
mod sources;
mod speculative_options;
mod vision_options;

pub use error::ApiError;

pub fn router() -> Router<AppState> {
    Router::new()
        .merge(access::routes())
        .merge(compatibility::routes())
        .merge(conversions::routes())
        .merge(device_options::routes())
        .merge(downloads::routes())
        .merge(engines::routes())
        .merge(events::routes())
        .merge(footprint::routes())
        .merge(host::routes())
        .merge(huggingface_token::routes())
        .merge(importer::routes())
        .merge(installs::routes())
        .merge(instances::routes())
        .merge(launch_profiles::routes())
        .merge(library::routes())
        .merge(metrics::routes())
        .merge(self_update::routes())
        .merge(service::routes())
        .merge(setting_options::routes())
        .merge(setup::routes())
        .merge(sources::routes())
        .merge(speculative_options::routes())
        .merge(vision_options::routes())
        // Keep last: unknown /api paths are JSON 404s, never the UI.
        .route("/api/{*rest}", any(not_found))
}

async fn not_found() -> ApiError {
    ApiError::new(
        StatusCode::NOT_FOUND,
        "not_found",
        "no such control API route",
    )
}

/// "`\`Serving\` (i-7f2a…)`" for one running Instance, "… , `…` (…)" for
/// several, with the count and the plural word in front. The refusals that
/// keep a running Instance's Model or Engine Build in place name them with
/// this, so the user sees which Instance to stop (14).
pub(crate) fn running_words(instances: &[InstanceView]) -> String {
    let what = if instances.len() == 1 {
        "Instance"
    } else {
        "Instances"
    };
    let who = instances
        .iter()
        .map(|i| format!("`{}` ({})", i.name, i.id))
        .collect::<Vec<_>>()
        .join(", ");
    format!("{} running {what}: {who}", instances.len())
}

/// The same Instances as data, for a refusal's `instances`: whoever is shown
/// the refusal can stop each one by id (14).
pub(crate) fn running_json(instances: &[InstanceView]) -> Vec<serde_json::Value> {
    instances
        .iter()
        .map(|i| {
            json!({
                "id": i.id,
                "name": i.name,
                "state": i.state,
                "launch_profile_id": i.launch_profile_id,
            })
        })
        .collect()
}
