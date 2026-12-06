use std::{
    collections::{BTreeMap, HashMap, HashSet},
    io::Write,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use clap::{Arg, ArgMatches, Command};
use dialoguer::{Confirm, Select, theme::ColorfulTheme};
use serde::{Deserialize, Serialize};
use serde_json;
use termcolor::{Color, ColorChoice, StandardStream, WriteColor};

use crate::{
    CliCommand,
    constants::{
        ERROR_FAILED_TO_SEND_REQUEST, get_platform_management_api_url, get_platform_ui_url,
    },
    core::{
        command::command,
        env::extract_env_value,
        env_scope::is_platform_supplied,
        hmac::AuthMode,
        http_client,
        validate::{require_active_account, require_integration, require_manifest, resolve_auth},
    },
    deploy::{
        target::{confirm_target, resolve_target},
        utils::{DEFAULT_WAIT, stream_deployment_status_for},
    },
    managed::detect::{ManagedDetection, detect_managed_template},
};

#[derive(Debug, Serialize)]
struct CreateDeploymentRequest {
    #[serde(rename = "applicationId")]
    application_id: String,
    #[serde(rename = "releaseVersion")]
    release_version: String,
    environment: String,
    region: String,
    #[serde(rename = "distributionConfig")]
    distribution_config: Option<String>,
    #[serde(rename = "forceRefresh")]
    #[serde(skip_serializing_if = "Option::is_none")]
    force_refresh: Option<bool>,
    #[serde(rename = "clusterType")]
    #[serde(skip_serializing_if = "Option::is_none")]
    cluster_type: Option<String>,
    /// How services that have no setting yet should run: `scale-to-zero`,
    /// `always-on` or `auto`. Omitted when nothing was chosen, which the
    /// control plane reads as `auto` (scale to zero wherever a service can run
    /// that way), so an older control plane that does not know the field is
    /// unaffected.
    #[serde(skip_serializing_if = "Option::is_none")]
    compute: Option<String>,
    /// Deploy a managed-mode application down the single-app pipeline anyway.
    /// The control plane refuses this by default; `--force` is the deliberate
    /// override. Omitted entirely when not set, so an older control plane that
    /// does not know the field is unaffected.
    #[serde(rename = "forceSingleAppDeploy")]
    #[serde(skip_serializing_if = "Option::is_none")]
    force_single_app_deploy: Option<bool>,
    /// Accept that this first deploy builds the application dedicated
    /// infrastructure. Sent only after the platform answered 428
    /// `DEDICATED_INFRASTRUCTURE_ACK_REQUIRED` and the person said yes (or
    /// passed `--yes`). The platform stores it for this environment and region.
    #[serde(rename = "acknowledgeDedicated")]
    #[serde(skip_serializing_if = "Option::is_none")]
    acknowledge_dedicated: Option<bool>,
}

/// What `--compute` accepts. `auto` is what the control plane assumes when
/// nothing is sent.
const COMPUTE_CHOICES: [&str; 3] = ["auto", "scale-to-zero", "always-on"];

/// What the first-deploy prompt offers, default first. It offers `auto`
/// rather than a strict `scale-to-zero`: a service that cannot sleep (it
/// serves WebSockets, say) then runs always on instead of failing the
/// person's first deploy.
const COMPUTE_PROMPT: [(&str, &str); 2] = [
    (
        "Scale to zero where possible: sleeps when idle, wakes in about a second, costs least",
        "auto",
    ),
    ("Always on: never makes a request wait", "always-on"),
];

#[derive(Debug, Deserialize)]
struct CreateDeploymentResponse {
    id: String,
    /// First deploy only: variables the deploy went ahead without that a
    /// container may still need at start-up.
    #[serde(default)]
    remediation: Option<DeployRemediation>,
    #[serde(default)]
    metadata: Option<DeploymentResponseMetadata>,
}

#[derive(Debug, Default, Deserialize)]
struct DeploymentResponseMetadata {
    /// Set when this environment already runs somewhere other than the
    /// application's recorded placement. The deploy still went ahead.
    #[serde(rename = "placementWarning", default)]
    placement_warning: Option<String>,
}

/// What it takes to get a deploy's containers booting, as the platform lists
/// it: every variable still without a value, the command that sets each one,
/// and the redeploy to run afterwards. Never carries a value.
#[derive(Debug, Deserialize)]
struct DeployRemediation {
    #[serde(rename = "unsetVariables", default)]
    unset_variables: Vec<UnsetVariable>,
    #[serde(rename = "redeployCommand")]
    redeploy_command: String,
    #[serde(rename = "agentPrompt", default)]
    agent_prompt: Option<String>,
    /// One line on what to do, for refusals that are not about variables
    /// (a compute refusal names the redeploy with `--compute always-on`).
    #[serde(default)]
    summary: Option<String>,
}

#[derive(Debug, Deserialize)]
struct UnsetVariable {
    key: String,
    scope: String,
    #[serde(default)]
    component: Option<String>,
    #[serde(rename = "setOnOtherComponent", default)]
    set_on_other_component: Option<String>,
    #[serde(rename = "setCommand")]
    set_command: String,
}

/// Print the platform's list of unset variables, one command per line, so an
/// agent (or a person) can set each one and redeploy without guessing scope.
fn print_remediation<W: Write>(stdout: &mut W, remediation: &DeployRemediation) -> Result<()> {
    if let Some(summary) = remediation
        .summary
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        writeln!(stdout, "  {}", summary.trim())?;
    }
    for var in &remediation.unset_variables {
        let owner = match &var.component {
            Some(component) => format!("{} '{}'", var.scope, component),
            None => var.scope.clone(),
        };
        let elsewhere = var
            .set_on_other_component
            .as_ref()
            .map(|o| format!(" (a value exists on {})", o))
            .unwrap_or_default();
        writeln!(stdout, "  {} [{}]{}", var.key, owner, elsewhere)?;
        writeln!(stdout, "    {}", var.set_command)?;
    }
    if remediation.unset_variables.is_empty() {
        writeln!(stdout, "  Redeploy with:")?;
    } else {
        writeln!(stdout, "  Then redeploy:")?;
    }
    writeln!(stdout, "    {}", remediation.redeploy_command)?;
    if let Some(prompt) = &remediation.agent_prompt {
        writeln!(stdout)?;
        writeln!(stdout, "  Prompt for a coding agent:")?;
        writeln!(stdout, "    {}", prompt)?;
    }
    Ok(())
}

fn stdin_is_terminal() -> bool {
    crate::core::interactive::is_interactive()
}

/// What a 400 with a `DeploymentBlockedError` body leaves for the user to do.
#[derive(Debug, PartialEq)]
enum BlockedOutcome {
    /// Variables the user can set, then the deploy is tried again.
    NeedsValues,
    /// Nothing the user can fill in: the platform refused for another reason
    /// (`MICROVM_NOT_ENABLED` arrives with `details: []`), or every key it
    /// named already has a value or is injected at deploy time. Sending the
    /// same request again gets the same answer, so the deploy stops here.
    /// `injected` names the keys dropped as platform-injected, if any.
    Refused { injected: Vec<String> },
}

/// Drop the keys the platform supplies at deploy time (inter-service and auth
/// URLs it injects, app-internal secrets it generates) from the refusal, and
/// say whether anything is left for the user.
fn classify_blocked(
    blocked: &mut DeploymentBlockedError,
    project_names: &[String],
) -> BlockedOutcome {
    let mut injected = Vec::new();
    for detail in &mut blocked.details {
        detail.missing_keys.retain(|k| {
            let platform_owned = is_platform_supplied(&k.name, project_names);
            if platform_owned && !injected.contains(&k.name) {
                injected.push(k.name.clone());
            }
            !platform_owned
        });
    }
    blocked.details.retain(|d| !d.missing_keys.is_empty());
    if blocked.is_not_about_variables() {
        return BlockedOutcome::Refused { injected };
    }
    let actionable = blocked
        .details
        .iter()
        .flat_map(|d| &d.missing_keys)
        .any(|k| !k.resolved);
    if actionable {
        BlockedOutcome::NeedsValues
    } else {
        BlockedOutcome::Refused { injected }
    }
}

/// Print a refusal the user cannot answer by filling in variables: the
/// platform's own message, its remediation if it sent one, and which keys (if
/// any) were set aside as platform-injected. Returns the reason to exit with,
/// ending in `[CODE]` when the platform sent a code.
///
/// Branches on the platform's `code`; a platform without one is read from the
/// `CODE:` in front of its message, as before. An unknown code gets the
/// message and remediation only.
fn print_refusal<W: Write>(
    out: &mut W,
    blocked: &DeploymentBlockedError,
    injected: &[String],
    requested_compute: Option<&str>,
) -> Result<String> {
    let message = if blocked.sent_code().is_some() {
        blocked.message_text()
    } else {
        blocked.message.trim()
    };
    let mut reason = if message.is_empty() {
        "the platform refused the deployment without saying why".to_string()
    } else {
        message.to_string()
    };
    writeln!(out, "Deployment refused by the platform:")?;
    writeln!(out, "  {}", reason)?;
    if let Some(code) = blocked.sent_code() {
        writeln!(out, "  Code: {}", code)?;
        reason = format!("{} [{}]", reason, code);
    }
    if let Some(remediation) = blocked.remediation.as_ref() {
        writeln!(out)?;
        print_remediation(out, remediation)?;
    }
    // The platform's own remediation names the redeploy; these lines stand in
    // for it on a platform that sends none.
    if blocked.remediation.is_none() {
        let hint = if blocked.is_compute_refusal() {
            match blocked.refusal_code() {
                _ if requested_compute == Some("always-on") => None,
                Some(
                    code
                    @ (MICROVM_NOT_ALLOWED_FOR_COMPLIANCE_ON_SHARED_POOL | MICROVM_NOT_ENABLED),
                ) => refusal_next_step(code),
                _ => Some(
                    "Scale to zero is not available for this deploy. Run it again with --compute always-on.",
                ),
            }
        } else {
            // A refusal that reaches here with MISSING_CONFIGURATION had
            // nothing left to fill in; its own lines below explain that.
            blocked
                .sent_code()
                .filter(|code| *code != MISSING_CONFIGURATION)
                .and_then(refusal_next_step)
        };
        if let Some(hint) = hint {
            writeln!(out)?;
            writeln!(out, "  {}", hint)?;
        }
    }
    if !injected.is_empty() {
        writeln!(out)?;
        writeln!(
            out,
            "  The platform also listed {} variable(s) it supplies itself at deploy time (injected or generated), which need no value from you: {}",
            injected.len(),
            injected.join(", ")
        )?;
        writeln!(
            out,
            "  If nothing else is missing, the refusal is a platform problem: retrying will not change it."
        )?;
    }
    Ok(reason)
}

/// Variables with a value in `config pull` output (comments and `KEY=` lines
/// do not count).
fn count_valued_lines(pulled: &str) -> usize {
    pulled
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .filter_map(|line| line.split_once('='))
        .filter(|(_, value)| !value.trim().trim_matches('"').trim_matches('\'').is_empty())
        .count()
}

/// The warning for a deploy to a region with no configuration when the
/// environment has some in another region: the region with the most, and the
/// copy command. `None` when no other region has any.
fn config_elsewhere_hint(
    environment: &str,
    region: &str,
    elsewhere: &[(String, usize)],
) -> Option<String> {
    let (source, count) = elsewhere
        .iter()
        .filter(|(_, count)| *count > 0)
        .max_by_key(|(_, count)| *count)?;
    Some(format!(
        "{} has no configuration in {} yet, but has {} variable(s) in {}. To copy them (every scope, AWS_REGION rewritten, secrets included), run first:\n  {}",
        environment,
        region,
        count,
        source,
        crate::config::copy::copy_command(environment, source, region)
    ))
}

/// NODE_ENV when nobody is there to choose it. Production is the safe side:
/// development mode in generated apps turns on verbose errors and dev tooling.
const DEFAULT_NODE_ENV: &str = "production";

#[derive(Debug, PartialEq)]
enum NodeEnvChoice {
    /// `--node-env` was given.
    Flag(String),
    /// The environment already has NODE_ENV; leave it alone.
    Keep,
    /// A person is at a terminal: ask.
    Ask,
    /// No one to ask (no terminal, HMAC worker, or a dry run): use
    /// [`DEFAULT_NODE_ENV`].
    Default,
}

fn node_env_choice(flag: Option<&str>, already_set: bool, can_ask: bool) -> NodeEnvChoice {
    match (flag, already_set, can_ask) {
        (Some(value), _, _) => NodeEnvChoice::Flag(value.to_string()),
        (None, true, _) => NodeEnvChoice::Keep,
        (None, false, true) => NodeEnvChoice::Ask,
        (None, false, false) => NodeEnvChoice::Default,
    }
}

/// The error for a first deploy that needs a cluster choice and has no
/// terminal to make it on: name the flags that answer it.
fn cluster_flag_required(available: &[&str], compute_given: bool) -> String {
    let mut message = format!(
        "This is the first deploy to this environment and region, and it needs a cluster choice. No terminal to ask on: re-run with --cluster-type <{}>",
        available.join("|")
    );
    if !compute_given {
        message.push_str(
            " (and optionally --compute <auto|always-on|scale-to-zero>; auto is the default)",
        );
    }
    message
}

/// What a placement means for isolation, as the control plane computes it.
///
/// The server has always sent this; the CLI used to drop it on the floor and
/// print only the price. That left the terminal user choosing between $2 and
/// $108 a month with no statement of what the difference buys — and the
/// difference is whether their containers share a host with another
/// organization's workloads.
#[derive(Debug, Deserialize)]
struct ClusterCompliance {
    /// Hosts shared with workloads belonging to OTHER organizations.
    #[serde(rename = "crossTenantHosts", default)]
    cross_tenant_hosts: bool,
    /// May host compliance-scoped workloads.
    #[serde(rename = "complianceCapable", default)]
    compliance_capable: bool,
    /// Factual isolation properties, rendered under the option.
    #[serde(default)]
    notes: Vec<String>,
    #[serde(default)]
    frameworks: Vec<FrameworkVerdict>,
}

#[derive(Debug, Deserialize)]
struct FrameworkVerdict {
    framework: String,
    /// "ok" | "blocked" | "review" | "not-affected"
    impact: String,
    #[allow(dead_code)]
    reason: String,
}

#[derive(Debug, Deserialize)]
struct ClusterOption {
    #[serde(rename = "clusterType")]
    cluster_type: String,
    label: String,
    description: String,
    available: bool,
    #[serde(rename = "unavailableReason")]
    unavailable_reason: Option<String>,
    #[serde(rename = "estimatedMonthlyUsd")]
    estimated_monthly_usd: f64,
    /// Absent on an older control plane, which is why this is optional rather
    /// than defaulted — "not reported" and "reported as unrestricted" are
    /// different claims and must not render the same.
    #[serde(default)]
    compliance: Option<ClusterCompliance>,
}

impl ClusterOption {
    /// One line naming what this placement does to isolation, or `None` when
    /// the control plane did not report a profile.
    fn isolation_line(&self) -> Option<String> {
        let compliance = self.compliance.as_ref()?;
        let blocked: Vec<&str> = compliance
            .frameworks
            .iter()
            .filter(|verdict| verdict.impact == "blocked")
            .map(|verdict| verdict.framework.as_str())
            .collect();

        let mut line = if compliance.cross_tenant_hosts {
            String::from("Shares hosts with other organizations")
        } else {
            String::from("Hosts are not shared outside your organization")
        };
        if !blocked.is_empty() {
            line.push_str(&format!("; cannot host {}", blocked.join(", ")));
        } else if compliance.compliance_capable {
            line.push_str("; can host compliance-scoped workloads");
        }
        Some(line)
    }
}

#[derive(Debug, Deserialize)]
struct ClusterSelectionRequired {
    #[serde(default)]
    code: Option<String>,
    message: String,
    /// The command to run next, when there is one.
    #[serde(default)]
    remediation: Option<String>,
    /// With `DEDICATED_INFRASTRUCTURE_ACK_REQUIRED`: what the deploy builds.
    #[serde(default)]
    plan: Option<DedicatedInfrastructurePlan>,
    #[serde(rename = "clusterOptions", default)]
    cluster_options: Vec<ClusterOption>,
}

/// What a dedicated first deploy creates, with a starting estimate.
#[derive(Debug, Deserialize)]
struct DedicatedInfrastructurePlan {
    summary: String,
    #[serde(default)]
    creates: Vec<String>,
    #[serde(rename = "estimatedMonthlyUsd")]
    estimated_monthly_usd: f64,
    #[serde(rename = "estimateNote", default)]
    estimate_note: String,
}

const DEDICATED_ACK_REQUIRED: &str = "DEDICATED_INFRASTRUCTURE_ACK_REQUIRED";

/// The plan, as printed before asking. The estimate is labelled as one.
fn render_dedicated_plan(plan: &DedicatedInfrastructurePlan) -> Vec<String> {
    let mut lines = vec![plan.summary.clone(), "This deploy creates:".to_string()];
    for item in &plan.creates {
        lines.push(format!("  • {}", item));
    }
    lines.push(format!(
        "Estimated cost: about ${:.0}/month (estimate)",
        plan.estimated_monthly_usd
    ));
    if !plan.estimate_note.is_empty() {
        lines.push(plan.estimate_note.clone());
    }
    lines
}

#[derive(Debug, Deserialize)]
struct DeploymentBlockedError {
    /// Machine-readable reason (`MICROVM_NOT_ENABLED`, ...). Newer platforms
    /// send it on every refusal; older ones only put it in front of `message`.
    #[serde(default)]
    code: Option<String>,
    message: String,
    #[serde(default)]
    details: Vec<DeploymentErrorDetail>,
    #[serde(default)]
    remediation: Option<DeployRemediation>,
}

/// Refusal codes the CLI acts on (the platform's `DeployRefusalCode`,
/// forklaunch-platform #1903). Any other code is shown with the platform's
/// message and remediation and otherwise left alone.
const MISSING_CONFIGURATION: &str = "MISSING_CONFIGURATION";
const MICROVM_NOT_ENABLED: &str = "MICROVM_NOT_ENABLED";
const MICROVM_NOT_ALLOWED_FOR_COMPLIANCE_ON_SHARED_POOL: &str =
    "MICROVM_NOT_ALLOWED_FOR_COMPLIANCE_ON_SHARED_POOL";

impl DeploymentBlockedError {
    /// The code the platform sent, if it sent one.
    fn sent_code(&self) -> Option<&str> {
        self.code
            .as_deref()
            .map(str::trim)
            .filter(|c| !c.is_empty())
    }

    /// The code to branch on: the platform's `code`, or, from a platform that
    /// predates it, the `CODE:` its message starts with.
    fn refusal_code(&self) -> Option<&str> {
        self.sent_code().or_else(|| legacy_code(&self.message))
    }

    /// A scale-to-zero refusal: nothing to fill in, the compute choice is
    /// what the platform will not take.
    fn is_compute_refusal(&self) -> bool {
        self.refusal_code()
            .is_some_and(|c| c.starts_with("MICROVM_"))
    }

    /// Whether the refusal is one no variable can answer: any code but
    /// `MISSING_CONFIGURATION` (known or not), or, from a platform without
    /// codes, a scale-to-zero refusal.
    fn is_not_about_variables(&self) -> bool {
        match self.sent_code() {
            Some(code) => code != MISSING_CONFIGURATION,
            None => self.is_compute_refusal(),
        }
    }

    /// The message without a leading `CODE:` that repeats the code.
    fn message_text(&self) -> &str {
        let message = self.message.trim();
        self.refusal_code()
            .and_then(|code| message.strip_prefix(code))
            .and_then(|rest| rest.strip_prefix(':'))
            .map(str::trim)
            .filter(|rest| !rest.is_empty())
            .unwrap_or(message)
    }
}

/// `MICROVM_NOT_ENABLED` from `"MICROVM_NOT_ENABLED: Scale to zero ..."`: how
/// platforms before the `code` field named a refusal.
fn legacy_code(message: &str) -> Option<&str> {
    let (head, _) = message.trim().split_once(':')?;
    let is_code = head.len() > 2
        && head.starts_with(|c: char| c.is_ascii_uppercase())
        && head
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
        && head.contains('_');
    is_code.then_some(head)
}

/// The top-level `code` of any JSON error body, for the debug line and the
/// exit message of responses the CLI does not otherwise parse.
fn body_code(body: &str) -> Option<String> {
    serde_json::from_str::<serde_json::Value>(body)
        .ok()?
        .get("code")?
        .as_str()
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .map(str::to_string)
}

/// An error body for the exit message: `message [CODE]` for a JSON body with
/// a code, the body unchanged otherwise.
fn describe_error_body(body: &str) -> String {
    let Some(code) = body_code(body) else {
        return body.to_string();
    };
    let message = serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|v| {
            v.get("message")
                .and_then(|m| m.as_str())
                .map(str::to_string)
        })
        .unwrap_or_else(|| body.to_string());
    format!("{} [{}]", message.trim(), code)
}

/// Whether a 428 refuses a placement that WAS chosen (`CLUSTER_UNAVAILABLE`,
/// `UNKNOWN_CLUSTER_TYPE`) rather than asking for the first choice
/// (`CLUSTER_SELECTION_REQUIRED`). Without a known code, the message prefix
/// older platforms send decides.
fn rejected_cluster_choice(code: Option<&str>, message: &str) -> bool {
    match code {
        Some(
            "CLUSTER_UNAVAILABLE" | "UNKNOWN_CLUSTER_TYPE" | "PLATFORM_SHARED_POOL_UNAVAILABLE",
        ) => true,
        Some("CLUSTER_SELECTION_REQUIRED") => false,
        _ => message.starts_with("cluster_unavailable"),
    }
}

/// What a 428 from the deploy route asks of the CLI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PlacementRefusal {
    /// `DEDICATED_INFRASTRUCTURE_ACK_REQUIRED`: a yes to building dedicated
    /// infrastructure (`--acknowledge-dedicated`).
    AcknowledgeDedicated,
    /// `CLUSTER_SELECTION_REQUIRED`: a first choice (`--cluster-type`).
    ChooseFirst,
    /// A chosen placement was refused: pick another.
    RejectedChoice,
    /// A code this CLI does not know: shown as the platform sent it.
    Other,
}

fn classify_placement_refusal(code: Option<&str>, message: &str) -> PlacementRefusal {
    match code {
        Some(DEDICATED_ACK_REQUIRED) => PlacementRefusal::AcknowledgeDedicated,
        Some("CLUSTER_SELECTION_REQUIRED") => PlacementRefusal::ChooseFirst,
        Some(c) if rejected_cluster_choice(Some(c), message) => PlacementRefusal::RejectedChoice,
        Some(_) => PlacementRefusal::Other,
        // A platform from before codes: its message prefix decides.
        None if rejected_cluster_choice(None, message) => PlacementRefusal::RejectedChoice,
        None => PlacementRefusal::ChooseFirst,
    }
}

/// What a script does about each refusal code the platform sends
/// (`DeployRefusalCode` in forklaunch-platform
/// `deploy-refusal-codes.constants.ts`). Every code there has an entry, so a
/// refusal never ends without naming the flag or the change that answers it.
fn refusal_next_step(code: &str) -> Option<&'static str> {
    Some(match code {
        "UNKNOWN_COMPUTE" => "Pass --compute auto, scale-to-zero or always-on.",
        MICROVM_NOT_ENABLED => {
            "Scale to zero is not enabled on this platform yet. Run it again with --compute always-on."
        }
        MICROVM_NOT_ALLOWED_FOR_COMPLIANCE_ON_SHARED_POOL => {
            "A compliance-scoped application cannot scale to zero on a shared pool. Run it again with --compute always-on, or with --cluster-type dedicated to keep scale to zero."
        }
        "MICROVM_NOT_ALLOWED_FOR_FEDRAMP" => {
            "A FedRAMP-scoped application cannot scale to zero. Run it again with --compute always-on."
        }
        MISSING_CONFIGURATION => {
            "Set each variable listed with `forklaunch config set KEY=VALUE -e <environment> -r <region> [-s <component>]`, then run deploy create again."
        }
        "REGION_NOT_DEPLOYABLE" => {
            "Pass --region with a single AWS region (for example us-east-1), not an area or *."
        }
        "UNKNOWN_REGION" => "Pass --region with an AWS region name, for example us-east-1.",
        "PLATFORM_REGION_REFUSED" => {
            "The platform's own application is not deployed to this region. Pass another --region."
        }
        "DATA_RESIDENCY_VIOLATION" => {
            "The environment's data residency policy does not allow this region. Pass a --region the policy allows, or change the policy first."
        }
        "NO_RELEASE_TO_DEPLOY" => {
            "Create a release first with `forklaunch release create --version <version>`."
        }
        "CLUSTER_SELECTION_REQUIRED" => {
            "Pass --cluster-type platform-shared, org-shared or dedicated."
        }
        "CLUSTER_UNAVAILABLE" | "UNKNOWN_CLUSTER_TYPE" => {
            "Pass a --cluster-type the platform lists as available here."
        }
        "PLATFORM_SHARED_POOL_UNAVAILABLE" => {
            "Pass --cluster-type org-shared, or --cluster-type dedicated --acknowledge-dedicated, or deploy to a region where the platform pool runs."
        }
        DEDICATED_ACK_REQUIRED => {
            "Pass --acknowledge-dedicated (or --yes) to accept building dedicated infrastructure."
        }
        _ => return None,
    })
}

/// The platform's placement message without the legacy `code:` prefix that
/// repeats the code.
fn placement_message(refusal: &ClusterSelectionRequired) -> String {
    let message = refusal.message.trim();
    let message = message
        .strip_prefix("cluster_unavailable:")
        .or_else(|| message.strip_prefix("cluster_selection_required:"))
        .unwrap_or(message)
        .trim();
    let message = refusal
        .code
        .as_deref()
        .and_then(|code| message.strip_prefix(code))
        .and_then(|rest| rest.strip_prefix(':'))
        .map(str::trim)
        .filter(|rest| !rest.is_empty())
        .unwrap_or(message);
    if message.is_empty() {
        "the platform refused the deployment without saying why".to_string()
    } else {
        message.to_string()
    }
}

/// A 428 with a code this CLI has no handling for: the platform's message,
/// code and remediation, as sent. Returns the exit reason.
fn print_placement_refusal<W: Write>(
    out: &mut W,
    refusal: &ClusterSelectionRequired,
) -> Result<String> {
    let message = placement_message(refusal);
    writeln!(out, "Deployment refused by the platform:")?;
    writeln!(out, "  {}", message)?;
    if let Some(code) = refusal.code.as_deref() {
        writeln!(out, "  Code: {}", code)?;
    }
    let next = refusal
        .remediation
        .as_deref()
        .or_else(|| refusal.code.as_deref().and_then(refusal_next_step));
    if let Some(next) = next {
        writeln!(out)?;
        writeln!(out, "  {}", next)?;
    }
    Ok(format!(
        "{}{}",
        message,
        code_suffix(refusal.code.as_deref())
    ))
}

/// The exit message for a dedicated first deploy nobody acknowledged, with no
/// terminal to ask on.
fn dedicated_ack_required(
    refusal: &ClusterSelectionRequired,
    environment: &str,
    region: &str,
) -> String {
    format!(
        "This first deploy to {} ({}) builds dedicated infrastructure and needs an acknowledgement: {} Re-run with --acknowledge-dedicated (or --yes) to accept it.{}",
        environment,
        region,
        placement_message(refusal),
        code_suffix(refusal.code.as_deref())
    )
}

/// The exit message when `--cluster-type` WAS passed and the platform still
/// refused the placement, with no terminal to pick another on. The old
/// message told the caller to pass the flag they had just passed.
fn cluster_choice_refused(
    requested: &str,
    refusal: &ClusterSelectionRequired,
    available: &[&str],
    environment: &str,
    region: &str,
) -> String {
    let mut message = format!(
        "The platform refused --cluster-type {} for {} ({}): {}{}",
        requested,
        environment,
        region,
        placement_message(refusal),
        code_suffix(refusal.code.as_deref())
    );
    let others: Vec<&str> = available
        .iter()
        .copied()
        .filter(|t| *t != requested)
        .collect();
    if !others.is_empty() {
        message.push_str(&format!(
            ". Available here: --cluster-type <{}>",
            others.join("|")
        ));
    }
    if let Some(remediation) = refusal.remediation.as_deref() {
        message.push_str(&format!(". {}", remediation.trim()));
    }
    message
}

/// ` [CODE]` for an exit message, empty without a code.
fn code_suffix(code: Option<&str>) -> String {
    code.map(|c| format!(" [{}]", c)).unwrap_or_default()
}

#[derive(Debug, Deserialize)]
struct DeploymentErrorDetail {
    #[serde(rename = "type")]
    component_type: String,
    id: String,
    name: String,
    #[serde(rename = "missingKeys")]
    missing_keys: Vec<MissingKey>,
}

#[derive(Debug, Deserialize, Clone)]
struct MissingKey {
    #[serde(rename = "key")]
    name: String,
    component: Option<ComponentMetadata>,
    #[serde(rename = "defaultValue")]
    default_value: Option<String>,
    /// When true, the key already has a valid production value (included for review only).
    /// The platform names this `hasValue`; reading only `resolved` counted every
    /// already-set key as missing.
    #[serde(default, alias = "hasValue")]
    resolved: bool,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
struct ComponentMetadata {
    #[serde(rename = "type")]
    component_type: String,
    property: String,
    passthrough: Option<String>,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct DeploymentPreviewResponse {
    #[serde(rename = "applicationId")]
    application_id: String,
    #[serde(rename = "releaseVersion")]
    release_version: String,
    environment: String,
    region: String,
    variables: Vec<PreviewVariable>,
    summary: PreviewSummary,
    components: Option<Vec<PreviewComponent>>,
    #[serde(rename = "componentVariables")]
    component_variables: Option<Vec<PreviewComponentVariables>>,
}

#[derive(Debug, Deserialize)]
struct PreviewVariable {
    key: String,
    value: String,
    scope: String,
    #[serde(rename = "scopeId")]
    scope_id: Option<String>,
    source: String,
    #[allow(dead_code)]
    component: Option<ComponentMetadata>,
}

#[derive(Debug, Deserialize)]
struct PreviewSummary {
    total: u32,
    resolved: u32,
    existing: u32,
    empty: u32,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct PreviewComponent {
    name: String,
    #[serde(rename = "type")]
    component_type: String,
    #[serde(rename = "instanceSize")]
    instance_size: Option<String>,
    replicas: Option<u32>,
    #[serde(rename = "runtimeDependencies")]
    runtime_dependencies: Option<Vec<String>>,
    #[serde(rename = "workerType")]
    worker_type: Option<String>,
    concurrency: Option<u32>,
}

#[derive(Debug, Deserialize)]
struct PreviewComponentVariable {
    key: String,
    value: String,
    source: String,
}

#[derive(Debug, Deserialize)]
struct PreviewComponentVariables {
    name: String,
    #[serde(rename = "type")]
    component_type: String,
    variables: Vec<PreviewComponentVariable>,
}

#[derive(Debug, Serialize)]
struct UpdateEnvironmentVariablesRequest {
    region: String,
    variables: Vec<EnvironmentVariableUpdate>,
}

#[derive(Debug, Serialize, Clone)]
struct EnvironmentVariableUpdate {
    key: String,
    value: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    component: Option<ComponentMetadata>,
    #[serde(rename = "isUnset")]
    #[serde(skip_serializing_if = "Option::is_none")]
    is_unset: Option<bool>,
}

#[derive(Debug, Serialize)]
struct UpdateApplicationVariablesRequest {
    region: String,
    variables: Vec<EnvironmentVariableCreation>,
}

#[derive(Debug, Serialize)]
struct EnvironmentVariableCreation {
    key: String,
    value: String,
    source: String,
    required: bool,
    #[serde(rename = "hasValue")]
    has_value: bool,
    #[serde(rename = "isUnset")]
    #[serde(skip_serializing_if = "Option::is_none")]
    is_unset: Option<bool>,
}

/// Get a default value for a missing key from defaultValue or passthrough
fn get_default_value(key: &MissingKey) -> Option<&str> {
    key.default_value
        .as_deref()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| {
            key.component
                .as_ref()
                .and_then(|c| c.passthrough.as_deref())
                .filter(|v| !v.trim().is_empty())
        })
}

fn hint_for_key(key: &MissingKey) -> String {
    if let Some(ref comp) = key.component {
        match comp.property.as_str() {
            "port" => " (hint: port number 0–65535)".to_string(),
            "base64-bytes-32" => " (hint: base64-encoded 32-byte value)".to_string(),
            "base64-bytes-64" => " (hint: base64-encoded 64-byte value)".to_string(),
            other if !other.is_empty() => format!(" (hint: {})", other),
            _ => String::new(),
        }
    } else {
        String::new()
    }
}

fn write_missing_vars_template(
    blocked_error: &DeploymentBlockedError,
    environment: &str,
    region: &str,
    release_version: &str,
    application_id: &str,
    app_var_keys: &HashSet<String>,
    existing_config: &HashMap<String, String>,
) -> Result<PathBuf> {
    let temp_path =
        std::env::temp_dir().join(format!("forklaunch-env-{}-{}.env", environment, region));

    let now = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");

    let mut content = format!(
        "# ═══════════════════════════════════════════════════════════════════\n\
         # FORKLAUNCH DEPLOY — Missing Environment Variables\n\
         # ═══════════════════════════════════════════════════════════════════\n\
         # Deployment: {} -> {} ({})\n\
         # Generated: {}\n\
         #\n\
         # HOW TO USE:\n\
         #   1. Fill in ALL values marked with ⚠ below\n\
         #   2. Pre-filled values are already set — edit only if needed\n\
         #   3. Leave a value empty or set to NONE to keep it unset\n\
         #   4. Save the file, then press Enter in the terminal to continue\n\
         #\n\
         # VALUE FORMAT:\n\
         #   • Simple:    MY_VAR=somevalue\n\
         #   • Quoted:    MY_VAR=\"value with spaces\"\n\
         #   • Lines starting with # are comments (ignored)\n\
         #   • Do not modify lines starting with #@ (machine-readable metadata)\n\
         # ═══════════════════════════════════════════════════════════════════\n\n",
        release_version, environment, region, now
    );

    // --- APPLICATION section (shared vars, shown first) ---
    if !app_var_keys.is_empty() {
        // Collect in first-seen order across all details
        let mut seen = HashSet::new();
        let mut ordered: Vec<&MissingKey> = Vec::new();
        for detail in &blocked_error.details {
            for key in &detail.missing_keys {
                if app_var_keys.contains(&key.name) && !seen.contains(&key.name) {
                    seen.insert(key.name.clone());
                    ordered.push(key);
                }
            }
        }

        let needs_config: Vec<&&MissingKey> = ordered
            .iter()
            .filter(|k| {
                !k.resolved
                    && !existing_config.contains_key(&k.name)
                    && get_default_value(k).is_none()
            })
            .collect();
        let rejected: Vec<&&MissingKey> = ordered
            .iter()
            .filter(|k| !k.resolved && existing_config.contains_key(&k.name))
            .collect();
        let has_default: Vec<&&MissingKey> = ordered
            .iter()
            .filter(|k| {
                !k.resolved
                    && !existing_config.contains_key(&k.name)
                    && get_default_value(k).is_some()
            })
            .collect();
        let already_set: Vec<&&MissingKey> = ordered.iter().filter(|k| k.resolved).collect();

        let mut status_parts = Vec::new();
        if !needs_config.is_empty() {
            status_parts.push(format!("{} var(s) need configuration", needs_config.len()));
        }
        if !rejected.is_empty() {
            status_parts.push(format!("{} var(s) rejected", rejected.len()));
        }
        if !has_default.is_empty() {
            status_parts.push(format!("{} var(s) pre-filled", has_default.len()));
        }
        if !already_set.is_empty() {
            status_parts.push(format!("{} var(s) already set", already_set.len()));
        }
        let status_line = status_parts.join(", ");

        content.push_str(&format!(
            "#@type=application\n\
             #@id={}\n\
             #@name=Application\n\
             # ══════════════════════════════════════════════════════\n\
             # [APPLICATION] Shared across all components — {}\n\
             # ══════════════════════════════════════════════════════\n",
            application_id, status_line
        ));

        for key in &ordered {
            if key.resolved {
                // Already has a valid production value — show for review
                let val = existing_config
                    .get(&key.name)
                    .or(key.default_value.as_ref())
                    .cloned()
                    .unwrap_or_default();
                content.push_str(&format!("{}={}\n", key.name, val));
            } else if let Some(existing_val) = existing_config.get(&key.name) {
                // Has a value but backend rejected it (e.g., development-only URL)
                content.push_str(&format!(
                    "{}={} # ⚠ REJECTED — replace with production value\n",
                    key.name, existing_val
                ));
            } else if let Some(default_val) = get_default_value(key) {
                content.push_str(&format!(
                    "{}={} # default — edit if needed\n",
                    key.name, default_val
                ));
            } else {
                let hint = hint_for_key(key);
                content.push_str(&format!("{}= # ⚠ NEEDS CONFIGURATION{}\n", key.name, hint));
            }
        }
        content.push('\n');
    }

    // --- Per-component sections (only vars not already covered by application scope) ---
    for detail in &blocked_error.details {
        if detail.component_type == "application" {
            continue;
        }

        let component_keys: Vec<&MissingKey> = detail
            .missing_keys
            .iter()
            .filter(|k| !app_var_keys.contains(&k.name))
            .collect();

        // Include vars that actually need user action (not resolved)
        let actionable: Vec<&&MissingKey> = component_keys.iter().filter(|k| !k.resolved).collect();

        if actionable.is_empty() {
            continue;
        }

        let rejected_count = actionable
            .iter()
            .filter(|k| existing_config.contains_key(&k.name))
            .count();
        let needs_config_count = actionable
            .iter()
            .filter(|k| !existing_config.contains_key(&k.name) && get_default_value(k).is_none())
            .count();
        let has_default_count = actionable.len() - needs_config_count - rejected_count;

        let type_label = detail.component_type.to_uppercase();
        let mut comp_status_parts = Vec::new();
        if needs_config_count > 0 {
            comp_status_parts.push(format!("{} var(s) need configuration", needs_config_count));
        }
        if rejected_count > 0 {
            comp_status_parts.push(format!("{} var(s) rejected", rejected_count));
        }
        if has_default_count > 0 {
            comp_status_parts.push(format!("{} var(s) pre-filled", has_default_count));
        }
        let comp_status = comp_status_parts.join(", ");

        content.push_str(&format!(
            "#@type={}\n\
             #@id={}\n\
             #@name={}\n\
             # ══════════════════════════════════════════════════════\n\
             # [{}] {} — {}\n\
             # ══════════════════════════════════════════════════════\n",
            detail.component_type, detail.id, detail.name, type_label, detail.name, comp_status
        ));

        for key in actionable {
            if let Some(existing_val) = existing_config.get(&key.name) {
                // Has a value but backend rejected it (e.g., development-only URL)
                content.push_str(&format!(
                    "{}={} # ⚠ REJECTED — replace with production value\n",
                    key.name, existing_val
                ));
            } else if let Some(default_val) = get_default_value(key) {
                content.push_str(&format!(
                    "{}={} # default — edit if needed\n",
                    key.name, default_val
                ));
            } else {
                let hint = hint_for_key(key);
                content.push_str(&format!("{}= # ⚠ NEEDS CONFIGURATION{}\n", key.name, hint));
            }
        }
        content.push('\n');
    }

    std::fs::write(&temp_path, &content)
        .with_context(|| format!("Failed to write env template to {}", temp_path.display()))?;

    Ok(temp_path)
}

/// Parses the env template file and returns:
/// - a map of key → value for all non-empty entries
/// - a list of keys marked as unset (empty value or value set to "NONE")
fn parse_env_template(path: &Path) -> Result<(HashMap<String, String>, Vec<String>)> {
    let content = std::fs::read_to_string(path)
        .with_context(|| format!("Failed to read env template from {}", path.display()))?;

    let lines: Vec<&str> = content.lines().collect();
    let mut parsed: HashMap<String, String> = HashMap::new();
    let mut unset_keys: Vec<String> = Vec::new();

    let mut i = 0;
    while i < lines.len() {
        let line = lines[i].trim();

        if line.is_empty() || line.starts_with('#') {
            i += 1;
            continue;
        }

        if let Some(eq_pos) = line.find('=') {
            let key = line[..eq_pos].trim().to_string();
            let rest = line[eq_pos + 1..].trim();

            if !key.is_empty() {
                let value = extract_env_value(&lines, &mut i, rest);
                if value.is_empty() || value.eq_ignore_ascii_case("none") {
                    unset_keys.push(key);
                } else {
                    parsed.insert(key, value);
                }
            }
        }

        i += 1;
    }

    Ok((parsed, unset_keys))
}

fn collect_app_var_keys(blocked_error: &DeploymentBlockedError) -> HashSet<String> {
    let mut app_var_keys = HashSet::new();

    // Explicitly application-type details from the API
    for detail in &blocked_error.details {
        if detail.component_type == "application" {
            for key in &detail.missing_keys {
                app_var_keys.insert(key.name.clone());
            }
        }
    }

    // Keys appearing in 2+ component details are application-scoped
    let mut key_counts: HashMap<String, u32> = HashMap::new();
    for detail in &blocked_error.details {
        if detail.component_type != "application" {
            for key in &detail.missing_keys {
                *key_counts.entry(key.name.clone()).or_insert(0) += 1;
            }
        }
    }
    for (key, count) in key_counts {
        if count > 1 {
            app_var_keys.insert(key);
        }
    }

    app_var_keys
}

/// Best-effort check for whether this application has any prior deployment. Used only to
/// decide whether to print the one-line managed-mode hint on a first deploy, so any
/// uncertainty (request failure, unexpected shape) resolves to `false` and the hint is
/// never shown spuriously.
fn has_no_prior_deployments(auth_mode: &AuthMode, application_id: &str) -> bool {
    let url = format!(
        "{}/deployments/?applicationId={}&limit=1",
        get_platform_management_api_url(),
        application_id
    );
    let Ok(response) = http_client::get_with_auth(auth_mode, &url) else {
        return false;
    };
    if !response.status().is_success() {
        return false;
    }
    let Ok(value) = response.json::<serde_json::Value>() else {
        return false;
    };
    value
        .get("deployments")
        .and_then(|deployments| deployments.as_array())
        .map(|deployments| deployments.is_empty())
        .unwrap_or(false)
}

#[derive(Debug)]
pub(crate) struct CreateCommand;

impl CreateCommand {
    pub(crate) fn new() -> Self {
        Self {}
    }
}

impl CliCommand for CreateCommand {
    fn command(&self) -> Command {
        command("create", "Create a new deployment")
            .disable_version_flag(true)
            .arg(
                Arg::new("release")
                    .long("release")
                    .visible_alias("version")
                    .short('r')
                    .visible_short_alias('v')
                    .required(true)
                    .help("Release version to deploy (e.g., 1.0.0)"),
            )
            .arg(
                Arg::new("environment")
                    .long("environment")
                    .short('e')
                    .required(true)
                    .help("Environment name (e.g., staging, production)"),
            )
            .arg(
                Arg::new("region")
                    .long("region")
                    .required(true)
                    .help("AWS region (e.g., us-east-1)"),
            )
            .arg(
                Arg::new("distribution_config")
                    .long("distribution-config")
                    .help("Distribution strategy (centralized or distributed)"),
            )
            .arg(
                Arg::new("base_path")
                    .long("path")
                    .short('p')
                    .help("Path to application root (optional)"),
            )
            .arg(
                Arg::new("no-wait")
                    .long("no-wait")
                    .action(clap::ArgAction::SetTrue)
                    .help("Return as soon as the deployment is accepted. The exit code then says nothing about its outcome; follow it with `deploy info`"),
            )
            .arg(
                Arg::new("timeout")
                    .long("timeout")
                    .value_name("MINUTES")
                    .value_parser(clap::value_parser!(u64).range(1..))
                    .help("Stop waiting after this many minutes and exit 3 (default 45). The deployment continues on the platform"),
            )
            .arg(
                Arg::new("create-environment")
                    .long("create-environment")
                    .action(clap::ArgAction::SetTrue)
                    .help("Allow this deploy to create the environment if the application does not have one by that name"),
            )
            .arg(
                Arg::new("dry-run")
                    .long("dry-run")
                    .action(clap::ArgAction::SetTrue)
                    .help("Preview deployment without executing it"),
            )
            .arg(
                Arg::new("full")
                    .long("full")
                    .action(clap::ArgAction::SetTrue)
                    .help("Force a full deployment with Pulumi state refresh"),
            )
            .arg(
                Arg::new("cluster-type")
                    .long("cluster-type")
                    .value_parser(["platform-shared", "org-shared", "dedicated"])
                    .help("Cluster placement for the app's FIRST deploy to this environment/region: platform-shared (cheapest, ForkLaunch-managed hosts), org-shared (your org's shared hosts), or dedicated (your own cluster)"),
            )
            .arg(
                Arg::new("compute")
                    .long("compute")
                    .value_parser(COMPUTE_CHOICES)
                    .help("How services run on their FIRST deploy to this environment/region: scale-to-zero (suspended when idle, woken by the next request in about a second; you pay for the time awake), always-on (never waits), or auto (the default: scale to zero wherever a service can run that way, always on where it cannot). Change a service later with `forklaunch app compute`"),
            )
            .arg(
                Arg::new("node-env")
                    .long("node-env")
                    .value_parser(["production", "development"])
                    .help("NODE_ENV for this deployment (production or development). Asked on the first deploy to an environment that has none; without a terminal it defaults to production"),
            )
            .arg(
                Arg::new("yes")
                    .long("yes")
                    .short('y')
                    .action(clap::ArgAction::SetTrue)
                    .help("Accept building dedicated infrastructure (its own cluster, load balancer and monitoring) if this first deploy needs it, without asking. Needed without a terminal"),
            )
            .arg(
                Arg::new("acknowledge-dedicated")
                    .long("acknowledge-dedicated")
                    .action(clap::ArgAction::SetTrue)
                    .help("Accept up front that this first deploy builds dedicated infrastructure (its own cluster, load balancer and monitoring). Use with --cluster-type dedicated to run without a terminal; the platform stores the acknowledgement for this environment and region")
            )
            .arg(
                Arg::new("force")
                    .long("force")
                    .action(clap::ArgAction::SetTrue)
                    .help("Deploy even if this app is a managed template, the checkout's origin is not the application's repository, or the environment does not exist yet"),
            )
    }

    fn handler(&self, matches: &ArgMatches) -> Result<()> {
        let mut stdout = StandardStream::stdout(ColorChoice::Always);

        let auth_mode = resolve_auth()?;
        require_active_account(&auth_mode)?;
        let (_app_root, manifest) = require_manifest(matches)?;
        let application_id = require_integration(&manifest)?;

        let release_version = matches
            .get_one::<String>("release")
            .ok_or_else(|| anyhow::anyhow!("Release version is required. Use --release <VERSION> or -r <VERSION> (e.g., --release 1.0.0)"))?;

        let environment = matches
            .get_one::<String>("environment")
            .ok_or_else(|| anyhow::anyhow!("Environment is required"))?
            .to_lowercase();

        let region = matches
            .get_one::<String>("region")
            .ok_or_else(|| anyhow::anyhow!("Region is required"))?;

        let wait = !matches.get_flag("no-wait");
        let dry_run = matches.get_flag("dry-run");
        let force = matches.get_flag("force");
        let create_environment = matches.get_flag("create-environment");
        let max_wait = matches
            .get_one::<u64>("timeout")
            .map(|m| std::time::Duration::from_secs(m * 60))
            .unwrap_or(DEFAULT_WAIT);

        // Say which application this is about, and refuse the two ways a
        // deploy lands on the wrong one: a checkout whose origin is another
        // repository, and an environment that would be created as a side
        // effect. See deploy/target.rs.
        let target = resolve_target(
            &auth_mode,
            &application_id,
            &environment,
            manifest.git_repository.as_deref(),
        );
        confirm_target(
            &target,
            release_version,
            &environment,
            region,
            create_environment,
            force,
            &mut stdout,
        )?;

        // Managed-template guard. Whether an app is "managed" is a control-plane fact
        // (a template keyed by its source repository), not a manifest flag, so ask the
        // control plane. A managed template must be instantiated per customer via
        // `managed instance create`, never sent down the single-app deploy pipeline.
        // Detection is best-effort: it never fails the deploy on its own account.
        match detect_managed_template(&auth_mode, manifest.git_repository.as_deref()) {
            ManagedDetection::MatchedTemplate(slug) if !force => {
                bail!(
                    "This app is a managed template ({slug}). Launch customer instances with \
                     `forklaunch managed instance create --template {slug} --region {region}`, \
                     not `deploy create`. Pass --force to deploy it down the single-app pipeline anyway."
                );
            }
            ManagedDetection::MatchedTemplate(slug) => {
                log_warn!(
                    stdout,
                    "This app matches managed template ({}); deploying it as a single app because --force was given.",
                    slug
                );
                writeln!(stdout)?;
            }
            ManagedDetection::ManagedModeAvailableNoMatch => {
                // First deploy only: a one-line, non-blocking nudge that managed mode
                // exists, for the case where the user meant to publish a template.
                if has_no_prior_deployments(&auth_mode, &application_id) {
                    log_info!(
                        stdout,
                        "Managed mode is available here. If this app is meant to be launched per customer, see `forklaunch managed template --help`. Continuing with a single-app deploy."
                    );
                    writeln!(stdout)?;
                }
            }
            ManagedDetection::Inconclusive => {
                if std::env::var("FORKLAUNCH_DEBUG").is_ok() {
                    eprintln!(
                        "debug: managed-template detection was inconclusive (no /managed-mode route, non-session auth, or request failed); proceeding as a single-app deploy"
                    );
                }
            }
        }

        let config_pull_url = format!(
            "{}/config/pull?applicationId={}&region={}&environment={}",
            get_platform_management_api_url(),
            application_id,
            region,
            environment
        );
        // Fetch all existing non-empty config vars upfront — used for NODE_ENV detection
        // and to avoid re-prompting for vars already set during deploy
        let existing_config: HashMap<String, String> =
            http_client::get_with_auth(&auth_mode, &config_pull_url)
                .ok()
                .and_then(|r| {
                    if r.status().is_success() {
                        r.text().ok()
                    } else {
                        None
                    }
                })
                .map(|text| {
                    text.lines()
                        .filter_map(|line| {
                            let line = line.trim();
                            if line.starts_with('#') || line.is_empty() {
                                return None;
                            }
                            let (key, val) = line.split_once('=')?;
                            let val = val.trim().trim_matches('"').trim_matches('\'').to_string();
                            if !val.is_empty() {
                                Some((key.trim().to_string(), val))
                            } else {
                                None
                            }
                        })
                        .collect()
                })
                .unwrap_or_default();
        let existing_node_env = existing_config.get("NODE_ENV").cloned();

        // A region new to this environment starts with no configuration. When
        // another region of the environment has some, say so and name the
        // command that copies it, before the deploy gate refuses one variable
        // at a time.
        if existing_config.is_empty() && !auth_mode.is_hmac() {
            let elsewhere: Vec<(String, usize)> = target
                .environment_regions
                .iter()
                .filter(|r| r.as_str() != region.as_str())
                .map(|other| {
                    let url = format!(
                        "{}/config/pull?applicationId={}&region={}&environment={}",
                        get_platform_management_api_url(),
                        application_id,
                        other,
                        environment
                    );
                    let count = http_client::get_with_auth(&auth_mode, &url)
                        .ok()
                        .filter(|r| r.status().is_success())
                        .and_then(|r| r.text().ok())
                        .map(|text| count_valued_lines(&text))
                        .unwrap_or(0);
                    (other.clone(), count)
                })
                .collect();
            if let Some(hint) = config_elsewhere_hint(&environment, region, &elsewhere) {
                log_warn!(stdout, "{}", hint);
                writeln!(stdout)?;
            }
        }

        let node_env = match node_env_choice(
            matches.get_one::<String>("node-env").map(String::as_str),
            existing_node_env.is_some(),
            !dry_run && !auth_mode.is_hmac() && stdin_is_terminal(),
        ) {
            NodeEnvChoice::Flag(value) => Some(value),
            NodeEnvChoice::Keep => None,
            NodeEnvChoice::Ask => {
                let options = ["production", "development"];
                let selection = Select::with_theme(&ColorfulTheme::default())
                    .with_prompt("Is this a production or development deployment?")
                    .items(&options)
                    .default(0)
                    .interact()
                    .with_context(|| "Failed to read NODE_ENV selection (pass --node-env)")?;
                Some(options[selection].to_string())
            }
            NodeEnvChoice::Default => {
                if !dry_run && !auth_mode.is_hmac() {
                    log_info!(
                        stdout,
                        "No terminal to ask on: NODE_ENV defaults to production (pass --node-env development to change it)"
                    );
                }
                Some(DEFAULT_NODE_ENV.to_string())
            }
        };

        if !dry_run {
            if let Some(ref node_env_value) = node_env {
                let node_env_url = format!(
                    "{}/applications/{}/environments/{}/variables",
                    get_platform_management_api_url(),
                    application_id,
                    environment
                );
                let node_env_body = UpdateApplicationVariablesRequest {
                    region: region.clone(),
                    variables: vec![EnvironmentVariableCreation {
                        key: "NODE_ENV".to_string(),
                        value: node_env_value.clone(),
                        source: "application".to_string(),
                        required: false,
                        has_value: true,
                        is_unset: None,
                    }],
                };
                let node_env_response = http_client::put_with_auth(
                    &auth_mode,
                    &node_env_url,
                    serde_json::to_value(&node_env_body)?,
                )
                .with_context(|| "Failed to set NODE_ENV")?;
                if !node_env_response.status().is_success() {
                    log_error!(stdout, "Failed to set NODE_ENV={}", node_env_value);
                    bail!(
                        "Failed to set NODE_ENV: {}",
                        node_env_response.text().unwrap_or_default()
                    );
                }
                log_ok!(stdout, "Set NODE_ENV={}", node_env_value);
                writeln!(stdout)?;
            }
        }

        let mut request_body = CreateDeploymentRequest {
            application_id: application_id.clone(),
            release_version: release_version.clone(),
            environment: environment.clone(),
            region: region.clone(),
            distribution_config: Some(
                matches
                    .get_one::<String>("distribution_config")
                    .cloned()
                    .unwrap_or_else(|| "centralized".to_string()),
            ),
            force_refresh: if matches.get_flag("full") {
                Some(true)
            } else {
                None
            },
            cluster_type: matches.get_one::<String>("cluster-type").cloned(),
            compute: matches.get_one::<String>("compute").cloned(),
            force_single_app_deploy: if force { Some(true) } else { None },
            // Sent up front when asked for, so a script's single command gets
            // past the dedicated gate without a 428 round trip.
            acknowledge_dedicated: if matches.get_flag("acknowledge-dedicated") {
                Some(true)
            } else {
                None
            },
        };
        let assume_yes = matches.get_flag("yes") || matches.get_flag("acknowledge-dedicated");

        if dry_run {
            log_header!(
                stdout,
                Color::Cyan,
                "Deployment Preview: {} -> {} ({})",
                release_version,
                environment,
                region
            );
            writeln!(stdout)?;

            let preview_url = if auth_mode.is_hmac() {
                format!(
                    "{}/deployments/internal/preview",
                    get_platform_management_api_url()
                )
            } else {
                format!("{}/deployments/preview", get_platform_management_api_url())
            };

            let response = http_client::post_with_auth(
                &auth_mode,
                &preview_url,
                serde_json::to_value(&request_body)?,
            )
            .with_context(|| ERROR_FAILED_TO_SEND_REQUEST)?;

            if !response.status().is_success() {
                let error_text = response
                    .text()
                    .unwrap_or_else(|_| "Unknown error".to_string());
                log_error!(stdout, "Preview failed: {}", error_text);
                bail!("Failed to preview deployment: {}", error_text);
            }

            let response_text = response.text().with_context(|| "Failed to read response")?;
            let preview: DeploymentPreviewResponse = serde_json::from_str(&response_text)
                .with_context(|| format!("Failed to parse preview response: {}", response_text))?;

            if let Some(ref components) = preview.components {
                log_header!(stdout, Color::White, "Components:");
                for comp in components {
                    let size = comp.instance_size.as_deref().unwrap_or("default");
                    let replicas = comp.replicas.unwrap_or(1);
                    let deps = comp
                        .runtime_dependencies
                        .as_ref()
                        .map(|d| d.join(", "))
                        .unwrap_or_default();

                    match comp.component_type.as_str() {
                        "worker" => {
                            let wt = comp.worker_type.as_deref().unwrap_or("unknown");
                            let conc = comp
                                .concurrency
                                .map(|c| format!(", concurrency: {}", c))
                                .unwrap_or_default();
                            log_info!(
                                stdout,
                                "  [worker] {} — size: {}, replicas: {}, type: {}{}",
                                comp.name,
                                size,
                                replicas,
                                wt,
                                conc
                            );
                        }
                        _ => {
                            log_info!(
                                stdout,
                                "  [service] {} — size: {}, replicas: {}",
                                comp.name,
                                size,
                                replicas
                            );
                        }
                    }

                    if !deps.is_empty() {
                        log_info!(stdout, "    dependencies: {}", deps);
                    }
                }
                writeln!(stdout)?;
            }

            log_header!(
                stdout,
                Color::White,
                "Environment Variables: {} total",
                preview.summary.total
            );
            log_ok!(
                stdout,
                "  Resolved: {} (existing: {}, new: {})",
                preview.summary.resolved + preview.summary.existing,
                preview.summary.existing,
                preview.summary.resolved
            );

            if preview.summary.empty > 0 {
                log_warn!(stdout, "  Empty: {}", preview.summary.empty);
            }

            let temp_dir = std::env::temp_dir();
            let filename = format!(
                "forklaunch-deploy-preview-{}-{}-{}.env",
                environment, region, release_version
            );
            let temp_path = temp_dir.join(&filename);

            let mut file_content = String::new();
            file_content.push_str(&format!(
                "# Deployment Preview: {} -> {} ({})\n# Release: {}\n# Generated: {}\n#\n# Sources:\n#   [infrastructure]    = injected by Pulumi at deploy time (placeholder shown)\n#   [application]       = stored application-scoped variable\n#   [component]         = stored component-scoped variable\n#   [manifest-resolved] = resolved from manifest (key material, platform vars)\n#   [empty]             = NEEDS CONFIGURATION before deploying\n\n",
                release_version, environment, region, release_version,
                chrono::Local::now().format("%Y-%m-%d %H:%M:%S")
            ));

            if let Some(ref comp_vars) = preview.component_variables {
                let components_ref = preview.components.as_ref();

                for cv in comp_vars {
                    let comp_meta =
                        components_ref.and_then(|comps| comps.iter().find(|c| c.name == cv.name));

                    let type_label = cv.component_type.to_uppercase();
                    let meta_line = if let Some(meta) = comp_meta {
                        let size = meta.instance_size.as_deref().unwrap_or("default");
                        let replicas = meta.replicas.unwrap_or(1);
                        let deps = meta
                            .runtime_dependencies
                            .as_ref()
                            .map(|d| d.join(", "))
                            .unwrap_or_else(|| "none".to_string());
                        match cv.component_type.as_str() {
                            "worker" => {
                                let wt = meta.worker_type.as_deref().unwrap_or("unknown");
                                let conc = meta
                                    .concurrency
                                    .map(|c| format!(", concurrency={}", c))
                                    .unwrap_or_default();
                                format!(
                                    " — size={}, replicas={}, type={}{}, deps=[{}]",
                                    size, replicas, wt, conc, deps
                                )
                            }
                            _ => {
                                format!(" — size={}, replicas={}, deps=[{}]", size, replicas, deps)
                            }
                        }
                    } else {
                        String::new()
                    };

                    file_content.push_str(&format!(
                        "# ══════════════════════════════════════════════════════\n# [{}] {}{}\n# ══════════════════════════════════════════════════════\n",
                        type_label, cv.name, meta_line
                    ));

                    let infra_count = cv
                        .variables
                        .iter()
                        .filter(|v| v.source == "infrastructure")
                        .count();
                    let app_count = cv
                        .variables
                        .iter()
                        .filter(|v| v.source == "application")
                        .count();
                    let comp_count = cv
                        .variables
                        .iter()
                        .filter(|v| v.source == "component")
                        .count();
                    let resolved_count = cv
                        .variables
                        .iter()
                        .filter(|v| v.source == "manifest-resolved")
                        .count();
                    let empty_count = cv.variables.iter().filter(|v| v.source == "empty").count();

                    file_content.push_str(&format!(
                        "# {} total: {} infrastructure, {} application, {} component, {} manifest-resolved, {} empty\n#\n",
                        cv.variables.len(), infra_count, app_count, comp_count, resolved_count, empty_count
                    ));

                    let mut current_source = String::new();
                    for var in &cv.variables {
                        if var.source != current_source {
                            if !current_source.is_empty() {
                                file_content.push('\n');
                            }
                            current_source = var.source.clone();
                            file_content.push_str(&format!("# --- {} ---\n", current_source));
                        }

                        let source_tag = match var.source.as_str() {
                            "empty" => " # ⚠ NEEDS CONFIGURATION",
                            _ => "",
                        };
                        file_content
                            .push_str(&format!("{}={}{}\n", var.key, var.value, source_tag));
                    }
                    file_content.push_str("\n\n");
                }
            } else {
                let mut grouped: BTreeMap<String, Vec<&PreviewVariable>> = BTreeMap::new();
                for var in &preview.variables {
                    let group_key = if var.scope == "application" {
                        "APPLICATION".to_string()
                    } else {
                        format!(
                            "{}:{}",
                            var.scope.to_uppercase(),
                            var.scope_id.as_deref().unwrap_or("unknown")
                        )
                    };
                    grouped.entry(group_key).or_default().push(var);
                }

                for (scope_label, vars) in &grouped {
                    file_content.push_str(&format!("# ── {} ──\n", scope_label));
                    for var in vars {
                        let source_tag = match var.source.as_str() {
                            "empty" => " # [empty] NEEDS CONFIGURATION",
                            "existing" => " # [existing]",
                            "resolved" => " # [resolved]",
                            other => {
                                file_content.push_str(&format!(" # [{}]", other));
                                ""
                            }
                        };
                        file_content
                            .push_str(&format!("{}={}{}\n", var.key, var.value, source_tag));
                    }
                    file_content.push('\n');
                }

                if let Some(ref components) = preview.components {
                    file_content.push_str("# ── RESOURCE SUMMARY ──\n");
                    for comp in components {
                        let size = comp.instance_size.as_deref().unwrap_or("default");
                        let replicas = comp.replicas.unwrap_or(1);
                        let deps = comp
                            .runtime_dependencies
                            .as_ref()
                            .map(|d| d.join(", "))
                            .unwrap_or_else(|| "none".to_string());

                        match comp.component_type.as_str() {
                            "worker" => {
                                let wt = comp.worker_type.as_deref().unwrap_or("unknown");
                                let conc = comp
                                    .concurrency
                                    .map(|c| format!(", concurrency={}", c))
                                    .unwrap_or_default();
                                file_content.push_str(&format!(
                                    "# [worker] {} — size={}, replicas={}, type={}{}, deps=[{}]\n",
                                    comp.name, size, replicas, wt, conc, deps
                                ));
                            }
                            _ => {
                                file_content.push_str(&format!(
                                    "# [service] {} — size={}, replicas={}, deps=[{}]\n",
                                    comp.name, size, replicas, deps
                                ));
                            }
                        }
                    }
                    file_content.push('\n');
                }
            }

            std::fs::write(&temp_path, &file_content).with_context(|| {
                format!("Failed to write preview file to {}", temp_path.display())
            })?;

            writeln!(stdout)?;
            log_ok!(stdout, "Full preview written to: {}", temp_path.display());

            writeln!(stdout)?;
            log_info!(stdout, "This was a dry run. No deployment was created.");

            return Ok(());
        }

        log_header!(
            stdout,
            Color::Cyan,
            "Creating deployment: {} -> {} ({})",
            release_version,
            environment,
            region
        );
        writeln!(stdout)?;

        let url = if auth_mode.is_hmac() {
            format!("{}/deployments/internal", get_platform_management_api_url())
        } else {
            format!("{}/deployments", get_platform_management_api_url())
        };

        let mut retry_count = 0;
        const MAX_RETRIES: u32 = 3;

        loop {
            let response =
                http_client::post_with_auth(&auth_mode, &url, serde_json::to_value(&request_body)?)
                    .with_context(|| ERROR_FAILED_TO_SEND_REQUEST)?;

            let status = response.status();

            if status.is_success() {
                let response_text = response.text().with_context(|| "Failed to read response")?;
                let deployment: CreateDeploymentResponse = serde_json::from_str(&response_text)
                    .with_context(|| {
                        format!("Failed to parse deployment response: {}", response_text)
                    })?;

                let dashboard_url = format!(
                    "{}/dashboard/deployments/{}",
                    get_platform_ui_url(),
                    deployment.id
                );

                log_ok!(stdout, "Triggered deployment: {}", dashboard_url);
                log_info!(stdout, "Ctrl+C will not cancel the deployment");
                if let Some(warning) = deployment
                    .metadata
                    .as_ref()
                    .and_then(|m| m.placement_warning.as_deref())
                {
                    log_warn!(stdout, "{}", warning);
                }

                if let Some(remediation) = deployment
                    .remediation
                    .as_ref()
                    .filter(|r| !r.unset_variables.is_empty())
                {
                    writeln!(stdout)?;
                    log_warn!(
                        stdout,
                        "First deploy: {} variable(s) the app marks optional have no value. A container that reads one at start-up will not boot:",
                        remediation.unset_variables.len()
                    );
                    print_remediation(&mut stdout, remediation)?;
                }

                if wait {
                    writeln!(stdout)?;
                    stream_deployment_status_for(
                        &auth_mode,
                        &deployment.id,
                        Some(&environment),
                        Some(region.as_str()),
                        max_wait,
                        &mut stdout,
                    )?;
                    writeln!(stdout)?;
                    log_info!(stdout, "Dashboard: {}", dashboard_url);
                } else {
                    writeln!(stdout)?;
                    writeln!(stdout, "Deployment started; not waiting for it to finish.")?;
                    writeln!(
                        stdout,
                        "This exit code says nothing about the deployment's outcome."
                    )?;
                    writeln!(
                        stdout,
                        "  Follow it:  forklaunch deploy info --deployment {}",
                        deployment.id
                    )?;
                    writeln!(stdout, "  Dashboard:  {}", dashboard_url)?;
                }
                break;
            } else if status.as_u16() == 428 {
                // First-deploy cluster selection: the platform wants an explicit
                // placement choice, and sends the options with cost estimates.
                let error_text = response.text().unwrap_or_default();
                let selection_required: ClusterSelectionRequired =
                    serde_json::from_str(&error_text).with_context(|| {
                        format!("Failed to parse cluster selection response: {}", error_text)
                    })?;

                // The control plane sends two different 428s down this path, and
                // they mean opposite things to the user:
                //   cluster_selection_required — nothing has been chosen yet
                //   cluster_unavailable        — a choice WAS made and is refused
                // Printing the same "this is the first deployment" header for both
                // told a user who had already chosen at `app create` that they had
                // never chosen, and silently dropped the server's explanation.
                if std::env::var("FORKLAUNCH_DEBUG").is_ok() {
                    eprintln!(
                        "debug: cluster selection (428{}): {error_text}",
                        selection_required
                            .code
                            .as_deref()
                            .map(|c| format!(", code {c}"))
                            .unwrap_or_default()
                    );
                }
                let refusal_kind = classify_placement_refusal(
                    selection_required.code.as_deref(),
                    &selection_required.message,
                );
                // A code this CLI does not know: say exactly what the platform
                // said. Showing the first-deploy menu for it hid the real reason.
                if refusal_kind == PlacementRefusal::Other {
                    writeln!(stdout)?;
                    let reason = print_placement_refusal(&mut stdout, &selection_required)?;
                    bail!("Deployment refused: {}", reason);
                }
                // Dedicated infrastructure needs a yes before it is built.
                if refusal_kind == PlacementRefusal::AcknowledgeDedicated {
                    if request_body.acknowledge_dedicated == Some(true) {
                        bail!(
                            "The platform still asks to acknowledge dedicated infrastructure: {}",
                            selection_required.message
                        );
                    }
                    writeln!(stdout)?;
                    log_header!(
                        stdout,
                        Color::Yellow,
                        "This first deploy builds dedicated infrastructure"
                    );
                    writeln!(stdout)?;
                    if let Some(plan) = &selection_required.plan {
                        for line in render_dedicated_plan(plan) {
                            writeln!(stdout, "  {}", line)?;
                        }
                    } else {
                        writeln!(stdout, "  {}", selection_required.message)?;
                    }
                    writeln!(stdout)?;
                    let accepted = if assume_yes {
                        log_info!(stdout, "--yes: accepting dedicated infrastructure");
                        true
                    } else if stdin_is_terminal() && !auth_mode.is_hmac() {
                        Confirm::with_theme(&ColorfulTheme::default())
                            .with_prompt(format!(
                                "Build dedicated infrastructure for {} ({})?",
                                environment, region
                            ))
                            .default(false)
                            .interact()?
                    } else {
                        bail!(
                            "{}",
                            dedicated_ack_required(&selection_required, &environment, region)
                        );
                    };
                    if !accepted {
                        bail!(
                            "Not deployed: nothing was built. {}",
                            selection_required.remediation.as_deref().unwrap_or("")
                        );
                    }
                    request_body.acknowledge_dedicated = Some(true);
                    continue;
                }

                // A cluster type that was passed and still drew a 428 was
                // refused, whatever the code: never call that a first choice.
                let rejected_choice = refusal_kind == PlacementRefusal::RejectedChoice
                    || request_body.cluster_type.is_some();

                writeln!(stdout)?;
                if rejected_choice {
                    log_header!(
                        stdout,
                        Color::Yellow,
                        "That cluster isn't available for this app"
                    );
                    writeln!(stdout)?;
                    writeln!(stdout, "  {}", placement_message(&selection_required))?;
                    if let Some(code) = selection_required.code.as_deref() {
                        writeln!(stdout, "  Code: {}", code)?;
                    }
                    writeln!(stdout)?;
                    writeln!(
                        stdout,
                        "  Pick another placement for {} ({}):",
                        environment, region
                    )?;
                } else {
                    log_header!(stdout, Color::Cyan, "First deploy — choose a cluster");
                    writeln!(stdout)?;
                    writeln!(
                        stdout,
                        "  This is the first deployment of this application to {} ({}).",
                        environment, region
                    )?;
                    writeln!(
                        stdout,
                        "  Pick where its compute should run (estimates are monthly, compute only):"
                    )?;
                }
                writeln!(stdout)?;
                for opt in &selection_required.cluster_options {
                    let availability = if opt.available {
                        format!("~${:.2}/mo", opt.estimated_monthly_usd)
                    } else {
                        "unavailable".to_string()
                    };
                    writeln!(stdout, "  • {:<32} {}", opt.label, availability)?;
                    writeln!(stdout, "      {}", opt.description)?;
                    // The isolation consequence, not just the price — this is the
                    // half of the tradeoff the price alone cannot express.
                    if let Some(isolation) = opt.isolation_line() {
                        writeln!(stdout, "      {}", isolation)?;
                    }
                    if let Some(reason) = &opt.unavailable_reason {
                        writeln!(stdout, "      ({})", reason)?;
                    }
                }
                writeln!(stdout)?;

                let available: Vec<&ClusterOption> = selection_required
                    .cluster_options
                    .iter()
                    .filter(|o| o.available)
                    .collect();
                if available.is_empty() {
                    bail!(
                        "No cluster options are available: {}{}",
                        selection_required.message,
                        code_suffix(selection_required.code.as_deref())
                    );
                }

                if !stdin_is_terminal() {
                    // No safe default: the choice decides who shares the hosts
                    // and what the app costs, so it must be stated.
                    let available_types: Vec<&str> =
                        available.iter().map(|o| o.cluster_type.as_str()).collect();
                    match request_body.cluster_type.as_deref() {
                        Some(requested) => bail!(
                            "{}",
                            cluster_choice_refused(
                                requested,
                                &selection_required,
                                &available_types,
                                &environment,
                                region
                            )
                        ),
                        None => bail!(
                            "{}{}",
                            cluster_flag_required(&available_types, request_body.compute.is_some()),
                            code_suffix(selection_required.code.as_deref())
                        ),
                    }
                }

                let items: Vec<String> = available
                    .iter()
                    .map(|o| format!("{} (~${:.2}/mo)", o.label, o.estimated_monthly_usd))
                    .collect();
                let selection = Select::with_theme(&ColorfulTheme::default())
                    .with_prompt("Cluster type for this application")
                    .items(&items)
                    .default(0)
                    .interact()?;
                request_body.cluster_type = Some(available[selection].cluster_type.clone());
                log_ok!(
                    stdout,
                    "Selected cluster: {}",
                    available[selection].cluster_type
                );
                writeln!(stdout)?;
                // The same first deploy decides how the services run. Asked
                // here because this is the one moment the CLI knows the
                // deploy is a first one; `--compute` answers it up front.
                if request_body.compute.is_none() && !stdin_is_terminal() {
                    // Unreachable today (the cluster choice above needs a
                    // terminal too), but if it ever is reached, `auto` is what
                    // the control plane assumes for an omitted `compute`.
                    request_body.compute = Some(COMPUTE_CHOICES[0].to_string());
                } else if request_body.compute.is_none() {
                    let labels: Vec<&str> =
                        COMPUTE_PROMPT.iter().map(|(label, _)| *label).collect();
                    let picked = Select::with_theme(&ColorfulTheme::default())
                        .with_prompt("How should its services run")
                        .items(&labels)
                        .default(0)
                        .interact()?;
                    request_body.compute = Some(COMPUTE_PROMPT[picked].1.to_string());
                    log_ok!(stdout, "Selected compute: {}", COMPUTE_PROMPT[picked].1);
                    writeln!(stdout)?;
                }
                continue;
            } else if status.as_u16() == 400 {
                let error_text = response.text().unwrap_or_default();

                if std::env::var("FORKLAUNCH_DEBUG").is_ok() {
                    match body_code(&error_text) {
                        Some(code) => {
                            eprintln!("debug: deployment refused (400, code {code}): {error_text}")
                        }
                        None => eprintln!("debug: deployment refused (400): {error_text}"),
                    }
                }

                if let Ok(blocked_error) =
                    serde_json::from_str::<DeploymentBlockedError>(&error_text)
                {
                    // Only a round that saved variables earns another request:
                    // resending an unchanged request gets the same answer.
                    retry_count += 1;
                    if retry_count > MAX_RETRIES {
                        log_error!(
                            stdout,
                            "Deployment still blocked after saving variables {} times",
                            MAX_RETRIES
                        );
                        bail!(
                            "Deployment still blocked after saving variables {} times: {}{}",
                            MAX_RETRIES,
                            blocked_error.message,
                            code_suffix(blocked_error.sent_code())
                        );
                    }

                    let project_names: Vec<String> =
                        manifest.projects.iter().map(|p| p.name.clone()).collect();
                    let mut blocked_error = blocked_error;
                    if let BlockedOutcome::Refused { injected } =
                        classify_blocked(&mut blocked_error, &project_names)
                    {
                        writeln!(stdout)?;
                        let reason = print_refusal(
                            &mut stdout,
                            &blocked_error,
                            &injected,
                            request_body.compute.as_deref(),
                        )?;
                        bail!("Deployment refused: {}", reason);
                    }

                    // Nobody can fill in the template without a terminal: list
                    // what is missing and how to set it, then stop.
                    if auth_mode.is_hmac() || !stdin_is_terminal() {
                        writeln!(stdout)?;
                        log_error!(stdout, "Deployment blocked: {}", blocked_error.message);

                        if let Some(remediation) = blocked_error
                            .remediation
                            .as_ref()
                            .filter(|r| !r.unset_variables.is_empty())
                        {
                            writeln!(stdout, "Set each variable, then redeploy:")?;
                            print_remediation(&mut stdout, remediation)?;
                            bail!(
                                "Deployment blocked: {} environment variable(s) have no value.{}",
                                remediation.unset_variables.len(),
                                code_suffix(blocked_error.sent_code())
                            );
                        }

                        for detail in &blocked_error.details {
                            writeln!(
                                stdout,
                                "  {} '{}': missing keys: {}",
                                detail.component_type,
                                detail.name,
                                detail
                                    .missing_keys
                                    .iter()
                                    .filter(|k| !k.resolved)
                                    .map(|k| k.name.as_str())
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            )?;
                        }

                        bail!(
                            "Deployment blocked due to missing environment variables. Set each with `forklaunch config set KEY=VALUE -e {} -r {} [-s <component>]`, then run deploy create again.{}",
                            environment,
                            region,
                            code_suffix(blocked_error.sent_code())
                        );
                    }

                    writeln!(stdout)?;
                    log_warn!(stdout, "Deployment blocked — missing environment variables");
                    writeln!(stdout)?;

                    let app_var_keys = collect_app_var_keys(&blocked_error);

                    // Print grouped counts matching the file structure
                    {
                        let mut seen = HashSet::new();
                        let app_missing = blocked_error
                            .details
                            .iter()
                            .flat_map(|d| &d.missing_keys)
                            .filter(|k| {
                                app_var_keys.contains(&k.name)
                                    && seen.insert(k.name.clone())
                                    && !k.resolved
                            })
                            .count();
                        if app_missing > 0 {
                            log_warn!(
                                stdout,
                                "  [APPLICATION] {} shared variable(s) need configuration",
                                app_missing
                            );
                        }
                        for detail in &blocked_error.details {
                            if detail.component_type == "application" {
                                continue;
                            }
                            let missing = detail
                                .missing_keys
                                .iter()
                                .filter(|k| !app_var_keys.contains(&k.name) && !k.resolved)
                                .count();
                            if missing == 0 {
                                continue;
                            }
                            log_warn!(
                                stdout,
                                "  [{}] {} — {} variable(s) need configuration",
                                detail.component_type.to_uppercase(),
                                detail.name,
                                missing
                            );
                        }
                    }
                    writeln!(stdout)?;

                    let temp_path = write_missing_vars_template(
                        &blocked_error,
                        &environment,
                        region,
                        release_version,
                        &application_id,
                        &app_var_keys,
                        &existing_config,
                    )?;

                    writeln!(
                        stdout,
                        "Fill in the required variables, then press Enter to continue:"
                    )?;
                    writeln!(stdout, "  {}", temp_path.display())?;
                    writeln!(stdout)?;

                    // Wait for user to edit, then parse and validate
                    let final_unset_keys: Vec<String>;
                    let collected: HashMap<String, String> = loop {
                        let mut _enter = String::new();
                        std::io::stdin().read_line(&mut _enter)?;

                        let (mut parsed, unset_keys) = parse_env_template(&temp_path)?;

                        // Confirm unset vars with the user before proceeding
                        if !unset_keys.is_empty() {
                            writeln!(stdout)?;
                            writeln!(
                                stdout,
                                "The following variables will be marked as UNSET (not sent to deployment):"
                            )?;
                            for var in &unset_keys {
                                writeln!(stdout, "  • {}", var)?;
                            }
                            writeln!(stdout)?;

                            let confirmed = Confirm::with_theme(&ColorfulTheme::default())
                                .with_prompt("Continue with these variables unset?")
                                .default(true)
                                .interact()?;

                            if !confirmed {
                                writeln!(stdout, "Edit the file and press Enter to continue:")?;
                                writeln!(stdout, "  {}", temp_path.display())?;
                                writeln!(stdout)?;
                                continue;
                            }
                        }

                        final_unset_keys = unset_keys;
                        // Merge in existing_config for vars not in the file
                        for (k, v) in &existing_config {
                            parsed.entry(k.clone()).or_insert_with(|| v.clone());
                        }
                        break parsed;
                    };
                    let unset_set: HashSet<String> = final_unset_keys.into_iter().collect();

                    // --- Submit phase ---
                    // Post app-scoped vars to the application endpoint
                    let mut app_vars: Vec<EnvironmentVariableCreation> = app_var_keys
                        .iter()
                        .filter_map(|k| {
                            if unset_set.contains(k) {
                                return None; // handled separately below
                            }
                            collected.get(k).map(|v| EnvironmentVariableCreation {
                                key: k.clone(),
                                value: v.clone(),
                                source: "application".to_string(),
                                required: false,
                                has_value: true,
                                is_unset: None,
                            })
                        })
                        .collect();
                    // Add unset app-scoped vars
                    for k in &unset_set {
                        if app_var_keys.contains(k) {
                            app_vars.push(EnvironmentVariableCreation {
                                key: k.clone(),
                                value: String::new(),
                                source: "application".to_string(),
                                required: false,
                                has_value: false,
                                is_unset: Some(true),
                            });
                        }
                    }
                    if !app_vars.is_empty() {
                        let update_url = format!(
                            "{}/applications/{}/environments/{}/variables",
                            get_platform_management_api_url(),
                            application_id,
                            environment
                        );
                        let update_body = UpdateApplicationVariablesRequest {
                            region: region.clone(),
                            variables: app_vars,
                        };
                        let resp = http_client::put_with_auth(
                            &auth_mode,
                            &update_url,
                            serde_json::to_value(&update_body)?,
                        )
                        .with_context(|| "Failed to save application environment variables")?;
                        if !resp.status().is_success() {
                            log_error!(stdout, "Failed to save application variables");
                            bail!(
                                "Failed to save application variables: {}",
                                resp.text().unwrap_or_default()
                            );
                        }
                        log_ok!(stdout, "Saved application variables");
                    }

                    // Post every component's full set of missing vars (app-scoped + component-scoped)
                    // so the per-component deploy check passes
                    for detail in &blocked_error.details {
                        if detail.component_type == "application" {
                            continue;
                        }
                        let mut vars: Vec<EnvironmentVariableUpdate> = detail
                            .missing_keys
                            .iter()
                            .filter(|k| {
                                !app_var_keys.contains(&k.name) && !unset_set.contains(&k.name)
                            })
                            .filter_map(|k| {
                                collected.get(&k.name).map(|v| EnvironmentVariableUpdate {
                                    key: k.name.clone(),
                                    value: v.clone(),
                                    component: k.component.clone(),
                                    is_unset: None,
                                })
                            })
                            .collect();
                        // Add unset component-scoped vars
                        for k in &detail.missing_keys {
                            if !app_var_keys.contains(&k.name) && unset_set.contains(&k.name) {
                                vars.push(EnvironmentVariableUpdate {
                                    key: k.name.clone(),
                                    value: String::new(),
                                    component: k.component.clone(),
                                    is_unset: Some(true),
                                });
                            }
                        }
                        if vars.is_empty() {
                            continue;
                        }
                        let update_url = if detail.component_type == "worker" {
                            format!(
                                "{}/workers/{}/environments/{}/variables",
                                get_platform_management_api_url(),
                                detail.id,
                                environment
                            )
                        } else {
                            format!(
                                "{}/services/{}/environments/{}/variables",
                                get_platform_management_api_url(),
                                detail.id,
                                environment
                            )
                        };
                        let update_body = UpdateEnvironmentVariablesRequest {
                            region: region.clone(),
                            variables: vars,
                        };
                        let resp = http_client::put_with_auth(
                            &auth_mode,
                            &update_url,
                            serde_json::to_value(&update_body)?,
                        )
                        .with_context(|| "Failed to save environment variables")?;
                        if !resp.status().is_success() {
                            log_error!(stdout, "Failed to save variables for {}", detail.name);
                            bail!(
                                "Failed to save variables for {}: {}",
                                detail.name,
                                resp.text().unwrap_or_default()
                            );
                        }
                        log_ok!(stdout, "Saved variables for {}", detail.name);
                    }

                    writeln!(stdout)?;
                    log_ok!(stdout, "Variables saved. Retrying deployment...");
                    writeln!(stdout)?;
                    continue;
                } else {
                    log_error!(stdout, "Deployment failed");
                    bail!("Deployment failed: {}", describe_error_body(&error_text));
                }
            } else if status.as_u16() == 409 {
                let error_text = response
                    .text()
                    .unwrap_or_else(|_| "Unknown error".to_string());

                log_error!(stdout, "Deployment conflict");

                bail!(
                    "Deployment conflict: {}. Wait for the current deployment to complete or cancel it first.",
                    describe_error_body(&error_text)
                );
            } else if status.as_u16() == 403 {
                let error_text = response
                    .text()
                    .unwrap_or_else(|_| "Unknown error".to_string());

                log_error!(stdout, "Forbidden");

                bail!("{}", describe_error_body(&error_text));
            } else {
                let error_text = response
                    .text()
                    .unwrap_or_else(|_| "Unknown error".to_string());

                log_error!(stdout, "Failed to create deployment (Status: {})", status);

                bail!(
                    "Failed to create deployment: {} (Status: {})",
                    describe_error_body(&error_text),
                    status
                );
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod compute_choice_tests {
    use super::*;

    fn deploy_cmd() -> Command {
        CreateCommand::new().command().version("0.0.0-test")
    }

    fn request(compute: Option<&str>) -> serde_json::Value {
        serde_json::to_value(CreateDeploymentRequest {
            application_id: "app-1".to_string(),
            release_version: "1.0.0".to_string(),
            environment: "production".to_string(),
            region: "us-west-2".to_string(),
            distribution_config: None,
            force_refresh: None,
            cluster_type: None,
            compute: compute.map(str::to_string),
            force_single_app_deploy: None,
            acknowledge_dedicated: None,
        })
        .unwrap()
    }

    #[test]
    fn the_flag_takes_each_mode_and_nothing_else() {
        for mode in COMPUTE_CHOICES {
            let matches = deploy_cmd()
                .try_get_matches_from([
                    "create",
                    "--release",
                    "1.0.0",
                    "--environment",
                    "production",
                    "--region",
                    "us-west-2",
                    "--compute",
                    mode,
                ])
                .unwrap();
            assert_eq!(matches.get_one::<String>("compute").unwrap(), mode);
        }
        // The stored value is not what a person types.
        assert!(
            deploy_cmd()
                .try_get_matches_from([
                    "create",
                    "--release",
                    "1.0.0",
                    "--environment",
                    "production",
                    "--region",
                    "us-west-2",
                    "--compute",
                    "microvm",
                ])
                .is_err()
        );
    }

    #[test]
    fn nothing_is_sent_when_nothing_was_chosen() {
        // An absent field is how the control plane knows to apply its own
        // default, and how an older control plane stays unaffected.
        assert!(request(None).get("compute").is_none());
        assert_eq!(request(Some("always-on"))["compute"], "always-on");
    }

    #[test]
    fn the_prompt_defaults_to_scale_to_zero_where_possible() {
        assert_eq!(COMPUTE_PROMPT[0].1, "auto");
        assert!(COMPUTE_PROMPT[0].0.starts_with("Scale to zero"));
        for (_, value) in COMPUTE_PROMPT {
            assert!(COMPUTE_CHOICES.contains(&value));
        }
    }
}

#[cfg(test)]
mod cluster_option_tests {
    use super::*;

    fn option_json(compliance: &str) -> String {
        format!(
            r#"{{
                "clusterType": "platform-shared",
                "label": "Platform shared cluster",
                "description": "Packed onto ForkLaunch-managed shared hosts.",
                "available": true,
                "estimatedMonthlyUsd": 2.0,
                "compliance": {compliance}
            }}"#
        )
    }

    #[test]
    fn cross_tenant_hosting_is_stated_outright() {
        let option: ClusterOption = serde_json::from_str(&option_json(
            r#"{"crossTenantHosts": true, "complianceCapable": false,
                "notes": [], "frameworks": []}"#,
        ))
        .unwrap();
        assert_eq!(
            option.isolation_line().unwrap(),
            "Shares hosts with other organizations"
        );
    }

    #[test]
    fn blocked_frameworks_are_named_rather_than_implied() {
        let option: ClusterOption = serde_json::from_str(&option_json(
            r#"{"crossTenantHosts": true, "complianceCapable": false, "notes": [],
                "frameworks": [
                  {"framework": "HIPAA", "impact": "blocked", "reason": "cross-tenant"},
                  {"framework": "GDPR", "impact": "not-affected", "reason": "n/a"},
                  {"framework": "SOC 2", "impact": "blocked", "reason": "cross-tenant"}
                ]}"#,
        ))
        .unwrap();
        let line = option.isolation_line().unwrap();
        assert!(line.contains("cannot host HIPAA, SOC 2"), "got: {line}");
        // A framework the placement does not affect must not be listed as blocked.
        assert!(!line.contains("GDPR"), "got: {line}");
    }

    #[test]
    fn a_compliance_capable_placement_says_so() {
        let option: ClusterOption = serde_json::from_str(&option_json(
            r#"{"crossTenantHosts": false, "complianceCapable": true, "notes": [],
                "frameworks": [{"framework": "HIPAA", "impact": "ok", "reason": "boundary holds"}]}"#,
        ))
        .unwrap();
        assert_eq!(
            option.isolation_line().unwrap(),
            "Hosts are not shared outside your organization; can host compliance-scoped workloads"
        );
    }

    /// An older control plane sends no `compliance` object. That must render as
    /// nothing at all — inventing "no restrictions" from a missing field would
    /// be a compliance claim the server never made.
    #[test]
    fn a_missing_compliance_profile_renders_nothing() {
        let option: ClusterOption = serde_json::from_str(
            r#"{"clusterType": "dedicated", "label": "Dedicated", "description": "d",
                "available": true, "estimatedMonthlyUsd": 108.0}"#,
        )
        .unwrap();
        assert!(option.isolation_line().is_none());
    }

    /// The two 428s mean opposite things to a user; the CLI distinguishes them
    /// on the server's message prefix, so that prefix is load-bearing.
    #[test]
    fn the_two_gate_messages_are_distinguishable() {
        let rejected = "cluster_unavailable: This application is scoped to HIPAA";
        let first_deploy =
            "cluster_selection_required: this is the first deployment of this application";
        assert!(rejected.starts_with("cluster_unavailable"));
        assert!(!first_deploy.starts_with("cluster_unavailable"));
    }
}

#[cfg(test)]
mod config_elsewhere_tests {
    use super::*;

    #[test]
    fn only_valued_lines_count() {
        let pulled = "# application\nAWS_REGION=us-east-1\nEMPTY=\nQUOTED=\"\"\nSECRET=********\n# records (svc-1)\nLIMIT=50\n";
        assert_eq!(count_valued_lines(pulled), 3);
    }

    /// 2026-12-05: moving staging to a new region, the deploy gate refused
    /// variable by variable; nothing said the old region had them all.
    #[test]
    fn the_hint_names_the_richest_region_and_the_copy_command() {
        let hint = config_elsewhere_hint(
            "staging",
            "us-west-2",
            &[("us-east-1".into(), 12), ("eu-west-1".into(), 3)],
        )
        .unwrap();
        assert!(hint.starts_with("staging has no configuration in us-west-2 yet, but has 12 variable(s) in us-east-1."), "{hint}");
        assert!(hint.contains("forklaunch config copy -e staging --from-region us-east-1 --to-region us-west-2"), "{hint}");
    }

    #[test]
    fn no_hint_when_no_other_region_has_values() {
        assert!(config_elsewhere_hint("staging", "us-west-2", &[]).is_none());
        assert!(config_elsewhere_hint("staging", "us-west-2", &[("us-east-1".into(), 0)]).is_none());
    }
}

#[cfg(test)]
mod remediation_tests {
    use super::*;

    const BLOCKED: &str = r#"{
        "message": "Deployment blocked due to missing configuration: worker 'billing-worker' missing keys: STRIPE_API_KEY",
        "details": [{
            "type": "worker",
            "id": "w-1",
            "name": "billing-worker",
            "missingKeys": [
                { "key": "STRIPE_API_KEY" },
                { "key": "QUEUE_NAME", "defaultValue": "billing", "hasValue": true }
            ]
        }],
        "remediation": {
            "unsetVariables": [{
                "key": "STRIPE_API_KEY",
                "scope": "worker",
                "component": "billing-worker",
                "reason": "missing",
                "setCommand": "forklaunch config set STRIPE_API_KEY=<value> -e production -r us-west-2 -s billing-worker"
            }],
            "redeployCommand": "forklaunch deploy create --release 1.2.0 -e production --region us-west-2",
            "agentPrompt": "My ForkLaunch deploy ..."
        }
    }"#;

    #[test]
    fn reads_has_value_as_resolved() {
        let blocked: DeploymentBlockedError = serde_json::from_str(BLOCKED).unwrap();
        let keys = &blocked.details[0].missing_keys;
        assert!(!keys[0].resolved);
        assert!(keys[1].resolved, "hasValue must mark a key as already set");
    }

    #[test]
    fn prints_each_command_and_the_redeploy() {
        let blocked: DeploymentBlockedError = serde_json::from_str(BLOCKED).unwrap();
        let mut out = Vec::new();
        print_remediation(&mut out, blocked.remediation.as_ref().unwrap()).unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains("STRIPE_API_KEY [worker 'billing-worker']"));
        assert!(out.contains("-s billing-worker"));
        assert!(out.contains("forklaunch deploy create --release 1.2.0"));
        assert!(!out.contains("QUEUE_NAME"));
    }

    #[test]
    fn older_platforms_without_remediation_still_parse() {
        let success: CreateDeploymentResponse = serde_json::from_str(r#"{"id":"d-1"}"#).unwrap();
        assert!(success.remediation.is_none());
    }
}

/// Refusals recorded from real platform responses. The first is the body the
/// staging platform sent on 2026-12-02 to a fresh app's first deploy, which
/// the CLI used to resend three times and then blame on environment variables.
#[cfg(test)]
mod refusal_tests {
    use super::*;

    const MICROVM_NOT_ENABLED: &str = r#"{"message":"MICROVM_NOT_ENABLED: Scale to zero is not enabled on this platform yet.","details":[]}"#;

    const UNKNOWN_COMPUTE: &str = r#"{"message":"Unknown compute 'fast'. Valid: auto, scale-to-zero, always-on.","details":[]}"#;

    const ONLY_INJECTED: &str = r#"{
        "message": "Deployment blocked due to missing configuration: service 'records' missing keys: RECORDS_URL",
        "details": [{
            "type": "service", "id": "s-1", "name": "records",
            "missingKeys": [{ "key": "RECORDS_URL" }]
        }]
    }"#;

    const ONLY_RESOLVED: &str = r#"{
        "message": "Deployment blocked due to missing configuration",
        "details": [{
            "type": "service", "id": "s-1", "name": "records",
            "missingKeys": [{ "key": "DB_HOST", "hasValue": true }]
        }]
    }"#;

    const NEEDS_A_VALUE: &str = r#"{
        "message": "Deployment blocked due to missing configuration: service 'records' missing keys: STRIPE_API_KEY, RECORDS_URL",
        "details": [{
            "type": "service", "id": "s-1", "name": "records",
            "missingKeys": [{ "key": "STRIPE_API_KEY" }, { "key": "RECORDS_URL" }]
        }]
    }"#;

    fn projects() -> Vec<String> {
        vec!["records".to_string()]
    }

    fn outcome(body: &str) -> (DeploymentBlockedError, BlockedOutcome) {
        let mut blocked: DeploymentBlockedError = serde_json::from_str(body).unwrap();
        let outcome = classify_blocked(&mut blocked, &projects());
        (blocked, outcome)
    }

    fn printed(
        blocked: &DeploymentBlockedError,
        injected: &[String],
        compute: Option<&str>,
    ) -> (String, String) {
        let mut out = Vec::new();
        let reason = print_refusal(&mut out, blocked, injected, compute).unwrap();
        (String::from_utf8(out).unwrap(), reason)
    }

    #[test]
    fn a_refusal_with_no_details_is_shown_not_retried() {
        let (blocked, outcome) = outcome(MICROVM_NOT_ENABLED);
        assert_eq!(outcome, BlockedOutcome::Refused { injected: vec![] });
        let (out, reason) = printed(&blocked, &[], None);
        assert_eq!(
            reason,
            "MICROVM_NOT_ENABLED: Scale to zero is not enabled on this platform yet."
        );
        assert!(out.contains("Deployment refused by the platform:"));
        assert!(out.contains("MICROVM_NOT_ENABLED"));
        assert!(!out.contains("Pulumi"), "{out}");
        assert!(!out.contains("injects"), "{out}");
    }

    #[test]
    fn a_scale_to_zero_refusal_names_the_flag_that_avoids_it() {
        let (blocked, _) = outcome(MICROVM_NOT_ENABLED);
        let (out, _) = printed(&blocked, &[], Some("scale-to-zero"));
        assert!(out.contains("--compute always-on"), "{out}");
        let (out, _) = printed(&blocked, &[], Some("always-on"));
        assert!(!out.contains("--compute always-on"), "{out}");
    }

    #[test]
    fn any_other_detail_free_refusal_is_shown_verbatim() {
        let (blocked, outcome) = outcome(UNKNOWN_COMPUTE);
        assert_eq!(outcome, BlockedOutcome::Refused { injected: vec![] });
        let (out, reason) = printed(&blocked, &[], None);
        assert!(reason.starts_with("Unknown compute 'fast'"));
        assert!(!out.contains("--compute always-on"));
    }

    #[test]
    fn platform_injected_keys_are_named_only_when_some_were_dropped() {
        let (blocked, outcome) = outcome(ONLY_INJECTED);
        let BlockedOutcome::Refused { injected } = outcome else {
            panic!("only injected keys were missing; nothing is actionable");
        };
        assert_eq!(injected, vec!["RECORDS_URL".to_string()]);
        let (out, _) = printed(&blocked, &injected, None);
        assert!(out.contains("supplies itself at deploy time"));
        assert!(out.contains("RECORDS_URL"));
    }

    /// Platform #1891: a compute refusal carries a remediation with no
    /// variables, a summary and the redeploy to run instead.
    const MICROVM_WITH_REMEDIATION: &str = r#"{
        "message": "MICROVM_NOT_ENABLED: Scale to zero is not enabled on this platform yet.",
        "details": [],
        "remediation": {
            "unsetVariables": [],
            "summary": "Scale to zero is not available here. Deploy with compute always-on instead.",
            "redeployCommand": "forklaunch deploy create --release 1.0.0 -e staging --region us-east-1 --compute always-on",
            "agentPrompt": "My ForkLaunch deploy was refused ..."
        }
    }"#;

    #[test]
    fn a_compute_refusal_prints_the_summary_and_the_redeploy() {
        let (blocked, outcome) = outcome(MICROVM_WITH_REMEDIATION);
        assert_eq!(outcome, BlockedOutcome::Refused { injected: vec![] });
        let (out, reason) = printed(&blocked, &[], Some("scale-to-zero"));
        assert!(reason.starts_with("MICROVM_NOT_ENABLED"));
        assert!(
            out.contains("Deploy with compute always-on instead."),
            "{out}"
        );
        assert!(out.contains("Redeploy with:"), "{out}");
        assert!(out.contains("--compute always-on"), "{out}");
        assert!(!out.contains("Then redeploy"), "{out}");
        // The platform's own redeploy replaces the CLI's generic hint.
        assert!(
            !out.contains("Run it again with --compute always-on"),
            "{out}"
        );
    }

    /// One-service app (12-02 seed): the generated secrets are the platform's
    /// to supply, so they never send the user to a template.
    #[test]
    fn platform_generated_secrets_are_not_asked_for() {
        let body = r#"{
            "message": "Deployment blocked due to missing configuration: service 'records' missing keys: ENCRYPTION_KEY, HMAC_SECRET_KEY",
            "details": [{
                "type": "service", "id": "s-1", "name": "records",
                "missingKeys": [{ "key": "ENCRYPTION_KEY" }, { "key": "HMAC_SECRET_KEY" }]
            }]
        }"#;
        let (_, outcome) = outcome(body);
        assert_eq!(
            outcome,
            BlockedOutcome::Refused {
                injected: vec!["ENCRYPTION_KEY".into(), "HMAC_SECRET_KEY".into()]
            }
        );
    }

    #[test]
    fn keys_that_already_have_values_leave_nothing_to_fill_in() {
        let (blocked, outcome) = outcome(ONLY_RESOLVED);
        assert_eq!(outcome, BlockedOutcome::Refused { injected: vec![] });
        let (out, _) = printed(&blocked, &[], None);
        assert!(!out.contains("injects"));
    }

    #[test]
    fn a_missing_value_is_still_asked_for() {
        let (blocked, outcome) = outcome(NEEDS_A_VALUE);
        assert_eq!(outcome, BlockedOutcome::NeedsValues);
        let keys: Vec<&str> = blocked.details[0]
            .missing_keys
            .iter()
            .map(|k| k.name.as_str())
            .collect();
        assert_eq!(keys, vec!["STRIPE_API_KEY"]);
    }

    #[test]
    fn a_refusal_with_remediation_prints_it() {
        let body = r#"{
            "message": "Deployment blocked",
            "details": [],
            "remediation": {
                "unsetVariables": [],
                "redeployCommand": "forklaunch deploy create --release 1.0.0 -e staging --region us-east-1"
            }
        }"#;
        let (blocked, outcome) = outcome(body);
        assert_eq!(outcome, BlockedOutcome::Refused { injected: vec![] });
        let (out, _) = printed(&blocked, &[], None);
        assert!(out.contains("forklaunch deploy create --release 1.0.0"));
    }

    #[test]
    fn an_empty_message_still_explains_itself() {
        let (blocked, _) = outcome(r#"{"message":"","details":[]}"#);
        let (_, reason) = printed(&blocked, &[], None);
        assert!(reason.contains("without saying why"));
    }
}

#[cfg(test)]
mod non_interactive_tests {
    use super::*;

    #[test]
    fn the_flag_always_wins() {
        assert_eq!(
            node_env_choice(Some("development"), true, false),
            NodeEnvChoice::Flag("development".into())
        );
    }

    #[test]
    fn an_existing_value_is_kept() {
        assert_eq!(node_env_choice(None, true, true), NodeEnvChoice::Keep);
        assert_eq!(node_env_choice(None, true, false), NodeEnvChoice::Keep);
    }

    #[test]
    fn a_person_is_asked_and_nobody_else_is() {
        assert_eq!(node_env_choice(None, false, true), NodeEnvChoice::Ask);
        assert_eq!(node_env_choice(None, false, false), NodeEnvChoice::Default);
        assert_eq!(DEFAULT_NODE_ENV, "production");
    }

    #[test]
    fn the_node_env_help_documents_the_default() {
        let cmd = CreateCommand::new().command();
        let arg = cmd
            .get_arguments()
            .find(|a| a.get_id() == "node-env")
            .unwrap();
        assert!(
            arg.get_help()
                .unwrap()
                .to_string()
                .contains("defaults to production")
        );
    }

    #[test]
    fn a_missing_cluster_choice_names_the_flags() {
        let message = cluster_flag_required(&["platform-shared", "dedicated"], false);
        assert!(message.contains("--cluster-type <platform-shared|dedicated>"));
        assert!(message.contains("--compute"));
        let message = cluster_flag_required(&["org-shared"], true);
        assert!(message.contains("--cluster-type <org-shared>"));
        assert!(!message.contains("--compute"));
    }
}

/// Refusals with the platform's machine-readable `code`, beside the same
/// refusals from a platform that only puts the code in its message.
#[cfg(test)]
mod refusal_code_tests {
    use super::*;

    /// Today's body (no `code`): the code is read from the message.
    const NOT_ENABLED_LEGACY: &str = r#"{"message":"MICROVM_NOT_ENABLED: Scale to zero is not enabled on this platform yet.","details":[]}"#;

    /// The same refusal once the platform sends `code`.
    const NOT_ENABLED_CODED: &str = r#"{"code":"MICROVM_NOT_ENABLED","message":"MICROVM_NOT_ENABLED: Scale to zero is not enabled on this platform yet.","details":[]}"#;

    /// A code with a message that no longer starts with it: only `code` says
    /// what the refusal is.
    const COMPLIANCE_POOL_CODED: &str = r#"{"code":"MICROVM_NOT_ALLOWED_FOR_COMPLIANCE_ON_SHARED_POOL","message":"This application is scoped to HIPAA and runs on a shared pool. A scale-to-zero service on a shared pool uses the pool's network rules instead of the application's own, so it is not available there. Keep the service always on, or move the application to dedicated placement.","details":[]}"#;

    const COMPLIANCE_POOL_LEGACY: &str = r#"{"message":"MICROVM_NOT_ALLOWED_FOR_COMPLIANCE_ON_SHARED_POOL: This application is scoped to HIPAA and runs on a shared pool. Keep the service always on, or move the application to dedicated placement.","details":[]}"#;

    /// A code the CLI does not know, with a remediation.
    const UNKNOWN_CODED: &str = r#"{
        "code": "REGION_NOT_DEPLOYABLE",
        "message": "Region us-west-1 no longer takes new placements.",
        "details": [],
        "remediation": {
            "unsetVariables": [],
            "summary": "Deploy to us-west-2 instead.",
            "redeployCommand": "forklaunch deploy create --release 1.0.0 -e staging --region us-west-2",
            "agentPrompt": "My ForkLaunch deploy was refused ..."
        }
    }"#;

    /// A coded scale-to-zero refusal that also lists keys: the compute choice
    /// is what stops it, so the CLI must not ask for the keys and resend.
    const CODED_WITH_DETAILS: &str = r#"{
        "code": "MICROVM_NOT_ENABLED",
        "message": "Scale to zero is not enabled on this platform yet.",
        "details": [{
            "type": "service", "id": "s-1", "name": "records",
            "missingKeys": [{ "key": "STRIPE_API_KEY" }]
        }]
    }"#;

    /// A coded missing-config refusal still asks for the values.
    const MISSING_CONFIG_CODED: &str = r#"{
        "code": "MISSING_CONFIGURATION",
        "message": "Deployment blocked due to missing configuration: service 'records' missing keys: STRIPE_API_KEY",
        "details": [{
            "type": "service", "id": "s-1", "name": "records",
            "missingKeys": [{ "key": "STRIPE_API_KEY" }]
        }]
    }"#;

    fn refuse(body: &str, compute: Option<&str>) -> (BlockedOutcome, String, String) {
        let mut blocked: DeploymentBlockedError = serde_json::from_str(body).unwrap();
        let outcome = classify_blocked(&mut blocked, &["records".to_string()]);
        let mut out = Vec::new();
        let reason = print_refusal(&mut out, &blocked, &[], compute).unwrap();
        (outcome, String::from_utf8(out).unwrap(), reason)
    }

    #[test]
    fn the_code_is_read_from_the_field_and_from_older_messages() {
        let coded: DeploymentBlockedError = serde_json::from_str(NOT_ENABLED_CODED).unwrap();
        assert_eq!(coded.sent_code(), Some(MICROVM_NOT_ENABLED));
        assert_eq!(coded.refusal_code(), Some(MICROVM_NOT_ENABLED));
        let legacy: DeploymentBlockedError = serde_json::from_str(NOT_ENABLED_LEGACY).unwrap();
        assert_eq!(legacy.sent_code(), None);
        assert_eq!(legacy.refusal_code(), Some(MICROVM_NOT_ENABLED));
        // Prose with a colon is not a code.
        assert_eq!(legacy_code("Unknown compute 'fast': valid are auto"), None);
        assert_eq!(legacy_code("cluster_unavailable: no capacity"), None);
    }

    #[test]
    fn a_coded_refusal_prints_and_exits_with_its_code() {
        let (outcome, out, reason) = refuse(NOT_ENABLED_CODED, Some("scale-to-zero"));
        assert_eq!(outcome, BlockedOutcome::Refused { injected: vec![] });
        assert!(out.contains("  Code: MICROVM_NOT_ENABLED"), "{out}");
        // The code is not repeated in front of the message.
        assert!(
            out.contains("\n  Scale to zero is not enabled on this platform yet.\n"),
            "{out}"
        );
        assert!(out.contains("--compute always-on"), "{out}");
        assert_eq!(
            reason,
            "Scale to zero is not enabled on this platform yet. [MICROVM_NOT_ENABLED]"
        );
    }

    #[test]
    fn an_older_platform_without_code_gets_the_same_hint() {
        let (outcome, out, reason) = refuse(NOT_ENABLED_LEGACY, Some("scale-to-zero"));
        assert_eq!(outcome, BlockedOutcome::Refused { injected: vec![] });
        assert!(out.contains("--compute always-on"), "{out}");
        assert!(!out.contains("Code:"), "{out}");
        assert_eq!(
            reason,
            "MICROVM_NOT_ENABLED: Scale to zero is not enabled on this platform yet."
        );
    }

    #[test]
    fn the_compliance_pool_refusal_branches_on_code_not_message() {
        for body in [COMPLIANCE_POOL_CODED, COMPLIANCE_POOL_LEGACY] {
            let (outcome, out, _) = refuse(body, None);
            assert_eq!(outcome, BlockedOutcome::Refused { injected: vec![] });
            assert!(out.contains("--compute always-on"), "{out}");
            assert!(out.contains("--cluster-type dedicated"), "{out}");
        }
        let (_, _, reason) = refuse(COMPLIANCE_POOL_CODED, None);
        assert!(
            reason.ends_with("[MICROVM_NOT_ALLOWED_FOR_COMPLIANCE_ON_SHARED_POOL]"),
            "{reason}"
        );
        let (_, out, _) = refuse(COMPLIANCE_POOL_CODED, Some("always-on"));
        assert!(!out.contains("Run it again"), "{out}");
    }

    #[test]
    fn an_unknown_code_shows_message_and_remediation_only() {
        let (outcome, out, reason) = refuse(UNKNOWN_CODED, None);
        assert_eq!(outcome, BlockedOutcome::Refused { injected: vec![] });
        assert!(out.contains("Region us-west-1 no longer takes new placements."));
        assert!(out.contains("Code: REGION_NOT_DEPLOYABLE"), "{out}");
        assert!(out.contains("Deploy to us-west-2 instead."), "{out}");
        assert!(out.contains("--region us-west-2"), "{out}");
        assert!(!out.contains("--compute"), "{out}");
        assert!(reason.ends_with("[REGION_NOT_DEPLOYABLE]"), "{reason}");
    }

    #[test]
    fn a_compute_code_wins_over_listed_keys() {
        let (outcome, out, _) = refuse(CODED_WITH_DETAILS, Some("scale-to-zero"));
        assert_eq!(outcome, BlockedOutcome::Refused { injected: vec![] });
        assert!(out.contains("--compute always-on"), "{out}");
    }

    #[test]
    fn a_coded_missing_config_refusal_still_asks_for_values() {
        let mut blocked: DeploymentBlockedError =
            serde_json::from_str(MISSING_CONFIG_CODED).unwrap();
        assert_eq!(
            classify_blocked(&mut blocked, &["records".to_string()]),
            BlockedOutcome::NeedsValues
        );
        assert_eq!(code_suffix(blocked.sent_code()), " [MISSING_CONFIGURATION]");
    }

    #[test]
    fn any_other_code_with_listed_keys_is_a_refusal_not_a_prompt() {
        let body = r#"{
            "code": "DATA_RESIDENCY_VIOLATION",
            "message": "This application's data must stay in the EU.",
            "details": [{
                "type": "service", "id": "s-1", "name": "records",
                "missingKeys": [{ "key": "STRIPE_API_KEY" }]
            }]
        }"#;
        let (outcome, out, reason) = refuse(body, None);
        assert_eq!(outcome, BlockedOutcome::Refused { injected: vec![] });
        assert!(!out.contains("--compute"), "{out}");
        assert!(reason.ends_with("[DATA_RESIDENCY_VIOLATION]"), "{reason}");
        let (outcome, out, _) = refuse(
            r#"{"code":"UNKNOWN_COMPUTE","message":"Unknown compute 'fast'. Valid: auto, scale-to-zero, always-on.","details":[]}"#,
            Some("fast"),
        );
        assert_eq!(outcome, BlockedOutcome::Refused { injected: vec![] });
        assert!(!out.contains("Run it again"), "{out}");
    }

    #[test]
    fn placement_codes_pick_the_cluster_choice_path() {
        assert!(!rejected_cluster_choice(
            Some("CLUSTER_SELECTION_REQUIRED"),
            "cluster_selection_required"
        ));
        assert!(rejected_cluster_choice(
            Some("CLUSTER_UNAVAILABLE"),
            "No capacity left in us-east-1"
        ));
        assert!(rejected_cluster_choice(
            Some("UNKNOWN_CLUSTER_TYPE"),
            "Unknown clusterType 'huge'. Valid: platform-shared, org-shared, dedicated"
        ));
        // Older platforms: the message decides, as before.
        assert!(rejected_cluster_choice(
            None,
            "cluster_unavailable: no capacity"
        ));
        assert!(!rejected_cluster_choice(None, "cluster_selection_required"));
        let parsed: ClusterSelectionRequired = serde_json::from_str(
            r#"{"code":"CLUSTER_UNAVAILABLE","message":"cluster_unavailable: no capacity","clusterOptions":[]}"#,
        )
        .unwrap();
        assert_eq!(parsed.code.as_deref(), Some("CLUSTER_UNAVAILABLE"));
    }

    #[test]
    fn a_body_with_only_a_message_and_code_parses() {
        let (outcome, out, reason) = refuse(
            r#"{"code":"PLACEMENT_REQUIRED","message":"Choose a placement first."}"#,
            None,
        );
        assert_eq!(outcome, BlockedOutcome::Refused { injected: vec![] });
        assert!(out.contains("Choose a placement first."));
        assert_eq!(reason, "Choose a placement first. [PLACEMENT_REQUIRED]");
    }

    #[test]
    fn other_error_bodies_carry_their_code_into_the_exit_message() {
        assert_eq!(
            describe_error_body(
                r#"{"code":"DEPLOYMENT_IN_PROGRESS","message":"A deployment is running."}"#
            ),
            "A deployment is running. [DEPLOYMENT_IN_PROGRESS]"
        );
        assert_eq!(
            body_code(r#"{"code":"MICROVM_NOT_ENABLED","message":"x"}"#).as_deref(),
            Some("MICROVM_NOT_ENABLED")
        );
        // Plain-text and code-less bodies are unchanged.
        assert_eq!(
            describe_error_body("Release not found"),
            "Release not found"
        );
        assert_eq!(
            describe_error_body(r#"{"message":"nope","details":[]}"#),
            r#"{"message":"nope","details":[]}"#
        );
    }

    #[test]
    fn a_dedicated_acknowledgement_refusal_parses_with_its_plan() {
        let body = r#"{
            "code": "DEDICATED_INFRASTRUCTURE_ACK_REQUIRED",
            "message": "DEDICATED_INFRASTRUCTURE_ACK_REQUIRED: First deploy ...",
            "remediation": "To accept it, run `forklaunch app hosting --acknowledge-dedicated --environment production --region us-east-2`",
            "plan": {
                "summary": "This first deploy builds infrastructure used only by this application, starting at about $148/month (estimate).",
                "creates": ["its own ECS cluster and load balancer"],
                "estimatedMonthlyUsd": 148,
                "costBreakdown": [],
                "estimateNote": "Estimate only: starting price without storage, traffic or logs."
            },
            "clusterOptions": []
        }"#;
        let parsed: ClusterSelectionRequired = serde_json::from_str(body).unwrap();
        assert_eq!(parsed.code.as_deref(), Some(DEDICATED_ACK_REQUIRED));
        assert!(
            parsed
                .remediation
                .unwrap()
                .contains("--acknowledge-dedicated")
        );
        let lines = render_dedicated_plan(parsed.plan.as_ref().unwrap());
        assert!(
            lines
                .iter()
                .any(|l| l == "Estimated cost: about $148/month (estimate)")
        );
        assert!(lines.iter().any(|l| l.contains("load balancer")));
        assert!(lines.iter().any(|l| l.starts_with("Estimate only")));
    }

    #[test]
    fn an_older_placement_refusal_without_options_still_parses() {
        let parsed: ClusterSelectionRequired =
            serde_json::from_str(r#"{"code":"CLUSTER_SELECTION_REQUIRED","message":"m"}"#).unwrap();
        assert!(parsed.cluster_options.is_empty());
        assert!(parsed.plan.is_none());
    }

    #[test]
    fn a_switched_off_platform_pool_is_a_refused_choice() {
        assert!(rejected_cluster_choice(
            Some("PLATFORM_SHARED_POOL_UNAVAILABLE"),
            "cluster_unavailable: PLATFORM_SHARED_POOL_UNAVAILABLE: ..."
        ));
    }

    #[test]
    fn the_acknowledgement_is_sent_only_once_given() {
        let body = |ack: Option<bool>| {
            serde_json::to_value(CreateDeploymentRequest {
                application_id: "app-1".to_string(),
                release_version: "1.0.0".to_string(),
                environment: "production".to_string(),
                region: "us-west-2".to_string(),
                distribution_config: None,
                force_refresh: None,
                cluster_type: None,
                compute: None,
                force_single_app_deploy: None,
                acknowledge_dedicated: ack,
            })
            .unwrap()
        };
        assert!(body(None).get("acknowledgeDedicated").is_none());
        assert_eq!(
            body(Some(true))["acknowledgeDedicated"],
            serde_json::json!(true)
        );
    }

    #[test]
    fn yes_is_a_flag() {
        let matches = CreateCommand::new()
            .command()
            .version("0.0.0-test")
            .try_get_matches_from([
                "create",
                "--release",
                "1.0.0",
                "--environment",
                "production",
                "--region",
                "us-west-2",
                "--yes",
            ])
            .unwrap();
        assert!(matches.get_flag("yes"));
    }

    /// The platform's `DeployRefusalCode` list (forklaunch-platform
    /// deploy-refusal-codes.constants.ts) as of 2026-12-05. Each one must
    /// name what to pass or change, so no refusal ends at a menu a script
    /// cannot answer.
    const PLATFORM_REFUSAL_CODES: [&str; 15] = [
        "UNKNOWN_COMPUTE",
        "MICROVM_NOT_ENABLED",
        "MICROVM_NOT_ALLOWED_FOR_COMPLIANCE_ON_SHARED_POOL",
        "MICROVM_NOT_ALLOWED_FOR_FEDRAMP",
        "MISSING_CONFIGURATION",
        "REGION_NOT_DEPLOYABLE",
        "UNKNOWN_REGION",
        "PLATFORM_REGION_REFUSED",
        "DATA_RESIDENCY_VIOLATION",
        "NO_RELEASE_TO_DEPLOY",
        "CLUSTER_SELECTION_REQUIRED",
        "CLUSTER_UNAVAILABLE",
        "UNKNOWN_CLUSTER_TYPE",
        "PLATFORM_SHARED_POOL_UNAVAILABLE",
        "DEDICATED_INFRASTRUCTURE_ACK_REQUIRED",
    ];

    #[test]
    fn every_platform_refusal_code_names_a_next_step() {
        for code in PLATFORM_REFUSAL_CODES {
            assert!(refusal_next_step(code).is_some(), "{code} has no next step");
        }
        assert!(refusal_next_step("SOMETHING_NEW").is_none());
    }

    #[test]
    fn each_placement_code_is_classified() {
        use PlacementRefusal::*;
        let classify = |code: &str| classify_placement_refusal(Some(code), "m");
        assert_eq!(
            classify("DEDICATED_INFRASTRUCTURE_ACK_REQUIRED"),
            AcknowledgeDedicated
        );
        assert_eq!(classify("CLUSTER_SELECTION_REQUIRED"), ChooseFirst);
        assert_eq!(classify("CLUSTER_UNAVAILABLE"), RejectedChoice);
        assert_eq!(classify("UNKNOWN_CLUSTER_TYPE"), RejectedChoice);
        assert_eq!(classify("PLATFORM_SHARED_POOL_UNAVAILABLE"), RejectedChoice);
        assert_eq!(classify("SOMETHING_NEW"), Other);
        // Platforms from before codes.
        assert_eq!(
            classify_placement_refusal(None, "cluster_unavailable: no capacity"),
            RejectedChoice
        );
        assert_eq!(
            classify_placement_refusal(None, "cluster_selection_required: first deploy"),
            ChooseFirst
        );
    }

    /// 2026-12-05: a 428 the CLI did not branch on printed the generic
    /// "First deploy — choose a cluster" menu, and only FORKLAUNCH_DEBUG
    /// showed the code. An unknown code is now shown as sent.
    #[test]
    fn an_unknown_placement_code_is_shown_as_sent() {
        let refusal: ClusterSelectionRequired = serde_json::from_str(
            r#"{"code":"PLACEMENT_FROZEN","message":"PLACEMENT_FROZEN: placement changes are frozen for this environment.","remediation":"Ask an admin to unfreeze it.","clusterOptions":[]}"#,
        )
        .unwrap();
        assert_eq!(
            classify_placement_refusal(refusal.code.as_deref(), &refusal.message),
            PlacementRefusal::Other
        );
        let mut out = Vec::new();
        let reason = print_placement_refusal(&mut out, &refusal).unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(
            out.contains("  placement changes are frozen for this environment."),
            "{out}"
        );
        assert!(out.contains("  Code: PLACEMENT_FROZEN"), "{out}");
        assert!(out.contains("Ask an admin to unfreeze it."), "{out}");
        assert!(!out.contains("choose a cluster"), "{out}");
        assert_eq!(
            reason,
            "placement changes are frozen for this environment. [PLACEMENT_FROZEN]"
        );
    }

    #[test]
    fn a_known_placement_code_without_remediation_gets_the_table_line() {
        let refusal: ClusterSelectionRequired = serde_json::from_str(
            r#"{"code":"DEDICATED_INFRASTRUCTURE_ACK_REQUIRED","message":"m"}"#,
        )
        .unwrap();
        let mut out = Vec::new();
        print_placement_refusal(&mut out, &refusal).unwrap();
        assert!(
            String::from_utf8(out)
                .unwrap()
                .contains("--acknowledge-dedicated")
        );
    }

    #[test]
    fn the_unattended_dedicated_refusal_names_the_flag_and_code() {
        let refusal: ClusterSelectionRequired = serde_json::from_str(
            r#"{"code":"DEDICATED_INFRASTRUCTURE_ACK_REQUIRED","message":"DEDICATED_INFRASTRUCTURE_ACK_REQUIRED: First deploy would build dedicated infrastructure."}"#,
        )
        .unwrap();
        let message = dedicated_ack_required(&refusal, "staging", "us-west-2");
        assert!(message.contains("--acknowledge-dedicated"), "{message}");
        assert!(message.contains("staging (us-west-2)"), "{message}");
        assert!(message.contains("First deploy would build dedicated infrastructure."));
        assert!(
            message.ends_with("[DEDICATED_INFRASTRUCTURE_ACK_REQUIRED]"),
            "{message}"
        );
    }

    /// The other half of the 2026-12-05 report: `--cluster-type dedicated`
    /// was passed, and the exit message said to re-run with --cluster-type.
    #[test]
    fn a_refused_cluster_type_is_not_told_to_pass_the_flag_again() {
        let refusal: ClusterSelectionRequired = serde_json::from_str(
            r#"{"code":"CLUSTER_UNAVAILABLE","message":"cluster_unavailable: Dedicated clusters are not offered in this region."}"#,
        )
        .unwrap();
        let message = cluster_choice_refused(
            "dedicated",
            &refusal,
            &["platform-shared", "dedicated"],
            "staging",
            "us-west-2",
        );
        assert!(
            message.starts_with("The platform refused --cluster-type dedicated for staging (us-west-2): Dedicated clusters are not offered in this region. [CLUSTER_UNAVAILABLE]"),
            "{message}"
        );
        assert!(message.contains("Available here: --cluster-type <platform-shared>"));
        assert!(!message.contains("needs a cluster choice"), "{message}");
    }

    #[test]
    fn acknowledge_dedicated_is_a_flag() {
        let matches = CreateCommand::new()
            .command()
            .version("0.0.0-test")
            .try_get_matches_from([
                "create",
                "--release",
                "1.0.0",
                "--environment",
                "staging",
                "--region",
                "us-west-2",
                "--cluster-type",
                "dedicated",
                "--acknowledge-dedicated",
            ])
            .unwrap();
        assert!(matches.get_flag("acknowledge-dedicated"));
        assert!(!matches.get_flag("yes"));
    }

    #[test]
    fn a_coded_region_refusal_names_the_fix() {
        let blocked: DeploymentBlockedError = serde_json::from_str(
            r#"{"code":"DATA_RESIDENCY_VIOLATION","message":"eu-west-1 is outside the residency policy.","details":[]}"#,
        )
        .unwrap();
        let mut out = Vec::new();
        print_refusal(&mut out, &blocked, &[], None).unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains("Code: DATA_RESIDENCY_VIOLATION"), "{out}");
        assert!(
            out.contains("data residency policy does not allow"),
            "{out}"
        );
    }

    #[test]
    fn a_grandfathered_placement_warning_is_read_from_the_response() {
        let deployment: CreateDeploymentResponse = serde_json::from_str(
            r#"{"id":"d-1","metadata":{"dispatchProtocol":1,"placementWarning":"recorded platform-shared, runs dedicated"}}"#,
        )
        .unwrap();
        assert_eq!(
            deployment.metadata.unwrap().placement_warning.as_deref(),
            Some("recorded platform-shared, runs dedicated")
        );
        let older: CreateDeploymentResponse = serde_json::from_str(r#"{"id":"d-1"}"#).unwrap();
        assert!(older.metadata.is_none());
    }
}
