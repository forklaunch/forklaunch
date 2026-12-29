//! A saved card is the only selector. The platform checks the caller's paid
//! feature and editor role and resolves the repository and approved tests.
use std::{
    collections::HashSet,
    io::{self, Read, Write},
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use clap::{Arg, ArgMatches, Command};
use reqwest::blocking::{Client, RequestBuilder};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

use super::test_filename;
use crate::{
    constants::get_platform_management_api_url,
    core::{
        command::command,
        exit_code::{EXIT_STILL_RUNNING, ExitWith},
        validate::require_auth,
    },
};

/// How long `--wait` keeps reading the run before it gives up with exit 3.
const WAIT_LIMIT: Duration = Duration::from_secs(20 * 60);
const WAIT_INTERVAL: Duration = Duration::from_secs(15);

pub(super) fn command_for(name: &'static str, about: &'static str) -> Command {
    command(name, about)
        .arg(
            Arg::new("wait")
                .long("wait")
                .action(clap::ArgAction::SetTrue)
                .help("Keep reading the run until it finishes (up to 20 minutes)"),
        )
        .arg(
            Arg::new("card")
                .long("card")
                .required(true)
                .help("Saved report ID from 'app readiness reports'")
                .value_parser(|s: &str| {
                    if (1..=128).contains(&s.len())
                        && s.bytes()
                            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
                    {
                        Ok(s.to_owned())
                    } else {
                        Err("Expected a saved report ID")
                    }
                }),
        )
}

pub(super) fn handle(app: Uuid, args: &ArgMatches, start: bool) -> Result<()> {
    let card = args
        .get_one::<String>("card")
        .context("Missing saved report ID")?;
    let url = format!(
        "{}/applications/{app}/readiness/reports/{card}",
        get_platform_management_api_url().trim_end_matches('/')
    );
    let token = require_auth()?;
    // A timeout or even a rejected response can leave the actual run state
    // unknown. Do not replay a start through redirects or the JWT retry loop.
    let client = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .user_agent(concat!("forklaunch-cli/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(60))
        .build()?;
    let report: Report = read(client.get(&url).bearer_auth(&token), 32 * 1024 * 1024)?;
    let commit = report.report_card.commit_for(app, card)?;
    let endpoint = format!("{url}/sandbox");
    let request = if start {
        client.post(&endpoint).json(&serde_json::json!({}))
    } else {
        client.get(&endpoint)
    };
    let mut run: Snapshot = read(request.bearer_auth(&token), 64 * 1024)
        .context("Could not confirm private tests. Check 'app controls status' before requesting another run.")?;
    run.validate(app, card, &commit)?;
    if args.get_flag("wait") {
        let started = std::time::Instant::now();
        while run.pending() && started.elapsed() < WAIT_LIMIT {
            std::thread::sleep(WAIT_INTERVAL);
            // Only reads while waiting: a start is never repeated.
            run = read(client.get(&endpoint).bearer_auth(&token), 64 * 1024)
                .context("Could not read the private test run while waiting")?;
            run.validate(app, card, &commit)?;
        }
    }
    writeln!(io::stdout(), "{}", serde_json::to_string_pretty(&run)?)?;
    run.check_outcome()
}

fn read<T: DeserializeOwned>(request: RequestBuilder, limit: u64) -> Result<T> {
    let response = request
        .send()
        .map_err(|_| anyhow!("Cannot reach the report service"))?;
    match response.status().as_u16() {
        200 => {}
        401 => bail!("Sign in to ForkLaunch and check the report status."),
        403 => bail!("Private tests require editor access and an eligible plan."),
        404 => bail!("Saved report or test revision unavailable for this application."),
        status => bail!("Report service returned HTTP {status}"),
    }
    let mut bytes = Vec::new();
    response.take(limit + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= limit, "Oversized report response");
    // Never echo server text, test output or diagnostic fields into CI.
    serde_json::from_slice(&bytes).map_err(|_| anyhow!("Invalid report response"))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Report {
    report_card: Card,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Card {
    application_id: Option<Uuid>,
    card_id: String,
    commit_sha: String,
}

impl Card {
    fn commit_for(self, app: Uuid, card: &str) -> Result<String> {
        ensure!(
            self.application_id.is_none_or(|id| id == app)
                && self.card_id == card
                && self.commit_sha.len() == 40
                && self.commit_sha.bytes().all(|c| c.is_ascii_hexdigit()),
            "Saved report does not match this application, card or full commit"
        );
        Ok(self.commit_sha.to_ascii_lowercase())
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Snapshot {
    application_id: String,
    card_id: String,
    commit_sha: String,
    // Idle and unavailable responses carry an explicit null.
    #[serde(deserialize_with = "Deserialize::deserialize")]
    run_id: Option<String>,
    state: String,
    events: Vec<Event>,
    #[serde(skip_serializing_if = "Option::is_none")]
    controls: Option<Vec<Control>>,
}

#[derive(Deserialize, Serialize)]
struct Event {
    state: String,
    at: String,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Control {
    id: String,
    test_path: String,
    status: String,
}

impl Snapshot {
    fn pending(&self) -> bool {
        matches!(self.state.as_str(), "preparing" | "queued" | "running")
    }

    /// Exit 0 only for a finished run whose every control passed. A run that is
    /// still going exits 3 so CI never reads "not finished" as success.
    fn check_outcome(&self) -> Result<()> {
        match self.state.as_str() {
            state @ ("preparing" | "queued" | "running") => Err(ExitWith::new(
                EXIT_STILL_RUNNING,
                format!(
                    "Private tests are still {state}. Read 'app controls status' again, or add --wait."
                ),
            )),
            "passed" => {
                ensure!(
                    self.controls.as_ref().is_some_and(|c| !c.is_empty()),
                    "The run finished without any control results. No control was verified."
                );
                ensure!(
                    self.controls.iter().flatten().all(|c| c.status == "passed"),
                    "The selected tests passed, but some controls remain unverified. Check their test paths on the saved commit."
                );
                Ok(())
            }
            state => bail!("Private tests did not complete successfully ({state})"),
        }
    }

    fn validate(&self, app: Uuid, card: &str, commit: &str) -> Result<()> {
        ensure!(
            self.application_id == app.to_string()
                && self.card_id == card
                && self.commit_sha == commit,
            "Private test scope mismatch"
        );
        let state = self.state.as_str();
        let idle = matches!(state, "idle" | "unavailable");
        ensure!(
            if idle {
                self.run_id.is_none()
            } else {
                self.run_id.as_deref().is_some_and(|id| {
                    Uuid::parse_str(id).is_ok_and(|v| !v.is_nil() && v.to_string() == id)
                })
            },
            "Unexpected private run ID"
        );

        let stages: Vec<_> = self.events.iter().map(|e| e.state.as_str()).collect();
        let timeline = match stages.as_slice() {
            [] => idle || matches!(state, "preparing" | "preparation_failed"),
            ["queued"] => state == "queued",
            ["queued", last] => *last == state && matches!(state, "running" | "incomplete"),
            ["queued", "running", last] => {
                *last == state && matches!(state, "passed" | "failed" | "incomplete")
            }
            _ => false,
        };
        ensure!(
            timeline
                && self.events.iter().all(|event| {
                    let t = &event.at;
                    t.len() == 24
                        && t.as_bytes()[10] == b'T'
                        && t.as_bytes()[19] == b'.'
                        && t.ends_with('Z')
                        && OffsetDateTime::parse(t, &Rfc3339).is_ok()
                })
                && self.events.windows(2).all(|w| w[0].at <= w[1].at),
            "Inconsistent private test timeline"
        );

        if let Some(controls) = &self.controls {
            let mut ids = HashSet::new();
            let mut paths = HashSet::new();
            let mut failures = 0;
            ensure!((1..=60).contains(&controls.len()), "Invalid control count");
            for c in controls {
                let valid_key = |prefix: &str, size| {
                    c.id.strip_prefix(prefix).is_some_and(|v| {
                        v.len() == size
                            && v.bytes()
                                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
                    })
                };
                ensure!(
                    (valid_key("app-own-", 8) || valid_key("app-", 10))
                        && test_filename(&c.test_path).is_ok()
                        && ids.insert(&c.id)
                        && paths.insert(&c.test_path),
                    "Invalid or duplicate control"
                );
                failures += usize::from(c.status == "failed");
                ensure!(
                    failures <= 1
                        && matches!(
                            (state, c.status.as_str()),
                            ("passed", "passed")
                                | ("failed", "failed" | "inconclusive")
                                | ("incomplete", "inconclusive")
                                | ("passed" | "failed" | "incomplete", "unverified")
                        ),
                    "Inconsistent private control result"
                );
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    const APP: &str = "7a5bf1f5-f1e3-4aa2-8075-ab3f008b4f27";
    const SHA: &str = "0123456789abcdef0123456789abcdef01234567";
    fn snapshot() -> Value {
        json!({
            "applicationId":APP,"cardId":"saved","commitSha":SHA,
            "runId":"c9a1dcec-7e66-426b-99b6-b01efc4f716f","state":"passed",
            "events":[
                {"state":"queued","at":"2026-01-01T00:00:01.000Z"},
                {"state":"running","at":"2026-01-01T00:00:02.000Z"},
                {"state":"passed","at":"2026-01-01T00:00:03.000Z","output":"private"}
            ],
            "controls":[{"id":"app-own-1234abcd","status":"passed","testPath":".forklaunch/regression/controls/abcdef123456abcdef123456.test.ts","message":"private"}],
            "logs":"private"
        })
    }

    fn validated(value: Value) -> Result<String> {
        let run: Snapshot = serde_json::from_value(value)?;
        run.validate(Uuid::parse_str(APP)?, "saved", SHA)?;
        Ok(serde_json::to_string(&run)?)
    }

    #[test]
    fn only_accepts_saved_report_ids() {
        let cmd = || command_for("run", "run").version("0");
        assert!(
            cmd()
                .try_get_matches_from(["run", "--card", "ABC_ab-42"])
                .is_ok()
        );
        for bad in [
            "../other",
            "a?b",
            "https://example.invalid/",
            "bad%20id",
            &"a".repeat(129),
        ] {
            assert!(cmd().try_get_matches_from(["run", "--card", bad]).is_err());
        }
        assert!(
            cmd()
                .try_get_matches_from(["run", "--card", "abc", "--target", "anything"])
                .is_err()
        );
    }

    #[test]
    fn rejects_mismatched_card_scope_and_private_details() {
        assert!(!validated(snapshot()).unwrap().contains("private"));
        for field in ["applicationId", "cardId", "commitSha", "runId", "state"] {
            let mut changed = snapshot();
            changed[field] = json!("other");
            assert!(validated(changed).is_err());
        }
        let app = Uuid::parse_str(APP).unwrap();
        let card: Card = serde_json::from_value(json!({"cardId":"other","commitSha":SHA})).unwrap();
        assert!(card.commit_for(app, "saved").is_err());
        let card: Card =
            serde_json::from_value(json!({"cardId":"saved","commitSha":"abc"})).unwrap();
        assert!(card.commit_for(app, "saved").is_err());
    }

    #[test]
    fn cannot_pass_without_a_consistent_running_event_and_time() {
        let mut row = snapshot();
        row["events"][1]["at"] = json!("2026-01-01T00:00:00.000Z");
        assert!(validated(row).is_err());
        let mut row = snapshot();
        row["events"].as_array_mut().unwrap().remove(1);
        assert!(validated(row).is_err());
        let mut row = snapshot();
        row.as_object_mut().unwrap().remove("controls");
        row["events"] = json!([]);
        row["state"] = json!("preparing");
        assert!(validated(row.clone()).is_ok());
        row["state"] = json!("idle");
        assert!(validated(row.clone()).is_err());
        row["runId"] = Value::Null;
        assert!(validated(row).is_ok());
    }

    #[test]
    fn unfinished_or_empty_runs_never_exit_successfully() {
        for state in ["preparing", "queued", "running"] {
            let mut row = snapshot();
            row["state"] = json!(state);
            let run: Snapshot = serde_json::from_value(row).unwrap();
            assert!(run.pending());
            let error = run.check_outcome().unwrap_err();
            assert_eq!(
                crate::core::exit_code::exit_code_for(&error),
                EXIT_STILL_RUNNING
            );
        }
        let mut row = snapshot();
        row.as_object_mut().unwrap().remove("controls");
        let run: Snapshot = serde_json::from_value(row).unwrap();
        assert!(!run.pending());
        let error = run.check_outcome().unwrap_err();
        assert_eq!(crate::core::exit_code::exit_code_for(&error), 1);
    }

    #[test]
    fn missing_tests_are_visible_only_on_terminal_runs_and_prevent_success() {
        let complete: Snapshot = serde_json::from_value(snapshot()).unwrap();
        assert!(complete.check_outcome().is_ok());
        let mut row = snapshot();
        row["controls"][0]["status"] = json!("unverified");
        for state in ["passed", "failed", "incomplete"] {
            row["state"] = json!(state);
            row["events"][2]["state"] = json!(state);
            let output = validated(row.clone()).unwrap();
            let run: Snapshot = serde_json::from_str(&output).unwrap();
            assert_eq!(run.controls.as_ref().unwrap()[0].status, "unverified");
            assert!(run.check_outcome().is_err());
        }
        row["events"].as_array_mut().unwrap().pop();
        row["state"] = json!("running");
        assert!(validated(row.clone()).is_err());
        row["events"] = json!([]);
        row["state"] = json!("preparing");
        assert!(validated(row).is_err());
    }

    #[test]
    fn only_typescript_control_paths_can_supply_run_evidence() {
        let original = snapshot();
        let path = original["controls"][0]["testPath"].as_str().unwrap();
        assert!(validated(original.clone()).is_ok());
        for extension in [".test.mjs", ".test.js", ".test.mts", ".ts", ".test.ts.mjs"] {
            let mut row = original.clone();
            row["controls"][0]["testPath"] = json!(path.replace(".test.ts", extension));
            assert!(validated(row).is_err(), "accepted {extension}");
        }
    }

    #[test]
    fn partial_and_duplicate_results_cannot_count_as_passing_controls() {
        let mut row = snapshot();
        row["state"] = json!("failed");
        row["events"][2]["state"] = json!("failed");
        assert!(validated(row.clone()).is_err());
        row["controls"][0]["status"] = json!("inconclusive");
        assert!(validated(row.clone()).is_ok());
        row["controls"][0]["status"] = json!("failed");
        assert!(validated(row.clone()).is_ok());
        row["controls"][0]["testPath"] = json!("other.js");
        assert!(validated(row).is_err());
        let mut row = snapshot();
        let duplicate = row["controls"][0].clone();
        row["controls"].as_array_mut().unwrap().push(duplicate);
        assert!(validated(row).is_err());
    }
}
