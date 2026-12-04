import { MikroORM } from '@mikro-orm/libsql';
import { afterAll, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import {
  defineComplianceEntity,
  FieldEncryptor,
  fp,
  getEntityRetention,
  registerEncryptor,
  RetentionDuration,
  withEncryptionContext
} from '../src/persistence';
import { RetentionService } from '../src/services/retentionService';
import type { ComplianceOrm } from '../src/services/complianceDataService';
import type { OpenTelemetryCollector } from '../src/http/telemetry/openTelemetryCollector';
import type { MetricsDefinition } from '../src/http/types/openTelemetryCollector.types';

/**
 * RETENTION COUNTED FROM A FIELD OTHER THAN createdAt.
 *
 * An account must be kept while it is open and removed some time after it is
 * closed. Counting from `createdAt` would delete open accounts, so the policy
 * names the date it counts from (`from: 'deletedAt'`), and rows where that
 * date is null are never due.
 */

const DAY = 24 * 60 * 60 * 1000;
const daysAgo = (n: number) => new Date(Date.now() - n * DAY);

const base = {
  id: fp.integer().primary().autoincrement().compliance('none'),
  createdAt: fp.datetime().compliance('none'),
  retentionAnonymizedAt: fp.datetime().nullable().compliance('none')
};

const ClosedAccount = defineComplianceEntity({
  name: 'RetentionFromAccount',
  retention: {
    duration: RetentionDuration.days(30),
    action: 'delete',
    from: 'deletedAt'
  },
  properties: {
    ...base,
    label: fp.string().compliance('none'),
    deletedAt: fp.datetime().nullable().compliance('none')
  }
});

const ClosedProfile = defineComplianceEntity({
  name: 'RetentionFromProfile',
  retention: {
    duration: RetentionDuration.days(30),
    action: 'anonymize',
    from: 'closedAt'
  },
  properties: {
    ...base,
    label: fp.string().compliance('none'),
    email: fp.string().nullable().compliance('pii'),
    closedAt: fp.datetime().nullable().compliance('none')
  }
});

const Event = defineComplianceEntity({
  name: 'RetentionFromEvent',
  retention: { duration: RetentionDuration.days(30), action: 'delete' },
  properties: {
    ...base,
    label: fp.string().compliance('none')
  }
});

const TENANT = 'retention-from-tenant';
let orm: MikroORM;

const otel = {
  info() {},
  warn() {},
  error() {},
  debug() {}
} as unknown as OpenTelemetryCollector<MetricsDefinition>;

beforeAll(async () => {
  registerEncryptor(new FieldEncryptor('retention-from-test-master-key'));
  orm = await MikroORM.init({
    entities: [ClosedAccount, ClosedProfile, Event],
    dbName: ':memory:',
    allowGlobalContext: true
  });
  await orm.schema.create();
});

beforeEach(async () => {
  const connection = orm.em.getConnection();
  await connection.execute('delete from retention_from_account');
  await connection.execute('delete from retention_from_profile');
  await connection.execute('delete from retention_from_event');
});

afterAll(async () => {
  await orm?.close();
});

const service = () =>
  new RetentionService(orm as unknown as ComplianceOrm, otel);

async function accountLabels() {
  const rows = await orm.em
    .fork()
    .find(ClosedAccount, {}, { orderBy: { id: 'ASC' } });
  return rows.map((row) => row.label);
}

async function eventLabels() {
  const rows = await orm.em.fork().find(Event, {}, { orderBy: { id: 'ASC' } });
  return rows.map((row) => row.label);
}

describe('retention counted from another date (from)', () => {
  it('registers the policy with its from field', () => {
    expect(getEntityRetention('RetentionFromAccount')).toEqual({
      duration: 'P30D',
      action: 'delete',
      from: 'deletedAt'
    });
  });

  it('deletes only rows closed longer than the duration, never open rows', async () => {
    const em = orm.em.fork();
    em.create(ClosedAccount, {
      label: 'open-old',
      createdAt: daysAgo(900),
      deletedAt: null
    });
    em.create(ClosedAccount, {
      label: 'open-new',
      createdAt: daysAgo(1),
      deletedAt: null
    });
    em.create(ClosedAccount, {
      label: 'closed-long-ago',
      createdAt: daysAgo(900),
      deletedAt: daysAgo(45)
    });
    em.create(ClosedAccount, {
      label: 'closed-recently',
      createdAt: daysAgo(900),
      deletedAt: daysAgo(5)
    });
    await em.flush();

    const dry = await service().enforce({
      entities: ['RetentionFromAccount'],
      dryRun: true
    });
    expect(dry.byEntity['RetentionFromAccount']).toEqual({
      deleted: 1,
      anonymized: 0,
      errors: 0
    });
    expect(await accountLabels()).toHaveLength(4);

    const result = await service().enforce({
      entities: ['RetentionFromAccount']
    });
    expect(result.byEntity['RetentionFromAccount']).toEqual({
      deleted: 1,
      anonymized: 0,
      errors: 0
    });
    expect(await accountLabels()).toEqual([
      'open-old',
      'open-new',
      'closed-recently'
    ]);

    // Running again changes nothing: the remaining rows are not due.
    const again = await service().enforce({
      entities: ['RetentionFromAccount']
    });
    expect(again.deleted).toBe(0);
  });

  it('anonymizes only closed rows past the duration', async () => {
    await withEncryptionContext(TENANT, async () => {
      const em = orm.em.fork();
      em.create(ClosedProfile, {
        label: 'open-old',
        createdAt: daysAgo(900),
        email: 'open@example.com',
        closedAt: null
      });
      em.create(ClosedProfile, {
        label: 'closed-long-ago',
        createdAt: daysAgo(10),
        email: 'closed@example.com',
        closedAt: daysAgo(31)
      });
      await em.flush();
    });

    const result = await service().enforce({
      entities: ['RetentionFromProfile'],
      tenantIds: [TENANT]
    });
    expect(result.byEntity['RetentionFromProfile']).toEqual({
      deleted: 0,
      anonymized: 1,
      errors: 0
    });

    await withEncryptionContext(TENANT, async () => {
      const rows = await orm.em
        .fork()
        .find(ClosedProfile, {}, { orderBy: { id: 'ASC' } });
      const byLabel = Object.fromEntries(rows.map((row) => [row.label, row]));
      expect(byLabel['open-old'].email?.deanon).toBe('open@example.com');
      expect(byLabel['open-old'].retentionAnonymizedAt).toBeNull();
      expect(byLabel['closed-long-ago'].email).toBeNull();
      expect(byLabel['closed-long-ago'].retentionAnonymizedAt).toBeInstanceOf(
        Date
      );
    });
  });

  it('still counts from createdAt when from is not given', async () => {
    const em = orm.em.fork();
    em.create(Event, { label: 'old', createdAt: daysAgo(31) });
    em.create(Event, { label: 'new', createdAt: daysAgo(29) });
    await em.flush();

    const result = await service().enforce({
      entities: ['RetentionFromEvent']
    });
    expect(result.byEntity['RetentionFromEvent']).toEqual({
      deleted: 1,
      anonymized: 0,
      errors: 0
    });
    expect(await eventLabels()).toEqual(['new']);
  });
});

describe('from is validated when the entity is defined', () => {
  it('rejects a from property the entity does not have', () => {
    expect(() =>
      defineComplianceEntity({
        name: 'RetentionFromMissing',
        retention: {
          duration: 'P30D',
          action: 'delete',
          // @ts-expect-error -- not a property of this entity
          from: 'closedAt'
        },
        properties: {
          id: fp.integer().primary().compliance('none'),
          createdAt: fp.datetime().compliance('none')
        }
      })
    ).toThrow(/counting from 'closedAt', but no 'closedAt' property/);
  });

  it('rejects counting from an encrypted property', () => {
    expect(() =>
      defineComplianceEntity({
        name: 'RetentionFromEncrypted',
        retention: { duration: 'P30D', action: 'delete', from: 'closedAt' },
        properties: {
          id: fp.integer().primary().compliance('none'),
          closedAt: fp.datetime().nullable().compliance('pii')
        }
      })
    ).toThrow(/classified 'pii'/);
  });

  it('does not require createdAt when counting from another date', () => {
    expect(() =>
      defineComplianceEntity({
        name: 'RetentionFromNoCreatedAt',
        retention: { duration: 'P30D', action: 'delete', from: 'deletedAt' },
        properties: {
          id: fp.integer().primary().compliance('none'),
          deletedAt: fp.datetime().nullable().compliance('none')
        }
      })
    ).not.toThrow();
  });
});
