---
'@forklaunch/core': minor
---

Add `migrateOrCreateSchema` (`@forklaunch/core/persistence`), the production migrate step for generated services. Under the same advisory lock as `runMigrationsWithLock`:

- A service with no migrations whose tables do not exist yet gets its schema created from the entities (MikroORM SchemaGenerator), with a loud log line. A fresh `forklaunch init service` no longer deploys into `relation "<service>_record" does not exist`. Nothing is created when any of the service's tables already exists; missing ones are reported instead.
- When migrations are added later and none has run yet, leading migrations that only create tables that already exist (the initial migration from `migrate:init`) are recorded as executed instead of run, as MikroORM's own `migration:create --initial` does. Later migrations then apply normally. An initial migration whose tables only partly exist fails with an explanation.
- After migrating, a difference between the database and the entities is logged with its SQL (never applied).

Postgres and the other SQL databases are covered; MongoDB only runs its migrations.
