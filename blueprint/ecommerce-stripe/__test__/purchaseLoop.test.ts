import { randomUUID } from 'crypto';
import {
  cleanupTestDatabase,
  setupTestDatabase,
  signTestRequest,
  TestSetupResult
} from './test-utils';

/** Narrows a `{ code, response }` SDK result to its 200 branch, or fails the test with the actual body. */
function expectOk<T extends { code: number; response: unknown }>(
  result: T
): Extract<T, { code: 200 }> {
  if (result.code !== 200) {
    throw new Error(
      `expected 200, got ${result.code}: ${JSON.stringify(result.response)}`
    );
  }
  return result as Extract<T, { code: 200 }>;
}

/**
 * Full purchase-loop E2E test: catalog-import -> cart -> order -> full
 * state-machine transition chain -> illegal transition rejected.
 *
 * Requires a container runtime (Docker) for the Postgres testcontainer —
 * this could not be executed in the sandbox this was authored in (no
 * container runtime available there; confirmed the repo's existing
 * billing-stripe e2e tests fail identically in that environment, for the
 * same environmental reason, unrelated to this test's correctness).
 *
 * The flow below was verified live against a real running server + real
 * Postgres database before being encoded here — see
 * ecommerce-stripe/purchase-loop-verify.ts for that verification script
 * and its output.
 */
// One set of containers for the whole file: the module's container caches
// its Redis and database clients, so a second setup after a cleanup would
// leave them pointing at stopped containers.
let setup: TestSetupResult;

beforeAll(async () => {
  setup = await setupTestDatabase();
});

afterAll(async () => {
  await cleanupTestDatabase();
});

describe('Purchase Loop E2E Test with PostgreSQL Container', () => {
  it('completes the full purchase loop and rejects an illegal transition', async () => {
    const { importCatalogRoute } =
      await import('../api/routes/catalogImport.routes');
    const { getProductByHandleRoute } =
      await import('../api/routes/product.routes');
    const { listVariantsByProductRoute } =
      await import('../api/routes/variant.routes');
    const { createCartRoute, addCartItemRoute } =
      await import('../api/routes/cart.routes');
    const { createOrderRoute, transitionOrderRoute, getOrderRoute } =
      await import('../api/routes/order.routes');

    const externalId = `e2e-${randomUUID()}`;
    const handle = `e2e-product-${externalId}`;

    // 1. Catalog import — the same idempotent, batched door Guild's
    // migration tooling loads through.
    const importPayload = {
      products: [
        {
          externalId,
          handle,
          title: 'E2E Test Product',
          variants: [
            {
              externalId: `${externalId}-v1`,
              title: 'Default',
              priceCents: 2500,
              initialStock: 10
            }
          ]
        }
      ]
    };
    const importResponse = await importCatalogRoute.sdk.importCatalog({
      body: importPayload,
      headers: { authorization: signTestRequest('POST', '/', importPayload) }
    });
    expect(importResponse.code).toBe(200);
    expect(importResponse.response).toMatchObject({
      productsImported: 1,
      variantsImported: 1
    });

    // 2. Locate the created product + variant.
    const productResponse = expectOk(
      await getProductByHandleRoute.sdk.getProductByHandle({
        params: { handle },
        headers: { authorization: signTestRequest('GET', `/handle/${handle}`) }
      })
    );
    const productId = productResponse.response.id;

    const variantsResponse = expectOk(
      await listVariantsByProductRoute.sdk.listVariantsByProduct({
        params: { productId },
        headers: {
          authorization: signTestRequest('GET', `/product/${productId}`)
        }
      })
    );
    const variantId = variantsResponse.response[0].id;

    // 3. Cart: create, add item.
    const cartResponse = expectOk(
      await createCartRoute.sdk.createCart({
        body: { customerId: 'e2e-customer-1' },
        headers: {
          authorization: signTestRequest('POST', '/', {
            customerId: 'e2e-customer-1'
          })
        }
      })
    );
    const cartId = cartResponse.response.id;
    // customerId is pii (encrypted at rest); the DTO still carries the plaintext.
    expect(cartResponse.response.customerId).toBe('e2e-customer-1');
    const [storedCart] = await setup
      .orm!.em.getConnection()
      .execute<{ customer_id: string }[]>(
        'select customer_id from cart where id = ?',
        [cartId]
      );
    expect(storedCart.customer_id).not.toContain('e2e-customer-1');
    // Queryable: a customer's carts are still found by plain value.
    const { withEncryptionContext } =
      await import('@forklaunch/core/persistence');
    const { Cart } = await import('../persistence/entities/cart.entity');
    const { STORE_ENCRYPTION_TENANT } =
      await import('../domain/utils/storeEncryptionTenant.util');
    const customerCarts = await withEncryptionContext(
      STORE_ENCRYPTION_TENANT,
      () => setup.orm!.em.fork().find(Cart, { customerId: 'e2e-customer-1' })
    );
    expect(customerCarts.map((cart) => cart.id)).toEqual([cartId]);

    const addItemBody = { cartId, variantId, quantity: 2 };
    const addItemResponse = await addCartItemRoute.sdk.addCartItem({
      body: addItemBody,
      headers: { authorization: signTestRequest('POST', '/items', addItemBody) }
    });
    expect(addItemResponse.code).toBe(200);

    // 4. Order: create from the cart's items.
    const createOrderBody = {
      customerId: 'e2e-customer-1',
      items: [{ variantId, quantity: 2, unitPriceCents: 2500 }],
      shippingAddress: {
        name: 'E2E Customer',
        line1: '123 Test St',
        city: 'Testville',
        state: 'CA',
        postalCode: '90001',
        country: 'US'
      },
      subtotalCents: 5000,
      discountCents: 0,
      taxCents: 400,
      taxBreakdown: [{ jurisdiction: 'CA', taxCents: 400 }],
      shippingCents: 0,
      giftCardCents: 0,
      totalCents: 5400
    };
    const orderResponse = expectOk(
      await createOrderRoute.sdk.createOrder({
        body: createOrderBody,
        headers: {
          authorization: signTestRequest('POST', '/', createOrderBody)
        }
      })
    );
    expect(orderResponse.response.status).toBe('pending');
    const orderId = orderResponse.response.id;

    // 5. Full legal transition chain.
    const transitions = ['paid', 'fulfilled', 'shipped', 'delivered'] as const;
    for (const to of transitions) {
      const transitionBody = { to };
      const transitionResponse = expectOk(
        await transitionOrderRoute.sdk.transitionOrder({
          params: { id: orderId },
          body: transitionBody,
          headers: {
            authorization: signTestRequest(
              'PUT',
              `/${orderId}/transition`,
              transitionBody
            )
          }
        })
      );
      expect(transitionResponse.response.status).toBe(to);
    }

    // 6. One illegal transition must be rejected — delivered has no legal
    // next state.
    const illegalBody: { to: (typeof transitions)[number] } = { to: 'paid' };
    const illegalResponse = await transitionOrderRoute.sdk.transitionOrder({
      params: { id: orderId },
      body: illegalBody,
      headers: {
        authorization: signTestRequest(
          'PUT',
          `/${orderId}/transition`,
          illegalBody
        )
      }
    });
    expect(illegalResponse.code).toBe(400);

    // 7. Final state confirms the rejected transition had no effect.
    const finalResponse = expectOk(
      await getOrderRoute.sdk.getOrder({
        params: { id: orderId },
        headers: { authorization: signTestRequest('GET', `/${orderId}`) }
      })
    );
    expect(finalResponse.response.status).toBe('delivered');
  });
});

/**
 * Payments through the ForkLaunch gateway: Stripe's events reach the service
 * as platform events (api/platformEvents/payments.ts), not on its own
 * /webhook/stripe route. Say a shopper pays a hosted Checkout page for a
 * $54.00 order: checkout.session.completed must move that order to PAID,
 * exactly once, and only when the session matches what the shop stored.
 */
describe('Gateway payment events mark ecommerce orders paid', () => {
  /** A PENDING order for one variant, created through the module's own routes. */
  async function pendingOrder(totalCents: number): Promise<string> {
    const { importCatalogRoute } =
      await import('../api/routes/catalogImport.routes');
    const { listVariantsByProductRoute } =
      await import('../api/routes/variant.routes');
    const { getProductByHandleRoute } =
      await import('../api/routes/product.routes');
    const { createOrderRoute } = await import('../api/routes/order.routes');

    const externalId = `gw-${randomUUID()}`;
    const handle = `gw-product-${externalId}`;
    const importPayload = {
      products: [
        {
          externalId,
          handle,
          title: 'Gateway Test Product',
          variants: [
            {
              externalId: `${externalId}-v1`,
              title: 'Default',
              priceCents: totalCents,
              initialStock: 10
            }
          ]
        }
      ]
    };
    expect(
      (
        await importCatalogRoute.sdk.importCatalog({
          body: importPayload,
          headers: {
            authorization: signTestRequest('POST', '/', importPayload)
          }
        })
      ).code
    ).toBe(200);
    const product = expectOk(
      await getProductByHandleRoute.sdk.getProductByHandle({
        params: { handle },
        headers: { authorization: signTestRequest('GET', `/handle/${handle}`) }
      })
    );
    const productId = product.response.id;
    const variants = expectOk(
      await listVariantsByProductRoute.sdk.listVariantsByProduct({
        params: { productId },
        headers: {
          authorization: signTestRequest('GET', `/product/${productId}`)
        }
      })
    );
    const body = {
      customerId: `gw-customer-${externalId}`,
      items: [
        {
          variantId: variants.response[0].id,
          quantity: 1,
          unitPriceCents: totalCents
        }
      ],
      shippingAddress: {
        name: 'Gateway Customer',
        line1: '1 Test St',
        city: 'Testville',
        state: 'CA',
        postalCode: '90001',
        country: 'US'
      },
      subtotalCents: totalCents,
      discountCents: 0,
      taxCents: 0,
      taxBreakdown: [],
      shippingCents: 0,
      giftCardCents: 0,
      totalCents
    };
    const order = expectOk(
      await createOrderRoute.sdk.createOrder({
        body,
        headers: { authorization: signTestRequest('POST', '/', body) }
      })
    );
    expect(order.response.status).toBe('pending');
    return order.response.id;
  }

  /** The payment record a hosted Checkout page leaves: the session id is its providerRef. */
  async function checkoutPayment(
    orderId: string,
    amountCents: number
  ): Promise<string> {
    const { Payment } = await import('../persistence/entities/payment.entity');
    const { PaymentStatus } =
      await import('@forklaunch/interfaces-ecommerce/types');
    const sessionId = `cs_test_${randomUUID().replace(/-/g, '')}`;
    const em = setup.orm!.em.fork();
    em.create(Payment, {
      orderId,
      amountCents,
      currency: 'usd',
      status: PaymentStatus.PENDING,
      providerRef: sessionId
    });
    await em.flush();
    return sessionId;
  }

  async function orderStatus(orderId: string) {
    const { ci, tokens } = await import('../bootstrapper');
    const order = await ci.scopedResolver(tokens.OrderService)().getOrder({
      id: orderId
    });
    return { status: order.status, updatedAt: order.updatedAt };
  }

  async function paymentStatus(sessionId: string) {
    const { Payment } = await import('../persistence/entities/payment.entity');
    const payment = await setup.orm!.em.fork().findOneOrFail(Payment, {
      providerRef: sessionId
    });
    return payment.status;
  }

  function sessionEvent(
    sessionId: string,
    amountTotal: number,
    overrides: Record<string, unknown> = {}
  ) {
    return {
      id: `evt_${randomUUID().replace(/-/g, '')}`,
      feature: 'payments',
      type: 'checkout.session.completed',
      occurredAt: new Date().toISOString(),
      data: {
        id: sessionId,
        object: 'checkout.session',
        payment_status: 'paid',
        amount_total: amountTotal,
        currency: 'usd',
        ...overrides
      }
    };
  }

  it('checkout.session.completed marks the order paid, and a replay changes nothing', async () => {
    const { handle } = await import('../api/platformEvents/payments');
    const orderId = await pendingOrder(5400);
    const sessionId = await checkoutPayment(orderId, 5400);

    const event = sessionEvent(sessionId, 5400);
    await handle(event);
    const paid = await orderStatus(orderId);
    expect(paid.status).toBe('paid');
    expect(await paymentStatus(sessionId)).toBe('succeeded');

    // The same delivery again, and a redelivery under a new event id.
    await handle(event);
    await handle({ ...event, id: `${event.id}_redelivered` });
    const after = await orderStatus(orderId);
    expect(after.status).toBe('paid');
    expect(paid.updatedAt).toBeDefined();
    expect(after.updatedAt?.getTime()).toBe(paid.updatedAt?.getTime());
  });

  it('refuses a session whose amount does not match the stored payment', async () => {
    const { handle } = await import('../api/platformEvents/payments');
    const orderId = await pendingOrder(5400);
    const sessionId = await checkoutPayment(orderId, 5400);

    await handle(sessionEvent(sessionId, 100));
    expect((await orderStatus(orderId)).status).toBe('pending');

    // A currency mismatch is refused the same way.
    await handle(sessionEvent(sessionId, 5400, { currency: 'eur' }));
    expect((await orderStatus(orderId)).status).toBe('pending');
  });

  it('does not bring a cancelled order back as paid', async () => {
    const { handle } = await import('../api/platformEvents/payments');
    const { ci, tokens } = await import('../bootstrapper');
    const { OrderStatus } =
      await import('@forklaunch/interfaces-ecommerce/types');
    const orderId = await pendingOrder(5400);
    const sessionId = await checkoutPayment(orderId, 5400);
    await ci.scopedResolver(tokens.OrderService)().transitionOrder({
      id: orderId,
      to: OrderStatus.CANCELLED
    });

    // Money was taken for a cancelled order: it stays cancelled, and the
    // handler raises it as needing a refund rather than passing quietly.
    const otel = ci.resolve(tokens.OtelCollector);
    const errors = vi.spyOn(otel, 'error');
    try {
      await handle(sessionEvent(sessionId, 5400));
      expect((await orderStatus(orderId)).status).toBe('cancelled');
      expect(errors).toHaveBeenCalledWith(
        expect.stringContaining('needs a refund'),
        expect.objectContaining({ orderId, sessionId })
      );
    } finally {
      errors.mockRestore();
    }
  });

  it('waits on an unpaid completed session and fails the payment when it expires', async () => {
    const { handle } = await import('../api/platformEvents/payments');
    const orderId = await pendingOrder(5400);
    const sessionId = await checkoutPayment(orderId, 5400);

    await handle(sessionEvent(sessionId, 5400, { payment_status: 'unpaid' }));
    expect((await orderStatus(orderId)).status).toBe('pending');
    expect(await paymentStatus(sessionId)).toBe('pending');

    await handle({
      ...sessionEvent(sessionId, 5400, { payment_status: 'unpaid' }),
      type: 'checkout.session.expired'
    });
    expect(await paymentStatus(sessionId)).toBe('failed');
    expect((await orderStatus(orderId)).status).toBe('pending');
  });
});
