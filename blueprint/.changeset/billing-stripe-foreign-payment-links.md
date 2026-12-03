---
'@forklaunch/implementation-billing-stripe': patch
---

Stripe `payment_link.updated` events now update payment links that were made outside this service (the Dashboard, the app's own Stripe calls). `payment_link.created` stored such a link without Stripe's object and without remembering its `plink_…` id, so the lookup added in 2.1.0 could never find it again and every later update was skipped; with mappers that require `providerFields` (the billing-stripe app's do) the link could not be stored at all, and the event failed on every delivery. The webhook now stores the link with Stripe's object and remembers its id (`StripePaymentLinkService.rememberLocalId`), and passes Stripe's object on `payment_link.updated` too, so the stored provider object stays current and keeps its id.
