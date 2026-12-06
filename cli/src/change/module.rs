//! `forklaunch change module`: swaps the module behind an existing service for
//! another one that serves the same API. Today the only pair is TypeScript
//! `iam-better-auth` -> `iam-base` (FIPS-compatible auth that speaks Better
//! Auth's wire protocol, plan/IAM-BASE-FIPS-AUTH.md). Rust iam services are
//! already iam-base and get the new auth through `forklaunch sync`.
//!
//! The service keeps its name, port, routes, env and database. The swap
//! writes iam-base's sources, removes the Better Auth-only ones, adds the
//! switch migration and the `import:better-auth` script, and records the new
//! variant. At deploy the migration adds iam-base's tables next to Better
//! Auth's (nothing is dropped) and the service imports Better Auth's rows when
//! it starts (blueprint/iam-base/domain/auth/betterAuthSync.ts).

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::Command as ProcessCommand,
};

use anyhow::{Context, Result, bail};
use clap::{Arg, ArgAction, ArgMatches, Command};
use termcolor::{ColorChoice, StandardStream, WriteColor};

use crate::{
    CliCommand,
    constants::{ERROR_FAILED_TO_PARSE_MANIFEST, ERROR_FAILED_TO_READ_MANIFEST, Module, Runtime},
    core::{
        base_path::{RequiredLocation, find_app_root_path},
        command::command,
        format::format_code,
        manifest::{
            InitializableManifestConfig, InitializableManifestConfigMetadata, ManifestData,
            ProjectInitializationMetadata, service::ServiceManifestData,
        },
        rendered_template::TEMPLATES_DIR,
        template::{PathIO, generate_with_template},
    },
    init::service::generate_service_package_json,
};

pub(crate) const SWITCH_MIGRATION_CLASS: &str = "MigrationBetterAuthToIamBase";
const MIGRATION_TEMPLATE: &str = "iam-base-switch/MigrationBetterAuthToIamBase.ts";
const SNAPSHOT_TEMPLATE: &str = "iam-base-switch/snapshot.json";
/// Dependencies only iam-better-auth uses; iam-base runs without them.
pub(crate) const BETTER_AUTH_ONLY_DEPENDENCIES: &[&str] = &[
    "better-auth",
    "@forklaunch/better-auth-mikro-orm-fork",
    "@opentelemetry/api",
];
/// Files the switch never touches: the service's own env and ignore files.
const KEEP_FILES: &[&str] = &[".env.local", ".env.test", ".env.e2e", ".gitignore"];

#[derive(Debug)]
pub(crate) struct ModuleCommand;

impl ModuleCommand {
    pub(crate) fn new() -> Self {
        Self
    }
}

impl CliCommand for ModuleCommand {
    fn command(&self) -> Command {
        command(
            "module",
            "Switch a service to another module that serves the same API (iam-better-auth -> iam-base)",
        )
        .alias("mod")
        .arg(
            Arg::new("name")
                .help("The service to switch")
                .default_value("iam"),
        )
        .arg(
            Arg::new("to")
                .long("to")
                .required(true)
                .value_parser(["iam-base"])
                .help("The module to switch to"),
        )
        .arg(
            Arg::new("base_path")
                .short('p')
                .long("path")
                .help("The application path"),
        )
        .arg(
            Arg::new("dryrun")
                .short('n')
                .long("dryrun")
                .alias("dry-run")
                .help("Show the diff and the deploy plan without writing anything")
                .action(ArgAction::SetTrue),
        )
        .arg(
            Arg::new("force")
                .long("force")
                .help("Switch even when the service directory has uncommitted changes")
                .action(ArgAction::SetTrue),
        )
    }

    fn handler(&self, matches: &ArgMatches) -> Result<()> {
        let mut stdout = StandardStream::stdout(ColorChoice::Auto);
        let (app_root_path, _) = find_app_root_path(matches, RequiredLocation::Application)?;
        let name = matches.get_one::<String>("name").unwrap().clone();
        let to = matches.get_one::<String>("to").unwrap().clone();
        let plan = plan_switch(&app_root_path, &name, &to)?;
        let dryrun = matches.get_flag("dryrun");

        if !dryrun && !matches.get_flag("force") {
            if let Some(dirty) = uncommitted_changes(&plan.service_dir) {
                bail!(
                    "{} has uncommitted changes:\n{}\nCommit or stash them first (the switch replaces module files, and git is how you review and undo it), or pass --force.",
                    plan.service_dir.display(),
                    dirty
                );
            }
        }

        if dryrun {
            print_dry_run(&plan, &mut stdout)?;
        } else {
            apply_switch(&plan)?;
            for line in plan.summary() {
                writeln!(stdout, "{line}")?;
            }
            format_code(&plan.base_path, &plan.runtime);
        }
        writeln!(stdout)?;
        stdout.set_color(termcolor::ColorSpec::new().set_bold(true))?;
        writeln!(stdout, "What happens at deploy")?;
        stdout.reset()?;
        writeln!(stdout, "{}", deploy_explanation(&plan))?;
        Ok(())
    }
}

/// Everything the switch writes, removes and edits, computed up front so a
/// dry run and the real run show and do the same thing.
#[derive(Debug)]
pub(crate) struct SwitchPlan {
    pub(crate) service_name: String,
    pub(crate) base_path: PathBuf,
    pub(crate) service_dir: PathBuf,
    pub(crate) app_root_path: PathBuf,
    pub(crate) runtime: Runtime,
    /// Absolute path -> new content.
    pub(crate) writes: BTreeMap<PathBuf, String>,
    /// Better Auth-only files, removed.
    pub(crate) removals: BTreeSet<PathBuf>,
    pub(crate) migration_name: String,
    /// Things the user has to do by hand.
    pub(crate) notes: Vec<String>,
    pub(crate) has_encryption_key: bool,
    pub(crate) has_better_auth_secret: bool,
}

impl SwitchPlan {
    fn summary(&self) -> Vec<String> {
        let rel = |p: &Path| {
            p.strip_prefix(&self.app_root_path)
                .unwrap_or(p)
                .display()
                .to_string()
        };
        let mut lines = vec![format!(
            "Switched {} from iam-better-auth to iam-base: {} file(s) written, {} Better Auth-only file(s) removed.",
            self.service_name,
            self.writes.len(),
            self.removals.len()
        )];
        lines.push(format!(
            "  migration: {}",
            rel(&self
                .service_dir
                .join("migrations-postgresql")
                .join(format!("{}.ts", self.migration_name)))
        ));
        for note in &self.notes {
            lines.push(format!("  note: {note}"));
        }
        lines.push(format!("  next: review with `git diff`, run `pnpm install` in {}, then release and deploy as usual (`forklaunch release create`, `forklaunch deploy create`).", self.base_path.display()));
        lines
    }
}

fn read(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok()
}

fn template_file(path: &str) -> Result<String> {
    TEMPLATES_DIR
        .get_file(path)
        .and_then(|file| file.contents_utf8())
        .map(str::to_string)
        .with_context(|| format!("Missing embedded template {path}"))
}

/// Renders a module's template set and returns service-relative path ->
/// content, without touching the disk.
fn render_module(
    service_data: &ServiceManifestData,
    module: Module,
) -> Result<BTreeMap<PathBuf, String>> {
    // A prefix that does not exist makes every file "new", so the renderer
    // returns all of them; dryrun keeps it from creating directories.
    let prefix = "/__forklaunch_change_module__".to_string();
    let rendered = generate_with_template(
        Some(&prefix),
        &PathIO {
            input_path: Path::new("project")
                .join(module.metadata().exclusive_files.unwrap().first().unwrap())
                .to_string_lossy()
                .to_string(),
            output_path: "service".to_string(),
            module_id: Some(module),
        },
        &ManifestData::Service(service_data),
        &vec![],
        &vec![],
        &vec![],
        true,
    )?;
    let root = Path::new(&prefix).join("service");
    Ok(rendered
        .into_iter()
        .filter_map(|t| {
            t.path
                .strip_prefix(&root)
                .ok()
                .map(|p| (p.to_path_buf(), t.content))
        })
        .collect())
}

/// UTC `YYYYMMDDHHMMSS`, as MikroORM names migrations.
fn migration_timestamp() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0) as i64;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // Civil-from-days (Howard Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let mut y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    if m <= 2 {
        y += 1;
    }
    format!(
        "{y:04}{m:02}{d:02}{:02}{:02}{:02}",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

/// A migration name that sorts after every existing one in `dir`.
pub(crate) fn next_migration_name(dir: &Path, timestamp: &str) -> String {
    let latest = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter_map(|f| {
            f.strip_prefix("Migration").map(|rest| {
                rest.chars()
                    .take_while(char::is_ascii_digit)
                    .collect::<String>()
            })
        })
        .filter(|digits| digits.len() == 14)
        .max();
    let stamp = match latest {
        Some(latest) if latest.as_str() >= timestamp => {
            (latest.parse::<u64>().unwrap_or(0) + 1).to_string()
        }
        _ => timestamp.to_string(),
    };
    format!("Migration{stamp}IamBase")
}

/// Rewrites the service package.json: Better Auth-only dependencies out,
/// iam-base's in (existing versions and anything the app added are kept),
/// the `import:better-auth` script added.
/// Better Auth's tables (and the import's own), which iam-base's entities do
/// not declare and `migrate:create` would otherwise drop.
#[cfg(test)]
pub(crate) const BETTER_AUTH_TABLES: &[&str] = &[
    "account",
    "session",
    "member",
    "invitation",
    "team",
    "team_member",
    "organization_role",
    "jwks",
    "verification",
    "better_auth_import",
    "better_auth_import_session",
];

pub(crate) const SCHEMA_GENERATOR_BLOCK: &str =
    "  // Switched from iam-better-auth (`forklaunch change module`): Better Auth's
  // tables stay for rollback, so schema diffs leave them (and the import's
  // bookkeeping tables) alone.
  schemaGenerator: {
    skipTables: [
      'account',
      'session',
      'member',
      'invitation',
      'team',
      'team_member',
      'organization_role',
      'jwks',
      'verification',
      'better_auth_import',
      'better_auth_import_session'
    ]
  },
";

/// Adds SCHEMA_GENERATOR_BLOCK after `extensions: [Migrator],`. Unchanged when
/// already there; None when the anchor is missing.
pub(crate) fn keep_better_auth_tables_in_config(config: &str) -> Option<String> {
    if config.contains("skipTables") {
        return Some(config.to_string());
    }
    let anchor = "extensions: [Migrator],";
    let at = config.find(anchor)? + anchor.len();
    let line_end = config[at..]
        .find('\n')
        .map(|i| at + i + 1)
        .unwrap_or(config.len());
    Some(format!(
        "{}{}{}",
        &config[..line_end],
        SCHEMA_GENERATOR_BLOCK,
        &config[line_end..]
    ))
}

pub(crate) fn switch_package_json(existing: &str, generated: &str) -> Result<String> {
    let mut current: serde_json::Value =
        serde_json::from_str(existing).context("Failed to parse the service package.json")?;
    let target: serde_json::Value =
        serde_json::from_str(generated).context("Failed to parse the generated package.json")?;
    for section in ["dependencies", "devDependencies"] {
        let wanted = target
            .get(section)
            .and_then(|v| v.as_object())
            .cloned()
            .unwrap_or_default();
        let deps = current
            .as_object_mut()
            .context("package.json is not an object")?
            .entry(section)
            .or_insert_with(|| serde_json::json!({}))
            .as_object_mut()
            .context("package.json dependencies are not an object")?;
        for dep in BETTER_AUTH_ONLY_DEPENDENCIES {
            if !wanted.contains_key(*dep) {
                deps.remove(*dep);
            }
        }
        for (dep, version) in wanted {
            deps.entry(dep).or_insert(version);
        }
    }
    if let Some(script) = target.pointer("/scripts/import:better-auth").cloned() {
        current
            .as_object_mut()
            .unwrap()
            .entry("scripts")
            .or_insert_with(|| serde_json::json!({}))
            .as_object_mut()
            .context("package.json scripts are not an object")?
            .insert("import:better-auth".to_string(), script);
    }
    Ok(format!("{}\n", serde_json::to_string_pretty(&current)?))
}

/// Sets the service's manifest variant, keeping the file's layout.
pub(crate) fn switch_manifest_variant(
    manifest: &str,
    service: &str,
    variant: &str,
) -> Result<String> {
    let mut doc: toml_edit::DocumentMut =
        manifest.parse().context(ERROR_FAILED_TO_PARSE_MANIFEST)?;
    let projects = doc
        .get_mut("projects")
        .and_then(|p| p.as_array_of_tables_mut())
        .context("The manifest has no [[projects]]")?;
    let project = projects
        .iter_mut()
        .find(|p| p.get("name").and_then(|n| n.as_str()) == Some(service))
        .with_context(|| format!("No project named {service} in the manifest"))?;
    project["variant"] = toml_edit::value(variant);
    Ok(doc.to_string())
}

fn env_has(service_dir: &Path, compose: Option<&str>, key: &str) -> bool {
    let in_env_file = [".env.local", ".env.prod"].iter().any(|f| {
        read(&service_dir.join(f)).is_some_and(|c| {
            c.lines().any(|l| {
                l.trim_start()
                    .strip_prefix(key)
                    .and_then(|r| r.strip_prefix('='))
                    .is_some_and(|v| !v.trim().trim_matches('"').is_empty())
            })
        })
    });
    in_env_file || compose.is_some_and(|c| c.contains(&format!("{key}:")))
}

pub(crate) fn plan_switch(app_root_path: &Path, name: &str, to: &str) -> Result<SwitchPlan> {
    let manifest_path = app_root_path.join(".forklaunch").join("manifest.toml");
    let manifest =
        fs::read_to_string(&manifest_path).with_context(|| ERROR_FAILED_TO_READ_MANIFEST)?;
    let manifest_data: ServiceManifestData =
        toml::from_str(&manifest).with_context(|| ERROR_FAILED_TO_PARSE_MANIFEST)?;
    let project = manifest_data
        .projects
        .iter()
        .find(|p| p.name == name)
        .with_context(|| format!("No service named {name} in this application"))?;
    if project
        .metadata
        .as_ref()
        .and_then(|m| m.language.as_deref())
        == Some("rust")
    {
        bail!(
            "{name} is a Rust service. Rust iam services already run iam-base; `forklaunch sync` upgrades them to the Better Auth-compatible auth."
        );
    }
    match (project.variant.as_deref(), to) {
        (Some("iam-better-auth"), "iam-base") => {}
        (Some("iam-base"), "iam-base") => bail!("{name} already runs iam-base."),
        (variant, to) => bail!(
            "Switching {name} ({}) to {to} is not supported. Supported: iam-better-auth -> iam-base.",
            variant.unwrap_or("no module")
        ),
    }
    let database = project
        .resources
        .as_ref()
        .and_then(|r| r.database.clone())
        .unwrap_or_default();
    if database != "postgresql" {
        bail!("The iam-base switch needs PostgreSQL; {name} uses {database}.");
    }

    let base_path = app_root_path.join(&manifest_data.modules_path);
    let service_dir = base_path.join(name);
    if !service_dir.join("package.json").exists() {
        bail!("{} has no package.json", service_dir.display());
    }

    let mut service_data = manifest_data.initialize(InitializableManifestConfigMetadata::Project(
        ProjectInitializationMetadata {
            project_name: name.to_string(),
            database: None,
            infrastructure: None,
            description: None,
            worker_type: None,
        },
    ));
    service_data.is_better_auth = false;
    let runtime: Runtime = service_data.runtime.parse()?;

    let new_files = render_module(&service_data, Module::BaseIam)?;
    let mut better_auth_data = service_data.clone();
    better_auth_data.is_better_auth = true;
    let old_files = render_module(&better_auth_data, Module::BetterAuthIam)?;

    let mut writes = BTreeMap::new();
    for (rel, content) in &new_files {
        if rel
            .file_name()
            .and_then(|f| f.to_str())
            .is_some_and(|f| KEEP_FILES.contains(&f))
        {
            continue;
        }
        // Files both modules render identically (tsconfig.json, test
        // helpers, ...) are not module code: the app's copy, with its
        // formatting and later CLI edits, stays.
        if old_files.get(rel) == Some(content) || rel == Path::new("mikro-orm.config.ts") {
            continue;
        }
        let path = service_dir.join(rel);
        if read(&path).as_deref() != Some(content.as_str()) {
            writes.insert(path, content.clone());
        }
    }
    // MikroORM cannot be told to keep one column (skipColumns does not stop a
    // drop, and crashes on Organization's `users` collection in 7.2).
    let mut notes = vec![
        "If a later `pnpm migrate:create` adds `alter table \"organization\" drop column \"logo\"`, delete that line for as long as you may roll back: Better Auth reads `logo` (iam-base copied it to `logo_url`).".to_string(),
    ];
    let mut removals = BTreeSet::new();
    for rel in old_files.keys() {
        if new_files.contains_key(rel) {
            continue;
        }
        let path = service_dir.join(rel);
        if path.is_file() {
            removals.insert(path);
        }
    }

    // The switch migration, after every migration already in the folder.
    let migrations_dir = service_dir.join("migrations-postgresql");
    let migration_name = next_migration_name(&migrations_dir, &migration_timestamp());
    let already = fs::read_dir(&migrations_dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .any(|f| f.starts_with("Migration") && f.ends_with("IamBase.ts"));
    if !already {
        writes.insert(
            migrations_dir.join(format!("{migration_name}.ts")),
            template_file(MIGRATION_TEMPLATE)?.replace(SWITCH_MIGRATION_CLASS, &migration_name),
        );
    }
    // The schema snapshot `migrate:create` diffs against: iam-base's entities
    // from now on. Better Auth's snapshot would make the next migration drop
    // Better Auth's tables, which rollback needs.
    let snapshot = template_file(SNAPSHOT_TEMPLATE)?;
    for entry in fs::read_dir(&migrations_dir)
        .into_iter()
        .flatten()
        .flatten()
    {
        let file = entry.file_name().to_string_lossy().to_string();
        if file.starts_with(".snapshot-") && file.ends_with(".json") {
            writes.insert(entry.path(), snapshot.clone());
        }
    }

    // mikro-orm.config.ts: Better Auth's tables stay (rollback needs them),
    // so `migrate:create` must not plan to drop them.
    let config_path = service_dir.join("mikro-orm.config.ts");
    if let Some(config) = read(&config_path) {
        match keep_better_auth_tables_in_config(&config) {
            Some(updated) if updated != config => {
                writes.insert(config_path, updated);
            }
            Some(_) => {}
            None => notes.push(format!(
                "Could not find `extensions: [Migrator],` in {}. Add this to its defineConfig so `migrate:create` never drops Better Auth's tables:\n{}",
                config_path.display(),
                SCHEMA_GENERATOR_BLOCK
            )),
        }
    }

    // package.json
    let package_json_path = service_dir.join("package.json");
    let generated =
        generate_service_package_json(&service_data, &service_dir, None, None, None, None, None)?;
    let package_json =
        switch_package_json(&fs::read_to_string(&package_json_path)?, &generated.content)?;
    if read(&package_json_path).as_deref() != Some(package_json.as_str()) {
        writes.insert(package_json_path, package_json);
    }

    writes.insert(
        manifest_path.clone(),
        switch_manifest_variant(&manifest, name, Module::BaseIam.to_string().as_str())?,
    );

    let compose = manifest_data
        .docker_compose_path
        .as_ref()
        .map(|p| app_root_path.join(p))
        .unwrap_or_else(|| app_root_path.join("docker-compose.yaml"));
    let compose = read(&compose);
    Ok(SwitchPlan {
        service_name: name.to_string(),
        base_path,
        service_dir: service_dir.clone(),
        app_root_path: app_root_path.to_path_buf(),
        runtime,
        writes,
        removals,
        migration_name,
        notes,
        has_encryption_key: env_has(&service_dir, compose.as_deref(), "ENCRYPTION_KEY"),
        has_better_auth_secret: env_has(&service_dir, compose.as_deref(), "BETTER_AUTH_SECRET"),
    })
}

pub(crate) fn apply_switch(plan: &SwitchPlan) -> Result<()> {
    for path in &plan.removals {
        fs::remove_file(path).with_context(|| format!("Failed to remove {}", path.display()))?;
        // Drop directories the removal emptied, up to the service directory.
        let mut dir = path.parent();
        while let Some(d) = dir {
            if d == plan.service_dir || fs::remove_dir(d).is_err() {
                break;
            }
            dir = d.parent();
        }
    }
    for (path, content) in &plan.writes {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, content).with_context(|| format!("Failed to write {}", path.display()))?;
    }
    Ok(())
}

/// `None` when the directory is clean or not in a git repository.
fn uncommitted_changes(dir: &Path) -> Option<String> {
    let output = ProcessCommand::new("git")
        .args(["status", "--porcelain", "--", "."])
        .current_dir(dir)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!text.is_empty()).then_some(text)
}

fn unified_diff(path: &Path, old: Option<&str>, new: Option<&str>) -> String {
    let label = path.display().to_string();
    let a = if old.is_none() {
        "/dev/null".to_string()
    } else {
        format!("a/{label}")
    };
    let b = if new.is_none() {
        "/dev/null".to_string()
    } else {
        format!("b/{label}")
    };
    let dir = std::env::temp_dir().join(format!("forklaunch-change-module-{}", std::process::id()));
    let _ = fs::create_dir_all(&dir);
    let (old_file, new_file) = (dir.join("a"), dir.join("b"));
    let _ = fs::write(&old_file, old.unwrap_or(""));
    let _ = fs::write(&new_file, new.unwrap_or(""));
    let output = ProcessCommand::new("git")
        .args(["diff", "--no-index", "--no-color", "--"])
        .arg(&old_file)
        .arg(&new_file)
        .output();
    let _ = fs::remove_dir_all(&dir);
    let hunks = match output {
        Ok(output) => String::from_utf8_lossy(&output.stdout)
            .lines()
            .skip_while(|l| !l.starts_with("@@"))
            .map(|l| format!("{l}\n"))
            .collect::<String>(),
        Err(_) => "(diff unavailable: git not found)\n".to_string(),
    };
    format!("--- {a}\n+++ {b}\n{hunks}")
}

fn print_dry_run(plan: &SwitchPlan, stdout: &mut StandardStream) -> Result<()> {
    let rel = |p: &Path| {
        p.strip_prefix(&plan.app_root_path)
            .unwrap_or(p)
            .to_path_buf()
    };
    writeln!(
        stdout,
        "Dry run: switching {} from iam-better-auth to iam-base. Nothing is written.\n",
        plan.service_name
    )?;
    for path in &plan.removals {
        write!(
            stdout,
            "{}",
            unified_diff(&rel(path), read(path).as_deref(), None)
        )?;
    }
    for (path, content) in &plan.writes {
        let old = read(path);
        // Snapshots are generated JSON; their diff is noise.
        if path
            .file_name()
            .and_then(|f| f.to_str())
            .is_some_and(|f| f.starts_with(".snapshot-"))
        {
            writeln!(
                stdout,
                "--- a/{0}\n+++ b/{0}\n(schema snapshot replaced with iam-base's)",
                rel(path).display()
            )?;
            continue;
        }
        write!(
            stdout,
            "{}",
            unified_diff(&rel(path), old.as_deref(), Some(content))
        )?;
    }
    writeln!(
        stdout,
        "\n{} file(s) would be written, {} removed.",
        plan.writes.len(),
        plan.removals.len()
    )?;
    Ok(())
}

pub(crate) fn deploy_explanation(plan: &SwitchPlan) -> String {
    let mut text = format!(
        "1. The migration step runs {migration}. It adds iam-base's tables next to Better Auth's and gives the shared `user` and `organization` tables a few nullable columns. It drops, renames and narrows nothing, so tasks of the previous release keep working during the rollout.
2. Each new {service} task, before it serves traffic, copies Better Auth's users' credentials, Google links, unexpired sessions, members, invitations, teams, custom roles and public signing keys into iam-base's tables. It records progress in `better_auth_import`. If the copy fails (for example an ENCRYPTION_KEY that does not open Better Auth's credentials), the task does not start and the deploy rolls back.
3. While the previous release is still draining, each new task re-checks Better Auth's tables once a minute and copies rows created since (new sign-ups, sessions, members), and removes sessions that were signed out there. It stops once Better Auth's tables have been quiet for 15 minutes.
4. Users notice nothing, with three one-time exceptions: a Google sign-in that was in flight at the switch fails once (\"state_mismatch\"; they click again), an API caller holding a JWT minted before the switch may get 401 until it fetches a fresh one (at most 15 minutes), and a password-reset link mailed before the switch no longer works (they ask for a new one). Session cookies, passwords, organizations, members, roles and pending invitations carry over. Each password is rehashed to PBKDF2 at its owner's next sign-in.
5. Better Auth's tables are never deleted. To roll back, redeploy the previous release (`forklaunch deploy create --release <previous>` or `forklaunch deploy rollback`). What is lost then: sessions started after the switch (those users sign in again), password changes and resets made after the switch (the previous password works again), accounts created after the switch (they exist but cannot sign in with a password), and organization, member, invitation, team and role changes made after the switch.",
        migration = plan.migration_name,
        service = plan.service_name,
    );
    if !plan.has_better_auth_secret {
        text.push_str("\n\nWarning: BETTER_AUTH_SECRET was not found in this service's env files or docker-compose. Keep the deployed value unchanged; a different secret signs everyone out.");
    } else {
        text.push_str("\n\nKeep BETTER_AUTH_SECRET unchanged in every environment: it signs the session cookies that carry over.");
    }
    if plan.has_encryption_key {
        text.push_str(" The service keeps its ENCRYPTION_KEY, which opens Better Auth's stored credentials, so BETTER_AUTH_ENCRYPTION_KEY is not needed. Set it only if Better Auth's rows were written under a different key.");
    } else {
        text.push_str(" Set BETTER_AUTH_ENCRYPTION_KEY to the key Better Auth's credentials were encrypted with if it differs from ENCRYPTION_KEY.");
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_json_drops_better_auth_and_adds_iam_base_dependencies() {
        let existing = r#"{"name":"@app/iam","version":"0.3.0","scripts":{"start":"node x"},"dependencies":{"better-auth":"^1.7.29","@forklaunch/better-auth-mikro-orm-fork":"~0.5.12","@opentelemetry/api":"^1.10.0","jose":"^6.0.0","left-pad":"1.0.0"}}"#;
        let generated = r#"{"name":"@app/iam","version":"0.1.0","scripts":{"import:better-auth":"tsx scripts/import-better-auth.ts"},"dependencies":{"jose":"^6.2.19","uuid":"^14.0.3"},"devDependencies":{"tsx":"^4"}}"#;
        let out: serde_json::Value =
            serde_json::from_str(&switch_package_json(existing, generated).unwrap()).unwrap();
        let deps = out["dependencies"].as_object().unwrap();
        assert!(!deps.contains_key("better-auth"));
        assert!(!deps.contains_key("@forklaunch/better-auth-mikro-orm-fork"));
        assert!(!deps.contains_key("@opentelemetry/api"));
        assert_eq!(deps["jose"], "^6.0.0", "existing versions are kept");
        assert_eq!(deps["left-pad"], "1.0.0", "app-added dependencies are kept");
        assert_eq!(deps["uuid"], "^14.0.3");
        assert_eq!(out["version"], "0.3.0");
        assert_eq!(out["scripts"]["start"], "node x");
        assert_eq!(
            out["scripts"]["import:better-auth"],
            "tsx scripts/import-better-auth.ts"
        );
        assert_eq!(out["devDependencies"]["tsx"], "^4");
    }

    #[test]
    fn config_keeps_better_auth_tables_out_of_schema_diffs() {
        let config = "const c = defineConfig({\n  debug: false,\n  extensions: [Migrator],\n  migrations: {}\n});\n";
        let out = keep_better_auth_tables_in_config(config).unwrap();
        assert!(out.contains("extensions: [Migrator],\n  // Switched from iam-better-auth"));
        for table in BETTER_AUTH_TABLES {
            assert!(out.contains(&format!("'{table}'")), "{table}");
        }
        assert_eq!(
            keep_better_auth_tables_in_config(&out).unwrap(),
            out,
            "idempotent"
        );
        assert!(keep_better_auth_tables_in_config("defineConfig({})").is_none());
    }

    #[test]
    fn manifest_variant_changes_only_that_project() {
        let manifest = "app_name = \"a\"\n\n[[projects]]\ntype = \"Service\"\nname = \"iam\"\nvariant = \"iam-better-auth\" # keep\n\n[[projects]]\ntype = \"Service\"\nname = \"billing\"\nvariant = \"billing-base\"\n";
        let out = switch_manifest_variant(manifest, "iam", "iam-base").unwrap();
        assert!(out.contains("variant = \"iam-base\""));
        assert!(out.contains("variant = \"billing-base\""));
        assert!(out.starts_with("app_name = \"a\"\n"));
    }

    #[test]
    fn migration_name_sorts_after_existing_migrations() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("Migration20991231235959.ts"), "").unwrap();
        assert_eq!(
            next_migration_name(dir.path(), "20261204120000"),
            "Migration20991231235960IamBase"
        );
        let empty = tempfile::tempdir().unwrap();
        assert_eq!(
            next_migration_name(empty.path(), "20261204120000"),
            "Migration20261204120000IamBase"
        );
    }

    #[test]
    fn migration_timestamp_is_fourteen_digits() {
        let stamp = migration_timestamp();
        assert_eq!(stamp.len(), 14);
        assert!(stamp.starts_with("20"));
    }

    #[test]
    fn embedded_switch_files_exist() {
        let migration = template_file(MIGRATION_TEMPLATE).unwrap();
        assert!(migration.contains(&format!("class {SWITCH_MIGRATION_CLASS} extends Migration")));
        assert!(
            !migration.contains("drop table"),
            "the switch never drops Better Auth tables"
        );
        let snapshot: serde_json::Value =
            serde_json::from_str(&template_file(SNAPSHOT_TEMPLATE).unwrap()).unwrap();
        let tables: Vec<&str> = snapshot["tables"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        for better_auth_name in [
            "session",
            "member",
            "invitation",
            "team",
            "team_member",
            "organization_role",
        ] {
            assert!(
                !tables.contains(&better_auth_name),
                "{better_auth_name} collides with Better Auth"
            );
            assert!(tables.contains(&format!("auth_{better_auth_name}").as_str()));
        }
    }

    #[test]
    fn iam_base_template_ships_the_importer() {
        assert!(
            TEMPLATES_DIR
                .get_file("project/iam-base/scripts/import-better-auth.ts")
                .is_some()
        );
    }
}
