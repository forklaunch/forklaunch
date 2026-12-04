use std::{collections::BTreeMap, fs, path::Path};

use super::*;
use crate::{
    CliCommand,
    infra::local::{AddCommand, RemoveCommand},
};

fn fixture() -> tempfile::TempDir {
    fn copy(from: &Path, to: &Path) {
        fs::create_dir_all(to).unwrap();
        for entry in fs::read_dir(from).unwrap().flatten() {
            let target = to.join(entry.file_name());
            if entry.path().is_dir() {
                copy(&entry.path(), &target);
            } else {
                fs::copy(entry.path(), target).unwrap();
            }
        }
    }
    let root = tempfile::tempdir().unwrap();
    copy(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ts_database_app"),
        root.path(),
    );
    root
}

fn snapshot(root: &Path) -> BTreeMap<String, String> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
        for entry in fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                let key = path.strip_prefix(root).unwrap().display().to_string();
                out.insert(key, fs::read_to_string(&path).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

fn try_remove(root: &Path, project: &str, extra: &[&str]) -> Result<()> {
    let mut argv = vec![
        "remove",
        project,
        "database",
        "--path",
        root.to_str().unwrap(),
    ];
    argv.extend(extra);
    let matches = RemoveCommand
        .command()
        .version("test")
        .try_get_matches_from(argv)?;
    RemoveCommand.handler(&matches)
}

const NOTES: &str = "src/modules/notes";

#[test]
fn removing_the_database_takes_out_its_wiring_and_nothing_else() {
    let root = fixture();
    let root = root.path();
    let before = snapshot(root);
    try_remove(root, "notes", &[]).unwrap();
    let after = snapshot(root);
    let file = |rel: &str| after.get(&format!("{NOTES}/{rel}")).cloned();

    // Files that only exist for the database are gone, with the migrations.
    for gone in [
        "mikro-orm.config.ts",
        "scripts/enforce-retention.ts",
        "persistence/seeder.ts",
        "api/controllers/compliance.controller.ts",
        "api/routes/compliance.routes.ts",
        "api/contracts/compliance.contract.ts",
        "migrations-postgresql/Migration20260101000000.ts",
    ] {
        assert!(file(gone).is_none(), "{gone} should be deleted");
    }

    // registrations.ts: no ORM left; the gateway client and the service stay.
    let registrations = file("registrations.ts").unwrap();
    assert!(
        orm_uses("registrations.ts", &registrations).is_empty(),
        "{registrations}"
    );
    for gone in [
        "RetentionService",
        "ComplianceDataService",
        "wrapEmWithTenantContext",
        "mikro-orm",
    ] {
        assert!(
            !registrations.contains(gone),
            "{gone} left in:\n{registrations}"
        );
    }
    for kept in [
        "ModelGatewayClient: {",
        "NotesService: {",
        "createConfigInjector,",
        "OtelCollector: {",
    ] {
        assert!(
            registrations.contains(kept),
            "{kept} lost from:\n{registrations}"
        );
    }

    // server.ts: the tenant filter, RLS and compliance router are gone.
    let server = file("server.ts").unwrap();
    for gone in [
        "tokens.Orm",
        "setupRls",
        "setupTenantFilter",
        "complianceRouter",
        "@forklaunch/core/persistence",
    ] {
        assert!(!server.contains(gone), "{gone} left in:\n{server}");
    }
    assert!(server.contains("app.use(notesRouter);"));

    // sdk.ts and the controllers index lose only the compliance endpoints.
    let sdk = file("sdk.ts").unwrap();
    assert!(
        !sdk.contains("compliance") && !sdk.contains("eraseUserData"),
        "{sdk}"
    );
    assert!(
        sdk.contains("import { notesGet, notesPost } from \"./api/controllers\";"),
        "{sdk}"
    );
    assert!(
        sdk.contains("notesPost: notesPost\n  }\n} satisfies NotesSdk;"),
        "{sdk}"
    );
    assert_eq!(
        file("api/controllers/index.ts").unwrap(),
        "export * from \"./notes.controller\";\n"
    );

    // The test harness no longer sets up a database.
    let test_utils = file("__test__/test-utils.ts").unwrap();
    assert!(
        orm_uses("test-utils.ts", &test_utils).is_empty(),
        "{test_utils}"
    );
    assert!(
        !test_utils.contains("migrationsPath") && !test_utils.contains("setupTestData ="),
        "{test_utils}"
    );
    assert!(
        !test_utils.contains("MIGRATIONS_PATH") && !test_utils.contains("DATABASE_TYPE"),
        "{test_utils}"
    );
    assert!(test_utils.contains("needsRedis"), "{test_utils}");

    // package.json: no MikroORM packages or migration scripts; dev and start
    // no longer migrate first.
    let package: serde_json::Value = serde_json::from_str(&file("package.json").unwrap()).unwrap();
    for section in ["dependencies", "devDependencies"] {
        assert!(
            package[section]
                .as_object()
                .unwrap()
                .keys()
                .all(|name| !name.starts_with("@mikro-orm/")),
            "{section}"
        );
    }
    for script in [
        "migrate:up",
        "migrate:init",
        "seed",
        "retention:enforce",
        "migrate:production",
        "start:production:retention",
    ] {
        assert!(package["scripts"].get(script).is_none(), "{script}");
    }
    assert_eq!(package["scripts"]["dev"], "pnpm tsx watch server.ts");
    assert!(
        !package["scripts"]["start"]
            .as_str()
            .unwrap()
            .contains("migrate")
    );
    assert_eq!(
        package["scripts"]["start:production:server"],
        "node --enable-source-maps production/server.mjs"
    );

    // .env.local keeps the rest.
    assert_eq!(
        file(".env.local").unwrap(),
        "NODE_ENV=development\nOTEL_SERVICE_NAME=demo-notes\n"
    );

    // The manifest: one line, the declaration.
    let manifest = &after[".forklaunch/manifest.toml"];
    assert_eq!(
        manifest.replacen(
            "[projects.resources]\ncapabilities",
            "[projects.resources]\ndatabase = \"postgresql\"\ncapabilities",
            1
        ),
        before[".forklaunch/manifest.toml"]
    );

    // Compose: notes loses its settings and migration process; Postgres
    // stays, because ledger still declares it.
    let compose: DockerCompose = serde_yml::from_str(&after["docker-compose.yaml"]).unwrap();
    assert!(!compose.services.contains_key("notes-migrate"));
    assert!(compose.services.contains_key("postgresql"));
    let notes = &compose.services["notes"];
    assert!(
        notes
            .environment
            .as_ref()
            .unwrap()
            .keys()
            .all(|k| !k.starts_with("DB_"))
    );
    assert!(notes.depends_on.is_none());
    assert_eq!(
        compose.services["ledger"].environment.as_ref().unwrap()["DB_HOST"],
        "postgresql"
    );

    // Code of the project itself is untouched.
    for kept in [
        "domain/services/notes.service.ts",
        "persistence/entities/index.ts",
    ] {
        let key = format!("{NOTES}/{kept}");
        assert_eq!(after.get(&key), before.get(&key), "{kept}");
    }
    for (path, text) in &before {
        if path.starts_with("src/modules/ledger") {
            assert_eq!(after.get(path), Some(text), "{path}");
        }
    }
}

#[test]
fn a_project_whose_code_uses_the_orm_is_refused_and_left_alone() {
    let root = fixture();
    let root = root.path();
    let before = snapshot(root);
    let error = try_remove(root, "ledger", &[]).unwrap_err().to_string();
    assert!(error.contains("nothing was changed"), "{error}");
    assert!(
        error.contains(
            "domain/services/ledger.service.ts:1  import { EntityManager } from '@mikro-orm/core';"
        ),
        "{error}"
    );
    assert!(
        error.contains("domain/services/ledger.service.ts:5"),
        "{error}"
    );
    // The generated Orm registration is the command's to remove; it is not
    // reported as a use.
    assert!(!error.contains("registrations.ts"), "{error}");
    assert_eq!(snapshot(root), before);
}

#[test]
fn dryrun_lists_the_changes_and_writes_nothing() {
    let root = fixture();
    let root = root.path();
    let before = snapshot(root);
    try_remove(root, "notes", &["--dryrun"]).unwrap();
    assert_eq!(snapshot(root), before);
}

#[test]
fn removing_the_last_user_takes_the_local_database_and_its_volume() {
    let root = fixture();
    let root = root.path();
    try_remove(root, "notes", &[]).unwrap();
    // ledger stops using the ORM; then it can go too.
    let ledger = root.join("src/modules/ledger");
    fs::write(
        ledger.join("domain/services/ledger.service.ts"),
        "export class BaseLedgerService {}\n",
    )
    .unwrap();
    try_remove(root, "ledger", &[]).unwrap();
    let compose: DockerCompose =
        serde_yml::from_str(&fs::read_to_string(root.join("docker-compose.yaml")).unwrap())
            .unwrap();
    assert!(!compose.services.contains_key("postgresql"));
    assert!(!compose.volumes.contains_key("demo-postgresql-data"));
    assert!(
        fs::read_to_string(ledger.join("registrations.ts"))
            .unwrap()
            .find("Orm")
            .is_none()
    );
}

#[test]
fn a_project_without_a_database_says_so() {
    let root = fixture();
    let root = root.path();
    try_remove(root, "notes", &[]).unwrap();
    let error = try_remove(root, "notes", &[]).unwrap_err().to_string();
    assert_eq!(error, "'notes' does not declare a database");
}

#[test]
fn comments_are_not_orm_uses_but_code_and_strings_are() {
    let text = "// the Orm used to live here\n/* EntityManager\n   Orm */\nconst url = 'http://x//Orm';\nconst em: EntityManager = x; // fine\n";
    let uses = orm_uses("a.ts", text);
    assert_eq!(uses.len(), 2, "{uses:?}");
    assert_eq!(uses[0].line, 4);
    assert_eq!(uses[1].line, 5);
}

#[test]
fn the_warning_names_the_data_loss() {
    let warning = data_warning("notes", "postgresql");
    assert!(warning.contains("deletes 'notes''s postgresql database"));
    assert!(warning.contains("Export what you need first"));
}

fn try_add(root: &Path, project: &str, extra: &[&str]) -> Result<()> {
    let mut argv = vec!["add", project, "database", "--path", root.to_str().unwrap()];
    argv.extend(extra);
    let matches = AddCommand
        .command()
        .version("test")
        .try_get_matches_from(argv)?;
    AddCommand.handler(&matches)
}

#[test]
fn adding_a_database_needs_its_type() {
    let root = fixture();
    let root = root.path();
    try_remove(root, "notes", &[]).unwrap();
    let error = try_add(root, "notes", &[]).unwrap_err().to_string();
    assert!(error.contains("--database <"), "{error}");
    assert!(error.contains("separately billed"), "{error}");
}

#[test]
fn adding_a_database_to_one_that_has_one_is_refused() {
    let root = fixture();
    let error = try_add(root.path(), "notes", &["--database", "postgresql"])
        .unwrap_err()
        .to_string();
    assert_eq!(error, "'notes' already has a database (postgresql)");
}

#[test]
fn adding_a_database_back_restores_its_wiring() {
    let root = fixture();
    let root = root.path();
    try_remove(root, "notes", &[]).unwrap();
    let before_add = snapshot(root);
    try_add(root, "notes", &["--database", "postgresql", "--dryrun"]).unwrap();
    assert_eq!(snapshot(root), before_add, "--dryrun wrote files");

    try_add(root, "notes", &["--database", "postgresql"]).unwrap();
    let after = snapshot(root);
    let file = |rel: &str| after.get(&format!("{NOTES}/{rel}")).cloned();

    for made in [
        "mikro-orm.config.ts",
        "scripts/enforce-retention.ts",
        "persistence/seeder.ts",
        "persistence/entities/notesRecord.entity.ts",
    ] {
        assert!(file(made).is_some(), "{made} not written");
    }
    let registrations = file("registrations.ts").unwrap();
    for wanted in [
        "Orm: {",
        "EntityMgr: {",
        "RetentionService: {",
        "ComplianceDataService: {",
        "from \"@mikro-orm/postgresql\"",
        "mikroOrmOptionsConfig",
        "ModelGatewayClient: {",
    ] {
        assert!(
            registrations.contains(wanted),
            "{wanted} missing:\n{registrations}"
        );
    }
    let server = file("server.ts").unwrap();
    assert!(server.contains("setupTenantFilter(orm"), "{server}");
    assert!(server.contains("setupRls"), "{server}");

    let package: serde_json::Value = serde_json::from_str(&file("package.json").unwrap()).unwrap();
    for dep in [
        "@mikro-orm/core",
        "@mikro-orm/postgresql",
        "@mikro-orm/migrations",
    ] {
        assert!(package["dependencies"].get(dep).is_some(), "{dep}");
    }
    assert!(package["scripts"].get("migrate:up").is_some());
    assert_eq!(
        package["mikro-orm"]["manifest_paths"][0],
        "./mikro-orm.config.ts"
    );
    assert!(
        package["scripts"]["dev"]
            .as_str()
            .unwrap()
            .contains("migrate"),
        "{}",
        package["scripts"]["dev"]
    );

    let env = file(".env.local").unwrap();
    assert!(env.contains("DB_NAME=demo-notes-dev"), "{env}");
    assert!(env.contains("DB_HOST=localhost"), "{env}");

    assert!(
        after[".forklaunch/manifest.toml"].contains("database = \"postgresql\""),
        "{}",
        after[".forklaunch/manifest.toml"]
    );
    let compose: DockerCompose = serde_yml::from_str(&after["docker-compose.yaml"]).unwrap();
    let notes = &compose.services["notes"];
    assert_eq!(notes.environment.as_ref().unwrap()["DB_HOST"], "postgresql");
    assert!(compose.services.contains_key("postgresql"));
}
