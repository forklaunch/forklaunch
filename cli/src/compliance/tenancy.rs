//! `forklaunch compliance audit-tenancy`: a static check for the access
//! patterns that read or write encrypted columns under the wrong tenant key,
//! and (in `tenancy_access`) for the ones that reach another tenant's rows.
//!
//! Every encrypted column is written under one tenant's key (HKDF of the
//! master key and the tenant id) and decrypts only under that key; a WHERE
//! clause on one is encrypted under the *current* tenant. So an entity
//! manager that reaches a classified entity must be bound to the row's
//! tenant, and there is no such thing as "no tenant": the empty tenant `''`
//! is what a forgotten binding looks like, and rows written under it are
//! unreadable from anywhere a real tenant is in play.
//!
//! The check runs offline over a project's production TypeScript and reports
//! each occurrence with file and line. Errors fail the command (exit 1) so it
//! can gate CI; warnings do not unless `--strict`. A line can be exempted
//! with `// forklaunch-tenancy: allow <reason>` on the line above it — the
//! reason is required and is reported alongside the exemption.
//!
//! The data-access rules (`unbound-orm-access`, `tenant-filter-off`,
//! `raw-sql`, `blank-tenant-write`, `unbound-orm-handoff`) each take a
//! severity from `[compliance.tenancy]` in `.forklaunch/manifest.toml`:
//! `"error"`, `"warn"` or `"off"`. A rule with no key there takes
//! `DEFAULT_DATA_ACCESS_SEVERITY`.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Write,
    path::{Path, PathBuf},
};

use anyhow::{Result, bail};
use clap::{Arg, ArgAction, ArgMatches, Command};
use serde::{Deserialize, Serialize};
use termcolor::{ColorChoice, StandardStream, WriteColor};

use super::{
    tenancy_access::{
        self, RULE_BLANK_TENANT_WRITE, RULE_RAW_SQL, RULE_TENANT_FILTER_OFF,
        RULE_UNBOUND_ORM_ACCESS, RULE_UNBOUND_ORM_HANDOFF,
    },
    tenancy_rust,
};
use crate::{
    CliCommand,
    core::{
        command::command,
        manifest::{ComplianceManifestConfig, TenancyManifestConfig},
        validate::require_manifest,
    },
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum TenancySeverity {
    Error,
    Warning,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TenancyFinding {
    pub(crate) severity: TenancySeverity,
    pub(crate) rule: &'static str,
    pub(crate) file: String,
    pub(crate) line: usize,
    pub(crate) snippet: String,
    pub(crate) message: &'static str,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TenancyExemption {
    pub(crate) rule: &'static str,
    pub(crate) file: String,
    pub(crate) line: usize,
    pub(crate) reason: String,
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TenancyReport {
    /// TypeScript, Rust and SQL files read.
    pub(crate) files_scanned: usize,
    /// Of those, the Rust and SQL files of Rust projects.
    pub(crate) rust_files_scanned: usize,
    pub(crate) findings: Vec<TenancyFinding>,
    /// Findings listed in the baseline file: known, not yet fixed, and not
    /// failing the run. New findings are the ones that fail it.
    pub(crate) baselined: Vec<TenancyFinding>,
    pub(crate) exemptions: Vec<TenancyExemption>,
}

/// One accepted-for-now finding. Keyed on file, rule and snippet rather than
/// line number, so unrelated edits above it do not invalidate the entry;
/// fixing the line (or moving the file) drops it out of the baseline.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BaselineEntry {
    pub(crate) file: String,
    pub(crate) rule: String,
    pub(crate) snippet: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TenancyBaseline {
    pub(crate) entries: Vec<BaselineEntry>,
}

impl TenancyBaseline {
    fn from_findings(findings: &[TenancyFinding]) -> Self {
        let mut entries: Vec<BaselineEntry> = findings
            .iter()
            .map(|f| BaselineEntry {
                file: f.file.clone(),
                rule: f.rule.to_string(),
                snippet: f.snippet.clone(),
            })
            .collect();
        entries.sort();
        entries.dedup();
        Self { entries }
    }

    fn covers(&self, finding: &TenancyFinding) -> bool {
        self.entries.iter().any(|e| {
            e.file == finding.file && e.rule == finding.rule && e.snippet == finding.snippet
        })
    }
}

/// Split findings into new ones and ones the baseline already lists.
pub(crate) fn apply_baseline(
    findings: Vec<TenancyFinding>,
    baseline: &TenancyBaseline,
) -> (Vec<TenancyFinding>, Vec<TenancyFinding>) {
    findings.into_iter().partition(|f| !baseline.covers(f))
}

/// What a data-access rule does when it fires.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RuleSeverity {
    /// Fails the run.
    Error,
    /// Reported; fails the run only under `--strict`.
    Warn,
    /// Not reported.
    Off,
}

impl RuleSeverity {
    fn as_str(self) -> &'static str {
        match self {
            RuleSeverity::Error => "error",
            RuleSeverity::Warn => "warn",
            RuleSeverity::Off => "off",
        }
    }

    fn parse(rule: &str, value: &str) -> Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "error" => Ok(RuleSeverity::Error),
            "warn" | "warning" => Ok(RuleSeverity::Warn),
            "off" => Ok(RuleSeverity::Off),
            other => bail!(
                "[compliance.tenancy] {rule} = \"{other}\" in .forklaunch/manifest.toml: expected \"error\", \"warn\" or \"off\""
            ),
        }
    }
}

/// The severity of the four rules that find code able to cross the tenant
/// line (`unbound-orm-access`, `tenant-filter-off`, `raw-sql`,
/// `blank-tenant-write`) in an application whose manifest does not say.
///
/// `Warn`: upgrading the CLI fails no existing application's CI. Change this
/// one line to `RuleSeverity::Error` to make them fail by default.
pub(crate) const DEFAULT_DATA_ACCESS_SEVERITY: RuleSeverity = RuleSeverity::Warn;

/// What `forklaunch init application` writes under `[compliance.tenancy]` in
/// a new application's manifest for every data-access rule: those four and
/// `unbound-orm-handoff`. `None` writes nothing, so a new application takes
/// the defaults like any other.
///
/// `Error`: a new application's CI (which runs `audit-tenancy`, see
/// `github_configs`) fails on any code that can reach another organization's
/// rows, unless the line carries `// forklaunch-tenancy: allow <reason>`.
/// Existing applications keep `DEFAULT_DATA_ACCESS_SEVERITY` because their
/// manifests carry no such section.
pub(crate) const GENERATED_APP_DATA_ACCESS_SEVERITY: Option<RuleSeverity> =
    Some(RuleSeverity::Error);

/// Whether errors fail the run: `[compliance.tenancy] block` in the manifest,
/// `true` unless it says `false`.
pub(crate) fn blocks(compliance: Option<&ComplianceManifestConfig>) -> bool {
    compliance
        .and_then(|c| c.tenancy.as_ref())
        .and_then(|t| t.block)
        .unwrap_or(true)
}

/// `block = false`: every error becomes a warning, so it is still printed but
/// fails the run only under `--strict`.
pub(crate) fn downgrade_errors(findings: &mut [TenancyFinding]) {
    for finding in findings {
        finding.severity = TenancySeverity::Warning;
    }
}

/// The rules `DEFAULT_DATA_ACCESS_SEVERITY` governs.
const DATA_ACCESS_RULES: &[&str] = &[
    RULE_UNBOUND_ORM_ACCESS,
    RULE_TENANT_FILTER_OFF,
    RULE_RAW_SQL,
    RULE_BLANK_TENANT_WRITE,
];

/// The `[compliance]` section `init application` gives a new manifest.
pub(crate) fn generated_manifest_compliance() -> Option<ComplianceManifestConfig> {
    manifest_compliance_for(GENERATED_APP_DATA_ACCESS_SEVERITY)
}

/// `[compliance.tenancy]` as manifest text, for the Rust application
/// manifest (a template rather than a serialized struct). Empty when new
/// applications get no section.
pub(crate) fn generated_manifest_compliance_toml() -> String {
    #[derive(Serialize)]
    struct Manifest {
        compliance: ComplianceManifestConfig,
    }
    generated_manifest_compliance()
        .and_then(|compliance| toml::to_string(&Manifest { compliance }).ok())
        .map(|text| format!("\n{text}"))
        .unwrap_or_default()
}

fn manifest_compliance_for(severity: Option<RuleSeverity>) -> Option<ComplianceManifestConfig> {
    let severity = severity?.as_str().to_string();
    Some(ComplianceManifestConfig {
        tenancy: Some(TenancyManifestConfig {
            block: Some(true),
            unbound_orm_access: Some(severity.clone()),
            unbound_orm_handoff: Some(severity.clone()),
            tenant_filter_off: Some(severity.clone()),
            raw_sql: Some(severity.clone()),
            blank_tenant_write: Some(severity),
        }),
        ..ComplianceManifestConfig::default()
    })
}

/// The severity of each configurable rule for one application.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TenancySeverities(BTreeMap<&'static str, RuleSeverity>);

impl Default for TenancySeverities {
    fn default() -> Self {
        let mut rules: BTreeMap<&'static str, RuleSeverity> = DATA_ACCESS_RULES
            .iter()
            .map(|rule| (*rule, DEFAULT_DATA_ACCESS_SEVERITY))
            .collect();
        // A handoff is a place this check stops following, not a proven
        // crossing: a warning unless the application says otherwise.
        rules.insert(RULE_UNBOUND_ORM_HANDOFF, RuleSeverity::Warn);
        Self(rules)
    }
}

impl TenancySeverities {
    /// Defaults, overridden by `[compliance.tenancy]` where it names a rule.
    pub(crate) fn from_manifest(compliance: Option<&ComplianceManifestConfig>) -> Result<Self> {
        let mut severities = Self::default();
        let Some(config) = compliance.and_then(|c| c.tenancy.as_ref()) else {
            return Ok(severities);
        };
        for (rule, value) in [
            (RULE_UNBOUND_ORM_ACCESS, &config.unbound_orm_access),
            (RULE_UNBOUND_ORM_HANDOFF, &config.unbound_orm_handoff),
            (RULE_TENANT_FILTER_OFF, &config.tenant_filter_off),
            (RULE_RAW_SQL, &config.raw_sql),
            (RULE_BLANK_TENANT_WRITE, &config.blank_tenant_write),
        ] {
            if let Some(value) = value {
                severities.0.insert(rule, RuleSeverity::parse(rule, value)?);
            }
        }
        Ok(severities)
    }

    #[cfg(test)]
    pub(crate) fn all(severity: RuleSeverity) -> Self {
        let mut severities = Self::default();
        for value in severities.0.values_mut() {
            *value = severity;
        }
        severities
    }

    /// Give each finding of a configurable rule its configured severity,
    /// dropping the rules that are off. Other rules pass through untouched.
    fn apply(&self, findings: Vec<TenancyFinding>) -> Vec<TenancyFinding> {
        findings
            .into_iter()
            .filter_map(|mut finding| match self.0.get(finding.rule) {
                Some(RuleSeverity::Off) => None,
                Some(RuleSeverity::Error) => {
                    finding.severity = TenancySeverity::Error;
                    Some(finding)
                }
                Some(RuleSeverity::Warn) => {
                    finding.severity = TenancySeverity::Warning;
                    Some(finding)
                }
                None => Some(finding),
            })
            .collect()
    }

    fn is_off(&self, rule: &str) -> bool {
        self.0.get(rule) == Some(&RuleSeverity::Off)
    }
}

const NON_PRODUCTION_DIRS: &[&str] = &["node_modules", "dist", "lib", "__test__", ".git"];

const ALLOW_MARKER: &str = "forklaunch-tenancy: allow";

const RULE_EMPTY_TENANT: &str = "empty-tenant";
const RULE_UNBOUND_RESOLVE: &str = "unbound-resolve";
const RULE_SUPER_ADMIN_READ: &str = "super-admin-read";
const RULE_UNBOUND_FORK: &str = "unbound-fork";

/// Text that means "the empty tenant is being bound on purpose".
const EMPTY_TENANT_PATTERNS: &[&str] = &[
    "tenantId: ''",
    "tenantId: \"\"",
    "tenantId: ``",
    "withEncryptionContext('',",
    "withEncryptionContext(\"\",",
    "setEncryptionTenantId('')",
    "setEncryptionTenantId(\"\")",
];

fn is_production_ts(path: &Path) -> bool {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    name.ends_with(".ts")
        && !name.ends_with(".d.ts")
        && !name.ends_with(".test.ts")
        && !name.ends_with(".spec.ts")
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = entries.flatten().map(|e| e.path()).collect();
    entries.sort();
    for path in entries {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if path.is_dir() {
            if !NON_PRODUCTION_DIRS.contains(&name) {
                walk(&path, out);
            }
        } else if is_production_ts(&path) {
            out.push(path);
        }
    }
}

/// Strip `//` line comments and `/* */` blocks so prose about the entity
/// manager does not count as a dependency on it.
pub(crate) fn strip_comments(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    let mut chars = source.chars().peekable();
    let mut in_block = false;
    let mut in_line = false;
    let mut in_string: Option<char> = None;
    while let Some(c) = chars.next() {
        if in_block {
            if c == '*' && chars.peek() == Some(&'/') {
                chars.next();
                in_block = false;
            }
            continue;
        }
        if in_line {
            if c == '\n' {
                in_line = false;
                out.push(c);
            }
            continue;
        }
        if let Some(quote) = in_string {
            out.push(c);
            if c == '\\' {
                if let Some(next) = chars.next() {
                    out.push(next);
                }
            } else if c == quote {
                in_string = None;
            }
            continue;
        }
        match c {
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                in_block = true;
            }
            '/' if chars.peek() == Some(&'/') => {
                chars.next();
                in_line = true;
            }
            '\'' | '"' | '`' => {
                in_string = Some(c);
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    out
}

/// Does a registration block's factory take the entity manager? Either it
/// destructures `EntityMgr` from its first argument or it resolves it by
/// token. A comment mentioning the manager does not count, and neither does
/// a per-tenant factory that forks from `Orm` itself.
fn block_takes_entity_manager(body: &str) -> bool {
    let code = strip_comments(body);
    if code.contains("resolve!('EntityMgr'")
        || code.contains("resolve('EntityMgr'")
        || code.contains("resolve!(\"EntityMgr\"")
    {
        return true;
    }
    let Some(idx) = code.find("factory:") else {
        return false;
    };
    let after = &code[idx..];
    let Some(open) = after.find('(') else {
        return false;
    };
    let Some(close) = after[open..].find(')') else {
        return false;
    };
    let args = &after[open..open + close];
    args.split(',').any(|arg| {
        arg.trim()
            .trim_matches(|c| c == '{' || c == '}' || c == ' ')
            == "EntityMgr"
    })
}

/// Tokens whose registration in `registrations.ts` takes the entity manager:
/// resolving one of these with no tenant context hands the service an
/// unbound manager. The `EntityMgr` token itself always counts.
pub(crate) fn em_dependent_tokens(registrations: &str) -> BTreeSet<String> {
    let mut tokens = BTreeSet::new();
    tokens.insert("EntityMgr".to_string());
    // Registration blocks look like `\n  Name: {` at two-space indent and run
    // until the next such block.
    let mut current: Option<(String, String)> = None;
    for line in registrations.lines() {
        let trimmed = line.trim_end();
        let is_block_start = trimmed.starts_with("  ")
            && !trimmed.starts_with("   ")
            && trimmed.ends_with(": {")
            && trimmed[2..trimmed.len() - 3]
                .chars()
                .all(|c| c.is_alphanumeric() || c == '_');
        if is_block_start {
            if let Some((name, body)) = current.take() {
                if block_takes_entity_manager(&body) {
                    tokens.insert(name);
                }
            }
            let name = trimmed[2..trimmed.len() - 3].to_string();
            current = Some((name, String::new()));
        } else if let Some((_, body)) = current.as_mut() {
            body.push_str(line);
            body.push('\n');
        }
    }
    if let Some((name, body)) = current.take() {
        if block_takes_entity_manager(&body) {
            tokens.insert(name);
        }
    }
    tokens
}

/// `const NAME = <anything>.scopedResolver(tokens.TOKEN)` bindings in a file,
/// keeping only those whose token depends on the entity manager.
///
/// A declaration carrying `// forklaunch-tenancy: allow <reason>` above it
/// exempts every use of that resolver: whether a token needs a tenant at all
/// is a property of the rows behind it (a table with no encrypted column
/// needs none), not of each call site, and repeating the comment on twenty
/// handlers hides the reason rather than stating it.
fn em_resolver_names(
    source: &str,
    em_tokens: &BTreeSet<String>,
) -> (Vec<String>, Vec<(String, String)>) {
    let mut names = Vec::new();
    let mut exempt = Vec::new();
    let lines: Vec<&str> = source.lines().collect();
    for (index, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("const ") else {
            continue;
        };
        let Some((name, expr)) = rest.split_once('=') else {
            continue;
        };
        let expr = expr.trim();
        let Some(idx) = expr.find(".scopedResolver(") else {
            continue;
        };
        let token_expr = &expr[idx + ".scopedResolver(".len()..];
        let token = token_expr
            .trim_start_matches("tokens.")
            .trim_start_matches('\'')
            .trim_start_matches('"')
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .collect::<String>();
        if !em_tokens.contains(&token) {
            continue;
        }
        let name = name.trim().to_string();
        match previous_line_allows(&lines, index) {
            Some(reason) => exempt.push((
                name,
                if reason.is_empty() {
                    "(no reason given)".to_string()
                } else {
                    reason.to_string()
                },
            )),
            None => names.push(name),
        }
    }
    (names, exempt)
}

/// The text of a call starting at `line_index`, joined with following lines
/// until its parentheses balance (bounded), so multi-line contexts are seen.
fn call_window(lines: &[&str], line_index: usize) -> String {
    let mut window = String::new();
    let mut depth: i32 = 0;
    let mut started = false;
    for line in lines.iter().skip(line_index).take(8) {
        window.push_str(line);
        window.push(' ');
        for c in line.chars() {
            match c {
                '(' => {
                    depth += 1;
                    started = true;
                }
                ')' => depth -= 1,
                _ => {}
            }
        }
        if started && depth <= 0 {
            break;
        }
    }
    window
}

/// The text of the statement `line_index` sits in: back to the nearest line
/// that starts one, then forward until the parentheses balance. A binding
/// written across several lines — `wrapEmWithTenantContext(\n
/// getSuperAdminContext(em),\n  tenantId\n)` — reads as one statement here.
fn statement_window(lines: &[&str], line_index: usize) -> String {
    let starts_statement = |line: &str| {
        let t = line.trim_start();
        t.starts_with("const ")
            || t.starts_with("let ")
            || t.starts_with("return ")
            || t.starts_with("await ")
            || t.is_empty()
    };
    let mut start = line_index;
    while start > 0 && !starts_statement(lines[start]) && line_index - start < 6 {
        start -= 1;
    }
    call_window(lines, start)
}

fn has_call_without_tenant(window: &str, name: &str) -> bool {
    let needle = format!("{name}(");
    let mut search = window;
    while let Some(idx) = search.find(&needle) {
        let before_ok = idx == 0
            || !search[..idx]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '.');
        let after = &search[idx + needle.len()..];
        if before_ok {
            // `name()` and `name({ context: { entityManagerOptions } })` alike:
            // anything that does not name a tenantId is unbound. Find the
            // matching close paren.
            let mut depth = 1;
            let mut end = after.len();
            for (i, c) in after.char_indices() {
                match c {
                    '(' => depth += 1,
                    ')' => {
                        depth -= 1;
                        if depth == 0 {
                            end = i;
                            break;
                        }
                    }
                    _ => {}
                }
            }
            if !after[..end].contains("tenantId") {
                return true;
            }
        }
        search = &search[idx + needle.len()..];
    }
    false
}

pub(crate) fn previous_line_allows<'a>(lines: &[&'a str], index: usize) -> Option<&'a str> {
    if index == 0 {
        return None;
    }
    let previous = lines[index - 1].trim();
    let idx = previous.find(ALLOW_MARKER)?;
    let reason = previous[idx + ALLOW_MARKER.len()..].trim();
    Some(reason)
}

/// Scan one file. `em_tokens` are the registration tokens that carry an
/// entity manager (from `em_dependent_tokens`).
pub(crate) fn scan_source(
    display_path: &str,
    source: &str,
    em_tokens: &BTreeSet<String>,
) -> (Vec<TenancyFinding>, Vec<TenancyExemption>) {
    let mut findings = Vec::new();
    let mut exemptions = Vec::new();
    let (resolver_names, exempt_resolvers) = em_resolver_names(source, em_tokens);
    let lines: Vec<&str> = source.lines().collect();
    for (name, reason) in exempt_resolvers {
        let line = lines
            .iter()
            .position(|l| l.contains(&format!("const {name} =")))
            .map(|index| index + 1)
            .unwrap_or(0);
        exemptions.push(TenancyExemption {
            rule: RULE_UNBOUND_RESOLVE,
            file: display_path.to_string(),
            line,
            reason: format!("{name}: {reason}"),
        });
    }

    let report = |rule: &'static str,
                  severity: TenancySeverity,
                  index: usize,
                  message: &'static str,
                  findings: &mut Vec<TenancyFinding>,
                  exemptions: &mut Vec<TenancyExemption>| {
        if let Some(reason) = previous_line_allows(&lines, index) {
            exemptions.push(TenancyExemption {
                rule,
                file: display_path.to_string(),
                line: index + 1,
                reason: if reason.is_empty() {
                    "(no reason given)".to_string()
                } else {
                    reason.to_string()
                },
            });
            return;
        }
        findings.push(TenancyFinding {
            severity,
            rule,
            file: display_path.to_string(),
            line: index + 1,
            snippet: lines[index].trim().chars().take(140).collect(),
            message,
        });
    };

    for (index, line) in lines.iter().enumerate() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("//") || trimmed.starts_with('*') {
            continue;
        }

        if EMPTY_TENANT_PATTERNS.iter().any(|p| line.contains(p)) {
            report(
                RULE_EMPTY_TENANT,
                TenancySeverity::Error,
                index,
                "binds the empty tenant: rows written here decrypt nowhere a real tenant is bound, and reads here cannot open any tenant's rows. Bind the owning organization, the user, or the platform tenant.",
                &mut findings,
                &mut exemptions,
            );
            continue;
        }

        if line.contains("wrapEmWithTenantContext(")
            && (line.contains(", '')") || line.contains(", \"\")"))
        {
            report(
                RULE_EMPTY_TENANT,
                TenancySeverity::Error,
                index,
                "wraps an entity manager with the empty tenant; bind a real tenant instead.",
                &mut findings,
                &mut exemptions,
            );
            continue;
        }

        if resolver_names.iter().any(|name| {
            line.contains(&format!("{name}("))
                && has_call_without_tenant(&call_window(&lines, index), name)
        }) {
            report(
                RULE_UNBOUND_RESOLVE,
                TenancySeverity::Error,
                index,
                "resolves an entity-manager-backed service with no tenantId in its context: the manager it gets is unbound. Pass { context: { tenantId } }, or locate the row through plaintext columns first (locatorEm + fields) and bind to what it says.",
                &mut findings,
                &mut exemptions,
            );
            continue;
        }

        // A super-admin read that is re-bound on the same statement is the
        // sanctioned cross-tenant read, not a finding.
        let rebound = statement_window(&lines, index).contains("wrapEmWithTenantContext(");
        if line.contains("getSuperAdminContext(") && !rebound {
            report(
                RULE_SUPER_ADMIN_READ,
                TenancySeverity::Warning,
                index,
                "getSuperAdminContext returns the raw manager: the tenant filter is off and the encryption tenant is whatever is ambient (usually none). Reads through it that hydrate an encrypted column fail or silently miss; writes land under no key.",
                &mut findings,
                &mut exemptions,
            );
            continue;
        }

        let looks_like_prose = trimmed.starts_with('`')
            || trimmed.starts_with('\'')
            || trimmed.starts_with('"')
            || trimmed.starts_with('-');
        if line.contains(".fork(")
            && !looks_like_prose
            && !rebound
            && !line.contains("Orm.em.fork(")
            && !line.contains("orm.em.fork(")
        {
            report(
                RULE_UNBOUND_FORK,
                TenancySeverity::Warning,
                index,
                "a fork of a tenant-bound entity manager is not bound: it keeps the filter params but not the encryption tenant. Wrap the fork with wrapEmWithTenantContext(fork, tenantId), or fork from the ORM and bind the result.",
                &mut findings,
                &mut exemptions,
            );
        }
    }

    (findings, exemptions)
}

/// Scan every project under `modules_path`.
pub(crate) fn audit_tenancy(
    modules_path: &Path,
    severities: &TenancySeverities,
) -> Result<TenancyReport> {
    let mut report = TenancyReport::default();
    if !modules_path.exists() {
        return Ok(report);
    }
    let mut projects: Vec<PathBuf> = fs::read_dir(modules_path)?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    projects.sort();
    // Every project is read before any is scanned: whether an entity is
    // tenant-scoped is decided where it is declared, which may be another
    // project than the one that queries it.
    let mut sources: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    for project_path in &projects {
        let mut files = Vec::new();
        walk(project_path, &mut files);
        let project = sources
            .entry(project_path.to_string_lossy().to_string())
            .or_default();
        for file in files {
            let Ok(source) = fs::read_to_string(&file) else {
                continue;
            };
            let display = file
                .strip_prefix(modules_path)
                .unwrap_or(&file)
                .to_string_lossy()
                .to_string();
            project.push((display, source));
        }
    }
    let contexts = tenancy_access::build_contexts(&sources);
    for project_path in projects {
        let registrations =
            fs::read_to_string(project_path.join("registrations.ts")).unwrap_or_default();
        let em_tokens = em_dependent_tokens(&registrations);
        let key = project_path.to_string_lossy().to_string();
        let context = contexts.get(&key);
        for (display, source) in sources.get(&key).map(Vec::as_slice).unwrap_or_default() {
            report.files_scanned += 1;
            let (findings, exemptions) = scan_source(display, source, &em_tokens);
            report.findings.extend(findings);
            report.exemptions.extend(exemptions);
            if let Some(context) = context {
                let (findings, exemptions) = tenancy_access::scan_access(display, source, context);
                report.findings.extend(severities.apply(findings));
                report.exemptions.extend(
                    exemptions
                        .into_iter()
                        .filter(|exemption| !severities.is_off(exemption.rule)),
                );
            }
        }
        // A Rust crate: its sqlx queries and the migrations that fence its
        // tables (see `tenancy_rust`). Every Rust rule is a data-access rule.
        if tenancy_rust::is_rust_project(&project_path) {
            let prefix = project_path
                .strip_prefix(modules_path)
                .unwrap_or(&project_path)
                .to_string_lossy()
                .replace('\\', "/");
            let scan = tenancy_rust::scan_rust_project(&project_path, &prefix);
            report.files_scanned += scan.files_scanned;
            report.rust_files_scanned += scan.files_scanned;
            report.findings.extend(severities.apply(scan.findings));
            report.exemptions.extend(
                scan.exemptions
                    .into_iter()
                    .filter(|exemption| !severities.is_off(exemption.rule)),
            );
        }
    }
    report.findings.sort_by(|a, b| {
        a.severity
            .cmp(&b.severity)
            .then_with(|| a.file.cmp(&b.file))
            .then_with(|| a.line.cmp(&b.line))
    });
    Ok(report)
}

#[derive(Debug)]
pub(crate) struct AuditTenancyCommand;

impl AuditTenancyCommand {
    pub(crate) fn new() -> Self {
        Self
    }
}

impl CliCommand for AuditTenancyCommand {
    fn command(&self) -> Command {
        command(
            "audit-tenancy",
            "Statically check that every read and write of an encrypted column binds the row's tenant (no empty tenant, no unbound entity managers), and that no query steps around the tenant filter (unbound ORM managers, the filter switched off, raw SQL, blank tenants). Exit 1 on errors; run it in CI. Rule severities: [compliance.tenancy] in .forklaunch/manifest.toml.",
        )
        .arg(
            Arg::new("base_path")
                .short('p')
                .long("path")
                .help("The application path"),
        )
        .arg(
            Arg::new("strict")
                .long("strict")
                .help("Treat warnings as errors")
                .action(ArgAction::SetTrue),
        )
        .arg(
            Arg::new("baseline")
                .long("baseline")
                .help("Baseline file of known findings (default: .forklaunch/tenancy-baseline.json when it exists). Findings it lists are reported but do not fail the run; new ones do.")
                .value_name("FILE"),
        )
        .arg(
            Arg::new("write_baseline")
                .long("write-baseline")
                .help("Write every current finding to the baseline file and exit 0. Use once to adopt the check; burn the file down from there.")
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
        let (app_root, manifest) = require_manifest(matches)?;
        let modules_path = app_root.join(&manifest.modules_path);
        let severities = TenancySeverities::from_manifest(manifest.compliance.as_ref())?;
        let mut report = audit_tenancy(&modules_path, &severities)?;
        let blocking = blocks(manifest.compliance.as_ref());
        if !blocking {
            downgrade_errors(&mut report.findings);
        }
        let strict = matches.get_flag("strict");

        let baseline_path = matches
            .get_one::<String>("baseline")
            .map(PathBuf::from)
            .unwrap_or_else(|| app_root.join(".forklaunch").join("tenancy-baseline.json"));
        if matches.get_flag("write_baseline") {
            let baseline = TenancyBaseline::from_findings(&report.findings);
            if let Some(parent) = baseline_path.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(
                &baseline_path,
                serde_json::to_string_pretty(&baseline)? + "\n",
            )?;
            let mut stdout = StandardStream::stdout(ColorChoice::Auto);
            log_ok!(
                stdout,
                "Wrote {} finding(s) to {}",
                baseline.entries.len(),
                baseline_path.display()
            );
            return Ok(());
        }
        if baseline_path.exists() {
            let baseline: TenancyBaseline =
                serde_json::from_str(&fs::read_to_string(&baseline_path)?)?;
            let (fresh, known) = apply_baseline(std::mem::take(&mut report.findings), &baseline);
            report.findings = fresh;
            report.baselined = known;
        }

        let errors = report
            .findings
            .iter()
            .filter(|f| f.severity == TenancySeverity::Error)
            .count();
        let warnings = report.findings.len() - errors;
        let failing = errors > 0 || (strict && warnings > 0);

        if matches.get_flag("json") {
            println!("{}", serde_json::to_string_pretty(&report)?);
        } else {
            let mut stdout = StandardStream::stdout(ColorChoice::Auto);
            log_info!(
                stdout,
                "Scanned {} production TypeScript file(s) and {} Rust/SQL file(s) under {}",
                report.files_scanned - report.rust_files_scanned,
                report.rust_files_scanned,
                modules_path.display()
            );
            if !blocking {
                log_warn!(
                    stdout,
                    "[compliance.tenancy] block = false in .forklaunch/manifest.toml: findings are reported as warnings and do not fail this run"
                );
            }
            for finding in &report.findings {
                match finding.severity {
                    TenancySeverity::Error => log_error!(
                        stdout,
                        "{}:{} [{}] {}\n    {}",
                        finding.file,
                        finding.line,
                        finding.rule,
                        finding.snippet,
                        finding.message
                    ),
                    TenancySeverity::Warning => log_warn!(
                        stdout,
                        "{}:{} [{}] {}\n    {}",
                        finding.file,
                        finding.line,
                        finding.rule,
                        finding.snippet,
                        finding.message
                    ),
                }
            }
            if !report.baselined.is_empty() {
                log_info!(
                    stdout,
                    "{} known finding(s) in the baseline ({}) are not failing this run",
                    report.baselined.len(),
                    baseline_path.display()
                );
            }
            for exemption in &report.exemptions {
                log_info!(
                    stdout,
                    "{}:{} [{}] allowed: {}",
                    exemption.file,
                    exemption.line,
                    exemption.rule,
                    exemption.reason
                );
            }
            if report.findings.is_empty() {
                log_ok!(
                    stdout,
                    "No new unbound tenant access found ({} baselined, {} exemption(s))",
                    report.baselined.len(),
                    report.exemptions.len()
                );
            } else {
                writeln!(stdout)?;
                log_warn!(
                    stdout,
                    "{} error(s), {} warning(s), {} exemption(s)",
                    errors,
                    warnings,
                    report.exemptions.len()
                );
            }
        }

        if failing {
            std::process::exit(1);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REGISTRATIONS: &str = r#"
const serviceDependencies = runtimeDependencies.chain({
  EntityMgr: {
    lifetime: Lifetime.Scoped,
    type: EntityManager,
    factory: ({ Orm }, context?: { tenantId?: string }) =>
      wrapEmWithTenantContext(Orm.em.fork(), context?.tenantId)
  },
  BillingCacheService: {
    lifetime: Lifetime.Singleton,
    type: type<BillingCacheService>(),
    factory: ({ TtlCache }) => createBillingCacheService(TtlCache)
  },
  PlanService: {
    lifetime: Lifetime.Scoped,
    type: StripePlanService,
    factory: ({ StripeClient, EntityMgr, OtelCollector }) =>
      new StripePlanService(StripeClient, EntityMgr, OtelCollector)
  },
  FeatureFlagService: {
    lifetime: Lifetime.Scoped,
    type: FeatureFlagService,
    factory: ({ Orm, BillingCacheService }) =>
      new FeatureFlagService((tenantId) => wrapEmWithTenantContext(Orm.em.fork(), tenantId), BillingCacheService)
  }
});
"#;

    fn tokens() -> BTreeSet<String> {
        em_dependent_tokens(REGISTRATIONS)
    }

    #[test]
    fn registration_tokens_that_carry_the_entity_manager() {
        let tokens = tokens();
        assert!(tokens.contains("EntityMgr"));
        assert!(tokens.contains("PlanService"));
        assert!(!tokens.contains("BillingCacheService"));
        // Takes a per-tenant factory, not the scoped manager.
        assert!(!tokens.contains("FeatureFlagService"));
    }

    #[test]
    fn flags_the_empty_tenant_and_unbound_resolves() {
        let source = r#"
const emFactory = ci.scopedResolver(tokens.EntityMgr);
const serviceFactory = ci.scopedResolver(tokens.PlanService);
const cacheFactory = ci.scopedResolver(tokens.BillingCacheService);

const a = emFactory({ context: { tenantId: '' } });
const b = emFactory();
const c = serviceFactory().listPlans();
const d = cacheFactory();
const e = emFactory({ context: { tenantId: organizationId } });
const f = serviceFactory({ context: { tenantId: PLATFORM_TENANT_ID } });
const g = emFactory({ context: { entityManagerOptions: {} } });
"#;
        let (findings, exemptions) = scan_source("billing/x.ts", source, &tokens());
        assert!(exemptions.is_empty());
        let lines: Vec<(usize, &str)> = findings.iter().map(|f| (f.line, f.rule)).collect();
        assert_eq!(
            lines,
            vec![
                (6, RULE_EMPTY_TENANT),
                (7, RULE_UNBOUND_RESOLVE),
                (8, RULE_UNBOUND_RESOLVE),
                (12, RULE_UNBOUND_RESOLVE),
            ]
        );
        assert!(
            findings
                .iter()
                .all(|f| f.severity == TenancySeverity::Error)
        );
    }

    #[test]
    fn a_context_spread_over_several_lines_counts_as_bound() {
        let source = r#"
const serviceFactory = ci.scopedResolver(tokens.PlanService);
const bound = await serviceFactory({
  context: { tenantId: PLATFORM_TENANT_ID }
}).listPlans();
const unbound = await serviceFactory({
  context: { entityManagerOptions: { clear: true } }
}).listPlans();
"#;
        let (findings, _) = scan_source("billing/x.ts", source, &tokens());
        let lines: Vec<usize> = findings.iter().map(|f| f.line).collect();
        assert_eq!(lines, vec![6]);
    }

    #[test]
    fn prose_about_the_entity_manager_does_not_make_a_token_depend_on_it() {
        let registrations = r#"
const deps = base.chain({
  Thing: {
    lifetime: Lifetime.Scoped,
    type: Thing,
    // a scoped resolve of EntityMgr hands back the cached instance, so this
    // service forks from the ORM instead
    factory: ({ Orm }) => new Thing((t) => wrapEmWithTenantContext(Orm.em.fork(), t))
  },
  Other: {
    lifetime: Lifetime.Scoped,
    type: Other,
    factory: ({ OtelCollector }, context, resolve) =>
      new Other(resolve!('EntityMgr', context), OtelCollector)
  }
});
"#;
        let tokens = em_dependent_tokens(registrations);
        assert!(!tokens.contains("Thing"));
        assert!(tokens.contains("Other"));
    }

    #[test]
    fn the_baseline_hides_known_findings_and_surfaces_new_ones() {
        let known = TenancyFinding {
            severity: TenancySeverity::Error,
            rule: RULE_UNBOUND_RESOLVE,
            file: "iam/a.ts".to_string(),
            line: 10,
            snippet: "const em = emFactory();".to_string(),
            message: "",
        };
        let moved = TenancyFinding {
            line: 42,
            ..known.clone()
        };
        let fresh = TenancyFinding {
            file: "iam/b.ts".to_string(),
            ..known.clone()
        };
        let baseline = TenancyBaseline::from_findings(&[known.clone()]);
        let (new, old) = apply_baseline(vec![moved.clone(), fresh.clone()], &baseline);
        assert_eq!(new, vec![fresh]);
        assert_eq!(old, vec![moved]);
    }

    #[test]
    fn an_allow_comment_turns_a_finding_into_an_exemption() {
        let source = r#"
const emFactory = ci.scopedResolver(tokens.EntityMgr);
// forklaunch-tenancy: allow locating rows through plaintext columns only
const locator = emFactory();
"#;
        let (findings, exemptions) = scan_source("core/x.ts", source, &tokens());
        assert!(findings.is_empty());
        assert_eq!(exemptions.len(), 1);
        assert_eq!(exemptions[0].line, 4);
        assert_eq!(
            exemptions[0].reason,
            "locating rows through plaintext columns only"
        );
    }

    #[test]
    fn an_allow_comment_on_the_resolver_exempts_every_call() {
        let source = r#"
// forklaunch-tenancy: allow Plan rows carry no encrypted column
const serviceFactory = ci.scopedResolver(tokens.PlanService);
const emFactory = ci.scopedResolver(tokens.EntityMgr);

await serviceFactory().listPlans();
await serviceFactory().getPlan(id);
const em = emFactory();
"#;
        let (findings, exemptions) = scan_source("billing/x.ts", source, &tokens());
        // Only the unannotated EntityMgr resolve is reported.
        assert_eq!(findings.iter().map(|f| f.line).collect::<Vec<_>>(), vec![8]);
        assert_eq!(exemptions.len(), 1);
        assert!(
            exemptions[0]
                .reason
                .starts_with("serviceFactory: Plan rows")
        );
    }

    #[test]
    fn warns_on_super_admin_reads_and_unwrapped_forks() {
        let source = r#"
const raw = getSuperAdminContext(em);
const fork = em.fork();
const bound = wrapEmWithTenantContext(em.fork(), tenantId);
const fromOrm = Orm.em.fork();
"#;
        let (findings, _) = scan_source("iam/x.ts", source, &tokens());
        let rules: Vec<(usize, &str)> = findings.iter().map(|f| (f.line, f.rule)).collect();
        assert_eq!(
            rules,
            vec![(2, RULE_SUPER_ADMIN_READ), (3, RULE_UNBOUND_FORK)]
        );
        assert!(
            findings
                .iter()
                .all(|f| f.severity == TenancySeverity::Warning)
        );
    }

    #[test]
    fn a_super_admin_read_rebound_on_the_same_statement_is_not_a_finding() {
        let source = r#"
const queryEm = wrapEmWithTenantContext(
  getSuperAdminContext(em),
  PLATFORM_TENANT_ID
);
const other = wrapEmWithTenantContext(getSuperAdminContext(em), tenantId);
const raw = getSuperAdminContext(em);
"#;
        let (findings, _) = scan_source("iam/x.ts", source, &tokens());
        let lines: Vec<(usize, &str, &str)> = findings
            .iter()
            .map(|f| (f.line, f.rule, f.snippet.as_str()))
            .collect();
        assert_eq!(
            lines,
            vec![(
                7,
                RULE_SUPER_ADMIN_READ,
                "const raw = getSuperAdminContext(em);"
            )]
        );
    }

    const PROBE_ENTITY: &str = r#"
export const Patient = defineComplianceEntity({
  name: 'Patient',
  properties: { organizationId: fp.uuid().compliance('none'), name: fp.string().compliance('phi') }
});
"#;

    const PROBE_SERVICE: &str = r#"import { EntityManager, MikroORM } from '@mikro-orm/core';
import { Patient } from '../../persistence/entities';
export async function a_unboundFork(orm: MikroORM) { const em = orm.em.fork(); return em.find(Patient, {}); }
export async function b_filtersOff(em: EntityManager) { return em.find(Patient, {}, { filters: false }); }
export async function c_rawSql(em: EntityManager) { return em.getConnection().execute('select * from patient'); }
export async function d_otherTenant(em: EntityManager, someoneElse: string) { return em.find(Patient, { organizationId: someoneElse }, { filters: { tenant: false } }); }
export async function e_write(orm: MikroORM) { const em = orm.em.fork(); const p = em.create(Patient, { organizationId: '', name: 'x' } as never); await em.persist(p).flush(); }
export function f_fork(em: EntityManager) { const fork = em.fork(); return fork; }
"#;

    /// A modules directory with one project holding the probes.
    fn probe_modules() -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        let entities = root.path().join("cac/persistence/entities");
        let services = root.path().join("cac/services");
        fs::create_dir_all(&entities).unwrap();
        fs::create_dir_all(&services).unwrap();
        fs::write(entities.join("patient.entity.ts"), PROBE_ENTITY).unwrap();
        fs::write(services.join("probes.service.ts"), PROBE_SERVICE).unwrap();
        root
    }

    fn rules_by_severity(report: &TenancyReport) -> Vec<(usize, &'static str, TenancySeverity)> {
        report
            .findings
            .iter()
            .map(|f| (f.line, f.rule, f.severity))
            .collect()
    }

    fn manifest_severities(toml_text: &str) -> Result<TenancySeverities> {
        let compliance: ComplianceManifestConfig = toml::from_str(toml_text).unwrap();
        TenancySeverities::from_manifest(Some(&compliance))
    }

    #[test]
    fn the_data_access_rules_take_the_default_when_the_manifest_is_silent() {
        let severities = TenancySeverities::from_manifest(None).unwrap();
        for rule in DATA_ACCESS_RULES {
            assert_eq!(severities.0[rule], DEFAULT_DATA_ACCESS_SEVERITY);
        }
        assert_eq!(severities.0[RULE_UNBOUND_ORM_HANDOFF], RuleSeverity::Warn);
        assert_eq!(severities, manifest_severities("").unwrap());
        assert_eq!(severities, manifest_severities("[tenancy]\n").unwrap());
    }

    #[test]
    fn the_manifest_sets_each_rule_on_its_own() {
        let severities = manifest_severities(
            "[tenancy]\nraw-sql = \"off\"\ntenant-filter-off = \"error\"\nunbound-orm-handoff = \"Warning\"\n",
        )
        .unwrap();
        assert_eq!(severities.0[RULE_RAW_SQL], RuleSeverity::Off);
        assert_eq!(severities.0[RULE_TENANT_FILTER_OFF], RuleSeverity::Error);
        assert_eq!(severities.0[RULE_UNBOUND_ORM_HANDOFF], RuleSeverity::Warn);
        assert_eq!(
            severities.0[RULE_UNBOUND_ORM_ACCESS],
            DEFAULT_DATA_ACCESS_SEVERITY
        );
        let bad = manifest_severities("[tenancy]\nraw-sql = \"fatal\"\n").unwrap_err();
        assert!(bad.to_string().contains("raw-sql"), "{bad}");
    }

    #[test]
    fn the_probes_are_warnings_by_default_and_errors_when_configured() {
        let modules = probe_modules();
        let warned =
            audit_tenancy(modules.path(), &TenancySeverities::all(RuleSeverity::Warn)).unwrap();
        let expected = |data: TenancySeverity| {
            vec![
                (3, RULE_UNBOUND_ORM_ACCESS, data),
                (4, RULE_TENANT_FILTER_OFF, data),
                (5, RULE_RAW_SQL, data),
                (6, RULE_TENANT_FILTER_OFF, data),
                (7, RULE_UNBOUND_ORM_ACCESS, data),
                (7, RULE_BLANK_TENANT_WRITE, data),
                (8, RULE_UNBOUND_FORK, TenancySeverity::Warning),
            ]
        };
        let mut found = rules_by_severity(&warned);
        found.sort_by_key(|(line, _, _)| *line);
        assert_eq!(found, expected(TenancySeverity::Warning));

        let errored =
            audit_tenancy(modules.path(), &TenancySeverities::all(RuleSeverity::Error)).unwrap();
        let mut found = rules_by_severity(&errored);
        found.sort_by_key(|(line, _, _)| *line);
        // `unbound-fork` keeps its own severity.
        assert_eq!(found, expected(TenancySeverity::Error));

        let off =
            audit_tenancy(modules.path(), &TenancySeverities::all(RuleSeverity::Off)).unwrap();
        assert_eq!(
            rules_by_severity(&off),
            vec![(8, RULE_UNBOUND_FORK, TenancySeverity::Warning)]
        );

        let default = audit_tenancy(modules.path(), &TenancySeverities::default()).unwrap();
        assert_eq!(default.findings.len(), 7);
    }

    #[test]
    fn the_baseline_covers_the_data_access_rules() {
        let modules = probe_modules();
        let severities = TenancySeverities::all(RuleSeverity::Error);
        let report = audit_tenancy(modules.path(), &severities).unwrap();
        let baseline = TenancyBaseline::from_findings(&report.findings);
        let (fresh, known) = apply_baseline(report.findings.clone(), &baseline);
        assert!(fresh.is_empty());
        assert_eq!(known.len(), report.findings.len());

        // A new crossing in the same file is not covered.
        fs::write(
            modules.path().join("cac/services/probes.service.ts"),
            format!(
                "{PROBE_SERVICE}export async function g(em: EntityManager) {{ return em.count(Patient, {{}}, {{ filters: false }}); }}\n"
            ),
        )
        .unwrap();
        let report = audit_tenancy(modules.path(), &severities).unwrap();
        let (fresh, _) = apply_baseline(report.findings, &baseline);
        assert_eq!(
            fresh.iter().map(|f| (f.line, f.rule)).collect::<Vec<_>>(),
            vec![(9, RULE_TENANT_FILTER_OFF)]
        );
    }

    #[test]
    fn a_rule_that_is_off_reports_no_exemptions_either() {
        let modules = probe_modules();
        fs::write(
            modules.path().join("cac/services/allowed.service.ts"),
            "import { Patient } from '../persistence/entities';\nexport async function f(em: EntityManager) {\n  // forklaunch-tenancy: allow counted across organizations on purpose\n  return em.count(Patient, {}, { filters: false });\n}\n",
        )
        .unwrap();
        let on = audit_tenancy(modules.path(), &TenancySeverities::default()).unwrap();
        assert_eq!(
            on.exemptions
                .iter()
                .map(|e| (e.file.as_str(), e.line, e.rule))
                .collect::<Vec<_>>(),
            vec![("cac/services/allowed.service.ts", 4, RULE_TENANT_FILTER_OFF)]
        );
        let off =
            audit_tenancy(modules.path(), &TenancySeverities::all(RuleSeverity::Off)).unwrap();
        assert!(off.exemptions.is_empty());
    }

    #[test]
    fn a_generated_manifest_writes_the_flag_only_when_it_is_set() {
        assert!(manifest_compliance_for(None).is_none());
        let written = toml::to_string(&manifest_compliance_for(Some(RuleSeverity::Error))).unwrap();
        let severities = manifest_severities(&written).unwrap();
        for rule in DATA_ACCESS_RULES
            .iter()
            .chain(std::iter::once(&RULE_UNBOUND_ORM_HANDOFF))
        {
            assert_eq!(severities.0[rule], RuleSeverity::Error, "{written}");
        }
        assert_eq!(
            generated_manifest_compliance().is_some(),
            GENERATED_APP_DATA_ACCESS_SEVERITY.is_some()
        );
    }

    #[test]
    fn new_applications_fail_on_every_data_access_rule_and_existing_ones_warn() {
        assert_eq!(
            GENERATED_APP_DATA_ACCESS_SEVERITY,
            Some(RuleSeverity::Error)
        );
        assert_eq!(DEFAULT_DATA_ACCESS_SEVERITY, RuleSeverity::Warn);
        let generated =
            TenancySeverities::from_manifest(generated_manifest_compliance().as_ref()).unwrap();
        assert_eq!(generated, TenancySeverities::all(RuleSeverity::Error));
        // A manifest written before this (no [compliance.tenancy]) warns.
        let existing = TenancySeverities::from_manifest(None).unwrap();
        for rule in DATA_ACCESS_RULES {
            assert_eq!(existing.0[rule], RuleSeverity::Warn);
        }
    }

    #[test]
    fn a_rule_set_to_warn_or_off_in_the_manifest_no_longer_fails_the_run() {
        let modules = probe_modules();
        let failing = |report: &TenancyReport| {
            report
                .findings
                .iter()
                .filter(|f| f.severity == TenancySeverity::Error)
                .map(|f| (f.line, f.rule))
                .collect::<Vec<_>>()
        };
        let generated =
            TenancySeverities::from_manifest(generated_manifest_compliance().as_ref()).unwrap();
        let all_errors = audit_tenancy(modules.path(), &generated).unwrap();
        assert!(failing(&all_errors).contains(&(5, RULE_RAW_SQL)));

        // The generated section with two rules edited.
        let edited = toml::to_string(&generated_manifest_compliance())
            .unwrap()
            .replace("raw-sql = \"error\"", "raw-sql = \"warn\"")
            .replace(
                "tenant-filter-off = \"error\"",
                "tenant-filter-off = \"off\"",
            );
        let report = audit_tenancy(modules.path(), &manifest_severities(&edited).unwrap()).unwrap();
        let mut errors = failing(&report);
        errors.sort();
        assert_eq!(
            errors,
            vec![
                (3, RULE_UNBOUND_ORM_ACCESS),
                (7, RULE_BLANK_TENANT_WRITE),
                (7, RULE_UNBOUND_ORM_ACCESS),
            ],
            "{edited}"
        );
        // `warn` is still printed; `off` is not reported at all.
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.rule == RULE_RAW_SQL && f.severity == TenancySeverity::Warning)
        );
        assert!(
            !report
                .findings
                .iter()
                .any(|f| f.rule == RULE_TENANT_FILTER_OFF)
        );
    }

    #[test]
    fn block_false_turns_every_error_into_a_warning() {
        let generated = generated_manifest_compliance();
        assert!(blocks(generated.as_ref()), "new apps block");
        assert!(blocks(None), "no section: errors still fail");
        assert!(
            toml::to_string(&generated)
                .unwrap()
                .contains("[tenancy]\nblock = true\n")
        );

        let off: ComplianceManifestConfig = toml::from_str(
            &toml::to_string(&generated)
                .unwrap()
                .replace("block = true", "block = false"),
        )
        .unwrap();
        assert!(!blocks(Some(&off)));
        // Every rule stays at error; the one switch is what changes.
        let severities = TenancySeverities::from_manifest(Some(&off)).unwrap();
        assert_eq!(severities, TenancySeverities::all(RuleSeverity::Error));

        let modules = probe_modules();
        // An always-error rule too, not only the configurable ones.
        fs::write(
            modules.path().join("cac/services/empty.service.ts"),
            "const em = wrapEmWithTenantContext(orm.em.fork(), '');\n",
        )
        .unwrap();
        let mut report = audit_tenancy(modules.path(), &severities).unwrap();
        let before = report.findings.len();
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.rule == RULE_EMPTY_TENANT && f.severity == TenancySeverity::Error)
        );
        downgrade_errors(&mut report.findings);
        assert_eq!(report.findings.len(), before, "findings are still printed");
        assert!(
            report
                .findings
                .iter()
                .all(|f| f.severity == TenancySeverity::Warning)
        );
    }

    #[test]
    fn comments_and_docblocks_are_not_scanned() {
        let source = r#"
// const em = emFactory({ context: { tenantId: '' } });
/**
 * tenantId: '' used to be the global tenant.
 */
const emFactory = ci.scopedResolver(tokens.EntityMgr);
"#;
        let (findings, _) = scan_source("x.ts", source, &tokens());
        assert!(findings.is_empty());
    }
}
