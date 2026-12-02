---
'@forklaunch/core': minor
---

Add `runMigrationsWithLock` (`@forklaunch/core/persistence`): runs a MikroORM migrator under a Postgres advisory lock keyed on the database, so components that start together on a fresh database (service, worker, retention task, scale-to-zero image build) apply the schema once instead of failing with `23505` on `pg_type_typname_nsp_index`.
