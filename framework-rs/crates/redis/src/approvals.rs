//! A Redis [`ApprovalStore`]: agent approvals are claimed with
//! `SET key 1 NX PX ttl`, so each continuation is redeemed at most once across
//! every replica, and a used approval is still remembered after a restart or a
//! scale-to-zero wake. The twin of the TypeScript `ttlCacheApprovalStore`
//! (same `agent-approval:` key prefix, so both runtimes can share one Redis).
use crate::RedisTtlCacheConfig;
use crate::client::RedisTtlCache;
use forklaunch_core::agent::{ApprovalStore, BoxFuture};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Key prefix shared with the TypeScript runtime.
pub const APPROVAL_KEY_PREFIX: &str = "agent-approval:";

/// Claims approvals in Redis. The connection is opened on first use and
/// reopened after a failure; a claim that cannot reach Redis is an error, so
/// the decision is refused and nothing runs.
pub struct RedisApprovalStore {
    config: RedisTtlCacheConfig,
    connection: Arc<Mutex<Option<RedisTtlCache>>>,
}

impl RedisApprovalStore {
    /// A store over `url` (for example the `REDIS_URL` setting). Nothing
    /// connects until the first claim.
    #[must_use]
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            config: RedisTtlCacheConfig::new(url, Duration::from_hours(1)),
            connection: Arc::new(Mutex::new(None)),
        }
    }

    fn claim_blocking(
        config: &RedisTtlCacheConfig,
        connection: &Mutex<Option<RedisTtlCache>>,
        key: &str,
        ttl: Duration,
    ) -> Result<bool, String> {
        let mut slot = connection
            .lock()
            .map_err(|_| "The approval store lock is poisoned.".to_owned())?;
        if slot.is_none() {
            *slot = Some(
                RedisTtlCache::connect(config.clone())
                    .map_err(|error| format!("Redis connect failed: {}", error.code()))?,
            );
        }
        let cache = slot.as_mut().ok_or("Redis is not connected.")?;
        match cache.put_if_absent(key, b"1", ttl.max(Duration::from_millis(1))) {
            Ok(claimed) => Ok(claimed),
            Err(error) => {
                // Drop a connection that may be half-broken; the next claim reconnects.
                *slot = None;
                Err(format!("Redis claim failed: {}", error.code()))
            }
        }
    }
}

impl ApprovalStore for RedisApprovalStore {
    fn claim<'a>(&'a self, id: &'a str, ttl: Duration) -> BoxFuture<'a, Result<bool, String>> {
        let config = self.config.clone();
        let connection = Arc::clone(&self.connection);
        let key = format!("{APPROVAL_KEY_PREFIX}{id}");
        Box::pin(async move {
            // The Redis client is synchronous: keep it off the async workers.
            tokio::task::spawn_blocking(move || {
                Self::claim_blocking(&config, &connection, &key, ttl)
            })
            .await
            .map_err(|_| "The approval claim was interrupted.".to_owned())?
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn an_unreachable_redis_refuses_the_claim() {
        // Port 1 is never a Redis server: the claim must fail, not pass.
        let store = RedisApprovalStore::new("redis://127.0.0.1:1/0");
        assert!(
            store
                .claim("assistant:id", Duration::from_secs(60))
                .await
                .is_err()
        );
        // And again, after the failed connection was dropped.
        assert!(
            store
                .claim("assistant:id", Duration::from_secs(60))
                .await
                .is_err()
        );
    }

    /// Needs a Redis server: `FORKLAUNCH_TEST_REDIS_URL=redis://127.0.0.1:6379/15
    /// cargo test -p forklaunch-infrastructure-redis --features agent -- --ignored`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "needs FORKLAUNCH_TEST_REDIS_URL"]
    async fn simultaneous_claims_of_one_approval_succeed_once_across_stores() {
        let url = std::env::var("FORKLAUNCH_TEST_REDIS_URL").expect("FORKLAUNCH_TEST_REDIS_URL");
        let id = format!(
            "test:{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        // Two stores stand in for two replicas: separate connections, one Redis.
        let stores = [
            Arc::new(RedisApprovalStore::new(url.clone())),
            Arc::new(RedisApprovalStore::new(url)),
        ];
        let claims = (0..16).map(|i| {
            let store = Arc::clone(&stores[i % 2]);
            let id = id.clone();
            tokio::spawn(async move { store.claim(&id, Duration::from_secs(5)).await })
        });
        let mut won = 0;
        for claim in claims {
            if claim.await.unwrap().unwrap() {
                won += 1;
            }
        }
        assert_eq!(won, 1);
        // A new connection (a restarted replica) still sees it as used.
        let restarted =
            RedisApprovalStore::new(std::env::var("FORKLAUNCH_TEST_REDIS_URL").unwrap());
        assert!(!restarted.claim(&id, Duration::from_secs(5)).await.unwrap());
    }
}
