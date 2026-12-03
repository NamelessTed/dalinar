//! API keys: one per front-end, each good for every running Instance.
//!
//! A key is `dlr_` + 64 hex characters (256 random bits). Only its SHA-256
//! is stored (a slow KDF buys nothing for a random 256-bit secret and would
//! slow every Gateway request); the key itself is shown once, when it's
//! created. A presented key is hashed and compared against every stored
//! hash in constant time.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use super::random_hex;

pub const KEY_PREFIX: &str = "dlr_";
/// How much of a key is kept in the clear to tell keys apart in the list.
const SHOWN_CHARS: usize = 8;
pub const MAX_NAME_LEN: usize = 64;

/// What's stored per key (in `secrets/api-keys.json`).
#[derive(Clone, Serialize, Deserialize)]
pub struct ApiKeyRecord {
    pub id: String,
    pub name: String,
    /// `dlr_1a2b3c4d…`: the start of the key, enough to recognise it.
    pub prefix: String,
    pub created_at: u64,
    /// SHA-256 of the whole key, hex.
    pub sha256: String,
}

/// An API key as the control API lists it: never the key or its hash.
#[derive(Clone, Serialize, PartialEq)]
pub struct ApiKeyView {
    pub id: String,
    pub name: String,
    pub prefix: String,
    pub created_at: u64,
}

impl From<&ApiKeyRecord> for ApiKeyView {
    fn from(r: &ApiKeyRecord) -> Self {
        Self {
            id: r.id.clone(),
            name: r.name.clone(),
            prefix: r.prefix.clone(),
            created_at: r.created_at,
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
pub struct KeyFile {
    pub keys: Vec<ApiKeyRecord>,
}

/// A new key and the record to store for it.
pub fn generate(name: &str, created_at: u64) -> (String, ApiKeyRecord) {
    let key = format!("{KEY_PREFIX}{}", random_hex(32));
    let record = ApiKeyRecord {
        id: format!("k-{}", random_hex(4)),
        name: name.to_owned(),
        prefix: format!("{}…", &key[..KEY_PREFIX.len() + SHOWN_CHARS]),
        created_at,
        sha256: hex(&Sha256::digest(key.as_bytes())),
    };
    (key, record)
}

/// The id of the stored key `presented` is, if any. Every stored hash is
/// compared, in constant time, whether or not one already matched.
pub fn find<'a>(records: &'a [ApiKeyRecord], presented: &str) -> Option<&'a ApiKeyRecord> {
    let digest = hex(&Sha256::digest(presented.as_bytes()));
    let mut found = None;
    for r in records {
        if bool::from(r.sha256.as_bytes().ct_eq(digest.as_bytes())) {
            found = Some(r);
        }
    }
    found
}

pub fn check_name(name: &str) -> Result<&str, &'static str> {
    let name = name.trim();
    if name.is_empty() {
        return Err("the name is empty");
    }
    if name.chars().count() > MAX_NAME_LEN {
        return Err("the name is longer than 64 characters");
    }
    if name.chars().any(char::is_control) {
        return Err("the name may not contain control characters");
    }
    Ok(name)
}

pub use crate::files::hex;
