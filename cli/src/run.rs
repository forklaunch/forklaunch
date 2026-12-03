//! `forklaunch run` and `forklaunch shell`: one command, or one interactive
//! shell, in a throwaway copy of a component with its environment's real
//! settings.
//!
//! Example: the booking app's `api` sleeps between requests (scale to zero),
//! and its owner needs to run `pnpm reencrypt:dry-run` against production. The
//! settings (database address, encryption key, other secrets) are assembled
//! by the platform at deploy time and are not readable from AWS afterwards.
//! `forklaunch run api --environment production --yes -- pnpm reencrypt:dry-run`
//! asks the platform to start one extra container from the release's image,
//! with exactly those settings, in the environment's own network. It never
//! receives traffic, prints the command's output here, and exits with the
//! command's exit code. The container is then stopped and removed.
//!
//! Both commands need a signed-in session: the platform checks the
//! `environment:run` / `environment:shell` permission on every request.
//!
//! In an environment that requires deployment approval, the run (or shell)
//! waits until a different admin approves it in the dashboard; the CLI says so
//! and keeps waiting (`--detach` prints the run id and returns). A detached
//! run is looked at later with `forklaunch run status|logs|stop <run id>`.

use std::{
    io::{IsTerminal, Write},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use clap::{Arg, ArgAction, ArgGroup, ArgMatches, Command};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    CliCommand,
    constants::{ERROR_FAILED_TO_SEND_REQUEST, get_platform_management_api_url},
    core::{
        command::command,
        exit_code::ExitWith,
        hmac::AuthMode,
        http_client, interactive,
        validate::{require_integration, require_manifest, resolve_auth},
    },
};

/// Exit 77 (EX_NOPERM): the caller's role lacks the permission.
pub(crate) const EXIT_PERMISSION_REQUIRED: i32 = 77;
/// Exit 124: the remote command hit its time limit (as `timeout(1)` reports).
pub(crate) const EXIT_TIMED_OUT: i32 = 124;
/// Exit 130: the run was cancelled (Ctrl-C, or `stop` from elsewhere).
pub(crate) const EXIT_CANCELLED: i32 = 130;
/// Exit 2: `shell` was started without a terminal.
pub(crate) const EXIT_NEEDS_TERMINAL: i32 = 2;

const POLL_INTERVAL: Duration = Duration::from_secs(2);
/// Past the run's own limit, how long the CLI keeps waiting for the platform
/// to report an end (it stops the container itself at the limit).
const WAIT_GRACE: Duration = Duration::from_secs(10 * 60);

pub(crate) const SESSION_MANAGER_PLUGIN: &str = "session-manager-plugin";
pub(crate) const SESSION_MANAGER_INSTALL_URL: &str = "https://docs.aws.amazon.com/systems-manager/latest/userguide/session-manager-working-with-install-plugin.html";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RunKind {
    Run,
    Shell,
}

impl RunKind {
    fn as_str(self) -> &'static str {
        match self {
            RunKind::Run => "run",
            RunKind::Shell => "shell",
        }
    }
    pub(crate) fn permission(self) -> &'static str {
        match self {
            RunKind::Run => "environment:run",
            RunKind::Shell => "environment:shell",
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RunLogs {
    #[serde(default)]
    pub(crate) lines: Vec<String>,
    #[serde(default)]
    pub(crate) next_seq: u64,
    #[serde(default)]
    pub(crate) truncated: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RunDto {
    pub(crate) id: String,
    #[serde(default)]
    pub(crate) kind: Option<String>,
    #[serde(default)]
    pub(crate) environment: String,
    #[serde(default)]
    pub(crate) region: String,
    #[serde(default)]
    pub(crate) component: String,
    #[serde(default)]
    pub(crate) release_id: Option<String>,
    pub(crate) status: String,
    #[serde(default)]
    pub(crate) exit_code: Option<i32>,
    #[serde(default)]
    pub(crate) timeout_seconds: Option<u64>,
    #[serde(default)]
    pub(crate) error_message: Option<String>,
    /// The argv (runs only); shown by `run status`, which needs the permission.
    #[serde(default)]
    pub(crate) command: Option<Vec<String>>,
    #[serde(default)]
    pub(crate) requested_by: Option<String>,
    /// Set while the run waits for a second admin (approval-gated environments).
    #[serde(default)]
    pub(crate) approval_id: Option<String>,
    #[serde(default)]
    pub(crate) approval_expires_at: Option<String>,
    #[serde(default)]
    pub(crate) approved_by: Option<String>,
    #[serde(default)]
    pub(crate) logs: Option<RunLogs>,
}

pub(crate) const STATUS_AWAITING_APPROVAL: &str = "awaiting_approval";
/// How long the CLI waits for a second admin before giving up (the platform
/// lets the request lapse after an hour).
const APPROVAL_WAIT: Duration = Duration::from_secs(65 * 60);

/// What to tell the person while their run waits for a second admin.
pub(crate) fn approval_notice(run: &RunDto) -> Option<String> {
    if run.status != STATUS_AWAITING_APPROVAL {
        return None;
    }
    Some(format!(
        "Waiting for approval: '{}' requires a second admin to approve runs and shells. \
         Approval request {}{}. Ask another admin to approve it under Deployment approvals in the dashboard \
         (you cannot approve your own). Nothing starts until then. \
         Check on it with `forklaunch run status {}`, cancel it with `forklaunch run stop {}`.",
        run.environment,
        run.approval_id.as_deref().unwrap_or("(id not reported)"),
        run.approval_expires_at
            .as_deref()
            .map(|at| format!(", lapses at {at}"))
            .unwrap_or_default(),
        run.id,
        run.id
    ))
}

pub(crate) fn is_terminal_status(status: &str) -> bool {
    matches!(status, "succeeded" | "failed" | "timed_out" | "cancelled")
}

/// The process exit code for a finished run: the command's own code when the
/// platform recorded one, else one that says how it ended.
pub(crate) fn exit_code_for_run(status: &str, exit_code: Option<i32>) -> i32 {
    match (status, exit_code) {
        ("timed_out", _) => EXIT_TIMED_OUT,
        ("cancelled", _) => EXIT_CANCELLED,
        (_, Some(code)) => code,
        ("succeeded", None) => 0,
        _ => 1,
    }
}

/// The `{ code, message }` body the platform answers a refused request with.
/// A 403 from the framework's permission check may be plain text.
#[derive(Debug, Deserialize, Default)]
struct ApiError {
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    message: Option<String>,
}

fn parse_api_error(body: &str) -> ApiError {
    serde_json::from_str::<ApiError>(body).unwrap_or_default()
}

/// Turns a refused request into the error the user sees, with a code a
/// script can match on.
pub(crate) fn refusal(kind: RunKind, status: u16, body: &str) -> anyhow::Error {
    let parsed = parse_api_error(body);
    let detail = parsed
        .message
        .clone()
        .unwrap_or_else(|| body.trim().to_string());
    if status == 403 {
        return ExitWith::new(
            EXIT_PERMISSION_REQUIRED,
            format!(
                "forklaunch {} refused: your role lacks the {} permission (code PERMISSION_REQUIRED). Ask an organization admin.",
                kind.as_str(),
                kind.permission()
            ),
        );
    }
    if status == 401 {
        return anyhow::anyhow!(
            "forklaunch {} refused: not signed in or the session expired (code UNAUTHENTICATED). Run `forklaunch login`.",
            kind.as_str()
        );
    }
    let code = parsed.code.unwrap_or_else(|| format!("HTTP_{status}"));
    anyhow::anyhow!(
        "forklaunch {} refused ({}): {}",
        kind.as_str(),
        code,
        if detail.is_empty() {
            "no detail".to_string()
        } else {
            detail
        }
    )
}

/// What `run` and `shell` share on the command line.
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

fn target_args(cmd: Command) -> Command {
    app_args(cmd.arg(
        Arg::new("component")
            .help("Component (service or worker) whose settings and image to use"),
    )
    .arg(
        Arg::new("component-flag")
            .long("component")
            .value_name("NAME")
            .help("The component, as a flag: for one named status, logs or stop (`forklaunch run --component status -e prod -- ...`)"),
    )
    .group(
        ArgGroup::new("target")
            .args(["component", "component-flag"])
            .required(true)
            .multiple(false),
    )
    .arg(
        Arg::new("environment")
            .long("environment")
            .short('e')
            .required(true)
            .help("Environment name (e.g., staging, production)"),
    )
    .arg(
        Arg::new("region")
            .long("region")
            .help("Region, when the environment runs in more than one"),
    )
    .arg(
        Arg::new("release")
            .long("release")
            .value_name("ID|latest")
            .help("Release whose image to run (default: the release deployed in that environment). The release need not be deployed"),
    )
    .arg(
        Arg::new("timeout")
            .long("timeout")
            .value_name("SECONDS")
            .value_parser(clap::value_parser!(u64).range(60..=3600))
            .help("Stop the container after this many seconds (60 to 3600)"),
    )
    .arg(
        Arg::new("yes")
            .long("yes")
            .short('y')
            .visible_alias("production")
            .action(ArgAction::SetTrue)
            .help("Confirm a production environment without asking. The command sees real data"),
    ))
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RunRequest {
    pub(crate) application_id: String,
    pub(crate) environment: String,
    pub(crate) component: String,
    pub(crate) region: Option<String>,
    pub(crate) release: Option<String>,
    pub(crate) timeout_seconds: Option<u64>,
    pub(crate) confirm_production: bool,
    pub(crate) command: Option<Vec<String>>,
}

impl RunRequest {
    fn from_matches(matches: &ArgMatches, command: Option<Vec<String>>) -> Result<Self> {
        let application_id = application_id_from(matches)?;
        Ok(Self {
            application_id,
            // As typed: the platform matches the name as given, then as stored.
            environment: matches
                .get_one::<String>("environment")
                .context("--environment is required")?
                .clone(),
            component: component_from(matches).context("component is required")?,
            region: matches.get_one::<String>("region").cloned(),
            release: matches.get_one::<String>("release").cloned(),
            timeout_seconds: matches.get_one::<u64>("timeout").copied(),
            confirm_production: matches.get_flag("yes"),
            command,
        })
    }

    pub(crate) fn body(&self, kind: RunKind) -> Value {
        let mut body = json!({
            "kind": kind.as_str(),
            "component": self.component,
            "confirmProduction": self.confirm_production,
        });
        let obj = body.as_object_mut().expect("object");
        if let Some(command) = &self.command {
            obj.insert("command".into(), json!(command));
        }
        if let Some(region) = &self.region {
            obj.insert("region".into(), json!(region));
        }
        if let Some(release) = &self.release {
            obj.insert("releaseId".into(), json!(release));
        }
        if let Some(timeout) = self.timeout_seconds {
            obj.insert("timeoutSeconds".into(), json!(timeout));
        }
        body
    }
}

fn base_url(application_id: &str) -> String {
    format!(
        "{}/applications/{}",
        get_platform_management_api_url(),
        urlencoding::encode(application_id)
    )
}

/// Both endpoints are session-protected with a permission check; HMAC
/// credentials have no user and so no permission.
fn require_session(kind: RunKind) -> Result<AuthMode> {
    let auth_mode = resolve_auth()?;
    if auth_mode.is_hmac() {
        bail!(
            "`forklaunch {}` needs a signed-in session: the platform checks the {} permission of the person asking, and HMAC credentials are nobody. Run `forklaunch login`.",
            kind.as_str(),
            kind.permission()
        );
    }
    Ok(auth_mode)
}

/// Asks the platform for the run. A production environment answers
/// PRODUCTION_CONFIRMATION_REQUIRED until confirmed: with a person present
/// they are asked once; without one this fails naming `--yes`.
fn create_run(auth: &AuthMode, kind: RunKind, request: &mut RunRequest) -> Result<RunDto> {
    let url = format!(
        "{}/environments/{}/runs",
        base_url(&request.application_id),
        urlencoding::encode(&request.environment)
    );
    loop {
        let response = http_client::post_with_auth(auth, &url, request.body(kind))
            .with_context(|| ERROR_FAILED_TO_SEND_REQUEST)?;
        let status = response.status();
        let text = response.text().unwrap_or_default();
        if status.is_success() {
            return serde_json::from_str(&text)
                .with_context(|| "The platform answered with a run it could not describe");
        }
        let parsed = parse_api_error(&text);
        if status.as_u16() == 400
            && parsed.code.as_deref() == Some("PRODUCTION_CONFIRMATION_REQUIRED")
            && !request.confirm_production
        {
            let prompt = format!(
                "'{}' is a production environment; the command sees real data. Continue?",
                request.environment
            );
            if interactive::confirm_destructive(&prompt, false, "--yes (or --production)")? {
                request.confirm_production = true;
                continue;
            }
            return Err(ExitWith::new(
                EXIT_CANCELLED,
                "Not confirmed; nothing was started.",
            ));
        }
        return Err(refusal(kind, status.as_u16(), &text));
    }
}

fn get_run(auth: &AuthMode, application_id: &str, run_id: &str, after: u64) -> Result<RunDto> {
    let url = format!(
        "{}/runs/{}?after={}",
        base_url(application_id),
        urlencoding::encode(run_id),
        after
    );
    let response =
        http_client::get_with_auth(auth, &url).with_context(|| ERROR_FAILED_TO_SEND_REQUEST)?;
    let status = response.status();
    let text = response.text().unwrap_or_default();
    if !status.is_success() {
        return Err(refusal(RunKind::Run, status.as_u16(), &text));
    }
    serde_json::from_str(&text).with_context(|| "Could not read the run's status")
}

pub(crate) fn stop_run(auth: &AuthMode, application_id: &str, run_id: &str) -> Result<()> {
    let url = format!(
        "{}/runs/{}/stop",
        base_url(application_id),
        urlencoding::encode(run_id)
    );
    let response = http_client::post_with_auth(auth, &url, json!({}))
        .with_context(|| ERROR_FAILED_TO_SEND_REQUEST)?;
    if !response.status().is_success() {
        bail!(
            "Could not stop run {} ({}): {}",
            run_id,
            response.status(),
            response.text().unwrap_or_default()
        );
    }
    Ok(())
}

/// The component, given as the positional argument or as `--component`.
pub(crate) fn component_from(matches: &ArgMatches) -> Option<String> {
    matches
        .get_one::<String>("component")
        .or_else(|| matches.get_one::<String>("component-flag"))
        .cloned()
}

/// Set while `session-manager-plugin` runs in the foreground: Ctrl-C then
/// belongs to the remote shell (the terminal sends it to the plugin too), and
/// this process must neither print nor exit.
static PLUGIN_IN_FOREGROUND: AtomicBool = AtomicBool::new(false);

/// What a Ctrl-C does: the first asks to stop the run on the platform (the
/// poll loop sees the flag), a second quits at once without waiting.
pub(crate) fn on_interrupt(flag: &AtomicBool) -> bool {
    // true: this is the second one; quit now.
    flag.swap(true, Ordering::SeqCst)
}

/// Ctrl-C sets this rather than ending the process, so the run is stopped
/// on the platform first (and, for `shell`, the plugin handles its own). A
/// second Ctrl-C quits immediately; the run then ends at its own time limit
/// or with `forklaunch run stop <id>`.
fn interrupt_flag() -> Arc<AtomicBool> {
    let flag = Arc::new(AtomicBool::new(false));
    let handler_flag = flag.clone();
    // Only one handler per process; a second command in the same process
    // (tests) keeps the first, which is harmless.
    let _ = ctrlc::set_handler(move || {
        if PLUGIN_IN_FOREGROUND.load(Ordering::SeqCst) {
            return;
        }
        if on_interrupt(&handler_flag) {
            eprintln!(
                "\n  Quit without waiting. The run may still be going: check it with `forklaunch run status <id>`, stop it with `forklaunch run stop <id>`."
            );
            std::process::exit(EXIT_CANCELLED);
        }
        eprintln!("\n  Interrupted... (press Ctrl-C again to quit at once)");
    });
    flag
}

/// What Ctrl-C means while following a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OnInterrupt {
    /// The run is ours (`run`, `shell`): stop it on the platform.
    StopRun,
    /// Only watching (`run logs --follow`): stop watching, leave the run.
    StopWatching,
}

/// Polls until the run ends (or, with `until_running`, until it is running),
/// printing new output lines as they come.
#[allow(clippy::too_many_arguments)]
fn follow(
    auth: &AuthMode,
    application_id: &str,
    mut run: RunDto,
    print_lines: bool,
    until_running: bool,
    interrupted: &AtomicBool,
    on_interrupt: OnInterrupt,
    all_lines: &mut Vec<String>,
) -> Result<RunDto> {
    let limit = Duration::from_secs(run.timeout_seconds.unwrap_or(3600)) + WAIT_GRACE;
    // The run's own clock starts once it is approved (if it needs approval).
    let mut started = Instant::now();
    let mut after = 0u64;
    let mut last_status = run.status.clone();
    let mut failures = 0u32;
    if let Some(notice) = approval_notice(&run) {
        eprintln!("  {notice}");
    }
    loop {
        if let Some(logs) = run.logs.take() {
            if print_lines {
                let mut out = std::io::stdout().lock();
                for line in &logs.lines {
                    let _ = writeln!(out, "{line}");
                }
                let _ = out.flush();
            }
            all_lines.extend(logs.lines);
            after = after.max(logs.next_seq);
        }
        if run.status != last_status {
            if last_status == STATUS_AWAITING_APPROVAL {
                started = Instant::now();
                if let Some(by) = &run.approved_by {
                    eprintln!("  Approved by {by}.");
                }
            }
            eprintln!("  [{}] {}", run.id, run.status);
            last_status = run.status.clone();
        }
        if is_terminal_status(&run.status) || (until_running && run.status == "running") {
            return Ok(run);
        }
        if interrupted.load(Ordering::SeqCst) {
            if on_interrupt == OnInterrupt::StopWatching {
                return Err(ExitWith::new(
                    EXIT_CANCELLED,
                    format!(
                        "Stopped following. Run {} keeps going; stop it with `forklaunch run stop {}`.",
                        run.id, run.id
                    ),
                ));
            }
            eprintln!("  Stopping run {}...", run.id);
            let _ = stop_run(auth, application_id, &run.id);
            return Err(ExitWith::new(EXIT_CANCELLED, "Cancelled."));
        }
        let waiting = run.status == STATUS_AWAITING_APPROVAL;
        if waiting && started.elapsed() > APPROVAL_WAIT {
            return Err(ExitWith::new(
                crate::core::exit_code::EXIT_STILL_RUNNING,
                format!(
                    "Run {} was not approved in time; nothing was started. Ask again once another admin is available.",
                    run.id
                ),
            ));
        }
        if !waiting && started.elapsed() > limit {
            return Err(ExitWith::new(
                crate::core::exit_code::EXIT_STILL_RUNNING,
                format!(
                    "Stopped waiting for run {}; it has not reported an end. Check it again with the platform.",
                    run.id
                ),
            ));
        }
        std::thread::sleep(POLL_INTERVAL);
        match get_run(auth, application_id, &run.id, after) {
            Ok(next) => {
                failures = 0;
                run = next;
            }
            Err(error) if failures < 5 => {
                failures += 1;
                eprintln!("  (could not read the run's status, retrying: {error})");
            }
            Err(error) => return Err(error),
        }
    }
}

#[derive(Debug)]
pub(crate) struct RunCommand;

impl RunCommand {
    pub(crate) fn new() -> Self {
        Self
    }
}

impl CliCommand for RunCommand {
    fn command(&self) -> Command {
        target_args(command(
            "run",
            "Run one command in a throwaway copy of a component, with its environment's settings",
        ))
        .long_about(
            "Run one command in a throwaway copy of a component, with the environment's real settings \
             (database, secrets, network). The copy receives no traffic and is removed when the command ends.\n\n\
             The command is passed as an argument list after `--`, never through a shell:\n\
             \x20 forklaunch run api --environment production --yes -- pnpm reencrypt:dry-run\n\n\
             Output is streamed; the CLI exits with the command's exit code (124 when it hit --timeout, \
             130 when cancelled, 77 when your role lacks the environment:run permission). \
             Production needs --yes (or --production): the command sees real data.",
        )
        .arg(
            Arg::new("json")
                .long("json")
                .action(ArgAction::SetTrue)
                .help("Print one JSON object with the status, exit code and output when the run ends"),
        )
        .arg(
            Arg::new("detach")
                .long("detach")
                .action(ArgAction::SetTrue)
                .help("Return as soon as the run is accepted and print its id"),
        )
        .arg(
            Arg::new("cmd")
                .last(true)
                .required(true)
                .num_args(1..)
                .allow_hyphen_values(true)
                .value_name("COMMAND")
                .help("The command and its arguments, after `--`"),
        )
        .subcommand_negates_reqs(true)
        .args_conflicts_with_subcommands(true)
        .subcommand(
            app_args(command("status", "Show a run's status (and whether it waits for approval)"))
                .arg(Arg::new("run_id").required(true).help("Run id"))
                .arg(
                    Arg::new("json")
                        .long("json")
                        .action(ArgAction::SetTrue)
                        .help("Print the run as JSON"),
                ),
        )
        .subcommand(
            app_args(command("logs", "Print a run's output"))
                .arg(Arg::new("run_id").required(true).help("Run id"))
                .arg(
                    Arg::new("follow")
                        .long("follow")
                        .short('f')
                        .action(ArgAction::SetTrue)
                        .help("Keep printing until the run ends, then exit with its exit code"),
                ),
        )
        .subcommand(
            app_args(command("stop", "Stop a run or shell (or withdraw one waiting for approval)"))
                .arg(Arg::new("run_id").required(true).help("Run id")),
        )
    }

    fn handler(&self, matches: &ArgMatches) -> Result<()> {
        if let Some((name, sub)) = matches.subcommand() {
            return run_subcommand(name, sub);
        }
        let argv: Vec<String> = matches
            .get_many::<String>("cmd")
            .context("a command is required after `--`")?
            .cloned()
            .collect();
        let json_output = matches.get_flag("json");
        let detach = matches.get_flag("detach");
        let auth = require_session(RunKind::Run)?;
        let mut request = RunRequest::from_matches(matches, Some(argv))?;
        let run = create_run(&auth, RunKind::Run, &mut request)?;

        if detach {
            if json_output {
                println!(
                    "{}",
                    serde_json::to_string(&json!({
                        "id": run.id,
                        "status": run.status,
                        "approvalId": run.approval_id,
                        "approvalExpiresAt": run.approval_expires_at,
                    }))?
                );
            } else {
                if let Some(notice) = approval_notice(&run) {
                    eprintln!("  {notice}");
                } else {
                    eprintln!(
                        "  Run {} accepted. Follow it with `forklaunch run logs {} --follow`.",
                        run.id, run.id
                    );
                }
                println!("{}", run.id);
            }
            return Ok(());
        }
        if !json_output {
            eprintln!(
                "  Run {} of {} in {} ({}), release {}",
                run.id,
                run.component,
                run.environment,
                run.region,
                run.release_id.as_deref().unwrap_or("deployed")
            );
        }

        let interrupted = interrupt_flag();
        let mut lines = Vec::new();
        let finished = follow(
            &auth,
            &request.application_id,
            run,
            !json_output,
            false,
            &interrupted,
            OnInterrupt::StopRun,
            &mut lines,
        )?;
        let code = exit_code_for_run(&finished.status, finished.exit_code);
        if json_output {
            println!(
                "{}",
                serde_json::to_string(&json!({
                    "id": finished.id,
                    "status": finished.status,
                    "exitCode": finished.exit_code,
                    "component": finished.component,
                    "environment": finished.environment,
                    "region": finished.region,
                    "releaseId": finished.release_id,
                    "logs": lines,
                    "errorMessage": finished.error_message,
                }))?
            );
        }
        if code == 0 {
            return Ok(());
        }
        let message = match (finished.status.as_str(), finished.exit_code) {
            ("timed_out", _) => format!("Run {} hit its time limit and was stopped.", finished.id),
            ("cancelled", _) => format!("Run {} was cancelled.", finished.id),
            (_, Some(c)) => format!("The command exited with code {c}."),
            _ => format!(
                "Run {} failed: {}",
                finished.id,
                finished
                    .error_message
                    .as_deref()
                    .unwrap_or("the platform gave no reason")
            ),
        };
        Err(ExitWith::new(code, message))
    }
}

/// `forklaunch run status|logs|stop <run id>`: a run started with --detach
/// (or by someone else in the organization).
fn run_subcommand(name: &str, matches: &ArgMatches) -> Result<()> {
    let run_id = matches
        .get_one::<String>("run_id")
        .context("a run id is required")?
        .clone();
    let auth = require_session(RunKind::Run)?;
    let application_id = application_id_from(matches)?;
    match name {
        "status" => {
            let run = get_run(&auth, &application_id, &run_id, 0)?;
            if matches.get_flag("json") {
                let mut value = serde_json::to_value(&run)?;
                if let Some(obj) = value.as_object_mut() {
                    obj.remove("logs");
                }
                println!("{}", serde_json::to_string(&value)?);
            } else {
                println!("{}", status_line(&run));
                if let Some(command) = &run.command {
                    // What an approver checks before approving.
                    println!("  command: {}", serde_json::to_string(command)?);
                }
                if let Some(by) = &run.requested_by {
                    println!("  requested by: {by}");
                }
                if let Some(notice) = approval_notice(&run) {
                    eprintln!("  {notice}");
                }
                if let Some(error) = &run.error_message {
                    eprintln!("  {error}");
                }
            }
            Ok(())
        }
        "logs" => {
            if matches.get_flag("follow") {
                let run = get_run(&auth, &application_id, &run_id, 0)?;
                let interrupted = interrupt_flag();
                let mut lines = Vec::new();
                let finished = follow(
                    &auth,
                    &application_id,
                    run,
                    true,
                    false,
                    &interrupted,
                    OnInterrupt::StopWatching,
                    &mut lines,
                )?;
                let code = exit_code_for_run(&finished.status, finished.exit_code);
                return if code == 0 {
                    Ok(())
                } else {
                    Err(ExitWith::new(
                        code,
                        format!("Run {} ended {}.", finished.id, finished.status),
                    ))
                };
            }
            // Everything kept so far, page by page.
            let mut after = 0u64;
            let mut out = std::io::stdout().lock();
            loop {
                let run = get_run(&auth, &application_id, &run_id, after)?;
                let Some(logs) = run.logs else { break };
                if logs.truncated && after == 0 {
                    eprintln!(
                        "  (the oldest lines were dropped: the platform keeps the last 512 KB)"
                    );
                }
                if logs.lines.is_empty() || logs.next_seq <= after {
                    break;
                }
                for line in &logs.lines {
                    let _ = writeln!(out, "{line}");
                }
                after = logs.next_seq;
            }
            let _ = out.flush();
            Ok(())
        }
        "stop" => {
            stop_run(&auth, &application_id, &run_id)?;
            let run = get_run(&auth, &application_id, &run_id, 0)?;
            println!("{}", status_line(&run));
            Ok(())
        }
        other => bail!("Unknown `forklaunch run` subcommand: {other}"),
    }
}

/// One line about a run: what, where, and how it stands.
pub(crate) fn status_line(run: &RunDto) -> String {
    let mut line = format!(
        "{}  {} {} in {} ({})  {}",
        run.id,
        run.kind.as_deref().unwrap_or("run"),
        run.component,
        run.environment,
        run.region,
        run.status
    );
    if let Some(code) = run.exit_code {
        line.push_str(&format!(" (exit {code})"));
    }
    if run.status == STATUS_AWAITING_APPROVAL {
        line.push_str(" (waiting for a second admin)");
    }
    line
}

/// What the platform hands back for one shell: an ECS Exec (Session Manager)
/// session on the throwaway copy. `token_value` is a credential for that one
/// session; it is never printed, and `Debug` leaves it out.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ShellSession {
    pub(crate) session_id: String,
    pub(crate) stream_url: String,
    pub(crate) token_value: String,
    pub(crate) region: String,
    pub(crate) target: String,
    #[serde(default)]
    pub(crate) expires_at: Option<String>,
}

impl std::fmt::Debug for ShellSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShellSession")
            .field("session_id", &self.session_id)
            .field("region", &self.region)
            .field("target", &self.target)
            .field("expires_at", &self.expires_at)
            .field("token_value", &"<redacted>")
            .finish_non_exhaustive()
    }
}

/// The arguments for `session-manager-plugin`, in the order the AWS CLI uses
/// for `aws ecs execute-command` (awscli/customizations/ecs/executecommand.py):
///
///   session-manager-plugin <session JSON> <region> StartSession <profile> <parameters JSON> <endpoint>
///
/// where the session JSON is the ExecuteCommand response's `session`
/// (SessionId, StreamUrl, TokenValue), the parameters are `{"Target":
/// "ecs:<cluster>_<taskId>_<runtimeId>"}`, and the endpoint is the ECS
/// client's endpoint URL. The profile is empty: the plugin uses it only to
/// call TerminateSession on exit, and the platform stops the copy itself.
pub(crate) fn plugin_args(session: &ShellSession) -> Vec<String> {
    vec![
        json!({
            "SessionId": session.session_id,
            "StreamUrl": session.stream_url,
            "TokenValue": session.token_value,
        })
        .to_string(),
        session.region.clone(),
        "StartSession".to_string(),
        String::new(),
        json!({ "Target": session.target }).to_string(),
        format!("https://ecs.{}.amazonaws.com", session.region),
    ]
}

pub(crate) fn has_terminal() -> bool {
    interactive::is_interactive() && std::io::stdout().is_terminal()
}

pub(crate) fn needs_terminal_error(component: &str, environment: &str) -> anyhow::Error {
    ExitWith::new(
        EXIT_NEEDS_TERMINAL,
        format!(
            "forklaunch shell needs a terminal. For non-interactive use run `forklaunch run {component} --environment {environment} -- <command>` (same environment and settings, returns the exit code)."
        ),
    )
}

fn plugin_on_path() -> bool {
    let Some(paths) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&paths).any(|dir| {
        let candidate = dir.join(SESSION_MANAGER_PLUGIN);
        candidate.is_file() || dir.join(format!("{SESSION_MANAGER_PLUGIN}.exe")).is_file()
    })
}

#[derive(Debug)]
pub(crate) struct ShellCommand;

impl ShellCommand {
    pub(crate) fn new() -> Self {
        Self
    }
}

impl CliCommand for ShellCommand {
    fn command(&self) -> Command {
        target_args(command(
            "shell",
            "Open a shell in a throwaway copy of a component, with its environment's settings",
        ))
        .long_about(
            "Open an interactive shell in a throwaway copy of a component: the release's image with the \
             environment's real settings, in its network, receiving no traffic. The copy is stopped when \
             you leave the shell or at --timeout (default 30 minutes).\n\n\
             The connection is an AWS Session Manager session (ECS Exec) that the platform opens for you; \
             no SSH keys are involved. It needs the AWS Session Manager plugin (`session-manager-plugin`) \
             on PATH and a terminal. Without a terminal use `forklaunch run`. \
             Needs the environment:shell permission; production needs --yes (or --production).",
        )
    }

    fn handler(&self, matches: &ArgMatches) -> Result<()> {
        let component = component_from(matches).unwrap_or_default();
        let environment = matches
            .get_one::<String>("environment")
            .cloned()
            .unwrap_or_default();
        if !has_terminal() {
            return Err(needs_terminal_error(&component, &environment));
        }
        if !plugin_on_path() {
            bail!(
                "forklaunch shell needs the AWS Session Manager plugin (`{SESSION_MANAGER_PLUGIN}`) on PATH. Install it: {SESSION_MANAGER_INSTALL_URL}"
            );
        }
        let auth = require_session(RunKind::Shell)?;
        let mut request = RunRequest::from_matches(matches, None)?;
        let run = create_run(&auth, RunKind::Shell, &mut request)?;
        let app = request.application_id.clone();
        eprintln!("  Starting a copy of {}... (run {})", run.component, run.id);

        let interrupted = interrupt_flag();
        let mut lines = Vec::new();
        let ready = follow(
            &auth,
            &app,
            run,
            false,
            true,
            &interrupted,
            OnInterrupt::StopRun,
            &mut lines,
        )?;
        if ready.status != "running" {
            let code = exit_code_for_run(&ready.status, ready.exit_code);
            return Err(ExitWith::new(
                code.max(1),
                format!(
                    "The copy did not start ({}): {}",
                    ready.status,
                    ready.error_message.as_deref().unwrap_or("no reason given")
                ),
            ));
        }

        let session = match claim_session(&auth, &app, &ready.id, &interrupted) {
            Ok(session) => session,
            Err(error) => {
                let _ = stop_run(&auth, &app, &ready.id);
                return Err(error);
            }
        };
        eprintln!("  Connected. Leave the shell (exit) to stop the copy.");
        // Ctrl-C now belongs to the remote shell: this process ignores it
        // until the plugin exits, then stops the copy as usual.
        PLUGIN_IN_FOREGROUND.store(true, Ordering::SeqCst);
        let status = std::process::Command::new(SESSION_MANAGER_PLUGIN)
            .args(plugin_args(&session))
            .status();
        PLUGIN_IN_FOREGROUND.store(false, Ordering::SeqCst);
        interrupted.store(false, Ordering::SeqCst);
        drop(session);
        let stopped = stop_run(&auth, &app, &ready.id);
        let status = status.with_context(|| format!("Could not start {SESSION_MANAGER_PLUGIN}"))?;
        if let Err(error) = stopped {
            eprintln!("  Warning: {error}. The platform stops the copy at its time limit.");
        }
        match status.code() {
            Some(0) | None => Ok(()),
            Some(code) => Err(ExitWith::new(
                code,
                format!("{SESSION_MANAGER_PLUGIN} exited with code {code}"),
            )),
        }
    }
}

/// The session is handed out once, while the copy is running; until its
/// agent is ready the platform answers SHELL_NOT_READY.
fn claim_session(
    auth: &AuthMode,
    application_id: &str,
    run_id: &str,
    interrupted: &AtomicBool,
) -> Result<ShellSession> {
    let url = format!(
        "{}/runs/{}/shell-session",
        base_url(application_id),
        urlencoding::encode(run_id)
    );
    let started = Instant::now();
    loop {
        let response = http_client::post_with_auth(auth, &url, json!({}))
            .with_context(|| ERROR_FAILED_TO_SEND_REQUEST)?;
        let status = response.status();
        let text = response.text().unwrap_or_default();
        if status.is_success() {
            return serde_json::from_str(&text)
                .with_context(|| "The platform answered with a session it could not describe");
        }
        let code = parse_api_error(&text).code;
        if status.as_u16() == 409
            && code.as_deref() == Some("SHELL_NOT_READY")
            && started.elapsed() < Duration::from_secs(180)
            && !interrupted.load(Ordering::SeqCst)
        {
            std::thread::sleep(POLL_INTERVAL);
            continue;
        }
        return Err(refusal(RunKind::Shell, status.as_u16(), &text));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::exit_code::exit_code_for;

    fn run_cmd() -> Command {
        RunCommand::new().command().version("0.0.0-test")
    }
    fn shell_cmd() -> Command {
        ShellCommand::new().command().version("0.0.0-test")
    }

    #[test]
    fn command_definitions_are_valid() {
        run_cmd().debug_assert();
        shell_cmd().debug_assert();
    }

    #[test]
    fn run_takes_the_command_verbatim_after_the_separator() {
        let m = run_cmd()
            .try_get_matches_from([
                "run",
                "iam",
                "--environment",
                "production",
                "--yes",
                "--",
                "pnpm",
                "reencrypt:dry-run",
                "--flag",
                "a b; rm -rf /",
            ])
            .unwrap();
        let argv: Vec<&String> = m.get_many::<String>("cmd").unwrap().collect();
        assert_eq!(
            argv,
            ["pnpm", "reencrypt:dry-run", "--flag", "a b; rm -rf /"]
        );
        assert!(m.get_flag("yes"));
    }

    #[test]
    fn run_needs_a_component_an_environment_and_a_command() {
        assert!(
            run_cmd()
                .try_get_matches_from(["run", "iam", "--", "ls"])
                .is_err()
        );
        assert!(
            run_cmd()
                .try_get_matches_from(["run", "iam", "-e", "staging"])
                .is_err()
        );
        assert!(
            run_cmd()
                .try_get_matches_from(["run", "-e", "staging", "--", "ls"])
                .is_err()
        );
    }

    #[test]
    fn production_is_an_alias_of_yes_and_timeout_is_bounded() {
        let m = run_cmd()
            .try_get_matches_from(["run", "iam", "-e", "production", "--production", "--", "ls"])
            .unwrap();
        assert!(m.get_flag("yes"));
        assert!(
            run_cmd()
                .try_get_matches_from(["run", "iam", "-e", "s", "--timeout", "30", "--", "ls"])
                .is_err()
        );
        assert!(
            run_cmd()
                .try_get_matches_from(["run", "iam", "-e", "s", "--timeout", "3601", "--", "ls"])
                .is_err()
        );
        assert!(
            run_cmd()
                .try_get_matches_from(["run", "iam", "-e", "s", "--timeout", "3600", "--", "ls"])
                .is_ok()
        );
    }

    #[test]
    fn shell_takes_no_command() {
        assert!(
            shell_cmd()
                .try_get_matches_from(["shell", "iam", "-e", "staging"])
                .is_ok()
        );
        assert!(
            shell_cmd()
                .try_get_matches_from(["shell", "iam", "-e", "staging", "--", "ls"])
                .is_err()
        );
        assert!(
            shell_cmd()
                .try_get_matches_from(["shell", "iam", "-e", "staging", "--command", "ls"])
                .is_err()
        );
    }

    #[test]
    fn the_request_body_carries_only_what_was_given() {
        let request = RunRequest {
            application_id: "app".into(),
            environment: "production".into(),
            component: "iam".into(),
            region: Some("us-east-2".into()),
            release: None,
            timeout_seconds: Some(600),
            confirm_production: true,
            command: Some(vec!["pnpm".into(), "reencrypt:dry-run".into()]),
        };
        let body = request.body(RunKind::Run);
        assert_eq!(body["kind"], "run");
        assert_eq!(body["command"], json!(["pnpm", "reencrypt:dry-run"]));
        assert_eq!(body["region"], "us-east-2");
        assert_eq!(body["timeoutSeconds"], 600);
        assert_eq!(body["confirmProduction"], true);
        assert!(body.get("releaseId").is_none());
        let shell = RunRequest {
            command: None,
            ..request
        }
        .body(RunKind::Shell);
        assert_eq!(shell["kind"], "shell");
        assert!(shell.get("command").is_none());
    }

    #[test]
    fn exit_codes_follow_the_run() {
        assert_eq!(exit_code_for_run("succeeded", Some(0)), 0);
        assert_eq!(exit_code_for_run("succeeded", None), 0);
        assert_eq!(exit_code_for_run("failed", Some(3)), 3);
        assert_eq!(exit_code_for_run("failed", None), 1);
        assert_eq!(exit_code_for_run("timed_out", Some(143)), EXIT_TIMED_OUT);
        assert_eq!(exit_code_for_run("cancelled", None), EXIT_CANCELLED);
        assert!(is_terminal_status("timed_out"));
        assert!(!is_terminal_status("running"));
    }

    #[test]
    fn a_missing_permission_names_it_and_exits_77() {
        let error = refusal(
            RunKind::Run,
            403,
            "Invalid Authorization token permissions.",
        );
        assert_eq!(exit_code_for(&error), EXIT_PERMISSION_REQUIRED);
        let text = error.to_string();
        assert!(text.contains("environment:run"));
        assert!(text.contains("PERMISSION_REQUIRED"));
        let shell = refusal(RunKind::Shell, 403, "");
        assert!(shell.to_string().contains("environment:shell"));
    }

    #[test]
    fn platform_refusals_keep_their_code() {
        let error = refusal(
            RunKind::Run,
            409,
            r#"{"code":"RUN_IN_PROGRESS","message":"run abc is still running"}"#,
        );
        assert_eq!(exit_code_for(&error), 1);
        let text = error.to_string();
        assert!(text.contains("RUN_IN_PROGRESS"));
        assert!(text.contains("run abc is still running"));
        let plain = refusal(RunKind::Run, 500, "boom");
        assert!(plain.to_string().contains("HTTP_500"));
    }

    #[test]
    fn without_a_terminal_shell_points_at_run() {
        let error = needs_terminal_error("iam", "production");
        assert_eq!(exit_code_for(&error), EXIT_NEEDS_TERMINAL);
        assert!(
            error
                .to_string()
                .contains("forklaunch run iam --environment production -- <command>")
        );
        interactive::force_non_interactive();
        assert!(!has_terminal());
    }

    fn session() -> ShellSession {
        serde_json::from_value(json!({
            "sessionId": "ecs-execute-command-123",
            "streamUrl": "wss://ssmmessages.us-east-2.amazonaws.com/v1/data-channel/ecs-execute-command-123",
            "tokenValue": "SECRET-TOKEN",
            "region": "us-east-2",
            "target": "ecs:cluster_task_runtime",
            "expiresAt": "2026-12-03T20:00:00Z"
        }))
        .unwrap()
    }

    #[test]
    fn plugin_arguments_follow_the_aws_cli_order() {
        let args = plugin_args(&session());
        assert_eq!(args.len(), 6);
        let first: Value = serde_json::from_str(&args[0]).unwrap();
        assert_eq!(first["SessionId"], "ecs-execute-command-123");
        assert_eq!(first["TokenValue"], "SECRET-TOKEN");
        assert_eq!(args[1], "us-east-2");
        assert_eq!(args[2], "StartSession");
        assert_eq!(args[3], "");
        let params: Value = serde_json::from_str(&args[4]).unwrap();
        assert_eq!(params["Target"], "ecs:cluster_task_runtime");
        assert_eq!(args[5], "https://ecs.us-east-2.amazonaws.com");
    }

    fn dto(value: Value) -> RunDto {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn a_run_waiting_for_approval_says_so_and_how_to_follow_it() {
        let run = dto(json!({
            "id": "run-1",
            "kind": "run",
            "environment": "production",
            "region": "us-east-2",
            "component": "iam",
            "status": "awaiting_approval",
            "approvalId": "appr-9",
            "approvalExpiresAt": "2026-12-03T21:00:00.000Z"
        }));
        let notice = approval_notice(&run).unwrap();
        assert!(notice.contains("second admin"));
        assert!(notice.contains("appr-9"));
        assert!(notice.contains("2026-12-03T21:00:00.000Z"));
        assert!(notice.contains("forklaunch run status run-1"));
        assert!(notice.contains("forklaunch run stop run-1"));
        assert!(status_line(&run).contains("waiting for a second admin"));
        let running = dto(json!({"id": "run-1", "status": "running"}));
        assert!(approval_notice(&running).is_none());
        assert!(!is_terminal_status(STATUS_AWAITING_APPROVAL));
    }

    #[test]
    fn status_logs_and_stop_take_a_run_id() {
        for (sub, extra) in [("status", "--json"), ("logs", "--follow"), ("stop", "")] {
            let mut args = vec!["run", sub, "run-123"];
            if !extra.is_empty() {
                args.push(extra);
            }
            let m = run_cmd().try_get_matches_from(args).unwrap();
            let (name, sub_m) = m.subcommand().unwrap();
            assert_eq!(name, sub);
            assert_eq!(sub_m.get_one::<String>("run_id").unwrap(), "run-123");
        }
        // Without a run id they are refused, and a plain run still parses.
        assert!(run_cmd().try_get_matches_from(["run", "status"]).is_err());
        let m = run_cmd()
            .try_get_matches_from(["run", "iam", "-e", "production", "--", "ls"])
            .unwrap();
        assert!(m.subcommand().is_none());
    }

    #[test]
    fn the_environment_is_sent_as_typed() {
        let m = run_cmd()
            .try_get_matches_from([
                "run",
                "iam",
                "-e",
                "Production",
                "--application-id",
                "app",
                "--",
                "ls",
            ])
            .unwrap();
        let request = RunRequest::from_matches(&m, Some(vec!["ls".into()])).unwrap();
        assert_eq!(request.environment, "Production");
    }

    #[test]
    fn a_second_interrupt_quits_at_once() {
        let flag = AtomicBool::new(false);
        assert!(!on_interrupt(&flag));
        assert!(flag.load(Ordering::SeqCst));
        assert!(on_interrupt(&flag));
    }

    #[test]
    fn a_component_named_like_a_subcommand_can_be_given_as_a_flag() {
        let m = run_cmd()
            .try_get_matches_from([
                "run",
                "--component",
                "status",
                "-e",
                "production",
                "--application-id",
                "app",
                "--",
                "ls",
            ])
            .unwrap();
        assert!(m.subcommand().is_none());
        assert_eq!(component_from(&m).as_deref(), Some("status"));
        // Not both, and not neither.
        assert!(
            run_cmd()
                .try_get_matches_from(["run", "iam", "--component", "x", "-e", "p", "--", "ls"])
                .is_err()
        );
        assert!(
            run_cmd()
                .try_get_matches_from(["run", "-e", "p", "--", "ls"])
                .is_err()
        );
        let shell = shell_cmd()
            .try_get_matches_from(["shell", "--component", "logs", "-e", "p"])
            .unwrap();
        assert_eq!(component_from(&shell).as_deref(), Some("logs"));
    }

    #[test]
    fn status_shows_the_command_an_approver_must_read() {
        let run = dto(json!({
            "id": "run-1",
            "status": "awaiting_approval",
            "command": ["psql", "postgres://app:pw@db/x"],
            "requestedBy": "user-alice"
        }));
        assert_eq!(
            run.command.as_deref(),
            Some(&["psql".to_string(), "postgres://app:pw@db/x".to_string()][..])
        );
        assert_eq!(run.requested_by.as_deref(), Some("user-alice"));
    }

    #[test]
    fn ctrl_c_while_only_following_leaves_the_run_alone() {
        // No server: StopWatching must return before any request is made
        // (StopRun would call stop_run first).
        let interrupted = AtomicBool::new(true);
        let run = dto(json!({"id": "run-1", "status": "running"}));
        let error = follow(
            &AuthMode::Jwt,
            "app",
            run,
            false,
            false,
            &interrupted,
            OnInterrupt::StopWatching,
            &mut Vec::new(),
        )
        .unwrap_err();
        assert_eq!(exit_code_for(&error), EXIT_CANCELLED);
        let text = error.to_string();
        assert!(text.contains("keeps going"));
        assert!(text.contains("forklaunch run stop run-1"));
    }

    #[test]
    fn too_many_active_runs_keeps_its_code() {
        let error = refusal(
            RunKind::Run,
            429,
            r#"{"code":"TOO_MANY_ACTIVE_RUNS","message":"at most 3"}"#,
        );
        assert!(error.to_string().contains("TOO_MANY_ACTIVE_RUNS"));
    }

    #[test]
    fn the_session_token_never_shows_in_debug_output() {
        let text = format!("{:?}", session());
        assert!(!text.contains("SECRET-TOKEN"));
        assert!(text.contains("<redacted>"));
    }
}
