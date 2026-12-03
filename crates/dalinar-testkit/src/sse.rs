//! A small Server-Sent Events client for `GET /api/events`.

use std::time::Duration;

use futures_util::StreamExt;
use futures_util::stream::BoxStream;
use serde_json::Value;

/// How long `next_of` waits before failing the test.
pub const EVENT_TIMEOUT: Duration = Duration::from_secs(5);

/// One SSE message: `event:` name, JSON `data:`, and the `id:` ordering
/// token (the bus's monotonic generation — see
/// [`dalinar::events::Event::generation`]).
#[derive(Debug, Clone)]
pub struct SseEvent {
    pub topic: String,
    pub data: Value,
    pub generation: u64,
}

pub struct EventStream {
    body: BoxStream<'static, reqwest::Result<bytes::Bytes>>,
    buf: String,
}

impl EventStream {
    pub(crate) fn new(resp: reqwest::Response) -> Self {
        Self {
            body: resp.bytes_stream().boxed(),
            buf: String::new(),
        }
    }

    /// The next event of any topic (panics after [`EVENT_TIMEOUT`]).
    pub async fn next(&mut self) -> SseEvent {
        tokio::time::timeout(EVENT_TIMEOUT, self.next_inner())
            .await
            .expect("timed out waiting for an SSE event")
    }

    /// Skip events until one on `topic` arrives and return its data.
    pub async fn next_of(&mut self, topic: &str) -> Value {
        let wait = async {
            loop {
                let e = self.next_inner().await;
                if e.topic == topic {
                    return e.data;
                }
            }
        };
        tokio::time::timeout(EVENT_TIMEOUT, wait)
            .await
            .unwrap_or_else(|_| panic!("timed out waiting for a `{topic}` event"))
    }

    async fn next_inner(&mut self) -> SseEvent {
        loop {
            if let Some(e) = self.take_message() {
                return e;
            }
            let chunk = self
                .body
                .next()
                .await
                .expect("SSE stream ended")
                .expect("SSE stream errored");
            self.buf.push_str(&String::from_utf8_lossy(&chunk));
        }
    }

    /// Pop one complete message (terminated by a blank line) off the buffer.
    /// Comment-only messages (keep-alives) are skipped.
    fn take_message(&mut self) -> Option<SseEvent> {
        loop {
            let normalized = self.buf.replace("\r\n", "\n");
            let end = normalized.find("\n\n")?;
            let raw = normalized[..end].to_owned();
            self.buf = normalized[end + 2..].to_owned();

            let mut topic = String::from("message");
            let mut data = Vec::new();
            let mut generation = 0u64;
            for line in raw.lines() {
                if let Some(v) = line.strip_prefix("event:") {
                    topic = v.trim().to_owned();
                } else if let Some(v) = line.strip_prefix("id:") {
                    generation = v.trim().parse().unwrap_or_else(|e| {
                        panic!("SSE `id:` was not a u64 generation ({e}): {v}")
                    });
                } else if let Some(v) = line.strip_prefix("data:") {
                    data.push(v.strip_prefix(' ').unwrap_or(v).to_owned());
                }
            }
            if data.is_empty() {
                continue;
            }
            let data = data.join("\n");
            let data = serde_json::from_str(&data)
                .unwrap_or_else(|e| panic!("SSE `{topic}` data is not JSON ({e}): {data}"));
            return Some(SseEvent {
                topic,
                data,
                generation,
            });
        }
    }
}
