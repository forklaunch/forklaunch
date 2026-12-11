/**
 * In-place Better Auth -> iam-base import for an iam service that switched
 * modules (`forklaunch change module iam --to iam-base`). The Better Auth
 * tables stay in the same database, untouched, for rollback; this copies them
 * into iam-base's tables (plan/IAM-BASE-FIPS-AUTH.md section 11).
 *
 * It runs at every start of the service, before it listens, and then once a
 * minute in the background until the Better Auth tables have been quiet for
 * QUIET_MS. During a rolling deploy the previous release's tasks keep
 * serving, and keep writing to the Better Auth tables, after the first new
 * task has started; the background runs pick those rows up.
 *
 * - First run: every table is upserted by primary key (the import proper).
 * - Later runs: only rows iam-base does not have yet are inserted. Rows that
 *   already exist are never overwritten, so a password changed or rehashed,
 *   a session refreshed or an organization renamed in iam-base after the
 *   cutover is never reverted. Better Auth sessions that were imported and
 *   have since disappeared (sign-out or revocation on a previous-release
 *   task) are deleted from iam-base too.
 * - Progress is recorded in `better_auth_import` (created by the switch
 *   migration); runs hold that row's lock, so concurrent tasks take turns.
 * - Without that table, or without the Better Auth tables, nothing runs: an
 *   iam-base service that never ran Better Auth pays one query at start.
 */
import {
  getSuperAdminContext,
  withEncryptionContext
} from '@forklaunch/core/persistence';
import type { EntityManager } from '@mikro-orm/core';
import {
  ENTITIES,
  planImport,
  readSource,
  SOURCE_TABLES,
  type ImportPlan,
  type TargetRows
} from './importer';
import { AUTH_ENCRYPTION_CONTEXT } from './router';

export const STATE_TABLE = 'better_auth_import';
export const SESSION_TRACKING_TABLE = 'better_auth_import_session';
/** Background runs stop once Better Auth's tables have not changed for this long. */
export const QUIET_MS = 15 * 60 * 1000;
export const INTERVAL_MS = 60 * 1000;
/**
 * Better Auth tables whose changes mean a previous-release task is still
 * writing. `user` and `organization` are shared with iam-base, so they say
 * nothing about Better Auth.
 */
export const ACTIVITY_TABLES = [
  'account',
  'session',
  'member',
  'invitation',
  'team',
  'team_member',
  'organization_role',
  'verification'
] as const;

type Row = Record<string, unknown>;
type Execute = (sql: string, params?: unknown[]) => Promise<Row[]>;

export interface SyncState {
  cutoverAt: Date;
  completedAt: Date | null;
  lastRunAt: Date | null;
  finalizedAt: Date | null;
}

export interface SyncResult {
  mode: 'initial' | 'incremental';
  cutoverAt: Date;
  inserted: Record<string, number>;
  updated: Record<string, number>;
  sessionsRemoved: number;
  skipped: Record<string, number>;
  warnings: string[];
  finalized: boolean;
}

export const quote = (identifier: string) =>
  `"${identifier.replace(/"/g, '""')}"`;
const qualified = (schema: string | undefined, table: string) =>
  schema ? `${quote(schema)}.${quote(table)}` : quote(table);

/** Whether this database holds Better Auth tables and the import state table. */
export async function detectBetterAuth(
  execute: Execute,
  schema?: string
): Promise<boolean> {
  const names = [STATE_TABLE, 'account', 'jwks', 'verification'];
  const [row] = await execute(
    `select ${names
      .map(
        (name, i) =>
          `to_regclass(${`'${qualified(schema, name).replace(/'/g, "''")}'`}) is not null as t${i}`
      )
      .join(', ')}`
  );
  return names.every((_, i) => row?.[`t${i}`] === true);
}

/**
 * Decides whether a background run may stop: the first import is done, this
 * run found nothing new, and Better Auth's tables have been quiet for
 * QUIET_MS.
 */
export function shouldFinalize(
  result: Pick<SyncResult, 'inserted' | 'sessionsRemoved'>,
  lastBetterAuthChange: Date | null,
  now: Date
): boolean {
  const changed =
    Object.values(result.inserted).some((n) => n > 0) ||
    result.sessionsRemoved > 0;
  if (changed) return false;
  return (
    !lastBetterAuthChange ||
    now.getTime() - lastBetterAuthChange.getTime() >= QUIET_MS
  );
}

/** Imported Better Auth sessions that no longer exist in Better Auth. */
export function vanishedSessions(
  tracked: string[],
  betterAuthSessionIds: Set<string>
): string[] {
  return tracked.filter((id) => !betterAuthSessionIds.has(id));
}

const BATCH = 500;
const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

/** `('a'), ('b')` or `('a', 'b')` for validated UUIDs; anything else throws. */
export function uuidList(ids: string[], rows = false): string {
  for (const id of ids)
    if (!UUID.test(id)) throw new Error(`Not a UUID: ${JSON.stringify(id)}`);
  return rows
    ? ids.map((id) => `('${id}')`).join(', ')
    : `(${ids.map((id) => `'${id}'`).join(', ')})`;
}

async function writeTable(
  tx: EntityManager,
  table: keyof TargetRows,
  rows: Row[],
  mode: 'upsert' | 'insert-only'
): Promise<{ inserted: number; updated: number }> {
  const { entity, key } = ENTITIES[table];
  const keyOf = (row: Row) => key.map((k) => String(row[k])).join('\u0000');
  let inserted = 0;
  let updated = 0;
  for (let i = 0; i < rows.length; i += BATCH) {
    const batch = rows.slice(i, i + BATCH);
    const existing = (await tx.find(
      entity as never,
      (key.length === 1
        ? { [key[0]]: { $in: batch.map((r) => r[key[0]]) } }
        : {
            $or: batch.map((r) => Object.fromEntries(key.map((k) => [k, r[k]])))
          }) as never
    )) as Row[];
    const byKey = new Map(existing.map((e) => [keyOf(e), e]));
    for (const row of batch) {
      const found = byKey.get(keyOf(row));
      if (!found) {
        tx.create(entity as never, row as never);
        inserted++;
      } else if (mode === 'upsert' && table !== 'signing_key') {
        // Signing keys are never re-assigned, so a re-run cannot extend the
        // grace period of an imported Better Auth key.
        tx.assign(found as never, row as never);
        updated++;
      }
    }
    await tx.flush();
    tx.clear();
  }
  return { inserted, updated };
}

async function lastBetterAuthChange(
  execute: Execute,
  schema?: string
): Promise<Date | null> {
  const [row] = await execute(
    `select max(t) as t from (${ACTIVITY_TABLES.map(
      (table) =>
        `select max(greatest(created_at, updated_at)) as t from ${qualified(schema, table)}`
    ).join(' union all ')}) changes`
  );
  const t = row?.t;
  if (t instanceof Date) return t;
  return typeof t === 'string' || typeof t === 'number' ? new Date(t) : null;
}

function readState(row: Row | undefined): SyncState | null {
  if (!row) return null;
  const d = (v: unknown) => (v ? new Date(v as string) : null);
  return {
    cutoverAt: d(row.cutover_at) as Date,
    completedAt: d(row.completed_at),
    lastRunAt: d(row.last_run_at),
    finalizedAt: d(row.finalized_at)
  };
}

/**
 * One sync run in one transaction. Returns null when there is nothing to do:
 * no Better Auth tables, or a finalized import with no Better Auth changes
 * since (unless `force`).
 */
export async function syncBetterAuth(
  em: EntityManager,
  options: {
    open: (ciphertext: string) => string | null;
    schema?: string;
    now?: () => Date;
    force?: boolean;
  }
): Promise<SyncResult | null> {
  const now = options.now ?? (() => new Date());
  const schema = options.schema;
  const conn = em.getConnection();
  const run: Execute = (sql, params) =>
    // forklaunch-tenancy: allow the Better Auth import copies the IAM service's own auth tables (users, sessions, organizations of every tenant) by design; it never reads business data
    conn.execute(sql, params ?? []) as Promise<Row[]>;
  if (!(await detectBetterAuth(run, schema))) return null;

  return withEncryptionContext(AUTH_ENCRYPTION_CONTEXT, () =>
    em.transactional(async (tx) => {
      const txConn = tx.getConnection();
      const execute: Execute = (sql, params) =>
        // forklaunch-tenancy: allow the Better Auth import copies the IAM service's own auth tables (users, sessions, organizations of every tenant) by design; it never reads business data
        txConn.execute(
          sql,
          params ?? [],
          'all',
          tx.getTransactionContext()
        ) as Promise<Row[]>;
      const state = qualified(schema, STATE_TABLE);
      // The state row is the lock: concurrent starts wait here, in turn.
      await execute(
        `insert into ${state} (id, cutover_at) values ('default', now()) on conflict (id) do nothing`
      );
      const [stateRow] = await execute(
        `select * from ${state} where id = 'default' for update`
      );
      const current = readState(stateRow) as SyncState;
      // A finalized import resumes when Better Auth changed since: the
      // previous release ran again (a rollback) and this is the switch back.
      if (current.finalizedAt && !options.force) {
        const changed = await lastBetterAuthChange(execute, schema);
        if (!changed || changed <= current.finalizedAt) return null;
      }

      const initial = !current.completedAt;
      const cutover = initial ? now() : current.cutoverAt;
      const tables = await readSource((sql) => execute(sql), schema);
      const plan: ImportPlan = planImport(tables, options.open, cutover);

      const inserted: Record<string, number> = {};
      const updated: Record<string, number> = {};
      for (const table of Object.keys(ENTITIES) as (keyof TargetRows)[]) {
        const r = await writeTable(
          tx,
          table,
          plan.rows[table],
          initial ? 'upsert' : 'insert-only'
        );
        inserted[table] = r.inserted;
        updated[table] = r.updated;
      }

      // Track imported Better Auth sessions; drop the ones Better Auth no
      // longer has (signed out or revoked on a previous-release task).
      const tracking = qualified(schema, SESSION_TRACKING_TABLE);
      const sessionIds = plan.rows.session.map((s) => String(s.id));
      for (let i = 0; i < sessionIds.length; i += BATCH)
        await execute(
          `insert into ${tracking} (id) values ${uuidList(sessionIds.slice(i, i + BATCH), true)} on conflict do nothing`
        );
      const tracked = (await execute(`select id from ${tracking}`)).map((r) =>
        String(r.id)
      );
      const live = new Set(tables.session.map((s) => String(s.id)));
      const gone = vanishedSessions(tracked, live);
      for (let i = 0; i < gone.length; i += BATCH) {
        const ids = gone.slice(i, i + BATCH);
        await execute(
          `delete from ${qualified(schema, 'auth_session')} where id in ${uuidList(ids)}`
        );
        await execute(`delete from ${tracking} where id in ${uuidList(ids)}`);
      }

      const result: SyncResult = {
        mode: initial ? 'initial' : 'incremental',
        cutoverAt: cutover,
        inserted,
        updated,
        sessionsRemoved: gone.length,
        skipped: plan.skipped,
        warnings: plan.warnings,
        finalized: false
      };
      result.finalized =
        !initial &&
        shouldFinalize(
          result,
          await lastBetterAuthChange(execute, schema),
          now()
        );
      const counts = Object.fromEntries(
        SOURCE_TABLES.map((t) => [t, tables[t].length])
      );
      await execute(
        `update ${state} set cutover_at = ?, completed_at = coalesce(completed_at, ?), last_run_at = ?, finalized_at = ?, source_counts = ?::jsonb where id = 'default'`,
        [
          cutover,
          now(),
          now(),
          result.finalized ? now() : null,
          JSON.stringify(counts)
        ]
      );
      return result;
    })
  );
}

export function describeSync(result: SyncResult): string {
  const parts = Object.entries(result.inserted)
    .filter(([, n]) => n > 0)
    .map(([t, n]) => `${t} +${n}`);
  const upd = Object.entries(result.updated)
    .filter(([, n]) => n > 0)
    .map(([t, n]) => `${t} ~${n}`);
  return (
    `Better Auth import (${result.mode}, cutover ${result.cutoverAt.toISOString()}): ` +
    ([...parts, ...upd].join(', ') || 'nothing new') +
    (result.sessionsRemoved
      ? `, ${result.sessionsRemoved} signed-out session(s) removed`
      : '') +
    (result.finalized ? '; Better Auth tables quiet, import finalized' : '')
  );
}

/**
 * Runs the import before the service listens (a failure stops the start, so
 * a deploy that cannot import rolls back instead of serving users without
 * their credentials), then in the background until finalized.
 */
export async function startBetterAuthSync(
  orm: {
    em: { fork: () => unknown };
    config: { get: (key: never) => unknown };
  },
  options: {
    open: (ciphertext: string) => string | null;
    info: (message: string) => void;
    error: (message: string, error: unknown) => void;
    intervalMs?: number;
  }
): Promise<SyncResult | null> {
  const schema =
    (orm.config.get('schema' as never) as string | undefined) || undefined;
  const once = () =>
    // forklaunch-tenancy: allow the Better Auth import copies the IAM service's own auth tables (users, sessions, organizations of every tenant) by design; it never reads business data
    syncBetterAuth(
      getSuperAdminContext(orm.em as EntityManager) as EntityManager,
      {
        open: options.open,
        schema
      }
    );
  const first = await once();
  if (!first) return null;
  options.info(describeSync(first));
  for (const warning of first.warnings)
    options.info(`Better Auth import note: ${warning}`);
  if (first.finalized) return first;
  const timer = setInterval(() => {
    once().then(
      (result) => {
        if (!result) {
          clearInterval(timer);
          return;
        }
        if (
          Object.values(result.inserted).some((n) => n > 0) ||
          result.sessionsRemoved ||
          result.finalized
        )
          options.info(describeSync(result));
        if (result.finalized) clearInterval(timer);
      },
      (error) => options.error('Better Auth import run failed', error)
    );
  }, options.intervalMs ?? INTERVAL_MS);
  timer.unref?.();
  return first;
}

/**
 * Opens Better Auth's field-encrypted columns: the service's ENCRYPTION_KEY
 * (plus LEGACY_ENCRYPTION_KEYS), or BETTER_AUTH_ENCRYPTION_KEY when Better
 * Auth's rows were written under a different key.
 */
export async function betterAuthOpener(
  env: Record<string, string | undefined> = process.env
): Promise<(ciphertext: string) => string | null> {
  const { FieldEncryptor, parseEncryptionKeyList } =
    await import('@forklaunch/core/persistence');
  const key = env.BETTER_AUTH_ENCRYPTION_KEY || env.ENCRYPTION_KEY;
  if (!key)
    throw new Error(
      'ENCRYPTION_KEY (or BETTER_AUTH_ENCRYPTION_KEY) is required to import Better Auth credentials.'
    );
  const encryptor = new FieldEncryptor(key, {
    previousKeys: parseEncryptionKeyList(env.LEGACY_ENCRYPTION_KEYS)
  });
  return (ciphertext) => {
    try {
      return encryptor.decrypt(ciphertext, AUTH_ENCRYPTION_CONTEXT);
    } catch {
      return null;
    }
  };
}
