import type { PlatformEvent } from '@forklaunch/core/http';
import { OrderStatus } from '@forklaunch/interfaces-ecommerce/types';
import type Stripe from 'stripe';
import { ci, tokens } from '../../bootstrapper';
import {
  handleStripePaymentFailed,
  handleStripePaymentSucceeded,
  transitionOrderToPaid
} from '../controllers/webhook.controller';

/**
 * Stripe events for this instance's connected account, relayed by the
 * ForkLaunch platform after it verified Stripe's signature (`forklaunch infra
 * add <service> payments`).
 *
 *   event.id    the Stripe event id (stable across redeliveries)
 *   event.type  the Stripe event type: checkout.session.completed,
 *               payment_intent.succeeded, account.updated, …
 *   event.data  the event's object (a Checkout Session, a PaymentIntent, …)
 *
 * This is where an order becomes PAID when payments run through the gateway.
 * Stripe's webhooks go to the platform, not to this service's own
 * /webhook/stripe route, so without these cases no order would ever leave
 * PENDING. Every path ends in the step the direct webhook uses
 * (transitionOrderToPaid: mark paid, queue the stock decrement, clear the
 * cart).
 *
 * Deliveries can repeat. Every step below is safe to run twice (a payment
 * already SUCCEEDED and an order already past PENDING are left alone); the
 * in-memory set only saves the work within one process.
 */
const processed = new Set<string>();

const openTelemetryCollector = ci.resolve(tokens.OtelCollector);
const paymentServiceFactory = ci.scopedResolver(tokens.PaymentService);
const orderServiceFactory = ci.scopedResolver(tokens.OrderService);

/**
 * A hosted Checkout Session was paid (`checkout.session.completed`, or
 * `checkout.session.async_payment_succeeded` for delayed methods). The
 * session id is the payment's providerRef.
 */
async function checkoutSessionPaid(
  session: Stripe.Checkout.Session
): Promise<void> {
  if (session.payment_status !== 'paid') {
    // Completed but not yet paid (a delayed payment method): the order
    // waits for checkout.session.async_payment_succeeded.
    return;
  }
  let payment;
  try {
    // Looked up by providerRef only; nothing else in the event is trusted
    // to find the record.
    payment = await paymentServiceFactory().confirmPayment({
      providerRef: session.id
    });
  } catch (error) {
    // Not a session this shop opened (a payment link, another feature).
    openTelemetryCollector.warn(
      'checkout session paid, but no payment record has its id; ignored',
      { sessionId: session.id, error }
    );
    return;
  }
  // Reconcile against what was stored when the session was created, as
  // handleStripePaymentSucceeded does for a PaymentIntent. A mismatch is a
  // bookkeeping bug, and "probably a bug" is not "safe to mark paid".
  if (
    payment.amountCents !== session.amount_total ||
    payment.currency !== session.currency
  ) {
    openTelemetryCollector.error(
      'Checkout session amount/currency does not match the payment record; order NOT marked paid',
      {
        paymentId: payment.id,
        orderId: payment.orderId,
        storedAmountCents: payment.amountCents,
        storedCurrency: payment.currency,
        eventAmountCents: session.amount_total,
        eventCurrency: session.currency
      }
    );
    return;
  }
  const order = await orderServiceFactory().getOrder({ id: payment.orderId });
  if (order.status === OrderStatus.CANCELLED) {
    // Money was taken for an order that no longer exists in the shop's
    // eyes. Say so loudly instead of quietly doing nothing: it needs a
    // refund, and a cancelled order must not come back as PAID.
    openTelemetryCollector.error(
      'A cancelled order was paid for; it needs a refund. Order NOT marked paid',
      { orderId: order.id, paymentId: payment.id, sessionId: session.id }
    );
    return;
  }
  await transitionOrderToPaid(payment.orderId);
}

/** The session expired unpaid: its payment record is spent. */
async function checkoutSessionExpired(
  session: Stripe.Checkout.Session
): Promise<void> {
  try {
    await paymentServiceFactory().failPayment({ providerRef: session.id });
  } catch {
    // No record for it: nothing to retire.
  }
}

export async function handle(event: PlatformEvent): Promise<void> {
  if (processed.has(event.id)) return;
  switch (event.type) {
    case 'checkout.session.completed':
    case 'checkout.session.async_payment_succeeded':
      await checkoutSessionPaid(
        event.data as unknown as Stripe.Checkout.Session
      );
      break;
    case 'checkout.session.expired':
    case 'checkout.session.async_payment_failed':
      await checkoutSessionExpired(
        event.data as unknown as Stripe.Checkout.Session
      );
      break;
    // The service-to-service checkout (POST /checkout) pays with a
    // PaymentIntent; through the gateway its events arrive here too, and go
    // to the same handlers as the direct /webhook/stripe route.
    case 'payment_intent.succeeded': {
      const intent = event.data as unknown as Stripe.PaymentIntent;
      try {
        await handleStripePaymentSucceeded(intent);
      } catch (error) {
        // An intent made by a hosted Checkout page has no record under its
        // own id (the session id is the record): expected, not a failure.
        openTelemetryCollector.debug(
          'payment_intent.succeeded with no payment record; ignored',
          { paymentIntentId: intent.id, error }
        );
      }
      break;
    }
    case 'payment_intent.payment_failed': {
      const intent = event.data as unknown as Stripe.PaymentIntent;
      try {
        await handleStripePaymentFailed(intent);
      } catch {
        // As above.
      }
      break;
    }
    default:
      break;
  }
  processed.add(event.id);
}
