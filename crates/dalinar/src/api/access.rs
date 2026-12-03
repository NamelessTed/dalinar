//! Network access, the Dalinar password, API keys and login sessions (19).
//!
//! - `GET /api/access` → `AccessView` (same as the `access` topic)
//! - `PUT /api/access/network` `{"enabled": bool}` → `AccessView`
//!   (409 `password_required` while no password is set)
//! - `PUT /api/access/password` `{"password", "current_password"?}` →
//!   `AccessView` (`current_password` is needed from the network only)
//! - `GET /api/access/certificate` → the self-signed certificate (PEM)
//! - `GET /api/access/api-keys` → `ApiKeysView` (`{"keys": [ApiKeyView]}`)
//! - `POST /api/access/api-keys` `{"name"}` → 201 `CreatedApiKeyView`
//!   (the only time the key is ever shown)
//! - `DELETE /api/access/api-keys/{id}` → `RevokedView` (`{"revoked": id}`)
//! - `GET /api/session` → `SessionView`
//! - `POST /api/session` `{"password"}` → sets the session cookie;
//!   `HostLoginView` from the Host, `LoginView` otherwise
//! - `DELETE /api/session` → logs this browser out (`LogoutView`)
//!
//! Every response here is a small `Serialize` view struct, never a
//! hand-built `json!` literal (55).
//!
//! Who may call what is `access::guard`; these handlers only learn from
//! [`Peer`] whether the caller is the Host.

use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, put};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

use super::ApiError;
use crate::access::guard::{SESSION_COOKIE, session_token};
use crate::access::keys::ApiKeyView;
use crate::access::{AccessError, AccessView, ErrorKind, Peer};
use crate::state::AppState;

/// A session cookie lives at most as long as the session can.
const COOKIE_MAX_AGE_SECS: u64 = 7 * 24 * 3600;

/// `GET /api/access/api-keys`.
#[derive(Serialize)]
struct ApiKeysView {
    keys: Vec<ApiKeyView>,
}

/// `POST /api/access/api-keys` 201: the new key's view, plus the key
/// itself (shown this one time only).
#[derive(Serialize)]
struct CreatedApiKeyView {
    id: String,
    name: String,
    prefix: String,
    created_at: u64,
    key: String,
}

impl CreatedApiKeyView {
    fn new(view: ApiKeyView, key: String) -> Self {
        Self {
            id: view.id,
            name: view.name,
            prefix: view.prefix,
            created_at: view.created_at,
            key,
        }
    }
}

/// `DELETE /api/access/api-keys/{id}`.
#[derive(Serialize)]
struct RevokedView {
    revoked: String,
}

/// `GET /api/session`.
#[derive(Serialize)]
struct SessionView {
    host: bool,
    logged_in: bool,
    login_required: bool,
    csrf_token: Option<String>,
}

/// `POST /api/session` from the Host: it needs no login.
#[derive(Serialize)]
struct HostLoginView {
    logged_in: bool,
    host: bool,
}

/// `POST /api/session` from the network, once the password checks out.
#[derive(Serialize)]
struct LoginView {
    logged_in: bool,
    host: bool,
    csrf_token: String,
}

/// `DELETE /api/session`.
#[derive(Serialize)]
struct LogoutView {
    logged_in: bool,
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/access", get(status))
        .route("/api/access/network", put(set_network))
        .route("/api/access/password", put(set_password))
        .route("/api/access/certificate", get(certificate))
        .route("/api/access/api-keys", get(list_keys).post(create_key))
        .route("/api/access/api-keys/{id}", delete(revoke_key))
        .route("/api/session", get(session).post(login).delete(logout))
}

fn access_error(e: AccessError) -> ApiError {
    let status = match e.kind {
        ErrorKind::Invalid => StatusCode::BAD_REQUEST,
        ErrorKind::Conflict => StatusCode::CONFLICT,
        ErrorKind::Forbidden => StatusCode::FORBIDDEN,
        ErrorKind::Unauthorized => StatusCode::UNAUTHORIZED,
        ErrorKind::TooManyAttempts => StatusCode::TOO_MANY_REQUESTS,
        ErrorKind::NotFound => StatusCode::NOT_FOUND,
        ErrorKind::Internal => StatusCode::INTERNAL_SERVER_ERROR,
    };
    ApiError::new(status, e.code, e.message)
}

async fn status(State(state): State<AppState>) -> Json<AccessView> {
    Json(state.access.view())
}

#[derive(Deserialize)]
struct SetNetwork {
    enabled: bool,
}

async fn set_network(
    State(state): State<AppState>,
    Json(body): Json<SetNetwork>,
) -> Result<Json<AccessView>, ApiError> {
    state
        .listener
        .set_network(body.enabled)
        .await
        .map_err(access_error)?;
    Ok(Json(state.access.view()))
}

/// Not `Debug`: it holds passwords.
#[derive(Deserialize)]
struct SetPassword {
    password: String,
    current_password: Option<String>,
}

async fn set_password(
    State(state): State<AppState>,
    peer: Peer,
    Json(body): Json<SetPassword>,
) -> Result<Json<AccessView>, ApiError> {
    state
        .access
        .set_password(body.password, body.current_password, peer.host)
        .await
        .map_err(access_error)?;
    Ok(Json(state.access.view()))
}

async fn certificate(State(state): State<AppState>) -> Result<Response, ApiError> {
    let pem = state.access.certificate_pem().ok_or_else(|| {
        ApiError::new(
            StatusCode::NOT_FOUND,
            "no_certificate",
            "no certificate yet: it's made when network access is first switched on",
        )
    })?;
    Ok((
        [
            (header::CONTENT_TYPE, "application/x-pem-file"),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"dalinar.pem\"",
            ),
        ],
        pem,
    )
        .into_response())
}

async fn list_keys(State(state): State<AppState>) -> Json<ApiKeysView> {
    Json(ApiKeysView {
        keys: state.access.api_keys(),
    })
}

#[derive(Deserialize)]
struct CreateKey {
    name: String,
}

async fn create_key(
    State(state): State<AppState>,
    Json(body): Json<CreateKey>,
) -> Result<Response, ApiError> {
    let (view, key) = state
        .access
        .create_api_key(&body.name)
        .map_err(access_error)?;
    let out = CreatedApiKeyView::new(view, key);
    let mut resp = (StatusCode::CREATED, Json(out)).into_response();
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(resp)
}

async fn revoke_key(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<RevokedView>, ApiError> {
    state.access.revoke_api_key(&id).map_err(access_error)?;
    Ok(Json(RevokedView { revoked: id }))
}

async fn session(State(state): State<AppState>, peer: Peer, headers: HeaderMap) -> Response {
    let csrf = (!peer.host)
        .then(|| session_token(&headers).and_then(|t| state.access.session_csrf(t)))
        .flatten();
    let mut resp = Json(SessionView {
        host: peer.host,
        logged_in: peer.host || csrf.is_some(),
        login_required: !peer.host,
        csrf_token: csrf,
    })
    .into_response();
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

/// Not `Debug`: it holds the password.
#[derive(Deserialize)]
struct Login {
    password: String,
}

async fn login(
    State(state): State<AppState>,
    peer: Peer,
    Json(body): Json<Login>,
) -> Result<Response, ApiError> {
    if peer.host {
        // The Host needs no login.
        return Ok(Json(HostLoginView {
            logged_in: true,
            host: true,
        })
        .into_response());
    }
    let ip = peer
        .ip
        .ok_or_else(|| ApiError::new(StatusCode::FORBIDDEN, "login_refused", "unknown peer"))?;
    let session = state
        .access
        .login(ip, body.password)
        .await
        .map_err(access_error)?;
    let cookie = format!(
        "{SESSION_COOKIE}={}; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age={COOKIE_MAX_AGE_SECS}",
        session.token
    );
    let mut resp = Json(LoginView {
        logged_in: true,
        host: false,
        csrf_token: session.csrf,
    })
    .into_response();
    let h = resp.headers_mut();
    h.insert(header::SET_COOKIE, HeaderValue::from_str(&cookie).unwrap());
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(resp)
}

async fn logout(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(t) = session_token(&headers) {
        state.access.logout(t);
    }
    let mut resp = Json(LogoutView { logged_in: false }).into_response();
    resp.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_str(&format!(
            "{SESSION_COOKIE}=; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age=0"
        ))
        .unwrap(),
    );
    resp
}
