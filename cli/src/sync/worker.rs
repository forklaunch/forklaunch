use std::{collections::HashMap, io::Write, path::Path};

use anyhow::{Context, Result, bail};
use clap::ArgMatches;
use rustyline::{Editor, history::DefaultHistory};
use termcolor::{ColorChoice, StandardStream, WriteColor};

use crate::{
    CliCommand,
    constants::ERROR_FAILED_TO_PARSE_MANIFEST,
    core::{
        base_path::{RequiredLocation, find_app_root_path},
        command::command,
        manifest::{ProjectType, application::ApplicationManifestData},
        rendered_template::{RenderedTemplate, RenderedTemplatesCache, write_rendered_templates},
        sync::{
            artifacts::{ArtifactType, ProjectSyncMetadata, sync_project_to_artifacts},
            detection::detect_worker_config,
            resolvers::{
                display_detection_results, resolve_database_config, resolve_description,
                resolve_worker_type,
            },
        },
    },
    init::rust_project::{self, RustProjectKind},
    prompt::{ArrayCompleter, confirmed_by_flag, prompt_for_confirmation},
};

#[derive(Debug)]
pub(crate) struct WorkerSyncCommand;

impl WorkerSyncCommand {
    pub(crate) fn new() -> Self {
        Self {}
    }
}

pub(crate) fn sync_worker_with_cache(
    worker_name: &str,
    app_root_path: &Path,
    manifest_data: &mut ApplicationManifestData,
    matches: &ArgMatches,
    prompts_map: &HashMap<String, HashMap<String, String>>,
    rendered_templates_cache: &mut RenderedTemplatesCache,
    stdout: &mut StandardStream,
) -> Result<()> {
    let modules_path = app_root_path.join(&manifest_data.modules_path);
    let worker_path = modules_path.join(worker_name);

    if !worker_path.exists() {
        use crate::core::sync::artifacts::remove_project_from_artifacts;

        if let Some(project) = manifest_data
            .projects
            .iter()
            .find(|p| p.name == worker_name)
        {
            log_warn!(stdout, "Worker directory not found, but exists in manifest");

            let mut line_editor = Editor::<ArrayCompleter, DefaultHistory>::new()?;
            let should_cleanup = confirmed_by_flag(matches)
                || prompt_for_confirmation(
                    &mut line_editor,
                    &format!("Remove worker '{}' from all artifacts? (y/N) ", worker_name),
                    "--confirm",
                )?;

            if !should_cleanup {
                log_warn!(stdout, "Skipping cleanup");
                bail!("Worker directory not found: {}", worker_path.display());
            }

            writeln!(
                stdout,
                "[INFO] Removing '{}' from artifacts...",
                worker_name
            )?;

            remove_project_from_artifacts(
                rendered_templates_cache,
                manifest_data,
                worker_name,
                project.r#type.clone(),
                &[
                    ArtifactType::Manifest,
                    ArtifactType::DockerCompose,
                    ArtifactType::Runtime,
                    ArtifactType::ClientSdk,
                ],
                app_root_path,
                &modules_path,
                stdout,
            )?;

            log_ok!(stdout, "Removed orphaned worker '{}'", worker_name);
            return Ok(());
        } else {
            log_error!(
                stdout,
                "Worker directory not found: {}",
                worker_path.display()
            );
            bail!("Worker directory not found: {}", worker_path.display());
        }
    }

    let detected = detect_worker_config(&worker_path)?;

    // If project already exists in manifest, update resources if detection found new ones
    if let Some(existing) = manifest_data
        .projects
        .iter_mut()
        .find(|p| p.name == worker_name)
    {
        let mut updated = false;

        // Re-detect database and update if found and not already set
        if existing
            .resources
            .as_ref()
            .and_then(|r| r.database.as_ref())
            .is_none()
        {
            if let Some(db) = &detected.database {
                let resources = existing.resources.get_or_insert_with(|| {
                    crate::core::manifest::ResourceInventory {
                        database: None,
                        cache: None,
                        queue: None,
                        object_store: None,
                        redis_partition: None,
                        capabilities: None,
                        voice_flows: None,
                        object_store_bucket: None,
                        object_store_prefixes: None,
                    }
                });
                resources.database = Some(db.to_string());
                updated = true;
            }
        }

        // Re-detect infrastructure and update if found
        for infra in &detected.infrastructure {
            match infra {
                crate::constants::Infrastructure::Redis => {
                    if existing
                        .resources
                        .as_ref()
                        .and_then(|r| r.cache.as_ref())
                        .is_none()
                    {
                        let resources = existing.resources.get_or_insert_with(|| {
                            crate::core::manifest::ResourceInventory {
                                database: None,
                                cache: None,
                                queue: None,
                                object_store: None,
                                redis_partition: None,
                                capabilities: None,
                                voice_flows: None,
                                object_store_bucket: None,
                                object_store_prefixes: None,
                            }
                        });
                        resources.cache = Some(infra.metadata().id.to_string());
                        updated = true;
                    }
                }
                crate::constants::Infrastructure::S3 => {
                    if existing
                        .resources
                        .as_ref()
                        .and_then(|r| r.object_store.as_ref())
                        .is_none()
                    {
                        let resources = existing.resources.get_or_insert_with(|| {
                            crate::core::manifest::ResourceInventory {
                                database: None,
                                cache: None,
                                queue: None,
                                object_store: None,
                                redis_partition: None,
                                capabilities: None,
                                voice_flows: None,
                                object_store_bucket: None,
                                object_store_prefixes: None,
                            }
                        });
                        resources.object_store = Some(infra.metadata().id.to_string());
                        updated = true;
                    }
                }
            }
        }

        if updated {
            log_ok!(stdout, "Updated resources for worker '{}'", worker_name);
        } else {
            log_ok!(stdout, "Worker '{}' already synced", worker_name);
        }
        return Ok(());
    }

    log_info!(stdout, "Detecting worker configuration from files...");

    display_detection_results(&detected, stdout)?;

    let worker_type = resolve_worker_type(worker_name, &detected, matches, prompts_map, stdout)?;

    // Detect database if detected from code OR if worker type is Database
    let database =
        if detected.database.is_some() || worker_type == crate::constants::WorkerType::Database {
            Some(resolve_database_config(
                worker_name,
                &worker_path,
                &detected,
                matches,
                prompts_map,
                stdout,
            )?)
        } else {
            None
        };

    let description = resolve_description(worker_name, &worker_path, matches, prompts_map, stdout)?;

    let sync_metadata = ProjectSyncMetadata {
        project_type: ProjectType::Worker,
        project_name: worker_name.to_string(),
        description,
        database,
        infrastructure: vec![],
        worker_type: Some(worker_type),
    };

    sync_project_to_artifacts(
        rendered_templates_cache,
        manifest_data,
        &sync_metadata,
        &[
            ArtifactType::Manifest,
            ArtifactType::DockerCompose,
            ArtifactType::Runtime,
            ArtifactType::ModulesTsconfig,
            ArtifactType::ClientSdk,
        ],
        &app_root_path,
        &modules_path,
        stdout,
    )?;

    log_ok!(stdout, "Worker '{}' synced successfully", worker_name);

    Ok(())
}

impl CliCommand for WorkerSyncCommand {
    fn command(&self) -> clap::Command {
        use clap::{Arg, ArgAction};
        command("worker", "Sync a specific worker to application artifacts")
            .arg(
                Arg::new("name")
                    .help("The name of the worker")
                    .required(true),
            )
            .arg(
                Arg::new("base_path")
                    .short('p')
                    .long("path")
                    .help("The application path"),
            )
            .arg(
                Arg::new("confirm")
                    .short('c')
                    .long("confirm")
                    .visible_alias("yes")
                    .action(ArgAction::SetTrue)
                    .help("Remove a project whose directory is gone from every artifact without asking")
            )
            .arg(
                Arg::new("prompts")
                    .short('P')
                    .long("prompts")
                    .help("JSON object with pre-provided answers")
                    .value_name("JSON"),
            )
    }

    fn handler(&self, matches: &ArgMatches) -> Result<()> {
        let worker_name = matches.get_one::<String>("name").unwrap();

        let prompts_map: HashMap<String, HashMap<String, String>> =
            if let Some(prompts_json) = matches.get_one::<String>("prompts") {
                serde_json::from_str(prompts_json).context("Failed to parse prompts JSON")?
            } else {
                HashMap::new()
            };

        let (app_root_path, _) = find_app_root_path(matches, RequiredLocation::Application)?;
        if rust_project::is_rust_project(&app_root_path, worker_name)? {
            let mut stdout = StandardStream::stdout(ColorChoice::Always);
            rust_project::sync_rust_project(&app_root_path, RustProjectKind::Worker, worker_name)?;
            log_ok!(stdout, "Worker '{}' synced successfully", worker_name);
            return Ok(());
        }

        let mut stdout = StandardStream::stdout(ColorChoice::Always);
        let mut rendered_templates_cache = RenderedTemplatesCache::new();
        let manifest_path = app_root_path.join(".forklaunch").join("manifest.toml");
        rendered_templates_cache.get(&manifest_path)?;

        let manifest_template = rendered_templates_cache.get(&manifest_path)?.unwrap();
        let mut manifest_data: ApplicationManifestData =
            toml::from_str(&manifest_template.content).context(ERROR_FAILED_TO_PARSE_MANIFEST)?;

        sync_worker_with_cache(
            worker_name,
            &app_root_path,
            &mut manifest_data,
            matches,
            &prompts_map,
            &mut rendered_templates_cache,
            &mut stdout,
        )?;

        rendered_templates_cache.insert(
            manifest_path.to_string_lossy().to_string(),
            RenderedTemplate {
                path: manifest_path.clone(),
                content: toml::to_string_pretty(&manifest_data)
                    .context("Failed to serialize manifest")?,
                context: Some("Failed to write manifest".to_string()),
            },
        );

        let rendered_templates: Vec<_> = rendered_templates_cache
            .drain()
            .map(|(_, template)| template)
            .collect();

        write_rendered_templates(&rendered_templates, false, &mut stdout)?;

        Ok(())
    }
}
