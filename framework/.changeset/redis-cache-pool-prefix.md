---
'@forklaunch/infrastructure-redis': minor
---

`RedisTtlCache` works on a shared Redis pool. A pool's Redis user may only touch keys under the app's prefix, so a cache writing bare keys got `NOPERM` on every call. The cache now reads the prefix the platform sets (`REDIS_KEY_PREFIX`, then `FORKLAUNCH_REDIS_KEY_PREFIX`, the same variables the BullMQ worker reads) and stores every key and queue under it. Callers keep using bare keys, and listing returns bare keys. A pool's prefix wins over a `keyPrefix` passed in the client options. Listing (`listKeys`, and batch reads and peeks by prefix) now uses `SCAN` instead of `KEYS`, which pool users may not run. Without a prefix, keys are stored as before. `tenantKeyPrefix(env)` is exported, and the constructor takes an optional `env` to read the prefix from (`process.env` by default).
