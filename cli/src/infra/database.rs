//! `forklaunch infra remove <project> database`: take a database off a
//! TypeScript service or worker.
//!
//! Declaring a database (at `init`, or by keeping the scaffold's default)
//! writes more than a manifest line: the MikroORM setup and its registrations,
//! the tenant filter in server.ts, a migration process, the retention job,
//! the compliance (export/erase) endpoints, test harness wiring, package
//! dependencies and scripts, `.env.local` lines and a local database in
//! docker-compose. This command takes all of that out again, in place, and
//! only that: every other line of every file stays as it is.
//!
//! It refuses while code of the project itself still uses the ORM (entities,
//! an `EntityManager`, the `Orm` or `EntityMgr` registrations): removing the
//! wiring under such code would leave it failing to build or, worse, failing
//! at runtime. The refusal names every file and line to change first.
//!
//! The next deploy without the declaration is what removes the cloud
//! database, and with it its data. The command says so, and says to export
//! first.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use clap::ArgMatches;
use regex::Regex;

use super::{
    capabilities::CapabilityEdit,
    compose_edit::{self, ComposeRewrite},
    in_place,
};
use crate::{
    constants::{Database, Runtime},
    core::{
        docker::{DockerCompose, clean_up_unused_infrastructure_services},
        manifest::{ProjectType, application::ApplicationManifestData},
        package_json::package_json_constants::{
            project_dev_local_script, project_dev_server_script, project_start_server_script,
            project_start_worker_script,
        },
        validate::require_manifest,
    },
};

/// The names `infra remove` takes for this.
pub(super) fn is_database(name: &str) -> bool {
    matches!(name, "database" | "db")
}

/// Generated files that exist only for the database. They are deleted.
const DELETED: &[&str] = &[
    "mikro-orm.config.ts",
    "scripts/enforce-retention.ts",
    "persistence/seeder.ts",
    "api/controllers/compliance.controller.ts",
    "api/routes/compliance.routes.ts",
    "api/contracts/compliance.contract.ts",
];

/// Generated files that carry database wiring among other things. Only the
/// database lines are taken out.
const EDITED: &[&str] = &[
    "registrations.ts",
    "server.ts",
    "worker.ts",
    "sdk.ts",
    "__test__/test-utils.ts",
    "api/controllers/index.ts",
    "api/routes/index.ts",
    "api/contracts/index.ts",
];

/// Directories never read: build output and installed packages. Migration
/// directories are handled on their own (see `migration_dirs`).
const SKIPPED_DIRS: &[&str] = &["node_modules", "dist", "lib", "production", ".turbo"];

/// The environment variables the generated stack sets for the database.
const DB_ENV: &[&str] = &["DB_NAME", "DB_HOST", "DB_USER", "DB_PASSWORD", "DB_PORT"];

/// A line of the project's own code that still uses the ORM.
#[derive(Debug, PartialEq)]
pub(crate) struct OrmUse {
    pub(crate) file: String,
    pub(crate) line: usize,
    pub(crate) text: String,
}

fn orm_pattern() -> Regex {
    Regex::new(
        r#"@mikro-orm/|\bEntityManager\b|\bEntityMgr\b|\bMikroORM\b|\bAnyMikroORM\b|\bOrm\b|mikro-orm\.config|persistence/entities|\.entity['"]|\bdefine(Compliance)?Entity\b"#,
    )
    .unwrap()
}

/// The lines of `text` that use the ORM, comments aside.
pub(crate) fn orm_uses(file: &str, text: &str) -> Vec<OrmUse> {
    let pattern = orm_pattern();
    let mut in_block_comment = false;
    let mut uses = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let trimmed = line.trim_start();
        if in_block_comment {
            if trimmed.contains("*/") {
                in_block_comment = false;
            }
            continue;
        }
        if trimmed.starts_with("/*") {
            in_block_comment = !trimmed.contains("*/");
            continue;
        }
        if trimmed.starts_with("//") || trimmed.starts_with('*') {
            continue;
        }
        let code = match line.find("//") {
            // A `//` inside a string (a URL) is not a comment; only a
            // trailing comment after code is dropped, and only when no quote
            // follows it.
            Some(at) if !line[at..].contains(['"', '\'', '`']) => &line[..at],
            _ => line,
        };
        if pattern.is_match(code) {
            uses.push(OrmUse {
                file: file.to_string(),
                line: index + 1,
                text: line.trim().to_string(),
            });
        }
    }
    uses
}

/// Whitespace-free form of a line, so formatting does not hide a match.
fn squash(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace()).collect()
}

/// Remove the lines of `text` that are, formatting aside, one of `lines`.
fn remove_lines(text: &str, lines: &[&str]) -> String {
    let wanted: Vec<String> = lines.iter().map(|l| squash(l)).collect();
    text.split_inclusive('\n')
        .filter(|line| !wanted.contains(&squash(line)))
        .collect()
}

/// registrations.ts: the ORM, the scoped entity manager, the retention and
/// compliance services, and the imports only they read.
pub(crate) fn strip_registrations(text: &str) -> Result<String> {
    let mut after =
        in_place::remove_config_entries(text, "runtimeDependencies", &["Orm", "EntityMgr"])?;
    after = in_place::remove_config_entries(
        &after,
        "serviceDependencies",
        &["RetentionService", "ComplianceDataService"],
    )?;
    Ok(in_place::drop_orphaned_imports(
        text,
        &after,
        &[
            "ForkOptions",
            "EntityManager",
            "MikroORM",
            "mikroOrmOptionsConfig",
            "wrapEmWithTenantContext",
            "RetentionService",
            "ComplianceDataService",
        ],
    ))
}

/// server.ts (worker.ts alike): the tenant filter and row-level security set
/// up on the ORM, and the compliance router.
pub(crate) fn strip_server(text: &str) -> String {
    let after = remove_lines(
        text,
        &[
            "const orm = ci.resolve(tokens.Orm);",
            "setupTenantFilter(orm, { logger: openTelemetryCollector });",
            "setupRls(orm, { logger: openTelemetryCollector });",
            "app.use(complianceRouter);",
        ],
    );
    in_place::drop_orphaned_imports(
        text,
        &after,
        &["setupRls", "setupTenantFilter", "complianceRouter"],
    )
}

/// sdk.ts: the compliance endpoints, from the type and the client.
pub(crate) fn strip_sdk(text: &str) -> Result<String> {
    let member = Regex::new(
        r"(?m)^[ \t]*compliance:\s*\{\s*eraseUserData:\s*typeof\s+eraseUserData;?\s*exportUserData:\s*typeof\s+exportUserData;?\s*\};?[ \t]*\r?\n",
    )
    .unwrap();
    let mut after = member.replace(text, "").into_owned();
    if let Some(client) = Regex::new(r"\bconst\s+(\w+SdkClient)\s*=")
        .unwrap()
        .captures(&after)
        .map(|c| c[1].to_string())
    {
        after = in_place::remove_config_entries(&after, &client, &["compliance"])?;
    }
    Ok(in_place::drop_orphaned_imports(
        text,
        &after,
        &["eraseUserData", "exportUserData"],
    ))
}

/// api/{controllers,routes,contracts}/index.ts: the compliance re-export.
pub(crate) fn strip_index(text: &str) -> String {
    let export = Regex::new(
        r#"(?m)^[ \t]*export\s+\*\s+from\s+['"]\./compliance\.(controller|routes|contract)['"];?[ \t]*\r?\n?"#,
    )
    .unwrap();
    export.replace_all(text, "").into_owned()
}

/// __test__/test-utils.ts: the harness's database setup and the sample data
/// helper.
pub(crate) fn strip_test_utils(text: &str) -> String {
    let harness = Regex::new(
        r"(?s)[ \t]*getConfig:\s*async\s*\(\)\s*=>\s*\{.*?\n[ \t]*migrationsPath,[ \t]*\r?\n",
    )
    .unwrap();
    let migrations = Regex::new(
        r"(?s)const migrationsPath = [^\n]*\n.*?readdirSync\(migrationsPath\)[^\n]*\r?\n",
    )
    .unwrap();
    let sample = Regex::new(
        r"(?s)\r?\n*export const setupTestData = async \(em: EntityManager\) => \{.*?\n\};[ \t]*\r?\n",
    )
    .unwrap();
    let mut after = harness.replace(text, "").into_owned();
    after = migrations.replace(&after, "").into_owned();
    after = sample.replace(&after, "\n").into_owned();
    after = remove_lines(&after, &["orm?: AnyMikroORM;"]);
    // The test defaults only the database read.
    let defaults =
        Regex::new(r"(?m)^[ \t]*(DATABASE_TYPE|MIGRATIONS_PATH|DB_SSL): '[^']*',?[ \t]*\r?\n")
            .unwrap();
    after = defaults.replace_all(&after, "").into_owned();
    after = after.replace("\n\n\n", "\n\n");
    in_place::drop_orphaned_imports(
        text,
        &after,
        &[
            "getEnvVar",
            "AnyMikroORM",
            "DatabaseType",
            "EntityManager",
            "existsSync",
            "readdirSync",
        ],
    )
}

/// package.json: the MikroORM packages, the migration, seed and retention
/// scripts, and the `migrate:up &&` step of the generated dev and start
/// scripts. A script someone changed is left alone.
pub(crate) fn strip_package_json(
    text: &str,
    runtime: &Runtime,
    database: Database,
) -> Result<String> {
    let package: serde_json::Value =
        serde_json::from_str(text).context("package.json is not JSON")?;
    let mut after = text.to_string();
    for section in ["dependencies", "devDependencies"] {
        let names: Vec<String> = package[section]
            .as_object()
            .map(|deps| {
                deps.keys()
                    .filter(|name| name.starts_with("@mikro-orm/"))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        for name in names {
            after = in_place::remove_package_entry(&after, section, &name)?;
        }
    }
    // MikroORM's own config lookup.
    after = in_place::remove_package_key(&after, "mikro-orm")?;
    let scripts = package["scripts"].as_object();
    let script = |name: &str| scripts.and_then(|s| s.get(name)).and_then(|v| v.as_str());
    for name in [
        "migrate:create",
        "migrate:down",
        "migrate:init",
        "migrate:up",
        "seed",
        "retention:enforce",
    ] {
        if script(name).is_some() {
            after = in_place::remove_package_entry(&after, "scripts", name)?;
        }
    }
    // The image's processes: only when still what the image writes.
    for (name, file) in [
        ("migrate:production", "migrate"),
        ("start:production:retention", "retention"),
    ] {
        if script(name).is_some_and(|s| s.ends_with(&format!("production/{file}.mjs"))) {
            after = in_place::remove_package_entry(&after, "scripts", name)?;
        }
    }
    let rewrites = [
        (
            "dev",
            project_dev_server_script(runtime, Some(database)),
            project_dev_server_script(runtime, None),
        ),
        (
            "dev:local",
            project_dev_local_script(runtime, Some(database)),
            project_dev_local_script(runtime, None),
        ),
        (
            "start",
            project_start_server_script(runtime, Some(database)),
            project_start_server_script(runtime, None),
        ),
        (
            "start:server",
            project_start_server_script(runtime, Some(database)),
            project_start_server_script(runtime, None),
        ),
        (
            "start:worker",
            project_start_worker_script(runtime, Some(database)),
            project_start_worker_script(runtime, None),
        ),
    ];
    for (name, with, without) in rewrites {
        if script(name) == Some(with.as_str()) && with != without {
            let from = format!(
                "{}: {}",
                serde_json::to_string(name)?,
                serde_json::to_string(&with)?
            );
            let to = format!(
                "{}: {}",
                serde_json::to_string(name)?,
                serde_json::to_string(&without)?
            );
            after = after.replacen(&from, &to, 1);
        }
    }
    Ok(after)
}

/// .env.local / .env.test: the database settings.
pub(crate) fn strip_env(text: &str) -> String {
    text.split_inclusive('\n')
        .filter(|line| {
            in_place::env_key(line).is_none_or(|key| {
                !DB_ENV.contains(&key)
                    && !matches!(key, "DB_SSL" | "DATABASE_TYPE" | "MIGRATIONS_PATH")
            })
        })
        .collect()
}

/// docker-compose: the project's database settings and its migration
/// process, then the database itself when nothing else declares it.
pub(crate) fn strip_compose(
    compose: &mut DockerCompose,
    keys: &[String],
    project: &str,
    remaining: Vec<crate::core::manifest::ProjectEntry>,
    database: &str,
) -> Result<Vec<String>> {
    let mut kept = Vec::new();
    let migrate = format!("{project}-migrate");
    let generated_migrate = compose.services.get(&migrate).is_some_and(|service| {
        service.command.as_ref().is_some_and(|command| {
            command
                .iter()
                .any(|part| part.ends_with("production/migrate.mjs"))
        })
    });
    if generated_migrate {
        compose.services.shift_remove(&migrate);
    } else if compose.services.contains_key(&migrate) {
        kept.push(format!("{migrate} (its command is not the generated one)"));
    }
    let hosts: Vec<String> = Database::VARIANTS.iter().map(|d| d.to_string()).collect();
    for key in keys {
        let Some(service) = compose.services.get_mut(key) else {
            continue;
        };
        if let Some(environment) = service.environment.as_mut() {
            let generated = environment
                .get("DB_HOST")
                .is_some_and(|host| hosts.contains(host));
            if generated {
                for name in DB_ENV {
                    environment.shift_remove(*name);
                }
            } else if environment.contains_key("DB_HOST") {
                kept.push(format!(
                    "{key} DB_* settings (DB_HOST is not a generated database)"
                ));
            }
        }
    }
    for service in compose.services.values_mut() {
        if let Some(depends_on) = service.depends_on.as_mut()
            && generated_migrate
        {
            depends_on.shift_remove(&migrate);
        }
    }
    for key in keys {
        if let Some(depends_on) = compose
            .services
            .get_mut(key)
            .and_then(|service| service.depends_on.as_mut())
        {
            depends_on.shift_remove(database);
        }
    }
    for service in compose.services.values_mut() {
        if service.depends_on.as_ref().is_some_and(|d| d.is_empty()) {
            service.depends_on = None;
        }
    }
    clean_up_unused_infrastructure_services(compose, remaining)?;
    Ok(kept)
}

/// The project's TypeScript sources, relative to it, with their text.
fn sources(project_path: &Path) -> Result<BTreeMap<String, String>> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, String>) -> Result<()> {
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if entry.file_type()?.is_dir() {
                if SKIPPED_DIRS.contains(&name.as_str()) || name.starts_with("migrations") {
                    continue;
                }
                walk(root, &path, out)?;
            } else if [".ts", ".tsx", ".mts", ".cts"]
                .iter()
                .any(|ext| name.ends_with(ext))
                && !name.ends_with(".d.ts")
            {
                let rel = path
                    .strip_prefix(root)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .replace('\\', "/");
                out.insert(rel, std::fs::read_to_string(&path)?);
            }
        }
        Ok(())
    }
    let mut out = BTreeMap::new();
    walk(project_path, project_path, &mut out)?;
    Ok(out)
}

/// `migrations-<database>/` directories: the schema history of the database
/// being removed.
fn migration_dirs(project_path: &Path) -> Result<Vec<PathBuf>> {
    let mut dirs = Vec::new();
    for entry in std::fs::read_dir(project_path)? {
        let entry = entry?;
        if entry.file_type()?.is_dir()
            && entry
                .file_name()
                .to_string_lossy()
                .starts_with("migrations")
        {
            dirs.push(entry.path());
        }
    }
    Ok(dirs)
}

fn files_under(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            files.extend(files_under(&entry.path())?);
        } else {
            files.push(entry.path());
        }
    }
    Ok(files)
}

/// What to say before anything happens: the cloud database goes with the
/// next deploy.
pub(crate) fn data_warning(project: &str, database: &str) -> String {
    format!(
        "warning: the next deploy without this declaration deletes '{project}''s {database} \
         database in every environment it is deployed to, and the data in it. Export what you \
         need first: `forklaunch data db tables` shows what is there; take a full copy with a \
         database snapshot or a dump (`pg_dump`, `mysqldump`) before you deploy.\n"
    )
}

/// Refusal text: every place the project's code still uses the ORM.
pub(crate) fn refusal(project: &str, uses: &[OrmUse]) -> String {
    let mut message = format!(
        "'{project}' still uses the database in its own code; nothing was changed. Remove or \
         replace these uses first (entities, EntityManager, the Orm/EntityMgr registrations), \
         then run this again:\n"
    );
    for found in uses {
        message.push_str(&format!(
            "  {}:{}  {}\n",
            found.file, found.line, found.text
        ));
    }
    message
}

pub(super) fn remove(matches: &ArgMatches) -> Result<()> {
    let project_name = matches.get_one::<String>("service").unwrap().clone();
    let dryrun = matches.get_flag("dryrun");
    let (app_root, manifest) = require_manifest(matches)?;
    let project = manifest
        .projects
        .iter()
        .find(|p| p.name == project_name)
        .with_context(|| format!("no project named '{project_name}' in the manifest"))?;
    match project.r#type {
        ProjectType::Service | ProjectType::Worker => {}
        _ => bail!("'{project_name}' is not a service or a worker"),
    }
    let Some(database) = project.resources.as_ref().and_then(|r| r.database.clone()) else {
        bail!("'{project_name}' does not declare a database");
    };
    if project
        .metadata
        .as_ref()
        .and_then(|metadata| metadata.language.as_deref())
        == Some("rust")
        || crate::init::rust_project::is_rust_project(&app_root, &project_name)?
    {
        bail!(
            "'{project_name}' is a Rust project; `infra remove database` changes TypeScript \
             projects. Remove `database` from its [projects.resources] in \
             .forklaunch/manifest.toml and its sqlx wiring by hand"
        );
    }
    let database_kind: Database = database
        .parse()
        .with_context(|| format!("unknown database '{database}' in the manifest"))?;
    let runtime: Runtime = manifest.runtime.parse().unwrap_or(Runtime::Node);
    let project_path = app_root.join(&manifest.modules_path).join(&project_name);

    let staged = plan(
        &app_root,
        &manifest,
        &project_name,
        &project_path,
        &database,
        database_kind,
        &runtime,
    )?;
    let (edit, kept, manual_compose) = match staged {
        Plan::Refused(uses) => bail!("{}", refusal(&project_name, &uses)),
        Plan::Ready {
            edit,
            kept,
            manual_compose,
        } => (edit, kept, manual_compose),
    };

    eprint!("{}", data_warning(&project_name, &database));
    if dryrun {
        for (path, writes) in edit.changed_paths() {
            println!(
                "{} {}",
                if writes { "write " } else { "delete" },
                path.strip_prefix(&app_root).unwrap_or(&path).display()
            );
        }
    } else {
        edit.commit()?;
        // The generated production image lists each project's migration and
        // retention processes; refresh it (an edited image is left alone).
        crate::init::rust_project::refresh_mixed_images(&app_root)?;
        println!("Removed {database} from {project_name}");
        println!(
            "Next: run your package manager's install to update the lockfile, then build and \
             test '{project_name}' before deploying."
        );
    }
    for note in kept {
        eprintln!("note: kept {note}");
    }
    if let Some(note) = manual_compose {
        eprint!("{note}");
    }
    Ok(())
}

/// The registrations a database brings: the ORM, the scoped entity manager
/// (tenant-filtered), and the retention and compliance services.
/// Written in the `createConfigInjector(…, { … })` form
/// [`in_place::add_config_entries`] reads; only the entries are used.
const RUNTIME_BLOCK: &str = "const configInjector = createConfigInjector(SchemaValidator(), {
    Orm: {
        lifetime: Lifetime.Singleton,
        type: MikroORM,
        factory: () => new MikroORM(mikroOrmOptionsConfig)
    },
    EntityMgr: {
        lifetime: Lifetime.Scoped,
        type: EntityManager,
        factory: (
            { Orm },
            context?: { entityManagerOptions?: ForkOptions; tenantId?: string }
        ) =>
            wrapEmWithTenantContext(
                Orm.em.fork(context?.entityManagerOptions),
                context?.tenantId
            ) as EntityManager
    }
});";

const SERVICE_BLOCK: &str = "const configInjector = createConfigInjector(SchemaValidator(), {
    RetentionService: {
        lifetime: Lifetime.Singleton,
        type: RetentionService,
        factory: ({ Orm, OtelCollector }) => new RetentionService(Orm, OtelCollector)
    },
    ComplianceDataService: {
        lifetime: Lifetime.Singleton,
        type: ComplianceDataService,
        factory: ({ Orm, OtelCollector }) => new ComplianceDataService(Orm, OtelCollector)
    }
});";

/// registrations.ts: what `--database <type>` would have generated.
pub(crate) fn add_to_registrations(text: &str, database: &str) -> Result<String> {
    let mut after = in_place::add_config_entries(text, "runtimeDependencies", RUNTIME_BLOCK)?;
    after = in_place::add_config_entries(&after, "serviceDependencies", SERVICE_BLOCK)?;
    after = in_place::add_named_imports(
        &after,
        "@forklaunch/core/services",
        &["ComplianceDataService", "RetentionService"],
    );
    after = in_place::add_named_imports(
        &after,
        "@forklaunch/core/persistence",
        &["wrapEmWithTenantContext"],
    );
    after = in_place::add_named_imports(&after, "@mikro-orm/core", &["ForkOptions"]);
    after = in_place::add_named_imports(
        &after,
        &format!("@mikro-orm/{database}"),
        &["EntityManager", "MikroORM"],
    );
    Ok(in_place::add_default_import(
        &after,
        "mikroOrmOptionsConfig",
        "./mikro-orm.config",
    ))
}

/// server.ts: the tenant filter and row-level security on the ORM, right
/// after the telemetry collector the template resolves first.
pub(crate) fn add_to_server(text: &str) -> Option<String> {
    if text.contains("tokens.Orm") {
        return Some(text.to_string());
    }
    let anchor =
        Regex::new(r"(?m)^const openTelemetryCollector = ci\.resolve\(tokens\.\w+\);[ \t]*\r?\n")
            .unwrap();
    let found = anchor.find(text)?;
    let lines = "const orm = ci.resolve(tokens.Orm);\n\
                 setupTenantFilter(orm, { logger: openTelemetryCollector });\n\
                 setupRls(orm, { logger: openTelemetryCollector });\n";
    let after = format!("{}{lines}{}", &text[..found.end()], &text[found.end()..]);
    Some(in_place::add_named_imports(
        &after,
        "@forklaunch/core/persistence",
        &["setupRls", "setupTenantFilter"],
    ))
}

/// package.json: the MikroORM packages, the migration, seed and retention
/// scripts, and `migrate:up &&` ahead of the generated dev and start scripts.
pub(crate) fn add_to_package_json(
    text: &str,
    runtime: &Runtime,
    database: Database,
) -> Result<String> {
    use crate::core::package_json::package_json_constants::{
        MIKRO_ORM_CLI_VERSION, MIKRO_ORM_CORE_VERSION, MIKRO_ORM_DATABASE_VERSION,
        MIKRO_ORM_MIGRATIONS_VERSION, MIKRO_ORM_SEEDER_VERSION, PROJECT_SEED_SCRIPT,
        project_migrate_script, project_retention_enforce_script,
    };
    let package: serde_json::Value =
        serde_json::from_str(text).context("package.json is not JSON")?;
    let mut after = text.to_string();
    let migrations = if database == Database::MongoDB {
        "@mikro-orm/migrations-mongodb"
    } else {
        "@mikro-orm/migrations"
    };
    for (name, version) in [
        ("@mikro-orm/core", MIKRO_ORM_CORE_VERSION),
        (migrations, MIKRO_ORM_MIGRATIONS_VERSION),
        (
            &format!("@mikro-orm/{}", database.to_string()) as &str,
            MIKRO_ORM_DATABASE_VERSION,
        ),
        ("@mikro-orm/seeder", MIKRO_ORM_SEEDER_VERSION),
    ] {
        after = in_place::add_package_entry(&after, "dependencies", name, version)?;
    }
    if package.get("devDependencies").is_some() {
        after = in_place::add_package_entry(
            &after,
            "devDependencies",
            "@mikro-orm/cli",
            MIKRO_ORM_CLI_VERSION,
        )?;
    }
    after = in_place::add_package_key(
        &after,
        "mikro-orm",
        &serde_json::json!({
            "manifest_paths": crate::core::package_json::project_package_json::MIKRO_ORM_CONFIG_PATHS
        }),
    )?;
    let mut scripts = vec![
        ("migrate:create", project_migrate_script("create")),
        ("migrate:down", project_migrate_script("down")),
        ("migrate:init", project_migrate_script("init")),
        ("migrate:up", project_migrate_script("up")),
        (
            "retention:enforce",
            project_retention_enforce_script(runtime),
        ),
    ];
    if database != Database::MongoDB {
        scripts.push(("seed", PROJECT_SEED_SCRIPT.to_string()));
    }
    for (name, script) in scripts {
        after = in_place::add_package_entry(&after, "scripts", name, &script)?;
    }
    let current = |name: &str| {
        package["scripts"]
            .get(name)
            .and_then(|v| v.as_str())
            .map(str::to_string)
    };
    let rewrites = [
        (
            "dev",
            project_dev_server_script(runtime, None),
            project_dev_server_script(runtime, Some(database)),
        ),
        (
            "dev:local",
            project_dev_local_script(runtime, None),
            project_dev_local_script(runtime, Some(database)),
        ),
        (
            "start",
            project_start_server_script(runtime, None),
            project_start_server_script(runtime, Some(database)),
        ),
        (
            "start:server",
            project_start_server_script(runtime, None),
            project_start_server_script(runtime, Some(database)),
        ),
    ];
    for (name, without, with) in rewrites {
        if current(name).as_deref() == Some(without.as_str()) && with != without {
            let from = format!(
                "{}: {}",
                serde_json::to_string(name)?,
                serde_json::to_string(&without)?
            );
            let to = format!(
                "{}: {}",
                serde_json::to_string(name)?,
                serde_json::to_string(&with)?
            );
            after = after.replacen(&from, &to, 1);
        }
    }
    Ok(after)
}

pub(super) fn add(matches: &ArgMatches) -> Result<()> {
    use crate::core::{
        docker::add_database_to_docker_compose,
        manifest::{
            ApplicationInitializationMetadata, InitializableManifestConfig,
            InitializableManifestConfigMetadata,
        },
        template::render_embedded_template,
    };

    let project_name = matches.get_one::<String>("service").unwrap().clone();
    let dryrun = matches.get_flag("dryrun");
    let choices: Vec<&str> = Database::VARIANTS.to_vec();
    let Some(database_name) = matches.get_one::<String>("database") else {
        bail!(
            "say which database: --database <{}> (a database is a separately billed resource)",
            choices.join("|")
        );
    };
    let database: Database = database_name.parse()?;
    let (app_root, manifest) = require_manifest(matches)?;
    let project = manifest
        .projects
        .iter()
        .find(|p| p.name == project_name)
        .with_context(|| format!("no project named '{project_name}' in the manifest"))?;
    match project.r#type {
        ProjectType::Service => {}
        ProjectType::Worker => bail!(
            "'{project_name}' is a worker; its database is its queue backend: `forklaunch change worker {project_name} --type database`"
        ),
        _ => bail!("'{project_name}' is not a service"),
    }
    if let Some(existing) = project
        .resources
        .as_ref()
        .and_then(|r| r.database.as_deref())
    {
        bail!("'{project_name}' already has a database ({existing})");
    }
    if project
        .metadata
        .as_ref()
        .and_then(|metadata| metadata.language.as_deref())
        == Some("rust")
        || crate::init::rust_project::is_rust_project(&app_root, &project_name)?
    {
        bail!(
            "'{project_name}' is a Rust project; `infra add database` changes TypeScript \
             services. A Rust service gets PostgreSQL when created with `--database postgresql`"
        );
    }
    let runtime: Runtime = manifest.runtime.parse().unwrap_or(Runtime::Node);
    let modules = app_root.join(&manifest.modules_path);
    let project_path = modules.join(&project_name);

    let application = manifest.initialize(InitializableManifestConfigMetadata::Application(
        ApplicationInitializationMetadata {
            app_name: manifest.app_name.clone(),
            database: None,
        },
    ));
    let description = project.description.clone();
    let data = crate::init::service::service_manifest_data(
        &application,
        &modules,
        &project_name,
        &description,
        Some(&database),
        &[],
        false,
    );

    let mut edit = CapabilityEdit::new(
        &app_root,
        &manifest.app_name,
        &project_name,
        &project_path,
        Vec::new(),
        Vec::new(),
    );
    let mut manual = Vec::new();

    // New files: what the template writes only with a database. A file that
    // exists already is the project's and stays.
    let name = &data.camel_case_name;
    let files = [
        (
            "project/service/mikro-orm.config.ts",
            "mikro-orm.config.ts".to_string(),
        ),
        (
            "project/service/scripts/enforce-retention.ts",
            "scripts/enforce-retention.ts".to_string(),
        ),
        (
            "router/persistence/seeder.ts",
            "persistence/seeder.ts".to_string(),
        ),
        (
            "router/persistence/entities/{{camel_case_name}}Record.entity.ts",
            format!("persistence/entities/{name}Record.entity.ts"),
        ),
        (
            "router/persistence/entities/index.ts",
            "persistence/entities/index.ts".to_string(),
        ),
        (
            "router/persistence/seeders/{{camel_case_name}}Record.seeder.ts",
            format!("persistence/seeders/{name}Record.seeder.ts"),
        ),
        (
            "router/persistence/seeders/index.ts",
            "persistence/seeders/index.ts".to_string(),
        ),
        (
            "router/persistence/seed.data.ts",
            "persistence/seed.data.ts".to_string(),
        ),
    ];
    for (template, target) in files {
        let path = project_path.join(&target);
        if edit.read(&path)?.is_none() {
            edit.write(path, render_embedded_template(template, &data)?);
        }
    }

    let registrations = edit.registrations_path();
    if let Some(text) = edit.read(&registrations)? {
        let after = add_to_registrations(&text, &database.to_string())?;
        if after != text {
            edit.write(registrations, after);
        }
    }
    let server = project_path.join("server.ts");
    if let Some(text) = edit.read(&server)? {
        match add_to_server(&text) {
            Some(after) if after != text => edit.write(server, after),
            Some(_) => {}
            None => manual.push(
                "server.ts: after resolving the telemetry collector, add \
                 `const orm = ci.resolve(tokens.Orm); setupTenantFilter(orm, { logger: openTelemetryCollector }); setupRls(orm, { logger: openTelemetryCollector });` \
                 (imported from @forklaunch/core/persistence)"
                    .to_string(),
            ),
        }
    }
    let test_utils = project_path.join("__test__").join("test-utils.ts");
    if let Some(text) = edit.read(&test_utils)?
        && !text.contains("getConfig")
    {
        let mut cache = crate::core::rendered_template::RenderedTemplatesCache::new();
        cache.insert(
            test_utils.to_string_lossy().to_string(),
            crate::core::rendered_template::RenderedTemplate {
                path: test_utils.clone(),
                content: text,
                context: None,
            },
        );
        let after = crate::core::ast::transformations::transform_test_utils_ts::transform_test_utils_add_database(
            &cache,
            &project_path,
            &database,
        )?;
        edit.write(test_utils, after);
    }
    let package_json = project_path.join("package.json");
    if let Some(text) = edit.read(&package_json)? {
        let after = add_to_package_json(&text, &runtime, database)?;
        if after != text {
            edit.write(package_json, after);
        }
    }
    let port = data.database_port.clone().unwrap_or_default();
    let db_name = format!("{}-{}-dev", manifest.app_name, project_name);
    let mut env = vec![("DB_NAME", db_name.as_str())];
    if !data.is_in_memory_database {
        env.extend([
            ("DB_HOST", "localhost"),
            ("DB_USER", database_name.as_str()),
            ("DB_PASSWORD", database_name.as_str()),
            ("DB_PORT", port.as_str()),
        ]);
    }
    edit.ensure_env_local(&env)?;

    let manifest_path = app_root.join(".forklaunch").join("manifest.toml");
    let text = std::fs::read_to_string(&manifest_path)?;
    let after =
        in_place::set_manifest_resource(&text, &project_name, "database", Some(database_name))?;
    if after != text {
        edit.write(manifest_path, after);
    }

    // The shared core's base entity properties for this kind of database
    // (an application without the shared core library has nowhere to put
    // them).
    let core_templates = if modules.join("core").join("package.json").is_file() {
        crate::core::database::add_base_entity_to_core(
            &crate::core::manifest::ManifestData::Service(&data),
            &modules,
        )?
    } else {
        Vec::new()
    };
    for template in core_templates {
        let unchanged = edit
            .read(&template.path)?
            .is_some_and(|current| current == template.content);
        if !unchanged {
            edit.write(template.path, template.content);
        }
    }

    let mut manual_compose = None;
    let compose_path = app_root.join("docker-compose.yaml");
    if let Some(text) = edit.read(&compose_path)? {
        let mut compose: DockerCompose = serde_yml::from_str(&text)?;
        let keys = super::local::typescript_compose_keys(
            &compose,
            &manifest.projects,
            &project_name,
            &project.r#type,
        );
        let mut generated = indexmap::IndexMap::new();
        add_database_to_docker_compose(
            &crate::core::manifest::ManifestData::Service(&data),
            &mut compose,
            &mut generated,
        )?;
        // `add_database_to_docker_compose` gives settings only when it creates
        // the database container; a project joining an existing one gets the
        // same settings, pointed at that container.
        let host = if data.is_in_memory_database {
            None
        } else if database == Database::PostgreSQL {
            Some("postgresql".to_string())
        } else {
            Some(database.to_string())
        };
        if let Some(host) = &host {
            generated.insert("DB_NAME".to_string(), db_name.clone());
            generated.insert("DB_HOST".to_string(), host.clone());
            generated.insert("DB_USER".to_string(), database_name.clone());
            generated.insert("DB_PASSWORD".to_string(), database_name.clone());
            generated.insert("DB_PORT".to_string(), port.clone());
        }
        for key in &keys {
            let service = compose.services.get_mut(key).expect("a compose key");
            let environment = service.environment.get_or_insert_with(Default::default);
            for (k, v) in &generated {
                environment.entry(k.clone()).or_insert_with(|| v.clone());
            }
            if let Some(host) = &host {
                service
                    .depends_on
                    .get_or_insert_with(Default::default)
                    .entry(host.clone())
                    .or_default();
            }
        }
        match compose_edit::rewrite(&text, &compose)? {
            ComposeRewrite::Unchanged => {}
            ComposeRewrite::Edited(updated) => edit.write(compose_path, updated),
            ComposeRewrite::Manual { reason, snippet } => {
                manual_compose = Some(super::local::manual_compose_note(&reason, &snippet));
            }
        }
    }

    eprintln!(
        "note: a {database_name} database is a separately billed resource; the next deploy creates \
         it for '{project_name}' in each environment it is deployed to."
    );
    if dryrun {
        for (path, writes) in edit.changed_paths() {
            println!(
                "{} {}",
                if writes { "write " } else { "delete" },
                path.strip_prefix(&app_root).unwrap_or(&path).display()
            );
        }
    } else {
        edit.commit()?;
        crate::init::rust_project::refresh_mixed_images(&app_root)?;
        println!("Added {database_name} to {project_name}");
        println!(
            "Next: install packages, then `migrate:init` once your entities are in \
             persistence/entities (a starter `{name}Record` is there)."
        );
    }
    for note in manual {
        eprintln!("note: make this change by hand: {note}");
    }
    if let Some(note) = manual_compose {
        eprint!("{note}");
    }
    Ok(())
}

enum Plan {
    Refused(Vec<OrmUse>),
    Ready {
        edit: Box<CapabilityEdit>,
        kept: Vec<String>,
        manual_compose: Option<String>,
    },
}

fn plan(
    app_root: &Path,
    manifest: &ApplicationManifestData,
    project_name: &str,
    project_path: &Path,
    database: &str,
    database_kind: Database,
    runtime: &Runtime,
) -> Result<Plan> {
    let mut edit = CapabilityEdit::new(
        app_root,
        &manifest.app_name,
        project_name,
        project_path,
        Vec::new(),
        Vec::new(),
    );
    let stage = |edit: &mut CapabilityEdit, path: PathBuf, before: &str, after: String| {
        if after != before {
            edit.write(path, after);
        }
    };
    let mut uses = Vec::new();
    for (rel, text) in sources(project_path)? {
        if DELETED.contains(&rel.as_str()) {
            edit.delete(project_path.join(&rel));
            continue;
        }
        let after = match rel.as_str() {
            "registrations.ts" => strip_registrations(&text)?,
            "server.ts" | "worker.ts" => strip_server(&text),
            "sdk.ts" => strip_sdk(&text)?,
            "__test__/test-utils.ts" => strip_test_utils(&text),
            _ if EDITED.contains(&rel.as_str()) => strip_index(&text),
            _ => text.clone(),
        };
        uses.extend(orm_uses(&rel, &after));
        stage(&mut edit, project_path.join(&rel), &text, after);
    }
    if !uses.is_empty() {
        return Ok(Plan::Refused(uses));
    }
    for dir in migration_dirs(project_path)? {
        for file in files_under(&dir)? {
            edit.delete(file);
        }
    }

    let package_json = project_path.join("package.json");
    if let Some(text) = edit.read(&package_json)? {
        let after = strip_package_json(&text, runtime, database_kind)?;
        stage(&mut edit, package_json, &text, after);
    }
    for env in [".env.local", ".env.test"] {
        let path = project_path.join(env);
        if let Some(text) = edit.read(&path)? {
            let after = strip_env(&text);
            stage(&mut edit, path, &text, after);
        }
    }

    let manifest_path = app_root.join(".forklaunch").join("manifest.toml");
    let text = std::fs::read_to_string(&manifest_path)?;
    let after = in_place::set_manifest_resource(&text, project_name, "database", None)?;
    stage(&mut edit, manifest_path, &text, after);

    let mut kept = Vec::new();
    let mut manual_compose = None;
    let compose_path = app_root.join("docker-compose.yaml");
    if let Some(text) = edit.read(&compose_path)? {
        let mut compose: DockerCompose = serde_yml::from_str(&text)?;
        let project = manifest
            .projects
            .iter()
            .find(|p| p.name == project_name)
            .expect("checked by the caller");
        let keys = super::local::typescript_compose_keys(
            &compose,
            &manifest.projects,
            project_name,
            &project.r#type,
        );
        let mut remaining = manifest.projects.clone();
        for p in remaining.iter_mut().filter(|p| p.name == project_name) {
            if let Some(resources) = p.resources.as_mut() {
                resources.database = None;
            }
        }
        kept = strip_compose(&mut compose, &keys, project_name, remaining, database)?;
        match compose_edit::rewrite(&text, &compose)? {
            ComposeRewrite::Unchanged => {}
            ComposeRewrite::Edited(updated) => edit.write(compose_path, updated),
            ComposeRewrite::Manual { reason, snippet } => {
                manual_compose = Some(super::local::manual_compose_note(&reason, &snippet));
            }
        }
    }
    Ok(Plan::Ready {
        edit: Box::new(edit),
        kept,
        manual_compose,
    })
}

#[cfg(test)]
#[path = "database_tests.rs"]
mod tests;
