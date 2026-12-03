//! Passing an Engine's SSE stream on, so that whatever goes wrong mid-stream
//! reaches the client as an OpenAI error event (`data: {"error": {...}}`),
//! which OpenAI SDKs raise, instead of a stream that just stops (36):
//!
//! - an `error: {...}` line (older llama.cpp; `error` is no SSE field, so
//!   parsers drop it) or a bare `{"error": ...}` JSON line becomes a `data:`
//!   event;
//! - an Engine that breaks the connection off gets a final
//!   `instance_stream_broken` error event, and the response ends cleanly.
//!
//! Everything else goes through byte for byte. Only a partial line is held
//! back until its newline, which an SSE client can't use before anyway, so
//! tokens still arrive as the Engine sends them.

use std::convert::Infallible;

use axum::body::Bytes;
use futures_util::{Stream, StreamExt};
use serde_json::{Value, json};

pub fn pass_on(
    model: String,
    upstream: impl Stream<Item = reqwest::Result<Bytes>> + Send + 'static,
) -> impl Stream<Item = Result<Bytes, Infallible>> + Send + 'static {
    let state = Passing {
        upstream: upstream.boxed(),
        pending: Vec::new(),
        done: false,
        model,
    };
    futures_util::stream::unfold(state, |mut s| async move {
        while !s.done {
            let mut out = Vec::new();
            match s.upstream.next().await {
                Some(Ok(chunk)) => {
                    s.pending.extend_from_slice(&chunk);
                    if let Some(end) = s.pending.iter().rposition(|&b| b == b'\n') {
                        let lines: Vec<u8> = s.pending.drain(..=end).collect();
                        for line in lines.split_inclusive(|&b| b == b'\n') {
                            pass_line(line, &mut out);
                        }
                    }
                }
                Some(Err(e)) => {
                    s.done = true;
                    s.flush(&mut out);
                    // End whatever event was open, then the error.
                    out.extend_from_slice(b"\n");
                    let error = json!({ "error": {
                        "message": format!(
                            "The Instance serving '{}' broke off its reply: {e}",
                            s.model
                        ),
                        "type": "server_error",
                        "param": null,
                        "code": "instance_stream_broken",
                    }});
                    out.extend_from_slice(format!("data: {error}\n\n").as_bytes());
                }
                None => {
                    s.done = true;
                    s.flush(&mut out);
                }
            }
            if !out.is_empty() {
                return Some((Ok(Bytes::from(out)), s));
            }
        }
        None
    })
}

struct Passing {
    upstream: futures_util::stream::BoxStream<'static, reqwest::Result<Bytes>>,
    /// The start of a line whose newline hasn't come yet.
    pending: Vec<u8>,
    done: bool,
    model: String,
}

impl Passing {
    /// The last line, if the stream ended without its newline.
    fn flush(&mut self, out: &mut Vec<u8>) {
        if !self.pending.is_empty() {
            let mut line = std::mem::take(&mut self.pending);
            line.push(b'\n');
            pass_line(&line, out);
        }
    }
}

/// One line (with its `\n`), rewritten if it's an error outside a `data:`
/// field.
fn pass_line(line: &[u8], out: &mut Vec<u8>) {
    match error_event(line) {
        Some(event) => out.extend_from_slice(format!("data: {event}\n\n").as_bytes()),
        None => out.extend_from_slice(line),
    }
}

/// `{"error": ...}` for an `error: ...` line or a bare JSON error line.
fn error_event(line: &[u8]) -> Option<Value> {
    let text = std::str::from_utf8(line)
        .ok()?
        .trim_end_matches(['\n', '\r']);
    if let Some(rest) = text.strip_prefix("error:") {
        let rest = rest.strip_prefix(' ').unwrap_or(rest);
        return Some(match serde_json::from_str::<Value>(rest) {
            Ok(v) if v.get("error").is_some() => v,
            Ok(v) => json!({ "error": v }),
            Err(_) => json!({ "error": {
                "message": rest, "type": "server_error", "param": null, "code": null,
            }}),
        });
    }
    if text.starts_with('{') {
        let v: Value = serde_json::from_str(text).ok()?;
        return v.get("error").is_some().then_some(v);
    }
    None
}
