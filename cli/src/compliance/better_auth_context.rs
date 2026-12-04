//! Whether Better Auth's database work runs inside an encryption context.
//!
//! Better Auth reads and writes through whatever ORM and adapter it was handed
//! at construction, outside the service's tenant-wrapped EntityManager. The
//! field encryptor derives its key from the context bound with
//! `withEncryptionContext` (or `wrapEmWithTenantContext`, which calls it on
//! every EntityManager method); with nothing bound, encrypted columns on
//! `account` and `jwks` cannot be written or read.
//!
//! There are two places an app can bind that context for Better Auth, and
//! the check accepts either, but only when the code there actually binds:
//!
//! 1. The adapter's `operationContext` option. `mikroOrmAdapter(orm, {
//!    operationContext })` runs every adapter operation and transaction
//!    inside it. The iam blueprint passes `withAuthEncryptionPolicy`, which
//!    is `fn => withEncryptionContext(AUTH_ENCRYPTION_CONTEXT, fn)`: one
//!    service-owned context for identities that span organisations.
//! 2. The ORM it is handed. A wrapper such as `createEncryptionAwareOrm`
//!    proxies the EntityManager and calls `withEncryptionContext` around its
//!    reads.
//!
//! A name is not evidence. The option's value, or the wrapper the ORM came
//! out of, is followed to its definition in the service's own code, and that
//! definition (or a local function it calls) has to call one of the core
//! binders. A raw ORM, a wrapper that returns its argument, or a helper that
//! only asserts a context somebody else should have bound, does not pass.

use std::collections::BTreeSet;

use regex::Regex;

/// The `@forklaunch/core/persistence` calls that bind an encryption context
/// for the code they run. `setEncryptionTenantId` is left out on purpose: it
/// uses `enterWith`, which does not survive the pg pool's async resources.
const BINDERS: &[&str] = &["withEncryptionContext", "wrapEmWithTenantContext"];

/// How many local definitions are followed from the wiring to a binder.
const MAX_DEPTH: usize = 4;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum BetterAuthContext {
    /// Better Auth is not wired in these files.
    NotWired,
    /// Its adapter or the ORM it is given binds an encryption context.
    Bound,
    /// Neither does.
    Unbound,
}

/// `wiring`: the files that construct Better Auth (comment- and
/// string-blanked). `sources`: every production file of the service, the same
/// way, where the definitions the wiring refers to are looked up.
pub(crate) fn better_auth_context(wiring: &str, sources: &str) -> BetterAuthContext {
    static CONFIG: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    static ADAPTER: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let config =
        CONFIG.get_or_init(|| Regex::new(r"\bbetterAuth(?:Config)?\s*\(").expect("config call"));
    let adapter = ADAPTER
        .get_or_init(|| Regex::new(r"\b[A-Za-z_$][\w$]*Adapter\s*\(").expect("adapter call"));

    let configs: Vec<&str> = config
        .find_iter(wiring)
        .filter_map(|m| enclosed(wiring, m.end() - 1))
        .collect();
    if configs.is_empty() {
        return BetterAuthContext::NotWired;
    }
    let resolver = Resolver { wiring, sources };

    for args in adapter
        .find_iter(wiring)
        .filter_map(|m| enclosed(wiring, m.end() - 1))
    {
        // `mikroOrmAdapter(orm, { operationContext: fn })`
        if let Some(value) = property(args, "operationContext")
            && resolver.binds(value, &mut BTreeSet::new(), 0)
        {
            return BetterAuthContext::Bound;
        }
        // `mikroOrmAdapter(createEncryptionAwareOrm(orm), ...)`
        if let Some(orm) = top_level_items(args).first()
            && resolver.orm_binds(orm, &mut BTreeSet::new(), 0)
        {
            return BetterAuthContext::Bound;
        }
    }
    // `betterAuthConfig({ orm: createEncryptionAwareOrm(Orm) })`
    for args in configs {
        if let Some(orm) = property(args, "orm")
            && resolver.orm_binds(orm, &mut BTreeSet::new(), 0)
        {
            return BetterAuthContext::Bound;
        }
    }
    BetterAuthContext::Unbound
}

struct Resolver<'a> {
    wiring: &'a str,
    sources: &'a str,
}

impl Resolver<'_> {
    /// Whether running `expr` (an operation-context function) binds a context:
    /// it calls a binder itself, or names or calls a local function that does.
    fn binds(&self, expr: &str, seen: &mut BTreeSet<String>, depth: usize) -> bool {
        if calls_binder(expr) {
            return true;
        }
        if depth >= MAX_DEPTH {
            return false;
        }
        let expr = expr.trim();
        let names: Vec<String> = if is_identifier(expr) {
            vec![expr.to_string()]
        } else {
            called_names(expr)
        };
        names.into_iter().any(|name| {
            seen.insert(name.clone())
                && definitions(self.sources, &name)
                    .into_iter()
                    .chain(definitions(self.wiring, &name))
                    .any(|body| self.binds(&body, seen, depth + 1))
        })
    }

    /// Whether the ORM expression comes out of a wrapper that binds a context:
    /// `wrap(Orm)`, or a name declared as `const name = wrap(orm)`.
    fn orm_binds(&self, expr: &str, seen: &mut BTreeSet<String>, depth: usize) -> bool {
        if depth >= MAX_DEPTH {
            return false;
        }
        let expr = strip_cast(expr.trim());
        if is_identifier(expr) {
            // A plain identifier is the ORM itself unless it was declared from
            // a wrapper call.
            return seen.insert(expr.to_string())
                && [self.wiring, self.sources].iter().any(|text| {
                    declared_values(text, expr)
                        .into_iter()
                        .any(|value| self.orm_binds(&value, seen, depth + 1))
                });
        }
        static CALL: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
        let call = CALL.get_or_init(|| {
            Regex::new(r"^(?:await\s+)?([A-Za-z_$][\w$]*)\s*(?:<[^()]*>)?\s*\(").expect("call")
        });
        let Some(captures) = call.captures(expr) else {
            return false;
        };
        let name = captures[1].to_string();
        if BINDERS.contains(&name.as_str()) {
            // `orm: wrapEmWithTenantContext(...)` is an EntityManager, not an
            // ORM, but it binds every call made through it.
            return true;
        }
        seen.insert(name.clone())
            && definitions(self.sources, &name)
                .into_iter()
                .chain(definitions(self.wiring, &name))
                .any(|body| self.binds(&body, seen, depth + 1))
    }
}

fn calls_binder(text: &str) -> bool {
    BINDERS.iter().any(|binder| {
        text.match_indices(binder).any(|(i, _)| {
            let before = text[..i].chars().next_back();
            let after = text[i + binder.len()..].trim_start().chars().next();
            !before.is_some_and(is_ident_char) && after == Some('(')
        })
    })
}

fn is_ident_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

fn is_identifier(text: &str) -> bool {
    !text.is_empty()
        && !text.starts_with(|c: char| c.is_ascii_digit())
        && text.chars().all(is_ident_char)
}

/// `Orm as Parameters<...>[0]['orm']` and `orm!` are the ORM itself.
fn strip_cast(expr: &str) -> &str {
    let expr = expr.split(" as ").next().unwrap_or(expr).trim();
    expr.strip_suffix('!').unwrap_or(expr).trim()
}

/// Names called anywhere in `expr`: `name(` or `name<T>(`.
fn called_names(expr: &str) -> Vec<String> {
    static CALL: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let call = CALL
        .get_or_init(|| Regex::new(r"(?:^|[^\w$.])([A-Za-z_$][\w$]*)\s*\(").expect("called name"));
    call.captures_iter(expr)
        .map(|c| c[1].to_string())
        .filter(|name| {
            !matches!(
                name.as_str(),
                "if" | "for" | "while" | "switch" | "return" | "function" | "catch"
            )
        })
        .collect()
}

/// The text inside the bracket at `open` and its match. Expects
/// comment- and string-blanked text.
fn enclosed(text: &str, open: usize) -> Option<&str> {
    let bytes = text.as_bytes();
    let mut depth = 0usize;
    for (i, &c) in bytes.iter().enumerate().skip(open) {
        match c {
            b'(' | b'{' | b'[' => depth += 1,
            b')' | b'}' | b']' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return text.get(open + 1..i);
                }
            }
            _ => {}
        }
    }
    None
}

/// Comma-separated items at the top level of `text` (an argument list or
/// object body).
fn top_level_items(text: &str) -> Vec<&str> {
    let mut items = Vec::new();
    let mut depth = 0i32;
    let mut start = 0;
    let bytes = text.as_bytes();
    for (i, &c) in bytes.iter().enumerate() {
        match c {
            b'(' | b'{' | b'[' => depth += 1,
            b')' | b'}' | b']' => depth -= 1,
            // `=>` is not a closing angle bracket; generics hold no commas
            // that matter here.
            b',' if depth == 0 => {
                items.push(text[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    let last = text[start..].trim();
    if !last.is_empty() {
        items.push(last);
    }
    items
}

/// The value of `key` in an object literal that is an item of `args`
/// (`{ key: value }` or the shorthand `{ key }`).
fn property<'a>(args: &'a str, key: &str) -> Option<&'a str> {
    for item in top_level_items(args) {
        let Some(body) = item.strip_prefix('{').and_then(|b| b.strip_suffix('}')) else {
            continue;
        };
        for entry in top_level_items(body) {
            if entry == key {
                return Some(entry);
            }
            if let Some((name, value)) = entry.split_once(':')
                && name.trim() == key
            {
                return Some(value.trim());
            }
        }
    }
    None
}

/// The values assigned to `name` by `const|let|var name = value;`.
fn declared_values(text: &str, name: &str) -> Vec<String> {
    let pattern = format!(
        r"\b(?:const|let|var)\s+{}\b\s*(?::[^=;]+)?=",
        regex::escape(name)
    );
    let Ok(re) = Regex::new(&pattern) else {
        return Vec::new();
    };
    re.find_iter(text)
        .map(|m| statement(&text[m.end()..]).to_string())
        .collect()
}

/// The bodies of local definitions named `name`: `function name(...) {...}`
/// (the parameters and body) or `const name = <expression>;`.
fn definitions(text: &str, name: &str) -> Vec<String> {
    let mut out = declared_values(text, name);
    let pattern = format!(r"\bfunction\s*\*?\s+{}\b", regex::escape(name));
    let Ok(re) = Regex::new(&pattern) else {
        return out;
    };
    for m in re.find_iter(text) {
        let rest = &text[m.end()..];
        // Generic parameters may contain `(` and `{`; the parameter list is
        // the first `(` at angle-bracket depth zero.
        let mut angle = 0i32;
        let mut params = None;
        let bytes = rest.as_bytes();
        for (i, &c) in bytes.iter().enumerate() {
            match c {
                b'<' => angle += 1,
                b'>' if i > 0 && bytes[i - 1] == b'=' => {}
                b'>' => angle -= 1,
                b'(' if angle <= 0 => {
                    params = Some(i);
                    break;
                }
                _ => {}
            }
        }
        let Some(open) = params else { continue };
        let Some(parameters) = enclosed(rest, open) else {
            continue;
        };
        let after = open + parameters.len() + 2;
        let Some(brace) = rest[after..].find('{').map(|i| after + i) else {
            continue;
        };
        if let Some(body) = enclosed(rest, brace) {
            out.push(format!("{parameters}{body}"));
        }
    }
    out
}

/// One statement: up to the first `;` outside brackets (or the end).
fn statement(text: &str) -> &str {
    let mut depth = 0i32;
    for (i, c) in text.char_indices() {
        match c {
            '(' | '{' | '[' => depth += 1,
            ')' | '}' | ']' => {
                depth -= 1;
                if depth < 0 {
                    return &text[..i];
                }
            }
            ';' if depth == 0 => return &text[..i],
            _ => {}
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compliance::checks::code_shape;

    fn context(wiring: &str, sources: &str) -> BetterAuthContext {
        better_auth_context(&code_shape(wiring), &code_shape(sources))
    }

    /// The iam blueprint's helper: binds one service-owned context.
    const POLICY: &str = r#"
        export const AUTH_ENCRYPTION_CONTEXT = 'iam:identity-service:v1';
        export function withAuthEncryptionPolicy<T>(fn: () => T): T {
          return withEncryptionContext(AUTH_ENCRYPTION_CONTEXT, fn);
        }
        export function createAuthEncryptionOrm<
          T extends { em: object; getMetadata: (...args: any[]) => any }
        >(orm: T): T {
          const assertScope = () => {
            if (getBoundTenantId() !== AUTH_ENCRYPTION_CONTEXT) throw new Error('missing');
          };
          return new Proxy(orm, { get(target, p) { assertScope(); return target[p]; } });
        }
    "#;

    #[test]
    fn raw_orm_is_unbound() {
        let wiring = r#"
            BetterAuth: { factory: ({ Orm }) => betterAuth(betterAuthConfig({ orm: Orm })) }
            export const betterAuthConfig = ({ orm }) => ({
              database: mikroOrmAdapter(orm, { options: {} })
            });
        "#;
        assert_eq!(context(wiring, wiring), BetterAuthContext::Unbound);
    }

    #[test]
    fn not_wired_without_better_auth() {
        assert_eq!(
            context("const x = mikroOrmAdapter(orm);", ""),
            BetterAuthContext::NotWired
        );
    }

    #[test]
    fn blueprint_operation_context_binds() {
        // Launch Clinic and the iam blueprint: the ORM wrapper only asserts
        // the scope; the adapter's operationContext is what binds it.
        let wiring = r#"
            BetterAuth: { factory: ({ Orm }) =>
              betterAuth(betterAuthConfig({ orm: createAuthEncryptionOrm(Orm) })) }
            database: betterAuthMikroOrmAdapter(orm, {
              operationContext: withAuthEncryptionPolicy,
              options: { advanced: { database: { generateId: false } } }
            }),
        "#;
        assert_eq!(
            context(wiring, &format!("{wiring}\n{POLICY}")),
            BetterAuthContext::Bound
        );
    }

    #[test]
    fn an_asserting_wrapper_alone_does_not_bind() {
        // Same wrapper, no operationContext: nothing binds the scope it checks.
        let wiring = r#"
            betterAuth(betterAuthConfig({ orm: createAuthEncryptionOrm(Orm) }))
            database: betterAuthMikroOrmAdapter(orm, { options: {} }),
        "#;
        assert_eq!(
            context(wiring, &format!("{wiring}\n{POLICY}")),
            BetterAuthContext::Unbound
        );
    }

    #[test]
    fn a_no_op_operation_context_does_not_bind() {
        let wiring = r#"
            betterAuth(betterAuthConfig({ orm: Orm }))
            database: mikroOrmAdapter(orm, { operationContext: passThrough }),
        "#;
        let sources = format!("{wiring}\nconst passThrough = (fn) => fn();");
        assert_eq!(context(wiring, &sources), BetterAuthContext::Unbound);
    }

    #[test]
    fn an_inline_operation_context_binds() {
        let wiring = r#"
            betterAuth(betterAuthConfig({ orm: Orm }))
            database: mikroOrmAdapter(orm, {
              operationContext: (operation) => withEncryptionContext(IDENTITY, operation)
            }),
        "#;
        assert_eq!(context(wiring, wiring), BetterAuthContext::Bound);
    }

    #[test]
    fn a_shorthand_operation_context_is_followed() {
        let wiring = r#"
            betterAuth(betterAuthConfig({ orm: Orm }))
            const operationContext = (fn) => withEncryptionContext('iam', fn);
            database: mikroOrmAdapter(orm, { operationContext }),
        "#;
        assert_eq!(context(wiring, wiring), BetterAuthContext::Bound);
    }

    #[test]
    fn blueprint_encryption_aware_orm_binds() {
        let wiring = "betterAuth(betterAuthConfig({ orm: createEncryptionAwareOrm(Orm) }))";
        let sources = r#"
            export function createEncryptionAwareOrm<T extends { em: object }>(orm: T): T {
              const emProxy = new Proxy(orm.em, { get(target, prop, receiver) {
                return async (...args) => withEncryptionContext(latched, () => read(...args));
              }});
              return new Proxy(orm, { get(t, p) { return p === 'em' ? emProxy : t[p]; } });
            }
        "#;
        assert_eq!(context(wiring, sources), BetterAuthContext::Bound);
    }

    #[test]
    fn a_wrapper_that_returns_its_argument_does_not_bind() {
        let wiring = "betterAuth(betterAuthConfig({ orm: createEncryptionAwareOrm(Orm) }))";
        let sources = "export function createEncryptionAwareOrm(orm) { return orm; }";
        assert_eq!(context(wiring, sources), BetterAuthContext::Unbound);
    }

    #[test]
    fn an_undefined_wrapper_does_not_bind() {
        // A name the service never defines proves nothing.
        let wiring =
            "betterAuth(betterAuthConfig({ orm: createTenantAwareBetterAuthOrmProxy(Orm) }))";
        assert_eq!(context(wiring, wiring), BetterAuthContext::Unbound);
    }

    #[test]
    fn a_wrapped_orm_held_in_a_variable_binds() {
        // forklaunch-platform: the registration passes the raw ORM, auth.ts
        // wraps it and hands the result to the adapter.
        let wiring = r#"
            betterAuth(betterAuthConfig({ orm: Orm as Parameters<typeof betterAuthConfig>[0]['orm'] }))
            const betterAuthOrm = createEncryptionAwareOrm(orm, PLATFORM_TENANT_ID);
            database: mikroOrmAdapter(betterAuthOrm, { options: {} }),
        "#;
        let sources = format!(
            "{wiring}\n{}",
            r#"export function createEncryptionAwareOrm<T extends { em: object }>(
                 orm: T, fallbackTenantId: string): T {
                 return (...args) => getBoundTenantId() === undefined
                   ? withEncryptionContext(fallbackTenantId, () => read.apply(target, args))
                   : read.apply(target, args);
               }"#
        );
        assert_eq!(context(wiring, &sources), BetterAuthContext::Bound);
    }

    #[test]
    fn a_binder_named_only_in_a_comment_does_not_count() {
        let wiring = r#"
            betterAuth(betterAuthConfig({ orm: Orm }))
            // operationContext: (fn) => withEncryptionContext('iam', fn)
            database: mikroOrmAdapter(orm, { options: {} }),
        "#;
        assert_eq!(context(wiring, wiring), BetterAuthContext::Unbound);
    }

    #[test]
    fn binding_through_a_called_helper_is_followed() {
        let wiring = r#"
            betterAuth(betterAuthConfig({ orm: Orm }))
            database: mikroOrmAdapter(orm, { operationContext: identityScope }),
        "#;
        let sources = format!(
            "{wiring}\nconst identityScope = (fn) => runAs(IDENTITY, fn);\nfunction runAs(id, fn) {{ return withEncryptionContext(id, fn); }}"
        );
        assert_eq!(context(wiring, &sources), BetterAuthContext::Bound);
    }
}
