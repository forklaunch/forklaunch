---
'@forklaunch/blueprint-billing-base': patch
'@forklaunch/blueprint-billing-stripe': patch
'@forklaunch/blueprint-cac-base': patch
'@forklaunch/blueprint-ecommerce-stripe': patch
'@forklaunch/blueprint-iam-base': patch
'@forklaunch/blueprint-iam-better-auth': patch
'@forklaunch/blueprint-messaging-base': patch
'@forklaunch/blueprint-messaging-twilio': patch
---

Module tests pass in a fresh checkout of a generated application. `.env.test` is git-ignored there, so CI had no `DATABASE_TYPE`, `ENCRYPTION_KEY` or `DB_SSL`; each module's test setup now falls back to the same test-only values (a local `.env.test` still wins). The CLI fills in the application's database when it copies a module. cac-base builds its test schema from the entities until the application has a migration, as iam-base already does. cac-base's surfacing and CPT code source tests assert on their spies directly, so the generated application's lint (`typescript(unbound-method)`) passes. Shipped to new apps through the CLI templates; these packages are not published.
