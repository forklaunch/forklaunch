/**
 * Serialise schema migrations across processes.
 *
 * Every generated component that owns a database (the service, its
 * scheduled retention task, a worker, a scale-to-zero image build) runs its
 * migrations when it starts. On a brand-new database, several of them can
 * start at once, and two `CREATE TABLE` statements for the same table race
 * inside Postgres: the loser fails with `23505` on
 * `pg_type_typname_nsp_index` ("Key (typname, typnamespace)=(...) already
 * exists") and the process exits, which fails the first deploy.
 *
 * `runMigrationsWithLock` takes a Postgres transaction-level advisory lock
 * keyed on the database name, runs the migrations while holding it, and lets
 * the commit release it. A second starter waits for the first, then finds the
 * migrations already recorded and applies nothing. A crashed holder cannot
 * leave the lock behind: Postgres drops it when the session ends.
 *
 * Databases other than Postgres run the migrations directly (their DDL is not
 * subject to this race, or has no advisory locks).
 */

type Execute = (
  sql: string,
  params?: unknown[],
  method?: 'all' | 'get' | 'run',
  ctx?: unknown
) => Promise<unknown>;

/** The slice of a MikroORM instance the lock needs. */
export interface MigrationLockOrm {
  em: {
    getConnection(): {
      execute: Execute;
      transactional<T>(cb: (trx: unknown) => Promise<T>): Promise<T>;
    };
    getPlatform(): { getDefaultSchemaName?(): string | undefined };
  };
  migrator?: { up(): Promise<unknown> };
  getMigrator?: () => { up(): Promise<unknown> };
}

export interface RunMigrationsWithLockOptions {
  /**
   * What to run while holding the lock. Defaults to `migrator.up()`.
   */
  run?: () => Promise<unknown>;
  /**
   * Lock on this name instead of `<database>:migrations`. Two migrators that
   * must not overlap must use the same name.
   */
  lockName?: string;
  log?: (message: string) => void;
}

/**
 * Run the migrations, one migrator at a time per database.
 *
 * The lock is held on one pooled connection inside a transaction while the
 * migrator uses its own connections, so the pool needs at least two
 * connections (MikroORM's default is 2 to 10).
 */
export async function runMigrationsWithLock(
  orm: MigrationLockOrm,
  options: RunMigrationsWithLockOptions = {}
): Promise<void> {
  const run =
    options.run ??
    (() => {
      const migrator = orm.migrator ?? orm.getMigrator?.();
      if (!migrator) {
        throw new Error(
          'runMigrationsWithLock: the ORM has no Migrator extension; add `extensions: [Migrator]` to the config'
        );
      }
      return migrator.up();
    });
  const log = options.log ?? (() => undefined);

  // PostgreSqlPlatform is the only platform whose default schema is `public`.
  const isPostgres = orm.em.getPlatform().getDefaultSchemaName?.() === 'public';
  if (!isPostgres) {
    await run();
    return;
  }

  const connection = orm.em.getConnection();
  await connection.transactional(async (trx) => {
    const name =
      options.lockName ??
      `${
        (
          (await connection.execute(
            'select current_database() as name',
            [],
            'get',
            trx
          )) as { name: string }
        ).name
      }:migrations`;
    log(`[migrations] waiting for lock ${name}`);
    await connection.execute(
      'select pg_advisory_xact_lock(hashtext(?))',
      [name],
      'run',
      trx
    );
    log(`[migrations] holding lock ${name}`);
    await run();
  });
}
