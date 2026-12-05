//! S3 environment configuration and the official AWS default credential chain.
use std::time::Duration;

use super::{AwsS3ObjectStore, AwsS3Options, aws_sdk_s3};
use crate::S3ObjectStoreConfig;
use aws_sdk_s3::config::{Credentials, Region};
use forklaunch_core::common::{FrameworkError, FrameworkResult};

/// Resolved settings; credentials deliberately have no application Debug output.
pub struct S3Environment {
    pub store: S3ObjectStoreConfig,
    pub options: AwsS3Options,
    endpoint: Option<String>,
    credentials: Option<Credentials>,
    presign_role_arn: Option<String>,
}

/// IAM's ceiling for a role session reached by `AssumeRole`.
const PRESIGN_SESSION: Duration = Duration::from_secs(3600);
/// A link must expire at least this long before the credentials that signed it.
const PRESIGN_CREDENTIAL_MARGIN: Duration = Duration::from_secs(60);

impl S3Environment {
    /// # Errors
    /// Rejects a missing or empty bucket. Construction does not load credentials or connect.
    pub fn from_env() -> FrameworkResult<Self> {
        Self::from_vars(|name| std::env::var(name).ok())
    }

    /// Resolve the same settings from an application-owned configuration source.
    ///
    /// # Errors
    /// Rejects a missing or empty bucket.
    pub fn from_vars(mut get: impl FnMut(&str) -> Option<String>) -> FrameworkResult<Self> {
        let bucket = get("S3_BUCKET")
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| FrameworkError::new("s3_config_invalid", "S3_BUCKET is required"))?;
        let region = get("S3_REGION").filter(|value| !value.is_empty());
        let endpoint = get("S3_URL").filter(|value| !value.is_empty());
        let access = get("S3_ACCESS_KEY_ID").filter(|value| !value.is_empty());
        let secret = get("S3_SECRET_ACCESS_KEY").filter(|value| !value.is_empty());
        // A partial pair falls back to the default chain, as s3ClientConfig does.
        let credentials = access.zip(secret).map(|(access, secret)| {
            Credentials::new(access, secret, None, None, "forklaunch-environment")
        });
        let presign_role_arn = get("S3_PRESIGN_ROLE_ARN")
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty());
        let prefix = get("S3_PREFIX")
            .unwrap_or_default()
            .trim_matches('/')
            .to_owned();
        let defaults = AwsS3Options::default();
        let options = AwsS3Options {
            prefix: if prefix.is_empty() {
                prefix
            } else {
                format!("{prefix}/")
            },
            max_upload_lifetime: seconds(
                get("S3_PRESIGN_MAX_UPLOAD_SECONDS"),
                defaults.max_upload_lifetime,
            ),
            max_download_lifetime: seconds(
                get("S3_PRESIGN_MAX_DOWNLOAD_SECONDS"),
                defaults.max_download_lifetime,
            ),
            ..defaults
        };
        Ok(Self {
            store: S3ObjectStoreConfig { bucket, region },
            options,
            endpoint,
            credentials,
            presign_role_arn,
        })
    }

    /// The role that signs presigned links (`S3_PRESIGN_ROLE_ARN`), when set.
    #[must_use]
    pub fn presign_role_arn(&self) -> Option<&str> {
        self.presign_role_arn.as_deref()
    }

    #[must_use]
    pub fn endpoint(&self) -> Option<&str> {
        self.endpoint.as_deref()
    }

    #[must_use]
    pub const fn static_credentials(&self) -> bool {
        self.credentials.is_some()
    }

    /// Load the official SDK region/credential chain, then construct an injected client.
    /// Construction never creates a bucket.
    ///
    /// # Errors
    /// Rejects invalid adapter options or namespaces.
    pub async fn into_store(self) -> FrameworkResult<AwsS3ObjectStore> {
        let mut loader = aws_config::defaults(aws_config::BehaviorVersion::latest());
        if let Some(region) = &self.store.region {
            loader = loader.region(Region::new(region.clone()));
        }
        if let Some(credentials) = self.credentials {
            loader = loader.credentials_provider(credentials);
        }
        let sdk = loader.load().await;
        let mut config = aws_sdk_s3::config::Builder::from(&sdk);
        // A custom endpoint is MinIO or another S3-compatible store: there is
        // no STS there, so a configured signing role is ignored locally.
        let presign_role = if self.endpoint.is_none() {
            self.presign_role_arn
        } else {
            None
        };
        if let Some(endpoint) = self.endpoint {
            config = config.endpoint_url(endpoint).force_path_style(true);
        }
        let longest_link = self
            .options
            .max_upload_lifetime
            .max(self.options.max_download_lifetime);
        let store = AwsS3ObjectStore::new(
            aws_sdk_s3::Client::from_conf(config.build()),
            self.store,
            self.options,
        )?;
        let Some(role) = presign_role else {
            return Ok(store);
        };
        // Short-lived credentials of the signing role, cached and renewed
        // early enough that every link expires before the session that signed
        // it. Assuming the role uses the service's own credential chain.
        let provider = aws_config::sts::AssumeRoleProvider::builder(role)
            .session_name("forklaunch-presign")
            .session_length(PRESIGN_SESSION)
            .configure(&sdk)
            .build()
            .await;
        let presign_config = aws_sdk_s3::config::Builder::from(&sdk)
            .credentials_provider(provider)
            .identity_cache(
                aws_sdk_s3::config::IdentityCache::lazy()
                    .buffer_time(longest_link + PRESIGN_CREDENTIAL_MARGIN)
                    .build(),
            )
            .build();
        Ok(store.with_presign_client(aws_sdk_s3::Client::from_conf(presign_config)))
    }
}

// JavaScript Number rounds integer radix inputs to f64 too.
#[allow(clippy::cast_precision_loss)]
fn seconds(value: Option<String>, fallback: Duration) -> Duration {
    let Some(value) = value else {
        return fallback;
    };
    let value = value.trim_matches(|character: char| {
        matches!(
            character,
            '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
                ..='\u{200a}'
                    | '\u{2028}'
                    | '\u{2029}'
                    | '\u{202f}'
                    | '\u{205f}'
                    | '\u{3000}'
                    | '\u{feff}'
        )
    });
    let number = if let Some(hex) = value
        .strip_prefix("0x")
        .or_else(|| value.strip_prefix("0X"))
    {
        u64::from_str_radix(hex, 16).ok().map(|value| value as f64)
    } else if let Some(octal) = value
        .strip_prefix("0o")
        .or_else(|| value.strip_prefix("0O"))
    {
        u64::from_str_radix(octal, 8).ok().map(|value| value as f64)
    } else if let Some(binary) = value
        .strip_prefix("0b")
        .or_else(|| value.strip_prefix("0B"))
    {
        u64::from_str_radix(binary, 2)
            .ok()
            .map(|value| value as f64)
    } else {
        value.parse::<f64>().ok()
    };
    number
        .filter(|number| number.is_finite() && *number > 0.0)
        .and_then(|number| Duration::try_from_secs_f64(number.floor()).ok())
        .unwrap_or(fallback)
}
