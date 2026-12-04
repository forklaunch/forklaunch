//! `forklaunch score` — Enterprise-Readiness Report Card for this workspace.
//!
//! Scores through the platform's analysis API, so the result is a real
//! five-rail agent-scored card and a shareable asset rather than a number that
//! disappears with the terminal scrollback.
//!
//! # Why it uploads
//!
//! `POST /analysis/repo` takes a `workspaceRoot` — a path on the orchestrator's
//! own disk. It cannot see a laptop. The only route from a local checkout is
//! `POST /analysis/zip`, so the workspace is packed and uploaded. What goes
//! into that archive is a privacy decision, handled in `workspace_archive`:
//! `.gitignore` is honoured, and `.git`/`node_modules` are dropped regardless.
//!
//! # What that costs
//!
//! Analysis is metered — a free tier per account, then credits — and returns a
//! job to poll rather than an answer. So this is a milestone action, not
//! something to run after every edit. `--offline` keeps the old behaviour for
//! the tight loop: deterministic checks only, no network, no auth, no cost, and
//! only the checklist items static analysis can actually decide (labelled with
//! the platform's criterion ids and labels, so they match the website).

use std::{
    path::Path,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use base64::Engine;
use clap::{Arg, ArgMatches, Command};
use serde_json::{Value, json};

use crate::{
    CliCommand,
    compliance::checks::run_local_checks,
    constants::{get_platform_ui_url, get_studio_orchestrator_api_url},
    core::{
        command::command,
        hmac::AuthMode,
        http_client::{get_with_auth, post_with_auth},
        report_card::{ReportCard, build_local_report_card, iso8601_now},
        validate::require_manifest,
        workspace_archive::pack_workspace,
    },
};

/// How long to wait for a job before giving up. Scoring runs several models;
/// minutes is normal, and a caller who hits this wants the job id rather than
/// a hang.
const POLL_TIMEOUT: Duration = Duration::from_secs(15 * 60);
const POLL_INTERVAL: Duration = Duration::from_secs(3);
/// Consecutive status requests that may fail with a dropped connection, a
/// timeout or a gateway error before the CLI gives up on a job that is still
/// running on the server.
const MAX_TRANSIENT_POLL_FAILURES: u32 = 10;

/// Gateway errors from the proxy in front of the analysis API: the request
/// never reached a handler, so asking again is safe.
fn is_transient_status(status: u16) -> bool {
    matches!(status, 502..=504)
}

#[derive(Debug)]
pub(crate) struct ScoreCommand;

impl ScoreCommand {
    pub(crate) fn new() -> Self {
        Self
    }
}

impl CliCommand for ScoreCommand {
    fn command(&self) -> Command {
        command(
            "score",
            "Score this workspace's enterprise readiness and get a shareable report card.",
        )
        .arg(
            Arg::new("base_path")
                .short('p')
                .long("path")
                .help("Application root path (defaults to the current directory). A folder with no ForkLaunch manifest is scored as an app that is not on ForkLaunch."),
        )
        .arg(
            Arg::new("offline")
                .long("offline")
                .help(
                    "Score from deterministic checks only — no upload, no auth, no cost. Covers \
                     the compliance, security and governance checklist items those checks \
                     decide; scalability and observability need an agent and come back \
                     unassessed.",
                )
                .action(clap::ArgAction::SetTrue),
        )
        .arg(
            Arg::new("no_share")
                .long("no-share")
                .help("Skip minting the share link (the card is still scored and printed)")
                .action(clap::ArgAction::SetTrue),
        )
        .arg(
            Arg::new("json")
                .long("json")
                .help("Emit the raw report card as JSON instead of a terminal summary")
                .action(clap::ArgAction::SetTrue),
        )
        .arg(
            Arg::new("pretty")
                .long("pretty")
                .help("Pretty-print the JSON output")
                .action(clap::ArgAction::SetTrue),
        )
        .arg(
            Arg::new("prompt")
                .long("prompt")
                .help(
                    "Print only the remediation prompt (the default output shows it after the summary): the \
                     same prompt the website's \"Generate prompt\" builds (every open finding \
                     with its evidence and fix, then the outstanding checklist items). \
                     --prompt-scope chooses what it covers. With --offline, a prompt built \
                     from the deterministic checks.",
                )
                .action(clap::ArgAction::SetTrue),
        )
        .arg(
            Arg::new("prompt_scope")
                .long("prompt-scope")
                .value_name("SCOPE")
                .help(
                    "What the remediation prompt covers: not-met (open findings and failed \
                     requirements), undecided (requirements the reviewers could not decide: the \
                     agent first checks whether each is already met, makes it demonstrable if so \
                     and implements it if not), or both (the default). Ignored with --offline.",
                )
                .value_parser(["not-met", "undecided", "both"])
                .default_value("both"),
        )
        .arg(
            Arg::new("share")
                .long("share")
                .value_name("SCOPE")
                .help(
                    "What the share link shows: scores (the default: scores, counts and \
                     requirement titles, no findings or code) or full (the report as you see it \
                     signed in: overview, findings, data flows; expires sooner). Ignored with \
                     --no-share and --offline.",
                )
                .value_parser(["scores", "full"])
                .default_value("scores"),
        )
        .arg(
            Arg::new("share_expires")
                .long("share-expires")
                .value_name("never|DAYS")
                .help(
                    "How long the share link works: a number of days, or never (scores links \
                     only: the link then works until you revoke it). Defaults to the platform's \
                     default (30 days for scores, 14 for full). A full link always expires, at \
                     most 30 days.",
                )
                .value_parser(parse_share_expiry),
        )
        .arg(
            Arg::new("reshare")
                .long("reshare")
                .value_name("LINK")
                .help(
                    "Make a new link to the card behind one of your existing share links (the \
                     URL or its token), without scoring again. Takes --share and \
                     --share-expires, e.g. `forklaunch score --reshare <url> --share scores \
                     --share-expires never`. The old link keeps working until it expires or you \
                     revoke it.",
                )
                .conflicts_with_all(["offline", "job", "no_share", "min_score", "prompt"]),
        )
        .arg(
            Arg::new("job")
                .long("job")
                .value_name("JOB_ID")
                .help(
                    "Pick up an analysis that is already running or finished, by the job id a \
                     timed-out run printed, instead of uploading again.",
                )
                .conflicts_with("offline"),
        )
        .arg(
            Arg::new("cancel")
                .long("cancel")
                .value_name("JOB_ID")
                .help(
                    "Stop an analysis that is queued or running, by its job id. Its source and \
                     partial results are discarded and nothing is recorded. Only the person who \
                     started it, or an admin of its organization, can cancel it.",
                )
                .conflicts_with_all([
                    "offline", "job", "reshare", "share", "share_expires", "no_share",
                    "min_score", "prompt", "prompt_scope",
                ]),
        )
        .arg(
            Arg::new("min_score")
                .long("min-score")
                .help("Exit non-zero if the overall score is below this (0-100). For CI gating.")
                .value_parser(clap::value_parser!(u32).range(0..=100)),
        )
    }

    fn handler(&self, matches: &ArgMatches) -> Result<()> {
        let share_spec = ShareSpec::new(
            matches
                .get_one::<String>("share")
                .map(String::as_str)
                .unwrap_or("scores"),
            matches
                .get_one::<ShareExpiry>("share_expires")
                .copied()
                .unwrap_or(ShareExpiry::Default),
        )?;
        if let Some(job_id) = matches.get_one::<String>("cancel") {
            return cancel_job(&AuthMode::detect(), job_id, matches.get_flag("json"));
        }
        if let Some(link) = matches.get_one::<String>("reshare") {
            return reshare(
                &AuthMode::detect(),
                link,
                &share_spec,
                matches.get_flag("json"),
                matches.get_flag("pretty"),
            );
        }
        let workspace = Workspace::locate(matches)?;
        // What the share link shows and how long it lives; None when no link is wanted.
        let share_scope = if matches.get_flag("no_share") {
            None
        } else {
            Some(&share_spec)
        };
        let app_root = workspace.root.clone();
        let json_out = matches.get_flag("json");
        let pretty = matches.get_flag("pretty");

        let prompt_out = matches.get_flag("prompt");
        let offline = matches.get_flag("offline");
        let (card_json, share_url, remote_prompt) = if offline {
            (
                offline_card(&app_root, &workspace.app_name, &workspace.modules_path)?,
                None,
                None,
            )
        } else if let Some(job_id) = matches.get_one::<String>("job") {
            collect_job(
                &AuthMode::detect(),
                job_id,
                share_scope,
                json_out || prompt_out,
                matches
                    .get_one::<String>("prompt_scope")
                    .map(String::as_str)
                    .unwrap_or("both"),
            )?
        } else {
            score_via_api(
                &app_root,
                &workspace.app_name,
                workspace.platform_application_id.as_deref(),
                share_scope,
                json_out || prompt_out,
                matches
                    .get_one::<String>("prompt_scope")
                    .map(String::as_str)
                    .unwrap_or("both"),
            )?
        };
        // The platform builds the prompt (the website's own builder); offline, or
        // from a platform that predates it, build one from the card.
        let prompt = remote_prompt.unwrap_or_else(|| offline_prompt(&card_json, offline));

        if json_out {
            let mut out = card_json.clone();
            if let Some(object) = out.as_object_mut() {
                object.insert(
                    "remediationPrompt".to_string(),
                    Value::String(prompt.clone()),
                );
                if let Some(url) = &share_url {
                    object.insert("shareUrl".to_string(), Value::String(url.clone()));
                }
            }
            let serialized = if pretty {
                serde_json::to_string_pretty(&out)?
            } else {
                serde_json::to_string(&out)?
            };
            println!("{}", serialized);
        } else if prompt_out {
            println!("{prompt}");
        } else {
            print_summary(&card_json);
            if let Some(url) = &share_url {
                println!("  {}", bold(&format!("Report card: {url}")));
                println!();
            }
            // The findings are the point of scoring: a person reads the summary
            // above, an agent works from the prompt below (every finding with its
            // evidence and fix, and the rescoring loop). `--prompt` prints it alone.
            println!("  {}", bold("Remediation prompt"));
            println!(
                "  {}",
                dim(
                    "(`forklaunch score --prompt` prints only this; `--json` carries it as remediationPrompt)"
                )
            );
            println!();
            println!("{prompt}");
        }

        if let Some(min) = matches.get_one::<u32>("min_score") {
            let overall = card_json
                .get("overall")
                .and_then(Value::as_u64)
                .unwrap_or(0) as u32;
            if overall < *min {
                anyhow::bail!(
                    "readiness score {} is below the required minimum of {}",
                    overall,
                    min
                );
            }
        }

        Ok(())
    }
}

/// The folder being scored. A ForkLaunch app is described by its manifest; any
/// other folder is scored as it stands, named after its directory, so an app
/// that is not on ForkLaunch yet can still be graded.
struct Workspace {
    root: std::path::PathBuf,
    app_name: String,
    /// Relative to `root`; empty when there is no manifest (each top-level
    /// directory is then read as a project).
    modules_path: String,
    platform_application_id: Option<String>,
}

impl Workspace {
    fn locate(matches: &ArgMatches) -> Result<Self> {
        let cwd = std::env::current_dir().context("could not read the current directory")?;
        let start = match matches.get_one::<String>("base_path") {
            Some(path) if cwd.join(path).is_dir() => cwd.join(path),
            Some(path) => anyhow::bail!("{path} is not a directory"),
            None => cwd,
        };
        if crate::core::base_path::find_nearest_manifest_from(&start).is_some() {
            let (root, manifest) = require_manifest(matches)?;
            return Ok(Self {
                root,
                app_name: manifest.app_name,
                modules_path: manifest.modules_path,
                platform_application_id: manifest.platform_application_id,
            });
        }
        let root = start.canonicalize().unwrap_or(start);
        let app_name = unmanifested_app_name(&root);
        eprintln!(
            "  {}",
            dim(&format!(
                "No .forklaunch/manifest.toml here: scoring {} as an app that is not on ForkLaunch.",
                root.display()
            ))
        );
        Ok(Self {
            root,
            app_name,
            modules_path: String::new(),
            platform_application_id: None,
        })
    }
}

/// An app name from a directory name: lowercase letters, digits and dashes.
fn unmanifested_app_name(root: &Path) -> String {
    let raw = root
        .file_name()
        .map(|name| name.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let mut name = String::new();
    for c in raw.chars() {
        if c.is_ascii_alphanumeric() {
            name.push(c);
        } else if !name.ends_with('-') {
            name.push('-');
        }
    }
    let name = name.trim_matches('-').to_string();
    if name.is_empty() {
        "app".to_string()
    } else {
        name
    }
}

/// Deterministic-only card, built locally. No network, no auth, no cost.
fn offline_card(app_root: &Path, app_name: &str, modules_path: &str) -> Result<Value> {
    let modules_root = app_root.join(modules_path);
    let mut findings = run_local_checks(&modules_root)?;
    // Cached advisory lookups only: the offline card makes no network calls, so an
    // uncached lockfile shows up as not checked rather than clean.
    findings.extend(crate::compliance::deps::scan(
        app_root,
        app_name,
        crate::compliance::deps::Lookup::CacheOnly,
    ));
    let module_count = std::fs::read_dir(&modules_root)
        .map(|entries| {
            entries
                .filter_map(|e| e.ok())
                .filter(|e| e.path().is_dir())
                .count()
        })
        .unwrap_or(0);

    let evidence = crate::compliance::checks::local_evidence(&modules_root);
    let card: ReportCard =
        build_local_report_card(app_name, module_count, &findings, &evidence, iso8601_now());
    Ok(json!(card))
}

fn studio_url(path: &str) -> String {
    format!(
        "{}/studio-orchestrator/analysis{}",
        get_studio_orchestrator_api_url(),
        path
    )
}

/// Pack → upload → poll → (optionally) share.
fn score_via_api(
    app_root: &Path,
    app_name: &str,
    // The platform application this project is bound to: its deployed instance
    // counts decide the card's hosting criteria (read server-side as the caller).
    application_id: Option<&str>,
    // The share link's scope and lifetime; None mints no link.
    share_scope: Option<&ShareSpec>,
    quiet: bool,
    // What the platform's remediation prompt covers: not-met, undecided or both.
    prompt_scope: &str,
) -> Result<(Value, Option<String>, Option<String>)> {
    let auth = AuthMode::detect();

    if !quiet {
        println!();
        println!("  {} packing workspace…", dim("→"));
    }
    let (archive, summary) = pack_workspace(app_root)?;
    if !quiet {
        println!(
            "  {} {} files, {:.1} MB{}",
            dim("→"),
            summary.files,
            summary.bytes as f64 / (1024.0 * 1024.0),
            if summary.skipped_large > 0 {
                format!(" ({} large file(s) skipped)", summary.skipped_large)
            } else {
                String::new()
            }
        );
    }

    let zip_base64 = base64::engine::general_purpose::STANDARD.encode(&archive);
    let mut body = json!({ "appId": app_name, "zipBase64": zip_base64 });
    if let Some(id) = application_id {
        body["applicationId"] = Value::String(id.to_string());
    }

    if !quiet {
        println!("  {} uploading for analysis…", dim("→"));
    }
    let response = post_with_auth(&auth, &studio_url("/zip"), body)
        .context("could not reach the analysis API")?;
    let status = response.status();
    if !status.is_success() {
        let text = response.text().unwrap_or_default();
        return Err(api_error(status.as_u16(), &text));
    }

    let accepted: Value = response.json().context("analysis API returned no job id")?;
    let job_id = accepted
        .get("jobId")
        .and_then(Value::as_str)
        .context("analysis API returned no job id")?
        .to_string();

    collect_job(&auth, &job_id, share_scope, quiet, prompt_scope)
}

/// Wait for an analysis job and return its card, share link and prompt. Also
/// the whole of `--job`: a run that outlived the wait is picked up by its id
/// instead of being uploaded and paid for again.
fn collect_job(
    auth: &AuthMode,
    job_id: &str,
    // The share link's scope and lifetime; None mints no link.
    share_scope: Option<&ShareSpec>,
    quiet: bool,
    prompt_scope: &str,
) -> Result<(Value, Option<String>, Option<String>)> {
    let job = poll_job(auth, job_id, prompt_scope, quiet)?;
    let card = job
        .get("reportCard")
        .cloned()
        .context("the analysis finished without producing a report card")?;
    let prompt = job
        .get("remediationPrompt")
        .and_then(Value::as_str)
        .map(str::to_string);

    let share_url = if let Some(spec) = share_scope {
        mint_share(auth, job_id, spec).unwrap_or(None)
    } else {
        None
    };

    Ok((card, share_url, prompt))
}

/// A remediation prompt built from a card, for `--offline` (or a platform that
/// does not return one). Lists every finding with its evidence and fix and
/// every outstanding checklist item, then the loop an agent runs.
fn offline_prompt(card: &Value, offline: bool) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let overall = card.get("overall").and_then(Value::as_u64).unwrap_or(0);
    let _ = writeln!(
        out,
        "Harden this repository against its ForkLaunch report card{}.",
        if offline {
            " (offline: deterministic wiring checks only)"
        } else {
            ""
        }
    );
    let _ = writeln!(
        out,
        "Baseline: {overall}/100. {}",
        card.get("headline").and_then(Value::as_str).unwrap_or("")
    );
    if let Some(caveat) = card.get("caveat").and_then(Value::as_str) {
        let _ = writeln!(out, "Caveat: {caveat}");
    }
    let _ = writeln!(
        out,
        "\nLOOP\n\
         1. Fix the findings below in severity order. Inspect the code before accepting a finding, \
         fix every place a shared cause appears, and add a test for each fix.\n\
         2. After each batch run `forklaunch score --offline --json` (fast, free, deterministic) and \
         confirm the finding is gone. A score that does not move means the fix did not take effect.\n\
         3. When the offline checks are clean, run `forklaunch score --prompt --no-share` for the full \
         assessment (every category, judged criteria) and continue from the prompt it prints. The \
         offline score covers only the deterministic checks; do not stop at it.\n\
         4. Never weaken a control, suppress a finding or remove functionality to raise the score."
    );

    let severity_rank = |s: &str| match s {
        "critical" => 0,
        "high" => 1,
        "medium" => 2,
        "low" => 3,
        _ => 4,
    };
    let mut findings: Vec<(String, &Value)> = Vec::new();
    let mut outstanding: Vec<(String, &Value)> = Vec::new();
    if let Some(dimensions) = card.get("dimensions").and_then(Value::as_object) {
        for (rail, dim) in dimensions {
            for f in dim
                .get("findings")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                findings.push((rail.clone(), f));
            }
            for item in dim
                .get("items")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if matches!(
                    item.get("status").and_then(Value::as_str),
                    Some("unmet" | "pending" | "unassessed")
                ) {
                    outstanding.push((rail.clone(), item));
                }
            }
        }
    }
    findings.sort_by_key(|(_, f)| {
        severity_rank(f.get("severity").and_then(Value::as_str).unwrap_or(""))
    });

    let _ = writeln!(out, "\nFINDINGS");
    if findings.is_empty() {
        let _ = writeln!(out, "- None from these checks.");
    }
    let text = |v: &Value, key: &str| v.get(key).and_then(Value::as_str).unwrap_or("").to_string();
    // Identical findings (same rail, title, evidence) collapse into one line
    // with a count, so repeated per-field hits do not bury the rest.
    let mut grouped: Vec<(&String, &Value, usize)> = Vec::new();
    for (rail, f) in &findings {
        match grouped.iter_mut().find(|(r, g, _)| {
            *r == rail
                && text(g, "title") == text(f, "title")
                && text(g, "detail") == text(f, "detail")
        }) {
            Some(entry) => entry.2 += 1,
            None => grouped.push((rail, f, 1)),
        }
    }
    for (rail, f, count) in &grouped {
        let times = if *count > 1 {
            format!(" (x{count})")
        } else {
            String::new()
        };
        let _ = writeln!(
            out,
            "- [{rail}; {}] {}{times}",
            text(f, "severity"),
            text(f, "title")
        );
        let detail = text(f, "detail");
        if !detail.is_empty() {
            let _ = writeln!(out, "  Evidence: {detail}");
        }
        let fix = text(f, "fix");
        let _ = writeln!(
            out,
            "  Remediation: {}",
            if fix.is_empty() {
                "Inspect the cited code, find the root cause and repair it with a regression test."
            } else {
                &fix
            }
        );
    }

    let _ = writeln!(out, "\nOUTSTANDING CHECKLIST ITEMS");
    if outstanding.is_empty() {
        let _ = writeln!(out, "- None.");
    }
    for (rail, item) in &outstanding {
        let _ = writeln!(
            out,
            "- [{rail}] {}: {}",
            text(item, "label"),
            text(item, "status")
        );
        let detail = text(item, "detail");
        if !detail.is_empty() {
            let _ = writeln!(out, "  Evidence: {detail}");
        }
    }
    out
}

/// Poll until the job reaches a terminal state.
/// The job status path, asking for the prompt in a scope. The default scope sends no
/// parameter, so a platform that predates scopes is asked exactly what it was before.
fn job_path(job_id: &str, prompt_scope: &str) -> String {
    if prompt_scope == "not-met" {
        format!("/job/{job_id}")
    } else {
        format!("/job/{job_id}?promptScope={prompt_scope}")
    }
}

fn poll_job(auth: &AuthMode, job_id: &str, prompt_scope: &str, quiet: bool) -> Result<Value> {
    let started = Instant::now();
    let mut last_status = String::new();
    let mut transient_failures = 0u32;

    loop {
        if started.elapsed() > POLL_TIMEOUT {
            anyhow::bail!(
                "analysis did not finish within {} minutes. It is still running on the server: pick \
                 it up with `forklaunch score --job {job_id}`, or stop it with \
                 `forklaunch score --cancel {job_id}`.",
                POLL_TIMEOUT.as_secs() / 60
            );
        }

        // The job keeps running on the server whatever happens to one status
        // request, so a dropped connection, a timeout or a proxy 502/503/504
        // (the service is busy while it scores, or restarting) is retried
        // rather than abandoning the run.
        let response = match get_with_auth(auth, &studio_url(&job_path(job_id, prompt_scope))) {
            Ok(response) if is_transient_status(response.status().as_u16()) => {
                transient_failures += 1;
                if transient_failures > MAX_TRANSIENT_POLL_FAILURES {
                    let status = response.status().as_u16();
                    let text = response.text().unwrap_or_default();
                    return Err(api_error(status, &text));
                }
                std::thread::sleep(POLL_INTERVAL);
                continue;
            }
            Ok(response) => response,
            Err(error) => {
                transient_failures += 1;
                if transient_failures > MAX_TRANSIENT_POLL_FAILURES {
                    return Err(error.context("lost contact with the analysis API"));
                }
                std::thread::sleep(POLL_INTERVAL);
                continue;
            }
        };
        transient_failures = 0;
        let http_status = response.status();
        if !http_status.is_success() {
            let text = response.text().unwrap_or_default();
            return Err(api_error(http_status.as_u16(), &text));
        }

        let job: Value = response.json().context("could not read the job status")?;
        let status = job.get("status").and_then(Value::as_str).unwrap_or("");

        match status {
            "done" => return Ok(job),
            "error" => {
                let message = job
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("the analysis failed without a reason");
                anyhow::bail!("analysis failed: {message}");
            }
            other => {
                if !quiet && other != last_status {
                    println!("  {} {other}…", dim("→"));
                    last_status = other.to_string();
                }
            }
        }

        std::thread::sleep(POLL_INTERVAL);
    }
}

/// The cancel route for a job id. Job ids are v4 UUIDs; anything else is
/// refused here rather than spliced into the request path.
fn cancel_path(job_id: &str) -> Result<String> {
    let id = job_id.trim();
    let valid = id.len() == 36
        && id.char_indices().all(|(i, c)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                c == '-'
            } else {
                c.is_ascii_hexdigit()
            }
        });
    if !valid {
        anyhow::bail!("{job_id} is not an analysis job id");
    }
    Ok(format!("/job/{}/cancel", id.to_ascii_lowercase()))
}

/// What the cancel route's answer means for the person who asked.
fn cancel_outcome(job_id: &str, status: u16, body: &str) -> Result<String> {
    let reason = || {
        serde_json::from_str::<Value>(body)
            .ok()
            .and_then(|v| v.get("error").and_then(Value::as_str).map(str::to_string))
    };
    match status {
        200..=299 => Ok(format!(
            "Cancelled analysis {job_id}. Nothing was recorded and its uploaded source was \
             deleted."
        )),
        404 => anyhow::bail!(
            "no analysis job {job_id} in your organization. Check the id, and that you are \
             signed in to the organization that started it (`forklaunch whoami`)."
        ),
        403 => anyhow::bail!(
            "{}",
            reason().unwrap_or_else(|| {
                "only the person who started this analysis, or an admin of your organization, \
                 can cancel it."
                    .to_string()
            })
        ),
        409 => anyhow::bail!(
            "analysis {job_id} has already finished, so there is nothing to cancel. Read its \
             card with `forklaunch score --job {job_id}`."
        ),
        _ => Err(api_error(status, body)),
    }
}

/// `--cancel`: stop a queued or running analysis on the platform.
fn cancel_job(auth: &AuthMode, job_id: &str, json_out: bool) -> Result<()> {
    let path = cancel_path(job_id)?;
    let response = post_with_auth(auth, &studio_url(&path), json!({}))
        .context("could not reach the analysis API")?;
    let status = response.status().as_u16();
    let body = response.text().unwrap_or_default();
    let message = cancel_outcome(job_id, status, &body)?;
    if json_out {
        println!(
            "{}",
            serde_json::from_str::<Value>(&body).unwrap_or_else(|_| json!({ "jobId": job_id }))
        );
    } else {
        println!();
        println!("  {message}");
        println!();
    }
    Ok(())
}

/// How long a share link lives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShareExpiry {
    /// The platform's default for the scope.
    Default,
    /// A number of days (the platform caps it: 365 for scores, 30 for full).
    Days(u32),
    /// No end date: a scores link that works until it is revoked.
    Never,
}

/// `--share-expires`: `never`, or a whole number of days from 1 to 365.
fn parse_share_expiry(value: &str) -> std::result::Result<ShareExpiry, String> {
    let value = value.trim();
    if value.eq_ignore_ascii_case("never") {
        return Ok(ShareExpiry::Never);
    }
    match value.parse::<u32>() {
        Ok(days) if (1..=365).contains(&days) => Ok(ShareExpiry::Days(days)),
        _ => Err("expected `never` or a number of days from 1 to 365".to_string()),
    }
}

/// What a share link shows and how long it lives.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ShareSpec {
    scope: String,
    expires: ShareExpiry,
}

impl ShareSpec {
    /// A full link carries findings and code and always expires; refuse
    /// `never` for it here rather than send a request the platform refuses.
    fn new(scope: &str, expires: ShareExpiry) -> Result<Self> {
        if scope == "full" && expires == ShareExpiry::Never {
            anyhow::bail!(
                "a full report link always expires (at most 30 days). Only a scores link \
                 (--share scores) can be made permanent with --share-expires never."
            );
        }
        Ok(Self {
            scope: scope.to_string(),
            expires,
        })
    }
}

/// The card a share link is made for.
enum ShareSource<'a> {
    /// The card of an analysis job the caller holds.
    Job(&'a str),
    /// The card behind one of the caller's own share links (its token).
    Link(&'a str),
}

/// Mint a revocable share link. Best-effort: a scored card the caller can see
/// is worth more than an error because the link step failed.
fn mint_share(auth: &AuthMode, job_id: &str, spec: &ShareSpec) -> Result<Option<String>> {
    let response = post_with_auth(
        auth,
        &studio_url("/share"),
        share_request(ShareSource::Job(job_id), spec),
    )?;
    if !response.status().is_success() {
        return Ok(None);
    }
    let body: Value = response.json()?;
    Ok(share_url_of(&body))
}

fn share_url_of(body: &Value) -> Option<String> {
    body.get("sharePath")
        .and_then(Value::as_str)
        .map(|path| format!("{}{}", get_platform_ui_url(), path))
}

/// The share request. `scores` is the redacted card (scores, counts and
/// requirement titles); `full` is the card its owner sees, findings and data
/// flows included, which the platform expires sooner and never makes
/// permanent.
fn share_request(source: ShareSource<'_>, spec: &ShareSpec) -> Value {
    let mut body = match source {
        ShareSource::Job(job_id) => json!({ "jobId": job_id, "scope": spec.scope }),
        ShareSource::Link(token) => json!({ "fromShare": token, "scope": spec.scope }),
    };
    match spec.expires {
        ShareExpiry::Default => {}
        ShareExpiry::Days(days) => body["ttlDays"] = json!(days),
        ShareExpiry::Never => body["noExpiry"] = json!(true),
    }
    body
}

/// The token in a share link: the last path segment of a
/// `https://forklaunch.com/report-card/<token>` URL, or the token itself.
/// (A `/report-card/<application id>` badge page is not a share link; its id
/// is refused by the platform as an unknown token.)
fn share_token(link: &str) -> Result<String> {
    let trimmed = link.trim();
    let path = trimmed
        .split(['?', '#'])
        .next()
        .unwrap_or_default()
        .trim_end_matches('/');
    let token = path.rsplit('/').next().unwrap_or_default();
    // Share tokens are v4 UUIDs.
    let valid = token.len() == 36
        && token.char_indices().all(|(i, c)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                c == '-'
            } else {
                c.is_ascii_hexdigit()
            }
        });
    if !valid {
        anyhow::bail!("{link} is not a report card share link or token");
    }
    Ok(token.to_string())
}

/// `--reshare`: a new link to the card behind one of the caller's own links,
/// without scoring again. Unlike the link minted after a score, failure here
/// is the whole command, so it is reported rather than swallowed.
fn reshare(
    auth: &AuthMode,
    link: &str,
    spec: &ShareSpec,
    json_out: bool,
    pretty: bool,
) -> Result<()> {
    let token = share_token(link)?;
    let response = post_with_auth(
        auth,
        &studio_url("/share"),
        share_request(ShareSource::Link(&token), spec),
    )
    .context("could not reach the analysis API")?;
    let status = response.status().as_u16();
    if status == 404 {
        anyhow::bail!(
            "no share link {token} that you can manage. Sign in to the account (and \
             organization) that made it: `forklaunch login`."
        );
    }
    if !response.status().is_success() {
        let body = response.text().unwrap_or_default();
        return Err(api_error(status, &body));
    }
    let body: Value = response.json().context("could not read the new link")?;
    let url = share_url_of(&body).context("the platform returned no link")?;
    if json_out {
        let out = json!({
            "shareUrl": url,
            "token": body.get("token"),
            "scope": body.get("scope"),
            "expiresAt": body.get("expiresAt"),
            "permanent": body.get("permanent"),
            "applicationId": body.get("applicationId"),
            "cardId": body.get("cardId"),
        });
        println!(
            "{}",
            if pretty {
                serde_json::to_string_pretty(&out)?
            } else {
                serde_json::to_string(&out)?
            }
        );
        return Ok(());
    }
    let expiry = match body.get("expiresAt").and_then(Value::as_str) {
        Some(at) => format!("expires {at}"),
        None => "no expiry: works until you revoke it".to_string(),
    };
    println!();
    println!("  {}", bold(&format!("Report card: {url}")));
    println!(
        "  {}",
        dim(&format!(
            "{} link, {expiry}. Revoke it from the report's share panel.",
            spec.scope
        ))
    );
    if let (Some(app), Some(card)) = (
        body.get("applicationId").and_then(Value::as_str),
        body.get("cardId").and_then(Value::as_str),
    ) {
        println!("  {}", dim(&format!("Card {card} (application {app})")));
    }
    println!();
    Ok(())
}

/// Turn the API's status codes into something a person can act on. The tiering
/// (anonymous → sign in → free tier → credits) is invisible from a raw 401/402.
fn api_error(status: u16, body: &str) -> anyhow::Error {
    match status {
        401 => anyhow::anyhow!(
            "not signed in. Run `forklaunch login`, or use `forklaunch score --offline` for the \
             deterministic checks without an account."
        ),
        402 => anyhow::anyhow!(
            "analysis credits exhausted for this account. Add credits, or use \
             `forklaunch score --offline` for the deterministic checks."
        ),
        413 => anyhow::anyhow!(
            "the workspace archive was rejected as too large. Exclude generated directories or \
             score a narrower path with --path."
        ),
        _ => anyhow::anyhow!("analysis API returned {status} — {body}"),
    }
}

/// Terminal rendering. Default output, because a wall of JSON is not an answer
/// to "how ready is this" — the checklist and the unmet items are.
fn print_summary(card: &Value) {
    print!("{}", render_summary(card));
}

/// Built as a string rather than printed directly so the rendering rules below
/// — which are the whole point of this command's default output — can be
/// asserted rather than eyeballed.
/// A 0-100 score as the card stores it: a whole number or a decimal (a
/// category averages its items, e.g. 83.3). Rounded for display; `None` when
/// absent or not a number.
fn score_of(value: Option<&Value>) -> Option<u64> {
    value
        .and_then(Value::as_f64)
        .filter(|score| score.is_finite())
        .map(|score| score.clamp(0.0, 100.0).round() as u64)
}

fn render_summary(card: &Value) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();

    let overall = score_of(card.get("overall")).unwrap_or(0);
    let _ = writeln!(out);
    let _ = writeln!(out, "  {}  {}/100", bold("Enterprise Readiness"), overall);
    if let Some(headline) = card.get("headline").and_then(Value::as_str) {
        let _ = writeln!(out, "  {}", dim(headline));
    }
    let _ = writeln!(out);

    if let Some(dimensions) = card.get("dimensions").and_then(Value::as_object) {
        let mut keys: Vec<&String> = dimensions.keys().collect();
        keys.sort();
        for key in keys {
            let rail = &dimensions[key];
            let label = {
                let mut c = key.chars();
                match c.next() {
                    Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
                    None => key.clone(),
                }
            };

            // `pending` marks a category with items still undecided. It can
            // still carry a score from the items that were decided (93.8);
            // a pending category whose score is missing or the 0 placeholder
            // was not assessed at all.
            let pending = rail
                .get("pending")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let score = match score_of(rail.get("score")) {
                Some(score) if !(pending && score == 0) => score,
                _ => {
                    let _ = writeln!(out, "  {:<16} {}", label, dim("not assessed"));
                    continue;
                }
            };
            let items = rail.get("items").and_then(Value::as_array);

            // A rail can score 100 and still have unmet items: only findings
            // cost points, and an `info` finding costs none. A bare "100/100"
            // therefore reads as "nothing left to do" on an app that has work
            // left — and it is the number a non-technical reader takes away.
            // So the outstanding count travels with the score, always.
            // `pending` counts too: an item a check flagged for review is not
            // done, whatever the score says.
            let outstanding = items
                .map(|items| {
                    items
                        .iter()
                        .filter(|item| {
                            matches!(
                                item.get("status").and_then(Value::as_str),
                                Some("unmet" | "pending" | "unassessed")
                            )
                        })
                        .count()
                })
                .unwrap_or(0);
            if outstanding > 0 {
                let _ = writeln!(
                    out,
                    "  {:<16} {}/100  {}",
                    label,
                    score,
                    dim(&format!(
                        "({} item{} outstanding)",
                        outstanding,
                        if outstanding == 1 { "" } else { "s" }
                    ))
                );
            } else {
                let _ = writeln!(out, "  {:<16} {}/100", label, score);
            }

            if let Some(items) = items {
                for item in items.iter().take(8) {
                    let marker = match item.get("status").and_then(Value::as_str) {
                        Some("met") => "+",
                        Some("pending") => "?",
                        _ => "-",
                    };
                    let text = item.get("label").and_then(Value::as_str).unwrap_or("");
                    // Nothing to read is not a pass: say so on the line, since
                    // "-" alone reads as a failed check.
                    // An item can also be unassessed because what there is to
                    // check is in a Rust service the checks cannot decide yet;
                    // its detail says so, and "nothing to check" would not be true.
                    let about_rust = item
                        .get("detail")
                        .and_then(Value::as_str)
                        .is_some_and(|detail| detail.contains("Rust "));
                    let note = match item.get("status").and_then(Value::as_str) {
                        Some("unassessed") if about_rust => {
                            dim("  (not decided for Rust services yet: scores 0)")
                        }
                        Some("unassessed") => dim("  (nothing to check: scores 0)"),
                        _ => String::new(),
                    };
                    let _ = writeln!(out, "      {} {}{}", marker, text, note);
                }
            }
            if let Some(findings) = rail.get("findings").and_then(Value::as_array)
                && !findings.is_empty()
            {
                // The same check firing once per module produces N identical
                // titles. Listing "7 finding(s)" for one repeated problem
                // overstates the work; collapse them and say how many times.
                let mut unique: Vec<(&str, usize)> = Vec::new();
                for finding in findings {
                    let title = finding.get("title").and_then(Value::as_str).unwrap_or("");
                    match unique.iter_mut().find(|(seen, _)| *seen == title) {
                        Some((_, count)) => *count += 1,
                        None => unique.push((title, 1)),
                    }
                }
                let _ = writeln!(
                    out,
                    "      {}",
                    dim(&format!(
                        "{} finding(s){}",
                        unique.len(),
                        if unique.len() == findings.len() {
                            String::new()
                        } else {
                            format!(", {} total", findings.len())
                        }
                    ))
                );
                for (title, count) in unique.iter().take(5) {
                    if title.is_empty() {
                        continue;
                    }
                    let suffix = if *count > 1 {
                        format!(" (×{count})")
                    } else {
                        String::new()
                    };
                    let _ = writeln!(out, "        {}", dim(&format!("{title}{suffix}")));
                }
            }
            let _ = writeln!(out);
        }
    }

    if let Some(caveat) = card.get("caveat").and_then(Value::as_str) {
        let _ = writeln!(out, "  {}", dim(caveat));
        let _ = writeln!(out);
    }

    // The card comes back as soon as it is scored; the source review (data
    // flows, packages, known vulnerabilities) may still be running. Say so:
    // their absence from a finished-looking report otherwise reads as "none".
    let review_note = match card
        .pointer("/deferredSourceReview/status")
        .and_then(Value::as_str)
    {
        Some("pending") => Some(
            "Source review still running: data flows, packages and known \
             vulnerabilities are added to this report card on the dashboard when it \
             finishes. The scores and findings above are final.",
        ),
        Some("failed") => Some(
            "The source review did not finish, so this report has no data flows or \
             known vulnerabilities. Scores and findings are not affected. Run the \
             score again to review the source.",
        ),
        _ => None,
    };
    if let Some(note) = review_note {
        let _ = writeln!(out, "  {}", dim(note));
        let _ = writeln!(out);
    }

    out
}

fn bold(s: &str) -> String {
    format!("\x1b[1m{s}\x1b[0m")
}

fn dim(s: &str) -> String {
    format!("\x1b[2m{s}\x1b[0m")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_shows_decimal_scores_and_scores_of_incomplete_categories() {
        let card = serde_json::json!({
            "overall": 93,
            "dimensions": {
                "governance": { "score": 83.3, "pending": false, "items": [] },
                "compliance": { "score": 93.8, "pending": true, "items": [] },
                "security": { "pending": true, "items": [] }
            }
        });
        let text = render_summary(&card);
        assert!(text.contains("83/100"), "{text}");
        assert!(text.contains("94/100"), "{text}");
        assert!(!text.contains(" 0/100"), "{text}");
        assert!(text.contains("not assessed"), "{text}");
    }

    #[test]
    fn gateway_errors_are_transient_and_handler_errors_are_not() {
        for status in [502, 503, 504] {
            assert!(is_transient_status(status), "{status}");
        }
        for status in [400, 401, 402, 403, 404, 500] {
            assert!(!is_transient_status(status), "{status}");
        }
    }

    #[test]
    fn auth_failures_explain_the_tier_rather_than_the_status_code() {
        // A raw 401/402 tells the caller nothing about the anonymous → signed-in
        // → free-tier → credits ladder, and both have an offline escape hatch
        // worth naming at the point of failure.
        let unauthorised = api_error(401, "{}").to_string();
        assert!(unauthorised.contains("forklaunch login"), "{unauthorised}");
        assert!(unauthorised.contains("--offline"), "{unauthorised}");

        let payment = api_error(402, "{}").to_string();
        assert!(payment.contains("credits"), "{payment}");
        assert!(payment.contains("--offline"), "{payment}");
    }

    #[test]
    fn an_unexpected_status_keeps_the_body_rather_than_swallowing_it() {
        let err = api_error(500, "boom").to_string();
        assert!(err.contains("500"), "{err}");
        assert!(err.contains("boom"), "{err}");
    }

    #[test]
    fn the_studio_path_matches_what_the_dashboard_calls() {
        // The client hits `${STUDIO_API_URL}/studio-orchestrator/analysis/...`;
        // a mismatch here 404s against a service that is up and healthy.
        assert!(studio_url("/zip").ends_with("/studio-orchestrator/analysis/zip"));
        assert!(studio_url("/share").ends_with("/studio-orchestrator/analysis/share"));
    }

    #[test]
    fn cancel_posts_to_the_jobs_own_cancel_route() {
        assert_eq!(
            studio_url(&cancel_path("0F8FAD5B-D9CB-469F-A165-70867728950E").unwrap()),
            format!(
                "{}/studio-orchestrator/analysis/job/0f8fad5b-d9cb-469f-a165-70867728950e/cancel",
                get_studio_orchestrator_api_url()
            )
        );
        for bad in [
            "",
            "../share",
            "0f8fad5b-d9cb-469f-a165-70867728950e/x",
            "not-a-job",
        ] {
            assert!(cancel_path(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn cancel_answers_say_what_happened() {
        let id = "0f8fad5b-d9cb-469f-a165-70867728950e";
        assert!(
            cancel_outcome(id, 200, "{}")
                .unwrap()
                .starts_with("Cancelled analysis")
        );
        let not_found = cancel_outcome(id, 404, "").unwrap_err().to_string();
        assert!(not_found.contains("no analysis job"), "{not_found}");
        let refused = cancel_outcome(id, 403, r#"{"error":"Only the person who started it."}"#)
            .unwrap_err()
            .to_string();
        assert_eq!(refused, "Only the person who started it.");
        let finished = cancel_outcome(id, 409, "").unwrap_err().to_string();
        assert!(finished.contains("already finished"), "{finished}");
        let signed_out = cancel_outcome(id, 401, "").unwrap_err().to_string();
        assert!(signed_out.contains("not signed in"), "{signed_out}");
    }

    #[test]
    fn cancel_stands_alone() {
        // The binary gives the root command its version; standing alone it needs one.
        let command = ScoreCommand::new().command().version("0.0.0");
        assert!(
            command
                .clone()
                .try_get_matches_from(["score", "--cancel", "x", "--job", "y"])
                .is_err()
        );
        assert!(
            command
                .try_get_matches_from(["score", "--cancel", "0f8fad5b-d9cb-469f-a165-70867728950e"])
                .is_ok()
        );
    }

    #[test]
    fn the_prompt_scope_rides_on_the_job_poll_only_when_asked() {
        assert_eq!(job_path("j1", "not-met"), "/job/j1");
        assert_eq!(job_path("j1", "undecided"), "/job/j1?promptScope=undecided");
        assert_eq!(job_path("j1", "both"), "/job/j1?promptScope=both");
    }

    #[test]
    fn a_card_scored_before_its_source_review_says_the_review_is_still_running() {
        let card = |status: &str| {
            json!({
                "overall": 72,
                "deferredSourceReview": { "reviewKey": "k", "status": status }
            })
        };
        let pending = render_summary(&card("pending"));
        assert!(pending.contains("Source review still running"));
        assert!(pending.contains("scores and findings above are final"));
        assert!(render_summary(&card("failed")).contains("source review did not finish"));
        // Finished, or a card that never deferred: nothing to add.
        for quiet in [card("complete"), json!({ "overall": 72 })] {
            let out = render_summary(&quiet);
            assert!(!out.contains("ource review"), "{out}");
        }
    }

    #[test]
    fn summary_renders_a_card_without_panicking_on_missing_fields() {
        // The API's response is untyped (`unknownSchema`), so the renderer has
        // to tolerate a card that omits anything.
        print_summary(&json!({}));
        print_summary(&json!({
            "overall": 72,
            "dimensions": { "security": { "score": 80, "items": [], "findings": [] } }
        }));
    }

    /// The scaffold case: a perfect rail with work still on it. Only findings
    /// cost points and an `info` finding costs none, so 100 alongside an unmet
    /// item is arithmetically correct and, unqualified, misleading.
    #[test]
    fn a_perfect_rail_still_reports_its_unmet_items() {
        let rendered = render_summary(&json!({
            "overall": 100,
            "dimensions": {
                "compliance": {
                    "score": 100,
                    "items": [
                        { "status": "met", "label": "Sensitive fields are encrypted at rest" },
                        { "status": "pending", "label": "Sensitive data is identified and handled according to its sensitivity" }
                    ],
                    "findings": []
                }
            }
        }));
        assert!(rendered.contains("100/100"), "{rendered}");
        assert!(rendered.contains("1 item outstanding"), "{rendered}");
        assert!(
            rendered.contains("? Sensitive data is identified"),
            "a review item must not render as met or failed: {rendered}"
        );
    }

    #[test]
    fn a_rail_with_nothing_outstanding_says_nothing_extra() {
        let rendered = render_summary(&json!({
            "overall": 100,
            "dimensions": {
                "security": {
                    "score": 100,
                    "items": [{ "status": "met", "label": "One customer cannot see or change another customer\u{2019}s data" }],
                    "findings": []
                }
            }
        }));
        assert!(!rendered.contains("outstanding"), "{rendered}");
    }

    /// One check firing once per module is one problem, not seven. Reporting
    /// the raw count overstates the work and buries what the problem is.
    #[test]
    fn repeated_findings_collapse_to_one_line_with_a_count() {
        let repeated: Vec<serde_json::Value> = (0..7)
            .map(|_| json!({ "title": "Sensitive fields are classified (iam)" }))
            .collect();
        let rendered = render_summary(&json!({
            "overall": 100,
            "dimensions": {
                "compliance": { "score": 100, "items": [], "findings": repeated }
            }
        }));
        assert!(rendered.contains("1 finding(s), 7 total"), "{rendered}");
        assert!(rendered.contains("(×7)"), "{rendered}");
    }

    #[test]
    fn distinct_findings_are_not_collapsed() {
        let rendered = render_summary(&json!({
            "overall": 60,
            "dimensions": {
                "compliance": {
                    "score": 60,
                    "items": [],
                    "findings": [
                        { "title": "Field encryptor is not registered" },
                        { "title": "Retention policies are missing" }
                    ]
                }
            }
        }));
        assert!(rendered.contains("2 finding(s)"), "{rendered}");
        // Nothing was collapsed, so there is no "of N" tail to add.
        assert!(!rendered.contains("total"), "{rendered}");
    }

    /// A rail the CLI cannot judge must stay "not assessed" — never 0/100, and
    /// never carry an outstanding count it did not compute.
    /// The link's scope is sent as chosen: the platform treats anything but
    /// exactly "full" as the redacted card.
    #[test]
    fn the_share_request_carries_its_scope() {
        let full = ShareSpec::new("full", ShareExpiry::Default).unwrap();
        let scores = ShareSpec::new("scores", ShareExpiry::Default).unwrap();
        assert_eq!(
            share_request(ShareSource::Job("j1"), &full)["scope"],
            "full"
        );
        assert_eq!(
            share_request(ShareSource::Job("j1"), &scores)["scope"],
            "scores"
        );
        assert_eq!(share_request(ShareSource::Job("j1"), &full)["jobId"], "j1");
        // The platform default applies when no lifetime is given.
        let body = share_request(ShareSource::Job("j1"), &scores);
        assert!(body.get("ttlDays").is_none() && body.get("noExpiry").is_none());
    }

    #[test]
    fn share_expires_takes_never_or_days() {
        assert_eq!(parse_share_expiry("never"), Ok(ShareExpiry::Never));
        assert_eq!(parse_share_expiry("NEVER"), Ok(ShareExpiry::Never));
        assert_eq!(parse_share_expiry("7"), Ok(ShareExpiry::Days(7)));
        assert_eq!(parse_share_expiry("365"), Ok(ShareExpiry::Days(365)));
        for bad in ["0", "366", "-1", "forever", "", "7d"] {
            assert!(parse_share_expiry(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_permanent_link_is_a_scores_link() {
        let never = ShareSpec::new("scores", ShareExpiry::Never).unwrap();
        let body = share_request(ShareSource::Job("j1"), &never);
        assert_eq!(body["noExpiry"], true);
        assert!(body.get("ttlDays").is_none());
        let days = ShareSpec::new("scores", ShareExpiry::Days(90)).unwrap();
        assert_eq!(share_request(ShareSource::Job("j1"), &days)["ttlDays"], 90);
        // A full link carries findings and code: it always expires.
        assert!(ShareSpec::new("full", ShareExpiry::Never).is_err());
        assert!(ShareSpec::new("full", ShareExpiry::Days(7)).is_ok());
    }

    #[test]
    fn reshare_names_the_link_not_a_job() {
        let never = ShareSpec::new("scores", ShareExpiry::Never).unwrap();
        let body = share_request(ShareSource::Link("tok-1"), &never);
        assert_eq!(body["fromShare"], "tok-1");
        assert!(body.get("jobId").is_none());
        assert_eq!(body["noExpiry"], true);
    }

    #[test]
    fn a_share_link_or_its_token_names_the_token() {
        let token = "00000000-0000-4000-8000-000000000001";
        for link in [
            token.to_string(),
            format!("https://forklaunch.com/report-card/{token}"),
            format!("https://forklaunch.com/report-card/{token}/"),
            format!("https://forklaunch.com/report-card/{token}?utm=x#top"),
            format!("  {token}\n"),
        ] {
            assert_eq!(share_token(&link).unwrap(), token, "{link}");
        }
        for bad in [
            "",
            "https://forklaunch.com/report-card/",
            "a b",
            "../x?",
            "00000000-0000-4000-8000-00000000000",
        ] {
            assert!(share_token(bad).is_err(), "{bad}");
        }
    }

    /// A folder with no manifest is named after its directory.
    #[test]
    fn an_unmanifested_folder_is_named_after_its_directory() {
        assert_eq!(
            unmanifested_app_name(Path::new("/tmp/Loan Desk_v2")),
            "loan-desk-v2"
        );
        assert_eq!(unmanifested_app_name(Path::new("/")), "app");
    }

    /// An item the checks had nothing to read for is outstanding and says why
    /// on its own line: a bare "-" would read as a failed check.
    #[test]
    fn an_unassessed_item_is_outstanding_and_explained() {
        let card = json!({
            "overall": 0,
            "dimensions": { "security": { "score": 0, "items": [
                { "status": "unassessed", "label": "Every endpoint requires sign-in" }
            ]}}
        });
        let rendered = render_summary(&card);
        assert!(rendered.contains("1 item outstanding"), "{rendered}");
        assert!(
            rendered.contains("nothing to check: scores 0"),
            "{rendered}"
        );
    }

    #[test]
    fn an_item_undecided_for_a_rust_service_does_not_claim_nothing_to_check() {
        let card = json!({
            "overall": 0,
            "dimensions": { "governance": { "score": 0, "items": [
                { "status": "unassessed", "label": "Users can request data export and erasure",
                  "detail": "Classified entities are declared in Rust services, and the offline erasure check only looks for the TypeScript ComplianceDataService." }
            ]}}
        });
        let rendered = render_summary(&card);
        assert!(
            rendered.contains("not decided for Rust services yet: scores 0"),
            "{rendered}"
        );
        assert!(!rendered.contains("nothing to check"), "{rendered}");
    }

    #[test]
    fn a_pending_rail_is_not_given_a_score() {
        let rendered = render_summary(&json!({
            "overall": 100,
            "dimensions": { "governance": { "score": 0, "pending": true } }
        }));
        assert!(rendered.contains("not assessed"), "{rendered}");
        // Asserted on the rail's own line: the overall header legitimately
        // reads "100/100", which contains "0/100" as a substring.
        let governance_line = rendered
            .lines()
            .find(|line| line.contains("Governance"))
            .expect("governance rail should render");
        assert!(!governance_line.contains("/100"), "{governance_line}");
        assert!(
            !governance_line.contains("outstanding"),
            "{governance_line}"
        );
    }
}

#[cfg(test)]
mod prompt_tests {
    use serde_json::json;

    use super::offline_prompt;

    fn card() -> serde_json::Value {
        json!({
            "overall": 72,
            "headline": "demo",
            "dimensions": {
                "security": {
                    "findings": [
                        {"severity": "high", "title": "Tenant filter", "detail": "worker.ts lacks setupTenantFilter", "fix": "Call setupTenantFilter."},
                        {"severity": "critical", "title": "Direct AI provider", "detail": "src/ai.ts imports openai", "fix": "Use createModelGatewayClient."}
                    ],
                    "items": [{"label": "Encryption at rest", "status": "unmet", "detail": "no key"}]
                },
                "compliance": {
                    "findings": [
                        {"severity": "info", "title": "Classify fields", "detail": "same"},
                        {"severity": "info", "title": "Classify fields", "detail": "same"}
                    ],
                    "items": [{"label": "Audit log", "status": "met"}]
                }
            }
        })
    }

    #[test]
    fn prompt_carries_loop_evidence_and_fixes_in_severity_order() {
        let p = offline_prompt(&card(), true);
        assert!(p.contains("Baseline: 72/100"));
        assert!(p.contains("forklaunch score --offline --json"));
        assert!(p.contains("forklaunch score --prompt --no-share"));
        assert!(p.contains("Remediation: Use createModelGatewayClient."));
        assert!(p.contains("Evidence: worker.ts lacks setupTenantFilter"));
        assert!(p.find("Direct AI provider").unwrap() < p.find("Tenant filter").unwrap());
        assert!(p.contains("Encryption at rest: unmet"));
        assert!(!p.contains("Audit log"));
    }

    #[test]
    fn identical_findings_collapse_with_a_count() {
        let p = offline_prompt(&card(), true);
        assert_eq!(p.matches("Classify fields").count(), 1);
        assert!(p.contains("Classify fields (x2)"));
        assert!(p.contains("Remediation: Inspect the cited code"));
    }
}
