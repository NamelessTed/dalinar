//! Another machine on the network, for network access tests (19).
//!
//! The harness tells the service to treat the loopback address
//! [`REMOTE_IP`] as a remote peer and to listen for the network on
//! 127.0.0.1, so these tests never open a real LAN interface. A
//! [`Remote`] connects *from* [`REMOTE_IP`]: the service decides it isn't
//! the Host by the socket's peer address alone, exactly as it would for a
//! Windows PC in the office.
//!
//! ```ignore
//! let remote = svc.remote();
//! remote.get(&remote.https("/api/host")).send().await  // 401 login_required
//! let session = remote.login("correct horse").await;
//! session.get("/api/host").await                        // 200
//! ```

use std::net::{IpAddr, Ipv4Addr};

use reqwest::header::{COOKIE, HeaderMap, SET_COOKIE};
use reqwest::{Method, RequestBuilder, Response};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// The address remote peers connect from in tests.
pub const REMOTE_IP: IpAddr = IpAddr::V4(Ipv4Addr::new(127, 0, 0, 2));

/// The session cookie's name (`__Host-` prefix: Secure, Path=/, no Domain).
pub const SESSION_COOKIE: &str = "__Host-dalinar_session";

/// A client on "another machine": it connects from [`REMOTE_IP`], speaks
/// HTTPS to the service's self-signed certificate (it records the
/// certificate it was shown, see [`served_certificate_sha256`]) and keeps no
/// cookies unless told to.
#[derive(Clone)]
pub struct Remote {
    port: u16,
    client: reqwest::Client,
}

impl Remote {
    /// Negotiates HTTP/2 over TLS (ALPN), like a browser.
    pub(crate) fn new(port: u16) -> Self {
        Self::with(port, |b| b)
    }

    /// The same machine with an HTTP/1.1-only client (curl, many SDKs).
    pub fn http1_only(&self) -> Self {
        Self::with(self.port, |b| b.http1_only())
    }

    fn with(port: u16, f: impl FnOnce(reqwest::ClientBuilder) -> reqwest::ClientBuilder) -> Self {
        let builder = reqwest::Client::builder()
            .local_address(REMOTE_IP)
            .no_proxy()
            .danger_accept_invalid_certs(true)
            .tls_info(true)
            .timeout(std::time::Duration::from_secs(10));
        let client = f(builder).build().expect("remote client");
        Self { port, client }
    }

    /// `https://127.0.0.1:<port><path>`: the service as the network sees it.
    pub fn https(&self, path: &str) -> String {
        format!("https://127.0.0.1:{}{path}", self.port)
    }

    /// `http://127.0.0.1:<port><path>`: plain HTTP, which the network must
    /// never be offered.
    pub fn http(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    pub fn client(&self) -> &reqwest::Client {
        &self.client
    }

    pub fn request(&self, method: Method, url: &str) -> RequestBuilder {
        self.client.request(method, url)
    }

    /// `GET` an HTTPS path, returning the response (or the connection
    /// error: a refused or dropped connection is an answer too).
    pub async fn get(&self, path: &str) -> reqwest::Result<Response> {
        self.client.get(self.https(path)).send().await
    }

    /// A Gateway request with `Authorization: Bearer <key>` (or none).
    pub async fn gateway(&self, method: Method, path: &str, key: Option<&str>) -> Response {
        let mut req = self.client.request(method, self.https(path));
        if let Some(k) = key {
            req = req.bearer_auth(k);
        }
        req.send()
            .await
            .unwrap_or_else(|e| panic!("remote Gateway {path}: {e}"))
    }

    /// `POST /api/session` with the password, returning the raw response.
    pub async fn try_login(&self, password: &str) -> Response {
        self.client
            .post(self.https("/api/session"))
            .json(&json!({ "password": password }))
            .send()
            .await
            .expect("POST /api/session")
    }

    /// Log in, asserting success, and keep the session cookie and CSRF
    /// token for later requests.
    pub async fn login(&self, password: &str) -> RemoteSession {
        let resp = self.try_login(password).await;
        let status = resp.status();
        let cookie = session_cookie(resp.headers());
        let body: Value = resp.json().await.expect("login JSON");
        assert!(status.is_success(), "login -> {status}: {body}");
        let csrf = body["csrf_token"]
            .as_str()
            .expect("login returns a csrf_token")
            .to_owned();
        RemoteSession {
            remote: self.clone(),
            cookie: cookie.expect("login sets the session cookie"),
            csrf,
        }
    }
}

/// The `name=value` of the session cookie a response sets, if any.
pub fn session_cookie(headers: &HeaderMap) -> Option<String> {
    headers
        .get_all(SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find(|c| c.starts_with(&format!("{SESSION_COOKIE}=")))
        .map(|c| c.split(';').next().unwrap().to_owned())
}

/// The full `Set-Cookie` header for the session cookie, attributes included.
pub fn session_set_cookie(headers: &HeaderMap) -> Option<String> {
    headers
        .get_all(SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find(|c| c.starts_with(&format!("{SESSION_COOKIE}=")))
        .map(str::to_owned)
}

/// SHA-256 (uppercase hex, colon-separated) of the certificate the server
/// presented on this response's connection.
pub fn served_certificate_sha256(resp: &Response) -> Option<String> {
    let info = resp.extensions().get::<reqwest::tls::TlsInfo>()?;
    let der = info.peer_certificate()?;
    Some(
        Sha256::digest(der)
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect::<Vec<_>>()
            .join(":"),
    )
}

/// A logged-in remote browser: sends the session cookie on every request
/// and the CSRF token on state-changing ones, as the web UI does.
#[derive(Clone)]
pub struct RemoteSession {
    pub remote: Remote,
    pub cookie: String,
    pub csrf: String,
}

impl RemoteSession {
    /// A request carrying the cookie (and the CSRF token unless it's a GET).
    pub fn request(&self, method: Method, path: &str) -> RequestBuilder {
        let mut req = self
            .remote
            .client
            .request(method.clone(), self.remote.https(path))
            .header(COOKIE, &self.cookie);
        if method != Method::GET {
            req = req.header("x-csrf-token", &self.csrf);
        }
        req
    }

    pub async fn get(&self, path: &str) -> Response {
        self.request(Method::GET, path)
            .send()
            .await
            .unwrap_or_else(|e| panic!("remote GET {path}: {e}"))
    }

    /// `GET` and decode, asserting 2xx.
    pub async fn get_json(&self, path: &str) -> Value {
        let resp = self.get(path).await;
        let status = resp.status();
        let body = resp.text().await.unwrap();
        assert!(status.is_success(), "remote GET {path} -> {status}: {body}");
        serde_json::from_str(&body).unwrap()
    }

    pub async fn send(&self, method: Method, path: &str, body: Option<Value>) -> Response {
        let mut req = self.request(method, path);
        if let Some(b) = body {
            req = req.json(&b);
        }
        req.send()
            .await
            .unwrap_or_else(|e| panic!("remote {path}: {e}"))
    }
}
