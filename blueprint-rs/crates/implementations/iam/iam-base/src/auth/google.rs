//! Google sign-in (contract section 9.3): authorization URL with PKCE, code
//! exchange and ID token verification. RS256 (and ES256) signatures are
//! verified with AWS-LC against Google's JWKS. [`verify_with_jwk`] also
//! verifies ES384, the algorithm of iam-base's own tokens.
use super::{GoogleConfig, cookies::encode_uri_component, tokens};
use aws_lc_rs::signature::{
    ECDSA_P256_SHA256_FIXED, ECDSA_P384_SHA384_FIXED, EcdsaVerificationAlgorithm,
    RSA_PKCS1_2048_8192_SHA256, RsaPublicKeyComponents, UnparsedPublicKey,
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use forklaunch_core::domain::{BlueprintError, BlueprintResult};
use serde_json::Value;
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub const AUTHORIZE_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const JWKS_URL: &str = "https://www.googleapis.com/oauth2/v3/certs";
pub const ISSUER: &str = "https://accounts.google.com";
const JWKS_TTL: Duration = Duration::from_secs(3600);

pub struct GoogleClient {
    config: Option<GoogleConfig>,
    http: reqwest::Client,
    jwks: Mutex<Option<(Instant, Vec<Value>)>>,
}

/// Claims read from a verified Google ID token.
pub struct GoogleProfile {
    pub sub: String,
    pub email: String,
    pub email_verified: bool,
    pub name: Option<String>,
    pub given_name: Option<String>,
    pub family_name: Option<String>,
    pub picture: Option<String>,
}

fn google_error(code: &'static str) -> BlueprintError {
    BlueprintError::new(code, "Google sign-in failed")
}

impl GoogleClient {
    pub fn new(config: Option<GoogleConfig>) -> BlueprintResult<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|_| google_error("iam_google_client"))?;
        Ok(Self {
            config,
            http,
            jwks: Mutex::new(None),
        })
    }

    pub fn enabled(&self) -> bool {
        self.config.is_some()
    }

    /// The authorization URL for `state` and the PKCE `verifier`.
    pub fn authorize_url(
        &self,
        redirect_uri: &str,
        state: &str,
        verifier: &str,
        scopes: &[String],
        login_hint: Option<&str>,
    ) -> Option<String> {
        let config = self.config.as_ref()?;
        let mut scope: Vec<String> = vec!["email".into(), "profile".into(), "openid".into()];
        for extra in scopes {
            if !scope.contains(extra) {
                scope.push(extra.clone());
            }
        }
        let mut params = vec![
            ("response_type", "code".to_owned()),
            ("client_id", config.client_id.clone()),
            ("state", state.to_owned()),
            ("scope", scope.join(" ")),
            ("redirect_uri", redirect_uri.to_owned()),
            ("code_challenge_method", "S256".to_owned()),
            ("code_challenge", tokens::pkce_challenge(verifier)),
            ("include_granted_scopes", "true".to_owned()),
        ];
        if let Some(hint) = login_hint {
            params.push(("login_hint", hint.to_owned()));
        }
        let query: Vec<String> = params
            .into_iter()
            .map(|(key, value)| format!("{key}={}", encode_uri_component(&value)))
            .collect();
        Some(format!("{AUTHORIZE_URL}?{}", query.join("&")))
    }

    /// Exchanges `code` and verifies the returned ID token.
    pub async fn exchange(
        &self,
        code: &str,
        verifier: &str,
        redirect_uri: &str,
    ) -> BlueprintResult<(GoogleProfile, Option<String>)> {
        let config = self
            .config
            .as_ref()
            .ok_or_else(|| google_error("iam_google_disabled"))?;
        let response: Value = self
            .http
            .post(TOKEN_URL)
            .form(&[
                ("grant_type", "authorization_code"),
                ("code", code),
                ("code_verifier", verifier),
                ("redirect_uri", redirect_uri),
                ("client_id", config.client_id.as_str()),
                ("client_secret", config.client_secret.as_str()),
            ])
            .send()
            .await
            .map_err(|_| google_error("invalid_code"))?
            .error_for_status()
            .map_err(|_| google_error("invalid_code"))?
            .json()
            .await
            .map_err(|_| google_error("invalid_code"))?;
        let id_token = response
            .get("id_token")
            .and_then(Value::as_str)
            .ok_or_else(|| google_error("invalid_code"))?;
        let scope = response
            .get("scope")
            .and_then(Value::as_str)
            .map(str::to_owned);
        Ok((self.verify_id_token(id_token).await?, scope))
    }

    async fn keys(&self) -> BlueprintResult<Vec<Value>> {
        if let Ok(cache) = self.jwks.lock()
            && let Some((fetched, keys)) = cache.as_ref()
            && fetched.elapsed() < JWKS_TTL
        {
            return Ok(keys.clone());
        }
        let body: Value = self
            .http
            .get(JWKS_URL)
            .send()
            .await
            .map_err(|_| google_error("invalid_token"))?
            .json()
            .await
            .map_err(|_| google_error("invalid_token"))?;
        let keys = body
            .get("keys")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if let Ok(mut cache) = self.jwks.lock() {
            *cache = Some((Instant::now(), keys.clone()));
        }
        Ok(keys)
    }

    /// Verifies signature (RS256/ES256 in AWS-LC), `iss`, `aud` and `exp`.
    pub async fn verify_id_token(&self, token: &str) -> BlueprintResult<GoogleProfile> {
        let config = self
            .config
            .as_ref()
            .ok_or_else(|| google_error("iam_google_disabled"))?;
        let invalid = || google_error("invalid_token");
        let mut parts = token.split('.');
        let (Some(header), Some(payload), Some(signature), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(invalid());
        };
        let header: Value = decode_json(header).ok_or_else(invalid)?;
        let claims: Value = decode_json(payload).ok_or_else(invalid)?;
        let signature = URL_SAFE_NO_PAD.decode(signature).map_err(|_| invalid())?;
        let message = format!("{}.{}", parts_prefix(token).0, parts_prefix(token).1);
        let alg = header.get("alg").and_then(Value::as_str).unwrap_or("");
        let kid = header.get("kid").and_then(Value::as_str);
        let keys = self.keys().await?;
        let verified = keys
            .iter()
            .filter(|key| kid.is_none() || key.get("kid").and_then(Value::as_str) == kid)
            .any(|key| verify_with_jwk(alg, key, message.as_bytes(), &signature));
        if !verified {
            return Err(invalid());
        }
        let issuer = claims.get("iss").and_then(Value::as_str).unwrap_or("");
        if issuer != ISSUER && issuer != "accounts.google.com" {
            return Err(invalid());
        }
        let audience_ok = match claims.get("aud") {
            Some(Value::String(aud)) => aud == &config.client_id,
            Some(Value::Array(auds)) => auds
                .iter()
                .any(|aud| aud.as_str() == Some(&config.client_id)),
            _ => false,
        };
        let exp = claims.get("exp").and_then(Value::as_i64).unwrap_or(0);
        if !audience_ok || exp <= chrono::Utc::now().timestamp() {
            return Err(invalid());
        }
        let text = |name: &str| claims.get(name).and_then(Value::as_str).map(str::to_owned);
        Ok(GoogleProfile {
            sub: text("sub").ok_or_else(invalid)?,
            email: text("email").ok_or_else(invalid)?.to_lowercase(),
            email_verified: match claims.get("email_verified") {
                Some(Value::Bool(verified)) => *verified,
                Some(Value::String(verified)) => verified == "true",
                _ => false,
            },
            name: text("name"),
            given_name: text("given_name"),
            family_name: text("family_name"),
            picture: text("picture"),
        })
    }
}

fn parts_prefix(token: &str) -> (&str, &str) {
    let mut parts = token.split('.');
    (parts.next().unwrap_or(""), parts.next().unwrap_or(""))
}

fn decode_json(part: &str) -> Option<Value> {
    serde_json::from_slice(&URL_SAFE_NO_PAD.decode(part).ok()?).ok()
}

/// Verifies `signature` over `message` with a public JWK, in AWS-LC.
pub fn verify_with_jwk(alg: &str, key: &Value, message: &[u8], signature: &[u8]) -> bool {
    let field = |name: &str| {
        key.get(name)
            .and_then(Value::as_str)
            .and_then(|value| URL_SAFE_NO_PAD.decode(value).ok())
    };
    match (alg, key.get("kty").and_then(Value::as_str)) {
        ("RS256", Some("RSA")) => {
            let (Some(n), Some(e)) = (field("n"), field("e")) else {
                return false;
            };
            RsaPublicKeyComponents { n: &n, e: &e }
                .verify(&RSA_PKCS1_2048_8192_SHA256, message, signature)
                .is_ok()
        }
        (alg @ ("ES256" | "ES384"), Some("EC")) => {
            // The curve must match the algorithm: P-256 for ES256, P-384 for ES384.
            let (curve, size, algorithm): (_, _, &'static EcdsaVerificationAlgorithm) =
                if alg == "ES256" {
                    ("P-256", 32, &ECDSA_P256_SHA256_FIXED)
                } else {
                    ("P-384", 48, &ECDSA_P384_SHA384_FIXED)
                };
            let (Some(x), Some(y)) = (field("x"), field("y")) else {
                return false;
            };
            if key.get("crv").and_then(Value::as_str) != Some(curve)
                || x.len() != size
                || y.len() != size
            {
                return false;
            }
            let mut point = Vec::with_capacity(1 + 2 * size);
            point.push(4);
            point.extend_from_slice(&x);
            point.extend_from_slice(&y);
            UnparsedPublicKey::new(algorithm, point)
                .verify(message, signature)
                .is_ok()
        }
        _ => false,
    }
}
