use std::{
    collections::{HashMap, HashSet},
    env,
    fs::read_to_string,
    io::Write,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use clap::{Arg, ArgAction, ArgMatches, Command};
use convert_case::{Case, Casing};
use rustyline::{Editor, history::DefaultHistory};
use serde_json::to_string_pretty;
use serde_yml::{from_str, to_string};
use termcolor::{ColorChoice, StandardStream, WriteColor};
use uuid::Uuid;

use super::{rust_project, service::generate_service_package_json};
use crate::{
    CliCommand,
    constants::{
        Database, ERROR_FAILED_TO_CREATE_DATABASE_EXPORT_INDEX_TS,
        ERROR_FAILED_TO_CREATE_GITIGNORE, ERROR_FAILED_TO_CREATE_LICENSE,
        ERROR_FAILED_TO_GENERATE_BUNFIG, ERROR_FAILED_TO_GENERATE_PNPM_WORKSPACE,
        ERROR_FAILED_TO_PARSE_DOCKER_COMPOSE, Formatter, HttpFramework, License, Linter, Module,
        Runtime, SELECTABLE_LINTERS, TestFramework, Validator, ensure_module_offered,
        ensure_selectable_linter, get_client_sdk_module_description, get_core_module_description,
        get_monitoring_module_description, get_service_module_cache,
        get_service_module_description, get_service_module_name, linter_value_parser,
        module_value_parser, offered_modules,
    },
    core::{
        bunfig::generate_bunfig,
        client_sdk::get_client_sdk_additional_deps,
        command::command,
        database::{
            generate_index_ts_database_export, get_database_port, get_database_variants,
            get_db_driver, get_postinstall_script, is_in_memory_database,
        },
        docker::{
            DockerCompose, add_otel_to_docker_compose, add_service_definition_to_docker_compose,
            find_docker_compose_path,
        },
        format::format_code,
        github_configs::reconcile_github_configs,
        gitignore::generate_gitignore,
        husky::create_or_merge_husky_pre_commit,
        license::generate_license,
        manifest::{
            ManifestData, ProjectEntry, ProjectType, ResourceInventory,
            application::ApplicationManifestData, generate_manifest, service::ServiceManifestData,
        },
        modules::{IamConfig, ModuleConfig, validate_modules},
        name::validate_name,
        package_json::{
            application_package_json::{
                ApplicationDevDependencies, ApplicationPackageJson, ApplicationScripts,
            },
            package_json_constants::{
                AJV_VERSION, APP_DEV_BUILD_SCRIPT, APP_DEV_SCRIPT, APP_PREPARE_SCRIPT,
                BETTER_AUTH_VERSION, BETTER_SQLITE3_VERSION, BIOME_VERSION, BUNRUN_VERSION,
                COMMON_VERSION, CORE_VERSION, DOTENV_VERSION, ESLINT_VERSION, EXPRESS_VERSION,
                GLOBALS_VERSION, HUSKY_VERSION, HYPER_EXPRESS_VERSION, JEST_TYPES_VERSION,
                JEST_VERSION, LINT_STAGED_VERSION, MIKRO_ORM_CORE_VERSION,
                MIKRO_ORM_DATABASE_VERSION, MIKRO_ORM_MIGRATIONS_VERSION, NODE_GYP_VERSION,
                OXLINT_TSGOLINT_VERSION, OXLINT_VERSION, PRETTIER_VERSION, PROJECT_BUILD_SCRIPT,
                PROJECT_DOCS_SCRIPT, SORT_PACKAGE_JSON_VERSION, SQLITE3_VERSION, TS_JEST_VERSION,
                TS_NODE_VERSION, TSX_VERSION, TYPEBOX_VERSION, TYPES_BUILD_SCRIPT,
                TYPES_EXPRESS_SERVE_STATIC_CORE_VERSION, TYPES_EXPRESS_VERSION, TYPES_NODE_VERSION,
                TYPES_QS_VERSION, TYPES_UUID_VERSION, TYPES_WATCH_SCRIPT,
                TYPESCRIPT_ESLINT_VERSION, TYPESCRIPT_VERSION, UNIVERSAL_SDK_VERSION, UUID_VERSION,
                UWEBSOCKETS_VERSION, VALIDATOR_VERSION, VITEST_VERSION, ZOD_VERSION,
                application_build_script, application_clean_purge_script, application_clean_script,
                application_docs_script, application_format_script, application_lint_fix_script,
                application_lint_script, application_migrate_script, application_seed_script,
                application_setup_script, application_test_script, application_up_packages_script,
                project_clean_script, project_format_script, project_lint_fix_script,
                project_lint_script, project_test_script,
            },
            project_package_json::{ProjectDependencies, ProjectDevDependencies, ProjectScripts},
        },
        pnpm_workspace::generate_pnpm_workspace,
        rendered_template::{RenderedTemplate, create_forklaunch_dir, write_rendered_templates},
        symlinks::generate_symlinks,
        template::{PathIO, generate_with_template, get_routers_from_standard_package},
        tsconfig::generate_modules_tsconfig,
        vscode::generate_vscode_settings,
    },
    prompt::{
        ArrayCompleter, prompt_comma_separated_list, prompt_for_confirmation,
        prompt_with_validation, prompt_without_validation,
    },
};

fn use_generated_sdk_mode_for_init(
    app_root_path: &Path,
    manifest_data: &ApplicationManifestData,
    rendered_templates: &mut Vec<RenderedTemplate>,
) -> Result<()> {
    use crate::{
        core::rendered_template::RenderedTemplatesCache, sdk::mode::apply_generated_sdk_mode_setup,
    };

    let mut cache = RenderedTemplatesCache::new();
    for template in rendered_templates.drain(..) {
        let path = template.path.to_string_lossy().to_string();
        cache.insert(path, template);
    }

    // Use the shared function to set up generated SDK mode
    // Skip universal-sdk transformation during init (already in correct format from template)
    apply_generated_sdk_mode_setup(&app_root_path.to_path_buf(), manifest_data, &mut cache)?;

    rendered_templates.extend(cache.drain().map(|(_, template)| template));

    Ok(())
}

fn generate_application_package_json(
    data: &ApplicationManifestData,
    application_path: &Path,
    bun_workspace_projects: Option<Vec<String>>,
) -> Result<RenderedTemplate> {
    let test_framework: Option<TestFramework> = if let Some(test_framework) = &data.test_framework {
        Some(test_framework.parse()?)
    } else {
        None
    };
    let package_json_contents = ApplicationPackageJson {
        name: Some(data.kebab_case_app_name.clone()),
        version: Some("0.0.1".to_string()),
        description: Some(data.app_description.clone()),
        keywords: Some(vec![]),
        license: Some(data.license.clone()),
        author: Some(data.author.clone()),
        workspaces: bun_workspace_projects,
        scripts: Some(ApplicationScripts {
            build: Some(application_build_script(&data.runtime.parse()?)),
            clean: Some(application_clean_script(&data.runtime.parse()?)),
            clean_purge: Some(application_clean_purge_script(&data.runtime.parse()?)),
            database_setup: Some(application_setup_script(&data.runtime.parse()?)),
            dev: Some(APP_DEV_SCRIPT.to_string()),
            dev_build: Some(APP_DEV_BUILD_SCRIPT.to_string()),
            docs: Some(application_docs_script(&data.runtime.parse()?)),
            format: Some(application_format_script(&data.formatter.parse()?)),
            lint: Some(application_lint_script(&data.linter.parse()?)),
            lint_fix: Some(application_lint_fix_script(&data.linter.parse()?)),
            migrate_create: Some(application_migrate_script(
                &data.runtime.parse()?,
                &HashSet::from([data.database.parse()?]),
                "create",
            )),
            migrate_down: Some(application_migrate_script(
                &data.runtime.parse()?,
                &HashSet::from([data.database.parse()?]),
                "down",
            )),
            migrate_init: Some(application_migrate_script(
                &data.runtime.parse()?,
                &HashSet::from([data.database.parse()?]),
                "init",
            )),
            migrate_up: Some(application_migrate_script(
                &data.runtime.parse()?,
                &HashSet::from([data.database.parse()?]),
                "up",
            )),
            postinstall: get_postinstall_script(&data.database.parse()?),
            prepare: Some(APP_PREPARE_SCRIPT.to_string()),
            seed: Some(application_seed_script(
                &data.runtime.parse()?,
                &HashSet::from([data.database.parse()?]),
            )),
            test: application_test_script(&data.runtime.parse()?, &test_framework),
            types_build: Some(TYPES_BUILD_SCRIPT.to_string()),
            types_watch: Some(TYPES_WATCH_SCRIPT.to_string()),
            up_packages: Some(application_up_packages_script(&data.runtime.parse()?)),
            additional_scripts: HashMap::new(),
        }),
        dev_dependencies: Some(ApplicationDevDependencies {
            biome: if data.is_biome {
                Some(BIOME_VERSION.to_string())
            } else {
                None
            },
            eslint_js: if data.is_eslint {
                Some(ESLINT_VERSION.to_string())
            } else {
                None
            },
            bunrun: if data.is_bun {
                Some(BUNRUN_VERSION.to_string())
            } else {
                None
            },
            eslint: if data.is_eslint {
                Some(ESLINT_VERSION.to_string())
            } else {
                None
            },
            oxlint: if data.is_oxlint {
                Some(OXLINT_VERSION.to_string())
            } else {
                None
            },
            oxlint_tsgolint: if data.is_oxlint {
                Some(OXLINT_TSGOLINT_VERSION.to_string())
            } else {
                None
            },
            prettier: if data.is_prettier {
                Some(PRETTIER_VERSION.to_string())
            } else {
                None
            },
            types_jest: if data.is_jest {
                Some(JEST_TYPES_VERSION.to_string())
            } else {
                None
            },
            types_node: Some(TYPES_NODE_VERSION.to_string()),
            better_sqlite3: if data.is_node && (data.is_sqlite || data.is_better_sqlite) {
                Some(BETTER_SQLITE3_VERSION.to_string())
            } else {
                None
            },
            globals: Some(GLOBALS_VERSION.to_string()),
            husky: Some(HUSKY_VERSION.to_string()),
            jest: if data.is_jest {
                Some(JEST_VERSION.to_string())
            } else {
                None
            },
            lint_staged: Some(LINT_STAGED_VERSION.to_string()),
            node_gyp: if data.is_node && (data.is_sqlite || data.is_better_sqlite) {
                Some(NODE_GYP_VERSION.to_string())
            } else {
                None
            },
            sqlite3: if data.is_node && data.is_sqlite {
                Some(SQLITE3_VERSION.to_string())
            } else {
                None
            },
            sort_package_json: Some(SORT_PACKAGE_JSON_VERSION.to_string()),
            ts_jest: if data.is_jest {
                Some(TS_JEST_VERSION.to_string())
            } else {
                None
            },
            ts_node: Some(TS_NODE_VERSION.to_string()),
            tsx: Some(TSX_VERSION.to_string()),
            typescript: Some(TYPESCRIPT_VERSION.to_string()),
            // TypeScript 7 ships the native compiler as `tsc`, so the
            // preview package that provided `tsgo` is no longer needed. The
            // field is skipped when None, so generated manifests omit it.
            typescript_native_preview: None,
            typescript_eslint: if data.is_eslint {
                Some(TYPESCRIPT_ESLINT_VERSION.to_string())
            } else {
                None
            },
            vitest: if data.is_vitest {
                Some(VITEST_VERSION.to_string())
            } else {
                None
            },
            additional_deps: indexmap::IndexMap::new(),
        }),
        pnpm: None,
        patched_dependencies: None,
        additional_entries: if data.is_bun {
            HashMap::from([(
                "overrides".to_owned(),
                serde_json::to_value(crate::core::pnpm_workspace::framework_release_overrides())?,
            )])
        } else {
            // Node services run on the generated images' Node major.
            HashMap::from([(
                "engines".to_owned(),
                serde_json::json!({ "node": format!(">={}", crate::constants::NODE_MAJOR) }),
            )])
        },
    };

    Ok(RenderedTemplate {
        path: application_path.join("package.json"),
        content: to_string_pretty(&package_json_contents).unwrap(),
        context: None,
    })
}

#[derive(Debug)]
pub(super) struct ApplicationCommand;

impl ApplicationCommand {
    pub(super) fn new() -> Self {
        Self {}
    }
}

/// Render a path relative to the current directory when it is underneath it,
/// so the hint reads `./my-app` rather than a wall of absolute path.
fn display_path(path: &Path) -> String {
    let rendered = std::env::current_dir()
        .ok()
        .and_then(|cwd| path.strip_prefix(&cwd).ok().map(|p| p.to_path_buf()))
        .map(|relative| {
            if relative.as_os_str().is_empty() {
                PathBuf::from(".")
            } else {
                PathBuf::from(".").join(relative)
            }
        })
        .unwrap_or_else(|| path.to_path_buf());
    rendered.to_string_lossy().to_string()
}

/// A scaffolded application has TWO roots, and they are not the same directory.
///
/// The manifest lives at the application root; the pnpm/bun workspace lives
/// inside `--modules-path`. So `forklaunch` commands run in one place and
/// package-manager commands run in another, and running `pnpm install` at the
/// application root fails with `ERR_PNPM_NO_PKG_MANIFEST` — which reads as a
/// broken scaffold rather than as the wrong directory.
///
/// Nothing said so at the one moment the user is guaranteed to be looking: the
/// end of `init`. Saying it once here is cheaper than every user rediscovering
/// it, and cheaper than the support answer.
/// Skills are opt-in; init only says how to add them for the user's coding agent.
pub(crate) const CONTEXT_HINT: &str = "  forklaunch context      add ForkLaunch skills for your coding agent (Claude Code, Codex, Cursor, ...)";

/// pnpm workspaces pin a pnpm that the corepack bundled with older Node
/// (0.33, Node 24.2) cannot start: it fails with `Cannot find module
/// …/pnpm/<version>/bin/pnpm.cjs`, which reads as a broken scaffold.
fn corepack_hint() -> String {
    format!(
        "\nNeeds pnpm {}. If `pnpm install` fails with \"Cannot find module …/pnpm.cjs\", your corepack is too old: run `npm i -g corepack@latest`.\n",
        crate::constants::PNPM_VERSION
    )
}

fn next_steps(app_root: &Path, workspace_root: &Path, runtime: &str) -> String {
    let steps = next_steps_without_pnpm_hint(app_root, workspace_root, runtime);
    if runtime == "bun" {
        steps
    } else {
        steps + &corepack_hint()
    }
}

fn next_steps_without_pnpm_hint(app_root: &Path, workspace_root: &Path, runtime: &str) -> String {
    let package_manager = if runtime == "bun" { "bun" } else { "pnpm" };
    let app = display_path(app_root);
    let workspace = display_path(workspace_root);

    // When modules-path is empty the two roots coincide and there is no trap to
    // warn about — do not invent a distinction the user does not have.
    if app == workspace {
        return format!(
            "\nNext steps\n  cd {app}\n  {package_manager} install\n  forklaunch score --offline\n{CONTEXT_HINT}\n"
        );
    }

    format!(
        "\nTwo directories, and they are not the same one:\n\
         \n  {app:<width$}  forklaunch commands run here (.forklaunch/manifest.toml)\
         \n  {workspace:<width$}  {package_manager} commands run here (package.json, workspace root)\
         \n\
         \nNext steps\n  cd {workspace} && {package_manager} install\n  cd {app} && forklaunch score --offline\n{CONTEXT_HINT}\n\
         \n`{package_manager} install` at {app} fails with a \"no package.json\" error.\n\
         That is the wrong directory, not a broken scaffold.\n",
        width = app.len().max(workspace.len())
    )
}

impl CliCommand for ApplicationCommand {
    fn command(&self) -> Command {
        command("application", "Initialize a new full monorepo application")
            .alias("app")
            .arg(Arg::new("name").help("The name of the application"))
            .arg(
                Arg::new("path")
                    .short('p')
                    .long("path")
                    .help("Project path (optional, will prompt if not provided)"),
            )
            .arg(
                Arg::new("modules-path")
                    .short('o')
                    .long("modules-path")
                    .help("The subpath where forklaunch modules will be initialized")
                    .value_parser(["src", "src/modules", "modules"]),
            )
            .arg(
                Arg::new("language")
                    .long("language")
                    .help(
                        "Legacy application language hint; select language on individual projects",
                    )
                    .hide(true)
                    .value_parser(rust_project::PROJECT_LANGUAGE_VARIANTS)
                    .default_value("typescript"),
            )
            .arg(
                Arg::new("framework-version")
                    .long("framework-version")
                    .conflicts_with("framework-path")
                    .help("Use an exact published Rust framework version"),
            )
            .arg(
                Arg::new("framework-path")
                    .long("framework-path")
                    .help("Reference a local framework-rs checkout in place for Rust development"),
            )
            .arg(
                Arg::new("sdk-targets")
                    .long("sdk-targets")
                    .help("Optional SDK target override; defaults to TypeScript and Rust")
                    .hide(true)
                    .value_parser(rust_project::SDK_TARGET_VARIANTS)
                    .num_args(1..)
                    .action(ArgAction::Append),
            )
            .arg(
                Arg::new("database")
                    .short('d')
                    .long("database")
                    .help(
                        "The database the application's modules use, or `none` for an \
                         application without modules (a database is a separately billed resource)",
                    )
                    .value_parser(clap::builder::PossibleValuesParser::new(
                        crate::init::service::database_choices(),
                    )),
            )
            .arg(
                Arg::new("validator")
                    .short('v')
                    .long("validator")
                    .help("The validator to use")
                    .value_parser(Validator::VARIANTS),
            )
            .arg(
                Arg::new("formatter")
                    .short('f')
                    .long("formatter")
                    .help("The formatter to use")
                    .value_parser(Formatter::VARIANTS),
            )
            .arg(
                Arg::new("linter")
                    .short('l')
                    .long("linter")
                    .help("The linter to use")
                    .value_parser(linter_value_parser()),
            )
            .arg(
                Arg::new("http-framework")
                    .short('F')
                    .long("http-framework")
                    .help("The framework to use")
                    .value_parser(HttpFramework::VARIANTS),
            )
            .arg(
                Arg::new("runtime")
                    .short('r')
                    .long("runtime")
                    .help("The runtime to use")
                    .value_parser(Runtime::VARIANTS),
            )
            .arg(
                Arg::new("test-framework")
                    .short('t')
                    .long("test-framework")
                    .help("The test framework to use")
                    .value_parser(TestFramework::VARIANTS),
            )
            .arg(
                Arg::new("modules")
                    .short('m')
                    .long("modules")
                    .help("Additional modules to include")
                    .value_parser(module_value_parser())
                    .num_args(0..)
                    .action(ArgAction::Append),
            )
            .arg(
                Arg::new("description")
                    .short('D')
                    .long("description")
                    .help("The description of the application"),
            )
            .arg(
                Arg::new("author")
                    .short('A')
                    .long("author")
                    .help("The author of the application"),
            )
            .arg(
                Arg::new("license")
                    .short('L')
                    .long("license")
                    .help("The license of the application")
                    .value_parser(License::VARIANTS),
            )
            .arg(
                Arg::new("dryrun")
                    .short('n')
                    .long("dryrun")
                    .help("Dry run the application")
                    .action(ArgAction::SetTrue),
            )
    }

    fn handler(&self, matches: &ArgMatches) -> Result<()> {
        if rust_project::uses_rust_generation(matches) {
            return rust_project::generate_rust_application(matches);
        }

        let framework_dependencies = rust_project::dependencies::configuration(matches)?;
        let mut line_editor = Editor::<ArrayCompleter, DefaultHistory>::new()?;
        let mut stdout = StandardStream::stdout(ColorChoice::Always);

        let name = prompt_with_validation(
            &mut line_editor,
            &mut stdout,
            "name",
            matches,
            "application name",
            None,
            |input: &str| validate_name(input),
            |_| {
                "Application name must start with a letter and use only letters, digits, '-' and '_'. Please try again"
                    .to_string()
            },
        )?;

        let origin_path = if let Some(custom_path) = matches.get_one::<String>("path") {
            Path::new(&custom_path.clone()).to_path_buf()
        } else {
            if prompt_for_confirmation(
                &mut line_editor,
                "Would you like to use the current directory for application files? (y/N) ",
                "--path <dir>",
            )? {
                std::env::current_dir()
                    .with_context(|| "Failed to get current working directory")?
            } else {
                Path::new(&prompt_with_validation(
                    &mut line_editor,
                    &mut stdout,
                    "path",
                    matches,
                    "application path",
                    None,
                    |input: &str| {
                        let trimmed = input.trim();
                        !trimmed.is_empty() && !trimmed.contains('\0')
                    },
                    |_| "Application path must be a valid path. Please try again".to_string(),
                )?)
                .to_path_buf()
            }
        };

        // New workspaces share one source root across project languages. Existing
        // applications continue using their recorded modules_path unchanged.
        let modules_path = match matches
            .get_one::<String>("modules-path")
            .map(String::as_str)
        {
            Some("modules") => PathBuf::from("modules"),
            Some("src/modules") => PathBuf::from("src/modules"),
            Some("src") | None => PathBuf::from("src"),
            Some(other) => anyhow::bail!("Unsupported modules path: {other}"),
        };

        let generation_path = origin_path.join(&modules_path);
        let application_path = generation_path.to_string_lossy().to_string();

        let runtime: Runtime = prompt_with_validation(
            &mut line_editor,
            &mut stdout,
            "runtime",
            matches,
            "runtime",
            Some(&crate::constants::Runtime::VARIANTS),
            |input| Runtime::VARIANTS.contains(&input),
            |_| "Invalid runtime. Please try again".to_string(),
        )?
        .parse()?;

        let database_variants = get_database_variants(&runtime);
        // The modules chosen store data, so they need a database; an
        // application with none of them may start with `none`.
        let choices = crate::init::service::database_choices_from(database_variants);
        let chosen_database = crate::init::service::prompt_database_from(
            &mut line_editor,
            &mut stdout,
            matches,
            &choices,
        )?;
        // Without a database the shared core keeps the SQL base properties a
        // later `--database` service would use; nothing is declared.
        let database = chosen_database.unwrap_or(Database::PostgreSQL);

        let validator: Validator = prompt_with_validation(
            &mut line_editor,
            &mut stdout,
            "validator",
            matches,
            "validator",
            Some(&Validator::VARIANTS),
            |input| Validator::VARIANTS.contains(&input),
            |_| "Invalid validator type. Please try again".to_string(),
        )?
        .parse()?;

        let formatter: Formatter = prompt_with_validation(
            &mut line_editor,
            &mut stdout,
            "formatter",
            matches,
            "formatter",
            Some(&Formatter::VARIANTS),
            |input| Formatter::VARIANTS.contains(&input),
            |_| "Invalid formatter type. Please try again".to_string(),
        )?
        .parse()?;

        let linter: Linter = prompt_with_validation(
            &mut line_editor,
            &mut stdout,
            "linter",
            matches,
            "linter",
            Some(&SELECTABLE_LINTERS),
            |input| Linter::VARIANTS.contains(&input),
            |_| "Invalid linter type. Please try again".to_string(),
        )
        .and_then(|linter| ensure_selectable_linter(&linter).map(|()| linter))?
        .parse()?;

        let http_framework: HttpFramework = if runtime == Runtime::Bun {
            if let Some(command_line_http_framework) = matches.get_one::<String>("http-framework") {
                if command_line_http_framework
                    .clone()
                    .parse::<HttpFramework>()?
                    == HttpFramework::HyperExpress
                {
                    log_warn!(
                        stdout,
                        "Incompatible choices: Bun + hyper-express, defaulting to Bun + express.",
                    );
                }
            }
            HttpFramework::Express
        } else {
            prompt_with_validation(
                &mut line_editor,
                &mut stdout,
                "http-framework",
                matches,
                "HTTP framework",
                Some(&HttpFramework::VARIANTS),
                |input| HttpFramework::VARIANTS.contains(&input),
                |_| "Invalid HTTP framework. Please try again".to_string(),
            )?
            .parse()?
        };

        let test_framework: Option<TestFramework> = Some(
            prompt_with_validation(
                &mut line_editor,
                &mut stdout,
                "test-framework",
                matches,
                "test framework",
                Some(&TestFramework::VARIANTS),
                |input| TestFramework::VARIANTS.contains(&input),
                |_| "Invalid test framework. Please try again".to_string(),
            )?
            .parse()?,
        );

        let mut global_module_config = ModuleConfig {
            iam: None,
            billing: None,
            ecommerce: None,
            messaging: None,
            cac: None,
            mlse: None,
            relay: None,
        };
        let mut modules: Vec<Module> = if matches.get_many::<String>("modules").is_none()
            && crate::core::interactive::is_interactive()
        {
            let mut modules_to_test;
            loop {
                global_module_config = ModuleConfig {
                    iam: None,
                    billing: None,
                    ecommerce: None,
                    messaging: None,
                    cac: None,
                    mlse: None,
                    relay: None,
                };
                modules_to_test = prompt_comma_separated_list(
                    &mut line_editor,
                    "modules",
                    matches,
                    &offered_modules(),
                    None,
                    "modules",
                    false,
                )?
                .iter()
                .map(|module| module.parse().unwrap())
                .collect();

                if validate_modules(&modules_to_test, &mut global_module_config).is_ok() {
                    break;
                } else {
                    log_warn!(stdout, "Invalid modules combination. Please try again.");
                }
            }
            modules_to_test
        } else if matches.get_many::<String>("modules").is_none() {
            // Non-interactive mode with no --modules flag: default to empty
            vec![]
        } else {
            let modules_to_test = match matches.get_many::<String>("modules") {
                Some(values) => values.map(|module| module.parse().unwrap()).collect(),
                None => vec![],
            };
            validate_modules(&modules_to_test, &mut global_module_config)?;
            modules_to_test
        };

        for module in &modules {
            ensure_module_offered(module)?;
        }

        // Relay is not a standalone service - it injects into an existing iam
        // service and so cannot be part of a fresh application scaffold. Point
        // the user at the module surface instead of scaffolding a broken
        // "relay" project.
        if modules.contains(&Module::Relay) {
            bail!(
                "The 'relay' module extends an existing iam service and cannot be added during \
                 `init application`. Scaffold the app first, then run \
                 `forklaunch init module -m relay -p <app>`."
            );
        }

        if chosen_database.is_none() && !modules.is_empty() {
            bail!(
                "{} store data and need a database; pass --database <{}>",
                modules
                    .iter()
                    .map(|module| module.to_string())
                    .collect::<Vec<_>>()
                    .join(", "),
                database_variants.join("|")
            );
        }
        for module in &modules {
            crate::core::modules::ensure_module_database_supported(module, &database)?;
        }

        modules.sort_by_key(|module| match module {
            Module::BaseIam | Module::BetterAuthIam => 0,
            Module::BaseBilling | Module::StripeBilling => 1,
            Module::StripeEcommerce => 2,
            Module::BaseMessaging | Module::TwilioMessaging => 3,
            Module::BaseCac => 4,
            Module::BaseMlse => 5,
            Module::Relay => 6,
        });

        let description = prompt_without_validation(
            &mut line_editor,
            &mut stdout,
            "description",
            matches,
            "project description",
            None,
        )?;

        let author = prompt_with_validation(
            &mut line_editor,
            &mut stdout,
            "author",
            matches,
            "author name",
            None,
            |input: &str| !input.is_empty(),
            |_| "Author name cannot be empty. Please try again".to_string(),
        )?;

        let license: License = prompt_with_validation(
            &mut line_editor,
            &mut stdout,
            "license",
            matches,
            "license",
            Some(&License::VARIANTS),
            |input: &str| License::VARIANTS.contains(&input),
            |_| "Invalid license. Please try again".to_string(),
        )?
        .parse()?;

        // TODO: Add support for libraries

        let dryrun = matches.get_flag("dryrun");
        let mut ignore_files = vec!["pnpm-workspace.yaml", "pnpm-lock.yml"];
        let ignore_dirs = vec![];
        let preserve_files = vec!["application-overview.json"];

        ignore_files.extend(formatter.all_other_files());
        ignore_files.extend(linter.all_other_files());
        if test_framework.is_some() {
            ignore_files.extend(test_framework.unwrap().all_other_files());
        }
        ignore_files.extend(database.all_other_files());

        let mut additional_projects = vec![
            ProjectEntry {
                r#type: ProjectType::Library,
                name: "core".to_string(),
                description: get_core_module_description(&name),
                variant: None,
                resources: None,
                routers: None,
                metadata: None,
                serves: None,
            },
            ProjectEntry {
                r#type: ProjectType::Library,
                name: "monitoring".to_string(),
                description: get_monitoring_module_description(&name),
                variant: None,
                resources: None,
                routers: None,
                metadata: None,
                serves: None,
            },
            ProjectEntry {
                r#type: ProjectType::Library,
                name: "client-sdk".to_string(),
                description: get_client_sdk_module_description(&name),
                variant: None,
                resources: None,
                routers: None,
                metadata: None,
                serves: None,
            },
        ];
        additional_projects.extend(modules.clone().into_iter().map(|package| ProjectEntry {
            r#type: ProjectType::Service,
            name: get_service_module_name(&package),
            description: get_service_module_description(&name, &package),
            variant: Some(package.to_string()),
            resources: Some(ResourceInventory {
                database: Some(database.to_string()),
                cache: get_service_module_cache(&package),
                queue: None,
                object_store: None,
                redis_partition: None,
                capabilities: None,
                voice_flows: None,
                object_store_bucket: None,
                object_store_prefixes: None,
            }),
            routers: get_routers_from_standard_package(package),
            metadata: None,
            serves: None,
        }));

        let additional_projects_names = additional_projects
            .clone()
            .into_iter()
            .map(|p| p.name.clone())
            .collect::<Vec<String>>();

        let mut project_peer_topology = HashMap::new();
        project_peer_topology.insert(name.to_string(), additional_projects_names.clone());

        let bun_package_json_workspace_vec = match runtime {
            Runtime::Bun => Some(additional_projects_names.clone()),
            _ => None,
        };

        let docker_compose_path = find_docker_compose_path(&origin_path);

        let mut data = ApplicationManifestData {
            id: Uuid::new_v4().to_string(),
            cli_version: env!("CARGO_PKG_VERSION").to_string(),
            modules_path: modules_path.to_string_lossy().to_string(),
            docker_compose_path: docker_compose_path.clone(),
            dockerfile: None,
            git_repository: None,
            database: database.to_string(),
            app_name: name.to_string(),
            camel_case_app_name: name.to_string().to_case(Case::Camel),
            pascal_case_app_name: name.to_string().to_case(Case::Pascal),
            kebab_case_app_name: name.to_string().to_case(Case::Kebab),
            title_case_app_name: name.to_string().to_case(Case::Title),
            formatter: formatter.to_string(),
            linter: linter.to_string(),
            validator: validator.to_string(),
            http_framework: match http_framework {
                HttpFramework::Express => "express".to_string(),
                HttpFramework::HyperExpress => "hyper-express".to_string(),
            },
            runtime: runtime.to_string(),
            test_framework: if let Some(test_framework_variant) = test_framework.clone() {
                Some(test_framework_variant.to_string())
            } else {
                None
            },
            projects: additional_projects.clone(),
            project_peer_topology,
            app_description: description.to_string(),
            author: author.to_string(),
            license: license.to_string(),

            is_eslint: linter == Linter::Eslint,
            is_oxlint: linter == Linter::Oxlint,
            is_biome: formatter == Formatter::Biome,
            is_prettier: formatter == Formatter::Prettier,
            is_express: http_framework == HttpFramework::Express,
            is_hyper_express: http_framework == HttpFramework::HyperExpress,
            is_zod: validator == Validator::Zod,
            is_typebox: validator == Validator::Typebox,
            is_bun: runtime == Runtime::Bun,
            is_node: runtime == Runtime::Node,
            is_vitest: test_framework == Some(TestFramework::Vitest),
            is_jest: test_framework == Some(TestFramework::Jest),

            is_postgres: database == Database::PostgreSQL,
            is_sqlite: database == Database::SQLite,
            is_mysql: database == Database::MySQL,
            is_mariadb: database == Database::MariaDB,
            is_better_sqlite: database == Database::BetterSQLite,
            is_libsql: database == Database::LibSQL,
            is_mssql: database == Database::MsSQL,
            is_mongo: database == Database::MongoDB,
            is_in_memory_database: is_in_memory_database(&database),
            language: None,
            application_language: None,
            sdk_targets: rust_project::sdk_targets_from_matches(matches),
            cargo_workspace: None,
            contract_artifact_path: None,
            openapi_path: None,
            asyncapi_path: None,
            platform_application_id: None,
            platform_organization_id: None,
            framework: None,
            compliance: crate::compliance::tenancy::generated_manifest_compliance(),
        };

        let mut rendered_templates = Vec::new();

        rendered_templates.extend(
            generate_manifest(
                &Path::new(&origin_path).to_string_lossy().to_string(),
                &data,
            )
            .with_context(|| "Failed to setup manifest file for application")?,
        );

        let mut template_dirs = vec![];

        let additional_projects_dirs = additional_projects.clone().into_iter().map(|path| {
            let (module_id, path_id) = if path.variant.is_some() {
                (
                    Some(path.variant.clone().unwrap().parse::<Module>().unwrap()),
                    path.variant.clone().unwrap(),
                )
            } else {
                (None, path.name.clone())
            };

            PathIO {
                module_id,
                input_path: Path::new("project")
                    .join(path_id.clone())
                    .to_string_lossy()
                    .to_string(),
                output_path: path.name,
            }
        });

        template_dirs.extend(additional_projects_dirs.clone());
        rendered_templates.extend(generate_with_template(
            Some(&application_path),
            &PathIO {
                input_path: Path::new("application").to_string_lossy().to_string(),
                output_path: "".to_string(),
                module_id: None,
            },
            &ManifestData::Application(&data),
            &ignore_files
                .iter()
                .map(|ignore_file| ignore_file.to_string())
                .collect::<Vec<String>>(),
            &ignore_dirs,
            &preserve_files
                .iter()
                .map(|preserve_file| preserve_file.to_string())
                .collect::<Vec<String>>(),
            dryrun,
        )?);

        let docker_compose_starting_point =
            if let Some(docker_compose_path) = &docker_compose_path.clone() {
                &mut from_str::<DockerCompose>(&read_to_string(docker_compose_path)?)
                    .with_context(|| ERROR_FAILED_TO_PARSE_DOCKER_COMPOSE)?
            } else {
                &mut DockerCompose::default()
            };

        let mut docker_compose_string = Some(
            to_string(add_otel_to_docker_compose(
                &name,
                docker_compose_starting_point,
                &data,
            )?)
            .unwrap(),
        );

        // One field-encryption key for the whole app: services share encrypted
        // cache records, so per-service keys would fail cross-service decrypts.
        let generated_encryption_key = crate::core::manifest::service::generate_random_secret(32);

        for template_dir in template_dirs {
            let mut service_data = ServiceManifestData {
                language: data.language.clone(),
                application_language: data.application_language.clone(),
                sdk_targets: data.sdk_targets.clone(),
                cargo_workspace: data.cargo_workspace.clone(),
                contract_artifact_path: data.contract_artifact_path.clone(),
                openapi_path: data.openapi_path.clone(),
                asyncapi_path: data.asyncapi_path.clone(),
                id: data.id.clone(),
                cli_version: data.cli_version.clone(),
                app_name: data.app_name.clone(),
                modules_path: data.modules_path.clone(),
                docker_compose_path: data.docker_compose_path.clone(),
                dockerfile: data.dockerfile.clone(),
                git_repository: data.git_repository.clone(),
                camel_case_app_name: data.camel_case_app_name.clone(),
                pascal_case_app_name: data.pascal_case_app_name.clone(),
                kebab_case_app_name: data.kebab_case_app_name.clone(),
                title_case_app_name: data.title_case_app_name.clone(),
                service_name: template_dir.output_path.clone(),
                service_path: template_dir.output_path.to_string(),
                camel_case_name: template_dir.output_path.to_case(Case::Camel),
                snake_case_name: template_dir.output_path.to_case(Case::Snake),
                pascal_case_name: template_dir.output_path.to_case(Case::Pascal),
                kebab_case_name: template_dir.output_path.to_case(Case::Kebab),
                title_case_name: template_dir.output_path.to_case(Case::Title),
                formatter: data.formatter.clone(),
                linter: data.linter.clone(),
                validator: data.validator.clone(),
                http_framework: data.http_framework.clone(),
                runtime: data.runtime.clone(),
                test_framework: data.test_framework.clone(),
                projects: data.projects.clone(),
                project_peer_topology: data.project_peer_topology.clone(),
                author: data.author.clone(),
                app_description: data.app_description.clone(),
                license: data.license.clone(),
                description: match template_dir.output_path.as_str() {
                    "core" => get_core_module_description(&name),
                    "monitoring" => get_monitoring_module_description(&name),
                    "client-sdk" => get_client_sdk_module_description(&name),
                    _ => get_service_module_description(
                        &name,
                        &template_dir.module_id.clone().unwrap(),
                    ),
                },

                is_eslint: data.is_eslint,
                is_biome: data.is_biome,
                is_oxlint: data.is_oxlint,
                is_prettier: data.is_prettier,
                is_express: data.is_express,
                is_hyper_express: data.is_hyper_express,
                is_zod: data.is_zod,
                is_typebox: data.is_typebox,
                is_bun: data.is_bun,
                is_node: data.is_node,
                is_vitest: data.is_vitest,
                is_jest: data.is_jest,

                is_postgres: data.is_postgres,
                is_sqlite: data.is_sqlite,
                is_mysql: data.is_mysql,
                is_mariadb: data.is_mariadb,
                is_better_sqlite: data.is_better_sqlite,
                is_libsql: data.is_libsql,
                is_mssql: data.is_mssql,
                is_mongo: data.is_mongo,
                is_in_memory_database: data.is_in_memory_database,

                database: data.database.clone(),
                database_port: get_database_port(&data.database.parse()?),
                db_driver: get_db_driver(&data.database.parse()?),

                is_iam: template_dir.module_id == Some(Module::BaseIam)
                    || template_dir.module_id == Some(Module::BetterAuthIam),
                is_billing: template_dir.module_id == Some(Module::BaseBilling)
                    || template_dir.module_id == Some(Module::StripeBilling),
                // Derive from the module registry — a hardcoded billing list
                // silently skipped the cache for newer modules (messaging).
                is_cache_enabled: template_dir
                    .module_id
                    .as_ref()
                    .is_some_and(|module| get_service_module_cache(module).is_some()),
                is_s3_enabled: false,
                is_database_enabled: true,
                platform_application_id: data.platform_application_id.clone(),
                platform_organization_id: data.platform_organization_id.clone(),
                framework: data.framework.clone(),
                compliance: data.compliance.clone(),

                is_better_auth: template_dir.module_id == Some(Module::BetterAuthIam),
                is_stripe: template_dir.module_id == Some(Module::StripeBilling),
                is_messaging: template_dir.module_id == Some(Module::BaseMessaging)
                    || template_dir.module_id == Some(Module::TwilioMessaging),
                is_twilio: template_dir.module_id == Some(Module::TwilioMessaging),
                is_cac: template_dir.module_id == Some(Module::BaseCac),
                is_mlse: template_dir.module_id == Some(Module::BaseMlse),
                is_ecommerce: template_dir.module_id == Some(Module::StripeEcommerce),
                // mlse ships worker.ts for corpus ingestion.
                ships_worker: template_dir.module_id == Some(Module::StripeEcommerce)
                    || template_dir.module_id == Some(Module::BaseMlse),

                is_iam_configured: data.projects.iter().any(|project_entry| {
                    if project_entry.name == "iam" {
                        return true;
                    }
                    return false;
                }),

                is_billing_configured: data.projects.iter().any(|project_entry| {
                    if project_entry.name == "billing" {
                        return true;
                    }
                    return false;
                }),

                is_request_cache_needed: template_dir
                    .module_id
                    .as_ref()
                    .is_some_and(|module| get_service_module_cache(module).is_some())
                    || data.projects.iter().any(|project_entry| {
                        project_entry.name == "iam" || project_entry.name == "billing"
                    }),
                is_type_needed: data.projects.iter().any(|project_entry| {
                    project_entry.name == "iam" || project_entry.name == "billing"
                }),

                // Default to false for application initialization, will be set by CLI flag
                with_mappers: false,

                iam_secret: None,

                // These will be properly generated when initialized
                generated_better_auth_secret: String::new(),
                generated_hmac_secret: String::new(),
                generated_encryption_key: generated_encryption_key.clone(),
                otel_token: "OtelCollector".to_string(),
            };

            if service_data.service_name == "client-sdk" {
                service_data.is_iam = global_module_config.iam.is_some();
                service_data.is_billing = global_module_config.billing.is_some();
                service_data.is_messaging = global_module_config.messaging.is_some();
                service_data.is_cac = global_module_config.cac.is_some();
                service_data.is_ecommerce = global_module_config.ecommerce.is_some();
                service_data.is_mlse = global_module_config.mlse.is_some();
                service_data.is_better_auth = global_module_config
                    .iam
                    .as_ref()
                    .is_some_and(|iam| iam == &IamConfig::BetterAuthIam);
            }

            if !HashSet::from([
                "core".to_string(),
                "monitoring".to_string(),
                "client-sdk".to_string(),
            ])
            .contains(&service_data.service_name)
            {
                docker_compose_string = Some(add_service_definition_to_docker_compose(
                    &service_data,
                    &Path::new(&application_path),
                    docker_compose_string,
                )?);
            }

            rendered_templates.extend(generate_with_template(
                Some(&application_path),
                &template_dir,
                &ManifestData::Service(&service_data),
                &ignore_files
                    .iter()
                    .map(|ignore_file| ignore_file.to_string())
                    .collect::<Vec<String>>(),
                &ignore_dirs,
                &preserve_files
                    .iter()
                    .map(|preserve_file| preserve_file.to_string())
                    .collect::<Vec<String>>(),
                dryrun,
            )?);

            let test_framework: Option<TestFramework> =
                if let Some(test_framework) = &data.test_framework {
                    Some(test_framework.parse()?)
                } else {
                    None
                };

            let service_base_path = Path::new(&application_path).join(&template_dir.output_path);
            rendered_templates.push(generate_service_package_json(
                &service_data,
                &service_base_path,
                match service_data.service_name.as_str() {
                    "core" => Some(ProjectDependencies {
                        app_name: service_data.app_name.clone(),
                        databases: HashSet::from([service_data.database.parse()?]),
                        forklaunch_better_auth_mikro_orm_fork: None,
                        forklaunch_common: Some(COMMON_VERSION.to_string()),
                        forklaunch_core: Some(CORE_VERSION.to_string()),
                        forklaunch_express: if service_data.is_express {
                            Some(EXPRESS_VERSION.to_string())
                        } else {
                            None
                        },
                        forklaunch_hyper_express: if service_data.is_hyper_express {
                            Some(HYPER_EXPRESS_VERSION.to_string())
                        } else {
                            None
                        },
                        uwebsockets_js: if service_data.is_hyper_express {
                            Some(UWEBSOCKETS_VERSION.to_string())
                        } else {
                            None
                        },
                        forklaunch_validator: Some(VALIDATOR_VERSION.to_string()),
                        mikro_orm_core: Some(MIKRO_ORM_CORE_VERSION.to_string()),
                        mikro_orm_migrations: Some(MIKRO_ORM_MIGRATIONS_VERSION.to_string()),
                        mikro_orm_database: Some(MIKRO_ORM_DATABASE_VERSION.to_string()),
                        mikro_orm_reflection: None,
                        opentelemetry_api: None,
                        types_express: Some(TYPES_EXPRESS_VERSION.to_string()),
                        types_express_serve_static_core: Some(
                            TYPES_EXPRESS_SERVE_STATIC_CORE_VERSION.to_string(),
                        ),
                        types_qs: Some(TYPES_QS_VERSION.to_string()),
                        typebox: if service_data.is_typebox {
                            Some(TYPEBOX_VERSION.to_string())
                        } else {
                            None
                        },
                        ajv: Some(AJV_VERSION.to_string()),
                        dotenv: Some(DOTENV_VERSION.to_string()),
                        uuid: Some(UUID_VERSION.to_string()),
                        zod: if service_data.is_zod {
                            Some(ZOD_VERSION.to_string())
                        } else {
                            None
                        },
                        ..Default::default()
                    }),
                    "monitoring" => Some(ProjectDependencies {
                        forklaunch_core: Some(CORE_VERSION.to_string()),
                        ..Default::default()
                    }),
                    "client-sdk" => Some(ProjectDependencies {
                        forklaunch_common: Some(COMMON_VERSION.to_string()),
                        forklaunch_core: Some(CORE_VERSION.to_string()),
                        forklaunch_universal_sdk: Some(UNIVERSAL_SDK_VERSION.to_string()),
                        // Inferred SDK client types (the Better Auth factory) name
                        // the validator's schema types in declaration output.
                        forklaunch_validator: Some(VALIDATOR_VERSION.to_string()),
                        better_auth: if global_module_config
                            .iam
                            .as_ref()
                            .is_some_and(|iam| iam == &IamConfig::BetterAuthIam)
                        {
                            Some(BETTER_AUTH_VERSION.to_string())
                        } else {
                            None
                        },
                        types_express: Some(TYPES_EXPRESS_VERSION.to_string()),
                        types_qs: Some(TYPES_QS_VERSION.to_string()),
                        ..Default::default()
                    }),
                    _ => None,
                },
                match service_data.service_name.as_str() {
                    "core" => Some(ProjectDevDependencies {
                        types_uuid: Some(TYPES_UUID_VERSION.to_string()),
                        ..Default::default()
                    }),
                    "monitoring" => Some(ProjectDevDependencies {
                        ..Default::default()
                    }),
                    "client-sdk" => Some(ProjectDevDependencies {
                        additional_deps: get_client_sdk_additional_deps(
                            &service_data.app_name,
                            global_module_config.billing.is_some(),
                            global_module_config.iam.is_some(),
                            global_module_config.messaging.is_some(),
                            global_module_config.cac.is_some(),
                            global_module_config.ecommerce.is_some(),
                            global_module_config.mlse.is_some(),
                        )
                        .into_iter()
                        .collect(),
                        ..Default::default()
                    }),
                    _ => None,
                },
                match service_data.service_name.as_str() {
                    "core" => Some(ProjectScripts {
                        build: Some(PROJECT_BUILD_SCRIPT.to_string()),
                        clean: Some(project_clean_script(&service_data.runtime.parse()?)),
                        docs: Some(PROJECT_DOCS_SCRIPT.to_string()),
                        format: Some(project_format_script(&service_data.formatter.parse()?)),
                        lint: Some(project_lint_script(&service_data.linter.parse()?)),
                        lint_fix: Some(project_lint_fix_script(&service_data.linter.parse()?)),
                        test: project_test_script(&service_data.runtime.parse()?, &test_framework),
                        ..Default::default()
                    }),
                    "monitoring" => Some(ProjectScripts {
                        build: Some(PROJECT_BUILD_SCRIPT.to_string()),
                        clean: Some(project_clean_script(&service_data.runtime.parse()?)),
                        docs: Some(PROJECT_DOCS_SCRIPT.to_string()),
                        format: Some(project_format_script(&service_data.formatter.parse()?)),
                        lint: Some(project_lint_script(&service_data.linter.parse()?)),
                        lint_fix: Some(project_lint_fix_script(&service_data.linter.parse()?)),
                        test: project_test_script(&service_data.runtime.parse()?, &test_framework),
                        ..Default::default()
                    }),
                    "client-sdk" => Some(ProjectScripts {
                        build: Some(PROJECT_BUILD_SCRIPT.to_string()),
                        clean: Some(project_clean_script(&service_data.runtime.parse()?)),
                        docs: Some(PROJECT_DOCS_SCRIPT.to_string()),
                        format: Some(project_format_script(&service_data.formatter.parse()?)),
                        lint: Some(project_lint_script(&service_data.linter.parse()?)),
                        lint_fix: Some(project_lint_fix_script(&service_data.linter.parse()?)),
                        test: project_test_script(&service_data.runtime.parse()?, &test_framework),
                        ..Default::default()
                    }),
                    _ => None,
                },
                match service_data.service_name.as_str() {
                    "core" => Some("lib/index.js".to_string()),
                    "monitoring" => Some("lib/index.js".to_string()),
                    "client-sdk" => Some("dist/index.js".to_string()),
                    _ => None,
                },
                match service_data.service_name.as_str() {
                    "core" | "monitoring" => Some(Some("lib/index.d.ts".to_string())),
                    "client-sdk" => Some(Some("dist/index.d.ts".to_string())),
                    _ => None,
                },
            )?);
        }

        let docker_compose_path = if let Some(docker_compose_path) = &data.docker_compose_path {
            Path::new(&origin_path).join(docker_compose_path)
        } else {
            Path::new(&origin_path).join("docker-compose.yaml")
        };

        rendered_templates.push(RenderedTemplate {
            path: docker_compose_path,
            content: docker_compose_string.unwrap(),
            context: None,
        });

        let maybe_vscode_settings = generate_vscode_settings(&origin_path)?;

        if let Some(vscode_settings) = maybe_vscode_settings {
            rendered_templates.push(vscode_settings);
        }

        rendered_templates.push(generate_application_package_json(
            &data,
            &generation_path,
            bun_package_json_workspace_vec,
        )?);

        rendered_templates.push(
            generate_index_ts_database_export(
                &Path::new(&application_path),
                Some(vec![database.to_string()]),
                None,
            )
            .with_context(|| ERROR_FAILED_TO_CREATE_DATABASE_EXPORT_INDEX_TS)?,
        );

        rendered_templates.push(
            generate_modules_tsconfig(&Path::new(&application_path), &data)
                .with_context(|| "Failed to generate modules tsconfig.json")?,
        );

        rendered_templates.extend(
            generate_license(&Path::new(&generation_path), &data)
                .with_context(|| ERROR_FAILED_TO_CREATE_LICENSE)?,
        );

        rendered_templates.extend(
            generate_gitignore(&Path::new(&generation_path))
                .with_context(|| ERROR_FAILED_TO_CREATE_GITIGNORE)?,
        );

        if runtime == Runtime::Node {
            rendered_templates.extend(
                generate_pnpm_workspace(&application_path, &additional_projects)
                    .with_context(|| ERROR_FAILED_TO_GENERATE_PNPM_WORKSPACE)?,
            );
            // The Node major of the generated images, for nvm/fnm and
            // actions/setup-node in the application root.
            let nvmrc = Path::new(&origin_path).join(".nvmrc");
            if !nvmrc.exists() {
                rendered_templates.push(RenderedTemplate {
                    path: nvmrc,
                    content: format!("{}\n", crate::constants::NODE_MAJOR),
                    context: None,
                });
            }
        } else if runtime == Runtime::Bun {
            rendered_templates.extend(
                generate_bunfig(&application_path)
                    .with_context(|| ERROR_FAILED_TO_GENERATE_BUNFIG)?,
            );
        }

        create_forklaunch_dir(
            &Path::new(&origin_path).to_string_lossy().to_string(),
            dryrun,
        )?;

        rendered_templates.extend(create_or_merge_husky_pre_commit(&origin_path, &data)?);

        rendered_templates.extend(generate_with_template(
            Some(&application_path),
            &PathIO {
                input_path: Path::new("basic").to_string_lossy().to_string(),
                output_path: "".to_string(),
                module_id: None,
            },
            &ManifestData::Application(&data),
            &ignore_files
                .iter()
                .map(|ignore_file| ignore_file.to_string())
                .collect::<Vec<String>>(),
            &ignore_dirs,
            &preserve_files
                .iter()
                .map(|preserve_file| preserve_file.to_string())
                .collect::<Vec<String>>(),
            dryrun,
        )?);

        use_generated_sdk_mode_for_init(&origin_path, &data, &mut rendered_templates)?;

        write_rendered_templates(&rendered_templates, dryrun, &mut stdout)
            .with_context(|| "Failed to write application files")?;
        if !dryrun {
            crate::core::forklaunch_state::write_framework(&origin_path, &framework_dependencies)?;
        }

        additional_projects_dirs
            .into_iter()
            .try_for_each(|template_dir| {
                generate_symlinks(
                    Some(&Path::new(&application_path)),
                    &Path::new(&application_path).join(&template_dir.output_path),
                    &mut data,
                    dryrun,
                )
            })?;

        if !dryrun {
            rust_project::adopt_typescript_image(&origin_path)?;
            if data.projects.iter().any(|project| {
                project.name == "iam"
                    && matches!(
                        project.variant.as_deref(),
                        Some("iam-base" | "iam-better-auth")
                    )
            }) {
                crate::sdk::typescript_build::prepare_default_service(
                    &origin_path,
                    "iam",
                    &data.runtime,
                    true,
                )?;
                crate::init::rust_project::refresh_mixed_images(&origin_path)?;
            }
            // After the image and package-manager pin exist, so CI uses both.
            reconcile_github_configs(&origin_path)
                .with_context(|| "Failed to generate GitHub config files")?;
            log_ok!(stdout, "{} initialized successfully!", name);
            write!(
                stdout,
                "{}",
                next_steps(&origin_path, &generation_path, &data.runtime)
            )?;
            format_code(&Path::new(&application_path), &data.runtime.parse()?);
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn application_needs_no_language_or_sdk_choice() {
        let matches = ApplicationCommand::new()
            .command()
            .version("test")
            .try_get_matches_from(["application", "example"])
            .unwrap();
        assert_eq!(
            rust_project::sdk_targets_from_matches(&matches),
            ["typescript", "rust"]
        );
        assert!(matches.get_one::<String>("modules-path").is_none());
        for source in ["src", "src/modules", "modules"] {
            assert!(
                ApplicationCommand::new()
                    .command()
                    .version("test")
                    .try_get_matches_from(["application", "example", "--modules-path", source])
                    .is_ok()
            );
        }
        let help = ApplicationCommand::new()
            .command()
            .version("test")
            .render_long_help()
            .to_string();
        assert!(!help.contains("--language"));
        assert!(!help.contains("--sdk-targets"));
    }

    #[test]
    fn framework_dependency_choice_needs_no_application_language() {
        let command = || ApplicationCommand::new().command().version("test");
        let matches = command()
            .try_get_matches_from(["application", "example", "--framework-version", "0.1.0"])
            .unwrap();
        let config = rust_project::dependencies::configuration(&matches).unwrap();
        assert_eq!(config["version"].as_str(), Some("0.1.0"));
        assert!(config["blueprint_version"].as_str().is_some());
        let invalid = command()
            .try_get_matches_from(["application", "example", "--framework-version", "latest"])
            .unwrap();
        assert!(rust_project::dependencies::configuration(&invalid).is_err());
        assert!(
            command()
                .try_get_matches_from([
                    "application",
                    "example",
                    "--framework-version",
                    "0.1.0",
                    "--framework-path",
                    "."
                ])
                .is_err()
        );
        let default = command()
            .try_get_matches_from(["application", "example"])
            .unwrap();
        assert!(
            rust_project::dependencies::configuration(&default).unwrap()["version"]
                .as_str()
                .is_some()
        );
    }

    #[test]
    fn application_rejects_presets() {
        let error = ApplicationCommand::new()
            .command()
            .version("test")
            .try_get_matches_from(["application", "notes", "--preset", "fieldnotes"])
            .unwrap_err();
        assert_eq!(error.kind(), clap::error::ErrorKind::UnknownArgument);
    }

    fn build_command() -> Command {
        Command::new("application")
            .arg(Arg::new("name"))
            .arg(
                Arg::new("modules")
                    .short('m')
                    .long("modules")
                    .num_args(0..)
                    .action(ArgAction::Append),
            )
            .arg(
                Arg::new("dryrun")
                    .short('n')
                    .long("dryrun")
                    .action(ArgAction::SetTrue),
            )
    }

    #[test]
    fn modules_prompt_needed_when_name_provided_without_modules_flag() {
        let cmd = build_command();
        let matches = cmd
            .try_get_matches_from(vec!["application", "my-app"])
            .unwrap();
        // With only a positional name arg, modules should not be present — prompt is needed
        assert!(matches.get_many::<String>("modules").is_none());
    }

    #[test]
    fn modules_prompt_not_needed_when_modules_flag_provided() {
        let cmd = build_command();
        let matches = cmd
            .try_get_matches_from(vec!["application", "my-app", "-m", "iam-base"])
            .unwrap();
        // With -m flag, modules should be present — no prompt needed
        assert!(matches.get_many::<String>("modules").is_some());
    }

    #[test]
    fn modules_prompt_needed_with_dryrun_and_no_modules() {
        let cmd = build_command();
        let matches = cmd
            .try_get_matches_from(vec!["application", "my-app", "--dryrun"])
            .unwrap();
        assert!(matches.get_many::<String>("modules").is_none());
    }

    #[test]
    fn old_condition_was_wrong_with_name_arg() {
        // This test documents the bug: the old condition `matches.ids().all(|id| id == "dryrun")`
        // returned false when a positional "name" arg was provided, skipping the module prompt.
        let cmd = build_command();
        let matches = cmd
            .try_get_matches_from(vec!["application", "my-app"])
            .unwrap();
        // Old condition would have been false (because "name" id is present), incorrectly
        // skipping the prompt. The new condition correctly checks for modules absence.
        let old_condition = matches.ids().all(|id| id == "dryrun");
        let new_condition = matches.get_many::<String>("modules").is_none();
        assert!(
            !old_condition,
            "old condition incorrectly returns false with name arg"
        );
        assert!(
            new_condition,
            "new condition correctly identifies modules prompt is needed"
        );
    }
}

#[cfg(test)]
mod next_steps_tests {
    use super::*;

    /// The trap this exists to prevent: `pnpm install` at the application root,
    /// which fails in a way that reads as a broken scaffold.
    #[test]
    fn names_both_roots_and_the_failure_they_cause() {
        let out = next_steps(
            Path::new("/tmp/my-app"),
            Path::new("/tmp/my-app/src/modules"),
            "node",
        );
        assert!(out.contains("/tmp/my-app"), "{out}");
        assert!(out.contains("/tmp/my-app/src/modules"), "{out}");
        assert!(out.contains("forklaunch commands run here"), "{out}");
        assert!(out.contains("pnpm commands run here"), "{out}");
        assert!(out.contains("wrong directory"), "{out}");
    }

    #[test]
    fn pnpm_apps_get_the_corepack_fix_and_bun_apps_do_not() {
        let node = next_steps(Path::new("/tmp/a"), Path::new("/tmp/a"), "node");
        assert!(node.contains("npm i -g corepack@latest"), "{node}");
        assert!(node.contains(crate::constants::PNPM_VERSION), "{node}");
        let bun = next_steps(Path::new("/tmp/a"), Path::new("/tmp/a"), "bun");
        assert!(!bun.contains("corepack"), "{bun}");
    }

    #[test]
    fn names_the_runtimes_own_package_manager() {
        let bun = next_steps(Path::new("/tmp/a"), Path::new("/tmp/a/modules"), "bun");
        assert!(bun.contains("bun install"), "{bun}");
        assert!(!bun.contains("pnpm"), "{bun}");
    }

    /// With no modules path the two roots coincide. Warning about a distinction
    /// the user does not have would be noise, and worse, confusing.
    #[test]
    fn says_nothing_about_two_roots_when_there_is_only_one() {
        let out = next_steps(Path::new("/tmp/a"), Path::new("/tmp/a"), "node");
        assert!(!out.contains("Two directories"), "{out}");
        assert!(!out.contains("wrong directory"), "{out}");
        assert!(out.contains("pnpm install"), "{out}");
    }
}
