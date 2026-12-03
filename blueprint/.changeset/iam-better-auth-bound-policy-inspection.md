---
"@forklaunch/blueprint-iam-better-auth": patch
---

The auth encryption policy check reads through a tenant-bound fork. Before it inspects Account or Jwks rows, `createAuthEncryptionOrm` now binds its inspection fork with `wrapEmWithTenantContext(em.fork({ keepTransactionContext: true }), AUTH_ENCRYPTION_CONTEXT)` instead of using a bare fork. `forklaunch compliance audit-tenancy --strict` reported the bare fork as `unbound-fork`, so every new app with iam-better-auth failed the strict audit. The check works as before: it stays in the caller's transaction, does not hydrate secrets into the identity map, and still rejects plaintext and legacy policy markers anywhere in the signing-key history. Account and Jwks have no tenant column, so the tenant filter adds no condition and the full key history stays visible. A new Postgres test covers this. Shipped to new apps through the CLI templates; this package is not published.
