//! JSON error responses for the control API.

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::json;

/// An error returned to API clients as `{"error": {"code", "message"}}`,
/// plus any [`ApiError::details`] the caller wants the UI to act on.
#[derive(Debug)]
pub struct ApiError {
    pub status: StatusCode,
    /// Stable, machine-readable code, e.g. `device_probe_failed`.
    pub code: &'static str,
    pub message: String,
    /// Fields merged into `error`, e.g. the Launch Profiles a deletion would
    /// break (14). An object, or `None` for a plain code-and-message error.
    pub details: Option<serde_json::Value>,
}

impl ApiError {
    pub fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
            details: None,
        }
    }

    pub fn internal(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, code, message)
    }

    /// Attach `{"error": {..., key: value}}` fields alongside the code and
    /// message, so a client can list what a refused action affects.
    pub fn with_details(mut self, details: serde_json::Value) -> Self {
        self.details = Some(details);
        self
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut error = json!({ "code": self.code, "message": self.message });
        if let (Some(object), Some(extra)) = (
            error.as_object_mut(),
            self.details.unwrap_or(serde_json::Value::Null).as_object(),
        ) {
            object.extend(extra.clone());
        }
        (self.status, Json(json!({ "error": error }))).into_response()
    }
}
