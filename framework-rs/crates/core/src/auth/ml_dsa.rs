//! ML-DSA-65 (FIPS 204) JSON Web Signatures, per RFC 9964 ("ML-DSA for JOSE
//! and COSE", May 2026, formerly draft-ietf-cose-dilithium-11).
//!
//! `jsonwebtoken` has no ML-DSA algorithm, so the framework signs and verifies
//! these tokens itself with aws-lc-rs:
//!
//! - JOSE `alg` is `ML-DSA-65`; keys are JWK `kty: "AKP"` with `pub` (the
//!   1952-byte public key) and, for private keys only, `priv` (the 32-byte
//!   seed). `alg` is required on every AKP key and binds the key to that one
//!   algorithm.
//! - Signatures are pure ML-DSA with an empty context string (RFC 9964 §5),
//!   3309 bytes, about 4.4 KB once base64url-encoded. A signed token is
//!   therefore 4.5–5 KB: send it in an `Authorization` header, never a cookie
//!   (browsers cap a cookie at 4096 bytes).
//!
//! Verification never lets the token choose: ML-DSA is accepted only when the
//! caller lists it ([`PqAlgorithm`]) and only with an AKP key that declares
//! the same algorithm. Classical keys never verify an ML-DSA token and AKP keys
//! never verify a classical one.

use std::collections::HashSet;

use aws_lc_rs::encoding::AsDer;
use aws_lc_rs::signature::{
    KeyPair, ML_DSA_65, ML_DSA_65_SIGNING, PqdsaKeyPair, UnparsedPublicKey,
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use jsonwebtoken::Validation;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use crate::auth::AuthError;

/// The JOSE `alg` name of ML-DSA-65 (RFC 9964 §8.1.4.2).
pub const ML_DSA_65_ALG: &str = "ML-DSA-65";
/// The JWK key type of ML-DSA keys (RFC 9964 §8.1.5.1).
pub const AKP_KEY_TYPE: &str = "AKP";
/// ML-DSA-65 public key length in bytes.
pub const ML_DSA_65_PUBLIC_KEY_LEN: usize = 1952;
/// ML-DSA-65 signature length in bytes.
pub const ML_DSA_65_SIGNATURE_LEN: usize = 3309;
/// ML-DSA private key seed length in bytes (RFC 9964 §4: `priv` is the seed).
pub const ML_DSA_SEED_LEN: usize = 32;
/// Largest compact token the verifier parses. An ML-DSA-65 token with a
/// typical claim set is about 5 KB; the framework's bearer limit is 8 KB.
pub const MAX_TOKEN_LEN: usize = 16 * 1024;

/// Post-quantum JWS algorithms a verifier may opt into, next to the classical
/// [`jsonwebtoken::Algorithm`] list in its [`Validation`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PqAlgorithm {
    /// ML-DSA-65 (FIPS 204, NIST security category 3).
    MlDsa65,
}

impl PqAlgorithm {
    /// The JOSE `alg` name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::MlDsa65 => ML_DSA_65_ALG,
        }
    }

    /// The algorithm a JOSE `alg` name denotes, if it is one of these.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        (name == ML_DSA_65_ALG).then_some(Self::MlDsa65)
    }
}

/// Whether a JOSE `alg` name is an ML-DSA algorithm (any parameter set),
/// including ones this module does not implement.
#[must_use]
pub fn is_ml_dsa_name(alg: &str) -> bool {
    alg.starts_with("ML-DSA-")
}

fn invalid() -> AuthError {
    AuthError::InvalidCredentials
}

/// An ML-DSA-65 signing key. Holds the seed only inside aws-lc; does not
/// implement `Debug` and never exports the private key.
pub struct MlDsa65SigningKey {
    key_pair: PqdsaKeyPair,
    key_id: String,
}

impl MlDsa65SigningKey {
    /// A fresh random key.
    ///
    /// # Errors
    /// Fails only if the system random generator fails, or `key_id` is unusable.
    pub fn generate(key_id: impl Into<String>) -> Result<Self, AuthError> {
        let key_pair = PqdsaKeyPair::generate(&ML_DSA_65_SIGNING).map_err(|_| invalid())?;
        Self::with_key_id(key_pair, key_id.into())
    }

    /// From the 32-byte seed (the RFC 9964 `priv` value).
    ///
    /// # Errors
    /// Rejects a seed of the wrong length or an unusable `key_id`.
    pub fn from_seed(seed: &[u8], key_id: impl Into<String>) -> Result<Self, AuthError> {
        if seed.len() != ML_DSA_SEED_LEN {
            return Err(invalid());
        }
        let key_pair = PqdsaKeyPair::from_seed(&ML_DSA_65_SIGNING, seed).map_err(|_| invalid())?;
        Self::with_key_id(key_pair, key_id.into())
    }

    /// From a PKCS#8 DER document (seed, expanded or both forms, as written by
    /// OpenSSL 3.5, Node 26 `crypto` and aws-lc).
    ///
    /// # Errors
    /// Rejects anything that is not an ML-DSA-65 private key.
    pub fn from_pkcs8_der(der: &[u8], key_id: impl Into<String>) -> Result<Self, AuthError> {
        let key_pair = PqdsaKeyPair::from_pkcs8(&ML_DSA_65_SIGNING, der).map_err(|_| invalid())?;
        Self::with_key_id(key_pair, key_id.into())
    }

    /// From a `-----BEGIN PRIVATE KEY-----` PEM holding an ML-DSA-65 key.
    ///
    /// # Errors
    /// Rejects other PEM labels, bad base64 and non-ML-DSA-65 keys.
    pub fn from_pkcs8_pem(pem: &[u8], key_id: impl Into<String>) -> Result<Self, AuthError> {
        Self::from_pkcs8_der(&pem_body(pem, "PRIVATE KEY")?, key_id)
    }

    /// From an RFC 9964 private JWK (`kty: AKP`, `alg: ML-DSA-65`, `priv`).
    /// The `pub` member, when present, must match the seed.
    ///
    /// # Errors
    /// Rejects other key types or algorithms, a missing or wrong-length seed,
    /// and a `pub` that does not belong to the seed.
    pub fn from_private_jwk(jwk: &Value) -> Result<Self, AuthError> {
        let object = jwk.as_object().ok_or_else(invalid)?;
        if object.get("kty").and_then(Value::as_str) != Some(AKP_KEY_TYPE)
            || object.get("alg").and_then(Value::as_str) != Some(ML_DSA_65_ALG)
        {
            return Err(invalid());
        }
        let seed = decode_member(object, "priv")?;
        let key_id = object
            .get("kid")
            .and_then(Value::as_str)
            .ok_or_else(invalid)?
            .to_owned();
        let key = Self::from_seed(&seed, key_id)?;
        if object.contains_key("pub") && decode_member(object, "pub")? != key.public_key_bytes() {
            return Err(invalid());
        }
        Ok(key)
    }

    fn with_key_id(key_pair: PqdsaKeyPair, key_id: String) -> Result<Self, AuthError> {
        if key_id.trim().is_empty() || key_id.len() > 1024 || key_id.chars().any(char::is_control) {
            return Err(invalid());
        }
        Ok(Self { key_pair, key_id })
    }

    /// The key ID written to each token header and the published JWK.
    #[must_use]
    pub fn key_id(&self) -> &str {
        &self.key_id
    }

    /// The raw 1952-byte public key.
    #[must_use]
    pub fn public_key_bytes(&self) -> Vec<u8> {
        self.key_pair.public_key().as_ref().to_vec()
    }

    /// The public key as an X.509 `SubjectPublicKeyInfo` DER document.
    ///
    /// # Errors
    /// Fails only if aws-lc cannot encode the key.
    pub fn public_key_spki_der(&self) -> Result<Vec<u8>, AuthError> {
        self.key_pair
            .public_key()
            .as_der()
            .map(|document| document.as_ref().to_vec())
            .map_err(|_| invalid())
    }

    /// The public JWK: `kty: AKP`, `alg: ML-DSA-65`, `pub`, `kid`, `use: sig`.
    /// Never contains `priv`.
    #[must_use]
    pub fn public_jwk(&self) -> Value {
        serde_json::json!({
            "kty": AKP_KEY_TYPE,
            "alg": ML_DSA_65_ALG,
            "pub": URL_SAFE_NO_PAD.encode(self.public_key_bytes()),
            "kid": self.key_id,
            "use": "sig",
        })
    }

    /// Signs `claims` as a compact JWS with header
    /// `{"alg":"ML-DSA-65","typ":"JWT","kid":...}`.
    ///
    /// # Errors
    /// Fails if the claims do not serialize to a JSON object or signing fails.
    pub fn sign<T: Serialize>(&self, claims: &T) -> Result<String, AuthError> {
        let claims = serde_json::to_value(claims).map_err(|_| invalid())?;
        if !claims.is_object() {
            return Err(invalid());
        }
        let header = serde_json::json!({
            "alg": ML_DSA_65_ALG,
            "typ": "JWT",
            "kid": self.key_id,
        });
        let header = serde_json::to_vec(&header).map_err(|_| invalid())?;
        let payload = serde_json::to_vec(&claims).map_err(|_| invalid())?;
        let signing_input = format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(header),
            URL_SAFE_NO_PAD.encode(payload)
        );
        let mut signature = vec![0_u8; ML_DSA_65_SIGNING.signature_len()];
        let written = self
            .key_pair
            .sign(signing_input.as_bytes(), &mut signature)
            .map_err(|_| invalid())?;
        signature.truncate(written);
        Ok(format!(
            "{signing_input}.{}",
            URL_SAFE_NO_PAD.encode(signature)
        ))
    }
}

/// A trusted ML-DSA public key from a JWK set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MlDsaPublicJwk {
    /// The key ID, when the JWK has one.
    pub key_id: Option<String>,
    /// The algorithm the key is bound to.
    pub algorithm: PqAlgorithm,
    public_key: Vec<u8>,
}

impl MlDsaPublicJwk {
    /// Parses a public AKP JWK. Returns `Ok(None)` for any other key type, so a
    /// mixed key set can be split. Rejects AKP keys that are malformed, carry
    /// `priv`, omit `alg`, name an ML-DSA parameter set this module does not
    /// implement, or are restricted to another use.
    ///
    /// # Errors
    /// Fails closed on malformed AKP keys.
    pub fn parse(jwk: &Value) -> Result<Option<Self>, AuthError> {
        let object = jwk.as_object().ok_or_else(invalid)?;
        if object.get("kty").and_then(Value::as_str) != Some(AKP_KEY_TYPE) {
            return Ok(None);
        }
        if object.contains_key("priv") {
            return Err(invalid());
        }
        let algorithm = object
            .get("alg")
            .and_then(Value::as_str)
            .and_then(PqAlgorithm::from_name)
            .ok_or_else(invalid)?;
        if object
            .get("use")
            .is_some_and(|usage| usage.as_str() != Some("sig"))
        {
            return Err(invalid());
        }
        if let Some(operations) = object.get("key_ops") {
            let operations = operations.as_array().ok_or_else(invalid)?;
            if !operations.iter().any(|op| op.as_str() == Some("verify")) {
                return Err(invalid());
            }
        }
        let public_key = decode_member(object, "pub")?;
        if public_key.len() != ML_DSA_65_PUBLIC_KEY_LEN {
            return Err(invalid());
        }
        let key_id = match object.get("kid") {
            None => None,
            Some(kid) => Some(kid.as_str().ok_or_else(invalid)?.to_owned()),
        };
        Ok(Some(Self {
            key_id,
            algorithm,
            public_key,
        }))
    }

    /// From a signing key's public half.
    #[must_use]
    pub fn from_signing_key(key: &MlDsa65SigningKey) -> Self {
        Self {
            key_id: Some(key.key_id().to_owned()),
            algorithm: PqAlgorithm::MlDsa65,
            public_key: key.public_key_bytes(),
        }
    }
}

/// A JWK set split by family: classical keys for `jsonwebtoken`, AKP keys for
/// [`verify_ml_dsa`]. Unknown key types are dropped (they can verify nothing).
#[derive(Debug, Clone, Default)]
pub struct SplitKeySet {
    /// RSA, EC and OKP keys.
    pub classical: jsonwebtoken::jwk::JwkSet,
    /// ML-DSA keys.
    pub ml_dsa: Vec<MlDsaPublicJwk>,
}

impl SplitKeySet {
    /// Parses a `{"keys":[...]}` document.
    ///
    /// # Errors
    /// Fails on malformed JSON, a malformed AKP key, or an empty usable set.
    pub fn parse(bytes: &[u8]) -> Result<Self, AuthError> {
        let document: Value = serde_json::from_slice(bytes).map_err(|_| invalid())?;
        let keys = document
            .get("keys")
            .and_then(Value::as_array)
            .ok_or_else(invalid)?;
        let mut split = Self::default();
        for key in keys {
            if let Some(ml_dsa) = MlDsaPublicJwk::parse(key)? {
                split.ml_dsa.push(ml_dsa);
            } else if let Ok(jwk) = serde_json::from_value(key.clone()) {
                split.classical.keys.push(jwk);
            }
        }
        if split.classical.keys.is_empty() && split.ml_dsa.is_empty() {
            return Err(invalid());
        }
        Ok(split)
    }

    /// Whether the set holds a key for `kid` (any key when the token has none).
    #[must_use]
    pub fn has_key(&self, kid: Option<&str>) -> bool {
        let classical = self
            .classical
            .keys
            .iter()
            .any(|key| kid.is_none_or(|kid| key.common.key_id.as_deref() == Some(kid)));
        let pq = self
            .ml_dsa
            .iter()
            .any(|key| kid.is_none_or(|kid| key.key_id.as_deref() == Some(kid)));
        classical || pq
    }
}

/// The protected header's `alg` and `kid`, read without trusting either.
///
/// # Errors
/// Rejects oversized or malformed tokens and headers with `crit` or `b64`.
pub fn peek_header(token: &str) -> Result<(String, Option<String>), AuthError> {
    if token.len() > MAX_TOKEN_LEN {
        return Err(invalid());
    }
    let header = header_object(token)?;
    let alg = header
        .get("alg")
        .and_then(Value::as_str)
        .ok_or_else(invalid)?
        .to_owned();
    let kid = match header.get("kid") {
        None => None,
        Some(kid) => Some(kid.as_str().ok_or_else(invalid)?.to_owned()),
    };
    Ok((alg, kid))
}

fn header_object(token: &str) -> Result<Map<String, Value>, AuthError> {
    let encoded = token.split('.').next().ok_or_else(invalid)?;
    let bytes = URL_SAFE_NO_PAD.decode(encoded).map_err(|_| invalid())?;
    let value: Value = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    let Value::Object(object) = value else {
        return Err(invalid());
    };
    if object.contains_key("crit") || object.contains_key("b64") {
        return Err(invalid());
    }
    Ok(object)
}

/// Verifies an ML-DSA compact JWS against exactly one key from `keys` and
/// checks its claims with `validation` (expiry, not-before, issuer, audience,
/// subject and required claims, as `jsonwebtoken` would). The classical
/// `validation.algorithms` list is not consulted: ML-DSA is allowed only by
/// `allowed`.
///
/// # Errors
/// Returns invalid credentials for an algorithm not in `allowed`, a missing or
/// ambiguous key, a key bound to another algorithm, a bad signature, or a
/// failed claim check.
pub fn verify_ml_dsa<T: DeserializeOwned>(
    token: &str,
    keys: &[MlDsaPublicJwk],
    validation: &Validation,
    allowed: &[PqAlgorithm],
) -> Result<T, AuthError> {
    let (alg, kid) = peek_header(token)?;
    let algorithm = PqAlgorithm::from_name(&alg).ok_or_else(invalid)?;
    if !allowed.contains(&algorithm) {
        return Err(invalid());
    }
    let mut candidates = keys.iter().filter(|key| kid.is_none() || key.key_id == kid);
    let key = candidates.next().ok_or_else(invalid)?;
    if candidates.next().is_some() || key.algorithm != algorithm {
        return Err(invalid());
    }
    let mut parts = token.split('.');
    let (Some(header), Some(payload), Some(signature), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(invalid());
    };
    let signature = URL_SAFE_NO_PAD.decode(signature).map_err(|_| invalid())?;
    if signature.len() != ML_DSA_65_SIGNATURE_LEN {
        return Err(invalid());
    }
    let signing_input = &token[..header.len() + 1 + payload.len()];
    UnparsedPublicKey::new(&ML_DSA_65, &key.public_key)
        .verify(signing_input.as_bytes(), &signature)
        .map_err(|_| invalid())?;
    let claims: Value =
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload).map_err(|_| invalid())?)
            .map_err(|_| invalid())?;
    validate_claims(&claims, validation)?;
    serde_json::from_value(claims).map_err(|_| invalid())
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// Claim checks matching `jsonwebtoken`'s, with two deliberate tightenings: a
/// configured issuer or audience is required to be present, and numeric
/// times must be whole, non-negative numbers.
fn validate_claims(claims: &Value, validation: &Validation) -> Result<(), AuthError> {
    let object = claims.as_object().ok_or_else(invalid)?;
    let time = |name: &str| -> Result<Option<u64>, AuthError> {
        match object.get(name) {
            None => Ok(None),
            Some(value) => value.as_u64().map(Some).ok_or_else(invalid),
        }
    };
    for claim in &validation.required_spec_claims {
        if matches!(claim.as_str(), "exp" | "sub" | "iss" | "aud" | "nbf")
            && !object.contains_key(claim)
        {
            return Err(invalid());
        }
    }
    let exp = time("exp")?;
    let nbf = time("nbf")?;
    let now = now();
    if let Some(exp) = exp
        && (exp < validation.reject_tokens_expiring_in_less_than
            || (validation.validate_exp
                && exp - validation.reject_tokens_expiring_in_less_than
                    < now.saturating_sub(validation.leeway)))
    {
        return Err(invalid());
    }
    if validation.validate_nbf && nbf.is_some_and(|nbf| nbf > now + validation.leeway) {
        return Err(invalid());
    }
    if let Some(expected) = &validation.sub
        && object.get("sub").and_then(Value::as_str) != Some(expected.as_str())
    {
        return Err(invalid());
    }
    if let Some(expected) = &validation.iss {
        let issuer = object
            .get("iss")
            .and_then(Value::as_str)
            .ok_or_else(invalid)?;
        if !expected.contains(issuer) {
            return Err(invalid());
        }
    }
    if validation.validate_aud {
        let audiences: HashSet<&str> = match object.get("aud") {
            None => HashSet::new(),
            Some(Value::String(audience)) => HashSet::from([audience.as_str()]),
            Some(Value::Array(values)) => values
                .iter()
                .map(|value| value.as_str().ok_or_else(invalid))
                .collect::<Result<_, _>>()?,
            Some(_) => return Err(invalid()),
        };
        match &validation.aud {
            Some(expected) => {
                if !audiences
                    .iter()
                    .any(|audience| expected.contains(*audience))
                {
                    return Err(invalid());
                }
            }
            None => {
                if !audiences.is_empty() {
                    return Err(invalid());
                }
            }
        }
    }
    Ok(())
}

fn decode_member(object: &Map<String, Value>, name: &str) -> Result<Vec<u8>, AuthError> {
    let value = object
        .get(name)
        .and_then(Value::as_str)
        .ok_or_else(invalid)?;
    URL_SAFE_NO_PAD.decode(value).map_err(|_| invalid())
}

fn pem_body(pem: &[u8], label: &str) -> Result<Vec<u8>, AuthError> {
    use base64::engine::general_purpose::STANDARD;
    let text = std::str::from_utf8(pem).map_err(|_| invalid())?.trim();
    let begin = format!("-----BEGIN {label}-----");
    let end = format!("-----END {label}-----");
    let body = text
        .strip_prefix(&begin)
        .and_then(|rest| rest.trim_end().strip_suffix(&end))
        .ok_or_else(invalid)?;
    let compact: String = body.chars().filter(|c| !c.is_whitespace()).collect();
    STANDARD.decode(compact).map_err(|_| invalid())
}

#[cfg(test)]
#[path = "ml_dsa_tests.rs"]
mod tests;
