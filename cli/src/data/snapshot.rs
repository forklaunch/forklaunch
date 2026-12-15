//! `forklaunch data db snapshot create | list | info`: database snapshots.
//!
//! The platform decides what a snapshot is (platform-management
//! db-snapshot.service.ts): a dedicated RDS instance gets an RDS snapshot; a
//! database on a shared pool gets a dump of only this application's own
//! databases. Snapshots are kept 30 days. Asking for one needs an
//! organization admin role; at most 5 per database a day.

use std::{thread, time::Duration};

use anyhow::{Context, Result, bail};
use clap::{Arg, ArgAction, ArgMatches, Command};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    CliCommand,
    constants::get_platform_management_api_url,
    core::{
        command::command,
        http_client::{get, post},
        validate::{require_integration, require_manifest},
    },
};

const POLL_INTERVAL: Duration = Duration::from_secs(5);
/// How long `--wait` follows a snapshot before handing back (it keeps going).
const WAIT_LIMIT: Duration = Duration::from_secs(6 * 60 * 60);

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Snapshot {
    pub id: String,
    pub resource_name: String,
    pub environment: String,
    pub region: String,
    pub kind: String,
    pub status: String,
    #[serde(default)]
    pub components: Vec<String>,
    pub size_bytes: Option<f64>,
    pub reason: Option<String>,
    pub error_message: Option<String>,
    pub created_at: String,
    pub completed_at: Option<String>,
    pub expires_at: String,
}

#[derive(Debug, Deserialize)]
struct SnapshotList {
    snapshots: Vec<Snapshot>,
}

#[derive(Debug, Deserialize)]
struct ErrorBody {
    message: Option<String>,
}

pub(crate) fn is_terminal(status: &str) -> bool {
    matches!(status, "available" | "failed" | "expired")
}

pub(crate) fn status_label(status: &str) -> &str {
    match status {
        "requested" => "queued",
        "running" => "taking snapshot",
        other => other,
    }
}

pub(crate) fn kind_label(kind: &str) -> &'static str {
    if kind == "rds" {
        "RDS snapshot"
    } else {
        "dump of this app's databases (shared database)"
    }
}

pub(crate) fn format_size(bytes: Option<f64>) -> String {
    let Some(bytes) = bytes else {
        return "-".to_string();
    };
    if bytes < 1024.0 {
        return format!("{} B", bytes as u64);
    }
    let units = ["KB", "MB", "GB", "TB"];
    let mut value = bytes / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit < units.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if value >= 10.0 {
        format!("{:.0} {}", value, units[unit])
    } else {
        format!("{:.1} {}", value, units[unit])
    }
}

fn app_args(cmd: Command) -> Command {
    cmd.arg(
        Arg::new("application-id")
            .long("application-id")
            .help("Platform application id (default: from .forklaunch/manifest.toml)"),
    )
    .arg(
        Arg::new("base_path")
            .long("path")
            .short('p')
            .help("Path to application root (optional)"),
    )
    .arg(
        Arg::new("json")
            .long("json")
            .action(ArgAction::SetTrue)
            .help("Print the platform's JSON answer"),
    )
}

fn resource_arg() -> Arg {
    Arg::new("resource")
        .long("resource")
        .required(true)
        .help("The provisioned Postgres resource id")
}

fn application_id_from(matches: &ArgMatches) -> Result<String> {
    match matches.get_one::<String>("application-id") {
        Some(id) => Ok(id.clone()),
        None => {
            let (_root, manifest) = require_manifest(matches)?;
            require_integration(&manifest)
        }
    }
}

fn snapshots_url(app: &str, resource: &str) -> String {
    format!(
        "{}/applications/{}/resources/{}/snapshots",
        get_platform_management_api_url(),
        urlencoding::encode(app),
        urlencoding::encode(resource)
    )
}

fn snapshot_url(app: &str, id: &str) -> String {
    format!(
        "{}/applications/{}/snapshots/{}",
        get_platform_management_api_url(),
        urlencoding::encode(app),
        urlencoding::encode(id)
    )
}

fn read_response(response: reqwest::blocking::Response) -> Result<Value> {
    let status = response.status();
    let text = response.text().unwrap_or_default();
    if !status.is_success() {
        let message = serde_json::from_str::<ErrorBody>(&text)
            .ok()
            .and_then(|b| b.message)
            .unwrap_or(text);
        match status.as_u16() {
            401 => bail!("Not signed in, or the session expired. Run `forklaunch login`."),
            403 => bail!("This action needs an organization admin role: {message}"),
            404 => bail!("Not found: {message}"),
            429 => bail!("{message}"),
            _ => bail!("Request failed ({status}): {message}"),
        }
    }
    serde_json::from_str(&text).with_context(|| "Failed to parse the platform's answer")
}

fn fetch_snapshot(app: &str, id: &str) -> Result<(Value, Snapshot)> {
    let value = read_response(
        get(&snapshot_url(app, id)).with_context(|| "Failed to reach the platform")?,
    )?;
    let snapshot: Snapshot =
        serde_json::from_value(value.clone()).with_context(|| "Unexpected snapshot answer")?;
    Ok((value, snapshot))
}

pub(crate) fn describe(snapshot: &Snapshot) -> String {
    let mut lines = vec![
        format!("Snapshot   {}", snapshot.id),
        format!(
            "Database   {} ({} / {})",
            snapshot.resource_name, snapshot.environment, snapshot.region
        ),
        format!("Kind       {}", kind_label(&snapshot.kind)),
        format!("Status     {}", status_label(&snapshot.status)),
        format!("Size       {}", format_size(snapshot.size_bytes)),
        format!("Taken      {}", snapshot.created_at),
        format!("Expires    {}", snapshot.expires_at),
    ];
    if !snapshot.components.is_empty() {
        lines.push(format!("Components {}", snapshot.components.join(", ")));
    }
    if let Some(reason) = snapshot.reason.as_deref().filter(|r| !r.is_empty()) {
        lines.push(format!("Reason     {reason}"));
    }
    if let Some(error) = snapshot.error_message.as_deref() {
        lines.push(format!("Error      {error}"));
    }
    lines.join("\n")
}

#[derive(Debug)]
pub(super) struct SnapshotCommand {
    create: CreateCommand,
    list: ListCommand,
    info: InfoCommand,
}

impl SnapshotCommand {
    pub(super) fn new() -> Self {
        Self {
            create: CreateCommand,
            list: ListCommand,
            info: InfoCommand,
        }
    }
}

impl CliCommand for SnapshotCommand {
    fn command(&self) -> Command {
        command(
            "snapshot",
            "Take and list snapshots of a Postgres database (kept 30 days)",
        )
        .subcommand_required(true)
        .subcommand(self.create.command())
        .subcommand(self.list.command())
        .subcommand(self.info.command())
        .subcommand(RestoreCommand.command())
    }

    fn handler(&self, matches: &ArgMatches) -> Result<()> {
        match matches.subcommand() {
            Some(("create", m)) => self.create.handler(m),
            Some(("list", m)) => self.list.handler(m),
            Some(("restore", m)) => RestoreCommand.handler(m),
            Some(("info", m)) => self.info.handler(m),
            _ => unreachable!(),
        }
    }
}

#[derive(Debug)]
struct CreateCommand;
impl CliCommand for CreateCommand {
    fn command(&self) -> Command {
        app_args(
            command(
                "create",
                "Take a snapshot now (an RDS snapshot, or a dump of only this app's databases on a shared database)",
            )
            .arg(resource_arg())
            .arg(
                Arg::new("reason")
                    .long("reason")
                    .help("Why, kept with the snapshot and in the audit log"),
            )
            .arg(
                Arg::new("wait")
                    .long("wait")
                    .action(ArgAction::SetTrue)
                    .help("Wait until the snapshot is available (or failed)"),
            ),
        )
    }

    fn handler(&self, matches: &ArgMatches) -> Result<()> {
        let app = application_id_from(matches)?;
        let resource = matches
            .get_one::<String>("resource")
            .context("--resource is required")?;
        let as_json = matches.get_flag("json");
        let body = match matches.get_one::<String>("reason") {
            Some(reason) => json!({ "reason": reason }),
            None => json!({}),
        };
        let value = read_response(
            post(&snapshots_url(&app, resource), body)
                .with_context(|| "Failed to reach the platform")?,
        )?;
        let mut snapshot: Snapshot =
            serde_json::from_value(value.clone()).with_context(|| "Unexpected snapshot answer")?;

        if !matches.get_flag("wait") {
            if as_json {
                println!("{}", serde_json::to_string_pretty(&value)?);
            } else {
                println!("{}", describe(&snapshot));
                println!(
                    "\nFollow it with: forklaunch data db snapshot info {} --application-id {}",
                    snapshot.id, app
                );
            }
            return Ok(());
        }

        if !as_json {
            eprintln!(
                "Taking a {} of {} ...",
                kind_label(&snapshot.kind),
                snapshot.resource_name
            );
        }
        let started = std::time::Instant::now();
        let mut last = snapshot.status.clone();
        let mut last_value = value;
        while !is_terminal(&snapshot.status) {
            if started.elapsed() > WAIT_LIMIT {
                bail!(
                    "Still {} after {} hours; it keeps going. Check with `forklaunch data db snapshot info {}`.",
                    status_label(&snapshot.status),
                    WAIT_LIMIT.as_secs() / 3600,
                    snapshot.id
                );
            }
            thread::sleep(POLL_INTERVAL);
            let (value, next) = fetch_snapshot(&app, &snapshot.id)?;
            if next.status != last && !as_json {
                eprintln!("  {}", status_label(&next.status));
                last = next.status.clone();
            }
            snapshot = next;
            last_value = value;
        }
        if as_json {
            println!("{}", serde_json::to_string_pretty(&last_value)?);
        } else {
            println!("{}", describe(&snapshot));
        }
        if snapshot.status == "failed" {
            bail!("The snapshot failed");
        }
        Ok(())
    }
}

#[derive(Debug)]
struct ListCommand;
impl CliCommand for ListCommand {
    fn command(&self) -> Command {
        app_args(command("list", "List a database's snapshots, newest first").arg(resource_arg()))
    }

    fn handler(&self, matches: &ArgMatches) -> Result<()> {
        let app = application_id_from(matches)?;
        let resource = matches
            .get_one::<String>("resource")
            .context("--resource is required")?;
        let value = read_response(
            get(&snapshots_url(&app, resource)).with_context(|| "Failed to reach the platform")?,
        )?;
        if matches.get_flag("json") {
            println!("{}", serde_json::to_string_pretty(&value)?);
            return Ok(());
        }
        let list: SnapshotList =
            serde_json::from_value(value).with_context(|| "Unexpected snapshot list")?;
        if list.snapshots.is_empty() {
            println!("No snapshots of this database yet.");
            return Ok(());
        }
        println!(
            "{:<38} {:<17} {:<6} {:>9}  {:<26} {}",
            "ID", "STATUS", "KIND", "SIZE", "TAKEN", "EXPIRES"
        );
        for s in &list.snapshots {
            println!(
                "{:<38} {:<17} {:<6} {:>9}  {:<26} {}",
                s.id,
                status_label(&s.status),
                if s.kind == "rds" { "rds" } else { "dump" },
                format_size(s.size_bytes),
                s.created_at,
                if s.status == "expired" {
                    "-".to_string()
                } else {
                    s.expires_at.clone()
                }
            );
        }
        Ok(())
    }
}

#[derive(Debug)]
struct InfoCommand;
impl CliCommand for InfoCommand {
    fn command(&self) -> Command {
        app_args(
            command("info", "Show one snapshot")
                .arg(Arg::new("id").required(true).help("Snapshot id")),
        )
    }

    fn handler(&self, matches: &ArgMatches) -> Result<()> {
        let app = application_id_from(matches)?;
        let id = matches.get_one::<String>("id").context("id is required")?;
        let (value, snapshot) = fetch_snapshot(&app, id)?;
        if matches.get_flag("json") {
            println!("{}", serde_json::to_string_pretty(&value)?);
        } else {
            println!("{}", describe(&snapshot));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(status: &str, kind: &str) -> Snapshot {
        Snapshot {
            id: "s1".into(),
            resource_name: "studio-db".into(),
            environment: "production".into(),
            region: "us-west-2".into(),
            kind: kind.into(),
            status: status.into(),
            components: vec!["studio".into()],
            size_bytes: Some(5.0 * 1024.0 * 1024.0),
            reason: Some("before cleanup".into()),
            error_message: None,
            created_at: "2026-12-03T00:00:00.000Z".into(),
            completed_at: None,
            expires_at: "2027-01-02T00:00:00.000Z".into(),
        }
    }

    #[test]
    fn waits_until_available_failed_or_expired() {
        assert!(!is_terminal("requested"));
        assert!(!is_terminal("running"));
        assert!(is_terminal("available"));
        assert!(is_terminal("failed"));
        assert!(is_terminal("expired"));
    }

    #[test]
    fn sizes_read_plainly() {
        assert_eq!(format_size(None), "-");
        assert_eq!(format_size(Some(512.0)), "512 B");
        assert_eq!(format_size(Some(5.0 * 1024.0 * 1024.0)), "5.0 MB");
        assert_eq!(format_size(Some(20.0 * 1024f64.powi(3))), "20 GB");
    }

    #[test]
    fn a_shared_database_dump_says_it_is_only_this_app() {
        assert!(kind_label("logical").contains("this app"));
        assert_eq!(kind_label("rds"), "RDS snapshot");
    }

    #[test]
    fn describe_names_the_database_kind_and_reason() {
        let text = describe(&sample("available", "logical"));
        assert!(text.contains("studio-db (production / us-west-2)"));
        assert!(text.contains("5.0 MB"));
        assert!(text.contains("before cleanup"));
        assert!(text.contains("Components studio"));
    }

    #[test]
    fn parses_the_platform_answer() {
        let value = json!({
            "id": "s1", "applicationId": "a", "environment": "production",
            "region": "us-west-2", "resourceId": "r", "resourceName": "db",
            "kind": "rds", "status": "running", "components": [],
            "sizeBytes": null, "requestedBy": "u", "reason": null,
            "errorMessage": null, "createdAt": "x", "startedAt": "x",
            "completedAt": null, "expiresAt": "y", "expiredAt": null
        });
        let snapshot: Snapshot = serde_json::from_value(value).unwrap();
        assert_eq!(status_label(&snapshot.status), "taking snapshot");
        assert_eq!(snapshot.size_bytes, None);
    }
}

#[derive(Debug)]
pub(super) struct RestoreCommand;

impl CliCommand for RestoreCommand {
    fn command(&self) -> Command {
        app_args(
            command("restore", "Restore a dedicated Postgres instance into a private copy")
        .long_about("Restore the ENTIRE dedicated RDS instance, including every service database on it. The current database and application connections stay unchanged. A second organization admin must approve within 30 minutes. AWS bills for the copy until removed. Contact support for cutover or cleanup.")
        .arg(resource_arg())
        .arg(
                Arg::new("window").long("window").action(ArgAction::SetTrue).help("Show the available UTC backup window"))
        .arg(
                Arg::new("time").long("time").value_name("UTC").help("Request point-in-time recovery, e.g. 2026-12-12T10:00:00Z"))
        .arg(
                Arg::new("snapshot").long("snapshot").visible_alias("snapshot-id").value_name("ID").help("Request restore of an available RDS snapshot"))
        .arg(
                Arg::new("inspect").long("inspect").value_name("REQUEST_ID").help("Review the instance and recovery point before approving"))
        .arg(
                Arg::new("approve").long("approve").value_name("REQUEST_ID").requires("confirm").help("Approve a different admin's request and provision a billed copy"))
        .arg(
                Arg::new("confirm").long("confirm-instance-copy").requires("approve").conflicts_with_all(["window","time","snapshot","inspect","status"]).action(ArgAction::SetTrue).help("Confirm the cost and full-instance scope"))
        .arg(
                Arg::new("status").long("status").value_name("REQUEST_ID").help("Check the copy and show its private endpoint when available"))
        .group(
                clap::ArgGroup::new("operation").args(["window","time","snapshot","inspect","approve","status"]).required(true)))
    }
    fn handler(&self, m: &ArgMatches) -> Result<()> {
        let app = application_id_from(m)?;
        let resource = m
            .get_one::<String>("resource")
            .context("missing --resource")?;
        let url = format!(
            "{}/applications/{}/resources/{}/restore",
            get_platform_management_api_url(),
            urlencoding::encode(&app),
            urlencoding::encode(resource)
        );
        let body = restore_body(m)?;
        let response = post(&url, body)
            .context("Cannot reach restore service. Check status before retrying an approval.")?;
        let result = read_response(response)?;
        if m.get_flag("json") {
            println!("{}", serde_json::to_string_pretty(&result)?);
            return Ok(());
        }
        for key in [
            "status",
            "environment",
            "region",
            "source",
            "target",
            "earliest",
            "latest",
            "snapshotId",
            "time",
            "requestId",
            "approveBy",
            "endpoint",
        ] {
            if let Some(value) = result[key].as_str() {
                println!("{key:12} {value}");
            }
        }
        if let Some(id) = result["requestId"].as_str() {
            let base =
                format!("forklaunch data db restore --application-id {app} --resource {resource}");
            match result["status"].as_str() {
                Some("approval-required" | "request") => {
                    println!(
                        "A second organization admin must review and approve the full instance copy. AWS charges apply until cleanup."
                    );
                    println!("  {base} --inspect {id}");
                    println!("  {base} --approve {id} --confirm-instance-copy");
                }
                Some("available") => println!(
                    "Private copy ready. Application connections are unchanged. Contact support for cutover or cleanup."
                ),
                _ => println!("Check again with {base} --status {id}"),
            }
        }
        Ok(())
    }
}

fn restore_body(m: &ArgMatches) -> Result<Value> {
    if m.get_flag("window") {
        return Ok(json!({"action":"window"}));
    }
    if let Some(time) = m.get_one::<String>("time") {
        return Ok(json!({"action":"request","time":time}));
    }
    if let Some(id) = m.get_one::<String>("snapshot") {
        return Ok(json!({"action":"request","snapshotId":id}));
    }
    for action in ["inspect", "approve", "status"] {
        if let Some(id) = m.get_one::<String>(action) {
            return Ok(json!({"action":action,"requestId":id}));
        }
    }
    bail!("Choose one restore operation")
}

#[cfg(test)]
mod restore_tests {
    use super::*;
    fn parse(args: &[&str]) -> Result<Value> {
        let m = RestoreCommand.command().version("1").try_get_matches_from(
            ["restore", "--resource", "db"]
                .into_iter()
                .chain(args.iter().copied()),
        )?;
        restore_body(&m)
    }
    #[test]
    fn approval_requires_explicit_confirmation_and_cannot_change_source() {
        assert!(parse(&["--approve", "id"]).is_err());
        assert!(
            parse(&[
                "--approve",
                "id",
                "--confirm-instance-copy",
                "--time",
                "other"
            ])
            .is_err()
        );
        assert!(parse(&["--window", "--confirm-instance-copy"]).is_err());
        assert_eq!(
            parse(&["--approve", "id", "--confirm-instance-copy"]).unwrap(),
            json!({"action":"approve","requestId":"id"})
        );
    }
    #[test]
    fn distinguishes_time_snapshot_and_read_only_operations() {
        assert!(parse(&[]).is_err());
        assert!(parse(&["--snapshot", "s", "--time", "t"]).is_err());
        assert_eq!(
            parse(&["--time", "t"]).unwrap(),
            json!({"action":"request","time":"t"})
        );
        assert_eq!(
            parse(&["--snapshot", "s"]).unwrap(),
            json!({"action":"request","snapshotId":"s"})
        );
        assert_eq!(parse(&["--window"]).unwrap(), json!({"action":"window"}));
        for action in ["inspect", "status"] {
            assert_eq!(
                parse(&[&format!("--{action}"), "r"]).unwrap(),
                json!({"action":action,"requestId":"r"})
            );
        }
    }
}
