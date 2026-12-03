//! `GET /api/events`: the streaming channel (Server-Sent Events).
//!
//! Every message is `event: <topic>` + `data: <json>`. Retained state topics
//! are sent first on connect, then live updates follow. One connection
//! carries every topic, so the UI opens exactly one stream. A client that
//! lags behind is healed with the current retained state (see
//! [`EventBus::stream`](crate::events::EventBus::stream)).

use std::convert::Infallible;
use std::time::Duration;

use axum::Router;
use axum::extract::State;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::routing::get;
use futures_util::{Stream, StreamExt};

use crate::state::AppState;

pub fn routes() -> Router<AppState> {
    Router::new().route("/api/events", get(events))
}

async fn events(
    State(state): State<AppState>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let stream = state.events.stream().map(|e| {
        Ok(Event::default()
            .event(&e.topic)
            .id(e.generation.to_string())
            .data(&e.data))
    });
    Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
}
