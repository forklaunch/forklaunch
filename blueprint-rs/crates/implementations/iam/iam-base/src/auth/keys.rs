//! ES384 JWT signing keys (contract section 5): P-384 keys generated and used
//! in AWS-LC, PKCS#8 private keys field-encrypted at rest, persisted so `kid`
//! survives restarts, rotated manually with the previous key published for 15
//! minutes.
use super::{store::Store, tokens};
use aws_lc_rs::{
    rand::SystemRandom,
    signature::{ECDSA_P384_SHA384_FIXED_SIGNING, EcdsaKeyPair, KeyPair},
};
use forklaunch_core::domain::{BlueprintError, BlueprintResult};
use serde_json::{Value, json};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

/// How long a key stays published after rotation: every token it signed
/// expires within 15 minutes.
pub const RETIRED_KEY_GRACE_SECONDS: i64 = 15 * 60;
/// Other instances pick up a rotation within this time.
const RELOAD_AFTER: Duration = Duration::from_secs(60);

fn key_error() -> BlueprintError {
    BlueprintError::new("iam_signing_key_error", "Signing key operation failed")
}

struct Current {
    kid: String,
    pair: EcdsaKeyPair,
}

struct State {
    current: Arc<Current>,
    jwks: Vec<Value>,
    loaded: Instant,
}

pub struct KeyRing {
    state: RwLock<State>,
}

/// A fresh P-384 key: (kid, PKCS#8 DER, public JWK).
pub fn generate() -> BlueprintResult<(String, Vec<u8>, Value)> {
    let rng = SystemRandom::new();
    let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P384_SHA384_FIXED_SIGNING, &rng)
        .map_err(|_| key_error())?;
    let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P384_SHA384_FIXED_SIGNING, pkcs8.as_ref())
        .map_err(|_| key_error())?;
    let kid = tokens::uuid();
    let jwk = public_jwk(&kid, &pair)?;
    Ok((kid, pkcs8.as_ref().to_vec(), jwk))
}

fn public_jwk(kid: &str, pair: &EcdsaKeyPair) -> BlueprintResult<Value> {
    // Uncompressed SEC1 point: 0x04 || X || Y, 48 bytes each on P-384.
    let point = pair.public_key().as_ref();
    if point.len() != 97 || point[0] != 4 {
        return Err(key_error());
    }
    Ok(json!({
        "kty": "EC",
        "crv": "P-384",
        "x": tokens::b64url(&point[1..49]),
        "y": tokens::b64url(&point[49..97]),
        "alg": "ES384",
        "kid": kid,
    }))
}

impl KeyRing {
    pub async fn load(store: &Store) -> BlueprintResult<Self> {
        let state = Self::read(store).await?;
        Ok(Self {
            state: RwLock::new(state),
        })
    }

    async fn read(store: &Store) -> BlueprintResult<State> {
        let (kid, pkcs8, jwks) = store.signing_keys().await?;
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P384_SHA384_FIXED_SIGNING, &pkcs8)
            .map_err(|_| key_error())?;
        Ok(State {
            current: Arc::new(Current { kid, pair }),
            jwks,
            loaded: Instant::now(),
        })
    }

    async fn refresh_if_stale(&self, store: &Store) {
        let stale = self
            .state
            .read()
            .map_or(true, |state| state.loaded.elapsed() > RELOAD_AFTER);
        if stale
            && let Ok(state) = Self::read(store).await
            && let Ok(mut guard) = self.state.write()
        {
            *guard = state;
        }
    }

    /// Mints a new current key and retires the previous one (published for
    /// [`RETIRED_KEY_GRACE_SECONDS`]). Returns the new kid.
    pub async fn rotate(&self, store: &Store) -> BlueprintResult<String> {
        let kid = store.rotate_signing_key().await?;
        let state = Self::read(store).await?;
        *self.state.write().map_err(|_| key_error())? = state;
        Ok(kid)
    }

    /// The published keys, current first.
    pub async fn jwks(&self, store: &Store) -> Vec<Value> {
        self.refresh_if_stale(store).await;
        match self.state.read() {
            Ok(state) => state.jwks.clone(),
            Err(_) => Vec::new(),
        }
    }

    /// A compact ES384 JWS over `claims` with header `{"alg","kid"}`.
    pub async fn sign(&self, store: &Store, claims: &Value) -> BlueprintResult<String> {
        self.refresh_if_stale(store).await;
        let current = self
            .state
            .read()
            .map(|state| Arc::clone(&state.current))
            .map_err(|_| key_error())?;
        let header = json!({"alg": "ES384", "kid": current.kid});
        let input = tokens::signing_input(&header, claims);
        let signature = current
            .pair
            .sign(&SystemRandom::new(), input.as_bytes())
            .map_err(|_| key_error())?;
        Ok(format!("{input}.{}", tokens::b64url(signature.as_ref())))
    }
}
