//! Making minisign signatures, for tests and fakes only. Real releases are
//! signed with the `minisign` tool (`packaging/arch/publish.sh`); nothing in
//! the service or the helper signs anything.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use blake2::{Blake2b512, Digest};
use ed25519_dalek::{Signer, SigningKey};

/// A release signing key built from a fixed seed (deterministic tests).
pub struct ReleaseSigner {
    key_id: [u8; 8],
    key: SigningKey,
}

impl ReleaseSigner {
    pub fn from_seed(seed: [u8; 32], key_id: [u8; 8]) -> Self {
        Self {
            key_id,
            key: SigningKey::from_bytes(&seed),
        }
    }

    /// The public key line (`RW…`), as in `minisign.pub`.
    pub fn public_key(&self) -> String {
        let mut bin = Vec::with_capacity(42);
        bin.extend_from_slice(b"Ed");
        bin.extend_from_slice(&self.key_id);
        bin.extend_from_slice(self.key.verifying_key().as_bytes());
        STANDARD.encode(bin)
    }

    /// A `.minisig` for `data` with minisign's default trusted comment for
    /// `file_name`.
    pub fn sign(&self, file_name: &str, data: &[u8]) -> String {
        self.sign_with_comment(
            data,
            &format!("timestamp:1767225600\tfile:{file_name}\thashed"),
        )
    }

    /// A `.minisig` with any trusted comment.
    pub fn sign_with_comment(&self, data: &[u8], trusted_comment: &str) -> String {
        let hash = Blake2b512::digest(data);
        let sig = self.key.sign(&hash).to_bytes();
        let mut bin = Vec::with_capacity(74);
        bin.extend_from_slice(b"ED");
        bin.extend_from_slice(&self.key_id);
        bin.extend_from_slice(&sig);
        let mut global = sig.to_vec();
        global.extend_from_slice(trusted_comment.as_bytes());
        let global = self.key.sign(&global).to_bytes();
        format!(
            "untrusted comment: signature from minisign secret key\n{}\ntrusted comment: {trusted_comment}\n{}\n",
            STANDARD.encode(bin),
            STANDARD.encode(global),
        )
    }
}
