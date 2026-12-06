/**
 * Import of an iam-better-auth database into iam-base
 * (plan/IAM-BASE-FIPS-AUTH.md section 11).
 *
 * Same database (the usual case, after `forklaunch change module iam --to
 * iam-base`): leave BETTER_AUTH_DATABASE_URL unset. The service already runs
 * this at every start (domain/auth/betterAuthSync.ts); the command runs one
 * more pass by hand, even after the import was finalized:
 *
 *   DOTENV_FILE_PATH=.env.local pnpm import:better-auth [--dry-run]
 *
 * Separate database: run it with both services stopped:
 *
 *   DOTENV_FILE_PATH=.env.local \
 *   BETTER_AUTH_DATABASE_URL=postgres://user:pass@host:5432/better_auth_db \
 *   pnpm import:better-auth [--dry-run]
 *
 * - The target is this service's database (DB_* and ENCRYPTION_KEY, as for
 *   migrations). Run `pnpm migrate:up` first.
 * - Field-encrypted Better Auth columns are opened with the framework's
 *   FieldEncryptor under the `iam-service-v1` policy that iam-better-auth
 *   writes. BETTER_AUTH_ENCRYPTION_KEY overrides the key when the two services
 *   did not share ENCRYPTION_KEY. Rows without that policy marker stop the
 *   import before anything is written; no key is ever guessed.
 * - Every table is upserted by primary key in its own transaction, so a
 *   re-run is safe. Counts are printed per table and the command exits 1 when
 *   any imported count differs from what the source implies.
 */
import { FieldEncryptor } from '@forklaunch/core/persistence';
import type { EntityManager } from '@mikro-orm/core';
import { MikroORM } from '@mikro-orm/postgresql';
import {
  applyImport,
  ImportError,
  planImport,
  readSource,
  SOURCE_TABLES
} from '../domain/auth/importer';
import { AUTH_ENCRYPTION_CONTEXT } from '../domain/auth/router';
import {
  betterAuthOpener,
  describeSync,
  detectBetterAuth,
  syncBetterAuth
} from '../domain/auth/betterAuthSync';

async function sameDatabase(dryRun: boolean) {
  const { default: config } = await import('../mikro-orm.config');
  const orm = await MikroORM.init({ ...config, debug: false });
  try {
    const schema =
      (orm.config.get('schema') as string | undefined) || undefined;
    const em = orm.em.fork() as unknown as EntityManager;
    const execute = (sql: string) =>
      // forklaunch-tenancy: allow operator script: the Better Auth import copies the IAM service's own auth tables (users, sessions, organizations of every tenant) by design; it never reads business data
      em.getConnection().execute(sql) as Promise<Record<string, unknown>[]>;
    if (!(await detectBetterAuth(execute, schema))) {
      console.log(
        'No Better Auth tables (or no better_auth_import table) in this database; nothing to import.'
      );
      return;
    }
    if (dryRun) {
      const tables = await readSource(execute, schema);
      for (const table of SOURCE_TABLES)
        console.log(`  read ${table}: ${tables[table].length}`);
      return;
    }
    // forklaunch-tenancy: allow operator script: the Better Auth import copies the IAM service's own auth tables (users, sessions, organizations of every tenant) by design; it never reads business data
    const result = await syncBetterAuth(em, {
      open: await betterAuthOpener(),
      schema,
      force: true
    });
    if (result) {
      console.log(describeSync(result));
      for (const warning of result.warnings) console.log(`  note: ${warning}`);
    }
  } finally {
    await orm.close(true);
  }
}

async function main() {
  const dryRun = process.argv.includes('--dry-run');
  const sourceUrl = process.env.BETTER_AUTH_DATABASE_URL;
  if (!sourceUrl) return sameDatabase(dryRun);
  // Loads DOTENV_FILE_PATH, registers the target encryptor.
  const { default: targetConfig } = await import('../mikro-orm.config');
  const key =
    process.env.BETTER_AUTH_ENCRYPTION_KEY ?? process.env.ENCRYPTION_KEY;
  if (!key)
    throw new ImportError(
      'Set ENCRYPTION_KEY (or BETTER_AUTH_ENCRYPTION_KEY) to the key iam-better-auth used.'
    );
  const sourceEncryptor = new FieldEncryptor(key);
  const open = (ciphertext: string) => {
    try {
      return sourceEncryptor.decrypt(ciphertext, AUTH_ENCRYPTION_CONTEXT);
    } catch {
      return null;
    }
  };

  const source = await MikroORM.init({
    clientUrl: sourceUrl,
    entities: [],
    discovery: { warnWhenNoEntities: false },
    debug: false
  });
  const target = await MikroORM.init({ ...targetConfig, debug: false });
  try {
    const tables = await readSource((sql) =>
      // forklaunch-tenancy: allow operator script: the Better Auth import copies the IAM service's own auth tables (users, sessions, organizations of every tenant) by design; it never reads business data
      source.em.getConnection().execute(sql)
    );
    const now = new Date();
    const plan = planImport(tables, open, now);
    console.log(`Better Auth import, cutover ${now.toISOString()}`);
    for (const table of SOURCE_TABLES)
      console.log(`  read ${table}: ${tables[table].length}`);
    for (const [reason, n] of Object.entries(plan.skipped))
      console.log(`  skipped ${reason}: ${n}`);
    for (const warning of plan.warnings) console.log(`  note: ${warning}`);
    if (dryRun) {
      for (const [table, rows] of Object.entries(plan.rows))
        console.log(`  would import ${table}: ${rows.length}`);
      return;
    }
    // forklaunch-tenancy: allow operator script: the Better Auth import copies the IAM service's own auth tables (users, sessions, organizations of every tenant) by design; it never reads business data
    const results = await applyImport(target.em as EntityManager, plan);
    let mismatch = false;
    for (const r of results) {
      const ok = r.expected === r.imported;
      mismatch ||= !ok;
      console.log(
        `  ${ok ? 'ok' : 'MISMATCH'} ${r.table}: ${r.imported}/${r.expected}`
      );
    }
    if (mismatch) {
      console.error('Import counts differ; see MISMATCH lines above.');
      process.exitCode = 1;
    } else console.log('Import complete.');
  } finally {
    await source.close(true);
    await target.close(true);
  }
}

if (process.argv[1] && /import-better-auth\.[tj]s$/.test(process.argv[1]))
  main().catch((error) => {
    console.error(
      error instanceof ImportError ? `Import stopped: ${error.message}` : error
    );
    process.exit(1);
  });
