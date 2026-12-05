//! `payments`: Stripe Connect through the platform.
//!
//! The service keeps using the real Stripe SDK, built by `createStripeClient`
//! (`@forklaunch/core/http`): in managed mode its requests go to the instance
//! gateway, signed with the instance key, and the platform pins them to the
//! instance's own connected account; locally they go to the gateway mock.
//! Stripe's events arrive as platform events, handled in
//! `api/platformEvents/payments.ts`.
//!
//! A service that already registers a `StripeClient` (billing-stripe,
//! ecommerce-stripe) has its factory switched to `createStripeClient` and its
//! Stripe keys made optional; any other service gets a new `StripeClient`
//! registration and the `stripe` dependency.

use anyhow::{Result, bail};
use regex::Regex;

use super::{Capability, CapabilityEdit};
use crate::infra::in_place;

pub(crate) static PAYMENTS: Capability = Capability {
    id: "payments",
    resource_type: "payment",
    summary: "Stripe Connect through the platform: the instance's own connected account, no Stripe key in the app",
    registration_key: "StripeClient",
    receives_events: true,
    workers: true,
    add,
    remove,
};

/// The version the blueprints use.
const STRIPE_VERSION: &str = "^22.6.2";
const CORE_HTTP: &str = "@forklaunch/core/http";
const KEYS: &[&str] = &[
    "STRIPE_API_KEY",
    "STRIPE_SECRET_KEY",
    "STRIPE_WEBHOOK_SECRET",
];

/// The registration a service without a Stripe client gets.
const RUNTIME_BLOCK: &str = "const configInjector = createConfigInjector(SchemaValidator(), {
    StripeClient: {
        lifetime: Lifetime.Singleton,
        type: Stripe,
        factory: () => createStripeClient({ Stripe })
    }
});";

/// The switched factory of an existing registration, in the billing-stripe
/// blueprint's shape: the service's own key when it has one, the gateway
/// when the managed settings are present, an error otherwise. The key keeps
/// winning on purpose (see `createStripeClient`): the gateway settings also
/// reach a regular app's component that uses another platform feature, such
/// as email, and that must not reroute its payments. Because a set key
/// silently takes the payments off the gateway, the factory says so when
/// both are present. No braces inside the comments or strings, so `remove`
/// can find the block after a formatter has reflowed it.
const SWITCHED_FACTORY: &str = "factory: ({ STRIPE_API_KEY }) => {
      // Payments through the ForkLaunch gateway: leave STRIPE_API_KEY unset.
      // A key set here wins and calls Stripe directly with it.
      if (STRIPE_API_KEY) {
        if (isManagedInstance()) {
          console.warn(
            '[payments] STRIPE_API_KEY is set, so this service calls Stripe with that key and bypasses the ForkLaunch gateway. Unset STRIPE_API_KEY to take payments through the gateway.'
          );
        }
        return new Stripe(STRIPE_API_KEY);
      }
      if (isManagedInstance()) return createStripeClient({ Stripe });
      throw new Error(
        'STRIPE_API_KEY is required unless the ForkLaunch gateway settings (PLATFORM_GATEWAY_URL, INSTANCE_ID, INSTANCE_HMAC_KEY) are set'
      );
    }";

/// What `infra add` wrote before the factory took the billing-stripe shape;
/// an `add` upgrades it, a `remove` restores the original from it (matched
/// by `legacy_switched_factory`; the text is kept for the tests).
#[cfg(test)]
const LEGACY_SWITCHED_FACTORY: &str =
    "factory: ({ STRIPE_API_KEY }) => createStripeClient({ Stripe, apiKey: STRIPE_API_KEY })";

fn original_factory() -> Regex {
    Regex::new(
        r"factory:\s*\(\s*\{\s*STRIPE_API_KEY\s*\}\s*\)\s*=>\s*new\s+Stripe\(\s*STRIPE_API_KEY\s*\)",
    )
    .unwrap()
}

/// `SWITCHED_FACTORY`, however a formatter has laid it out: a key branch
/// that warns under the managed settings, then the gateway branch.
fn switched_factory() -> Regex {
    Regex::new(
        r"factory:\s*\(\s*\{\s*STRIPE_API_KEY\s*\}\s*\)\s*=>\s*\{[^{}]*?if\s*\(\s*STRIPE_API_KEY\s*\)\s*\{[^{}]*?if\s*\(\s*isManagedInstance\(\s*\)\s*\)\s*\{[^{}]*?bypasses the ForkLaunch gateway[^{}]*\}[^{}]*\}[^{}]*?createStripeClient\(\s*\{\s*Stripe\s*\}\s*\)[^{}]*?\n\s*\}",
    )
    .unwrap()
}

fn legacy_switched_factory() -> Regex {
    Regex::new(
        r"factory:\s*\(\s*\{\s*STRIPE_API_KEY\s*\}\s*\)\s*=>\s*createStripeClient\(\s*\{\s*Stripe,\s*apiKey:\s*STRIPE_API_KEY\s*\}\s*\)",
    )
    .unwrap()
}

fn injected_factory() -> Regex {
    Regex::new(r"factory:\s*\(\s*\)\s*=>\s*createStripeClient\(\s*\{\s*Stripe\s*\}\s*\)").unwrap()
}

/// `KEY: { … type: <from> …}` -> `<to>`, for each Stripe key.
fn retype_keys(text: &str, from: &str, to: &str) -> String {
    let mut out = text.to_string();
    for key in KEYS {
        let re = Regex::new(&format!(
            r"(\b{key}\s*:\s*\{{[^{{}}]*?\btype\s*:\s*){}(\s*[,\n}}])",
            regex::escape(from)
        ))
        .unwrap();
        out = re.replace(&out, format!("${{1}}{to}${{2}}")).into_owned();
    }
    out
}

/// Add `name` to the named imports from `source` (or add that import), in
/// the file's style.
pub(crate) fn ensure_named_import(text: &str, name: &str, source: &str) -> String {
    in_place::add_named_imports(text, source, &[name])
}

fn has_default_stripe_import(text: &str) -> bool {
    Regex::new(r#"import\s+(?:\{\s*default\s+as\s+Stripe\s*\}|Stripe)\s+from\s+['"]stripe['"]"#)
        .unwrap()
        .is_match(text)
}

/// The module that provides `string` to registrations.ts (the app's core).
fn schema_source(text: &str) -> Option<String> {
    let re = Regex::new(r#"(?s)import\s*\{([^}]*)\}\s*from\s*['"]([^'"]+)['"]"#).unwrap();
    re.captures_iter(text)
        .find(|c| c[1].split(',').any(|n| n.trim() == "string"))
        .map(|c| c[2].to_string())
}

fn add(edit: &mut CapabilityEdit) -> Result<()> {
    let path = edit.registrations_path();
    let Some(mut text) = edit.read(&path)? else {
        bail!("{path:?} not found");
    };

    let existing = text.contains("StripeClient:");
    // The billing-stripe blueprint's own registration already picks
    // createStripeClient in managed mode; it needs no switching (and `infra
    // remove` leaves it as it is).
    let native =
        existing && text.contains("isManagedInstance()") && text.contains("createStripeClient(");
    if native {
        // Already managed-ready.
    } else if existing {
        // billing-stripe / ecommerce-stripe: switch the factory, keep the key
        // for running outside managed mode, and make it optional.
        if switched_factory().is_match(&text) {
            // Already switched (an earlier add); nothing to do here.
        } else if legacy_switched_factory().is_match(&text) {
            // An older add: the key silently won over the gateway. Upgrade.
            text = legacy_switched_factory()
                .replace(&text, SWITCHED_FACTORY)
                .into_owned();
        } else if original_factory().is_match(&text) {
            text = original_factory()
                .replace(&text, SWITCHED_FACTORY)
                .into_owned();
        } else {
            bail!(
                "{path:?} registers a StripeClient with a factory `infra add` does not recognise; \
                 build it with createStripeClient({{ Stripe, apiKey }}) from @forklaunch/core/http by hand"
            );
        }
        text = retype_keys(&text, "string", "optional(string)");
        if let Some(source) = schema_source(&text) {
            text = ensure_named_import(&text, "optional", &source);
        }
        text = ensure_named_import(&text, "createStripeClient", CORE_HTTP);
        text = ensure_named_import(&text, "isManagedInstance", CORE_HTTP);
        edit.write(path.clone(), text);

        // The key-verified /webhook route keeps working outside managed mode;
        // with the secret optional, it refuses every delivery in managed mode
        // (where Stripe's events arrive as platform events instead).
        let controller = edit
            .service_path
            .join("api/controllers/webhook.controller.ts");
        if let Some(source) = edit.read(&controller)? {
            let resolved = "ci.resolve(tokens.STRIPE_WEBHOOK_SECRET);";
            if source.contains(resolved) {
                edit.write(
                    controller,
                    source.replace(resolved, "ci.resolve(tokens.STRIPE_WEBHOOK_SECRET) ?? '';"),
                );
            }
        }
    } else {
        if !has_default_stripe_import(&text) {
            text = in_place::add_default_import(&text, "Stripe", "stripe");
        }
        text = ensure_named_import(&text, "createStripeClient", CORE_HTTP);
        edit.write(path, text);
        // The imports are in place, so only the block is merged.
        edit.inject_registration("", "stripe", None, Some(RUNTIME_BLOCK))?;
        ensure_stripe_dependency(edit)?;
    }

    let stub = if existing && text_has_webhook_service(edit)? {
        BILLING_HANDLER_STUB
    } else if existing && is_ecommerce(edit)? && export_webhook_helpers(edit)? {
        ECOMMERCE_HANDLER
    } else {
        HANDLER_STUB
    };
    edit.ensure_platform_events("payments", stub)?;
    Ok(())
}

/// The ecommerce-stripe blueprint: orders, paid with its StripePaymentService.
fn is_ecommerce(edit: &CapabilityEdit) -> Result<bool> {
    Ok(edit
        .read(&edit.registrations_path())?
        .is_some_and(|t| t.contains("OrderService:") && t.contains("StripePaymentService")))
}

/// The steps of the ecommerce webhook controller the platform-event handler
/// ends in, so a payment through the gateway marks an order paid exactly as
/// the direct /webhook/stripe route does.
const WEBHOOK_HELPERS: &[&str] = &[
    "transitionOrderToPaid",
    "handleStripePaymentSucceeded",
    "handleStripePaymentFailed",
];

/// Export the webhook helpers from the service's controller (the blueprint
/// exports them; services made before it did declare them unexported).
/// False when the controller is missing one of them: the service has made
/// the controller its own, and the generic stub is written instead of a
/// handler that would not compile.
fn export_webhook_helpers(edit: &mut CapabilityEdit) -> Result<bool> {
    let controller = edit
        .service_path
        .join("api/controllers/webhook.controller.ts");
    let Some(source) = edit.read(&controller)? else {
        return Ok(false);
    };
    let mut text = source.clone();
    for helper in WEBHOOK_HELPERS {
        let declared = Regex::new(&format!(
            r"(?m)^(export\s+)?async\s+function\s+{helper}\s*\("
        ))
        .unwrap();
        let Some(found) = declared.captures(&text) else {
            return Ok(false);
        };
        if found.get(1).is_none() {
            let start = found.get(0).unwrap().start();
            text.insert_str(start, "export ");
        }
    }
    if text != source {
        edit.write(controller, text);
    }
    Ok(true)
}

fn text_has_webhook_service(edit: &CapabilityEdit) -> Result<bool> {
    Ok(edit
        .read(&edit.registrations_path())?
        .is_some_and(|t| t.contains("WebhookService:") && t.contains("StripeWebhookService")))
}

/// The `stripe` dependency line, added in place (see `in_place`).
fn ensure_stripe_dependency(edit: &mut CapabilityEdit) -> Result<()> {
    let path = edit.service_path.join("package.json");
    let Some(text) = edit.read(&path)? else {
        return Ok(());
    };
    let changed = in_place::add_dependency(&text, "stripe", STRIPE_VERSION)?;
    if changed != text {
        edit.write(path, changed);
    }
    Ok(())
}

fn remove(edit: &mut CapabilityEdit) -> Result<()> {
    let path = edit.registrations_path();
    let Some(before) = edit.read(&path)? else {
        return Ok(());
    };
    let switched = if switched_factory().is_match(&before) {
        Some(switched_factory())
    } else if legacy_switched_factory().is_match(&before) {
        Some(legacy_switched_factory())
    } else {
        None
    };
    if let Some(switched) = switched {
        let mut text = switched
            .replace(
                &before,
                "factory: ({ STRIPE_API_KEY }) => new Stripe(STRIPE_API_KEY)",
            )
            .into_owned();
        text = retype_keys(&text, "optional(string)", "string");
        // createStripeClient and isManagedInstance go with the switched factory.
        text = in_place::drop_orphaned_imports(
            &before,
            &text,
            &["createStripeClient", "isManagedInstance"],
        );
        edit.write(path, text);
        let controller = edit
            .service_path
            .join("api/controllers/webhook.controller.ts");
        if let Some(source) = edit.read(&controller)? {
            let switched = "ci.resolve(tokens.STRIPE_WEBHOOK_SECRET) ?? '';";
            if source.contains(switched) {
                edit.write(
                    controller,
                    source.replace(switched, "ci.resolve(tokens.STRIPE_WEBHOOK_SECRET);"),
                );
            }
        }
    } else if injected_factory().is_match(&before) {
        // createStripeClient, and `import Stripe` when nothing else in the
        // file uses it, go with the registration.
        edit.remove_registration(None, &[], &["StripeClient"])?;
        drop_stripe_dependency_if_unused(edit)?;
    }
    Ok(())
}

fn drop_stripe_dependency_if_unused(edit: &mut CapabilityEdit) -> Result<()> {
    fn uses_stripe(dir: &std::path::Path, edit: &CapabilityEdit) -> bool {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return false;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            if p.is_dir() {
                if !["node_modules", "dist"].contains(&name.as_str()) && uses_stripe(&p, edit) {
                    return true;
                }
            } else if name.ends_with(".ts") {
                let text = edit.read(&p).ok().flatten().unwrap_or_default();
                if text.contains("from 'stripe'") || text.contains("from \"stripe\"") {
                    return true;
                }
            }
        }
        false
    }
    if uses_stripe(&edit.service_path.clone(), edit) {
        return Ok(());
    }
    let path = edit.service_path.join("package.json");
    let Some(text) = edit.read(&path)? else {
        return Ok(());
    };
    let changed = in_place::remove_dependency(&text, "stripe")?;
    if changed != text {
        edit.write(path, changed);
    }
    Ok(())
}

const HANDLER_STUB: &str = "import type { PlatformEvent } from '@forklaunch/core/http';

/**
 * Stripe events for this instance's connected account, relayed by the
 * ForkLaunch platform after it verified Stripe's signature (`forklaunch infra
 * add <service> payments`).
 *
 *   event.id    the Stripe event id (stable across redeliveries)
 *   event.type  the Stripe event type: checkout.session.completed,
 *               invoice.paid, customer.subscription.updated, account.updated, …
 *   event.data  the event's object (a Checkout Session, an Invoice, …)
 *
 * Deliveries can repeat: dedupe on event.id. The in-memory set below only
 * covers one process; record processed ids in the database for more.
 */
const processed = new Set<string>();

export async function handle(event: PlatformEvent): Promise<void> {
  if (processed.has(event.id)) return;
  switch (event.type) {
    case 'checkout.session.completed':
      // TODO: mark the order / appointment in event.data.metadata as paid.
      break;
    case 'account.updated':
      // TODO: onboarding progressed; payments.status() has the details.
      break;
    default:
      break;
  }
  processed.add(event.id);
}
";

/// For ecommerce-stripe: the blueprint's own handler (a copy, kept identical
/// to `blueprint/ecommerce-stripe/api/platformEvents/payments.ts` by a test).
/// A paid Checkout Session marks its order paid after checking amount,
/// currency and that the order was not cancelled; PaymentIntent events go to
/// the same handlers as the direct /webhook/stripe route.
const ECOMMERCE_HANDLER: &str = include_str!("payments/ecommerce_handler.ts");

/// For billing-stripe: hand the event to its StripeWebhookService, which
/// already knows what each Stripe event means for its records.
const BILLING_HANDLER_STUB: &str = "import type { PlatformEvent } from '@forklaunch/core/http';
import type Stripe from 'stripe';
import { ci, tokens } from '../../bootstrapper';

const webhookServiceFactory = ci.scopedResolver(tokens.WebhookService);

/**
 * Stripe events for this instance's connected account, relayed by the
 * ForkLaunch platform after it verified Stripe's signature (`forklaunch infra
 * add <service> payments`). They go to the same StripeWebhookService the
 * key-verified /webhook route uses outside managed mode.
 *
 *   event.id    the Stripe event id (stable across redeliveries)
 *   event.type  the Stripe event type
 *   event.data  the event's object
 *
 * Deliveries can repeat: dedupe on event.id. The in-memory set below only
 * covers one process; record processed ids in the database for more.
 */
const processed = new Set<string>();

export async function handle(event: PlatformEvent): Promise<void> {
  if (processed.has(event.id)) return;
  await webhookServiceFactory().handleWebhookEvent({
    id: event.id,
    object: 'event',
    type: event.type,
    created: Math.floor(new Date(event.occurredAt).getTime() / 1000),
    data: { object: event.data }
  } as unknown as Stripe.Event);
  // TODO: anything else this app records about a payment.
  processed.add(event.id);
}
";

#[cfg(test)]
mod tests;
