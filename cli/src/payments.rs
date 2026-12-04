//! `forklaunch payments onboard|status`: the business owner's Stripe Connect
//! onboarding for a managed instance or an application environment.
//!
//! Say a dental practice's booking app takes deposits. Before money can reach
//! the practice, its owner tells Stripe who they are and where payouts go.
//! `forklaunch payments onboard -e production` asks the platform for a
//! Stripe-hosted onboarding link (the connected account is created the first
//! time), prints it and opens it in the browser; when the owner finishes,
//! Stripe sends them back to the ForkLaunch dashboard. `status` shows whether
//! charges and payouts are enabled and what Stripe still needs.
//!
//! Only organization admins may create the link (it decides where the money
//! goes); any member may read the status. Both go through platform-management:
//!
//!   instance:    /managed-mode/instances/:id/payments/{onboarding-link,status}
//!   environment: /applications/:id/environments/:env/payments/{onboarding-link,status}

use std::io::Write;

use anyhow::{Context, Result, anyhow, bail};
use clap::{Arg, ArgAction, ArgGroup, ArgMatches, Command};
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use termcolor::{Color, ColorChoice, ColorSpec, StandardStream, WriteColor};

use crate::{
    CliCommand,
    constants::{ERROR_FAILED_TO_SEND_REQUEST, get_platform_management_api_url},
    core::{
        command::command,
        email_sender::error_text,
        http_client,
        validate::{require_auth, require_integration, require_manifest},
    },
};

/// Whose payments: a managed instance, or one environment of the checkout's
/// platform application.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Target {
    Instance(String),
    Environment {
        application_id: String,
        environment: String,
    },
}

impl Target {
    fn url(&self, base: &str, leaf: &str) -> String {
        match self {
            Target::Instance(id) => format!(
                "{}/managed-mode/instances/{}/payments/{}",
                base,
                urlencoding::encode(id),
                leaf
            ),
            Target::Environment {
                application_id,
                environment,
            } => format!(
                "{}/applications/{}/environments/{}/payments/{}",
                base,
                urlencoding::encode(application_id),
                urlencoding::encode(environment),
                leaf
            ),
        }
    }

    fn label(&self) -> String {
        match self {
            Target::Instance(id) => format!("instance {}", id),
            Target::Environment { environment, .. } => {
                format!("environment \"{}\"", environment)
            }
        }
    }

    /// The flags that name this target again, for "next step" hints.
    fn flags(&self) -> String {
        match self {
            Target::Instance(id) => format!("--instance {}", id),
            Target::Environment { environment, .. } => format!("-e {}", environment),
        }
    }
}

fn target_args(cmd: Command) -> Command {
    cmd.arg(
        Arg::new("instance")
            .long("instance")
            .value_name("ID")
            .help("Id of a managed instance"),
    )
    .arg(
        Arg::new("environment")
            .long("environment")
            .short('e')
            .value_name("ENV")
            .help("Environment of this checkout's platform application (e.g. production)"),
    )
    .arg(
        Arg::new("base_path")
            .short('p')
            .long("path")
            .help("Path to application root (optional; with --environment)"),
    )
    .group(
        ArgGroup::new("target")
            .args(["instance", "environment"])
            .required(true)
            .multiple(false),
    )
}

/// Resolves the target. An environment needs the checkout's platform
/// application id (`.forklaunch/manifest.toml`, see `forklaunch integrate`).
fn resolve_target(matches: &ArgMatches) -> Result<Target> {
    let _token = require_auth()?;
    if let Some(id) = matches.get_one::<String>("instance") {
        let id = id.trim();
        if id.is_empty() {
            bail!("--instance must not be empty");
        }
        return Ok(Target::Instance(id.to_string()));
    }
    let environment = matches
        .get_one::<String>("environment")
        .map(|e| e.trim().to_string())
        .filter(|e| !e.is_empty())
        .context("Pass --instance <id> or --environment <env>")?;
    let (_app_root, manifest) = require_manifest(matches)?;
    let application_id = require_integration(&manifest)?;
    Ok(Target::Environment {
        application_id,
        environment,
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct PaymentsStatus {
    charges_enabled: bool,
    payouts_enabled: bool,
    #[serde(default)]
    requirements_due: Vec<String>,
}

impl PaymentsStatus {
    fn not_started(&self) -> bool {
        !self.charges_enabled
            && !self.payouts_enabled
            && self.requirements_due.len() == 1
            && self.requirements_due[0] == "onboarding"
    }

    fn ready(&self) -> bool {
        self.charges_enabled && self.payouts_enabled
    }
}

#[derive(Debug, Deserialize)]
struct OnboardingLink {
    url: String,
}

/// The platform's sentence for a refusal, with what to do about it.
fn request_error(action: &str, status: StatusCode, body: &str) -> anyhow::Error {
    let text = error_text(body);
    match status.as_u16() {
        401 => anyhow!("Not signed in or the session expired: run `forklaunch login`."),
        403 => anyhow!(
            "{}\nOnly organization admins can set up payments: it decides where the business's money goes. Ask an admin to run this.",
            if text.is_empty() {
                "Forbidden".to_string()
            } else {
                text
            }
        ),
        404 if text.trim_start().starts_with("Cannot ") => anyhow!(
            "This platform does not support payments onboarding from the CLI yet ({}).",
            text.trim()
        ),
        400 | 404 | 409 => anyhow!("{}", text),
        503 => anyhow!("{}", text),
        _ => anyhow!("Failed to {} ({}): {}", action, status, text),
    }
}

/// The status as the terminal shows it.
fn render_status(target: &Target, status: &PaymentsStatus) -> String {
    let mut out = String::new();
    let yes_no = |b: bool| if b { "enabled" } else { "not yet" };
    if status.not_started() {
        out.push_str(&format!(
            "  Payments for {}: not set up. The business owner has not started Stripe onboarding.\n",
            target.label()
        ));
    } else {
        out.push_str(&format!(
            "  Payments for {}: {}\n",
            target.label(),
            if status.ready() {
                "ready"
            } else {
                "setup incomplete"
            }
        ));
        out.push_str(&format!(
            "    Charges:  {}\n",
            yes_no(status.charges_enabled)
        ));
        out.push_str(&format!(
            "    Payouts:  {}\n",
            yes_no(status.payouts_enabled)
        ));
        let due: Vec<&String> = status
            .requirements_due
            .iter()
            .filter(|r| r.as_str() != "onboarding")
            .collect();
        if !due.is_empty() {
            out.push_str("    Stripe still needs:\n");
            for item in due {
                out.push_str(&format!("      - {}\n", item));
            }
        }
    }
    if !status.ready() {
        out.push_str(&format!(
            "\n  Next: an organization admin runs `forklaunch payments onboard {}`.\n",
            target.flags()
        ));
    }
    out
}

#[derive(Debug)]
pub(crate) struct PaymentsCommand {
    onboard: OnboardCommand,
    status: StatusCommand,
}

impl PaymentsCommand {
    pub(crate) fn new() -> Self {
        Self {
            onboard: OnboardCommand,
            status: StatusCommand,
        }
    }
}

impl CliCommand for PaymentsCommand {
    fn command(&self) -> Command {
        command(
            "payments",
            "Set up Stripe payments for a managed instance or an app environment",
        )
        .long_about(
            "Set up where a business's card payments are paid out (Stripe Connect, through the \
             ForkLaunch managed gateway).\n\n\
             The business owner finishes Stripe's onboarding form once: who they are and the \
             bank account for payouts. `onboard` prints a Stripe-hosted link and opens it; \
             `status` shows whether charges and payouts are enabled and what Stripe still \
             needs.\n\n\
             Target a managed instance with --instance <id>, or an environment of this \
             checkout's platform application with --environment <env>. An environment must \
             have been deployed with payments first (`forklaunch infra add <component> \
             payments`, then deploy).\n\n\
             Only organization admins can run `onboard`; any member can run `status`. The same \
             card is in the dashboard (Payments).",
        )
        .subcommand_required(true)
        .subcommand(self.onboard.command())
        .subcommand(self.status.command())
    }

    fn handler(&self, matches: &ArgMatches) -> Result<()> {
        match matches.subcommand() {
            Some(("onboard", m)) => self.onboard.handler(m),
            Some(("status", m)) => self.status.handler(m),
            _ => unreachable!(),
        }
    }
}

#[derive(Debug)]
struct OnboardCommand;

impl CliCommand for OnboardCommand {
    fn command(&self) -> Command {
        target_args(command(
            "onboard",
            "Open Stripe's onboarding for the business owner (org admins)",
        ))
        .arg(
            Arg::new("no-open")
                .long("no-open")
                .action(ArgAction::SetTrue)
                .help("Print the link without opening a browser (e.g. to send it to the owner)"),
        )
    }

    fn handler(&self, matches: &ArgMatches) -> Result<()> {
        let target = resolve_target(matches)?;
        let url = target.url(&get_platform_management_api_url(), "onboarding-link");
        let response = http_client::post(&url, serde_json::json!({}))
            .with_context(|| ERROR_FAILED_TO_SEND_REQUEST)?;
        let status = response.status();
        let text = response.text().unwrap_or_default();
        if !status.is_success() {
            return Err(request_error("create the onboarding link", status, &text));
        }
        let link: OnboardingLink =
            serde_json::from_str(&text).with_context(|| "Failed to parse the onboarding link")?;

        let mut stdout = StandardStream::stdout(ColorChoice::Always);
        stdout.set_color(ColorSpec::new().set_fg(Some(Color::Green)).set_bold(true))?;
        write!(stdout, "  Stripe onboarding")?;
        stdout.reset()?;
        writeln!(stdout, "  for {}:", target.label())?;
        writeln!(stdout, "\n  {}\n", link.url)?;
        writeln!(
            stdout,
            "  The link works once and expires in a few minutes. When the owner finishes, Stripe \
             returns them to the ForkLaunch dashboard."
        )?;
        if !matches.get_flag("no-open") {
            if let Err(e) = opener::open(&link.url) {
                writeln!(
                    stdout,
                    "  Could not open a browser ({}); open the link above.",
                    e
                )?;
            }
        }
        writeln!(
            stdout,
            "  Then check with `forklaunch payments status {}`.",
            target.flags()
        )?;
        Ok(())
    }
}

#[derive(Debug)]
struct StatusCommand;

impl CliCommand for StatusCommand {
    fn command(&self) -> Command {
        target_args(command(
            "status",
            "Show whether charges and payouts are enabled, and what Stripe still needs",
        ))
        .arg(
            Arg::new("json")
                .long("json")
                .action(ArgAction::SetTrue)
                .help("Output raw JSON instead of formatted terminal output"),
        )
    }

    fn handler(&self, matches: &ArgMatches) -> Result<()> {
        let target = resolve_target(matches)?;
        let url = target.url(&get_platform_management_api_url(), "status");
        let response = http_client::get(&url).with_context(|| ERROR_FAILED_TO_SEND_REQUEST)?;
        let status = response.status();
        let text = response.text().unwrap_or_default();
        if !status.is_success() {
            return Err(request_error("get the payments status", status, &text));
        }
        let parsed: PaymentsStatus =
            serde_json::from_str(&text).with_context(|| "Failed to parse the payments status")?;
        let mut stdout = StandardStream::stdout(ColorChoice::Always);
        if matches.get_flag("json") {
            writeln!(stdout, "{}", serde_json::to_string_pretty(&parsed)?)?;
            return Ok(());
        }
        write!(stdout, "{}", render_status(&target, &parsed))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payments_cmd() -> Command {
        PaymentsCommand::new().command().version("0.0.0-test")
    }

    #[test]
    fn command_definition_is_valid() {
        payments_cmd().debug_assert();
    }

    #[test]
    fn requires_a_subcommand() {
        assert!(payments_cmd().try_get_matches_from(["payments"]).is_err());
    }

    #[test]
    fn subcommands_parse() {
        assert!(
            payments_cmd()
                .try_get_matches_from(["payments", "onboard", "--instance", "inst-1"])
                .is_ok()
        );
        assert!(
            payments_cmd()
                .try_get_matches_from(["payments", "onboard", "-e", "production", "--no-open"])
                .is_ok()
        );
        assert!(
            payments_cmd()
                .try_get_matches_from([
                    "payments",
                    "status",
                    "--environment",
                    "production",
                    "-p",
                    "./app",
                    "--json",
                ])
                .is_ok()
        );
    }

    #[test]
    fn needs_exactly_one_target() {
        assert!(
            payments_cmd()
                .try_get_matches_from(["payments", "onboard"])
                .is_err()
        );
        assert!(
            payments_cmd()
                .try_get_matches_from(["payments", "status"])
                .is_err()
        );
        assert!(
            payments_cmd()
                .try_get_matches_from([
                    "payments",
                    "onboard",
                    "--instance",
                    "inst-1",
                    "-e",
                    "production",
                ])
                .is_err()
        );
    }

    #[test]
    fn urls_go_through_platform_management() {
        let base = "https://platform.example.com";
        assert_eq!(
            Target::Instance("inst-1".into()).url(base, "onboarding-link"),
            "https://platform.example.com/managed-mode/instances/inst-1/payments/onboarding-link"
        );
        assert_eq!(
            Target::Instance("a/b".into()).url(base, "status"),
            "https://platform.example.com/managed-mode/instances/a%2Fb/payments/status"
        );
        assert_eq!(
            Target::Environment {
                application_id: "app-1".into(),
                environment: "prod east".into(),
            }
            .url(base, "status"),
            "https://platform.example.com/applications/app-1/environments/prod%20east/payments/status"
        );
    }

    #[test]
    fn refusals_say_what_to_do() {
        let forbidden = request_error("x", StatusCode::FORBIDDEN, "Forbidden").to_string();
        assert!(forbidden.contains("Only organization admins"));
        let not_deployed = request_error(
            "x",
            StatusCode::CONFLICT,
            "The 'production' environment has not been deployed with payments yet. Add it with `forklaunch infra add <component> payments`",
        )
        .to_string();
        assert!(not_deployed.starts_with("The 'production' environment"));
        let unrouted =
            request_error("x", StatusCode::NOT_FOUND, "Cannot POST /managed-mode/x").to_string();
        assert!(unrouted.contains("does not support payments onboarding"));
        let unconfigured = request_error(
            "x",
            StatusCode::SERVICE_UNAVAILABLE,
            "Payments are not available yet",
        )
        .to_string();
        assert_eq!(unconfigured, "Payments are not available yet");
        let other = request_error("get it", StatusCode::BAD_GATEWAY, "boom").to_string();
        assert!(other.contains("Failed to get it (502"));
    }

    #[test]
    fn status_parses_and_renders() {
        let target = Target::Environment {
            application_id: "app-1".into(),
            environment: "production".into(),
        };
        let fresh: PaymentsStatus = serde_json::from_str(
            r#"{"chargesEnabled":false,"payoutsEnabled":false,"requirementsDue":["onboarding"]}"#,
        )
        .unwrap();
        let text = render_status(&target, &fresh);
        assert!(text.contains("not set up"));
        assert!(text.contains("forklaunch payments onboard -e production"));

        let part: PaymentsStatus = serde_json::from_str(
            r#"{"chargesEnabled":true,"payoutsEnabled":false,"requirementsDue":["external_account"]}"#,
        )
        .unwrap();
        let text = render_status(&Target::Instance("inst-1".into()), &part);
        assert!(text.contains("setup incomplete"));
        assert!(text.contains("Charges:  enabled"));
        assert!(text.contains("Payouts:  not yet"));
        assert!(text.contains("- external_account"));
        assert!(text.contains("--instance inst-1"));

        let ready: PaymentsStatus = serde_json::from_str(
            r#"{"chargesEnabled":true,"payoutsEnabled":true,"requirementsDue":[]}"#,
        )
        .unwrap();
        let text = render_status(&target, &ready);
        assert!(text.contains("ready"));
        assert!(!text.contains("Next:"));
    }
}
