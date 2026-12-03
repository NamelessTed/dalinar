//! JSON shape of `GET /api/self-update` and the `self_update` topic.

use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateState {
    /// No `/etc/dalinar/self-update.toml`.
    NotConfigured,
    /// The config can't be used (`error` says why).
    Misconfigured,
    /// Configured, not checked yet.
    Idle,
    Checking,
    UpToDate,
    CheckFailed,
    /// A newer signed release is on offer; nothing is downloaded until the
    /// user approves it.
    UpdateAvailable,
    Downloading,
    Verifying,
    Installing,
    /// Installed; the service restarts into it (or must be restarted).
    Installed,
    /// Download, verification or install failed; nothing was installed.
    Failed,
}

impl UpdateState {
    /// While these last, no other check or install starts.
    pub fn is_busy(self) -> bool {
        matches!(
            self,
            Self::Checking
                | Self::Downloading
                | Self::Verifying
                | Self::Installing
                | Self::Installed
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AvailableRelease {
    /// `pkgver-pkgrel`.
    pub version: String,
    pub file: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DownloadProgress {
    pub received_bytes: u64,
    pub total_bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UpdateError {
    pub code: String,
    pub message: String,
}

impl UpdateError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SelfUpdateView {
    pub state: UpdateState,
    /// This Dalinar's version.
    pub current_version: String,
    /// The configured release location, for display.
    pub location: Option<String>,
    pub available: Option<AvailableRelease>,
    pub progress: Option<DownloadProgress>,
    /// The installer's output (the last 200 lines).
    pub output: Vec<String>,
    pub error: Option<UpdateError>,
    /// Unix seconds of the last finished check.
    pub checked_at: Option<u64>,
    /// Set after a restart into a newly installed version: the old one.
    pub updated_from: Option<String>,
    /// The cached rollback generation's version, or `None` when the cache
    /// holds nothing (no marker, empty marker). The package file itself is
    /// checked by the helper.
    pub rollback_version: Option<String>,
}
