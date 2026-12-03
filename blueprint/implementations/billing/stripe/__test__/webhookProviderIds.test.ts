/**
 * Checkout sessions and payment links are stored under a local id, with
 * Stripe's `cs_…` / `plink_…` id inside `providerFields`. Stripe events carry
 * only Stripe's id. Before this, the webhook passed it straight to services
 * keyed by the local id, so `checkout.session.completed` could never find its
 * session and failed on every delivery, `payment_link.updated` never matched,
 * and `payment_link.created` (also sent for links this service made) stored
 * every link a second time.
 */
import { defineComplianceEntity, fp } from '@forklaunch/core/persistence';
import { MikroORM } from '@mikro-orm/sqlite';
import Stripe from 'stripe';
import { v4 } from 'uuid';
import { StripeWebhookService } from '../services/webhook.service';
import {
  localIdFor,
  rememberLocalId,
  stripeErrorReason,
  withPaymentMethodTypes
} from '../utils/providerIds';

const StripeWebhookEvent = defineComplianceEntity({
  name: 'StripeWebhookEvent',
  properties: {
    id: fp.uuid().primary().onCreate(() => v4()).compliance('none'),
    stripeId: fp.string().compliance('none'),
    idempotencyKey: fp.string().nullable().compliance('none'),
    eventType: fp.string().compliance('none'),
    eventData: fp.json<unknown>().compliance('none')
  }
});

const StoredLink = defineComplianceEntity({
  name: 'StoredLink',
  properties: {
    id: fp.uuid().primary().compliance('none'),
    providerFields: fp.json<{ id: string }>().compliance('none')
  }
});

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

type Call = { method: string; args: unknown[] };

const stripeEvent = (id: string, type: string, object: unknown) =>
  ({ id, type, request: { id: null, idempotency_key: null }, data: { object } }) as unknown as Stripe.Event;

describe('Stripe ids in checkout session and payment link events', () => {
  let orm: Awaited<ReturnType<typeof MikroORM.init>>;

  beforeAll(async () => {
    orm = await MikroORM.init({
      dbName: ':memory:',
      entities: [StripeWebhookEvent, StoredLink],
      allowGlobalContext: true
    });
    await orm.schema.create();
  });

  afterAll(async () => {
    await orm.close();
  });

  const makeService = (known: Record<string, string>) => {
    const calls: Call[] = [];
    const record = (method: string) => async (...args: unknown[]) => {
      calls.push({ method, args });
      return {};
    };
    const localIdFor = async (stripeId: string) => known[stripeId];
    const service = new StripeWebhookService(
      null as unknown as Stripe,
      orm.em.fork(),
      null as never,
      noopOtel as never,
      null as never,
      {
        localIdFor,
        handleCheckoutSuccess: record('handleCheckoutSuccess'),
        handleCheckoutFailure: record('handleCheckoutFailure')
      } as never,
      {
        localIdFor,
        rememberLocalId: record('rememberLocalId'),
        basePaymentLinkService: {
          createPaymentLink: async (...args: unknown[]) => {
            calls.push({ method: 'createPaymentLink', args });
            return { id: 'local-link-new' };
          },
          updatePaymentLink: record('updatePaymentLink')
        }
      } as never,
      null as never,
      null as never,
      { USER: 'user', ORGANIZATION: 'organization' } as never,
      StripeWebhookEvent
    );
    return { service, calls };
  };

  test('checkout.session.completed settles our session by its local id', async () => {
    const { service, calls } = makeService({ cs_live_1: 'local-session-1' });
    await service.handleWebhookEvent(
      stripeEvent('evt_cs_1', 'checkout.session.completed', { id: 'cs_live_1' })
    );
    expect(calls).toEqual([{ method: 'handleCheckoutSuccess', args: [{ id: 'local-session-1' }] }]);
  });

  test('checkout.session.expired fails our session by its local id', async () => {
    const { service, calls } = makeService({ cs_live_2: 'local-session-2' });
    await service.handleWebhookEvent(
      stripeEvent('evt_cs_2', 'checkout.session.expired', { id: 'cs_live_2' })
    );
    expect(calls).toEqual([{ method: 'handleCheckoutFailure', args: [{ id: 'local-session-2' }] }]);
  });

  test('a session this service did not create is skipped, not an error', async () => {
    const { service, calls } = makeService({});
    await expect(
      service.handleWebhookEvent(
        stripeEvent('evt_cs_3', 'checkout.session.completed', { id: 'cs_from_a_payment_link' })
      )
    ).resolves.not.toThrow();
    expect(calls).toEqual([]);
  });

  test('payment_link.created for a link we made is not stored again', async () => {
    const { service, calls } = makeService({ plink_ours: 'local-link-1' });
    await service.handleWebhookEvent(
      stripeEvent('evt_pl_1', 'payment_link.created', { id: 'plink_ours', payment_method_types: ['card'], currency: 'usd' })
    );
    expect(calls).toEqual([]);
  });

  test('payment_link.created for a link made elsewhere is stored', async () => {
    const { service, calls } = makeService({});
    await service.handleWebhookEvent(
      stripeEvent('evt_pl_2', 'payment_link.created', { id: 'plink_dashboard', payment_method_types: ['card'], currency: 'usd' })
    );
    // stored with Stripe's object, then remembered by its Stripe id
    expect(calls.map((c) => c.method)).toEqual(['createPaymentLink', 'rememberLocalId']);
    expect(calls[0].args[1]).toMatchObject({ id: 'plink_dashboard' });
    expect(calls[1].args).toEqual(['plink_dashboard', 'local-link-new']);
  });

  test('payment_link.updated updates our link by its local id, skips others', async () => {
    const { service, calls } = makeService({ plink_ours: 'local-link-1' });
    await service.handleWebhookEvent(
      stripeEvent('evt_pl_3', 'payment_link.updated', { id: 'plink_ours', payment_method_types: ['card'], currency: 'usd' })
    );
    await service.handleWebhookEvent(
      stripeEvent('evt_pl_4', 'payment_link.updated', { id: 'plink_unknown', payment_method_types: ['card'], currency: 'usd' })
    );
    expect(calls.map((c) => [c.method, (c.args[0] as { id: string }).id])).toEqual([['updatePaymentLink', 'local-link-1']]);
    // updated with Stripe's object, so the stored provider object keeps its id
    expect(calls[0].args[1]).toMatchObject({ id: 'plink_ours' });
  });

  test('localIdFor: the alias written at creation, then the stored row', async () => {
    const cache = memoryCache();
    await rememberLocalId(cache as never, 'payment_link', 'plink_cached', 'local-cached');
    expect(await localIdFor(cache as never, 'payment_link', 'plink_cached')).toBe('local-cached');
    // aliases never share the records' key prefix, which list calls scan
    expect([...cache.store.keys()].some((k) => k.startsWith('payment_link') || k.startsWith('checkout_session'))).toBe(false);

    // alias expired: found through providerFields.id when the database backup is on
    const em = orm.em.fork();
    em.create(StoredLink, { id: '6f1c2a4e-0b7d-4c1e-9a55-1f6a3c2b9d10', providerFields: { id: 'plink_stored' } });
    await em.flush();
    expect(await localIdFor(cache as never, 'payment_link', 'plink_stored')).toBeUndefined();
    expect(
      await localIdFor(cache as never, 'payment_link', 'plink_stored', { em: orm.em, entity: StoredLink })
    ).toBe('6f1c2a4e-0b7d-4c1e-9a55-1f6a3c2b9d10');
    expect(
      await localIdFor(cache as never, 'payment_link', 'plink_missing', { em: orm.em, entity: StoredLink })
    ).toBeUndefined();
  });
});

describe('withPaymentMethodTypes', () => {
  test('choosing payment methods opts the request out of Managed Payments', () => {
    expect(withPaymentMethodTypes({ currency: 'usd' }, ['card'])).toEqual({
      currency: 'usd',
      payment_method_types: ['card'],
      managed_payments: { enabled: false }
    });
  });
  test("the caller's own managed_payments setting wins", () => {
    expect(
      withPaymentMethodTypes({ managed_payments: { enabled: true } }, ['card'])
    ).toEqual({ managed_payments: { enabled: true }, payment_method_types: ['card'] });
  });
  test('no payment methods: Stripe chooses, nothing added', () => {
    expect(withPaymentMethodTypes({ currency: 'usd' }, [])).toEqual({ currency: 'usd' });
  });
});

describe('stripeErrorReason', () => {
  test("names Stripe's type, code and message", () => {
    const error = new Stripe.errors.StripeInvalidRequestError({
      type: 'invalid_request_error',
      code: 'parameter_unknown',
      message: 'Unsupported parameter: payment_method_types'
    } as never);
    expect(stripeErrorReason(error)).toBe(
      `${error.type} · parameter_unknown · Unsupported parameter: payment_method_types`
    );
    expect(stripeErrorReason(new Error('plain'))).toBe('plain');
  });
});
