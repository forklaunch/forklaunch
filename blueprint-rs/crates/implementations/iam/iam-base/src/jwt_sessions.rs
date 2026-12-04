//! Explicitly signed session tokens: ML-DSA-65 (post-quantum, FIPS 204, JOSE
//! per RFC 9964), `EdDSA` (Ed25519) or RS256, chosen by the configured key.
//! ML-DSA-65 tokens are about 5 KB: they travel as bearer tokens (8 KB limit),
//! never in cookies. Stored token digests remain authoritative for IAM session
//! validation, revocation, expiry and disabled-user checks.
use forklaunch_core::domain::BlueprintError;
use forklaunch_core::domain::BlueprintResult;
use forklaunch_iam_interface::User;
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use serde::Serialize;

/// Server-owned signing configuration; deliberately does not implement Debug.
/// [`Self::jwks`] derives the public JWK set that `IamHttp` serves at
/// `/api/auth/jwks`, the URL other services' `JWKS_PUBLIC_KEY_URL` points at.
/// The private key is never exported by this type. Existing stored sessions are
/// not implicitly revoked when the configuration changes.
///
/// The name predates Ed25519 and ML-DSA support and is kept for
/// compatibility: the issuer signs ML-DSA-65 when given an ML-DSA-65 key,
/// `EdDSA` when given an Ed25519 key and RS256 when given an RSA key.
pub struct RsaJwtSessionIssuer {
    signer: Signer,
    jwks: serde_json::Value,
    key_id: String,
    issuer: String,
    audience: String,
}

enum Signer {
    Classical {
        key: EncodingKey,
        algorithm: Algorithm,
    },
    MlDsa65(ml_dsa::SigningKey),
}

/// Bearer limit for session tokens: an ML-DSA-65 signature alone is 4.4 KB
/// encoded, so the framework-wide 8 KB bearer limit applies.
pub(crate) const MAX_SESSION_TOKEN_LEN: usize = 8192;

#[derive(Serialize)]
struct Claims<'a> {
    sub: &'a str,
    tenant_id: &'a str,
    roles: &'a [String],
    permissions: &'a [String],
    iss: &'a str,
    aud: &'a str,
    iat: u64,
    exp: u64,
    jti: String,
}

fn invalid() -> BlueprintError {
    BlueprintError::new(
        "iam_jwt_configuration_invalid",
        "Invalid IAM JWT signing configuration",
    )
}

impl RsaJwtSessionIssuer {
    /// Configures signing with explicit key ID, issuer and audience. An
    /// ML-DSA-65 PKCS#8 key signs ML-DSA-65; an Ed25519 PKCS#8 key signs `EdDSA`;
    /// an RSA PKCS#8/PKCS#1 key signs RS256. A local
    /// signing probe validates the key before accepting the configuration.
    ///
    /// # Errors
    /// Rejects malformed/unsupported keys, oversized/empty metadata and control
    /// characters. All errors exclude private key material and parser details.
    pub fn new(
        private_key_pem: &[u8],
        key_id: impl Into<String>,
        issuer: impl Into<String>,
        audience: impl Into<String>,
    ) -> BlueprintResult<Self> {
        let key_id = key_id.into();
        let issuer = issuer.into();
        let audience = audience.into();
        if private_key_pem.len() > 64 * 1024
            || [&key_id, &issuer, &audience].iter().any(|value| {
                value.trim().is_empty() || value.len() > 1024 || value.chars().any(char::is_control)
            })
        {
            return Err(invalid());
        }
        let (signer, jwk) = if let Some(key) = ml_dsa::SigningKey::from_pkcs8_pem(private_key_pem) {
            let jwk = key.public_jwk(&key_id);
            (Signer::MlDsa65(key), jwk)
        } else {
            let (key, algorithm, alg_name) = match EncodingKey::from_ed_pem(private_key_pem) {
                Ok(key) => (key, Algorithm::EdDSA, "EdDSA"),
                Err(_) => (
                    EncodingKey::from_rsa_pem(private_key_pem).map_err(|_| invalid())?,
                    Algorithm::RS256,
                    "RS256",
                ),
            };
            let mut jwk = serde_json::to_value(
                jsonwebtoken::jwk::Jwk::from_encoding_key(&key, algorithm)
                    .map_err(|_| invalid())?,
            )
            .map_err(|_| invalid())?;
            let public = jwk.as_object_mut().ok_or_else(invalid)?;
            public.insert("kid".into(), key_id.clone().into());
            public.insert("use".into(), "sig".into());
            public.insert("alg".into(), alg_name.into());
            (Signer::Classical { key, algorithm }, jwk)
        };
        let value = Self {
            signer,
            jwks: serde_json::json!({ "keys": [jwk] }),
            key_id,
            issuer,
            audience,
        };
        value.issue(
            &User::new("configuration-probe", "unused"),
            "configuration-probe",
            &[],
            0,
            1,
        )?;
        Ok(value)
    }

    /// The public JWK set (`{"keys":[...]}`) for this signing key: ML-DSA-65
    /// `pub` (`kty: AKP`, `alg: ML-DSA-65`), Ed25519 `x` (`kty: OKP`,
    /// `alg: EdDSA`) or RSA `n`/`e` (`alg: RS256`), plus `kid`
    /// and `use: sig`. Never contains private material.
    #[must_use]
    pub fn jwks(&self) -> &serde_json::Value {
        &self.jwks
    }

    /// Reads an optional, complete signing configuration from process variables.
    /// No variables selects opaque sessions. Partial configuration is an error.
    /// `SESSION_JWT_PRIVATE_KEY_PEM` holds an ML-DSA-65 PKCS#8 PEM (ML-DSA-65),
    /// an Ed25519 PKCS#8 PEM (`EdDSA`) or an RSA PKCS#8/PKCS#1 PEM (RS256),
    /// either verbatim
    /// (multi-line) or base64-encoded on one line, the form `forklaunch init
    /// module iam-base` writes to `.env` so it survives dotenv and Compose.
    ///
    /// # Errors
    /// Rejects non-Unicode/partial settings or invalid signing configuration.
    pub fn from_env() -> BlueprintResult<Option<Self>> {
        let names = [
            "SESSION_JWT_PRIVATE_KEY_PEM",
            "SESSION_JWT_KEY_ID",
            "SESSION_JWT_ISSUER",
            "SESSION_JWT_AUDIENCE",
        ];
        let values = names.map(|name| match std::env::var(name) {
            Ok(value) => Ok(Some(value)),
            Err(std::env::VarError::NotPresent) => Ok(None),
            Err(std::env::VarError::NotUnicode(_)) => Err(invalid()),
        });
        let [key, key_id, issuer, audience] = values;
        match (key?, key_id?, issuer?, audience?) {
            (None, None, None, None) => Ok(None),
            (Some(key), Some(key_id), Some(issuer), Some(audience)) => {
                Self::new(&decode_pem(&key)?, key_id, issuer, audience).map(Some)
            }
            _ => Err(invalid()),
        }
    }

    #[cfg(test)]
    pub(crate) fn key_id(&self) -> &str {
        &self.key_id
    }

    pub(crate) fn issue(
        &self,
        user: &User,
        tenant_id: &str,
        permissions: &[String],
        issued_at: u64,
        expires_at: u64,
    ) -> BlueprintResult<String> {
        if user.id.is_empty() || tenant_id.is_empty() || expires_at <= issued_at || user.disabled {
            return Err(invalid());
        }
        let claims = Claims {
            sub: &user.id,
            tenant_id,
            roles: &user.roles,
            permissions,
            iss: &self.issuer,
            aud: &self.audience,
            iat: issued_at,
            exp: expires_at,
            jti: uuid::Uuid::new_v4().to_string(),
        };
        let token = match &self.signer {
            Signer::Classical { key, algorithm } => {
                let mut header = Header::new(*algorithm);
                header.kid = Some(self.key_id.clone());
                jsonwebtoken::encode(&header, &claims, key).map_err(|_| invalid())?
            }
            Signer::MlDsa65(key) => key.sign(&self.key_id, &claims).ok_or_else(invalid)?,
        };
        if token.len() > MAX_SESSION_TOKEN_LEN {
            return Err(invalid());
        }
        Ok(token)
    }
}

/// ML-DSA-65 signing, self-contained on aws-lc-rs so this crate builds against
/// framework releases that predate ML-DSA. The JOSE form follows RFC 9964:
/// `alg: "ML-DSA-65"`, public JWK `kty: "AKP"` with `pub`, pure ML-DSA with an
/// empty context. Services verify these with
/// `forklaunch_core::auth::jwt::verify_key_set` / `RemoteJwks`.
mod ml_dsa {
    use aws_lc_rs::signature::{KeyPair, ML_DSA_65_SIGNING, PqdsaKeyPair};
    use base64::Engine;
    use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
    use serde::Serialize;

    pub(super) struct SigningKey(PqdsaKeyPair);

    impl SigningKey {
        /// A `-----BEGIN PRIVATE KEY-----` PEM holding an ML-DSA-65 key (seed,
        /// expanded or both PKCS#8 forms); `None` for any other key.
        pub(super) fn from_pkcs8_pem(pem: &[u8]) -> Option<Self> {
            let text = std::str::from_utf8(pem).ok()?.trim();
            let body = text
                .strip_prefix("-----BEGIN PRIVATE KEY-----")?
                .trim_end()
                .strip_suffix("-----END PRIVATE KEY-----")?;
            let compact: String = body.chars().filter(|c| !c.is_whitespace()).collect();
            let der = STANDARD.decode(compact).ok()?;
            PqdsaKeyPair::from_pkcs8(&ML_DSA_65_SIGNING, &der)
                .ok()
                .map(Self)
        }

        pub(super) fn public_jwk(&self, key_id: &str) -> serde_json::Value {
            serde_json::json!({
                "kty": "AKP",
                "alg": "ML-DSA-65",
                "pub": URL_SAFE_NO_PAD.encode(self.0.public_key().as_ref()),
                "kid": key_id,
                "use": "sig",
            })
        }

        pub(super) fn sign<T: Serialize>(&self, key_id: &str, claims: &T) -> Option<String> {
            let header = serde_json::json!({"alg": "ML-DSA-65", "typ": "JWT", "kid": key_id});
            let signing_input = format!(
                "{}.{}",
                URL_SAFE_NO_PAD.encode(serde_json::to_vec(&header).ok()?),
                URL_SAFE_NO_PAD.encode(serde_json::to_vec(claims).ok()?)
            );
            let mut signature = vec![0_u8; ML_DSA_65_SIGNING.signature_len()];
            let written = self.0.sign(signing_input.as_bytes(), &mut signature).ok()?;
            signature.truncate(written);
            Some(format!(
                "{signing_input}.{}",
                URL_SAFE_NO_PAD.encode(signature)
            ))
        }
    }
}

/// A PEM given verbatim, or base64 (standard or URL-safe, padded or not) of one.
fn decode_pem(value: &str) -> BlueprintResult<Vec<u8>> {
    use base64::Engine;
    let trimmed = value.trim();
    if trimmed.starts_with("-----BEGIN") {
        return Ok(trimmed.as_bytes().to_vec());
    }
    let compact: String = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
    let engines = [
        base64::engine::general_purpose::STANDARD,
        base64::engine::general_purpose::STANDARD_NO_PAD,
        base64::engine::general_purpose::URL_SAFE,
        base64::engine::general_purpose::URL_SAFE_NO_PAD,
    ];
    engines
        .iter()
        .find_map(|engine| engine.decode(&compact).ok())
        .filter(|pem| pem.starts_with(b"-----BEGIN"))
        .ok_or_else(invalid)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use jsonwebtoken::{DecodingKey, Validation};
    use serde_json::Value;
    // Copied test-only RSA key, never used by production authentication.
    const PRIVATE_KEY: &[u8] = include_bytes!("jwt_sessions/test-key.pem");
    const MODULUS: &str = "kPszNF2ghKj80PvXDNA8pzL2TNEoJKp5g5eIbpPmjHJvyaItOcQOhKcvg5SkW7WVePRqGKIslE-NOg4qMS35oos1g5V9rOnsEunTRciygsCQkaL5WVBNerFLpuUBGypUOYd2W6TpKIsdENXBYO-SDckAYxEZUEdjZshi_AsgWQbfki7axKB67DgTonA0utX3JpG4h9PDVgj6erihubsUdM40Wuslh_j92H1Y3uGQBcvAnwlgvfd_t6WULNeeLAtng-ewemnqEbGSmuZiLPNU2TO9fnwa0C0Cm802BRyYdqDlw3JmLatuqLiO4Ft6PxQDSwlZa1uqy8Y0E3QHhGLp3Q";

    pub(crate) fn issuer() -> RsaJwtSessionIssuer {
        RsaJwtSessionIssuer::new(
            PRIVATE_KEY,
            "fixture-key",
            "https://issuer.fixture",
            "fixture-api",
        )
        .unwrap()
    }

    pub(crate) fn verify(token: &str) -> Value {
        let mut validation = Validation::new(Algorithm::RS256);
        validation.set_issuer(&["https://issuer.fixture"]);
        validation.set_audience(&["fixture-api"]);
        validation.leeway = 0;
        jsonwebtoken::decode::<Value>(
            token,
            &DecodingKey::from_rsa_components(MODULUS, "AQAB").unwrap(),
            &validation,
        )
        .unwrap()
        .claims
    }

    #[test]
    fn signed_sessions_bind_claims_and_have_unique_ids() {
        let issuer = issuer();
        let user = User::new("user-1", "private@example.test").with_role("member");
        let now = u64::try_from(chrono::Utc::now().timestamp()).unwrap();
        let permissions = vec!["users:read".to_owned()];
        let first = issuer
            .issue(&user, "tenant-a", &permissions, now, now + 3600)
            .unwrap();
        let second = issuer
            .issue(&user, "tenant-a", &permissions, now, now + 3600)
            .unwrap();
        assert_ne!(first, second);
        assert!(first.len() <= 4096);
        let header = jsonwebtoken::decode_header(&first).unwrap();
        assert_eq!(header.alg, Algorithm::RS256);
        assert_eq!(header.kid.as_deref(), Some("fixture-key"));
        let claims = verify(&first);
        assert_eq!(claims["sub"], "user-1");
        assert_eq!(claims["tenant_id"], "tenant-a");
        assert_eq!(claims["roles"], serde_json::json!(["member"]));
        assert_eq!(claims["permissions"], serde_json::json!(["users:read"]));
        assert_eq!(claims["iat"], now);
        assert_eq!(claims["exp"], now + 3600);
        assert!(uuid::Uuid::parse_str(claims["jti"].as_str().unwrap()).is_ok());
        assert!(!claims.to_string().contains("private@example.test"));
    }

    #[test]
    fn jwks_publishes_only_the_public_key_and_base64_pem_is_accepted() {
        use base64::Engine;
        let issuer = issuer();
        assert_eq!(issuer.key_id(), "fixture-key");
        let keys = issuer.jwks()["keys"].as_array().unwrap();
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0]["kty"], "RSA");
        assert_eq!(keys[0]["n"], MODULUS);
        assert_eq!(keys[0]["e"], "AQAB");
        assert_eq!(keys[0]["kid"], "fixture-key");
        assert_eq!(keys[0]["alg"], "RS256");
        assert_eq!(keys[0]["use"], "sig");
        assert!(keys[0].get("d").is_none() && keys[0].get("p").is_none());
        let encoded = base64::engine::general_purpose::STANDARD.encode(PRIVATE_KEY);
        assert_eq!(decode_pem(&encoded).unwrap(), PRIVATE_KEY);
        assert_eq!(
            decode_pem(std::str::from_utf8(PRIVATE_KEY).unwrap()).unwrap(),
            std::str::from_utf8(PRIVATE_KEY).unwrap().trim().as_bytes()
        );
        let not_pem = base64::engine::general_purpose::STANDARD.encode(b"PRIVATE-SENTINEL");
        assert!(decode_pem(&not_pem).is_err());
        assert!(decode_pem("PRIVATE-SENTINEL").is_err());
    }

    #[test]
    fn invalid_keys_metadata_disabled_users_and_oversized_claims_fail_safely() {
        assert!(RsaJwtSessionIssuer::new(PRIVATE_KEY, "", "issuer", "audience").is_err());
        assert!(RsaJwtSessionIssuer::new(PRIVATE_KEY, "key", "issuer\n", "audience").is_err());
        let error = RsaJwtSessionIssuer::new(b"PRIVATE-SENTINEL", "key", "issuer", "audience")
            .err()
            .unwrap();
        assert!(!error.to_string().contains("PRIVATE-SENTINEL"));
        let issuer = issuer();
        let mut user = User::new("user", "unused");
        assert!(issuer.issue(&user, "tenant", &[], 1, 1).is_err());
        user.disabled = true;
        assert!(issuer.issue(&user, "tenant", &[], 1, 2).is_err());
        user.disabled = false;
        user.roles.push("x".repeat(6000));
        assert!(issuer.issue(&user, "tenant", &[], 1, 2).is_err());
    }

    /// A fresh Ed25519 key per run, PKCS#8 v1 PEM (the form `openssl genpkey
    /// -algorithm ed25519` and the platform's ed25519-private-pem generator
    /// write): the RFC 8410 prefix plus 32 random seed bytes. No key material
    /// is committed.
    fn ed25519_private_key() -> Vec<u8> {
        use base64::Engine;
        let mut der = vec![
            0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22,
            0x04, 0x20,
        ];
        der.extend_from_slice(uuid::Uuid::new_v4().as_bytes());
        der.extend_from_slice(uuid::Uuid::new_v4().as_bytes());
        format!(
            "-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n",
            base64::engine::general_purpose::STANDARD.encode(der)
        )
        .into_bytes()
    }

    #[test]
    fn ed25519_keys_sign_eddsa_and_the_jwks_verifies_them() {
        let issuer = RsaJwtSessionIssuer::new(
            &ed25519_private_key(),
            "ed-key",
            "https://issuer.fixture",
            "fixture-api",
        )
        .unwrap();
        let keys = issuer.jwks()["keys"].as_array().unwrap();
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0]["kty"], "OKP");
        assert_eq!(keys[0]["crv"], "Ed25519");
        assert_eq!(keys[0]["alg"], "EdDSA");
        assert_eq!(keys[0]["kid"], "ed-key");
        assert!(keys[0].get("d").is_none());
        let now = u64::try_from(chrono::Utc::now().timestamp()).unwrap();
        let token = issuer
            .issue(
                &User::new("user-1", "unused"),
                "tenant-a",
                &[],
                now,
                now + 60,
            )
            .unwrap();
        assert_eq!(
            jsonwebtoken::decode_header(&token).unwrap().alg,
            Algorithm::EdDSA
        );
        // Verified the way services verify: the published JWK, EdDSA pinned.
        let jwk: jsonwebtoken::jwk::Jwk = serde_json::from_value(keys[0].clone()).unwrap();
        let mut validation = Validation::new(Algorithm::EdDSA);
        validation.set_issuer(&["https://issuer.fixture"]);
        validation.set_audience(&["fixture-api"]);
        let claims = jsonwebtoken::decode::<Value>(
            &token,
            &DecodingKey::from_jwk(&jwk).unwrap(),
            &validation,
        )
        .unwrap()
        .claims;
        assert_eq!(claims["sub"], "user-1");
        // An RSA-only verifier refuses it.
        assert!(
            jsonwebtoken::decode::<Value>(
                &token,
                &DecodingKey::from_jwk(&jwk).unwrap(),
                &Validation::new(Algorithm::RS256),
            )
            .is_err()
        );
    }

    /// A fresh ML-DSA-65 key per run as a PKCS#8 PEM (what `forklaunch init`
    /// and the platform's ml-dsa-65-private-pem generator write).
    fn ml_dsa_private_key() -> Vec<u8> {
        use aws_lc_rs::signature::{ML_DSA_65_SIGNING, PqdsaKeyPair};
        use base64::Engine;
        let key = PqdsaKeyPair::generate(&ML_DSA_65_SIGNING).unwrap();
        format!(
            "-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n",
            base64::engine::general_purpose::STANDARD.encode(key.to_pkcs8v1().unwrap().as_ref())
        )
        .into_bytes()
    }

    #[test]
    fn ml_dsa_keys_sign_ml_dsa_65_and_services_verify_them_only_when_allowed() {
        use forklaunch_core::auth::jwt::{PqAlgorithm, SplitKeySet, verify_key_set};
        let issuer = RsaJwtSessionIssuer::new(
            &ml_dsa_private_key(),
            "pq-key",
            "https://issuer.fixture",
            "fixture-api",
        )
        .unwrap();
        let keys = issuer.jwks()["keys"].as_array().unwrap();
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0]["kty"], "AKP");
        assert_eq!(keys[0]["alg"], "ML-DSA-65");
        assert_eq!(keys[0]["kid"], "pq-key");
        assert!(keys[0].get("priv").is_none());
        let now = u64::try_from(chrono::Utc::now().timestamp()).unwrap();
        let token = issuer
            .issue(
                &User::new("user-1", "unused").with_role("member"),
                "tenant-a",
                &["users:read".to_owned()],
                now,
                now + 3600,
            )
            .unwrap();
        // Over a cookie's 4 KB, inside the 8 KB bearer limit.
        assert!(token.len() > 4096 && token.len() <= MAX_SESSION_TOKEN_LEN);
        // Verified the way services verify: the published JWKS.
        let set = SplitKeySet::parse(&serde_json::to_vec(issuer.jwks()).unwrap()).unwrap();
        let mut validation = Validation::new(Algorithm::RS256);
        validation.algorithms = vec![Algorithm::RS256, Algorithm::EdDSA];
        validation.set_issuer(&["https://issuer.fixture"]);
        validation.set_audience(&["fixture-api"]);
        let claims: Value =
            verify_key_set(&token, &set, &validation, &[PqAlgorithm::MlDsa65]).unwrap();
        assert_eq!(claims["sub"], "user-1");
        assert_eq!(claims["tenant_id"], "tenant-a");
        assert_eq!(claims["permissions"], serde_json::json!(["users:read"]));
        // A verifier that has not opted into ML-DSA refuses it.
        assert!(verify_key_set::<Value>(&token, &set, &validation, &[]).is_err());
    }
}
