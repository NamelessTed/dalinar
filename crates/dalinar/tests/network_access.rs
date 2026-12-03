//! Network access (19): Host-only by default; one switch opens the web UI
//! and the Gateway to the network over HTTPS, behind the Dalinar password
//! (web UI) and API keys (Gateway). Requests from the Host itself never need
//! either.
//!
//! "The network" here is 127.0.0.1 and "another machine" is a client
//! connecting from 127.0.0.2 (`dalinar_testkit::remote`), so no LAN
//! interface is ever opened. The service tells them apart by the socket's
//! peer address only.

use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use dalinar_testkit::fakes::devices::{fake_host, rx9060xt};
use dalinar_testkit::flows::{
    TINY_FILE, TINY_REPO, create_profile, download, install, start_instance, tiny_source,
    wait_state,
};
use dalinar_testkit::remote::{served_certificate_sha256, session_set_cookie};
use dalinar_testkit::{FakeDeviceProbe, TestHarness};
use reqwest::Method;
use serde_json::{Value, json};

const PASSWORD: &str = "correct horse battery";

async fn set_password(svc: &TestHarness, password: &str) {
    let _: Value = decode(
        svc.put("/api/access/password", &json!({ "password": password }))
            .await,
    )
    .await;
}

async fn switch(svc: &TestHarness, enabled: bool) -> Value {
    decode(
        svc.put("/api/access/network", &json!({ "enabled": enabled }))
            .await,
    )
    .await
}

/// Password set and network access on, from the Host.
async fn network_on(svc: &TestHarness) -> Value {
    set_password(svc, PASSWORD).await;
    switch(svc, true).await
}

async fn decode(resp: reqwest::Response) -> Value {
    let status = resp.status();
    let body = resp.text().await.unwrap();
    assert!(status.is_success(), "{status}: {body}");
    serde_json::from_str(&body).unwrap()
}

/// Plain HTTP/1.1 from "another machine" (127.0.0.2), without following
/// redirects: the reply's head and body.
async fn plain_http_from_the_network(port: u16, path: &str) -> (String, String) {
    plain_http_raw(
        port,
        &format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"),
    )
    .await
}

async fn plain_http_raw(port: u16, request: &str) -> (String, String) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket
        .bind(std::net::SocketAddr::new(
            dalinar_testkit::remote::REMOTE_IP,
            0,
        ))
        .unwrap();
    let mut stream = socket
        .connect(std::net::SocketAddr::from(([127, 0, 0, 1], port)))
        .await
        .unwrap();
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut reply = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), stream.read_to_end(&mut reply))
        .await
        .expect("the reply ends")
        .unwrap();
    let reply = String::from_utf8_lossy(&reply).into_owned();
    let (head, body) = reply.split_once("\r\n\r\n").unwrap_or((&reply, ""));
    (format!("{head}\r\n"), body.to_owned())
}

async fn error(resp: reqwest::Response) -> (u16, Value) {
    let status = resp.status().as_u16();
    let body: Value = resp.json().await.unwrap();
    (status, body)
}

#[tokio::test]
async fn is_host_only_by_default() {
    let svc = TestHarness::start().await;

    let access: Value = svc.get_json("/api/access").await;
    assert_eq!(access["network_access"], false);
    assert_eq!(access["password_set"], false);
    assert_eq!(access["listen"], format!("127.0.0.1:{}", svc.addr().port()));

    let remote = svc.remote();
    assert!(
        remote.get("/api/host").await.is_err(),
        "a remote HTTPS request was answered"
    );
    assert!(
        remote
            .client()
            .get(remote.http("/api/host"))
            .send()
            .await
            .is_err(),
        "a remote plain-HTTP request was answered"
    );

    // The Host itself is served as always.
    let host = svc.get("/api/host").await;
    assert_eq!(host.status(), 200);
}

#[tokio::test]
async fn network_access_cannot_be_switched_on_before_a_password_is_set() {
    let svc = TestHarness::start().await;

    let (status, body) = error(
        svc.put("/api/access/network", &json!({ "enabled": true }))
            .await,
    )
    .await;
    assert_eq!(status, 409);
    assert_eq!(body["error"]["code"], "password_required");

    let access: Value = svc.get_json("/api/access").await;
    assert_eq!(access["network_access"], false);
    assert!(svc.remote().get("/api/session").await.is_err());

    set_password(&svc, PASSWORD).await;
    let access = switch(&svc, true).await;
    assert_eq!(access["network_access"], true);
    assert_eq!(access["password_set"], true);
}

#[tokio::test]
async fn a_password_must_be_long_enough() {
    let svc = TestHarness::start().await;
    let (status, body) = error(
        svc.put("/api/access/password", &json!({ "password": "short" }))
            .await,
    )
    .await;
    assert_eq!(status, 400);
    assert_eq!(body["error"]["code"], "password_too_short");
    let access: Value = svc.get_json("/api/access").await;
    assert_eq!(access["password_set"], false);
}

#[tokio::test]
async fn the_network_is_served_https_with_a_certificate_dalinar_made_and_keeps() {
    let dir = tempfile::tempdir().unwrap();
    let svc = TestHarness::builder().data_dir(dir.path()).start().await;
    let access = network_on(&svc).await;
    let fingerprint = access["certificate"]["sha256_fingerprint"]
        .as_str()
        .expect("a certificate fingerprint")
        .to_owned();
    assert_eq!(fingerprint.len(), 32 * 3 - 1, "{fingerprint}");

    let remote = svc.remote();
    let resp = remote.get("/api/session").await.expect("HTTPS answers");
    assert_eq!(resp.status(), 200);
    assert_eq!(
        served_certificate_sha256(&resp).as_deref(),
        Some(fingerprint.as_str()),
        "the network is shown the certificate the Host reports"
    );

    // The certificate is downloadable, to trust or pin it in a front-end.
    let pem = svc.get("/api/access/certificate").await;
    assert_eq!(pem.status(), 200);
    assert!(pem.text().await.unwrap().contains("BEGIN CERTIFICATE"));

    // Plain HTTP from the network is pointed at the HTTPS address (39) and
    // served nothing else.
    let port = svc.addr().port();
    let (head, body) = plain_http_from_the_network(port, "/api/host").await;
    assert!(head.starts_with("HTTP/1.1 307 "), "{head}");
    let location = format!("https://127.0.0.1:{port}/api/host");
    assert!(
        head.lines()
            .any(|l| l.eq_ignore_ascii_case(&format!("location: {location}"))),
        "{head}"
    );
    assert!(
        head.to_ascii_lowercase()
            .contains("content-type: text/html"),
        "{head}"
    );
    assert!(body.contains(&format!("<a href=\"{location}\">")), "{body}");
    assert!(body.contains("HTTPS only"), "{body}");
    assert!(!body.contains("devices"), "{body}");
    // The address is the one the browser connected to, never its Host
    // header; a request line that isn't a plain path goes to `/`.
    let (head, _) = plain_http_raw(
        port,
        "GET http://evil.example/x HTTP/1.1\r\nHost: evil.example\r\n\r\n",
    )
    .await;
    assert!(
        head.to_ascii_lowercase()
            .contains(&format!("location: https://127.0.0.1:{port}/\r\n")),
        "{head}"
    );
    // A browser following it lands on the HTTPS service.
    let followed = remote.client().get(remote.http("/")).send().await.unwrap();
    assert_eq!(followed.status(), 200);
    assert_eq!(followed.url().scheme(), "https");

    // The same certificate after a restart (front-ends may have pinned it),
    // and network access comes back on by itself.
    svc.stop().await;
    let svc = TestHarness::builder().data_dir(dir.path()).start().await;
    let access: Value = svc.get_json("/api/access").await;
    assert_eq!(access["network_access"], true);
    assert_eq!(access["certificate"]["sha256_fingerprint"], fingerprint);
    let resp = svc
        .remote()
        .get("/api/session")
        .await
        .expect("HTTPS answers");
    assert_eq!(
        served_certificate_sha256(&resp).as_deref(),
        Some(fingerprint.as_str())
    );
}

#[tokio::test]
async fn the_remote_web_ui_needs_the_password() {
    let svc = TestHarness::start().await;
    network_on(&svc).await;
    let remote = svc.remote();

    // The UI shell loads (it shows the login form); the data doesn't.
    let shell = remote.get("/").await.unwrap();
    assert_eq!(shell.status(), 200);
    let (status, body) = error(remote.get("/api/host").await.unwrap()).await;
    assert_eq!(status, 401);
    assert_eq!(body["error"]["code"], "login_required");
    let events = remote.get("/api/events").await.unwrap();
    assert_eq!(events.status(), 401);

    let session: Value = remote
        .get("/api/session")
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(session["host"], false);
    assert_eq!(session["logged_in"], false);

    // A wrong password gets nothing.
    let wrong = remote.try_login("not the password").await;
    assert!(session_set_cookie(wrong.headers()).is_none());
    let (status, body) = error(wrong).await;
    assert_eq!(status, 401);
    assert_eq!(body["error"]["code"], "wrong_password");

    // The right one gets a secure, script-proof, same-site session cookie.
    let ok = remote.try_login(PASSWORD).await;
    assert_eq!(ok.status(), 200);
    let set_cookie = session_set_cookie(ok.headers()).expect("a session cookie");
    for attr in ["Secure", "HttpOnly", "SameSite=Strict", "Path=/"] {
        assert!(set_cookie.contains(attr), "{set_cookie} lacks {attr}");
    }

    let session = remote.login(PASSWORD).await;
    let host = session.get_json("/api/host").await;
    assert!(host["devices"].is_array());
    let me: Value = session.get_json("/api/session").await;
    assert_eq!(me["logged_in"], true);
    assert_eq!(me["csrf_token"], session.csrf.as_str());
    let events = session.get("/api/events").await;
    assert_eq!(events.status(), 200);

    // Logging out ends the session.
    let out = session.send(Method::DELETE, "/api/session", None).await;
    assert_eq!(out.status(), 200);
    assert_eq!(session.get("/api/host").await.status(), 401);
}

#[tokio::test]
async fn a_logged_in_remote_browser_can_do_what_the_host_can() {
    let probe = FakeDeviceProbe::new(fake_host(vec![rx9060xt(0)]));
    let svc = TestHarness::builder()
        .fake_engine()
        .model_source(tiny_source())
        .device_probe(probe)
        .start()
        .await;
    network_on(&svc).await;
    install(&svc, "fake-engine", "vulkan").await;
    let model = download(&svc, TINY_REPO, TINY_FILE).await;
    let profile = create_profile(
        &svc,
        json!({
            "name": "tiny",
            "engine_id": "fake-engine",
            "build_id": "vulkan",
            "model_id": model,
            "devices": ["0000:03:00.0"],
            "context_length": 4096,
        }),
    )
    .await;
    let profile_id = profile["id"].as_str().unwrap().to_owned();

    let session = svc.remote().login(PASSWORD).await;
    let mut events = svc.events().await;
    let started = session
        .send(
            Method::POST,
            "/api/instances",
            Some(json!({ "launch_profile_id": profile_id })),
        )
        .await;
    assert!(started.status().is_success(), "{}", started.status());
    let started: Value = started.json().await.unwrap();
    let id = started["id"].as_str().unwrap().to_owned();
    wait_state(&mut events, &id, "ready").await;

    let keys = session
        .send(
            Method::POST,
            "/api/access/api-keys",
            Some(json!({ "name": "office" })),
        )
        .await;
    assert_eq!(keys.status(), 201);

    let stopped = session
        .send(Method::POST, &format!("/api/instances/{id}/stop"), None)
        .await;
    assert!(stopped.status().is_success(), "{}", stopped.status());
}

#[tokio::test]
async fn remote_changes_need_the_sessions_csrf_token_and_their_own_origin() {
    let svc = TestHarness::start().await;
    network_on(&svc).await;
    let session = svc.remote().login(PASSWORD).await;

    // No CSRF token: refused, and nothing was created.
    let resp = session
        .remote
        .request(Method::POST, &session.remote.https("/api/access/api-keys"))
        .header("cookie", &session.cookie)
        .json(&json!({ "name": "sneaky" }))
        .send()
        .await
        .unwrap();
    let (status, body) = error(resp).await;
    assert_eq!(status, 403);
    assert_eq!(body["error"]["code"], "csrf_token_invalid");

    // A wrong one, too.
    let resp = session
        .remote
        .request(Method::POST, &session.remote.https("/api/access/api-keys"))
        .header("cookie", &session.cookie)
        .header("x-csrf-token", "0".repeat(64))
        .json(&json!({ "name": "sneaky" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 403);

    // Another website's page can't use the session either.
    let resp = session
        .request(Method::POST, "/api/access/api-keys")
        .header("origin", "https://evil.example")
        .json(&json!({ "name": "sneaky" }))
        .send()
        .await
        .unwrap();
    let (status, body) = error(resp).await;
    assert_eq!(status, 403);
    assert_eq!(body["error"]["code"], "cross_origin_rejected");

    let keys: Value = svc.get_json("/api/access/api-keys").await;
    assert_eq!(keys["keys"], json!([]));

    // The page's own origin, with the token: fine.
    let resp = session
        .request(Method::POST, "/api/access/api-keys")
        .header("origin", session.remote.https(""))
        .json(&json!({ "name": "office" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 201);
}

#[tokio::test]
async fn api_keys_are_named_listed_and_revoked_one_at_a_time_and_stored_hashed() {
    let svc = TestHarness::start().await;
    set_password(&svc, PASSWORD).await;

    let a: Value = svc
        .post_json("/api/access/api-keys", &json!({ "name": "Open WebUI" }))
        .await;
    let b: Value = svc
        .post_json("/api/access/api-keys", &json!({ "name": "laptop" }))
        .await;
    let key_a = a["key"].as_str().expect("the key, shown once").to_owned();
    let key_b = b["key"].as_str().unwrap().to_owned();
    assert!(key_a.starts_with("dlr_") && key_a.len() >= 40, "{key_a}");
    assert_ne!(key_a, key_b);
    assert_eq!(a["name"], "Open WebUI");
    assert!(key_a.starts_with(a["prefix"].as_str().unwrap().trim_end_matches('…')));

    // Names are unique.
    let (status, body) = error(
        svc.post("/api/access/api-keys", &json!({ "name": "open webui" }))
            .await,
    )
    .await;
    assert_eq!(status, 409);
    assert_eq!(body["error"]["code"], "api_key_name_taken");
    let (status, _) = error(
        svc.post("/api/access/api-keys", &json!({ "name": "  " }))
            .await,
    )
    .await;
    assert_eq!(status, 400);

    // The list never shows a key again.
    let list: Value = svc.get_json("/api/access/api-keys").await;
    let names: Vec<_> = list["keys"]
        .as_array()
        .unwrap()
        .iter()
        .map(|k| k["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Open WebUI", "laptop"]);
    let text = list.to_string();
    assert!(!text.contains(&key_a) && !text.contains(&key_b), "{text}");
    assert!(list["keys"][0].get("key").is_none());
    let access: Value = svc.get_json("/api/access").await;
    assert!(!access.to_string().contains(&key_a));
    assert_eq!(access["api_keys"], list["keys"]);

    // On disk: hashes only, readable by the service's user only.
    let secrets = svc.data_dir().join("secrets");
    let on_disk = std::fs::read_to_string(secrets.join("api-keys.json")).unwrap();
    assert!(!on_disk.contains(&key_a[4..]) && !on_disk.contains(&key_b[4..]));
    let password = std::fs::read_to_string(secrets.join("dalinar-password")).unwrap();
    assert!(!password.contains(PASSWORD));
    assert!(password.starts_with("$argon2id$"), "{password}");
    for f in ["api-keys.json", "dalinar-password"] {
        let mode = std::fs::metadata(secrets.join(f))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600, "{f}");
    }

    // Revoke one; the other stays.
    let id = a["id"].as_str().unwrap();
    let revoked: Value = decode(svc.delete(&format!("/api/access/api-keys/{id}")).await).await;
    assert_eq!(revoked["revoked"], id);
    let list: Value = svc.get_json("/api/access/api-keys").await;
    assert_eq!(list["keys"].as_array().unwrap().len(), 1);
    assert_eq!(list["keys"][0]["name"], "laptop");
    let (status, body) = error(svc.delete(&format!("/api/access/api-keys/{id}")).await).await;
    assert_eq!(status, 404);
    assert_eq!(body["error"]["code"], "api_key_not_found");
}

#[tokio::test]
async fn network_gateway_requests_need_a_valid_key_and_revoked_keys_stop_at_once() {
    let svc = TestHarness::start().await;
    network_on(&svc).await;
    let remote = svc.remote();
    let a: Value = svc
        .post_json("/api/access/api-keys", &json!({ "name": "front-end a" }))
        .await;
    let b: Value = svc
        .post_json("/api/access/api-keys", &json!({ "name": "front-end b" }))
        .await;
    let (key_a, key_b) = (a["key"].as_str().unwrap(), b["key"].as_str().unwrap());

    let resp = remote.gateway(Method::GET, "/v1/models", None).await;
    assert_eq!(resp.status(), 401);
    assert_eq!(resp.headers()["www-authenticate"], "Bearer");
    let (_, body) = error(resp).await;
    assert_eq!(body["error"]["code"], "api_key_required");
    assert_eq!(body["error"]["type"], "invalid_request_error");

    let resp = remote
        .gateway(Method::GET, "/v1/models", Some("dlr_0000000000000000"))
        .await;
    let (status, body) = error(resp).await;
    assert_eq!(status, 401);
    assert_eq!(body["error"]["code"], "invalid_api_key");

    // A logged-in browser session is not a Gateway key.
    let session = remote.login(PASSWORD).await;
    assert_eq!(session.get("/v1/models").await.status(), 401);

    let ok = remote.gateway(Method::GET, "/v1/models", Some(key_a)).await;
    assert_eq!(ok.status(), 200);
    let models: Value = ok.json().await.unwrap();
    assert_eq!(models["object"], "list");
    let post = remote
        .gateway(Method::POST, "/v1/chat/completions", None)
        .await;
    assert_eq!(post.status(), 401);

    // Revoked: refused on the very next request (same client, so the same
    // kept-alive connection).
    let id = a["id"].as_str().unwrap();
    decode(svc.delete(&format!("/api/access/api-keys/{id}")).await).await;
    let (status, body) = error(remote.gateway(Method::GET, "/v1/models", Some(key_a)).await).await;
    assert_eq!(status, 401);
    assert_eq!(body["error"]["code"], "invalid_api_key");
    let other = remote.gateway(Method::GET, "/v1/models", Some(key_b)).await;
    assert_eq!(other.status(), 200);
}

#[tokio::test]
async fn the_network_gateway_reaches_running_instances_with_a_key() {
    let probe = FakeDeviceProbe::new(fake_host(vec![rx9060xt(0)]));
    let svc = TestHarness::builder()
        .fake_engine()
        .model_source(tiny_source())
        .device_probe(probe)
        .start()
        .await;
    network_on(&svc).await;
    install(&svc, "fake-engine", "vulkan").await;
    let model = download(&svc, TINY_REPO, TINY_FILE).await;
    let profile = create_profile(
        &svc,
        json!({
            "name": "tiny",
            "engine_id": "fake-engine",
            "build_id": "vulkan",
            "model_id": model,
            "devices": ["0000:03:00.0"],
            "context_length": 4096,
        }),
    )
    .await;
    let mut events = svc.events().await;
    let started = start_instance(&svc, profile["id"].as_str().unwrap()).await;
    let id = started["id"].as_str().unwrap().to_owned();
    wait_state(&mut events, &id, "ready").await;

    let key: Value = svc
        .post_json("/api/access/api-keys", &json!({ "name": "office" }))
        .await;
    let key = key["key"].as_str().unwrap();
    let remote = svc.remote();
    let models: Value = remote
        .gateway(Method::GET, "/v1/models", Some(key))
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(models["data"][0]["id"], "tiny");
    let chat = remote
        .client()
        .post(remote.https("/v1/chat/completions"))
        .bearer_auth(key)
        .json(&json!({ "model": "tiny", "messages": [{ "role": "user", "content": "hi" }] }))
        .send()
        .await
        .unwrap();
    assert_eq!(chat.status(), 200);
    let reply: Value = chat.json().await.unwrap();
    assert!(
        reply["choices"][0]["message"]["content"].is_string(),
        "{reply}"
    );
}

#[tokio::test]
async fn requests_from_the_host_need_neither_password_nor_key() {
    let svc = TestHarness::start().await;
    network_on(&svc).await;

    // Plain HTTP on loopback, as the local window and local front-ends use.
    assert_eq!(svc.get("/api/host").await.status(), 200);
    assert_eq!(svc.get("/v1/models").await.status(), 200);
    let key = svc
        .post("/api/access/api-keys", &json!({ "name": "local change" }))
        .await;
    assert_eq!(key.status(), 201);
    let session: Value = svc.get_json("/api/session").await;
    assert_eq!(session["host"], true);
    assert_eq!(session["logged_in"], true);
    assert_eq!(session["login_required"], false);

    // HTTPS from the Host is the Host too.
    let local_tls = reqwest::Client::builder()
        .danger_accept_invalid_certs(true)
        .build()
        .unwrap();
    let resp = local_tls
        .get(format!("https://127.0.0.1:{}/api/host", svc.addr().port()))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
}

#[tokio::test]
async fn a_header_never_makes_a_network_request_local() {
    let svc = TestHarness::start().await;
    network_on(&svc).await;
    let remote = svc.remote();
    let resp = remote
        .client()
        .get(remote.https("/api/host"))
        .header("x-forwarded-for", "127.0.0.1")
        .header("x-real-ip", "127.0.0.1")
        .header("forwarded", "for=127.0.0.1")
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);
    let gw = remote
        .client()
        .get(remote.https("/v1/models"))
        .header("x-forwarded-for", "127.0.0.1")
        .send()
        .await
        .unwrap();
    assert_eq!(gw.status(), 401);
}

#[tokio::test]
async fn websites_in_a_browser_on_the_host_get_nothing() {
    let svc = TestHarness::start().await;

    // DNS rebinding: a page on evil.example resolved to 127.0.0.1.
    let resp = svc
        .client()
        .get(svc.url("/api/host"))
        .header("host", format!("evil.example:{}", svc.addr().port()))
        .send()
        .await
        .unwrap();
    let (status, body) = error(resp).await;
    assert_eq!(status, 403);
    assert_eq!(body["error"]["code"], "host_not_allowed");
    let ok = svc
        .client()
        .get(svc.url("/api/host"))
        .header("host", format!("localhost:{}", svc.addr().port()))
        .send()
        .await
        .unwrap();
    assert_eq!(ok.status(), 200);

    // A cross-site form or fetch that changes something.
    let resp = svc
        .request(Method::POST, "/api/instances/kill-all")
        .header("origin", "https://evil.example")
        .send()
        .await
        .unwrap();
    let (status, body) = error(resp).await;
    assert_eq!(status, 403);
    assert_eq!(body["error"]["code"], "cross_origin_rejected");
    let own = svc
        .request(Method::POST, "/api/instances/kill-all")
        .header("origin", svc.base_url())
        .send()
        .await
        .unwrap();
    assert!(own.status().is_success(), "{}", own.status());
}

#[tokio::test]
async fn switching_network_access_off_locks_the_host_down_at_once() {
    let svc = TestHarness::start().await;
    network_on(&svc).await;
    let key: Value = svc
        .post_json("/api/access/api-keys", &json!({ "name": "office" }))
        .await;
    let key = key["key"].as_str().unwrap().to_owned();
    let remote = svc.remote();
    let session = remote.login(PASSWORD).await;

    // An open streaming channel and a kept-alive Gateway connection.
    let mut stream = session.get("/api/events").await;
    assert_eq!(stream.status(), 200);
    assert!(stream.chunk().await.unwrap().is_some());
    assert_eq!(
        remote
            .gateway(Method::GET, "/v1/models", Some(&key))
            .await
            .status(),
        200
    );

    let access = switch(&svc, false).await;
    assert_eq!(access["network_access"], false);
    assert_eq!(access["listen"], format!("127.0.0.1:{}", svc.addr().port()));

    // The open stream is cut...
    let cut = tokio::time::timeout(Duration::from_secs(5), async {
        while let Ok(Some(_)) = stream.chunk().await {}
    })
    .await;
    assert!(cut.is_ok(), "the remote event stream stayed open");
    // ...and nothing from the network is answered any more.
    assert!(remote.get("/api/session").await.is_err());
    assert!(
        remote
            .client()
            .get(remote.https("/v1/models"))
            .bearer_auth(&key)
            .send()
            .await
            .is_err()
    );
    // The Host carries on.
    assert_eq!(svc.get("/api/host").await.status(), 200);

    // Switching back on needs a fresh login: the old session is gone.
    switch(&svc, true).await;
    assert_eq!(session.get("/api/host").await.status(), 401);
    let saved: Value = svc.get_json("/api/access").await;
    assert_eq!(saved["network_access"], true);
}

#[tokio::test]
async fn switching_off_is_remembered_across_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let svc = TestHarness::builder().data_dir(dir.path()).start().await;
    network_on(&svc).await;
    switch(&svc, false).await;
    svc.stop().await;

    let svc = TestHarness::builder().data_dir(dir.path()).start().await;
    let access: Value = svc.get_json("/api/access").await;
    assert_eq!(access["network_access"], false);
    assert_eq!(access["password_set"], true);
    assert!(svc.remote().get("/api/session").await.is_err());
}

#[tokio::test]
async fn a_network_browser_needs_the_current_password_to_change_it() {
    let svc = TestHarness::start().await;
    network_on(&svc).await;
    let session = svc.remote().login(PASSWORD).await;

    let resp = session
        .send(
            Method::PUT,
            "/api/access/password",
            Some(json!({ "password": "a brand new password" })),
        )
        .await;
    let (status, body) = error(resp).await;
    assert_eq!(status, 403);
    assert_eq!(body["error"]["code"], "current_password_wrong");

    let resp = session
        .send(
            Method::PUT,
            "/api/access/password",
            Some(json!({ "password": "a brand new password", "current_password": PASSWORD })),
        )
        .await;
    assert_eq!(resp.status(), 200);

    // Every session ends with the old password; the new one logs in.
    assert_eq!(session.get("/api/host").await.status(), 401);
    let wrong = svc.remote().try_login(PASSWORD).await;
    assert_eq!(wrong.status(), 401);
    svc.remote().login("a brand new password").await;
}

#[tokio::test]
async fn repeated_wrong_passwords_make_that_address_wait() {
    let svc = TestHarness::start().await;
    network_on(&svc).await;
    let remote = svc.remote();
    for _ in 0..5 {
        assert_eq!(remote.try_login("guess").await.status(), 401);
    }
    // Even the right password is refused for a while now.
    let (status, body) = error(remote.try_login(PASSWORD).await).await;
    assert_eq!(status, 429);
    assert_eq!(body["error"]["code"], "too_many_attempts");
    // The Host is not affected.
    assert_eq!(svc.get("/api/host").await.status(), 200);
}

#[tokio::test]
async fn the_service_reports_network_access_and_the_remote_gateway_address() {
    let svc = TestHarness::start().await;
    let info: Value = svc.get_json("/api/service").await;
    assert_eq!(info["network_access"], false);

    network_on(&svc).await;
    let info: Value = svc.get_json("/api/service").await;
    assert_eq!(info["network_access"], true);
    assert_eq!(
        info["gateway_url"],
        format!("http://127.0.0.1:{}/v1", svc.addr().port())
    );

    // A remote browser is shown the address it reached the Host by, over
    // HTTP/2 (`:authority`) and HTTP/1.1 (`Host`) alike.
    for remote in [svc.remote(), svc.remote().http1_only()] {
        let session = remote.login(PASSWORD).await;
        let resp = session.get("/api/service").await;
        let version = resp.version();
        let info: Value = resp.json().await.unwrap();
        assert_eq!(
            info["gateway_url"],
            format!("https://127.0.0.1:{}/v1", svc.addr().port()),
            "{version:?}"
        );
    }
}

#[tokio::test]
async fn the_access_topic_follows_the_switch_and_the_keys() {
    let svc = TestHarness::start().await;
    let mut events = svc.events().await;
    let first = events.next_of("access").await;
    assert_eq!(first["network_access"], false);

    network_on(&svc).await;
    let mut events = svc.events().await;
    let on = events.next_of("access").await;
    assert_eq!(on["network_access"], true);
    assert_eq!(on["password_set"], true);

    svc.post_json::<Value>("/api/access/api-keys", &json!({ "name": "office" }))
        .await;
    let mut events = svc.events().await;
    let keys = events.next_of("access").await;
    assert_eq!(keys["api_keys"][0]["name"], "office");
    assert!(keys["api_keys"][0].get("key").is_none());
}

/// Wait for a streamed response to end (the server closed it, cleanly or
/// not); fails the test if it's still open after 5 s.
async fn ends(mut resp: reqwest::Response, what: &str) {
    let cut = tokio::time::timeout(Duration::from_secs(5), async {
        while let Ok(Some(_)) = resp.chunk().await {}
    })
    .await;
    assert!(cut.is_ok(), "{what} stayed open");
}

/// SPEC-B-6: a long-lived response lives no longer than what let it in. An
/// open event stream ends when its session is logged out or every session
/// is dropped by a password change; a streaming Gateway reply ends when its
/// API key is revoked.
#[tokio::test]
async fn open_streams_end_when_their_session_or_key_does() {
    let rt = dalinar_testkit::FakeContainerRuntime::new();
    let svc = TestHarness::builder()
        .fake_engine()
        .model_source(tiny_source())
        .container_runtime(rt.clone())
        .device_probe(FakeDeviceProbe::new(fake_host(vec![rx9060xt(0)])))
        .start()
        .await;
    network_on(&svc).await;
    let remote = svc.remote();

    // Logging out ends that session's stream, and only that one's.
    let a = remote.login(PASSWORD).await;
    let b = remote.login(PASSWORD).await;
    let mut a_stream = a.get("/api/events").await;
    assert!(a_stream.chunk().await.unwrap().is_some());
    let mut b_stream = b.get("/api/events").await;
    assert!(b_stream.chunk().await.unwrap().is_some());
    assert!(
        a.send(Method::DELETE, "/api/session", None)
            .await
            .status()
            .is_success()
    );
    ends(a_stream, "a logged-out session's event stream").await;
    let still = tokio::time::timeout(Duration::from_millis(300), b_stream.chunk()).await;
    assert!(
        still.is_err() || matches!(still, Ok(Ok(Some(_)))),
        "another session's stream carries on"
    );

    // A new password logs every remote browser out, streams included.
    set_password(&svc, "another long password").await;
    ends(b_stream, "an event stream after a password change").await;

    // A streaming Gateway reply ends when its key is revoked.
    install(&svc, "fake-engine", "vulkan").await;
    let model = download(&svc, TINY_REPO, TINY_FILE).await;
    let profile = create_profile(
        &svc,
        json!({
            "name": "tiny", "engine_id": "fake-engine", "build_id": "vulkan",
            "model_id": model, "devices": ["0000:03:00.0"], "context_length": 4096,
        }),
    )
    .await;
    let mut events = svc.events().await;
    let started = start_instance(&svc, profile["id"].as_str().unwrap()).await;
    wait_state(&mut events, started["id"].as_str().unwrap(), "ready").await;
    let key: Value = svc
        .post_json("/api/access/api-keys", &json!({ "name": "office" }))
        .await;
    let (key, key_id) = (key["key"].as_str().unwrap(), key["id"].as_str().unwrap());
    rt.hold_streams();
    let mut chat = remote
        .client()
        .post(remote.https("/v1/chat/completions"))
        .bearer_auth(key)
        .json(&json!({ "model": "tiny", "stream": true, "messages": [{ "role": "user", "content": "hi" }] }))
        .send()
        .await
        .unwrap();
    assert_eq!(chat.status(), 200);
    assert!(chat.chunk().await.unwrap().is_some(), "the first token");
    let resp = svc.delete(&format!("/api/access/api-keys/{key_id}")).await;
    assert!(resp.status().is_success(), "{}", resp.text().await.unwrap());
    ends(chat, "a Gateway stream after its key was revoked").await;
    rt.release_streams();
}

/// STD-7: Access reads the Host's name and addresses through the Device
/// Probe, like `/api/host`, so the URLs it offers, the certificate's names
/// and the DNS-rebinding guard all agree with what the probe reports.
#[tokio::test]
async fn access_uses_the_probes_hostname_and_addresses() {
    let probe = FakeDeviceProbe::new(fake_host(vec![rx9060xt(0)]));
    probe.set_lan_addresses(vec![
        "127.0.0.1".parse().unwrap(),
        "192.168.1.50".parse().unwrap(),
    ]);
    let svc = TestHarness::builder().device_probe(probe).start().await;
    let view = network_on(&svc).await;
    let port = svc.addr().port();
    // The harness listens on 127.0.0.1 only, so the LAN address is not
    // offered; the covered address comes first and the probe's name is the
    // convenience fallback last (acfb86d ordering).
    assert_eq!(
        view["network_urls"],
        json!([
            format!("https://127.0.0.1:{port}"),
            format!("https://test-host:{port}")
        ]),
        "{view:#}"
    );
    // The guard accepts the probe's name from the Host's browser.
    let resp = svc
        .client()
        .get(svc.url("/api/host"))
        .header("host", format!("test-host.local:{port}"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
}

/// Ticket 55: Access API responses are view structs now, not hand-built
/// `json!` literals. Lock the exact shape of every response that isn't
/// already pinned by field-by-field assertions elsewhere in this file, so
/// the refactor can't quietly add, drop or rename a field.
#[tokio::test]
async fn access_api_response_shapes_are_unchanged_by_the_view_struct_refactor() {
    let svc = TestHarness::start().await;

    // POST /api/session from the Host: no login needed.
    let resp = svc.post("/api/session", &json!({ "password": "" })).await;
    assert_eq!(resp.status(), 200);
    let body: Value = decode(resp).await;
    let mut keys: Vec<_> = body.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(keys, ["host", "logged_in"]);
    assert_eq!(body["logged_in"], true);
    assert_eq!(body["host"], true);

    // GET /api/session from the Host.
    let session: Value = svc.get_json("/api/session").await;
    let mut keys: Vec<_> = session.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(keys, ["csrf_token", "host", "logged_in", "login_required"]);
    assert!(session["csrf_token"].is_null());

    // DELETE /api/session.
    let resp = svc.delete("/api/session").await;
    assert_eq!(resp.status(), 200);
    let body: Value = decode(resp).await;
    let keys: Vec<_> = body.as_object().unwrap().keys().cloned().collect();
    assert_eq!(keys, ["logged_in"]);
    assert_eq!(body["logged_in"], false);

    // GET /api/access/api-keys: empty list wrapper.
    let list: Value = svc.get_json("/api/access/api-keys").await;
    let keys: Vec<_> = list.as_object().unwrap().keys().cloned().collect();
    assert_eq!(keys, ["keys"]);
    assert_eq!(list["keys"], json!([]));

    // POST /api/access/api-keys: the created view plus the one-time key.
    let created: Value = svc
        .post_json("/api/access/api-keys", &json!({ "name": "shape check" }))
        .await;
    let mut keys: Vec<_> = created.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(keys, ["created_at", "id", "key", "name", "prefix"]);

    // DELETE /api/access/api-keys/{id}: just the revoked id.
    let id = created["id"].as_str().unwrap();
    let revoked: Value = decode(svc.delete(&format!("/api/access/api-keys/{id}")).await).await;
    let keys: Vec<_> = revoked.as_object().unwrap().keys().cloned().collect();
    assert_eq!(keys, ["revoked"]);
    assert_eq!(revoked["revoked"], id);

    // POST /api/session from the network, once logged in.
    network_on(&svc).await;
    let remote = svc.remote();
    let session = remote.login(PASSWORD).await;
    let logged_in: Value = session.get_json("/api/session").await;
    let mut keys: Vec<_> = logged_in.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(keys, ["csrf_token", "host", "logged_in", "login_required"]);
    assert_eq!(logged_in["host"], false);
}
