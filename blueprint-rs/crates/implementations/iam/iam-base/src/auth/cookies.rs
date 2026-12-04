//! Better Call's signed-cookie wire format (contract section 3), ported from
//! the retired `iam-better-auth` crate with HMAC through AWS-LC.
use base64::{
    Engine as _, alphabet,
    engine::general_purpose::{self, STANDARD},
};
use forklaunch_core::crypto;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use std::fmt::Write as _;

/// JavaScript `encodeURIComponent`: everything but `A-Z a-z 0-9 - _ . ! ~ * ' ( )`.
const COMPONENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'!')
    .remove(b'~')
    .remove(b'*')
    .remove(b'\'')
    .remove(b'(')
    .remove(b')');

/// JavaScript's `encodeURIComponent`.
#[must_use]
pub fn encode_uri_component(value: &str) -> String {
    utf8_percent_encode(value, COMPONENT).to_string()
}

/// `encodeURIComponent(value + "." + base64(HMAC-SHA256(secret, value)))`.
#[must_use]
pub fn sign_cookie_value(value: &str, secret: &[u8]) -> String {
    let signature = STANDARD.encode(crypto::hmac_sha256(secret, value.as_bytes()));
    encode_uri_component(&format!("{value}.{signature}"))
}

/// Verifies a URI-decoded signed value (split at the last `.`, constant-time
/// HMAC check) and returns the unsigned value.
#[must_use]
pub fn verify_cookie_value<'a>(value: &'a str, secret: &[u8]) -> Option<&'a str> {
    let (token, signature) = value.rsplit_once('.')?;
    if token.is_empty() || signature.len() != 44 || !signature.ends_with('=') {
        return None;
    }
    // WebCrypto's atob accepts noncanonical trailing bits.
    let decoder = general_purpose::GeneralPurpose::new(
        &alphabet::STANDARD,
        general_purpose::GeneralPurposeConfig::new().with_decode_allow_trailing_bits(true),
    );
    let signature = decoder.decode(signature).ok()?;
    let expected = crypto::hmac_sha256(secret, token.as_bytes());
    crypto::ct_eq(&expected, &signature).then_some(token)
}

/// The first cookie named `name` in a `Cookie` header, unquoted and
/// URI-decoded. Invalid escapes keep the raw value, as Better Call does.
#[must_use]
pub fn cookie_value(header: &str, name: &str) -> Option<String> {
    let value = header.split(';').find_map(|part| {
        let (key, value) = part.split_once('=')?;
        (key.trim() == name).then(|| value.trim())
    })?;
    let value = if value.starts_with('"') {
        value.get(1..value.len().saturating_sub(1)).unwrap_or("")
    } else {
        value
    };
    let bytes = value.as_bytes();
    for (index, byte) in bytes.iter().enumerate() {
        if *byte == b'%'
            && !bytes
                .get(index + 1..index + 3)
                .is_some_and(|pair| pair.iter().all(u8::is_ascii_hexdigit))
        {
            return Some(value.into());
        }
    }
    Some(
        percent_decode_str(value)
            .decode_utf8()
            .map_or_else(|_| value.into(), std::borrow::Cow::into_owned),
    )
}

/// Cookie names and `Set-Cookie` lines for one deployment.
#[derive(Clone, Copy)]
pub struct CookieJar {
    pub secure: bool,
}

impl CookieJar {
    pub fn name(self, suffix: &str) -> String {
        if self.secure {
            format!("__Secure-better-auth.{suffix}")
        } else {
            format!("better-auth.{suffix}")
        }
    }

    fn line(self, name: &str, value: &str, max_age: Option<u64>) -> String {
        let mut line = format!("{name}={value}");
        if let Some(max_age) = max_age {
            let _ = write!(line, "; Max-Age={max_age}");
        }
        line.push_str("; Path=/; HttpOnly");
        if self.secure {
            line.push_str("; Secure");
        }
        line.push_str("; SameSite=Lax");
        line
    }

    /// A signed cookie; `max_age: None` is a browser-session cookie.
    pub fn signed(self, suffix: &str, value: &str, secret: &[u8], max_age: Option<u64>) -> String {
        self.line(
            &self.name(suffix),
            &sign_cookie_value(value, secret),
            max_age,
        )
    }

    pub fn clear(self, suffix: &str) -> String {
        self.line(&self.name(suffix), "", Some(0))
    }

    /// The verified value of a signed cookie in a `Cookie` header.
    pub fn read_signed(self, header: Option<&str>, suffix: &str, secret: &[u8]) -> Option<String> {
        let raw = cookie_value(header?, &self.name(suffix))?;
        verify_cookie_value(&raw, secret).map(str::to_owned)
    }
}
