//! Opt-in TypeScript HMAC header parsing and trusted verifier dispatch.
use crate::http::{ErrorKind, ErrorResponse};
use forklaunch_common::javascript_date::{DateError, parse_host};
use std::{collections::BTreeMap, fmt, future::Future};

/// Unverified wire components passed only to a trusted credential verifier.
/// Timestamp text is raw but known to parse as a JavaScript date: the verifier
/// owns date interpretation, signature verification, freshness and atomic
/// nonce/replay policy. `secret_key` is always the configured, non-empty key for
/// `key_id`. No session or principal is created by this adapter. Debug omits all
/// credential material.
pub struct HmacCredential<'a> {
    pub key_id: &'a str,
    pub timestamp: &'a str,
    pub nonce: &'a str,
    pub signature: &'a str,
    pub secret_key: Option<&'a str>,
}
impl fmt::Debug for HmacCredential<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("HmacCredential")
            .finish_non_exhaustive()
    }
}

/// Verify through a trusted async callback using TypeScript header/error order.
/// The first four space-delimited components are used; additional components are
/// ignored, and values retain embedded `=` characters. A timestamp JavaScript
/// cannot parse is a format error. Key lookup uses the operator-owned
/// dictionary; an unknown key id or an empty key is rejected as an invalid
/// signature without invoking the verifier. Request method/path/raw body belong
/// to the callback.
/// Native strict [`crate::auth::request_hmac::HmacAuthorization`] remains unchanged.
///
/// # Errors
/// Returns missing/format/configuration/unknown-key errors without invoking the
/// verifier, a TypeScript 403 when verification returns false, or the callback's explicit
/// public error. Dropping the future drops the verifier without retrying it.
pub async fn verify_hmac<'a, Fut>(
    header: Option<&'a str>,
    token_prefix: Option<&str>,
    secret_keys: Option<&'a BTreeMap<String, String>>,
    verify: impl FnOnce(HmacCredential<'a>) -> Fut,
) -> Result<(), ErrorResponse>
where
    Fut: Future<Output = Result<bool, ErrorResponse>>,
{
    let header =
        header.ok_or_else(|| error(ErrorKind::Unauthorized, "Authorization token required."))?;
    let mut parts = header.split(' ');
    let prefix = parts.next().unwrap_or_default();
    let key_id = parts.next().ok_or_else(format_error)?;
    if prefix.is_empty() {
        return Err(format_error());
    }
    let timestamp = parts.next();
    let nonce = parts.next();
    let signature = parts.next();
    let (Some(timestamp), Some(nonce), Some(signature)) = (timestamp, nonce, signature) else {
        return Err(error(ErrorKind::Forbidden, "Invalid Authorization token."));
    };
    if prefix != token_prefix.unwrap_or("HMAC") {
        return Err(error(ErrorKind::Forbidden, "Invalid Authorization token."));
    }
    let keys = secret_keys.ok_or_else(|| {
        error(
            ErrorKind::Internal,
            "Invalid instantiation of authorization method.",
        )
    })?;
    let key_id = part(key_id, "keyId")?;
    let timestamp = part(timestamp, "ts")?;
    let nonce = part(nonce, "nonce")?;
    let signature = part(signature, "signature")?;
    if matches!(parse_host(timestamp), Err(DateError::InvalidDate)) {
        return Err(format_error());
    }
    let Some(secret_key) = keys
        .get(key_id)
        .map(String::as_str)
        .filter(|key| !key.is_empty())
    else {
        return Err(signature_error());
    };
    let credential = HmacCredential {
        key_id,
        timestamp,
        nonce,
        signature,
        secret_key: Some(secret_key),
    };
    if !verify(credential).await? {
        return Err(signature_error());
    }
    Ok(())
}

fn part<'a>(value: &'a str, name: &str) -> Result<&'a str, ErrorResponse> {
    value
        .split_once('=')
        .filter(|(key, value)| *key == name && !value.is_empty())
        .map(|(_, value)| value)
        .ok_or_else(format_error)
}
fn error(kind: ErrorKind, message: &str) -> ErrorResponse {
    ErrorResponse::new(kind, message)
}
fn signature_error() -> ErrorResponse {
    error(ErrorKind::Forbidden, "Invalid Authorization signature.")
}
fn format_error() -> ErrorResponse {
    error(
        ErrorKind::Unauthorized,
        "Invalid Authorization token format.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn verification_is_required_and_credentials_never_appear_in_debug() {
        let keys = BTreeMap::from([("peer".into(), "private-key".into())]);
        let error = verify_hmac(
            Some("HMAC keyId=peer ts=2026-10-13 nonce=n=one signature=private-signature= ignored"),
            None,
            Some(&keys),
            |input| async move {
                assert_eq!(input.timestamp, "2026-10-13");
                assert_eq!(input.nonce, "n=one");
                assert_eq!(input.signature, "private-signature=");
                assert_eq!(input.secret_key, Some("private-key"));
                assert!(!format!("{input:?}").contains("private"));
                tokio::task::yield_now().await;
                Ok(false)
            },
        )
        .await
        .unwrap_err();
        assert_eq!(error.message, "Invalid Authorization signature.");
    }
    #[tokio::test]
    async fn malformed_credentials_and_missing_configuration_never_reach_verification() {
        let keys = BTreeMap::from([
            ("peer".to_owned(), "private-key".to_owned()),
            ("blank".to_owned(), String::new()),
        ]);
        for (header, configured) in [
            (None, true),
            (Some("HMAC keyId=peer"), true),
            (Some("HMAC keyId= ts=2026-10-13 nonce=n signature=s"), true),
            (
                Some("HMAC keyId=peer ts=2026-10-13 nonce=n signature=s"),
                false,
            ),
            (
                Some("HMAC keyId=peer ts=not-a-date nonce=n signature=s"),
                true,
            ),
            (
                Some("HMAC keyId=other ts=2026-10-13 nonce=n signature=s"),
                true,
            ),
            (
                Some("HMAC keyId=blank ts=2026-10-13 nonce=n signature=s"),
                true,
            ),
        ] {
            assert!(
                verify_hmac(header, None, configured.then_some(&keys), |_| async {
                    panic!("invalid input must not invoke verifier");
                })
                .await
                .is_err()
            );
        }
    }
}
