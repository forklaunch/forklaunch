//! `forklaunch gateway settings get|set`: an application environment's
//! managed gateway settings (email, sms, whatsapp, voice, payments, models).
//!
//! Say a clinic's booking app sends appointment reminders from `production`
//! and 200 emails a day is too few. An editor runs
//! `forklaunch gateway settings set email dailyQuota=5000 -e production`; the
//! next reminder counts against 5,000. ForkLaunch caps what a customer can set
//! (a value above the ceiling is refused, naming it); ForkLaunch support can
//! go higher, and its value then wins. `get` shows what is in force now, who
//! set each value and the ceiling.
//!
//! Any member may read; organization editors and admins may set. Both go
//! through platform-management:
//!
//!   /applications/:id/environments/:env/gateway-settings[/:feature]
//!
//! `set` replaces the feature's settings as a whole on the server, so the
//! CLI reads the current ones first and changes only the keys named:
//! `key=value` sets one, `key=` removes it (the default applies again), and
//! `--clear` removes them all.

use std::io::Write;

use anyhow::{Context, Result, anyhow, bail};
use clap::{Arg, ArgAction, ArgMatches, Command};
use reqwest::StatusCode;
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

const FEATURES: [&str; 6] = ["email", "sms", "whatsapp", "voice", "payments", "models"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Number,
    Decimal,
    Text,
    Bool,
    List,
}

/// The keys a customer may set, per feature, and how each value is read.
/// Mirrors the platform's CUSTOMER_SETTABLE_FIELDS (app-principal-settings.ts).
fn feature_keys(feature: &str) -> &'static [(&'static str, Kind, &'static str)] {
    match feature {
        "email" => &[
            ("dailyQuota", Kind::Number, "Emails per day"),
            ("perMinute", Kind::Number, "Emails per minute"),
        ],
        "sms" => &[
            ("monthlySegmentCap", Kind::Number, "Texts per month"),
            ("messagesPerMinute", Kind::Number, "Texts per minute"),
        ],
        "whatsapp" => &[
            ("originationPhoneNumberId", Kind::Text, "Phone number id"),
            ("requestsPerMinute", Kind::Number, "Messages per minute"),
            ("enabled", Kind::Bool, "On"),
        ],
        "voice" => &[
            ("maxConcurrentCalls", Kind::Number, "Calls at once"),
            ("monthlyMinutes", Kind::Number, "Minutes per month"),
        ],
        "payments" => &[
            (
                "applicationFee.percent",
                Kind::Decimal,
                "Your fee (% of each charge)",
            ),
            (
                "applicationFee.amount",
                Kind::Number,
                "Your fee (flat, in cents)",
            ),
            ("requestsPerMinute", Kind::Number, "Stripe calls per minute"),
        ],
        "models" => &[
            ("models", Kind::List, "Models"),
            ("monthlyTokenBudget", Kind::Number, "Tokens per month"),
            ("requestsPerMinute", Kind::Number, "Requests per minute"),
        ],
        _ => &[],
    }
}

fn check_feature(feature: &str) -> Result<()> {
    if FEATURES.contains(&feature) {
        Ok(())
    } else {
        bail!(
            "Unknown gateway feature '{}' (one of: {})",
            feature,
            FEATURES.join(", ")
        )
    }
}

/// Where a key is set when it cannot be set here, else None.
fn not_settable_here(feature: &str, key: &str) -> Option<&'static str> {
    match (feature, key) {
        ("voice", "flows") => Some(
            "voice flows are not set here: call flows live in your repo under .forklaunch/voice and are published when you deploy (`forklaunch infra add <component> voice --flow <name>`)",
        ),
        ("sms", "originationIdentity" | "originationNumber") => {
            Some("a dedicated SMS number is assigned by ForkLaunch support")
        }
        _ => None,
    }
}

/// One `key=value` argument, parsed for its feature. `key=` is Null (remove).
fn parse_pair(feature: &str, pair: &str) -> Result<(String, Value)> {
    let (key, raw) = pair
        .split_once('=')
        .ok_or_else(|| anyhow!("'{}' is not key=value (use key= to remove a key)", pair))?;
    let key = key.trim();
    if let Some(reason) = not_settable_here(feature, key) {
        bail!("{}.{}: {}", feature, key, reason);
    }
    let keys = feature_keys(feature);
    let Some((_, kind, _)) = keys.iter().find(|(k, _, _)| *k == key) else {
        bail!(
            "{} has no setting '{}' (you can set: {})",
            feature,
            key,
            keys.iter()
                .map(|(k, _, _)| *k)
                .collect::<Vec<_>>()
                .join(", ")
        );
    };
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok((key.to_string(), Value::Null));
    }
    let value = match kind {
        Kind::Number => {
            let n: u64 = raw.replace([',', '_'], "").parse().map_err(|_| {
                anyhow!("{}.{} must be a whole number, got '{}'", feature, key, raw)
            })?;
            json!(n)
        }
        Kind::Decimal => {
            let n: f64 = raw
                .parse()
                .map_err(|_| anyhow!("{}.{} must be a number, got '{}'", feature, key, raw))?;
            json!(n)
        }
        Kind::Bool => match raw.to_ascii_lowercase().as_str() {
            "true" | "on" | "yes" => json!(true),
            "false" | "off" | "no" => json!(false),
            _ => bail!("{}.{} must be true or false, got '{}'", feature, key, raw),
        },
        Kind::List => json!(
            raw.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
        ),
        Kind::Text => json!(raw),
    };
    Ok((key.to_string(), value))
}

/// The customer's settings with the pairs applied (dotted keys nest one
/// level: `applicationFee.percent`). Null removes a key; an emptied object is
/// dropped.
fn merge_pairs(current: &Map<String, Value>, pairs: &[(String, Value)]) -> Map<String, Value> {
    let mut next = current.clone();
    for (key, value) in pairs {
        match key.split_once('.') {
            Some((head, tail)) => {
                let mut inner = next
                    .get(head)
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                if value.is_null() {
                    inner.remove(tail);
                } else {
                    inner.insert(tail.to_string(), value.clone());
                }
                if inner.is_empty() {
                    next.remove(head);
                } else {
                    next.insert(head.to_string(), Value::Object(inner));
                }
            }
            None => {
                if value.is_null() {
                    next.remove(key);
                } else {
                    next.insert(key.clone(), value.clone());
                }
            }
        }
    }
    next
}

fn settings_url(
    base: &str,
    application_id: &str,
    environment: &str,
    feature: Option<&str>,
) -> String {
    let mut url = format!(
        "{}/applications/{}/environments/{}/gateway-settings",
        base,
        urlencoding::encode(application_id),
        urlencoding::encode(environment)
    );
    if let Some(feature) = feature {
        url.push('/');
        url.push_str(&urlencoding::encode(feature));
    }
    url
}

/// The platform's sentence for a refusal, with what to do about it.
fn request_error(action: &str, status: StatusCode, body: &str) -> anyhow::Error {
    let text = error_text(body);
    match status.as_u16() {
        401 => anyhow!("Not signed in or the session expired: run `forklaunch login`."),
        403 => anyhow!(
            "{}\nOnly organization editors and admins can change gateway settings; read-only members can run `forklaunch gateway settings get`.",
            if text.is_empty() {
                "Forbidden".to_string()
            } else {
                text
            }
        ),
        404 if text.trim_start().starts_with("Cannot ") => anyhow!(
            "This platform does not support gateway settings from the CLI yet ({}).",
            text.trim()
        ),
        400 | 404 | 409 | 503 => anyhow!("{}", text),
        _ => anyhow!("Failed to {} ({}): {}", action, status, text),
    }
}

fn format_value(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => "-".to_string(),
        Some(Value::Bool(b)) => if *b { "on" } else { "off" }.to_string(),
        Some(Value::Array(items)) => {
            if items.is_empty() {
                "none".to_string()
            } else {
                items
                    .iter()
                    .map(|v| {
                        v.as_str()
                            .map(str::to_string)
                            .unwrap_or_else(|| v.to_string())
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            }
        }
        Some(Value::String(s)) => s.clone(),
        Some(v) => v.to_string(),
    }
}

fn lookup<'a>(object: Option<&'a Value>, key: &str) -> Option<&'a Value> {
    let object = object?;
    match key.split_once('.') {
        Some((head, tail)) => object.get(head)?.get(tail),
        None => object.get(key),
    }
}

fn source_label(source: &str) -> &'static str {
    match source {
        "operator" => "set by ForkLaunch",
        "customer" => "set by you",
        _ => "default",
    }
}

/// One feature's view as the terminal shows it.
fn render_feature(feature: &str, view: &Value) -> String {
    let mut out = format!("  {}\n", feature);
    let effective = view.get("effective");
    for (key, _, label) in feature_keys(feature) {
        let head = key.split('.').next().unwrap_or(key);
        let source = view
            .get("sources")
            .and_then(|s| s.get(head))
            .and_then(Value::as_str)
            .unwrap_or("default");
        let ceiling = view
            .get("ceilings")
            .and_then(|c| c.get(*key))
            .and_then(Value::as_u64);
        out.push_str(&format!(
            "    {:<28} {:<20} {}{}\n",
            format!("{} ({})", label, key),
            format_value(lookup(effective, key)),
            source_label(source),
            ceiling
                .map(|c| format!(", up to {}", c))
                .unwrap_or_default()
        ));
    }
    if let Some(withheld) = effective
        .and_then(|e| e.get("withheldForHipaa"))
        .and_then(Value::as_array)
        .filter(|w| !w.is_empty())
    {
        out.push_str(&format!(
            "    Withheld under HIPAA: {}\n",
            format_value(Some(&Value::Array(withheld.clone())))
        ));
    }
    if let Some(note) = view.get("note").and_then(Value::as_str) {
        out.push_str(&format!("    Note: {}.\n", note));
    }
    out
}

fn render_settings(environment: &str, answer: &Value) -> String {
    let mut out = format!("  Gateway settings for environment \"{}\"\n\n", environment);
    let settings = answer.get("settings");
    let mut any = false;
    for feature in FEATURES {
        if let Some(view) = settings.and_then(|s| s.get(feature)) {
            out.push_str(&render_feature(feature, view));
            out.push('\n');
            any = true;
        }
    }
    if !any {
        out.push_str("  No gateway features are declared for this environment.\n");
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Target {
    application_id: String,
    environment: String,
}

fn resolve_target(matches: &ArgMatches) -> Result<Target> {
    let _token = require_auth()?;
    let environment = matches
        .get_one::<String>("environment")
        .map(|e| e.trim().to_string())
        .filter(|e| !e.is_empty())
        .context("Pass --environment <env>")?;
    let (_app_root, manifest) = require_manifest(matches)?;
    let application_id = require_integration(&manifest)?;
    Ok(Target {
        application_id,
        environment,
    })
}

fn target_args(cmd: Command) -> Command {
    cmd.arg(
        Arg::new("environment")
            .long("environment")
            .short('e')
            .value_name("ENV")
            .required(true)
            .help("Environment of this checkout's platform application (e.g. production)"),
    )
    .arg(
        Arg::new("base_path")
            .short('p')
            .long("path")
            .help("Path to application root (optional)"),
    )
}

fn get_settings(target: &Target, feature: Option<&str>) -> Result<Value> {
    let url = settings_url(
        &get_platform_management_api_url(),
        &target.application_id,
        &target.environment,
        feature,
    );
    let response = http_client::get(&url).with_context(|| ERROR_FAILED_TO_SEND_REQUEST)?;
    let status = response.status();
    let text = response.text().unwrap_or_default();
    if !status.is_success() {
        return Err(request_error("get the gateway settings", status, &text));
    }
    serde_json::from_str(&text).with_context(|| "Failed to parse the gateway settings")
}

#[derive(Debug)]
pub(crate) struct GatewayCommand {
    get: GetCommand,
    set: SetCommand,
}

impl GatewayCommand {
    pub(crate) fn new() -> Self {
        Self {
            get: GetCommand,
            set: SetCommand,
        }
    }
}

impl CliCommand for GatewayCommand {
    fn command(&self) -> Command {
        command(
            "gateway",
            "Managed gateway settings of an app environment (limits, models, fees)",
        )
        .subcommand_required(true)
        .subcommand(
            command(
                "settings",
                "Show or change an environment's gateway settings, up to ForkLaunch's ceilings",
            )
            .long_about(
                "Show or change the managed gateway settings of an environment of this \
                 checkout's platform application: email, sms, whatsapp, voice, payments and \
                 models, whichever its release declares.\n\n\
                 `get` shows what is in force now, who set each value (default, you, or \
                 ForkLaunch) and the ceiling. `set <feature> key=value ...` changes only the \
                 keys named (`key=` returns one to its default, `--clear` all of them). A \
                 value above its ceiling is refused; ask ForkLaunch support to go higher. \
                 Changes apply on the next call; no redeploy is needed.\n\n\
                 Any member can run `get`; editors and admins can run `set`. The same \
                 settings are on the dashboard (Gateway card).",
            )
            .subcommand_required(true)
            .subcommand(self.get.command())
            .subcommand(self.set.command()),
        )
    }

    fn handler(&self, matches: &ArgMatches) -> Result<()> {
        match matches.subcommand() {
            Some(("settings", m)) => match m.subcommand() {
                Some(("get", m)) => self.get.handler(m),
                Some(("set", m)) => self.set.handler(m),
                _ => unreachable!(),
            },
            _ => unreachable!(),
        }
    }
}

#[derive(Debug)]
struct GetCommand;

impl CliCommand for GetCommand {
    fn command(&self) -> Command {
        target_args(command(
            "get",
            "Show what each declared feature allows now, who set it, and the ceilings",
        ))
        .arg(
            Arg::new("feature")
                .value_name("FEATURE")
                .help("One feature: email, sms, whatsapp, voice, payments or models"),
        )
        .arg(
            Arg::new("json")
                .long("json")
                .action(ArgAction::SetTrue)
                .help("Output raw JSON instead of formatted terminal output"),
        )
    }

    fn handler(&self, matches: &ArgMatches) -> Result<()> {
        let feature = matches.get_one::<String>("feature").map(|f| f.trim());
        if let Some(feature) = feature {
            check_feature(feature)?;
        }
        let target = resolve_target(matches)?;
        let answer = get_settings(&target, feature)?;
        let mut stdout = StandardStream::stdout(ColorChoice::Always);
        if matches.get_flag("json") {
            writeln!(stdout, "{}", serde_json::to_string_pretty(&answer)?)?;
            return Ok(());
        }
        write!(stdout, "{}", render_settings(&target.environment, &answer))?;
        Ok(())
    }
}

#[derive(Debug)]
struct SetCommand;

impl CliCommand for SetCommand {
    fn command(&self) -> Command {
        target_args(command(
            "set",
            "Change one feature's settings (editors and admins)",
        ))
        .arg(
            Arg::new("feature")
                .value_name("FEATURE")
                .required(true)
                .help("email, sms, whatsapp, voice, payments or models"),
        )
        .arg(
            Arg::new("pairs")
                .value_name("KEY=VALUE")
                .num_args(0..)
                .help(
                    "Settings to change, e.g. dailyQuota=5000; key= returns a key to its default",
                ),
        )
        .arg(
            Arg::new("clear")
                .long("clear")
                .action(ArgAction::SetTrue)
                .conflicts_with("pairs")
                .help("Return every setting of the feature to its default"),
        )
        .arg(
            Arg::new("json")
                .long("json")
                .action(ArgAction::SetTrue)
                .help("Output raw JSON instead of formatted terminal output"),
        )
    }

    fn handler(&self, matches: &ArgMatches) -> Result<()> {
        let feature = matches
            .get_one::<String>("feature")
            .map(|f| f.trim().to_string())
            .unwrap_or_default();
        check_feature(&feature)?;
        let clear = matches.get_flag("clear");
        let pairs = matches
            .get_many::<String>("pairs")
            .map(|v| {
                v.map(|p| parse_pair(&feature, p))
                    .collect::<Result<Vec<_>>>()
            })
            .transpose()?
            .unwrap_or_default();
        if !clear && pairs.is_empty() {
            bail!(
                "Name what to change (e.g. `forklaunch gateway settings set {} {}=...`) or pass --clear",
                feature,
                feature_keys(&feature)[0].0
            );
        }
        let target = resolve_target(matches)?;

        let body = if clear {
            json!({ "clear": true })
        } else {
            let current = get_settings(&target, Some(&feature))?;
            let customer = current
                .get("settings")
                .and_then(|s| s.get(&feature))
                .and_then(|v| v.get("customer"))
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            let next = merge_pairs(&customer, &pairs);
            if next.is_empty() {
                json!({ "clear": true })
            } else {
                Value::Object(next)
            }
        };

        let url = settings_url(
            &get_platform_management_api_url(),
            &target.application_id,
            &target.environment,
            Some(&feature),
        );
        let response =
            http_client::put(&url, body).with_context(|| ERROR_FAILED_TO_SEND_REQUEST)?;
        let status = response.status();
        let text = response.text().unwrap_or_default();
        if !status.is_success() {
            return Err(request_error("set the gateway settings", status, &text));
        }
        let answer: Value =
            serde_json::from_str(&text).with_context(|| "Failed to parse the gateway settings")?;
        let mut stdout = StandardStream::stdout(ColorChoice::Always);
        if matches.get_flag("json") {
            writeln!(stdout, "{}", serde_json::to_string_pretty(&answer)?)?;
            return Ok(());
        }
        stdout.set_color(ColorSpec::new().set_fg(Some(Color::Green)).set_bold(true))?;
        write!(stdout, "  Saved")?;
        stdout.reset()?;
        writeln!(
            stdout,
            " {} settings for environment \"{}\"; they apply on the next call.\n",
            feature, target.environment
        )?;
        if let Some(view) = answer.get("settings").and_then(|s| s.get(&feature)) {
            write!(stdout, "{}", render_feature(&feature, view))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gateway_cmd() -> Command {
        GatewayCommand::new().command().version("0.0.0-test")
    }

    #[test]
    fn command_definition_is_valid() {
        gateway_cmd().debug_assert();
    }

    #[test]
    fn subcommands_parse() {
        let ok = |args: &[&str]| gateway_cmd().try_get_matches_from(args).is_ok();
        assert!(ok(&["gateway", "settings", "get", "-e", "production"]));
        assert!(ok(&[
            "gateway",
            "settings",
            "get",
            "email",
            "-e",
            "production",
            "--json"
        ]));
        assert!(ok(&[
            "gateway",
            "settings",
            "set",
            "email",
            "dailyQuota=5000",
            "perMinute=",
            "-e",
            "production",
        ]));
        assert!(ok(&[
            "gateway",
            "settings",
            "set",
            "email",
            "--clear",
            "-e",
            "production"
        ]));
        // An environment is required; --clear and pairs do not mix.
        assert!(!ok(&["gateway", "settings", "get"]));
        assert!(!ok(&[
            "gateway",
            "settings",
            "set",
            "email",
            "dailyQuota=1",
            "--clear",
            "-e",
            "production",
        ]));
        assert!(!ok(&["gateway"]));
    }

    #[test]
    fn pairs_are_read_for_their_feature() {
        assert_eq!(
            parse_pair("email", "dailyQuota=5,000").unwrap(),
            ("dailyQuota".to_string(), json!(5000))
        );
        assert_eq!(
            parse_pair("email", "perMinute=").unwrap(),
            ("perMinute".to_string(), Value::Null)
        );
        assert_eq!(
            parse_pair("models", "models=luna, terra,").unwrap().1,
            json!(["luna", "terra"])
        );
        assert_eq!(
            parse_pair("whatsapp", "enabled=off").unwrap().1,
            json!(false)
        );
        assert_eq!(
            parse_pair("payments", "applicationFee.percent=2.5")
                .unwrap()
                .1,
            json!(2.5)
        );
        assert!(
            parse_pair("email", "dailyQuota=lots")
                .unwrap_err()
                .to_string()
                .contains("whole number")
        );
        assert!(
            parse_pair("email", "colour=red")
                .unwrap_err()
                .to_string()
                .contains("you can set: dailyQuota, perMinute")
        );
        assert!(parse_pair("email", "dailyQuota").is_err());
        assert!(
            parse_pair("voice", "flows=x")
                .unwrap_err()
                .to_string()
                .contains(".forklaunch/voice")
        );
        assert!(
            parse_pair("sms", "originationIdentity=pool")
                .unwrap_err()
                .to_string()
                .contains("ForkLaunch support")
        );
        assert!(check_feature("fax").is_err());
        assert!(check_feature("models").is_ok());
    }

    #[test]
    fn set_changes_only_the_keys_named() {
        let current = json!({ "dailyQuota": 5000, "perMinute": 100 });
        let next = merge_pairs(
            current.as_object().unwrap(),
            &[
                ("perMinute".into(), Value::Null),
                ("dailyQuota".into(), json!(6000)),
            ],
        );
        assert_eq!(Value::Object(next), json!({ "dailyQuota": 6000 }));

        let fee = json!({ "applicationFee": { "percent": 2 }, "requestsPerMinute": 10 });
        let next = merge_pairs(
            fee.as_object().unwrap(),
            &[("applicationFee.amount".into(), json!(30))],
        );
        assert_eq!(
            Value::Object(next.clone()),
            json!({ "applicationFee": { "percent": 2, "amount": 30 }, "requestsPerMinute": 10 })
        );
        let next = merge_pairs(
            &next,
            &[
                ("applicationFee.amount".into(), Value::Null),
                ("applicationFee.percent".into(), Value::Null),
            ],
        );
        assert_eq!(Value::Object(next), json!({ "requestsPerMinute": 10 }));
    }

    #[test]
    fn urls_go_through_platform_management() {
        let base = "https://platform.example.com";
        assert_eq!(
            settings_url(base, "app-1", "prod east", None),
            "https://platform.example.com/applications/app-1/environments/prod%20east/gateway-settings"
        );
        assert_eq!(
            settings_url(base, "app-1", "production", Some("email")),
            "https://platform.example.com/applications/app-1/environments/production/gateway-settings/email"
        );
    }

    #[test]
    fn refusals_say_what_to_do() {
        let forbidden = request_error("x", StatusCode::FORBIDDEN, "Forbidden").to_string();
        assert!(forbidden.contains("editors and admins"));
        let ceiling = request_error(
            "x",
            StatusCode::BAD_REQUEST,
            "email.dailyQuota is 50000, above the ceiling of 10000",
        )
        .to_string();
        assert!(ceiling.contains("ceiling of 10000"));
        let undeclared = request_error(
            "x",
            StatusCode::CONFLICT,
            "The 'production' environment's release does not use models. Add it with `forklaunch infra add <component> models`, then deploy 'production'.",
        )
        .to_string();
        assert!(undeclared.contains("forklaunch infra add <component> models"));
        let unrouted =
            request_error("x", StatusCode::NOT_FOUND, "Cannot GET /applications/x").to_string();
        assert!(unrouted.contains("does not support gateway settings"));
        let other = request_error("get it", StatusCode::BAD_GATEWAY, "boom").to_string();
        assert!(other.contains("Failed to get it (502"));
    }

    #[test]
    fn settings_render_with_source_and_ceiling() {
        let answer = json!({
            "features": ["email", "models"],
            "settings": {
                "email": {
                    "effective": { "dailyQuota": 5000, "perMinute": 30 },
                    "customer": { "dailyQuota": 5000 },
                    "sources": { "dailyQuota": "customer", "perMinute": "default" },
                    "ceilings": { "dailyQuota": 10000, "perMinute": 600 }
                },
                "models": {
                    "effective": {
                        "models": ["luna", "terra"],
                        "monthlyTokenBudget": 50000000,
                        "requestsPerMinute": 20,
                        "withheldForHipaa": ["preview"]
                    },
                    "sources": { "models": "default", "monthlyTokenBudget": "operator", "requestsPerMinute": "default" },
                    "ceilings": { "monthlyTokenBudget": 20000000, "requestsPerMinute": 600 }
                }
            }
        });
        let text = render_settings("production", &answer);
        assert!(text.contains("environment \"production\""));
        assert!(text.contains("5000"));
        assert!(text.contains("set by you, up to 10000"));
        assert!(text.contains("set by ForkLaunch, up to 20000000"));
        assert!(text.contains("luna, terra"));
        assert!(text.contains("Withheld under HIPAA: preview"));
        assert!(!text.contains("  sms"));
        let empty = render_settings("staging", &json!({ "features": [], "settings": {} }));
        assert!(empty.contains("No gateway features"));
    }
}
