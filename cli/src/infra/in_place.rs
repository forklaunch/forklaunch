//! In-place edits for `forklaunch infra add|remove <service> <type>`: the
//! object store and cache, and the platform-held capabilities (email, sms,
//! whatsapp, voice, payments; see `capabilities`).
//!
//! These commands used to delegate to `change service --infrastructure`, which
//! reparses and reprints `registrations.ts` (dropping comments and the app's
//! formatting), reserializes both package.json files (reordering keys) and
//! rewrites the manifest from its struct (adding a header and stray keys). On a
//! real app that is a diff of hundreds of lines for a one-resource change.
//!
//! Everything here edits text instead: it inserts or removes only the entries,
//! import names, dependency lines and manifest keys the resource needs, in the
//! file's own style, and leaves every other byte alone. `remove` undoes what
//! `add` wrote, byte for byte.

use anyhow::{Context, Result, bail};
use regex::Regex;

use crate::constants::Infrastructure;

// ------------------------------------------------------------------ scanning

/// What each byte of a JS/TS/JSON source is: code, inside a string, or inside
/// a comment. Brackets and commas only count in code.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Class {
    Code,
    Str,
    Comment,
}

fn classify(text: &str) -> Vec<Class> {
    let b = text.as_bytes();
    let mut out = vec![Class::Code; b.len()];
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'/' if b.get(i + 1) == Some(&b'/') => {
                let end = text[i..].find('\n').map(|n| i + n).unwrap_or(b.len());
                out[i..end].fill(Class::Comment);
                i = end;
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                let end = text[i + 2..]
                    .find("*/")
                    .map(|n| i + 2 + n + 2)
                    .unwrap_or(b.len());
                out[i..end].fill(Class::Comment);
                i = end;
            }
            q @ (b'\'' | b'"' | b'`') => {
                let start = i;
                i += 1;
                while i < b.len() && b[i] != q {
                    if b[i] == b'\\' {
                        i += 1;
                    } else if q != b'`' && b[i] == b'\n' {
                        break;
                    }
                    i += 1;
                }
                let end = (i + 1).min(b.len());
                out[start..end].fill(Class::Str);
                i = end;
            }
            _ => i += 1,
        }
    }
    out
}

fn matching_close(text: &str, class: &[Class], open: usize) -> Option<usize> {
    let b = text.as_bytes();
    let mut depth = 0i32;
    for i in open..b.len() {
        if class[i] != Class::Code {
            continue;
        }
        match b[i] {
            b'{' | b'[' | b'(' => depth += 1,
            b'}' | b']' | b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

/// One element of a comma-separated list: `start..end` is its text without
/// surrounding whitespace or comments; `comma` is the separator after it.
#[derive(Debug, Clone)]
struct Item {
    start: usize,
    end: usize,
    comma: Option<usize>,
}

fn push_item(
    text: &str,
    class: &[Class],
    from: usize,
    to: usize,
    comma: Option<usize>,
    items: &mut Vec<Item>,
) {
    let b = text.as_bytes();
    let significant = |i: usize| class[i] != Class::Comment && !b[i].is_ascii_whitespace();
    if let Some(start) = (from..to).find(|&i| significant(i)) {
        let end = (from..to).rev().find(|&i| significant(i)).unwrap() + 1;
        items.push(Item { start, end, comma });
    }
}

/// The top-level elements between the bracket at `open` and its match `close`.
fn list_items(text: &str, class: &[Class], open: usize, close: usize) -> Vec<Item> {
    let b = text.as_bytes();
    let mut items = Vec::new();
    let mut depth = 0i32;
    let mut from = open + 1;
    for i in open + 1..close {
        if class[i] != Class::Code {
            continue;
        }
        match b[i] {
            b'{' | b'[' | b'(' => depth += 1,
            b'}' | b']' | b')' => depth -= 1,
            b',' if depth == 0 => {
                push_item(text, class, from, i, Some(i), &mut items);
                from = i + 1;
            }
            _ => {}
        }
    }
    push_item(text, class, from, close, None, &mut items);
    items
}

/// An object entry's key (`KEY: …`, `"key": …`) or a named import's name.
fn item_key(text: &str, item: &Item) -> String {
    let s = &text[item.start..item.end];
    if let Some(q) = s.chars().next().filter(|c| *c == '"' || *c == '\'') {
        return s[1..].split(q).next().unwrap_or_default().to_string();
    }
    let s = s.strip_prefix("type ").map(str::trim_start).unwrap_or(s);
    s.chars()
        .take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '$')
        .collect()
}

fn line_start(text: &str, i: usize) -> usize {
    text[..i].rfind('\n').map(|n| n + 1).unwrap_or(0)
}

fn indent_of(text: &str, i: usize) -> &str {
    let start = line_start(text, i);
    let line = &text[start..i];
    &line[..line.len() - line.trim_start().len()]
}

/// What goes between elements: a newline and the elements' indent for a
/// multi-line list, a space for a one-line list.
fn separator(text: &str, open: usize, items: &[Item]) -> String {
    let first = &items[0];
    if text[open..first.start].contains('\n') {
        format!("\n{}", indent_of(text, first.start))
    } else {
        " ".to_string()
    }
}

fn insert_before(text: &str, item: &Item, new: &str, sep: &str) -> String {
    format!("{}{new},{sep}{}", &text[..item.start], &text[item.start..])
}

fn append_item(text: &str, items: &[Item], new: &str, sep: &str) -> String {
    let last = items.last().expect("append to a non-empty list");
    match last.comma {
        Some(c) => format!("{}{sep}{new},{}", &text[..c + 1], &text[c + 1..]),
        None => format!("{},{sep}{new}{}", &text[..last.end], &text[last.end..]),
    }
}

/// Remove `items[idx]` and one separator, exactly undoing `insert_before` /
/// `append_item`.
fn remove_item(text: &str, items: &[Item], idx: usize) -> String {
    let item = &items[idx];
    let ls = line_start(text, item.start);
    let own_line = text[ls..item.start].trim().is_empty();
    let rest_blank = |from: usize| -> Option<usize> {
        let nl = text[from..].find('\n').map(|n| from + n)?;
        text[from..nl].trim().is_empty().then_some(nl)
    };
    if let Some(c) = item.comma {
        let from = if own_line { ls } else { item.start };
        let to = match rest_blank(c + 1) {
            Some(nl) if own_line => nl + 1,
            _ => {
                let skipped = text[c + 1..]
                    .bytes()
                    .take_while(|b| *b == b' ' || *b == b'\t')
                    .count();
                c + 1 + skipped
            }
        };
        return format!("{}{}", &text[..from], &text[to..]);
    }
    if idx > 0 {
        let prev_comma = items[idx - 1]
            .comma
            .expect("an element before the last has a comma");
        return format!("{}{}", &text[..prev_comma], &text[item.end..]);
    }
    match rest_blank(item.end) {
        Some(nl) if own_line => format!("{}{}", &text[..ls], &text[nl + 1..]),
        _ => format!("{}{}", &text[..item.start], &text[item.end..]),
    }
}

/// Where `new` goes in a sorted list of keys (ASCII, else case-insensitive):
/// `Some(Some(i))` before element i, `Some(None)` at the end, `None` when the
/// list is not sorted.
fn sorted_position(keys: &[String], new: &str) -> Option<Option<usize>> {
    if keys.windows(2).all(|w| w[0] <= w[1]) {
        return Some(keys.iter().position(|k| k.as_str() > new));
    }
    let lower: Vec<String> = keys.iter().map(|k| k.to_lowercase()).collect();
    if lower.windows(2).all(|w| w[0] <= w[1]) {
        let new = new.to_lowercase();
        return Some(lower.iter().position(|k| *k > new));
    }
    None
}

// ------------------------------------------------------------------ style

#[derive(Debug, Clone)]
struct Style {
    indent_unit: String,
    quote: char,
    trailing_commas: bool,
}

fn detect_style(text: &str) -> Style {
    let indent_unit = text
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.trim_start().starts_with('*'))
        .map(|l| &l[..l.len() - l.trim_start().len()])
        .find(|i| !i.is_empty())
        .unwrap_or("  ")
        .to_string();
    let single = text.matches("from '").count() + text.matches("('").count();
    let double = text.matches("from \"").count() + text.matches("(\"").count();
    let quote = if double > single { '"' } else { '\'' };
    let trailing_commas = Regex::new(r",\s*\n\s*[}\])]").unwrap().is_match(text);
    Style {
        indent_unit,
        quote,
        trailing_commas,
    }
}

// ------------------------------------------------------ template snippets

/// The service template a fresh `forklaunch init` renders. The snippets `infra
/// add` inserts are cut from it, so both write the same registration.
const SERVICE_REGISTRATIONS_TEMPLATE: &str =
    include_str!("../templates/project/service/registrations.ts");

/// The bodies of `{{#tag}}…{{/tag}}` sections in the template.
fn template_sections(tag: &str) -> Vec<&'static str> {
    let open = format!("{{{{#{tag}}}}}");
    let close = format!("{{{{/{tag}}}}}");
    let mut out = Vec::new();
    let mut rest = SERVICE_REGISTRATIONS_TEMPLATE;
    while let Some(start) = rest.find(&open) {
        let body = &rest[start + open.len()..];
        let Some(end) = body.find(&close) else { break };
        out.push(&body[..end]);
        rest = &body[end + close.len()..];
    }
    out
}

/// The object entries of the template section that defines `key`, as
/// (key, text) with the template's own two-space indentation.
fn template_entries(tag: &str, key: &str) -> Result<Vec<(String, String)>> {
    let section = template_sections(tag)
        .into_iter()
        .find(|s| s.contains(&format!("{key}:")))
        .with_context(|| format!("service template has no {key} section"))?;
    let wrapped = format!("{{\n  {}\n}}", section.trim_start());
    let class = classify(&wrapped);
    let close = wrapped.len() - 1;
    Ok(list_items(&wrapped, &class, 0, close)
        .iter()
        .map(|item| {
            (
                item_key(&wrapped, item),
                wrapped[item.start..item.end].to_string(),
            )
        })
        .collect())
}

/// Fit a template entry to the file: its collector and encryption-key
/// names, quote style, trailing commas and indentation.
fn adapt_entry(entry: &str, file: &str, style: &Style, base_indent: &str) -> String {
    let mut text = entry.to_string();
    if !file.contains("LEGACY_ENCRYPTION_KEYS:") {
        let re = Regex::new(
            r"new FieldEncryptor\(ENCRYPTION_KEY,\s*\{\s*previousKeys:\s*parseEncryptionKeyList\(LEGACY_ENCRYPTION_KEYS\)\s*\}\)",
        )
        .unwrap();
        text = re
            .replace_all(&text, "new FieldEncryptor(ENCRYPTION_KEY)")
            .into_owned();
        text = Regex::new(r",\s*LEGACY_ENCRYPTION_KEYS\b")
            .unwrap()
            .replace_all(&text, "")
            .into_owned();
    }
    if !file.contains("OtelCollector:") && file.contains("OpenTelemetryCollector:") {
        text = Regex::new(r"\bOtelCollector\b")
            .unwrap()
            .replace_all(&text, "OpenTelemetryCollector")
            .into_owned();
    }
    if !style.trailing_commas {
        text = Regex::new(r",(\s*[}\])])")
            .unwrap()
            .replace_all(&text, "$1")
            .into_owned();
    }
    let other = if style.quote == '\'' { '"' } else { '\'' };
    let lines: Vec<String> = text
        .lines()
        .enumerate()
        .map(|(i, line)| {
            let line = if line.trim_start().starts_with("//") {
                line.to_string()
            } else {
                line.replace(other, &style.quote.to_string())
            };
            if i == 0 {
                return line;
            }
            let spaces = line.len() - line.trim_start_matches(' ').len();
            let relative = spaces.saturating_sub(2);
            format!(
                "{base_indent}{}{}{}",
                style.indent_unit.repeat(relative / 2),
                " ".repeat(relative % 2),
                &line[spaces..]
            )
        })
        .collect();
    lines.join("\n")
}

// ---------------------------------------------------------- the resources

struct Spec {
    /// Template section tag.
    tag: &'static str,
    env_first_key: &'static str,
    runtime_first_key: &'static str,
    /// The import only this resource uses; removed with it.
    own_import: (&'static str, &'static [&'static str]),
}

fn spec(infrastructure: &Infrastructure) -> Spec {
    match infrastructure {
        Infrastructure::S3 => Spec {
            tag: "is_s3_enabled",
            env_first_key: "S3_REGION",
            runtime_first_key: "ObjectStore",
            own_import: (
                "@forklaunch/infrastructure-s3",
                &["S3ObjectStore", "s3ClientConfig"],
            ),
        },
        Infrastructure::Redis => Spec {
            tag: "is_request_cache_needed",
            env_first_key: "REDIS_URL",
            runtime_first_key: "TtlCache",
            own_import: ("@forklaunch/infrastructure-redis", &["RedisTtlCache"]),
        },
    }
}

/// Names the registration reads that other code may import too: added when
/// missing, dropped on remove only when nothing else uses them.
fn shared_imports(file: &str, app_name: &str) -> Vec<(String, Vec<&'static str>)> {
    let mut persistence = vec!["FieldEncryptor"];
    if file.contains("LEGACY_ENCRYPTION_KEYS:") {
        persistence.push("parseEncryptionKeyList");
    }
    vec![
        ("@forklaunch/core/persistence".to_string(), persistence),
        (
            "@forklaunch/core/services".to_string(),
            vec!["Lifetime", "getEnvVar"],
        ),
        (
            format!("@{app_name}/core"),
            vec!["number", "optional", "string"],
        ),
    ]
}

/// The `{ … }` passed to `const <name> = …(`.
fn config_object(text: &str, class: &[Class], name: &str) -> Result<(usize, usize)> {
    let re = Regex::new(&format!(r"\bconst\s+{name}\s*=")).unwrap();
    let decl = re
        .find_iter(text)
        .find(|m| class[m.start()] == Class::Code)
        .with_context(|| format!("registrations.ts has no `const {name}`"))?;
    let open = (decl.end()..text.len())
        .find(|&i| class[i] == Class::Code && text.as_bytes()[i] == b'{')
        .with_context(|| format!("no object passed to `{name}`"))?;
    let close = matching_close(text, class, open)
        .with_context(|| format!("unbalanced braces in `{name}`"))?;
    Ok((open, close))
}

fn add_entries(
    text: &str,
    name: &str,
    entries: &[(String, String)],
    style: &Style,
) -> Result<String> {
    let mut text = text.to_string();
    for (key, entry) in entries {
        let class = classify(&text);
        let (open, close) = config_object(&text, &class, name)?;
        let items = list_items(&text, &class, open, close);
        if items.iter().any(|i| item_key(&text, i) == *key) {
            continue;
        }
        if items.is_empty() {
            bail!("`{name}` in registrations.ts is empty; add {key} by hand");
        }
        let base_indent = indent_of(&text, items[0].start).to_string();
        let entry = adapt_entry(entry, &text, style, &base_indent);
        let sep = separator(&text, open, &items);
        text = append_item(&text, &items, &entry, &sep);
    }
    Ok(text)
}

fn remove_entries(text: &str, name: &str, keys: &[String]) -> Result<String> {
    let mut text = text.to_string();
    for key in keys {
        let class = classify(&text);
        let Ok((open, close)) = config_object(&text, &class, name) else {
            continue;
        };
        let items = list_items(&text, &class, open, close);
        if let Some(idx) = items.iter().position(|i| item_key(&text, i) == *key) {
            text = remove_item(&text, &items, idx);
        }
    }
    Ok(text)
}

// ---------------------------------------------------------------- imports

#[derive(Debug)]
struct ImportStmt {
    start: usize,
    end: usize,
    source: String,
    is_type: bool,
    /// What is imported: `Stripe`, `{ a, b }`, …
    clause: String,
    /// The `{` of a named import list.
    brace: Option<usize>,
}

fn imports(text: &str) -> Vec<ImportStmt> {
    let re = Regex::new(r#"(?m)^import\s+(type\s+)?([^;'"]*?)\s*from\s*['"]([^'"]+)['"][ \t]*;?"#)
        .unwrap();
    re.captures_iter(text)
        .map(|c| {
            let whole = c.get(0).unwrap();
            let clause = c.get(2).unwrap();
            ImportStmt {
                start: whole.start(),
                end: whole.end(),
                source: c[3].to_string(),
                is_type: c.get(1).is_some(),
                clause: clause.as_str().trim().to_string(),
                brace: clause.as_str().find('{').map(|i| clause.start() + i),
            }
        })
        .collect()
}

fn import_names(text: &str, stmt: &ImportStmt) -> (Vec<Item>, Vec<String>) {
    let Some(open) = stmt.brace else {
        return (Vec::new(), Vec::new());
    };
    let class = classify(text);
    let Some(close) = matching_close(text, &class, open) else {
        return (Vec::new(), Vec::new());
    };
    let items = list_items(text, &class, open, close);
    let names = items
        .iter()
        .map(|i| local_name(&text[i.start..i.end]))
        .collect();
    (items, names)
}

/// The binding a specifier brings in: `a` for `a`, `type a`, `x as a`.
fn local_name(spec: &str) -> String {
    let spec = spec.strip_prefix("type ").unwrap_or(spec).trim();
    spec.rsplit(" as ")
        .next()
        .unwrap_or(spec)
        .trim()
        .to_string()
}

fn imported_anywhere(text: &str, name: &str) -> bool {
    imports(text)
        .iter()
        .any(|s| import_names(text, s).1.iter().any(|n| n == name))
}

/// Make `names` imported from `source`: into the existing import's list (at
/// its sorted position when it is sorted), else as a new import statement
/// among the package imports.
fn ensure_imports(text: &str, source: &str, names: &[&str], style: &Style) -> String {
    let wraps = wraps_imports(text, source);
    let mut text = text.to_string();
    // A name may be a `type X` specifier; X is what it binds.
    let missing: Vec<&str> = names
        .iter()
        .copied()
        .filter(|n| !imported_anywhere(&text, &local_name(n)))
        .collect();
    if missing.is_empty() {
        return text;
    }
    let existing = imports(&text)
        .into_iter()
        .find(|s| s.source == source && !s.is_type && s.brace.is_some());
    if existing.is_some() {
        for name in missing {
            let stmt = imports(&text)
                .into_iter()
                .find(|s| s.source == source && !s.is_type && s.brace.is_some())
                .unwrap();
            let (items, keys) = import_names(&text, &stmt);
            if items.is_empty() {
                continue;
            }
            let sep = separator(&text, stmt.brace.unwrap(), &items);
            text = match sorted_position(&keys, &local_name(name)) {
                Some(Some(i)) => insert_before(&text, &items[i], name, &sep),
                _ => append_item(&text, &items, name, &sep),
            };
        }
        return text;
    }
    let q = style.quote;
    let mut line = format!("import {{ {} }} from {q}{source}{q};", missing.join(", "));
    if wraps && missing.len() > 1 && line.len() > LINE_WIDTH {
        line = format!(
            "import {{\n{}{}\n}} from {q}{source}{q};",
            missing
                .iter()
                .map(|n| format!("{}{n}", style.indent_unit))
                .collect::<Vec<_>>()
                .join(",\n"),
            if style.trailing_commas { "," } else { "" }
        );
    }
    insert_import_statement(&text, source, &line)
}

/// The line width formatters (biome, prettier) wrap imports at.
const LINE_WIDTH: usize = 80;

/// A named import's `{ … }` and its specifiers, unless the list holds a
/// comment (then it is left exactly as written).
fn import_list(text: &str, stmt: &ImportStmt) -> Option<(usize, usize, Vec<String>)> {
    let open = stmt.brace?;
    let class = classify(text);
    let close = matching_close(text, &class, open)?;
    if class[open..close].contains(&Class::Comment) {
        return None;
    }
    let names = list_items(text, &class, open, close)
        .iter()
        .map(|i| text[i.start..i.end].to_string())
        .collect();
    Some((open, close, names))
}

/// The statement on one line, and its length.
fn import_on_one_line(text: &str, stmt: &ImportStmt) -> Option<String> {
    let (open, close, names) = import_list(text, stmt)?;
    Some(format!(
        "{}{{ {} }}{}",
        &text[stmt.start..open],
        names.join(", "),
        &text[close + 1..stmt.end]
    ))
}

/// Whether the file's imports are laid out the way biome and prettier write
/// them: a named import with several specifiers on one line when it fits in
/// 80 columns and one specifier per line when it does not (with at least
/// one of those), a single specifier on one line. A new import statement is
/// then wrapped the same way; `remove` takes the statement out whole.
///
/// An import names are merged into keeps its layout, even when the merge
/// takes it past 80 columns: `remove` could not tell a line that add wrapped
/// from one that was wrapped already, so it could not undo add exactly.
/// The formatter re-wraps it.
fn wraps_imports(text: &str, editing: &str) -> bool {
    let mut any_wrapped = false;
    for stmt in imports(text) {
        if stmt.source == editing {
            continue;
        }
        let Some(one) = import_on_one_line(text, &stmt) else {
            continue;
        };
        let wrapped = text[stmt.start..stmt.end].contains('\n');
        if import_list(text, &stmt).is_some_and(|(_, _, n)| n.len() < 2) {
            if wrapped {
                return false;
            }
            continue;
        }
        let fits = if wrapped {
            one.len() <= LINE_WIDTH
        } else {
            stmt.end - stmt.start <= LINE_WIDTH
        };
        if wrapped == fits {
            return false;
        }
        any_wrapped |= wrapped;
    }
    any_wrapped
}

/// Add an import statement among the package imports, at its sorted place by
/// source (or after the last import).
fn insert_import_statement(text: &str, source: &str, line: &str) -> String {
    let text = text.to_string();
    let packages: Vec<ImportStmt> = imports(&text)
        .into_iter()
        .filter(|s| !s.source.starts_with('.'))
        .collect();
    if let Some(next) = packages.iter().find(|s| s.source.as_str() > source) {
        let at = line_start(&text, next.start);
        return format!("{}{line}\n{}", &text[..at], &text[at..]);
    }
    if let Some(last) = packages.last().or(imports(&text).first()) {
        let at = last.end;
        return format!("{}\n{line}{}", &text[..at], &text[at..]);
    }
    format!("{line}\n{text}")
}

/// Drop `names` from `source`'s import (the statement when it empties).
fn drop_imports(text: &str, source: &str, names: &[&str]) -> String {
    let mut text = text.to_string();
    for name in names {
        let Some(stmt) = imports(&text)
            .into_iter()
            .find(|s| s.source == source && !s.is_type && s.brace.is_some())
        else {
            return text;
        };
        let (items, keys) = import_names(&text, &stmt);
        let Some(idx) = keys.iter().position(|k| k == name) else {
            continue;
        };
        if items.len() == 1 {
            let end = if text[stmt.end..].starts_with('\n') {
                stmt.end + 1
            } else {
                stmt.end
            };
            text = format!("{}{}", &text[..stmt.start], &text[end..]);
        } else {
            text = remove_item(&text, &items, idx);
        }
    }
    text
}

fn used_outside_imports(text: &str, name: &str) -> bool {
    let class = classify(text);
    let spans: Vec<(usize, usize)> = imports(text).iter().map(|s| (s.start, s.end)).collect();
    Regex::new(&format!(r"\b{}\b", regex::escape(name)))
        .unwrap()
        .find_iter(text)
        .any(|m| {
            class[m.start()] == Class::Code
                && !spans.iter().any(|(s, e)| m.start() >= *s && m.start() < *e)
        })
}

// ------------------------------------------------------- registrations.ts

pub(crate) fn add_to_registrations(
    text: &str,
    infrastructure: &Infrastructure,
    app_name: &str,
) -> Result<String> {
    let spec = spec(infrastructure);
    let style = detect_style(text);
    let env = template_entries(spec.tag, spec.env_first_key)?;
    let runtime = template_entries(spec.tag, spec.runtime_first_key)?;
    let mut out = add_entries(text, "environmentConfig", &env, &style)?;
    out = add_entries(&out, "runtimeDependencies", &runtime, &style)?;
    let (source, names) = spec.own_import;
    out = ensure_imports(&out, source, names, &style);
    for (source, names) in shared_imports(text, app_name) {
        out = ensure_imports(&out, &source, &names, &style);
    }
    Ok(out)
}

pub(crate) fn remove_from_registrations(
    text: &str,
    infrastructure: &Infrastructure,
    app_name: &str,
) -> Result<String> {
    let spec = spec(infrastructure);
    let keys = |key| -> Result<Vec<String>> {
        Ok(template_entries(spec.tag, key)?
            .into_iter()
            .map(|(k, _)| k)
            .collect())
    };
    let mut out = remove_entries(text, "runtimeDependencies", &keys(spec.runtime_first_key)?)?;
    // An environment entry something else still reads (another S3 client's
    // region, say) was not this registration's alone, and stays.
    let unread: Vec<String> = keys(spec.env_first_key)?
        .into_iter()
        .filter(|key| !read_beyond_its_entry(&out, key))
        .collect();
    out = remove_entries(&out, "environmentConfig", &unread)?;
    let (source, names) = spec.own_import;
    out = drop_imports(&out, source, names);
    // A shared name goes only when the removed lines were its last use; an
    // import that was already unused is not this command's to drop.
    for (source, names) in shared_imports(text, app_name) {
        let orphaned: Vec<&str> = names
            .into_iter()
            .filter(|n| used_outside_imports(text, n) && !used_outside_imports(&out, n))
            .collect();
        out = drop_imports(&out, &source, &orphaned);
    }
    Ok(out)
}

/// Whether `runtimeDependencies` already holds the registration this
/// infrastructure adds (`ObjectStore`, `TtlCache`), whoever wrote it.
pub(crate) fn registers(text: &str, infrastructure: &Infrastructure) -> bool {
    let class = classify(text);
    let Ok((open, close)) = config_object(text, &class, "runtimeDependencies") else {
        return false;
    };
    let spec = spec(infrastructure);
    let explicit = list_items(text, &class, open, close)
        .iter()
        .any(|item| item_key(text, item) == spec.runtime_first_key);
    // A registration can also arrive another way (spread in from an object
    // built elsewhere, say). The adapter being constructed in this file is
    // what the wiring check counts as registered, so it counts here too.
    explicit
        || spec
            .own_import
            .1
            .first()
            .is_some_and(|adapter| used_outside_imports(text, adapter))
}

/// Whether that registration is the one `infra add` writes (whitespace,
/// quote style and trailing commas aside), so the service's own
/// registration of the same name is told apart from it.
pub(crate) fn registration_is_generated(text: &str, infrastructure: &Infrastructure) -> bool {
    fn normalize(s: &str) -> String {
        let s: String = s
            .chars()
            .filter(|c| !c.is_whitespace())
            .map(|c| if c == '"' { '\'' } else { c })
            .collect();
        Regex::new(r",([}\])])")
            .unwrap()
            .replace_all(&s, "$1")
            .into_owned()
    }
    let spec = spec(infrastructure);
    let Ok(entries) = template_entries(spec.tag, spec.runtime_first_key) else {
        return false;
    };
    let Some((_, template)) = entries
        .iter()
        .find(|(key, _)| key == spec.runtime_first_key)
    else {
        return false;
    };
    let class = classify(text);
    let Ok((open, close)) = config_object(text, &class, "runtimeDependencies") else {
        return false;
    };
    let adapted = adapt_entry(template, text, &detect_style(text), "");
    let wanted = normalize(&adapted);
    // What earlier CLI versions wrote, before links were signed by the
    // platform's role. It is still this command's to remove.
    let earlier = normalize(&without_presign_role(&adapted));
    list_items(text, &class, open, close)
        .iter()
        .find(|item| item_key(text, item) == spec.runtime_first_key)
        .is_some_and(|item| {
            let found = normalize(&text[item.start..item.end]);
            found == wanted || found == earlier
        })
}

/// The generated registration without the presign role: the factory does not
/// read `S3_PRESIGN_ROLE_ARN` and the store gets no `presignRoleArn`.
fn without_presign_role(entry: &str) -> String {
    let option =
        Regex::new(r",\s*(?://[^\n]*\n\s*)*presignRoleArn:\s*S3_PRESIGN_ROLE_ARN").unwrap();
    let parameter = Regex::new(r"\bS3_PRESIGN_ROLE_ARN,\s*").unwrap();
    parameter
        .replace_all(&option.replace_all(entry, ""), "")
        .into_owned()
}

/// The environment variables `add_to_registrations` would introduce: the
/// ones its registration reads that `environmentConfig` does not define yet.
pub(crate) fn new_environment_keys(
    text: &str,
    infrastructure: &Infrastructure,
) -> Result<Vec<String>> {
    let spec = spec(infrastructure);
    let class = classify(text);
    let (open, close) = config_object(text, &class, "environmentConfig")?;
    let defined: Vec<String> = list_items(text, &class, open, close)
        .iter()
        .map(|item| item_key(text, item))
        .collect();
    Ok(template_entries(spec.tag, spec.env_first_key)?
        .into_iter()
        .map(|(key, _)| key)
        .filter(|key| !defined.contains(key))
        .collect())
}

/// Whether code other than the `environmentConfig` entry named `key` reads
/// it: a factory's parameter list, a `tokens.KEY`, another entry's value.
fn read_beyond_its_entry(text: &str, key: &str) -> bool {
    let class = classify(text);
    let own = config_object(text, &class, "environmentConfig")
        .ok()
        .and_then(|(open, close)| {
            list_items(text, &class, open, close)
                .into_iter()
                .find(|item| item_key(text, item) == key)
        })
        .map(|item| (item.start, item.end));
    Regex::new(&format!(r"\b{}\b", regex::escape(key)))
        .unwrap()
        .find_iter(text)
        .any(|found| {
            class[found.start()] == Class::Code
                && !own.is_some_and(|(start, end)| found.start() >= start && found.start() < end)
        })
}

/// Keys of `runtimeDependencies` that still read `name` (for a warning when
/// the cache is removed from under `AuthCacheService` and the like).
pub(crate) fn still_referenced(text: &str, name: &str) -> bool {
    used_outside_imports(text, name)
}

// ---------------------------------------------------------- test-utils.ts

/// Set `key: true` in the `new BlueprintTestHarness({ … })` options (adding
/// it when missing); on remove, `needsS3` goes and `needsRedis` turns false,
/// as the service template writes them.
pub(crate) fn set_test_harness_flag(text: &str, key: &str, adding: bool) -> Result<String> {
    let class = classify(text);
    let Some(at) = text
        .find("new BlueprintTestHarness(")
        .filter(|i| class[*i] == Class::Code)
    else {
        return Ok(text.to_string());
    };
    let open = (at..text.len())
        .find(|&i| class[i] == Class::Code && text.as_bytes()[i] == b'{')
        .context("BlueprintTestHarness has no options object")?;
    let close = matching_close(text, &class, open).context("unbalanced test harness options")?;
    let items = list_items(text, &class, open, close);
    let found = items.iter().position(|i| item_key(text, i) == key);
    let keep_key = key == "needsRedis";
    Ok(match (found, adding) {
        (Some(idx), _) if keep_key || adding => {
            let item = &items[idx];
            let value = if adding { "true" } else { "false" };
            let current = &text[item.start..item.end];
            let replaced = Regex::new(r"\b(true|false)\b")
                .unwrap()
                .replace(current, value)
                .into_owned();
            format!("{}{replaced}{}", &text[..item.start], &text[item.end..])
        }
        (Some(idx), false) => remove_item(text, &items, idx),
        (None, true) if !items.is_empty() => {
            let sep = separator(text, open, &items);
            append_item(text, &items, &format!("{key}: true"), &sep)
        }
        _ => text.to_string(),
    })
}

// ------------------------------------------------------------ package.json

/// The top-level `"dependencies"` object of a package.json.
fn dependencies_object(text: &str, class: &[Class]) -> Result<(usize, usize)> {
    package_object(text, class, "dependencies")
}

/// A top-level object of a package.json (`dependencies`, `scripts`, …).
fn package_object(text: &str, class: &[Class], section: &str) -> Result<(usize, usize)> {
    let root = (0..text.len())
        .find(|&i| class[i] == Class::Code && text.as_bytes()[i] == b'{')
        .context("package.json is not an object")?;
    let root_close = matching_close(text, class, root).context("unbalanced package.json")?;
    let item = list_items(text, class, root, root_close)
        .into_iter()
        .find(|i| item_key(text, i) == section)
        .with_context(|| format!("package.json has no {section}"))?;
    let open = (item.start..item.end)
        .find(|&i| class[i] == Class::Code && text.as_bytes()[i] == b'{')
        .with_context(|| format!("{section} is not an object"))?;
    let close =
        matching_close(text, class, open).with_context(|| format!("unbalanced {section}"))?;
    Ok((open, close))
}

/// Remove `"name": …` from the package.json's top-level `section`; a missing
/// section or entry changes nothing. Key order and formatting are kept.
pub(crate) fn remove_package_entry(text: &str, section: &str, name: &str) -> Result<String> {
    let class = classify(text);
    let Ok((open, close)) = package_object(text, &class, section) else {
        return Ok(text.to_string());
    };
    let items = list_items(text, &class, open, close);
    Ok(match items.iter().position(|i| item_key(text, i) == name) {
        Some(idx) => remove_item(text, &items, idx),
        None => text.to_string(),
    })
}

/// Remove the top-level `name` key of a package.json (and its value),
/// keeping every other line as it is.
pub(crate) fn remove_package_key(text: &str, name: &str) -> Result<String> {
    let class = classify(text);
    let open = (0..text.len())
        .find(|&i| class[i] == Class::Code && text.as_bytes()[i] == b'{')
        .context("package.json is not an object")?;
    let close = matching_close(text, &class, open).context("package.json is unbalanced")?;
    let items = list_items(text, &class, open, close);
    Ok(match items.iter().position(|i| item_key(text, i) == name) {
        Some(idx) => remove_item(text, &items, idx),
        None => text.to_string(),
    })
}

/// Add a top-level `"name": value` to a package.json (after the last key)
/// unless it is there. `value` is JSON, indented as the file's first level.
pub(crate) fn add_package_key(text: &str, name: &str, value: &serde_json::Value) -> Result<String> {
    let class = classify(text);
    let open = (0..text.len())
        .find(|&i| class[i] == Class::Code && text.as_bytes()[i] == b'{')
        .context("package.json is not an object")?;
    let close = matching_close(text, &class, open).context("package.json is unbalanced")?;
    let items = list_items(text, &class, open, close);
    if items.is_empty() {
        bail!("package.json has no keys");
    }
    if items.iter().any(|i| item_key(text, i) == name) {
        return Ok(text.to_string());
    }
    let indent = indent_of(text, items[0].start).to_string();
    let rendered = serde_json::to_string_pretty(value)?
        .lines()
        .enumerate()
        .map(|(i, line)| {
            if i == 0 {
                line.to_string()
            } else {
                format!("{indent}{line}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    let entry = format!("{}: {rendered}", serde_json::to_string(name)?);
    let sep = separator(text, open, &items);
    Ok(append_item(text, &items, &entry, &sep))
}

/// Add `"name": "version"` to dependencies: alphabetically when the list is
/// sorted, else after the last `@forklaunch/*` entry, else at the end. Key
/// order, formatting and the trailing newline are kept.
pub(crate) fn add_dependency(text: &str, name: &str, version: &str) -> Result<String> {
    add_package_entry(text, "dependencies", name, version)
}

/// [`add_dependency`] for any top-level object of a package.json
/// (`devDependencies`, `scripts`, …). The section must exist.
pub(crate) fn add_package_entry(
    text: &str,
    section: &str,
    name: &str,
    version: &str,
) -> Result<String> {
    let class = classify(text);
    let (open, close) = package_object(text, &class, section)?;
    let items = list_items(text, &class, open, close);
    let keys: Vec<String> = items.iter().map(|i| item_key(text, i)).collect();
    if keys.iter().any(|k| k == name) {
        return Ok(text.to_string());
    }
    let entry = format!(
        "{}: {}",
        serde_json::to_string(name)?,
        serde_json::to_string(version)?
    );
    if items.is_empty() {
        let indent = indent_of(text, open);
        return Ok(format!(
            "{}{{\n{indent}  {entry}\n{indent}}}{}",
            &text[..open],
            &text[close + 1..]
        ));
    }
    let sep = separator(text, open, &items);
    let before = match sorted_position(&keys, name) {
        Some(position) => position,
        None => keys
            .iter()
            .rposition(|k| k.starts_with("@forklaunch/"))
            .map(|i| i + 1)
            .filter(|i| *i < items.len()),
    };
    Ok(match before {
        Some(i) => insert_before(text, &items[i], &entry, &sep),
        None => append_item(text, &items, &entry, &sep),
    })
}

pub(crate) fn remove_dependency(text: &str, name: &str) -> Result<String> {
    let class = classify(text);
    let (open, close) = dependencies_object(text, &class)?;
    let items = list_items(text, &class, open, close);
    Ok(match items.iter().position(|i| item_key(text, i) == name) {
        Some(idx) => remove_item(text, &items, idx),
        None => text.to_string(),
    })
}

// ----------------------------------------------------------- manifest.toml

/// The keys of `[projects.resources]` that say an object store uses a bucket
/// that already exists (see `ResourceInventory`).
pub(crate) const OBJECT_STORE_BUCKET_KEY: &str = "object_store_bucket";
pub(crate) const OBJECT_STORE_PREFIXES_KEY: &str = "object_store_prefixes";

/// Set (or with `None`, remove) `key` in the service's `[projects.resources]`,
/// leaving the rest of the manifest as it is: every other key, known to this
/// CLI or not, keeps its place and its bytes.
pub(crate) fn set_manifest_resource(
    text: &str,
    service: &str,
    key: &str,
    value: Option<&str>,
) -> Result<String> {
    set_manifest_resource_values(text, service, &[(key, value.map(toml_edit::value))])
}

/// Declare (or with `None`, remove) the service's object store. With
/// `existing`, the store is a bucket that already exists and the key prefixes
/// of it the service may use; the platform then creates no bucket.
pub(crate) fn set_manifest_object_store(
    text: &str,
    service: &str,
    technology: Option<&str>,
    existing: Option<(&str, &[String])>,
) -> Result<String> {
    let existing = technology.and(existing);
    set_manifest_resource_values(
        text,
        service,
        &[
            ("object_store", technology.map(toml_edit::value)),
            (
                OBJECT_STORE_BUCKET_KEY,
                existing.map(|(bucket, _)| toml_edit::value(bucket)),
            ),
            (
                OBJECT_STORE_PREFIXES_KEY,
                existing.map(|(_, prefixes)| {
                    toml_edit::value(prefixes.iter().collect::<toml_edit::Array>())
                }),
            ),
        ],
    )
}

fn set_manifest_resource_values(
    text: &str,
    service: &str,
    values: &[(&str, Option<toml_edit::Item>)],
) -> Result<String> {
    let mut doc: toml_edit::DocumentMut = text.parse().context("parsing manifest.toml")?;
    let projects = doc
        .get_mut("projects")
        .and_then(|p| p.as_array_of_tables_mut())
        .context("manifest has no [[projects]]")?;
    let project = projects
        .iter_mut()
        .find(|t| t.get("name").and_then(|n| n.as_str()) == Some(service))
        .with_context(|| format!("no project named '{service}' in the manifest"))?;
    if !project.contains_key("resources") {
        if values.iter().all(|(_, value)| value.is_none()) {
            return Ok(text.to_string());
        }
        let mut resources = toml_edit::Table::new();
        resources.set_position(project.position().map(|p| p + 1));
        project.insert("resources", toml_edit::Item::Table(resources));
    }
    let resources = project
        .get_mut("resources")
        .and_then(|r| r.as_table_like_mut())
        .context("resources is not a table")?;
    let mut changed = false;
    for (key, value) in values {
        match value {
            Some(value) => {
                resources.insert(key, value.clone());
                changed = true;
            }
            None => changed |= resources.remove(key).is_some(),
        }
    }
    // Nothing to do: the file's own bytes, not a re-rendering of them.
    Ok(if changed {
        doc.to_string()
    } else {
        text.to_string()
    })
}

// ----------------------------------------------------------- capabilities
//
// `infra add|remove <service> <capability>` (email, sms, payments, …) writes
// its registration from a `createConfigInjector(…, { … })` snippet. The
// helpers below insert the snippet's entries and imports in the file's style
// and take exactly those bytes out again.

/// The entries of a `createConfigInjector(…, { … })` snippet as (key, text),
/// re-indented from the snippets' four spaces a level to the two-space form
/// `adapt_entry` takes.
fn snippet_entries(block: &str) -> Result<Vec<(String, String)>> {
    let class = classify(block);
    let start = block
        .find("createConfigInjector(")
        .context("registration snippet has no createConfigInjector")?;
    let open = (start..block.len())
        .find(|&i| class[i] == Class::Code && block.as_bytes()[i] == b'{')
        .context("registration snippet has no object")?;
    let close = matching_close(block, &class, open).context("unbalanced registration snippet")?;
    Ok(list_items(block, &class, open, close)
        .iter()
        .map(|item| {
            let text: Vec<String> = block[item.start..item.end]
                .lines()
                .enumerate()
                .map(|(i, line)| {
                    if i == 0 {
                        return line.to_string();
                    }
                    let spaces = line.len() - line.trim_start_matches(' ').len();
                    format!("{}{}", " ".repeat(spaces / 2), &line[spaces..])
                })
                .collect();
            (item_key(block, item), text.join("\n"))
        })
        .collect())
}

/// The keys a registration snippet defines.
pub(crate) fn snippet_keys(block: &str) -> Result<Vec<String>> {
    Ok(snippet_entries(block)?
        .into_iter()
        .map(|(k, _)| k)
        .collect())
}

/// Append the snippet's entries to `const <declaration> = …({ … })`, in the
/// file's style. Keys the object already has are left alone.
pub(crate) fn add_config_entries(text: &str, declaration: &str, block: &str) -> Result<String> {
    let style = detect_style(text);
    add_entries(text, declaration, &snippet_entries(block)?, &style)
}

/// Remove the entries named `keys` from `const <declaration> = …({ … })`.
pub(crate) fn remove_config_entries(
    text: &str,
    declaration: &str,
    keys: &[&str],
) -> Result<String> {
    let keys: Vec<String> = keys.iter().map(|k| k.to_string()).collect();
    remove_entries(text, declaration, &keys)
}

/// Whether the file's `key` entry in `declaration` is the one the snippet
/// writes (whitespace, quote style and trailing commas aside), so a
/// hand-written entry of the same name is told apart from ours.
pub(crate) fn entry_matches_snippet(text: &str, declaration: &str, key: &str, block: &str) -> bool {
    fn normalize(s: &str) -> String {
        let s: String = s
            .chars()
            .filter(|c| !c.is_whitespace())
            .map(|c| if c == '"' { '\'' } else { c })
            .collect();
        Regex::new(r",([}\])])")
            .unwrap()
            .replace_all(&s, "$1")
            .into_owned()
    }
    let Ok(entries) = snippet_entries(block) else {
        return false;
    };
    let Some((_, wanted)) = entries.iter().find(|(k, _)| k == key) else {
        return false;
    };
    let class = classify(text);
    let Ok((open, close)) = config_object(text, &class, declaration) else {
        return false;
    };
    list_items(text, &class, open, close)
        .iter()
        .find(|i| item_key(text, i) == key)
        .is_some_and(|i| normalize(&text[i.start..i.end]) == normalize(wanted))
}

/// Merge named imports (`a`, `type B`) into the file's import from `source`
/// (at their sorted place when its list is sorted), or add that import among
/// the package imports. Names imported already are skipped.
pub(crate) fn add_named_imports(text: &str, source: &str, names: &[&str]) -> String {
    ensure_imports(text, source, names, &detect_style(text))
}

/// Drop named imports (by the name they bind; `type B` means B) from the
/// file's import from `source`, and the statement when it empties.
pub(crate) fn remove_named_imports(text: &str, source: &str, names: &[&str]) -> String {
    let locals: Vec<String> = names.iter().map(|n| local_name(n)).collect();
    let locals: Vec<&str> = locals.iter().map(String::as_str).collect();
    drop_imports(text, source, &locals)
}

/// `import <name> from '<source>';`, unless the file has it.
pub(crate) fn add_default_import(text: &str, name: &str, source: &str) -> String {
    if imports(text)
        .iter()
        .any(|s| s.source == source && s.brace.is_none() && s.clause == name)
    {
        return text.to_string();
    }
    let q = detect_style(text).quote;
    insert_import_statement(text, source, &format!("import {name} from {q}{source}{q};"))
}

fn remove_statement(text: &str, stmt: &ImportStmt) -> String {
    let end = if text[stmt.end..].starts_with('\n') {
        stmt.end + 1
    } else {
        stmt.end
    };
    format!("{}{}", &text[..stmt.start], &text[end..])
}

/// Whether `name` is read outside the import statements: in code, not as an
/// object key (`name:`) or a property (`.name`). `type` counts only as the
/// `type<…>()` helper, not as the `type:` of every registration.
pub(crate) fn binding_used(text: &str, name: &str) -> bool {
    let class = classify(text);
    let spans: Vec<(usize, usize)> = imports(text).iter().map(|s| (s.start, s.end)).collect();
    let b = text.as_bytes();
    Regex::new(&format!(r"\b{}\b", regex::escape(name)))
        .unwrap()
        .find_iter(text)
        .any(|m| {
            if class[m.start()] != Class::Code
                || spans.iter().any(|(s, e)| m.start() >= *s && m.start() < *e)
                || (m.start() > 0 && b[m.start() - 1] == b'.')
            {
                return false;
            }
            let after = text[m.end()..].trim_start();
            !after.starts_with(':') || after.starts_with("::")
        })
}

/// Drop the imports among `candidates` (the names an add brings in) that
/// `before` read and `after` no longer does: the names only the removed
/// registration used. An import that was unused already is not this
/// command's to drop.
pub(crate) fn drop_orphaned_imports(before: &str, after: &str, candidates: &[&str]) -> String {
    let mut text = after.to_string();
    let orphaned = |text: &str, name: &str| {
        candidates.contains(&name) && binding_used(before, name) && !binding_used(text, name)
    };
    'scan: loop {
        for stmt in imports(&text) {
            if stmt.brace.is_none() {
                let default = &stmt.clause;
                let plain = !default.is_empty()
                    && default
                        .chars()
                        .all(|c| c.is_alphanumeric() || c == '_' || c == '$');
                if plain && orphaned(&text, default) {
                    text = remove_statement(&text, &stmt);
                    continue 'scan;
                }
                continue;
            }
            // `import D, { … }`: only the named part is ours to trim.
            let (items, names) = import_names(&text, &stmt);
            if let Some(idx) = names.iter().position(|n| orphaned(&text, n)) {
                let whole_list = stmt.clause.starts_with('{');
                text = if items.len() == 1 && whole_list {
                    remove_statement(&text, &stmt)
                } else if items.len() == 1 {
                    continue;
                } else {
                    remove_item(&text, &items, idx)
                };
                continue 'scan;
            }
        }
        return text;
    }
}

/// The quote the file's imports use.
pub(crate) fn quote_of(text: &str) -> char {
    detect_style(text).quote
}

/// Add (or remove) `id` in the service's `resources.capabilities`, leaving
/// the rest of the manifest as it is (keys this CLI does not know, or no
/// longer writes, included). The key goes when its list empties,
/// and a `[projects.resources]` table with it when nothing else is left.
pub(crate) fn set_manifest_capability(
    text: &str,
    service: &str,
    id: &str,
    adding: bool,
) -> Result<String> {
    let mut doc: toml_edit::DocumentMut = text.parse().context("parsing manifest.toml")?;
    let projects = doc
        .get_mut("projects")
        .and_then(|p| p.as_array_of_tables_mut())
        .context("manifest has no [[projects]]")?;
    let project = projects
        .iter_mut()
        .find(|t| t.get("name").and_then(|n| n.as_str()) == Some(service))
        .with_context(|| format!("no project named '{service}' in the manifest"))?;
    if !project.contains_key("resources") {
        if !adding {
            return Ok(text.to_string());
        }
        let mut resources = toml_edit::Table::new();
        resources.set_position(project.position().map(|p| p + 1));
        project.insert("resources", toml_edit::Item::Table(resources));
    }
    let resources = project
        .get_mut("resources")
        .and_then(|r| r.as_table_like_mut())
        .context("resources is not a table")?;
    let emptied = match resources
        .get_mut("capabilities")
        .and_then(|c| c.as_array_mut())
    {
        Some(list) => {
            let at = list.iter().position(|v| v.as_str() == Some(id));
            match (adding, at) {
                (true, None) => {
                    // A multi-line list gets the new element on its own line.
                    let prefix = list
                        .iter()
                        .last()
                        .and_then(|v| v.decor().prefix())
                        .and_then(|p| p.as_str())
                        .filter(|p| p.contains('\n'))
                        .map(str::to_string);
                    list.push(id);
                    if let Some(prefix) = prefix {
                        if let Some(v) = list.get_mut(list.len() - 1) {
                            v.decor_mut().set_prefix(prefix);
                        }
                    }
                }
                (false, Some(i)) => {
                    list.remove(i);
                }
                _ => {}
            }
            list.is_empty()
        }
        None if adding => {
            let list: toml_edit::Array = [id].into_iter().collect();
            resources.insert("capabilities", toml_edit::value(list));
            false
        }
        None => false,
    };
    if emptied {
        resources.remove("capabilities");
        if resources.is_empty() {
            project.remove("resources");
        }
    }
    Ok(doc.to_string())
}

/// Set the service's `resources.voice_flows` to `flows` (the call flows it
/// declares with `infra add <service> voice --flow`), leaving the rest of the
/// manifest as it is. An empty list removes the key, and the
/// `[projects.resources]` table with it when nothing else is left.
pub(crate) fn set_manifest_voice_flows(
    text: &str,
    service: &str,
    flows: &[String],
) -> Result<String> {
    let mut doc: toml_edit::DocumentMut = text.parse().context("parsing manifest.toml")?;
    let projects = doc
        .get_mut("projects")
        .and_then(|p| p.as_array_of_tables_mut())
        .context("manifest has no [[projects]]")?;
    let project = projects
        .iter_mut()
        .find(|t| t.get("name").and_then(|n| n.as_str()) == Some(service))
        .with_context(|| format!("no project named '{service}' in the manifest"))?;
    if !project.contains_key("resources") {
        if flows.is_empty() {
            return Ok(text.to_string());
        }
        let mut resources = toml_edit::Table::new();
        resources.set_position(project.position().map(|p| p + 1));
        project.insert("resources", toml_edit::Item::Table(resources));
    }
    let resources = project
        .get_mut("resources")
        .and_then(|r| r.as_table_like_mut())
        .context("resources is not a table")?;
    if flows.is_empty() {
        resources.remove("voice_flows");
        if resources.is_empty() {
            project.remove("resources");
        }
    } else {
        let list: toml_edit::Array = flows.iter().map(String::as_str).collect();
        resources.insert("voice_flows", toml_edit::value(list));
    }
    Ok(doc.to_string())
}

// -------------------------------------------------------------- .env.local

pub(crate) fn env_key(line: &str) -> Option<&str> {
    let line = line.trim_start();
    let line = line
        .strip_prefix("export ")
        .or_else(|| line.strip_prefix("export\t"))
        .unwrap_or(line)
        .trim_start();
    let key = line.split_once('=')?.0.trim_end();
    (!key.is_empty()
        && key.bytes().enumerate().all(|(index, byte)| {
            byte == b'_' || byte.is_ascii_alphabetic() || (index > 0 && byte.is_ascii_digit())
        }))
    .then_some(key)
}

/// Remove `KEY=value` lines that still hold the value `infra add` wrote (a
/// key set to anything else was the developer's).
pub(crate) fn remove_env_pairs(text: &str, pairs: &[(&str, &str)]) -> String {
    text.split_inclusive('\n')
        .filter(|line| {
            let line = line.trim();
            !pairs.iter().any(|(k, v)| line == format!("{k}={v}"))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A customized registrations.ts in the style biome writes for a real app:
    /// a header doc comment, inline comments, two-space indentation, single
    /// quotes, no trailing commas, custom registrations.
    const REGISTRATIONS: &str = r#"/**
 * Vault service registrations.
 * Feature-specific DI is appended below the runtime base.
 */

import { OpenTelemetryCollector } from '@forklaunch/core/http';
import {
  FieldEncryptor,
  wrapEmWithTenantContext
} from '@forklaunch/core/persistence';
import {
  ComplianceDataService,
  Lifetime,
  createConfigInjector,
  getEnvVar
} from '@forklaunch/core/services';
import { RedisTtlCache } from '@forklaunch/infrastructure-redis';
import { number, optional, schemaValidator, string } from '@hv/core';
import { metrics } from '@hv/monitoring';
import { EntityManager, MikroORM } from '@mikro-orm/postgresql';
import { FactsService } from './domain/services/facts.service';
import mikroOrmOptionsConfig from './mikro-orm.config';

const configInjector = createConfigInjector(schemaValidator, {
  SERVICE_METADATA: {
    lifetime: Lifetime.Singleton,
    type: { name: string, version: string },
    value: { name: 'vault', version: '0.1.0' }
  }
});

const environmentConfig = configInjector.chain({
  REDIS_URL: {
    lifetime: Lifetime.Singleton,
    type: string,
    value: getEnvVar('REDIS_URL')
  },
  PORT: {
    lifetime: Lifetime.Singleton,
    type: number,
    value: Number(getEnvVar('PORT'))
  },
  OTEL_LEVEL: {
    lifetime: Lifetime.Singleton,
    type: optional(string),
    value: getEnvVar('OTEL_LEVEL')
  },
  ENCRYPTION_KEY: {
    lifetime: Lifetime.Singleton,
    type: string,
    value: getEnvVar('ENCRYPTION_KEY')
  },
  // Epic SMART/PKCE OAuth. Optional until a registration exists.
  EPIC_CLIENT_ID: {
    lifetime: Lifetime.Singleton,
    type: optional(string),
    value: getEnvVar('EPIC_CLIENT_ID')
  }
});

const runtimeDependencies = environmentConfig.chain({
  Orm: {
    lifetime: Lifetime.Singleton,
    type: MikroORM,
    factory: () => new MikroORM(mikroOrmOptionsConfig)
  },
  OtelCollector: {
    lifetime: Lifetime.Singleton,
    type: OpenTelemetryCollector,
    factory: ({ OTEL_LEVEL }) =>
      new OpenTelemetryCollector('vault', OTEL_LEVEL || 'info', metrics)
  },
  TtlCache: {
    lifetime: Lifetime.Singleton,
    type: RedisTtlCache,
    factory: ({ REDIS_URL, OtelCollector, OTEL_LEVEL, ENCRYPTION_KEY }) =>
      new RedisTtlCache(
        60 * 60 * 1000,
        OtelCollector,
        { url: REDIS_URL },
        { enabled: true, level: OTEL_LEVEL || 'info' },
        { encryptor: new FieldEncryptor(ENCRYPTION_KEY) }
      )
  },
  // Tenant-scoped entity manager.
  EntityManager: {
    lifetime: Lifetime.Scoped,
    type: EntityManager,
    factory: ({ Orm }, context?: { tenantId?: string }) =>
      wrapEmWithTenantContext(Orm.em.fork(), context?.tenantId) as EntityManager
  }
});

const serviceDependencies = runtimeDependencies.chain({
  ComplianceDataService: {
    lifetime: Lifetime.Singleton,
    type: ComplianceDataService,
    factory: ({ Orm, OtelCollector }) =>
      new ComplianceDataService(Orm, OtelCollector)
  },
  FactsService: {
    lifetime: Lifetime.Scoped,
    type: FactsService,
    factory: ({ EntityManager, OtelCollector }) =>
      new FactsService(EntityManager, OtelCollector)
  }
});

export const createDependencyContainer = (envFilePath: string) => ({
  ci: serviceDependencies.validateConfigSingletons(envFilePath),
  tokens: serviceDependencies.tokens()
});
"#;

    fn removed_lines(before: &str, after: &str) -> Vec<String> {
        let after_lines: Vec<&str> = after.lines().collect();
        before
            .lines()
            .filter(|l| !after_lines.contains(l))
            .map(String::from)
            .collect()
    }

    #[test]
    fn object_store_add_keeps_every_existing_line_and_remove_round_trips() {
        let added = add_to_registrations(REGISTRATIONS, &Infrastructure::S3, "hv").unwrap();
        // Nothing the file had is touched: every original line is still there,
        // in order.
        let mut rest = added.as_str();
        for line in REGISTRATIONS.lines() {
            let at = rest
                .find(line)
                .unwrap_or_else(|| panic!("lost or reordered line: {line:?}\n{added}"));
            rest = &rest[at + line.len()..];
        }
        assert!(removed_lines(REGISTRATIONS, &added).is_empty());
        for comment in [
            " * Vault service registrations.",
            "  // Epic SMART/PKCE OAuth. Optional until a registration exists.",
            "  // Tenant-scoped entity manager.",
        ] {
            assert!(added.contains(comment), "comment dropped: {comment}");
        }
        assert!(added.contains(
            "import { RedisTtlCache } from '@forklaunch/infrastructure-redis';\nimport { S3ObjectStore, s3ClientConfig } from '@forklaunch/infrastructure-s3';\nimport { number, optional, schemaValidator, string } from '@hv/core';"
        ));
        // The keyless template registration, in the file's style.
        assert!(added.contains("  S3_ACCESS_KEY_ID: {\n    lifetime: Lifetime.Singleton,\n    type: optional(string),\n    value: getEnvVar('S3_ACCESS_KEY_ID')\n  },"));
        assert!(
            added.contains("  S3_BUCKET: {\n    lifetime: Lifetime.Singleton,\n    type: string,")
        );
        assert!(added.contains(
            "    value: Number(getEnvVar('S3_PRESIGN_MAX_DOWNLOAD_SECONDS')) || undefined\n  },\n  S3_PRESIGN_ROLE_ARN: {"
        ));
        assert!(added.contains("    value: getEnvVar('S3_PRESIGN_ROLE_ARN')\n  }\n});"));
        assert!(added.contains(
            "  ObjectStore: {\n    lifetime: Lifetime.Singleton,\n    type: S3ObjectStore,"
        ));
        assert!(added.contains(
            "          // Deployed on ForkLaunch only the region is set: credentials come\n"
        ));
        assert!(
            added.contains("          clientConfig: s3ClientConfig({\n            url: S3_URL,")
        );
        assert!(added.contains(
            "          encryptor: new FieldEncryptor(ENCRYPTION_KEY)\n        }\n      )\n  }\n});"
        ));
        assert!(!added.contains("LEGACY_ENCRYPTION_KEYS"));
        assert!(!added.contains('"'), "switched quote style");
        assert!(!added.contains('\t'), "switched indentation");

        let removed = remove_from_registrations(&added, &Infrastructure::S3, "hv").unwrap();
        assert_eq!(removed, REGISTRATIONS);
    }

    #[test]
    fn a_registration_is_recognized_as_the_services_own_or_the_generated_one() {
        assert!(!registers(REGISTRATIONS, &Infrastructure::S3));
        assert_eq!(
            new_environment_keys(REGISTRATIONS, &Infrastructure::S3).unwrap(),
            [
                "S3_REGION",
                "S3_ACCESS_KEY_ID",
                "S3_SECRET_ACCESS_KEY",
                "S3_URL",
                "S3_BUCKET",
                "S3_PREFIX",
                "S3_PRESIGN_MAX_UPLOAD_SECONDS",
                "S3_PRESIGN_MAX_DOWNLOAD_SECONDS",
                "S3_PRESIGN_ROLE_ARN"
            ]
        );
        let added = add_to_registrations(REGISTRATIONS, &Infrastructure::S3, "hv").unwrap();
        assert!(registers(&added, &Infrastructure::S3));
        assert!(registration_is_generated(&added, &Infrastructure::S3));
        assert!(
            new_environment_keys(&added, &Infrastructure::S3)
                .unwrap()
                .is_empty()
        );
        // Reformatted is still generated; a changed factory is the service's own.
        let reformatted = added.replace("bucket: S3_BUCKET,", "bucket:   S3_BUCKET ,");
        assert_ne!(reformatted, added);
        assert!(registration_is_generated(&reformatted, &Infrastructure::S3));
        let own = added.replace("bucket: S3_BUCKET,", "bucket: `${S3_BUCKET}-own`,");
        assert_ne!(own, added);
        assert!(registers(&own, &Infrastructure::S3));
        assert!(!registration_is_generated(&own, &Infrastructure::S3));
    }

    #[test]
    fn a_registration_from_before_the_presign_role_is_still_the_generated_one() {
        let added = add_to_registrations(REGISTRATIONS, &Infrastructure::S3, "hv").unwrap();
        // What `infra add` wrote before it passed the presign role.
        let earlier = added
            .replace(
                ",\n  S3_PRESIGN_ROLE_ARN: {\n    lifetime: Lifetime.Singleton,\n    type: optional(string),\n    value: getEnvVar('S3_PRESIGN_ROLE_ARN')\n  }",
                "",
            )
            .replace("      S3_PRESIGN_ROLE_ARN,\n", "");
        let option = earlier.find("presignRoleArn: S3_PRESIGN_ROLE_ARN").unwrap();
        let comma = earlier[..option].rfind("},").unwrap() + 1;
        let earlier = format!(
            "{}{}",
            &earlier[..comma],
            &earlier[option + "presignRoleArn: S3_PRESIGN_ROLE_ARN".len()..]
        );
        assert!(!earlier.contains("PRESIGN_ROLE") && !earlier.contains("presignRoleArn"));
        assert!(earlier.contains(
            "maxDownloadSeconds: S3_PRESIGN_MAX_DOWNLOAD_SECONDS\n          }\n        },"
        ));
        assert!(registration_is_generated(&earlier, &Infrastructure::S3));
        let removed = remove_from_registrations(&earlier, &Infrastructure::S3, "hv").unwrap();
        assert_eq!(removed, REGISTRATIONS);
        // A presign role wired some other way is the service's own.
        let own = added.replace(
            "presignRoleArn: S3_PRESIGN_ROLE_ARN",
            "presignRoleArn: `${S3_PRESIGN_ROLE_ARN}`",
        );
        assert!(!registration_is_generated(&own, &Infrastructure::S3));
    }

    #[test]
    fn a_registration_spread_in_from_elsewhere_counts_as_the_services_own() {
        let import = "import { S3ObjectStore } from '@forklaunch/infrastructure-s3';\nimport { RedisTtlCache }";
        let spread = REGISTRATIONS
            .replace(
                "const runtimeDependencies = environmentConfig.chain({\n",
                "const storage = {\n  ObjectStore: {\n    lifetime: Lifetime.Singleton,\n    type: S3ObjectStore,\n    factory: () => new S3ObjectStore()\n  }\n};\n\nconst runtimeDependencies = environmentConfig.chain({\n  ...storage,\n",
            )
            .replace("import { RedisTtlCache }", import);
        assert!(spread.contains("  ...storage,\n") && spread.contains(import));
        assert!(registers(&spread, &Infrastructure::S3));
        assert!(!registration_is_generated(&spread, &Infrastructure::S3));
        // Importing the adapter without building one is not a registration.
        let imported_only = REGISTRATIONS.replace("import { RedisTtlCache }", import);
        assert!(!registers(&imported_only, &Infrastructure::S3));
    }

    #[test]
    fn removal_keeps_an_environment_entry_something_else_still_reads() {
        // The service had S3_REGION before the object store, for a client of
        // its own that reads it.
        let with_region = REGISTRATIONS
            .replace(
                "  // Epic SMART/PKCE OAuth. Optional until a registration exists.\n",
                "  S3_REGION: {\n    lifetime: Lifetime.Singleton,\n    type: optional(string),\n    value: getEnvVar('S3_REGION')\n  },\n  // Epic SMART/PKCE OAuth. Optional until a registration exists.\n",
            )
            .replace(
                "  // Tenant-scoped entity manager.\n",
                "  ArchiveRegion: {\n    lifetime: Lifetime.Singleton,\n    type: string,\n    factory: ({ S3_REGION }) => S3_REGION ?? 'us-east-1'\n  },\n  // Tenant-scoped entity manager.\n",
            );
        assert!(with_region.contains("factory: ({ S3_REGION })"));
        let added = add_to_registrations(&with_region, &Infrastructure::S3, "hv").unwrap();
        assert_eq!(added.matches("  S3_REGION: {").count(), 1);
        let removed = remove_from_registrations(&added, &Infrastructure::S3, "hv").unwrap();
        assert_eq!(removed, with_region);
    }

    #[test]
    fn cache_remove_then_add_round_trips_and_keeps_shared_imports() {
        let removed =
            remove_from_registrations(REGISTRATIONS, &Infrastructure::Redis, "hv").unwrap();
        assert!(!removed.contains("RedisTtlCache"));
        assert!(!removed.contains("REDIS_URL"));
        // FieldEncryptor was only the cache's; the other import stays.
        assert!(removed.contains(
            "import {\n  wrapEmWithTenantContext\n} from '@forklaunch/core/persistence';"
        ));
        assert!(removed.contains("  // Tenant-scoped entity manager.\n"));
        let added = add_to_registrations(&removed, &Infrastructure::Redis, "hv").unwrap();
        assert!(
            added.contains("import { RedisTtlCache } from '@forklaunch/infrastructure-redis';")
        );
        assert!(added.contains(
            "  TtlCache: {\n    lifetime: Lifetime.Singleton,\n    type: RedisTtlCache,"
        ));
        assert!(
            added.contains("level: 'info'"),
            "double quotes kept:\n{added}"
        );
        assert_eq!(
            remove_from_registrations(&added, &Infrastructure::Redis, "hv").unwrap(),
            removed
        );
    }

    #[test]
    fn missing_shared_imports_are_added_and_removed_again() {
        let file = REGISTRATIONS
            .replace(
                "import { number, optional, schemaValidator, string } from '@hv/core';",
                "import { schemaValidator, string } from '@hv/core';",
            )
            .replace("    type: number,\n", "    type: string,\n")
            .replace("    type: optional(string),\n", "    type: string,\n")
            .replace("  FieldEncryptor,\n", "")
            .replace(
                "        { encryptor: new FieldEncryptor(ENCRYPTION_KEY) }\n",
                "        {}\n",
            );
        let added = add_to_registrations(&file, &Infrastructure::S3, "hv").unwrap();
        assert!(
            added.contains("import { number, optional, schemaValidator, string } from '@hv/core';")
        );
        assert!(added.contains("import {\n  FieldEncryptor,\n  wrapEmWithTenantContext\n} from '@forklaunch/core/persistence';"));
        assert_eq!(
            remove_from_registrations(&added, &Infrastructure::S3, "hv").unwrap(),
            file
        );
    }

    #[test]
    fn template_style_files_keep_tabs_double_quotes_and_legacy_keys() {
        let file = "import { string, optional, SchemaValidator } from \"@demo/core\";\nimport { OpenTelemetryCollector } from \"@forklaunch/core/http\";\nimport { createConfigInjector, getEnvVar, Lifetime } from \"@forklaunch/core/services\";\n\nconst environmentConfig = configInjector.chain({\n\tENCRYPTION_KEY: {\n\t\tlifetime: Lifetime.Singleton,\n\t\ttype: string,\n\t\tvalue: getEnvVar(\"ENCRYPTION_KEY\"),\n\t},\n\tLEGACY_ENCRYPTION_KEYS: {\n\t\tlifetime: Lifetime.Singleton,\n\t\ttype: optional(string),\n\t\tvalue: getEnvVar(\"LEGACY_ENCRYPTION_KEYS\"),\n\t},\n});\n\nconst runtimeDependencies = environmentConfig.chain({\n\tOtelCollector: {\n\t\tlifetime: Lifetime.Singleton,\n\t\ttype: OpenTelemetryCollector,\n\t\tfactory: () => new OpenTelemetryCollector(\"x\", \"info\"),\n\t},\n});\n";
        let added = add_to_registrations(file, &Infrastructure::S3, "demo").unwrap();
        assert!(added.contains("\tS3_REGION: {\n\t\tlifetime: Lifetime.Singleton,\n\t\ttype: optional(string),\n\t\tvalue: getEnvVar(\"S3_REGION\")\n\t},"));
        assert!(added.contains("previousKeys: parseEncryptionKeyList(LEGACY_ENCRYPTION_KEYS)"));
        assert!(added.contains(
            "import { S3ObjectStore, s3ClientConfig } from \"@forklaunch/infrastructure-s3\";"
        ));
        assert!(
            added.contains(
                "import { string, optional, SchemaValidator, number } from \"@demo/core\";"
            )
        );
        assert!(added.contains("import { OpenTelemetryCollector } from \"@forklaunch/core/http\";\nimport { FieldEncryptor, parseEncryptionKeyList } from \"@forklaunch/core/persistence\";\nimport { createConfigInjector"));
        assert_eq!(
            remove_from_registrations(&added, &Infrastructure::S3, "demo").unwrap(),
            file
        );
    }

    const PACKAGE_JSON: &str = r#"{
  "name": "@demo/vault",
  "scripts": {
    "zeta": "run zeta",
    "alpha": "run alpha"
  },
  "dependencies": {
    "@better-auth/passkey": "1.7.1",
    "@forklaunch/core": "~1.5.15",
    "@forklaunch/infrastructure-redis": "~1.4.10",
    "@forklaunch/interfaces-iam": "~1.0.30",
    "@health-vault/core": "workspace:*",
    "ioredis": "^6.0.0",
    "zod": "^4.4.3"
  },
  "mikro-orm": {
    "manifest_paths": ["./mikro-orm.config.ts", "./dist/mikro-orm.config.js"]
  }
}
"#;

    #[test]
    fn package_json_gets_one_sorted_line_and_round_trips() {
        let added =
            add_dependency(PACKAGE_JSON, "@forklaunch/infrastructure-s3", "~1.5.1").unwrap();
        assert_eq!(
            added,
            PACKAGE_JSON.replace(
                "    \"@forklaunch/infrastructure-redis\": \"~1.4.10\",\n",
                "    \"@forklaunch/infrastructure-redis\": \"~1.4.10\",\n    \"@forklaunch/infrastructure-s3\": \"~1.5.1\",\n"
            )
        );
        assert_eq!(
            remove_dependency(&added, "@forklaunch/infrastructure-s3").unwrap(),
            PACKAGE_JSON
        );
        // Removing the last entry and adding it back.
        let without_zod = remove_dependency(PACKAGE_JSON, "zod").unwrap();
        assert!(without_zod.contains("\"ioredis\": \"^6.0.0\"\n  },"));
        assert_eq!(
            add_dependency(&without_zod, "zod", "^4.4.3").unwrap(),
            PACKAGE_JSON
        );
    }

    #[test]
    fn unsorted_package_json_gets_the_line_after_the_last_forklaunch_entry() {
        let unsorted = PACKAGE_JSON
            .replace("    \"@better-auth/passkey\": \"1.7.1\",\n", "")
            .replace(
                "    \"zod\": \"^4.4.3\"\n",
                "    \"zod\": \"^4.4.3\",\n    \"@better-auth/passkey\": \"1.7.1\"\n",
            );
        let added = add_dependency(&unsorted, "@forklaunch/infrastructure-s3", "~1.5.1").unwrap();
        assert!(added.contains("    \"@forklaunch/interfaces-iam\": \"~1.0.30\",\n    \"@forklaunch/infrastructure-s3\": \"~1.5.1\",\n    \"@health-vault/core\""));
        assert_eq!(
            remove_dependency(&added, "@forklaunch/infrastructure-s3").unwrap(),
            unsorted
        );
    }

    const MANIFEST: &str = r#"id = "f0400ba0"
cli_version = "1.21.0"
app_name = "demo"
modules_path = "src/modules"

# The projects.
[[projects]]
type = "service"
name = "vault"
description = "Vault"
routers = [
  "facts",
]

[projects.resources]
database = "postgresql"
cache = "redis"

[[projects]]
type = "service"
name = "iam"
description = "IAM"

[project_peer_topology]
demo = ["vault", "iam"]
"#;

    #[test]
    fn manifest_gets_only_the_resource_key() {
        let added = set_manifest_resource(MANIFEST, "vault", "object_store", Some("s3")).unwrap();
        assert_eq!(
            added,
            MANIFEST.replace(
                "cache = \"redis\"\n",
                "cache = \"redis\"\nobject_store = \"s3\"\n"
            )
        );
        assert!(!added.contains("Generated by ForkLaunch"));
        assert_eq!(
            set_manifest_resource(&added, "vault", "object_store", None).unwrap(),
            MANIFEST
        );
    }

    /// A manifest earlier CLIs and people wrote: a header, a key this CLI no
    /// longer writes (`snake_case_name`), keys it has never heard of, and
    /// comments inside a resources table.
    const OLDER_MANIFEST: &str = r#"# Generated by ForkLaunch
# File: manifest.toml

snake_case_name = "studio_orchestrator"
id = "f0400ba0"
cli_version = "1.21.0"
app_name = "demo"
modules_path = "src/modules"
future_application_key = { nested = true }

[[projects]]
type = "Worker"
name = "jobs"
description = "Jobs"
unknown_project_key = "kept"

[projects.resources]
database = "postgresql"
cache = "bullmq" # the queue's backend
unknown_resource_key = ["a", "b"]

[projects.metadata]
type = "bullmq"
hostingType = "ecs-ec2"
"#;

    #[test]
    fn manifest_edits_keep_retired_and_unknown_keys() {
        let added =
            set_manifest_resource(OLDER_MANIFEST, "jobs", "object_store", Some("s3")).unwrap();
        assert_eq!(
            added,
            OLDER_MANIFEST.replace(
                "unknown_resource_key = [\"a\", \"b\"]\n",
                "unknown_resource_key = [\"a\", \"b\"]\nobject_store = \"s3\"\n"
            )
        );
        assert!(added.contains("snake_case_name = \"studio_orchestrator\"\n"));
        assert_eq!(
            set_manifest_resource(&added, "jobs", "object_store", None).unwrap(),
            OLDER_MANIFEST
        );
        let email = set_manifest_capability(OLDER_MANIFEST, "jobs", "email", true).unwrap();
        assert!(email.contains("snake_case_name = \"studio_orchestrator\"\n"));
        assert_eq!(
            set_manifest_capability(&email, "jobs", "email", false).unwrap(),
            OLDER_MANIFEST
        );
        // Removing what is not there changes nothing at all.
        assert_eq!(
            set_manifest_resource(OLDER_MANIFEST, "jobs", "object_store", None).unwrap(),
            OLDER_MANIFEST
        );
    }

    #[test]
    fn an_existing_bucket_is_recorded_with_its_prefixes_and_removed_with_the_store() {
        let prefixes = vec!["applications/".to_string(), "releases/".to_string()];
        let added = set_manifest_object_store(
            OLDER_MANIFEST,
            "jobs",
            Some("s3"),
            Some(("shared-bucket", &prefixes)),
        )
        .unwrap();
        assert_eq!(
            added,
            OLDER_MANIFEST.replace(
                "unknown_resource_key = [\"a\", \"b\"]\n",
                "unknown_resource_key = [\"a\", \"b\"]\nobject_store = \"s3\"\nobject_store_bucket = \"shared-bucket\"\nobject_store_prefixes = [\"applications/\", \"releases/\"]\n"
            )
        );
        // The CLI's own model reads the declaration back.
        let parsed: toml::Value = toml::from_str(&added).unwrap();
        let resources: crate::core::manifest::ResourceInventory =
            parsed["projects"][0]["resources"]
                .clone()
                .try_into()
                .unwrap();
        assert_eq!(resources.object_store.as_deref(), Some("s3"));
        assert_eq!(
            resources.object_store_bucket.as_deref(),
            Some("shared-bucket")
        );
        assert_eq!(resources.object_store_prefixes.as_ref(), Some(&prefixes));
        assert_eq!(
            set_manifest_object_store(&added, "jobs", None, None).unwrap(),
            OLDER_MANIFEST
        );
        // A plain declaration writes neither key.
        let plain = set_manifest_object_store(OLDER_MANIFEST, "jobs", Some("s3"), None).unwrap();
        assert!(!plain.contains("object_store_bucket"));
        assert!(!plain.contains("object_store_prefixes"));
    }

    #[test]
    fn manifest_resources_table_is_created_under_its_project() {
        let added = set_manifest_resource(MANIFEST, "iam", "cache", Some("redis")).unwrap();
        let parsed: toml::Value = toml::from_str(&added).unwrap();
        let iam = &parsed["projects"].as_array().unwrap()[1];
        assert_eq!(iam["name"].as_str(), Some("iam"));
        assert_eq!(iam["resources"]["cache"].as_str(), Some("redis"));
        assert!(added.starts_with(MANIFEST.split("[project_peer_topology]").next().unwrap()));
        assert!(added.contains("[project_peer_topology]\ndemo = [\"vault\", \"iam\"]\n"));
    }

    #[test]
    fn manifest_gets_only_the_capability_and_round_trips() {
        let email = set_manifest_capability(MANIFEST, "vault", "email", true).unwrap();
        assert_eq!(
            email,
            MANIFEST.replace(
                "cache = \"redis\"\n",
                "cache = \"redis\"\ncapabilities = [\"email\"]\n"
            )
        );
        // Comments and layout kept; no header, no other keys.
        assert!(email.contains("# The projects.\n[[projects]]"));
        assert!(email.starts_with("id = \"f0400ba0\""));
        assert!(!email.contains("Generated by ForkLaunch"));
        let both = set_manifest_capability(&email, "vault", "sms", true).unwrap();
        assert!(both.contains("capabilities = [\"email\", \"sms\"]\n"));
        assert_eq!(
            set_manifest_capability(&both, "vault", "sms", false).unwrap(),
            email
        );
        assert_eq!(
            set_manifest_capability(&email, "vault", "email", false).unwrap(),
            MANIFEST
        );

        // A project without resources gets the table, and loses it again.
        let iam = set_manifest_capability(MANIFEST, "iam", "payments", true).unwrap();
        let parsed: toml::Value = toml::from_str(&iam).unwrap();
        assert_eq!(
            parsed["projects"].as_array().unwrap()[1]["resources"]["capabilities"][0].as_str(),
            Some("payments")
        );
        assert_eq!(
            set_manifest_capability(&iam, "iam", "payments", false).unwrap(),
            MANIFEST
        );

        // A multi-line list gets the element on its own line.
        let multi = MANIFEST.replace(
            "cache = \"redis\"\n",
            "cache = \"redis\"\ncapabilities = [\n    \"email\",\n]\n",
        );
        let added = set_manifest_capability(&multi, "vault", "voice", true).unwrap();
        assert!(
            added.contains("capabilities = [\n    \"email\",\n    \"voice\",\n]\n"),
            "{added}"
        );
        assert_eq!(
            set_manifest_capability(&added, "vault", "voice", false).unwrap(),
            multi
        );
    }

    #[test]
    fn merged_imports_keep_their_layout_and_new_ones_wrap_like_the_file() {
        // A one-line import gains the names on its line (the formatter wraps
        // it if it is now too long); remove takes exactly them out.
        let added = add_named_imports(
            REGISTRATIONS,
            "@forklaunch/core/http",
            &["createEmailClient", "type EmailClient"],
        );
        assert!(added.contains("import { type EmailClient, OpenTelemetryCollector, createEmailClient } from '@forklaunch/core/http';\n"), "{added}");
        assert_eq!(
            remove_named_imports(
                &added,
                "@forklaunch/core/http",
                &["createEmailClient", "type EmailClient"]
            ),
            REGISTRATIONS
        );
        // A new statement too long for one line is wrapped in a file that
        // wraps its imports at 80 columns ...
        let names = ["createWhatsAppClient", "type WhatsAppStatusEvent"];
        let added = add_named_imports(REGISTRATIONS, "@forklaunch/core/platform", &names);
        assert!(added.contains("import {\n  createWhatsAppClient,\n  type WhatsAppStatusEvent\n} from '@forklaunch/core/platform';\n"), "{added}");
        assert_eq!(
            remove_named_imports(&added, "@forklaunch/core/platform", &names),
            REGISTRATIONS
        );
        // ... and kept on one line in a file that does not.
        let long = "import { createConfigInjector, getEnvVar, Lifetime } from \"@forklaunch/core/services\";\n";
        let added = add_named_imports(long, "@forklaunch/core/platform", &names);
        assert!(added.contains("import { createWhatsAppClient, type WhatsAppStatusEvent } from \"@forklaunch/core/platform\";"), "{added}");
        assert_eq!(
            remove_named_imports(&added, "@forklaunch/core/platform", &names),
            long
        );
    }

    #[test]
    fn a_binding_is_read_only_outside_imports_keys_and_properties() {
        let text = "import { type, EmailClient, x } from 'y';\nconst a = {\n  type: string,\n  EmailClient: { type: type<EmailClient>() },\n  b: o.x\n};\n";
        assert!(binding_used(text, "type"));
        assert!(binding_used(text, "EmailClient"));
        assert!(!binding_used(text, "x"));
        let without = text.replace("type<EmailClient>()", "string");
        assert!(!binding_used(&without, "type"));
        assert!(!binding_used(&without, "EmailClient"));
        assert_eq!(
            drop_orphaned_imports(text, &without, &["type", "EmailClient", "x"]),
            without.replace("import { type, EmailClient, x }", "import { x }")
        );
    }

    #[test]
    fn test_harness_flags() {
        let text = "export const setup = async () => {\n  harness = new BlueprintTestHarness({\n    useMigrations: true,\n    needsRedis: false\n  });\n};\n";
        let with_s3 = set_test_harness_flag(text, "needsS3", true).unwrap();
        assert!(with_s3.contains("    needsRedis: false,\n    needsS3: true\n  });"));
        assert_eq!(
            set_test_harness_flag(&with_s3, "needsS3", false).unwrap(),
            text
        );
        let with_redis = set_test_harness_flag(text, "needsRedis", true).unwrap();
        assert!(with_redis.contains("needsRedis: true\n"));
        assert_eq!(
            set_test_harness_flag(&with_redis, "needsRedis", false).unwrap(),
            text
        );
    }

    #[test]
    fn env_lines_are_removed_only_while_they_hold_the_value_written() {
        assert_eq!(
            remove_env_pairs(
                "A=1\nS3_URL=x\nS3_URL_EXTRA=x\nS3_BUCKET=mine\n",
                &[("S3_URL", "x"), ("S3_BUCKET", "demo-dev")]
            ),
            "A=1\nS3_URL_EXTRA=x\nS3_BUCKET=mine\n"
        );
    }
}
