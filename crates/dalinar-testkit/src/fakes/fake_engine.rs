//! The fake Engine every [`FakeContainerRuntime`] container runs: a tiny
//! OpenAI-speaking HTTP server on `127.0.0.1:<random port>`, in-process.
//!
//! - `GET /health`: 503 `Loading model` while loading, then 200
//!   (`{"status":"ok"}`), like llama-server.
//! - `GET /v1/models`: the served model name (from `--served-model-name` or
//!   `--alias` in the container's args).
//! - `POST /v1/chat/completions`, `POST /v1/completions`: a canned answer,
//!   streamed as SSE chunks when `"stream": true` (one chunk per word,
//!   each sent on its own; with streams held, only the first goes out until
//!   they're released; or, set with `end_streams_with` / `break_streams`,
//!   the first chunk and then that raw text or a broken-off connection).
//! - `POST /v1/embeddings`: one small deterministic vector per input.
//!
//! It prints a few log lines to the container's log as it goes.
//!
//! [`FakeContainerRuntime`]: super::container_runtime::FakeContainerRuntime

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use dalinar::containers::{ContainerSpec, LogLine, LogSource};
use serde_json::{Value, json};
use tokio::sync::watch;

use super::container_runtime::Live;

/// What every fake Engine answers to a chat completion.
pub const FAKE_REPLY: &str = "Hello from the fake Engine.";

/// One request a fake Engine received.
#[derive(Debug, Clone, PartialEq)]
pub struct EngineRequest {
    pub container_id: String,
    /// e.g. `POST /v1/chat/completions`
    pub route: String,
    pub body: Value,
    /// The `Authorization` header it came with, if any.
    pub authorization: Option<String>,
}

/// Knobs shared by every fake Engine of one runtime.
#[derive(Clone)]
pub(crate) struct EngineControl {
    inner: Arc<Mutex<Control>>,
    loading_held: Arc<watch::Sender<bool>>,
    streams_held: Arc<watch::Sender<bool>>,
}

#[derive(Clone)]
enum StreamEnd {
    /// Send this raw text, then end the response.
    Raw(String),
    /// Drop the connection mid-response.
    Break,
}

#[derive(Default)]
struct Control {
    load_time: Duration,
    chat_failure: Option<(u16, String)>,
    /// How streamed replies end after their first chunk, if not normally.
    stream_end: Option<StreamEnd>,
    requests: Vec<EngineRequest>,
    /// Live performance at `/metrics`: (decode tokens/sec, active requests).
    metrics: Option<(f64, u64)>,
    /// Encode tokens/sec at `/metrics`.
    encode_metrics: Option<f64>,
    /// Tokens generated per second since the instant: the counter at
    /// `/metrics` grows by that.
    token_rate: Option<(f64, std::time::Instant)>,
}

impl Default for EngineControl {
    fn default() -> Self {
        Self {
            inner: Arc::default(),
            loading_held: Arc::new(watch::channel(false).0),
            streams_held: Arc::new(watch::channel(false).0),
        }
    }
}

impl EngineControl {
    pub fn hold_loading(&self) {
        self.loading_held.send_replace(true);
    }

    pub fn finish_loading(&self) {
        self.loading_held.send_replace(false);
    }

    pub fn hold_streams(&self) {
        self.streams_held.send_replace(true);
    }

    pub fn release_streams(&self) {
        self.streams_held.send_replace(false);
    }

    pub fn set_load_time(&self, load: Duration) {
        self.inner.lock().unwrap().load_time = load;
    }

    pub fn fail_chat(&self, status: u16, message: &str) {
        self.inner.lock().unwrap().chat_failure = Some((status, message.to_owned()));
    }

    pub fn end_streams_with(&self, raw: &str) {
        self.inner.lock().unwrap().stream_end = Some(StreamEnd::Raw(raw.to_owned()));
    }

    pub fn break_streams(&self) {
        self.inner.lock().unwrap().stream_end = Some(StreamEnd::Break);
    }

    /// The live numbers this Engine reports at `/metrics` (18). Unset
    /// means the Engine has no numbers yet — `/metrics` then says NaN,
    /// which is unknown, never zero.
    pub fn set_metrics(&self, tokens_per_second: f64, active_requests: u64) {
        self.inner.lock().unwrap().metrics = Some((tokens_per_second, active_requests));
    }

    /// The encode (prompt-processing) tokens/sec this Engine reports at `/metrics`.
    pub fn set_encode_metrics(&self, tokens_per_second: f64) {
        self.inner.lock().unwrap().encode_metrics = Some(tokens_per_second);
    }

    /// From now on the Engine generates `per_second` tokens a second, which
    /// its `/metrics` counter (`fakeengine:generation_tokens_total`) shows.
    pub fn set_token_rate(&self, per_second: f64) {
        self.inner.lock().unwrap().token_rate = Some((per_second, std::time::Instant::now()));
    }

    pub fn requests(&self) -> Vec<EngineRequest> {
        self.inner.lock().unwrap().requests.clone()
    }
}

#[derive(Clone)]
struct Engine {
    control: EngineControl,
    container_id: String,
    served_name: String,
    started: Instant,
    live: watch::Sender<Live>,
    announced_ready: Arc<Mutex<bool>>,
}

impl Engine {
    fn log(&self, text: String) {
        self.live.send_modify(|l| {
            if l.exit.is_none() {
                l.lines.push(LogLine {
                    source: LogSource::Stdout,
                    text,
                });
            }
        });
    }

    fn loaded(&self) -> bool {
        let load_time = self.control.inner.lock().unwrap().load_time;
        !*self.control.loading_held.borrow() && self.started.elapsed() >= load_time
    }

    fn record(&self, method: &Method, uri: &Uri, headers: &HeaderMap, body: &Value) {
        self.control
            .inner
            .lock()
            .unwrap()
            .requests
            .push(EngineRequest {
                container_id: self.container_id.clone(),
                route: format!("{method} {}", uri.path()),
                body: body.clone(),
                authorization: headers
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned),
            });
    }
}

/// Start the server for container `id`; returns its port and task.
pub(crate) async fn serve(
    control: EngineControl,
    id: String,
    spec: &ContainerSpec,
    live: watch::Sender<Live>,
) -> (u16, tokio::task::JoinHandle<()>) {
    let arg_after = |flag: &str| {
        spec.args
            .iter()
            .position(|a| a == flag)
            .and_then(|i| spec.args.get(i + 1))
            .cloned()
    };
    let served_name = arg_after("--served-model-name")
        .or_else(|| arg_after("--alias"))
        .unwrap_or_else(|| spec.image.clone());
    let model = arg_after("--model").unwrap_or_else(|| "(no --model)".into());
    let engine = Engine {
        control,
        container_id: id,
        served_name,
        started: Instant::now(),
        live,
        announced_ready: Arc::new(Mutex::new(false)),
    };
    engine.log("fake engine 0.1.0 starting".into());
    engine.log(format!("loading model {model}"));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind a port for the fake Engine");
    let port = listener.local_addr().unwrap().port();
    engine.log(format!(
        "listening on 0.0.0.0:{}",
        spec.port.unwrap_or_default()
    ));
    let app = Router::new()
        .route("/health", get(health))
        .route("/metrics", get(metrics))
        .route("/v1/models", get(models))
        .route("/v1/chat/completions", post(completion))
        .route("/v1/completions", post(completion))
        .route("/v1/embeddings", post(embeddings))
        .with_state(engine);
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (port, task)
}

async fn health(State(e): State<Engine>) -> Response {
    if !e.loaded() {
        let body = json!({"error": {"code": 503, "message": "Loading model", "type": "unavailable_error"}});
        return (StatusCode::SERVICE_UNAVAILABLE, axum::Json(body)).into_response();
    }
    let first = {
        let mut announced = e.announced_ready.lock().unwrap();
        !std::mem::replace(&mut *announced, true)
    };
    if first {
        e.log("model loaded; server is ready".into());
    }
    axum::Json(json!({"status": "ok"})).into_response()
}

async fn models(State(e): State<Engine>) -> Response {
    axum::Json(json!({
        "object": "list",
        "data": [{ "id": e.served_name, "object": "model", "owned_by": "fake-engine" }],
    }))
    .into_response()
}

/// Prometheus text exposition, like llama-server's `--metrics` endpoint.
/// The gauge names are what the fake Engine's own Manifest declares under
/// `[launch.metrics]` — this fake plays the Engine, so naming them here is
/// the Engine's business, not the service's.
async fn metrics(State(e): State<Engine>) -> Response {
    let (tps, active, encode, generated) = {
        let c = e.control.inner.lock().unwrap();
        let (tps, active) = c.metrics.unwrap_or((f64::NAN, 0));
        let encode = c.encode_metrics.unwrap_or(f64::NAN);
        let generated = c.token_rate.map_or(0.0, |(r, since)| {
            (r * since.elapsed().as_secs_f64()).floor()
        });
        (tps, active, encode, generated)
    };
    let body = format!(
        "# TYPE fakeengine:predicted_tokens_seconds gauge\n\
         fakeengine:predicted_tokens_seconds {tps}\n\
         # TYPE fakeengine:prompt_tokens_seconds gauge\n\
         fakeengine:prompt_tokens_seconds {encode}\n\
         # TYPE fakeengine:requests_processing gauge\n\
         fakeengine:requests_processing {active}\n\
         # TYPE fakeengine:generation_tokens_total counter\n\
         fakeengine:generation_tokens_total{{model_name=\"fake\"}} {generated}\n"
    );
    (
        [("content-type", "text/plain; version=0.0.4; charset=utf-8")],
        body,
    )
        .into_response()
}

async fn completion(
    State(e): State<Engine>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: String,
) -> Response {
    let body: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    e.record(&method, &uri, &headers, &body);
    let chat = uri.path().ends_with("/chat/completions");
    e.log(format!("request: {method} {}", uri.path()));
    if !e.loaded() {
        let body = json!({"error": {"code": 503, "message": "Loading model", "type": "unavailable_error"}});
        return (StatusCode::SERVICE_UNAVAILABLE, axum::Json(body)).into_response();
    }
    let failure = e.control.inner.lock().unwrap().chat_failure.clone();
    if let Some((status, message)) = failure {
        let status = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        let body =
            json!({"error": {"code": status.as_u16(), "message": message, "type": "server_error"}});
        return (status, axum::Json(body)).into_response();
    }
    let model = body["model"].as_str().unwrap_or(&e.served_name).to_owned();
    let words: Vec<&str> = FAKE_REPLY.split_inclusive(' ').collect();
    if body["stream"].as_bool() == Some(true) {
        let mut sse = Vec::new();
        for w in &words {
            let chunk = if chat {
                json!({"object": "chat.completion.chunk", "model": model,
                    "choices": [{"index": 0, "delta": {"content": w}, "finish_reason": null}]})
            } else {
                json!({"object": "text_completion", "model": model,
                    "choices": [{"index": 0, "text": w, "finish_reason": null}]})
            };
            sse.push(format!("data: {chunk}\n\n"));
        }
        let mut sse: Vec<Result<String, std::io::Error>> = sse.into_iter().map(Ok).collect();
        let stream_end = e.control.inner.lock().unwrap().stream_end.clone();
        match stream_end {
            None => sse.push(Ok("data: [DONE]\n\n".to_owned())),
            Some(end) => {
                sse.truncate(1);
                sse.push(match end {
                    StreamEnd::Raw(raw) => Ok(raw),
                    StreamEnd::Break => Err(std::io::Error::other("the fake Engine broke off")),
                });
            }
        }
        let held = e.control.streams_held.subscribe();
        let chunks = futures_util::stream::unfold(
            (sse.into_iter(), held, true),
            |(mut rest, mut held, first)| async move {
                let next = rest.next()?;
                if !first {
                    // Held streams send their first chunk only, until released.
                    let _ = held.wait_for(|h| !*h).await;
                }
                if next.is_err() {
                    // Let what came before reach the client first.
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Some((next, (rest, held, false)))
            },
        );
        return (
            [("content-type", "text/event-stream")],
            Body::from_stream(chunks),
        )
            .into_response();
    }
    let usage = json!({"prompt_tokens": 8, "completion_tokens": words.len(), "total_tokens": 8 + words.len()});
    let reply = if chat {
        json!({"id": "chatcmpl-fake", "object": "chat.completion", "model": model,
            "choices": [{"index": 0, "message": {"role": "assistant", "content": FAKE_REPLY}, "finish_reason": "stop"}],
            "usage": usage})
    } else {
        json!({"id": "cmpl-fake", "object": "text_completion", "model": model,
            "choices": [{"index": 0, "text": FAKE_REPLY, "finish_reason": "stop"}],
            "usage": usage})
    };
    axum::Json(reply).into_response()
}

/// How many numbers each fake embedding has.
pub const EMBEDDING_DIMENSIONS: usize = 8;

async fn embeddings(
    State(e): State<Engine>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: String,
) -> Response {
    let body: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    e.record(&method, &uri, &headers, &body);
    e.log(format!("request: {method} {}", uri.path()));
    if !e.loaded() {
        let body = json!({"error": {"code": 503, "message": "Loading model", "type": "unavailable_error"}});
        return (StatusCode::SERVICE_UNAVAILABLE, axum::Json(body)).into_response();
    }
    let inputs: Vec<String> = match &body["input"] {
        Value::Array(items) => items.iter().map(|i| i.to_string()).collect(),
        other => vec![other.to_string()],
    };
    let data: Vec<Value> = inputs
        .iter()
        .enumerate()
        .map(|(index, text)| {
            // Deterministic per input text, so equal inputs embed equally.
            let seed = text
                .bytes()
                .fold(7u32, |h, b| h.wrapping_mul(31).wrapping_add(b.into()));
            let embedding: Vec<f64> = (0..EMBEDDING_DIMENSIONS as u32)
                .map(|d| f64::from(seed.wrapping_add(d * 97) % 1000) / 1000.0)
                .collect();
            json!({"object": "embedding", "index": index, "embedding": embedding})
        })
        .collect();
    let model = body["model"].as_str().unwrap_or(&e.served_name).to_owned();
    axum::Json(json!({
        "object": "list",
        "model": model,
        "data": data,
        "usage": {"prompt_tokens": inputs.len(), "total_tokens": inputs.len()},
    }))
    .into_response()
}
