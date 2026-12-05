use std::path::Path;

use super::*;

const BILLING: &str = "import {\n  number,\n  optional,\n  schemaValidator,\n  SchemaValidator,\n  string\n} from '@demo/core';\nimport { OpenTelemetryCollector } from '@forklaunch/core/http';\nimport { createConfigInjector, getEnvVar, Lifetime } from '@forklaunch/core/services';\nimport Stripe from 'stripe';\n\nconst configInjector = createConfigInjector(SchemaValidator(), {\n  STRIPE_API_KEY: {\n    lifetime: Lifetime.Singleton,\n    type: string,\n    value: getEnvVar('STRIPE_API_KEY')\n  },\n  STRIPE_WEBHOOK_SECRET: {\n    lifetime: Lifetime.Singleton,\n    type: string,\n    value: getEnvVar('STRIPE_WEBHOOK_SECRET')\n  }\n});\nexport const environmentConfig = configInjector.chain({});\nconst runtimeDependencies = environmentConfig.chain({\n  StripeClient: {\n    lifetime: Lifetime.Singleton,\n    type: Stripe,\n    factory: ({ STRIPE_API_KEY }) => new Stripe(STRIPE_API_KEY)\n  }\n});\n";

fn edit_for(dir: &Path) -> CapabilityEdit {
    CapabilityEdit::new(
        dir,
        "demo",
        "billing",
        &dir.join("billing"),
        vec!["payments".to_string()],
        vec!["payments".to_string()],
    )
}

#[test]
fn named_imports_are_merged_and_dropped_without_losing_others() {
    let text = "import { OpenTelemetryCollector } from '@forklaunch/core/http';\nconst a = 1;\n";
    let added = ensure_named_import(text, "createStripeClient", CORE_HTTP);
    assert!(added.contains(
        "import { OpenTelemetryCollector, createStripeClient } from '@forklaunch/core/http';"
    ));
    assert_eq!(
        ensure_named_import(&added, "createStripeClient", CORE_HTTP),
        added
    );
    let removed = in_place::remove_named_imports(&added, CORE_HTTP, &["createStripeClient"]);
    assert_eq!(removed, text);
    let fresh = ensure_named_import(
        "import x from 'y';\nconst a = 1;\n",
        "createStripeClient",
        CORE_HTTP,
    );
    assert_eq!(
        fresh,
        "import { createStripeClient } from '@forklaunch/core/http';\nimport x from 'y';\nconst a = 1;\n"
    );
    assert_eq!(
        in_place::remove_named_imports(&fresh, CORE_HTTP, &["createStripeClient"]),
        "import x from 'y';\nconst a = 1;\n"
    );
}

#[test]
fn the_default_stripe_import_is_added_once_in_the_files_quotes() {
    let text = "import {\n  createConfigInjector,\n  getEnvVar\n} from \"@forklaunch/core/services\";\nimport { a } from \"./a\";\n";
    let added = in_place::add_default_import(text, "Stripe", "stripe");
    assert_eq!(
        added,
        "import {\n  createConfigInjector,\n  getEnvVar\n} from \"@forklaunch/core/services\";\nimport Stripe from \"stripe\";\nimport { a } from \"./a\";\n"
    );
    assert_eq!(
        in_place::add_default_import(&added, "Stripe", "stripe"),
        added
    );
}

#[test]
fn keys_are_made_optional_and_back() {
    let optional = retype_keys(BILLING, "string", "optional(string)");
    assert_eq!(optional.matches("type: optional(string)").count(), 2);
    assert_eq!(
        retype_keys(&optional, "optional(string)", "string"),
        BILLING
    );
}

#[test]
fn an_existing_stripe_client_is_switched_not_duplicated_and_restored() {
    let dir = std::env::temp_dir().join("fl-payments-cap-billing");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("billing/api/controllers")).unwrap();
    std::fs::write(dir.join("billing/registrations.ts"), BILLING).unwrap();
    std::fs::write(
        dir.join("billing/server.ts"),
        "import x from 'y';\nconst app = f();\napp.use(a);\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("billing/api/controllers/webhook.controller.ts"),
        "const STRIPE_WEBHOOK_SECRET = ci.resolve(tokens.STRIPE_WEBHOOK_SECRET);\n",
    )
    .unwrap();

    let mut edit = edit_for(&dir);
    add(&mut edit).unwrap();
    edit.commit().unwrap();
    let text = std::fs::read_to_string(dir.join("billing/registrations.ts")).unwrap();
    assert_eq!(text.matches("StripeClient:").count(), 1);
    assert!(text.contains(SWITCHED_FACTORY));
    assert!(text.contains(
        "import { OpenTelemetryCollector, createStripeClient, isManagedInstance } from '@forklaunch/core/http';"
    ));
    assert_eq!(text.matches("type: optional(string)").count(), 2);
    let controller =
        std::fs::read_to_string(dir.join("billing/api/controllers/webhook.controller.ts")).unwrap();
    assert!(controller.contains("?? ''"));
    let handler =
        std::fs::read_to_string(dir.join("billing/api/platformEvents/payments.ts")).unwrap();
    assert!(handler.contains("export async function handle(event: PlatformEvent)"));
    assert!(handler.contains("processed.has(event.id)"));

    let mut edit = edit_for(&dir);
    edit.service_capabilities.clear();
    remove(&mut edit).unwrap();
    edit.commit().unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.join("billing/registrations.ts")).unwrap(),
        BILLING
    );
    assert!(
        std::fs::read_to_string(dir.join("billing/api/controllers/webhook.controller.ts"))
            .unwrap()
            .ends_with("tokens.STRIPE_WEBHOOK_SECRET);\n")
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_blueprints_managed_ready_registration_is_left_alone() {
    let dir = std::env::temp_dir().join("fl-payments-cap-native");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("billing")).unwrap();
    let native = BILLING.replace(
            "factory: ({ STRIPE_API_KEY }) => new Stripe(STRIPE_API_KEY)",
            "factory: ({ STRIPE_API_KEY }) => { if (isManagedInstance()) return createStripeClient({ Stripe }); return new Stripe(STRIPE_API_KEY!); }",
        );
    std::fs::write(dir.join("billing/registrations.ts"), &native).unwrap();
    std::fs::write(
        dir.join("billing/server.ts"),
        "const app = f();\napp.use(a);\n",
    )
    .unwrap();
    let mut edit = edit_for(&dir);
    add(&mut edit).unwrap();
    edit.commit().unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.join("billing/registrations.ts")).unwrap(),
        native
    );
    let mut edit = edit_for(&dir);
    remove(&mut edit).unwrap();
    edit.commit().unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.join("billing/registrations.ts")).unwrap(),
        native
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_unknown_stripe_factory_is_refused_rather_than_guessed() {
    let dir = std::env::temp_dir().join("fl-payments-cap-unknown");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("billing")).unwrap();
    std::fs::write(
        dir.join("billing/registrations.ts"),
        BILLING.replace(
            "new Stripe(STRIPE_API_KEY)",
            "new Stripe(STRIPE_API_KEY, { apiVersion })",
        ),
    )
    .unwrap();
    let mut edit = edit_for(&dir);
    let err = add(&mut edit).unwrap_err().to_string();
    assert!(err.contains("createStripeClient"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_capability_is_registered() {
    let c = super::super::find("payments").expect("payments is in CAPABILITIES");
    assert_eq!(c.resource_type, "payment");
    assert_eq!(c.registration_key, "StripeClient");
    assert!(c.receives_events);
}

/// The ecommerce-stripe blueprint's registrations: orders, paid with its
/// StripePaymentService, and the original key-only Stripe factory.
fn ecommerce_registrations() -> String {
    BILLING.replace(
        "export const environmentConfig = configInjector.chain({});",
        "export const environmentConfig = configInjector.chain({});\nconst serviceDependencies = {\n  OrderService: { factory: () => new BaseOrderService() },\n  PaymentService: { type: StripePaymentService }\n};",
    )
}

/// The ecommerce webhook controller as services made before the blueprint
/// exported its helpers have it.
const ECOMMERCE_CONTROLLER: &str = "const STRIPE_WEBHOOK_SECRET = ci.resolve(tokens.STRIPE_WEBHOOK_SECRET);\n\nasync function transitionOrderToPaid(orderId: string): Promise<void> {}\n\nasync function handleStripePaymentSucceeded(\n  paymentIntent: Stripe.PaymentIntent\n): Promise<void> {}\n\nasync function handleStripePaymentFailed(\n  paymentIntent: Stripe.PaymentIntent\n): Promise<void> {}\n";

fn ecommerce_service(dir: &Path, controller: &str) {
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir.join("billing/api/controllers")).unwrap();
    std::fs::write(
        dir.join("billing/registrations.ts"),
        ecommerce_registrations(),
    )
    .unwrap();
    std::fs::write(
        dir.join("billing/server.ts"),
        "import x from 'y';\nconst app = f();\napp.use(a);\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("billing/api/controllers/webhook.controller.ts"),
        controller,
    )
    .unwrap();
}

#[test]
fn an_ecommerce_service_gets_the_handler_that_marks_orders_paid() {
    let dir = std::env::temp_dir().join("fl-payments-cap-ecommerce");
    ecommerce_service(&dir, ECOMMERCE_CONTROLLER);

    let mut edit = edit_for(&dir);
    add(&mut edit).unwrap();
    edit.commit().unwrap();

    let handler =
        std::fs::read_to_string(dir.join("billing/api/platformEvents/payments.ts")).unwrap();
    assert_eq!(handler, ECOMMERCE_HANDLER);
    assert!(!handler.contains("TODO"));
    for event in [
        "'checkout.session.completed'",
        "'checkout.session.async_payment_succeeded'",
        "'checkout.session.expired'",
        "'payment_intent.succeeded'",
        "'payment_intent.payment_failed'",
    ] {
        assert!(handler.contains(event), "{event}");
    }
    // The steps it ends in are exported from the service's own controller.
    let controller =
        std::fs::read_to_string(dir.join("billing/api/controllers/webhook.controller.ts")).unwrap();
    for helper in WEBHOOK_HELPERS {
        assert!(
            controller.contains(&format!("export async function {helper}(")),
            "{helper}: {controller}"
        );
    }
    assert!(controller.contains("ci.resolve(tokens.STRIPE_WEBHOOK_SECRET) ?? '';"));
    let text = std::fs::read_to_string(dir.join("billing/registrations.ts")).unwrap();
    assert!(text.contains(SWITCHED_FACTORY));

    // A second add changes nothing (already exported, already switched).
    let mut edit = edit_for(&dir);
    add(&mut edit).unwrap();
    edit.commit().unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.join("billing/api/controllers/webhook.controller.ts")).unwrap(),
        controller
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("billing/registrations.ts")).unwrap(),
        text
    );

    let mut edit = edit_for(&dir);
    edit.service_capabilities.clear();
    remove(&mut edit).unwrap();
    edit.commit().unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.join("billing/registrations.ts")).unwrap(),
        ecommerce_registrations()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_ecommerce_controller_without_the_helpers_gets_the_generic_stub() {
    let dir = std::env::temp_dir().join("fl-payments-cap-ecommerce-custom");
    let custom = ECOMMERCE_CONTROLLER.replace("handleStripePaymentFailed", "onFailed");
    ecommerce_service(&dir, &custom);

    let mut edit = edit_for(&dir);
    add(&mut edit).unwrap();
    edit.commit().unwrap();

    let handler =
        std::fs::read_to_string(dir.join("billing/api/platformEvents/payments.ts")).unwrap();
    assert_eq!(handler, HANDLER_STUB);
    // The controller is left as the service wrote it (bar the optional secret).
    let controller =
        std::fs::read_to_string(dir.join("billing/api/controllers/webhook.controller.ts")).unwrap();
    assert!(!controller.contains("export async function"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_embedded_ecommerce_handler_is_the_blueprints() {
    assert_eq!(
        ECOMMERCE_HANDLER,
        include_str!("../../../../../blueprint/ecommerce-stripe/api/platformEvents/payments.ts"),
        "copy blueprint/ecommerce-stripe/api/platformEvents/payments.ts to cli/src/infra/capabilities/payments/ecommerce_handler.ts"
    );
}

#[test]
fn the_switched_factory_warns_when_a_key_would_bypass_the_gateway() {
    // The key still wins (createStripeClient's precedence, on purpose), but
    // not silently, and with no key the managed settings mean the gateway.
    let key_branch = SWITCHED_FACTORY.find("if (STRIPE_API_KEY)").unwrap();
    let gateway_branch = SWITCHED_FACTORY
        .find("if (isManagedInstance()) return createStripeClient({ Stripe });")
        .unwrap();
    assert!(key_branch < gateway_branch);
    assert!(SWITCHED_FACTORY.contains("console.warn("));
    assert!(SWITCHED_FACTORY.contains("bypasses the ForkLaunch gateway"));
    assert!(SWITCHED_FACTORY.contains("throw new Error("));
}

#[test]
fn an_older_switched_factory_is_upgraded_and_still_removed() {
    let dir = std::env::temp_dir().join("fl-payments-cap-legacy");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("billing")).unwrap();
    let legacy = retype_keys(BILLING, "string", "optional(string)")
        .replace(
            "factory: ({ STRIPE_API_KEY }) => new Stripe(STRIPE_API_KEY)",
            LEGACY_SWITCHED_FACTORY,
        )
        .replace(
            "import { OpenTelemetryCollector } from '@forklaunch/core/http';",
            "import { OpenTelemetryCollector, createStripeClient } from '@forklaunch/core/http';",
        );
    std::fs::write(dir.join("billing/registrations.ts"), &legacy).unwrap();
    std::fs::write(
        dir.join("billing/server.ts"),
        "const app = f();\napp.use(a);\n",
    )
    .unwrap();

    let mut edit = edit_for(&dir);
    add(&mut edit).unwrap();
    edit.commit().unwrap();
    let text = std::fs::read_to_string(dir.join("billing/registrations.ts")).unwrap();
    assert!(text.contains(SWITCHED_FACTORY));
    assert!(!text.contains(LEGACY_SWITCHED_FACTORY));

    // A legacy file removed directly is restored as well.
    std::fs::write(dir.join("billing/registrations.ts"), &legacy).unwrap();
    let mut edit = edit_for(&dir);
    edit.service_capabilities.clear();
    remove(&mut edit).unwrap();
    edit.commit().unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.join("billing/registrations.ts")).unwrap(),
        BILLING
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_switched_factory_is_found_after_a_formatter_reflows_it() {
    let reflowed = SWITCHED_FACTORY
        .replace("\n      ", "\n    ")
        .replace("console.warn(\n            '", "console.warn('");
    assert_ne!(reflowed, SWITCHED_FACTORY);
    assert!(switched_factory().is_match(&reflowed));
    // billing-stripe's own factory is not mistaken for it.
    assert!(!switched_factory().is_match(
        "factory: ({ STRIPE_API_KEY }) => {\n      if (STRIPE_API_KEY) return new Stripe(STRIPE_API_KEY);\n      if (isManagedInstance()) return createStripeClient({ Stripe });\n      throw new Error('x');\n    }"
    ));
}
