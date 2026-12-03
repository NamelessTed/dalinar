//! Self-update configuration, `/etc/dalinar/self-update.toml`:
//!
//! ```toml
//! # The private release location: a local directory or an HTTPS URL.
//! location = "https://releases.example.lan/dalinar/"
//! # The minisign public key releases are signed with (the `RW…` line of
//! # minisign.pub).
//! public_key = "RWQ…"
//! ```
//!
//! It lives in `/etc`, owned by root, because the key is the trust anchor:
//! only root decides whose packages the root helper installs. The service
//! reads the same file (for the location, and to check signatures before
//! asking anyone to authorize anything).

use std::fmt;
use std::path::PathBuf;

use serde::Deserialize;

use crate::signature::TrustedKey;

/// Where the root helper (and, by default, the service) reads it.
pub const SYSTEM_CONFIG_PATH: &str = "/etc/dalinar/self-update.toml";

/// The private release location.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReleaseLocation {
    /// An absolute directory on this Host (or a mounted share).
    Directory(PathBuf),
    /// An `https://` base URL, always ending in `/`.
    Https(String),
}

impl ReleaseLocation {
    pub fn parse(s: &str) -> Result<Self, String> {
        let s = s.trim();
        if let Some(rest) = s.strip_prefix("https://") {
            let host = rest.split('/').next().unwrap_or("");
            if host.is_empty() || s.contains(['?', '#', ' ']) || s.chars().any(char::is_control) {
                return Err(format!("`{s}` is not a usable https:// URL"));
            }
            let mut url = s.to_owned();
            if !url.ends_with('/') {
                url.push('/');
            }
            return Ok(Self::Https(url));
        }
        if s.contains("://") {
            return Err(format!(
                "`{s}`: the release location must be an https:// URL or a local directory"
            ));
        }
        let path = PathBuf::from(s);
        if !path.is_absolute() {
            return Err(format!(
                "`{s}`: a release directory must be an absolute path"
            ));
        }
        Ok(Self::Directory(path))
    }
}

impl fmt::Display for ReleaseLocation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ReleaseLocation::Directory(p) => write!(f, "{}", p.display()),
            ReleaseLocation::Https(u) => f.write_str(u),
        }
    }
}

/// A parsed, valid configuration.
#[derive(Debug, Clone)]
pub struct UpdateConfig {
    pub location: ReleaseLocation,
    pub public_key: TrustedKey,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Raw {
    location: String,
    public_key: String,
}

impl UpdateConfig {
    pub fn parse(text: &str) -> Result<Self, String> {
        let raw: Raw = toml::from_str(text).map_err(|e| e.message().to_owned())?;
        Ok(Self {
            location: ReleaseLocation::parse(&raw.location)?,
            public_key: TrustedKey::parse(&raw.public_key)
                .map_err(|e| format!("public_key: {e}"))?,
        })
    }
}
