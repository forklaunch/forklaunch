use std::{collections::HashMap, fs::read_to_string, io::Write, path::Path};

use anyhow::{Context, Result};
use clap::{Arg, ArgAction, ArgMatches, Command};
use convert_case::{Case, Casing};
use rustyline::{Editor, history::DefaultHistory};
use serde_json::to_string_pretty;
use termcolor::{ColorChoice, StandardStream, WriteColor};
use toml::from_str;

use super::rust_project;
use crate::{
    CliCommand,
    constants::{
        Database, ERROR_FAILED_TO_ADD_BASE_ENTITY_TO_CORE,
        ERROR_FAILED_TO_ADD_PROJECT_METADATA_TO_DOCKER_COMPOSE,
        ERROR_FAILED_TO_ADD_PROJECT_METADATA_TO_MANIFEST,
        ERROR_FAILED_TO_ADD_PROJECT_METADATA_TO_PACKAGE_JSON,
        ERROR_FAILED_TO_ADD_PROJECT_METADATA_TO_PNPM_WORKSPACE,
        ERROR_FAILED_TO_ADD_SERVICE_METADATA_TO_ARTIFACTS, ERROR_FAILED_TO_CREATE_GITIGNORE,
        ERROR_FAILED_TO_CREATE_PACKAGE_JSON, ERROR_FAILED_TO_CREATE_SYMLINKS,
        ERROR_FAILED_TO_CREATE_TSCONFIG, ERROR_FAILED_TO_PARSE_MANIFEST,
        ERROR_FAILED_TO_READ_MANIFEST, ERROR_FAILED_TO_UPDATE_DOCKERFILE,
        ERROR_FAILED_TO_WRITE_SERVICE_FILES, Infrastructure, Runtime, TestFramework,
    },
    core::{
        base_path::{RequiredLocation, find_app_root_path, prompt_base_path},
        client_sdk::{add_project_to_client_sdk, regenerate_client_sdk_compliance},
        command::command,
        database::{
            add_base_entity_to_core, get_database_port, get_db_driver, is_in_memory_database,
        },
        docker::{add_service_definition_to_docker_compose, update_dockerfile_contents},
        format::format_code,
        gitignore::generate_gitignore,
        manifest::{
            ApplicationInitializationMetadata, InitializableManifestConfig,
            InitializableManifestConfigMetadata, ManifestData, ProjectType, ResourceInventory,
            add_project_definition_to_manifest, application::ApplicationManifestData,
            service::ServiceManifestData,
        },
        name::validate_name,
        package_json::{
            add_project_definition_to_package_json,
            package_json_constants::{
                AJV_VERSION, ANTHROPIC_SDK_VERSION, APP_BILLING_VERSION, APP_CORE_VERSION,
                APP_IAM_VERSION, APP_MONITORING_VERSION, BETTER_AUTH_MIKRO_ORM_VERSION,
                BETTER_AUTH_VERSION, BETTER_SQLITE3_VERSION, BILLING_BASE_VERSION,
                BILLING_INTERFACES_VERSION, BILLING_STRIPE_VERSION, BIOME_VERSION,
                CAC_BASE_VERSION, CAC_INTERFACES_VERSION, COMMON_VERSION, CORE_VERSION,
                DOTENV_VERSION, ECOMMERCE_BASE_VERSION, ECOMMERCE_INTERFACES_VERSION,
                ECOMMERCE_PAYPAL_VERSION, ECOMMERCE_STRIPE_VERSION, ESLINT_VERSION,
                EXPRESS_VERSION, HYPER_EXPRESS_VERSION, IAM_BASE_VERSION, IAM_INTERFACES_VERSION,
                INFRASTRUCTURE_REDIS_VERSION, INFRASTRUCTURE_S3_VERSION, INTERNAL_VERSION,
                IOREDIS_VERSION, JOSE_VERSION, MESSAGING_BASE_VERSION,
                MESSAGING_INTERFACES_VERSION, MESSAGING_TWILIO_VERSION, MIKRO_ORM_CLI_VERSION,
                MIKRO_ORM_CORE_VERSION, MIKRO_ORM_DATABASE_VERSION, MIKRO_ORM_MIGRATIONS_VERSION,
                MIKRO_ORM_SEEDER_VERSION, MLSE_BASE_VERSION, MLSE_INTERFACES_VERSION,
                NOBLE_HASHES_VERSION, OPENTELEMETRY_API_VERSION, OXLINT_TSGOLINT_VERSION,
                OXLINT_VERSION, PINO_VERSION, PRETTIER_VERSION, PROJECT_BUILD_SCRIPT,
                PROJECT_DOCS_SCRIPT, PROJECT_SEED_SCRIPT, SQLITE3_VERSION, STRIPE_VERSION,
                TESTING_VERSION, TSX_VERSION, TYPEBOX_VERSION, TYPEDOC_VERSION,
                TYPES_EXPRESS_SERVE_STATIC_CORE_VERSION, TYPES_EXPRESS_VERSION, TYPES_JEST_VERSION,
                TYPES_QS_VERSION, TYPES_UUID_VERSION, TYPESCRIPT_ESLINT_VERSION,
                UNIVERSAL_SDK_VERSION, UUID_VERSION, UWEBSOCKETS_VERSION, VALIDATOR_VERSION,
                WORKER_INTERFACES_VERSION, WORKER_REDIS_VERSION, ZOD_VERSION,
                project_cac_refresh_code_sets_script, project_clean_script,
                project_dev_local_script, project_dev_local_worker_script,
                project_dev_server_script, project_dev_worker_client_script, project_format_script,
                project_import_better_auth_script, project_lint_fix_script, project_lint_script,
                project_migrate_script, project_mlse_scripts, project_retention_enforce_script,
                project_start_server_script, project_start_worker_script, project_test_script,
                project_up_latest_script,
            },
            project_package_json::{
                MIKRO_ORM_CONFIG_PATHS, ProjectDependencies, ProjectDevDependencies,
                ProjectMikroOrm, ProjectPackageJson, ProjectScripts,
            },
            update_application_package_json,
        },
        pnpm_workspace::add_project_definition_to_pnpm_workspace,
        rendered_template::{RenderedTemplate, RenderedTemplatesCache, write_rendered_templates},
        symlinks::generate_symlinks,
        template::{PathIO, generate_with_template},
        tsconfig::{add_project_to_modules_tsconfig, generate_project_tsconfig},
    },
    prompt::{
        ArrayCompleter, prompt_comma_separated_list, prompt_with_validation,
        prompt_without_validation,
    },
};

pub(crate) fn generate_basic_service(
    service_name: &String,
    base_path: &Path,
    app_root_path: &Path,
    manifest_data: &mut ServiceManifestData,
    variant: Option<String>,
    stdout: &mut StandardStream,
    dryrun: bool,
) -> Result<()> {
    let output_path = base_path.join(service_name);
    let template_dir = PathIO {
        input_path: Path::new("project")
            .join("service")
            .to_string_lossy()
            .to_string(),
        output_path: output_path.to_string_lossy().to_string(),
        module_id: None,
    };

    let mut ignore_files = vec![];
    if !manifest_data.is_database_enabled {
        ignore_files.push("enforce-retention.ts".to_string());
        ignore_files.push("mikro-orm.config.ts".to_string());
    }
    if !manifest_data.is_database_enabled || !manifest_data.is_iam_configured {
        ignore_files.push("compliance.controller.ts".to_string());
        ignore_files.push("compliance.routes.ts".to_string());
        ignore_files.push("compliance.contract.ts".to_string());
    }
    let mut ignore_dirs = if !manifest_data.with_mappers {
        vec!["mappers".to_string()]
    } else {
        vec![]
    };
    // A service with no database has no entities, seeders or seed data.
    if !manifest_data.is_database_enabled {
        ignore_dirs.push("persistence".to_string());
    }
    let preserve_files = vec![];

    let mut rendered_templates = generate_with_template(
        None,
        &template_dir,
        &ManifestData::Service(&manifest_data),
        &ignore_files,
        &ignore_dirs,
        &preserve_files,
        dryrun,
    )?;

    rendered_templates.push(generate_service_package_json(
        manifest_data,
        &output_path,
        None,
        None,
        None,
        None,
        None,
    )?);

    rendered_templates.extend(
        generate_project_tsconfig(&output_path, Some(&["express", "qs"]))
            .with_context(|| ERROR_FAILED_TO_CREATE_TSCONFIG)?,
    );

    rendered_templates.extend(
        generate_gitignore(&output_path).with_context(|| ERROR_FAILED_TO_CREATE_GITIGNORE)?,
    );

    rendered_templates.extend(
        add_service_to_artifacts(manifest_data, variant, base_path, app_root_path)
            .with_context(|| ERROR_FAILED_TO_ADD_SERVICE_METADATA_TO_ARTIFACTS)?,
    );

    if manifest_data.is_database_enabled {
        rendered_templates.extend(
            add_base_entity_to_core(&ManifestData::Service(manifest_data), base_path)
                .with_context(|| ERROR_FAILED_TO_ADD_BASE_ENTITY_TO_CORE)?,
        );
    }

    // The per-workspace Dockerfile gets the native build tools in-memory
    // databases need. A generated shared image at the application root
    // replaces it (and installs them already), so there may be none here.
    if manifest_data.is_in_memory_database && base_path.join("Dockerfile").is_file() {
        rendered_templates.push(RenderedTemplate {
            path: base_path.join("Dockerfile"),
            content: update_dockerfile_contents(
                &read_to_string(base_path.join("Dockerfile"))?,
                &manifest_data.runtime.parse()?,
                manifest_data.is_in_memory_database,
            )?,
            context: Some(ERROR_FAILED_TO_UPDATE_DOCKERFILE.to_string()),
        });
    }

    let mut rendered_templates_cache = RenderedTemplatesCache::new();
    for template in rendered_templates {
        rendered_templates_cache.insert(template.path.to_string_lossy().to_string(), template);
    }

    add_project_to_client_sdk(
        &mut rendered_templates_cache,
        &base_path,
        &manifest_data.app_name,
        &manifest_data.service_name,
        None,
    )?;

    regenerate_client_sdk_compliance(
        &mut rendered_templates_cache,
        &base_path,
        &manifest_data.projects,
    )?;

    let tsconfig_template = add_project_to_modules_tsconfig(base_path, &manifest_data.service_name)
        .with_context(|| "Failed to add service to modules tsconfig.json")?;
    rendered_templates_cache.insert(
        tsconfig_template.path.to_string_lossy().to_string(),
        tsconfig_template,
    );

    let rendered_templates: Vec<_> = rendered_templates_cache
        .drain()
        .map(|(_, template)| template)
        .collect();

    write_rendered_templates(&rendered_templates, dryrun, stdout)
        .with_context(|| ERROR_FAILED_TO_WRITE_SERVICE_FILES)?;

    generate_symlinks(
        Some(base_path),
        &Path::new(&template_dir.output_path),
        manifest_data,
        dryrun,
    )
    .with_context(|| ERROR_FAILED_TO_CREATE_SYMLINKS)?;

    Ok(())
}

/// Service manifest data for a new service in this app. Shared with `init agent`,
/// which scaffolds an agent as a service with the "agent" variant.
pub(crate) fn service_manifest_data(
    manifest_data: &ApplicationManifestData,
    base_path: &Path,
    service_name: &String,
    description: &String,
    database: Option<&Database>,
    infrastructure: &[Infrastructure],
    with_mappers: bool,
) -> ServiceManifestData {
    let is_database_enabled = database.is_some();
    // Without a database the per-database fields describe nothing; the
    // templates read them only under `is_database_enabled`.
    let database = database.cloned().unwrap_or(Database::PostgreSQL);
    ServiceManifestData {
        // Common fields from ApplicationManifestData
        language: manifest_data.language.clone(),
        application_language: manifest_data.application_language.clone(),
        sdk_targets: manifest_data.sdk_targets.clone(),
        cargo_workspace: manifest_data.cargo_workspace.clone(),
        contract_artifact_path: manifest_data.contract_artifact_path.clone(),
        openapi_path: manifest_data.openapi_path.clone(),
        asyncapi_path: manifest_data.asyncapi_path.clone(),
        id: manifest_data.id.clone(),
        app_name: manifest_data.app_name.clone(),
        modules_path: manifest_data.modules_path.clone(),
        docker_compose_path: manifest_data.docker_compose_path.clone(),
        dockerfile: manifest_data.dockerfile.clone(),
        git_repository: manifest_data.git_repository.clone(),
        camel_case_app_name: manifest_data.camel_case_app_name.clone(),
        pascal_case_app_name: manifest_data.pascal_case_app_name.clone(),
        kebab_case_app_name: manifest_data.kebab_case_app_name.clone(),
        title_case_app_name: manifest_data.title_case_app_name.clone(),
        app_description: manifest_data.app_description.clone(),
        author: manifest_data.author.clone(),
        cli_version: manifest_data.cli_version.clone(),
        formatter: manifest_data.formatter.clone(),
        linter: manifest_data.linter.clone(),
        validator: manifest_data.validator.clone(),
        runtime: manifest_data.runtime.clone(),
        test_framework: manifest_data.test_framework.clone(),
        projects: manifest_data.projects.clone(),
        http_framework: manifest_data.http_framework.clone(),
        license: manifest_data.license.clone(),
        project_peer_topology: manifest_data.project_peer_topology.clone(),
        is_biome: manifest_data.is_biome,
        is_eslint: manifest_data.is_eslint,
        is_oxlint: manifest_data.is_oxlint,
        is_prettier: manifest_data.is_prettier,
        is_express: manifest_data.is_express,
        is_hyper_express: manifest_data.is_hyper_express,
        is_zod: manifest_data.is_zod,
        is_typebox: manifest_data.is_typebox,
        is_bun: manifest_data.is_bun,
        is_node: manifest_data.is_node,
        is_vitest: manifest_data.is_vitest,
        is_jest: manifest_data.is_jest,

        service_name: service_name.clone(),
        service_path: service_name.clone(),
        camel_case_name: service_name.to_case(Case::Camel),
        snake_case_name: service_name.to_case(Case::Snake),
        pascal_case_name: service_name.to_case(Case::Pascal),
        kebab_case_name: service_name.to_case(Case::Kebab),
        title_case_name: service_name.to_case(Case::Title),
        description: description.clone(),
        database: if is_database_enabled {
            database.to_string()
        } else {
            NO_DATABASE.to_string()
        },
        database_port: get_database_port(&database).filter(|_| is_database_enabled),
        db_driver: get_db_driver(&database),

        is_mongo: is_database_enabled && database == Database::MongoDB,
        is_postgres: is_database_enabled && database == Database::PostgreSQL,
        is_sqlite: is_database_enabled && database == Database::SQLite,
        is_mysql: is_database_enabled && database == Database::MySQL,
        is_mariadb: is_database_enabled && database == Database::MariaDB,
        is_better_sqlite: is_database_enabled && database == Database::BetterSQLite,
        is_libsql: is_database_enabled && database == Database::LibSQL,
        is_mssql: is_database_enabled && database == Database::MsSQL,
        is_in_memory_database: is_database_enabled && is_in_memory_database(&database),

        is_iam: false,
        is_billing: false,
        is_messaging: false,
        is_cac: false,
        is_mlse: false,
        is_cache_enabled: infrastructure.contains(&Infrastructure::Redis),
        platform_application_id: manifest_data.platform_application_id.clone(),
        platform_organization_id: manifest_data.platform_organization_id.clone(),
        framework: manifest_data.framework.clone(),
        compliance: manifest_data.compliance.clone(),
        is_s3_enabled: infrastructure.contains(&Infrastructure::S3),
        is_database_enabled,

        is_better_auth: false,
        is_stripe: false,
        is_twilio: false,
        is_ecommerce: false,
        ships_worker: false,

        is_iam_configured: manifest_data.projects.iter().any(|project_entry| {
            if project_entry.name == "iam" {
                return true;
            }
            return false;
        }),

        is_billing_configured: manifest_data.projects.iter().any(|project_entry| {
            if project_entry.name == "billing" {
                return true;
            }
            return false;
        }),

        is_request_cache_needed: infrastructure.contains(&Infrastructure::Redis)
            || manifest_data.projects.iter().any(|project_entry| {
                project_entry.name == "iam" || project_entry.name == "billing"
            }),
        is_type_needed: manifest_data
            .projects
            .iter()
            .any(|project_entry| project_entry.name == "iam" || project_entry.name == "billing"),

        // Generate mappers if --mappers flag is set, or always for billing/IAM
        // variants. Mappers convert to and from entities, so a service with no
        // database has none.
        with_mappers: with_mappers && is_database_enabled,

        iam_secret: None,

        // These will be properly generated when initialized
        generated_better_auth_secret: String::new(),
        // Every service signs and verifies internal requests with the app's
        // HMAC secret; share it with the projects that already have one.
        generated_hmac_secret: crate::core::env_defaults::find_existing_hmac_secret(base_path)
            .unwrap_or_else(|| crate::core::manifest::service::generate_random_secret(32)),
        generated_encryption_key: crate::core::env_defaults::find_existing_encryption_key(
            base_path,
        )
        .unwrap_or_else(|| crate::core::manifest::service::generate_random_secret(32)),
        otel_token: "OtelCollector".to_string(),
    }
}

fn add_service_to_artifacts(
    manifest_data: &mut ServiceManifestData,
    variant: Option<String>,
    base_path: &Path,
    app_root_path: &Path,
) -> Result<Vec<RenderedTemplate>> {
    let docker_compose_buffer =
        add_service_definition_to_docker_compose(manifest_data, app_root_path, None)
            .with_context(|| ERROR_FAILED_TO_ADD_PROJECT_METADATA_TO_DOCKER_COMPOSE)?;

    let forklaunch_manifest_buffer = add_project_definition_to_manifest(
        ProjectType::Service,
        manifest_data,
        variant,
        Some(ResourceInventory {
            database: manifest_data
                .is_database_enabled
                .then(|| manifest_data.database.to_owned()),
            cache: None,
            queue: None,
            object_store: None,
            redis_partition: None,
            capabilities: None,
            voice_flows: None,
            object_store_bucket: None,
            object_store_prefixes: None,
        }),
        Some(vec![manifest_data.service_name.clone()]),
        None,
    )
    .with_context(|| ERROR_FAILED_TO_ADD_PROJECT_METADATA_TO_MANIFEST)?;

    let runtime = manifest_data.runtime.parse()?;

    let mut package_json_buffer: Option<String> = None;
    let mut pnpm_workspace_buffer: Option<String> = None;

    match runtime {
        Runtime::Bun => {
            package_json_buffer = Some(
                add_project_definition_to_package_json(base_path, manifest_data)
                    .with_context(|| ERROR_FAILED_TO_ADD_PROJECT_METADATA_TO_PACKAGE_JSON)?,
            );
        }
        Runtime::Node => {
            pnpm_workspace_buffer = Some(
                add_project_definition_to_pnpm_workspace(base_path, manifest_data)
                    .with_context(|| ERROR_FAILED_TO_ADD_PROJECT_METADATA_TO_PNPM_WORKSPACE)?,
            );
        }
    }

    let mut rendered_templates = Vec::new();

    let docker_compose_path = if let Some(docker_compose_path) = &manifest_data.docker_compose_path
    {
        app_root_path.join(docker_compose_path)
    } else {
        app_root_path.join("docker-compose.yaml")
    };

    rendered_templates.push(RenderedTemplate {
        path: docker_compose_path,
        content: docker_compose_buffer,
        context: Some(ERROR_FAILED_TO_ADD_PROJECT_METADATA_TO_DOCKER_COMPOSE.to_string()),
    });

    rendered_templates.push(RenderedTemplate {
        path: app_root_path.join(".forklaunch").join("manifest.toml"),
        content: forklaunch_manifest_buffer.clone(),
        context: Some(ERROR_FAILED_TO_ADD_PROJECT_METADATA_TO_MANIFEST.to_string()),
    });

    rendered_templates.push(
        update_application_package_json(
            &ManifestData::Service(manifest_data),
            base_path,
            package_json_buffer,
        )?
        .unwrap(),
    );

    if let Some(pnpm_workspace_buffer) = pnpm_workspace_buffer {
        rendered_templates.push(RenderedTemplate {
            path: base_path.join("pnpm-workspace.yaml"),
            content: pnpm_workspace_buffer,
            context: Some(ERROR_FAILED_TO_ADD_PROJECT_METADATA_TO_PNPM_WORKSPACE.to_string()),
        });
    }

    Ok(rendered_templates)
}

/// Dependencies a service needs that have no dedicated `ProjectDependencies`
/// field.
fn service_additional_deps(
    is_mlse: bool,
    is_better_auth: bool,
) -> indexmap::IndexMap<String, String> {
    let mut deps = indexmap::IndexMap::new();
    // implementation-mlse-base takes the Anthropic SDK as an optional peer;
    // the mlse app offers LLM_PROVIDER=claude, so it installs the SDK itself
    if is_mlse {
        deps.insert(
            "@anthropic-ai/sdk".to_string(),
            ANTHROPIC_SDK_VERSION.to_string(),
        );
    }
    // iam-better-auth's fipsCrypto util checks pre-FIPS scrypt password
    // hashes with @noble/hashes (node:crypto's scrypt is refused in FIPS mode)
    if is_better_auth {
        deps.insert(
            "@noble/hashes".to_string(),
            NOBLE_HASHES_VERSION.to_string(),
        );
    }
    deps
}

pub(crate) fn generate_service_package_json(
    manifest_data: &ServiceManifestData,
    base_path: &Path,
    dependencies_override: Option<ProjectDependencies>,
    dev_dependencies_override: Option<ProjectDevDependencies>,
    scripts_override: Option<ProjectScripts>,
    main_override: Option<String>,
    types_override: Option<Option<String>>,
) -> Result<RenderedTemplate> {
    let test_framework: Option<TestFramework> =
        if let Some(test_framework) = &manifest_data.test_framework {
            Some(test_framework.parse()?)
        } else {
            None
        };
    // A service created with `--database none` has no ORM, migrations or seed.
    let db = manifest_data.is_database_enabled;
    let package_json_contents = ProjectPackageJson {
        name: Some(format!(
            "@{}/{}",
            manifest_data.kebab_case_app_name, manifest_data.kebab_case_name
        )),
        version: Some("0.1.0".to_string()),
        r#type: Some("module".to_string()),
        description: Some(manifest_data.description.to_string()),
        keywords: Some(vec![]),
        license: Some(manifest_data.license.to_string()),
        author: Some(manifest_data.author.to_string()),
        main: main_override.or_else(|| {
            if manifest_data.is_iam
                || manifest_data.is_billing
                || manifest_data.is_messaging
                || manifest_data.is_cac
                || manifest_data.is_mlse
            {
                Some("./dist/index.js".to_string())
            } else {
                None
            }
        }),
        types: types_override.unwrap_or(
            if manifest_data.is_iam
                || manifest_data.is_billing
                || manifest_data.is_messaging
                || manifest_data.is_cac
                || manifest_data.is_mlse
            {
                Some("./dist/index.d.ts".to_string())
            } else {
                None
            },
        ),
        types_versions: None,
        exports: None,
        scripts: Some(if let Some(scripts) = scripts_override {
            scripts
        } else {
            ProjectScripts {
                build: Some(PROJECT_BUILD_SCRIPT.to_string()),
                clean: Some(project_clean_script(&manifest_data.runtime.parse()?)),
                dev: Some(project_dev_server_script(
                    &manifest_data.runtime.parse()?,
                    manifest_data.database.parse::<Database>().ok(),
                )),
                dev_local: Some(if manifest_data.ships_worker {
                    project_dev_local_worker_script(
                        &manifest_data.runtime.parse()?,
                        manifest_data.database.parse::<Database>().ok(),
                    )
                } else {
                    project_dev_local_script(
                        &manifest_data.runtime.parse()?,
                        manifest_data.database.parse::<Database>().ok(),
                    )
                }),
                test: project_test_script(&manifest_data.runtime.parse()?, &test_framework),
                docs: Some(PROJECT_DOCS_SCRIPT.to_string()),
                format: Some(project_format_script(&manifest_data.formatter.parse()?)),
                lint: Some(project_lint_script(&manifest_data.linter.parse()?)),
                lint_fix: Some(project_lint_fix_script(&manifest_data.linter.parse()?)),
                migrate_create: db.then(|| project_migrate_script("create")),
                migrate_down: db.then(|| project_migrate_script("down")),
                migrate_init: db.then(|| project_migrate_script("init")),
                migrate_up: db.then(|| project_migrate_script("up")),
                seed: if db && !manifest_data.is_mongo {
                    Some(PROJECT_SEED_SCRIPT.to_string())
                } else {
                    None
                },
                start: Some(project_start_server_script(
                    &manifest_data.runtime.parse()?,
                    manifest_data.database.parse::<Database>().ok(),
                )),
                start_server: Some(project_start_server_script(
                    &manifest_data.runtime.parse()?,
                    manifest_data.database.parse::<Database>().ok(),
                )),
                up_latest: project_up_latest_script(&manifest_data.runtime.parse()?),
                retention_enforce: if manifest_data.is_database_enabled {
                    Some(project_retention_enforce_script(
                        &manifest_data.runtime.parse()?,
                    ))
                } else {
                    None
                },
                // A module that ships worker.ts needs a way to run it. Without
                // these the file scaffolds and nothing ever starts it: order
                // events never drain, stock never moves, and nothing errors.
                dev_worker: if manifest_data.ships_worker {
                    Some(project_dev_worker_client_script(
                        &manifest_data.runtime.parse()?,
                    ))
                } else {
                    None
                },
                start_worker: if manifest_data.ships_worker {
                    Some(project_start_worker_script(
                        &manifest_data.runtime.parse()?,
                        manifest_data.database.parse::<Database>().ok(),
                    ))
                } else {
                    None
                },
                additional_scripts: if manifest_data.is_mlse {
                    project_mlse_scripts(&manifest_data.runtime.parse()?)
                        .into_iter()
                        .collect()
                } else if manifest_data.is_cac {
                    HashMap::from([(
                        "code-sets:refresh".to_string(),
                        project_cac_refresh_code_sets_script(&manifest_data.runtime.parse()?),
                    )])
                } else if manifest_data.is_iam && !manifest_data.is_better_auth {
                    HashMap::from([(
                        "import:better-auth".to_string(),
                        project_import_better_auth_script(&manifest_data.runtime.parse()?),
                    )])
                } else {
                    HashMap::new()
                },
                ..Default::default()
            }
        }),
        dependencies: Some(if let Some(dependencies) = dependencies_override {
            dependencies
        } else {
            // Ordinary services import the IAM and billing surfaces from their
            // server.ts, so they depend on those packages. Modules do not:
            // iam, billing, messaging, cac and ecommerce import only core and
            // monitoring. Adding the deps to modules made iam and billing
            // depend on each other, a workspace cycle that pnpm 11 refuses to
            // order (ERR_PNPM_TASK_CYCLE billing#build -> iam#build).
            let is_module = manifest_data.is_iam
                || manifest_data.is_billing
                || manifest_data.is_messaging
                || manifest_data.is_cac
                || manifest_data.is_ecommerce;
            ProjectDependencies {
                app_name: manifest_data.app_name.to_string(),
                databases: manifest_data
                    .database
                    .parse::<Database>()
                    .ok()
                    .filter(|_| db)
                    .into_iter()
                    .collect(),
                app_core: Some(APP_CORE_VERSION.to_string()),
                app_monitoring: Some(APP_MONITORING_VERSION.to_string()),
                app_client_sdk: None,
                app_billing: if !is_module && manifest_data.is_billing_configured {
                    Some(APP_BILLING_VERSION.to_string())
                } else {
                    None
                },
                app_iam: if !is_module && manifest_data.is_iam_configured {
                    Some(APP_IAM_VERSION.to_string())
                } else {
                    None
                },
                forklaunch_better_auth_mikro_orm_fork: if manifest_data.is_better_auth {
                    Some(BETTER_AUTH_MIKRO_ORM_VERSION.to_string())
                } else {
                    None
                },
                forklaunch_common: Some(COMMON_VERSION.to_string()),
                forklaunch_core: Some(CORE_VERSION.to_string()),
                forklaunch_express: if manifest_data.is_express {
                    Some(EXPRESS_VERSION.to_string())
                } else {
                    None
                },
                forklaunch_hyper_express: if manifest_data.is_hyper_express {
                    Some(HYPER_EXPRESS_VERSION.to_string())
                } else {
                    None
                },
                uwebsockets_js: if manifest_data.is_hyper_express {
                    Some(UWEBSOCKETS_VERSION.to_string())
                } else {
                    None
                },
                forklaunch_implementation_billing_base: if manifest_data.is_billing {
                    Some(BILLING_BASE_VERSION.to_string())
                } else {
                    None
                },
                forklaunch_implementation_billing_stripe: if manifest_data.is_stripe {
                    Some(BILLING_STRIPE_VERSION.to_string())
                } else {
                    None
                },
                forklaunch_implementation_ecommerce_base: if manifest_data.is_ecommerce {
                    Some(ECOMMERCE_BASE_VERSION.to_string())
                } else {
                    None
                },
                forklaunch_implementation_ecommerce_stripe: if manifest_data.is_ecommerce {
                    Some(ECOMMERCE_STRIPE_VERSION.to_string())
                } else {
                    None
                },
                forklaunch_implementation_ecommerce_paypal: if manifest_data.is_ecommerce {
                    Some(ECOMMERCE_PAYPAL_VERSION.to_string())
                } else {
                    None
                },
                forklaunch_interfaces_ecommerce: if manifest_data.is_ecommerce {
                    Some(ECOMMERCE_INTERFACES_VERSION.to_string())
                } else {
                    None
                },
                forklaunch_interfaces_billing: if manifest_data.is_billing {
                    Some(BILLING_INTERFACES_VERSION.to_string())
                } else {
                    None
                },
                forklaunch_implementation_iam_base: if manifest_data.is_iam {
                    Some(IAM_BASE_VERSION.to_string())
                } else {
                    None
                },
                // Infrastructure redis needed for cache or when iam/billing is configured
                forklaunch_infrastructure_redis: if manifest_data.is_cache_enabled
                    || manifest_data.is_iam_configured
                    || manifest_data.is_billing_configured
                {
                    Some(INFRASTRUCTURE_REDIS_VERSION.to_string())
                } else {
                    None
                },
                forklaunch_infrastructure_s3: if manifest_data.is_s3_enabled {
                    Some(INFRASTRUCTURE_S3_VERSION.to_string())
                } else {
                    None
                },
                forklaunch_interfaces_iam: if manifest_data.service_name == "iam" {
                    Some(IAM_INTERFACES_VERSION.to_string())
                } else {
                    None
                },
                // Always a direct dependency for messaging modules: the twilio
                // implementation's schema types reference base's SmsMappers, and
                // declaration emit (TS2883) needs it nameable from the app.
                forklaunch_implementation_messaging_base: if manifest_data.is_messaging {
                    Some(MESSAGING_BASE_VERSION.to_string())
                } else {
                    None
                },
                forklaunch_implementation_messaging_twilio: if manifest_data.is_twilio {
                    Some(MESSAGING_TWILIO_VERSION.to_string())
                } else {
                    None
                },
                forklaunch_interfaces_messaging: if manifest_data.is_messaging {
                    Some(MESSAGING_INTERFACES_VERSION.to_string())
                } else {
                    None
                },
                forklaunch_implementation_cac_base: if manifest_data.is_cac {
                    Some(CAC_BASE_VERSION.to_string())
                } else {
                    None
                },
                forklaunch_interfaces_cac: if manifest_data.is_cac {
                    Some(CAC_INTERFACES_VERSION.to_string())
                } else {
                    None
                },
                forklaunch_implementation_mlse_base: if manifest_data.is_mlse {
                    Some(MLSE_BASE_VERSION.to_string())
                } else {
                    None
                },
                forklaunch_interfaces_mlse: if manifest_data.is_mlse {
                    Some(MLSE_INTERFACES_VERSION.to_string())
                } else {
                    None
                },
                forklaunch_implementation_worker_bullmq: None,
                forklaunch_implementation_worker_database: None,
                forklaunch_implementation_worker_kafka: None,
                // Modules that ship a worker (ecommerce's order-event worker,
                // mlse's corpus-ingestion worker) consume a Redis-backed queue,
                // so they need the worker packages even though they are
                // services, not worker projects.
                forklaunch_implementation_worker_redis: if manifest_data.ships_worker {
                    Some(WORKER_REDIS_VERSION.to_string())
                } else {
                    None
                },
                forklaunch_interfaces_worker: if manifest_data.ships_worker {
                    Some(WORKER_INTERFACES_VERSION.to_string())
                } else {
                    None
                },
                forklaunch_internal: Some(INTERNAL_VERSION.to_string()),
                forklaunch_universal_sdk: Some(UNIVERSAL_SDK_VERSION.to_string()),
                forklaunch_validator: Some(VALIDATOR_VERSION.to_string()),
                mikro_orm_core: db.then(|| MIKRO_ORM_CORE_VERSION.to_string()),
                mikro_orm_migrations: db.then(|| MIKRO_ORM_MIGRATIONS_VERSION.to_string()),
                mikro_orm_database: db.then(|| MIKRO_ORM_DATABASE_VERSION.to_string()),
                mikro_orm_reflection: None,
                mikro_orm_seeder: db.then(|| MIKRO_ORM_SEEDER_VERSION.to_string()),
                opentelemetry_api: if manifest_data.is_better_auth {
                    Some(OPENTELEMETRY_API_VERSION.to_string())
                } else {
                    None
                },
                types_express: Some(TYPES_EXPRESS_VERSION.to_string()),
                types_express_serve_static_core: Some(
                    TYPES_EXPRESS_SERVE_STATIC_CORE_VERSION.to_string(),
                ),
                types_qs: Some(TYPES_QS_VERSION.to_string()),
                typebox: if manifest_data.is_typebox {
                    Some(TYPEBOX_VERSION.to_string())
                } else {
                    None
                },
                ajv: Some(AJV_VERSION.to_string()),
                better_auth: if manifest_data.is_better_auth {
                    Some(BETTER_AUTH_VERSION.to_string())
                } else {
                    None
                },
                bullmq: None,
                better_sqlite3: if manifest_data.is_node
                    && manifest_data.is_database_enabled
                    && manifest_data.is_better_sqlite
                {
                    Some(BETTER_SQLITE3_VERSION.to_string())
                } else {
                    None
                },
                dotenv: Some(DOTENV_VERSION.to_string()),
                jose: if manifest_data.is_iam || manifest_data.is_billing || manifest_data.is_cac {
                    Some(JOSE_VERSION.to_string())
                } else {
                    None
                },
                sqlite3: if manifest_data.is_node
                    && manifest_data.is_database_enabled
                    && manifest_data.is_sqlite
                {
                    Some(SQLITE3_VERSION.to_string())
                } else {
                    None
                },
                stripe: if manifest_data.is_stripe || manifest_data.is_ecommerce {
                    Some(STRIPE_VERSION.to_string())
                } else {
                    None
                },
                uuid: Some(UUID_VERSION.to_string()),
                // Better Auth's inferred config type names zod's schema types, so
                // declaration emit needs zod resolvable from the module itself,
                // whichever validator the app uses (TS2883 otherwise).
                zod: if manifest_data.is_zod || manifest_data.is_better_auth {
                    Some(ZOD_VERSION.to_string())
                } else {
                    None
                },
                pino: Some(PINO_VERSION.to_string()),
                ioredis: Some(IOREDIS_VERSION.to_string()),
                additional_deps: service_additional_deps(
                    manifest_data.is_mlse,
                    manifest_data.is_better_auth,
                ),
            }
        }),
        dev_dependencies: Some(if let Some(dev_dependencies) = dev_dependencies_override {
            dev_dependencies
        } else {
            ProjectDevDependencies {
                biome: if manifest_data.is_biome {
                    Some(BIOME_VERSION.to_string())
                } else {
                    None
                },
                eslint: if manifest_data.is_eslint {
                    Some(ESLINT_VERSION.to_string())
                } else {
                    None
                },
                testing: Some(TESTING_VERSION.to_string()),
                eslint_js: if manifest_data.is_eslint {
                    Some(ESLINT_VERSION.to_string())
                } else {
                    None
                },
                mikro_orm_cli: db.then(|| MIKRO_ORM_CLI_VERSION.to_string()),
                oxlint: if manifest_data.is_oxlint {
                    Some(OXLINT_VERSION.to_string())
                } else {
                    None
                },
                oxlint_tsgolint: if manifest_data.is_oxlint {
                    Some(OXLINT_TSGOLINT_VERSION.to_string())
                } else {
                    None
                },
                prettier: if manifest_data.is_prettier {
                    Some(PRETTIER_VERSION.to_string())
                } else {
                    None
                },
                tsx: Some(TSX_VERSION.to_string()),
                typedoc: Some(TYPEDOC_VERSION.to_string()),
                typescript_eslint: Some(TYPESCRIPT_ESLINT_VERSION.to_string()),
                types_jest: Some(TYPES_JEST_VERSION.to_string()),
                types_uuid: Some(TYPES_UUID_VERSION.to_string()),
                types_pino: None,
                types_ioredis: None,
                pino: None,
                ioredis: None,
                additional_deps: indexmap::IndexMap::new(),
            }
        }),
        mikro_orm: db.then(|| ProjectMikroOrm {
            manifest_paths: Some(
                MIKRO_ORM_CONFIG_PATHS
                    .iter()
                    .map(|s| s.to_string())
                    .collect(),
            ),
        }),
        additional_entries: HashMap::new(),
    };
    Ok(RenderedTemplate {
        path: base_path.join("package.json"),
        content: to_string_pretty(&package_json_contents)?,
        context: Some(ERROR_FAILED_TO_CREATE_PACKAGE_JSON.to_string()),
    })
}

#[derive(Debug)]
pub(super) struct ServiceCommand;

impl ServiceCommand {
    pub(super) fn new() -> Self {
        Self {}
    }
}

impl CliCommand for ServiceCommand {
    fn command(&self) -> Command {
        command("service", "Initialize a new service")
            .alias("svc")
            .alias("project")
            .alias("proj")
            .arg(Arg::new("name").help("The name of the service"))
            .arg(
                Arg::new("base_path")
                    .short('p')
                    .long("path")
                    .help("The path to initialize the service in"),
            )
            .arg(
                Arg::new("language")
                    .long("language")
                    .help("Project language to generate")
                    .value_parser(rust_project::PROJECT_LANGUAGE_VARIANTS)
                    .default_value("typescript"),
            )
            .arg(
                Arg::new("database")
                    .short('d')
                    .long("database")
                    .help(
                        "The database to use, or `none` for a service that stores nothing \
                         (a database is a separately billed resource)",
                    )
                    .value_parser(clap::builder::PossibleValuesParser::new(database_choices())),
            )
            .arg(
                Arg::new("infrastructure")
                    .short('i')
                    .long("infrastructure")
                    .help("Add optional infrastructure to the service")
                    .value_parser(Infrastructure::VARIANTS)
                    .num_args(0..)
                    .action(ArgAction::Append),
            )
            .arg(
                Arg::new("description")
                    .short('D')
                    .long("description")
                    .help("The description of the service"),
            )
            .arg(
                Arg::new("mappers")
                    .long("mappers")
                    .help("Generate mapper files for entity/DTO transformation")
                    .action(ArgAction::SetTrue),
            )
            .arg(
                Arg::new("dryrun")
                    .short('n')
                    .long("dryrun")
                    .help("Dry run the command")
                    .action(ArgAction::SetTrue),
            )
    }

    fn handler(&self, matches: &ArgMatches) -> Result<()> {
        if rust_project::uses_rust_generation(matches) {
            return rust_project::generate_rust_service(matches);
        }

        let mut line_editor = Editor::<ArrayCompleter, DefaultHistory>::new()?;
        let mut stdout = StandardStream::stdout(ColorChoice::Always);

        let (app_root_path, _) = find_app_root_path(matches, RequiredLocation::Application)?;
        let manifest_path = app_root_path.join(".forklaunch").join("manifest.toml");
        crate::init::rust_project::preflight_mixed_images(&app_root_path)?;

        let existing_manifest_data = from_str::<ApplicationManifestData>(
            &read_to_string(&manifest_path).with_context(|| ERROR_FAILED_TO_READ_MANIFEST)?,
        )
        .with_context(|| ERROR_FAILED_TO_PARSE_MANIFEST)?;

        let base_path = prompt_base_path(
            &app_root_path,
            &ManifestData::Application(&existing_manifest_data),
            &None,
            &mut line_editor,
            &mut stdout,
            matches,
            0,
        )?;

        let manifest_data = existing_manifest_data.initialize(
            InitializableManifestConfigMetadata::Application(ApplicationInitializationMetadata {
                app_name: existing_manifest_data.app_name.clone(),
                database: None,
            }),
        );

        let service_name = prompt_with_validation(
            &mut line_editor,
            &mut stdout,
            "name",
            matches,
            "service name",
            None,
            |input: &str| validate_name(input) && !manifest_data.app_name.contains(input),
            |_| {
                "Service name cannot be a substring of the application name, and must start with a letter and use only letters, digits, '-' and '_'. Please try again"
                    .to_string()
            },
        )?;

        let database = prompt_database(&mut line_editor, &mut stdout, matches)?;

        let infrastructure: Vec<Infrastructure> = if matches.ids().all(|id| id == "dryrun") {
            prompt_comma_separated_list(
                &mut line_editor,
                "infrastructure",
                matches,
                &Infrastructure::VARIANTS,
                None,
                "additional infrastructure components",
                true,
            )?
            .iter()
            .map(|s| s.parse().unwrap())
            .collect()
        } else {
            vec![]
        };

        let description = prompt_without_validation(
            &mut line_editor,
            &mut stdout,
            "description",
            matches,
            "service description",
            None,
        )?;

        let mut manifest_data = service_manifest_data(
            &manifest_data,
            &base_path,
            &service_name,
            &description,
            database.as_ref(),
            &infrastructure,
            matches.get_flag("mappers"),
        );

        let dryrun = matches.get_flag("dryrun");
        generate_basic_service(
            &service_name,
            &base_path,
            &app_root_path,
            &mut manifest_data,
            None,
            &mut stdout,
            dryrun,
        )
        .with_context(|| "Failed to create service")?;

        if !dryrun {
            crate::sdk::typescript_build::prepare_default_service(
                &app_root_path,
                &service_name,
                &manifest_data.runtime,
                manifest_data.is_iam_configured,
            )?;
            crate::init::rust_project::refresh_mixed_images(&app_root_path)?;
            log_ok!(stdout, "{} initialized successfully!", service_name);
            format_code(&base_path, &manifest_data.runtime.parse()?);
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn better_auth_services_get_noble_hashes() {
        let deps = service_additional_deps(false, true);
        assert_eq!(
            deps.get("@noble/hashes").map(String::as_str),
            Some(NOBLE_HASHES_VERSION)
        );
        assert!(!deps.contains_key("@anthropic-ai/sdk"));
    }

    #[test]
    fn mlse_services_get_the_anthropic_sdk() {
        let deps = service_additional_deps(true, false);
        assert_eq!(
            deps.get("@anthropic-ai/sdk").map(String::as_str),
            Some(ANTHROPIC_SDK_VERSION)
        );
        assert!(!deps.contains_key("@noble/hashes"));
    }

    #[test]
    fn other_services_get_no_additional_deps() {
        assert!(service_additional_deps(false, false).is_empty());
    }
}

/// `--database none`: a service that stores nothing. No ORM, no migrations,
/// no database declared, so a deploy provisions none.
pub(crate) const NO_DATABASE: &str = "none";

/// The `--database` choices for a new project: `none` first, then each
/// database `variants` offers.
pub(crate) fn database_choices_from<'a>(variants: &[&'a str]) -> Vec<&'a str> {
    std::iter::once(NO_DATABASE)
        .chain(variants.iter().copied())
        .collect()
}

/// [`database_choices_from`] every database.
pub(crate) fn database_choices() -> Vec<&'static str> {
    database_choices_from(&Database::VARIANTS)
}

/// Parse a `--database` answer: `None` for `none`.
pub(crate) fn parse_database_choice(answer: &str) -> Result<Option<Database>> {
    if answer == NO_DATABASE {
        return Ok(None);
    }
    Ok(Some(answer.parse()?))
}

/// What to say when `--database` is missing and nobody can be asked: there is
/// no default, because a database is billed on its own.
pub(crate) fn missing_database_error(choices: &[&str]) -> anyhow::Error {
    anyhow::anyhow!(
        "missing --database; choose one of: {}. Use `none` unless it stores data: a database \
         is a separately billed resource",
        choices.join(", ")
    )
}

/// Ask which database a new project uses, from `choices` (`none` among
/// them). No silent default: without a terminal, a missing `--database` is an
/// error that lists the choices.
pub(crate) fn prompt_database_from(
    line_editor: &mut Editor<ArrayCompleter, DefaultHistory>,
    stdout: &mut StandardStream,
    matches: &ArgMatches,
    choices: &[&str],
) -> Result<Option<Database>> {
    if matches.get_one::<String>("database").is_none() {
        if !crate::core::interactive::is_interactive() {
            return Err(missing_database_error(choices));
        }
        writeln!(
            stdout,
            "Pick `none` unless this stores data; a database is a separately billed resource."
        )?;
    }
    let answer = prompt_with_validation(
        line_editor,
        stdout,
        "database",
        matches,
        "database type",
        Some(choices),
        |input| choices.contains(&input),
        |_| "Invalid database type. Please try again".to_string(),
    )?;
    parse_database_choice(&answer)
}

/// [`prompt_database_from`] every database.
pub(crate) fn prompt_database(
    line_editor: &mut Editor<ArrayCompleter, DefaultHistory>,
    stdout: &mut StandardStream,
    matches: &ArgMatches,
) -> Result<Option<Database>> {
    prompt_database_from(line_editor, stdout, matches, &database_choices())
}

#[cfg(test)]
mod database_choice_tests {
    use super::*;

    #[test]
    fn none_is_offered_first_and_parses_to_no_database() {
        let choices = database_choices();
        assert_eq!(choices[0], NO_DATABASE);
        assert!(choices.contains(&"postgresql"));
        assert!(parse_database_choice("none").unwrap().is_none());
        assert_eq!(
            parse_database_choice("postgresql").unwrap(),
            Some(Database::PostgreSQL)
        );
    }

    #[test]
    fn a_missing_database_lists_every_choice_and_the_cost() {
        let message = missing_database_error(&database_choices()).to_string();
        assert!(
            message.starts_with("missing --database; choose one of: none, "),
            "{message}"
        );
        for choice in Database::VARIANTS {
            assert!(message.contains(choice), "{choice} not listed: {message}");
        }
        assert!(message.contains("separately billed"), "{message}");
    }

    #[test]
    fn init_service_requires_database_without_a_terminal() {
        let matches = ServiceCommand::new()
            .command()
            .version("test")
            .try_get_matches_from(["service", "notes", "-D", "Notes"])
            .unwrap();
        let mut editor = Editor::<ArrayCompleter, DefaultHistory>::new().unwrap();
        let mut stdout = StandardStream::stdout(termcolor::ColorChoice::Never);
        // Tests run without a terminal, so nobody can be asked.
        let error = prompt_database(&mut editor, &mut stdout, &matches)
            .unwrap_err()
            .to_string();
        assert!(error.starts_with("missing --database"), "{error}");
    }
}
