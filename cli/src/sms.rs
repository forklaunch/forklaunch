//! `forklaunch sms register|status`: a business's own US toll-free texting
//! number, registered with carriers by ForkLaunch.
//!
//! Say a dental practice's booking app texts appointment reminders. US
//! carriers only deliver texts from a toll-free number verified under the
//! business that sends them, so the practice registers its own number: its
//! owner writes the practice's details in a YAML file and runs
//! `forklaunch sms register --file business.yaml -e production`. The platform
//! saves the details, requests the number and submits the carrier
//! registration; `status` shows where it stands (and the carrier's reason if
//! they ask for changes). Texts go out from the number once carriers approve.
//!
//! Only organization admins may register (it speaks for the business to
//! carriers); any member may read the status. All through
//! platform-management:
//!
//!   instance:    /managed-mode/instances/:id/sms/registration[/submit]
//!   product:     /managed-mode/templates/:slug/sms/registration[/submit]
//!   environment: /applications/:id/environments/:env/sms/registration[/submit]

use std::{
    io::Write,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use clap::{Arg, ArgAction, ArgGroup, ArgMatches, Command};
use reqwest::StatusCode;
use serde::Deserialize;
use serde_json::{Map, Value};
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

/// The detail fields the platform accepts (AWS's US toll-free registration).
const DETAIL_FIELDS: &[&str] = &[
    "companyName",
    "dbaName",
    "businessType",
    "taxId",
    "taxIdAuthority",
    "taxIdCountry",
    "website",
    "address1",
    "address2",
    "city",
    "state",
    "zipCode",
    "isoCountryCode",
    "contactFirstName",
    "contactLastName",
    "contactEmail",
    "contactPhone",
    "monthlyMessageVolume",
    "useCaseCategory",
    "useCaseDetails",
    "privacyPolicyUrl",
    "termsAndConditionsUrl",
    "optInType",
    "optInDescription",
    "messageSamples",
];

/// The opt-in screenshot: at most 2 MB (the platform's limit).
const OPT_IN_IMAGE_MAX_BYTES: u64 = 2 * 1024 * 1024;

/// Whose number: a managed instance, a product, or one environment of the
/// checkout's platform application.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Target {
    Instance(String),
    Template(String),
    Environment {
        application_id: String,
        environment: String,
    },
}

impl Target {
    fn url(&self, base: &str, submit: bool) -> String {
        let leaf = if submit {
            "sms/registration/submit"
        } else {
            "sms/registration"
        };
        match self {
            Target::Instance(id) => format!(
                "{}/managed-mode/instances/{}/{}",
                base,
                urlencoding::encode(id),
                leaf
            ),
            Target::Template(slug) => format!(
                "{}/managed-mode/templates/{}/{}",
                base,
                urlencoding::encode(slug),
                leaf
            ),
            Target::Environment {
                application_id,
                environment,
            } => format!(
                "{}/applications/{}/environments/{}/{}",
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
            Target::Template(slug) => format!("product {}", slug),
            Target::Environment { environment, .. } => {
                format!("environment \"{}\"", environment)
            }
        }
    }

    fn flags(&self) -> String {
        match self {
            Target::Instance(id) => format!("--instance {}", id),
            Target::Template(slug) => format!("--template {}", slug),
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
        Arg::new("template")
            .long("template")
            .value_name("SLUG")
            .help("A product you publish: its claim and sign-in codes are texted from this number"),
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
            .args(["instance", "template", "environment"])
            .required(true)
            .multiple(false),
    )
}

fn resolve_target(matches: &ArgMatches) -> Result<Target> {
    let _token = require_auth()?;
    if let Some(id) = matches.get_one::<String>("instance") {
        let id = id.trim();
        if id.is_empty() {
            bail!("--instance must not be empty");
        }
        return Ok(Target::Instance(id.to_string()));
    }
    if let Some(slug) = matches.get_one::<String>("template") {
        let slug = slug.trim();
        if slug.is_empty() {
            bail!("--template must not be empty");
        }
        return Ok(Target::Template(slug.to_string()));
    }
    let environment = matches
        .get_one::<String>("environment")
        .map(|e| e.trim().to_string())
        .filter(|e| !e.is_empty())
        .context("Pass --instance <id>, --template <slug> or --environment <env>")?;
    let (_app_root, manifest) = require_manifest(matches)?;
    let application_id = require_integration(&manifest)?;
    Ok(Target::Environment {
        application_id,
        environment,
    })
}

/// `company_name` → `companyName`; camelCase keys are kept.
fn camel(key: &str) -> String {
    let mut out = String::with_capacity(key.len());
    let mut upper = false;
    for c in key.chars() {
        if c == '_' || c == '-' {
            upper = true;
        } else if upper {
            out.extend(c.to_uppercase());
            upper = false;
        } else {
            out.push(c);
        }
    }
    out
}

/// The request body from the YAML file: every detail field, plus the opt-in
/// screenshot read from `optInImage` (a path relative to the file).
fn body_from_yaml(text: &str, file_dir: &Path) -> Result<Value> {
    let yaml: serde_yml::Value = serde_yml::from_str(text).context("The file is not valid YAML")?;
    let json: Value = serde_json::to_value(yaml).context("The file is not a map of fields")?;
    let Value::Object(map) = json else {
        bail!("The file must be a map of business details (companyName: ..., city: ...)");
    };
    let mut details = Map::new();
    let mut image: Option<PathBuf> = None;
    for (key, value) in map {
        let key = camel(&key);
        if key == "optInImage" {
            let path = value
                .as_str()
                .context("optInImage must be the path of a PNG, JPEG or PDF file")?;
            image = Some(file_dir.join(path));
            continue;
        }
        if !DETAIL_FIELDS.contains(&key.as_str()) {
            bail!(
                "Unknown field '{}'. Fields: {}, optInImage",
                key,
                DETAIL_FIELDS.join(", ")
            );
        }
        let value = match (key.as_str(), value) {
            ("messageSamples", Value::String(s)) => Value::Array(vec![Value::String(s)]),
            ("messageSamples", v @ Value::Array(_)) => v,
            ("messageSamples", _) => bail!("messageSamples must be a list of one to three texts"),
            (_, Value::Null) => Value::Null,
            (_, Value::String(s)) => Value::String(s),
            // Numbers and booleans as text (a zip code, a volume).
            (_, Value::Number(n)) => Value::String(n.to_string()),
            (_, Value::Bool(b)) => Value::String(b.to_string()),
            (k, _) => bail!("{} must be text", k),
        };
        details.insert(key, value);
    }
    let mut body = Map::new();
    body.insert("details".into(), Value::Object(details));
    if let Some(path) = image {
        let size = std::fs::metadata(&path)
            .with_context(|| format!("Cannot read the opt-in image {}", path.display()))?
            .len();
        if size > OPT_IN_IMAGE_MAX_BYTES {
            bail!(
                "The opt-in image {} is {} KB; the limit is 2 MB",
                path.display(),
                size.div_ceil(1024)
            );
        }
        let bytes = std::fs::read(&path)
            .with_context(|| format!("Cannot read the opt-in image {}", path.display()))?;
        let file_name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "opt-in".into());
        body.insert(
            "optInImage".into(),
            serde_json::json!({
                "fileName": file_name,
                "contentBase64": base64::engine::general_purpose::STANDARD.encode(bytes),
            }),
        );
    }
    Ok(Value::Object(body))
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Registration {
    #[serde(default)]
    exists: bool,
    status: String,
    #[serde(default)]
    carrier_reason: Option<String>,
    #[serde(default)]
    last_error: Option<String>,
    #[serde(default)]
    phone_number: Option<String>,
    #[serde(default)]
    missing: Vec<String>,
    #[serde(default)]
    can_send: bool,
}

fn request_error(action: &str, status: StatusCode, body: &str) -> anyhow::Error {
    let text = error_text(body);
    match status.as_u16() {
        401 => anyhow!("Not signed in or the session expired: run `forklaunch login`."),
        403 => anyhow!(
            "{}\nOnly organization admins can register a texting number: it speaks for the business to carriers. Ask an admin to run this.",
            if text.is_empty() {
                "Forbidden".to_string()
            } else {
                text
            }
        ),
        404 if text.trim_start().starts_with("Cannot ") => anyhow!(
            "This platform does not support SMS registration from the CLI yet ({}).",
            text.trim()
        ),
        400 | 404 | 409 | 502 | 503 => anyhow!("{}", text),
        _ => anyhow!("Failed to {} ({}): {}", action, status, text),
    }
}

fn render(target: &Target, reg: &Registration) -> String {
    let mut out = String::new();
    let what = match reg.status.as_str() {
        "approved" => "approved: texts go out from this number",
        "submitted" | "reviewing" => {
            "with carriers (usually a few business days); texts are refused until approved"
        }
        "requires_updates" => "carriers asked for changes",
        "rejected" => "rejected by carriers",
        _ if reg.exists => "draft, not submitted yet",
        _ => "not started",
    };
    out.push_str(&format!(
        "  Texting number for {}: {}\n",
        target.label(),
        what
    ));
    if let Some(number) = &reg.phone_number {
        out.push_str(&format!("    Number:  {}\n", number));
    }
    if let Some(reason) = &reg.carrier_reason {
        out.push_str("    Carrier's reason:\n");
        for line in reason.lines() {
            out.push_str(&format!("      {}\n", line));
        }
    }
    if let Some(error) = &reg.last_error {
        out.push_str(&format!("    Last error: {}\n", error));
    }
    let editable = matches!(
        reg.status.as_str(),
        "draft" | "requires_updates" | "rejected"
    );
    if editable && !reg.missing.is_empty() && reg.exists {
        out.push_str(&format!("    Still needed: {}\n", reg.missing.join(", ")));
    }
    if editable && !reg.can_send {
        out.push_str(&format!(
            "\n  Next: an organization admin runs `forklaunch sms register --file business.yaml {}`.\n",
            target.flags()
        ));
    }
    out
}

fn parse(text: &str) -> Result<Registration> {
    serde_json::from_str(text).with_context(|| "Failed to parse the SMS registration")
}

#[derive(Debug)]
pub(crate) struct SmsCommand {
    register: RegisterCommand,
    status: StatusCommand,
}

impl SmsCommand {
    pub(crate) fn new() -> Self {
        Self {
            register: RegisterCommand,
            status: StatusCommand,
        }
    }
}

impl CliCommand for SmsCommand {
    fn command(&self) -> Command {
        command(
            "sms",
            "Register your own texting number for a managed instance, product or app environment",
        )
        .long_about(
            "Register a business's own US toll-free texting number with carriers.\n\n\
             US carriers only deliver texts from a toll-free number verified under the business \
             that sends them, so each business registers its own: ForkLaunch requests the \
             number and files the carrier registration with the details in your YAML file. \
             Texts go out from the number once carriers approve (usually a few business days). \
             About $2 a month per number plus per-text fees.\n\n\
             Target a managed instance with --instance <id>, a product you publish (its claim \
             and sign-in codes) with --template <slug>, or an environment of this checkout's \
             platform application with --environment <env> (deployed with `forklaunch infra \
             add <component> sms` first).\n\n\
             Only organization admins can run `register`; any member can run `status`.",
        )
        .subcommand_required(true)
        .subcommand(self.register.command())
        .subcommand(self.status.command())
    }

    fn handler(&self, matches: &ArgMatches) -> Result<()> {
        match matches.subcommand() {
            Some(("register", m)) => self.register.handler(m),
            Some(("status", m)) => self.status.handler(m),
            _ => unreachable!(),
        }
    }
}

#[derive(Debug)]
struct RegisterCommand;

impl CliCommand for RegisterCommand {
    fn command(&self) -> Command {
        target_args(command(
            "register",
            "Save the business details from a YAML file and submit them to carriers (org admins)",
        ))
        .arg(
            Arg::new("file")
                .long("file")
                .short('f')
                .value_name("YAML")
                .required(true)
                .help("Business details (see `forklaunch sms register --help` and the CLI docs)"),
        )
        .arg(
            Arg::new("no-submit")
                .long("no-submit")
                .action(ArgAction::SetTrue)
                .help("Only save the details (a draft); submit later"),
        )
    }

    fn handler(&self, matches: &ArgMatches) -> Result<()> {
        let file = PathBuf::from(
            matches
                .get_one::<String>("file")
                .context("--file is required")?,
        );
        let text = std::fs::read_to_string(&file)
            .with_context(|| format!("Cannot read {}", file.display()))?;
        let body = body_from_yaml(&text, file.parent().unwrap_or(Path::new(".")))?;
        let target = resolve_target(matches)?;
        let base = get_platform_management_api_url();

        let response = http_client::put(&target.url(&base, false), body)
            .with_context(|| ERROR_FAILED_TO_SEND_REQUEST)?;
        let status = response.status();
        let text = response.text().unwrap_or_default();
        if !status.is_success() {
            return Err(request_error("save the details", status, &text));
        }
        let mut reg = parse(&text)?;
        let mut stdout = StandardStream::stdout(ColorChoice::Always);
        if !matches.get_flag("no-submit") {
            let response = http_client::post(&target.url(&base, true), serde_json::json!({}))
                .with_context(|| ERROR_FAILED_TO_SEND_REQUEST)?;
            let status = response.status();
            let text = response.text().unwrap_or_default();
            if !status.is_success() {
                return Err(request_error("submit the registration", status, &text));
            }
            reg = parse(&text)?;
            stdout.set_color(ColorSpec::new().set_fg(Some(Color::Green)).set_bold(true))?;
            writeln!(stdout, "  Submitted to carriers.")?;
            stdout.reset()?;
        } else {
            writeln!(stdout, "  Saved as a draft.")?;
        }
        write!(stdout, "{}", render(&target, &reg))?;
        writeln!(
            stdout,
            "  Check progress with `forklaunch sms status {}`.",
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
            "Show where the texting number registration stands, and the carrier's reason",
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
        let response = http_client::get(&target.url(&get_platform_management_api_url(), false))
            .with_context(|| ERROR_FAILED_TO_SEND_REQUEST)?;
        let status = response.status();
        let text = response.text().unwrap_or_default();
        if !status.is_success() {
            return Err(request_error("get the SMS registration", status, &text));
        }
        let mut stdout = StandardStream::stdout(ColorChoice::Always);
        if matches.get_flag("json") {
            let value: Value = serde_json::from_str(&text)?;
            writeln!(stdout, "{}", serde_json::to_string_pretty(&value)?)?;
            return Ok(());
        }
        write!(stdout, "{}", render(&target, &parse(&text)?))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sms_cmd() -> Command {
        SmsCommand::new().command().version("0.0.0-test")
    }

    #[test]
    fn command_definition_is_valid() {
        sms_cmd().debug_assert();
    }

    #[test]
    fn subcommands_parse_and_need_one_target() {
        assert!(sms_cmd().try_get_matches_from(["sms"]).is_err());
        assert!(
            sms_cmd()
                .try_get_matches_from(["sms", "register", "--file", "b.yaml", "-e", "production"])
                .is_ok()
        );
        assert!(
            sms_cmd()
                .try_get_matches_from([
                    "sms",
                    "register",
                    "-f",
                    "b.yaml",
                    "--template",
                    "dental",
                    "--no-submit"
                ])
                .is_ok()
        );
        assert!(
            sms_cmd()
                .try_get_matches_from(["sms", "status", "--instance", "inst-1", "--json"])
                .is_ok()
        );
        assert!(
            sms_cmd()
                .try_get_matches_from(["sms", "register", "-e", "production"])
                .is_err()
        );
        assert!(sms_cmd().try_get_matches_from(["sms", "status"]).is_err());
        assert!(
            sms_cmd()
                .try_get_matches_from(["sms", "status", "--instance", "i", "--template", "t"])
                .is_err()
        );
    }

    #[test]
    fn urls_go_through_platform_management() {
        let base = "https://platform.example.com";
        assert_eq!(
            Target::Instance("inst-1".into()).url(base, false),
            "https://platform.example.com/managed-mode/instances/inst-1/sms/registration"
        );
        assert_eq!(
            Target::Template("dental booking".into()).url(base, true),
            "https://platform.example.com/managed-mode/templates/dental%20booking/sms/registration/submit"
        );
        assert_eq!(
            Target::Environment {
                application_id: "app-1".into(),
                environment: "production".into(),
            }
            .url(base, false),
            "https://platform.example.com/applications/app-1/environments/production/sms/registration"
        );
    }

    #[test]
    fn yaml_becomes_the_request_body() {
        let dir = std::env::temp_dir().join(format!("fl-sms-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("signup.png"), [0x89, b'P', b'N', b'G']).unwrap();
        let body = body_from_yaml(
            "company_name: Bright Smile Dental LLC\nzipCode: 62701\nmessageSamples: Your cleaning is tomorrow. Reply STOP to opt out.\noptInImage: signup.png\n",
            &dir,
        )
        .unwrap();
        assert_eq!(body["details"]["companyName"], "Bright Smile Dental LLC");
        assert_eq!(body["details"]["zipCode"], "62701");
        assert_eq!(
            body["details"]["messageSamples"][0],
            "Your cleaning is tomorrow. Reply STOP to opt out."
        );
        assert_eq!(body["optInImage"]["fileName"], "signup.png");
        assert_eq!(body["optInImage"]["contentBase64"], "iVBORw==");

        let unknown = body_from_yaml("compny_name: x\n", &dir).unwrap_err();
        assert!(unknown.to_string().contains("Unknown field 'compnyName'"));
        assert!(body_from_yaml("- a\n- b\n", &dir).is_err());
        assert!(body_from_yaml("optInImage: missing.png\n", &dir).is_err());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn refusals_say_what_to_do() {
        let forbidden = request_error("x", StatusCode::FORBIDDEN, "Forbidden").to_string();
        assert!(forbidden.contains("Only organization admins"));
        let invalid =
            request_error("x", StatusCode::BAD_REQUEST, "contactEmail is not valid").to_string();
        assert_eq!(invalid, "contactEmail is not valid");
        let aws = request_error("x", StatusCode::BAD_GATEWAY, "AWS refused part").to_string();
        assert_eq!(aws, "AWS refused part");
        let unrouted =
            request_error("x", StatusCode::NOT_FOUND, "Cannot GET /managed-mode/x").to_string();
        assert!(unrouted.contains("does not support SMS registration"));
    }

    #[test]
    fn status_renders_what_happens_next() {
        let target = Target::Environment {
            application_id: "app-1".into(),
            environment: "production".into(),
        };
        let draft = parse(
            r#"{"exists":true,"status":"draft","missing":["contactEmail","optInImage"],"canSend":false}"#,
        )
        .unwrap();
        let text = render(&target, &draft);
        assert!(text.contains("draft, not submitted yet"));
        assert!(text.contains("Still needed: contactEmail, optInImage"));
        assert!(text.contains("forklaunch sms register --file business.yaml -e production"));

        let changes = parse(
            r#"{"exists":true,"status":"requires_updates","carrierReason":"Opt-in image unclear","phoneNumber":"+18885550100","missing":[]}"#,
        )
        .unwrap();
        let text = render(&target, &changes);
        assert!(text.contains("carriers asked for changes"));
        assert!(text.contains("Opt-in image unclear"));
        assert!(text.contains("+18885550100"));

        let approved = parse(
            r#"{"exists":true,"status":"approved","phoneNumber":"+18885550100","canSend":true}"#,
        )
        .unwrap();
        let text = render(&Target::Template("dental".into()), &approved);
        assert!(text.contains("approved"));
        assert!(!text.contains("Next:"));
    }
}
