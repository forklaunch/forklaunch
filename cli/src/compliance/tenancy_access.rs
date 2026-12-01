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
    TenancyExemption, TenancyFinding, TenancySeverity, previous_line_allows, strip_comments,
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
    /// Tables of tenant-scoped entities, and of every entity any project
    /// declares: a raw statement that reads only known tables none of which
    /// is tenant-scoped crosses no tenant line.
    tenant_tables: BTreeSet<String>,
    known_tables: BTreeSet<String>,
    /// String constants declared anywhere in the project (`const NAME =
    /// '<text>'`), for SQL fragments interpolated into a statement. A name
    /// declared twice is dropped.
    sql_constants: HashMap<String, Option<String>>,
    sql_bound: Regex,
    sql_insert: Regex,
    builder_bound: Regex,
    names_tenant: Regex,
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
        // `organization_id = ?`, `= $1`, `= :org`, `= ${org}`, `= any(?)`, `in (?`.
        let sql_bound = Regex::new(&format!(
            r#"(?i)(?:\b|"){columns}"?\s*(?:=\s*(?:any\s*\(\s*)?|in\s*\(\s*)(?:\?|\$\d+|:[a-z_]\w*|\$\{{)"#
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
        Self {
            tenant_entities,
            nullable_tenant,
            column: column.to_string(),
            relation: relation.to_string(),
            owns_tenant_entities,
            known_tables: BTreeSet::new(),
            tenant_tables,
            sql_constants: HashMap::new(),
            sql_bound,
            sql_insert,
            builder_bound,
            names_tenant,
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
    spreads: Vec<String>,
}

#[derive(Default)]
struct EntityCollector<'s> {
    source: &'s str,
    column: &'s str,
    relation: &'s str,
    entities: Vec<EntityDecl>,
    /// Object constants that carry the tenant column, for `...shared` spreads.
    tenant_objects: Vec<String>,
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
                    if self.is_tenant_key(&p.key) {
                        decl.has_tenant = true;
                        let span = p.value.span();
                        let text = &self.source[span.start as usize..span.end as usize];
                        decl.nullable = text.contains(".nullable(");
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
                    if obj.properties.iter().any(|p| match p {
                        ObjectPropertyKind::ObjectProperty(p) => self.is_tenant_key(&p.key),
                        ObjectPropertyKind::SpreadProperty(_) => false,
                    }) {
                        self.tenant_objects.push(name.clone());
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
                if let ClassElement::PropertyDefinition(p) = element
                    && self.is_tenant_key(&p.key)
                {
                    decl.has_tenant = true;
                    decl.nullable = p.optional
                        || p.decorators.iter().any(|d| {
                            let span = d.span();
                            self.source[span.start as usize..span.end as usize]
                                .contains("nullable: true")
                        });
                }
            }
            self.entities.push(decl);
        }
        walk_class(self, it);
    }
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
) -> BTreeMap<String, AccessContext> {
    struct Scanned {
        column: String,
        relation: String,
        entities: Vec<EntityDecl>,
        constants: HashMap<String, Option<String>>,
    }
    let mut scanned: BTreeMap<&str, Scanned> = BTreeMap::new();
    let mut tenant_objects: BTreeSet<String> = BTreeSet::new();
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
            if !declares_entity && !may_hold_sql && !source.contains(column.as_str()) {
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
            tenant_objects.extend(collector.tenant_objects);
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
    let known_tables: BTreeSet<String> = scanned
        .values()
        .flat_map(|s| s.entities.iter().map(|e| e.table.clone()))
        .collect();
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
        for decl in own.entities.iter().filter(|d| is_tenant(d)) {
            tenant.insert(decl.name.clone());
            if decl.nullable {
                nullable.insert(decl.name.clone());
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
                }
            }
        }
        let mut context = AccessContext::new(tenant, nullable, owns, &own.column, &own.relation);
        context.known_tables = known_tables.clone();
        context.tenant_tables = tenant_tables.clone();
        context.sql_constants = own.constants.clone();
        contexts.insert(project.to_string(), context);
    }
    contexts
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
    name: Option<String>,
    span: Option<Span>,
}

enum Filters {
    Kept,
    Off,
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
                        Filters::Off
                    ) {
                        self.constants.filters_off.insert(name);
                    }
                }
                other => {
                    if let Some(text) = literal_text(other, &HashMap::new()) {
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
/// `${…}` kept as `${}`), a concatenation of those, or a constant naming one.
fn literal_text(expr: &Expression, strings: &HashMap<String, Option<String>>) -> Option<String> {
    match peel(expr) {
        Expression::StringLiteral(s) => s.value.as_str().map(str::to_string),
        Expression::TemplateLiteral(t) => {
            let mut text = String::new();
            for (index, quasi) in t.quasis.iter().enumerate() {
                if index > 0 {
                    // A constant SQL fragment reads as its text; anything
                    // else is a value this check cannot see.
                    let known = match t.expressions.get(index - 1).map(peel) {
                        Some(Expression::Identifier(id)) => {
                            strings.get(id.name.as_str()).cloned().flatten()
                        }
                        _ => None,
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
            literal_text(&binary.left, strings)?,
            literal_text(&binary.right, strings)?
        )),
        Expression::Identifier(id) => strings.get(id.name.as_str()).cloned().flatten(),
        _ => None,
    }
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
                    Expression::BooleanLiteral(_) => Filters::Off,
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

    /// Record a finding at `offset`, unless an allow comment sits on the line
    /// above it or above the statement it belongs to.
    fn report(
        &mut self,
        rule: &'static str,
        severity: TenancySeverity,
        offset: u32,
        message: &'static str,
    ) {
        let index = self.line_index(offset);
        if !self.seen.insert((rule, index)) {
            return;
        }
        let statement = self
            .statements
            .last()
            .map(|span| self.line_index(span.start))
            .unwrap_or(index);
        let allowed = previous_line_allows(&self.lines, index)
            .or_else(|| previous_line_allows(&self.lines, statement));
        if let Some(reason) = allowed {
            self.exemptions.push(TenancyExemption {
                rule,
                file: self.file.to_string(),
                line: index + 1,
                reason: if reason.is_empty() {
                    "(no reason given)".to_string()
                } else {
                    reason.to_string()
                },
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
        });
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
                Filters::Off => self.report(
                    RULE_TENANT_FILTER_OFF,
                    TenancySeverity::Error,
                    c.span.start,
                    MSG_FILTER_OFF,
                ),
                Filters::Dynamic => self.report(
                    RULE_TENANT_FILTER_OFF,
                    TenancySeverity::Error,
                    c.span.start,
                    MSG_FILTER_DYNAMIC,
                ),
            }
        }
    }

    /// The row an insert writes: a blank tenant, or (for an object written
    /// out in full, with no spread) no tenant column at all. A nullable
    /// tenant column makes a row with no tenant a deliberate global row.
    fn check_written_row(&mut self, entity: &str, data: &Expression, offset: u32) {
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
                let value =
                    property(obj, &self.ctx.column).or_else(|| property(obj, &self.ctx.relation));
                // `{ organizationId }` shorthand reads as a value like any other.
                match value {
                    Some(value) if is_blank_string(value) || (!nullable && is_nullish(value)) => {
                        self.report(
                            RULE_BLANK_TENANT_WRITE,
                            TenancySeverity::Error,
                            offset,
                            MSG_BLANK_TENANT,
                        );
                    }
                    Some(_) => {}
                    None if !nullable && !has_spread(obj) => self.report(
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
            c.span.start,
            MSG_QUERY_BUILDER,
        );
    }

    /// A raw statement passes when its text is readable here and either
    /// compares the tenant column to a bound parameter, inserts into a column
    /// list that names it, touches no table at all (`select 1`, `set …`), or
    /// names only tables of entities that are not tenant-scoped.
    fn check_statement(&mut self, statement: Option<&Expression>, offset: u32) {
        let Some(text) = statement.and_then(|s| literal_text(s, &self.constants.strings)) else {
            self.report(
                RULE_RAW_SQL,
                TenancySeverity::Error,
                offset,
                MSG_RAW_UNREADABLE,
            );
            return;
        };
        if self.ctx.sql_bound.is_match(&text) || self.ctx.sql_insert.is_match(&text) {
            return;
        }
        let tableless =
            Regex::new(r"(?i)^\s*(?:select|set|show|begin|commit|rollback|savepoint|release)\b")
                .expect("tableless pattern")
                .is_match(&text)
                && !Regex::new(
                    r"(?i)\b(?:from|into|update|join|delete|truncate|table|view|copy)\b",
                )
                .expect("table keyword pattern")
                .is_match(&text);
        if tableless {
            return;
        }
        let tables = statement_tables(&text);
        if !tables.is_empty()
            && tables.iter().all(|table| {
                self.ctx.known_tables.contains(table) && !self.ctx.tenant_tables.contains(table)
            })
        {
            return;
        }
        self.report(RULE_RAW_SQL, TenancySeverity::Error, offset, MSG_RAW_SQL);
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
                    c.span.start,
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
        if runs_statement {
            self.check_statement(first, c.span.start);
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
                    Some(_) if self.classify(object) != Kind::Sanctioned => self.report(
                        RULE_TENANT_FILTER_OFF,
                        TenancySeverity::Error,
                        c.span.start,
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
                        c.span.start,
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
            })
        {
            return;
        }
        for argument in arguments {
            let Some(expr) = argument.as_expression() else {
                continue;
            };
            if self.classify(expr) == Kind::Unbound {
                self.report(
                    RULE_UNBOUND_ORM_HANDOFF,
                    TenancySeverity::Warning,
                    expr.span().start,
                    MSG_HANDOFF,
                );
            }
        }
    }

    fn returns(&mut self, value: &Expression) {
        if self.classify(value) != Kind::Unbound {
            return;
        }
        if let Some(name) = self.scopes.iter().rev().find_map(|s| s.name.clone()) {
            self.unbound_functions.insert(name);
        }
        if self.ctx.owns_tenant_entities {
            self.report(
                RULE_UNBOUND_ORM_HANDOFF,
                TenancySeverity::Warning,
                value.span().start,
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
                }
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
                self.declare(name, kind);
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
                }
                // `row.organizationId = ''`
                if name == self.ctx.column && is_blank_string(&it.right) {
                    self.report(
                        RULE_BLANK_TENANT_WRITE,
                        TenancySeverity::Error,
                        it.span.start,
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
            _ => None,
        };
        self.check_handoff(callee_name, &c.arguments);

        if let Some((object, method)) = member(callee) {
            let first = c.arguments.first().and_then(Argument::as_expression);
            let receiver = self.classify(object);
            let entity = first.and_then(|first| self.is_tenant_entity(first));

            if let (Some(entity), true) = (entity, ENTITY_METHODS.contains(&method)) {
                if receiver == Kind::Unbound {
                    self.report(
                        RULE_UNBOUND_ORM_ACCESS,
                        TenancySeverity::Error,
                        c.span.start,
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
                    self.check_written_row(entity, data, c.span.start);
                }
            } else if receiver == Kind::Unbound
                && INSTANCE_METHODS.contains(&method)
                && matches!(
                    first.map(peel),
                    Some(Expression::Identifier(id)) if self.is_instance(id.name.as_str())
                )
            {
                self.report(
                    RULE_UNBOUND_ORM_ACCESS,
                    TenancySeverity::Error,
                    c.span.start,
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
                        self.check_written_row(entity, data, c.span.start);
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

    /// The five probes that CLI 1.38 passed in silence, verbatim.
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
                (6, RULE_TENANT_FILTER_OFF),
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
        let mut ctx = ctx();
        ctx.known_tables = ["patient", "encounter", "icd10_code"]
            .iter()
            .map(|t| t.to_string())
            .collect();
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
        let contexts = build_contexts(&projects);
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
        assert!(cac.known_tables.contains("icd10_code"));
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
}
