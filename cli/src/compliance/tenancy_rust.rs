//! The Rust half of `forklaunch compliance audit-tenancy`: Rust code (and the
//! SQL migrations beside it) that can read or write another tenant's rows.
//!
//! A ForkLaunch Rust service fences tenants in PostgreSQL itself. Every table
//! that carries `tenant_id` has forced row-level security with a policy that
//! compares `tenant_id` to the transaction-local `forklaunch.tenant_id`, and
//! `begin_tenant_transaction(&pool, &context)` is the one place that setting
//! is made. A query is bound to a tenant when it runs on a transaction from
//! `begin_tenant_transaction` and its statement names the tenant itself. The
//! same five rules the TypeScript scan has, read the Rust way:
//!
//! - `unbound-orm-access`: a sqlx query on a tenant table run on the pool, or
//!   on a transaction or connection taken straight from it (`pool.begin()`,
//!   `pool.acquire()`), so no tenant is set.
//! - `unbound-orm-handoff`: such an unbound transaction or connection passed
//!   on to other code, which this check does not follow.
//! - `tenant-filter-off`: the fence itself switched off: SQL in Rust that turns
//!   row security off or sets, resets or clears `forklaunch.tenant_id`, and
//!   migrations that leave a tenant table without enabled and forced
//!   row-level security and a `forklaunch.tenant_id` policy, or grant
//!   `BYPASSRLS`.
//! - `raw-sql`: a statement on a tenant table that does not compare
//!   `tenant_id` to a bound parameter, or SQL built where this check cannot
//!   read it in a service that owns tenant tables.
//! - `blank-tenant-write`: an `INSERT` into a tenant table without `tenant_id`,
//!   or with a blank one (`''`, `.bind("")`, `String::new()`), and a stored row
//!   built with a blank `tenant_id`.
//!
//! Tenant tables are the ones a project's own `.sql` files create with a
//! `tenant_id` column. This reads syntax (with `syn`), not types: a
//! transaction or executor received as a parameter is taken to be bound, and
//! a value that reaches a query through another function is not followed.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fs,
    path::Path,
};

use proc_macro2::Span;
use regex::Regex;
use syn::{
    Expr, FnArg, GenericArgument, ImplItemFn, ItemFn, Lit, Pat, PathArguments, Stmt, Token, Type,
    punctuated::Punctuated,
    spanned::Spanned,
    visit::{self, Visit},
};

use super::{
    tenancy::{TenancyExemption, TenancyFinding, TenancySeverity, previous_line_allows},
    tenancy_access::{
        RULE_BLANK_TENANT_WRITE, RULE_RAW_SQL, RULE_TENANT_FILTER_OFF, RULE_UNBOUND_ORM_ACCESS,
        RULE_UNBOUND_ORM_HANDOFF,
    },
};
use crate::core::static_analysis::rust_route_analyzer::{
    has_cfg_test, parse_sources, rust_production_files,
};

/// The tenant column the framework's row-level-security policy compares.
const TENANT_COLUMN: &str = "tenant_id";

const MSG_UNBOUND_ACCESS: &str = "runs a query on a tenant table on the pool (or on a transaction or connection taken straight from it), which sets no forklaunch.tenant_id: row-level security has no tenant to compare, and under any role that bypasses it this reads or writes every organization's rows. Run it on the transaction from begin_tenant_transaction(&pool, &context).";
const MSG_HANDOFF: &str = "hands on a transaction or connection taken straight from the pool, with no tenant set; what receives it queries outside the tenant fence. Use begin_tenant_transaction(&pool, &context) instead. This check does not follow the value into the code that receives it.";
const MSG_FILTER_OFF_SQL: &str = "switches the tenant fence off from application code: it turns row security off, or sets, resets or clears forklaunch.tenant_id, which only begin_tenant_transaction sets. Leave the fence alone; bind the tenant with begin_tenant_transaction.";
const MSG_RLS_MISSING: &str = "creates a table with tenant_id that this project's migrations do not give enabled and forced row-level security with a policy on forklaunch.tenant_id, so nothing in the database keeps one organization's queries off another's rows. Add the ENABLE/FORCE ROW LEVEL SECURITY block and forklaunch_tenant_policy (postgres_tenant_rls_sql).";
const MSG_RLS_REMOVED: &str = "removes the row-level security that fences a tenant table (DISABLE / NO FORCE ROW LEVEL SECURITY, or drops its forklaunch.tenant_id policy without creating another), so queries on it return every organization's rows.";
const MSG_BYPASSRLS: &str = "grants BYPASSRLS: a role with it ignores every tenant policy. Runtime roles must not bypass row-level security.";
const MSG_RAW_SQL: &str = "runs a statement on a tenant table that does not compare tenant_id to a bound parameter; row-level security is the only fence left. Add `tenant_id = $n` bound to the context's tenant (self.context.id()).";
const MSG_RAW_UNREADABLE: &str = "runs SQL built where this check cannot read it (format!, a variable, a query builder) in a service that owns tenant tables. Pass the statement as a literal that compares tenant_id to a bound parameter.";
const MSG_MISSING_TENANT: &str = "inserts into a tenant table without tenant_id: the row belongs to no organization. Insert the context's tenant (self.context.id()).";
const MSG_BLANK_TENANT: &str = "writes a tenant table row with a blank tenant_id: the row belongs to no organization. Write the context's tenant (self.context.id()).";

/// sqlx functions that start a statement, with the index of their SQL argument.
const QUERY_FUNCTIONS: &[(&str, usize)] = &[
    ("query", 0),
    ("query_as", 0),
    ("query_scalar", 0),
    ("query_with", 0),
    ("query_as_with", 0),
    ("query_scalar_with", 0),
    ("raw_sql", 0),
];
/// sqlx macros, with the index of their SQL literal; bound values follow it.
const QUERY_MACROS: &[(&str, usize)] = &[
    ("query", 0),
    ("query_unchecked", 0),
    ("query_as", 1),
    ("query_as_unchecked", 1),
    ("query_scalar", 0),
    ("query_scalar_unchecked", 0),
];
/// sqlx macros that read their SQL from a file relative to the crate.
const QUERY_FILE_MACROS: &[(&str, usize)] = &[
    ("query_file", 0),
    ("query_file_unchecked", 0),
    ("query_file_as", 1),
    ("query_file_as_unchecked", 1),
    ("query_file_scalar", 0),
];

/// Methods that send a statement to an executor.
const EXEC_METHODS: &[&str] = &[
    "fetch",
    "fetch_all",
    "fetch_one",
    "fetch_optional",
    "fetch_many",
    "execute",
    "execute_many",
];

/// Methods on a pool that hand back a transaction or connection with no tenant.
const SESSION_METHODS: &[&str] = &["begin", "try_begin", "begin_with", "acquire", "try_acquire"];

/// Functions and methods that open a pool.
const POOL_CONSTRUCTORS: &[&str] = &[
    "connect_runtime_postgres",
    "connect_migration_postgres",
    "clone_runtime_postgres_pool",
    "connect",
    "connect_with",
    "connect_lazy",
    "connect_lazy_with",
];

/// Calls a pool session may be handed to without leaving this check's sight.
/// `run`/`run_direct`/`undo` are sqlx's `Migrator`: migrations run with no
/// tenant on purpose.
const SESSION_SINKS: &[&str] = &[
    "drop",
    "commit",
    "rollback",
    "Ok",
    "Some",
    "Err",
    "run",
    "run_direct",
    "undo",
];

/// What one project's SQL files declare about its tables.
#[derive(Debug, Default)]
struct RustProjectFacts {
    /// Lower-cased names (as written, schema included) of tables with `tenant_id`.
    tenant_tables: BTreeSet<String>,
}

fn unqualified(name: &str) -> &str {
    name.rsplit('.').next().unwrap_or(name)
}

impl RustProjectFacts {
    fn owns_tenant_tables(&self) -> bool {
        !self.tenant_tables.is_empty()
    }

    fn is_tenant_table(&self, table: &str) -> bool {
        self.tenant_tables
            .iter()
            .any(|known| known == table || unqualified(known) == unqualified(table))
    }

    fn touches_tenant_table(&self, sql: &str) -> bool {
        sql_tables(sql)
            .iter()
            .any(|table| self.is_tenant_table(table))
    }
}

/// One finding before allow comments are applied.
#[derive(Debug)]
struct Site {
    rule: &'static str,
    line: usize,
    /// First line of the statement the finding sits in: an allow comment
    /// above it counts too, so a multi-line statement takes it at the top.
    statement_line: usize,
    message: &'static str,
}

/// Findings and exemptions for one file, with allow comments applied.
fn resolve(
    display_path: &str,
    source: &str,
    sites: Vec<Site>,
) -> (Vec<TenancyFinding>, Vec<TenancyExemption>) {
    let lines: Vec<&str> = source.lines().collect();
    let mut findings = Vec::new();
    let mut exemptions = Vec::new();
    let mut seen = HashSet::new();
    for site in sites {
        if site.line == 0 || site.line > lines.len() || !seen.insert((site.rule, site.line)) {
            continue;
        }
        let allowed = previous_line_allows(&lines, site.line - 1).or_else(|| {
            (site.statement_line > 0 && site.statement_line < site.line)
                .then(|| previous_line_allows(&lines, site.statement_line - 1))
                .flatten()
        });
        if let Some(reason) = allowed {
            exemptions.push(TenancyExemption {
                rule: site.rule,
                file: display_path.to_string(),
                line: site.line,
                reason: if reason.is_empty() {
                    "(no reason given)".to_string()
                } else {
                    reason.to_string()
                },
            });
            continue;
        }
        findings.push(TenancyFinding {
            severity: TenancySeverity::Error,
            rule: site.rule,
            file: display_path.to_string(),
            line: site.line,
            snippet: lines[site.line - 1].trim().chars().take(140).collect(),
            message: site.message,
        });
    }
    (findings, exemptions)
}

// ---------------------------------------------------------------------------
// SQL text
// ---------------------------------------------------------------------------

/// Blank out comments (and, unless `keep_strings`, the contents of string
/// literals), keeping every newline, so positions still map to lines.
fn mask_sql(sql: &str, keep_strings: bool) -> String {
    let chars: Vec<char> = sql.chars().collect();
    let mut out = String::with_capacity(sql.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        if c == '-' && next == Some('-') {
            while i < chars.len() && chars[i] != '\n' {
                out.push(' ');
                i += 1;
            }
            continue;
        }
        if c == '/' && next == Some('*') {
            while i < chars.len() && !(chars[i] == '*' && chars.get(i + 1) == Some(&'/')) {
                out.push(if chars[i] == '\n' { '\n' } else { ' ' });
                i += 1;
            }
            out.push_str("  ");
            i += 2;
            continue;
        }
        if c == '\'' {
            out.push('\'');
            i += 1;
            while i < chars.len() {
                if chars[i] == '\'' && chars.get(i + 1) == Some(&'\'') {
                    out.push_str(if keep_strings { "''" } else { "  " });
                    i += 2;
                    continue;
                }
                if chars[i] == '\'' {
                    break;
                }
                out.push(if keep_strings || chars[i] == '\n' {
                    chars[i]
                } else {
                    ' '
                });
                i += 1;
            }
            if i < chars.len() {
                out.push('\'');
                i += 1;
            }
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}

fn table_name(raw: &str) -> String {
    raw.split('.')
        .map(|part| part.trim_matches('"'))
        .collect::<Vec<_>>()
        .join(".")
        .to_ascii_lowercase()
}

/// Tables a statement reads or writes: after FROM, JOIN, INTO, UPDATE.
fn sql_tables(sql: &str) -> Vec<String> {
    lazy_static::lazy_static! {
        static ref TABLE: Regex = Regex::new(
            r#"(?i)\b(?:from|join|into|update)\s+(?:only\s+)?((?:"[^"]+"|[A-Za-z_][\w$]*)(?:\.(?:"[^"]+"|[A-Za-z_][\w$]*))?)"#
        ).unwrap();
    }
    let masked = mask_sql(sql, false);
    TABLE
        .captures_iter(&masked)
        .map(|c| table_name(&c[1]))
        .collect()
}

/// `tenant_id = $n` (either way round, qualified or not, `IN`/`ANY` too), or
/// a comparison with the transaction's own `forklaunch.tenant_id`.
fn has_tenant_predicate(sql: &str) -> bool {
    lazy_static::lazy_static! {
        static ref PREDICATE: Regex = Regex::new(
            r#"(?i)(?:^|[^\w$])"?tenant_id"?\s*(?:=\s*any\s*\(|in\s*\(|=)\s*(?:\$\d+|current_setting\s*\(\s*'forklaunch\.tenant_id')"#
        ).unwrap();
        static ref REVERSED: Regex = Regex::new(
            r#"(?i)(?:\$\d+|current_setting\s*\(\s*'forklaunch\.tenant_id'[^)]*\))\s*=\s*(?:[A-Za-z_]\w*\.)?"?tenant_id"?\b"#
        ).unwrap();
    }
    let masked = mask_sql(sql, true);
    PREDICATE.is_match(&masked) || REVERSED.is_match(&masked)
}

/// SQL that switches the fence off from application code.
fn switches_fence_off(sql: &str) -> bool {
    lazy_static::lazy_static! {
        static ref OFF: Regex = Regex::new(
            r#"(?i)\bset\s+(?:local\s+|session\s+)?row_security\s*(?:=|to)\s*'?off\b|\b(?:set|reset)\s+(?:local\s+|session\s+)?"?forklaunch\.tenant_id|set_config\s*\(\s*'forklaunch\.tenant_id'|\bdisable\s+row\s+level\s+security|\bno\s+force\s+row\s+level\s+security|\bdrop\s+policy\b|(?:^|[^\w])bypassrls\b"#
        ).unwrap();
    }
    OFF.is_match(&mask_sql(sql, true))
}

/// Split at top-level commas.
fn split_top_level(text: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut depth = 0i32;
    let mut current = String::new();
    for c in text.chars() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            ',' if depth == 0 => {
                parts.push(current.trim().to_string());
                current.clear();
                continue;
            }
            _ => {}
        }
        current.push(c);
    }
    if !current.trim().is_empty() {
        parts.push(current.trim().to_string());
    }
    parts
}

/// The text inside the parenthesis that opens at byte `open` (exclusive).
fn balanced(text: &str, open: usize) -> Option<&str> {
    let mut depth = 0i32;
    for (i, c) in text[open..].char_indices() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&text[open + 1..open + i]);
                }
            }
            _ => {}
        }
    }
    None
}

/// What an `INSERT` writes to `tenant_id`.
#[derive(Debug, PartialEq, Eq)]
enum TenantValue {
    /// Not an INSERT this check reads (no column list, or INSERT ... SELECT).
    Unknown,
    Missing,
    Blank,
    /// `$n`: the n-th bound value.
    Parameter(usize),
    Other,
}

fn insert_tenant_value(sql: &str) -> TenantValue {
    lazy_static::lazy_static! {
        static ref INSERT: Regex = Regex::new(
            r#"(?i)^\s*insert\s+into\s+(?:"[^"]+"|[\w$.]+)\s*\("#
        ).unwrap();
        static ref VALUES: Regex = Regex::new(r"(?i)^\s*values\s*\(").unwrap();
    }
    let masked = mask_sql(sql, true);
    let Some(found) = INSERT.find(&masked) else {
        return TenantValue::Unknown;
    };
    let open = found.end() - 1;
    let Some(inner) = balanced(&masked, open) else {
        return TenantValue::Unknown;
    };
    let after_columns = open + inner.len() + 2;
    let columns: Vec<String> = split_top_level(inner)
        .into_iter()
        .map(|c| c.trim_matches('"').to_ascii_lowercase())
        .collect();
    let Some(index) = columns.iter().position(|c| c == TENANT_COLUMN) else {
        return TenantValue::Missing;
    };
    let rest = &masked[after_columns..];
    let Some(values) = VALUES.find(rest) else {
        return TenantValue::Unknown;
    };
    let Some(values) = balanced(rest, values.end() - 1) else {
        return TenantValue::Unknown;
    };
    match split_top_level(values).get(index).map(|v| v.trim()) {
        Some(value) if value == "''" || value.eq_ignore_ascii_case("null") => TenantValue::Blank,
        Some(value) if value.starts_with('$') => value[1..]
            .parse()
            .map(TenantValue::Parameter)
            .unwrap_or(TenantValue::Other),
        Some(_) => TenantValue::Other,
        None => TenantValue::Unknown,
    }
}

fn is_insert(sql: &str) -> bool {
    lazy_static::lazy_static! {
        static ref INSERT: Regex = Regex::new(r"(?i)^\s*insert\b").unwrap();
    }
    INSERT.is_match(&mask_sql(sql, false))
}

// ---------------------------------------------------------------------------
// SQL files: which tables are tenant tables, and is the fence intact
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Clone)]
struct RlsState {
    created: Option<(String, usize)>,
    enabled: bool,
    forced: bool,
    /// Policies that compare `forklaunch.tenant_id`.
    policies: BTreeSet<String>,
    /// Any other policy: with no tenant policy beside it, it decides who
    /// sees which rows, and this check cannot tell it fences tenants.
    other_policies: BTreeSet<String>,
    /// Where it was last switched off, if it was.
    removed: Option<(String, usize)>,
}

/// Statements of a SQL file with the line each starts on.
fn sql_statements(sql: &str) -> Vec<(usize, String)> {
    let masked = mask_sql(sql, true);
    let mut statements = Vec::new();
    let mut line = 1;
    let mut start_line = 1;
    let mut current = String::new();
    for c in masked.chars() {
        if current.trim().is_empty() {
            start_line = line;
        }
        if c == '\n' {
            line += 1;
        }
        if c == ';' {
            statements.push((start_line, std::mem::take(&mut current)));
            continue;
        }
        current.push(c);
    }
    if !current.trim().is_empty() {
        statements.push((start_line, current));
    }
    statements
}

/// Read a project's `.sql` files in path order (migration order). Returns the
/// tenant tables and, per file, the findings about the fence.
fn scan_sql_files(
    files: &[(String, String)],
    rls_from_code: &BTreeSet<String>,
) -> (BTreeSet<String>, Vec<(String, Site)>) {
    const NAME: &str = r#"((?:"[^"]+"|[\w$]+)(?:\.(?:"[^"]+"|[\w$]+))?)"#;
    lazy_static::lazy_static! {
        static ref CREATE: Regex = Regex::new(&format!(
            r#"(?is)^\s*create\s+(?:(?:global\s+|local\s+)?(?:temporary|temp|unlogged)\s+)?table\s+(?:if\s+not\s+exists\s+)?{NAME}\s*\("#
        )).unwrap();
        static ref ADD_TENANT: Regex = Regex::new(&format!(
            r#"(?is)^\s*alter\s+table\s+(?:if\s+exists\s+)?(?:only\s+)?{NAME}\s+.*\badd\s+(?:column\s+)?(?:if\s+not\s+exists\s+)?"?tenant_id"?\b"#
        )).unwrap();
        static ref ALTER_RLS: Regex = Regex::new(&format!(
            r#"(?is)^\s*alter\s+table\s+(?:if\s+exists\s+)?(?:only\s+)?{NAME}\s+(enable|disable|force|no\s+force)\s+row\s+level\s+security"#
        )).unwrap();
        static ref CREATE_POLICY: Regex = Regex::new(&format!(
            r#"(?is)^\s*create\s+policy\s+("?[\w$]+"?)\s+on\s+{NAME}(.*)"#
        )).unwrap();
        static ref DROP_POLICY: Regex = Regex::new(&format!(
            r#"(?is)^\s*drop\s+policy\s+(?:if\s+exists\s+)?("?[\w$]+"?)\s+on\s+{NAME}"#
        )).unwrap();
        static ref BYPASS: Regex = Regex::new(r"(?i)(?:^|[^\w])bypassrls\b").unwrap();
    }
    let mut tables: BTreeMap<String, RlsState> = BTreeMap::new();
    let mut sites = Vec::new();
    // Match an unqualified reference to a qualified table and back.
    let key_for = |tables: &mut BTreeMap<String, RlsState>, raw: &str| -> String {
        let name = table_name(raw);
        let key = tables
            .keys()
            .find(|k| **k == name || unqualified(k) == unqualified(&name))
            .cloned()
            .unwrap_or(name);
        tables.entry(key.clone()).or_default();
        key
    };
    let policy_name = |raw: &str| raw.trim_matches('"').to_ascii_lowercase();
    for (file, sql) in files {
        for (line, statement) in sql_statements(sql) {
            if let Some(c) = CREATE.captures(&statement) {
                let open = c.get(0).unwrap().end() - 1;
                let body = balanced(&statement, open).unwrap_or_default();
                let has_tenant = split_top_level(body).iter().any(|column| {
                    column.split_whitespace().next().is_some_and(|name| {
                        name.trim_matches('"').eq_ignore_ascii_case(TENANT_COLUMN)
                    })
                });
                if has_tenant {
                    let key = key_for(&mut tables, &c[1]);
                    tables.get_mut(&key).unwrap().created = Some((file.clone(), line));
                }
            } else if let Some(c) = ADD_TENANT.captures(&statement) {
                let key = key_for(&mut tables, &c[1]);
                let entry = tables.get_mut(&key).unwrap();
                if entry.created.is_none() {
                    entry.created = Some((file.clone(), line));
                }
            } else if let Some(c) = ALTER_RLS.captures(&statement) {
                let key = key_for(&mut tables, &c[1]);
                let entry = tables.get_mut(&key).unwrap();
                let action = c[2].to_ascii_lowercase();
                match action.split_whitespace().collect::<Vec<_>>().as_slice() {
                    ["enable"] => entry.enabled = true,
                    ["force"] => entry.forced = true,
                    ["disable"] => {
                        entry.enabled = false;
                        entry.removed = Some((file.clone(), line));
                    }
                    _ => {
                        entry.forced = false;
                        entry.removed = Some((file.clone(), line));
                    }
                }
            } else if let Some(c) = CREATE_POLICY.captures(&statement) {
                let key = key_for(&mut tables, &c[2]);
                let entry = tables.get_mut(&key).unwrap();
                if c[3].contains("forklaunch.tenant_id") {
                    entry.policies.insert(policy_name(&c[1]));
                } else {
                    entry.other_policies.insert(policy_name(&c[1]));
                }
            } else if let Some(c) = DROP_POLICY.captures(&statement) {
                let key = key_for(&mut tables, &c[2]);
                let entry = tables.get_mut(&key).unwrap();
                entry.other_policies.remove(&policy_name(&c[1]));
                if entry.policies.remove(&policy_name(&c[1])) && entry.policies.is_empty() {
                    entry.removed = Some((file.clone(), line));
                }
            } else if BYPASS.is_match(&statement)
                && !statement.to_ascii_lowercase().contains("nobypassrls")
            {
                sites.push((
                    file.clone(),
                    Site {
                        rule: RULE_TENANT_FILTER_OFF,
                        line,
                        statement_line: line,
                        message: MSG_BYPASSRLS,
                    },
                ));
            }
        }
    }
    let mut tenant_tables = BTreeSet::new();
    for (name, state) in tables {
        let Some((file, line)) = state.created else {
            continue;
        };
        tenant_tables.insert(name.clone());
        // `postgres_tenant_rls_sql("table")` run from Rust sets the same block.
        let helper = rls_from_code.contains(&name) || rls_from_code.contains(unqualified(&name));
        // Enabled and forced with no policy at all denies every row to every
        // role but a superuser: fenced, if unusable at run time.
        let policed = !state.policies.is_empty() || state.other_policies.is_empty();
        if helper || (state.enabled && state.forced && policed) {
            continue;
        }
        let (file, line, message) = match state.removed {
            Some((removed_file, removed_line)) => (removed_file, removed_line, MSG_RLS_REMOVED),
            None => (file, line, MSG_RLS_MISSING),
        };
        sites.push((
            file,
            Site {
                rule: RULE_TENANT_FILTER_OFF,
                line,
                statement_line: line,
                message,
            },
        ));
    }
    (tenant_tables, sites)
}

// ---------------------------------------------------------------------------
// Rust
// ---------------------------------------------------------------------------

/// What an executor expression is, as far as this file says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Executor {
    /// A transaction from `begin_tenant_transaction`, or one received.
    Bound,
    /// The pool itself.
    Pool,
    /// A transaction or connection taken straight from the pool.
    Session,
    Unknown,
}

/// The SQL a statement was built from.
#[derive(Debug, Clone)]
enum SqlText {
    Literal(String),
    /// One of several literals (`if`/`match` arms).
    Alternatives(Vec<String>),
    /// A `format!` template: its literal parts, placeholders left in.
    Template(String),
    Unreadable,
}

#[derive(Default)]
struct FnScope {
    bound: HashSet<String>,
    pools: HashSet<String>,
    sessions: HashSet<String>,
    received: HashSet<String>,
    strings: HashMap<String, SqlText>,
    /// Statements built in one place and run in another: whether each touches
    /// a tenant table (or cannot be read in a project that owns some).
    queries: HashMap<String, bool>,
}

fn line_of(span: Span) -> usize {
    span.start().line
}

fn position(span: Span) -> (usize, usize) {
    let start = span.start();
    (start.line, start.column)
}

fn last_segment(path: &syn::Path) -> Option<String> {
    path.segments.last().map(|s| s.ident.to_string())
}

fn is_pool_name(name: &str) -> bool {
    let name = name.trim_start_matches("r#").to_ascii_lowercase();
    name == "pool" || name.ends_with("_pool") || name.starts_with("pool_")
}

/// `PgPool`, `Pool<Postgres>`, `&PgPool`, `Arc<PgPool>`.
fn is_pool_type(ty: &Type) -> bool {
    match ty {
        Type::Reference(reference) => is_pool_type(&reference.elem),
        Type::Paren(paren) => is_pool_type(&paren.elem),
        Type::Path(path) => path.path.segments.iter().any(|segment| {
            if segment.ident == "PgPool" {
                return true;
            }
            let PathArguments::AngleBracketed(args) = &segment.arguments else {
                return false;
            };
            args.args.iter().any(|arg| match arg {
                GenericArgument::Type(Type::Path(inner))
                    if segment.ident == "Pool"
                        && last_segment(&inner.path).as_deref() == Some("Postgres") =>
                {
                    true
                }
                GenericArgument::Type(inner) => is_pool_type(inner),
                _ => false,
            })
        }),
        _ => false,
    }
}

/// A parameter type that hands this function an executor someone else bound:
/// a transaction, a connection, or anything generic over `Executor`.
fn is_received_executor(ty: &Type) -> bool {
    match ty {
        Type::Reference(reference) => is_received_executor(&reference.elem),
        Type::Paren(paren) => is_received_executor(&paren.elem),
        Type::ImplTrait(_) => true,
        Type::Path(path) => path.path.segments.iter().any(|segment| {
            matches!(
                segment.ident.to_string().as_str(),
                "Transaction" | "PgConnection" | "PoolConnection" | "PgTransaction"
            )
        }),
        _ => false,
    }
}

fn pat_ident(pat: &Pat) -> Option<String> {
    match pat {
        Pat::Ident(ident) => Some(ident.ident.to_string()),
        Pat::Type(typed) => pat_ident(&typed.pat),
        Pat::Reference(reference) => pat_ident(&reference.pat),
        _ => None,
    }
}

/// Strip what does not change which executor (or value) an expression is.
fn strip(expr: &Expr) -> &Expr {
    match expr {
        Expr::Reference(reference) => strip(&reference.expr),
        Expr::Unary(unary) if matches!(unary.op, syn::UnOp::Deref(_)) => strip(&unary.expr),
        Expr::Paren(paren) => strip(&paren.expr),
        Expr::Group(group) => strip(&group.expr),
        Expr::Await(awaited) => strip(&awaited.base),
        Expr::Try(tried) => strip(&tried.expr),
        Expr::MethodCall(call)
            if matches!(
                call.method.to_string().as_str(),
                "as_mut"
                    | "as_ref"
                    | "deref_mut"
                    | "deref"
                    | "clone"
                    | "borrow_mut"
                    | "borrow"
                    | "map_err"
                    | "unwrap"
                    | "expect"
                    | "context"
                    | "with_context"
                    | "into"
                    | "to_owned"
                    | "to_string"
                    | "as_str"
            ) =>
        {
            strip(&call.receiver)
        }
        _ => expr,
    }
}

fn string_literal(expr: &Expr) -> Option<String> {
    match strip(expr) {
        Expr::Lit(lit) => match &lit.lit {
            Lit::Str(text) => Some(text.value()),
            _ => None,
        },
        _ => None,
    }
}

/// `""`, `String::new()`, `String::default()`, `Default::default()`, and
/// those with `.to_string()` / `.into()` / `.to_owned()`.
fn is_blank(expr: &Expr) -> bool {
    if string_literal(expr).is_some_and(|text| text.trim().is_empty()) {
        return true;
    }
    let Expr::Call(call) = strip(expr) else {
        return false;
    };
    let Expr::Path(path) = &*call.func else {
        return false;
    };
    let segments: Vec<String> = path
        .path
        .segments
        .iter()
        .map(|s| s.ident.to_string())
        .collect();
    call.args.is_empty()
        && matches!(
            segments
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .as_slice(),
            ["String", "new"] | ["String", "default"] | ["Default", "default"]
        )
}

/// SQL written out where it is bound: a `format!`/`concat!` template, or
/// literals in every arm of an `if`/`match`.
fn built_sql(expr: &Expr) -> Option<SqlText> {
    fn alternatives(expr: &Expr, out: &mut Vec<String>) -> bool {
        let tail = |block: &syn::Block, out: &mut Vec<String>| match block.stmts.last() {
            Some(Stmt::Expr(expr, None)) => alternatives(expr, out),
            _ => false,
        };
        if let Some(text) = string_literal(expr) {
            out.push(text);
            return true;
        }
        match strip(expr) {
            Expr::If(branch) => {
                tail(&branch.then_branch, out)
                    && branch
                        .else_branch
                        .as_ref()
                        .is_some_and(|(_, other)| alternatives(other, out))
            }
            Expr::Block(block) => tail(&block.block, out),
            Expr::Match(arms) => arms.arms.iter().all(|arm| alternatives(&arm.body, out)),
            _ => false,
        }
    }
    match strip(expr) {
        Expr::Macro(mac)
            if matches!(
                last_segment(&mac.mac.path).as_deref(),
                Some("format" | "concat")
            ) =>
        {
            let text: String = macro_args(&mac.mac)
                .unwrap_or_default()
                .iter()
                .filter_map(string_literal)
                .collect();
            (!text.is_empty()).then_some(SqlText::Template(text))
        }
        other => {
            let mut out = Vec::new();
            (alternatives(other, &mut out) && out.len() > 1).then_some(SqlText::Alternatives(out))
        }
    }
}

fn macro_args(mac: &syn::Macro) -> Option<Vec<Expr>> {
    mac.parse_body_with(Punctuated::<Expr, Token![,]>::parse_terminated)
        .ok()
        .map(|args| args.into_iter().collect())
}

/// Walk a method chain down to its root, collecting `.bind(..)` values (in
/// order) and the executor of the execution method, if any.
fn chain(expr: &Expr) -> (&Expr, Vec<&Expr>, Option<&Expr>) {
    let mut binds = Vec::new();
    let mut executor = None;
    let mut current = expr;
    loop {
        match current {
            Expr::MethodCall(call) => {
                let method = call.method.to_string();
                if method == "bind" {
                    if let Some(arg) = call.args.first() {
                        binds.push(arg);
                    }
                } else if EXEC_METHODS.contains(&method.as_str()) {
                    executor = call.args.first();
                }
                current = &call.receiver;
            }
            Expr::Await(awaited) => current = &awaited.base,
            Expr::Try(tried) => current = &tried.expr,
            Expr::Paren(paren) => current = &paren.expr,
            _ => break,
        }
    }
    binds.reverse();
    (current, binds, executor)
}

fn calls_begin_tenant_transaction(expr: &Expr) -> bool {
    struct Finder(bool);
    impl<'v> Visit<'v> for Finder {
        fn visit_path(&mut self, path: &'v syn::Path) {
            if last_segment(path).as_deref() == Some("begin_tenant_transaction") {
                self.0 = true;
            }
            visit::visit_path(self, path);
        }
    }
    let mut finder = Finder(false);
    finder.visit_expr(expr);
    finder.0
}

/// Struct fields typed as a pool, string constants, the `sqlx::query` import,
/// and `postgres_tenant_rls_sql("table")` calls.
#[derive(Default)]
struct Prepass {
    pool_fields: HashSet<String>,
    constants: HashMap<String, String>,
    rls_tables: BTreeSet<String>,
    imports_sqlx_query: bool,
}

impl<'ast> Visit<'ast> for Prepass {
    fn visit_item_mod(&mut self, module: &'ast syn::ItemMod) {
        if !has_cfg_test(&module.attrs) {
            visit::visit_item_mod(self, module);
        }
    }

    fn visit_field(&mut self, field: &'ast syn::Field) {
        if let Some(name) = &field.ident {
            if is_pool_type(&field.ty) {
                self.pool_fields.insert(name.to_string());
            }
        }
        visit::visit_field(self, field);
    }

    fn visit_item_const(&mut self, item: &'ast syn::ItemConst) {
        if let Some(text) = string_literal(&item.expr) {
            self.constants.insert(item.ident.to_string(), text);
        }
        visit::visit_item_const(self, item);
    }

    fn visit_impl_item_const(&mut self, item: &'ast syn::ImplItemConst) {
        if let Some(text) = string_literal(&item.expr) {
            self.constants.insert(item.ident.to_string(), text);
        }
        visit::visit_impl_item_const(self, item);
    }

    fn visit_item_static(&mut self, item: &'ast syn::ItemStatic) {
        if let Some(text) = string_literal(&item.expr) {
            self.constants.insert(item.ident.to_string(), text);
        }
        visit::visit_item_static(self, item);
    }

    fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
        fn walk(tree: &syn::UseTree, under_sqlx: bool, found: &mut bool) {
            match tree {
                syn::UseTree::Path(path) => {
                    walk(&path.tree, under_sqlx || path.ident == "sqlx", found)
                }
                syn::UseTree::Name(name) => *found |= under_sqlx && name.ident == "query",
                syn::UseTree::Rename(rename) => *found |= under_sqlx && rename.ident == "query",
                syn::UseTree::Group(group) => {
                    for tree in &group.items {
                        walk(tree, under_sqlx, found);
                    }
                }
                syn::UseTree::Glob(_) => *found |= under_sqlx,
            }
        }
        walk(&item.tree, false, &mut self.imports_sqlx_query);
    }

    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
        if let Expr::Path(path) = &*call.func {
            if last_segment(&path.path).as_deref() == Some("postgres_tenant_rls_sql") {
                if let Some(table) = call.args.first().and_then(string_literal) {
                    self.rls_tables.insert(table_name(&table));
                }
            }
        }
        visit::visit_expr_call(self, call);
    }
}

struct FileVisitor<'a> {
    facts: &'a RustProjectFacts,
    project_dir: &'a Path,
    constants: HashMap<String, String>,
    pool_fields: &'a HashSet<String>,
    /// `use sqlx::query` (or a glob): a bare `query(..)` is sqlx's.
    imports_sqlx_query: bool,
    scopes: Vec<FnScope>,
    statement_lines: Vec<usize>,
    /// Statement constructors already checked, by position.
    handled: HashSet<(usize, usize)>,
    sites: Vec<Site>,
}

impl FileVisitor<'_> {
    fn scope(&mut self) -> &mut FnScope {
        if self.scopes.is_empty() {
            self.scopes.push(FnScope::default());
        }
        self.scopes.last_mut().unwrap()
    }

    fn in_scope(&self, test: impl Fn(&FnScope) -> bool) -> bool {
        self.scopes.iter().rev().any(test)
    }

    fn report(&mut self, rule: &'static str, line: usize, message: &'static str) {
        let statement_line = self.statement_lines.last().copied().unwrap_or(line);
        self.sites.push(Site {
            rule,
            line,
            statement_line,
            message,
        });
    }

    fn classify(&self, expr: &Expr) -> Executor {
        match strip(expr) {
            Expr::Path(path) if path.path.segments.len() == 1 => {
                let name = path.path.segments[0].ident.to_string();
                if self.in_scope(|s| s.bound.contains(&name) || s.received.contains(&name)) {
                    Executor::Bound
                } else if self.in_scope(|s| s.sessions.contains(&name)) {
                    Executor::Session
                } else if self.in_scope(|s| s.pools.contains(&name)) || is_pool_name(&name) {
                    Executor::Pool
                } else {
                    Executor::Unknown
                }
            }
            Expr::Field(field) => match &field.member {
                syn::Member::Named(name) => {
                    let name = name.to_string();
                    if self.pool_fields.contains(&name) || is_pool_name(&name) {
                        Executor::Pool
                    } else {
                        Executor::Unknown
                    }
                }
                syn::Member::Unnamed(_) => Executor::Unknown,
            },
            Expr::MethodCall(call) => {
                let method = call.method.to_string();
                if SESSION_METHODS.contains(&method.as_str())
                    && self.classify(&call.receiver) == Executor::Pool
                {
                    Executor::Session
                } else if is_pool_name(&method) || method == "get_pool" {
                    Executor::Pool
                } else {
                    Executor::Unknown
                }
            }
            _ => Executor::Unknown,
        }
    }

    /// The SQL argument of a statement constructor, resolved through string
    /// constants and `let` bindings in scope.
    fn sql_of(&self, expr: &Expr) -> SqlText {
        if let Some(text) = string_literal(expr) {
            return SqlText::Literal(text);
        }
        match strip(expr) {
            Expr::Path(path) => {
                let name = last_segment(&path.path).unwrap_or_default();
                self.scopes
                    .iter()
                    .rev()
                    .find_map(|s| s.strings.get(&name).cloned())
                    .or_else(|| self.constants.get(&name).cloned().map(SqlText::Literal))
                    .unwrap_or(SqlText::Unreadable)
            }
            // sqlx 0.9: `AssertSqlSafe(sql)` only vouches for the text.
            Expr::Call(call)
                if matches!(&*call.func, Expr::Path(path)
                    if last_segment(&path.path).as_deref() == Some("AssertSqlSafe")) =>
            {
                call.args
                    .first()
                    .map(|arg| self.sql_of(arg))
                    .unwrap_or(SqlText::Unreadable)
            }
            other => built_sql(other).unwrap_or(SqlText::Unreadable),
        }
    }

    /// If `expr` starts a sqlx statement: its SQL, the values bound in the
    /// constructor itself (macros), and where it is.
    fn constructor(&self, expr: &Expr) -> Option<(SqlText, Vec<Expr>, Span)> {
        match expr {
            Expr::Call(call) => {
                let Expr::Path(path) = &*call.func else {
                    return None;
                };
                let name = last_segment(&path.path)?;
                let (_, index) = QUERY_FUNCTIONS.iter().find(|(f, _)| *f == name)?;
                let qualified = path.path.segments.len() > 1;
                if qualified && !path.path.segments.iter().any(|s| s.ident == "sqlx") {
                    return None;
                }
                // A bare `query(..)` counts only when it is sqlx's.
                if !qualified && name == "query" && !self.imports_sqlx_query {
                    return None;
                }
                let sql = call
                    .args
                    .iter()
                    .nth(*index)
                    .map(|arg| self.sql_of(arg))
                    .unwrap_or(SqlText::Unreadable);
                Some((sql, Vec::new(), call.span()))
            }
            Expr::Macro(mac) => {
                let name = last_segment(&mac.mac.path)?;
                if mac.mac.path.segments.len() > 1 && mac.mac.path.segments[0].ident != "sqlx" {
                    return None;
                }
                if let Some((_, index)) = QUERY_MACROS.iter().find(|(m, _)| *m == name) {
                    let args = macro_args(&mac.mac)?;
                    let sql = args
                        .get(*index)
                        .and_then(string_literal)
                        .map(SqlText::Literal)
                        .unwrap_or(SqlText::Unreadable);
                    let binds = args.iter().skip(index + 1).cloned().collect();
                    return Some((sql, binds, mac.span()));
                }
                if let Some((_, index)) = QUERY_FILE_MACROS.iter().find(|(m, _)| *m == name) {
                    let args = macro_args(&mac.mac)?;
                    let sql = args
                        .get(*index)
                        .and_then(string_literal)
                        .and_then(|path| fs::read_to_string(self.project_dir.join(path)).ok())
                        .map(SqlText::Literal)
                        .unwrap_or(SqlText::Unreadable);
                    let binds = args.iter().skip(index + 1).cloned().collect();
                    return Some((sql, binds, mac.span()));
                }
                None
            }
            _ => None,
        }
    }

    /// Report the SQL rules for one statement at `line`. Returns whether it
    /// is on a tenant table (or unreadable in a project that owns some).
    fn check_sql(&mut self, sql: &SqlText, binds: &[&Expr], line: usize) -> bool {
        let texts: Vec<&str> = match sql {
            SqlText::Literal(text) | SqlText::Template(text) => vec![text.as_str()],
            SqlText::Alternatives(texts) => texts.iter().map(String::as_str).collect(),
            SqlText::Unreadable => Vec::new(),
        };
        if texts.iter().any(|text| switches_fence_off(text)) {
            self.report(RULE_TENANT_FILTER_OFF, line, MSG_FILTER_OFF_SQL);
        }
        let mut tenant = false;
        for text in texts
            .iter()
            .filter(|text| self.facts.touches_tenant_table(text))
        {
            tenant = true;
            if is_insert(text) {
                let blank = match insert_tenant_value(text) {
                    TenantValue::Missing => Some(MSG_MISSING_TENANT),
                    TenantValue::Blank => Some(MSG_BLANK_TENANT),
                    TenantValue::Parameter(n) => binds
                        .get(n.wrapping_sub(1))
                        .is_some_and(|bind| is_blank(bind))
                        .then_some(MSG_BLANK_TENANT),
                    TenantValue::Unknown | TenantValue::Other => None,
                };
                if let Some(message) = blank {
                    self.report(RULE_BLANK_TENANT_WRITE, line, message);
                }
            } else if !has_tenant_predicate(text) {
                self.report(RULE_RAW_SQL, line, MSG_RAW_SQL);
            }
        }
        let partly_unread = matches!(sql, SqlText::Template(_) | SqlText::Unreadable);
        if !tenant && partly_unread && self.facts.owns_tenant_tables() {
            self.report(RULE_RAW_SQL, line, MSG_RAW_UNREADABLE);
            tenant = true;
        }
        tenant
    }

    fn check_executor(&mut self, executor: Option<&Expr>, tenant: bool, line: usize) {
        if tenant
            && executor
                .is_some_and(|e| matches!(self.classify(e), Executor::Pool | Executor::Session))
        {
            self.report(RULE_UNBOUND_ORM_ACCESS, line, MSG_UNBOUND_ACCESS);
        }
    }

    /// A chain rooted at a statement constructor, checked once (from its
    /// outermost call). `Some(tenant)` the first time, `None` after or when
    /// `expr` is not such a chain.
    fn check_chain(&mut self, expr: &Expr) -> Option<bool> {
        let (root, binds, executor) = chain(expr);
        let (sql, macro_binds, span) = self.constructor(root)?;
        if !self.handled.insert(position(span)) {
            return None;
        }
        let line = line_of(span);
        let all_binds: Vec<&Expr> = macro_binds.iter().chain(binds).collect();
        let tenant = self.check_sql(&sql, &all_binds, line);
        self.check_executor(executor, tenant, line);
        Some(tenant)
    }

    /// `executor.execute("SQL")` and `executor.fetch_all(sqlx::query(..))`:
    /// the statement is the argument, the executor the receiver.
    fn executor_form(&mut self, receiver: &Expr, arg: &Expr, line: usize) {
        let executor = self.classify(receiver);
        if executor == Executor::Unknown {
            return;
        }
        let tenant = if let Some(text) = string_literal(arg) {
            self.check_sql(&SqlText::Literal(text), &[], line)
        } else {
            match self.check_chain(strip(arg)) {
                Some(tenant) => tenant,
                None => return,
            }
        };
        if tenant && matches!(executor, Executor::Pool | Executor::Session) {
            self.report(RULE_UNBOUND_ORM_ACCESS, line, MSG_UNBOUND_ACCESS);
        }
    }

    fn check_handoff(&mut self, args: &Punctuated<Expr, Token![,]>, callee: &str) {
        if SESSION_SINKS.contains(&callee) || EXEC_METHODS.contains(&callee) {
            return;
        }
        for arg in args {
            if self.classify(arg) == Executor::Session {
                self.report(RULE_UNBOUND_ORM_HANDOFF, line_of(arg.span()), MSG_HANDOFF);
            }
        }
    }

    fn enter_fn(&mut self, sig: &syn::Signature) {
        let generic_types: HashSet<String> = sig
            .generics
            .params
            .iter()
            .filter_map(|param| match param {
                syn::GenericParam::Type(ty) => Some(ty.ident.to_string()),
                _ => None,
            })
            .collect();
        let mut scope = FnScope::default();
        for input in &sig.inputs {
            let FnArg::Typed(typed) = input else {
                continue;
            };
            let Some(name) = pat_ident(&typed.pat) else {
                continue;
            };
            let generic = matches!(&*typed.ty, Type::Path(p) if p.path.get_ident().is_some_and(|i| generic_types.contains(&i.to_string())));
            if is_pool_type(&typed.ty) {
                scope.pools.insert(name);
            } else if generic || is_received_executor(&typed.ty) {
                scope.received.insert(name);
            }
        }
        self.scopes.push(scope);
    }

    fn record_local(&mut self, name: String, expr: &Expr) {
        if calls_begin_tenant_transaction(expr) {
            self.scope().bound.insert(name);
            return;
        }
        match self.classify(expr) {
            Executor::Pool => {
                self.scope().pools.insert(name.clone());
            }
            Executor::Session => {
                self.scope().sessions.insert(name.clone());
            }
            _ => {}
        }
        let opens_pool = match strip(expr) {
            Expr::Call(call) => matches!(&*call.func, Expr::Path(path)
                if last_segment(&path.path).is_some_and(|f| POOL_CONSTRUCTORS.contains(&f.as_str()))),
            // `PgPoolOptions::new().connect(&url)`.
            Expr::MethodCall(call) => POOL_CONSTRUCTORS.contains(&call.method.to_string().as_str()),
            _ => false,
        };
        if opens_pool {
            self.scope().pools.insert(name.clone());
        }
        if let Some(text) = string_literal(expr) {
            self.scope()
                .strings
                .insert(name.clone(), SqlText::Literal(text));
        } else if let Some(sql) = built_sql(expr) {
            self.scope().strings.insert(name.clone(), sql);
        }
        // A statement built here and run later.
        let (root, _, executor) = chain(expr);
        if executor.is_none() && self.constructor(root).is_some() {
            if let Some(tenant) = self.check_chain(expr) {
                self.scope().queries.insert(name, tenant);
            }
        }
    }
}

impl<'ast> Visit<'ast> for FileVisitor<'_> {
    fn visit_item_mod(&mut self, module: &'ast syn::ItemMod) {
        if !has_cfg_test(&module.attrs) {
            visit::visit_item_mod(self, module);
        }
    }

    fn visit_item_fn(&mut self, item: &'ast ItemFn) {
        if has_cfg_test(&item.attrs) {
            return;
        }
        self.enter_fn(&item.sig);
        visit::visit_item_fn(self, item);
        self.scopes.pop();
    }

    fn visit_impl_item_fn(&mut self, item: &'ast ImplItemFn) {
        if has_cfg_test(&item.attrs) {
            return;
        }
        self.enter_fn(&item.sig);
        visit::visit_impl_item_fn(self, item);
        self.scopes.pop();
    }

    fn visit_stmt(&mut self, stmt: &'ast Stmt) {
        self.statement_lines.push(line_of(stmt.span()));
        visit::visit_stmt(self, stmt);
        self.statement_lines.pop();
    }

    fn visit_local(&mut self, local: &'ast syn::Local) {
        if let (Some(name), Some(init)) = (pat_ident(&local.pat), &local.init) {
            self.record_local(name, &init.expr);
        }
        visit::visit_local(self, local);
    }

    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        let method = call.method.to_string();
        let expr = Expr::MethodCall(call.clone());
        let (root, _, _) = chain(&expr);
        if self.constructor(root).is_some() {
            self.check_chain(&expr);
        } else if EXEC_METHODS.contains(&method.as_str()) {
            let line = line_of(call.method.span());
            let (root, _, _) = chain(&call.receiver);
            let built_earlier = match root {
                Expr::Path(path) if path.path.segments.len() == 1 => {
                    let name = path.path.segments[0].ident.to_string();
                    self.scopes
                        .iter()
                        .rev()
                        .find_map(|s| s.queries.get(&name))
                        .copied()
                }
                _ => None,
            };
            match (built_earlier, call.args.first()) {
                // `query.fetch_all(&pool)` for a statement built earlier.
                (Some(tenant), executor) => self.check_executor(executor, tenant, line),
                // `executor.execute("SQL")` / `tx.fetch_all(sqlx::query(..))`.
                (None, Some(arg)) => self.executor_form(&call.receiver, arg, line),
                (None, None) => {}
            }
        }
        self.check_handoff(&call.args, &method);
        visit::visit_expr_method_call(self, call);
    }

    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
        self.check_chain(&Expr::Call(call.clone()));
        let callee = match &*call.func {
            Expr::Path(path) => last_segment(&path.path).unwrap_or_default(),
            _ => String::new(),
        };
        self.check_handoff(&call.args, &callee);
        visit::visit_expr_call(self, call);
    }

    fn visit_expr_macro(&mut self, mac: &'ast syn::ExprMacro) {
        self.check_chain(&Expr::Macro(mac.clone()));
        visit::visit_expr_macro(self, mac);
    }

    fn visit_expr_struct(&mut self, item: &'ast syn::ExprStruct) {
        for field in &item.fields {
            if let syn::Member::Named(name) = &field.member {
                if name == TENANT_COLUMN && is_blank(&field.expr) {
                    self.report(
                        RULE_BLANK_TENANT_WRITE,
                        line_of(field.span()),
                        MSG_BLANK_TENANT,
                    );
                }
            }
        }
        visit::visit_expr_struct(self, item);
    }
}

/// Every `.sql` file under a project, outside build output and hidden
/// directories, sorted by path (so migrations read in order).
fn sql_files(project_path: &Path) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for entry in walkdir::WalkDir::new(project_path)
        .follow_links(false)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(|entry| {
            let name = entry.file_name().to_string_lossy();
            entry.depth() == 0
                || !(name.starts_with('.') || matches!(name.as_ref(), "target" | "node_modules"))
        })
        .flatten()
    {
        let path = entry.path();
        if entry.file_type().is_file() && path.extension().is_some_and(|e| e == "sql") {
            if let Ok(text) = fs::read_to_string(path) {
                let rel = path
                    .strip_prefix(project_path)
                    .unwrap_or(path)
                    .to_string_lossy()
                    .replace('\\', "/");
                out.push((rel, text));
            }
        }
    }
    out
}

/// What scanning one Rust project found.
#[derive(Debug, Default)]
pub(crate) struct RustScan {
    pub(crate) files_scanned: usize,
    pub(crate) findings: Vec<TenancyFinding>,
    pub(crate) exemptions: Vec<TenancyExemption>,
}

/// Scan `(relative path, text)` Rust and SQL files of one project. Paths in
/// the report are `display_prefix/relative path`.
fn scan_files(
    project_path: &Path,
    display_prefix: &str,
    rust: Vec<(String, String)>,
    sql: &[(String, String)],
) -> RustScan {
    let display = |rel: &str| {
        if display_prefix.is_empty() {
            rel.to_string()
        } else {
            format!("{display_prefix}/{rel}")
        }
    };
    let mut scan = RustScan {
        files_scanned: rust.len() + sql.len(),
        ..RustScan::default()
    };
    let texts: HashMap<String, String> = rust.iter().cloned().collect();
    let sources = parse_sources(rust);

    let prepasses: Vec<Prepass> = sources
        .files
        .iter()
        .map(|file| {
            let mut prepass = Prepass::default();
            prepass.visit_file(&file.ast);
            prepass
        })
        .collect();
    let rls_from_code: BTreeSet<String> = prepasses
        .iter()
        .flat_map(|p| p.rls_tables.iter().cloned())
        .collect();
    // Pool fields are declared in one file and used in another.
    let pool_fields: HashSet<String> = prepasses
        .iter()
        .flat_map(|p| p.pool_fields.iter().cloned())
        .collect();

    let (tenant_tables, sql_sites) = scan_sql_files(sql, &rls_from_code);
    let facts = RustProjectFacts { tenant_tables };

    let mut by_file: BTreeMap<String, Vec<Site>> = BTreeMap::new();
    for (file, site) in sql_sites {
        by_file.entry(file).or_default().push(site);
    }
    for (file, sites) in by_file {
        let text = sql
            .iter()
            .find(|(rel, _)| *rel == file)
            .map(|(_, text)| text.as_str())
            .unwrap_or_default();
        let (findings, exemptions) = resolve(&display(&file), text, sites);
        scan.findings.extend(findings);
        scan.exemptions.extend(exemptions);
    }

    for (file, prepass) in sources.files.iter().zip(prepasses) {
        let mut visitor = FileVisitor {
            facts: &facts,
            project_dir: project_path,
            constants: prepass.constants,
            pool_fields: &pool_fields,
            imports_sqlx_query: prepass.imports_sqlx_query,
            scopes: Vec::new(),
            statement_lines: Vec::new(),
            handled: HashSet::new(),
            sites: Vec::new(),
        };
        visitor.visit_file(&file.ast);
        let text = texts.get(&file.rel).map(String::as_str).unwrap_or_default();
        let (findings, exemptions) = resolve(&display(&file.rel), text, visitor.sites);
        scan.findings.extend(findings);
        scan.exemptions.extend(exemptions);
    }
    scan
}

/// Scan one Rust project directory: its `.sql` files and its production Rust
/// (tests, benches, examples, `#[cfg(test)]` code and build output excluded).
pub(crate) fn scan_rust_project(project_path: &Path, display_prefix: &str) -> RustScan {
    let rust: Vec<(String, String)> = rust_production_files(project_path)
        .into_iter()
        .filter_map(|(rel, path)| fs::read_to_string(path).ok().map(|text| (rel, text)))
        .collect();
    let sql = sql_files(project_path);
    scan_files(project_path, display_prefix, rust, &sql)
}

/// Whether a project directory is a Rust crate.
pub(crate) fn is_rust_project(project_path: &Path) -> bool {
    project_path.join("Cargo.toml").is_file()
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;

    use super::*;
    use crate::compliance::tenancy::{
        RuleSeverity, TenancySeverities, audit_tenancy, blocks, downgrade_errors,
    };

    /// The migration `init service --language rust -d postgresql` writes.
    const MIGRATION: &str =
        include_str!("../templates/rust/project/postgres-service/0001_records.sql");
    /// The repository it writes: every query bound, so nothing to report.
    const REPOSITORY: &str =
        include_str!("../templates/rust/project/postgres-service/repository.rs");

    const HEADER: &str = "use forklaunch_core::persistence::{TenantContext, begin_tenant_transaction};\nuse sqlx::PgPool;\npub struct Repo { pool: PgPool, context: TenantContext }\nimpl Repo {\n";

    fn scan_with(rust: &[(&str, &str)], sql: &[(&str, &str)]) -> RustScan {
        let owned = |files: &[(&str, &str)]| -> Vec<(String, String)> {
            files
                .iter()
                .map(|(rel, text)| (rel.to_string(), text.to_string()))
                .collect()
        };
        scan_files(Path::new("."), "orders", owned(rust), &owned(sql))
    }

    /// Findings for one method body added to a repository over `records`.
    fn findings(body: &str) -> Vec<(usize, &'static str)> {
        let source = format!("{HEADER}{body}\n}}\n");
        let scan = scan_with(
            &[("persistence/repository.rs", &source)],
            &[("migrations/0001_records.sql", MIGRATION)],
        );
        scan.findings.iter().map(|f| (f.line, f.rule)).collect()
    }

    /// Line numbers of a body: HEADER takes four lines.
    const FIRST: usize = 5;

    #[test]
    fn the_generated_postgres_service_is_clean() {
        let scan = scan_with(
            &[("persistence/repository.rs", REPOSITORY)],
            &[("migrations/0001_records.sql", MIGRATION)],
        );
        assert!(scan.findings.is_empty(), "{:#?}", scan.findings);
        assert_eq!(scan.files_scanned, 2);
    }

    #[test]
    fn tenant_tables_come_from_migrations() {
        let (tables, sites) = scan_sql_files(
            &[
                ("0001.sql".into(), MIGRATION.into()),
                (
                    "0002.sql".into(),
                    "CREATE TABLE countries (code text PRIMARY KEY);\nCREATE TABLE IF NOT EXISTS fl_app.\"Notes\" (\"tenant_id\" text NOT NULL, id uuid);\nALTER TABLE fl_app.notes ENABLE ROW LEVEL SECURITY;\nALTER TABLE fl_app.notes FORCE ROW LEVEL SECURITY;\nCREATE POLICY forklaunch_tenant_policy ON fl_app.notes USING (tenant_id = current_setting('forklaunch.tenant_id', true));\n".into(),
                ),
            ],
            &BTreeSet::new(),
        );
        assert_eq!(
            tables.into_iter().collect::<Vec<_>>(),
            vec!["fl_app.notes".to_string(), "records".to_string()]
        );
        assert!(sites.is_empty(), "{sites:?}");
    }

    // unbound-orm-access ---------------------------------------------------

    #[test]
    fn unbound_orm_access_flags_queries_on_the_pool_or_a_session_from_it() {
        let body = r#"
    pub async fn on_pool(&self) {
        sqlx::query("SELECT id FROM records WHERE tenant_id=$1").bind(self.context.id()).fetch_all(&self.pool).await.unwrap();
    }
    pub async fn on_begin(&self) {
        let mut tx = self.pool.begin().await.unwrap();
        sqlx::query("DELETE FROM records WHERE tenant_id=$1").bind(self.context.id()).execute(&mut *tx).await.unwrap();
    }
    pub async fn on_param(pool: &PgPool, tenant: &str) {
        let rows = sqlx::query_as::<_, (i64,)>(
            "SELECT count(*) FROM records WHERE tenant_id = $1",
        )
        .bind(tenant)
        .fetch_one(pool)
        .await;
    }
    pub async fn executor_form(&self) {
        self.pool.execute(sqlx::query("UPDATE records SET id=id WHERE tenant_id=$1").bind(self.context.id())).await.unwrap();
    }
    pub async fn macro_on_pool(&self) {
        sqlx::query!("SELECT id FROM records WHERE tenant_id = $1", self.context.id()).fetch_one(&self.pool).await.unwrap();
    }
    pub async fn built_then_run(&self) {
        let query = sqlx::query("SELECT id FROM records WHERE tenant_id=$1").bind(self.context.id());
        query.fetch_all(&self.pool).await.unwrap();
    }"#;
        let unbound: Vec<usize> = findings(body)
            .into_iter()
            .filter(|(_, rule)| *rule == RULE_UNBOUND_ORM_ACCESS)
            .map(|(line, _)| line - FIRST)
            .collect();
        assert_eq!(unbound, vec![2, 6, 9, 17, 20, 24]);
    }

    #[test]
    fn unbound_orm_access_passes_bound_received_and_non_tenant_queries() {
        let body = r#"
    pub async fn bound(&self) {
        let mut transaction = begin_tenant_transaction(&self.pool, &self.context).await.map_err(|_| ()).unwrap();
        sqlx::query("SELECT id FROM records WHERE tenant_id=$1").bind(self.context.id()).fetch_all(&mut *transaction).await.unwrap();
        transaction.commit().await.unwrap();
    }
    pub async fn received(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>, tenant: &str) {
        sqlx::query("SELECT id FROM records WHERE tenant_id=$1").bind(tenant).fetch_all(&mut **tx).await.unwrap();
    }
    pub async fn generic<'e, E: sqlx::PgExecutor<'e>>(executor: E, tenant: &str) {
        sqlx::query("SELECT id FROM records WHERE tenant_id=$1").bind(tenant).fetch_all(executor).await.unwrap();
    }
    pub async fn not_a_tenant_table(&self) {
        sqlx::query_scalar::<_, bool>("SELECT has_table_privilege(current_user,'records','SELECT')").fetch_one(&self.pool).await.unwrap();
        sqlx::query("SELECT code FROM countries").fetch_all(&self.pool).await.unwrap();
    }"#;
        assert_eq!(findings(body), vec![]);
    }

    // unbound-orm-handoff --------------------------------------------------

    #[test]
    fn unbound_orm_handoff_flags_a_session_passed_on() {
        let body = r#"
    pub async fn hands_on(&self, outbox: &Outbox) {
        let mut tx = self.pool.begin().await.unwrap();
        outbox.enqueue(&mut tx, 1).await;
        let mut connection = self.pool.acquire().await.unwrap();
        write_audit(&mut *connection).await;
        tx.commit().await.unwrap();
    }
    pub async fn passes_the_pool_and_bound_tx(&self, outbox: &Outbox) {
        let repository = Other::new(self.pool.clone());
        let mut tx = begin_tenant_transaction(&self.pool, &self.context).await.unwrap();
        outbox.enqueue(&mut tx, 1).await;
        drop(tx);
    }"#;
        let handoffs: Vec<usize> = findings(body)
            .into_iter()
            .filter(|(_, rule)| *rule == RULE_UNBOUND_ORM_HANDOFF)
            .map(|(line, _)| line - FIRST)
            .collect();
        assert_eq!(handoffs, vec![3, 5]);
    }

    // tenant-filter-off ----------------------------------------------------

    #[test]
    fn tenant_filter_off_flags_sql_that_switches_the_fence_off() {
        let body = r#"
    pub async fn off(&self, tx: &mut sqlx::PgConnection) {
        sqlx::query("SET LOCAL row_security = off").execute(&mut *tx).await.unwrap();
        sqlx::query("SELECT set_config('forklaunch.tenant_id', $1, true)").bind("other").execute(&mut *tx).await.unwrap();
        sqlx::raw_sql("RESET forklaunch.tenant_id").execute(&mut *tx).await.unwrap();
        tx.execute("ALTER TABLE records DISABLE ROW LEVEL SECURITY").await.unwrap();
    }
    pub async fn on(&self, tx: &mut sqlx::PgConnection) {
        sqlx::query("SELECT current_setting('forklaunch.tenant_id', true)").fetch_one(&mut *tx).await.unwrap();
    }"#;
        let off: Vec<usize> = findings(body)
            .into_iter()
            .filter(|(_, rule)| *rule == RULE_TENANT_FILTER_OFF)
            .map(|(line, _)| line - FIRST)
            .collect();
        assert_eq!(off, vec![2, 3, 4, 5]);
    }

    #[test]
    fn tenant_filter_off_flags_migrations_that_leave_a_tenant_table_unfenced() {
        let sql = |extra: &str| {
            let (_, sites) = scan_sql_files(
                &[
                    ("0001.sql".into(), MIGRATION.into()),
                    ("0002.sql".into(), extra.into()),
                ],
                &BTreeSet::new(),
            );
            sites
                .into_iter()
                .map(|(file, site)| (file, site.line, site.message))
                .collect::<Vec<_>>()
        };
        // No RLS on a new tenant table.
        assert_eq!(
            sql("-- notes\nCREATE TABLE notes (\n  tenant_id text NOT NULL,\n  id uuid\n);\n"),
            vec![("0002.sql".to_string(), 2, MSG_RLS_MISSING)]
        );
        // Enabled but not forced: the table owner skips it.
        assert_eq!(
            sql("CREATE TABLE notes (tenant_id text, id uuid);\nALTER TABLE notes ENABLE ROW LEVEL SECURITY;\nCREATE POLICY p ON notes USING (tenant_id = current_setting('forklaunch.tenant_id', true));\n").len(),
            1
        );
        // Switched off later, and the policy dropped.
        assert_eq!(
            sql("ALTER TABLE records NO FORCE ROW LEVEL SECURITY;\n"),
            vec![("0002.sql".to_string(), 1, MSG_RLS_REMOVED)]
        );
        // Dropping the tenant policy behind an open one opens the table;
        // dropping it alone leaves a forced table that denies every row.
        assert_eq!(
            sql(
                "CREATE POLICY open ON records USING (true);\nDROP POLICY forklaunch_tenant_policy ON records;\n"
            ),
            vec![("0002.sql".to_string(), 2, MSG_RLS_REMOVED)]
        );
        assert!(sql("DROP POLICY forklaunch_tenant_policy ON records;\n").is_empty());
        assert_eq!(
            sql("ALTER ROLE app BYPASSRLS;\n"),
            vec![("0002.sql".to_string(), 1, MSG_BYPASSRLS)]
        );
        // Replacing the policy, NOBYPASSRLS, and tables without tenant_id are fine.
        assert!(sql("DROP POLICY forklaunch_tenant_policy ON records;\nCREATE POLICY forklaunch_tenant_policy ON records USING (tenant_id = current_setting('forklaunch.tenant_id', true));\nALTER ROLE app NOBYPASSRLS;\nCREATE TABLE countries (code text);\n").is_empty());
        // Enabled and forced with no policy denies every row: fenced. A
        // policy that ignores the tenant is not.
        assert!(sql("CREATE TABLE guards (tenant_id text);\nALTER TABLE guards ENABLE ROW LEVEL SECURITY;\nALTER TABLE guards FORCE ROW LEVEL SECURITY;\n").is_empty());
        assert_eq!(
            sql("CREATE TABLE guards (tenant_id text);\nALTER TABLE guards ENABLE ROW LEVEL SECURITY;\nALTER TABLE guards FORCE ROW LEVEL SECURITY;\nCREATE POLICY everyone ON guards USING (true);\n").len(),
            1
        );
        // The framework helper run from Rust fences the table too.
        let (_, sites) = scan_sql_files(
            &[(
                "0001.sql".into(),
                "CREATE TABLE notes (tenant_id text, id uuid);".into(),
            )],
            &BTreeSet::from(["notes".to_string()]),
        );
        assert!(sites.is_empty());
    }

    // raw-sql --------------------------------------------------------------

    #[test]
    fn raw_sql_flags_tenant_statements_without_a_tenant_predicate() {
        let body = r#"
    pub async fn statements(&self, tx: &mut sqlx::PgConnection, id: uuid::Uuid, table: &str) {
        sqlx::query("SELECT id FROM records WHERE id=$1").bind(id).fetch_all(&mut *tx).await.unwrap();
        sqlx::query("UPDATE records SET name_ciphertext=$1 WHERE id=$2").bind("x").bind(id).execute(&mut *tx).await.unwrap();
        sqlx::query("DELETE FROM records WHERE tenant_id <> $1").bind("x").execute(&mut *tx).await.unwrap();
        sqlx::query(&format!("SELECT id FROM {table} WHERE tenant_id=$1")).bind("x").execute(&mut *tx).await.unwrap();
        let sql = self.sql();
        sqlx::query(&sql).execute(&mut *tx).await.unwrap();
    }
    pub async fn predicates(&self, tx: &mut sqlx::PgConnection, id: uuid::Uuid) {
        sqlx::query("SELECT r.id FROM records r WHERE r.tenant_id = $1 AND r.id = $2").bind("x").bind(id).fetch_all(&mut *tx).await.unwrap();
        sqlx::query("SELECT id FROM records WHERE $1 = tenant_id").bind("x").fetch_all(&mut *tx).await.unwrap();
        sqlx::query("SELECT id FROM records WHERE tenant_id = ANY($1)").bind(vec!["x"]).fetch_all(&mut *tx).await.unwrap();
        sqlx::query(BY_ID).bind("x").fetch_all(&mut *tx).await.unwrap();
        sqlx::query(&format!("SELECT id FROM records WHERE tenant_id=$1 LIMIT {}", 5)).bind("x").fetch_all(&mut *tx).await.unwrap();
        sqlx::query("SELECT code FROM countries WHERE code=$1").bind("x").fetch_all(&mut *tx).await.unwrap();
    }"#;
        let source =
            format!("const BY_ID: &str = \"SELECT id FROM records WHERE tenant_id=$1\";\n{body}");
        let raw: Vec<usize> = findings(&source)
            .into_iter()
            .filter(|(_, rule)| *rule == RULE_RAW_SQL)
            .map(|(line, _)| line - FIRST - 1)
            .collect();
        assert_eq!(raw, vec![2, 3, 4, 5, 7]);
    }

    #[test]
    fn raw_sql_reads_statements_bound_to_locals_and_sqlx_wrappers() {
        let body = r#"
    pub async fn shapes(&self, tx: &mut sqlx::PgConnection, lock: bool) {
        let query = if lock { "SELECT id FROM records WHERE tenant_id=$1 FOR UPDATE" } else { "SELECT id FROM records WHERE tenant_id=$1" };
        sqlx::query(query).bind("x").fetch_all(&mut *tx).await.unwrap();
        let query = format!("SELECT id FROM records WHERE tenant_id=$1{}", if lock { " FOR UPDATE" } else { "" });
        sqlx::query_as::<_, (i64,)>(sqlx::AssertSqlSafe(query)).bind("x").fetch_all(&mut *tx).await.unwrap();
        let query = match lock { true => "SELECT id FROM records", false => "SELECT id FROM records WHERE tenant_id=$1" };
        sqlx::query(query).fetch_all(&mut *tx).await.unwrap();
    }"#;
        assert_eq!(findings(body), vec![(FIRST + 7, RULE_RAW_SQL)]);
    }

    #[test]
    fn migrations_handed_a_transaction_are_not_a_handoff() {
        let body = r#"
    pub async fn migrate(pool: &PgPool) {
        let mut tx = pool.begin().await.unwrap();
        sqlx::migrate!("./migrations").run_direct(None, &mut *tx, false).await.unwrap();
        tx.commit().await.unwrap();
    }"#;
        assert_eq!(findings(body), vec![]);
    }

    #[test]
    fn unreadable_sql_is_fine_where_there_are_no_tenant_tables() {
        let source = format!(
            "{HEADER}    pub async fn any(&self, sql: &str) {{ sqlx::query(sql).execute(&self.pool).await.unwrap(); }}\n}}\n"
        );
        let scan = scan_with(&[("persistence/repository.rs", &source)], &[]);
        assert!(scan.findings.is_empty());
    }

    // blank-tenant-write ---------------------------------------------------

    #[test]
    fn blank_tenant_write_flags_inserts_and_rows_with_no_tenant() {
        let body = r#"
    pub async fn writes(&self, tx: &mut sqlx::PgConnection, id: uuid::Uuid) {
        sqlx::query("INSERT INTO records (id,name_ciphertext) VALUES ($1,$2)").bind(id).bind("x").execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO records (tenant_id,id,name_ciphertext) VALUES ('',$1,$2)").bind(id).bind("x").execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO records (id,tenant_id,name_ciphertext) VALUES ($1,$2,$3)").bind(id).bind("").bind("x").execute(&mut *tx).await.unwrap();
        sqlx::query!("INSERT INTO records (tenant_id,id) VALUES ($1,$2)", String::new(), id).execute(&mut *tx).await.unwrap();
        let row = StoredRecord { id, tenant_id: String::new(), name_ciphertext: field };
    }
    pub async fn fine(&self, tx: &mut sqlx::PgConnection, id: uuid::Uuid) {
        sqlx::query("INSERT INTO records (tenant_id,id,name_ciphertext) VALUES ($1,$2,$3) ON CONFLICT (tenant_id,id) DO UPDATE SET name_ciphertext=excluded.name_ciphertext").bind(self.context.id()).bind(id).bind("x").execute(&mut *tx).await.unwrap();
        let row = StoredRecord { id, tenant_id: self.context.id().to_owned(), name_ciphertext: field };
        sqlx::query("INSERT INTO countries (code) VALUES ($1)").bind("").execute(&mut *tx).await.unwrap();
    }"#;
        let blank: Vec<usize> = findings(body)
            .into_iter()
            .filter(|(_, rule)| *rule == RULE_BLANK_TENANT_WRITE)
            .map(|(line, _)| line - FIRST)
            .collect();
        assert_eq!(blank, vec![2, 3, 4, 5, 6]);
    }

    // allow comments, tests, config ----------------------------------------

    #[test]
    fn allow_comments_exempt_a_line_or_a_statement_with_their_reason() {
        let body = r#"
    pub async fn admin(&self) {
        // forklaunch-tenancy: allow platform-wide row count for the admin dashboard
        sqlx::query("SELECT count(*) FROM records").fetch_one(&self.pool).await.unwrap();
        // forklaunch-tenancy: allow nightly retention sweep across tenants
        let rows: Vec<(i64,)> =
            sqlx::query_as("SELECT 1 FROM records")
                .fetch_all(&self.pool)
                .await
                .unwrap();
    }"#;
        let source = format!("{HEADER}{body}\n}}\n");
        let scan = scan_with(
            &[("persistence/repository.rs", &source)],
            &[("migrations/0001_records.sql", MIGRATION)],
        );
        assert!(scan.findings.is_empty(), "{:#?}", scan.findings);
        let reasons: BTreeSet<(&str, String)> = scan
            .exemptions
            .iter()
            .map(|e| (e.rule, e.reason.clone()))
            .collect();
        assert!(reasons.contains(&(
            RULE_UNBOUND_ORM_ACCESS,
            "platform-wide row count for the admin dashboard".to_string()
        )));
        assert!(reasons.contains(&(
            RULE_RAW_SQL,
            "nightly retention sweep across tenants".to_string()
        )));
        assert!(
            scan.exemptions
                .iter()
                .all(|e| e.file == "orders/persistence/repository.rs")
        );

        let (_, sites) = scan_sql_files(&[("0002.sql".into(), "-- forklaunch-tenancy: allow shared lookup copied per tenant\nCREATE TABLE notes (tenant_id text);\n".into())], &BTreeSet::new());
        let (findings, exemptions) = resolve(
            "orders/migrations/0002.sql",
            "-- forklaunch-tenancy: allow shared lookup copied per tenant\nCREATE TABLE notes (tenant_id text);\n",
            sites.into_iter().map(|(_, site)| site).collect(),
        );
        assert!(findings.is_empty());
        assert_eq!(exemptions[0].reason, "shared lookup copied per tenant");
    }

    #[test]
    fn test_code_is_not_scanned() {
        let source = format!(
            "{HEADER}}}\n#[cfg(test)]\nmod tests {{\n    async fn t(pool: &PgPool) {{ sqlx::query(\"SELECT id FROM records\").fetch_all(pool).await.unwrap(); }}\n}}\n#[tokio::test]\nasync fn u(pool: PgPool) {{ sqlx::query(\"SELECT id FROM records\").fetch_all(&pool).await.unwrap(); }}\n"
        );
        let scan = scan_with(
            &[("persistence/repository.rs", &source)],
            &[("migrations/0001_records.sql", MIGRATION)],
        );
        assert!(scan.findings.is_empty(), "{:#?}", scan.findings);
    }

    #[test]
    fn findings_report_file_line_rule_and_snippet() {
        let source = format!(
            "{HEADER}    pub async fn all(&self) {{\n        sqlx::query(\"SELECT id FROM records\").fetch_all(&self.pool).await.unwrap();\n    }}\n}}\n"
        );
        let scan = scan_with(
            &[("persistence/repository.rs", &source)],
            &[("migrations/0001_records.sql", MIGRATION)],
        );
        let finding = scan
            .findings
            .iter()
            .find(|f| f.rule == RULE_UNBOUND_ORM_ACCESS)
            .unwrap();
        assert_eq!(finding.file, "orders/persistence/repository.rs");
        assert_eq!(finding.line, 6);
        assert!(
            finding
                .snippet
                .starts_with("sqlx::query(\"SELECT id FROM records\")")
        );
        assert_eq!(finding.severity, TenancySeverity::Error);
    }

    /// The whole command path: a Rust crate under the modules directory is
    /// scanned, and `[compliance.tenancy]` sets each rule's severity.
    #[test]
    fn audit_tenancy_scans_rust_crates_with_manifest_severities() {
        let root = tempfile::tempdir().unwrap();
        let crate_dir = root.path().join("src/orders");
        for (path, content) in [
            ("Cargo.toml", "[package]\nname = \"orders\"\n"),
            ("migrations/0001_records.sql", MIGRATION),
            (
                "persistence/reports.rs",
                "use sqlx::PgPool;\npub async fn every_tenant(pool: &PgPool) {\n    sqlx::query(\"SELECT id FROM records\").fetch_all(pool).await.unwrap();\n}\n",
            ),
            (
                "target/debug/build/out.rs",
                "fn x(pool: &PgPool) { sqlx::query(\"SELECT id FROM records\").fetch_all(pool); }",
            ),
        ] {
            let path = crate_dir.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content).unwrap();
        }
        let modules = root.path().join("src");
        let report = audit_tenancy(&modules, &TenancySeverities::all(RuleSeverity::Error)).unwrap();
        let rules: Vec<(&str, usize, &str)> = report
            .findings
            .iter()
            .map(|f| (f.file.as_str(), f.line, f.rule))
            .collect();
        assert_eq!(
            rules,
            vec![
                ("orders/persistence/reports.rs", 3, RULE_RAW_SQL),
                ("orders/persistence/reports.rs", 3, RULE_UNBOUND_ORM_ACCESS),
            ]
        );
        assert_eq!(report.rust_files_scanned, 2);
        assert!(
            report
                .findings
                .iter()
                .all(|f| f.severity == TenancySeverity::Error)
        );

        let warn = audit_tenancy(&modules, &TenancySeverities::all(RuleSeverity::Warn)).unwrap();
        assert!(
            warn.findings
                .iter()
                .all(|f| f.severity == TenancySeverity::Warning)
        );
        let off = audit_tenancy(&modules, &TenancySeverities::all(RuleSeverity::Off)).unwrap();
        assert!(off.findings.is_empty());

        // block = false turns errors into warnings, as for TypeScript.
        let manifest: crate::core::manifest::ComplianceManifestConfig =
            toml::from_str("[tenancy]\nblock = false\n").unwrap();
        assert!(!blocks(Some(&manifest)));
        let mut findings = report.findings.clone();
        downgrade_errors(&mut findings);
        assert!(
            findings
                .iter()
                .all(|f| f.severity == TenancySeverity::Warning)
        );
    }

    #[test]
    fn new_rust_applications_get_the_tenancy_section() {
        let manifest =
            crate::init::rust_project::application_manifest("app", "App", "", "MIT", "rust", &[]);
        let parsed: toml::Value = toml::from_str(&manifest).unwrap();
        let tenancy = &parsed["compliance"]["tenancy"];
        assert_eq!(tenancy["block"].as_bool(), Some(true));
        for rule in [
            "unbound-orm-access",
            "unbound-orm-handoff",
            "tenant-filter-off",
            "raw-sql",
            "blank-tenant-write",
        ] {
            assert_eq!(tenancy[rule].as_str(), Some("error"), "{rule}");
        }
        let config = crate::core::manifest::ComplianceManifestConfig::deserialize(
            parsed["compliance"].clone(),
        )
        .unwrap();
        assert_eq!(
            TenancySeverities::from_manifest(Some(&config)).unwrap(),
            TenancySeverities::all(RuleSeverity::Error)
        );
    }
}
