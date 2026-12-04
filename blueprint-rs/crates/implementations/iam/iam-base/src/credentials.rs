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
//!
//! The Better Auth wire-compatible auth (`crate::auth`, contract
//! `plan/IAM-BASE-FIPS-AUTH.md` section 7) always writes the canonical
//! `$pbkdf2-sha256$i=600000$<salt>$<key>` over NFKC-normalized input and also
//! reads the `feat/fips-typescript` PBKDF2 format and Better Auth's scrypt
//! (`<salt hex>:<key hex>`). scrypt and Argon2 run outside the validated
//! module, for verification only, once per user before the rehash.
use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier};
use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, STANDARD_NO_PAD},
};
use forklaunch_core::crypto;
use forklaunch_core::domain::BlueprintError;
use forklaunch_core::domain::BlueprintResult;
use unicode_normalization::{UnicodeNormalization, is_nfkc};

const PBKDF2_PREFIX: &str = "$pbkdf2-sha256$";
const TS_PBKDF2_PREFIX: &str = "pbkdf2-sha256$";
const SCRYPT_KEY_LEN: usize = 64;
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

/// PBKDF2-HMAC-SHA-256 with [`PBKDF2_ITERATIONS`] and a 16-byte salt over the
/// UTF-8 bytes of the NFKC-normalized password: the contract's canonical
/// format, which every build of the auth service writes.
///
/// # Errors
/// Returns a safe error on random source failure.
pub fn hash_password_pbkdf2(password: &str) -> BlueprintResult<String> {
    let salt: [u8; SALT_LEN] = crypto::random_array().map_err(|_| credential_error())?;
    let mut hash = [0_u8; HASH_LEN];
    let normalized: String = password.nfkc().collect();
    crypto::pbkdf2_hmac_sha256(normalized.as_bytes(), &salt, PBKDF2_ITERATIONS, &mut hash)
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

/// The canonical PBKDF2 format, [`hash_password_pbkdf2`].
///
/// # Errors
/// Returns a safe error on random source failure.
pub fn hash_password_canonical(password: &str) -> BlueprintResult<String> {
    hash_password_pbkdf2(password)
}

/// Verifies a stored hash in any accepted format using its own parameters
/// (contract section 7): canonical PBKDF2 (NFKC input, with a raw-bytes retry
/// for hashes written before NFKC), the TypeScript branch's
/// `pbkdf2-sha256$N$..`, Better Auth scrypt and Argon2id. Malformed hashes
/// fail closed.
#[must_use]
pub fn verify_password(password: &str, encoded_hash: &str) -> bool {
    let normalized: String = password.nfkc().collect();
    if let Some(rest) = encoded_hash.strip_prefix(PBKDF2_PREFIX) {
        return parse_pbkdf2(rest).is_some_and(|(iterations, salt, hash)| {
            crypto::pbkdf2_hmac_sha256_verify(normalized.as_bytes(), &salt, iterations, &hash)
                || (!is_nfkc(password)
                    && crypto::pbkdf2_hmac_sha256_verify(
                        password.as_bytes(),
                        &salt,
                        iterations,
                        &hash,
                    ))
        });
    }
    if let Some(rest) = encoded_hash.strip_prefix(TS_PBKDF2_PREFIX) {
        return parse_ts_pbkdf2(rest).is_some_and(|(iterations, salt, hash)| {
            crypto::pbkdf2_hmac_sha256_verify(normalized.as_bytes(), &salt, iterations, &hash)
        });
    }
    if encoded_hash.starts_with("$argon2") {
        return PasswordHash::new(encoded_hash).is_ok_and(|hash| {
            Argon2::default()
                .verify_password(password.as_bytes(), &hash)
                .is_ok()
        });
    }
    verify_better_auth_scrypt(&normalized, encoded_hash)
}

/// Better Auth 1.7.29: `hex(salt):hex(scrypt(NFKC(password), salt hex text,
/// N=16384, r=16, p=1, dkLen=64))`, compared as hex text in constant time.
fn verify_better_auth_scrypt(normalized: &str, encoded_hash: &str) -> bool {
    let Some((salt, key)) = encoded_hash.split_once(':') else {
        return false;
    };
    if salt.is_empty()
        || key.len() != SCRYPT_KEY_LEN * 2
        || !key.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return false;
    }
    let Ok(params) = scrypt::Params::new(14, 16, 1, SCRYPT_KEY_LEN) else {
        return false;
    };
    let mut derived = [0_u8; SCRYPT_KEY_LEN];
    if scrypt::scrypt(
        normalized.as_bytes(),
        salt.as_bytes(),
        &params,
        &mut derived,
    )
    .is_err()
    {
        return false;
    }
    let computed = base16ct::lower::encode_string(&derived);
    crypto::ct_eq(computed.as_bytes(), key.to_ascii_lowercase().as_bytes())
}

/// Whether `encoded_hash` is the canonical format at
/// [`PBKDF2_ITERATIONS`] or more. Anything else is rehashed after the next
/// successful sign-in, in every build (contract section 7).
#[must_use]
pub fn is_canonical(encoded_hash: &str) -> bool {
    encoded_hash
        .strip_prefix(PBKDF2_PREFIX)
        .and_then(parse_pbkdf2)
        .is_some_and(|(iterations, salt, _)| {
            iterations >= PBKDF2_ITERATIONS && salt.len() == SALT_LEN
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
    let parameters = parts.next()?.strip_prefix("i=")?;
    // PHC parameter form: an optional `,l=32` after the iteration count.
    let iterations = parameters.strip_suffix(",l=32").unwrap_or(parameters);
    let iterations: u32 = iterations.parse().ok()?;
    let salt = STANDARD_NO_PAD.decode(parts.next()?).ok()?;
    let hash = STANDARD_NO_PAD.decode(parts.next()?).ok()?;
    (parts.next().is_none()
        && (1..=MAX_PBKDF2_ITERATIONS).contains(&iterations)
        && salt.len() >= SALT_LEN
        && hash.len() == HASH_LEN)
        .then_some((iterations, salt, hash))
}

/// `pbkdf2-sha256$<iterations>$<padded base64 salt>$<padded base64 key>`, the
/// `feat/fips-typescript` format.
fn parse_ts_pbkdf2(rest: &str) -> Option<(u32, Vec<u8>, Vec<u8>)> {
    let mut parts = rest.split('$');
    let iterations: u32 = parts.next()?.parse().ok()?;
    let salt = STANDARD.decode(parts.next()?).ok()?;
    let hash = STANDARD.decode(parts.next()?).ok()?;
    (parts.next().is_none()
        && (1..=MAX_PBKDF2_ITERATIONS).contains(&iterations)
        && !salt.is_empty()
        && !hash.is_empty()
        && hash.len() <= 64)
        .then_some((iterations, salt, hash))
}

fn credential_error() -> BlueprintError {
    BlueprintError::new("password_hash_failed", "Unable to securely hash password")
}

#[cfg(test)]
mod tests;
