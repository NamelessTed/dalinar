//! Detached minisign signatures (Ed25519, pre-hashed BLAKE2b-512), the
//! format `minisign -Sm <file>` writes as `<file>.minisig`.
//!
//! A release is trusted only when (1) its signature was made by the
//! configured key, (2) the signed trusted comment names this exact file
//! (`file:<name>`, which minisign puts there by default), so a signature
//! can't be moved onto another, older package, and (3) the file's bytes
//! match. (1) and (2) can be checked from the `.minisig` alone, before the
//! package is downloaded; (3) needs the bytes ([`FileVerifier`]).
//! Legacy (non-pre-hashed) signatures are refused.

use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use blake2::{Blake2b512, Digest};
use ed25519_dalek::{Signature, VerifyingKey};

/// Largest `.minisig` or public key text accepted.
pub const MAX_SIGNATURE_BYTES: usize = 4096;

const KEY_ALG: [u8; 2] = *b"Ed";
const PREHASHED: [u8; 2] = *b"ED";
const LEGACY: [u8; 2] = *b"Ed";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignatureError {
    /// Not a minisign key or signature.
    Malformed(&'static str),
    /// A legacy (whole-file, not pre-hashed) signature.
    Legacy,
    /// Signed by another key than the configured one.
    WrongKey,
    /// The signature or the signed comment doesn't verify.
    Invalid,
    /// Validly signed, but for another file.
    WrongFile,
}

impl SignatureError {
    /// Stable code for the control API and the helper's output.
    pub fn code(&self) -> &'static str {
        match self {
            SignatureError::Malformed(_) => "signature_malformed",
            SignatureError::Legacy => "signature_legacy",
            SignatureError::WrongKey => "signature_wrong_key",
            SignatureError::Invalid => "signature_invalid",
            SignatureError::WrongFile => "signature_wrong_file",
        }
    }
}

impl fmt::Display for SignatureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SignatureError::Malformed(what) => write!(f, "not a minisign {what}"),
            SignatureError::Legacy => {
                f.write_str("legacy minisign signature; sign with a current minisign (pre-hashed)")
            }
            SignatureError::WrongKey => {
                f.write_str("signed with another key than the configured release key")
            }
            SignatureError::Invalid => f.write_str("the signature does not verify"),
            SignatureError::WrongFile => f.write_str("the signature is for another file"),
        }
    }
}

impl std::error::Error for SignatureError {}

/// The release public key Self-Update trusts.
#[derive(Clone)]
pub struct TrustedKey {
    key_id: [u8; 8],
    key: VerifyingKey,
}

impl fmt::Debug for TrustedKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "TrustedKey({})", self.key_id_hex())
    }
}

impl TrustedKey {
    /// The base64 key line (`RW…`), or the whole `minisign.pub` file.
    pub fn parse(text: &str) -> Result<Self, SignatureError> {
        let bad = SignatureError::Malformed("public key");
        if text.len() > MAX_SIGNATURE_BYTES {
            return Err(bad);
        }
        let line = text
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty() && !l.starts_with("untrusted comment:"))
            .ok_or(bad.clone())?;
        let bin = STANDARD.decode(line).map_err(|_| bad.clone())?;
        if bin.len() != 42 || bin[..2] != KEY_ALG {
            return Err(bad);
        }
        let key: [u8; 32] = bin[10..42].try_into().expect("32 bytes");
        Ok(Self {
            key_id: bin[2..10].try_into().expect("8 bytes"),
            key: VerifyingKey::from_bytes(&key).map_err(|_| bad)?,
        })
    }

    /// The key id as minisign prints it (16 hex digits).
    pub fn key_id_hex(&self) -> String {
        format!("{:016X}", u64::from_le_bytes(self.key_id))
    }

    /// Checks (1) and (2): signed by this key, for `file_name`. Needs only
    /// the `.minisig`.
    pub fn check(&self, sig: &ReleaseSignature, file_name: &str) -> Result<(), SignatureError> {
        if sig.key_id != self.key_id {
            return Err(SignatureError::WrongKey);
        }
        let mut global = Vec::with_capacity(64 + sig.trusted_comment.len());
        global.extend_from_slice(&sig.signature);
        global.extend_from_slice(sig.trusted_comment.as_bytes());
        self.key
            .verify_strict(&global, &Signature::from_bytes(&sig.global_signature))
            .map_err(|_| SignatureError::Invalid)?;
        if !sig.names_file(file_name) {
            return Err(SignatureError::WrongFile);
        }
        Ok(())
    }

    /// Checks (1) and (2), then returns a verifier for (3): feed it the
    /// file's bytes and call [`FileVerifier::finish`].
    pub fn verify_file<'a>(
        &'a self,
        sig: &'a ReleaseSignature,
        file_name: &str,
    ) -> Result<FileVerifier<'a>, SignatureError> {
        self.check(sig, file_name)?;
        Ok(FileVerifier {
            key: self,
            sig,
            hasher: Blake2b512::new(),
        })
    }
}

/// A parsed `.minisig`.
#[derive(Clone)]
pub struct ReleaseSignature {
    key_id: [u8; 8],
    signature: [u8; 64],
    trusted_comment: String,
    global_signature: [u8; 64],
}

impl fmt::Debug for ReleaseSignature {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ReleaseSignature({:?})", self.trusted_comment)
    }
}

impl ReleaseSignature {
    pub fn parse(text: &str) -> Result<Self, SignatureError> {
        let bad = || SignatureError::Malformed("signature");
        if text.len() > MAX_SIGNATURE_BYTES {
            return Err(bad());
        }
        let mut lines = text.lines();
        let untrusted = lines.next().ok_or_else(bad)?;
        if !untrusted.starts_with("untrusted comment:") {
            return Err(bad());
        }
        let bin = STANDARD
            .decode(lines.next().ok_or_else(bad)?.trim())
            .map_err(|_| bad())?;
        let trusted = lines
            .next()
            .and_then(|l| l.strip_prefix("trusted comment: "))
            .ok_or_else(bad)?;
        let global = STANDARD
            .decode(lines.next().ok_or_else(bad)?.trim())
            .map_err(|_| bad())?;
        if bin.len() != 74 || global.len() != 64 {
            return Err(bad());
        }
        match [bin[0], bin[1]] {
            PREHASHED => {}
            LEGACY => return Err(SignatureError::Legacy),
            _ => return Err(bad()),
        }
        Ok(Self {
            key_id: bin[2..10].try_into().expect("8 bytes"),
            signature: bin[10..74].try_into().expect("64 bytes"),
            trusted_comment: trusted.trim_end_matches('\r').to_owned(),
            global_signature: global.try_into().expect("64 bytes"),
        })
    }

    /// The signed comment (minisign's default:
    /// `timestamp:<secs>\tfile:<name>\thashed`).
    pub fn trusted_comment(&self) -> &str {
        &self.trusted_comment
    }

    /// Whether the trusted comment names exactly this file: one of its
    /// tab- or space-separated fields is `file:<file_name>`.
    pub fn names_file(&self, file_name: &str) -> bool {
        self.trusted_comment
            .split(['\t', ' '])
            .any(|field| field.strip_prefix("file:") == Some(file_name))
    }
}

/// Check (3): the file's bytes, streamed.
pub struct FileVerifier<'a> {
    key: &'a TrustedKey,
    sig: &'a ReleaseSignature,
    hasher: Blake2b512,
}

impl FileVerifier<'_> {
    pub fn update(&mut self, bytes: &[u8]) {
        self.hasher.update(bytes);
    }

    pub fn finish(self) -> Result<(), SignatureError> {
        let hash = self.hasher.finalize();
        self.key
            .key
            .verify_strict(&hash, &Signature::from_bytes(&self.sig.signature))
            .map_err(|_| SignatureError::Invalid)
    }
}
