//! Secrets: credentials the service keeps on the Host.
//!
//! Stored under `<data_dir>/secrets/`, a directory only the service's user
//! can enter (0700), one file per secret, each readable by that user only
//! (0600). Secrets are never logged and never returned by the control API;
//! the API only says whether one is set.
//!
//! So far: the Hugging Face token, which the Download Manager hands to the
//! Model Source for downloads from Hugging Face, and nothing else.

use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use crate::config::ServiceConfig;

const DIR: &str = "secrets";
const HF_TOKEN_FILE: &str = "huggingface-token";
/// Hugging Face tokens are ~40 characters; anything far longer is a paste
/// accident.
const MAX_TOKEN_LEN: usize = 512;

#[derive(Debug)]
pub enum SecretsError {
    /// The value can't be a token (empty, too long, spaces or control
    /// characters). The message never contains the value.
    Invalid(String),
    Io(String),
}

impl std::fmt::Display for SecretsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SecretsError::Invalid(m) | SecretsError::Io(m) => f.write_str(m),
        }
    }
}

#[derive(Clone)]
pub struct Secrets {
    inner: Arc<Inner>,
}

struct Inner {
    dir: PathBuf,
    hf_token: RwLock<Option<String>>,
}

impl Secrets {
    /// Load the secrets saved under `config.data_dir`.
    pub fn new(config: &ServiceConfig) -> Self {
        let dir = config.data_dir.join(DIR);
        let hf_token = std::fs::read_to_string(dir.join(HF_TOKEN_FILE))
            .ok()
            .map(|t| t.trim().to_owned())
            .filter(|t| !t.is_empty());
        Self {
            inner: Arc::new(Inner {
                dir,
                hf_token: RwLock::new(hf_token),
            }),
        }
    }

    /// The Hugging Face token, for downloads from Hugging Face only.
    pub fn huggingface_token(&self) -> Option<String> {
        self.inner.hf_token.read().unwrap().clone()
    }

    pub fn has_huggingface_token(&self) -> bool {
        self.inner.hf_token.read().unwrap().is_some()
    }

    /// Save (or replace) the Hugging Face token. Surrounding whitespace is
    /// dropped.
    pub fn set_huggingface_token(&self, token: &str) -> Result<(), SecretsError> {
        let token = token.trim();
        if token.is_empty() {
            return Err(SecretsError::Invalid("the token is empty".into()));
        }
        if token.len() > MAX_TOKEN_LEN {
            return Err(SecretsError::Invalid(format!(
                "the token is longer than {MAX_TOKEN_LEN} characters"
            )));
        }
        if !token.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(SecretsError::Invalid(
                "the token may only contain visible ASCII characters, no spaces".into(),
            ));
        }
        let mut current = self.inner.hf_token.write().unwrap();
        write_private(&self.inner.dir, HF_TOKEN_FILE, token.as_bytes())
            .map_err(|e| SecretsError::Io(format!("cannot save the token: {e}")))?;
        *current = Some(token.to_owned());
        Ok(())
    }

    /// Forget the Hugging Face token.
    pub fn clear_huggingface_token(&self) -> Result<(), SecretsError> {
        let mut current = self.inner.hf_token.write().unwrap();
        match std::fs::remove_file(self.inner.dir.join(HF_TOKEN_FILE)) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(SecretsError::Io(format!("cannot remove the token: {e}"))),
        }
        *current = None;
        Ok(())
    }
}

/// Write `dir/name` atomically, with the directory 0700 and the file 0600
/// from the moment it exists.
pub(crate) fn write_private(dir: &Path, name: &str, data: &[u8]) -> std::io::Result<()> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    // In case it existed with looser permissions.
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    let tmp = dir.join(format!(".{name}.tmp"));
    let _ = std::fs::remove_file(&tmp);
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    f.write_all(data)?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&tmp, dir.join(name))
}
