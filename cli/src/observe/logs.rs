use std::{
    collections::{HashSet, VecDeque},
    io::Write,
    thread::sleep,
    time::Duration,
};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use clap::{Arg, ArgAction, ArgMatches, Command};
use serde::{Deserialize, Serialize};
use termcolor::{Color, ColorChoice, ColorSpec, StandardStream, WriteColor};

use crate::{
    CliCommand,
    constants::get_observability_api_url,
    core::{
        command::command,
        http_client::get,
        validate::{require_integration, require_manifest},
    },
};

#[derive(Debug)]
pub(super) struct LogsCommand;

impl LogsCommand {
    pub(super) fn new() -> Self {
        Self
    }
}

impl CliCommand for LogsCommand {
    fn command(&self) -> Command {
        command("logs", "Query or live-tail logs for a ForkLaunch application")
            .arg(
                Arg::new("base_path")
                    .short('p')
                    .long("path")
                    .help("The application path"),
            )
            .arg(
                Arg::new("environment")
                    .short('e')
                    .long("environment")
                    .required(true)
                    .help("Environment to inspect (for example: dev, staging, production)"),
            )
            .arg(
                Arg::new("region")
                    .short('r')
                    .long("region")
                    .help("Cloud region to inspect (for example: us-west-2). Without it, every region the environment runs in is searched"),
            )
            .arg(
                Arg::new("service")
                    .short('s')
                    .long("service")
                    .help("Filter to a specific service or worker name"),
            )
            .arg(
                Arg::new("deployment")
                    .long("deployment")
                    .help("Filter to logs emitted by tasks of one deployment id"),
            )
            .arg(
                Arg::new("level")
                    .long("level")
                    .help("Filter by log level (error, warn, info, debug)"),
            )
            .arg(
                Arg::new("query")
                    .short('q')
                    .long("query")
                    .help("Only lines containing this text"),
            )
            .arg(
                Arg::new("source")
                    .long("source")
                    .value_parser(["otel", "cloudwatch"])
                    .default_value("otel")
                    .help(
                        "Log source: otel = the app's OpenTelemetry pipeline (structured, filter-rich); \
                         cloudwatch = raw container stdout/stderr captured by the platform (survives \
                         crashes that happen before the OTel exporter flushes). The otel source keeps \
                         7 days of logs by default",
                    ),
            )
            .arg(
                Arg::new("since")
                    .long("since")
                    .conflicts_with("range")
                    .help(
                        "Return logs newer than this ISO timestamp (for example: \
                         2026-11-25T00:00:00Z). Cannot be combined with --range",
                    ),
            )
            .arg(
                Arg::new("range")
                    .long("range")
                    .value_parser(TIME_RANGES)
                    .help(
                        "How far back to look: 15m, 1h, 6h, 24h, 7d or 30d. Defaults to 24h \
                         when --since is not given",
                    ),
            )
            .arg(
                Arg::new("limit")
                    .long("limit")
                    .default_value("100")
                    .value_parser(clap::value_parser!(u32))
                    .help("Maximum number of log lines to fetch"),
            )
            .arg(
                Arg::new("follow")
                    .short('f')
                    .long("follow")
                    .help("Stream new logs as they arrive (live-tail)")
                    .action(ArgAction::SetTrue),
            )
            .arg(
                Arg::new("json")
                    .long("json")
                    .help("Output raw JSON instead of formatted terminal output")
                    .action(ArgAction::SetTrue),
            )
    }

    fn handler(&self, matches: &ArgMatches) -> Result<()> {
        let (_app_root, manifest) = require_manifest(matches)?;
        let application_id = require_integration(&manifest)?;
        let environment = matches
            .get_one::<String>("environment")
            .context("--environment is required")?
            .to_string();
        let source = matches
            .get_one::<String>("source")
            .map(String::as_str)
            .unwrap_or("otel");
        let filters = LogFilters {
            environment,
            region: matches.get_one::<String>("region").cloned(),
            service: matches.get_one::<String>("service").cloned(),
            deployment_id: matches.get_one::<String>("deployment").cloned(),
            level: matches.get_one::<String>("level").cloned(),
            query: matches.get_one::<String>("query").cloned(),
            since: matches.get_one::<String>("since").cloned(),
            time_range: resolve_time_range(
                matches.get_one::<String>("range").map(String::as_str),
                matches.contains_id("since"),
            ),
            // The server defaults to the OTel/Loki pipeline; only "cloudwatch"
            // needs to be sent explicitly.
            source: (source == "cloudwatch").then(|| source.to_string()),
        };
        // Raw container output carries no OTel resource attributes, so a
        // deployment filter would be silently ignored server-side — reject it
        // instead of returning results that look filtered but aren't.
        if filters.source.is_some() && filters.deployment_id.is_some() {
            anyhow::bail!(
                "--deployment filters on OTel resource attributes, which raw CloudWatch \
                 output does not carry. Drop --deployment or use --source otel."
            );
        }
        let limit: u32 = matches.get_one::<u32>("limit").copied().unwrap_or(100);
        let follow = matches.get_flag("follow");
        let json_output = matches.get_flag("json");

        if follow {
            if filters.source.is_some() {
                anyhow::bail!(
                    "--follow streams from the OTel pipeline and cannot be combined with \
                     --source cloudwatch. Poll instead: fl observe logs --source cloudwatch --since <ts>"
                );
            }
            stream_logs(&application_id, &filters, limit, json_output)
        } else {
            query_logs(&application_id, &filters, limit, json_output)
        }
    }
}

/// Server-side log filters forwarded as query params (see the observability
/// API's ServiceLogsQuerySchema).
#[derive(Clone)]
struct LogFilters {
    environment: String,
    region: Option<String>,
    service: Option<String>,
    deployment_id: Option<String>,
    level: Option<String>,
    query: Option<String>,
    since: Option<String>,
    /// Lookback window sent as `timeRange`. None only when `--since` is set,
    /// because the server lets `since` override the window anyway.
    time_range: Option<String>,
    /// "cloudwatch" to read raw container stdout/stderr; None = OTel/Loki (server default).
    source: Option<String>,
}

/// Lookback windows the observability API accepts (its timeRangeEnum).
const TIME_RANGES: [&str; 6] = ["15m", "1h", "6h", "24h", "7d", "30d"];

/// Without a range the server falls back to one hour, which hid most of a
/// day's logs. Ask for 24 hours unless the caller chose a window or `--since`.
const DEFAULT_TIME_RANGE: &str = "24h";

fn resolve_time_range(range: Option<&str>, since_given: bool) -> Option<String> {
    match (range, since_given) {
        (Some(range), _) => Some(range.to_string()),
        (None, true) => None,
        (None, false) => Some(DEFAULT_TIME_RANGE.to_string()),
    }
}

// ── HTTP query (no --follow) ──────────────────────────────────────────────────

fn query_logs(
    application_id: &str,
    filters: &LogFilters,
    limit: u32,
    json_output: bool,
) -> Result<()> {
    let response = fetch_logs(
        application_id,
        &PageRequest {
            filters,
            limit,
            direction: Direction::Backward,
            cursor: None,
        },
    )?;

    if json_output {
        println!("{}", serde_json::to_string_pretty(&response)?);
    } else {
        print_logs(&response.logs)?;
    }

    Ok(())
}

/// Which end of the time window a page is read from. The one-shot query and
/// the opening page of a tail want the newest lines (`Backward`); a tail's
/// polls walk forward from a cursor so a burst is read in order, not skipped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Direction {
    Backward,
    Forward,
}

impl Direction {
    fn as_param(self) -> &'static str {
        match self {
            Direction::Backward => "backward",
            Direction::Forward => "forward",
        }
    }
}

/// One page request: the filters plus where to read from.
struct PageRequest<'a> {
    filters: &'a LogFilters,
    limit: u32,
    direction: Direction,
    /// Server-side `cursor`. With `Forward`, the server starts the window at
    /// the cursor's second (inclusive) and ends it at its own current time.
    cursor: Option<String>,
}

fn build_logs_url(api_url: &str, application_id: &str, page: &PageRequest) -> String {
    let filters = page.filters;
    let mut url = format!(
        "{}/applications/{}/logs?environment={}&limit={}&direction={}",
        api_url,
        application_id,
        urlencoding::encode(&filters.environment),
        page.limit,
        page.direction.as_param(),
    );
    let mut push_param = |key: &str, value: &Option<String>| {
        if let Some(v) = value {
            url.push_str(&format!("&{}={}", key, urlencoding::encode(v)));
        }
    };
    push_param("region", &filters.region);
    push_param("service", &filters.service);
    push_param("deploymentId", &filters.deployment_id);
    push_param("level", &filters.level);
    push_param("q", &filters.query);
    push_param("since", &filters.since);
    push_param("timeRange", &filters.time_range);
    push_param("source", &filters.source);
    push_param("cursor", &page.cursor);
    url
}

/// A non-success HTTP status from the observability API. Kept as a typed
/// error so the live tail can tell an auth failure (stop) from a transient
/// one such as a 502 during a redeploy (retry).
#[derive(Debug)]
struct ApiStatusError {
    status: u16,
    body: String,
}

impl std::fmt::Display for ApiStatusError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Observability API returned {} — {}",
            self.status, self.body
        )
    }
}

impl std::error::Error for ApiStatusError {}

fn fetch_logs(application_id: &str, page: &PageRequest) -> Result<LogsResponse> {
    let url = build_logs_url(&get_observability_api_url(), application_id, page);

    let response = get(&url).with_context(|| "Failed to reach observability API")?;

    if !response.status().is_success() {
        let status = response.status().as_u16();
        let body = response
            .text()
            .unwrap_or_else(|_| "unknown error".to_string());
        return Err(ApiStatusError { status, body }.into());
    }

    response
        .json()
        .with_context(|| "Failed to parse logs response")
}

// ── Live tail (--follow) ──────────────────────────────────────────────────────

/// How long the tail waits between polls once it has caught up.
const POLL_INTERVAL: Duration = Duration::from_secs(2);

/// Each poll reaches this far back past the newest line already printed, so a
/// service whose OTel batch reaches Loki a few seconds late is not skipped.
/// Lines seen twice because of the overlap are dropped by id.
const LATE_ARRIVAL_OVERLAP_SECONDS: i64 = 10;

/// Upper bound on remembered log ids. It must cover every line that can fall
/// inside one overlap window; past that it only bounds memory on a long tail.
const SEEN_IDS_CAPACITY: usize = 50_000;

/// Page size for polls. `--limit` sets how much history the tail opens with;
/// polls ask for more so ordinary bursts fit in one page.
const POLL_PAGE_LIMIT: u32 = 1_000;

/// The observability API's largest page (LOG_QUERY_PAGE_BOUNDS.maxLimit).
const MAX_PAGE_LIMIT: u32 = 5_000;

/// Backoff after a failed poll: starts here, doubles, and stops growing at
/// `RETRY_MAX`.
const RETRY_INITIAL: Duration = Duration::from_secs(2);
const RETRY_MAX: Duration = Duration::from_secs(30);

/// Live-tail by polling the same HTTP endpoint the one-shot query uses.
///
/// The server does push logs over its WebSocket channel (platform #260), and
/// ws upgrades are routed through 443 (platform #1436). The old client printed
/// nothing for a different reason: it read `data.logs`, while the server sends
/// `data` as a bare array. Polling is still the better design, because the WS
/// subscription only carries service, environment and deployment: `--level`,
/// `-q` and `--region` never applied to a WS follow. A poll goes through the
/// same request as the one-shot query, so every filter applies.
///
/// The opening page reads backward, so the tail starts with the newest
/// history. Every poll after that reads *forward* from a cursor, so a burst
/// larger than one page is walked through over several polls instead of
/// being skipped. While a page comes back full the tail polls again at once.
/// The server's cursor has one-second resolution, so if a single second holds
/// more lines than a page, the page size is doubled (up to the server's
/// maximum) until that second fits.
fn stream_logs(
    application_id: &str,
    filters: &LogFilters,
    limit: u32,
    json_output: bool,
) -> Result<()> {
    let opening_page = fetch_logs(
        application_id,
        &PageRequest {
            filters,
            limit,
            direction: Direction::Backward,
            cursor: None,
        },
    )?;
    let poll_limit = POLL_PAGE_LIMIT.max(limit).min(MAX_PAGE_LIMIT);
    let (mut tail, opening) = Tail::open(opening_page, SEEN_IDS_CAPACITY, poll_limit);

    let print = |entries: &[LogEntry]| -> Result<()> {
        if json_output {
            print_logs_json(entries)
        } else {
            print_logs(entries)
        }
    };

    print(&opening)?;
    if !json_output {
        let mut stdout = StandardStream::stdout(ColorChoice::Always);
        stdout.set_color(ColorSpec::new().set_fg(Some(Color::Cyan)).set_bold(true))?;
        writeln!(
            stdout,
            "Streaming logs for {} ({})…  Ctrl+C to stop",
            application_id, filters.environment
        )?;
        stdout.reset()?;
    }

    // Polls read from the cursor; `since` would only be ignored next to it.
    let poll_filters = LogFilters {
        since: None,
        ..filters.clone()
    };
    run_tail(
        &mut tail,
        |cursor, page_limit| {
            fetch_logs(
                application_id,
                &PageRequest {
                    filters: &poll_filters,
                    limit: page_limit,
                    direction: Direction::Forward,
                    cursor: Some(cursor),
                },
            )
        },
        sleep,
        print,
        None,
    )
}

/// The polling loop, with the fetch, the pause and the output passed in so
/// tests can drive it. Runs until an auth failure or a print error, or for
/// `max_polls` polls when given.
fn run_tail<F, S, P>(
    tail: &mut Tail,
    mut fetch: F,
    mut pause: S,
    mut print: P,
    max_polls: Option<usize>,
) -> Result<()>
where
    F: FnMut(String, u32) -> Result<LogsResponse>,
    S: FnMut(Duration),
    P: FnMut(&[LogEntry]) -> Result<()>,
{
    let mut backoff = RETRY_INITIAL;
    let mut polls = 0;
    pause(POLL_INTERVAL);

    loop {
        if max_polls.is_some_and(|max| polls >= max) {
            return Ok(());
        }
        polls += 1;

        match fetch(tail.next_cursor(), tail.poll_limit) {
            Ok(page) => {
                backoff = RETRY_INITIAL;
                let absorbed = tail.absorb(page);
                if absorbed.skipped_ahead {
                    eprintln!(
                        "More than {} log lines share one second; the rest of that second \
                         was skipped.",
                        tail.max_poll_limit
                    );
                }
                if !absorbed.fresh.is_empty() {
                    print(&absorbed.fresh)?;
                }
                if !tail.catching_up {
                    pause(POLL_INTERVAL);
                }
            }
            Err(error) if is_auth_failure(&error) => {
                return Err(error.context("Log tail stopped: not authorized"));
            }
            Err(error) => {
                eprintln!(
                    "Log poll failed: {:#}. Retrying in {}s…",
                    error,
                    backoff.as_secs()
                );
                pause(backoff);
                backoff = (backoff * 2).min(RETRY_MAX);
            }
        }
    }
}

/// Only an auth failure ends the tail. Everything else, including a 502
/// during a redeploy or the "all log targets failed" 500, is retried.
fn is_auth_failure(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<ApiStatusError>()
        .is_some_and(|e| e.status == 401 || e.status == 403)
}

/// Where the tail has read up to.
struct Tail {
    seen: SeenLogIds,
    /// Timestamp of the newest line read so far (server time).
    cursor: DateTime<Utc>,
    /// The last page came back full, so more lines are waiting. The next poll
    /// starts exactly at the cursor instead of reaching back for late lines.
    catching_up: bool,
    /// Page size for the next poll.
    poll_limit: u32,
    /// Page size polls start at, and return to once a page is not full.
    base_poll_limit: u32,
    /// Largest page size to grow to before giving up on a crowded second.
    max_poll_limit: u32,
}

/// What one forward page added.
struct Absorbed {
    /// Lines not printed before, oldest first.
    fresh: Vec<LogEntry>,
    /// A full page at the largest page size did not move the cursor, so the
    /// cursor was pushed one second ahead to avoid fetching it forever.
    skipped_ahead: bool,
}

impl Tail {
    /// Starts a tail from the opening (backward) page and returns the lines
    /// to print first, oldest first.
    fn open(page: LogsResponse, seen_capacity: usize, poll_limit: u32) -> (Self, Vec<LogEntry>) {
        let mut seen = SeenLogIds::new(seen_capacity);
        let mut entries = page.logs;
        sort_ascending(&mut entries);
        entries.retain(|entry| seen.insert(entry.id.clone()));

        // With no history, start from the server's own clock (`end`), not
        // this machine's: a laptop clock that runs ahead would skip lines.
        let cursor = newest_timestamp(&entries)
            .or_else(|| page.end.as_deref().and_then(parse_timestamp))
            .unwrap_or_else(Utc::now);

        (
            Self {
                seen,
                cursor,
                catching_up: false,
                poll_limit,
                base_poll_limit: poll_limit,
                max_poll_limit: MAX_PAGE_LIMIT.max(poll_limit),
            },
            entries,
        )
    }

    /// The `cursor` to send with the next forward poll.
    fn next_cursor(&self) -> String {
        let start = if self.catching_up {
            self.cursor
        } else {
            self.cursor - chrono::Duration::seconds(LATE_ARRIVAL_OVERLAP_SECONDS)
        };
        format_timestamp(start)
    }

    fn absorb(&mut self, page: LogsResponse) -> Absorbed {
        let full = page.logs.len() >= self.poll_limit as usize;
        let newest = newest_timestamp(&page.logs);

        let mut fresh = page.logs;
        sort_ascending(&mut fresh);
        fresh.retain(|entry| self.seen.insert(entry.id.clone()));

        let was_catching_up = self.catching_up;
        let mut skipped_ahead = false;
        match newest {
            Some(newest) if newest > self.cursor => {
                self.cursor = newest;
                self.catching_up = full;
            }
            _ if full => {
                // A full page that did not move forward. If it came from the
                // overlap window, retry from the cursor itself. If it already
                // started at the cursor, one second holds more lines than a
                // page: grow the page, and only step past the second once the
                // page is as large as the server allows.
                if was_catching_up {
                    if self.poll_limit < self.max_poll_limit {
                        self.poll_limit = (self.poll_limit * 2).min(self.max_poll_limit);
                    } else {
                        self.cursor += chrono::Duration::seconds(1);
                        skipped_ahead = true;
                    }
                }
                self.catching_up = true;
            }
            _ => self.catching_up = false,
        }
        if !self.catching_up {
            self.poll_limit = self.base_poll_limit;
        }

        Absorbed {
            fresh,
            skipped_ahead,
        }
    }
}

fn newest_timestamp(entries: &[LogEntry]) -> Option<DateTime<Utc>> {
    entries
        .iter()
        .filter_map(|entry| parse_timestamp(&entry.timestamp))
        .max()
}

/// Remembers recently printed log ids so overlapping poll windows never print
/// a line twice. Bounded, evicting oldest first.
struct SeenLogIds {
    ids: HashSet<String>,
    order: VecDeque<String>,
    capacity: usize,
}

impl SeenLogIds {
    fn new(capacity: usize) -> Self {
        Self {
            ids: HashSet::new(),
            order: VecDeque::new(),
            capacity,
        }
    }

    /// Records an id, returning true if it had not been seen before.
    fn insert(&mut self, id: String) -> bool {
        if !self.ids.insert(id.clone()) {
            return false;
        }
        self.order.push_back(id);
        while self.order.len() > self.capacity {
            if let Some(evicted) = self.order.pop_front() {
                self.ids.remove(&evicted);
            }
        }
        true
    }
}

/// A tail reads oldest-first so new lines append at the bottom.
fn sort_ascending(entries: &mut [LogEntry]) {
    entries.sort_by_key(|entry| parse_timestamp(&entry.timestamp));
}

fn parse_timestamp(timestamp: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(timestamp)
        .ok()
        .map(|parsed| parsed.with_timezone(&Utc))
}

fn format_timestamp(timestamp: DateTime<Utc>) -> String {
    timestamp.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// `--follow --json` prints one entry per line (no response envelope), so the
/// stream can be piped into `jq` or another line-oriented tool.
fn print_logs_json(entries: &[LogEntry]) -> Result<()> {
    for entry in entries {
        println!("{}", serde_json::to_string(entry)?);
    }
    Ok(())
}

// ── Display ───────────────────────────────────────────────────────────────────

fn print_logs(logs: &[LogEntry]) -> Result<()> {
    let mut stdout = StandardStream::stdout(ColorChoice::Always);

    for entry in logs {
        let level = entry.display_level();
        let color = level_color(&level);

        stdout.set_color(ColorSpec::new().set_fg(Some(Color::White)))?;
        let ts_display = entry
            .timestamp
            .get(..19)
            .unwrap_or(&entry.timestamp)
            .replace('T', " ");
        write!(stdout, "{} ", ts_display)?;

        stdout.set_color(ColorSpec::new().set_fg(Some(color)).set_bold(true))?;
        write!(stdout, "{:<5} ", level.to_uppercase())?;

        stdout.reset()?;
        writeln!(stdout, "{}", entry.message)?;
    }

    Ok(())
}

fn level_color(level: &str) -> Color {
    match level.to_lowercase().as_str() {
        "error" => Color::Red,
        "warn" | "warning" => Color::Yellow,
        "info" => Color::Green,
        "debug" => Color::Cyan,
        _ => Color::White,
    }
}

// ── Types ─────────────────────────────────────────────────────────────────────

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct LogEntry {
    id: String,
    timestamp: String,
    level: Option<String>,
    message: String,
    #[serde(default)]
    labels: serde_json::Value,
}

impl LogEntry {
    /// The severity to display. The top-level `level` may be absent on older
    /// API versions (no indexed level label in Loki) — fall back to the
    /// structured-metadata severity the pipeline actually populates, and never
    /// invent a level: an unknown severity renders as "-", not "info".
    fn display_level(&self) -> String {
        if let Some(l) = self.level.as_deref() {
            if !l.is_empty() {
                return l.to_lowercase();
            }
        }
        for key in ["detected_level", "severity_text", "level"] {
            if let Some(l) = self.labels.get(key).and_then(|v| v.as_str()) {
                if !l.is_empty() {
                    return l.to_lowercase();
                }
            }
        }
        "-".to_string()
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct LogsResponse {
    logs: Vec<LogEntry>,
    #[serde(default)]
    available: bool,
    #[serde(default)]
    has_more: Option<bool>,
    #[serde(default)]
    next_cursor: Option<String>,
    /// End of the window the server searched, in server time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    end: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<ArgMatches, clap::Error> {
        let mut argv = vec!["logs", "-e", "production"];
        argv.extend_from_slice(args);
        LogsCommand::new()
            .command()
            .version("0.0.0-test")
            .try_get_matches_from(argv)
    }

    fn filters(time_range: Option<&str>, since: Option<&str>) -> LogFilters {
        LogFilters {
            environment: "production".to_string(),
            region: None,
            service: None,
            deployment_id: None,
            level: None,
            query: None,
            since: since.map(str::to_string),
            time_range: time_range.map(str::to_string),
            source: None,
        }
    }

    fn backward(filters: &LogFilters) -> PageRequest<'_> {
        PageRequest {
            filters,
            limit: 100,
            direction: Direction::Backward,
            cursor: None,
        }
    }

    #[test]
    fn accepts_every_range_the_api_accepts() {
        for range in TIME_RANGES {
            let matches = parse(&["--range", range]).expect(range);
            assert_eq!(matches.get_one::<String>("range").unwrap(), range);
        }
    }

    #[test]
    fn rejects_a_range_the_api_would_refuse() {
        assert!(parse(&["--range", "2h"]).is_err());
        assert!(parse(&["--range", "90d"]).is_err());
    }

    #[test]
    fn since_and_range_cannot_be_combined() {
        let err = parse(&["--since", "2026-11-25T00:00:00Z", "--range", "7d"]).unwrap_err();
        assert_eq!(err.kind(), clap::error::ErrorKind::ArgumentConflict);
    }

    #[test]
    fn defaults_to_24_hours_without_range_or_since() {
        assert_eq!(resolve_time_range(None, false).as_deref(), Some("24h"));
    }

    #[test]
    fn sends_no_range_when_since_is_given() {
        assert_eq!(resolve_time_range(None, true), None);
    }

    #[test]
    fn an_explicit_range_wins() {
        assert_eq!(resolve_time_range(Some("7d"), false).as_deref(), Some("7d"));
    }

    #[test]
    fn the_request_carries_the_time_range() {
        let url = build_logs_url(
            "https://api",
            "app-1",
            &backward(&filters(Some("24h"), None)),
        );
        assert!(url.contains("&timeRange=24h"), "{url}");
        assert!(!url.contains("since="), "{url}");
    }

    #[test]
    fn the_request_carries_since_without_a_range() {
        let url = build_logs_url(
            "https://api",
            "app-1",
            &backward(&filters(None, Some("2026-11-25T00:00:00Z"))),
        );
        assert!(url.contains("&since=2026-11-25T00%3A00%3A00Z"), "{url}");
        assert!(!url.contains("timeRange="), "{url}");
    }

    // ── Live tail ─────────────────────────────────────────────────────────────

    fn entry(id: &str, timestamp: &str) -> LogEntry {
        LogEntry {
            id: id.to_string(),
            timestamp: timestamp.to_string(),
            level: Some("info".to_string()),
            message: format!("message {}", id),
            labels: serde_json::Value::Null,
        }
    }

    fn page(logs: Vec<LogEntry>, end: Option<&str>) -> LogsResponse {
        LogsResponse {
            logs,
            available: true,
            has_more: None,
            next_cursor: None,
            end: end.map(str::to_string),
        }
    }

    fn ts(raw: &str) -> DateTime<Utc> {
        parse_timestamp(raw).expect("valid timestamp")
    }

    /// A stand-in for the observability API's forward read: every stored line
    /// at or after the cursor's second, oldest first, at most `limit`.
    fn forward_page(store: &[LogEntry], cursor: &str, limit: u32) -> LogsResponse {
        let from = ts(cursor).timestamp();
        let mut logs: Vec<LogEntry> = store
            .iter()
            .filter(|e| ts(&e.timestamp).timestamp() >= from)
            .map(|e| entry(&e.id, &e.timestamp))
            .collect();
        sort_ascending(&mut logs);
        logs.truncate(limit as usize);
        page(logs, None)
    }

    fn line_at(n: usize, base: DateTime<Utc>, step_ms: i64) -> LogEntry {
        let at = base + chrono::Duration::milliseconds(step_ms * n as i64);
        entry(&format!("burst-{n:04}"), &format_timestamp(at))
    }

    #[test]
    fn seen_ids_reports_only_first_occurrence() {
        let mut seen = SeenLogIds::new(10);
        assert!(seen.insert("a".to_string()));
        assert!(!seen.insert("a".to_string()));
        assert!(seen.insert("b".to_string()));
    }

    #[test]
    fn seen_ids_evicts_oldest_beyond_capacity() {
        let mut seen = SeenLogIds::new(2);
        seen.insert("a".to_string());
        seen.insert("b".to_string());
        seen.insert("c".to_string());
        assert!(seen.insert("a".to_string()));
        assert!(!seen.insert("c".to_string()));
    }

    #[test]
    fn seen_ids_stays_bounded() {
        let mut seen = SeenLogIds::new(3);
        for i in 0..100 {
            seen.insert(format!("id-{}", i));
        }
        assert_eq!(seen.ids.len(), 3);
        assert_eq!(seen.order.len(), 3);
    }

    #[test]
    fn sorts_oldest_first_so_a_tail_appends_downward() {
        let mut entries = vec![
            entry("newest", "2026-07-28T10:00:02.000Z"),
            entry("oldest", "2026-07-28T10:00:00.000Z"),
            entry("middle", "2026-07-28T10:00:01.000Z"),
        ];
        sort_ascending(&mut entries);
        let ids: Vec<&str> = entries.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, vec!["oldest", "middle", "newest"]);
    }

    #[test]
    fn parses_offset_timestamps_as_utc() {
        assert_eq!(
            format_timestamp(ts("2026-07-28T12:00:00.000+02:00")),
            "2026-07-28T10:00:00.000Z"
        );
        assert!(parse_timestamp("not-a-timestamp").is_none());
    }

    #[test]
    fn a_poll_reads_forward_from_the_cursor() {
        let f = filters(Some("24h"), None);
        let url = build_logs_url(
            "https://api",
            "app-1",
            &PageRequest {
                filters: &f,
                limit: 100,
                direction: Direction::Forward,
                cursor: Some("2026-11-25T00:00:00.000Z".to_string()),
            },
        );
        assert!(url.contains("&direction=forward"), "{url}");
        assert!(
            url.contains("&cursor=2026-11-25T00%3A00%3A00.000Z"),
            "{url}"
        );
    }

    #[test]
    fn an_empty_opening_page_starts_from_server_time() {
        let (tail, opening) = Tail::open(page(vec![], Some("2026-07-28T10:00:00.000Z")), 100, 100);
        assert!(opening.is_empty());
        assert_eq!(tail.cursor, ts("2026-07-28T10:00:00.000Z"));
    }

    #[test]
    fn polls_reach_back_for_late_lines_until_a_page_comes_back_full() {
        let (mut tail, _) = Tail::open(
            page(vec![entry("1", "2026-07-28T10:00:20.000Z")], None),
            100,
            100,
        );
        assert_eq!(tail.next_cursor(), "2026-07-28T10:00:10.000Z");
        tail.catching_up = true;
        assert_eq!(tail.next_cursor(), "2026-07-28T10:00:20.000Z");
    }

    #[test]
    fn a_late_line_inside_the_overlap_is_printed_once() {
        let (mut tail, _) = Tail::open(
            page(vec![entry("a", "2026-07-28T10:00:20.000Z")], None),
            100,
            100,
        );
        // Service B's batch arrives late with an older line; the next poll's
        // window still covers it, and the repeat of "a" is dropped.
        let absorbed = tail.absorb(page(
            vec![
                entry("b-late", "2026-07-28T10:00:15.000Z"),
                entry("a", "2026-07-28T10:00:20.000Z"),
            ],
            None,
        ));
        let ids: Vec<&str> = absorbed.fresh.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, vec!["b-late"]);
    }

    #[test]
    fn a_burst_larger_than_the_limit_is_read_in_full() {
        let base = ts("2026-07-28T10:00:00.000Z");
        let (mut tail, _) = Tail::open(page(vec![], Some("2026-07-28T10:00:00.000Z")), 20_000, 100);

        // 1,000 lines in 3 seconds against a limit of 100 — the old backward
        // poll printed only the newest 100 of each window.
        let store: Vec<LogEntry> = (0..1_000).map(|n| line_at(n, base, 3)).collect();

        let mut printed: Vec<String> = Vec::new();
        run_tail(
            &mut tail,
            |cursor, limit| Ok(forward_page(&store, &cursor, limit)),
            |_| {},
            |entries| {
                printed.extend(entries.iter().map(|e| e.id.clone()));
                Ok(())
            },
            Some(30),
        )
        .expect("tail runs");

        let expected: Vec<String> = store.iter().map(|e| e.id.clone()).collect();
        assert_eq!(printed, expected);
    }

    #[test]
    fn a_failed_poll_is_retried_with_backoff() {
        let (mut tail, _) = Tail::open(page(vec![], Some("2026-07-28T10:00:00.000Z")), 100, 100);
        let mut calls = 0;
        let mut pauses: Vec<u64> = Vec::new();
        let mut printed: Vec<String> = Vec::new();

        run_tail(
            &mut tail,
            |_, _| {
                calls += 1;
                match calls {
                    1 => Err(ApiStatusError {
                        status: 502,
                        body: "bad gateway".to_string(),
                    }
                    .into()),
                    2 => Err(anyhow::anyhow!("connection reset")),
                    3 => Err(ApiStatusError {
                        status: 500,
                        body: "all log targets failed".to_string(),
                    }
                    .into()),
                    _ => Ok(page(vec![entry("x", "2026-07-28T10:00:05.000Z")], None)),
                }
            },
            |d| pauses.push(d.as_secs()),
            |entries| {
                printed.extend(entries.iter().map(|e| e.id.clone()));
                Ok(())
            },
            Some(5),
        )
        .expect("transient failures do not end the tail");

        assert_eq!(printed, vec!["x"]);
        // Interval, then 2s / 4s / 8s backoff, then the normal interval.
        assert_eq!(&pauses[..5], &[2, 2, 4, 8, 2]);
    }

    #[test]
    fn backoff_stops_growing_at_thirty_seconds() {
        let (mut tail, _) = Tail::open(page(vec![], Some("2026-07-28T10:00:00.000Z")), 100, 100);
        let mut pauses: Vec<u64> = Vec::new();
        run_tail(
            &mut tail,
            |_, _| Err(anyhow::anyhow!("down")),
            |d| pauses.push(d.as_secs()),
            |_| Ok(()),
            Some(8),
        )
        .expect("still retrying");
        assert_eq!(pauses, vec![2, 2, 4, 8, 16, 30, 30, 30, 30]);
    }

    #[test]
    fn an_auth_failure_ends_the_tail() {
        for status in [401, 403] {
            let (mut tail, _) =
                Tail::open(page(vec![], Some("2026-07-28T10:00:00.000Z")), 100, 100);
            let result = run_tail(
                &mut tail,
                |_, _| {
                    Err(ApiStatusError {
                        status,
                        body: "nope".to_string(),
                    }
                    .into())
                },
                |_| {},
                |_| Ok(()),
                Some(5),
            );
            assert!(result.is_err(), "status {status} should stop the tail");
        }
    }

    #[test]
    fn a_crowded_second_grows_the_page_instead_of_dropping_lines() {
        let base = ts("2026-07-28T10:00:05.000Z");
        let (mut tail, _) = Tail::open(page(vec![], Some("2026-07-28T10:00:05.000Z")), 20_000, 100);
        // 150 lines inside one second, then one line later on.
        let mut store: Vec<LogEntry> = (0..150).map(|n| line_at(n, base, 1)).collect();
        store.push(entry("after", "2026-07-28T10:00:07.000Z"));

        let mut printed: Vec<String> = Vec::new();
        run_tail(
            &mut tail,
            |cursor, limit| Ok(forward_page(&store, &cursor, limit)),
            |_| {},
            |entries| {
                printed.extend(entries.iter().map(|e| e.id.clone()));
                Ok(())
            },
            Some(10),
        )
        .expect("tail runs");

        assert_eq!(printed.len(), 151);
        assert_eq!(printed.last().map(String::as_str), Some("after"));
        assert_eq!(
            tail.poll_limit, 100,
            "page size returns to normal once caught up"
        );
    }

    #[test]
    fn a_second_beyond_the_largest_page_is_skipped_not_looped() {
        let base = ts("2026-07-28T10:00:05.000Z");
        let (mut tail, _) = Tail::open(page(vec![], Some("2026-07-28T10:00:05.000Z")), 20_000, 100);
        tail.max_poll_limit = 200;
        let mut store: Vec<LogEntry> = (0..300).map(|n| line_at(n, base, 1)).collect();
        store.push(entry("after", "2026-07-28T10:00:07.000Z"));

        let mut printed: Vec<String> = Vec::new();
        run_tail(
            &mut tail,
            |cursor, limit| Ok(forward_page(&store, &cursor, limit)),
            |_| {},
            |entries| {
                printed.extend(entries.iter().map(|e| e.id.clone()));
                Ok(())
            },
            Some(10),
        )
        .expect("tail runs");

        assert_eq!(printed.len(), 201, "the 200 that fit, then the later line");
        assert_eq!(printed.last().map(String::as_str), Some("after"));
    }
}
