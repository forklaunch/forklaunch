/**
 * Payment links and checkout sessions were read from the cache alone. The
 * cache entry expires (an hour by default) while a payment link lives for
 * months and Stripe keeps a checkout session open for 24 hours, so a read,
 * update or settle after that failed even with the database backup on.
 */
import { defineComplianceEntity, fp } from '@forklaunch/core/persistence';
import { MikroORM } from '@mikro-orm/sqlite';
import { BaseCheckoutSessionService } from '../services/checkoutSession.service';
import { BasePaymentLinkService } from '../services/paymentLink.service';

const Row = (name: string) =>
  defineComplianceEntity({
    name,
    properties: {
      id: fp.uuid().primary().compliance('none'),
      status: fp.string().compliance('none'),
      providerFields: fp.json<{ id: string }>().nullable().compliance('none')
    }
  });
const LinkRow = Row('LinkRow');
const SessionRow = Row('SessionRow');

const noopOtel = { info: () => {}, warn: () => {}, error: () => {}, debug: () => {} };

/** In-memory TtlCache stand-in; a miss throws, like RedisTtlCache. */
function memoryCache() {
  const store = new Map<string, unknown>();
  return {
    store,
    putRecord: async ({ key, value }: { key: string; value: unknown }) => {
      store.set(key, value);
    },
    readRecord: async (key: string) => {
      if (!store.has(key)) throw new Error(`Record not found for key: ${key}`);
      return { key, value: store.get(key), ttlMilliseconds: 1000 };
    },
    deleteRecord: async (key: string) => {
      store.delete(key);
    },
    getTtlMilliseconds: () => 1000
  };
}

const toDto = async (row: { id: string; status: string; providerFields: unknown }) => ({
  id: row.id,
  status: row.status,
  stripeFields: row.providerFields,
  expiresAt: new Date(Date.now() + 60_000)
});

describe('cache miss falls back to the database backup', () => {
  let orm: Awaited<ReturnType<typeof MikroORM.init>>;
  const LINK = '0b7d6f1c-2a4e-4c1e-9a55-1f6a3c2b9d10';
  const SESSION = '1f6a3c2b-9d10-4c1e-9a55-0b7d6f1c2a4e';

  beforeAll(async () => {
    orm = await MikroORM.init({ dbName: ':memory:', entities: [LinkRow, SessionRow], allowGlobalContext: true });
    await orm.schema.create();
    const em = orm.em.fork();
    em.create(LinkRow, { id: LINK, status: 'CREATED', providerFields: { id: 'plink_1' } });
    em.create(SessionRow, { id: SESSION, status: 'CREATED', providerFields: { id: 'cs_1' } });
    await em.flush();
  });

  afterAll(async () => {
    await orm.close();
  });

  const links = (cache: ReturnType<typeof memoryCache>, enableDatabaseBackup: boolean) =>
    new BasePaymentLinkService(orm.em.fork(), cache as never, noopOtel as never, null as never, { PaymentLinkMapper: { entity: LinkRow, toDto } } as never, { enableDatabaseBackup });

  const sessions = (cache: ReturnType<typeof memoryCache>, enableDatabaseBackup: boolean) =>
    new BaseCheckoutSessionService(orm.em.fork(), cache as never, noopOtel as never, null as never, { CheckoutSessionMapper: { entity: SessionRow, toDto } } as never, { enableDatabaseBackup });

  test('an expired payment link is read from the database and cached again', async () => {
    const cache = memoryCache();
    const link = await links(cache, true).getPaymentLink({ id: LINK });
    expect(link).toMatchObject({ id: LINK, stripeFields: { id: 'plink_1' } });
    expect([...cache.store.keys()].some((k) => k.includes(LINK))).toBe(true);
  });

  test('without the database backup a miss is still "not found"', async () => {
    await expect(links(memoryCache(), false).getPaymentLink({ id: LINK })).rejects.toThrow('Payment link not found');
    await expect(links(memoryCache(), true).getPaymentLink({ id: '00000000-0000-4000-8000-000000000000' })).rejects.toThrow('Payment link not found');
  });

  test('an expired checkout session is read from the database', async () => {
    const cache = memoryCache();
    const session = await sessions(cache, true).getCheckoutSession({ id: SESSION });
    expect(session).toMatchObject({ id: SESSION });
    await expect(sessions(memoryCache(), false).getCheckoutSession({ id: SESSION })).rejects.toThrow('Session not found');
  });
});
