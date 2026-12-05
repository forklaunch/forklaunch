/**
 * A payment link made outside this service (the Dashboard, the app's own
 * Stripe calls) reaches it only through webhooks: `payment_link.created`
 * stores it, and `payment_link.updated` has to find that stored link again by
 * Stripe's `plink_…` id.
 *
 * The lookup is the cache alias and then the stored row's `providerFields.id`.
 * The webhook used to store the link without Stripe's object and without the
 * alias, so neither could match: every later `payment_link.updated` for the
 * link was skipped as "not created by this service" and the stored link went
 * stale. With mappers that require `providerFields` (the billing-stripe app's
 * do), the row could not be stored at all.
 *
 * These tests run the real webhook, Stripe and base payment link services
 * against SQLite, with mappers shaped like the billing-stripe app's.
 */
import { defineComplianceEntity, fp } from '@forklaunch/core/persistence';
import { EntityManager } from '@mikro-orm/core';
import { MikroORM } from '@mikro-orm/sqlite';
import Stripe from 'stripe';
import { v4 } from 'uuid';
import { StripePaymentLinkService } from '../services/paymentLink.service';
import { StripeWebhookService } from '../services/webhook.service';

const StripeWebhookEvent = defineComplianceEntity({
  name: 'StripeWebhookEvent',
  properties: {
    id: fp
      .uuid()
      .primary()
      .onCreate(() => v4())
      .compliance('none'),
    stripeId: fp.string().compliance('none'),
    idempotencyKey: fp.string().nullable().compliance('none'),
    eventType: fp.string().compliance('none'),
    eventData: fp.json<unknown>().compliance('none')
  }
});

// Like the billing-stripe app's PaymentLink: a generated local id, and a
// required provider object.
const PaymentLink = defineComplianceEntity({
  name: 'PaymentLink',
  properties: {
    id: fp
      .uuid()
      .primary()
      .onCreate(() => v4())
      .compliance('none'),
    amount: fp.double().compliance('none'),
    paymentMethods: fp.json<string[]>().compliance('none'),
    currency: fp.string().compliance('none'),
    status: fp.string().compliance('none'),
    providerFields: fp.json<{ id: string }>().compliance('none')
  }
});

type LinkRow = {
  id: string;
  amount: number;
  paymentMethods: string[];
  currency: string;
  status: string;
  providerFields: { id: string } & Record<string, unknown>;
};

const noopOtel = {
  info: () => {},
  warn: () => {},
  error: () => {},
  debug: () => {},
  log: () => {}
};

/** In-memory TtlCache stand-in; a miss throws, like RedisTtlCache. */
function memoryCache() {
  const store = new Map<string, unknown>();
  return {
    store,
    putRecord: async ({ key, value }: { key: string; value: unknown }) => {
      store.set(key, structuredClone(value));
    },
    readRecord: async (key: string) => {
      if (!store.has(key)) throw new Error(`Record not found for key: ${key}`);
      return {
        key,
        value: structuredClone(store.get(key)),
        ttlMilliseconds: 1000
      };
    },
    deleteRecord: async (key: string) => {
      store.delete(key);
    },
    listKeys: async (prefix: string) =>
      [...store.keys()].filter((key) => key.startsWith(prefix)),
    getTtlMilliseconds: () => 1000
  };
}

// The billing-stripe app's mapper shapes (domain/mappers/paymentLink.mappers.ts).
const mappers = {
  PaymentLinkMapper: {
    entity: PaymentLink,
    toDto: async (entity: LinkRow) => ({
      id: entity.id,
      amount: Number(entity.amount),
      paymentMethods: entity.paymentMethods,
      currency: entity.currency,
      status: entity.status,
      stripeFields: entity.providerFields
    })
  },
  CreatePaymentLinkMapper: {
    toEntity: async (
      dto: Omit<LinkRow, 'id' | 'providerFields'>,
      em: EntityManager,
      providerFields: LinkRow['providerFields']
    ) =>
      em.create(PaymentLink, {
        amount: dto.amount,
        paymentMethods: dto.paymentMethods,
        currency: dto.currency,
        status: dto.status,
        providerFields
      } as never)
  },
  UpdatePaymentLinkMapper: {
    toEntity: async (
      dto: Partial<LinkRow> & { id: string; stripeFields?: unknown },
      em: EntityManager,
      providerFields: LinkRow['providerFields']
    ) => {
      // eslint-disable-next-line @typescript-eslint/no-unused-vars
      const { stripeFields, ...rest } = dto;
      const entity = await em.findOneOrFail(PaymentLink, { id: rest.id });
      em.assign(entity, { ...rest, providerFields } as never);
      return entity;
    }
  }
};

const stripeEvent = (id: string, type: string, object: unknown) =>
  ({
    id,
    type,
    request: { id: null, idempotency_key: null },
    data: { object }
  }) as unknown as Stripe.Event;

const dashboardLink = (extra: Record<string, unknown> = {}) => ({
  id: 'plink_dashboard',
  object: 'payment_link',
  livemode: false,
  active: true,
  currency: 'USD',
  payment_method_types: ['card'],
  line_items: { data: [{ amount_total: 20 }, { amount_total: 30 }] },
  ...extra
});

describe('payment links made outside this service', () => {
  let orm: Awaited<ReturnType<typeof MikroORM.init>>;

  beforeEach(async () => {
    orm = await MikroORM.init({
      dbName: ':memory:',
      entities: [StripeWebhookEvent, PaymentLink],
      allowGlobalContext: true
    });
    await orm.schema.create();
  });

  afterEach(async () => {
    await orm.close();
  });

  const build = (enableDatabaseBackup: boolean) => {
    const cache = memoryCache();
    const em = orm.em.fork();
    const paymentLinks = new StripePaymentLinkService(
      // these webhook paths never call Stripe
      null as unknown as Stripe,
      em,
      cache as never,
      noopOtel as never,
      null as never,
      mappers as never,
      { enableDatabaseBackup }
    );
    const webhook = new StripeWebhookService(
      null as unknown as Stripe,
      orm.em.fork(),
      null as never,
      noopOtel as never,
      null as never,
      null as never,
      paymentLinks as never,
      null as never,
      null as never,
      { USER: 'user', ORGANIZATION: 'organization' } as never,
      StripeWebhookEvent
    );
    return { cache, paymentLinks, webhook };
  };

  const rows = () =>
    orm.em.fork().find(PaymentLink, {}) as unknown as Promise<LinkRow[]>;

  test('payment_link.updated updates a link that payment_link.created stored', async () => {
    const { webhook, paymentLinks } = build(true);

    await webhook.handleWebhookEvent(
      stripeEvent('evt_1', 'payment_link.created', dashboardLink())
    );
    let stored = await rows();
    expect(stored).toHaveLength(1);
    expect(stored[0]).toMatchObject({
      status: 'CREATED',
      amount: 50,
      providerFields: { id: 'plink_dashboard' }
    });
    // found again by Stripe's id, under its own local id
    expect(stored[0].id).not.toBe('plink_dashboard');
    expect(await paymentLinks.localIdFor('plink_dashboard')).toBe(stored[0].id);

    await webhook.handleWebhookEvent(
      stripeEvent(
        'evt_2',
        'payment_link.updated',
        dashboardLink({
          active: false,
          line_items: { data: [{ amount_total: 70 }] }
        })
      )
    );
    stored = await rows();
    expect(stored).toHaveLength(1);
    expect(stored[0]).toMatchObject({
      status: 'UPDATED',
      amount: 70,
      // the stored provider object is Stripe's latest, and keeps its id
      providerFields: { id: 'plink_dashboard', active: false }
    });
  });

  test('the stored link is still found once its cache entries have expired', async () => {
    const { webhook, cache, paymentLinks } = build(true);
    await webhook.handleWebhookEvent(
      stripeEvent('evt_1', 'payment_link.created', dashboardLink())
    );
    cache.store.clear();

    const [{ id }] = await rows();
    expect(await paymentLinks.localIdFor('plink_dashboard')).toBe(id);
    await webhook.handleWebhookEvent(
      stripeEvent('evt_2', 'payment_link.updated', dashboardLink())
    );
    expect(await rows()).toMatchObject([{ id, status: 'UPDATED' }]);
  });

  test('a second payment_link.created for the same link is not stored again', async () => {
    const { webhook } = build(true);
    await webhook.handleWebhookEvent(
      stripeEvent('evt_1', 'payment_link.created', dashboardLink())
    );
    await webhook.handleWebhookEvent(
      stripeEvent('evt_2', 'payment_link.created', dashboardLink())
    );
    expect(await rows()).toHaveLength(1);
  });

  test('without the database backup the cache alias finds the stored link', async () => {
    const { webhook, cache, paymentLinks } = build(false);
    await webhook.handleWebhookEvent(
      stripeEvent('evt_1', 'payment_link.created', dashboardLink())
    );
    const localId = await paymentLinks.localIdFor('plink_dashboard');
    expect(localId).toEqual(expect.any(String));
    // the alias never shares the records' key prefix, which list calls scan
    expect([...cache.store.keys()].sort()).toEqual(
      [
        `payment_link:${localId}`,
        'stripe_id_alias:payment_link:plink_dashboard'
      ].sort()
    );
  });

  test('payment_link.updated for a link never stored is still skipped', async () => {
    const { webhook } = build(true);
    await expect(
      webhook.handleWebhookEvent(
        stripeEvent(
          'evt_1',
          'payment_link.updated',
          dashboardLink({ id: 'plink_never_seen' })
        )
      )
    ).resolves.not.toThrow();
    expect(await rows()).toHaveLength(0);
  });
});
