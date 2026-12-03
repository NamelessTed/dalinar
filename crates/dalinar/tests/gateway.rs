//! The Gateway: one OpenAI-compatible address (`/v1`, on the same port as
//! the web UI and control API) for every running Instance. It lists the
//! ready Instances by Launch Profile name, routes chat completions,
//! completions and embeddings by the requested model name, streams without
//! buffering, and says clearly when a model isn't running.
//!
//! All against the fake Container Runtime, whose containers run a tiny
//! in-process OpenAI-speaking Engine.

use std::time::Duration;

use dalinar::containers::ContainerExit;
use dalinar_testkit::fakes::devices::{fake_host, r9700};
use dalinar_testkit::fakes::fake_engine::FAKE_REPLY;
use dalinar_testkit::flows::{
    TINY_FILE, TINY_REPO, create_profile, download, install, start_instance, tiny_source,
    wait_state,
};
use dalinar_testkit::sse::EventStream;
use dalinar_testkit::{FakeContainerRuntime, FakeDeviceProbe, TestHarness};
use serde_json::{Value, json};

const FIRST_R9700: &str = "0000:03:00.0";
const SECOND_R9700: &str = "0000:04:00.0";

/// A service with the fake Engine installed, the tiny Model downloaded and
/// one Launch Profile per R9700: `alpha` on the first, `beta` on the second.
struct Setup {
    svc: TestHarness,
    rt: FakeContainerRuntime,
    model: String,
    alpha: String,
    beta: String,
}

async fn setup() -> Setup {
    let rt = FakeContainerRuntime::new();
    let svc = TestHarness::builder()
        .fake_engine()
        .model_source(tiny_source())
        .container_runtime(rt.clone())
        .device_probe(FakeDeviceProbe::new(fake_host(vec![r9700(0), r9700(1)])))
        .start()
        .await;
    install(&svc, "fake-engine", "vulkan").await;
    let model = download(&svc, TINY_REPO, TINY_FILE).await;
    let mut s = Setup {
        svc,
        rt,
        model,
        alpha: String::new(),
        beta: String::new(),
    };
    s.alpha = s.profile("alpha", FIRST_R9700).await;
    s.beta = s.profile("beta", SECOND_R9700).await;
    s
}

impl Setup {
    /// Create a Launch Profile; returns its id.
    async fn profile(&self, name: &str, device: &str) -> String {
        let p = create_profile(
            &self.svc,
            json!({
                "name": name,
                "engine_id": "fake-engine",
                "build_id": "vulkan",
                "model_id": self.model,
                "devices": [device],
                "context_length": 4096,
            }),
        )
        .await;
        p["id"].as_str().unwrap().to_owned()
    }

    /// Start a Profile and wait until its Instance is ready; returns the
    /// Instance id.
    async fn ready(&self, events: &mut EventStream, profile_id: &str) -> String {
        let i = start_instance(&self.svc, profile_id).await;
        let id = i["id"].as_str().unwrap().to_owned();
        wait_state(events, &id, "ready").await;
        id
    }

    async fn model_ids(&self) -> Vec<String> {
        let list: Value = self.svc.get_json("/v1/models").await;
        assert_eq!(list["object"], "list");
        let mut ids: Vec<String> = list["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| {
                assert_eq!(m["object"], "model");
                m["id"].as_str().unwrap().to_owned()
            })
            .collect();
        ids.sort();
        ids
    }
}

#[tokio::test]
async fn the_model_list_shows_a_ready_instance_by_its_launch_profile_name() {
    let s = setup().await;
    assert!(s.model_ids().await.is_empty(), "nothing is running yet");

    let mut events = s.svc.events().await;
    s.ready(&mut events, &s.alpha).await;

    assert_eq!(s.model_ids().await, vec!["alpha"]);
}

#[tokio::test]
async fn the_model_list_shows_exactly_the_ready_instances() {
    let s = setup().await;
    let mut events = s.svc.events().await;
    let alpha = s.ready(&mut events, &s.alpha).await;

    // beta is still loading: not listed.
    s.rt.hold_loading();
    let beta = start_instance(&s.svc, &s.beta).await;
    let beta = beta["id"].as_str().unwrap().to_owned();
    assert_eq!(s.model_ids().await, vec!["alpha"]);

    s.rt.finish_loading();
    wait_state(&mut events, &beta, "ready").await;
    assert_eq!(s.model_ids().await, vec!["alpha", "beta"]);

    // Stopping and stopped are gone.
    s.svc
        .post(&format!("/api/instances/{alpha}/stop"), &json!({}))
        .await;
    assert_eq!(s.model_ids().await, vec!["beta"]);
    wait_state(&mut events, &alpha, "stopped").await;
    assert_eq!(s.model_ids().await, vec!["beta"]);

    // Crashed is gone too.
    let container = s.rt.running_containers().remove(0);
    s.rt.crash(
        &container.id,
        ContainerExit {
            code: 1,
            oom_killed: false,
        },
    );
    wait_state(&mut events, &beta, "crashed").await;
    assert!(s.model_ids().await.is_empty());
}

// Clients size their prompts by the window (Hermes Agent needs 64K and
// reads `context_length`, `max_model_len` and similar keys per entry).
#[tokio::test]
async fn each_listed_model_says_the_context_length_its_instance_runs_with() {
    let s = setup().await;
    let wide = create_profile(
        &s.svc,
        json!({
            "name": "wide",
            "engine_id": "fake-engine",
            "build_id": "vulkan",
            "model_id": s.model,
            "devices": [SECOND_R9700],
            "context_length": 65536,
        }),
    )
    .await;
    let wide = wide["id"].as_str().unwrap().to_owned();
    let mut events = s.svc.events().await;
    s.ready(&mut events, &s.alpha).await;
    s.ready(&mut events, &wide).await;

    let windows = |list: Value| -> Vec<(String, Value, Value)> {
        let mut out: Vec<_> = list["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| {
                (
                    m["id"].as_str().unwrap().to_owned(),
                    m["context_length"].clone(),
                    m["max_model_len"].clone(),
                )
            })
            .collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    };
    let expected = vec![
        ("alpha".to_owned(), json!(4096), json!(4096)),
        ("wide".to_owned(), json!(65536), json!(65536)),
    ];
    assert_eq!(windows(s.svc.get_json("/v1/models").await), expected);

    // Editing the Profile changes nothing until the Instance restarts: the
    // list says what the running Engine was given.
    let resp = s
        .svc
        .put(
            &format!("/api/launch-profiles/{wide}"),
            &json!({ "context_length": 8192 }),
        )
        .await;
    assert_eq!(resp.status(), 200);
    assert_eq!(windows(s.svc.get_json("/v1/models").await), expected);
}

impl Setup {
    /// The Launch Profile whose container got fake-Engine request `n`.
    fn profile_of_request(&self, n: usize) -> String {
        let reqs = self.rt.engine_requests();
        let container = &reqs[n].container_id;
        let c = self
            .rt
            .containers()
            .into_iter()
            .find(|c| &c.id == container)
            .unwrap();
        c.spec.labels["dalinar.launch_profile"].clone()
    }
}

#[tokio::test]
async fn a_chat_completion_goes_to_the_instance_named_by_the_model() {
    let s = setup().await;
    let mut events = s.svc.events().await;
    s.ready(&mut events, &s.alpha).await;
    s.ready(&mut events, &s.beta).await;

    let request = json!({
        "model": "beta",
        "messages": [{ "role": "user", "content": "Hi" }],
        "temperature": 0.25,
    });
    let reply: Value = s.svc.post_json("/v1/chat/completions", &request).await;
    assert_eq!(reply["object"], "chat.completion");
    assert_eq!(reply["choices"][0]["message"]["content"], FAKE_REPLY);

    let reqs = s.rt.engine_requests();
    assert_eq!(reqs.len(), 1, "{reqs:#?}");
    assert_eq!(reqs[0].route, "POST /v1/chat/completions");
    assert_eq!(reqs[0].body, request, "the body is passed on unchanged");
    assert_eq!(s.profile_of_request(0), s.beta);

    s.svc
        .post_json::<Value>(
            "/v1/chat/completions",
            &json!({ "model": "alpha", "messages": [] }),
        )
        .await;
    assert_eq!(s.profile_of_request(1), s.alpha);
}

#[tokio::test]
async fn completions_and_embeddings_go_to_the_instance_named_by_the_model() {
    let s = setup().await;
    let mut events = s.svc.events().await;
    s.ready(&mut events, &s.alpha).await;
    s.ready(&mut events, &s.beta).await;

    let completion: Value = s
        .svc
        .post_json(
            "/v1/completions",
            &json!({ "model": "alpha", "prompt": "Once upon a time" }),
        )
        .await;
    assert_eq!(completion["object"], "text_completion");
    assert_eq!(completion["choices"][0]["text"], FAKE_REPLY);

    let embedding: Value = s
        .svc
        .post_json(
            "/v1/embeddings",
            &json!({ "model": "beta", "input": ["one", "two"] }),
        )
        .await;
    assert_eq!(embedding["object"], "list");
    assert_eq!(embedding["data"].as_array().unwrap().len(), 2);
    assert_eq!(embedding["data"][1]["object"], "embedding");
    assert!(
        !embedding["data"][1]["embedding"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    let routes: Vec<String> =
        s.rt.engine_requests()
            .into_iter()
            .map(|r| r.route)
            .collect();
    assert_eq!(routes, ["POST /v1/completions", "POST /v1/embeddings"]);
    assert_eq!(s.profile_of_request(0), s.alpha);
    assert_eq!(s.profile_of_request(1), s.beta);
}

/// Read from a streaming response until `want` has arrived (5 s timeout);
/// returns everything read so far.
async fn read_until(resp: &mut reqwest::Response, got: &mut String, want: &str) {
    let deadline = Duration::from_secs(5);
    while !got.contains(want) {
        let chunk = tokio::time::timeout(deadline, resp.chunk())
            .await
            .unwrap_or_else(|_| panic!("no {want:?} within 5 s; got so far: {got:?}"))
            .expect("reading the stream")
            .unwrap_or_else(|| panic!("the stream ended before {want:?}; got: {got:?}"));
        got.push_str(std::str::from_utf8(&chunk).unwrap());
    }
}

/// The response headers, which must come while the Engine is still
/// streaming (a Gateway that buffers would wait for the whole reply).
async fn answered(
    request: impl std::future::Future<Output = reqwest::Response>,
) -> reqwest::Response {
    tokio::time::timeout(Duration::from_secs(5), request)
        .await
        .expect("the Gateway answered within 5 s, while the Engine was still streaming")
}

/// The text of every `data:` chunk's delta / text, and whether `[DONE]` came.
fn streamed_text(sse: &str) -> (String, bool) {
    let mut text = String::new();
    let mut done = false;
    for data in sse.lines().filter_map(|l| l.strip_prefix("data: ")) {
        if data == "[DONE]" {
            done = true;
            continue;
        }
        let chunk: Value = serde_json::from_str(data).unwrap();
        let choice = &chunk["choices"][0];
        text.push_str(
            choice["delta"]["content"]
                .as_str()
                .or(choice["text"].as_str())
                .unwrap_or(""),
        );
    }
    (text, done)
}

#[tokio::test]
async fn a_streamed_chat_completion_arrives_token_by_token_before_the_engine_finishes() {
    let s = setup().await;
    let mut events = s.svc.events().await;
    s.ready(&mut events, &s.alpha).await;

    // The Engine sends its first token, then waits: nothing more comes
    // from it until the test says so.
    s.rt.hold_streams();
    let mut resp = answered(s.svc.post(
        "/v1/chat/completions",
        &json!({ "model": "alpha", "stream": true, "messages": [{ "role": "user", "content": "Hi" }] }),
    ))
    .await;
    assert_eq!(resp.status(), 200);
    assert!(
        resp.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/event-stream")
    );

    let first = FAKE_REPLY.split_inclusive(' ').next().unwrap();
    let mut got = String::new();
    read_until(&mut resp, &mut got, "\n\n").await;
    let (text, done) = streamed_text(&got);
    assert_eq!(
        text, first,
        "only the first token, while the Engine is still going"
    );
    assert!(!done);

    s.rt.release_streams();
    read_until(&mut resp, &mut got, "[DONE]").await;
    assert!(
        resp.chunk().await.unwrap().is_none(),
        "the stream ends after [DONE]"
    );
    assert_eq!(streamed_text(&got), (FAKE_REPLY.to_owned(), true));
}

#[tokio::test]
async fn a_streamed_completion_is_passed_through_too() {
    let s = setup().await;
    let mut events = s.svc.events().await;
    s.ready(&mut events, &s.beta).await;

    s.rt.hold_streams();
    let mut resp = answered(s.svc.post(
        "/v1/completions",
        &json!({ "model": "beta", "stream": true, "prompt": "Once" }),
    ))
    .await;
    let mut got = String::new();
    read_until(&mut resp, &mut got, "\n\n").await;
    assert!(!streamed_text(&got).1);
    s.rt.release_streams();
    read_until(&mut resp, &mut got, "[DONE]").await;
    assert_eq!(streamed_text(&got), (FAKE_REPLY.to_owned(), true));
}

/// Send a request for `model` and return (status, the OpenAI error object).
async fn openai_error(s: &Setup, path: &str, body: Value) -> (u16, Value) {
    let resp = s.svc.post(path, &body).await;
    let status = resp.status().as_u16();
    let body: Value = resp.json().await.unwrap();
    (status, body["error"].clone())
}

/// GET a path and return (status, the OpenAI error object).
async fn openai_get_error(s: &Setup, path: &str) -> (u16, Value) {
    let resp = s.svc.get(path).await;
    let status = resp.status().as_u16();
    let body: Value = resp.json().await.unwrap();
    (status, body["error"].clone())
}

/// The status, `Retry-After` header and OpenAI error object of a request.
async fn openai_error_with_retry(
    s: &Setup,
    path: &str,
    body: Value,
) -> (u16, Option<String>, Value) {
    let resp = s.svc.post(path, &body).await;
    let status = resp.status().as_u16();
    let retry = resp
        .headers()
        .get("retry-after")
        .map(|v| v.to_str().unwrap().to_owned());
    let body: Value = resp.json().await.unwrap();
    (status, retry, body["error"].clone())
}

// A Launch Profile that isn't serving is a 503, never a 404: clients such
// as Hermes Agent read 404/405/501 on POST /chat/completions as "this host
// has no Chat Completions API" (ticket 36).
#[tokio::test]
async fn a_launch_profile_that_isnt_running_is_a_503_naming_it() {
    let s = setup().await;
    let mut events = s.svc.events().await;
    let alpha = s.ready(&mut events, &s.alpha).await;

    // beta has a Launch Profile but no Instance.
    for path in ["/v1/chat/completions", "/v1/completions", "/v1/embeddings"] {
        let (status, retry, err) = openai_error_with_retry(
            &s,
            path,
            json!({ "model": "beta", "messages": [], "input": "x" }),
        )
        .await;
        assert_eq!(status, 503, "{path}");
        assert_eq!(retry, None, "nothing is starting: no point retrying");
        assert_eq!(err["type"], "invalid_request_error");
        assert_eq!(err["code"], "model_not_running");
        assert_eq!(err["param"], "model");
        let message = err["message"].as_str().unwrap();
        assert!(message.contains("'beta'"), "{message}");
        assert!(message.contains("isn't running"), "{message}");
    }

    // Once stopped, alpha isn't running either.
    s.svc
        .post(&format!("/api/instances/{alpha}/stop"), &json!({}))
        .await;
    wait_state(&mut events, &alpha, "stopped").await;
    let (status, _, err) = openai_error_with_retry(
        &s,
        "/v1/chat/completions",
        json!({ "model": "alpha", "messages": [] }),
    )
    .await;
    assert_eq!(
        (status, err["code"].as_str()),
        (503, Some("model_not_running"))
    );
    assert!(
        s.rt.engine_requests().is_empty(),
        "nothing reached an Engine"
    );
}

#[tokio::test]
async fn a_crashed_instance_is_a_503_too() {
    let s = setup().await;
    let mut events = s.svc.events().await;
    let alpha = s.ready(&mut events, &s.alpha).await;
    let container = s.rt.running_containers().remove(0);
    s.rt.crash(
        &container.id,
        ContainerExit {
            code: 1,
            oom_killed: false,
        },
    );
    wait_state(&mut events, &alpha, "crashed").await;
    let (status, retry, err) = openai_error_with_retry(
        &s,
        "/v1/chat/completions",
        json!({ "model": "alpha", "messages": [] }),
    )
    .await;
    assert_eq!(
        (status, retry, err["code"].as_str()),
        (503, None, Some("model_not_running"))
    );
    assert!(
        err["message"].as_str().unwrap().contains("crashed"),
        "{err}"
    );
}

#[tokio::test]
async fn a_loading_model_is_a_503_with_retry_after() {
    let s = setup().await;
    s.rt.hold_loading();
    let i = start_instance(&s.svc, &s.alpha).await;
    assert_eq!(i["state"], "starting");
    let (status, retry, err) = openai_error_with_retry(
        &s,
        "/v1/chat/completions",
        json!({ "model": "alpha", "messages": [] }),
    )
    .await;
    assert_eq!(
        (status, err["code"].as_str()),
        (503, Some("model_not_running"))
    );
    let retry: u64 = retry.expect("Retry-After while starting").parse().unwrap();
    assert!(retry >= 1, "{retry}");
    assert!(
        err["message"].as_str().unwrap().contains("starting"),
        "{err}"
    );
}

#[tokio::test]
async fn a_model_name_that_matches_nothing_is_a_400_model_not_found() {
    let s = setup().await;
    for path in ["/v1/chat/completions", "/v1/completions", "/v1/embeddings"] {
        let (status, retry, err) = openai_error_with_retry(
            &s,
            path,
            json!({ "model": "gamma", "messages": [], "input": "x" }),
        )
        .await;
        assert_eq!((status, retry), (400, None), "{path}");
        assert_eq!(err["type"], "invalid_request_error");
        assert_eq!(err["code"], "model_not_found");
        assert_eq!(err["param"], "model");
        let message = err["message"].as_str().unwrap();
        assert!(message.contains("'gamma'"), "{message}");
        assert!(message.contains("/v1/models"), "{message}");
    }
}

// Ticket 47: one model name, one answer. `GET /v1/models/{id}` gives the
// same 503 `model_not_running` as POST for a known-but-not-running Profile
// (ticket 36: a name matching a Launch Profile that isn't ready answers 503)
// and keeps 404 only for a name that matches no Profile at all.
#[tokio::test]
async fn a_known_but_stopped_model_answers_503_on_get_and_post_alike() {
    let s = setup().await;
    let mut events = s.svc.events().await;
    let alpha = s.ready(&mut events, &s.alpha).await;
    s.svc
        .post(&format!("/api/instances/{alpha}/stop"), &json!({}))
        .await;
    wait_state(&mut events, &alpha, "stopped").await;

    let (get_status, get_err) = openai_get_error(&s, "/v1/models/alpha").await;
    let (post_status, post_err) = openai_error(
        &s,
        "/v1/chat/completions",
        json!({ "model": "alpha", "messages": [] }),
    )
    .await;
    assert_eq!((get_status, post_status), (503, 503), "one name, one code");
    assert_eq!(get_err, post_err, "one name, one body");
    assert_eq!(get_err["code"], "model_not_running");
    assert_eq!(get_err["param"], "model");
    assert_eq!(get_err["type"], "invalid_request_error");
    assert!(
        get_err["message"].as_str().unwrap().contains("'alpha'"),
        "{get_err}"
    );
    assert!(
        s.rt.engine_requests().is_empty(),
        "nothing reached an Engine"
    );

    // Control: an unknown name on GET is a 404 (the name matches no Profile
    // and no Instance); POST keeps its documented 400 for the same name.
    let (get_status, get_err) = openai_get_error(&s, "/v1/models/gamma").await;
    assert_eq!(
        (get_status, get_err["code"].as_str()),
        (404, Some("model_not_found"))
    );
    assert_eq!(get_err["param"], "model");
    let (post_status, post_err) = openai_error(
        &s,
        "/v1/chat/completions",
        json!({ "model": "gamma", "messages": [] }),
    )
    .await;
    assert_eq!(
        (post_status, post_err["code"].as_str()),
        (400, Some("model_not_found"))
    );
    assert_eq!(post_err["param"], "model");
}

/// Hermes Agent's endpoint test, exactly: GET /models, then a 1-token chat
/// completion; 404, 405 and 501 mean "no Chat Completions API here".
#[tokio::test]
async fn hermes_agents_route_probe_never_sees_404_405_or_501() {
    let s = setup().await;
    let probe = |model: &str| json!({ "model": model, "max_tokens": 1, "messages": [{ "role": "user", "content": "hi" }] });
    // Nothing running, a Profile that isn't running, a model it doesn't know.
    for model in ["alpha", "nobody"] {
        let status = s
            .svc
            .post("/v1/chat/completions", &probe(model))
            .await
            .status();
        assert!(
            ![404, 405, 501].contains(&status.as_u16()),
            "{model}: {status}"
        );
    }
    let mut events = s.svc.events().await;
    s.ready(&mut events, &s.alpha).await;
    let first = s.model_ids().await.remove(0);
    let status = s
        .svc
        .post("/v1/chat/completions", &probe(&first))
        .await
        .status();
    assert_eq!(status, 200);
}

#[tokio::test]
async fn a_request_without_a_model_or_with_bad_json_is_an_openai_style_400() {
    let s = setup().await;
    let (status, err) = openai_error(&s, "/v1/chat/completions", json!({ "messages": [] })).await;
    assert_eq!(status, 400);
    assert_eq!(err["type"], "invalid_request_error");
    assert_eq!(err["param"], "model");

    let resp = s
        .svc
        .request(reqwest::Method::POST, "/v1/chat/completions")
        .header("content-type", "application/json")
        .body("{not json")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["type"], "invalid_request_error");
}

#[tokio::test]
async fn the_gateway_the_control_api_and_the_web_ui_share_one_port() {
    let svc = TestHarness::start().await;
    let info: Value = svc.get_json("/api/service").await;
    let gateway = info["gateway_url"].as_str().unwrap().to_owned();
    assert_eq!(
        gateway,
        svc.url("/v1"),
        "the Gateway is on the service's own port"
    );

    let models: Value = svc
        .client()
        .get(format!("{gateway}/models"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(models, json!({ "object": "list", "data": [] }));

    let ui = svc.get("/").await;
    assert_eq!(ui.status(), 200);
    assert!(
        ui.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/html")
    );
}

#[tokio::test]
async fn an_unknown_gateway_path_is_an_openai_style_404_not_the_ui() {
    let svc = TestHarness::start().await;
    for resp in [
        svc.get("/v1/no-such-thing").await,
        svc.post("/v1/audio/speech", &json!({ "model": "alpha" }))
            .await,
        // The base URL itself, as OpenAI answers it.
        svc.get("/v1").await,
        svc.get("/v1/").await,
    ] {
        let url = resp.url().to_string();
        assert_eq!(resp.status(), 404, "{url}");
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body["error"]["type"], "invalid_request_error", "{url}");
        assert_eq!(body["error"]["code"], "unknown_endpoint", "{url}");
    }
}

#[tokio::test]
async fn head_on_the_model_list_is_a_200_without_a_body() {
    let svc = TestHarness::start().await;
    let resp = svc
        .request(reqwest::Method::HEAD, "/v1/models")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert!(
        resp.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("application/json")
    );
    assert!(resp.bytes().await.unwrap().is_empty());

    let resp = svc
        .request(reqwest::Method::HEAD, "/v1")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 404);
}

#[tokio::test]
async fn the_wrong_method_on_a_gateway_route_is_an_openai_style_405() {
    let svc = TestHarness::start().await;
    for (method, path, allow) in [
        (reqwest::Method::GET, "/v1/chat/completions", "POST"),
        (reqwest::Method::GET, "/v1/embeddings", "POST"),
        (reqwest::Method::POST, "/v1/models", "GET,HEAD"),
    ] {
        let resp = svc
            .request(method.clone(), path)
            .header("content-type", "application/json")
            .body("{}")
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 405, "{method} {path}");
        let allowed = resp.headers()["allow"].to_str().unwrap().replace(' ', "");
        assert_eq!(allowed, allow, "{method} {path}");
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body["error"]["type"], "invalid_request_error");
        assert_eq!(body["error"]["code"], "method_not_allowed");
        let message = body["error"]["message"].as_str().unwrap();
        assert!(message.contains(path), "{message}");
    }
}

// OpenAI's "Retrieve model": one entry of the list, by id.
#[tokio::test]
async fn one_running_model_can_be_retrieved_by_its_id() {
    let s = setup().await;
    let mut events = s.svc.events().await;
    s.ready(&mut events, &s.alpha).await;

    let list: Value = s.svc.get_json("/v1/models").await;
    let one: Value = s.svc.get_json("/v1/models/alpha").await;
    assert_eq!(one, list["data"][0]);
    assert_eq!(one["context_length"], 4096);

    // beta has a Launch Profile but no Instance: known, not running.
    let (status, err) = openai_get_error(&s, "/v1/models/beta").await;
    assert_eq!(
        (status, err["code"].as_str()),
        (503, Some("model_not_running")),
        "beta"
    );
    assert_eq!(err["param"], "model");

    // gamma matches no Launch Profile and no Instance: absent, so 404.
    let (status, err) = openai_get_error(&s, "/v1/models/gamma").await;
    assert_eq!(
        (status, err["code"].as_str()),
        (404, Some("model_not_found")),
        "gamma"
    );
    assert_eq!(err["param"], "model");
}

#[tokio::test]
async fn an_engine_error_reaches_the_client_as_the_engine_sent_it() {
    let s = setup().await;
    let mut events = s.svc.events().await;
    s.ready(&mut events, &s.alpha).await;
    s.rt.fail_chat(500, "model exploded");

    let resp = s
        .svc
        .post(
            "/v1/chat/completions",
            &json!({ "model": "alpha", "messages": [] }),
        )
        .await;
    assert_eq!(resp.status(), 500);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["message"], "model exploded");
}

// Streamed requests that go wrong end as an OpenAI error the client's SDK
// raises, never as a stream that just stops (or never ends).

/// A streamed chat completion for `alpha`; the whole response (5 s timeout).
async fn streamed_reply(s: &Setup) -> (u16, String, String) {
    let resp = answered(s.svc.post(
        "/v1/chat/completions",
        &json!({ "model": "alpha", "stream": true, "messages": [{ "role": "user", "content": "Hi" }] }),
    ))
    .await;
    let status = resp.status().as_u16();
    let content_type = resp.headers()["content-type"].to_str().unwrap().to_owned();
    let body = tokio::time::timeout(Duration::from_secs(5), resp.text())
        .await
        .expect("the response ended within 5 s")
        .expect("the response ended cleanly, not with a broken connection");
    (status, content_type, body)
}

/// The `error` of the last `data:` event of an SSE body.
fn last_sse_error(sse: &str) -> Value {
    let last = sse
        .lines()
        .filter_map(|l| l.strip_prefix("data: "))
        .next_back()
        .unwrap_or_else(|| panic!("no data events in {sse:?}"));
    let event: Value = serde_json::from_str(last).unwrap_or_else(|e| panic!("{e}: {last:?}"));
    event["error"].clone()
}

#[tokio::test]
async fn a_streamed_request_the_engine_refuses_is_its_error_with_its_status() {
    // How llama.cpp refuses a prompt bigger than its context, stream or not.
    let s = setup().await;
    let mut events = s.svc.events().await;
    s.ready(&mut events, &s.alpha).await;
    s.rt.fail_chat(
        400,
        "request (9000 tokens) exceeds the available context size (4096 tokens), try increasing it",
    );
    let (status, content_type, body) = streamed_reply(&s).await;
    assert_eq!(status, 400);
    assert!(
        content_type.starts_with("application/json"),
        "{content_type}"
    );
    let body: Value = serde_json::from_str(&body).unwrap();
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("exceeds the available context size")
    );
}

#[tokio::test]
async fn an_error_the_engine_sends_mid_stream_outside_data_lines_becomes_a_data_event() {
    // Older llama.cpp sent `error: {...}` (a field SSE parsers ignore); some
    // proxies send the bare JSON. Either way the client would see a stream
    // that just stops.
    let s = setup().await;
    let mut events = s.svc.events().await;
    s.ready(&mut events, &s.alpha).await;
    let refusal = r#"{"code":400,"message":"the request exceeds the available context size. try increasing the context size or enable context shift","type":"invalid_request_error"}"#;
    for raw in [
        format!("error: {refusal}\n\ndata: [DONE]\n\n"),
        format!("{{\"error\":{refusal}}}\n"),
    ] {
        s.rt.end_streams_with(&raw);
        let (status, content_type, body) = streamed_reply(&s).await;
        assert_eq!(status, 200);
        assert!(content_type.starts_with("text/event-stream"));
        let first = FAKE_REPLY.split_inclusive(' ').next().unwrap();
        assert_eq!(streamed_text(&body).0, first, "{body}");
        let error_event = body
            .lines()
            .filter_map(|l| l.strip_prefix("data: "))
            .find(|d| d.contains("\"error\""))
            .unwrap_or_else(|| panic!("no error data event in {body:?}"));
        let error_event: Value = serde_json::from_str(error_event).unwrap();
        assert_eq!(
            error_event["error"],
            serde_json::from_str::<Value>(refusal).unwrap(),
            "{body}"
        );
        assert!(
            !body.contains("\nerror:") && !body.starts_with("error:"),
            "{body}"
        );
    }
}

#[tokio::test]
async fn a_stream_the_engine_breaks_off_ends_with_an_openai_error_event() {
    let s = setup().await;
    let mut events = s.svc.events().await;
    s.ready(&mut events, &s.alpha).await;
    s.rt.break_streams();
    let (status, _, body) = streamed_reply(&s).await;
    assert_eq!(status, 200);
    let first = FAKE_REPLY.split_inclusive(' ').next().unwrap();
    assert!(body.contains(first), "{body}");
    let err = last_sse_error(&body);
    assert_eq!(err["type"], "server_error", "{body}");
    assert_eq!(err["code"], "instance_stream_broken", "{body}");
    assert!(
        err["message"].as_str().unwrap().contains("'alpha'"),
        "{body}"
    );
}
