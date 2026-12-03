//! The shell's view of the local service: its address, Instances, Kill All.
//! Everything goes through the service's public HTTP interface; the shell
//! never starts, stops, or restarts the service. Live data comes from the
//! service's streaming channel, never from polling (UI rules).

use bytes::Bytes;
use futures_util::StreamExt;
use serde_json::Value;

use dalinar::config::DEFAULT_PORT;

/// The service address the shell wraps: `DALINAR_SHELL_URL`, else the
/// packaged user service's default loopback port.
pub fn base_url() -> String {
    base_url_from(&|key| std::env::var(key).ok())
}

/// The same, reading the environment through `get` (testable).
pub fn base_url_from(get: &dyn Fn(&str) -> Option<String>) -> String {
    get("DALINAR_SHELL_URL").unwrap_or_else(|| format!("http://127.0.0.1:{DEFAULT_PORT}"))
}

/// `GET /api/instances` — the `InstancesView` payload the tray menu is built
/// from.
pub async fn fetch_instances(base: &str) -> Result<Value, String> {
    let resp = reqwest::Client::new()
        .get(format!("{base}/api/instances"))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    resp.json().await.map_err(|e| e.to_string())
}

/// `POST /api/instances/kill-all` — the tray's Kill All.
pub async fn kill_all(base: &str) -> Result<(), String> {
    let resp = reqwest::Client::new()
        .post(format!("{base}/api/instances/kill-all"))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if resp.status().is_success() {
        Ok(())
    } else {
        Err(format!("kill-all: {}", resp.status()))
    }
}

/// A live `instances` feed from `GET /api/events` (Server-Sent Events):
/// the retained payload first, then every change. The tray menu rebuilds
/// from each payload; when the stream ends, the caller reconnects and the
/// retained state replays the current Instances.
pub struct Instances {
    body: futures_util::stream::BoxStream<'static, reqwest::Result<Bytes>>,
    /// Raw bytes, decoded one complete message at a time: a chunk may end
    /// in the middle of a multi-byte character.
    buf: Vec<u8>,
}

impl Instances {
    /// Open `GET /api/events` on `base`, keeping only the `instances` topic.
    pub async fn open(base: &str) -> Result<Instances, String> {
        let resp = reqwest::Client::new()
            .get(format!("{base}/api/events"))
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !resp.status().is_success() {
            return Err(format!("events: {}", resp.status()));
        }
        Ok(Instances {
            body: resp.bytes_stream().boxed(),
            buf: Vec::new(),
        })
    }

    /// The next `instances` payload; None once the stream ends (reconnect).
    pub async fn next_instances(&mut self) -> Option<Value> {
        loop {
            if let Some(data) = self.take_instances() {
                return Some(data);
            }
            match self.body.next().await {
                None => return None,
                Some(Err(_)) => return None,
                // `\r\n` line ends become `\n` (JSON data never holds a raw `\r`).
                Some(Ok(chunk)) => self.buf.extend(chunk.iter().filter(|&&b| b != b'\r')),
            }
        }
    }

    /// Pop complete SSE messages off the buffer until one is `instances`.
    /// Comment-only messages (keep-alives) are skipped.
    fn take_instances(&mut self) -> Option<Value> {
        loop {
            let end = self.buf.windows(2).position(|w| w == b"\n\n")?;
            let raw = String::from_utf8_lossy(&self.buf[..end]).into_owned();
            self.buf.drain(..end + 2);

            let mut topic = String::from("message");
            let mut data = Vec::new();
            for line in raw.lines() {
                if let Some(v) = line.strip_prefix("event:") {
                    topic = v.trim().to_owned();
                } else if let Some(v) = line.strip_prefix("data:") {
                    data.push(v.strip_prefix(' ').unwrap_or(v).to_owned());
                }
            }
            if data.is_empty() {
                continue;
            }
            if topic != "instances" {
                continue;
            }
            let joined = data.join("\n");
            match serde_json::from_str(&joined) {
                Ok(value) => return Some(value),
                Err(_) => continue,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(chunks: Vec<&'static [u8]>) -> Instances {
        let body =
            futures_util::stream::iter(chunks.into_iter().map(|c| Ok(Bytes::from_static(c))));
        Instances {
            body: body.boxed(),
            buf: Default::default(),
        }
    }

    #[tokio::test]
    async fn a_character_split_across_chunks_survives() {
        // "Ária": `Á` is two bytes; the network may cut between them.
        let msg = "event: instances\ndata: {\"instances\":[{\"name\":\"Ária\"}]}\n\n".as_bytes();
        let cut = msg.iter().position(|&b| b == 0xC3).unwrap() + 1;
        let (a, b) = msg.split_at(cut);
        let mut feed = feed(vec![a.to_vec().leak(), b.to_vec().leak()]);
        let payload = feed.next_instances().await.unwrap();
        assert_eq!(payload["instances"][0]["name"], "Ária");
    }

    #[tokio::test]
    async fn other_topics_and_keep_alives_are_skipped() {
        let mut feed = feed(vec![
            b":\n\nevent: logs\ndata: {}\n\n",
            b"event: instances\r\ndata: {\"instances\":[]}\r\n\r\n",
        ]);
        let payload = feed.next_instances().await.unwrap();
        assert_eq!(payload["instances"], serde_json::json!([]));
        assert!(feed.next_instances().await.is_none(), "the stream ended");
    }
}
