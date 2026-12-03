import { TtlCache } from '@forklaunch/core/cache';
import { EntityManager, EntityName } from '@mikro-orm/core';
import Stripe from 'stripe';

/**
 * Stripe ids to local ids.
 *
 * Checkout sessions and payment links are stored under a local id (a UUID),
 * with Stripe's own object, and so its `cs_…` / `plink_…` id, in
 * `providerFields`. Stripe events carry only Stripe's id. These helpers find
 * the local id for one: a cache alias written when the object is created
 * here, then (with the database backup on) the stored row whose provider
 * object has that id.
 */
export type ProviderKind = 'checkout_session' | 'payment_link';

// Not `${kind}…`: the base services list their records by the `${kind}` key
// prefix (listPaymentLinks with no ids), and an alias there reads as a record.
const aliasKey = (kind: ProviderKind, stripeId: string) =>
  `stripe_id_alias:${kind}:${stripeId}`;

export async function rememberLocalId(
  cache: TtlCache,
  kind: ProviderKind,
  stripeId: string,
  localId: string
): Promise<void> {
  await cache.putRecord({
    key: aliasKey(kind, stripeId),
    value: localId,
    ttlMilliseconds: cache.getTtlMilliseconds()
  });
}

export async function forgetLocalId(
  cache: TtlCache,
  kind: ProviderKind,
  stripeId: string
): Promise<void> {
  await cache.deleteRecord(aliasKey(kind, stripeId)).catch(() => undefined);
}

export async function localIdFor(
  cache: TtlCache,
  kind: ProviderKind,
  stripeId: string,
  database?: { em: EntityManager; entity: unknown }
): Promise<string | undefined> {
  try {
    const alias = await cache.readRecord<string>(aliasKey(kind, stripeId));
    if (typeof alias?.value === 'string' && alias.value) return alias.value;
  } catch {
    // a miss: RedisTtlCache throws rather than returning nothing
  }
  if (!database) return undefined;
  const row = (await database.em.fork().findOne(
    database.entity as EntityName<{ id: string }>,
    { providerFields: { id: stripeId } } as never,
    { fields: ['id'] as never }
  )) as { id?: string } | null;
  return row?.id;
}

/**
 * Stripe accounts can have Managed Payments on by default, which refuses
 * `payment_method_types` ("Managed Payments ... handles this parameter for
 * you"). When the caller chooses payment methods, opt this request out,
 * unless the caller set `managed_payments` itself.
 */
export function withPaymentMethodTypes<T extends object>(
  params: T,
  paymentMethods: string[] | undefined
): T {
  if (!paymentMethods?.length) return params;
  return {
    ...params,
    payment_method_types: paymentMethods,
    ...('managed_payments' in params
      ? {}
      : { managed_payments: { enabled: false } })
  } as T;
}

/** Stripe's own reason for a failed call, for the log: type · code · message. */
export function stripeErrorReason(error: unknown): string {
  if (error instanceof Stripe.errors.StripeError) {
    return [error.type, error.code, error.message].filter(Boolean).join(' · ');
  }
  return error instanceof Error ? error.message : String(error);
}
