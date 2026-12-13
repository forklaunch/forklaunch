import { MikroORM, type EntityManager } from '@mikro-orm/libsql';
import { afterAll, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { RetentionService } from '../src/services/retentionService';
import type { ComplianceOrm } from '../src/services/complianceDataService';
import {
  defineComplianceEntity,
  fp,
  RetentionDuration,
  getSuperAdminContext,
  MissingTenantContextError,
  setupTenantFilter,
  withoutTenantScope,
  wrapEmWithTenantContext
} from '../src/persistence';

/**
 * THE TENANT FILTER FAILS CLOSED, THROUGH A REAL ENTITY MANAGER.
 *
 * With no tenant bound, the filter used to drop its condition, so a request
 * that forgot to bind one read every tenant's rows. It now throws, and work
 * that is cross-tenant by design says so with `withoutTenantScope(reason, fn)`
 * or `getSuperAdminContext(em)`.
 */

const Note = defineComplianceEntity({
  name: 'FailClosedNote',
  properties: {
    id: fp.integer().primary().autoincrement().compliance('none'),
    organizationId: fp.string().compliance('none'),
    title: fp.string().compliance('none')
  }
});

const Plan = defineComplianceEntity({
  name: 'FailClosedPlan',
  properties: {
    id: fp.integer().primary().autoincrement().compliance('none'),
    title: fp.string().compliance('none')
  }
});

const Log = defineComplianceEntity({
  name: 'FailClosedLog',
  retention: { duration: RetentionDuration.days(30), action: 'delete' },
  properties: {
    id: fp.integer().primary().autoincrement().compliance('none'),
    organizationId: fp.string().compliance('none'),
    createdAt: fp.datetime().compliance('none'),
    retentionAnonymizedAt: fp.datetime().nullable().compliance('none')
  }
});

let orm: MikroORM;

/** What a DI factory hands a request. */
const requestEm = (tenantId: string | undefined): EntityManager =>
  wrapEmWithTenantContext(orm.em.fork(), tenantId) as EntityManager;

beforeAll(async () => {
  orm = await MikroORM.init({
    entities: [Note, Plan, Log],
    dbName: ':memory:',
    allowGlobalContext: true
  });
  setupTenantFilter(orm, { logger: { info: () => undefined } });
  await orm.schema.create();
});

beforeEach(async () => {
  const connection = orm.em.getConnection();
  await connection.execute('delete from fail_closed_note');
  await connection.execute('delete from fail_closed_plan');
  await connection.execute(
    "insert into fail_closed_note (organization_id, title) values ('org-a', 'a1'), ('org-a', 'a2'), ('org-b', 'b1')"
  );
  await connection.execute(
    "insert into fail_closed_plan (title) values ('free')"
  );
});

afterAll(async () => {
  await orm?.close();
});

describe('tenant filter fails closed', () => {
  it('scopes queries to the bound tenant', async () => {
    const notes = await requestEm('org-a').find(Note, {});
    expect(notes.map((n) => n.title).sort()).toEqual(['a1', 'a2']);
    expect(await requestEm('org-b').count(Note, {})).toBe(1);
  });

  it('throws on a tenant-scoped query when no tenant is bound', async () => {
    await expect(requestEm(undefined).find(Note, {})).rejects.toThrow(
      MissingTenantContextError
    );
    await expect(orm.em.fork().count(Note, {})).rejects.toThrow(
      MissingTenantContextError
    );
    await expect(
      orm.em.fork().nativeDelete(Note, { title: 'b1' })
    ).rejects.toThrow(MissingTenantContextError);
    // Nothing was deleted.
    expect(
      await withoutTenantScope('test: verify', () =>
        orm.em.fork().count(Note, {})
      )
    ).toBe(3);
  });

  it('leaves entities without a tenant column alone', async () => {
    const plans = await orm.em.fork().find(Plan, {});
    expect(plans.map((p) => p.title)).toEqual(['free']);
  });

  it('reads every tenant inside withoutTenantScope', async () => {
    const notes = await withoutTenantScope(
      'test: background job across tenants',
      async () => {
        await new Promise((resolve) => setTimeout(resolve, 1));
        return orm.em.fork().find(Note, {});
      }
    );
    expect(notes).toHaveLength(3);
  });

  it('keeps a bound tenant inside withoutTenantScope', async () => {
    const notes = await withoutTenantScope('test: nested', () =>
      requestEm('org-b').find(Note, {})
    );
    expect(notes.map((n) => n.title)).toEqual(['b1']);
  });

  it('reads every tenant through getSuperAdminContext', async () => {
    expect(await getSuperAdminContext(orm.em.fork()).count(Note, {})).toBe(3);
  });
});

describe('retention under the fail-closed filter', () => {
  const quietOtel = {
    info: () => undefined,
    warn: () => undefined,
    error: () => undefined,
    debug: () => undefined
  } as never;
  const old = new Date(Date.now() - 90 * 24 * 60 * 60 * 1000);

  async function seedLogs() {
    const connection = orm.em.getConnection();
    await connection.execute('delete from fail_closed_log');
    for (const org of ['org-a', 'org-a', 'org-b']) {
      await connection.execute(
        'insert into fail_closed_log (organization_id, created_at) values (?, ?)',
        [org, old]
      );
    }
  }
  const remaining = () =>
    withoutTenantScope('test: verify', () =>
      orm.em.fork().find(Log, {}, { orderBy: { id: 'asc' } })
    );

  it('sweeps one tenant when a tenant is named', async () => {
    await seedLogs();
    const service = new RetentionService(
      orm as unknown as ComplianceOrm,
      quietOtel
    );
    const result = await service.enforce({
      tenantIds: ['org-a'],
      entities: ['FailClosedLog']
    });
    expect(result.errors).toBe(0);
    expect(result.deleted).toBe(2);
    expect((await remaining()).map((l) => l.organizationId)).toEqual(['org-b']);
  });

  it('sweeps every tenant, by explicit opt-out, when none is named', async () => {
    await seedLogs();
    const service = new RetentionService(
      orm as unknown as ComplianceOrm,
      quietOtel
    );
    const result = await service.enforce({ entities: ['FailClosedLog'] });
    expect(result.errors).toBe(0);
    expect(result.deleted).toBe(3);
    expect(await remaining()).toEqual([]);
  });
});
