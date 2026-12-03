//! JSON shape of a Build's install state, embedded in every Build of
//! `GET /api/engines`, `GET /api/engines/{id}` and the `engines` topic.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BuildInstallView {
    pub state: InstallState,
    /// The installed version (while `installed` or `uninstalling`).
    pub version: Option<String>,
    /// Disk space every installed version takes, active and kept.
    pub disk_bytes: Option<u64>,
    /// While `installing`.
    pub progress: Option<InstallProgressView>,
    /// Why the last install failed. Cleared when the next install starts.
    pub error: Option<InstallFailure>,
    /// The Catalog pins a newer version than the installed one (ticket 15).
    pub update_available: bool,
    /// The pinned version to update to, while `update_available`.
    pub available_version: Option<String>,
    /// The newest version kept for one-click rollback (ticket 15).
    pub previous_version: Option<String>,
    /// Every version on disk: the active one first, then kept ones, newest
    /// first.
    pub versions: Vec<InstalledVersion>,
}

/// One version of a Build that is on disk.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct InstalledVersion {
    pub version: String,
    pub disk_bytes: u64,
    /// The version Instances launch from.
    pub active: bool,
}

impl BuildInstallView {
    pub fn not_installed() -> Self {
        Self {
            state: InstallState::NotInstalled,
            version: None,
            disk_bytes: None,
            progress: None,
            error: None,
            update_available: false,
            available_version: None,
            previous_version: None,
            versions: Vec::new(),
        }
    }

    /// Installed, or still installed while being uninstalled.
    pub fn is_installed(&self) -> bool {
        matches!(
            self.state,
            InstallState::Installed | InstallState::Uninstalling
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallState {
    NotInstalled,
    Installing,
    Installed,
    Uninstalling,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct InstallProgressView {
    pub step: InstallStep,
    /// The container runtime's latest line, e.g. `Copying blob sha256:…`.
    pub message: Option<String>,
    pub downloaded_bytes: u64,
    /// Download size: the manifest's figure, or what the pull has seen so
    /// far if that's larger. 0 while unknown.
    pub total_bytes: u64,
}

/// The current step of an install.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallStep {
    /// Downloading the image.
    Pulling,
    /// Checking the pulled image against the manifest's digest.
    Verifying,
    /// Recording the install.
    Finishing,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallFailure {
    /// Stable code: `image_pull_failed`, `image_not_found`,
    /// `digest_mismatch`, `container_runtime_unavailable`,
    /// `install_record_failed`.
    pub code: String,
    pub message: String,
}
