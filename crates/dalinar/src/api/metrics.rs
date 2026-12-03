//! `GET /api/metrics`: the monitoring dashboard's latest row set (18).
//!
//! The dashboard normally subscribes to the pushed `instance_metrics`
//! topic; this answers the same view on demand (first paint, debugging).

use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};

use crate::monitoring::MetricsView;
use crate::state::AppState;

pub fn routes() -> Router<AppState> {
    Router::new().route("/api/metrics", get(get_metrics))
}

async fn get_metrics(State(state): State<AppState>) -> Json<MetricsView> {
    Json(state.monitoring.view())
}
