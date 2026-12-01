#[cfg(not(unix))]
use std::fs::create_dir_all;
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::{
    fs::{self, OpenOptions},
    io::{IsTerminal, Write},
    path::{Path, PathBuf},
    thread::sleep,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use clap::{Arg, ArgAction, ArgMatches, Command, value_parser};
use serde::{Deserialize, Serialize};
use termcolor::{Color, ColorChoice, StandardStream, WriteColor};

use crate::{
    CliCommand,
    constants::get_iam_api_url,
    core::{
        accounts::{AccountSource, forklaunch_dir, selection},
        command::command,
        token::{API_KEY_PREFIX, exchange_api_key, get_token_path},
    },
};

pub(super) struct LoginCommand;

impl LoginCommand {
    pub(super) fn new() -> Self {
        Self {}
    }
}

/// How long a device code lives when the server does not say.
const DEFAULT_DEVICE_CODE_LIFETIME_SECS: i64 = 600;
/// The poll interval when the server does not say (RFC 8628 §3.2).
const DEFAULT_POLL_INTERVAL_SECS: u64 = 5;
/// How long `login --finish` waits for the approval by default. Short enough
/// to come back inside an agent's command timeout (Claude Code's default is
/// two minutes); `--wait` changes it.
const DEFAULT_FINISH_WAIT_SECS: u64 = 90;

// No `Debug` on the types that carry the device code or a token, so neither
// can end up in a log line by accident.
#[derive(Deserialize)]
struct DeviceCodeResponse {
    device_code: String,
    user_code: String,
    verification_uri: String,
    verification_uri_complete: Option<String>,
    interval: Option<i64>,
    expires_in: Option<i64>,
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
}

#[derive(Debug, Deserialize)]
struct TokenErrorResponse {
    error: String,
    error_description: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct TokenData {
    access_token: String,
    refresh_token: String,
    expires_at: i64,
}

/// A device login that `login --start` began and `login --finish` completes.
/// Holds the device code, so it is written owner-only, like the token file.
#[derive(Serialize, Deserialize, Clone, PartialEq)]
struct PendingLogin {
    api_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    account: Option<String>,
    device_code: String,
    user_code: String,
    /// The link to open: `verification_uri_complete` when the server gave
    /// one (the code is already filled in), else `verification_uri`.
    verification_url: String,
    interval_secs: u64,
    expires_at: i64,
}

/// Write `contents` to `path` readable by the owner only (0600), creating the
/// parent directory owner-only (0700). An existing file is replaced, not
/// rewritten in place, so a file left with looser permissions does not keep
/// them.
fn write_private_file(path: &Path, contents: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        #[cfg(unix)]
        {
            use std::fs::DirBuilder;
            let mut builder = DirBuilder::new();
            builder.recursive(true);
            builder.mode(0o700);
            builder.create(parent)?;
        }

        #[cfg(not(unix))]
        {
            create_dir_all(parent)?;
        }
    }

    #[cfg(unix)]
    {
        match fs::remove_file(path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?;
        file.write_all(contents.as_bytes())?;
    }

    #[cfg(not(unix))]
    {
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(path)?;
        file.write_all(contents.as_bytes())?;
    }

    Ok(())
}

fn store_token_at(token_path: &Path, token: &TokenData) -> Result<()> {
    write_private_file(token_path, &toml::to_string(token)?)
}

/// Login with a credential rather than a browser — the path for CI, a
/// container, and an agent operating the platform unattended.
///
/// Two kinds of value arrive here. An **API key** (`flk_…`, issued by
/// `POST /service-account` on the IAM host, e.g.
/// `https://iam.forklaunch.com/service-account`) is a long-lived machine
/// credential: it is exchanged for a JWT now and kept, so the session renews
/// itself when that JWT runs out. That renewal is what makes unattended
/// operation actually unattended — a device-flow session eventually needs a
/// person at a browser, and a bare JWT simply stops working. A **raw JWT** is
/// still accepted, for the case where something upstream already minted one.
pub fn login_with_token(api_token: &str) -> Result<()> {
    let mut stdout = StandardStream::stdout(ColorChoice::Always);
    let is_api_key = api_token.starts_with(API_KEY_PREFIX);

    log_info!(stdout, "Forklaunch CLI Login (API Token)");

    let token_storage = if is_api_key {
        log_info!(stdout, "Exchanging API key for a session...");
        let (access_token, expires_at) = exchange_api_key(api_token)?;
        TokenData {
            access_token,
            // The key is what renews the session, so it is stored where the
            // refresh path already looks.
            refresh_token: api_token.to_string(),
            expires_at,
        }
    } else {
        log_info!(stdout, "Validating API token...");
        TokenData {
            access_token: api_token.to_string(),
            refresh_token: String::new(),
            // Read the real expiry from the token when it has one. Recording
            // "never" meant the CLI kept presenting an expired token until the
            // server's 401 wiped the login file.
            expires_at: crate::core::token::jwt_expiry(api_token).unwrap_or(i64::MAX),
        }
    };

    store_token_at(&get_token_path()?, &token_storage)?;

    writeln!(stdout)?;
    log_header!(
        stdout,
        Color::Green,
        "Successfully logged in with API token!"
    );
    if is_api_key {
        writeln!(
            stdout,
            "This session renews itself from the key, so unattended runs keep working. \
             Revoke the key from the platform if it leaks."
        )?;
    } else {
        writeln!(
            stdout,
            "This is a raw token and cannot be renewed; when it expires, log in again. \
             An API key (flk_...) from a service account renews itself instead."
        )?;
    }

    Ok(())
}

/// Is there a human at this terminal to read a code and open a browser?
///
/// The one-step device flow asks the user to visit a URL and type a code,
/// then polls until they do or the code expires. With nobody at a terminal —
/// an agent, CI, a container — the code is printed into output nobody reads
/// until the command exits, so the run waits out the code and fails. Agents
/// use `--start` / `--finish` instead. `FORKLAUNCH_FORCE_DEVICE_LOGIN=1`
/// overrides, for the rare case of a browser but no tty.
fn device_login_decision(forced: bool, stdin_tty: bool, stdout_tty: bool) -> bool {
    forced || (stdin_tty && stdout_tty)
}

fn device_login_is_usable() -> bool {
    device_login_decision(
        std::env::var("FORKLAUNCH_FORCE_DEVICE_LOGIN").is_ok_and(|v| !v.is_empty()),
        std::io::stdin().is_terminal(),
        std::io::stdout().is_terminal(),
    )
}

/// ` --account <name>` when the user typed `--account`, so the commands this
/// CLI tells them to run next can be copied as they are. An account chosen by
/// `FORKLAUNCH_ACCOUNT` or an application binding resolves the same way on
/// the next run, so it needs no flag.
fn account_hint_for(source: &AccountSource, name: Option<&str>) -> String {
    match (source, name) {
        (AccountSource::Flag, Some(name)) => format!(" --account {name}"),
        _ => String::new(),
    }
}

fn account_hint() -> String {
    selection()
        .map(|s| account_hint_for(&s.source, s.name.as_deref()))
        .unwrap_or_default()
}

fn no_terminal_message(hint: &str) -> String {
    format!(
        "`forklaunch login` needs a person at a browser, and this is not a terminal (an agent, CI \
         or a container), so a code printed here would not be seen until the login had timed out. \
         Log in in two steps instead:\n  \
         forklaunch login --start{hint}    prints a link to approve in the browser, then exits\n  \
         forklaunch login --finish{hint}   run after approving; saves the login\n\
         For CI with no person at all: forklaunch login --token <api-key> (or set \
         FORKLAUNCH_API_TOKEN).\n\
         Set FORKLAUNCH_FORCE_DEVICE_LOGIN=1 to run the one-step device flow anyway."
    )
}

fn request_device_code(
    client: &reqwest::blocking::Client,
    api_url: &str,
) -> Result<DeviceCodeResponse> {
    let device_response = client
        .post(format!("{}/api/auth/device/code", api_url))
        .json(&serde_json::json!({
            "client_id": "forklaunch-cli",
            "scope": "openid profile email"
        }))
        .send()?;

    if !device_response.status().is_success() {
        bail!(
            "Failed to request device code: {}",
            device_response.status()
        );
    }

    Ok(device_response.json()?)
}

/// What one poll of the token endpoint said.
#[derive(PartialEq)]
enum PollOutcome {
    /// Approved; carries the session token. Never printed.
    Approved(String),
    Pending,
    SlowDown,
    Denied,
    Expired,
    Failed(String),
}

fn classify_token_response(success: bool, body: &str) -> PollOutcome {
    if success {
        return match serde_json::from_str::<TokenResponse>(body) {
            Ok(token) => PollOutcome::Approved(token.access_token),
            Err(_) => PollOutcome::Failed("unexpected response from the token endpoint".into()),
        };
    }
    match serde_json::from_str::<TokenErrorResponse>(body) {
        Ok(error) => match error.error.as_str() {
            "authorization_pending" => PollOutcome::Pending,
            "slow_down" => PollOutcome::SlowDown,
            "access_denied" => PollOutcome::Denied,
            "expired_token" => PollOutcome::Expired,
            _ => PollOutcome::Failed(error.error_description.unwrap_or(error.error)),
        },
        Err(_) => PollOutcome::Failed("unexpected response".into()),
    }
}

fn poll_device_token(
    client: &reqwest::blocking::Client,
    api_url: &str,
    device_code: &str,
) -> Result<PollOutcome> {
    let response = client
        .post(format!("{}/api/auth/device/token", api_url))
        .json(&serde_json::json!({
            "grant_type": "urn:ietf:params:oauth:grant-type:device_code",
            "device_code": device_code,
            "client_id": "forklaunch-cli"
        }))
        .send()?;
    let success = response.status().is_success();
    let body = response.text()?;
    Ok(classify_token_response(success, &body))
}

/// Where a wait for approval ended.
#[derive(PartialEq)]
enum WaitResult {
    /// Carries the session token. Never printed.
    Approved(String),
    Denied,
    Expired,
    /// Still pending when the wait ran out. `interval` includes any
    /// `slow_down` the server asked for, so the next wait honours it.
    NotYet {
        interval: Duration,
    },
}

/// Poll the token endpoint until the login is approved, denied or expired,
/// or until `give_up_at` (when set) would pass before the next poll.
///
/// `poll_first` polls once straight away: `--finish` usually runs after the
/// person has approved already, so it should not sit out an interval first.
fn wait_for_approval(
    mut poll: impl FnMut() -> Result<PollOutcome>,
    interval: Duration,
    give_up_at: Option<Instant>,
    poll_first: bool,
    mut on_slow_down: impl FnMut(Duration) -> Result<()>,
) -> Result<WaitResult> {
    let mut interval = interval;
    let mut first = true;
    loop {
        if !(first && poll_first) {
            if let Some(give_up_at) = give_up_at
                && Instant::now() + interval > give_up_at
            {
                return Ok(WaitResult::NotYet { interval });
            }
            sleep(interval);
        }
        first = false;

        match poll()? {
            PollOutcome::Approved(session) => return Ok(WaitResult::Approved(session)),
            PollOutcome::Pending => {}
            PollOutcome::SlowDown => {
                interval += Duration::from_secs(5);
                on_slow_down(interval)?;
            }
            PollOutcome::Denied => return Ok(WaitResult::Denied),
            PollOutcome::Expired => return Ok(WaitResult::Expired),
            PollOutcome::Failed(message) => bail!("Error: {message}"),
        }
    }
}

/// Trade the approved device session for a JWT, as the browser does.
fn exchange_session_for_jwt(
    client: &reqwest::blocking::Client,
    api_url: &str,
    session_token: String,
) -> Result<TokenData> {
    let jwt_response = client
        .get(format!("{}/api/auth/token", api_url))
        // Use Bearer auth with the session token (supported by bearer plugin)
        .bearer_auth(&session_token)
        .send()?;

    if !jwt_response.status().is_success() {
        let status = jwt_response.status();
        let body = jwt_response.text().unwrap_or_default();
        bail!("Failed to get JWT: {} - {}", status, body);
    }

    #[derive(Deserialize)]
    struct JwtResponse {
        token: String,
        #[serde(rename = "expiresIn")]
        expires_in: Option<i64>,
    }

    let jwt_data: JwtResponse = serde_json::from_str(&jwt_response.text()?)?;
    let expires_at = chrono::Utc::now().timestamp() + jwt_data.expires_in.unwrap_or(604800);

    Ok(TokenData {
        access_token: jwt_data.token,
        refresh_token: session_token, // Use session token as refresh token
        expires_at,
    })
}

/// Interactive device flow login (default)
pub fn login() -> Result<()> {
    let mut stdout = StandardStream::stdout(ColorChoice::Always);
    let api_url = get_iam_api_url();

    if !device_login_is_usable() {
        bail!("{}", no_terminal_message(&account_hint()));
    }

    // Step 1: Request device code
    log_info!(stdout, "Forklaunch CLI Login");
    log_info!(stdout, "Requesting device authorization...");

    let client = reqwest::blocking::Client::new();
    let device_data = request_device_code(&client, &api_url)?;

    // Step 2: Display user code and open browser
    writeln!(stdout)?;
    log_header!(
        stdout,
        Color::Yellow,
        "Please visit: {}",
        device_data.verification_uri
    );
    log_header!(
        stdout,
        Color::Yellow,
        "Enter code: {}",
        device_data.user_code
    );
    writeln!(stdout)?;

    // Try to open browser
    let url_to_open = device_data
        .verification_uri_complete
        .as_ref()
        .unwrap_or(&device_data.verification_uri);

    log_info!(stdout, "Opening browser...");

    if let Err(e) = opener::open(url_to_open) {
        log_warn!(stdout, "Could not open browser automatically: {}", e);
        log_warn!(stdout, "Please open the URL manually.");
    }

    // Step 3: Poll for token
    let interval = Duration::from_secs(
        device_data
            .interval
            .unwrap_or(DEFAULT_POLL_INTERVAL_SECS as i64)
            .max(1) as u64,
    );

    log_info!(stdout, "Waiting for authorization...");

    let result = wait_for_approval(
        || poll_device_token(&client, &api_url, &device_data.device_code),
        interval,
        None,
        false,
        |interval| {
            let mut stdout = StandardStream::stdout(ColorChoice::Always);
            log_warn!(stdout, "Slowing down polling to {}s", interval.as_secs());
            Ok(())
        },
    )?;

    match result {
        WaitResult::Approved(session_token) => {
            // Got session token from device auth - now exchange for JWT
            log_info!(stdout, "Exchanging session for JWT...");
            let token = exchange_session_for_jwt(&client, &api_url, session_token)?;
            store_token_at(&get_token_path()?, &token)?;

            writeln!(stdout)?;
            log_header!(stdout, Color::Green, "Successfully logged in!");
            Ok(())
        }
        WaitResult::Denied => bail!("Access was denied by the user"),
        WaitResult::Expired => bail!("The device code has expired. Please try again."),
        WaitResult::NotYet { .. } => unreachable!("an unbounded wait cannot run out"),
    }
}

// ---------------------------------------------------------------------------
// Two-step device login: `--start` and `--finish`.
//
// An agent runs a command and sees its output only once it exits, and has no
// terminal. So the one-step flow, which prints a code and then polls in the
// same process, shows the code only after it has expired. `--start` asks for
// the code, prints the link and exits; the person approves in the browser;
// `--finish` collects the login. Nothing secret passes through the agent: the
// link and the user code are what the person enters anyway, and the device
// code and tokens stay in owner-only files.
// ---------------------------------------------------------------------------

/// The pending login for the account this invocation selected. Keyed like the
/// token itself: an account chosen by `--account`, `FORKLAUNCH_ACCOUNT` or an
/// application binding has its own; the default login has one of its own.
fn pending_login_path(dir: &Path, account: Option<&str>) -> PathBuf {
    let base = dir.join("pending-login");
    match account {
        Some(name) => base.join("accounts").join(format!("{name}.toml")),
        None => base.join("default.toml"),
    }
}

fn pending_account() -> Result<Option<String>> {
    let selected = selection()?;
    Ok(if selected.source == AccountSource::Default {
        None
    } else {
        selected.name
    })
}

fn current_pending_path() -> Result<PathBuf> {
    Ok(pending_login_path(
        &forklaunch_dir()?,
        pending_account()?.as_deref(),
    ))
}

fn write_pending(path: &Path, pending: &PendingLogin) -> Result<()> {
    write_private_file(path, &toml::to_string(pending)?)
        .with_context(|| format!("Could not save the pending login to {}", path.display()))
}

/// The pending login at `path`, or `None` when there is none. A file that
/// cannot be read as one is removed: it cannot be finished.
fn read_pending(path: &Path) -> Result<Option<PendingLogin>> {
    let content = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    match toml::from_str(&content) {
        Ok(pending) => Ok(Some(pending)),
        Err(_) => {
            let _ = fs::remove_file(path);
            Ok(None)
        }
    }
}

fn remove_pending(path: &Path) {
    let _ = fs::remove_file(path);
}

fn pending_from_device_code(
    device: DeviceCodeResponse,
    api_url: &str,
    account: Option<String>,
    now: i64,
) -> PendingLogin {
    let verification_url = device
        .verification_uri_complete
        .filter(|url| !url.is_empty())
        .unwrap_or(device.verification_uri);
    PendingLogin {
        api_url: api_url.to_string(),
        account,
        device_code: device.device_code,
        user_code: device.user_code,
        verification_url,
        interval_secs: device
            .interval
            .unwrap_or(DEFAULT_POLL_INTERVAL_SECS as i64)
            .max(1) as u64,
        expires_at: now
            + device
                .expires_in
                .filter(|secs| *secs > 0)
                .unwrap_or(DEFAULT_DEVICE_CODE_LIFETIME_SECS),
    }
}

/// Ask for a device code and save it as the pending login at `pending_path`.
fn start_login_at(
    client: &reqwest::blocking::Client,
    api_url: &str,
    account: Option<String>,
    pending_path: &Path,
) -> Result<PendingLogin> {
    let device = request_device_code(client, api_url)?;
    let pending =
        pending_from_device_code(device, api_url, account, chrono::Utc::now().timestamp());
    write_pending(pending_path, &pending)?;
    Ok(pending)
}

fn describe_expiry(expires_at: i64, now: i64) -> String {
    let local = chrono::DateTime::from_timestamp(expires_at, 0)
        .map(|t| {
            t.with_timezone(&chrono::Local)
                .format("%H:%M %Z")
                .to_string()
        })
        .unwrap_or_else(|| expires_at.to_string());
    let minutes = ((expires_at - now).max(0) + 59) / 60;
    format!(
        "{local} (in {minutes} minute{})",
        if minutes == 1 { "" } else { "s" }
    )
}

/// Output for the start and finish steps: plain text unless a terminal is
/// reading it, so an agent's transcript is not full of colour escapes.
fn plain_stdout() -> StandardStream {
    StandardStream::stdout(if std::io::stdout().is_terminal() {
        ColorChoice::Always
    } else {
        ColorChoice::Never
    })
}

fn start_login() -> Result<()> {
    let mut stdout = plain_stdout();
    let api_url = get_iam_api_url();
    let hint = account_hint();
    let account = pending_account()?;
    let pending_path = current_pending_path()?;

    let client = reqwest::blocking::Client::new();
    let pending = start_login_at(&client, &api_url, account, &pending_path)?;
    let now = chrono::Utc::now().timestamp();

    log_info!(stdout, "Forklaunch CLI Login, step 1 of 2");
    writeln!(stdout)?;
    writeln!(stdout, "1. Open this link and approve the login:")?;
    writeln!(stdout)?;
    writeln!(stdout, "   {}", pending.verification_url)?;
    writeln!(stdout)?;
    writeln!(
        stdout,
        "   If the page asks for a code, enter: {}",
        pending.user_code
    )?;
    writeln!(
        stdout,
        "   The link expires at {}.",
        describe_expiry(pending.expires_at, now)
    )?;
    writeln!(stdout)?;
    writeln!(stdout, "2. After approving, run:")?;
    writeln!(stdout)?;
    writeln!(stdout, "   forklaunch login --finish{hint}")?;

    // Handy when the CLI runs on the person's own machine; harmless when it
    // does not (a remote agent or a container just has no browser to open).
    if opener::open(&pending.verification_url).is_ok() {
        writeln!(stdout)?;
        writeln!(stdout, "(Also opened the link in the default browser.)")?;
    }
    Ok(())
}

/// What `--finish` ended with, for the caller to report.
#[derive(PartialEq)]
enum FinishOutcome {
    LoggedIn,
    NotYet(PendingLogin),
}

/// By hand, so the device code in a pending login is never formatted.
impl std::fmt::Debug for FinishOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FinishOutcome::LoggedIn => f.write_str("LoggedIn"),
            FinishOutcome::NotYet(_) => f.write_str("NotYet(..)"),
        }
    }
}

/// Complete the pending login at `pending_path`, storing the login at
/// `token_path`. Waits for the approval for at most `wait`.
fn finish_login_at(
    client: &reqwest::blocking::Client,
    api_url: &str,
    pending_path: &Path,
    token_path: &Path,
    wait: Duration,
    hint: &str,
) -> Result<FinishOutcome> {
    let start_again = format!("Start a new one with: forklaunch login --start{hint}");
    let Some(mut pending) = read_pending(pending_path)? else {
        bail!("There is no login waiting to be finished. {start_again}");
    };
    if pending.api_url != api_url {
        remove_pending(pending_path);
        bail!(
            "The waiting login was started against {}, but this CLI now talks to {}. {start_again}",
            pending.api_url,
            api_url
        );
    }
    let now = chrono::Utc::now().timestamp();
    if now >= pending.expires_at {
        remove_pending(pending_path);
        bail!("The login link expired before it was approved. {start_again}");
    }

    let remaining = Duration::from_secs((pending.expires_at - now) as u64);
    let give_up_at = Instant::now() + wait.min(remaining);
    let device_code = pending.device_code.clone();
    let mut slowed_to: Option<Duration> = None;
    let result = wait_for_approval(
        || poll_device_token(client, api_url, &device_code),
        Duration::from_secs(pending.interval_secs),
        Some(give_up_at),
        true,
        |interval| {
            slowed_to = Some(interval);
            Ok(())
        },
    )?;

    match result {
        WaitResult::Approved(session_token) => {
            let token = exchange_session_for_jwt(client, api_url, session_token)?;
            store_token_at(token_path, &token)?;
            remove_pending(pending_path);
            Ok(FinishOutcome::LoggedIn)
        }
        WaitResult::Denied => {
            remove_pending(pending_path);
            bail!("The login was denied in the browser. {start_again}");
        }
        WaitResult::Expired => {
            remove_pending(pending_path);
            bail!("The login link expired before it was approved. {start_again}");
        }
        WaitResult::NotYet { interval } => {
            if chrono::Utc::now().timestamp() >= pending.expires_at {
                remove_pending(pending_path);
                bail!("The login link expired before it was approved. {start_again}");
            }
            // Keep any slow_down the server asked for, so the next --finish
            // does not get told off again.
            if slowed_to.is_some() && interval.as_secs() != pending.interval_secs {
                pending.interval_secs = interval.as_secs();
                write_pending(pending_path, &pending)?;
            }
            Ok(FinishOutcome::NotYet(pending))
        }
    }
}

fn finish_login(wait: Duration) -> Result<()> {
    let mut stdout = plain_stdout();
    let api_url = get_iam_api_url();
    let hint = account_hint();
    let pending_path = current_pending_path()?;
    let token_path = get_token_path()?;
    let client = reqwest::blocking::Client::new();

    log_info!(
        stdout,
        "Forklaunch CLI Login, step 2 of 2: waiting for approval..."
    );
    match finish_login_at(&client, &api_url, &pending_path, &token_path, wait, &hint)? {
        FinishOutcome::LoggedIn => {
            log_header!(stdout, Color::Green, "Successfully logged in!");
            Ok(())
        }
        FinishOutcome::NotYet(pending) => bail!("{}", not_approved_message(&pending, &hint)),
    }
}

fn not_approved_message(pending: &PendingLogin, hint: &str) -> String {
    format!(
        "The login is not approved yet. Open {} and approve it (code {}), then run \
         `forklaunch login --finish{hint}` again. The link expires at {}.",
        pending.verification_url,
        pending.user_code,
        describe_expiry(pending.expires_at, chrono::Utc::now().timestamp())
    )
}

impl CliCommand for LoginCommand {
    fn command(&self) -> Command {
        command("login", "Login to the forklaunch platform")
            .arg(
                Arg::new("token")
                    .long("token")
                    .short('t')
                    .value_name("API_TOKEN")
                    .help("API token for headless authentication (for CI/CD). Can also be set via FORKLAUNCH_API_TOKEN environment variable"),
            )
            .arg(
                Arg::new("start")
                    .long("start")
                    .action(ArgAction::SetTrue)
                    .conflicts_with_all(["token", "finish"])
                    .help("Step 1 of a login without a terminal (e.g. from a coding agent): print a link to approve in the browser, then exit"),
            )
            .arg(
                Arg::new("finish")
                    .long("finish")
                    .action(ArgAction::SetTrue)
                    .conflicts_with("token")
                    .help("Step 2: after approving the link from --start, save the login"),
            )
            .arg(
                Arg::new("wait")
                    .long("wait")
                    .value_name("SECONDS")
                    .value_parser(value_parser!(u64))
                    .requires("finish")
                    .conflicts_with("start")
                    .help(format!(
                        "With --finish: how long to wait for the approval before giving up (default {DEFAULT_FINISH_WAIT_SECS})"
                    )),
            )
            .after_help(
                "Without a terminal (a coding agent such as Claude Code, or a script a person \
                 is watching), log in in two steps:\n  \
                 forklaunch login --start     prints a link; open it and approve\n  \
                 forklaunch login --finish    saves the login once approved\n\
                 For CI with no person at all, use --token with a service-account API key.\n\n\
                 With --account <name>, the login is stored in the keyring under that name \
                 and leaves every other login on this machine alone. See `forklaunch account`.",
            )
    }

    fn handler(&self, matches: &ArgMatches) -> Result<()> {
        if let Some(token) = matches.get_one::<String>("token") {
            login_with_token(token)?;
        } else if matches.get_flag("start") {
            // Nothing is logged in yet, so the keyring is left as it is.
            return start_login();
        } else if matches.get_flag("finish") {
            let wait = matches
                .get_one::<u64>("wait")
                .copied()
                .unwrap_or(DEFAULT_FINISH_WAIT_SECS);
            finish_login(Duration::from_secs(wait))?;
        } else if let Ok(token) = std::env::var("FORKLAUNCH_API_TOKEN") {
            login_with_token(&token)?;
        } else {
            login()?;
        }

        // `--account <name>` (or FORKLAUNCH_ACCOUNT, or the application's
        // binding) sent the login to that account's slot in the keyring.
        if let Some(saved) = crate::core::accounts::after_login()? {
            let mut stdout = StandardStream::stdout(ColorChoice::Always);
            log_info!(stdout, "{}", saved);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::{BufRead, BufReader, Read},
        net::TcpListener,
        sync::{Arc, Mutex},
        thread::JoinHandle,
    };

    use super::*;

    /// The decision itself, without touching process-wide state: a terminal
    /// on both ends, or the explicit override.
    #[test]
    fn the_device_flow_needs_a_terminal_or_the_override() {
        assert!(device_login_decision(false, true, true));
        assert!(!device_login_decision(false, false, true));
        assert!(!device_login_decision(false, true, false));
        assert!(device_login_decision(true, false, false));
    }

    /// Under `cargo test` stdin is not a terminal — the CI shape — so `login`
    /// refuses immediately and names the two-step route first, then the
    /// headless one, instead of polling until the code expires.
    #[test]
    fn login_without_a_terminal_fails_fast_and_says_what_to_do() {
        if device_login_is_usable() {
            return; // a developer running the suite from a real terminal
        }
        let err = login().unwrap_err().to_string();
        let start = err.find("--start").expect(&err);
        let token = err.find("--token").expect(&err);
        assert!(start < token, "the two-step flow leads: {err}");
        assert!(err.contains("--finish"), "{err}");
        assert!(err.contains("FORKLAUNCH_API_TOKEN"), "{err}");
        assert!(err.contains("FORKLAUNCH_FORCE_DEVICE_LOGIN"), "{err}");
    }

    #[test]
    fn the_no_terminal_message_carries_the_account_the_user_typed() {
        let hint = account_hint_for(&AccountSource::Flag, Some("forklaunch"));
        let message = no_terminal_message(&hint);
        assert!(
            message.contains("forklaunch login --start --account forklaunch"),
            "{message}"
        );
        assert!(
            message.contains("forklaunch login --finish --account forklaunch"),
            "{message}"
        );
        // The first two lines are the copyable commands.
        let lines: Vec<&str> = message.lines().collect();
        assert!(
            lines[1]
                .trim_start()
                .starts_with("forklaunch login --start")
        );
        assert!(
            lines[2]
                .trim_start()
                .starts_with("forklaunch login --finish")
        );
    }

    #[test]
    fn only_a_typed_account_flag_is_repeated_in_hints() {
        assert_eq!(
            account_hint_for(&AccountSource::Flag, Some("acme")),
            " --account acme"
        );
        assert_eq!(account_hint_for(&AccountSource::Env, Some("acme")), "");
        assert_eq!(account_hint_for(&AccountSource::Default, Some("acme")), "");
        assert_eq!(account_hint_for(&AccountSource::Flag, None), "");
    }

    fn parse(args: &[&str]) -> std::result::Result<ArgMatches, clap::Error> {
        let mut argv = vec!["login"];
        argv.extend_from_slice(args);
        LoginCommand::new()
            .command()
            .version("0.0.0")
            .try_get_matches_from(argv)
    }

    #[test]
    fn start_and_finish_parse_and_exclude_each_other_and_token() {
        let m = parse(&["--start"]).unwrap();
        assert!(m.get_flag("start") && !m.get_flag("finish"));

        let m = parse(&["--finish", "--wait", "30"]).unwrap();
        assert!(m.get_flag("finish"));
        assert_eq!(m.get_one::<u64>("wait"), Some(&30));

        assert!(parse(&["--start", "--finish"]).is_err());
        assert!(parse(&["--start", "--token", "x"]).is_err());
        assert!(parse(&["--finish", "--token", "x"]).is_err());
        // --wait only means something to --finish.
        assert!(parse(&["--wait", "30"]).is_err());
        assert!(parse(&["--start", "--wait", "30"]).is_err());
        // Plain login is unchanged.
        let m = parse(&[]).unwrap();
        assert!(!m.get_flag("start") && !m.get_flag("finish"));
    }

    #[test]
    fn pending_logins_are_kept_per_account() {
        let dir = Path::new("/home/u/.forklaunch");
        assert_eq!(
            pending_login_path(dir, Some("acme")),
            dir.join("pending-login/accounts/acme.toml")
        );
        assert_eq!(
            pending_login_path(dir, None),
            dir.join("pending-login/default.toml")
        );
        assert_ne!(
            pending_login_path(dir, Some("default")),
            pending_login_path(dir, None)
        );
    }

    fn device(
        complete: Option<&str>,
        interval: Option<i64>,
        expires: Option<i64>,
    ) -> DeviceCodeResponse {
        DeviceCodeResponse {
            device_code: "dev-secret".into(),
            user_code: "ABCD-EFGH".into(),
            verification_uri: "https://example.test/device".into(),
            verification_uri_complete: complete.map(str::to_string),
            interval,
            expires_in: expires,
        }
    }

    #[test]
    fn the_one_click_link_is_preferred_and_defaults_fill_gaps() {
        let p = pending_from_device_code(
            device(
                Some("https://example.test/device?user_code=ABCD-EFGH"),
                Some(7),
                Some(1800),
            ),
            "https://iam",
            Some("acme".into()),
            1000,
        );
        assert_eq!(
            p.verification_url,
            "https://example.test/device?user_code=ABCD-EFGH"
        );
        assert_eq!(p.interval_secs, 7);
        assert_eq!(p.expires_at, 2800);
        assert_eq!(p.account.as_deref(), Some("acme"));

        let p = pending_from_device_code(device(None, None, None), "https://iam", None, 1000);
        assert_eq!(p.verification_url, "https://example.test/device");
        assert_eq!(p.interval_secs, DEFAULT_POLL_INTERVAL_SECS);
        assert_eq!(p.expires_at, 1000 + DEFAULT_DEVICE_CODE_LIFETIME_SECS);
    }

    fn sample_pending(api_url: &str, expires_at: i64) -> PendingLogin {
        PendingLogin {
            api_url: api_url.to_string(),
            account: Some("acme".into()),
            device_code: "dev-secret".into(),
            user_code: "ABCD-EFGH".into(),
            verification_url: "https://example.test/device?user_code=ABCD-EFGH".into(),
            interval_secs: 0,
            expires_at,
        }
    }

    #[test]
    fn the_pending_file_round_trips_owner_only() {
        let tmp = tempfile::tempdir().unwrap();
        let path = pending_login_path(tmp.path(), Some("acme"));
        assert!(read_pending(&path).unwrap().is_none());

        let pending = sample_pending("https://iam", 4_000_000_000);
        write_pending(&path, &pending).unwrap();
        assert!(read_pending(&path).unwrap().unwrap() == pending);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
            let dir_mode = fs::metadata(path.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(dir_mode, 0o700);

            // A file left with looser permissions is replaced, not kept.
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
            write_pending(&path, &pending).unwrap();
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[test]
    fn an_unreadable_pending_file_counts_as_none_and_is_removed() {
        let tmp = tempfile::tempdir().unwrap();
        let path = pending_login_path(tmp.path(), None);
        write_private_file(&path, "not = [valid").unwrap();
        assert!(read_pending(&path).unwrap().is_none());
        assert!(!path.exists());
    }

    #[test]
    fn finishing_without_a_pending_login_says_to_start() {
        let tmp = tempfile::tempdir().unwrap();
        let client = reqwest::blocking::Client::new();
        let err = finish_login_at(
            &client,
            "http://127.0.0.1:9",
            &pending_login_path(tmp.path(), Some("acme")),
            &tmp.path().join("token"),
            Duration::ZERO,
            " --account acme",
        )
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("forklaunch login --start --account acme"),
            "{err}"
        );
    }

    #[test]
    fn an_expired_pending_login_is_removed_and_says_to_start_again() {
        let tmp = tempfile::tempdir().unwrap();
        let path = pending_login_path(tmp.path(), None);
        write_pending(&path, &sample_pending("http://127.0.0.1:9", 1)).unwrap();
        let client = reqwest::blocking::Client::new();
        let err = finish_login_at(
            &client,
            "http://127.0.0.1:9",
            &path,
            &tmp.path().join("token"),
            Duration::ZERO,
            "",
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("expired"), "{err}");
        assert!(err.contains("forklaunch login --start"), "{err}");
        assert!(!path.exists());
    }

    #[test]
    fn a_pending_login_for_another_server_is_not_finished() {
        let tmp = tempfile::tempdir().unwrap();
        let path = pending_login_path(tmp.path(), None);
        write_pending(&path, &sample_pending("https://other", 4_000_000_000)).unwrap();
        let client = reqwest::blocking::Client::new();
        let err = finish_login_at(
            &client,
            "http://127.0.0.1:9",
            &path,
            &tmp.path().join("token"),
            Duration::ZERO,
            "",
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("--start"), "{err}");
    }

    #[test]
    fn token_responses_are_classified() {
        assert!(
            classify_token_response(true, r#"{"access_token":"s"}"#)
                == PollOutcome::Approved("s".into())
        );
        assert!(
            classify_token_response(false, r#"{"error":"authorization_pending"}"#)
                == PollOutcome::Pending
        );
        assert!(
            classify_token_response(false, r#"{"error":"slow_down"}"#) == PollOutcome::SlowDown
        );
        assert!(
            classify_token_response(false, r#"{"error":"access_denied"}"#) == PollOutcome::Denied
        );
        assert!(
            classify_token_response(false, r#"{"error":"expired_token"}"#) == PollOutcome::Expired
        );
        assert!(
            classify_token_response(
                false,
                r#"{"error":"invalid_grant","error_description":"bad"}"#
            ) == PollOutcome::Failed("bad".into())
        );
        assert!(matches!(
            classify_token_response(false, "<html>"),
            PollOutcome::Failed(_)
        ));
        assert!(matches!(
            classify_token_response(true, "{}"),
            PollOutcome::Failed(_)
        ));
    }

    /// Feed `wait_for_approval` a scripted sequence of poll outcomes.
    fn scripted(
        outcomes: Vec<PollOutcome>,
    ) -> (impl FnMut() -> Result<PollOutcome>, Arc<Mutex<usize>>) {
        let calls = Arc::new(Mutex::new(0usize));
        let counter = calls.clone();
        let mut outcomes = outcomes.into_iter();
        (
            move || {
                *counter.lock().unwrap() += 1;
                Ok(outcomes.next().expect("polled more often than scripted"))
            },
            calls,
        )
    }

    #[test]
    fn waiting_ends_on_approval_after_pending_and_slow_down() {
        let (poll, calls) = scripted(vec![
            PollOutcome::Pending,
            PollOutcome::SlowDown,
            PollOutcome::Approved("s".into()),
        ]);
        let mut slowed = vec![];
        let result = wait_for_approval(poll, Duration::ZERO, None, true, |i| {
            slowed.push(i);
            Ok(())
        })
        .unwrap();
        assert!(result == WaitResult::Approved("s".into()));
        assert_eq!(*calls.lock().unwrap(), 3);
        // slow_down adds five seconds to the interval (RFC 8628 §3.5).
        assert_eq!(slowed, vec![Duration::from_secs(5)]);
    }

    #[test]
    fn waiting_reports_denied_and_expired() {
        let (poll, _) = scripted(vec![PollOutcome::Pending, PollOutcome::Denied]);
        assert!(
            wait_for_approval(poll, Duration::ZERO, None, true, |_| Ok(())).unwrap()
                == WaitResult::Denied
        );
        let (poll, _) = scripted(vec![PollOutcome::Expired]);
        assert!(
            wait_for_approval(poll, Duration::ZERO, None, true, |_| Ok(())).unwrap()
                == WaitResult::Expired
        );
        let (poll, _) = scripted(vec![PollOutcome::Failed("boom".into())]);
        assert!(wait_for_approval(poll, Duration::ZERO, None, true, |_| Ok(())).is_err());
    }

    /// A bounded wait polls once straight away, then gives up rather than
    /// sleep past its deadline, and hands back any slowed-down interval.
    #[test]
    fn a_bounded_wait_gives_up_with_the_interval_to_keep() {
        let (poll, calls) = scripted(vec![PollOutcome::SlowDown]);
        let result = wait_for_approval(
            poll,
            Duration::from_secs(1),
            Some(Instant::now() + Duration::from_secs(2)),
            true,
            |_| Ok(()),
        )
        .unwrap();
        assert!(
            result
                == WaitResult::NotYet {
                    interval: Duration::from_secs(6)
                }
        );
        assert_eq!(*calls.lock().unwrap(), 1);
    }

    // -- A local HTTP server standing in for the IAM device endpoints. ------

    /// Serve one canned `(status, body)` per request, in order, and record
    /// each request line and body.
    fn serve(responses: Vec<(u16, String)>) -> (String, Arc<Mutex<Vec<String>>>, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let record = seen.clone();
        let handle = std::thread::spawn(move || {
            for (status, body) in responses {
                let (stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request_line = String::new();
                reader.read_line(&mut request_line).unwrap();
                let mut length = 0usize;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" || line.is_empty() {
                        break;
                    }
                    if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        length = v.trim().parse().unwrap();
                    }
                }
                let mut request_body = vec![0u8; length];
                reader.read_exact(&mut request_body).unwrap();
                record.lock().unwrap().push(format!(
                    "{} {}",
                    request_line.trim(),
                    String::from_utf8_lossy(&request_body)
                ));
                let mut stream = stream;
                write!(
                    stream,
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });
        (url, seen, handle)
    }

    #[test]
    fn start_then_finish_against_a_local_server() {
        let tmp = tempfile::tempdir().unwrap();
        let pending_path = pending_login_path(tmp.path(), Some("acme"));
        let token_path = tmp.path().join("accounts/acme.toml");
        let jwt = "header.payload.sig";
        let (url, seen, handle) = serve(vec![
            (
                200,
                r#"{"device_code":"dev-secret","user_code":"ABCD-EFGH","verification_uri":"https://x/device","verification_uri_complete":"https://x/device?user_code=ABCD-EFGH","interval":0,"expires_in":600}"#.into(),
            ),
            (400, r#"{"error":"authorization_pending"}"#.into()),
            (200, r#"{"access_token":"session-secret"}"#.into()),
            (200, format!(r#"{{"token":"{jwt}","expiresIn":3600}}"#)),
        ]);
        let client = reqwest::blocking::Client::new();

        let pending = start_login_at(&client, &url, Some("acme".into()), &pending_path).unwrap();
        assert_eq!(
            pending.verification_url,
            "https://x/device?user_code=ABCD-EFGH"
        );
        assert!(pending_path.exists());

        // The first --finish polls once, finds it pending, and leaves the
        // pending login in place.
        let outcome = finish_login_at(
            &client,
            &url,
            &pending_path,
            &token_path,
            Duration::ZERO,
            "",
        )
        .unwrap();
        assert!(matches!(outcome, FinishOutcome::NotYet(_)));
        assert!(pending_path.exists());
        assert!(!token_path.exists());
        let message = match outcome {
            FinishOutcome::NotYet(p) => not_approved_message(&p, " --account acme"),
            _ => unreachable!(),
        };
        assert!(
            message.contains("forklaunch login --finish --account acme"),
            "{message}"
        );
        assert!(!message.contains("dev-secret"), "{message}");

        // The second is approved: the login is stored and the pending one
        // removed.
        let outcome = finish_login_at(
            &client,
            &url,
            &pending_path,
            &token_path,
            Duration::ZERO,
            "",
        )
        .unwrap();
        assert!(outcome == FinishOutcome::LoggedIn);
        assert!(!pending_path.exists());
        let stored: TokenData = toml::from_str(&fs::read_to_string(&token_path).unwrap()).unwrap();
        assert_eq!(stored.access_token, jwt);
        assert_eq!(stored.refresh_token, "session-secret");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&token_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        handle.join().unwrap();
        let seen = seen.lock().unwrap();
        assert!(seen[0].starts_with("POST /api/auth/device/code"));
        assert!(
            seen[1].starts_with("POST /api/auth/device/token") && seen[1].contains("dev-secret")
        );
        assert!(seen[3].starts_with("GET /api/auth/token"));
    }

    #[test]
    fn a_denied_login_removes_the_pending_file() {
        let tmp = tempfile::tempdir().unwrap();
        let (url, _, handle) = serve(vec![(400, r#"{"error":"access_denied"}"#.into())]);
        let path = pending_login_path(tmp.path(), None);
        write_pending(&path, &sample_pending(&url, 4_000_000_000)).unwrap();
        let client = reqwest::blocking::Client::new();
        let err = finish_login_at(
            &client,
            &url,
            &path,
            &tmp.path().join("token"),
            Duration::ZERO,
            "",
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("denied") && err.contains("--start"), "{err}");
        assert!(!path.exists());
        handle.join().unwrap();
    }

    #[test]
    fn a_slow_down_is_remembered_for_the_next_finish() {
        let tmp = tempfile::tempdir().unwrap();
        let (url, _, handle) = serve(vec![(400, r#"{"error":"slow_down"}"#.into())]);
        let path = pending_login_path(tmp.path(), None);
        write_pending(&path, &sample_pending(&url, 4_000_000_000)).unwrap();
        let client = reqwest::blocking::Client::new();
        let outcome = finish_login_at(
            &client,
            &url,
            &path,
            &tmp.path().join("token"),
            Duration::ZERO,
            "",
        )
        .unwrap();
        assert!(matches!(outcome, FinishOutcome::NotYet(_)));
        assert_eq!(read_pending(&path).unwrap().unwrap().interval_secs, 5);
        handle.join().unwrap();
    }

    #[test]
    fn expiry_is_described_in_minutes() {
        assert!(describe_expiry(1600, 1000).contains("in 10 minutes"));
        assert!(describe_expiry(1030, 1000).contains("in 1 minute)"));
    }
}
