//! `forklaunch admin numbers list|assign|unassign`: the number registry, for
//! platform operators.
//!
//! Apps text and send WhatsApp messages only from numbers their organization
//! owns: the environment's own registered number (`forklaunch sms register`)
//! or a number an operator assigned. Say an operator gives a customer's
//! staging environment a test number while its own toll-free registration
//! is with carriers:
//!
//!   forklaunch admin numbers assign sms --number-id phone-0123... \
//!     --phone +14255550100 --app <application-id> -e staging
//!
//! The platform finds the organization from the application and the
//! environment's gateway from the environment name, so nobody reads ids out
//! of a database. Only platform operators may use these commands (the
//! platform checks; everyone else gets 403). All through platform-management:
//!
//!   GET  /admin/gateway-numbers[?organizationId=]
//!   POST /admin/gateway-numbers/assign
//!   POST /admin/gateway-numbers/unassign

use std::io::Write;

use anyhow::{Context, Result, anyhow, bail};
use clap::{Arg, ArgAction, ArgGroup, ArgMatches, Command};
use reqwest::StatusCode;
use serde::Deserialize;
use serde_json::{Map, Value, json};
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

const KINDS: [&str; 2] = ["sms", "whatsapp"];

#[derive(Debug)]
pub(crate) struct AdminCommand {
    numbers: NumbersCommand,
}

impl AdminCommand {
    pub(crate) fn new() -> Self {
        Self {
            numbers: NumbersCommand,
        }
    }
}

impl CliCommand for AdminCommand {
    fn command(&self) -> Command {
        command("admin", "Platform operator tools (operators only)")
            .subcommand_required(true)
            .subcommand(self.numbers.command())
    }

    fn handler(&self, matches: &ArgMatches) -> Result<()> {
        match matches.subcommand() {
            Some(("numbers", m)) => self.numbers.handler(m),
            _ => unreachable!(),
        }
    }
}

#[derive(Debug)]
struct NumbersCommand;

fn kind_arg() -> Arg {
    Arg::new("kind")
        .required(true)
        .value_parser(KINDS)
        .help("sms (a texting number) or whatsapp (a WhatsApp phone number)")
}

fn number_id_arg() -> Arg {
    Arg::new("number-id")
        .long("number-id")
        .value_name("ID")
        .required(true)
        .help(
            "The number's id: the AWS phone number id (phone-...) or the WhatsApp phone number id",
        )
}

impl CliCommand for NumbersCommand {
    fn command(&self) -> Command {
        command(
            "numbers",
            "Assign texting and WhatsApp numbers to organizations and app environments",
        )
        .long_about(
            "Which texting number or WhatsApp phone number belongs to which organization, \
             managed instance, product or app environment.\n\n\
             Apps send only from numbers their organization owns: the environment's own \
             registered number (`forklaunch sms register`) or one assigned here. A number \
             assigned to a whole organization serves all of it; one assigned to an app \
             environment, instance or product serves only that.\n\n\
             Only platform operators can run these commands.",
        )
        .subcommand_required(true)
        .subcommand(
            command("list", "List the assigned numbers")
                .arg(
                    Arg::new("org")
                        .long("org")
                        .value_name("ORGANIZATION_ID")
                        .help("Only this organization's numbers"),
                )
                .arg(
                    Arg::new("json")
                        .long("json")
                        .action(ArgAction::SetTrue)
                        .help("Output raw JSON instead of formatted terminal output"),
                ),
        )
        .subcommand(
            command(
                "assign",
                "Assign a number to an organization, or to one app environment, instance or product in it",
            )
            .arg(kind_arg())
            .arg(number_id_arg())
            .arg(
                Arg::new("phone")
                    .long("phone")
                    .value_name("E164")
                    .help("The number itself (+14255550100), so replies to it reach the owner"),
            )
            .arg(
                Arg::new("org")
                    .long("org")
                    .value_name("ORGANIZATION_ID")
                    .help("The owning organization (found from --app when that is given)"),
            )
            .arg(
                Arg::new("app")
                    .long("app")
                    .value_name("APPLICATION_ID")
                    .requires("environment")
                    .help("An application; with -e, one environment of it (default with -e: this checkout's application)"),
            )
            .arg(
                Arg::new("environment")
                    .long("environment")
                    .short('e')
                    .value_name("ENV")
                    .help("The app environment that owns the number (e.g. staging)"),
            )
            .arg(
                Arg::new("instance")
                    .long("instance")
                    .value_name("ID")
                    .requires("org")
                    .help("A managed instance in --org"),
            )
            .arg(
                Arg::new("template")
                    .long("template")
                    .value_name("ID")
                    .requires("org")
                    .help("A product in --org"),
            )
            .arg(
                Arg::new("base_path")
                    .short('p')
                    .long("path")
                    .help("Path to application root (optional; with -e and no --app)"),
            )
            .arg(
                Arg::new("reassign")
                    .long("reassign")
                    .action(ArgAction::SetTrue)
                    .help("Move the number even if another owner has it"),
            )
            .group(
                ArgGroup::new("owner")
                    .args(["environment", "instance", "template"])
                    .multiple(false),
            ),
        )
        .subcommand(
            command(
                "unassign",
                "Remove a number's assignment: sends from it are refused until it is assigned again",
            )
            .arg(kind_arg())
            .arg(number_id_arg()),
        )
    }

    fn handler(&self, matches: &ArgMatches) -> Result<()> {
        let _token = require_auth()?;
        let base = get_platform_management_api_url();
        match matches.subcommand() {
            Some(("list", m)) => list(&base, m),
            Some(("assign", m)) => assign(&base, m),
            Some(("unassign", m)) => unassign(&base, m),
            _ => unreachable!(),
        }
    }
}

/// Who gets the number, as the flags say.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Owner {
    Organization(String),
    Environment {
        organization_id: Option<String>,
        application_id: String,
        environment: String,
    },
    Instance {
        organization_id: String,
        id: String,
    },
    Template {
        organization_id: String,
        id: String,
    },
}

fn trimmed(matches: &ArgMatches, name: &str) -> Result<Option<String>> {
    match matches.get_one::<String>(name).map(|v| v.trim()) {
        None => Ok(None),
        Some("") => bail!("--{} must not be empty", name),
        Some(v) => Ok(Some(v.to_string())),
    }
}

/// The owner from the flags; `checkout_app` gives this checkout's
/// application id when `-e` is passed without `--app`.
fn owner_from(
    matches: &ArgMatches,
    checkout_app: impl FnOnce() -> Result<String>,
) -> Result<Owner> {
    let org = trimmed(matches, "org")?;
    if let Some(environment) = trimmed(matches, "environment")? {
        let application_id = match trimmed(matches, "app")? {
            Some(app) => app,
            None => checkout_app()?,
        };
        return Ok(Owner::Environment {
            organization_id: org,
            application_id,
            environment,
        });
    }
    if let Some(id) = trimmed(matches, "instance")? {
        let organization_id = org.context("--instance needs --org")?;
        return Ok(Owner::Instance {
            organization_id,
            id,
        });
    }
    if let Some(id) = trimmed(matches, "template")? {
        let organization_id = org.context("--template needs --org")?;
        return Ok(Owner::Template {
            organization_id,
            id,
        });
    }
    org.map(Owner::Organization).context(
        "Say who gets the number: --app <id> -e <env> (an app environment), --org <id> (a whole organization), or --org <id> with --instance or --template",
    )
}

fn assign_body(
    kind: &str,
    number_id: &str,
    phone: Option<&str>,
    owner: &Owner,
    reassign: bool,
) -> Value {
    let mut body = Map::new();
    body.insert("kind".into(), json!(kind));
    body.insert("numberId".into(), json!(number_id));
    if let Some(phone) = phone {
        body.insert("phoneNumber".into(), json!(phone));
    }
    match owner {
        Owner::Organization(org) => {
            body.insert("organizationId".into(), json!(org));
        }
        Owner::Environment {
            organization_id,
            application_id,
            environment,
        } => {
            if let Some(org) = organization_id {
                body.insert("organizationId".into(), json!(org));
            }
            body.insert("applicationId".into(), json!(application_id));
            body.insert("environment".into(), json!(environment));
        }
        Owner::Instance {
            organization_id,
            id,
        } => {
            body.insert("organizationId".into(), json!(organization_id));
            body.insert("ownerKind".into(), json!("instance"));
            body.insert("ownerId".into(), json!(id));
        }
        Owner::Template {
            organization_id,
            id,
        } => {
            body.insert("organizationId".into(), json!(organization_id));
            body.insert("ownerKind".into(), json!("template"));
            body.insert("ownerId".into(), json!(id));
        }
    }
    if reassign {
        body.insert("reassign".into(), json!(true));
    }
    Value::Object(body)
}

fn list_url(base: &str, org: Option<&str>) -> String {
    match org {
        Some(org) => format!(
            "{}/admin/gateway-numbers?organizationId={}",
            base,
            urlencoding::encode(org)
        ),
        None => format!("{}/admin/gateway-numbers", base),
    }
}

fn request_error(action: &str, status: StatusCode, body: &str) -> anyhow::Error {
    let text = error_text(body);
    match status.as_u16() {
        401 => anyhow!("Not signed in or the session expired: run `forklaunch login`."),
        403 => anyhow!("Only platform operators can manage numbers."),
        404 if text.trim_start().starts_with("Cannot ") => anyhow!(
            "This platform does not support number assignment from the CLI yet ({}).",
            text.trim()
        ),
        400 | 404 | 409 | 422 | 502 | 503 => anyhow!("{}", text),
        _ => anyhow!("Failed to {} ({}): {}", action, status, text),
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Assignment {
    kind: String,
    number_id: String,
    #[serde(default)]
    phone_number: Option<String>,
    owner_organization_id: String,
    #[serde(default)]
    owner_kind: Option<String>,
    #[serde(default)]
    owner_id: Option<String>,
    assigned_by: String,
}

impl Assignment {
    fn owner(&self) -> String {
        match (&self.owner_kind, &self.owner_id) {
            (Some(kind), Some(id)) => format!(
                "organization {}, {} {}",
                self.owner_organization_id,
                if kind == "application" {
                    "app environment"
                } else {
                    kind
                },
                id
            ),
            _ => format!("organization {} (all of it)", self.owner_organization_id),
        }
    }

    fn line(&self) -> String {
        format!(
            "  {:<9}{}{}\n    Owner: {}\n    Assigned by: {}\n",
            self.kind,
            self.number_id,
            self.phone_number
                .as_deref()
                .map(|p| format!(" ({})", p))
                .unwrap_or_default(),
            self.owner(),
            self.assigned_by
        )
    }
}

fn render_list(numbers: &[Assignment]) -> String {
    if numbers.is_empty() {
        return "  No numbers are assigned.\n".to_string();
    }
    numbers.iter().map(Assignment::line).collect()
}

fn send(response: reqwest::blocking::Response, action: &str) -> Result<String> {
    let status = response.status();
    let text = response.text().unwrap_or_default();
    if !status.is_success() {
        return Err(request_error(action, status, &text));
    }
    Ok(text)
}

fn list(base: &str, matches: &ArgMatches) -> Result<()> {
    let org = trimmed(matches, "org")?;
    let text = send(
        http_client::get(&list_url(base, org.as_deref()))
            .with_context(|| ERROR_FAILED_TO_SEND_REQUEST)?,
        "list numbers",
    )?;
    let mut stdout = StandardStream::stdout(ColorChoice::Always);
    if matches.get_flag("json") {
        let value: Value = serde_json::from_str(&text)?;
        writeln!(stdout, "{}", serde_json::to_string_pretty(&value)?)?;
        return Ok(());
    }
    #[derive(Deserialize)]
    struct Listing {
        numbers: Vec<Assignment>,
    }
    let listing: Listing =
        serde_json::from_str(&text).context("Failed to parse the number list")?;
    write!(stdout, "{}", render_list(&listing.numbers))?;
    Ok(())
}

fn assign(base: &str, matches: &ArgMatches) -> Result<()> {
    let kind = matches
        .get_one::<String>("kind")
        .context("kind is required")?;
    let number_id = trimmed(matches, "number-id")?.context("--number-id is required")?;
    let phone = trimmed(matches, "phone")?;
    let owner = owner_from(matches, || {
        let (_root, manifest) = require_manifest(matches)?;
        require_integration(&manifest)
    })?;
    let body = assign_body(
        kind,
        &number_id,
        phone.as_deref(),
        &owner,
        matches.get_flag("reassign"),
    );
    let text = send(
        http_client::post(&format!("{}/admin/gateway-numbers/assign", base), body)
            .with_context(|| ERROR_FAILED_TO_SEND_REQUEST)?,
        "assign the number",
    )?;
    let assignment: Assignment =
        serde_json::from_str(&text).context("Failed to parse the assignment")?;
    let mut stdout = StandardStream::stdout(ColorChoice::Always);
    stdout.set_color(ColorSpec::new().set_fg(Some(Color::Green)).set_bold(true))?;
    writeln!(stdout, "  Assigned.")?;
    stdout.reset()?;
    write!(stdout, "{}", assignment.line())?;
    Ok(())
}

fn unassign(base: &str, matches: &ArgMatches) -> Result<()> {
    let kind = matches
        .get_one::<String>("kind")
        .context("kind is required")?;
    let number_id = trimmed(matches, "number-id")?.context("--number-id is required")?;
    let text = send(
        http_client::post(
            &format!("{}/admin/gateway-numbers/unassign", base),
            json!({ "kind": kind, "numberId": number_id }),
        )
        .with_context(|| ERROR_FAILED_TO_SEND_REQUEST)?,
        "unassign the number",
    )?;
    #[derive(Deserialize)]
    struct Removed {
        removed: bool,
    }
    let removed: Removed = serde_json::from_str(&text).context("Failed to parse the answer")?;
    let mut stdout = StandardStream::stdout(ColorChoice::Always);
    if removed.removed {
        writeln!(stdout, "  Unassigned {} {}.", kind, number_id)?;
    } else {
        writeln!(stdout, "  {} {} was not assigned.", kind, number_id)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn admin_cmd() -> Command {
        AdminCommand::new().command().version("0.0.0-test")
    }

    fn assign_matches(args: &[&str]) -> ArgMatches {
        let mut argv = vec!["admin", "numbers", "assign"];
        argv.extend_from_slice(args);
        let matches = admin_cmd().try_get_matches_from(argv).expect("parses");
        let (_, numbers) = matches.subcommand().unwrap();
        let (_, assign) = numbers.subcommand().unwrap();
        assign.clone()
    }

    fn no_checkout() -> Result<String> {
        bail!("no checkout in this test")
    }

    #[test]
    fn command_definition_is_valid() {
        admin_cmd().debug_assert();
    }

    #[test]
    fn subcommands_parse() {
        assert!(admin_cmd().try_get_matches_from(["admin"]).is_err());
        assert!(
            admin_cmd()
                .try_get_matches_from(["admin", "numbers"])
                .is_err()
        );
        assert!(
            admin_cmd()
                .try_get_matches_from(["admin", "numbers", "list", "--org", "o", "--json"])
                .is_ok()
        );
        assert!(
            admin_cmd()
                .try_get_matches_from([
                    "admin",
                    "numbers",
                    "unassign",
                    "sms",
                    "--number-id",
                    "phone-1"
                ])
                .is_ok()
        );
    }

    #[test]
    fn assign_needs_a_known_kind_and_a_number_id() {
        for args in [
            vec![
                "admin",
                "numbers",
                "assign",
                "fax",
                "--number-id",
                "p",
                "--org",
                "o",
            ],
            vec!["admin", "numbers", "assign", "sms", "--org", "o"],
        ] {
            assert!(admin_cmd().try_get_matches_from(args).is_err());
        }
    }

    #[test]
    fn assign_takes_one_owner() {
        // An instance and an environment at once.
        assert!(
            admin_cmd()
                .try_get_matches_from([
                    "admin",
                    "numbers",
                    "assign",
                    "sms",
                    "--number-id",
                    "p",
                    "--org",
                    "o",
                    "--instance",
                    "i",
                    "-e",
                    "staging",
                ])
                .is_err()
        );
        // --app without an environment; --instance or --template without --org.
        for args in [
            vec![
                "admin",
                "numbers",
                "assign",
                "sms",
                "--number-id",
                "p",
                "--app",
                "a",
            ],
            vec![
                "admin",
                "numbers",
                "assign",
                "sms",
                "--number-id",
                "p",
                "--instance",
                "i",
            ],
            vec![
                "admin",
                "numbers",
                "assign",
                "sms",
                "--number-id",
                "p",
                "--template",
                "t",
            ],
        ] {
            assert!(admin_cmd().try_get_matches_from(args).is_err());
        }
    }

    #[test]
    fn an_app_environment_is_sent_as_application_and_environment() {
        let m = assign_matches(&[
            "sms",
            "--number-id",
            "phone-0123",
            "--phone",
            "+14255550100",
            "--app",
            "app-1",
            "-e",
            "staging",
        ]);
        let owner = owner_from(&m, no_checkout).unwrap();
        assert_eq!(
            assign_body("sms", "phone-0123", Some("+14255550100"), &owner, false),
            json!({
                "kind": "sms",
                "numberId": "phone-0123",
                "phoneNumber": "+14255550100",
                "applicationId": "app-1",
                "environment": "staging"
            })
        );
    }

    #[test]
    fn an_environment_without_app_uses_this_checkouts_application() {
        let m = assign_matches(&["sms", "--number-id", "p", "-e", "staging"]);
        let owner = owner_from(&m, || Ok("checkout-app".to_string())).unwrap();
        assert_eq!(
            owner,
            Owner::Environment {
                organization_id: None,
                application_id: "checkout-app".into(),
                environment: "staging".into()
            }
        );
    }

    #[test]
    fn organizations_instances_and_products() {
        let org = owner_from(
            &assign_matches(&["whatsapp", "--number-id", "w", "--org", "org-1"]),
            no_checkout,
        )
        .unwrap();
        assert_eq!(
            assign_body("whatsapp", "w", None, &org, true),
            json!({
                "kind": "whatsapp",
                "numberId": "w",
                "organizationId": "org-1",
                "reassign": true
            })
        );

        let instance = owner_from(
            &assign_matches(&[
                "sms",
                "--number-id",
                "p",
                "--org",
                "org-1",
                "--instance",
                "i-1",
            ]),
            no_checkout,
        )
        .unwrap();
        assert_eq!(
            assign_body("sms", "p", None, &instance, false),
            json!({
                "kind": "sms",
                "numberId": "p",
                "organizationId": "org-1",
                "ownerKind": "instance",
                "ownerId": "i-1"
            })
        );

        let template = owner_from(
            &assign_matches(&[
                "sms",
                "--number-id",
                "p",
                "--org",
                "org-1",
                "--template",
                "t-1",
            ]),
            no_checkout,
        )
        .unwrap();
        assert_eq!(
            assign_body("sms", "p", None, &template, false)["ownerKind"],
            json!("template")
        );
    }

    #[test]
    fn no_owner_says_what_to_pass() {
        let err = owner_from(&assign_matches(&["sms", "--number-id", "p"]), no_checkout)
            .unwrap_err()
            .to_string();
        assert!(err.contains("--app <id> -e <env>"), "{}", err);
    }

    #[test]
    fn urls_go_through_platform_management_admin_routes() {
        assert_eq!(
            list_url("https://api.test", None),
            "https://api.test/admin/gateway-numbers"
        );
        assert_eq!(
            list_url("https://api.test", Some("org 1")),
            "https://api.test/admin/gateway-numbers?organizationId=org%201"
        );
    }

    #[test]
    fn refusals_say_what_to_do() {
        assert!(
            request_error("x", StatusCode::FORBIDDEN, "Forbidden")
                .to_string()
                .contains("platform operators")
        );
        assert_eq!(
            request_error(
                "x",
                StatusCode::CONFLICT,
                "sms number phone-1 is already assigned to another organization"
            )
            .to_string(),
            "sms number phone-1 is already assigned to another organization"
        );
        assert!(
            request_error(
                "x",
                StatusCode::NOT_FOUND,
                "Cannot POST /admin/gateway-numbers/assign"
            )
            .to_string()
            .contains("does not support")
        );
    }

    #[test]
    fn the_list_names_each_owner() {
        let numbers: Vec<Assignment> = serde_json::from_value(json!([
            {
                "kind": "sms",
                "numberId": "phone-1",
                "phoneNumber": "+14255550100",
                "ownerOrganizationId": "org-1",
                "ownerKind": "application",
                "ownerId": "principal-1",
                "assignedBy": "operator-1"
            },
            {
                "kind": "whatsapp",
                "numberId": "w-1",
                "ownerOrganizationId": "org-2",
                "assignedBy": "operator-1"
            }
        ]))
        .unwrap();
        let out = render_list(&numbers);
        assert!(out.contains("phone-1 (+14255550100)"), "{}", out);
        assert!(out.contains("app environment principal-1"), "{}", out);
        assert!(out.contains("organization org-2 (all of it)"), "{}", out);
        assert_eq!(render_list(&[]), "  No numbers are assigned.\n");
    }
}
