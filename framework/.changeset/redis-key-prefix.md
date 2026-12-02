---
'@forklaunch/infrastructure-redis': minor
---

`RedisTtlCache` keeps every key and queue name under the app's key prefix on a shared Redis. The prefix defaults to the platform's `REDIS_KEY_PREFIX` (or `FORKLAUNCH_REDIS_KEY_PREFIX`); pass `{ keyPrefix }` as a new optional sixth constructor argument to override it, or `''` to turn it off. Keys come back un-prefixed, so callers are unchanged. Before this, every cache write on a shared-pool Redis was refused with NOPERM: the pool's ACL only admits `<prefix>:*`. Prefix listings (`listKeys`, and `readBatchRecords`/`peekBatchRecords` given a prefix) now use `SCAN` instead of `KEYS`, which shared-pool ACLs deny as `@dangerous`. New: `redisKeyPrefix()` and `getKeyPrefix()`. `getClient()` still returns the raw client, which does not prefix.
