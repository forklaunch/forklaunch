//! Better Auth wire-compatible authentication for generated IAM services.
//!
//! The normative contract is `plan/IAM-BASE-FIPS-AUTH.md`; the black-box
//! conformance suite is `framework-rs/parity/iam-auth-conformance/`. This
//! module serves Better Auth 1.7.29's HTTP API (as `iam-better-auth`
//! configures it) under the auth base path, `/api/auth` by default: the same
//! URLs, JSON, error codes, cookie names and HMAC cookie format, so frontends,
//! the generated SDKs and cookies issued by Better Auth keep working.
//!
//! Every cryptographic operation runs in AWS-LC, the FIPS 140-3 validated
//! module when the crate is built with `fips`: PBKDF2 passwords, HMAC-SHA-256
//! cookies and verification tokens, ES384 JWTs, AES-256-GCM at rest (through
//! the framework field encryptor), SHA-256, the CSPRNG, and RS256/ES256
//! verification of Google ID tokens. Better Auth scrypt and Argon2id hashes
//! are verified outside the module, once per user, then replaced (section 7).
//!
//! Portions of the protocol handling are ported from Better Auth
//! (<https://github.com/better-auth/better-auth>, MIT License, Copyright (c)
//! 2024 Bereket Engida) and from the retired `ForkLaunch` native Rust port
//! (`iam-better-auth`, removed 2026-10-19).

mod access;
mod cookies;
mod email;
mod google;
mod handlers;
#[cfg(feature = "conformance-hooks")]
mod hooks;
mod keys;
mod rate;
mod store;
mod tokens;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod unified_tests;

pub use cookies::{cookie_value, encode_uri_component, sign_cookie_value, verify_cookie_value};

use forklaunch_core::{
    domain::{BlueprintError, BlueprintResult},
    http::{email_client::EmailClient, instance_gateway::InstanceGatewayClient},
    persistence::{TenantContext, encryption::FieldEncryptor},
};
use sqlx::PgPool;
use std::sync::Arc;

/// The auth service policy namespace: the `tenant_id` of every auth row and
/// the field-encryption context, as `iam-better-auth` uses it.
pub const AUTH_TENANT: &str = crate::directory::postgres::AUTH_NAMESPACE;
/// Better Auth's development secret, used only outside production when no
/// secret is configured (Better Auth does the same).
const DEFAULT_DEV_SECRET: &str = "better-auth-secret-12345678901234567890";

/// Google sign-in settings (`GOOGLE_CLIENT_ID`, `GOOGLE_CLIENT_SECRET`).
#[derive(Clone)]
pub struct GoogleConfig {
    pub client_id: String,
    pub client_secret: String,
}

/// Trusted startup configuration for the auth routes. Holds the secret, so it
/// implements neither `Debug` nor `Display`.
#[derive(Clone)]
pub struct AuthConfig {
    /// Origin of the service base URL, the JWT issuer and audience.
    pub issuer: String,
    /// Auth base path, `/api/auth` by default.
    pub base_path: String,
    /// The HMAC key for cookies and verification tokens.
    pub secret: String,
    /// `CORS_ORIGINS` plus the base URL's origin.
    pub trusted_origins: Vec<String>,
    /// Whether production rules apply (rate limits, secret length).
    pub production: bool,
    pub google: Option<GoogleConfig>,
    /// The managed email gateway, when `PLATFORM_GATEWAY_URL`, `INSTANCE_ID`
    /// and `INSTANCE_HMAC_KEY` are all set.
    pub email: Option<EmailClient>,
    /// `IAM_CONFORMANCE_HOOKS_TOKEN` (only read with `conformance-hooks`).
    pub hooks_token: Option<String>,
    /// Further public JWKs to publish after the auth keys, such as the legacy
    /// `SESSION_JWT_*` session signer's key.
    pub extra_jwks: Vec<serde_json::Value>,
}

fn env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

fn config_error(message: &str) -> BlueprintError {
    BlueprintError::new("iam_auth_config_invalid", message)
}

/// Whether `NODE_ENV` or `ENV` says production.
#[must_use]
pub fn is_production() -> bool {
    ["NODE_ENV", "ENV"]
        .iter()
        .any(|name| env(name).is_some_and(|value| value.eq_ignore_ascii_case("production")))
}

impl AuthConfig {
    /// Reads the contract's variables (section 2): `BETTER_AUTH_URL` (else
    /// `PROTOCOL://HOST:PORT`), `BETTER_AUTH_BASE_PATH`, `BETTER_AUTH_SECRET`
    /// or `AUTH_SECRET`, `CORS_ORIGINS`, `GOOGLE_CLIENT_ID`/`SECRET` and the
    /// email gateway variables.
    ///
    /// # Errors
    /// Rejects a malformed base URL, a missing or short secret in production,
    /// incomplete Google settings, invalid gateway settings, and (with
    /// `conformance-hooks`) a hooks token in production.
    pub fn from_env() -> BlueprintResult<Self> {
        let production = is_production();
        let base_url = env("BETTER_AUTH_URL").unwrap_or_else(|| {
            let protocol = env("PROTOCOL").unwrap_or_else(|| "http".to_owned());
            let host = env("HOST").unwrap_or_else(|| "localhost".to_owned());
            let host = if host == "0.0.0.0" {
                "localhost".to_owned()
            } else {
                host
            };
            let port = env("PORT").unwrap_or_else(|| "8000".to_owned());
            format!("{protocol}://{host}:{port}")
        });
        let parsed = url::Url::parse(&base_url)
            .map_err(|_| config_error("BETTER_AUTH_URL must be an absolute URL"))?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(config_error("BETTER_AUTH_URL must be http or https"));
        }
        let issuer = parsed.origin().ascii_serialization();
        let url_path = parsed.path().trim_end_matches('/');
        let base_path = if url_path.is_empty() {
            env("BETTER_AUTH_BASE_PATH").unwrap_or_else(|| "/api/auth".to_owned())
        } else {
            url_path.to_owned()
        };
        let base_path = format!("/{}", base_path.trim_matches('/'));
        let secret = match env("BETTER_AUTH_SECRET").or_else(|| env("AUTH_SECRET")) {
            Some(secret) => secret,
            None if production => {
                return Err(config_error(
                    "BETTER_AUTH_SECRET (or AUTH_SECRET) is required in production",
                ));
            }
            None => DEFAULT_DEV_SECRET.to_owned(),
        };
        if production && secret.chars().count() < 32 {
            return Err(config_error(
                "BETTER_AUTH_SECRET must be at least 32 characters in production",
            ));
        }
        let mut trusted_origins: Vec<String> = env("CORS_ORIGINS")
            .map(|value| {
                value
                    .split(',')
                    .map(|origin| origin.trim().trim_end_matches('/').to_owned())
                    .filter(|origin| !origin.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        if !trusted_origins.contains(&issuer) {
            trusted_origins.push(issuer.clone());
        }
        let google = match (env("GOOGLE_CLIENT_ID"), env("GOOGLE_CLIENT_SECRET")) {
            (Some(client_id), Some(client_secret)) => Some(GoogleConfig {
                client_id,
                client_secret,
            }),
            _ => None,
        };
        let email = if env("PLATFORM_GATEWAY_URL").is_some()
            && env("INSTANCE_ID").is_some()
            && env("INSTANCE_HMAC_KEY").is_some()
        {
            Some(EmailClient::new(InstanceGatewayClient::from_env()?))
        } else {
            None
        };
        let hooks_token = hooks_token(production)?;
        Ok(Self {
            issuer,
            base_path,
            secret,
            trusted_origins,
            production,
            google,
            email,
            hooks_token,
            extra_jwks: Vec::new(),
        })
    }

    /// `{origin}{basePath}`, Better Auth's `ctx.context.baseURL`.
    #[must_use]
    pub fn auth_base_url(&self) -> String {
        format!("{}{}", self.issuer, self.base_path)
    }

    fn secure(&self) -> bool {
        self.issuer.starts_with("https://")
    }
}

#[cfg(feature = "conformance-hooks")]
fn hooks_token(production: bool) -> BlueprintResult<Option<String>> {
    let token = env("IAM_CONFORMANCE_HOOKS_TOKEN");
    if token.is_some() && production {
        return Err(config_error(
            "IAM_CONFORMANCE_HOOKS_TOKEN must not be set in production",
        ));
    }
    Ok(token)
}

#[cfg(not(feature = "conformance-hooks"))]
#[allow(clippy::unnecessary_wraps)]
fn hooks_token(_production: bool) -> BlueprintResult<Option<String>> {
    Ok(None)
}

/// The auth service: configuration, storage and the signing key ring.
pub struct Auth {
    config: AuthConfig,
    store: store::Store,
    keys: keys::KeyRing,
    rate: rate::RateLimiter,
    google: google::GoogleClient,
}

impl Auth {
    /// Loads (or mints) the ES384 signing key and binds storage to
    /// [`AUTH_TENANT`].
    ///
    /// # Errors
    /// Returns storage or key errors.
    pub async fn new(
        pool: PgPool,
        encryptor: Arc<FieldEncryptor>,
        config: AuthConfig,
    ) -> BlueprintResult<Arc<Self>> {
        let store = store::Store::new(
            pool,
            TenantContext::new(AUTH_TENANT).map_err(store::db_error)?,
            encryptor,
        );
        let keys = keys::KeyRing::load(&store).await?;
        Ok(Arc::new(Self {
            google: google::GoogleClient::new(config.google.clone())?,
            rate: rate::RateLimiter::new(config.production),
            config,
            store,
            keys,
        }))
    }

    /// Makes the directory tenant's users and organizations the auth users
    /// and organizations, once (contract section 10.1): directory
    /// organizations become auth organizations, directory and login users
    /// become auth users (login passwords keep working), and each directory
    /// user's organization and roles become a `member` row. Afterwards the
    /// directory API reads and writes the same rows as `/api/auth`. Returns the
    /// report on the call that adopted, `None` when it was done before.
    ///
    /// # Errors
    /// Refuses a second directory tenant on the same database, undecryptable
    /// directory records and storage failures; nothing is written on error.
    pub async fn adopt_directory(
        &self,
        tenant: &TenantContext,
    ) -> BlueprintResult<Option<crate::directory::postgres::AdoptionReport>> {
        crate::directory::postgres::PostgresDirectoryStore::adopt_into_auth(
            self.store.pool(),
            tenant,
            self.store.encryptor(),
        )
        .await
    }

    /// The auth base path to mount [`Auth::router`] at.
    #[must_use]
    pub fn base_path(&self) -> &str {
        &self.config.base_path
    }

    /// Every auth route, to nest at [`Auth::base_path`].
    pub fn router(self: &Arc<Self>) -> axum::Router {
        handlers::router(Arc::clone(self))
    }

    /// Mounts the auth routes on a generated service's router as an internal
    /// (non-contract) API under the base path.
    pub fn mount(
        self: &Arc<Self>,
        router: forklaunch_axum::ForkLaunchRouter,
    ) -> forklaunch_axum::ForkLaunchRouter {
        router.nest_internal(self.config.base_path.clone(), self.router())
    }
}
