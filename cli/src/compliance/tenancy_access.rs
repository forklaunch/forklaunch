//! The data-access half of `forklaunch compliance audit-tenancy`: code that
//! can read or write another tenant's rows.
//!
//! At run time a tenant's rows are fenced by the MikroORM tenant filter, whose
//! parameter is set on the request's entity manager (`wrapEmWithTenantContext`
//! sets it and binds the encryption tenant). An entity is tenant-scoped when it
//! has the tenant column (`organizationId`, or its relation `organization`).
//! Four shapes step around that fence and still compile:
//!
//! - `unbound-orm-access`: a tenant-scoped entity queried or written through
//!   the ORM's own manager (`orm.em`, `orm.em.fork()`), which has no tenant.
//! - `tenant-filter-off`: the tenant filter switched off on a query of a
//!   tenant-scoped entity (`filters: false`, `filters: { tenant: false }`), or
//!   its parameter cleared or its definition replaced; and a query builder on a
//!   tenant-scoped entity, which applies no filter unless asked to.
//! - `raw-sql`: a statement the ORM never sees, in a project that owns
//!   tenant-scoped entities, that does not compare the tenant column to a
//!   bound parameter.
//! - `blank-tenant-write`: a tenant-scoped entity created with a blank tenant,
//!   or with none.
//!
//! This reads syntax, not types. A manager received as a parameter or injected
//! into a class is taken to be the request's bound one, because nothing in the
//! file says otherwise; a value that reaches a query through another file is
//! not followed. See the rule functions for exactly what each one reads.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use oxc_allocator::Allocator;
use oxc_ast::ast::{
    Argument, ArrowFunctionExpression, AssignmentExpression, AssignmentTarget, BindingPattern,
    CallExpression, Class, ClassElement, Expression, FormalParameters, Function, MethodDefinition,
    NewExpression, ObjectExpression, ObjectPropertyKind, PropertyKey, ReturnStatement, Statement,
    VariableDeclarator,
};
use oxc_ast_visit::{
    Visit,
    walk::{
        walk_arrow_function_expression, walk_assignment_expression, walk_call_expression,
        walk_class, walk_function, walk_method_definition, walk_new_expression,
        walk_return_statement, walk_statement, walk_variable_declarator,
    },
};
use oxc_parser::Parser;
use oxc_span::{GetSpan, SourceType, Span};
use oxc_syntax::scope::ScopeFlags;
use regex::Regex;

use super::tenancy::{
    TenancyExemption, TenancyFinding, TenancySeverity, allow_in, reason_text, strip_comments,
};

pub(crate) const RULE_UNBOUND_ORM_ACCESS: &str = "unbound-orm-access";
pub(crate) const RULE_UNBOUND_ORM_HANDOFF: &str = "unbound-orm-handoff";
pub(crate) const RULE_TENANT_FILTER_OFF: &str = "tenant-filter-off";
pub(crate) const RULE_RAW_SQL: &str = "raw-sql";
pub(crate) const RULE_BLANK_TENANT_WRITE: &str = "blank-tenant-write";

/// The name `setupTenantFilter` registers the filter under
/// (`TENANT_FILTER_NAME` in `@forklaunch/core/persistence`).
const TENANT_FILTER_NAME: &str = "tenant";
const TENANT_FILTER_CONST: &str = "TENANT_FILTER_NAME";
const DEFAULT_TENANT_COLUMN: &str = "organizationId";

/// Entity-manager and repository methods whose first argument names the
/// entity they act on.
const ENTITY_METHODS: &[&str] = &[
    "find",
    "findOne",
    "findOneOrFail",
    "findAll",
    "findAndCount",
    "findByCursor",
    "stream",
    "count",
    "create",
    "insert",
    "insertMany",
    "upsert",
    "upsertMany",
    "nativeInsert",
    "nativeUpdate",
    "nativeDelete",
    "getReference",
    "getRepository",
    "createQueryBuilder",
    "qb",
];

/// Methods that take an entity instance: flagged on an unbound manager when
/// the instance was created as a tenant-scoped entity in the same function.
const INSTANCE_METHODS: &[&str] = &[
    "persist",
    "persistAndFlush",
    "remove",
    "removeAndFlush",
    "assign",
    "populate",
    "refresh",
];

/// Where each method takes the row it writes, counted from the entity.
const WRITE_DATA_ARG: &[(&str, usize)] = &[
    ("create", 1),
    ("insert", 1),
    ("insertMany", 1),
    ("upsert", 1),
    ("upsertMany", 1),
    ("nativeInsert", 1),
];

/// Calls that hand back a connection, driver or SQL builder below the ORM.
const RAW_HANDLES: &[&str] = &["getConnection", "getDriver", "getKysely", "getKnex"];
const BUILDER_HANDLES: &[&str] = &["getKysely", "getKnex"];

const MSG_UNBOUND_ACCESS: &str = "reaches a tenant-scoped entity through the ORM's own entity manager, which has no tenant: the tenant filter adds no condition, so this reads or writes every organization's rows. Bind it first: wrapEmWithTenantContext(orm.em.fork(), tenantId).";
const MSG_HANDOFF: &str = "hands on the ORM's own entity manager (or a fork of it) that was never bound to a tenant; what receives it queries with no tenant filter. Bind it first with wrapEmWithTenantContext(fork, tenantId). This check does not follow the value into the code that receives it.";
const MSG_FILTER_OFF: &str = "switches the tenant filter off on a query of a tenant-scoped entity, so it returns other organizations' rows. Leave the filter on; a real cross-tenant read goes through getSuperAdminContext(em) behind a super-admin check.";
const MSG_FILTER_DYNAMIC: &str = "sets `filters` on a query of a tenant-scoped entity to a value this check cannot read, so the tenant filter is not provably on. Write the filters out as a literal that leaves the tenant filter alone.";
const MSG_FILTER_PARAM: &str = "clears the tenant filter's parameter (no tenantId): with none set the filter adds no condition and every organization's rows come back. Set a real tenantId, or use getSuperAdminContext(em) behind a super-admin check.";
const MSG_FILTER_REDEFINED: &str = "registers a filter under the tenant filter's name, replacing the one that fences tenants. Only setupTenantFilter registers it.";
const MSG_QUERY_BUILDER: &str = "builds a query on a tenant-scoped entity with a query builder, which applies no filter on its own, and neither calls applyFilters() nor names the tenant column. Add the tenant column to the where clause or call applyFilters().";
const MSG_RAW_SQL: &str = "runs SQL the tenant filter never sees, in a project that owns tenant-scoped entities, and the statement does not compare the tenant column to a bound parameter. Add `<tenant column> = ?` with the tenant as a parameter, or use the entity manager.";
const MSG_RAW_UNREADABLE: &str = "runs SQL the tenant filter never sees, in a project that owns tenant-scoped entities, and the statement is built where this check cannot read it. Pass the statement as a literal that compares the tenant column to a bound parameter, or use the entity manager.";
const MSG_RAW_BUILDER: &str = "takes a SQL builder from below the ORM in a project that owns tenant-scoped entities, and the statement it starts has no where clause on the tenant column. Add where('<tenant column>', '=', tenantId) in the same statement, or use the entity manager.";
const MSG_BLANK_TENANT: &str = "writes a tenant-scoped entity with a blank tenant: the row belongs to no organization, and every manager with no tenant bound can read it. Write the owning organization's id.";
const MSG_MISSING_TENANT: &str = "creates a tenant-scoped entity without its tenant column: the row belongs to no organization. Set the owning organization's id.";

/// What one project's files say about its tenant-scoped entities.
#[derive(Debug)]
pub(crate) struct AccessContext {
    /// Names (the exported binding or class) of tenant-scoped entities.
    tenant_entities: BTreeSet<String>,
    /// Tenant-scoped entities whose tenant column is declared nullable: a row
    /// with no tenant is a deliberate global row there.
    nullable_tenant: BTreeSet<String>,
    column: String,
    relation: String,
    /// The project declares at least one tenant-scoped entity itself.
    owns_tenant_entities: bool,
    /// Tenant-scoped entities whose tenant column is filled in by the
    /// framework (`.onCreate(...)`): a create that leaves it out is fine.
    auto_filled: BTreeSet<String>,
    /// Tables of tenant-scoped entities. A raw statement is tenant-scoped
    /// when it names one of these, or names the tenant column; any other
    /// table (an entity without a tenant, a pivot, a migration table) crosses
    /// no tenant line.
    tenant_tables: BTreeSet<String>,
    /// Many-to-many pivot tables, derived from the entities' relations: rows
    /// of foreign keys, no tenant of their own.
    pivot_tables: BTreeSet<String>,
    /// `[compliance.tenancy] sanctioned-helpers`: the application's declared
    /// tenant-checking and cross-tenant functions.
    sanctioned_helpers: BTreeSet<String>,
    /// Functions carrying an allow comment on their declaration: the allow
    /// covers their call sites.
    allowed_helpers: BTreeSet<String>,
    /// Same-project functions that return `wrapEmWithTenantContext(<param>,
    /// …)`: calling one binds the manager like the wrapper does. By name.
    binding_wrappers: HashMap<String, usize>,
    /// Same-project functions that run a statement they are handed
    /// (`(em, sql) => em.getConnection().execute(sql)`), by name and the
    /// position of the statement among the parameters: the call sites are
    /// checked, not the wrapper.
    query_wrappers: HashMap<String, usize>,
    /// The files that declare each of those helpers (wrappers and allowed
    /// ones), by name: a call site means the helper when it is in one of
    /// them or imports the name, not whenever a function elsewhere shares it.
    helper_files: HashMap<String, BTreeSet<String>>,
    /// String constants declared anywhere in the project (`const NAME =
    /// '<text>'`), for SQL fragments interpolated into a statement. A name
    /// declared twice is dropped.
    sql_constants: HashMap<String, Option<String>>,
    sql_bound: Regex,
    sql_insert: Regex,
    builder_bound: Regex,
    names_tenant: Regex,
    names_tenant_sql: Regex,
}

impl AccessContext {
    fn new(
        tenant_entities: BTreeSet<String>,
        nullable_tenant: BTreeSet<String>,
        owns_tenant_entities: bool,
        column: &str,
        relation: &str,
    ) -> Self {
        let tenant_tables = tenant_entities.iter().map(|e| snake_case(e)).collect();
        let snake = snake_case(column);
        let columns = format!("(?:{}|{})", regex::escape(&snake), regex::escape(column));
        // `organization_id = ?`, `= $1`, `= :org`, `= ${org}`, `= any(?)`,
        // `in (?`, `is not distinct from ?`, and the same on a JSON path
        // (`payload->'owner'->>'organizationId' = ?`, with an optional cast).
        let sql_bound = Regex::new(&format!(
            r#"(?i)(?:\b|"){columns}["'}}]*\)?(?:::\w+)?\s*(?:=\s*(?:any\s*\(\s*)?|in\s*\(\s*|is\s+not\s+distinct\s+from\s*(?:any\s*\(\s*)?)(?:\?|\$\d+|:[a-z_]\w*|\$\{{)"#
        ))
        .expect("tenant predicate pattern");
        let sql_insert = Regex::new(&format!(
            r#"(?i)\binsert\s+into\s+[\w."]+\s*\([^)]*(?:\b|"){columns}\b"#
        ))
        .expect("tenant insert pattern");
        let builder_bound = Regex::new(&format!(
            r#"(?i)where\w*\(\s*['"`](?:\w+\.)?{columns}['"`]"#
        ))
        .expect("tenant builder pattern");
        let names_tenant = Regex::new(&format!(
            r"\b(?:{}|{})\b",
            regex::escape(column),
            regex::escape(relation)
        ))
        .expect("tenant column pattern");
        let names_tenant_sql = Regex::new(&format!(r#"(?i)(?:\b|"){columns}\b"#))
            .expect("tenant column in sql pattern");
        Self {
            tenant_entities,
            nullable_tenant,
            column: column.to_string(),
            relation: relation.to_string(),
            owns_tenant_entities,
            auto_filled: BTreeSet::new(),
            pivot_tables: BTreeSet::new(),
            sanctioned_helpers: BTreeSet::new(),
            allowed_helpers: BTreeSet::new(),
            binding_wrappers: HashMap::new(),
            query_wrappers: HashMap::new(),
            helper_files: HashMap::new(),
            tenant_tables,
            sql_constants: HashMap::new(),
            sql_bound,
            sql_insert,
            builder_bound,
            names_tenant,
            names_tenant_sql,
        }
    }

    #[cfg(test)]
    pub(crate) fn for_entities(entities: &[&str]) -> Self {
        Self::new(
            entities.iter().map(|e| e.to_string()).collect(),
            BTreeSet::new(),
            !entities.is_empty(),
            DEFAULT_TENANT_COLUMN,
            "organization",
        )
    }
}

fn snake_case(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 4);
    for (index, c) in name.chars().enumerate() {
        if c.is_uppercase() {
            if index > 0 {
                out.push('_');
            }
            out.extend(c.to_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

/// Migrations and seeders run with no request and no tenant on purpose, and
/// tests set up whatever tenants they need; the data-access rules do not
/// apply there. (`*.test.ts`, `*.spec.ts` and `__test__/` are never read.)
pub(crate) fn is_sanctioned_path(display_path: &str) -> bool {
    let normalized = display_path.replace('\\', "/");
    let mut parts: Vec<&str> = normalized.split('/').collect();
    let file = parts.pop().unwrap_or("");
    parts.iter().any(|dir| {
        dir.starts_with("migrations")
            || matches!(
                *dir,
                "seeders" | "seeds" | "test" | "tests" | "__tests__" | "__mocks__"
            )
    }) || file.starts_with("Migration")
        || file == "seeder.ts"
        || file.ends_with(".seeder.ts")
        || file == "seed.data.ts"
}

// ---------------------------------------------------------------------------
// Which entities are tenant-scoped
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
struct EntityDecl {
    name: String,
    /// `tableName`, or the entity name in snake case (MikroORM's default).
    table: String,
    has_tenant: bool,
    nullable: bool,
    /// The tenant column has an `.onCreate(...)` that fills it in.
    on_create: bool,
    spreads: Vec<String>,
    /// Pivot tables of its many-to-many relations.
    pivots: Vec<String>,
}

#[derive(Default)]
struct EntityCollector<'s> {
    source: &'s str,
    column: &'s str,
    relation: &'s str,
    entities: Vec<EntityDecl>,
    /// Object constants that carry the tenant column, for `...shared` spreads,
    /// and whether the column there is filled in by `.onCreate(...)`.
    tenant_objects: Vec<(String, bool)>,
}

impl EntityCollector<'_> {
    fn is_tenant_key(&self, key: &PropertyKey) -> bool {
        key.static_name()
            .is_some_and(|name| name == self.column || name == self.relation)
    }

    /// Reads a `properties` object: does it declare the tenant column, is it
    /// nullable, and which constants does it spread.
    fn read_properties(&self, obj: &ObjectExpression, decl: &mut EntityDecl) {
        for property in &obj.properties {
            match property {
                ObjectPropertyKind::ObjectProperty(p) => {
                    let span = p.value.span();
                    let text = &self.source[span.start as usize..span.end as usize];
                    if self.is_tenant_key(&p.key) {
                        decl.has_tenant = true;
                        decl.nullable = text.contains(".nullable(");
                        decl.on_create = text.contains(".onCreate(");
                    }
                    if let Some(key) = p.key.static_name().as_ref().and_then(|k| k.as_str()) {
                        decl.pivots.extend(pivot_table(text, &decl.table, key));
                    }
                }
                ObjectPropertyKind::SpreadProperty(s) => {
                    if let Expression::Identifier(id) = peel(&s.argument) {
                        decl.spreads.push(id.name.to_string());
                    }
                }
            }
        }
    }
}

impl<'a> Visit<'a> for EntityCollector<'_> {
    fn visit_variable_declarator(&mut self, it: &VariableDeclarator<'a>) {
        if let (BindingPattern::BindingIdentifier(id), Some(init)) = (&it.id, &it.init) {
            let name = id.name.to_string();
            let definition = match peel(init) {
                Expression::CallExpression(call) => match &call.callee {
                    Expression::Identifier(callee)
                        if callee.name == "defineComplianceEntity"
                            || callee.name == "defineEntity" =>
                    {
                        call.arguments.first()
                    }
                    _ => None,
                },
                Expression::NewExpression(new) => match &new.callee {
                    Expression::Identifier(callee) if callee.name == "EntitySchema" => {
                        new.arguments.first()
                    }
                    _ => None,
                },
                Expression::ObjectExpression(obj) => {
                    let tenant = obj.properties.iter().find_map(|p| match p {
                        ObjectPropertyKind::ObjectProperty(p) if self.is_tenant_key(&p.key) => {
                            let span = p.value.span();
                            Some(self.source[span.start as usize..span.end as usize].to_string())
                        }
                        _ => None,
                    });
                    if let Some(text) = tenant {
                        self.tenant_objects
                            .push((name.clone(), text.contains(".onCreate(")));
                    }
                    None
                }
                _ => None,
            };
            if let Some(Argument::ObjectExpression(config)) = definition {
                let literal = |key: &str| match property(config, key).map(peel) {
                    Some(Expression::StringLiteral(s)) => s.value.as_str().map(str::to_string),
                    _ => None,
                };
                let table = literal("tableName")
                    .or_else(|| literal("name").map(|n| snake_case(&n)))
                    .unwrap_or_else(|| snake_case(&name));
                let mut decl = EntityDecl {
                    name,
                    table,
                    ..EntityDecl::default()
                };
                match property(config, "properties").map(peel) {
                    Some(Expression::ObjectExpression(properties)) => {
                        self.read_properties(properties, &mut decl);
                    }
                    Some(Expression::Identifier(shared)) => {
                        decl.spreads.push(shared.name.to_string());
                    }
                    _ => {}
                }
                self.entities.push(decl);
            }
        }
        walk_variable_declarator(self, it);
    }

    fn visit_class(&mut self, it: &Class<'a>) {
        let is_entity = it.decorators.iter().any(|d| {
            let span = d.span();
            self.source[span.start as usize..span.end as usize].starts_with("@Entity")
        });
        if let (true, Some(id)) = (is_entity, &it.id) {
            let table = it
                .decorators
                .iter()
                .find_map(|d| {
                    let span = d.span();
                    let text = &self.source[span.start as usize..span.end as usize];
                    let at = text.find("tableName:")?;
                    let rest = text[at + "tableName:".len()..].trim_start();
                    let quote = rest.chars().next().filter(|c| *c == '\'' || *c == '"')?;
                    let rest = &rest[1..];
                    Some(rest[..rest.find(quote)?].to_string())
                })
                .unwrap_or_else(|| snake_case(&id.name));
            let mut decl = EntityDecl {
                name: id.name.to_string(),
                table,
                ..EntityDecl::default()
            };
            for element in &it.body.body {
                if let ClassElement::PropertyDefinition(p) = element {
                    let decorators: String = p
                        .decorators
                        .iter()
                        .map(|d| {
                            let span = d.span();
                            &self.source[span.start as usize..span.end as usize]
                        })
                        .collect::<Vec<_>>()
                        .join(" ");
                    if self.is_tenant_key(&p.key) {
                        decl.has_tenant = true;
                        decl.nullable = p.optional || decorators.contains("nullable: true");
                        decl.on_create = decorators.contains("onCreate");
                    }
                    if let Some(key) = p.key.static_name().as_ref().and_then(|k| k.as_str()) {
                        decl.pivots
                            .extend(pivot_table(&decorators, &decl.table, key));
                    }
                }
            }
            self.entities.push(decl);
        }
        walk_class(self, it);
    }
}

/// The pivot table of a many-to-many relation declared as `text` (a property
/// builder or a decorator) on `key` of `table`: the `pivotTable` it names, or
/// MikroORM's default `<table>_<property>`. `None` for anything else.
fn pivot_table(text: &str, table: &str, key: &str) -> Option<String> {
    if !text.to_ascii_lowercase().contains("manytomany") {
        return None;
    }
    let named = Regex::new(r#"pivotTable\s*[(:]\s*['"]([\w.]+)['"]"#).expect("pivot pattern");
    let name = match named.captures(text) {
        Some(found) => found[1].to_string(),
        None => format!("{table}_{}", snake_case(key)),
    };
    Some(
        name.rsplit('.')
            .next()
            .unwrap_or(&name)
            .to_ascii_lowercase(),
    )
}

/// The tenant column a project configures: `setupTenantFilter(orm, { column:
/// 'x', relation: 'y' })`, or the framework default.
fn tenant_column(sources: &[(String, String)]) -> (String, String) {
    let column_re = Regex::new(r#"\bcolumn:\s*['"](\w+)['"]"#).expect("column pattern");
    let relation_re = Regex::new(r#"\brelation:\s*['"](\w+)['"]"#).expect("relation pattern");
    for (_, source) in sources {
        let Some(idx) = source.find("setupTenantFilter(") else {
            continue;
        };
        let code = strip_comments(&source[idx..]);
        let call = &code[..code.find(");").unwrap_or(code.len())];
        if let Some(column) = column_re.captures(call) {
            let column = column[1].to_string();
            let relation = relation_re
                .captures(call)
                .map(|c| c[1].to_string())
                .unwrap_or_else(|| column.trim_end_matches("Id").to_string());
            return (column, relation);
        }
    }
    (
        DEFAULT_TENANT_COLUMN.to_string(),
        DEFAULT_TENANT_COLUMN.trim_end_matches("Id").to_string(),
    )
}

/// Build one context per project from every project's sources. An entity
/// name resolves to the project's own declaration first; a name the project
/// does not declare falls back to another project's (a cross-module import).
pub(crate) fn build_contexts(
    projects: &BTreeMap<String, Vec<(String, String)>>,
    sanctioned_helpers: &BTreeSet<String>,
) -> BTreeMap<String, AccessContext> {
    struct Scanned {
        column: String,
        relation: String,
        entities: Vec<EntityDecl>,
        constants: HashMap<String, Option<String>>,
    }
    let mut scanned: BTreeMap<&str, Scanned> = BTreeMap::new();
    let mut tenant_objects: BTreeSet<String> = BTreeSet::new();
    let mut filled_objects: BTreeSet<String> = BTreeSet::new();
    let mut helpers = Helpers::default();
    for (project, sources) in projects {
        let (column, relation) = tenant_column(sources);
        let mut entities = Vec::new();
        let mut constants: HashMap<String, Option<String>> = HashMap::new();
        for (path, source) in sources {
            let declares_entity = ["defineComplianceEntity", "defineEntity", "EntitySchema"]
                .iter()
                .any(|marker| source.contains(marker))
                || source.contains("@Entity");
            let may_hold_sql = source.contains("const ") && !is_sanctioned_path(path);
            let may_hold_helpers =
                (source.contains("function") || source.contains("=>")) && !is_sanctioned_path(path);
            if !declares_entity
                && !may_hold_sql
                && !may_hold_helpers
                && !source.contains(column.as_str())
            {
                continue;
            }
            let allocator = Allocator::default();
            let parsed = Parser::new(
                &allocator,
                source,
                SourceType::default().with_typescript(true),
            )
            .parse();
            let mut collector = EntityCollector {
                source,
                column: &column,
                relation: &relation,
                ..EntityCollector::default()
            };
            collector.visit_program(&parsed.program);
            entities.extend(collector.entities);
            for (name, filled) in collector.tenant_objects {
                if filled {
                    filled_objects.insert(name.clone());
                }
                tenant_objects.insert(name);
            }
            if may_hold_sql || may_hold_helpers || declares_entity {
                let mut found = HelperCollector::new(source);
                found.visit_program(&parsed.program);
                helpers.merge(found, path);
            }
            if may_hold_sql {
                let mut strings = ConstantCollector {
                    constants: Constants::default(),
                };
                strings.visit_program(&parsed.program);
                for (name, text) in strings.constants.strings {
                    constants
                        .entry(name)
                        .and_modify(|existing| *existing = None)
                        .or_insert(text);
                }
            }
        }
        scanned.insert(
            project.as_str(),
            Scanned {
                column,
                relation,
                entities,
                constants,
            },
        );
    }

    let is_tenant = |decl: &EntityDecl| {
        decl.has_tenant || decl.spreads.iter().any(|s| tenant_objects.contains(s))
    };
    let pivot_tables: BTreeSet<String> = scanned
        .values()
        .flat_map(|s| s.entities.iter().flat_map(|e| e.pivots.iter().cloned()))
        .collect();
    let is_filled = |decl: &EntityDecl| {
        decl.on_create || decl.spreads.iter().any(|s| filled_objects.contains(s))
    };
    let binding_wrappers = helpers.binding_wrappers();
    let query_wrappers = helpers.query_wrappers();
    let tenant_tables: BTreeSet<String> = scanned
        .values()
        .flat_map(|s| {
            s.entities
                .iter()
                .filter(|d| is_tenant(d))
                .map(|e| e.table.clone())
        })
        .collect();
    let mut contexts = BTreeMap::new();
    for (project, own) in &scanned {
        let declared: BTreeSet<&str> = own.entities.iter().map(|e| e.name.as_str()).collect();
        let mut tenant: BTreeSet<String> = BTreeSet::new();
        let mut nullable: BTreeSet<String> = BTreeSet::new();
        let mut filled: BTreeSet<String> = BTreeSet::new();
        for decl in own.entities.iter().filter(|d| is_tenant(d)) {
            tenant.insert(decl.name.clone());
            if decl.nullable {
                nullable.insert(decl.name.clone());
            }
            if is_filled(decl) {
                filled.insert(decl.name.clone());
            }
        }
        let owns = !tenant.is_empty();
        for (other, theirs) in &scanned {
            if other == project {
                continue;
            }
            for decl in theirs.entities.iter().filter(|d| is_tenant(d)) {
                if !declared.contains(decl.name.as_str()) {
                    tenant.insert(decl.name.clone());
                    if decl.nullable {
                        nullable.insert(decl.name.clone());
                    }
                    if is_filled(decl) {
                        filled.insert(decl.name.clone());
                    }
                }
            }
        }
        let mut context = AccessContext::new(tenant, nullable, owns, &own.column, &own.relation);
        context.auto_filled = filled;
        context.pivot_tables = pivot_tables.clone();
        context.sanctioned_helpers = sanctioned_helpers.clone();
        context.allowed_helpers = helpers.allowed.clone();
        context.binding_wrappers = binding_wrappers.clone();
        context.query_wrappers = query_wrappers.clone();
        context.helper_files = helpers.files.clone();
        context.tenant_tables = tenant_tables.clone();
        context.sql_constants = own.constants.clone();
        contexts.insert(project.to_string(), context);
    }
    contexts
}

// ---------------------------------------------------------------------------
// Same-project helpers
// ---------------------------------------------------------------------------

/// What the project's functions say about themselves, for call sites to read.
#[derive(Default)]
struct Helpers {
    /// By name; `None` once two functions of one name disagree.
    binding: HashMap<String, Option<usize>>,
    query: HashMap<String, Option<usize>>,
    allowed: BTreeSet<String>,
    files: HashMap<String, BTreeSet<String>>,
}

impl Helpers {
    fn merge(&mut self, other: HelperCollector, file: &str) {
        for name in other
            .binding
            .keys()
            .chain(other.query.keys())
            .chain(other.allowed.iter())
        {
            self.files
                .entry(name.clone())
                .or_default()
                .insert(file.to_string());
        }
        for (target, found) in [
            (&mut self.binding, other.binding),
            (&mut self.query, other.query),
        ] {
            for (name, index) in found {
                target
                    .entry(name)
                    .and_modify(|existing| {
                        if *existing != Some(index) {
                            *existing = None;
                        }
                    })
                    .or_insert(Some(index));
            }
        }
        self.allowed.extend(other.allowed);
    }

    fn binding_wrappers(&self) -> HashMap<String, usize> {
        self.binding
            .iter()
            .filter_map(|(name, index)| Some((name.clone(), (*index)?)))
            .collect()
    }

    fn query_wrappers(&self) -> HashMap<String, usize> {
        self.query
            .iter()
            .filter_map(|(name, index)| Some((name.clone(), (*index)?)))
            .collect()
    }
}

struct FnFrame {
    name: Option<String>,
    params: Vec<String>,
}

/// Finds, in one file: functions that return `wrapEmWithTenantContext(<param>,
/// <tenant>)` (so a call binds the manager), functions that pass a parameter
/// to `<manager>.execute(…)` (a query helper), and functions whose declaration
/// carries an allow comment.
struct HelperCollector<'s> {
    source: &'s str,
    lines: Vec<&'s str>,
    binding: HashMap<String, usize>,
    query: HashMap<String, usize>,
    allowed: BTreeSet<String>,
    frames: Vec<FnFrame>,
    pending_name: Option<(String, Span)>,
}

impl<'s> HelperCollector<'s> {
    fn new(source: &'s str) -> Self {
        Self {
            source,
            lines: source.lines().collect(),
            binding: HashMap::new(),
            query: HashMap::new(),
            allowed: BTreeSet::new(),
            frames: Vec::new(),
            pending_name: None,
        }
    }

    fn line_of(&self, offset: u32) -> usize {
        self.source[..(offset as usize).min(self.source.len())]
            .matches('\n')
            .count()
    }

    fn enter(&mut self, params: &FormalParameters, span: Span, name: Option<String>) {
        // Only functions declared at the top of a file are known by name
        // across the project; a closure named `execute` inside another
        // function is that function's own.
        let top_level = self.frames.is_empty();
        let name = name.filter(|_| top_level);
        let named = name.or_else(|| {
            self.pending_name
                .take()
                .filter(|_| top_level)
                .map(|(name, declared)| {
                    let line = self.line_of(declared.start);
                    if allow_in(&self.lines, line, line).is_some() {
                        self.allowed.insert(name.clone());
                    }
                    name
                })
        });
        if let Some(name) = &named {
            let line = self.line_of(span.start);
            if allow_in(&self.lines, line, line).is_some() {
                self.allowed.insert(name.clone());
            }
        }
        let mut names = Vec::new();
        for param in &params.items {
            let mut bound = Vec::new();
            bound_names(&param.pattern, &mut bound);
            // One name per position; a destructured parameter holds the slot.
            names.push(bound.into_iter().next().unwrap_or_default());
        }
        self.frames.push(FnFrame {
            name: named,
            params: names,
        });
    }

    fn param_index(&self, name: &str) -> Option<(usize, &str)> {
        let frame = self.frames.last()?;
        let index = frame.params.iter().position(|p| p == name)?;
        Some((index, frame.name.as_deref()?))
    }

    /// `wrapEmWithTenantContext(<param>, <not nullish>)` as a returned value.
    fn note_returned(&mut self, value: &Expression) {
        let Some(wrap) = call(peel(value)) else {
            return;
        };
        if !matches!(peel(&wrap.callee), Expression::Identifier(id) if id.name == "wrapEmWithTenantContext")
        {
            return;
        }
        let em = wrap.arguments.first().and_then(Argument::as_expression);
        let tenant = wrap.arguments.get(1).and_then(Argument::as_expression);
        let (Some(Expression::Identifier(em)), Some(tenant)) = (em.map(peel), tenant) else {
            return;
        };
        if is_nullish(tenant) {
            return;
        }
        if let Some((index, name)) = self.param_index(em.name.as_str()) {
            let name = name.to_string();
            self.binding.insert(name, index);
        }
    }
}

impl<'a> Visit<'a> for HelperCollector<'_> {
    fn visit_variable_declarator(&mut self, it: &VariableDeclarator<'a>) {
        if let (BindingPattern::BindingIdentifier(id), Some(init)) = (&it.id, &it.init)
            && matches!(
                peel(init),
                Expression::ArrowFunctionExpression(_) | Expression::FunctionExpression(_)
            )
        {
            self.pending_name = Some((id.name.to_string(), it.span));
        }
        walk_variable_declarator(self, it);
        self.pending_name = None;
    }

    fn visit_function(&mut self, it: &Function<'a>, flags: ScopeFlags) {
        let name = it.id.as_ref().map(|id| id.name.to_string());
        self.enter(&it.params, it.span, name);
        walk_function(self, it, flags);
        self.frames.pop();
    }

    fn visit_arrow_function_expression(&mut self, it: &ArrowFunctionExpression<'a>) {
        self.enter(&it.params, it.span, None);
        if let Some(body) = it.body.as_expression() {
            self.note_returned(body);
        }
        walk_arrow_function_expression(self, it);
        self.frames.pop();
    }

    fn visit_return_statement(&mut self, it: &ReturnStatement<'a>) {
        if let Some(value) = &it.argument {
            self.note_returned(value);
        }
        walk_return_statement(self, it);
    }

    fn visit_call_expression(&mut self, c: &CallExpression<'a>) {
        if let Some((object, method)) = member(peel(&c.callee))
            && matches!(method, "execute" | "raw")
            && let Some(Expression::Identifier(statement)) = c
                .arguments
                .first()
                .and_then(Argument::as_expression)
                .map(peel)
            // A helper that runs the statement on a super admin context is the
            // declared cross-tenant path itself: its call sites are not read.
            && !{
                let text = object.span();
                let text = &self.source[text.start as usize..text.end as usize];
                text.contains("SuperAdmin") || text.contains("superAdmin")
            }
            && let Some(root) = root_identifier(object)
            && self.param_index(root).is_some()
            && let Some((index, name)) = self.param_index(statement.name.as_str())
        {
            let name = name.to_string();
            self.query.insert(name, index);
        }
        walk_call_expression(self, c);
    }
}

/// The identifier a chain of member accesses and calls starts from:
/// `em` in `em.getConnection().execute`, `em` in `getSuperAdminContext(em)`.
fn root_identifier<'b>(expr: &'b Expression) -> Option<&'b str> {
    match peel(expr) {
        Expression::Identifier(id) => Some(id.name.as_str()),
        other => {
            if let Some((object, _)) = member(other) {
                return root_identifier(object);
            }
            let c = call(other)?;
            match peel(&c.callee) {
                Expression::Identifier(_) => c
                    .arguments
                    .first()
                    .and_then(Argument::as_expression)
                    .and_then(root_identifier),
                callee => member(callee).and_then(|(object, _)| root_identifier(object)),
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Expression helpers
// ---------------------------------------------------------------------------

/// Look through parentheses, TypeScript casts and `await`.
fn peel<'b, 'a>(mut expr: &'b Expression<'a>) -> &'b Expression<'a> {
    loop {
        let inner = expr.get_inner_expression();
        match inner {
            Expression::AwaitExpression(awaited) => expr = &awaited.argument,
            _ => return inner,
        }
    }
}

fn property<'b, 'a>(obj: &'b ObjectExpression<'a>, name: &str) -> Option<&'b Expression<'a>> {
    obj.properties.iter().find_map(|p| match p {
        ObjectPropertyKind::ObjectProperty(p) => {
            (p.key.static_name().is_some_and(|key| key == name)).then_some(&p.value)
        }
        ObjectPropertyKind::SpreadProperty(_) => None,
    })
}

/// The tables a statement names after `from`, `join`, `update`, `into` or
/// `table`, lower-cased, without schema or quotes. A table written as
/// `${…}` comes back as `${}`, which no entity declares. A `from` that
/// follows `distinct`/`extract(… from …)` and names a column reads as a
/// table this check does not know, which errs toward reporting.
fn statement_tables(text: &str) -> BTreeSet<String> {
    let pattern = Regex::new(
        r#"(?i)\b(?:from|join|update|into|table)\s+(?:only\s+)?((?:"?\w+"?\.)?"?(?:\$\{\}|\w+)"?)"#,
    )
    .expect("table pattern");
    // `with name as (…)` introduces a name that is not a table.
    let ctes: BTreeSet<String> = Regex::new(r"(?i)(?:\bwith|,)\s+(\w+)\s+as\s*\(")
        .expect("cte pattern")
        .captures_iter(text)
        .map(|c| c[1].to_ascii_lowercase())
        .collect();
    pattern
        .captures_iter(text)
        .map(|c| {
            let name = c[1].replace('"', "");
            name.rsplit('.')
                .next()
                .unwrap_or(&name)
                .to_ascii_lowercase()
        })
        .filter(|name| {
            !ctes.contains(name)
                && !matches!(
                    name.as_str(),
                    "select" | "set" | "unnest" | "lateral" | "generate_series" | "values"
                )
        })
        .collect()
}

fn has_spread(obj: &ObjectExpression) -> bool {
    obj.properties
        .iter()
        .any(|p| matches!(p, ObjectPropertyKind::SpreadProperty(_)))
}

/// `object.property` (also through `?.`), as the object and the name.
fn member<'b, 'a>(expr: &'b Expression<'a>) -> Option<(&'b Expression<'a>, &'b str)> {
    match expr {
        Expression::StaticMemberExpression(m) => Some((&m.object, m.property.name.as_str())),
        Expression::ChainExpression(chain) => match &chain.expression {
            oxc_ast::ast::ChainElement::StaticMemberExpression(m) => {
                Some((&m.object, m.property.name.as_str()))
            }
            _ => None,
        },
        _ => None,
    }
}

fn call<'b, 'a>(expr: &'b Expression<'a>) -> Option<&'b CallExpression<'a>> {
    match expr {
        Expression::CallExpression(c) => Some(c),
        Expression::ChainExpression(chain) => match &chain.expression {
            oxc_ast::ast::ChainElement::CallExpression(c) => Some(c),
            _ => None,
        },
        _ => None,
    }
}

/// `''`, `"  "`, an empty template: a tenant that is no tenant.
fn is_blank_string(expr: &Expression) -> bool {
    match peel(expr) {
        Expression::StringLiteral(s) => s.value.as_str().is_some_and(|v| v.trim().is_empty()),
        Expression::TemplateLiteral(t) => {
            t.expressions.is_empty() && t.quasis.iter().all(|q| q.value.raw.trim().is_empty())
        }
        _ => false,
    }
}

fn is_nullish(expr: &Expression) -> bool {
    match peel(expr) {
        Expression::NullLiteral(_) => true,
        Expression::Identifier(id) => id.name == "undefined",
        _ => false,
    }
}

/// `orm`, `Orm`, `mikroOrm`, `this.orm`: named as the ORM. (`platform` and
/// `form` end in the same letters and are not.)
fn is_orm_name(name: &str) -> bool {
    name == "orm" || name.ends_with("Orm") || name.ends_with("ORM")
}

fn is_manager_name(name: &str) -> bool {
    name == "em"
        || name.ends_with("Em")
        || name == "entityManager"
        || name.ends_with("EntityManager")
        || name == "manager"
}

/// A manager, or a connection or SQL client below it, by its name.
fn is_sql_receiver_name(name: &str) -> bool {
    is_manager_name(name)
        || matches!(name, "connection" | "conn" | "knex" | "driver")
        || name.ends_with("Connection")
        || name.ends_with("Knex")
}

fn bound_names(pattern: &BindingPattern, out: &mut Vec<String>) {
    match pattern {
        BindingPattern::BindingIdentifier(id) => out.push(id.name.to_string()),
        BindingPattern::ObjectPattern(obj) => {
            for p in &obj.properties {
                bound_names(&p.value, out);
            }
            if let Some(rest) = &obj.rest {
                bound_names(&rest.argument, out);
            }
        }
        BindingPattern::ArrayPattern(arr) => {
            for element in arr.elements.iter().flatten() {
                bound_names(element, out);
            }
            if let Some(rest) = &arr.rest {
                bound_names(&rest.argument, out);
            }
        }
        BindingPattern::AssignmentPattern(assign) => bound_names(&assign.left, out),
    }
}

// ---------------------------------------------------------------------------
// The scan
// ---------------------------------------------------------------------------

/// What a value is, as far as this file shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Nothing known: a parameter, an injected manager, a call result. Taken
    /// to be the request's bound manager.
    Unknown,
    /// The ORM itself.
    Orm,
    /// The ORM's global manager or a fork of it, with no tenant bound.
    Unbound,
    /// Bound in this file (`wrapEmWithTenantContext`, `setFilterParams`).
    Bound,
    /// From `getSuperAdminContext`: the declared cross-tenant path, which the
    /// `super-admin-read` rule reports on its own.
    Sanctioned,
    /// A connection, driver or SQL builder taken from a manager.
    Raw { sanctioned: bool },
}

#[derive(Default)]
struct Scope {
    vars: HashMap<String, Kind>,
    /// Variables holding a tenant-scoped entity instance created here.
    instances: HashSet<String>,
    /// Where each variable was declared, for an allow on its declaration.
    origins: HashMap<String, Span>,
    /// `const sql = <readable statement>` and `const where = [<fragments>]`.
    texts: HashMap<String, Option<String>>,
    arrays: HashMap<String, Vec<String>>,
    /// `const sql = cond ? 'a' : 'b'`: every statement the name can hold.
    variants: HashMap<String, Vec<String>>,
    name: Option<String>,
    span: Option<Span>,
}

enum Filters {
    Kept,
    /// `filters: false`: every filter, the tenant one included.
    Off,
    /// `filters: { tenant: false }`.
    TenantOff,
    Dynamic,
}

#[derive(Default)]
struct Constants {
    /// `const NAME = '<text>'`, for statements passed by name. A name bound
    /// twice in a file is dropped: which one a call sees is not knowable here.
    strings: HashMap<String, Option<String>>,
    /// Object constants whose `filters` switch the tenant filter off.
    filters_off: HashSet<String>,
}

struct ConstantCollector {
    constants: Constants,
}

impl<'a> Visit<'a> for ConstantCollector {
    fn visit_variable_declarator(&mut self, it: &VariableDeclarator<'a>) {
        if let (BindingPattern::BindingIdentifier(id), Some(init)) = (&it.id, &it.init) {
            let name = id.name.to_string();
            match peel(init) {
                Expression::ObjectExpression(obj) => {
                    if matches!(
                        object_filters(obj, &self.constants.filters_off),
                        Filters::Off | Filters::TenantOff
                    ) {
                        self.constants.filters_off.insert(name);
                    }
                }
                other => {
                    if let Some(text) = literal_text(other, &HashMap::new(), &HashMap::new()) {
                        self.constants
                            .strings
                            .entry(name)
                            .and_modify(|existing| *existing = None)
                            .or_insert(Some(text));
                    }
                }
            }
        }
        walk_variable_declarator(self, it);
    }
}

/// The text of a statement written as a literal: a string, a template (each
/// `${…}` kept as `${}`, except a constant fragment, which reads as its text,
/// and `<array of fragments>.join(…)`, which reads as the fragments it can
/// see), a concatenation of those, or a constant naming one.
fn literal_text(
    expr: &Expression,
    strings: &HashMap<String, Option<String>>,
    arrays: &HashMap<String, Vec<String>>,
) -> Option<String> {
    match peel(expr) {
        Expression::StringLiteral(s) => s.value.as_str().map(str::to_string),
        Expression::TemplateLiteral(t) => {
            let mut text = String::new();
            for (index, quasi) in t.quasis.iter().enumerate() {
                if index > 0 {
                    let known = match t.expressions.get(index - 1).map(peel) {
                        Some(Expression::Identifier(id)) => {
                            strings.get(id.name.as_str()).cloned().flatten()
                        }
                        Some(other) => joined_fragments(other, strings, arrays),
                        None => None,
                    };
                    text.push_str(known.as_deref().unwrap_or("${}"));
                }
                text.push_str(quasi.value.raw.as_str());
            }
            Some(text)
        }
        Expression::TaggedTemplateExpression(tagged) => {
            let mut text = String::new();
            for (index, quasi) in tagged.quasi.quasis.iter().enumerate() {
                if index > 0 {
                    text.push_str("${}");
                }
                text.push_str(quasi.value.raw.as_str());
            }
            Some(text)
        }
        Expression::BinaryExpression(binary) if binary.operator.as_str() == "+" => Some(format!(
            "{}{}",
            literal_text(&binary.left, strings, arrays)?,
            literal_text(&binary.right, strings, arrays)?
        )),
        Expression::Identifier(id) => strings.get(id.name.as_str()).cloned().flatten(),
        _ => None,
    }
}

/// Every text a statement expression can be: one for a literal, both for a
/// ternary or `a ?? b` / `a || b` of literals. `None` when any branch is not
/// readable.
fn literal_texts(
    expr: &Expression,
    strings: &HashMap<String, Option<String>>,
    arrays: &HashMap<String, Vec<String>>,
    variants: &HashMap<String, Vec<String>>,
) -> Option<Vec<String>> {
    match peel(expr) {
        Expression::ConditionalExpression(c) => {
            let mut texts = literal_texts(&c.consequent, strings, arrays, variants)?;
            texts.extend(literal_texts(&c.alternate, strings, arrays, variants)?);
            Some(texts)
        }
        Expression::LogicalExpression(l) => {
            let mut texts = literal_texts(&l.left, strings, arrays, variants)?;
            texts.extend(literal_texts(&l.right, strings, arrays, variants)?);
            Some(texts)
        }
        // `const sql = cond ? A : B` then `execute(sql)`: both are run.
        Expression::Identifier(id) if variants.contains_key(id.name.as_str()) => {
            variants.get(id.name.as_str()).cloned()
        }
        other => literal_text(other, strings, arrays).map(|text| vec![text]),
    }
}

/// The readable string elements of an array expression, an array constant,
/// or either one filtered.
fn fragments(
    expr: &Expression,
    strings: &HashMap<String, Option<String>>,
    arrays: &HashMap<String, Vec<String>>,
) -> Option<Vec<String>> {
    match peel(expr) {
        Expression::ArrayExpression(items) => Some(
            items
                .elements
                .iter()
                .filter_map(|item| literal_text(item.as_expression()?, strings, arrays))
                .collect(),
        ),
        Expression::Identifier(id) => arrays.get(id.name.as_str()).cloned(),
        other => {
            let c = call(other)?;
            let (object, method) = member(peel(&c.callee))?;
            matches!(method, "filter" | "flat" | "slice")
                .then(|| fragments(object, strings, arrays))?
        }
    }
}

/// `<fragments>.join(' and ')` as the fragments joined.
fn joined_fragments(
    expr: &Expression,
    strings: &HashMap<String, Option<String>>,
    arrays: &HashMap<String, Vec<String>>,
) -> Option<String> {
    let c = call(expr)?;
    let (object, method) = member(peel(&c.callee))?;
    if method != "join" {
        return None;
    }
    let separator = match c
        .arguments
        .first()
        .and_then(Argument::as_expression)
        .map(peel)
    {
        Some(Expression::StringLiteral(s)) => s.value.as_str().unwrap_or(",").to_string(),
        _ => ",".to_string(),
    };
    Some(fragments(object, strings, arrays)?.join(&separator))
}

/// What a `filters` value does to the tenant filter.
fn filters_value(value: &Expression) -> Filters {
    match peel(value) {
        Expression::BooleanLiteral(b) => {
            if b.value {
                Filters::Kept
            } else {
                Filters::Off
            }
        }
        Expression::ArrayExpression(_) => Filters::Kept,
        Expression::Identifier(id) if id.name == "undefined" => Filters::Kept,
        Expression::ObjectExpression(obj) => {
            for p in &obj.properties {
                let ObjectPropertyKind::ObjectProperty(p) = p else {
                    continue;
                };
                let names_tenant = if p.computed {
                    matches!(
                        p.key.as_expression().map(peel),
                        Some(Expression::Identifier(id)) if id.name == TENANT_FILTER_CONST
                    ) || matches!(
                        p.key.as_expression().map(peel),
                        Some(Expression::StringLiteral(s)) if s.value == TENANT_FILTER_NAME
                    )
                } else {
                    p.key
                        .static_name()
                        .is_some_and(|key| key == TENANT_FILTER_NAME)
                };
                if !names_tenant {
                    continue;
                }
                return match peel(&p.value) {
                    Expression::BooleanLiteral(b) if b.value => Filters::Kept,
                    Expression::ObjectExpression(_) => Filters::Kept,
                    Expression::BooleanLiteral(_) => Filters::TenantOff,
                    _ => Filters::Dynamic,
                };
            }
            Filters::Kept
        }
        _ => Filters::Dynamic,
    }
}

/// What an options object does to the tenant filter.
fn object_filters(obj: &ObjectExpression, filters_off: &HashSet<String>) -> Filters {
    for p in &obj.properties {
        match p {
            ObjectPropertyKind::ObjectProperty(p) => {
                if p.key.static_name().is_some_and(|key| key == "filters") {
                    return filters_value(&p.value);
                }
            }
            ObjectPropertyKind::SpreadProperty(s) => {
                if let Expression::Identifier(id) = peel(&s.argument)
                    && filters_off.contains(id.name.as_str())
                {
                    return Filters::Off;
                }
            }
        }
    }
    Filters::Kept
}

/// What the scopes in view say about statement text: string values, arrays of
/// fragments, and names that hold one of several statements.
type Visible = (
    HashMap<String, Option<String>>,
    HashMap<String, Vec<String>>,
    HashMap<String, Vec<String>>,
);

struct AccessVisitor<'s> {
    source: &'s str,
    lines: Vec<&'s str>,
    file: &'s str,
    ctx: &'s AccessContext,
    constants: Constants,
    scopes: Vec<Scope>,
    /// `this.<name>` by what was assigned to it.
    fields: HashMap<String, Kind>,
    /// Functions (and `this.` methods) that return an unbound manager.
    unbound_functions: HashSet<String>,
    /// Where `this.<field>` was set, and where each such function is declared.
    field_origins: HashMap<String, Span>,
    fn_origins: HashMap<String, Span>,
    /// Names this file imports.
    imported: HashSet<String>,
    statements: Vec<Span>,
    pending_name: Option<String>,
    seen: HashSet<(&'static str, usize)>,
    findings: Vec<TenancyFinding>,
    exemptions: Vec<TenancyExemption>,
}

impl<'s> AccessVisitor<'s> {
    fn line_index(&self, offset: u32) -> usize {
        self.source[..(offset as usize).min(self.source.len())]
            .matches('\n')
            .count()
    }

    fn text(&self, span: Span) -> &'s str {
        &self.source[span.start as usize..span.end as usize]
    }

    /// Record a finding at `span`, unless an allow comment covers it: on any
    /// line of the statement it sits in, on the comment lines directly above
    /// that statement, or above the declaration of the manager it was reached
    /// through (`holder`), which covers every use of that manager.
    fn report(
        &mut self,
        rule: &'static str,
        severity: TenancySeverity,
        span: Span,
        message: &'static str,
    ) {
        self.report_held(rule, severity, span, None, message);
    }

    fn report_held(
        &mut self,
        rule: &'static str,
        severity: TenancySeverity,
        span: Span,
        holder: Option<Span>,
        message: &'static str,
    ) {
        let index = self.line_index(span.start);
        if !self.seen.insert((rule, index)) {
            return;
        }
        let sanctioned = self
            .scopes
            .iter()
            .filter_map(|scope| scope.name.as_deref())
            .find(|name| self.ctx.sanctioned_helpers.contains(*name))
            .map(str::to_string);
        if let Some(name) = sanctioned {
            self.exemptions.push(TenancyExemption {
                rule,
                file: self.file.to_string(),
                line: index + 1,
                allow_line: 0,
                reason: format!(
                    "{name} is a sanctioned helper ([compliance.tenancy] sanctioned-helpers)"
                ),
            });
            return;
        }
        let statement = self
            .statements
            .last()
            .map(|span| self.line_index(span.start))
            .unwrap_or(index)
            .min(index);
        let end = self
            .line_index(span.end.saturating_sub(1).max(span.start))
            .max(index);
        let allowed = allow_in(&self.lines, statement, end).or_else(|| {
            holder.and_then(|declared| {
                let line = self.line_index(declared.start);
                allow_in(&self.lines, line, line)
            })
        });
        if let Some((allow, reason)) = allowed {
            self.exemptions.push(TenancyExemption {
                rule,
                file: self.file.to_string(),
                line: index + 1,
                allow_line: allow + 1,
                reason: reason_text(reason),
            });
            return;
        }
        self.findings.push(TenancyFinding {
            severity,
            rule,
            file: self.file.to_string(),
            line: index + 1,
            snippet: self
                .lines
                .get(index)
                .map(|l| l.trim().chars().take(140).collect())
                .unwrap_or_default(),
            message,
            pending_since: None,
        });
    }

    /// Where the manager `expr` is held was declared: the variable, parameter,
    /// `this.` field or function it comes from, looking through forks and
    /// member accesses.
    fn holder_of(&self, expr: &Expression) -> Option<Span> {
        let expr = peel(expr);
        if let Expression::Identifier(id) = expr {
            return self
                .scopes
                .iter()
                .rev()
                .find_map(|scope| scope.origins.get(id.name.as_str()).copied());
        }
        if let Some((object, name)) = member(expr) {
            if matches!(peel(object), Expression::ThisExpression(_)) {
                return self.field_origins.get(name).copied();
            }
            return self.holder_of(object);
        }
        let c = call(expr)?;
        match peel(&c.callee) {
            Expression::Identifier(id) => self.fn_origins.get(id.name.as_str()).copied(),
            callee => {
                let (object, method) = member(callee)?;
                if matches!(peel(object), Expression::ThisExpression(_)) {
                    self.fn_origins.get(&format!("this.{method}")).copied()
                } else {
                    self.holder_of(object)
                }
            }
        }
    }

    /// The strings and arrays of fragments the scopes in view hold.
    fn visible(&self) -> Visible {
        let mut strings = self.constants.strings.clone();
        let mut arrays = HashMap::new();
        let mut variants: HashMap<String, Vec<String>> = HashMap::new();
        for scope in &self.scopes {
            for (name, text) in &scope.texts {
                strings.insert(name.clone(), text.clone());
                variants.remove(name);
            }
            for (name, items) in &scope.arrays {
                arrays.insert(name.clone(), items.clone());
            }
            for (name, texts) in &scope.variants {
                variants.insert(name.clone(), texts.clone());
            }
        }
        (strings, arrays, variants)
    }

    fn lookup(&self, name: &str) -> Option<Kind> {
        self.scopes
            .iter()
            .rev()
            .find_map(|scope| scope.vars.get(name).copied())
    }

    fn declare(&mut self, name: String, kind: Kind) {
        if let Some(scope) = self.scopes.last_mut() {
            scope.vars.insert(name, kind);
        }
    }

    fn assign(&mut self, name: &str, kind: Kind) {
        for scope in self.scopes.iter_mut().rev() {
            if let Some(existing) = scope.vars.get_mut(name) {
                *existing = kind;
                return;
            }
        }
        self.declare(name.to_string(), kind);
    }

    fn is_instance(&self, name: &str) -> bool {
        self.scopes
            .iter()
            .rev()
            .any(|scope| scope.instances.contains(name))
    }

    fn is_tenant_entity(&self, expr: &Expression) -> Option<&'s str> {
        match peel(expr) {
            Expression::Identifier(id) => self
                .ctx
                .tenant_entities
                .get(id.name.as_str())
                .map(String::as_str),
            _ => None,
        }
    }

    fn annotated_as_orm(&self, annotation: Option<Span>) -> bool {
        annotation.is_some_and(|span| self.text(span).contains("MikroORM"))
    }

    fn name_kind(name: &str) -> Kind {
        if is_orm_name(name) {
            Kind::Orm
        } else {
            Kind::Unknown
        }
    }

    fn classify(&self, expr: &Expression) -> Kind {
        let expr = peel(expr);
        match expr {
            Expression::Identifier(id) => self
                .lookup(id.name.as_str())
                .unwrap_or_else(|| Self::name_kind(id.name.as_str())),
            Expression::ConditionalExpression(c) => {
                self.either(self.classify(&c.consequent), self.classify(&c.alternate))
            }
            Expression::LogicalExpression(l) => {
                self.either(self.classify(&l.left), self.classify(&l.right))
            }
            Expression::NewExpression(new) => match &new.callee {
                Expression::Identifier(id) if id.name == "MikroORM" => Kind::Orm,
                _ => Kind::Unknown,
            },
            _ => {
                if let Some((object, name)) = member(expr) {
                    if matches!(peel(object), Expression::ThisExpression(_)) {
                        return self
                            .fields
                            .get(name)
                            .copied()
                            .unwrap_or_else(|| Self::name_kind(name));
                    }
                    return match (self.classify(object), name) {
                        (Kind::Orm, "em") => Kind::Unbound,
                        (Kind::Unknown, name) if is_orm_name(name) => Kind::Orm,
                        _ => Kind::Unknown,
                    };
                }
                match call(expr) {
                    Some(c) => self.classify_call(c),
                    None => Kind::Unknown,
                }
            }
        }
    }

    fn either(&self, a: Kind, b: Kind) -> Kind {
        if a == Kind::Unbound || b == Kind::Unbound {
            Kind::Unbound
        } else if a == b {
            a
        } else {
            Kind::Unknown
        }
    }

    fn classify_call(&self, c: &CallExpression) -> Kind {
        let first = c.arguments.first().and_then(Argument::as_expression);
        if let Expression::Identifier(id) = peel(&c.callee) {
            return match id.name.as_str() {
                "wrapEmWithTenantContext" => {
                    let tenant = c.arguments.get(1).and_then(Argument::as_expression);
                    match tenant {
                        Some(tenant) if !is_nullish(tenant) => Kind::Bound,
                        _ => first.map_or(Kind::Unknown, |em| self.classify(em)),
                    }
                }
                // `getSuperAdminContext` and an application's own helpers named
                // for it: the declared cross-tenant path.
                name if name.contains("SuperAdmin") || name.contains("superAdmin") => {
                    Kind::Sanctioned
                }
                // The application's declared cross-tenant helpers, and its own
                // wrappers that bind a manager to a tenant.
                name if self.ctx.sanctioned_helpers.contains(name) => Kind::Sanctioned,
                name if self.ctx.binding_wrappers.contains_key(name) && self.knows_helper(name) => {
                    Kind::Bound
                }
                name if self.unbound_functions.contains(name) => Kind::Unbound,
                _ => Kind::Unknown,
            };
        }
        let Some((object, method)) = member(peel(&c.callee)) else {
            return Kind::Unknown;
        };
        if matches!(peel(object), Expression::ThisExpression(_))
            && self.unbound_functions.contains(&format!("this.{method}"))
        {
            return Kind::Unbound;
        }
        match method {
            "fork" => match self.classify(object) {
                Kind::Unbound => Kind::Unbound,
                Kind::Sanctioned => Kind::Sanctioned,
                _ => Kind::Unknown,
            },
            "init" => match peel(object) {
                Expression::Identifier(id) if id.name == "MikroORM" => Kind::Orm,
                _ => Kind::Unknown,
            },
            "resolve" => match first.map(peel) {
                Some(Expression::StringLiteral(s)) if s.value.as_str().is_some_and(is_orm_name) => {
                    Kind::Orm
                }
                Some(token) => match member(token) {
                    Some((_, name)) if is_orm_name(name) => Kind::Orm,
                    _ => Kind::Unknown,
                },
                None => Kind::Unknown,
            },
            method if RAW_HANDLES.contains(&method) => Kind::Raw {
                sanctioned: self.classify(object) == Kind::Sanctioned,
            },
            _ => Kind::Unknown,
        }
    }

    // -- rules --------------------------------------------------------------

    /// `filters: false`, `filters: { tenant: false }`, an options constant or
    /// spread that says so, or a `filters` value that is not a literal.
    fn check_filters(&mut self, c: &CallExpression, options_from: usize) {
        for argument in c.arguments.iter().skip(options_from) {
            let state = match argument.as_expression().map(peel) {
                Some(Expression::ObjectExpression(obj)) => {
                    object_filters(obj, &self.constants.filters_off)
                }
                Some(Expression::Identifier(id))
                    if self.constants.filters_off.contains(id.name.as_str()) =>
                {
                    Filters::Off
                }
                _ => Filters::Kept,
            };
            match state {
                Filters::Kept => {}
                // The tenant filter is off but the query names the tenant
                // itself, with a value: `{ organizationId: org }` fences it to
                // that organization's rows. (`filters: false` also drops the
                // other filters, so it stays a finding.)
                Filters::TenantOff if self.names_bound_tenant(c, options_from) => {}
                Filters::Off | Filters::TenantOff => self.report(
                    RULE_TENANT_FILTER_OFF,
                    TenancySeverity::Error,
                    c.span,
                    MSG_FILTER_OFF,
                ),
                Filters::Dynamic => self.report(
                    RULE_TENANT_FILTER_OFF,
                    TenancySeverity::Error,
                    c.span,
                    MSG_FILTER_DYNAMIC,
                ),
            }
        }
    }

    /// Does a query's `where` (an object literal argument, or its `where`
    /// key) name the tenant column with a value: not null, undefined, blank,
    /// or an operator other than equality?
    fn names_bound_tenant(&self, c: &CallExpression, from: usize) -> bool {
        let bound = |value: &Expression| match peel(value) {
            Expression::ObjectExpression(operators) => {
                !operators.properties.is_empty()
                    && operators.properties.iter().all(|p| match p {
                        ObjectPropertyKind::ObjectProperty(p) => p
                            .key
                            .static_name()
                            .is_some_and(|key| key == "$eq" || key == "$in"),
                        ObjectPropertyKind::SpreadProperty(_) => false,
                    })
            }
            other => !is_nullish(other) && !is_blank_string(other),
        };
        let names = |obj: &ObjectExpression| {
            property(obj, &self.ctx.column)
                .or_else(|| property(obj, &self.ctx.relation))
                .is_some_and(bound)
        };
        c.arguments
            .iter()
            .skip(from)
            .any(|argument| match argument.as_expression().map(peel) {
                Some(Expression::ObjectExpression(obj)) => {
                    names(obj)
                        || matches!(
                            property(obj, "where").map(peel),
                            Some(Expression::ObjectExpression(inner)) if names(inner)
                        )
                }
                _ => false,
            })
    }

    /// The row an insert writes: a blank tenant, or (for an object written
    /// out in full, with no spread) no tenant column at all. A nullable
    /// tenant column makes a row with no tenant a deliberate global row.
    fn check_written_row(&mut self, entity: &str, data: &Expression, offset: Span) {
        match peel(data) {
            Expression::ArrayExpression(rows) => {
                for row in &rows.elements {
                    if let Some(row) = row.as_expression() {
                        self.check_written_row(entity, row, offset);
                    }
                }
            }
            Expression::ObjectExpression(obj) => {
                let nullable = self.ctx.nullable_tenant.contains(entity);
                let filled = self.ctx.auto_filled.contains(entity);
                let value =
                    property(obj, &self.ctx.column).or_else(|| property(obj, &self.ctx.relation));
                // `{ organizationId }` shorthand reads as a value like any other.
                match value {
                    Some(value)
                        if is_blank_string(value)
                            || (!nullable && !filled && is_nullish(value)) =>
                    {
                        self.report(
                            RULE_BLANK_TENANT_WRITE,
                            TenancySeverity::Error,
                            offset,
                            MSG_BLANK_TENANT,
                        );
                    }
                    Some(_) => {}
                    // `.onCreate(...)` on the column fills it in when it is left out.
                    None if !nullable && !filled && !has_spread(obj) => self.report(
                        RULE_BLANK_TENANT_WRITE,
                        TenancySeverity::Error,
                        offset,
                        MSG_MISSING_TENANT,
                    ),
                    None => {}
                }
            }
            _ => {}
        }
    }

    /// A query builder applies no filter unless `applyFilters()` is called.
    /// It passes when the statement that builds it calls that or names the
    /// tenant column; a builder kept in a variable passes when any statement
    /// of the function that uses the variable does.
    fn check_query_builder(&mut self, c: &CallExpression) {
        let Some(statement) = self.statements.last().copied() else {
            return;
        };
        let statement_text = strip_comments(self.text(statement));
        let scoped =
            |text: &str| text.contains("applyFilters(") || self.ctx.names_tenant.is_match(text);
        if scoped(&statement_text) {
            return;
        }
        let declared = Regex::new(r"^(?:const|let|var)\s+(\w+)\s*[=:]")
            .expect("declaration pattern")
            .captures(&statement_text)
            .map(|c| c[1].to_string());
        if let (Some(name), Some(function)) = (
            declared,
            self.scopes.iter().rev().find_map(|scope| scope.span),
        ) {
            let body = strip_comments(self.text(function));
            let uses =
                Regex::new(&format!(r"\b{}\b[^;]*", regex::escape(&name))).expect("usage pattern");
            if uses.find_iter(&body).any(|m| scoped(m.as_str())) {
                return;
            }
        }
        self.report(
            RULE_TENANT_FILTER_OFF,
            TenancySeverity::Error,
            c.span,
            MSG_QUERY_BUILDER,
        );
    }

    /// A raw statement passes when its text is readable here (every branch of
    /// a ternary of literals) and each text either compares the tenant column
    /// to a bound parameter, inserts into a column list that names it,
    /// touches no table at all (`select 1`, `set …`, `grant …`), or names only
    /// tables that are not tenant-scoped: not a tenant entity's table, and
    /// the statement does not name the tenant column.
    fn check_statement(
        &mut self,
        statement: Option<&Expression>,
        span: Span,
        holder: Option<Span>,
    ) {
        let (strings, arrays, variants) = self.visible();
        let Some(texts) = statement.and_then(|s| literal_texts(s, &strings, &arrays, &variants))
        else {
            self.report_held(
                RULE_RAW_SQL,
                TenancySeverity::Error,
                span,
                holder,
                MSG_RAW_UNREADABLE,
            );
            return;
        };
        if texts.iter().all(|text| self.statement_is_scoped(text)) {
            return;
        }
        self.report_held(
            RULE_RAW_SQL,
            TenancySeverity::Error,
            span,
            holder,
            MSG_RAW_SQL,
        );
    }

    /// Is the innermost enclosing function a query helper whose statement
    /// parameter is `statement`? Its call sites are checked instead.
    fn in_query_wrapper(&self, statement: Option<&Expression>) -> bool {
        let Some(Expression::Identifier(id)) = statement.map(peel) else {
            return false;
        };
        let Some(name) = self
            .scopes
            .iter()
            .rev()
            .find_map(|scope| scope.name.as_deref())
        else {
            return false;
        };
        self.ctx.query_wrappers.contains_key(name)
            && self.knows_helper(name)
            && self
                .scopes
                .iter()
                .rev()
                .find(|scope| scope.name.is_some())
                .is_some_and(|scope| scope.vars.contains_key(id.name.as_str()))
    }

    /// `queryHelper(em, 'select …', args)`: a project function that runs the
    /// statement it is handed. The statement here is what runs.
    fn check_query_wrapper_call(&mut self, c: &CallExpression) {
        if !self.ctx.owns_tenant_entities {
            return;
        }
        let Expression::Identifier(id) = peel(&c.callee) else {
            return;
        };
        let name = id.name.as_str();
        let Some(&index) = self.ctx.query_wrappers.get(name) else {
            return;
        };
        if !self.knows_helper(name) {
            return;
        }
        // A parameter or local of the same name is not the project's helper.
        if self.scopes.iter().skip(1).any(|scope| scope.vars.contains_key(name)) {
            return;
        }
        if self.is_sanctioned_helper(name) {
            return;
        }
        let statement = c.arguments.get(index).and_then(Argument::as_expression);
        self.check_statement(statement, c.span, None);
    }

    /// Does this file mean the project's helper `name`: it declares it or
    /// imports the name?
    fn knows_helper(&self, name: &str) -> bool {
        self.ctx
            .helper_files
            .get(name)
            .is_some_and(|files| files.contains(self.file) || self.imported.contains(name))
    }

    /// A helper the application declares as the tenant check or the way to
    /// cross it: in `sanctioned-helpers`, or carrying an allow comment on its
    /// declaration.
    fn is_sanctioned_helper(&self, name: &str) -> bool {
        self.ctx.sanctioned_helpers.contains(name)
            || (self.ctx.allowed_helpers.contains(name) && self.knows_helper(name))
    }

    fn statement_is_scoped(&self, text: &str) -> bool {
        if self.ctx.sql_bound.is_match(text) || self.ctx.sql_insert.is_match(text) {
            return true;
        }
        let tableless = Regex::new(r"(?i)^\s*(?:grant|revoke)\b")
            .expect("grant pattern")
            .is_match(text)
            || (Regex::new(
                r"(?i)^\s*(?:select|set|show|begin|commit|rollback|savepoint|release)\b",
            )
            .expect("tableless pattern")
            .is_match(text)
                && !Regex::new(
                    r"(?i)\b(?:from|into|update|join|delete|truncate|table|view|copy)\b",
                )
                .expect("table keyword pattern")
                .is_match(text));
        if tableless {
            return true;
        }
        let named = statement_tables(text);
        if named.is_empty() {
            return false;
        }
        // The database's own tables, the ORM's migration log and pivot tables
        // carry no tenant.
        let tables: Vec<&String> = named
            .iter()
            .filter(|table| {
                !(table.starts_with("pg_")
                    || table.as_str() == "mikro_orm_migrations"
                    || self.ctx.pivot_tables.contains(*table))
            })
            .collect();
        tables
            .iter()
            .all(|table| !table.contains("${}") && !self.ctx.tenant_tables.contains(table.as_str()))
            && (tables.is_empty() || !self.ctx.names_tenant_sql.is_match(text))
    }

    fn check_raw(&mut self, c: &CallExpression, object: &Expression, method: &str) {
        if !self.ctx.owns_tenant_entities {
            return;
        }
        let first = c.arguments.first().and_then(Argument::as_expression);
        let receiver = self.classify(object);
        if BUILDER_HANDLES.contains(&method) {
            if receiver == Kind::Sanctioned {
                return;
            }
            let bound = self.statements.last().is_some_and(|statement| {
                self.ctx
                    .builder_bound
                    .is_match(&strip_comments(self.text(*statement)))
            });
            if !bound {
                self.report(
                    RULE_RAW_SQL,
                    TenancySeverity::Error,
                    c.span,
                    MSG_RAW_BUILDER,
                );
            }
            return;
        }
        // `qb.execute('all')` runs a built query and `qb.raw('lower(x)')` is a
        // fragment, not a statement: only a receiver that is (or is named as)
        // a manager, connection or SQL client counts.
        let runs_statement = matches!(method, "execute" | "raw")
            && match receiver {
                Kind::Raw { sanctioned } => !sanctioned,
                Kind::Sanctioned => false,
                Kind::Unbound | Kind::Bound => true,
                Kind::Unknown | Kind::Orm => match peel(object) {
                    Expression::Identifier(id) => is_sql_receiver_name(id.name.as_str()),
                    other => member(other).is_some_and(|(_, name)| is_sql_receiver_name(name)),
                },
            };
        if runs_statement && !self.in_query_wrapper(first) {
            let holder = self.holder_of(object);
            self.check_statement(first, c.span, holder);
        }
    }

    /// `setFilterParams('tenant', { tenantId })` binds the filter;
    /// `setFilterParams('tenant', {})` and `addFilter({ name: 'tenant' })`
    /// take it away.
    fn check_filter_calls(&mut self, c: &CallExpression, object: &Expression, method: &str) {
        let first = c.arguments.first().and_then(Argument::as_expression);
        let names_filter = |expr: &Expression| match peel(expr) {
            Expression::StringLiteral(s) => s.value == TENANT_FILTER_NAME,
            Expression::Identifier(id) => id.name == TENANT_FILTER_CONST,
            _ => false,
        };
        match method {
            "setFilterParams" if first.is_some_and(names_filter) => {
                let params = c.arguments.get(1).and_then(Argument::as_expression);
                let tenant = match params.map(peel) {
                    Some(Expression::ObjectExpression(obj)) => Some(
                        property(obj, "tenantId").map(|v| !is_nullish(v) && !is_blank_string(v)),
                    ),
                    _ => None,
                };
                match tenant {
                    // `{ tenantId: <value> }`: the manager is bound from here on.
                    Some(Some(true)) => match peel(object) {
                        Expression::Identifier(id) => {
                            if self.lookup(id.name.as_str()) == Some(Kind::Unbound) {
                                self.assign(id.name.as_str(), Kind::Bound);
                            }
                        }
                        other => {
                            if let Some((this, name)) = member(other)
                                && matches!(peel(this), Expression::ThisExpression(_))
                            {
                                self.fields.insert(name.to_string(), Kind::Bound);
                            }
                        }
                    },
                    Some(_) if self.classify(object) != Kind::Sanctioned => self.report_held(
                        RULE_TENANT_FILTER_OFF,
                        TenancySeverity::Error,
                        c.span,
                        self.holder_of(object),
                        MSG_FILTER_PARAM,
                    ),
                    _ => {}
                }
            }
            "addFilter" => {
                let redefines = match first.map(peel) {
                    Some(Expression::ObjectExpression(obj)) => {
                        property(obj, "name").is_some_and(names_filter)
                    }
                    _ => false,
                };
                if redefines {
                    self.report(
                        RULE_TENANT_FILTER_OFF,
                        TenancySeverity::Error,
                        c.span,
                        MSG_FILTER_REDEFINED,
                    );
                }
            }
            _ => {}
        }
    }

    /// An unbound fork passed to something else: the query happens where this
    /// check cannot see which manager it got.
    fn check_handoff(&mut self, callee: Option<&str>, arguments: &[Argument]) {
        if !self.ctx.owns_tenant_entities
            || callee.is_some_and(|name| {
                matches!(name, "wrapEmWithTenantContext" | "setupTenantFilter")
                    || name.contains("SuperAdmin")
                    || name.contains("superAdmin")
                    || self.is_sanctioned_helper(name)
                    || (self.ctx.binding_wrappers.contains_key(name) && self.knows_helper(name))
            })
        {
            return;
        }
        for argument in arguments {
            let Some(expr) = argument.as_expression() else {
                continue;
            };
            if self.classify(expr) == Kind::Unbound {
                self.report_held(
                    RULE_UNBOUND_ORM_HANDOFF,
                    TenancySeverity::Warning,
                    expr.span(),
                    self.holder_of(expr),
                    MSG_HANDOFF,
                );
            }
        }
    }

    fn returns(&mut self, value: &Expression) {
        if self.classify(value) != Kind::Unbound {
            return;
        }
        if let Some((name, span)) = self
            .scopes
            .iter()
            .rev()
            .find_map(|s| Some((s.name.clone()?, s.span?)))
        {
            self.fn_origins.entry(name.clone()).or_insert(span);
            self.unbound_functions.insert(name);
        }
        if self.ctx.owns_tenant_entities {
            self.report_held(
                RULE_UNBOUND_ORM_HANDOFF,
                TenancySeverity::Warning,
                value.span(),
                self.holder_of(value),
                MSG_HANDOFF,
            );
        }
    }

    fn enter_function(&mut self, params: &FormalParameters, span: Span) {
        let mut scope = Scope {
            name: self.pending_name.take(),
            span: Some(span),
            ..Scope::default()
        };
        for param in &params.items {
            let orm = self.annotated_as_orm(param.type_annotation.as_ref().map(|t| t.span));
            let mut names = Vec::new();
            bound_names(&param.pattern, &mut names);
            for name in names {
                let kind = if orm {
                    Kind::Orm
                } else {
                    Self::name_kind(&name)
                };
                if param.accessibility.is_some() || param.readonly {
                    self.fields.insert(name.clone(), kind);
                    self.field_origins.insert(name.clone(), param.span);
                }
                scope.origins.insert(name.clone(), param.span);
                scope.vars.insert(name, kind);
            }
        }
        self.scopes.push(scope);
    }
}

impl<'a> Visit<'a> for AccessVisitor<'_> {
    fn visit_statement(&mut self, it: &Statement<'a>) {
        let simple = matches!(
            it,
            Statement::ExpressionStatement(_)
                | Statement::VariableDeclaration(_)
                | Statement::ReturnStatement(_)
                | Statement::ThrowStatement(_)
        );
        if simple {
            self.statements.push(it.span());
        }
        walk_statement(self, it);
        if simple {
            self.statements.pop();
        }
    }

    fn visit_function(&mut self, it: &Function<'a>, flags: ScopeFlags) {
        if let Some(id) = &it.id {
            self.pending_name = Some(id.name.to_string());
        }
        self.enter_function(&it.params, it.span);
        walk_function(self, it, flags);
        self.scopes.pop();
    }

    fn visit_arrow_function_expression(&mut self, it: &ArrowFunctionExpression<'a>) {
        self.enter_function(&it.params, it.span);
        if let Some(body) = it.body.as_expression() {
            self.returns(body);
        }
        walk_arrow_function_expression(self, it);
        self.scopes.pop();
    }

    fn visit_method_definition(&mut self, it: &MethodDefinition<'a>) {
        self.pending_name = it
            .key
            .static_name()
            .and_then(|name| name.as_str().map(|name| format!("this.{name}")));
        walk_method_definition(self, it);
        self.pending_name = None;
    }

    fn visit_class(&mut self, it: &Class<'a>) {
        for element in &it.body.body {
            if let ClassElement::PropertyDefinition(p) = element
                && let Some(name) = p
                    .key
                    .static_name()
                    .and_then(|n| n.as_str().map(str::to_string))
                && self.annotated_as_orm(p.type_annotation.as_ref().map(|t| t.span))
            {
                self.fields.insert(name, Kind::Orm);
            }
        }
        walk_class(self, it);
    }

    fn visit_return_statement(&mut self, it: &ReturnStatement<'a>) {
        if let Some(value) = &it.argument {
            self.returns(value);
        }
        walk_return_statement(self, it);
    }

    fn visit_variable_declarator(&mut self, it: &VariableDeclarator<'a>) {
        let orm = self.annotated_as_orm(it.type_annotation.as_ref().map(|t| t.span));
        let init = it.init.as_ref();
        let kind = if orm {
            Kind::Orm
        } else {
            init.map_or(Kind::Unknown, |init| self.classify(init))
        };
        match &it.id {
            BindingPattern::BindingIdentifier(id) => {
                let name = id.name.to_string();
                if let Some(init) = init.map(|init| peel(init)) {
                    if matches!(
                        init,
                        Expression::ArrowFunctionExpression(_) | Expression::FunctionExpression(_)
                    ) {
                        self.pending_name = Some(name.clone());
                    }
                    let created = match init {
                        Expression::NewExpression(new) => self.is_tenant_entity(&new.callee),
                        other => call(other).and_then(|c| {
                            let (_, method) = member(peel(&c.callee))?;
                            (method == "create")
                                .then(|| c.arguments.first()?.as_expression())
                                .flatten()
                                .and_then(|entity| self.is_tenant_entity(entity))
                        }),
                    };
                    if created.is_some()
                        && let Some(scope) = self.scopes.last_mut()
                    {
                        scope.instances.insert(name.clone());
                    }
                }
                let kind = if kind == Kind::Unknown && init.is_none() {
                    Self::name_kind(&name)
                } else {
                    kind
                };
                let (strings, arrays, variants) = self.visible();
                let text = init.and_then(|init| literal_text(init, &strings, &arrays));
                let alternatives = init
                    .filter(|init| {
                        matches!(
                            peel(init),
                            Expression::ConditionalExpression(_) | Expression::LogicalExpression(_)
                        )
                    })
                    .and_then(|init| literal_texts(init, &strings, &arrays, &variants));
                let items = init.and_then(|init| match peel(init) {
                    Expression::ArrayExpression(_) | Expression::CallExpression(_) => {
                        fragments(init, &strings, &arrays)
                    }
                    _ => None,
                });
                self.declare(name.clone(), kind);
                if let Some(scope) = self.scopes.last_mut() {
                    scope.origins.insert(name.clone(), it.span);
                    scope.texts.insert(name.clone(), text);
                    match alternatives {
                        Some(texts) => scope.variants.insert(name.clone(), texts),
                        None => scope.variants.remove(&name),
                    };
                    match items {
                        Some(items) => scope.arrays.insert(name, items),
                        None => scope.arrays.remove(&name),
                    };
                }
            }
            BindingPattern::ObjectPattern(pattern) => {
                // `const { em } = orm` is the ORM's own manager.
                for p in &pattern.properties {
                    let mut names = Vec::new();
                    bound_names(&p.value, &mut names);
                    let from_orm =
                        kind == Kind::Orm && p.key.static_name().is_some_and(|key| key == "em");
                    for name in names {
                        let bound = if from_orm {
                            Kind::Unbound
                        } else {
                            Self::name_kind(&name)
                        };
                        self.declare(name, bound);
                    }
                }
            }
            other => {
                let mut names = Vec::new();
                bound_names(other, &mut names);
                for name in names {
                    self.declare(name, Kind::Unknown);
                }
            }
        }
        walk_variable_declarator(self, it);
        self.pending_name = None;
    }

    fn visit_assignment_expression(&mut self, it: &AssignmentExpression<'a>) {
        let kind = self.classify(&it.right);
        match &it.left {
            AssignmentTarget::AssignmentTargetIdentifier(id) => {
                self.assign(id.name.as_str(), kind);
            }
            AssignmentTarget::StaticMemberExpression(target) => {
                let name = target.property.name.as_str();
                if matches!(peel(&target.object), Expression::ThisExpression(_)) {
                    self.fields.insert(name.to_string(), kind);
                    self.field_origins
                        .entry(name.to_string())
                        .or_insert(it.span);
                }
                // `row.organizationId = ''`
                if name == self.ctx.column && is_blank_string(&it.right) {
                    self.report(
                        RULE_BLANK_TENANT_WRITE,
                        TenancySeverity::Error,
                        it.span,
                        MSG_BLANK_TENANT,
                    );
                }
            }
            _ => {}
        }
        walk_assignment_expression(self, it);
    }

    fn visit_new_expression(&mut self, it: &NewExpression<'a>) {
        // `new Proxy(orm.em, handler)` wraps the manager; it queries nothing.
        let wraps = matches!(&it.callee, Expression::Identifier(id) if id.name == "Proxy");
        if !wraps {
            self.check_handoff(None, &it.arguments);
        }
        walk_new_expression(self, it);
    }

    fn visit_call_expression(&mut self, c: &CallExpression<'a>) {
        let callee = peel(&c.callee);
        let callee_name = match callee {
            Expression::Identifier(id) => Some(id.name.as_str()),
            // `helpers.crossTenantSql(...)`: a declared helper by its name.
            other => member(other)
                .map(|(_, name)| name)
                .filter(|name| self.is_sanctioned_helper(name)),
        };
        self.check_handoff(callee_name, &c.arguments);
        self.check_query_wrapper_call(c);

        if let Some((object, method)) = member(callee) {
            let first = c.arguments.first().and_then(Argument::as_expression);
            let receiver = self.classify(object);
            let entity = first.and_then(|first| self.is_tenant_entity(first));

            if let (Some(entity), true) = (entity, ENTITY_METHODS.contains(&method)) {
                if receiver == Kind::Unbound {
                    self.report_held(
                        RULE_UNBOUND_ORM_ACCESS,
                        TenancySeverity::Error,
                        c.span,
                        self.holder_of(object),
                        MSG_UNBOUND_ACCESS,
                    );
                }
                if receiver != Kind::Sanctioned {
                    self.check_filters(c, 1);
                    if matches!(method, "createQueryBuilder" | "qb") {
                        self.check_query_builder(c);
                    }
                }
                if let Some((_, index)) = WRITE_DATA_ARG.iter().find(|(name, _)| *name == method)
                    && let Some(data) = c.arguments.get(*index).and_then(Argument::as_expression)
                {
                    self.check_written_row(entity, data, c.span);
                }
            } else if receiver == Kind::Unbound
                && INSTANCE_METHODS.contains(&method)
                && matches!(
                    first.map(peel),
                    Some(Expression::Identifier(id)) if self.is_instance(id.name.as_str())
                )
            {
                self.report_held(
                    RULE_UNBOUND_ORM_ACCESS,
                    TenancySeverity::Error,
                    c.span,
                    self.holder_of(object),
                    MSG_UNBOUND_ACCESS,
                );
            }

            // `em.getRepository(Patient).find(where, options)`
            if let Some(repository) = call(peel(object)) {
                let through = member(peel(&repository.callee));
                let repository_entity = repository
                    .arguments
                    .first()
                    .and_then(Argument::as_expression)
                    .and_then(|entity| self.is_tenant_entity(entity));
                if let (Some((manager, "getRepository")), Some(entity)) =
                    (through, repository_entity)
                    && ENTITY_METHODS.contains(&method)
                {
                    if self.classify(manager) != Kind::Sanctioned {
                        self.check_filters(c, 0);
                        if matches!(method, "createQueryBuilder" | "qb") {
                            self.check_query_builder(c);
                        }
                    }
                    if WRITE_DATA_ARG.iter().any(|(name, _)| *name == method)
                        && let Some(data) = first
                    {
                        self.check_written_row(entity, data, c.span);
                    }
                }
            }

            self.check_filter_calls(c, object, method);
            if matches!(method, "execute" | "raw") || BUILDER_HANDLES.contains(&method) {
                self.check_raw(c, object, method);
            }
        }
        walk_call_expression(self, c);
    }
}

/// The names a file imports (`import { a, b as c } from`, `import d from`).
fn imported_names(source: &str) -> HashSet<String> {
    let import = Regex::new(r#"(?s)\bimport\s+(?:type\s+)?([^;'"]*?)\s*from\s*['"]"#)
        .expect("import pattern");
    let mut names = HashSet::new();
    for found in import.captures_iter(source) {
        for part in found[1].split([',', '{', '}']) {
            let name = part.rsplit(" as ").next().unwrap_or(part).trim();
            let name = name.trim_start_matches("type ").trim();
            if !name.is_empty() && !name.contains('*') {
                names.insert(name.to_string());
            }
        }
    }
    names
}

/// Scan one file for the data-access rules.
pub(crate) fn scan_access(
    display_path: &str,
    source: &str,
    ctx: &AccessContext,
) -> (Vec<TenancyFinding>, Vec<TenancyExemption>) {
    if is_sanctioned_path(display_path) || ctx.tenant_entities.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let allocator = Allocator::default();
    let parsed = Parser::new(
        &allocator,
        source,
        SourceType::default().with_typescript(true),
    )
    .parse();
    let mut constants = ConstantCollector {
        constants: Constants::default(),
    };
    constants.visit_program(&parsed.program);
    // The file's own constants first, then the project's.
    for (name, text) in &ctx.sql_constants {
        constants
            .constants
            .strings
            .entry(name.clone())
            .or_insert_with(|| text.clone());
    }
    let mut visitor = AccessVisitor {
        source,
        lines: source.lines().collect(),
        file: display_path,
        ctx,
        constants: constants.constants,
        scopes: vec![Scope::default()],
        fields: HashMap::new(),
        unbound_functions: HashSet::new(),
        field_origins: HashMap::new(),
        fn_origins: HashMap::new(),
        imported: imported_names(source),
        statements: Vec::new(),
        pending_name: None,
        seen: HashSet::new(),
        findings: Vec::new(),
        exemptions: Vec::new(),
    };
    visitor.visit_program(&parsed.program);
    (visitor.findings, visitor.exemptions)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SERVICE: &str = "cac/services/probes.service.ts";

    fn ctx() -> AccessContext {
        AccessContext::for_entities(&["Patient", "Encounter"])
    }

    fn scan(source: &str) -> Vec<(usize, &'static str)> {
        scan_access(SERVICE, source, &ctx())
            .0
            .iter()
            .map(|f| (f.line, f.rule))
            .collect()
    }

    /// The five probes that CLI 1.38 passed in silence, verbatim. Probe `d`
    /// (line 6) names `organizationId` with a value while the tenant filter is
    /// off: it reads one organization's rows by an explicit predicate, which
    /// is no longer reported (see `a_tenant_filter_off_with_the_tenant_named`).
    const PROBES: &str = r#"import { EntityManager, MikroORM } from '@mikro-orm/core';
import { Patient } from '../../persistence/entities';
export async function a_unboundFork(orm: MikroORM) { const em = orm.em.fork(); return em.find(Patient, {}); }
export async function b_filtersOff(em: EntityManager) { return em.find(Patient, {}, { filters: false }); }
export async function c_rawSql(em: EntityManager) { return em.getConnection().execute('select * from patient'); }
export async function d_otherTenant(em: EntityManager, someoneElse: string) { return em.find(Patient, { organizationId: someoneElse }, { filters: { tenant: false } }); }
export async function e_write(orm: MikroORM) { const em = orm.em.fork(); const p = em.create(Patient, { organizationId: '', name: 'x' } as never); await em.persist(p).flush(); }
"#;

    #[test]
    fn the_five_probes_are_each_found() {
        assert_eq!(
            scan(PROBES),
            vec![
                (3, RULE_UNBOUND_ORM_ACCESS),
                (4, RULE_TENANT_FILTER_OFF),
                (5, RULE_RAW_SQL),
                (7, RULE_UNBOUND_ORM_ACCESS),
                (7, RULE_BLANK_TENANT_WRITE),
            ]
        );
    }

    #[test]
    fn the_probes_written_safely_are_not_findings() {
        let source = r#"
import { EntityManager, MikroORM } from '@mikro-orm/core';
import { getSuperAdminContext, wrapEmWithTenantContext } from '@forklaunch/core/persistence';
import { Patient } from '../../persistence/entities';
export async function a(orm: MikroORM, tenantId: string) { const em = wrapEmWithTenantContext(orm.em.fork(), tenantId); return em.find(Patient, {}); }
export async function b(em: EntityManager) { return em.find(Patient, {}, { filters: { audit: false } }); }
export async function c(em: EntityManager, tenantId: string) { return em.getConnection().execute('select * from patient where organization_id = ?', [tenantId]); }
export async function d(em: EntityManager) { return getSuperAdminContext(em).find(Patient, {}, { filters: false }); }
export async function e(em: EntityManager, organizationId: string) { const p = em.create(Patient, { organizationId, name: 'x' }); await em.persist(p).flush(); }
"#;
        assert_eq!(scan(source), vec![]);
    }

    #[test]
    fn unbound_orm_access_follows_the_orms_own_manager() {
        let source = r#"
export class Jobs {
  constructor(private readonly orm: MikroORM) {}
  async sweep() {
    await this.orm.em.find(Patient, {});
    const { em } = this.orm;
    await em.nativeDelete(Encounter, {});
    const fresh = this.orm.em.fork();
    const p = new Patient();
    fresh.persist(p);
    await fresh.getRepository(Patient).findAll();
  }
  async bound(tenantId: string) {
    const em = wrapEmWithTenantContext(this.orm.em.fork(), tenantId);
    await em.find(Patient, {});
    const other = this.orm.em.fork();
    other.setFilterParams('tenant', { tenantId });
    await other.find(Patient, {});
  }
  async global() {
    await this.orm.em.find(Icd10Code, {});
  }
}
"#;
        assert_eq!(
            scan(source),
            vec![
                (5, RULE_UNBOUND_ORM_ACCESS),
                (7, RULE_UNBOUND_ORM_ACCESS),
                (10, RULE_UNBOUND_ORM_ACCESS),
                (11, RULE_UNBOUND_ORM_ACCESS),
            ]
        );
    }

    #[test]
    fn tenant_filter_off_in_its_spellings() {
        let source = r#"
const NO_FILTERS = { filters: false };
async function f(em: EntityManager, filters: object, tenantId: string) {
  await em.find(Patient, {}, NO_FILTERS);
  await em.findOne(Patient, { id }, { ...NO_FILTERS });
  await em.count(Patient, {}, { filters: { [TENANT_FILTER_NAME]: false } });
  await em.find(Patient, {}, { filters });
  await em.getRepository(Patient).find({}, { filters: false });
  em.setFilterParams('tenant', {});
  em.addFilter({ name: 'tenant', cond: {}, default: false });
  await em.createQueryBuilder(Patient).select('*').getResult();
  await em.createQueryBuilder(Patient).where({ organizationId: tenantId }).getResult();
  const qb = em.createQueryBuilder(Encounter);
  qb.applyFilters();
  await em.find(Patient, {}, { filters: true });
  await em.find(Icd10Code, {}, { filters: false });
}
"#;
        assert_eq!(
            scan(source),
            vec![
                (4, RULE_TENANT_FILTER_OFF),
                (5, RULE_TENANT_FILTER_OFF),
                (6, RULE_TENANT_FILTER_OFF),
                (7, RULE_TENANT_FILTER_OFF),
                (8, RULE_TENANT_FILTER_OFF),
                (9, RULE_TENANT_FILTER_OFF),
                (10, RULE_TENANT_FILTER_OFF),
                (11, RULE_TENANT_FILTER_OFF),
            ]
        );
    }

    #[test]
    fn raw_sql_is_found_unless_visibly_tenant_bound() {
        let source = r#"
const BY_ORG = 'select id from encounter where organization_id = ?';
const SCOPE = 'organization_id = ?';
async function f(em: EntityManager, tenantId: string, sql: string, table: string) {
  await em.getConnection().execute('select * from patient');
  await em.execute(`delete from encounter where id = ${id}`);
  await em.getConnection().execute(sql);
  await em.getKysely().selectFrom('patient').selectAll().execute();
  await em.getConnection().execute(`select count(*) from "${table}"`);
  await em.getConnection().execute(BY_ORG, [tenantId]);
  await em.getConnection().execute(`select * from patient p where p.${SCOPE}`, [tenantId]);
  await em.getConnection().execute('select * from patient where "organizationId" = $1', [tenantId]);
  await em.getConnection().execute('insert into encounter (id, organization_id) values (?, ?)', [id, tenantId]);
  await em.getConnection().execute('select 1');
  await em.getConnection().execute('select * from icd10_code where code = ?', [code]);
  await em.getKysely().selectFrom('patient').where('organization_id', '=', tenantId).execute();
  await getSuperAdminContext(em).getConnection().execute('select * from patient');
  await qb.execute('all');
  qb.raw('lower(name)');
}
"#;
        let ctx = ctx();
        let found: Vec<(usize, &str)> = scan_access(SERVICE, source, &ctx)
            .0
            .iter()
            .map(|f| (f.line, f.rule))
            .collect();
        assert_eq!(
            found,
            vec![
                (5, RULE_RAW_SQL),
                (6, RULE_RAW_SQL),
                (7, RULE_RAW_SQL),
                (8, RULE_RAW_SQL),
                (9, RULE_RAW_SQL),
            ]
        );
    }

    #[test]
    fn raw_sql_only_counts_in_a_project_that_owns_tenant_entities() {
        let ctx = AccessContext::new(
            ["Patient".to_string()].into_iter().collect(),
            BTreeSet::new(),
            false,
            DEFAULT_TENANT_COLUMN,
            "organization",
        );
        let (findings, _) = scan_access(
            SERVICE,
            "async function f(em: EntityManager) { await em.getConnection().execute('select * from patient'); }",
            &ctx,
        );
        assert!(findings.is_empty());
    }

    #[test]
    fn blank_tenant_writes() {
        let source = r#"
async function f(em: EntityManager, organizationId: string, rest: object) {
  em.create(Patient, { organizationId: '', name: 'x' });
  em.create(Encounter, { organizationId: null });
  await em.insert(Patient, { name: 'no tenant' });
  await em.insertMany(Encounter, [{ organizationId }, { organizationId: `` }]);
  const p = new Patient();
  p.organizationId = '  ';
  await em.upsert(Patient, { organizationId, name: 'x' });
  em.create(Patient, { ...rest, name: 'x' });
  em.create(Icd10Code, { code: 'A00' });
  em.create(Note, { name: 'global note' });
}
"#;
        let mut ctx = AccessContext::for_entities(&["Patient", "Encounter", "Note"]);
        ctx.nullable_tenant.insert("Note".to_string());
        let found: Vec<(usize, &str)> = scan_access(SERVICE, source, &ctx)
            .0
            .iter()
            .map(|f| (f.line, f.rule))
            .collect();
        assert_eq!(
            found,
            vec![
                (3, RULE_BLANK_TENANT_WRITE),
                (4, RULE_BLANK_TENANT_WRITE),
                (5, RULE_BLANK_TENANT_WRITE),
                (6, RULE_BLANK_TENANT_WRITE),
                (8, RULE_BLANK_TENANT_WRITE),
            ]
        );
    }

    #[test]
    fn an_unbound_manager_handed_on_is_a_handoff_but_a_proxy_is_not() {
        let source = r#"
function make(orm: MikroORM) {
  const loader = new Loader(orm.em.fork(), otel);
  runSweep(orm.em);
  const wrapped = new Proxy(orm.em, {});
  const bound = new Loader(wrapEmWithTenantContext(orm.em.fork(), tenantId));
  return orm.em.fork();
}
"#;
        assert_eq!(
            scan(source),
            vec![
                (3, RULE_UNBOUND_ORM_HANDOFF),
                (4, RULE_UNBOUND_ORM_HANDOFF),
                (7, RULE_UNBOUND_ORM_HANDOFF),
            ]
        );
    }

    #[test]
    fn super_admin_helpers_are_the_sanctioned_path() {
        let source = r#"
async function f(em: EntityManager, orm: MikroORM) {
  const admin = getSuperAdminContext(em);
  await admin.find(Patient, {}, { filters: false });
  await admin.getConnection().execute('select * from patient');
  await withSuperAdminEm(orm.em.fork(), (e) => e.find(Patient, {}));
  const mine = asSuperAdmin(em);
  await mine.find(Patient, {}, { filters: { tenant: false } });
}
"#;
        assert_eq!(scan(source), vec![]);
    }

    #[test]
    fn migrations_seeders_and_tests_are_not_scanned() {
        for path in [
            "cac/migrations/Migration20260101.ts",
            "cac/persistence/seeders/patient.seeder.ts",
            "cac/persistence/seed.data.ts",
            "cac/test/helpers.ts",
            "cac/__tests__/fixtures.ts",
        ] {
            let (findings, _) = scan_access(path, PROBES, &ctx());
            assert!(findings.is_empty(), "{path}");
        }
    }

    #[test]
    fn a_project_with_no_tenant_entities_has_nothing_to_find() {
        let (findings, _) = scan_access(SERVICE, PROBES, &AccessContext::for_entities(&[]));
        assert!(findings.is_empty());
    }

    #[test]
    fn an_allow_comment_exempts_a_data_access_finding() {
        let source = r#"
async function f(em: EntityManager, id: string) {
  // forklaunch-tenancy: allow ids are global; reads only whether one is taken
  const taken = await em.count(Encounter, { id }, { filters: false });
  // forklaunch-tenancy: allow locating a patient's organization by primary key
  const rows = await em
    .getConnection()
    .execute('select organization_id from patient where id = ?', [id]);
  return em.find(Patient, {}, { filters: false });
}
"#;
        let (findings, exemptions) = scan_access(SERVICE, source, &ctx());
        assert_eq!(
            findings
                .iter()
                .map(|f| (f.line, f.rule))
                .collect::<Vec<_>>(),
            vec![(9, RULE_TENANT_FILTER_OFF)]
        );
        assert_eq!(
            exemptions
                .iter()
                .map(|e| (e.line, e.rule, e.reason.as_str()))
                .collect::<Vec<_>>(),
            vec![
                (
                    4,
                    RULE_TENANT_FILTER_OFF,
                    "ids are global; reads only whether one is taken"
                ),
                (
                    6,
                    RULE_RAW_SQL,
                    "locating a patient's organization by primary key"
                ),
            ]
        );
    }

    #[test]
    fn tenant_scoped_entities_are_read_from_every_project() {
        let mut projects: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
        projects.insert(
            "core".to_string(),
            vec![(
                "core/entities.ts".to_string(),
                r#"
export const tenantProperties = { organizationId: fp.uuid() };
export const Shared = defineComplianceEntity({ name: 'Shared', properties: { ...tenantProperties, name: fp.string() } });
"#
                .to_string(),
            )],
        );
        projects.insert(
            "cac".to_string(),
            vec![
                (
                    "cac/persistence/entities/patient.entity.ts".to_string(),
                    r#"
export const Patient = defineComplianceEntity({ name: 'Patient', properties: { organizationId: fp.uuid(), name: fp.string() } });
export const Note = defineComplianceEntity({ name: 'Note', tableName: 'clinical_note', properties: { organizationId: fp.uuid().nullable() } });
export const Icd10Code = defineComplianceEntity({ name: 'Icd10Code', properties: { code: fp.string() } });
@Entity({ tableName: 'audit_entry' })
export class AuditEntry { @Property() organization!: Organization; }
"#
                    .to_string(),
                ),
                (
                    "cac/sql.ts".to_string(),
                    "export const ORG_SCOPE = 'organization_id = ?';".to_string(),
                ),
            ],
        );
        let contexts = build_contexts(&projects, &BTreeSet::new());
        let cac = &contexts["cac"];
        assert_eq!(
            cac.tenant_entities,
            ["AuditEntry", "Note", "Patient", "Shared"]
                .iter()
                .map(|s| s.to_string())
                .collect()
        );
        assert!(cac.nullable_tenant.contains("Note"));
        assert!(cac.owns_tenant_entities);
        assert!(cac.tenant_tables.contains("clinical_note"));
        assert!(cac.tenant_tables.contains("audit_entry"));
        assert!(!cac.tenant_tables.contains("icd10_code"));
        assert_eq!(
            cac.sql_constants.get("ORG_SCOPE"),
            Some(&Some("organization_id = ?".to_string()))
        );
        // `core` declares Shared through a spread and owns it.
        assert!(contexts["core"].owns_tenant_entities);
    }

    #[test]
    fn table_names_in_statements() {
        let tables = statement_tables(
            r#"with q as (select 1) select * from public."patient" p join encounter e on true cross join q, unnest(x) s where x in (select id from note) on conflict do update set a = 1"#,
        );
        assert_eq!(
            tables,
            ["encounter", "note", "patient"]
                .iter()
                .map(|s| s.to_string())
                .collect()
        );
        assert_eq!(snake_case("ContentLicense"), "content_license");
    }

    // -- resilience: false positives, allow placement, helpers -------------

    const ENTITIES: &str = r#"
export const Patient = defineComplianceEntity({ name: 'Patient', properties: { organizationId: fp.uuid(), name: fp.string() } });
export const Application = defineComplianceEntity({ name: 'Application', properties: { organizationId: fp.string().index().onCreate((row) => inheritOrganizationId(row.application)), name: fp.string() } });
export const Role = defineComplianceEntity({ name: 'Role', properties: { name: fp.string(), permissions: () => fp.manyToMany(Permission).owner().pivotTable('role_grants'), users: () => fp.manyToMany(User) } });
"#;

    /// A context read from `ENTITIES` and `extra` project files, and the
    /// findings of scanning `source` with it.
    fn scan_project(
        extra: &[(&str, &str)],
        sanctioned: &[&str],
        source: &str,
    ) -> (Vec<TenancyFinding>, Vec<TenancyExemption>) {
        let mut files = vec![
            ("cac/entities.ts".to_string(), ENTITIES.to_string()),
            ("cac/service.ts".to_string(), source.to_string()),
        ];
        files.extend(extra.iter().map(|(p, s)| (p.to_string(), s.to_string())));
        let mut projects = BTreeMap::new();
        projects.insert("cac".to_string(), files);
        let sanctioned: BTreeSet<String> = sanctioned.iter().map(|s| s.to_string()).collect();
        let contexts = build_contexts(&projects, &sanctioned);
        scan_access("cac/service.ts", source, &contexts["cac"])
    }

    fn lines(found: &(Vec<TenancyFinding>, Vec<TenancyExemption>)) -> Vec<(usize, &'static str)> {
        found.0.iter().map(|f| (f.line, f.rule)).collect()
    }

    #[test]
    fn a_tenant_column_filled_by_on_create_is_not_a_blank_write() {
        let source = r#"
async function f(em: EntityManager, organizationId: string) {
  em.create(Application, { name: 'x' });
  em.create(Patient, { name: 'x' });
  em.create(Application, { name: 'x', organizationId: '' });
}
"#;
        // Application's column has `.onCreate(...)`; Patient's does not.
        assert_eq!(
            lines(&scan_project(&[], &[], source)),
            vec![(4, RULE_BLANK_TENANT_WRITE), (5, RULE_BLANK_TENANT_WRITE)]
        );
    }

    #[test]
    fn many_to_many_pivots_are_derived_and_unknown_tables_are_not_tenant_tables() {
        let source = r#"
async function f(em: EntityManager, tenantId: string) {
  await em.execute('select * from user_roles where user_id = ?', [id]);
  await em.execute('delete from role_grants where role_id = ?', [id]);
  await em.execute('select name from mikro_orm_migrations');
  await em.execute('select * from pg_class');
  await em.execute('grant select on patient to reader');
  await em.execute('revoke all on application from reader');
  await em.execute('select * from some_view_nobody_declared');
  await em.execute('select * from patient where id = ?', [id]);
  await em.execute('select organization_id from some_view_nobody_declared');
  await em.execute(`select * from "${table}"`);
}
"#;
        let found = scan_project(&[], &[], source);
        assert_eq!(
            lines(&found),
            vec![(10, RULE_RAW_SQL), (11, RULE_RAW_SQL), (12, RULE_RAW_SQL)]
        );
        let mut projects = BTreeMap::new();
        projects.insert(
            "cac".to_string(),
            vec![("cac/entities.ts".to_string(), ENTITIES.to_string())],
        );
        let context = &build_contexts(&projects, &BTreeSet::new())["cac"];
        assert!(context.pivot_tables.contains("role_grants"));
        assert!(context.pivot_tables.contains("role_users"));
        assert!(!context.tenant_tables.contains("role"));
    }

    #[test]
    fn a_ternary_of_two_literal_statements_reads_both_branches() {
        let source = r#"
async function f(em: EntityManager, tenantId: string, all: boolean, sql: string) {
  await em.execute(all ? 'select * from patient where organization_id = ?' : 'select * from patient where organization_id = ? and id = ?', [tenantId]);
  await em.execute(all ? 'select * from patient where organization_id = ?' : 'select * from patient');
  await em.execute(all ? 'select * from patient where organization_id = ?' : sql);
  await em.execute(sql ?? 'select * from patient where organization_id = ?');
}
"#;
        assert_eq!(
            lines(&scan_project(&[], &[], source)),
            vec![(4, RULE_RAW_SQL), (5, RULE_RAW_SQL), (6, RULE_RAW_SQL)]
        );
    }

    #[test]
    fn a_name_that_holds_one_of_two_statements_is_checked_for_both() {
        let source = r#"
async function f(em: EntityManager, tenantId: string, all: boolean) {
  const ok = all ? 'select * from patient where organization_id = ?' : 'select * from patient where organization_id = ? and id = ?';
  await em.execute(ok, [tenantId]);
  const bad = all ? 'select * from patient where organization_id = ?' : 'select * from patient';
  await em.execute(bad, [tenantId]);
}
"#;
        assert_eq!(lines(&scan_project(&[], &[], source)), vec![(6, RULE_RAW_SQL)]);
    }

    #[test]
    fn sanctioned_helpers_may_be_handed_a_manager_and_their_bodies_are_not_scanned() {
        let source = r#"
async function f(orm: MikroORM, tenantId: string) {
  const em = orm.em.fork();
  await tenantSql(em, scope, 'select * from patient where organization_id = ?', [tenantId]);
  await crossTenantSql(orm.em.fork(), 'support', 'select * from patient');
  const all = crossTenantEm(em, 'support');
  await all.find(Patient, {}, { filters: false });
  await otherHelper(orm.em.fork());
}
export async function tenantSql(em: EntityManager, scope: object, sql: string, params: unknown[]) {
  await em.find(Patient, {}, { filters: false });
  return em.getConnection().execute(sql, params);
}
"#;
        let sanctioned = ["tenantSql", "crossTenantSql", "crossTenantEm"];
        let found = scan_project(&[], &sanctioned, source);
        // `otherHelper` is not declared: the handoff is reported. The helper
        // body's `execute(sql)` is an exemption, not a finding.
        assert_eq!(lines(&found), vec![(8, RULE_UNBOUND_ORM_HANDOFF)]);
        assert!(
            found
                .1
                .iter()
                .any(|e| e.reason.contains("sanctioned helper"))
        );
        // Without the declaration, every use is reported.
        let undeclared = scan_project(&[], &[], source);
        assert!(lines(&undeclared).len() >= 4, "{:?}", lines(&undeclared));
    }

    #[test]
    fn an_allow_on_a_helpers_declaration_covers_its_call_sites() {
        let helpers = r#"
// forklaunch-tenancy: allow reads only the organization's own plaintext id
export async function lookupOrg(em: EntityManager, id: string) { return em.find(Patient, { id }); }
export async function plain(em: EntityManager, id: string) { return em.find(Patient, { id }); }
"#;
        let source = r#"import { lookupOrg, plain } from './helpers';
async function f(orm: MikroORM) {
  await lookupOrg(orm.em.fork(), 'a');
  await plain(orm.em.fork(), 'a');
}
"#;
        let found = scan_project(&[("cac/helpers.ts", helpers)], &[], source);
        assert_eq!(lines(&found), vec![(4, RULE_UNBOUND_ORM_HANDOFF)]);
    }

    #[test]
    fn a_same_project_wrapper_that_binds_the_manager_is_a_binding() {
        let helpers = r#"
export function asPlatformEm(em: EntityManager): EntityManager { return wrapEmWithTenantContext(em, PLATFORM_TENANT_ID); }
export const asOrgEm = (em: EntityManager, orgId: string) => wrapEmWithTenantContext(em, orgId);
export function leaky(em: EntityManager) { return wrapEmWithTenantContext(em, undefined); }
"#;
        let source = r#"import { asPlatformEm, asOrgEm, leaky } from './tenant.util';
async function f(orm: MikroORM, orgId: string) {
  const a = asPlatformEm(orm.em.fork());
  await a.find(Patient, {});
  await asOrgEm(orm.em.fork(), orgId).find(Patient, {});
  const b = leaky(orm.em.fork());
  await b.find(Patient, {});
  const c = unknownWrapper(orm.em.fork());
}
"#;
        let found = scan_project(&[("cac/tenant.util.ts", helpers)], &[], source);
        // `leaky` binds nothing (a nullish tenant), `unknownWrapper` is unseen.
        assert_eq!(
            lines(&found),
            vec![(6, RULE_UNBOUND_ORM_HANDOFF), (8, RULE_UNBOUND_ORM_HANDOFF)]
        );
    }

    #[test]
    fn an_allow_is_found_across_the_statement_and_above_it() {
        let source = r#"
async function f(em: EntityManager, id: string) {
  // forklaunch-tenancy: allow above, with a note below it

  // the formatter put this here
  const a = await em.find(Patient, {}, { filters: false });

  const b = await em
    // forklaunch-tenancy: allow inside the chain
    .find(Patient, {}, { filters: false });

  const c = await em.find(Patient, {}, { filters: false }); // forklaunch-tenancy: allow trailing

  // forklaunch-tenancy: allow stranded above other code
  const unrelated = 1;
  const d = await em.find(Patient, {}, { filters: false });
}
"#;
        let found = scan_project(&[], &[], source);
        assert_eq!(lines(&found), vec![(16, RULE_TENANT_FILTER_OFF)]);
        assert_eq!(found.1.len(), 3);
    }

    #[test]
    fn an_allow_on_the_unbound_managers_declaration_covers_its_uses() {
        let source = r#"
export class Jobs {
  // forklaunch-tenancy: allow system sweep, no request, no tenant
  private readonly sweepEm = this.orm.em.fork();
  constructor(private readonly orm: MikroORM) {}
  async run() {
    await this.sweepEm.find(Patient, {});
    await this.sweepEm.nativeDelete(Patient, {});
    await this.orm.em.find(Patient, {});
  }
}
async function g(orm: MikroORM) {
  // forklaunch-tenancy: allow operator script, runs by hand
  const em = orm.em.fork();

  await em.find(Patient, {});
  await em.find(Application, {});
  runSweep(em);
}
"#;
        let found = scan_project(&[], &[], source);
        // The class field is only known through a constructor assignment here;
        // the local variable's uses are covered, the ORM's own `em` is not.
        let reported = lines(&found);
        assert!(
            reported.contains(&(9, RULE_UNBOUND_ORM_ACCESS)),
            "{reported:?}"
        );
        assert!(
            !reported.iter().any(|(line, _)| *line >= 15),
            "{reported:?}"
        );
    }

    #[test]
    fn tenant_binds_the_pattern_used_to_miss() {
        let source = r#"
async function f(em: EntityManager, tenantId: string, extra: string | undefined) {
  await em.execute('select * from patient where organization_id is not distinct from ?', [tenantId]);
  await em.execute(`select * from application where payload->'owner'->>'organizationId' = ?`, [tenantId]);
  await em.execute(`select * from application where (payload->>'organization_id')::uuid = ?`, [tenantId]);
  const where = ['"organization_id" = ?', extra ? 'name = ?' : null].filter(Boolean);
  await em.execute(`select * from patient where ${where.join(' and ')}`, [tenantId]);
  const sql = `select * from patient where ${where.join(' and ')}`;
  await em.execute(sql, [tenantId]);
  await em.execute('select * from patient where payload->>\'organizationId\' <> ?', [tenantId]);
  const loose = ['name = ?'];
  await em.execute(`select * from patient where ${loose.join(' and ')}`, [tenantId]);
}
"#;
        assert_eq!(
            lines(&scan_project(&[], &[], source)),
            vec![(10, RULE_RAW_SQL), (12, RULE_RAW_SQL)]
        );
    }

    #[test]
    fn a_tenant_filter_off_with_the_tenant_named_is_not_a_crossing() {
        let source = r#"
async function f(em: EntityManager, organizationId: string) {
  await em.find(Patient, { organizationId }, { filters: { tenant: false } });
  await em.find(Patient, { organizationId: org.id, name: 'x' }, { filters: { tenant: false } });
  await em.count(Patient, { organizationId: { $in: ids } }, { filters: { tenant: false } });
  await em.find(Patient, { name: 'x' }, { filters: { tenant: false } });
  await em.find(Patient, { organizationId: undefined }, { filters: { tenant: false } });
  await em.find(Patient, { organizationId: { $ne: organizationId } }, { filters: { tenant: false } });
  await em.find(Patient, { organizationId }, { filters: false });
  await em.getRepository(Patient).find({ organizationId }, { filters: { tenant: false } });
}
"#;
        assert_eq!(
            lines(&scan_project(&[], &[], source)),
            vec![
                (6, RULE_TENANT_FILTER_OFF),
                (7, RULE_TENANT_FILTER_OFF),
                (8, RULE_TENANT_FILTER_OFF),
                (9, RULE_TENANT_FILTER_OFF),
            ]
        );
    }

    #[test]
    fn a_query_helper_is_checked_at_its_call_sites() {
        let helpers = r#"
export const runQuery = (em: EntityManager, sql: string, args: unknown[] = []) =>
  em.getConnection().execute(sql, args);
export async function runWith(em: EntityManager, sql: string) { return em.execute(buildSql(sql)); }
export async function runAsAdmin(em: EntityManager, sql: string) { return getSuperAdminContext(em).getConnection().execute(sql); }
"#;
        let source = r#"import { runQuery, runAsAdmin } from './query';
async function f(em: EntityManager, tenantId: string, dynamic: string) {
  await runAsAdmin(em, 'select * from patient');
  await runQuery(em, 'select * from patient where organization_id = ?', [tenantId]);
  await runQuery(em, 'select * from patient where id = ?', [id]);
  await runQuery(em, dynamic);
  await runQuery(em, 'select 1');
}
"#;
        let found = scan_project(&[("cac/query.ts", helpers)], &[], source);
        assert_eq!(lines(&found), vec![(5, RULE_RAW_SQL), (6, RULE_RAW_SQL)]);
        // A function of the same name that this file does not import is not it.
        let unrelated = scan_project(
            &[("cac/query.ts", helpers)],
            &[],
            "async function f(em: EntityManager) {\n  await runQuery(em, 'select * from patient');\n}",
        );
        assert_eq!(lines(&unrelated), vec![]);
        // The wrapper's own body is not a finding when scanned.
        let body = scan_project(&[("cac/query.ts", helpers)], &[], helpers);
        assert_eq!(lines(&body), vec![(4, RULE_RAW_SQL)]);
    }
}
