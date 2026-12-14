//! Control definitions come from the saved application's criteria endpoint.
//! A test starter is local source only. Results always come from the platform.
use std::{
    fs::{self, File},
    io::{self, Write},
    path::Path,
};

use anyhow::{Context, Result, bail, ensure};
use clap::{Arg, ArgMatches, Command};
use reqwest::Method;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    CliCommand,
    constants::get_studio_orchestrator_api_url,
    core::{
        command::command,
        http_client::make_authenticated_request,
        validate::{require_integration, require_manifest},
    },
};

mod private;

#[derive(Debug)]
pub(crate) struct ControlsCommand;

fn id_arg() -> Arg {
    Arg::new("id")
        .long("id")
        .required(true)
        .help("Saved control ID from 'app controls list'")
}

fn fields(cmd: Command, add: bool) -> Command {
    let required = |arg: Arg| {
        if add {
            arg.required_unless_present("template")
        } else {
            arg
        }
    };
    cmd.arg(required(
        Arg::new("label")
            .long("label")
            .help("Requirement in plain language"),
    ))
    .arg(required(Arg::new("question").long("question").help(
        "Question about the code where yes means met. End with '?'",
    )))
    .arg(required(Arg::new("evidence").long("evidence").help(
        "What the test should demonstrate (up to 400 characters)",
    )))
    .arg(Arg::new("fix").long("fix").help("Suggested remediation"))
    .arg(
        Arg::new("rail")
            .long("rail")
            .help("Scoring category key (default on add: security)"),
    )
    .arg(
        Arg::new("severity")
            .long("severity")
            .value_parser(["low", "medium", "high", "critical"])
            .help("Severity if unmet (default on add: medium)"),
    )
}

impl CliCommand for ControlsCommand {
    fn command(&self) -> Command {
        command(
            "controls",
            "Manage saved report controls and inspect private test evidence",
        )
        .subcommand_required(true)
        .arg(
            Arg::new("base_path")
                .short('p')
                .long("path")
                .global(true)
                .help("Path to an integrated application"),
        )
        .subcommand(command(
            "library",
            "Show available control templates as JSON",
        ))
        .subcommand(command(
            "list",
            "List this app's controls, TypeScript test paths and evidence as JSON",
        ))
        .subcommand(private::command_for(
            "run",
            "Request private tests once on a saved report using Node 26 and TypeScript",
        ))
        .subcommand(private::command_for(
            "status",
            "Read private test evidence without starting tests",
        ))
        .subcommand(
            fields(command("add", "Add a template or a custom control"), true).arg(
                Arg::new("template")
                    .long("template")
                    .conflicts_with_all([
                        "rail", "label", "question", "evidence", "fix", "severity",
                    ])
                    .help("Template ID from 'app controls library'"),
            ),
        )
        .subcommand(
            fields(
                command("edit", "Change one saved control or switch it on or off"),
                false,
            )
            .arg(id_arg())
            .arg(
                Arg::new("enabled")
                    .long("enabled")
                    .value_parser(clap::value_parser!(bool))
                    .help("Include the control in future reports (true or false)"),
            ),
        )
        .subcommand(
            command(
                "init-test",
                "Create a failing TypeScript test (.test.ts) for one enabled control using Node 26",
            )
            .arg(id_arg()),
        )
    }

    fn handler(&self, matches: &ArgMatches) -> Result<()> {
        // The shared manifest helper otherwise falls back to the current app if
        // a supplied path does not exist. Never edit a different app on a typo.
        if let Some(path) = matches.get_one::<String>("base_path") {
            ensure!(
                Path::new(path).is_dir(),
                "Application directory does not exist"
            );
        }
        let (root, manifest) = require_manifest(matches)?;
        let app = Uuid::parse_str(&require_integration(&manifest)?)
            .context("The integrated application ID must be a UUID")?;
        if let Some((op @ ("run" | "status"), args)) = matches.subcommand() {
            return private::handle(app, args, op == "run");
        }
        let url = format!(
            "{}/studio-orchestrator/analysis/criteria/{app}",
            get_studio_orchestrator_api_url().trim_end_matches('/'),
        );
        let result = execute(matches, &root, &url, request)?;
        writeln!(io::stdout(), "{}", serde_json::to_string_pretty(&result)?)?;
        Ok(())
    }
}

fn request(method: Method, url: &str, body: Option<Value>) -> Result<Value> {
    let response = make_authenticated_request(method, url, body)
        .context("Could not reach ForkLaunch Studio")?;
    let status = response.status();
    if !status.is_success() {
        match status.as_u16() {
            403 => bail!("Access denied. Saving controls requires an application administrator."),
            409 => bail!("Controls changed. Review 'app controls list' before trying again."),
            400 => {
                let body = response.json::<Value>().unwrap_or_default();
                if let Some(message) = body["error"].as_str() {
                    bail!("Invalid control: {message:?}");
                }
            }
            _ => {}
        }
        bail!("ForkLaunch Studio could not process the control request ({status})");
    }
    response.json().context("Invalid control response")
}

fn copy_fields(args: &ArgMatches, body: &mut Value) {
    for name in ["rail", "label", "question", "evidence", "fix", "severity"] {
        if let Some(value) = args.get_one::<String>(name) {
            let field = if name == "evidence" {
                "evidenceRequirement"
            } else {
                name
            };
            body[field] = json!(value);
        }
    }
}

fn execute(
    matches: &ArgMatches,
    root: &Path,
    url: &str,
    mut send: impl FnMut(Method, &str, Option<Value>) -> Result<Value>,
) -> Result<Value> {
    let (op, args) = matches.subcommand().context("Choose a controls command")?;
    let current = send(Method::GET, url, None)?;
    let library = current["controlLibrary"]
        .as_array()
        .context("This Studio version does not provide a control library")?;
    if op == "library" {
        return Ok(json!(library));
    }
    let revision = current["revision"]
        .as_u64()
        .context("Missing controls revision")?;
    let items = current["items"]
        .as_array()
        .context("Missing application controls")?;
    if op == "list" {
        return Ok(json!({"revision": revision, "items": items}));
    }

    let mut body = json!({"revision": revision});
    let (method, target) = match op {
        "add" => {
            if let Some(template) = args.get_one::<String>("template") {
                ensure!(
                    library.iter().any(|item| item["id"] == *template),
                    "Unknown template. Choose an ID from 'app controls library'."
                );
                body["templateId"] = json!(template);
            } else {
                body["rail"] = json!("security");
                body["severity"] = json!("medium");
                copy_fields(args, &mut body);
            }
            (Method::POST, url.to_owned())
        }
        "edit" | "init-test" => {
            let id = args.get_one::<String>("id").context("Missing control ID")?;
            ensure!(
                !id.is_empty()
                    && id
                        .bytes()
                        .all(|ch| ch.is_ascii_alphanumeric() || ch == b'-' || ch == b'_'),
                "Invalid control ID"
            );
            let item = items
                .iter()
                .find(|it| it["id"] == *id)
                .context("No such control on this application")?;
            if op == "init-test" {
                ensure!(
                    item["enabled"] == true,
                    "Enable the control before creating its test"
                );
                let path = item["testPath"]
                    .as_str()
                    .context("No test path for this control")?;
                create_starter(root, path)?;
                return Ok(json!({
                    "id": id,
                    "created": path,
                    "next": "Replace the failing assertion with a synthetic TypeScript test. Check it locally with Node 26 using node --test and the created path, commit it and request private tests on that revision's saved report."
                }));
            }
            copy_fields(args, &mut body);
            if let Some(enabled) = args.get_one::<bool>("enabled") {
                body["enabled"] = json!(enabled);
            }
            ensure!(
                body != json!({"revision":revision}),
                "Provide a field to change or --enabled true/false"
            );
            (Method::PATCH, format!("{url}/{id}"))
        }
        _ => unreachable!(),
    };
    ensure!(
        current["writable"] == true,
        "This application's controls are read-only"
    );
    let saved = send(method, &target, Some(body))?;
    ensure!(
        saved["revision"].is_u64() && saved["items"].is_array(),
        "Unexpected save response. Check 'app controls list'."
    );
    Ok(json!({"revision": saved["revision"], "items": saved["items"]}))
}

// Never interpolate remote labels, questions, or other server text into executable code.
const STARTER: &str = r#"import test from 'node:test';
import assert from 'node:assert/strict';

test('application control', (): void => {
  // Use synthetic inputs and assert the business effect, including unchanged
  // state on refusal. List required TypeScript app files in ../files.json.
  assert.fail('Implement this control before submitting a private run.');
});
"#;

fn test_filename(path: &str) -> Result<&str> {
    let name = path
        .strip_prefix(".forklaunch/regression/controls/")
        .context("Unexpected control test path")?;
    let key = name
        .strip_suffix(".test.ts")
        .context("Expected a TypeScript control test ending in .test.ts")?;
    ensure!(
        key.len() == 24
            && key
                .bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
        "Invalid control test name"
    );
    Ok(name)
}

fn create_starter(root: &Path, path: &str) -> Result<()> {
    let name = test_filename(path)?;
    let mut dir = root.to_owned();
    for part in [".forklaunch", "regression", "controls"] {
        dir.push(part);
        match fs::create_dir(&dir) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                ensure!(
                    dir.symlink_metadata()?.is_dir(),
                    "Expected a directory without symlinks at {}",
                    dir.display()
                );
            }
            Err(e) => return Err(e.into()),
        }
    }
    File::create_new(dir.join(name))
        .with_context(|| format!("Cannot create {path}. Existing files are never replaced."))?
        .write_all(STARTER.as_bytes())?;
    Ok(())
}

#[cfg(test)]
mod tests;
