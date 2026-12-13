//! Local, private TypeScript packages. These are not deployed services.

use std::{
    fs::{self, File},
    io::{self, Write},
    path::Path,
};

use anyhow::{Context, Result, ensure};
use clap::{Arg, ArgAction, ArgMatches, Command};
use serde_json::json;

use super::agent::AGENT_VARIANT;
use crate::{
    CliCommand,
    core::{
        command::command, manifest::ProjectType, name::validate_name, validate::require_manifest,
    },
};

#[derive(Clone, Copy)]
pub(super) enum Integration {
    Sdk,
    Mcp,
}

impl CliCommand for Integration {
    fn command(&self) -> Command {
        let starter = match self {
            Self::Sdk => command(
                "sdk",
                "Create a private TypeScript client package for an app service",
            ),
            Self::Mcp => command(
                "mcp",
                "Create a private, opt-in stdio MCP server with no tools registered",
            ),
        };
        starter
            .arg(
                Arg::new("name")
                    .required(true)
                    .help("New package directory at the application root"),
            )
            .arg(
                Arg::new("service")
                    .short('s')
                    .long("service")
                    .required(true)
                    .help("Registered application service"),
            )
            .arg(
                Arg::new("base_path")
                    .short('p')
                    .long("path")
                    .help("Existing application directory"),
            )
            .arg(
                Arg::new("language")
                    .long("language")
                    .value_parser(["typescript"])
                    .default_value("typescript"),
            )
            .arg(
                Arg::new("dryrun")
                    .short('n')
                    .long("dryrun")
                    .visible_alias("dry-run")
                    .action(ArgAction::SetTrue)
                    .help("Preview files without writing them"),
            )
    }

    fn handler(&self, matches: &ArgMatches) -> Result<()> {
        let name = matches
            .get_one::<String>("name")
            .context("Missing package name")?;
        let service = matches
            .get_one::<String>("service")
            .context("Missing service")?;
        if let Some(path) = matches.get_one::<String>("base_path") {
            ensure!(
                Path::new(path).is_dir(),
                "Expected an existing application directory"
            );
        }
        let (root, manifest) = require_manifest(matches)?;
        ensure!(
            manifest.projects.iter().any(|project| {
                project.name == *service
                    && matches!(project.r#type, ProjectType::Service)
                    && project.variant.as_deref() != Some(AGENT_VARIANT)
            }),
            "Choose a registered application service with --service"
        );
        ensure!(
            !manifest
                .projects
                .iter()
                .any(|project| project.name.eq_ignore_ascii_case(name)),
            "A project already uses that name"
        );
        self.create(&root, name, service, matches.get_flag("dryrun"))
    }
}

impl Integration {
    fn create(self, root: &Path, name: &str, service: &str, dry_run: bool) -> Result<()> {
        ensure!(
            validate_name(name)
                && name.is_ascii()
                && !name.bytes().any(|c| c.is_ascii_uppercase())
                && name.len() <= 214
                && name != "node_modules",
            "Use a lowercase package name starting with a letter, followed by letters, digits, '-' or '_'"
        );
        ensure!(
            service.is_ascii() && validate_name(service),
            "Invalid service name"
        );
        let destination = root.join(name);
        ensure!(
            matches!(destination.symlink_metadata(), Err(error) if error.kind() == io::ErrorKind::NotFound),
            "Choose a new directory. Cannot create {} without risking existing files",
            destination.display()
        );
        let files = self.files(name, service)?;
        if !dry_run {
            write_new_package(&destination, &files)?;
        }
        let action = if dry_run { "Would create" } else { "Created" };
        for (file, _) in files {
            println!("{action} {}", destination.join(file).display());
        }
        Ok(())
    }

    fn files(self, name: &str, service: &str) -> Result<Vec<(&'static str, String)>> {
        let mut package = json!({
            "name": name, "version": "0.1.0", "private": true, "type": "module",
            "exports": { ".": { "types": "./dist/index.d.ts", "import": "./dist/index.js" } },
            "scripts": { "build": "tsc -p tsconfig.json", "test": "tsc -p tsconfig.json && node --test smoke.test.mjs" },
            "devDependencies": { "typescript": "7.0.2" }
        });
        let (source, readme, smoke_test) = match self {
            Self::Sdk => (
                include_str!("integration/sdk.ts.txt"),
                include_str!("integration/sdk.md"),
                include_str!("integration/sdk.test.mjs.txt"),
            ),
            Self::Mcp => {
                package["scripts"]["stdio"] = json!("node dist/stdio.js");
                package["dependencies"] =
                    json!({ "@modelcontextprotocol/sdk": "1.32.2", "zod": "4.6.7" });
                (
                    include_str!("integration/mcp.ts.txt"),
                    include_str!("integration/mcp.md"),
                    include_str!("integration/mcp.test.mjs.txt"),
                )
            }
        };
        let render = |text: &str| {
            text.replace("{{name}}", name)
                .replace("{{service}}", service)
        };
        let mut files = vec![
            (
                "package.json",
                serde_json::to_string_pretty(&package)? + "\n",
            ),
            (
                "tsconfig.json",
                include_str!("integration/tsconfig.json").to_owned(),
            ),
            ("index.ts", render(source)),
            ("smoke.test.mjs", render(smoke_test)),
            ("README.md", render(readme)),
            (".gitignore", "dist/\nnode_modules/\n".to_owned()),
        ];
        if matches!(self, Self::Mcp) {
            files.push((
                "stdio.ts",
                include_str!("integration/stdio.ts.txt").to_owned(),
            ));
        }
        Ok(files)
    }
}

// Reserve the new directory before writing. A concurrent invocation cannot overwrite
// the winner. On failure, remove only files this invocation created.
fn write_new_package(destination: &Path, files: &[(&str, String)]) -> io::Result<()> {
    fs::create_dir(destination)?;
    let mut created = Vec::new();
    for (name, contents) in files {
        let path = destination.join(name);
        let write = File::create_new(&path).and_then(|mut file| {
            created.push(path);
            file.write_all(contents.as_bytes())
        });
        if let Err(error) = write {
            for path in created {
                let _ = fs::remove_file(path);
            }
            let _ = fs::remove_dir(destination);
            return Err(error);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starters_are_private_and_preserve_user_edits() -> Result<()> {
        for starter in [Integration::Sdk, Integration::Mcp] {
            let root = tempfile::tempdir()?;
            let out = root.path().join("example");
            starter.create(root.path(), "example", "billing", true)?;
            assert!(!out.exists());
            starter.create(root.path(), "example", "billing", false)?;
            let package: serde_json::Value =
                serde_json::from_slice(&fs::read(out.join("package.json"))?)?;
            assert_eq!(package["private"], true);
            assert_eq!(
                out.join("stdio.ts").exists(),
                matches!(starter, Integration::Mcp)
            );
            fs::write(out.join("index.ts"), "local changes")?;
            assert!(
                starter
                    .create(root.path(), "example", "billing", false)
                    .is_err()
            );
            assert_eq!(fs::read_to_string(out.join("index.ts"))?, "local changes");
        }
        Ok(())
    }

    #[test]
    fn invalid_inputs_and_invalid_writes_leave_no_package() -> Result<()> {
        let root = tempfile::tempdir()?;
        for name in [
            "../escape",
            "nested/path",
            ".git",
            "node_modules",
            "Bad Name",
        ] {
            assert!(
                Integration::Sdk
                    .create(root.path(), name, "billing", false)
                    .is_err()
            );
        }
        assert!(
            Integration::Mcp
                .create(root.path(), "tools", "bad'input", false)
                .is_err()
        );
        let out = root.path().join("example");
        let files = [("index.ts", String::new()), ("index.ts", String::new())];
        assert!(write_new_package(&out, &files).is_err());
        assert_eq!(fs::read_dir(root.path())?.count(), 0);
        Ok(())
    }
}
