//! Shared password storage primitives for IAM implementations.
//!
//! Two encodings are read, whatever the build:
//!
//! - Argon2id PHC strings (`$argon2id$...`), what non-FIPS builds write.
//! - `$pbkdf2-sha256$i=<iterations>$<salt>$<hash>` (unpadded standard base64),
//!   PBKDF2-HMAC-SHA-256 per NIST SP 800-132, what FIPS builds write: Argon2 is
//!   not a FIPS-approved algorithm.
//!
//! A FIPS build still verifies existing Argon2 hashes, so users keep signing
//! in after the switch, and [`needs_rehash`] tells the caller to store a
//! PBKDF2 hash once the password has been checked.
use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier};
use base64::{Engine as _, engine::general_purpose::STANDARD_NO_PAD};
use forklaunch_core::crypto;
use forklaunch_core::domain::BlueprintError;
use forklaunch_core::domain::BlueprintResult;

const PBKDF2_PREFIX: &str = "$pbkdf2-sha256$";
/// OWASP's 2023 floor for PBKDF2-HMAC-SHA-256.
pub const PBKDF2_ITERATIONS: u32 = 600_000;
const SALT_LEN: usize = 16;
const HASH_LEN: usize = 32;
/// Stored hashes claiming more work than this are refused rather than run, so
/// a tampered row cannot pin a CPU.
const MAX_PBKDF2_ITERATIONS: u32 = 10_000_000;

/// Hashes a password with an independent random salt: PBKDF2-HMAC-SHA-256 in a
/// FIPS build, Argon2id otherwise.
///
/// # Errors
/// Returns a safe error on random source or hash failure.
pub fn hash_password(password: &str) -> BlueprintResult<String> {
    if crypto::fips_build() {
        hash_password_pbkdf2(password)
    } else {
        hash_password_argon2(password)
    }
}

/// PBKDF2-HMAC-SHA-256 with [`PBKDF2_ITERATIONS`] and a 16-byte salt.
///
/// # Errors
/// Returns a safe error on random source failure.
pub fn hash_password_pbkdf2(password: &str) -> BlueprintResult<String> {
    let salt: [u8; SALT_LEN] = crypto::random_array().map_err(|_| credential_error())?;
    let mut hash = [0_u8; HASH_LEN];
    crypto::pbkdf2_hmac_sha256(password.as_bytes(), &salt, PBKDF2_ITERATIONS, &mut hash)
        .map_err(|_| credential_error())?;
    Ok(format!(
        "{PBKDF2_PREFIX}i={PBKDF2_ITERATIONS}${}${}",
        STANDARD_NO_PAD.encode(salt),
        STANDARD_NO_PAD.encode(hash)
    ))
}

fn hash_password_argon2(password: &str) -> BlueprintResult<String> {
    let salt: [u8; SALT_LEN] = crypto::random_array().map_err(|_| credential_error())?;
    Argon2::default()
        .hash_password_with_salt(password.as_bytes(), &salt)
        .map(|hash| hash.to_string())
        .map_err(|_| credential_error())
}

/// Verifies a stored hash of either encoding using its own parameters.
/// Malformed hashes fail closed.
#[must_use]
pub fn verify_password(password: &str, encoded_hash: &str) -> bool {
    if let Some(rest) = encoded_hash.strip_prefix(PBKDF2_PREFIX) {
        return parse_pbkdf2(rest).is_some_and(|(iterations, salt, hash)| {
            crypto::pbkdf2_hmac_sha256_verify(password.as_bytes(), &salt, iterations, &hash)
        });
    }
    PasswordHash::new(encoded_hash).is_ok_and(|hash| {
        Argon2::default()
            .verify_password(password.as_bytes(), &hash)
            .is_ok()
    })
}

/// Whether a verified hash should be replaced with a fresh [`hash_password`]:
/// in a FIPS build, anything that is not PBKDF2 at the current work factor.
/// Always false in a non-FIPS build, which keeps what it has.
#[must_use]
pub fn needs_rehash(encoded_hash: &str) -> bool {
    if !crypto::fips_build() {
        return false;
    }
    encoded_hash
        .strip_prefix(PBKDF2_PREFIX)
        .and_then(parse_pbkdf2)
        .is_none_or(|(iterations, _, _)| iterations < PBKDF2_ITERATIONS)
}

fn parse_pbkdf2(rest: &str) -> Option<(u32, Vec<u8>, Vec<u8>)> {
    let mut parts = rest.split('$');
    let iterations: u32 = parts.next()?.strip_prefix("i=")?.parse().ok()?;
    let salt = STANDARD_NO_PAD.decode(parts.next()?).ok()?;
    let hash = STANDARD_NO_PAD.decode(parts.next()?).ok()?;
    (parts.next().is_none()
        && (1..=MAX_PBKDF2_ITERATIONS).contains(&iterations)
        && salt.len() >= SALT_LEN
        && hash.len() == HASH_LEN)
        .then_some((iterations, salt, hash))
}

fn credential_error() -> BlueprintError {
    BlueprintError::new("password_hash_failed", "Unable to securely hash password")
}

#[cfg(test)]
mod tests;
