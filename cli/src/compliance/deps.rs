//! Known-vulnerable and malicious dependencies, read from the app's lockfiles.
//!
//! Every package version pinned by a lockfile (npm, pnpm, yarn, bun; pip
//! requirements pins, poetry, uv, Pipfile; crates.io Cargo packages) is looked up in OSV, the database
//! behind `osv-scanner` that merges the GitHub advisories, the PyPA advisories
//! and the OpenSSF malicious-packages feed. A version is either listed as
//! affected or it is not, so the check is exact for what the database knows.
//!
//! Lookups go to `api.osv.dev` and are cached under `~/.forklaunch/cache/osv`
//! for a day. When the lookup cannot complete (offline, OSV unreachable,
//! `FORKLAUNCH_NO_ADVISORY_LOOKUP=1`, or the offline card with nothing cached)
//! the scan says so with `dependency-scan-incomplete` rather than reporting a
//! clean result it never checked.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::checks::{LocalFinding, Severity};

mod cargo;

const OSV_API: &str = "https://api.osv.dev/v1";
/// OSV accepts up to 1,000 queries per batch.
const BATCH: usize = 1000;
const CACHE_TTL: Duration = Duration::from_secs(24 * 60 * 60);
const SKIP_DIRS: &[&str] = &[
    "node_modules",
    "target",
    ".forklaunch",
    ".git",
    "dist",
    "build",
    ".next",
    ".turbo",
    "coverage",
    ".venv",
    "venv",
    "__pycache__",
];

/// How the scan may reach the advisory database.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Lookup {
    /// Ask OSV for anything not cached in the last day.
    Network,
    /// Use only what is cached (the offline card promises no network).
    CacheOnly,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Package {
    pub(crate) ecosystem: &'static str,
    pub(crate) name: String,
    pub(crate) version: String,
    /// Lockfile it was read from, relative to the app root.
    pub(crate) file: String,
}

/// One lockfile's packages, and whether a lockfile exists at all.
pub(crate) struct Inventory {
    pub(crate) packages: Vec<Package>,
    pub(crate) lockfiles: Vec<String>,
    /// An ecosystem manifest at the app root with no matching lockfile beside it.
    pub(crate) unpinned_manifest: Option<String>,
    /// Lockfiles found but not readable or parseable: their versions were never checked.
    pub(crate) unreadable: Vec<String>,
    /// Packages whose registry or Git source cannot be queried by registry name/version.
    pub(crate) unsupported: Vec<String>,
}

fn walk(root: &Path, names: &[&str]) -> Vec<PathBuf> {
    walkdir::WalkDir::new(root)
        .max_depth(6)
        .into_iter()
        .filter_entry(|e| {
            !(e.file_type().is_dir()
                && SKIP_DIRS.contains(&e.file_name().to_string_lossy().as_ref()))
        })
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.file_type().is_file()
                && names.iter().any(|n| {
                    let f = e.file_name().to_string_lossy();
                    if let Some(prefix) = n.strip_suffix('*') {
                        f.starts_with(prefix) && f.ends_with(".txt")
                    } else {
                        f == *n
                    }
                })
        })
        .map(|e| e.into_path())
        .collect()
}

fn rel(root: &Path, p: &Path) -> String {
    p.strip_prefix(root)
        .unwrap_or(p)
        .to_string_lossy()
        .replace('\\', "/")
}

fn is_version(v: &str) -> bool {
    v.chars().next().is_some_and(|c| c.is_ascii_digit())
}

fn pypi_name(n: &str) -> String {
    let mut out = String::new();
    let mut sep = false;
    for c in n.to_lowercase().chars() {
        if c == '-' || c == '_' || c == '.' {
            sep = true;
        } else {
            if sep && !out.is_empty() {
                out.push('-');
            }
            sep = false;
            out.push(c);
        }
    }
    out
}

/// A pnpm lockfile package key → (name, version).
/// v6+: `name@1.2.3`, `'@scope/name@1.2.3(peer@x)'`, `/name@1.2.3`.
/// v5 (`v5 = true`): `/name/1.2.3`, `/@scope/name/1.2.3`, with peers after `_`:
/// `/name/1.2.3_peer@2.0.0`.
fn pnpm_key(line: &str, v5: bool) -> Option<(String, String)> {
    if !line.starts_with("  ") || line.starts_with("   ") || !line.trim_end().ends_with(':') {
        return None;
    }
    let key = line
        .trim()
        .trim_end_matches(':')
        .trim_matches(|c| c == '\'' || c == '"');
    let key = key.strip_prefix('/').unwrap_or(key);
    let (name, version) = if v5 {
        let segs: Vec<&str> = key.split('/').collect();
        let (name, at) = if key.starts_with('@') {
            (segs.get(..2)?.join("/"), 2)
        } else {
            (segs.first()?.to_string(), 1)
        };
        let version = segs.get(at)?.split('_').next()?.to_string();
        (name, version)
    } else {
        let key = key.split('(').next()?;
        let scoped = key.starts_with('@');
        let body = if scoped { &key[1..] } else { key };
        let i = body.rfind('@')?;
        (
            format!("{}{}", if scoped { "@" } else { "" }, &body[..i]),
            body[i + 1..].to_string(),
        )
    };
    if !is_version(&version) || name.is_empty() || name == "@" {
        return None;
    }
    Some((name, version))
}

/// The yarn.lock entry header's package name: `"@scope/a@^1", "@scope/a@^2":` → `@scope/a`.
fn yarn_name(header: &str) -> Option<String> {
    let first = header
        .split(',')
        .next()?
        .trim()
        .trim_end_matches(':')
        .trim_matches('"');
    let at = if let Some(rest) = first.strip_prefix('@') {
        rest.find('@').map(|i| i + 1)?
    } else {
        first.find('@')?
    };
    let name = &first[..at];
    (!name.is_empty()).then(|| name.to_string())
}

/// Whether a text lockfile parses as its format. The line scanners below would read a
/// malformed file as "no packages", which must be an incomplete scan, never a clean one.
fn well_formed(kind: &str, text: &str) -> bool {
    match kind {
        "pnpm" => serde_yml::from_str::<serde_yml::Value>(text)
            .ok()
            .is_some_and(|v| v.get("lockfileVersion").is_some()),
        // Berry is YAML with a __metadata block; classic is yarn's own format with a header.
        "yarn" => {
            text.contains("# yarn lockfile v1")
                || serde_yml::from_str::<serde_yml::Value>(text)
                    .ok()
                    .is_some_and(|v| v.get("__metadata").is_some())
        }
        // JSONC: drop trailing commas, then it is JSON.
        "bun" => serde_json::from_str::<Value>(&strip_trailing_commas(text))
            .ok()
            .is_some_and(|v| v.get("lockfileVersion").is_some()),
        "toml" => text.parse::<toml::Table>().is_ok(),
        _ => true,
    }
}

/// Removes commas that precede `}` or `]` outside strings (bun.lock is JSON with them).
fn strip_trailing_commas(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let (mut in_str, mut escaped) = (false, false);
    for (i, &c) in chars.iter().enumerate() {
        if in_str {
            out.push(c);
            match c {
                _ if escaped => escaped = false,
                '\\' => escaped = true,
                '"' => in_str = false,
                _ => {}
            }
            continue;
        }
        if c == '"' {
            in_str = true;
        } else if c == ',' {
            let next = chars[i + 1..].iter().find(|c| !c.is_whitespace());
            if matches!(next, Some('}' | ']')) {
                continue;
            }
        }
        out.push(c);
    }
    out
}

pub(crate) fn inventory(root: &Path) -> Inventory {
    let mut packages = Vec::new();
    let mut lockfiles = BTreeSet::new();
    let mut unreadable = Vec::new();
    let mut unsupported = Vec::new();
    let mut add = |eco: &'static str, name: String, version: String, file: &Path| {
        if !name.is_empty() && is_version(&version) {
            packages.push(Package {
                ecosystem: eco,
                name,
                version,
                file: rel(root, file),
            });
        }
    };

    for f in walk(root, &["package-lock.json", "npm-shrinkwrap.json"]) {
        lockfiles.insert(rel(root, &f));
        let Ok(text) = fs::read_to_string(&f) else {
            unreadable.push(rel(root, &f));
            continue;
        };
        let Ok(d) = serde_json::from_str::<Value>(&text) else {
            unreadable.push(rel(root, &f));
            continue;
        };
        if let Some(pkgs) = d.get("packages").and_then(Value::as_object) {
            for (path, v) in pkgs {
                // Only installed packages: workspace members and links are the app's own code.
                if !path.contains("node_modules/")
                    || v.get("link").and_then(Value::as_bool) == Some(true)
                {
                    continue;
                }
                let name = v
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| {
                        path.rsplit("node_modules/")
                            .next()
                            .unwrap_or(path)
                            .to_string()
                    });
                let version = v.get("version").and_then(Value::as_str).unwrap_or("");
                add("npm", name, version.to_string(), &f);
            }
        } else {
            fn deps(d: &Value, out: &mut Vec<(String, String)>) {
                if let Some(m) = d.get("dependencies").and_then(Value::as_object) {
                    for (n, v) in m {
                        if let Some(ver) = v.get("version").and_then(Value::as_str) {
                            out.push((n.clone(), ver.to_string()));
                        }
                        deps(v, out);
                    }
                }
            }
            let mut out = Vec::new();
            deps(&d, &mut out);
            for (n, v) in out {
                add("npm", n, v, &f);
            }
        }
    }

    for f in walk(root, &["pnpm-lock.yaml"]) {
        lockfiles.insert(rel(root, &f));
        let Ok(text) = fs::read_to_string(&f) else {
            unreadable.push(rel(root, &f));
            continue;
        };
        if !well_formed("pnpm", &text) {
            unreadable.push(rel(root, &f));
            continue;
        }
        let v5 = text
            .lines()
            .find_map(|l| l.strip_prefix("lockfileVersion:"))
            .map(|v| v.trim().trim_matches(|c| c == '\'' || c == '"'))
            .is_some_and(|v| v.starts_with('5') || v.starts_with('4') || v.starts_with('3'));
        // Only the `packages:` (and v9 `snapshots:`) sections name resolved versions.
        let mut in_packages = false;
        for line in text.lines() {
            if !line.starts_with(' ') && !line.is_empty() {
                in_packages = line.starts_with("packages:") || line.starts_with("snapshots:");
                continue;
            }
            if in_packages && let Some((n, v)) = pnpm_key(line, v5) {
                add("npm", n, v, &f);
            }
        }
    }

    for f in walk(root, &["yarn.lock"]) {
        lockfiles.insert(rel(root, &f));
        let Ok(text) = fs::read_to_string(&f) else {
            unreadable.push(rel(root, &f));
            continue;
        };
        if !well_formed("yarn", &text) {
            unreadable.push(rel(root, &f));
            continue;
        }
        let mut name: Option<String> = None;
        for line in text.lines() {
            if !line.is_empty() && !line.starts_with(' ') && !line.starts_with('#') {
                // Workspace and local entries are the app's own code, not published packages.
                let local = ["@workspace:", "@link:", "@portal:", "@file:"]
                    .iter()
                    .any(|m| line.contains(m));
                name = if local { None } else { yarn_name(line) };
                continue;
            }
            let t = line.trim_start();
            if let Some(rest) = t.strip_prefix("version") {
                let v = rest
                    .trim_start_matches(':')
                    .trim()
                    .trim_matches('"')
                    .to_string();
                if let Some(n) = name.take() {
                    add("npm", n, v, &f);
                }
            }
        }
    }

    for f in walk(root, &["bun.lock"]) {
        lockfiles.insert(rel(root, &f));
        let Ok(text) = fs::read_to_string(&f) else {
            unreadable.push(rel(root, &f));
            continue;
        };
        if !well_formed("bun", &text) {
            unreadable.push(rel(root, &f));
            continue;
        }
        // "key": ["name@1.2.3", ...]
        for line in text.lines() {
            let t = line.trim_start();
            let Some(i) = t.find(": [\"") else { continue };
            if !t.starts_with('"') {
                continue;
            }
            let spec = &t[i + 4..];
            let Some(end) = spec.find('"') else { continue };
            let spec = &spec[..end];
            let at = if let Some(rest) = spec.strip_prefix('@') {
                rest.find('@').map(|j| j + 1)
            } else {
                spec.find('@')
            };
            if let Some(at) = at {
                add(
                    "npm",
                    spec[..at].to_string(),
                    spec[at + 1..].to_string(),
                    &f,
                );
            }
        }
    }

    for f in walk(root, &["requirements*"]) {
        lockfiles.insert(rel(root, &f));
        let Ok(text) = fs::read_to_string(&f) else {
            unreadable.push(rel(root, &f));
            continue;
        };
        for line in text.lines() {
            let line = line
                .split('#')
                .next()
                .unwrap_or("")
                .split(';')
                .next()
                .unwrap_or("");
            if let Some((n, v)) = line.split_once("==") {
                let n = n.split('[').next().unwrap_or("").trim();
                let v = v.split_whitespace().next().unwrap_or("");
                if !n.is_empty()
                    && n.chars()
                        .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
                {
                    add("PyPI", pypi_name(n), v.to_string(), &f);
                }
            }
        }
    }

    for f in walk(root, &["poetry.lock", "uv.lock"]) {
        lockfiles.insert(rel(root, &f));
        let Ok(text) = fs::read_to_string(&f) else {
            unreadable.push(rel(root, &f));
            continue;
        };
        if !well_formed("toml", &text) {
            unreadable.push(rel(root, &f));
            continue;
        }
        // One `[[package]]` block at a time; a package installed from the app's own tree
        // (poetry `type = "directory"`/`develop = true`, uv editable/virtual/directory/path
        // sources) is the app's code, not a published release.
        let quoted = |l: &str| l.split('"').nth(1).map(str::to_string);
        let mut block: Option<(Option<String>, Option<String>, bool)> = None;
        let mut flush = |b: Option<(Option<String>, Option<String>, bool)>| {
            if let Some((Some(n), Some(v), false)) = b {
                add("PyPI", pypi_name(&n), v, &f);
            }
        };
        for line in text.lines() {
            if line.starts_with("[[package]]") {
                flush(block.take());
                block = Some((None, None, false));
                continue;
            }
            let Some((name, version, local)) = block.as_mut() else {
                continue;
            };
            if line.starts_with("name = ") && name.is_none() {
                *name = quoted(line);
            } else if line.starts_with("version = ") && version.is_none() {
                *version = quoted(line);
            } else if line.starts_with("develop = true")
                || (line.starts_with("type = ")
                    && matches!(quoted(line).as_deref(), Some("directory" | "file")))
                || (line.starts_with("source = {")
                    && ["editable", "virtual", "directory", "path"]
                        .iter()
                        .any(|k| line.contains(&format!("{k} ="))))
            {
                *local = true;
            }
        }
        flush(block.take());
    }

    for f in walk(root, &["Pipfile.lock"]) {
        lockfiles.insert(rel(root, &f));
        let Ok(text) = fs::read_to_string(&f) else {
            unreadable.push(rel(root, &f));
            continue;
        };
        let Ok(d) = serde_json::from_str::<Value>(&text) else {
            unreadable.push(rel(root, &f));
            continue;
        };
        for sec in ["default", "develop"] {
            if let Some(m) = d.get(sec).and_then(Value::as_object) {
                for (n, v) in m {
                    let ver = v
                        .get("version")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim_start_matches('=');
                    add("PyPI", pypi_name(n), ver.to_string(), &f);
                }
            }
        }
    }

    cargo::collect(
        root,
        &mut lockfiles,
        &mut unreadable,
        &mut unsupported,
        &mut add,
    );

    packages.sort();
    packages
        .dedup_by(|a, b| a.ecosystem == b.ecosystem && a.name == b.name && a.version == b.version);

    // A lockfile for one ecosystem does not pin another ecosystem's dependencies.
    let unpinned_manifest = [
        (
            "package.json",
            &[
                "package-lock.json",
                "npm-shrinkwrap.json",
                "pnpm-lock.yaml",
                "yarn.lock",
                "bun.lock",
                "bun.lockb",
            ][..],
        ),
        (
            "pyproject.toml",
            &["poetry.lock", "uv.lock", "Pipfile.lock"][..],
        ),
        ("Cargo.toml", &["Cargo.lock"][..]),
    ]
    .into_iter()
    .find(|(manifest, locks)| {
        root.join(manifest).is_file()
            && !locks.iter().any(|lock| lockfiles.contains(*lock))
            && !(*manifest == "pyproject.toml"
                && lockfiles.iter().any(|lock| {
                    !lock.contains('/')
                        && lock.starts_with("requirements")
                        && lock.ends_with(".txt")
                }))
    })
    .map(|(manifest, _)| manifest.to_string());
    Inventory {
        packages,
        lockfiles: lockfiles.into_iter().collect(),
        unpinned_manifest,
        unreadable,
        unsupported,
    }
}

// ─── OSV ────────────────────────────────────────────────────────────────────

fn default_cache() -> Option<PathBuf> {
    dirs::home_dir().map(|h| h.join(".forklaunch").join("cache").join("osv"))
}

/// Where lookups are cached and how the database may be reached.
struct Osv {
    lookup: Lookup,
    cache: Option<PathBuf>,
    client: reqwest::blocking::Client,
}

fn cache_path(cache: &Option<PathBuf>, kind: &str, key: &str) -> Option<PathBuf> {
    let digest = Sha256::digest(key.as_bytes());
    let name: String = digest.iter().take(16).map(|b| format!("{b:02x}")).collect();
    cache
        .as_ref()
        .map(|d| d.join(kind).join(format!("{name}.json")))
}

fn read_cache(
    cache: &Option<PathBuf>,
    kind: &str,
    key: &str,
    ttl: Option<Duration>,
) -> Option<Value> {
    let p = cache_path(cache, kind, key)?;
    if let Some(ttl) = ttl {
        let age = fs::metadata(&p)
            .ok()?
            .modified()
            .ok()
            .and_then(|m| SystemTime::now().duration_since(m).ok())?;
        if age > ttl {
            return None;
        }
    }
    serde_json::from_str(&fs::read_to_string(p).ok()?).ok()
}

fn write_cache(cache: &Option<PathBuf>, kind: &str, key: &str, v: &Value) {
    if let Some(p) = cache_path(cache, kind, key) {
        if let Some(dir) = p.parent() {
            let _ = fs::create_dir_all(dir);
        }
        let _ = fs::write(p, v.to_string());
    }
}

fn query_key(p: &Package) -> String {
    format!("{}/{}@{}", p.ecosystem, p.name, p.version)
}

#[derive(Deserialize)]
struct BatchResponse {
    results: Vec<BatchResult>,
}
#[derive(Deserialize, Default)]
struct BatchResult {
    #[serde(default)]
    vulns: Vec<BatchVuln>,
}
#[derive(Deserialize)]
struct BatchVuln {
    id: String,
}

/// Advisory ids per package; `None` when the lookup could not complete.
fn advisory_ids(pkgs: &[Package], osv: &Osv) -> Option<Vec<Vec<String>>> {
    let mut ids: Vec<Option<Vec<String>>> = pkgs
        .iter()
        .map(|p| {
            read_cache(&osv.cache, "q", &query_key(p), Some(CACHE_TTL))
                .and_then(|v| serde_json::from_value::<Vec<String>>(v).ok())
        })
        .collect();
    let missing: Vec<usize> = (0..pkgs.len()).filter(|&i| ids[i].is_none()).collect();
    if !missing.is_empty() && osv.lookup == Lookup::CacheOnly {
        return None;
    }
    for chunk in missing.chunks(BATCH) {
        let queries: Vec<Value> = chunk
            .iter()
            .map(|&i| {
                json!({
                    "package": { "ecosystem": pkgs[i].ecosystem, "name": pkgs[i].name },
                    "version": pkgs[i].version
                })
            })
            .collect();
        let resp: BatchResponse = osv
            .client
            .post(format!("{OSV_API}/querybatch"))
            .json(&json!({ "queries": queries }))
            .send()
            .ok()?
            .error_for_status()
            .ok()?
            .json()
            .ok()?;
        if resp.results.len() != chunk.len() {
            return None;
        }
        for (&i, r) in chunk.iter().zip(resp.results) {
            let list: Vec<String> = r.vulns.into_iter().map(|v| v.id).collect();
            write_cache(&osv.cache, "q", &query_key(&pkgs[i]), &json!(list));
            ids[i] = Some(list);
        }
    }
    ids.into_iter().collect()
}

fn advisory(id: &str, osv: &Osv) -> Option<Value> {
    if let Some(v) = read_cache(&osv.cache, "v", id, Some(CACHE_TTL * 7)) {
        return Some(v);
    }
    if osv.lookup == Lookup::CacheOnly {
        return None;
    }
    let v: Value = osv
        .client
        .get(format!("{OSV_API}/vulns/{id}"))
        .send()
        .ok()?
        .error_for_status()
        .ok()?
        .json()
        .ok()?;
    write_cache(&osv.cache, "v", id, &v);
    Some(v)
}

/// Numeric-dotted comparison, enough to pick the first fixed version above the installed one.
fn version_key(v: &str) -> Vec<u64> {
    v.split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
        .take(4)
        .map(|s| s.parse().unwrap_or(0))
        .collect()
}

/// (severity word, first fixed version above `version`) for this package in an OSV entry.
fn describe(entry: &Value, pkg: &Package) -> (String, Option<String>) {
    let mut severity = entry
        .pointer("/database_specific/severity")
        .and_then(Value::as_str)
        .map(str::to_uppercase);
    let mut fixed: Vec<String> = Vec::new();
    for a in entry
        .get("affected")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let same = a.pointer("/package/ecosystem").and_then(Value::as_str) == Some(pkg.ecosystem)
            && a.pointer("/package/name").and_then(Value::as_str).map(|n| {
                if pkg.ecosystem == "PyPI" {
                    pypi_name(n)
                } else {
                    n.to_string()
                }
            }) == Some(pkg.name.clone());
        if !same {
            continue;
        }
        if severity.is_none() {
            severity = a
                .pointer("/database_specific/severity")
                .or_else(|| a.pointer("/ecosystem_specific/severity"))
                .and_then(Value::as_str)
                .map(str::to_uppercase);
        }
        for r in a
            .get("ranges")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            for e in r
                .get("events")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if let Some(f) = e.get("fixed").and_then(Value::as_str) {
                    fixed.push(f.to_string());
                }
            }
        }
    }
    let installed = version_key(&pkg.version);
    fixed.sort_by_key(|f| version_key(f));
    let first_fix = fixed.into_iter().find(|f| version_key(f) > installed);
    (severity.unwrap_or_else(|| "UNRATED".to_string()), first_fix)
}

/// RustSec's informational advisory kinds that report no vulnerability: the
/// crate is no longer maintained, or a notice about it (renamed, deprecated).
/// `unsound` is left out on purpose: it reports a soundness bug, which can be
/// undefined behaviour, and is treated like any other advisory.
const INFORMATIONAL_KINDS: &[&str] = &["unmaintained", "notice"];

/// The informational kind (`unmaintained`, `notice`) when this OSV entry is
/// an informational advisory with no vulnerability behind it, for this package.
///
/// All of these must hold, or the entry is a vulnerability like any other:
/// RustSec marks it `informational` for the package; it carries no CVSS
/// vector (OSV `severity`, RustSec `cvss`) and no severity rating; and no CVE
/// is assigned to it.
fn informational(entry: &Value, pkg: &Package) -> Option<&'static str> {
    let rated = entry
        .get("severity")
        .and_then(Value::as_array)
        .is_some_and(|s| !s.is_empty())
        || entry.pointer("/database_specific/severity").is_some();
    let has_cve = entry
        .get("aliases")
        .and_then(Value::as_array)
        .is_some_and(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .any(|s| s.starts_with("CVE-"))
        });
    if rated || has_cve {
        return None;
    }
    let mut kind = None;
    for a in entry
        .get("affected")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if a.pointer("/package/ecosystem").and_then(Value::as_str) != Some(pkg.ecosystem)
            || a.pointer("/package/name").and_then(Value::as_str) != Some(pkg.name.as_str())
        {
            continue;
        }
        let specific = a.get("database_specific");
        let scored = specific
            .and_then(|d| d.get("cvss"))
            .is_some_and(|c| !c.is_null())
            || specific.and_then(|d| d.get("severity")).is_some()
            || a.pointer("/ecosystem_specific/severity").is_some();
        if scored {
            return None;
        }
        let declared = specific
            .and_then(|d| d.get("informational"))
            .and_then(Value::as_str)?;
        kind = Some(
            INFORMATIONAL_KINDS
                .iter()
                .copied()
                .find(|k| *k == declared)?,
        );
    }
    kind
}

/// The dependency findings for an app. `project` names the app in each finding.
pub(crate) fn scan(root: &Path, project: &str, lookup: Lookup) -> Vec<LocalFinding> {
    scan_with(root, project, lookup, default_cache())
}

fn scan_with(
    root: &Path,
    project: &str,
    lookup: Lookup,
    cache: Option<PathBuf>,
) -> Vec<LocalFinding> {
    let inv = inventory(root);
    let mut findings = Vec::new();
    let finding = |severity, check: &str, subject: String, message: String| LocalFinding {
        severity,
        project: project.to_string(),
        check: check.to_string(),
        subject,
        message,
    };

    if let Some(manifest) = &inv.unpinned_manifest {
        findings.push(finding(
            Severity::Warning,
            "dependency-lockfile-missing",
            manifest.clone(),
            "No lockfile is committed beside it, so installs resolve whatever versions are newest that day and known-vulnerable versions cannot be ruled out. Commit the package manager's lockfile.".to_string(),
        ));
    }
    if !inv.unreadable.is_empty() {
        findings.push(finding(
            Severity::Warning,
            "dependency-scan-incomplete",
            inv.unreadable.join(", "),
            "Could not be read or parsed, so the versions it pins were not checked against the vulnerability database. Fix or regenerate the lockfile.".to_string(),
        ));
    }
    if !inv.unsupported.is_empty() {
        findings.push(finding(
            Severity::Warning,
            "dependency-scan-incomplete",
            inv.unsupported.join(", "),
            "Git and private-registry Cargo dependencies cannot be checked as crates.io releases. Audit their actual source and pinned revision separately.".to_string(),
        ));
    }
    if inv.packages.is_empty() {
        return findings;
    }

    let incomplete = |why: &str| LocalFinding {
        severity: Severity::Warning,
        project: project.to_string(),
        check: "dependency-scan-incomplete".to_string(),
        subject: inv.lockfiles.join(", "),
        message: format!(
            "{} pinned package versions were not checked against the vulnerability database: {why}.",
            inv.packages.len()
        ),
    };
    if std::env::var("FORKLAUNCH_NO_ADVISORY_LOOKUP").is_ok_and(|v| v == "1") {
        findings.push(incomplete(
            "advisory lookup is turned off (FORKLAUNCH_NO_ADVISORY_LOOKUP=1)",
        ));
        return findings;
    }
    let Ok(client) = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(30))
        .user_agent(concat!("forklaunch-cli/", env!("CARGO_PKG_VERSION")))
        .build()
    else {
        findings.push(incomplete("the HTTP client could not start"));
        return findings;
    };
    let osv = Osv {
        lookup,
        cache,
        client,
    };
    let Some(ids) = advisory_ids(&inv.packages, &osv) else {
        findings.push(incomplete(if lookup == Lookup::CacheOnly {
            "the offline card uses only cached advisory lookups; run `forklaunch compliance audit` online once to fill the cache"
        } else {
            "the OSV advisory database (api.osv.dev) could not be reached"
        }));
        return findings;
    };

    let mut seen = BTreeMap::new();
    for (pkg, ids) in inv.packages.iter().zip(ids) {
        for id in ids {
            if seen
                .insert((pkg.name.clone(), pkg.version.clone(), id.clone()), ())
                .is_some()
            {
                continue;
            }
            let subject = format!("{}@{} ({})", pkg.name, pkg.version, pkg.file);
            if id.starts_with("MAL-") {
                findings.push(finding(
                    Severity::Warning,
                    "dependency-malicious",
                    subject,
                    format!("{id}: this release is listed as malicious (OpenSSF malicious packages). Remove it, rotate any credentials the machines that installed it could reach, and pin a known-good version."),
                ));
                continue;
            }
            let Some(entry) = advisory(&id, &osv) else {
                findings.push(finding(
                    Severity::Warning,
                    "dependency-vulnerable",
                    subject,
                    format!("UNRATED {id}: listed as affected by a known vulnerability (details could not be fetched)."),
                ));
                continue;
            };
            let summary = entry
                .get("summary")
                .and_then(Value::as_str)
                .unwrap_or("known vulnerability");
            if let Some(kind) = informational(&entry, pkg) {
                // Reported, and kept apart from known vulnerabilities: there is
                // no vulnerable code path to reach, only a package to move off.
                findings.push(finding(
                    Severity::Info,
                    "dependency-informational",
                    subject,
                    format!(
                        "{} {id}: {summary}. Informational advisory: no vulnerability is reported, so nothing is exploitable through it today; plan a move to a maintained alternative.",
                        kind.to_uppercase()
                    ),
                ));
                continue;
            }
            let (severity, fix) = describe(&entry, pkg);
            let cve = entry
                .get("aliases")
                .and_then(Value::as_array)
                .and_then(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .find(|s| s.starts_with("CVE-"))
                })
                .map(|c| format!(" ({c})"))
                .unwrap_or_default();
            findings.push(finding(
                // Moderate and low advisories are reported but do not warn; anything else,
                // including an unrated one, does.
                if matches!(severity.as_str(), "MODERATE" | "MEDIUM" | "LOW") {
                    Severity::Info
                } else {
                    Severity::Warning
                },
                "dependency-vulnerable",
                subject,
                format!(
                    "{severity} {id}{cve}: {summary}. {}",
                    match fix {
                        Some(f) => format!("Fixed in {f}; upgrade to it or later."),
                        None => "No fixed version is published; replace the package or confirm the vulnerable code path is unused.".to_string(),
                    }
                ),
            ));
        }
    }
    findings
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (p, c) in files {
            let path = dir.path().join(p);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, c).unwrap();
        }
        dir
    }

    fn names(inv: &Inventory) -> Vec<String> {
        inv.packages
            .iter()
            .map(|p| format!("{}:{}@{}", p.ecosystem, p.name, p.version))
            .collect()
    }

    fn cargo_lock(version: &str, source: Option<&str>) -> String {
        format!(
            "{version}[[package]]\nname = \"example\"\nversion = \"1.2.3-beta.1+build\"\n{}",
            source
                .map(|source| format!("source = {source:?}\n"))
                .unwrap_or_default()
        )
    }

    #[test]
    fn cargo_registry_versions_are_deduplicated_and_local_packages_are_excluded() {
        for version in ["", "version = 3\n", "version = 4\n"] {
            let lock = cargo_lock(
                version,
                Some("registry+https://github.com/rust-lang/crates.io-index"),
            );
            let local = cargo_lock(version, None);
            let dir = app(&[
                ("Cargo.lock", &lock),
                ("service/Cargo.lock", &lock),
                ("local/Cargo.lock", &local),
            ]);
            let inv = inventory(dir.path());
            assert_eq!(names(&inv), ["crates.io:example@1.2.3-beta.1+build"]);
            assert!(inv.unreadable.is_empty());
            assert!(inv.unsupported.is_empty());
            assert_eq!(inv.lockfiles.len(), 3);
        }
    }

    #[test]
    fn cargo_build_and_bundled_sources_are_not_application_dependencies() {
        let lock = cargo_lock(
            "version = 4\n",
            Some("registry+https://github.com/rust-lang/crates.io-index"),
        );
        let dir = app(&[
            ("Cargo.toml", "[workspace]"),
            ("target/debug/Cargo.lock", &lock),
            (".forklaunch/framework-rs/Cargo.lock", &lock),
        ]);
        let inv = inventory(dir.path());
        assert!(inv.packages.is_empty());
        assert!(inv.lockfiles.is_empty());
        assert_eq!(inv.unpinned_manifest.as_deref(), Some("Cargo.toml"));
    }

    #[test]
    fn cargo_git_and_private_registry_sources_report_incomplete_without_credentials() {
        for source in [
            "git+https://secret@example.com/repo#abc",
            "registry+https://secret@example.com/index",
        ] {
            let lock = cargo_lock("version = 4\n", Some(source));
            let dir = app(&[("Cargo.lock", &lock)]);
            let findings = scan_with(dir.path(), "app", Lookup::CacheOnly, None);
            assert_eq!(findings.len(), 1);
            assert_eq!(findings[0].check, "dependency-scan-incomplete");
            assert_eq!(
                findings[0].subject,
                "example@1.2.3-beta.1+build (Cargo.lock)"
            );
            assert!(!findings[0].message.contains("secret"));
            assert!(!findings[0].subject.contains("secret"));
        }
    }

    #[test]
    fn malformed_and_future_cargo_lockfiles_report_incomplete() {
        for body in [
            "[broken",
            "unrelated = true",
            "version = 99",
            "version = \"4\"",
            "version = 4\npackage = \"wrong\"",
            "[[package]]\nname = \"foo\"",
            "[[package]]\nname = \"foo\"\nversion = \"wrong\"",
        ] {
            let dir = app(&[("Cargo.lock", body)]);
            let inv = inventory(dir.path());
            assert_eq!(inv.unreadable, ["Cargo.lock"], "{body}");
            assert!(inv.packages.is_empty());
        }
        let dir = app(&[("Cargo.lock", "version = 4")]);
        assert!(inventory(dir.path()).unreadable.is_empty());
    }

    #[test]
    fn each_root_ecosystem_needs_its_own_lockfile() {
        for (files, missing) in [
            (
                vec![("Cargo.toml", "[workspace]"), ("package-lock.json", "{}")],
                "Cargo.toml",
            ),
            (
                vec![("package.json", "{}"), ("Cargo.lock", "version = 4")],
                "package.json",
            ),
            (
                vec![
                    ("pyproject.toml", "[project]"),
                    ("Cargo.lock", "version = 4"),
                ],
                "pyproject.toml",
            ),
        ] {
            assert_eq!(
                inventory(app(&files).path()).unpinned_manifest.as_deref(),
                Some(missing)
            );
        }
    }

    #[test]
    fn cargo_offline_lookup_reports_incomplete_until_cached_and_uses_rustsec_details() {
        let lock = cargo_lock(
            "version = 4\n",
            Some("registry+https://github.com/rust-lang/crates.io-index"),
        );
        let dir = app(&[("Cargo.lock", &lock)]);
        let cache_dir = tempfile::tempdir().unwrap();
        let cache = Some(cache_dir.path().to_path_buf());
        let findings = scan_with(dir.path(), "app", Lookup::CacheOnly, cache.clone());
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].check, "dependency-scan-incomplete");
        let pkg = &inventory(dir.path()).packages[0];
        assert_eq!(query_key(pkg), "crates.io/example@1.2.3-beta.1+build");
        write_cache(&cache, "q", &query_key(pkg), &json!(["RUSTSEC-2026-0000"]));
        write_cache(
            &cache,
            "v",
            "RUSTSEC-2026-0000",
            &json!({
                "summary": "Example advisory", "database_specific": {"severity": "HIGH"},
                "affected": [{"package": {"ecosystem": "crates.io", "name": "example"},
                    "ranges": [{"type": "SEMVER", "events": [{"introduced": "0"}, {"fixed": "1.2.4"}]}]}]
            }),
        );
        let findings = scan_with(dir.path(), "app", Lookup::CacheOnly, cache.clone());
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].check, "dependency-vulnerable");
        assert!(findings[0].message.contains("HIGH RUSTSEC-2026-0000"));
        assert!(findings[0].message.contains("Fixed in 1.2.4"));
        write_cache(&cache, "q", &query_key(pkg), &json!([]));
        assert!(scan_with(dir.path(), "app", Lookup::CacheOnly, cache).is_empty());
    }

    /// RUSTSEC-2026-0543 as OSV serves it (chrono is unmaintained).
    fn unmaintained_advisory(informational: &str) -> Value {
        json!({
            "id": "RUSTSEC-2026-0543",
            "summary": "chrono is unmaintained",
            "database_specific": {"license": "CC0-1.0"},
            "affected": [{
                "package": {"name": "example", "ecosystem": "crates.io", "purl": "pkg:cargo/example"},
                "ranges": [{"type": "SEMVER", "events": [{"introduced": "0.0.0-0"}]}],
                "ecosystem_specific": {"affects": {"arch": [], "os": [], "functions": []}, "affected_functions": null},
                "database_specific": {"categories": [], "cvss": null, "informational": informational}
            }]
        })
    }

    fn scan_one_advisory(advisory: Value) -> Vec<LocalFinding> {
        let lock = cargo_lock(
            "version = 4\n",
            Some("registry+https://github.com/rust-lang/crates.io-index"),
        );
        let dir = app(&[("Cargo.lock", &lock)]);
        let cache_dir = tempfile::tempdir().unwrap();
        let cache = Some(cache_dir.path().to_path_buf());
        let pkg = &inventory(dir.path()).packages[0];
        write_cache(&cache, "q", &query_key(pkg), &json!(["RUSTSEC-2026-0543"]));
        write_cache(&cache, "v", "RUSTSEC-2026-0543", &advisory);
        scan_with(dir.path(), "app", Lookup::CacheOnly, cache)
    }

    #[test]
    fn unmaintained_and_notice_advisories_are_informational_not_vulnerable() {
        for (kind, word) in [("unmaintained", "UNMAINTAINED"), ("notice", "NOTICE")] {
            let findings = scan_one_advisory(unmaintained_advisory(kind));
            assert_eq!(findings.len(), 1, "{kind}");
            assert_eq!(findings[0].check, "dependency-informational", "{kind}");
            assert_eq!(findings[0].severity, Severity::Info, "{kind}");
            assert!(
                findings[0].message.starts_with(&format!(
                    "{word} RUSTSEC-2026-0543: chrono is unmaintained."
                )),
                "{}",
                findings[0].message
            );
        }
    }

    #[test]
    fn unsound_and_scored_informational_advisories_stay_vulnerabilities() {
        // A soundness bug can be undefined behaviour: not informational here.
        let findings = scan_one_advisory(unmaintained_advisory("unsound"));
        assert_eq!(findings[0].check, "dependency-vulnerable");
        assert_eq!(findings[0].severity, Severity::Warning);

        // Any CVSS vector, severity rating or CVE makes it a vulnerability.
        let mut cvss = unmaintained_advisory("unmaintained");
        cvss["affected"][0]["database_specific"]["cvss"] =
            json!("CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:H/A:H");
        let mut vector = unmaintained_advisory("unmaintained");
        vector["severity"] =
            json!([{"type": "CVSS_V3", "score": "CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:H/A:H"}]);
        let mut rated = unmaintained_advisory("unmaintained");
        rated["database_specific"]["severity"] = json!("HIGH");
        let mut cve = unmaintained_advisory("unmaintained");
        cve["aliases"] = json!(["CVE-2026-0001"]);
        for advisory in [cvss, vector, rated, cve] {
            let findings = scan_one_advisory(advisory);
            assert_eq!(findings.len(), 1);
            assert_eq!(findings[0].check, "dependency-vulnerable");
            assert_eq!(findings[0].severity, Severity::Warning);
        }

        // An advisory for another package in the same entry decides nothing.
        let mut other = unmaintained_advisory("unmaintained");
        other["affected"][0]["package"]["name"] = json!("other");
        assert_eq!(scan_one_advisory(other)[0].check, "dependency-vulnerable");
    }

    #[test]
    fn reads_pnpm_v9_and_v6_keys_with_scopes_and_peers() {
        let dir = app(&[(
            "pnpm-lock.yaml",
            "lockfileVersion: '9.0'\n\nimporters:\n\n  .:\n    dependencies:\n      lodash:\n        specifier: ^4.17.20\n        version: 4.17.20\n\npackages:\n\n  lodash@4.17.20:\n    resolution: {integrity: sha512-x}\n\n  '@types/node@20.1.0':\n    resolution: {integrity: sha512-y}\n\nsnapshots:\n\n  '@mikro-orm/core@6.4.0(pg@8.11.0)':\n    dependencies:\n      pg: 8.11.0\n",
        )]);
        let inv = inventory(dir.path());
        assert_eq!(
            names(&inv),
            vec![
                "npm:@mikro-orm/core@6.4.0",
                "npm:@types/node@20.1.0",
                "npm:lodash@4.17.20",
            ]
        );
        assert_eq!(inv.unpinned_manifest, None);
    }

    #[test]
    fn reads_npm_yarn_bun_and_python_lockfiles() {
        let dir = app(&[
            (
                "package-lock.json",
                r#"{"lockfileVersion":3,"packages":{"":{"name":"app"},"node_modules/minimist":{"version":"1.2.5"},"node_modules/a/node_modules/@x/y":{"version":"2.0.0"},"node_modules/local":{"link":true}}}"#,
            ),
            (
                "web/yarn.lock",
                "# yarn lockfile v1\n\n\"@babel/core@^7.0.0\", \"@babel/core@^7.1.0\":\n  version \"7.1.0\"\n\nleft-pad@^1.0.0:\n  version \"1.3.0\"\n",
            ),
            (
                "svc/bun.lock",
                "{\n  \"lockfileVersion\": 1,\n  \"packages\": {\n    \"zod\": [\"zod@3.22.0\", \"\", {}, \"sha512-x\"],\n    \"@hono/node-server\": [\"@hono/node-server@1.2.0\", \"\", {}, \"sha512-y\"],\n  }\n}\n",
            ),
            (
                "py/requirements.txt",
                "Django==3.2.0  # pinned\nrequests>=2\nPyYAML[extra]==5.3 ; python_version<'4'\n",
            ),
            (
                "py/poetry.lock",
                "[[package]]\nname = \"Jinja2\"\nversion = \"2.10\"\n",
            ),
        ]);
        let inv = inventory(dir.path());
        assert_eq!(
            names(&inv),
            vec![
                "PyPI:django@3.2.0",
                "PyPI:jinja2@2.10",
                "PyPI:pyyaml@5.3",
                "npm:@babel/core@7.1.0",
                "npm:@hono/node-server@1.2.0",
                "npm:@x/y@2.0.0",
                "npm:left-pad@1.3.0",
                "npm:minimist@1.2.5",
                "npm:zod@3.22.0",
            ]
        );
    }

    #[test]
    fn reads_pnpm_v5_keys_with_peer_suffixes() {
        let dir = app(&[(
            "pnpm-lock.yaml",
            "lockfileVersion: 5.4\n\npackages:\n\n  /foo/1.0.0_bar@2.0.0:\n    resolution: {integrity: x}\n\n  /@scope/pkg/3.1.0_@types+node@20.1.0:\n    resolution: {integrity: y}\n\n  /string_decoder/1.3.0:\n    resolution: {integrity: z}\n",
        )]);
        assert_eq!(
            names(&inventory(dir.path())),
            vec![
                "npm:@scope/pkg@3.1.0",
                "npm:foo@1.0.0",
                "npm:string_decoder@1.3.0"
            ]
        );
    }

    #[test]
    fn skips_the_apps_own_packages() {
        let dir = app(&[
            (
                "package-lock.json",
                r#"{"lockfileVersion":3,"packages":{"":{"name":"app"},"packages/api":{"name":"api","version":"1.0.0"},"node_modules/api":{"resolved":"packages/api","link":true},"node_modules/ms":{"version":"2.0.0"}}}"#,
            ),
            (
                "uv.lock",
                "[[package]]\nname = \"myapp\"\nversion = \"0.1.0\"\nsource = { editable = \".\" }\n\n[[package]]\nname = \"urllib3\"\nversion = \"1.26.0\"\nsource = { registry = \"https://pypi.org/simple\" }\n",
            ),
            (
                "py2/poetry.lock",
                "[[package]]\nname = \"lib\"\nversion = \"0.0.1\"\ndevelop = true\n\n[[package]]\nname = \"requests\"\nversion = \"2.19.0\"\n",
            ),
        ]);
        assert_eq!(
            names(&inventory(dir.path())),
            vec![
                "PyPI:requests@2.19.0",
                "PyPI:urllib3@1.26.0",
                "npm:ms@2.0.0"
            ]
        );
    }

    #[test]
    fn an_unparseable_lockfile_is_incomplete_not_clean() {
        let cache = tempfile::tempdir().unwrap();
        let dir = app(&[("package.json", "{}"), ("package-lock.json", "{not json")]);
        let findings = scan_with(
            dir.path(),
            "app",
            Lookup::CacheOnly,
            Some(cache.path().to_path_buf()),
        );
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].check, "dependency-scan-incomplete");
        assert_eq!(findings[0].subject, "package-lock.json");
    }

    #[test]
    fn malformed_text_lockfiles_are_incomplete_not_clean() {
        for (file, body) in [
            ("pnpm-lock.yaml", "packages: [broken"),
            ("yarn.lock", "not a lockfile at all"),
            ("bun.lock", "{ \"packages\": { "),
            ("uv.lock", "[[package]\nname = "),
        ] {
            let dir = app(&[(file, body)]);
            let inv = inventory(dir.path());
            assert_eq!(inv.unreadable, vec![file.to_string()], "{file}");
        }
        assert_eq!(
            strip_trailing_commas("{\"a\": [1, 2,], \"b,\": \"x,]\",}"),
            "{\"a\": [1, 2], \"b,\": \"x,]\"}"
        );
    }

    #[test]
    fn a_manifest_without_a_lockfile_is_unpinned() {
        let dir = app(&[
            ("package.json", "{}"),
            ("node_modules/x/package-lock.json", "{}"),
        ]);
        let inv = inventory(dir.path());
        assert_eq!(inv.unpinned_manifest.as_deref(), Some("package.json"));
        let findings = scan(dir.path(), "app", Lookup::CacheOnly);
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].check, "dependency-lockfile-missing");
    }

    #[test]
    fn nothing_cached_offline_is_reported_incomplete_not_clean() {
        let cache = tempfile::tempdir().unwrap();
        let dir = app(&[(
            "pnpm-lock.yaml",
            "lockfileVersion: '9.0'\n\npackages:\n\n  left-pad-never-cached@0.0.1:\n    resolution: {integrity: sha512-x}\n",
        )]);
        let findings = scan_with(
            dir.path(),
            "app",
            Lookup::CacheOnly,
            Some(cache.path().to_path_buf()),
        );
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].check, "dependency-scan-incomplete");
        assert!(findings[0].message.contains("offline card"));
    }

    #[test]
    fn picks_the_first_fixed_version_above_the_installed_one() {
        let entry = json!({
            "database_specific": {"severity": "HIGH"},
            "affected": [{
                "package": {"ecosystem": "npm", "name": "lodash"},
                "ranges": [{"type": "SEMVER", "events": [
                    {"introduced": "0"}, {"fixed": "4.17.21"},
                    {"introduced": "5.0.0"}, {"fixed": "5.0.1"}
                ]}]
            }]
        });
        let pkg = Package {
            ecosystem: "npm",
            name: "lodash".into(),
            version: "4.17.20".into(),
            file: "pnpm-lock.yaml".into(),
        };
        assert_eq!(
            describe(&entry, &pkg),
            ("HIGH".to_string(), Some("4.17.21".to_string()))
        );
    }
}
