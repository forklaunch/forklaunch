//! Random tokens, ids, time formatting and compact JWS (contract sections 4-6).
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, SubsecRound, Utc};
use forklaunch_core::crypto;
use serde_json::Value;

const ALPHANUMERIC: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
const URL_ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// `length` characters of `alphabet` from the module's CSPRNG, by rejection
/// sampling so every character is equally likely.
fn random_string(length: usize, alphabet: &[u8]) -> String {
    let len = u16::try_from(alphabet.len()).unwrap_or(1);
    // Largest multiple of the alphabet size that fits a byte.
    let limit = 256 - (256 % len);
    let mut out = String::with_capacity(length);
    let mut buffer = [0_u8; 64];
    while out.len() < length {
        // The CSPRNG failing is unrecoverable; refuse to continue rather than
        // emit a weaker token.
        crypto::random_fill(&mut buffer).expect("CSPRNG failure");
        for byte in buffer {
            if u16::from(byte) < limit && out.len() < length {
                out.push(char::from(alphabet[usize::from(u16::from(byte) % len)]));
            }
        }
    }
    out
}

/// A 32-character session token (`[A-Za-z0-9]`, bytes 248+ discarded).
pub fn session_token() -> String {
    random_string(32, ALPHANUMERIC)
}

/// A 24-character password reset token.
pub fn reset_token() -> String {
    random_string(24, ALPHANUMERIC)
}

/// A 32-character OAuth state (`[A-Za-z0-9_-]`).
pub fn oauth_state() -> String {
    random_string(32, URL_ALPHABET)
}

/// A 128-character PKCE code verifier.
pub fn code_verifier() -> String {
    random_string(128, URL_ALPHABET)
}

/// A version 4 UUID from the module's CSPRNG.
pub fn uuid() -> String {
    let bytes: [u8; 16] = crypto::random_array().expect("CSPRNG failure");
    uuid::Builder::from_random_bytes(bytes)
        .into_uuid()
        .to_string()
}

/// Hex SHA-256, the storage lookup key for tokens.
pub fn sha256_hex(value: &str) -> String {
    base16ct::lower::encode_string(&crypto::sha256(value.as_bytes()))
}

pub fn b64url(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

/// The current time at Better Auth's millisecond precision.
pub fn now() -> DateTime<Utc> {
    Utc::now().trunc_subsecs(3)
}

/// ISO-8601 UTC with milliseconds, as JavaScript's `Date#toJSON`.
pub fn iso(time: &DateTime<Utc>) -> String {
    time.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

/// `base64url(header).base64url(payload)` for a JSON header and payload.
pub fn signing_input(header: &Value, payload: &Value) -> String {
    format!(
        "{}.{}",
        b64url(header.to_string().as_bytes()),
        b64url(payload.to_string().as_bytes())
    )
}

/// A compact HS256 JWT with header exactly `{"alg":"HS256"}`, keyed by the
/// UTF-8 secret, as Better Auth's email verification token.
pub fn hs256_sign(payload: &Value, secret: &[u8]) -> String {
    let input = format!(
        "{}.{}",
        b64url(br#"{"alg":"HS256"}"#),
        b64url(payload.to_string().as_bytes())
    );
    let signature = crypto::hmac_sha256(secret, input.as_bytes());
    format!("{input}.{}", b64url(&signature))
}

/// Why an HS256 token was refused.
#[derive(Debug, PartialEq, Eq)]
pub enum TokenError {
    Invalid,
    Expired,
}

/// Verifies an HS256 compact JWT (signature in constant time, then `exp`) and
/// returns its claims.
pub fn hs256_verify(token: &str, secret: &[u8]) -> Result<Value, TokenError> {
    let mut parts = token.split('.');
    let (Some(header), Some(payload), Some(signature), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(TokenError::Invalid);
    };
    let header: Value = URL_SAFE_NO_PAD
        .decode(header)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .ok_or(TokenError::Invalid)?;
    if header.get("alg").and_then(Value::as_str) != Some("HS256") {
        return Err(TokenError::Invalid);
    }
    let signature = URL_SAFE_NO_PAD
        .decode(signature)
        .map_err(|_| TokenError::Invalid)?;
    let input = &token[..token.len() - token.rsplit('.').next().map_or(0, str::len) - 1];
    if !crypto::ct_eq(&crypto::hmac_sha256(secret, input.as_bytes()), &signature) {
        return Err(TokenError::Invalid);
    }
    let claims: Value = URL_SAFE_NO_PAD
        .decode(payload)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .filter(Value::is_object)
        .ok_or(TokenError::Invalid)?;
    if let Some(exp) = claims.get("exp").and_then(Value::as_i64)
        && exp <= Utc::now().timestamp()
    {
        return Err(TokenError::Expired);
    }
    Ok(claims)
}

/// PKCE S256 challenge: base64url(SHA-256(verifier)).
pub fn pkce_challenge(verifier: &str) -> String {
    b64url(&crypto::sha256(verifier.as_bytes()))
}
