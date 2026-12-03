/**
 * Bring a component's database up to date when it starts, including the very
 * first start of a service that has no migrations yet.
 *
 * A freshly scaffolded service has entities but no `migrations-<db>/` folder:
 * MikroORM's `migration:create --initial` needs a live database, so the
 * initial migration only exists once someone runs `migrate:init` locally. A
 * service deployed before that used to start against an empty database and
 * fail every request with `relation "<service>_<entity>" does not exist`.
 *
 * `migrateOrCreateSchema` runs under the same lock as `runMigrationsWithLock`
 * and decides what to do from what the database already holds:
 *
 * - Migrations exist: apply them. If none has run yet and the leading ones
 *   only create tables that already exist (the schema was created from the
 *   entities by an earlier deploy), they are recorded as executed instead of
 *   run, exactly as MikroORM's own `migration:create --initial` does for a
 *   database whose tables already exist. Later migrations then run normally.
 * - No migrations and none of the service's tables exist: create the schema
 *   from the entities (MikroORM SchemaGenerator) and say so loudly.
 * - No migrations and some or all of the tables exist: never touch the
 *   schema; warn about anything missing.
 *
 * After migrating it compares the database with the entities and warns, with
 * the SQL, when they differ. It never applies that difference.
 *
 * MongoDB has no tables to create (collections appear on first write), so it
 * only runs its migrations.
 */
import {
  runMigrationsWithLock,
  type MigrationLockOrm,
  type RunMigrationsWithLockOptions
} from './migrationLock';

type Execute = (
  sql: string,
  params?: unknown[],
  method?: 'all' | 'get' | 'run',
  ctx?: unknown
) => Promise<unknown>;

interface MigratorLike {
  up(): Promise<unknown>;
  getExecuted(): Promise<unknown[]>;
  getPending(): Promise<{ name: string }[]>;
  getStorage?(): { logMigration(params: { name: string }): Promise<void> };
}

interface TableLike {
  name: string;
  schema?: string;
}

interface SchemaGeneratorLike {
  create(options?: Record<string, unknown>): Promise<void>;
  getTargetSchema(): { getTables(): TableLike[] };
  getUpdateSchemaSQL(options?: Record<string, unknown>): Promise<string>;
}

// eslint-disable-next-line @typescript-eslint/no-explicit-any
type MigrationConstructor = new (...args: any[]) => unknown;
type MigrationEntry =
  { name?: string; class: MigrationConstructor } | MigrationConstructor;

/** The slice of a MikroORM instance this needs. */
export interface MigrateOrCreateSchemaOrm extends MigrationLockOrm {
  em: MigrationLockOrm['em'] & {
    getConnection(): {
      execute: Execute;
      transactional<T>(cb: (trx: unknown) => Promise<T>): Promise<T>;
    };
    getPlatform(): {
      getDefaultSchemaName?(): string | undefined;
      getSchemaHelper?(): unknown;
    };
    getDriver(): unknown;
  };
  config: { get(key: string): unknown };
  schema?: unknown;
  migrator?: MigratorLike;
  getMigrator?: () => MigratorLike;
}

export interface MigrateOrCreateSchemaOptions extends Pick<
  RunMigrationsWithLockOptions,
  'lockName'
> {
  log?: (message: string) => void;
  warn?: (message: string) => void;
  /**
   * Compare the database with the entities after migrating and warn when they
   * differ. Defaults to true.
   */
  checkDrift?: boolean;
}

export type MigrateOrCreateSchemaAction =
  'created-schema' | 'migrated' | 'nothing-to-do';

export interface MigrateOrCreateSchemaResult {
  action: MigrateOrCreateSchemaAction;
  /** Migrations recorded as executed because their tables already existed. */
  adopted: string[];
  /** Service tables the database is missing when nothing could create them. */
  missingTables: string[];
  /** SQL that would bring the database in line with the entities, if any. */
  drift?: string;
}

const INITIAL_STATEMENT = [
  /^create\s+table\b/,
  /^create\s+(unique\s+)?index\b/,
  /^create\s+schema\b/,
  /^create\s+type\b/,
  /^create\s+extension\b/,
  /^create\s+sequence\b/,
  /^alter\s+table\s+\S+\s+add\s+(constraint|index|unique|key|foreign\s+key|primary\s+key|fulltext|spatial)\b/,
  /^comment\s+on\b/,
  /^set\s/,
  /^pragma\s/
];

const CREATE_TABLE =
  /^create\s+table\s+(?:if\s+not\s+exists\s+)?((?:"[^"]+"|`[^`]+`|\[[^\]]+\]|[\w$]+)(?:\s*\.\s*(?:"[^"]+"|`[^`]+`|\[[^\]]+\]|[\w$]+))?)/i;

function unquote(identifier: string): string {
  return identifier.trim().replace(/^["`[]|["`\]]$/g, '');
}

function splitStatements(sql: string): string[] {
  return sql
    .split(/;\s*(?:\r?\n|$)/)
    .map((statement) =>
      statement
        .replace(/--[^\n]*\n?/g, '')
        .replace(/\/\*[\s\S]*?\*\//g, '')
        .trim()
    )
    .filter(Boolean);
}

function queryText(query: unknown): string | undefined {
  if (typeof query === 'string') return query;
  if (query && typeof (query as { sql?: unknown }).sql === 'string') {
    return (query as { sql: string }).sql;
  }
  return undefined;
}

/**
 * The SQL a migration's `up()` would run, captured without running it, or
 * undefined when it does anything other than `addSql` with plain SQL.
 */
export async function captureMigrationSql(
  entry: MigrationEntry,
  driver: unknown,
  config: unknown
): Promise<string[] | undefined> {
  const MigrationClass = typeof entry === 'function' ? entry : entry.class;
  try {
    const instance = new MigrationClass(driver, config) as {
      up(): Promise<void> | void;
      getQueries(): unknown[];
      execute: unknown;
      getEntityManager: unknown;
    };
    const refuse = () => {
      throw new Error('not captured');
    };
    instance.execute = refuse;
    instance.getEntityManager = refuse;
    await instance.up();
    const statements: string[] = [];
    for (const query of instance.getQueries()) {
      const text = queryText(query);
      if (text === undefined) return undefined;
      statements.push(...splitStatements(text));
    }
    return statements;
  } catch {
    return undefined;
  }
}

/**
 * The tables a migration creates when it only creates schema (an initial
 * migration), or undefined when it does anything else.
 */
export function tablesCreatedByInitialMigration(
  statements: string[]
): { schema?: string; name: string }[] | undefined {
  const tables: { schema?: string; name: string }[] = [];
  for (const statement of statements) {
    const lower = statement.toLowerCase();
    if (!INITIAL_STATEMENT.some((pattern) => pattern.test(lower))) {
      return undefined;
    }
    const match = CREATE_TABLE.exec(statement);
    if (match) {
      const parts = match[1].split(/\s*\.\s*/).map(unquote);
      tables.push(
        parts.length === 2
          ? { schema: parts[0], name: parts[1] }
          : { name: parts[0] }
      );
    }
  }
  return tables.length ? tables : undefined;
}

function migrationName(entry: MigrationEntry): string | undefined {
  return typeof entry === 'function'
    ? entry.name
    : (entry.name ?? entry.class.name);
}

/**
 * Apply migrations, or create the schema from the entities when the service
 * has no migrations and none of its tables exist. See the module comment.
 */
export async function migrateOrCreateSchema(
  orm: MigrateOrCreateSchemaOrm,
  options: MigrateOrCreateSchemaOptions = {}
): Promise<MigrateOrCreateSchemaResult> {
  const log = options.log ?? ((message: string) => console.log(message));
  const warn = options.warn ?? ((message: string) => console.warn(message));
  const result: MigrateOrCreateSchemaResult = {
    action: 'nothing-to-do',
    adopted: [],
    missingTables: []
  };

  const migrator = orm.migrator ?? orm.getMigrator?.();
  if (!migrator) {
    throw new Error(
      'migrateOrCreateSchema: the ORM has no Migrator extension; add `extensions: [Migrator]` to the config'
    );
  }

  const platform = orm.em.getPlatform() as {
    getDefaultSchemaName?(): string | undefined;
    getSchemaHelper?(): unknown;
  };
  const helper = platform.getSchemaHelper?.() as
    | {
        getAllTables(
          connection: unknown,
          schemas?: string[],
          ctx?: unknown
        ): Promise<{ table_name: string; schema_name?: string | null }[]>;
      }
    | undefined;
  const generator = orm.schema as SchemaGeneratorLike | undefined;
  const sql =
    typeof helper?.getAllTables === 'function' &&
    typeof generator?.create === 'function';

  const run = async () => {
    if (!sql) {
      await migrator.up();
      result.action = 'migrated';
      return;
    }

    const defaultSchema = platform.getDefaultSchemaName?.();
    const configured = orm.config.get('schema') as string | undefined;
    const key = (schema: string | null | undefined, name: string) => {
      const resolved = schema ?? configured ?? defaultSchema;
      return resolved && resolved !== defaultSchema
        ? `${resolved}.${name}`
        : name;
    };
    const expected = generator!
      .getTargetSchema()
      .getTables()
      .map((table) => key(table.schema, table.name));
    const existingRows = await helper!.getAllTables(orm.em.getConnection());
    const existing = new Set(
      existingRows.map((row) => key(row.schema_name, row.table_name))
    );
    const present = expected.filter((table) => existing.has(table));

    const executed = await migrator.getExecuted();
    const pending = await migrator.getPending();

    if (executed.length === 0 && pending.length === 0) {
      if (expected.length === 0) return;
      if (present.length === 0) {
        warn(
          `[migrations] No migrations found and none of this service's tables exist: ` +
            `creating the schema from the entities (${expected.join(', ')}). ` +
            `Run migrate:init and commit the migrations folder so later schema changes are versioned.`
        );
        await generator!.create();
        log('[migrations] Schema created from the entities.');
        result.action = 'created-schema';
      } else if (present.length < expected.length) {
        result.missingTables = expected.filter((table) => !existing.has(table));
        warn(
          `[migrations] No migrations found and the database is missing tables: ` +
            `${result.missingTables.join(', ')}. Some of this service's tables already exist, ` +
            `so nothing is created automatically. Add a migration (migrate:create) that creates them.`
        );
      }
    } else {
      if (executed.length === 0 && present.length > 0) {
        const list = ((
          orm.config.get('migrations') as
            { migrationsList?: MigrationEntry[] } | undefined
        )?.migrationsList ?? []) as MigrationEntry[];
        for (const migration of pending) {
          const entry = list.find(
            (candidate) => migrationName(candidate) === migration.name
          );
          if (!entry) break;
          const statements = await captureMigrationSql(
            entry,
            orm.em.getDriver(),
            orm.config
          );
          const tables =
            statements && tablesCreatedByInitialMigration(statements);
          if (!tables) break;
          const names = tables.map((table) => key(table.schema, table.name));
          const there = names.filter((name) => existing.has(name));
          if (there.length === 0) break;
          if (there.length < names.length) {
            throw new Error(
              `[migrations] ${migration.name} creates tables of which some already exist ` +
                `(${there.join(', ')}) and some do not (${names
                  .filter((name) => !existing.has(name))
                  .join(
                    ', '
                  )}). The database was not created by these migrations ` +
                `(an earlier deploy created it from the entities). Make this migration ` +
                `create only the missing tables, or record it as executed by hand once the ` +
                `database matches it.`
            );
          }
          const storage = migrator.getStorage?.();
          if (!storage) break;
          await storage.logMigration({ name: migration.name });
          result.adopted.push(migration.name);
          warn(
            `[migrations] ${migration.name} only creates tables that already exist ` +
              `(${names.join(', ')}); recorded it as executed without running it.`
          );
        }
      }
      await migrator.up();
      result.action = 'migrated';
    }

    if (options.checkDrift !== false) {
      try {
        const drift = (
          await generator!.getUpdateSchemaSQL({
            wrap: false,
            safe: true,
            dropTables: false
          })
        ).trim();
        if (drift) {
          result.drift = drift;
          warn(
            `[migrations] The database does not match the entities. Add a migration ` +
              `(migrate:create) for:\n${drift}`
          );
        }
      } catch (error) {
        warn(
          `[migrations] Could not compare the database with the entities: ${
            (error as Error).message
          }`
        );
      }
    }
  };

  await runMigrationsWithLock(orm, {
    run,
    lockName: options.lockName,
    log
  });
  return result;
}
