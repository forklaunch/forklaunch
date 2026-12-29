//! Inspect the same versioned, owner-only check projection as the dashboard.
//! No local rescoring, current clock, latest-run lookup or test execution.
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
};

use anyhow::{Context, Result, ensure};
use clap::{Arg, ArgAction, ArgGroup, ArgMatches, Command};
use serde::Deserialize;
use serde_json::json;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

pub(super) fn command() -> Command {
    super::command(
        "checks",
        "Explain individual deterministic checks on a saved report",
    )
    .arg(Arg::new("card").long("card").value_name("CARD_ID"))
    .arg(Arg::new("run").long("run").value_name("RUN_ID"))
    .arg(
        Arg::new("template-run")
            .long("template-run")
            .value_name("RUN_ID")
            .help("Read the publisher's template report, outside the application gate"),
    )
    .group(
        ArgGroup::new("selection")
            .args(["card", "run", "template-run"])
            .required(true),
    )
    .arg(
        Arg::new("gate")
            .long("gate")
            .action(ArgAction::SetTrue)
            .requires("commit")
            .conflicts_with("template-run")
            .help("Exit unsuccessfully unless the saved checks passed for the expected commit"),
    )
    .arg(
        Arg::new("commit")
            .long("commit")
            .value_name("FULL_SHA")
            .requires("gate"),
    )
    .arg(
        Arg::new("require-check")
            .long("require-check")
            .action(ArgAction::Append)
            .value_name("ID")
            .requires("gate")
            .help("Require a specific check to have passed. Repeat for additional IDs"),
    )
    .arg(
        Arg::new("json")
            .long("json")
            .action(ArgAction::SetTrue)
            .help("Print the complete check report and any gate blockers as JSON"),
    )
    .arg(super::base_path_arg())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Report {
    schema: String,
    application_id: String,
    card_id: String,
    subject: String,
    run_id: Option<String>,
    run_status: Option<String>,
    commit_sha: String,
    generated_at: String,
    scorer_version: String,
    decision: String,
    counts: BTreeMap<String, usize>,
    issues: Vec<String>,
    missing: Vec<String>,
    rows: Vec<Row>,
}

#[derive(Deserialize)]
struct Row {
    id: String,
    criterion: String,
    status: String,
    detail: String,
    severity: String,
    sufficient: bool,
    evidence: Vec<String>,
    fix: String,
    requirements: Vec<Requirement>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Requirement {
    id: String,
    label: String,
    rail: String,
    status: String,
    source: String,
    origin: String,
    reason: String,
    proof_role: String,
    proof_verdict: String,
    partial: bool,
}

fn valid_sha(value: &str) -> bool {
    value.len() == 40
        && value.bytes().all(|b| b.is_ascii_hexdigit())
        && value.bytes().any(|b| b != b'0')
}

fn validate(report: &Report, app: &str, kind: &str, key: &str) -> Result<()> {
    ensure!(
        report.schema == "readiness-checks/v1",
        "Unsupported check report version"
    );
    let subject = if kind == "template-run" {
        "template"
    } else {
        "application"
    };
    ensure!(
        report.subject == subject
            && report.application_id == app
            && !report.card_id.is_empty()
            && (if kind == "card" {
                report.card_id == key && report.run_id.is_none() && report.run_status.is_none()
            } else {
                report.run_id.as_deref() == Some(key)
            }),
        "Check report does not match the selected application and record"
    );
    let mut counts = BTreeMap::from(
        ["fail", "not-run", "review", "pass", "not-applicable"].map(|s| (s.to_string(), 0usize)),
    );
    let mut keys = BTreeSet::new();
    for row in &report.rows {
        *counts
            .get_mut(&row.status)
            .context("Unrecognized check status")? += 1;
        if report.decision == "passed" {
            ensure!(
                !row.id.trim().is_empty()
                    && !row.criterion.trim().is_empty()
                    && !row.detail.trim().is_empty()
                    && keys.insert((&row.id, &row.criterion)),
                "Missing or duplicate passing evidence"
            );
        }
    }
    ensure!(
        counts == report.counts,
        "Check totals do not match the individual results"
    );
    let passed = counts["pass"] > 0
        && report
            .rows
            .iter()
            .any(|r| r.status == "pass" && r.sufficient)
        && counts["fail"] + counts["not-run"] + counts["review"] == 0
        && report.issues.is_empty()
        && report.missing.is_empty()
        && valid_sha(&report.commit_sha)
        && OffsetDateTime::parse(&report.generated_at, &Rfc3339).is_ok()
        && (kind == "card" || report.run_status.as_deref() == Some("completed"));
    ensure!(
        match report.decision.as_str() {
            "passed" => passed,
            "failed" => counts["fail"] > 0,
            "incomplete" => !passed && counts["fail"] == 0,
            _ => false,
        },
        "The decision conflicts with the saved evidence"
    );
    Ok(())
}

fn blockers(report: &Report, expected: &str, required: &[String]) -> Vec<String> {
    let mut result = Vec::new();
    if !report.commit_sha.eq_ignore_ascii_case(expected) {
        result.push(format!(
            "Expected commit {expected} does not match the report."
        ));
    }
    if report.decision != "passed" {
        result.push(format!(
            "The recorded check decision is {}.",
            report.decision
        ));
    }
    for id in required {
        if !report
            .rows
            .iter()
            .any(|r| &r.id == id && r.status == "pass")
        {
            result.push(format!("Required check {id} has no passing result."));
        }
    }
    result
}

fn render(out: &mut impl Write, report: &Report, failures: &[String]) -> Result<()> {
    writeln!(
        out,
        "Recorded checks · {} · {}",
        report.subject, report.decision
    )?;
    writeln!(
        out,
        "Application {}  Report {}  Run {}",
        report.application_id,
        report.card_id,
        report.run_id.as_deref().unwrap_or("—")
    )?;
    writeln!(
        out,
        "Commit {}  Generated {}  Scorer {}",
        report.commit_sha, report.generated_at, report.scorer_version
    )?;
    for (status, count) in &report.counts {
        write!(out, "{status} {count}  ")?;
    }
    writeln!(
        out,
        "\nA pass covers only the recorded checks. A partial check cannot establish its whole requirement."
    )?;
    for reason in report.issues.iter().chain(failures) {
        writeln!(out, "! {reason}")?;
    }
    for id in &report.missing {
        writeln!(out, "! Missing result for {id}")?;
    }
    for row in &report.rows {
        writeln!(
            out,
            "\n[{}] {} · {} · {} · {}",
            row.status,
            row.id,
            row.criterion,
            row.severity,
            if row.sufficient {
                "full check"
            } else {
                "partial check"
            }
        )?;
        writeln!(out, "  {}", row.detail)?;
        for r in &row.requirements {
            writeln!(
                out,
                "  Requirement {} [{}] {} · {} · {} · {}",
                r.id, r.status, r.label, r.rail, r.origin, r.source
            )?;
            if r.partial {
                writeln!(out, "  Requirement coverage is partial.")?;
            }
            if !r.reason.is_empty() {
                writeln!(out, "  Reason  {}", r.reason)?;
            }
            if !r.proof_role.is_empty() {
                writeln!(
                    out,
                    "  Formal proof  {} · {}",
                    r.proof_role, r.proof_verdict
                )?;
            }
        }
        if row.evidence.is_empty() {
            writeln!(out, "  No additional evidence references saved.")?;
        }
        for item in &row.evidence {
            writeln!(out, "  Evidence  {item}")?;
        }
        if !row.fix.is_empty() {
            writeln!(out, "  Suggested fix  {}", row.fix)?;
        }
    }
    Ok(())
}

pub(super) fn show(matches: &ArgMatches) -> Result<()> {
    let (kind, key) = ["run", "card", "template-run"]
        .into_iter()
        .find_map(|k| matches.get_one::<String>(k).map(|v| (k, v)))
        .context("Choose a report or run")?;
    ensure!(
        !key.is_empty()
            && key.len() <= 128
            && key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'),
        "Invalid selection"
    );
    let expected = matches.get_one::<String>("commit");
    if let Some(sha) = expected {
        ensure!(valid_sha(sha), "Use the full 40-character commit SHA");
    }
    let resource = match kind {
        "card" => "reports",
        "template-run" => "template-runs",
        _ => "runs",
    };
    let app = super::application_id(matches)?;
    let data = super::get_for_app(&app, &format!("/{resource}/{key}"))?;
    let value = data
        .get("checkGate")
        .filter(|v| !v.is_null())
        .context("No saved check evidence is available for this selection")?;
    let report: Report = serde_json::from_value(value.clone()).context("Invalid check report")?;
    validate(&report, &app, kind, key)?;
    let required: Vec<_> = matches
        .get_many::<String>("require-check")
        .into_iter()
        .flatten()
        .cloned()
        .collect();
    let failures = expected
        .map(|sha| blockers(&report, sha, &required))
        .unwrap_or_default();
    let mut out = std::io::stdout().lock();
    if matches.get_flag("json") {
        let gate = expected.map(|sha| json!({"passed":failures.is_empty(),"expectedCommit":sha,"required":required,"blockers":failures}));
        writeln!(out, "{}", json!({"checkGate":value,"gate":gate}))?;
    } else {
        let mut bytes = Vec::new();
        render(&mut bytes, &report, &failures)?;
        // Saved strings may include control sequences. Only formatting newlines are useful here.
        let printable: String = String::from_utf8(bytes)?
            .chars()
            .filter(|c| !c.is_control() || *c == '\n')
            .collect();
        write!(out, "{printable}")?;
        if expected.is_some() {
            writeln!(
                out,
                "\nCI gate {}",
                if failures.is_empty() {
                    "passed"
                } else {
                    "blocked"
                }
            )?;
        }
    }
    out.flush()?;
    ensure!(
        expected.is_none() || failures.is_empty(),
        "Readiness check gate blocked"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // The fixture is a serialized Platform response for a synthetic application.
    fn saved() -> Report {
        serde_json::from_str(include_str!(
            "../../../tests/fixtures/readiness-checks.json"
        ))
        .unwrap()
    }

    #[test]
    fn failed_reports_remain_readable_but_block_ci() {
        let mut r = saved();
        r.rows[0].status = "fail".into();
        r.counts.insert("pass".into(), 0);
        r.counts.insert("fail".into(), 1);
        assert!(validate(&r, "my-app", "run", "run1").is_err());
        r.decision = "failed".into();
        validate(&r, "my-app", "run", "run1").unwrap();
        assert!(!blockers(&r, &r.commit_sha, &[]).is_empty());
        r.run_id = None;
        r.run_status = None;
        validate(&r, "my-app", "card", "one").unwrap();
    }

    #[test]
    fn selection_and_gate_are_explicit() {
        let cmd = || command().version("0.0.0-test");
        for args in [
            vec!["checks"],
            vec!["checks", "--run", "a", "--card", "b"],
            vec!["checks", "--card", "x", "--gate"],
            vec!["checks", "--card", "x", "--commit", "abc"],
            vec!["checks", "--template-run", "x", "--gate", "--commit", "abc"],
        ] {
            assert!(cmd().try_get_matches_from(args).is_err());
        }
        assert!(
            cmd()
                .try_get_matches_from([
                    "checks",
                    "--run",
                    "x",
                    "--gate",
                    "--commit",
                    &"a".repeat(40),
                    "--require-check",
                    "build",
                    "--json"
                ])
                .is_ok()
        );
    }

    #[test]
    fn gate_binds_exact_revision_and_expected_checks() {
        let r = saved();
        validate(&r, "my-app", "run", "run1").unwrap();
        assert!(blockers(&r, &"A".repeat(40), &["build".into()]).is_empty());
        assert_eq!(blockers(&r, &"b".repeat(40), &["other".into()]).len(), 2);
        assert!(validate(&r, "wrong", "run", "run1").is_err());
        assert!(validate(&r, "my-app", "run", "wrong").is_err());
        assert!(validate(&r, "my-app", "card", "one").is_err());
        let mut buf = vec![];
        render(&mut buf, &r, &[]).unwrap();
        let text = String::from_utf8(buf).unwrap();
        assert!(
            text.contains("[pass] build")
                && text.contains("build.log")
                && text.contains("Packages compile")
        );
    }

    #[test]
    fn rejects_inconsistent_or_empty_passes() {
        let mut r = saved();
        r.run_status = Some("incomplete".into());
        assert!(validate(&r, "my-app", "run", "run1").is_err());
        r = saved();
        r.rows.clear();
        assert!(validate(&r, "my-app", "run", "run1").is_err());
        r.counts.insert("pass".into(), 0);
        assert!(validate(&r, "my-app", "run", "run1").is_err());
        r.decision = "incomplete".into();
        validate(&r, "my-app", "run", "run1").unwrap();
        assert!(!blockers(&r, &r.commit_sha, &[]).is_empty());
        r = saved();
        r.rows[0].detail.clear();
        assert!(validate(&r, "my-app", "run", "run1").is_err());
        // A partial pass alone cannot be reported as a passed gate.
        r = saved();
        r.rows[0].sufficient = false;
        assert!(validate(&r, "my-app", "run", "run1").is_err());
        r.decision = "incomplete".into();
        validate(&r, "my-app", "run", "run1").unwrap();
    }
}
