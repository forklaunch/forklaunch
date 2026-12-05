//! `forklaunch voice flows list|validate`: call flows written in the repo.
//!
//! Say a dental practice's booking app calls patients the day before an
//! appointment: "press 1 to confirm". The app keeps that script in
//! `.forklaunch/voice/appointment_reminder.yaml`, declares it on the service
//! that places the calls (`forklaunch infra add api voice --flow
//! appointment_reminder`), and the next deploy publishes it into the
//! platform's phone system as a flow only this app can run. Nobody opens
//! Amazon Connect.
//!
//! `validate` checks the files locally with the platform's own rules
//! (`voice/spec.rs`); `list` shows what each component declares and what
//! each environment has published, with the last publish result.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::{Arg, ArgMatches, Command};
use serde::Deserialize;
use serde_json::Value;

use crate::{
    CliCommand,
    constants::{ERROR_FAILED_TO_SEND_REQUEST, get_platform_management_api_url},
    core::{
        command::command,
        http_client,
        manifest::{ProjectEntry, ProjectType, application::ApplicationManifestData},
        validate::{require_auth, require_integration, require_manifest},
    },
};

pub(crate) mod spec;

/// Where flow files live, relative to the application root.
pub(crate) const FLOWS_DIR: &str = ".forklaunch/voice";
const EXTENSIONS: &[&str] = &["yaml", "yml", "json"];

/// The file that holds flow `name`, if there is exactly one.
pub(crate) fn flow_path(app_root: &Path, name: &str) -> Result<PathBuf> {
    let dir = app_root.join(FLOWS_DIR);
    let found: Vec<PathBuf> = EXTENSIONS
        .iter()
        .map(|ext| dir.join(format!("{name}.{ext}")))
        .filter(|path| path.exists())
        .collect();
    match found.as_slice() {
        [one] => Ok(one.clone()),
        [] => bail!(
            "no flow file for '{name}': write {FLOWS_DIR}/{name}.yaml (see `forklaunch voice flows validate --help`)"
        ),
        _ => bail!("more than one file for flow '{name}' in {FLOWS_DIR}; keep one"),
    }
}

/// Every flow name with a file in `.forklaunch/voice/`, sorted.
pub(crate) fn flow_names(app_root: &Path) -> Result<Vec<String>> {
    let dir = app_root.join(FLOWS_DIR);
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .with_context(|| format!("reading {FLOWS_DIR}"))?
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| {
            path.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| EXTENSIONS.contains(&e))
        })
        .filter_map(|path| path.file_stem().and_then(|s| s.to_str()).map(String::from))
        .collect();
    names.sort();
    names.dedup();
    Ok(names)
}

/// A flow file's content as JSON (YAML or JSON on disk).
fn parse_flow_text(path: &Path, text: &str) -> Result<Value> {
    let is_json = path.extension().and_then(|e| e.to_str()) == Some("json");
    let value: Value = if is_json {
        serde_json::from_str(text)
            .with_context(|| format!("{} is not valid JSON", path.display()))?
    } else {
        serde_yml::from_str(text)
            .with_context(|| format!("{} is not valid YAML", path.display()))?
    };
    Ok(value)
}

/// Every problem with flow `name`: the shared checks, and that the file's
/// `name` is the file's own name.
fn problems_of(name: &str, flow: &Value) -> Vec<String> {
    let mut problems = spec::voice_flow_problems(flow);
    if problems.is_empty() && flow.get("name").and_then(Value::as_str) != Some(name) {
        problems.push(format!("name: must be '{name}', the file's own name"));
    }
    problems
}

/// Flow `name`, read and checked; an error lists every problem.
pub(crate) fn load_flow(app_root: &Path, name: &str) -> Result<Value> {
    if !spec::is_flow_name(name) {
        bail!(
            "'{name}' is not a flow name: lowercase letters, digits, _ or - (starting with a letter, max 64)"
        );
    }
    let path = flow_path(app_root, name)?;
    let text =
        std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    let flow = parse_flow_text(&path, &text)?;
    let problems = problems_of(name, &flow);
    if !problems.is_empty() {
        bail!(
            "{} is not a valid flow:\n{}",
            path.strip_prefix(app_root).unwrap_or(&path).display(),
            problems
                .iter()
                .map(|p| format!("  - {p}"))
                .collect::<Vec<_>>()
                .join("\n")
        );
    }
    Ok(flow)
}

/// The deployed components that run a project's code: a worker is two.
fn components_of(name: &str, project_type: &ProjectType) -> Vec<String> {
    match project_type {
        ProjectType::Worker => vec![format!("{name}-service"), format!("{name}-worker")],
        _ => vec![name.to_string()],
    }
}

/// Each project's declared flows (their files' content), with the deployed
/// components that run its code: the release manifest puts them on those
/// components' voice resources as `config.flows`. A flow that is missing or
/// invalid stops the release with the problems listed, so a broken flow
/// never reaches a deploy.
pub(crate) fn release_flows(
    app_root: &Path,
    projects: &[ProjectEntry],
) -> Result<Vec<(Vec<String>, Vec<Value>)>> {
    let mut out = Vec::new();
    for project in projects {
        let names = project
            .resources
            .as_ref()
            .and_then(|r| r.voice_flows.clone())
            .unwrap_or_default();
        if names.is_empty() {
            continue;
        }
        let mut flows = Vec::new();
        for name in &names {
            flows.push(
                load_flow(app_root, name).with_context(|| {
                    format!("voice flow '{name}' declared by '{}'", project.name)
                })?,
            );
        }
        out.push((components_of(&project.name, &project.r#type), flows));
    }
    Ok(out)
}

// ------------------------------------------------------------------ CLI

#[derive(Debug)]
pub(crate) struct VoiceCommand {
    flows: FlowsCommand,
}

impl VoiceCommand {
    pub(crate) fn new() -> Self {
        Self {
            flows: FlowsCommand,
        }
    }
}

impl CliCommand for VoiceCommand {
    fn command(&self) -> Command {
        command(
            "voice",
            "Phone calls through the platform: the call flows this app runs",
        )
        .subcommand_required(true)
        .subcommand(self.flows.command())
    }

    fn handler(&self, matches: &ArgMatches) -> Result<()> {
        match matches.subcommand() {
            Some(("flows", sub)) => self.flows.handler(sub),
            _ => unreachable!(),
        }
    }
}

#[derive(Debug)]
struct FlowsCommand;

fn base_path_arg() -> Arg {
    Arg::new("base_path")
        .short('p')
        .long("path")
        .help("Application root (defaults to the manifest in the current directory)")
}

const FLOWS_ABOUT: &str = "Call flows live in .forklaunch/voice/<name>.yaml. A flow has a name, the \
inputs the app passes when it starts a call (string, number or enum), optional limits \
(maxConcurrentCalls, monthlyMinutes), and steps: say (text; {{input}} reads an input), ask (one \
keypress with options and a timeout), branch (on the keypress or an input), set (a value returned \
to the app in voice.call.ended) and hangup. Declare one on a component with `forklaunch infra add \
<component> voice --flow <name>`; the next deploy publishes it.";

impl CliCommand for FlowsCommand {
    fn command(&self) -> Command {
        command("flows", "List or check the call flows in .forklaunch/voice")
            .long_about(FLOWS_ABOUT)
            .subcommand_required(true)
            .subcommand(
                command(
                    "list",
                    "Show each component's declared flows and, when logged in, what each environment published",
                )
                .arg(base_path_arg())
                .arg(
                    Arg::new("environment")
                        .short('e')
                        .long("environment")
                        .help("Only this environment's published flows"),
                )
                .arg(
                    Arg::new("local")
                        .long("local")
                        .action(clap::ArgAction::SetTrue)
                        .help("Only the flows in this repo; do not ask the platform"),
                ),
            )
            .subcommand(
                command(
                    "validate",
                    "Check flow files with the platform's rules (all of them, or the ones named)",
                )
                .long_about(FLOWS_ABOUT)
                .arg(base_path_arg())
                .arg(
                    Arg::new("names")
                        .num_args(0..)
                        .help("Flow names (default: every file in .forklaunch/voice)"),
                ),
            )
    }

    fn handler(&self, matches: &ArgMatches) -> Result<()> {
        match matches.subcommand() {
            Some(("list", sub)) => list(sub),
            Some(("validate", sub)) => validate(sub),
            _ => unreachable!(),
        }
    }
}

/// Check every named flow (or every file); report each one, fail if any is
/// invalid. A flow a component declares without a file is reported too.
fn validate(matches: &ArgMatches) -> Result<()> {
    let (app_root, manifest) = require_manifest(matches)?;
    let mut names: Vec<String> = matches
        .get_many::<String>("names")
        .map(|names| names.cloned().collect())
        .unwrap_or_default();
    if names.is_empty() {
        names = flow_names(&app_root)?;
        for declared in declared_flows(&manifest) {
            if !names.contains(&declared.1) {
                names.push(declared.1);
            }
        }
        names.sort();
        names.dedup();
    }
    if names.is_empty() {
        println!("No call flows in {FLOWS_DIR}.");
        return Ok(());
    }
    let mut failed = 0;
    for name in &names {
        match load_flow(&app_root, name) {
            Ok(_) => println!("  ok      {name}"),
            Err(error) => {
                failed += 1;
                println!("  invalid {name}\n{}", indent(&format!("{error:#}")));
            }
        }
    }
    if failed > 0 {
        bail!("{failed} of {} flow(s) invalid", names.len());
    }
    println!("{} flow(s) valid.", names.len());
    Ok(())
}

fn indent(text: &str) -> String {
    text.lines()
        .map(|line| format!("          {line}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// (component, flow) for every flow a project declares.
fn declared_flows(manifest: &ApplicationManifestData) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for project in &manifest.projects {
        for name in project
            .resources
            .as_ref()
            .and_then(|r| r.voice_flows.clone())
            .unwrap_or_default()
        {
            out.push((project.name.clone(), name));
        }
    }
    out
}

/// One published flow as the platform reports it
/// (GET /applications/:id/voice-flows).
#[derive(Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PublishedFlow {
    pub(crate) environment: String,
    pub(crate) name: String,
    pub(crate) status: String,
    pub(crate) published: bool,
    #[serde(default)]
    pub(crate) components: Vec<String>,
    #[serde(default)]
    pub(crate) inputs: Vec<String>,
    #[serde(default)]
    pub(crate) release_version: Option<String>,
    #[serde(default)]
    pub(crate) last_published_at: Option<String>,
    #[serde(default)]
    pub(crate) last_error: Option<String>,
}

fn list(matches: &ArgMatches) -> Result<()> {
    let (app_root, manifest) = require_manifest(matches)?;
    let declared = declared_flows(&manifest);
    println!("Declared in this repo ({FLOWS_DIR}):");
    if declared.is_empty() {
        println!("  none (forklaunch infra add <component> voice --flow <name>)");
    }
    for (component, name) in &declared {
        let state = match load_flow(&app_root, name) {
            Ok(flow) => {
                let inputs = spec::input_names(&flow);
                if inputs.is_empty() {
                    "valid".to_string()
                } else {
                    format!("valid, inputs: {}", inputs.join(", "))
                }
            }
            Err(_) => "INVALID (forklaunch voice flows validate)".to_string(),
        };
        println!("  {component:<20} {name:<28} {state}");
    }
    if matches.get_flag("local") {
        return Ok(());
    }

    let platform = require_auth()
        .and_then(|_| require_integration(&manifest))
        .and_then(|app_id| fetch_published(&app_id, matches.get_one::<String>("environment")));
    match platform {
        Err(error) => {
            println!("\nPublished: not shown ({error:#}). Use --local to skip this.");
            Ok(())
        }
        Ok(flows) => {
            println!("\nPublished:");
            print!("{}", render_published(&flows));
            Ok(())
        }
    }
}

fn fetch_published(app_id: &str, environment: Option<&String>) -> Result<Vec<PublishedFlow>> {
    let mut url = format!(
        "{}/applications/{}/voice-flows",
        get_platform_management_api_url(),
        urlencoding::encode(app_id)
    );
    if let Some(environment) = environment {
        url.push_str(&format!(
            "?environment={}",
            urlencoding::encode(environment)
        ));
    }
    let response = http_client::get(&url).with_context(|| ERROR_FAILED_TO_SEND_REQUEST)?;
    let status = response.status();
    if !status.is_success() {
        bail!(
            "the platform answered {status}: {}",
            response.text().unwrap_or_default()
        );
    }
    let flows: Vec<PublishedFlow> = response.json().context("reading the platform's answer")?;
    Ok(flows)
}

/// The published flows as a table, one line per environment × flow, with the
/// last publish error under a flow whose last publish did not succeed.
pub(crate) fn render_published(flows: &[PublishedFlow]) -> String {
    if flows.is_empty() {
        return "  none yet (flows are published when an environment deploys)\n".to_string();
    }
    let mut out = format!(
        "  {:<14} {:<28} {:<14} {:<10} {}\n",
        "ENVIRONMENT", "FLOW", "STATUS", "RELEASE", "LAST PUBLISHED"
    );
    for flow in flows {
        let status = if flow.status == "published" || flow.published {
            flow.status.clone()
        } else {
            format!("{} (not live)", flow.status)
        };
        out.push_str(&format!(
            "  {:<14} {:<28} {:<14} {:<10} {}\n",
            flow.environment,
            flow.name,
            status,
            flow.release_version.as_deref().unwrap_or("-"),
            flow.last_published_at.as_deref().unwrap_or("never"),
        ));
        if let Some(error) = &flow.last_error {
            out.push_str(&format!("      last publish: {error}\n"));
        }
    }
    out
}

#[cfg(test)]
mod tests;
