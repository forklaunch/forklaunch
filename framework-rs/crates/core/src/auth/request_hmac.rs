//! TypeScript `createHmacToken` / `generateHmacAuthHeaders` wire compatibility.
//! Signs the method, path (without query), verbatim UTF-8 body, normalized ISO
//! timestamp and nonce. The path is the full wire path the client sent
//! (`/payment-link/abc`), never an Express router-relative path; the SDK signers
//! (`forklaunch_universal_sdk::HmacSigner`, TS `universalSdk({ hmac })`) sign it. JSON callers should serialize once, sign the wire bytes,
//! and send those same bytes rather than reserializing a JSON object.
//!
//! [`HmacAuthorization::verify`](crate::auth::request_hmac::HmacAuthorization::verify) matches the TypeScript signature check;
//! [`HmacAuthorization::verify_at`](crate::auth::request_hmac::HmacAuthorization::verify_at) also enforces timestamp freshness. A shared
//! nonce store is an application-owned policy, separate from signature checking.
use crate::auth::{AuthError, hmac_sign, hmac_verify};
use forklaunch_common::utc::{self, Precision, Rfc3339};
use std::{fmt, time::Duration};

/// Authenticate a request and atomically claim its nonce in a shared store.
/// The store key includes the key ID; expiry is the last timestamp at which
/// this signature could pass freshness validation (including future skew).
/// Storage failure fails closed. Never claim a nonce before signature checking.
/// # Errors
/// Rejects invalid or stale signatures, previously claimed nonces, and unavailable nonce storage.
#[allow(clippy::too_many_arguments)]
pub async fn verify_with_nonce_store<F, Fut, E>(
    header: &str,
    secret: &[u8],
    key_id: &str,
    method: &str,
    path: &str,
    body: SignedBody<'_>,
    now_unix_millis: i64,
    max_skew: Duration,
    claim: F,
) -> Result<(), AuthError>
where
    F: FnOnce(String, i64) -> Fut,
    Fut: std::future::Future<Output = Result<bool, E>>,
{
    let auth = HmacAuthorization::parse(header)?;
    if secret.len() < 32
        || max_skew.is_zero()
        || max_skew > Duration::from_secs(300)
        || auth.key_id() != key_id
        || !auth.verify_at(secret, method, path, body, now_unix_millis, max_skew)
    {
        return Err(AuthError::InvalidCredentials);
    }
    let (nonce, expiry) = auth.nonce_claim(max_skew)?;
    if !claim(nonce, expiry)
        .await
        .map_err(|_| AuthError::InvalidCredentials)?
    {
        return Err(AuthError::InvalidCredentials);
    }
    Ok(())
}

/// How far a request timestamp may be from the server clock, either way.
pub const DEFAULT_MAX_SKEW: Duration = Duration::from_secs(300);

/// How many nonces [`InMemoryNonceStore`] remembers by default.
pub const DEFAULT_NONCE_STORE_MAX_ENTRIES: usize = 100_000;

/// The default nonce store: a bounded map in this process's memory.
///
/// IMPORTANT: this protects a SINGLE PROCESS only. Every copy of the service
/// has its own map, so when a service runs several copies (replicas, workers)
/// a captured request can be replayed once against each other copy inside the
/// freshness window, and the memory is lost on restart. A service that runs
/// more than one copy needs a shared store with an atomic claim (for Redis,
/// `SET key 1 NX PXAT expiry`) for full protection.
///
/// Bounded: entries leave when their expiry passes, and when the store is full
/// the entry that expires soonest is dropped to make room. Only requests that
/// carried a valid signature are ever stored, so only a holder of the key can
/// fill it.
pub struct InMemoryNonceStore {
    max_entries: usize,
    entries: std::sync::Mutex<NonceEntries>,
}

#[derive(Default)]
struct NonceEntries {
    expiry_by_key: std::collections::HashMap<String, i64>,
    by_expiry: std::collections::BTreeSet<(i64, String)>,
}

impl Default for InMemoryNonceStore {
    fn default() -> Self {
        Self::with_max_entries(DEFAULT_NONCE_STORE_MAX_ENTRIES)
    }
}

impl fmt::Debug for InMemoryNonceStore {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("InMemoryNonceStore")
            .field("max_entries", &self.max_entries)
            .finish_non_exhaustive()
    }
}

impl InMemoryNonceStore {
    /// A store holding at most `max_entries` nonces (at least one).
    #[must_use]
    pub fn with_max_entries(max_entries: usize) -> Self {
        Self {
            max_entries: max_entries.max(1),
            entries: std::sync::Mutex::default(),
        }
    }

    /// Number of nonces currently remembered.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries
            .lock()
            .map_or(0, |entries| entries.expiry_by_key.len())
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Record `key` until `expiry_unix_millis` and answer whether this caller is
    /// the first to use it: `true` once, `false` for every later call until the
    /// expiry has passed. Fails closed (answers `false`) if the store is unusable.
    #[must_use]
    pub fn claim(&self, key: &str, expiry_unix_millis: i64, now_unix_millis: i64) -> bool {
        let Ok(mut entries) = self.entries.lock() else {
            return false;
        };
        while let Some((expiry, _)) = entries.by_expiry.first() {
            if *expiry > now_unix_millis {
                break;
            }
            if let Some((_, expired)) = entries.by_expiry.pop_first() {
                entries.expiry_by_key.remove(&expired);
            }
        }
        if entries.expiry_by_key.contains_key(key) {
            return false;
        }
        while entries.expiry_by_key.len() >= self.max_entries {
            let Some((_, soonest)) = entries.by_expiry.pop_first() else {
                break;
            };
            entries.expiry_by_key.remove(&soonest);
        }
        entries
            .expiry_by_key
            .insert(key.to_owned(), expiry_unix_millis);
        entries
            .by_expiry
            .insert((expiry_unix_millis, key.to_owned()));
        true
    }
}

#[cfg(test)]
mod replay_tests;

/// Preserve TypeScript's distinction between an absent/falsy string body and
/// a Buffer (including a zero-length Buffer). `Bytes` uses Node-compatible lossy
/// UTF-8 decoding. Raw JSON bytes preserve whitespace and property ordering.
#[derive(Clone, Copy)]
pub enum SignedBody<'a> {
    Absent,
    Text(&'a str),
    Bytes(&'a [u8]),
}

/// A parsed credential. Debug never exposes the credential or signature.
pub struct HmacAuthorization<'a> {
    key_id: &'a str,
    timestamp: Rfc3339,
    nonce: &'a str,
    signature: &'a str,
}

impl fmt::Debug for HmacAuthorization<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("HmacAuthorization")
            .finish_non_exhaustive()
    }
}

impl<'a> HmacAuthorization<'a> {
    /// # Errors
    /// Rejects malformed, oversized or ambiguous authorization headers.
    pub fn parse(header: &'a str) -> Result<Self, AuthError> {
        if header.len() > 4096 {
            return Err(AuthError::InvalidCredentials);
        }
        let mut parts = header.split(' ');
        if parts.next() != Some("HMAC") {
            return Err(AuthError::InvalidCredentials);
        }
        let key_id = part(parts.next(), "keyId=")?;
        let timestamp = part(parts.next(), "ts=")?;
        let nonce = part(parts.next(), "nonce=")?;
        let signature = part(parts.next(), "signature=")?;
        if parts.next().is_some()
            || !component(key_id)
            || !component(nonce)
            || signature.len() != 44
        {
            return Err(AuthError::InvalidCredentials);
        }
        Ok(Self {
            key_id,
            timestamp: parse_timestamp(timestamp)?,
            nonce,
            signature,
        })
    }

    #[must_use]
    pub const fn key_id(&self) -> &str {
        self.key_id
    }
    #[must_use]
    pub const fn nonce(&self) -> &str {
        self.nonce
    }

    /// The nonce store key and its expiry (Unix milliseconds) for this
    /// credential. The key includes the length-prefixed key ID, so no two
    /// (key ID, nonce) pairs collide. The expiry is the last moment this
    /// signature could still pass a freshness check of `max_skew`, measured
    /// from the signed timestamp (a future-dated request stays fresh longer).
    /// Claim it only after the signature has verified.
    /// # Errors
    /// Rejects an expiry that cannot be represented.
    pub fn nonce_claim(&self, max_skew: Duration) -> Result<(String, i64), AuthError> {
        let expiry = self
            .timestamp_unix_millis()
            .checked_add(
                i64::try_from(max_skew.as_millis()).map_err(|_| AuthError::InvalidCredentials)?,
            )
            .ok_or(AuthError::InvalidCredentials)?;
        Ok((
            format!("{}:{}{}", self.key_id.len(), self.key_id, self.nonce),
            expiry,
        ))
    }
    #[must_use]
    pub fn timestamp_unix_millis(&self) -> i64 {
        self.timestamp.epoch_millis()
    }

    /// Verifies the signature in constant time. Select the configured secret by
    /// [`Self::key_id`] before calling; unknown IDs must fail closed.
    #[must_use]
    pub fn verify(&self, secret: &[u8], method: &str, path: &str, body: SignedBody<'_>) -> bool {
        let Ok(payload) = payload(method, path, body, self.timestamp, self.nonce) else {
            return false;
        };
        !secret.is_empty() && hmac_verify(secret, payload.as_bytes(), self.signature)
    }

    /// Verifies signature and absolute clock skew, including future timestamps.
    /// Replay rejection additionally needs an atomic, shared nonce claim after
    /// verification; an in-process cache cannot provide that across replicas.
    #[must_use]
    pub fn verify_at(
        &self,
        secret: &[u8],
        method: &str,
        path: &str,
        body: SignedBody<'_>,
        now_unix_millis: i64,
        max_skew: Duration,
    ) -> bool {
        u128::from(self.timestamp_unix_millis().abs_diff(now_unix_millis)) <= max_skew.as_millis()
            && self.verify(secret, method, path, body)
    }
}

/// Creates a TypeScript-compatible signature using an RFC3339 timestamp.
/// Milliseconds are normalized exactly as `Date.toISOString()`.
///
/// # Errors
/// Rejects empty secrets, invalid timestamps or newline-injected components.
pub fn create_hmac_token(
    secret: &[u8],
    method: &str,
    path: &str,
    body: SignedBody<'_>,
    timestamp: &str,
    nonce: &str,
) -> Result<String, AuthError> {
    if secret.is_empty() {
        return Err(AuthError::InvalidCredentials);
    }
    let payload = payload(method, path, body, parse_timestamp(timestamp)?, nonce)?;
    Ok(hmac_sign(secret, payload.as_bytes()))
}

/// Creates the complete `authorization` header; callers supply a fresh nonce.
///
/// # Errors
/// Rejects invalid key IDs/nonces/timestamps or signing inputs.
pub fn generate_hmac_auth_header(
    secret: &[u8],
    key_id: &str,
    method: &str,
    path: &str,
    body: SignedBody<'_>,
    timestamp: &str,
    nonce: &str,
) -> Result<String, AuthError> {
    if !component(key_id) {
        return Err(AuthError::InvalidCredentials);
    }
    let timestamp = millis_text(parse_timestamp(timestamp)?)?;
    let signature = create_hmac_token(secret, method, path, body, &timestamp, nonce)?;
    Ok(format!(
        "HMAC keyId={key_id} ts={timestamp} nonce={nonce} signature={signature}"
    ))
}

fn part<'a>(part: Option<&'a str>, prefix: &str) -> Result<&'a str, AuthError> {
    part.and_then(|part| part.strip_prefix(prefix))
        .filter(|part| !part.is_empty())
        .ok_or(AuthError::InvalidCredentials)
}

fn component(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 256
        && !value.chars().any(|c| c.is_control() || c.is_whitespace())
}

fn parse_timestamp(timestamp: &str) -> Result<Rfc3339, AuthError> {
    if timestamp.len() > 64 {
        return Err(AuthError::InvalidCredentials);
    }
    let value = utc::parse_rfc3339(timestamp).ok_or(AuthError::InvalidCredentials)?;
    // Leap-second encodings are valid RFC 3339, but not JavaScript Date.
    let (year, _, _) = utc::civil_from_days(value.unix_seconds.div_euclid(86_400));
    if !(0..=9999).contains(&year) || value.leap_second {
        return Err(AuthError::InvalidCredentials);
    }
    Ok(value)
}

/// The signed form: UTC, exactly three fractional digits, as `Date.toISOString()`.
fn millis_text(timestamp: Rfc3339) -> Result<String, AuthError> {
    utc::format(timestamp.unix_seconds, timestamp.nanos, Precision::Millis)
        .ok_or(AuthError::InvalidCredentials)
}

fn payload(
    method: &str,
    path: &str,
    body: SignedBody<'_>,
    timestamp: Rfc3339,
    nonce: &str,
) -> Result<String, AuthError> {
    if !component(method) || path.is_empty() || path.contains(['\r', '\n']) || !component(nonce) {
        return Err(AuthError::InvalidCredentials);
    }
    // TypeScript interpolates the literal "undefined" when bodyString is absent.
    // Preserve this existing wire format rather than silently changing signatures.
    let body = match body {
        SignedBody::Absent | SignedBody::Text("") => "undefined".to_owned(),
        SignedBody::Text(text) => format!("{text}\n"),
        SignedBody::Bytes(bytes) => format!("{}\n", String::from_utf8_lossy(bytes)),
    };
    Ok(format!(
        "{method}\n{path}\n{body}{}\n{nonce}",
        millis_text(timestamp)?
    ))
}

#[cfg(test)]
mod tests;
