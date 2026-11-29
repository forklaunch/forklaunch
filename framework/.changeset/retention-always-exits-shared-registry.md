---
'@forklaunch/core': patch
---

Retention enforcement now actually runs, and its one-shot process always exits.

- Fix forklaunch#197: the compliance, retention and user-id registries and the encryption tenant context/encryptor now live on `globalThis` (`Symbol.for` keys). With `--no-splitting` the `persistence` and `services` bundles each inlined their own copy, so `RetentionService` (services) never saw policies registered by `defineComplianceEntity` (persistence) and every run reported "No retention policies registered". The tenant bound by `withEncryptionContext` in services was also invisible to encrypted columns in persistence.
- `runRetentionEnforcement` exits on success (0), on enforcement errors or a thrown error (1), and after a 30-minute watchdog (2). It takes optional `{ close, timeoutMs, closeTimeoutMs }`; `close` (e.g. the ORM) is bounded at 5 seconds and never blocks the exit.
