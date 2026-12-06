//! Copy an environment's configuration from one region to another.
//!
//! Moving an environment to a new region used to take `config pull` from the
//! old region, a hand edit of AWS_REGION, `config push` to the new one, and
//! then a deploy gate that named the variables the round trip had lost: every
//! secret (a pull masks them) and scopes the pull left out. The platform now
//! copies on its side (`POST /config/copy`), every scope at once, rewriting
//! values that are the source region. Values never reach this process; the
//! report names keys only.

use std::fmt::Write as _;

use anyhow::{Context, Result, bail};
use clap::{Arg, ArgAction, ArgMatches, Command};
use serde::Deserialize;

use super::CliCommand;
use crate::{
    constants::{ERROR_FAILED_TO_SEND_REQUEST, get_platform_management_api_url},
    core::{
        command::command,
        http_client,
        validate::{require_auth, require_integration, require_manifest},
    },
};

#[derive(Debug)]
pub(crate) struct CopyCommand;

impl CopyCommand {
    pub(crate) fn new() -> Self {
        Self {}
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CopyReport {
    #[serde(default)]
    pub(crate) copied: Vec<CopiedEntry>,
    #[serde(default)]
    pub(crate) skipped: Vec<SkippedEntry>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CopiedEntry {
    key: String,
    scope: String,
    #[serde(default)]
    component: Option<String>,
    #[serde(default)]
    secret: bool,
    #[serde(default)]
    unset: bool,
    #[serde(default)]
    region_rewritten: bool,
    #[serde(default)]
    mentions_source_region: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SkippedEntry {
    key: String,
    scope: String,
    #[serde(default)]
    component: Option<String>,
    reason: String,
}

/// `application` or the component's name, as `config pull` heads a section.
fn scope_label(scope: &str, component: Option<&str>) -> String {
    match component {
        Some(name) if scope != "application" => name.to_string(),
        _ => scope.to_string(),
    }
}

/// The copy command for an environment, as printed by hints elsewhere.
pub(crate) fn copy_command(environment: &str, from_region: &str, to_region: &str) -> String {
    format!(
        "forklaunch config copy -e {} --from-region {} --to-region {} --include-secrets",
        environment, from_region, to_region
    )
}

/// What the copy did, for a person and for a log. Keys only.
pub(crate) fn render_report(
    report: &CopyReport,
    environment: &str,
    from_region: &str,
    to_region: &str,
    dry_run: bool,
) -> String {
    let mut out = String::new();
    let verb = if dry_run { "Would copy" } else { "Copied" };
    let _ = writeln!(
        out,
        "{} {} variable(s) for {} from {} to {}{}",
        verb,
        report.copied.len(),
        environment,
        from_region,
        to_region,
        if report.copied.is_empty() { "." } else { ":" }
    );
    for entry in &report.copied {
        let mut notes = Vec::new();
        if entry.region_rewritten {
            notes.push(format!("value rewritten to {}", to_region));
        }
        if entry.mentions_source_region {
            notes.push(format!("value mentions {}, copied unchanged: check it", from_region));
        }
        if entry.secret {
            notes.push("secret".to_string());
        }
        if entry.unset {
            notes.push("unset".to_string());
        }
        let _ = writeln!(
            out,
            "  {} {}{}",
            scope_label(&entry.scope, entry.component.as_deref()),
            entry.key,
            if notes.is_empty() {
                String::new()
            } else {
                format!(" ({})", notes.join("; "))
            }
        );
    }

    if !report.skipped.is_empty() {
        let _ = writeln!(out, "Skipped {} variable(s):", report.skipped.len());
        for reason in ["secret", "exists", "platform-managed", "blank"] {
            let keys: Vec<String> = report
                .skipped
                .iter()
                .filter(|s| s.reason == reason)
                .map(|s| format!("{} {}", scope_label(&s.scope, s.component.as_deref()), s.key))
                .collect();
            if keys.is_empty() {
                continue;
            }
            let why = match reason {
                "secret" => "secrets, not copied without --include-secrets",
                "exists" => "already set in the target region; --overwrite replaces them",
                "platform-managed" => "written by the platform at deploy time; the deploy to the new region writes its own",
                _ => "no value to copy",
            };
            let _ = writeln!(out, "  {}: {}", why, keys.join(", "));
        }
        let other: Vec<&SkippedEntry> = report
            .skipped
            .iter()
            .filter(|s| !["secret", "exists", "platform-managed", "blank"].contains(&s.reason.as_str()))
            .collect();
        for s in other {
            let _ = writeln!(
                out,
                "  {} {}: {}",
                scope_label(&s.scope, s.component.as_deref()),
                s.key,
                s.reason
            );
        }
    }
    out
}

impl CliCommand for CopyCommand {
    fn command(&self) -> Command {
        command(
            "copy",
            "Copy an environment's configuration from one region to another (every scope; values stay on the platform)",
        )
        .arg(
            Arg::new("environment")
                .short('e')
                .long("environment")
                .required(true)
                .help("Environment name (e.g. staging)"),
        )
        .arg(
            Arg::new("from-region")
                .long("from-region")
                .required(true)
                .help("Region to copy from (e.g. us-east-1)"),
        )
        .arg(
            Arg::new("to-region")
                .long("to-region")
                .required(true)
                .help("Region to copy to (e.g. us-west-2). Values equal to --from-region are rewritten to it"),
        )
        .arg(
            Arg::new("include-secrets")
                .long("include-secrets")
                .action(ArgAction::SetTrue)
                .help("Copy sensitive values too. They are copied on the platform and never printed"),
        )
        .arg(
            Arg::new("overwrite")
                .long("overwrite")
                .action(ArgAction::SetTrue)
                .help("Replace values the target region already has (kept by default)"),
        )
        .arg(
            Arg::new("dry-run")
                .long("dry-run")
                .action(ArgAction::SetTrue)
                .help("Report what would be copied and change nothing"),
        )
        .arg(
            Arg::new("base_path")
                .long("path")
                .short('p')
                .help("Path to application root (optional)"),
        )
    }

    fn handler(&self, matches: &ArgMatches) -> Result<()> {
        let _token = require_auth()?;
        let (_app_root, manifest) = require_manifest(matches)?;
        let app = require_integration(&manifest)?;

        let environment = matches
            .get_one::<String>("environment")
            .expect("required")
            .to_lowercase();
        let from_region = matches.get_one::<String>("from-region").expect("required");
        let to_region = matches.get_one::<String>("to-region").expect("required");
        let dry_run = matches.get_flag("dry-run");
        if from_region.trim() == to_region.trim() {
            bail!("--from-region and --to-region are the same region; nothing to copy.");
        }

        let url = format!("{}/config/copy", get_platform_management_api_url());
        let body = serde_json::json!({
            "applicationId": app,
            "environment": environment,
            "fromRegion": from_region.trim(),
            "toRegion": to_region.trim(),
            "includeSecrets": matches.get_flag("include-secrets"),
            "overwrite": matches.get_flag("overwrite"),
            "dryRun": dry_run,
        });
        let response =
            http_client::post(&url, body).with_context(|| ERROR_FAILED_TO_SEND_REQUEST)?;
        let status = response.status();
        let text = response.text().unwrap_or_default();
        if !status.is_success() {
            // A platform from before the endpoint answers 404 without a body
            // naming the environment.
            if status.as_u16() == 404 && !text.contains("not found") && !text.contains("nothing to copy") {
                bail!(
                    "This platform does not offer config copy yet (HTTP 404). Use `config pull` and `config push` per region instead."
                );
            }
            bail!("Failed to copy config ({}): {}", status, text.trim());
        }
        let report: CopyReport = serde_json::from_str(&text)
            .with_context(|| "Failed to read the copy report from the platform")?;
        print!(
            "{}",
            render_report(&report, &environment, from_region, to_region, dry_run)
        );
        if !dry_run && !report.copied.is_empty() {
            println!(
                "Running tasks are unaffected. Deploy to {} to use them.",
                to_region
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPORT: &str = r#"{
        "fromRegion": "us-east-1", "toRegion": "us-west-2", "dryRun": false,
        "copied": [
            {"key":"AWS_REGION","scope":"application","secret":false,"unset":false,"regionRewritten":true,"mentionsSourceRegion":false},
            {"key":"ASSETS_URL","scope":"application","secret":false,"unset":false,"regionRewritten":false,"mentionsSourceRegion":true},
            {"key":"STRIPE_KEY","scope":"service","component":"billing","secret":true,"unset":false,"regionRewritten":false,"mentionsSourceRegion":false},
            {"key":"ECS_AGENT_URI","scope":"application","secret":false,"unset":true,"regionRewritten":false,"mentionsSourceRegion":false}
        ],
        "skipped": [
            {"key":"API_TOKEN","scope":"worker","component":"jobs-worker","reason":"secret"},
            {"key":"DB_HOST","scope":"application","reason":"platform-managed"},
            {"key":"LOG_LEVEL","scope":"application","reason":"exists"},
            {"key":"ODD","scope":"application","reason":"something-new"}
        ]
    }"#;

    #[test]
    fn the_report_names_every_key_and_why() {
        let report: CopyReport = serde_json::from_str(REPORT).unwrap();
        let out = render_report(&report, "staging", "us-east-1", "us-west-2", false);
        assert!(out.starts_with("Copied 4 variable(s) for staging from us-east-1 to us-west-2:"));
        assert!(out.contains("  application AWS_REGION (value rewritten to us-west-2)"), "{out}");
        assert!(out.contains("ASSETS_URL (value mentions us-east-1, copied unchanged: check it)"));
        assert!(out.contains("  billing STRIPE_KEY (secret)"), "{out}");
        assert!(out.contains("ECS_AGENT_URI (unset)"));
        assert!(out.contains("Skipped 4 variable(s):"));
        assert!(out.contains("secrets, not copied without --include-secrets: jobs-worker API_TOKEN"));
        assert!(out.contains("written by the platform at deploy time"));
        assert!(out.contains("--overwrite replaces them: application LOG_LEVEL"));
        assert!(out.contains("application ODD: something-new"));
    }

    #[test]
    fn a_dry_run_says_would() {
        let report: CopyReport = serde_json::from_str(r#"{"copied":[],"skipped":[]}"#).unwrap();
        let out = render_report(&report, "staging", "us-east-1", "us-west-2", true);
        assert_eq!(out, "Would copy 0 variable(s) for staging from us-east-1 to us-west-2.\n");
    }

    #[test]
    fn the_command_parses_and_requires_both_regions() {
        // `command()` propagates the version, which clap's debug asserts
        // require to be set (as main sets it).
        let cmd = || CopyCommand::new().command().version("0.0.0-test");
        let matches = cmd()
            .try_get_matches_from([
                "copy",
                "-e",
                "staging",
                "--from-region",
                "us-east-1",
                "--to-region",
                "us-west-2",
                "--include-secrets",
            ])
            .unwrap();
        assert!(matches.get_flag("include-secrets"));
        assert!(!matches.get_flag("overwrite"));
        assert!(
            cmd()
                .try_get_matches_from(["copy", "-e", "staging", "--to-region", "us-west-2"])
                .is_err()
        );
    }

    #[test]
    fn the_hint_command_is_runnable() {
        assert_eq!(
            copy_command("staging", "us-east-1", "us-west-2"),
            "forklaunch config copy -e staging --from-region us-east-1 --to-region us-west-2 --include-secrets"
        );
    }
}
