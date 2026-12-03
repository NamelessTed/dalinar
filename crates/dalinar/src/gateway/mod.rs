//! The Gateway (`/v1/...`): one OpenAI-compatible address for every
//! running Instance, on the same port as the web UI and the control API.
//!
//! - `GET /v1/models` lists the `ready` Instances, each by its Launch
//!   Profile name (the Instance's `name`) with its context length;
//!   `GET /v1/models/{id}` is one of them, a Profile that isn't running
//!   answers the same 503 POST gives, and only a name Dalinar doesn't know
//!   at all is 404.
//! - `POST /v1/chat/completions`, `/v1/completions`, `/v1/embeddings` go to
//!   the `ready` Instance whose name is the request's `model`, at its direct
//!   address. The request body is passed on unchanged and the response is
//!   streamed back as it arrives (never buffered), so SSE tokens reach the
//!   client as the Engine produces them.
//!
//! It reads Instances only through `Supervisor::view()`, and Launch
//! Profile names only to tell a model that isn't ready from an unknown one.

mod sse;

use std::sync::LazyLock;
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::rejection::BytesRejection;
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use serde::Deserialize;
use serde_json::json;

use crate::instances::view::{InstanceState, InstanceView};
use crate::state::AppState;

/// Largest request body (image inputs are base64 inside the JSON).
const BODY_LIMIT_BYTES: usize = 64 * 1024 * 1024;

/// One client for every Instance. No overall timeout: a long generation
/// may stream for minutes. Never through a proxy: Instances are on loopback.
static ENGINE_CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .no_proxy()
        .connect_timeout(Duration::from_secs(10))
        .build()
        .expect("HTTP client for the Gateway")
});

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/v1", any(unknown_endpoint))
        .route("/v1/", any(unknown_endpoint))
        .route("/v1/models", get(models).fallback(method_not_allowed))
        .route("/v1/models/{*id}", get(model).fallback(method_not_allowed))
        .route(
            "/v1/chat/completions",
            post(forward).fallback(method_not_allowed),
        )
        .route(
            "/v1/completions",
            post(forward).fallback(method_not_allowed),
        )
        .route("/v1/embeddings", post(forward).fallback(method_not_allowed))
        .route("/v1/{*rest}", any(unknown_endpoint))
        .layer(DefaultBodyLimit::max(BODY_LIMIT_BYTES))
}

fn ready_instances(state: &AppState) -> Vec<InstanceView> {
    state
        .instances
        .view()
        .instances
        .into_iter()
        .filter(|i| i.state == InstanceState::Ready)
        .collect()
}

/// One `/v1/models` entry.
fn model_entry(i: &InstanceView) -> serde_json::Value {
    json!({
        "id": i.name,
        "object": "model",
        "created": i.ready_at.unwrap_or(i.started_at),
        "owned_by": "dalinar",
        // The window the Engine runs with, under the names clients look
        // for (OpenRouter-style and vLLM-style).
        "context_length": i.context_length,
        "max_model_len": i.context_length,
    })
}

async fn models(State(state): State<AppState>) -> Response {
    let data: Vec<_> = ready_instances(&state).iter().map(model_entry).collect();
    axum::Json(json!({ "object": "list", "data": data })).into_response()
}

/// OpenAI's "Retrieve model": a running model's entry. A name Dalinar knows
/// but that isn't serving answers the same 503 `model_not_running` as POST
/// (ticket 36: "a model name that matches a Launch Profile which isn't ready
/// answers 503"; ticket 47: GET and POST must not disagree, so a client
/// probing with GET before POSTing can't read a stopped model as absent).
/// 404 `model_not_found` only for a name matching no Launch Profile and no
/// Instance.
async fn model(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    match ready_instances(&state).iter().find(|i| i.name == id) {
        Some(i) => axum::Json(model_entry(i)).into_response(),
        None => not_served(&state, &id, StatusCode::NOT_FOUND),
    }
}

/// A Gateway route asked with a method it doesn't take (axum adds `Allow`).
async fn method_not_allowed(method: Method, uri: Uri) -> Response {
    OpenAiError::invalid(
        StatusCode::METHOD_NOT_ALLOWED,
        "method_not_allowed",
        format!("{} doesn't take {method}.", uri.path()),
    )
    .into_response()
}

/// Any other `/v1` path: an OpenAI-style 404, not the web UI.
async fn unknown_endpoint(uri: Uri) -> Response {
    OpenAiError::invalid(
        StatusCode::NOT_FOUND,
        "unknown_endpoint",
        format!(
            "The Gateway has no {}. It serves /v1/models, /v1/chat/completions, \
             /v1/completions and /v1/embeddings.",
            uri.path()
        ),
    )
    .into_response()
}

/// Only the field the Gateway routes on; the rest is passed on untouched.
#[derive(Deserialize)]
struct Routed {
    model: Option<String>,
}

async fn forward(
    State(state): State<AppState>,
    uri: Uri,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let body = match body {
        Ok(b) => b,
        Err(e) => {
            return OpenAiError::invalid(e.status(), "invalid_body", e.body_text()).into_response();
        }
    };
    let model = match serde_json::from_slice::<Routed>(&body) {
        Ok(Routed { model: Some(m) }) => m,
        Ok(Routed { model: None }) => {
            return OpenAiError::invalid(
                StatusCode::BAD_REQUEST,
                "model_required",
                "The request has no \"model\". Set it to a model from GET /v1/models.",
            )
            .param("model")
            .into_response();
        }
        Err(e) => {
            return OpenAiError::invalid(
                StatusCode::BAD_REQUEST,
                "invalid_json",
                format!("The request body isn't valid JSON: {e}"),
            )
            .into_response();
        }
    };
    let Some((instance_id, address)) = ready_instances(&state)
        .into_iter()
        .find(|i| i.name == model)
        .and_then(|i| Some((i.id, i.address?)))
    else {
        return not_served(&state, &model, StatusCode::BAD_REQUEST);
    };

    let path = uri.path_and_query().map_or(uri.path(), |p| p.as_str());
    let mut upstream = ENGINE_CLIENT.post(format!("{address}{path}")).body(body);
    // An Engine that wants an API key gets the Instance's own (SPEC-C-6);
    // the client's header (a Gateway key, if any) never goes along.
    if let Some(key) = state.instances.engine_key(&instance_id) {
        upstream = upstream.bearer_auth(key);
    }
    for name in [header::CONTENT_TYPE, header::ACCEPT] {
        if let Some(v) = headers.get(&name) {
            upstream = upstream.header(name, v);
        }
    }
    let resp = match upstream.send().await {
        Ok(r) => r,
        Err(e) => {
            return OpenAiError::server(
                StatusCode::BAD_GATEWAY,
                "instance_unreachable",
                format!("Couldn't reach the Instance serving '{model}': {e}"),
            )
            .into_response();
        }
    };
    stream_back(model, resp)
}

/// How long a client should wait before asking again for a model that is
/// still starting (a guess: loading takes seconds to minutes).
const STARTING_RETRY_AFTER_SECS: u64 = 5;

/// The answer for a `model` no ready Instance serves. A name Dalinar knows
/// (a Launch Profile's, or an Instance's) that isn't serving is a 503
/// `model_not_running`, with `Retry-After` while it's on its way; a name it
/// doesn't know is `model_not_found` with the caller's own status — POST
/// passes 400 (never a 404: clients such as Hermes Agent read 404 on
/// `POST /chat/completions` as "no such API here", ticket 36) and
/// `GET /v1/models/{id}` passes 404 (a GET of a resource that isn't there,
/// ticket 47; see ARCHITECTURE.md, The Gateway).
fn not_served(state: &AppState, model: &str, unknown: StatusCode) -> Response {
    let instances = state.instances.view().instances;
    let profile = state.profiles.list().into_iter().find(|p| p.name == model);
    // At most one Instance per Profile (the latest); by name first, so an
    // Instance keeps the name it started with even if its Profile was renamed.
    let instance = instances
        .iter()
        .rev()
        .find(|i| i.name == model)
        .or_else(|| {
            let p = profile.as_ref()?;
            instances.iter().rev().find(|i| i.launch_profile_id == p.id)
        });
    if instance.is_none() && profile.is_none() {
        return OpenAiError::invalid(
            unknown,
            "model_not_found",
            format!(
                "There is no model '{model}' in Dalinar. GET /v1/models lists the running \
                 models, by their Launch Profile names."
            ),
        )
        .param("model")
        .into_response();
    }
    let start_it = "Start its Launch Profile in Dalinar; GET /v1/models lists the running models.";
    let (message, retry_after) = match instance.map(|i| (i.state, i.restart_delay_ms)) {
        Some((InstanceState::Starting, _)) => (
            format!(
                "The model '{model}' isn't running yet: it is still starting (its Engine is loading). Try again shortly."
            ),
            Some(STARTING_RETRY_AFTER_SECS),
        ),
        Some((InstanceState::Restarting, delay)) => (
            format!(
                "The model '{model}' isn't running: it crashed and is restarting. Try again shortly."
            ),
            Some(delay.unwrap_or_default().div_ceil(1000) + STARTING_RETRY_AFTER_SECS),
        ),
        Some((InstanceState::Crashed, _)) => (
            format!("The model '{model}' isn't running: its Instance crashed. {start_it}"),
            None,
        ),
        Some((InstanceState::Failed, _)) => (
            format!(
                "The model '{model}' isn't running: its Instance crashed again after its \
                 automatic restarts. {start_it}"
            ),
            None,
        ),
        _ => (
            format!("The model '{model}' isn't running. {start_it}"),
            None,
        ),
    };
    let mut resp = OpenAiError::invalid(
        StatusCode::SERVICE_UNAVAILABLE,
        "model_not_running",
        message,
    )
    .param("model")
    .into_response();
    if let Some(secs) = retry_after {
        resp.headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from(secs));
    }
    resp
}

/// The Engine's response, passed through chunk by chunk as it arrives.
fn stream_back(model: String, resp: reqwest::Response) -> Response {
    let status = resp.status();
    let content_type = resp.headers().get(header::CONTENT_TYPE).cloned();
    let event_stream = content_type
        .as_ref()
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("text/event-stream"));
    let mut out = if event_stream {
        Response::new(Body::from_stream(sse::pass_on(model, resp.bytes_stream())))
    } else {
        Response::new(Body::from_stream(resp.bytes_stream()))
    };
    *out.status_mut() = status;
    let h = out.headers_mut();
    if let Some(ct) = content_type {
        h.insert(header::CONTENT_TYPE, ct);
    }
    if event_stream {
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
        // Tell any reverse proxy in front of Dalinar not to buffer either.
        h.insert("x-accel-buffering", HeaderValue::from_static("no"));
    }
    out
}

/// An OpenAI-style error: `{"error": {"message", "type", "param", "code"}}`.
struct OpenAiError {
    status: StatusCode,
    kind: &'static str,
    code: &'static str,
    message: String,
    param: Option<&'static str>,
}

impl OpenAiError {
    fn invalid(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            kind: "invalid_request_error",
            code,
            message: message.into(),
            param: None,
        }
    }

    fn server(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            kind: "server_error",
            ..Self::invalid(status, code, message)
        }
    }

    fn param(mut self, param: &'static str) -> Self {
        self.param = Some(param);
        self
    }
}

impl IntoResponse for OpenAiError {
    fn into_response(self) -> Response {
        let body = json!({ "error": {
            "message": self.message,
            "type": self.kind,
            "param": self.param,
            "code": self.code,
        }});
        (self.status, axum::Json(body)).into_response()
    }
}
