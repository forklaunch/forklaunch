//! Single-use approvals: a store records the id of every decided approval so
//! its continuation cannot be redeemed again, on this or any other copy of
//! the app. Mirrors `ApprovalStore` in the TypeScript framework.
use super::tool::BoxFuture;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Records which approvals were already decided.
///
/// `claim` must be ONE atomic step: it answers `Ok(true)` to the first caller
/// for an id and `Ok(false)` to every later caller until `ttl` has passed,
/// even when calls arrive at the same instant on different copies of the app
/// (Redis `SET key 1 NX PX ttl`, or an insert under a unique constraint). A
/// check followed by a write is not enough. On `Err` the decision is refused
/// and nothing runs.
pub trait ApprovalStore: Send + Sync + 'static {
    fn claim<'a>(&'a self, id: &'a str, ttl: Duration) -> BoxFuture<'a, Result<bool, String>>;
}

/// Entries an [`InMemoryApprovalStore`] holds by default.
pub const DEFAULT_APPROVAL_STORE_MAX_ENTRIES: usize = 100_000;

/// An approval store in this process's memory.
///
/// Correct for ONE long-lived process only: tests, local development and an
/// agent that always runs exactly one copy. With several copies an approval
/// can be redeemed once per copy, and a restart (including a scale-to-zero
/// wake) forgets every used approval that has not expired yet. Deployed
/// agents should use a shared store.
///
/// Bounded, and it fails closed: when full of unexpired approvals it refuses
/// new claims with an error rather than forgetting old ones.
pub struct InMemoryApprovalStore {
    entries: Mutex<HashMap<String, Instant>>,
    max_entries: usize,
}
impl Default for InMemoryApprovalStore {
    fn default() -> Self {
        Self::with_max_entries(DEFAULT_APPROVAL_STORE_MAX_ENTRIES)
    }
}
impl InMemoryApprovalStore {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
    #[must_use]
    pub fn with_max_entries(max_entries: usize) -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
            max_entries: max_entries.max(1),
        }
    }
    /// Approvals currently held (expired ones may linger until swept).
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.lock().map_or(0, |entries| entries.len())
    }
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// Claims `id` at `now`; the lock makes check and write one step.
    /// # Errors
    /// Refuses when the store is full of unexpired approvals.
    pub fn claim_at(&self, id: &str, ttl: Duration, now: Instant) -> Result<bool, String> {
        let mut entries = self
            .entries
            .lock()
            .map_err(|_| "The in-memory approval store is poisoned.".to_owned())?;
        if entries.get(id).is_some_and(|until| *until > now) {
            return Ok(false);
        }
        if entries.len() >= self.max_entries {
            entries.retain(|_, until| *until > now);
            if entries.len() >= self.max_entries {
                return Err("The in-memory approval store is full.".to_owned());
            }
        }
        entries.insert(id.to_owned(), now + ttl.max(Duration::from_millis(1)));
        Ok(true)
    }
}
impl ApprovalStore for InMemoryApprovalStore {
    fn claim<'a>(&'a self, id: &'a str, ttl: Duration) -> BoxFuture<'a, Result<bool, String>> {
        let result = self.claim_at(id, ttl, Instant::now());
        Box::pin(async move { result })
    }
}
