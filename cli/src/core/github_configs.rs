//! GitHub CI, Dependabot and branch-protection files derived from the languages
//! actually present in an application. Each generated file records the hash of
//! its body; reconciliation rewrites a file only while that hash (or a known
//! earlier generated release) still matches, so customized files are preserved.
use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use ramhorns::{Content, Template};
use serde_json::Value as JsonValue;

use super::{template::get_file_contents, watermark::generate_watermark};
use crate::constants::{BUN_VERSION, NODE_MAJOR};

const OWNERSHIP: &str = "forklaunch-sha256:";
const DEFAULT_RUST_TOOLCHAIN: &str = "1.98.0";
const SMOKE_SCRIPT: &str = ".github/scripts/container-smoke.mjs";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Runtime {
    Node,
    Bun,
}

#[derive(Debug, PartialEq, Eq)]
struct Script {
    directory: String,
    name: &'static str,
}

#[derive(Debug)]
struct JsWorkspace {
    runtime: Runtime,
    directory: String,
    /// A modules directory that is its own pnpm workspace root has its own lockfile.
    nested_install: Option<String>,
    /// The pnpm release `packageManager` pins, if any.
    pinned_pnpm: Option<String>,
    scripts: Vec<Script>,
}

#[derive(Debug)]
struct Shape {
    rust_toolchain: Option<String>,
    js: Option<JsWorkspace>,
    dockerfiles: Vec<String>,
    /// The manifest sets `[compliance.tenancy]` (every application
    /// `forklaunch init` creates from this release on), so CI runs
    /// `forklaunch compliance audit-tenancy` at the pinned CLI version.
    /// Applications created earlier have no such section and no step: adding
    /// it would fail their CI on rules they never ran.
    tenancy_audit: bool,
    /// docker-compose.yaml takes required settings from the git-ignored `.env`
    /// (Rust and mixed applications), so the Docker job writes them first.
    compose_requires_local_values: bool,
}

impl Shape {
    fn jobs(&self) -> Vec<&'static str> {
        let mut jobs = Vec::new();
        if self.rust_toolchain.is_some() {
            jobs.push("Rust");
        }
        if self.js.is_some() {
            jobs.push("TypeScript");
        }
        if !self.dockerfiles.is_empty() {
            jobs.push("Docker");
        }
        jobs
    }
}

fn package_json(path: &Path) -> Option<JsonValue> {
    serde_json::from_str(&fs::read_to_string(path).ok()?).ok()
}

fn has_script(package: &JsonValue, name: &str) -> bool {
    package["scripts"][name].is_string()
}

/// TypeScript libraries every application starts with. They hold no data
/// access of their own.
const SCAFFOLD_LIBRARIES: &[&str] = &["core", "monitoring", "client-sdk"];

/// Whether `audit-tenancy`, which reads TypeScript only, has anything to scan.
/// An application with Rust projects and no TypeScript beyond the scaffold
/// libraries has none. A new application with no projects yet does: its
/// first services are TypeScript unless created with `--language rust`, and
/// creating a Rust project reconciles these files again.
fn has_typescript_code(manifest: &toml::Value) -> bool {
    let projects = manifest
        .get("projects")
        .and_then(toml::Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let is_rust = |project: &toml::Value| {
        project
            .get("metadata")
            .and_then(|metadata| metadata.get("language"))
            .and_then(toml::Value::as_str)
            == Some("rust")
    };
    let is_scaffold = |project: &toml::Value| {
        project
            .get("name")
            .and_then(toml::Value::as_str)
            .is_some_and(|name| SCAFFOLD_LIBRARIES.contains(&name))
    };
    !projects.iter().any(is_rust)
        || projects
            .iter()
            .any(|project| !is_rust(project) && !is_scaffold(project))
}

fn detect(root: &Path) -> Result<Shape> {
    let manifest: toml::Value = toml::from_str(
        &fs::read_to_string(root.join(".forklaunch/manifest.toml"))
            .context("Missing .forklaunch/manifest.toml")?,
    )?;
    let modules = manifest
        .get("modules_path")
        .and_then(toml::Value::as_str)
        .unwrap_or("src")
        .trim_end_matches('/')
        .to_owned();
    let tenancy_audit = manifest
        .get("compliance")
        .and_then(|compliance| compliance.get("tenancy"))
        .is_some()
        && has_typescript_code(&manifest);
    let runtime = match manifest.get("runtime").and_then(toml::Value::as_str) {
        Some("bun") => Runtime::Bun,
        _ => Runtime::Node,
    };

    let rust_toolchain = fs::read_to_string(root.join("Cargo.toml"))
        .ok()
        .and_then(|source| source.parse::<toml::Table>().ok())
        .filter(|cargo| cargo.contains_key("workspace"))
        .map(|_| {
            fs::read_to_string(root.join("rust-toolchain.toml"))
                .ok()
                .and_then(|source| source.parse::<toml::Table>().ok())
                .and_then(|toolchain| {
                    toolchain
                        .get("toolchain")?
                        .get("channel")?
                        .as_str()
                        .map(str::to_owned)
                })
                .unwrap_or_else(|| DEFAULT_RUST_TOOLCHAIN.to_owned())
        });

    // The install root is the workspace that owns the lockfile: the repository
    // root for Rust and mixed applications, the modules directory for
    // TypeScript applications whose root carries no package manifest.
    let root_package = package_json(&root.join("package.json"));
    let root_is_workspace = root_package.as_ref().is_some_and(|package| {
        root.join("pnpm-workspace.yaml").is_file() || package.get("workspaces").is_some()
    });
    let modules_package = package_json(&root.join(&modules).join("package.json"));
    let install = if root_is_workspace {
        root_package.map(|package| (".".to_owned(), package))
    } else {
        modules_package
            .clone()
            .map(|package| (modules.clone(), package))
    };
    let js = install.map(|(directory, package)| {
        let mut scripts = Vec::new();
        if has_script(&package, "build") {
            scripts.push(Script {
                directory: directory.clone(),
                name: "build",
            });
        } else if has_script(&package, "sdk:typecheck") {
            scripts.push(Script {
                directory: directory.clone(),
                name: "sdk:typecheck",
            });
        }
        // Only scripts that exist are invoked, in the directory that defines them.
        for name in ["lint", "test"] {
            if has_script(&package, name) {
                scripts.push(Script {
                    directory: directory.clone(),
                    name,
                });
            } else if directory != modules
                && modules_package
                    .as_ref()
                    .is_some_and(|package| has_script(package, name))
            {
                scripts.push(Script {
                    directory: modules.clone(),
                    name,
                });
            }
        }
        let nested_install = (directory != modules
            && root.join(&modules).join("pnpm-workspace.yaml").is_file())
        .then(|| modules.clone());
        JsWorkspace {
            runtime,
            pinned_pnpm: package["packageManager"]
                .as_str()
                .and_then(|manager| manager.strip_prefix("pnpm@"))
                .map(|version| version.split('+').next().unwrap_or(version).to_owned()),
            directory,
            nested_install,
            scripts,
        }
    });

    let mut dockerfiles = fs::read_dir(root)?
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.path().is_file())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| {
            (name == "Dockerfile" || name.starts_with("Dockerfile."))
                && !name.ends_with(".dockerignore")
        })
        .collect::<Vec<_>>();
    dockerfiles.sort();

    let compose_path = manifest
        .get("docker_compose_path")
        .and_then(toml::Value::as_str)
        .unwrap_or("docker-compose.yaml");
    let compose_requires_local_values =
        fs::read_to_string(root.join(compose_path)).is_ok_and(|compose| {
            regex::Regex::new(r"\$\{[A-Z0-9_]+:\?")
                .expect("fixed pattern")
                .is_match(&compose)
        });

    Ok(Shape {
        rust_toolchain,
        js,
        dockerfiles,
        tenancy_audit,
        compose_requires_local_values,
    })
}

fn rust_setup(toolchain: &str) -> String {
    format!(
        "      - name: Install Rust {toolchain}\n        run: rustup toolchain install {toolchain} --profile minimal --component rustfmt,clippy && rustup default {toolchain}\n      - uses: Swatinem/rust-cache@v2\n"
    )
}

/// Installs the CLI release the manifest pins (`cli_version`).
const INSTALL_PINNED_CLI: &str = r#"      - name: Install the forklaunch CLI this application pins
        run: |
          CLI_VERSION=$(sed -n 's/^cli_version = "\(.*\)"$/\1/p' .forklaunch/manifest.toml)
          if [ -z "$CLI_VERSION" ]; then
            echo "::error file=.forklaunch/manifest.toml::no cli_version pinned"
            exit 1
          fi
          mkdir -p "$RUNNER_TEMP/forklaunch"
          curl -fsSL --retry 3 -o "$RUNNER_TEMP/forklaunch/forklaunch" \
            "https://github.com/forklaunch/forklaunch/releases/download/cli-v${CLI_VERSION}/forklaunch-linux-x86_64"
          chmod +x "$RUNNER_TEMP/forklaunch/forklaunch"
          echo "$RUNNER_TEMP/forklaunch" >> "$GITHUB_PATH"
"#;

/// The tenancy audit is static source analysis: no login, no network beyond
/// the CLI download, no `node_modules`, so it runs before install and a
/// finding at error severity fails the job before anything else is spent.
const TENANCY_AUDIT: &str = r#"      # Fails on findings at "error" severity: code that can reach another
      # organization's rows. Set per rule in [compliance.tenancy] in
      # .forklaunch/manifest.toml ("error", "warn" or "off"); `block = false`
      # there reports everything as warnings without failing. A deliberate
      # crossing takes `// forklaunch-tenancy: allow <reason>` on the line above.
      - name: Tenant isolation
        run: forklaunch compliance audit-tenancy
"#;

/// docker-compose.yaml requires settings (`${VAR:?...}`) that live in the
/// git-ignored `.env`; the CLI writes the same generated local values `init`
/// does, offline.
const LOCAL_VALUES: &str = "      - name: Local development values for docker compose\n        run: forklaunch environment sync\n";

const FRESHNESS: &str = "      - name: Generated sources are committed\n        run: git diff --exit-code && test -z \"$(git status --porcelain)\"\n";

fn run_step(name: &str, directory: &str, command: &str) -> String {
    let directory = if directory == "." {
        String::new()
    } else {
        format!("        working-directory: {directory}\n")
    };
    format!("      - name: {name}\n{directory}        run: {command}\n")
}

fn render_ci(shape: &Shape) -> String {
    let mut ci = String::from(
        "name: CI\non:\n  pull_request:\n    branches: [main]\n  push:\n    branches: [main]\n\npermissions:\n  contents: read\n\nconcurrency:\n  group: ci-${{ github.ref }}\n  cancel-in-progress: true\n\njobs:\n",
    );
    if let Some(toolchain) = &shape.rust_toolchain {
        ci.push_str("  rust:\n    name: Rust\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@v4\n");
        ci.push_str(&rust_setup(toolchain));
        // Not `--all`: that also formats path dependencies such as blueprint copies.
        ci.push_str(&run_step("Format", ".", "cargo fmt -- --check"));
        ci.push_str(&run_step(
            "Lint",
            ".",
            "cargo clippy --workspace --all-targets --locked",
        ));
        ci.push_str(&run_step("Test", ".", "cargo test --workspace --locked"));
        // Service build scripts regenerate OpenAPI, contracts and both SDKs.
        ci.push_str(FRESHNESS);
    }
    if let Some(js) = &shape.js {
        ci.push_str("  typescript:\n    name: TypeScript\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@v4\n");
        if shape.tenancy_audit {
            // The audit reads TypeScript only, so it lives in this job; a
            // Rust-only application has nothing for it to scan.
            ci.push_str(INSTALL_PINNED_CLI);
            ci.push_str(TENANCY_AUDIT);
        }
        if let Some(toolchain) = &shape.rust_toolchain {
            // Mixed builds compile Rust contracts before TypeScript packages.
            ci.push_str(&rust_setup(toolchain));
        }
        let (install, run) = match js.runtime {
            Runtime::Node => {
                ci.push_str(&format!(
                    "      - uses: actions/setup-node@v4\n        with:\n          node-version: '{NODE_MAJOR}'\n"
                ));
                // Node 25 and later ship no corepack: install the pinned pnpm.
                ci.push_str(&match &js.pinned_pnpm {
                    Some(version) => format!("      - run: npm install -g pnpm@{version}\n"),
                    None => "      - run: npm install -g pnpm\n".to_owned(),
                });
                ("pnpm install --frozen-lockfile", "pnpm run")
            }
            Runtime::Bun => {
                // Same Bun as the generated image, so the frozen install in CI
                // and in the Docker build read the lockfile identically.
                ci.push_str(&format!(
                    "      - uses: oven-sh/setup-bun@v2\n        with:\n          bun-version: {BUN_VERSION}\n"
                ));
                ("bun install --frozen-lockfile", "bun run")
            }
        };
        ci.push_str(&run_step("Install", &js.directory, install));
        if let Some(nested) = &js.nested_install {
            ci.push_str(&run_step(
                &format!("Install {nested} workspace"),
                nested,
                install,
            ));
        }
        for script in &js.scripts {
            let name = match script.name {
                "build" => "Build",
                "sdk:typecheck" => "Type-check SDKs",
                "lint" => "Lint",
                _ => "Test",
            };
            ci.push_str(&run_step(
                name,
                &script.directory,
                &format!("{run} {}", script.name),
            ));
        }
        ci.push_str(FRESHNESS);
    }
    if !shape.dockerfiles.is_empty() {
        ci.push_str(&format!(
            "  docker:\n    name: Docker\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@v4\n      - uses: actions/setup-node@v4\n        with:\n          node-version: '{NODE_MAJOR}'\n"
        ));
        if shape.compose_requires_local_values {
            ci.push_str(INSTALL_PINNED_CLI);
            ci.push_str(LOCAL_VALUES);
        }
        for dockerfile in &shape.dockerfiles {
            ci.push_str(&run_step(
                &format!("Build and start {dockerfile}"),
                ".",
                &format!("node {SMOKE_SCRIPT} {dockerfile}"),
            ));
        }
    }
    ci
}

fn dependabot_entry(ecosystem: &str, directory: &str, group: bool) -> String {
    let mut entry = format!(
        "  - package-ecosystem: \"{ecosystem}\"\n    directory: \"{directory}\"\n    schedule:\n      interval: \"weekly\"\n    open-pull-requests-limit: 10\n    labels:\n      - \"dependencies\"\n"
    );
    if group {
        entry.push_str("    groups:\n      minor-and-patch:\n        update-types:\n          - \"minor\"\n          - \"patch\"\n");
    }
    entry
}

fn render_dependabot(shape: &Shape) -> String {
    let mut config = String::from("version: 2\nupdates:\n");
    if let Some(js) = &shape.js {
        let ecosystem = match js.runtime {
            Runtime::Node => "npm",
            Runtime::Bun => "bun",
        };
        let directory = if js.directory == "." {
            "/".to_owned()
        } else {
            format!("/{}", js.directory)
        };
        config.push_str(&dependabot_entry(ecosystem, &directory, true));
    }
    if shape.rust_toolchain.is_some() {
        config.push_str(&dependabot_entry("cargo", "/", true));
    }
    config.push_str(&dependabot_entry("github-actions", "/", false));
    config
}

fn render_branch_protection(shape: &Shape) -> String {
    let checks = shape
        .jobs()
        .iter()
        .map(|job| format!("  - **{job}**\n"))
        .collect::<String>();
    format!(
        "# Branch Protection Setup Guide\n\nThis guide explains how to enable branch protection rules for your GitHub repository to enforce code quality and review standards.\n\n## Steps to Enable Branch Protection\n\n1. Navigate to your repository on GitHub.\n2. Go to **Settings** > **Branches**.\n3. Under **Branch protection rules**, click **Add rule**.\n4. In the **Branch name pattern** field, enter `main`.\n\n## Recommended Settings\n\n### Require Pull Request Reviews\n\n- Check **Require a pull request before merging**.\n- Set **Required number of approvals before merging** to at least `1`.\n- Optionally enable **Dismiss stale pull request approvals when new commits are pushed**.\n\n### Require Status Checks to Pass\n\n- Check **Require status checks to pass before merging**.\n- Select these checks from `.github/workflows/ci.yml`:\n{checks}- Check **Require branches to be up to date before merging** to ensure the branch is tested with the latest base branch changes.\n\nThe workflow installs from committed lockfiles (`--locked`, `--frozen-lockfile`) and fails when a build regenerates SDKs, contracts or OpenAPI documents that were not committed. Install and build once locally, then commit the lockfiles and generated sources.\n\n### Additional Recommendations\n\n- **Require conversation resolution before merging** to ensure all review comments are addressed.\n- **Do not allow bypassing the above settings** to enforce rules for all contributors, including administrators.\n- **Restrict who can push to matching branches** if you want to limit direct pushes.\n\n## Applying the Rule\n\nClick **Create** (or **Save changes** if editing an existing rule) to apply the branch protection settings.\n"
    )
}

fn digest(body: &str) -> String {
    use sha2::Digest as _;
    sha2::Sha256::digest(body.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn owned_content(file: &str, body: &str) -> String {
    let digest = digest(body);
    let notice = "This is an auto-generated file. Modifications are encouraged but may inhibit automated upgrades.";
    let header = match Path::new(file).extension().and_then(|ext| ext.to_str()) {
        Some("md") => {
            format!("<!-- Generated by ForkLaunch · File: {file} · {OWNERSHIP} {digest} -->\n\n")
        }
        Some("mjs") => format!(
            "/**\n * Generated by ForkLaunch\n * File: {file}\n * {notice}\n * {OWNERSHIP} {digest}\n */\n\n"
        ),
        _ => format!(
            "# Generated by ForkLaunch\n# File: {file}\n# {notice}\n# {OWNERSHIP} {digest}\n\n"
        ),
    };
    header + body
}

/// A file is generator-owned while its body still matches its recorded hash.
fn is_unmodified(content: &str) -> bool {
    let Some(start) = content.find(OWNERSHIP) else {
        return false;
    };
    let recorded = content[start + OWNERSHIP.len()..]
        .trim_start()
        .split(|c: char| !c.is_ascii_hexdigit())
        .next()
        .unwrap_or_default();
    content[start..]
        .find("\n\n")
        .is_some_and(|end| digest(&content[start + end + 2..]) == recorded)
}

#[derive(Content)]
struct LegacyCi {
    is_node: bool,
    is_bun: bool,
}

/// Exact output of earlier releases, which wrote no ownership hash.
fn legacy_contents(file: &str) -> Result<Vec<String>> {
    let watermark = generate_watermark(file).unwrap_or_default();
    let raw = match file {
        "ci.yml" => {
            let template = Template::new(get_file_contents(Path::new("github/legacy/ci.yml"))?)?;
            vec![
                template.render(&LegacyCi {
                    is_node: true,
                    is_bun: false,
                }),
                template.render(&LegacyCi {
                    is_node: false,
                    is_bun: true,
                }),
            ]
        }
        "dependabot.yml" => vec![get_file_contents(Path::new(
            "github/legacy/dependabot.yml",
        ))?],
        "BRANCH_PROTECTION.md" => {
            vec![get_file_contents(Path::new(
                "github/legacy/BRANCH_PROTECTION.md",
            ))?]
        }
        _ => Vec::new(),
    };
    Ok(raw
        .into_iter()
        .flat_map(|content| [format!("{watermark}{content}"), content])
        .collect())
}

/// Write or refresh generator-owned GitHub files for the application's current
/// languages. Called by init, change, delete and sync after projects change.
pub(crate) fn reconcile_github_configs(root: &Path) -> Result<()> {
    let shape = detect(root)?;
    let mut files: Vec<(PathBuf, String)> = vec![
        (".github/workflows/ci.yml".into(), render_ci(&shape)),
        (".github/dependabot.yml".into(), render_dependabot(&shape)),
        (
            ".github/BRANCH_PROTECTION.md".into(),
            render_branch_protection(&shape),
        ),
    ];
    if !shape.dockerfiles.is_empty() {
        files.push((
            SMOKE_SCRIPT.into(),
            get_file_contents(Path::new("github/container-smoke.mjs"))?,
        ));
    }
    for (relative, body) in files {
        let path = root.join(&relative);
        let file = relative
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        let content = owned_content(file, &body);
        match fs::read_to_string(&path) {
            Ok(existing) if existing == content => {}
            Ok(existing)
                if !is_unmodified(&existing) && !legacy_contents(file)?.contains(&existing) =>
            {
                eprintln!(
                    "Kept customized {}; delete it to regenerate for this application's languages",
                    relative.display()
                );
            }
            _ => {
                fs::create_dir_all(path.parent().context("GitHub file has no parent")?)?;
                fs::write(&path, content)
                    .with_context(|| format!("Failed to write {}", path.display()))?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(files: &[(&str, &str)]) -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        for (path, content) in files {
            let path = root.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content).unwrap();
        }
        root
    }

    const MANIFEST: &str = "app_name = 'app'\nmodules_path = 'src'\nruntime = 'node'\n";
    const TS_SCRIPTS: &str = r#"{"packageManager":"pnpm@11.28.7","scripts":{"build":"pnpm -r build","lint":"oxlint --config .oxlint.config.json","test":"vitest"}}"#;

    #[test]
    fn typescript_applications_install_and_run_scripts_in_the_modules_workspace() {
        let root = app(&[
            (".forklaunch/manifest.toml", MANIFEST),
            ("src/package.json", TS_SCRIPTS),
            ("Dockerfile", "FROM node"),
        ]);
        reconcile_github_configs(root.path()).unwrap();
        let ci = fs::read_to_string(root.path().join(".github/workflows/ci.yml")).unwrap();
        assert!(!ci.contains("cargo") && !ci.contains("rustup"));
        for script in [
            "pnpm install --frozen-lockfile",
            "pnpm run build",
            "pnpm run lint",
            "pnpm run test",
        ] {
            assert!(
                ci.contains(&format!(
                    "        working-directory: src\n        run: {script}\n"
                )),
                "{script}"
            );
        }
        assert!(!ci.contains("corepack"));
        assert!(ci.contains("      - run: npm install -g pnpm@11.28.7\n"));
        assert!(ci.contains(&format!("          node-version: '{NODE_MAJOR}'\n")));
        assert!(ci.contains("container-smoke.mjs Dockerfile"));
        let dependabot = fs::read_to_string(root.path().join(".github/dependabot.yml")).unwrap();
        assert!(dependabot.contains("directory: \"/src\"") && !dependabot.contains("cargo"));
        serde_yml::from_str::<serde_yml::Value>(&ci).unwrap();
        serde_yml::from_str::<serde_yml::Value>(&dependabot).unwrap();
    }

    #[test]
    fn bun_applications_install_with_the_generated_image_bun() {
        let manifest = MANIFEST.replace("runtime = 'node'", "runtime = 'bun'");
        let scripts = r#"{"scripts":{"build":"bun run --filter '*' build"}}"#;
        let root = app(&[
            (".forklaunch/manifest.toml", &manifest),
            ("src/package.json", scripts),
            ("Dockerfile", "FROM oven/bun"),
        ]);
        reconcile_github_configs(root.path()).unwrap();
        let ci = fs::read_to_string(root.path().join(".github/workflows/ci.yml")).unwrap();
        assert!(ci.contains(&format!("      - uses: oven-sh/setup-bun@v2\n        with:\n          bun-version: {BUN_VERSION}\n")), "{ci}");
        assert!(ci.contains("run: bun install --frozen-lockfile"));
        serde_yml::from_str::<serde_yml::Value>(&ci).unwrap();
    }

    /// The repository's own e2e workflow installs the pnpm and Node new
    /// workspaces pin; pnpm 10 cannot switch itself to pnpm 12.
    #[test]
    fn repository_e2e_workflow_installs_the_generated_pnpm_and_node() {
        let workflow = include_str!("../../../.github/workflows/e2e_tests.yml");
        let installs = workflow.matches("npm install -g pnpm@").count();
        assert!(installs >= 2);
        assert_eq!(
            workflow
                .matches(&format!(
                    "npm install -g pnpm@{}",
                    crate::constants::PNPM_VERSION
                ))
                .count(),
            installs
        );
        assert!(!workflow.contains("pnpm/action-setup"));
        assert!(workflow.contains(&format!("node-version: '{NODE_MAJOR}'")));
    }

    /// The repository's own e2e workflow installs the Bun the generated images
    /// use; a bun.lock from any other release may not survive the frozen install.
    #[test]
    fn repository_e2e_workflow_pins_the_generated_image_bun() {
        let workflow = include_str!("../../../.github/workflows/e2e_tests.yml");
        let pins: Vec<_> = workflow
            .lines()
            .filter_map(|line| line.trim().strip_prefix("bun-version:"))
            .map(str::trim)
            .collect();
        let setups = workflow.matches("oven-sh/setup-bun@").count();
        assert!(
            !pins.is_empty() && pins.len() == setups,
            "every setup-bun step pins bun-version"
        );
        assert!(
            pins.iter().all(|pin| *pin == BUN_VERSION),
            "{pins:?} != {BUN_VERSION}"
        );
    }

    #[test]
    fn mixed_applications_provision_rust_and_run_scripts_where_they_are_defined() {
        let root = app(&[
            (".forklaunch/manifest.toml", MANIFEST),
            ("Cargo.toml", "[workspace]\nmembers = []\n"),
            (
                "package.json",
                r#"{"packageManager":"pnpm@11.28.7","scripts":{"build":"cargo build --workspace && pnpm -r build","sdk:typecheck":"x"}}"#,
            ),
            ("pnpm-workspace.yaml", "packages: ['src/*']\n"),
            ("src/package.json", TS_SCRIPTS),
            ("Dockerfile.rust", "FROM rust"),
            ("Dockerfile.typescript", "FROM node"),
            ("Dockerfile.rust.dockerignore", "target"),
        ]);
        reconcile_github_configs(root.path()).unwrap();
        let ci = fs::read_to_string(root.path().join(".github/workflows/ci.yml")).unwrap();
        let typescript = &ci[ci.find("  typescript:").unwrap()..ci.find("  docker:").unwrap()];
        assert!(
            typescript.contains("rustup toolchain install 1.98.0"),
            "Mixed builds compile Rust contracts"
        );
        assert!(typescript.contains("        run: pnpm install --frozen-lockfile\n"));
        assert!(
            !typescript.contains("Install src workspace"),
            "Only a separate workspace root installs twice"
        );
        assert!(typescript.contains("      - name: Build\n        run: pnpm run build\n"));
        assert!(
            typescript.contains("        working-directory: src\n        run: pnpm run lint\n")
        );
        assert!(
            !typescript.contains("sdk:typecheck"),
            "The root build already builds SDK packages"
        );
        for check in [
            "cargo fmt -- --check",
            "cargo clippy --workspace --all-targets --locked",
            "cargo test --workspace --locked",
            "git status --porcelain",
        ] {
            assert!(ci.contains(check), "{check}");
        }
        assert!(
            ci.contains("container-smoke.mjs Dockerfile.rust\n")
                && ci.contains("container-smoke.mjs Dockerfile.typescript\n")
        );
        assert!(!ci.contains("dockerignore"));
        let dependabot = fs::read_to_string(root.path().join(".github/dependabot.yml")).unwrap();
        assert!(
            dependabot.contains("\"cargo\"")
                && dependabot.contains("\"npm\"\n    directory: \"/\"")
        );
        let protection =
            fs::read_to_string(root.path().join(".github/BRANCH_PROTECTION.md")).unwrap();
        assert!(
            protection.contains("**Rust**")
                && protection.contains("**TypeScript**")
                && protection.contains("**Docker**")
        );
    }

    #[test]
    fn a_modules_directory_with_its_own_workspace_root_installs_its_own_lockfile() {
        let root = app(&[
            (".forklaunch/manifest.toml", MANIFEST),
            ("Cargo.toml", "[workspace]\nmembers = []\n"),
            (
                "package.json",
                r#"{"packageManager":"pnpm@11.28.7","scripts":{"build":"pnpm -r build"}}"#,
            ),
            ("pnpm-workspace.yaml", "packages: ['src/*']\n"),
            ("src/package.json", TS_SCRIPTS),
            ("src/pnpm-workspace.yaml", "packages: ['core']\n"),
        ]);
        reconcile_github_configs(root.path()).unwrap();
        let ci = fs::read_to_string(root.path().join(".github/workflows/ci.yml")).unwrap();
        let root_install = ci
            .find("      - name: Install\n        run: pnpm install --frozen-lockfile\n")
            .unwrap();
        let nested = ci.find("      - name: Install src workspace\n        working-directory: src\n        run: pnpm install --frozen-lockfile\n").unwrap();
        assert!(root_install < nested && nested < ci.find("pnpm run lint").unwrap());
    }

    #[test]
    fn rust_applications_respect_their_toolchain_and_type_check_generated_sdks() {
        let root = app(&[
            (".forklaunch/manifest.toml", MANIFEST),
            ("Cargo.toml", "[workspace]\nmembers = []\n"),
            ("rust-toolchain.toml", "[toolchain]\nchannel = \"1.99.0\"\n"),
            (
                "package.json",
                r#"{"packageManager":"pnpm@10.0.0","scripts":{"sdk:typecheck":"pnpm --filter x build"}}"#,
            ),
            ("pnpm-workspace.yaml", "packages: []\n"),
        ]);
        reconcile_github_configs(root.path()).unwrap();
        let ci = fs::read_to_string(root.path().join(".github/workflows/ci.yml")).unwrap();
        assert!(ci.contains("rustup toolchain install 1.99.0"));
        assert!(ci.contains("run: pnpm run sdk:typecheck") && !ci.contains("pnpm run lint"));
        assert!(!ci.contains("docker:") && !root.path().join(SMOKE_SCRIPT).exists());
    }

    const TENANCY: &str = "\n[compliance.tenancy]\nraw-sql = \"error\"\n";
    const AUDIT_STEP: &str =
        "      - name: Tenant isolation\n        run: forklaunch compliance audit-tenancy\n";

    fn ci_for(manifest: &str, extra: &[(&str, &str)]) -> String {
        let mut files = vec![(".forklaunch/manifest.toml", manifest)];
        files.extend_from_slice(extra);
        let root = app(&files);
        reconcile_github_configs(root.path()).unwrap();
        fs::read_to_string(root.path().join(".github/workflows/ci.yml")).unwrap()
    }

    #[test]
    fn a_manifest_with_tenancy_severities_runs_the_audit_at_the_pinned_cli_before_install() {
        let manifest = format!("cli_version = \"1.41.0\"\n{MANIFEST}{TENANCY}");
        let ci = ci_for(&manifest, &[("src/package.json", TS_SCRIPTS)]);
        let typescript = &ci[ci.find("  typescript:").unwrap()..];
        let install_cli = typescript
            .find("      - name: Install the forklaunch CLI this application pins\n")
            .unwrap();
        let audit = typescript.find(AUDIT_STEP).unwrap();
        let install = typescript.find("      - name: Install\n").unwrap();
        // Static check: it needs no node_modules, so it fails before install.
        assert!(install_cli < audit && audit < install, "{ci}");
        assert!(ci.contains(
            "CLI_VERSION=$(sed -n 's/^cli_version = \"\\(.*\\)\"$/\\1/p' .forklaunch/manifest.toml)"
        ));
        assert!(ci.contains("https://github.com/forklaunch/forklaunch/releases/download/cli-v${CLI_VERSION}/forklaunch-linux-x86_64"));
        assert!(!ci.contains("--strict") && !ci.contains("forklaunch login"));
        let parsed: serde_yml::Value = serde_yml::from_str(&ci).unwrap();
        let steps = parsed["jobs"]["typescript"]["steps"].as_sequence().unwrap();
        let script = steps
            .iter()
            .find_map(|step| {
                step["run"]
                    .as_str()
                    .filter(|run| run.contains("CLI_VERSION="))
            })
            .unwrap();
        // The sed expression reads the manifest `init` writes.
        let checkout = app(&[(".forklaunch/manifest.toml", &manifest)]);
        let pinned = std::process::Command::new("sh")
            .arg("-c")
            .arg(script.lines().next().unwrap().to_owned() + "; printf %s \"$CLI_VERSION\"")
            .current_dir(checkout.path())
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&pinned.stdout), "1.41.0");

        // Bun applications get the same step.
        let bun = manifest.replace("runtime = 'node'", "runtime = 'bun'");
        assert!(ci_for(&bun, &[("src/package.json", TS_SCRIPTS)]).contains(AUDIT_STEP));
    }

    #[test]
    fn applications_without_tenancy_severities_keep_their_ci_unchanged() {
        // Created before new applications wrote [compliance.tenancy]: the
        // rules there default to warn, and the step would be new to them.
        let ci = ci_for(MANIFEST, &[("src/package.json", TS_SCRIPTS)]);
        assert!(!ci.contains("audit-tenancy") && !ci.contains("CLI_VERSION"));
    }

    #[test]
    fn the_audit_runs_only_where_there_is_typescript_to_scan() {
        let projects = |extra: &str| {
            format!(
                "{MANIFEST}\n[[projects]]\nname = \"core\"\ntype = \"Library\"\n\n[[projects]]\nname = \"monitoring\"\ntype = \"Library\"\n{extra}{TENANCY}"
            )
        };
        let rust_service = "\n[[projects]]\nname = \"accounts\"\ntype = \"Service\"\n[projects.metadata]\nlanguage = \"rust\"\n";
        let ts_service = "\n[[projects]]\nname = \"billing\"\ntype = \"Service\"\n";
        let rust_files: &[(&str, &str)] = &[
            ("Cargo.toml", "[workspace]\nmembers = []\n"),
            (
                "package.json",
                r#"{"scripts":{"sdk:typecheck":"pnpm --filter x build"}}"#,
            ),
            ("pnpm-workspace.yaml", "packages: []\n"),
        ];
        // Rust services and only the scaffold TypeScript libraries: the audit
        // reads TypeScript, so it would scan nothing.
        let rust = ci_for(&projects(rust_service), rust_files);
        assert!(rust.contains("  typescript:") && !rust.contains("audit-tenancy"));
        // Mixed: the TypeScript service is scanned.
        let mixed = ci_for(
            &format!("{}{ts_service}", projects(rust_service)),
            rust_files,
        );
        assert!(mixed.contains(AUDIT_STEP));
        // A new TypeScript application with no services yet.
        let fresh = ci_for(&projects(""), &[("src/package.json", TS_SCRIPTS)]);
        assert!(fresh.contains(AUDIT_STEP));
    }

    #[test]
    fn compose_settings_from_the_ignored_env_are_written_before_the_docker_job_starts_processes() {
        let required = "services:\n  orders:\n    environment:\n      TENANT_ID: ${ORDERS_TENANT_ID:?Configure a trusted tenant UUID}\n";
        let rust = ci_for(
            MANIFEST,
            &[
                ("Cargo.toml", "[workspace]\nmembers = []\n"),
                ("Dockerfile", "FROM rust"),
                ("docker-compose.yaml", required),
            ],
        );
        let docker = &rust[rust.find("  docker:").unwrap()..];
        let install = docker
            .find("      - name: Install the forklaunch CLI this application pins\n")
            .unwrap();
        let sync = docker
            .find("        run: forklaunch environment sync\n")
            .unwrap();
        let smoke = docker.find("container-smoke.mjs Dockerfile").unwrap();
        assert!(install < sync && sync < smoke, "{rust}");
        serde_yml::from_str::<serde_yml::Value>(&rust).unwrap();

        // TypeScript compose files carry their local values inline.
        let typescript = ci_for(
            MANIFEST,
            &[
                ("src/package.json", TS_SCRIPTS),
                ("Dockerfile", "FROM node"),
                (
                    "docker-compose.yaml",
                    "services:\n  orders:\n    environment:\n      PORT: '8000'\n",
                ),
            ],
        );
        let docker = &typescript[typescript.find("  docker:").unwrap()..];
        assert!(!docker.contains("environment sync") && !docker.contains("CLI_VERSION"));
    }

    #[test]
    fn reconciliation_follows_language_changes_but_preserves_customized_files() {
        let root = app(&[
            (".forklaunch/manifest.toml", MANIFEST),
            ("src/package.json", TS_SCRIPTS),
        ]);
        // Files written by earlier releases carry no hash; they are recognized exactly.
        let legacy = format!(
            "{}{}",
            generate_watermark("ci.yml").unwrap(),
            Template::new(get_file_contents(Path::new("github/legacy/ci.yml")).unwrap())
                .unwrap()
                .render(&LegacyCi {
                    is_node: true,
                    is_bun: false
                })
        );
        let ci_path = root.path().join(".github/workflows/ci.yml");
        fs::create_dir_all(ci_path.parent().unwrap()).unwrap();
        fs::write(&ci_path, &legacy).unwrap();
        fs::write(
            root.path().join("Cargo.toml"),
            "[workspace]\nmembers = []\n",
        )
        .unwrap();
        reconcile_github_configs(root.path()).unwrap();
        let mixed = fs::read_to_string(&ci_path).unwrap();
        assert!(mixed.contains("cargo test --workspace --locked") && is_unmodified(&mixed));

        fs::remove_file(root.path().join("Cargo.toml")).unwrap();
        reconcile_github_configs(root.path()).unwrap();
        assert!(
            !fs::read_to_string(&ci_path).unwrap().contains("cargo"),
            "Removing Rust removes its jobs"
        );

        let custom = fs::read_to_string(&ci_path)
            .unwrap()
            .replace("pnpm run test", "pnpm run test:ci");
        fs::write(&ci_path, &custom).unwrap();
        fs::write(
            root.path().join("Cargo.toml"),
            "[workspace]\nmembers = []\n",
        )
        .unwrap();
        reconcile_github_configs(root.path()).unwrap();
        assert_eq!(fs::read_to_string(&ci_path).unwrap(), custom);
    }
}
