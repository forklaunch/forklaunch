//! Sealed approval continuations: everything needed to resume a run, held by
//! the client. AES-256-GCM keeps tool results confidential and makes any change
//! unreadable. The transcript travels in the token; the server keeps only the
//! id of each decided approval (see `ApprovalStore`), which makes it single-use.
//!
//! Token: `base64url(iv[12] || tag[16] || ciphertext)` with key
//! `SHA-256("forklaunch-agent-continuation:" + HMAC_SECRET_KEY)`, the same
//! layout the TypeScript framework uses.
use super::types::ToolCallRecord;
use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

/// Largest encoded token.
pub const MAX_CONTINUATION_BYTES: usize = 256 * 1024;
/// Default time a user has to decide on an approval.
pub const CONTINUATION_TTL_MS: i64 = 15 * 60_000;
/// Longest configurable approval lifetime.
pub const MAX_CONTINUATION_TTL_MS: i64 = 24 * 60 * 60_000;
/// Token format. 2 added `id`, `agent` and `tenantId`; version 1 is refused.
pub const CONTINUATION_VERSION: u8 = 2;
const IV: usize = 12;
const TAG: usize = 16;

/// A tool call the model asked for that has not run yet.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingToolCall {
    pub id: String,
    pub name: String,
    /// The raw JSON text the model sent.
    pub arguments: String,
}

/// Everything needed to resume a run after the user decides on a tool call.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Continuation {
    pub v: u8,
    /// Random and unique per approval. The approval store records it once decided.
    pub id: String,
    /// The agent that issued it; agents sharing a key cannot redeem each other's.
    pub agent: String,
    pub user_id: String,
    /// The tenant (organization) it was issued in; `None` when the app has none.
    pub tenant_id: Option<String>,
    /// Unix milliseconds.
    pub expires_at: i64,
    pub steps: u32,
    /// Chat transcript in the gateway's `OpenAI` message shape.
    pub messages: Vec<Value>,
    /// The call awaiting approval first, then any later calls of the same turn.
    pub pending: Vec<PendingToolCall>,
    pub tool_calls: Vec<ToolCallRecord>,
}

/// Sealing failures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContinuationError {
    /// The transcript is too long to pause for approval.
    TooLarge,
    Encoding,
}

/// Who may redeem a continuation. Every given field must match the token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContinuationBinding<'a> {
    pub user_id: &'a str,
    pub tenant_id: Option<&'a str>,
    /// Checked when given.
    pub agent: Option<&'a str>,
}
impl<'a> ContinuationBinding<'a> {
    /// A user with no tenant, for any agent.
    #[must_use]
    pub const fn user(user_id: &'a str) -> Self {
        Self {
            user_id,
            tenant_id: None,
            agent: None,
        }
    }
}

/// A new random approval id (128 bits, base64url).
/// # Errors
/// Fails when the system has no randomness.
pub fn new_continuation_id() -> Result<String, ContinuationError> {
    let mut id = [0_u8; 16];
    getrandom::fill(&mut id).map_err(|_| ContinuationError::Encoding)?;
    Ok(URL_SAFE_NO_PAD.encode(id))
}

fn cipher(secret: &str) -> Aes256Gcm {
    let mut hasher = Sha256::new();
    hasher.update(b"forklaunch-agent-continuation:");
    hasher.update(secret.as_bytes());
    let key: [u8; 32] = hasher.finalize().into();
    Aes256Gcm::new(&Key::<Aes256Gcm>::from(key))
}

/// Encrypts a continuation.
/// # Errors
/// Rejects tokens over [`MAX_CONTINUATION_BYTES`].
pub fn seal_continuation(value: &Continuation, secret: &str) -> Result<String, ContinuationError> {
    let plain = serde_json::to_vec(value).map_err(|_| ContinuationError::Encoding)?;
    // base64 of iv+tag+body must fit; reject early before encrypting huge payloads.
    if (plain.len() + IV + TAG).div_ceil(3) * 4 > MAX_CONTINUATION_BYTES {
        return Err(ContinuationError::TooLarge);
    }
    let mut iv = [0_u8; IV];
    getrandom::fill(&mut iv).map_err(|_| ContinuationError::Encoding)?;
    let sealed = cipher(secret)
        .encrypt(&Nonce::from(iv), plain.as_slice())
        .map_err(|_| ContinuationError::Encoding)?;
    // aes-gcm appends the tag; the token carries it before the ciphertext.
    let (body, tag) = sealed.split_at(sealed.len() - TAG);
    let mut raw = Vec::with_capacity(IV + TAG + body.len());
    raw.extend_from_slice(&iv);
    raw.extend_from_slice(tag);
    raw.extend_from_slice(body);
    let token = URL_SAFE_NO_PAD.encode(raw);
    if token.len() > MAX_CONTINUATION_BYTES {
        return Err(ContinuationError::TooLarge);
    }
    Ok(token)
}

/// Opens a token for the caller it was issued to at `now_ms`. Tampered,
/// foreign (another user, tenant or agent), expired, older-version, oversized
/// or malformed tokens all yield `None`. Opening does NOT consume the token:
/// single use is enforced by claiming `id` in the approval store before
/// anything runs.
#[must_use]
pub fn open_continuation(
    token: &str,
    secret: &str,
    binding: &ContinuationBinding<'_>,
    now_ms: i64,
) -> Option<Continuation> {
    if token.len() > MAX_CONTINUATION_BYTES {
        return None;
    }
    let raw = URL_SAFE_NO_PAD.decode(token.trim_end_matches('=')).ok()?;
    if raw.len() < IV + TAG {
        return None;
    }
    let (iv, rest) = raw.split_at(IV);
    let (tag, body) = rest.split_at(TAG);
    let mut sealed = Vec::with_capacity(body.len() + TAG);
    sealed.extend_from_slice(body);
    sealed.extend_from_slice(tag);
    // GCM verifies the tag in constant time before releasing plaintext.
    let plain = cipher(secret)
        .decrypt(&Nonce::try_from(iv).ok()?, sealed.as_slice())
        .ok()?;
    let value: Continuation = serde_json::from_slice(&plain).ok()?;
    (value.v == CONTINUATION_VERSION
        && !value.id.is_empty()
        && value.user_id == binding.user_id
        && value.tenant_id.as_deref() == binding.tenant_id
        && binding.agent.is_none_or(|agent| value.agent == agent)
        && value.expires_at >= now_ms)
        .then_some(value)
}

/// Current Unix time in milliseconds.
#[must_use]
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX)
        })
}
