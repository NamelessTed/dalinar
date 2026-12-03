//! Talking to a running Engine over its OpenAI-compatible API: the
//! manifest's health check and the one-click test prompt.

use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::view::TestPromptError;

/// How long a test prompt may take (a cold first token on a big Model).
pub const TEST_PROMPT_TIMEOUT: Duration = Duration::from_secs(120);

pub const DEFAULT_TEST_PROMPT: &str = "Reply with one short friendly sentence.";

/// One health probe: true if `url` answered `expect_status`.
pub async fn healthy(client: &reqwest::Client, url: &str, expect_status: u16) -> bool {
    match client.get(url).timeout(Duration::from_secs(5)).send().await {
        Ok(r) => r.status().as_u16() == expect_status,
        Err(_) => false,
    }
}

/// Probe `url` every `interval` until healthy (true) or `deadline` (false).
pub async fn wait_healthy(
    client: &reqwest::Client,
    url: &str,
    expect_status: u16,
    interval: Duration,
    deadline: tokio::time::Instant,
) -> bool {
    loop {
        if healthy(client, url, expect_status).await {
            return true;
        }
        if tokio::time::Instant::now() + interval > deadline {
            return false;
        }
        tokio::time::sleep(interval).await;
    }
}

pub struct Answer {
    pub reply: String,
    pub completion_tokens: Option<u64>,
}

/// Send a short chat completion to the Engine at `base` (`http://host:port`).
pub async fn test_prompt(
    client: &reqwest::Client,
    base: &str,
    key: Option<&str>,
    model: &str,
    prompt: &str,
) -> (Result<Answer, TestPromptError>, Duration) {
    let started = Instant::now();
    let body = json!({
        "model": model,
        "messages": [{ "role": "user", "content": prompt }],
        // A reasoning Model (Paiton's Inkling 2, default effort 0.9) can
        // spend hundreds of hidden "thinking" tokens before the visible
        // reply starts; 64 cut it off mid-thought every time, leaving both
        // `content` and `reasoning_content` empty ("the Engine's answer
        // has no message") even though the Model was working fine.
        "max_tokens": 1024,
        "stream": false,
    });
    let err = |code: &str, message: String| TestPromptError {
        code: code.to_owned(),
        message,
    };
    let result = async {
        let mut req = client
            .post(format!("{base}/v1/chat/completions"))
            .timeout(TEST_PROMPT_TIMEOUT)
            .json(&body);
        if let Some(k) = key {
            req = req.bearer_auth(k);
        }
        let resp = req.send().await.map_err(|e| {
            if e.is_timeout() {
                err(
                    "timeout",
                    format!(
                        "The Engine didn't answer within {} s",
                        TEST_PROMPT_TIMEOUT.as_secs()
                    ),
                )
            } else {
                err("unreachable", format!("Couldn't reach the Engine: {e}"))
            }
        })?;
        let status = resp.status();
        let text = resp
            .text()
            .await
            .map_err(|e| err("unreachable", format!("The answer was cut off: {e}")))?;
        let json: Option<Value> = serde_json::from_str(&text).ok();
        if !status.is_success() {
            let detail = json
                .as_ref()
                .and_then(|j| j["error"]["message"].as_str().map(str::to_owned))
                .unwrap_or_else(|| text.trim().chars().take(500).collect());
            return Err(err(
                "engine_error",
                format!("The Engine answered {status}: {detail}"),
            ));
        }
        let json = json.ok_or_else(|| {
            err(
                "bad_reply",
                format!(
                    "The Engine's answer isn't JSON: {}",
                    text.chars().take(200).collect::<String>()
                ),
            )
        })?;
        let message = &json["choices"][0]["message"];
        // Reasoning Models may spend a short budget thinking.
        let reply = message["content"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                message["reasoning_content"]
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
            });
        let reply = match reply {
            Some(r) => r,
            None if json["choices"][0]["finish_reason"].as_str() == Some("length") => {
                return Err(err(
                    "bad_reply",
                    format!(
                        "The Engine spent its whole {} -token reply budget thinking and never \
                         got to an answer. A reasoning Model may need a lower reasoning effort \
                         or a longer reply budget.",
                        json["usage"]["completion_tokens"]
                            .as_u64()
                            .unwrap_or_default()
                    ),
                ));
            }
            None => {
                return Err(err(
                    "bad_reply",
                    "The Engine's answer has no message".into(),
                ));
            }
        };
        Ok(Answer {
            reply: reply.trim().to_owned(),
            completion_tokens: json["usage"]["completion_tokens"].as_u64(),
        })
    }
    .await;
    (result, started.elapsed())
}
