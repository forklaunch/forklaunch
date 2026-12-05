//! JSON harness for actual TypeScript billing-service conformance.
use forklaunch_billing_base::services::{
    BaseBillingService, BillingKind, BillingStore, Scope, memory::MemoryBillingStore,
};
use forklaunch_billing_interface::services::{
    BillingPortalService, CheckoutSessionService, PaymentLinkService, PlanService,
    SubscriptionService,
};
use forklaunch_core::domain::BlueprintError;
use forklaunch_core::domain::BlueprintResult;
use serde_json::{Value, json};
use std::{
    io::{self, Read},
    sync::Arc,
};
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut input = String::new();
    io::stdin().read_to_string(&mut input)?;
    let input: Value = serde_json::from_str(&input)?;
    let store = Arc::new(MemoryBillingStore::new());
    let service = BaseBillingService::new(store).with_database_backup(input["backup"] == true);
    let mut results = Vec::new();
    for action in input["actions"].as_array().ok_or("Missing actions")? {
        results.push(match run(&service, action).await {
            Ok(result) => json!({"ok":result}),
            Err(_) => json!({"error":true}),
        });
    }
    println!("{}", serde_json::to_string(&results)?);
    Ok(())
}
#[allow(clippy::too_many_lines)]
async fn run(
    service: &BaseBillingService<MemoryBillingStore>,
    action: &Value,
) -> BlueprintResult<Value> {
    let input = action.get("input").cloned().unwrap_or_else(|| json!({}));
    let id = input["id"].as_str().unwrap_or("");
    let ids: Option<Vec<String>> = input
        .get("ids")
        .map(|value| serde_json::from_value(value.clone()))
        .transpose()
        .map_err(|_| invalid())?;
    macro_rules! request {
        ($method:ident) => {
            serde_json::to_value(
                service
                    .$method(serde_json::from_value(input.clone()).map_err(|_| invalid())?)
                    .await?,
            )
            .map_err(|_| invalid())
        };
    }
    macro_rules! get {
        ($method:ident) => {
            serde_json::to_value(service.$method(id).await?).map_err(|_| invalid())
        };
    }
    macro_rules! list {
        ($method:ident) => {
            serde_json::to_value(service.$method(ids.as_deref()).await?).map_err(|_| invalid())
        };
    }
    match (
        action["service"].as_str().unwrap_or(""),
        action["method"].as_str().unwrap_or(""),
    ) {
        ("Plan", "createPlan") => request!(create_plan),
        ("Plan", "getPlan") => get!(get_plan),
        ("Plan", "updatePlan") => request!(update_plan),
        ("Plan", "deletePlan") => get!(delete_plan),
        ("Plan", "listPlans") => list!(list_plans),
        ("Subscription", "createSubscription") => request!(create_subscription),
        ("Subscription", "getSubscription") => get!(get_subscription),
        ("Subscription", "updateSubscription") => request!(update_subscription),
        ("Subscription", "deleteSubscription") => get!(delete_subscription),
        ("Subscription", "listSubscriptions") => list!(list_subscriptions),
        ("Subscription", "getUserSubscription") => get!(get_user_subscription),
        ("Subscription", "getOrganizationSubscription") => get!(get_organization_subscription),
        ("Subscription", "cancelSubscription") => get!(cancel_subscription),
        ("Subscription", "resumeSubscription") => get!(resume_subscription),
        ("Subscription", "findSubscriptionIdByExternalId") => Ok(service
            .find_subscription_id_by_external_id(input["externalId"].as_str().ok_or_else(invalid)?)
            .await?
            .map_or(Value::Null, |id| json!({"id":id}))),
        ("CheckoutSession", "createCheckoutSession") => request!(create_checkout_session),
        ("CheckoutSession", "getCheckoutSession") => get!(get_checkout_session),
        ("CheckoutSession", "expireCheckoutSession") => get!(expire_checkout_session),
        ("CheckoutSession", "handleCheckoutSuccess") => get!(handle_checkout_success),
        ("CheckoutSession", "handleCheckoutFailure") => get!(handle_checkout_failure),
        ("PaymentLink", "createPaymentLink") => request!(create_payment_link),
        ("PaymentLink", "getPaymentLink") => get!(get_payment_link),
        ("PaymentLink", "updatePaymentLink") => request!(update_payment_link),
        ("PaymentLink", "expirePaymentLink") => get!(expire_payment_link),
        ("PaymentLink", "handlePaymentSuccess") => get!(handle_payment_success),
        ("PaymentLink", "handlePaymentFailure") => get!(handle_payment_failure),
        ("PaymentLink", "listPaymentLinks") => list!(list_payment_links),
        ("BillingPortal", "createBillingPortalSession") => request!(create_billing_portal_session),
        ("BillingPortal", "getBillingPortalSession") => get!(get_billing_portal_session),
        ("BillingPortal", "updateBillingPortalSession") => request!(update_billing_portal_session),
        ("BillingPortal", "expireBillingPortalSession") => get!(expire_billing_portal_session),
        // Inspect reads the durable row, InspectCache the cache entry, and
        // EvictCache drops the cache entry as its TTL would.
        (probe @ ("Inspect" | "InspectCache" | "EvictCache"), kind) => {
            let kind = match kind {
                "Plan" => BillingKind::Plan,
                "Subscription" => BillingKind::Subscription,
                "CheckoutSession" => BillingKind::CheckoutSession,
                "PaymentLink" => BillingKind::PaymentLink,
                "BillingPortal" => BillingKind::BillingPortal,
                _ => return Err(invalid()),
            };
            if probe == "EvictCache" {
                service.store().delete(Scope::Cache, kind, id).await?;
                return Ok(Value::Null);
            }
            let scope = if probe == "Inspect" {
                Scope::Durable
            } else {
                Scope::Cache
            };
            Ok(service
                .store()
                .get(scope, kind, id)
                .await?
                .unwrap_or(Value::Null))
        }
        _ => Err(invalid()),
    }
}
fn invalid() -> BlueprintError {
    BlueprintError::new("fixture_invalid_input", "Invalid billing fixture input")
}
