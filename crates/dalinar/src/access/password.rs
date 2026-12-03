//! The Dalinar password: Argon2id (19 MiB, 2 passes, the OWASP default),
//! stored as a PHC string with its own random salt. Verification is the
//! argon2 crate's, which compares in constant time.

use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier};

/// Shortest password accepted.
pub const MIN_LEN: usize = 8;
/// Longest password accepted (in bytes); hashing far longer input is just
/// a way to burn the Host's CPU.
pub const MAX_LEN: usize = 1024;

/// Why a new password was refused. Never contains the password.
pub fn check(password: &str) -> Result<(), &'static str> {
    if password.chars().count() < MIN_LEN {
        return Err("password_too_short");
    }
    if password.len() > MAX_LEN {
        return Err("password_too_long");
    }
    Ok(())
}

/// Hash a password into a PHC string (`$argon2id$v=19$...`). Slow on
/// purpose: call it on a blocking thread.
pub fn hash(password: &str) -> Result<String, String> {
    Argon2::default()
        .hash_password(password.as_bytes())
        .map(|h| h.to_string())
        .map_err(|e| e.to_string())
}

/// Whether `password` matches the stored PHC string. Slow on purpose.
pub fn verify(password: &str, phc: &str) -> bool {
    if password.len() > MAX_LEN {
        return false;
    }
    PasswordHash::new(phc).is_ok_and(|h| {
        Argon2::default()
            .verify_password(password.as_bytes(), &h)
            .is_ok()
    })
}
