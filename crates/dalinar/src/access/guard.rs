//! The access rules, applied to every request (web UI, control API,
//! Gateway) by one middleware.
//!
//! Who is asking comes from [`Peer`], which only the accept loop
//! (`server.rs`) sets, from the socket's peer address. A request without
//! one is treated as an unauthenticated network request (fail closed).
//!
//! - **From the Host** (loopback peer): no password, no key. Two checks
//!   keep *websites* in a local browser out: the `Host` header must name
//!   this machine (DNS rebinding), and a state-changing request carrying an
//!   `Origin` must come from the page's own origin (cross-site requests).
//! - **From the network**: only while network access is on, and only over
//!   TLS. `/v1` needs `Authorization: Bearer <API key>`. `/api` needs a
//!   login session cookie, plus the session's CSRF token in `x-csrf-token`
//!   and a same-origin `Origin` (if any) on state-changing calls.
//!   `/api/session` (log in / out) is open. Web UI assets are open: they
//!   hold no data, and the UI shows the login form.

use std::net::IpAddr;

use axum::Json;
use axum::extract::{FromRequestParts, Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde_json::json;

use super::same_secret;
use crate::api::ApiError;
use crate::state::AppState;

/// Who a request came from, as the accept loop saw the connection.
#[derive(Debug, Clone, Copy)]
pub struct Peer {
    pub ip: Option<IpAddr>,
    /// The peer address is the Host's own loopback.
    pub host: bool,
    /// The connection is TLS.
    pub tls: bool,
}

impl Peer {
    /// What a request with no recorded peer is taken for: a stranger.
    pub const UNKNOWN: Peer = Peer {
        ip: None,
        host: false,
        tls: false,
    };
}

impl<S: Send + Sync> FromRequestParts<S> for Peer {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        Ok(parts
            .extensions
            .get::<Peer>()
            .copied()
            .unwrap_or(Peer::UNKNOWN))
    }
}

pub const CSRF_HEADER: &str = "x-csrf-token";
pub const SESSION_COOKIE: &str = "__Host-dalinar_session";

pub async fn check(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let peer = req
        .extensions()
        .get::<Peer>()
        .copied()
        .unwrap_or(Peer::UNKNOWN);
    let mut resp = match decide(&state, &peer, &req) {
        None => {
            let credential = (!peer.host).then(|| credential(&req)).flatten();
            let resp = next.run(req).await;
            match credential {
                // A network response (an event stream, a streamed Gateway
                // reply) ends once what let it in is gone (SPEC-B-6).
                Some(c) => resp.map(|body| guarded(body, state.access.clone(), c)),
                None => resp,
            }
        }
        Some(refusal) => refusal,
    };
    let h = resp.headers_mut();
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    resp
}

/// How often an open network response re-checks its credential besides on
/// every revocation (catches a session's time running out).
const RECHECK: std::time::Duration = std::time::Duration::from_secs(30);

/// What a let-through network request presented.
fn credential(req: &Request) -> Option<super::Credential> {
    let path = req.uri().path();
    if path == "/v1" || path.starts_with("/v1/") {
        return bearer(req.headers()).map(|k| super::Credential::ApiKey(k.to_owned()));
    }
    if path.starts_with("/api/") && path != "/api/session" {
        return session_token(req.headers()).map(|t| super::Credential::Session(t.to_owned()));
    }
    None
}

/// `body`, cut off as soon as `credential` stops being valid.
fn guarded(
    body: axum::body::Body,
    access: super::Access,
    credential: super::Credential,
) -> axum::body::Body {
    use futures_util::StreamExt;
    struct S {
        body: axum::body::BodyDataStream,
        access: super::Access,
        credential: super::Credential,
        revocations: tokio::sync::watch::Receiver<u64>,
        tick: tokio::time::Interval,
    }
    let mut tick = tokio::time::interval(RECHECK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let state = S {
        body: body.into_data_stream(),
        revocations: access.revocations(),
        access,
        credential,
        tick,
    };
    let stream = futures_util::stream::unfold(state, |mut s| async move {
        loop {
            tokio::select! {
                frame = s.body.next() => return frame.map(|f| (f, s)),
                changed = s.revocations.changed() => {
                    if changed.is_err() || !s.access.still_valid(&s.credential) {
                        return None;
                    }
                }
                _ = s.tick.tick() => {
                    if !s.access.still_valid(&s.credential) {
                        return None;
                    }
                }
            }
        }
    })
    .boxed();
    axum::body::Body::from_stream(stream)
}

/// `None`: let it through; `Some`: the refusal to send instead.
fn decide(state: &AppState, peer: &Peer, req: &Request) -> Option<Response> {
    let changes = !matches!(*req.method(), Method::GET | Method::HEAD | Method::OPTIONS);
    let headers = req.headers();
    let path = req.uri().path();

    if peer.host {
        if !names_this_host(state, request_host(req)) {
            return Some(refuse(
                StatusCode::FORBIDDEN,
                "host_not_allowed",
                "From this Host, open Dalinar at http://127.0.0.1 or http://localhost.",
            ));
        }
        if changes && !same_origin(req) {
            return Some(refuse(
                StatusCode::FORBIDDEN,
                "cross_origin_rejected",
                "requests from another website are refused",
            ));
        }
        return None;
    }

    if !state.access.network_on() || !peer.tls {
        return Some(refuse(
            StatusCode::FORBIDDEN,
            "network_access_off",
            "network access is off; Dalinar answers only on its Host",
        ));
    }

    if path == "/v1" || path.starts_with("/v1/") {
        return match bearer(headers) {
            None => Some(gateway_refusal(
                "api_key_required",
                "This Gateway needs an API key from the network: send \
                 `Authorization: Bearer <key>`. Create keys in Dalinar under Gateway & Access.",
            )),
            Some(k) if !state.access.api_key_valid(k) => Some(gateway_refusal(
                "invalid_api_key",
                "The API key isn't valid (wrong, or revoked).",
            )),
            Some(_) => None,
        };
    }

    if path == "/api" || path.starts_with("/api/") {
        if changes && !same_origin(req) {
            return Some(refuse(
                StatusCode::FORBIDDEN,
                "cross_origin_rejected",
                "requests from another website are refused",
            ));
        }
        if path == "/api/session" {
            return None;
        }
        let Some(csrf) = session_token(headers).and_then(|t| state.access.session_csrf(t)) else {
            return Some(refuse(
                StatusCode::UNAUTHORIZED,
                "login_required",
                "log in with the Dalinar password first",
            ));
        };
        if changes {
            let sent = headers
                .get(CSRF_HEADER)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            if !same_secret(sent, &csrf) {
                return Some(refuse(
                    StatusCode::FORBIDDEN,
                    "csrf_token_invalid",
                    "this request is missing the session's CSRF token",
                ));
            }
        }
        return None;
    }

    // Web UI assets.
    None
}

fn refuse(status: StatusCode, code: &'static str, message: &str) -> Response {
    ApiError::new(status, code, message).into_response()
}

/// An OpenAI-shaped 401, like every other Gateway error.
fn gateway_refusal(code: &'static str, message: &str) -> Response {
    let body = json!({ "error": {
        "message": message,
        "type": "invalid_request_error",
        "param": null,
        "code": code,
    }});
    let mut resp = (StatusCode::UNAUTHORIZED, Json(body)).into_response();
    resp.headers_mut()
        .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    resp
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    let v = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = v.split_once(' ')?;
    scheme
        .eq_ignore_ascii_case("bearer")
        .then(|| token.trim())
        .filter(|t| !t.is_empty())
}

/// The value of the session cookie, if the request carries one.
pub fn session_token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|c| c.trim().split_once('='))
        .find(|(name, _)| *name == SESSION_COOKIE)
        .map(|(_, value)| value)
}

fn request_host(req: &Request) -> Option<&str> {
    addressed_as(req.uri(), req.headers())
}

/// The authority the client addressed: the HTTP/2 `:authority`, else `Host`.
pub fn addressed_as<'a>(uri: &'a Uri, headers: &'a HeaderMap) -> Option<&'a str> {
    uri.authority()
        .map(|a| a.as_str())
        .or_else(|| headers.get(header::HOST)?.to_str().ok())
}

/// Strip the port from `host:port` / `[v6]:port`.
fn host_name(authority: &str) -> &str {
    if let Some(rest) = authority.strip_prefix('[') {
        return rest.split(']').next().unwrap_or(rest);
    }
    match authority.rsplit_once(':') {
        Some((h, port)) if port.bytes().all(|b| b.is_ascii_digit()) => h,
        _ => authority,
    }
}

/// Whether a request from the Host addressed the Host by one of its own
/// names. A DNS-rebinding website reaches 127.0.0.1 under its own name.
fn names_this_host(state: &AppState, authority: Option<&str>) -> bool {
    let Some(authority) = authority else {
        return true; // HTTP/1.0 without Host: not a browser.
    };
    let name = host_name(authority).to_ascii_lowercase();
    if name == "localhost" || name.ends_with(".localhost") {
        return true;
    }
    if let Ok(ip) = name.parse::<IpAddr>() {
        return ip.to_canonical().is_loopback();
    }
    let own = state.access.hostname().to_ascii_lowercase();
    !own.is_empty() && (name == own || name == format!("{own}.local"))
}

/// A request with an `Origin` must come from the origin it's sent to.
/// Browsers send `Origin` on every cross-site state-changing request;
/// clients that aren't browsers usually send none.
fn same_origin(req: &Request) -> bool {
    let Some(origin) = req.headers().get(header::ORIGIN) else {
        return true;
    };
    let Ok(origin) = origin.to_str() else {
        return false;
    };
    let Some((_, authority)) = origin.split_once("://") else {
        return false; // "null" and other opaque origins
    };
    request_host(req).is_some_and(|h| h.eq_ignore_ascii_case(authority.trim_end_matches('/')))
}
