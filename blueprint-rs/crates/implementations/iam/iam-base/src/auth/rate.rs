//! Better Auth's default in-memory rate limit, production only (contract
//! section 2): 100 requests per 10 s per client IP and path, 3 per 10 s for
//! `/sign-in/*` and `/sign-up/*`.
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const WINDOW: Duration = Duration::from_secs(10);
const MAX_KEYS: usize = 100_000;

pub struct RateLimiter {
    enabled: bool,
    buckets: Mutex<HashMap<String, (Instant, u32)>>,
}

impl RateLimiter {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            buckets: Mutex::new(HashMap::new()),
        }
    }

    /// `Err(seconds)` until the window resets when the request is over the limit.
    pub fn check(&self, ip: &str, path: &str) -> Result<(), u64> {
        if !self.enabled {
            return Ok(());
        }
        let limit = if path.starts_with("/sign-in/") || path.starts_with("/sign-up/") {
            3
        } else {
            100
        };
        let Ok(mut buckets) = self.buckets.lock() else {
            return Ok(());
        };
        let now = Instant::now();
        if buckets.len() > MAX_KEYS {
            buckets.retain(|_, (start, _)| now.duration_since(*start) < WINDOW);
        }
        let entry = buckets.entry(format!("{ip}|{path}")).or_insert((now, 0));
        if now.duration_since(entry.0) >= WINDOW {
            *entry = (now, 0);
        }
        if entry.1 >= limit {
            let left = WINDOW.saturating_sub(now.duration_since(entry.0));
            return Err(left.as_secs().max(1));
        }
        entry.1 += 1;
        Ok(())
    }
}
