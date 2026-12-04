//! `forklaunch evidence keys create|list|revoke` and `forklaunch evidence plan`: an
//! organization's own Evidence Engine keys and plan.
//!
//! Say a clinic wants to use the Evidence Engine (medical literature search) from Microsoft
//! Copilot. Its admin runs `forklaunch evidence keys create "Copilot" --output copilot.key`,
//! pastes the key into Copilot, and later `forklaunch evidence plan` shows how many searches
//! the clinic has used this month. If the key leaks, `forklaunch evidence keys revoke <id>`
//! stops it within a minute.
//!
//! Everything acts on the organization of the signed-in account (`--account` picks one from
//! the keyring). Any member may list keys and read the plan; only organization admins may
//! create or revoke keys or start a checkout (the platform answers 403 otherwise). A new key is
//! returned once: the platform keeps only its SHA-256 hash.
//!
//! All through billing, JWT-authenticated:
//!
//!   GET    /evidence/keys            list (no key values)
//!   POST   /evidence/keys            create, body { label }; 201 { id, key, keyPrefix, label }
//!   DELETE /evidence/keys/:keyId     revoke
//!   GET    /evidence/account         plan, limits, active keys, this month's usage
//!   GET    /evidence/plans           catalogue
//!   POST   /evidence/checkout        body { tier }; 200 { url, sessionId }

use std::{
    io::Write,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use clap::{Arg, ArgAction, ArgMatches, Command};
use serde::Deserialize;
use serde_json::json;
use termcolor::{ColorChoice, ColorSpec, StandardStream, WriteColor};

use crate::{
    CliCommand,
    constants::get_billing_api_url,
    core::{
        command::command,
        http_client::{delete, get, post},
        interactive::confirm_destructive,
    },
};

const MCP_URL: &str = "https://evidence.forklaunch.com/mcp";
const SELF_SERVE_TIERS: [&str; 2] = ["developer", "team"];

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EvidenceKey {
    id: String,
    label: String,
    key_prefix: String,
    created_at: String,
    #[serde(default)]
    revoked_at: Option<String>,
    #[serde(default)]
    last_used_at: Option<String>,
}

#[derive(Debug, Deserialize)]
struct KeyList {
    keys: Vec<EvidenceKey>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreatedKey {
    id: String,
    key: String,
    key_prefix: String,
    label: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Limits {
    searches_per_month: i64,
    requests_per_minute: i64,
    max_keys: i64,
    passages: bool,
    verifies_per_month: i64,
}

#[derive(Debug, Deserialize)]
struct Usage {
    searches: i64,
    verifies: i64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Account {
    tier: String,
    label: String,
    status: String,
    limits: Limits,
    active_keys: i64,
    period: String,
    usage: Usage,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Plan {
    tier: String,
    label: String,
    #[serde(default)]
    monthly_price_cents: Option<i64>,
    #[serde(default)]
    self_serve: bool,
    limits: Limits,
}

#[derive(Debug, Deserialize)]
struct PlanList {
    plans: Vec<Plan>,
}

#[derive(Debug, Deserialize)]
struct Checkout {
    url: String,
}

fn url(path: &str) -> String {
    format!("{}/evidence{}", get_billing_api_url(), path)
}

/// Turn a non-success answer into an error that says what to do.
fn check(
    response: reqwest::blocking::Response,
    action: &str,
) -> Result<reqwest::blocking::Response> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    let body = response.text().unwrap_or_default();
    match status.as_u16() {
        403 => bail!(
            "Only organization admins can {action}. Ask an admin of this organization, or pick another account with --account."
        ),
        _ => bail!("Could not {action} ({status}): {}", body.trim()),
    }
}

fn amount(n: i64) -> String {
    if n < 0 {
        "unlimited".to_string()
    } else {
        n.to_string()
    }
}

fn date(iso: &Option<String>) -> String {
    iso.as_deref()
        .map(|s| s.chars().take(10).collect())
        .unwrap_or_else(|| "never".to_string())
}

/// Write `contents` to a new file readable by its owner only (0600). Refuses to replace an
/// existing file, so a key is never written over something else.
fn write_new_private_file(path: &Path, contents: &str) -> Result<()> {
    use std::fs::OpenOptions;
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            anyhow::anyhow!(
                "{} already exists. Choose a new file name; the key is only shown once, so nothing was created.",
                path.display()
            )
        } else {
            anyhow::anyhow!("Could not create {}: {e}", path.display())
        }
    })?;
    file.write_all(contents.as_bytes())?;
    Ok(())
}

/// Fail before the key is minted if --output cannot be written, so a key is never created and
/// then lost.
fn check_output_path(path: &Path) -> Result<()> {
    if path.exists() {
        bail!(
            "{} already exists. Choose a new file name; nothing was created.",
            path.display()
        );
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    if !parent.is_dir() {
        bail!(
            "{} is not a directory; nothing was created.",
            parent.display()
        );
    }
    Ok(())
}

// ── evidence ─────────────────────────────────────────────────────────────────

#[derive(Debug)]
pub(crate) struct EvidenceCommand {
    keys: KeysCommand,
    plan: PlanCommand,
}

impl EvidenceCommand {
    pub(crate) fn new() -> Self {
        Self {
            keys: KeysCommand,
            plan: PlanCommand,
        }
    }
}

impl CliCommand for EvidenceCommand {
    fn command(&self) -> Command {
        command(
            "evidence",
            "Manage your organization's Evidence Engine keys and plan",
        )
        .long_about(
            "The Evidence Engine searches medical evidence (PubMed, ClinicalTrials.gov, FDA labels, \
             US guidelines) from Microsoft Copilot, Claude, or your own app, as an MCP server at \
             https://evidence.forklaunch.com/mcp. Each tool or app gets its own key.\n\n\
             Acts on the organization of the signed-in account (use --account to pick one). Any \
             member can list keys and see the plan; only organization admins can create or \
             revoke keys or upgrade.",
        )
        .subcommand_required(true)
        .subcommand(self.keys.command())
        .subcommand(self.plan.command())
    }

    fn handler(&self, matches: &ArgMatches) -> Result<()> {
        match matches.subcommand() {
            Some(("keys", m)) => self.keys.handler(m),
            Some(("plan", m)) => self.plan.handler(m),
            _ => unreachable!(),
        }
    }
}

// ── evidence keys ────────────────────────────────────────────────────────────

#[derive(Debug)]
struct KeysCommand;

impl CliCommand for KeysCommand {
    fn command(&self) -> Command {
        command("keys", "Create, list, or revoke Evidence Engine keys")
            .subcommand_required(true)
            .subcommand(
                command("list", "List your organization's keys (key values are never shown again)")
                    .arg(json_arg()),
            )
            .subcommand(
                command("create", "Create a key (organization admins); it is shown once")
                    .arg(
                        Arg::new("label")
                            .required(true)
                            .value_name("LABEL")
                            .help("What will use the key, for example \"Microsoft Copilot\""),
                    )
                    .arg(
                        Arg::new("output")
                            .long("output")
                            .short('o')
                            .value_name("FILE")
                            .value_parser(clap::value_parser!(PathBuf))
                            .help(
                                "Write the key to a new file readable only by you (0600) instead of printing it",
                            ),
                    )
                    .arg(json_arg()),
            )
            .subcommand(
                command("revoke", "Revoke a key (organization admins); it stops working within a minute")
                    .arg(
                        Arg::new("key_id")
                            .required(true)
                            .value_name("KEY_ID")
                            .help("The key's id, from `forklaunch evidence keys list`"),
                    )
                    .arg(
                        Arg::new("yes")
                            .long("yes")
                            .short('y')
                            .action(ArgAction::SetTrue)
                            .help("Revoke without asking"),
                    ),
            )
    }

    fn handler(&self, matches: &ArgMatches) -> Result<()> {
        match matches.subcommand() {
            Some(("list", m)) => list_keys(m.get_flag("json")),
            Some(("create", m)) => create_key(
                m.get_one::<String>("label").expect("required"),
                m.get_one::<PathBuf>("output").map(PathBuf::as_path),
                m.get_flag("json"),
            ),
            Some(("revoke", m)) => revoke_key(
                m.get_one::<String>("key_id").expect("required"),
                m.get_flag("yes"),
            ),
            _ => unreachable!(),
        }
    }
}

fn json_arg() -> Arg {
    Arg::new("json")
        .long("json")
        .action(ArgAction::SetTrue)
        .help("Print raw JSON")
}

fn list_keys(json_output: bool) -> Result<()> {
    let response = check(
        get(&url("/keys")).context("Failed to reach the billing API")?,
        "list Evidence keys",
    )?;
    if json_output {
        let value: serde_json::Value = response.json()?;
        println!("{}", serde_json::to_string_pretty(&value)?);
        return Ok(());
    }
    let list: KeyList = response
        .json()
        .context("Unexpected response listing keys")?;
    let mut stdout = StandardStream::stdout(ColorChoice::Auto);
    if list.keys.is_empty() {
        writeln!(
            stdout,
            "No Evidence keys yet. Create one with `forklaunch evidence keys create <label>`."
        )?;
        return Ok(());
    }
    stdout.set_color(ColorSpec::new().set_bold(true))?;
    writeln!(
        stdout,
        "{:<36}  {:<28}  {:<12}  {:<10}  {:<10}  {}",
        "ID", "LABEL", "KEY", "CREATED", "LAST USED", "STATUS"
    )?;
    stdout.reset()?;
    for k in &list.keys {
        let status = match &k.revoked_at {
            Some(_) => format!("revoked {}", date(&k.revoked_at)),
            None => "active".to_string(),
        };
        let label: String = k.label.chars().take(28).collect();
        writeln!(
            stdout,
            "{:<36}  {:<28}  {:<12}  {:<10}  {:<10}  {}",
            k.id,
            label,
            format!("{}…", k.key_prefix),
            date(&Some(k.created_at.clone())),
            date(&k.last_used_at),
            status
        )?;
    }
    Ok(())
}

fn create_key(label: &str, output: Option<&Path>, json_output: bool) -> Result<()> {
    if label.trim().is_empty() {
        bail!("Give the key a label, for example \"Microsoft Copilot\"");
    }
    if let Some(path) = output {
        check_output_path(path)?;
    }
    let response = check(
        post(&url("/keys"), json!({ "label": label.trim() }))
            .context("Failed to reach the billing API")?,
        "create an Evidence key",
    )?;
    let created: CreatedKey = response
        .json()
        .context("Unexpected response creating a key")?;

    let mut stdout = StandardStream::stdout(ColorChoice::Auto);
    let mut stderr = StandardStream::stderr(ColorChoice::Auto);

    if let Some(path) = output {
        write_new_private_file(path, &created.key).with_context(|| {
            format!(
                "The key {} ({}…) was created but could not be saved. Revoke it with `forklaunch evidence keys revoke {}` and try again.",
                created.id, created.key_prefix, created.id
            )
        })?;
        if json_output {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "id": created.id,
                    "label": created.label,
                    "keyPrefix": created.key_prefix,
                    "output": path.display().to_string(),
                }))?
            );
        } else {
            writeln!(
                stdout,
                "Created \"{}\" ({}, {}…). Saved to {} (readable only by you).",
                created.label,
                created.id,
                created.key_prefix,
                path.display()
            )?;
            writeln!(
                stdout,
                "Connect it as an MCP server at {MCP_URL} with the header Authorization: Bearer <key>."
            )?;
        }
        return Ok(());
    }

    if json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "id": created.id,
                "label": created.label,
                "keyPrefix": created.key_prefix,
                "key": created.key,
            }))?
        );
    } else {
        writeln!(
            stdout,
            "Created \"{}\" ({}).\n\n{}\n",
            created.label, created.id, created.key
        )?;
        writeln!(
            stdout,
            "Connect it as an MCP server at {MCP_URL} with the header Authorization: Bearer <key>."
        )?;
    }
    // The warning goes to stderr so `--json` output stays parseable.
    stderr.set_color(
        ColorSpec::new()
            .set_fg(Some(termcolor::Color::Yellow))
            .set_bold(true),
    )?;
    writeln!(
        stderr,
        "Copy this key now. It is shown only once; if it is lost, revoke it and create a new one. Use --output <file> to save it without printing it."
    )?;
    stderr.reset()?;
    Ok(())
}

fn revoke_key(key_id: &str, yes: bool) -> Result<()> {
    if !confirm_destructive(
        &format!("Revoke Evidence key {key_id}? Anything using it stops working within a minute."),
        yes,
        "--yes",
    )? {
        println!("Not revoked.");
        return Ok(());
    }
    let response = delete(&url(&format!("/keys/{}", urlencoding::encode(key_id))))
        .context("Failed to reach the billing API")?;
    if response.status().as_u16() == 404 {
        bail!("No key {key_id} in this organization. See `forklaunch evidence keys list`.");
    }
    check(response, "revoke an Evidence key")?;
    println!("Revoked {key_id}. It stops working within a minute.");
    Ok(())
}

// ── evidence plan ────────────────────────────────────────────────────────────

#[derive(Debug)]
struct PlanCommand;

impl CliCommand for PlanCommand {
    fn command(&self) -> Command {
        command(
            "plan",
            "Show your Evidence plan and this month's usage, or start an upgrade",
        )
        .arg(
            Arg::new("upgrade")
                .long("upgrade")
                .value_name("TIER")
                .value_parser(SELF_SERVE_TIERS)
                .help("Open a Stripe checkout for this plan (organization admins)"),
        )
        .arg(json_arg())
    }

    fn handler(&self, matches: &ArgMatches) -> Result<()> {
        if let Some(tier) = matches.get_one::<String>("upgrade") {
            return start_checkout(tier, matches.get_flag("json"));
        }
        show_plan(matches.get_flag("json"))
    }
}

fn show_plan(json_output: bool) -> Result<()> {
    let account_response = check(
        get(&url("/account")).context("Failed to reach the billing API")?,
        "read the Evidence plan",
    )?;
    let plans_response = check(
        get(&url("/plans")).context("Failed to reach the billing API")?,
        "read the Evidence plans",
    )?;
    if json_output {
        let account: serde_json::Value = account_response.json()?;
        let plans: serde_json::Value = plans_response.json()?;
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({ "account": account, "plans": plans["plans"] }))?
        );
        return Ok(());
    }
    let account: Account = account_response
        .json()
        .context("Unexpected response reading the plan")?;
    let plans: PlanList = plans_response
        .json()
        .context("Unexpected response reading plans")?;

    let mut stdout = StandardStream::stdout(ColorChoice::Auto);
    stdout.set_color(ColorSpec::new().set_bold(true))?;
    write!(stdout, "{}", account.label)?;
    stdout.reset()?;
    if account.status != "none" && account.status != "active" && account.status != "manual" {
        write!(stdout, " ({})", account.status)?;
    }
    writeln!(stdout)?;
    let l = &account.limits;
    writeln!(
        stdout,
        "  Searches ({}):      {} of {}",
        account.period,
        account.usage.searches,
        amount(l.searches_per_month)
    )?;
    writeln!(
        stdout,
        "  Claim checks:            {} of {}",
        account.usage.verifies,
        amount(l.verifies_per_month)
    )?;
    writeln!(
        stdout,
        "  Keys:                    {} of {}",
        account.active_keys,
        amount(l.max_keys)
    )?;
    writeln!(
        stdout,
        "  Requests per minute:     {}",
        amount(l.requests_per_minute)
    )?;
    writeln!(
        stdout,
        "  Full-text passages:      {}",
        if l.passages { "yes" } else { "no" }
    )?;

    let upgrades: Vec<&Plan> = plans
        .plans
        .iter()
        .filter(|p| p.self_serve && p.tier != account.tier)
        .collect();
    if !upgrades.is_empty() {
        writeln!(stdout, "\nOther plans:")?;
        for p in upgrades {
            let price = p
                .monthly_price_cents
                .map(|c| format!("${}/month", c / 100))
                .unwrap_or_else(|| "contact us".to_string());
            writeln!(
                stdout,
                "  {:<20} {:<12} {} searches, {} keys   forklaunch evidence plan --upgrade {}",
                p.label,
                price,
                amount(p.limits.searches_per_month),
                amount(p.limits.max_keys),
                p.tier
            )?;
        }
    }
    Ok(())
}

fn start_checkout(tier: &str, json_output: bool) -> Result<()> {
    let response = check(
        post(&url("/checkout"), json!({ "tier": tier }))
            .context("Failed to reach the billing API")?,
        "start an Evidence checkout",
    )?;
    let checkout: Checkout = response.json().context("Unexpected checkout response")?;
    if json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({ "url": checkout.url }))?
        );
    } else {
        println!(
            "Finish the upgrade in your browser:\n\n  {}\n\nYour plan changes within a minute of paying.",
            checkout.url
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn evidence_cmd() -> Command {
        EvidenceCommand::new().command().version("0.0.0-test")
    }

    #[test]
    fn command_definition_is_valid() {
        evidence_cmd().debug_assert();
    }

    #[test]
    fn subcommands_parse() {
        assert!(evidence_cmd().try_get_matches_from(["evidence"]).is_err());
        assert!(
            evidence_cmd()
                .try_get_matches_from(["evidence", "keys"])
                .is_err()
        );
        assert!(
            evidence_cmd()
                .try_get_matches_from(["evidence", "keys", "list"])
                .is_ok()
        );
        assert!(
            evidence_cmd()
                .try_get_matches_from(["evidence", "keys", "create", "Copilot", "-o", "k.txt"])
                .is_ok()
        );
        assert!(
            evidence_cmd()
                .try_get_matches_from(["evidence", "keys", "create"])
                .is_err()
        );
        assert!(
            evidence_cmd()
                .try_get_matches_from(["evidence", "keys", "revoke", "id-1", "--yes"])
                .is_ok()
        );
        assert!(
            evidence_cmd()
                .try_get_matches_from(["evidence", "plan"])
                .is_ok()
        );
        assert!(
            evidence_cmd()
                .try_get_matches_from(["evidence", "plan", "--upgrade", "team"])
                .is_ok()
        );
        // Free and Enterprise cannot be bought through checkout.
        assert!(
            evidence_cmd()
                .try_get_matches_from(["evidence", "plan", "--upgrade", "enterprise"])
                .is_err()
        );
    }

    #[test]
    fn output_file_is_owner_only_and_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("copilot.key");
        check_output_path(&path).unwrap();
        write_new_private_file(&path, "ev_test").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "ev_test");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        assert!(check_output_path(&path).is_err());
        assert!(write_new_private_file(&path, "ev_other").is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "ev_test");
    }

    #[test]
    fn output_in_missing_directory_is_refused_before_creating() {
        let dir = tempfile::tempdir().unwrap();
        assert!(check_output_path(&dir.path().join("nope/copilot.key")).is_err());
    }

    #[test]
    fn parses_platform_responses() {
        let account: Account = serde_json::from_value(json!({
            "organizationId": "org-1",
            "tier": "free",
            "label": "Evidence Free",
            "status": "none",
            "limits": {
                "searchesPerMonth": 300, "requestsPerMinute": 20, "maxKeys": 2,
                "passages": false, "verifiesPerMonth": 20, "overage": false
            },
            "activeKeys": 1,
            "period": "2026-12",
            "usage": { "searches": 4, "verifies": 0, "passages": 0 }
        }))
        .unwrap();
        assert_eq!(account.limits.max_keys, 2);
        let list: KeyList = serde_json::from_value(json!({
            "keys": [{ "id": "k", "label": "Copilot", "keyPrefix": "ev_abcdefg",
                       "createdAt": "2026-12-04T10:00:00.000Z" }]
        }))
        .unwrap();
        assert_eq!(date(&list.keys[0].last_used_at), "never");
        assert_eq!(date(&Some(list.keys[0].created_at.clone())), "2026-12-04");
        assert_eq!(amount(-1), "unlimited");
    }
}
