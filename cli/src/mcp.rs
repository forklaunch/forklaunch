//! `forklaunch mcp` — serves the ForkLaunch skills built into this binary over MCP (stdio).
//!
//! The skills are the same embedded pack `forklaunch context` writes into an app
//! (`cli/assets/forklaunch-skills`, see `context.rs`), so this server can never disagree with the
//! local skills of an app pinned to this CLI version. To match an app pinned to another version,
//! run that version: `npx -y forklaunch@<cli_version> mcp`.
//!
//! Read-only: tools `list_skills` and `get_skill`, one `skill://<name>@<version>` resource and one
//! prompt per skill. Speaks MCP's newline-delimited JSON-RPC 2.0 over stdio with no SDK. stdout
//! carries only protocol messages; diagnostics go to stderr.
//!
//! The hosted twin (forklaunch-platform `skills-mcp`) answers with the same tool names, arguments
//! and result shape, serving the skills of any released CLI version.

use std::{
    io::{BufRead, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use clap::{Arg, ArgMatches, Command};
use include_dir::File;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{
    CliCommand,
    context::{SKILLS, collect_md_files},
    core::{command::command, package_json::package_json_constants::CORE_VERSION},
};

/// Protocol revisions this server speaks, newest first. The server answers `initialize` with the
/// client's revision when it is one of these, otherwise with the newest.
const PROTOCOL_VERSIONS: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

const SERVER_NAME: &str = "forklaunch-skills";

fn cli_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// One served document: a skill (`<name>/SKILL.md`) or a top-level guide (`SETUP.md`, `README.md`).
#[derive(Debug, Clone)]
pub(crate) struct Skill {
    pub(crate) name: String,
    pub(crate) description: String,
    pub(crate) content: String,
    pub(crate) sha256: String,
    /// `skill` for `<name>/SKILL.md`, `guide` for a top-level document.
    pub(crate) kind: &'static str,
}

/// Every skill and guide in the embedded pack, sorted by name.
pub(crate) fn embedded_skills() -> Vec<Skill> {
    skills_from_files(&collect_md_files(&SKILLS))
}

fn skills_from_files(files: &[&File]) -> Vec<Skill> {
    let mut out: Vec<Skill> = files
        .iter()
        .filter_map(|f| {
            let content = f.contents_utf8()?.to_string();
            skill_from(f.path(), content)
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn skill_from(path: &Path, content: String) -> Option<Skill> {
    let parts: Vec<String> = path
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    let sha256 = hex(&Sha256::digest(content.as_bytes()));
    match parts.as_slice() {
        [dir, file] if file == "SKILL.md" => {
            let front = frontmatter(&content);
            let name = front
                .iter()
                .find(|(k, _)| k == "name")
                .map(|(_, v)| v.clone())
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| dir.clone());
            let description = front
                .iter()
                .find(|(k, _)| k == "description")
                .map(|(_, v)| v.clone())
                .unwrap_or_default();
            Some(Skill {
                name,
                description,
                content,
                sha256,
                kind: "skill",
            })
        }
        [file] if file.ends_with(".md") => {
            let stem = file.trim_end_matches(".md").to_string();
            let description = content
                .lines()
                .find_map(|l| l.strip_prefix("# "))
                .unwrap_or(&stem)
                .trim()
                .to_string();
            Some(Skill {
                name: stem,
                description,
                content,
                sha256,
                kind: "guide",
            })
        }
        _ => None,
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The scalar keys of a SKILL.md YAML frontmatter block. Handles plain, single- and double-quoted
/// values and `|` / `>` block scalars, which is every form the pack uses; anything else (lists,
/// maps) is skipped. Not a YAML parser, and does not need to be: only `name` and `description`
/// are read.
pub(crate) fn frontmatter(content: &str) -> Vec<(String, String)> {
    let mut lines = content.lines();
    if lines.next().map(str::trim_end) != Some("---") {
        return Vec::new();
    }
    let body: Vec<&str> = lines.take_while(|l| l.trim_end() != "---").collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < body.len() {
        let line = body[i];
        i += 1;
        if line.starts_with(' ') || line.starts_with('\t') {
            continue;
        }
        let Some((key, raw)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim().to_string();
        let raw = raw.trim();
        let value = if raw.starts_with('|') || raw.starts_with('>') {
            let mut block = Vec::new();
            while i < body.len() && (body[i].starts_with(' ') || body[i].trim().is_empty()) {
                block.push(body[i].trim());
                i += 1;
            }
            let joiner = if raw.starts_with('|') { "\n" } else { " " };
            block.join(joiner).trim().to_string()
        } else if raw.is_empty() {
            // A nested list or map follows; skip it.
            while i < body.len() && (body[i].starts_with(' ') || body[i].starts_with('-')) {
                i += 1;
            }
            continue;
        } else if let Some(inner) = raw.strip_prefix('"').and_then(|r| r.strip_suffix('"')) {
            inner.replace("\\\"", "\"").replace("\\\\", "\\")
        } else if let Some(inner) = raw.strip_prefix('\'').and_then(|r| r.strip_suffix('\'')) {
            inner.replace("''", "'")
        } else {
            raw.to_string()
        };
        out.push((key, value));
    }
    out
}

/// `major.minor` of a version or a semver range like `~4.2.0` / `^4.2.1` / `4.2`.
pub(crate) fn major_minor(version: &str) -> Option<(u64, u64)> {
    let v = version.trim().trim_start_matches(['~', '^', '=', 'v', ' ']);
    let mut parts = v.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts
        .next()
        .map(|m| {
            m.chars()
                .take_while(|c| c.is_ascii_digit())
                .collect::<String>()
        })
        .unwrap_or_default()
        .parse()
        .ok()?;
    Some((major, minor))
}

pub(crate) struct Server {
    version: String,
    core_version: String,
    skills: Vec<Skill>,
    /// `cli_version` of the app this server was started in, when it differs from this binary.
    pinned_mismatch: Option<String>,
}

impl Server {
    pub(crate) fn new(skills: Vec<Skill>, version: &str, app_pin: Option<String>) -> Self {
        Self {
            version: version.to_string(),
            core_version: CORE_VERSION.to_string(),
            // A local dev build (0.0.0) runs any app, as `version_check` treats it.
            pinned_mismatch: app_pin.filter(|pin| pin != version && version != "0.0.0"),
            skills,
        }
    }

    fn uri(&self, name: &str) -> String {
        format!("skill://{name}@{}", self.version)
    }

    fn instructions(&self) -> String {
        let mut text = format!(
            "ForkLaunch skills for CLI v{v} (generates @forklaunch/core {core}). Before writing or \
             changing ForkLaunch code, call list_skills and read the skills that match the task \
             with get_skill. These are the same skills `forklaunch context` writes into an app \
             pinned to CLI v{v}.",
            v = self.version,
            core = self.core_version
        );
        if let Some(pin) = &self.pinned_mismatch {
            text.push_str(&format!(
                " WARNING: the app in this directory is pinned to CLI v{pin}, but this server is \
                 v{v}. Use `npx -y forklaunch@{pin} mcp` to get the skills that match the app.",
                v = self.version
            ));
        }
        text
    }

    /// Handle one JSON-RPC message. Returns the response, or `None` for a notification.
    pub(crate) fn handle(&self, message: &Value) -> Option<Value> {
        let id = message.get("id").cloned();
        let method = message.get("method").and_then(Value::as_str);
        let params = message.get("params").cloned().unwrap_or(Value::Null);

        let Some(method) = method else {
            // A response or garbage. Nothing to answer unless it carries an id.
            return id.map(|id| error(id, -32600, "Invalid request"));
        };
        // Notifications (no id) never get a response.
        let id = id?;

        let result = match method {
            "initialize" => Ok(self.initialize(&params)),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(self.tools_list()),
            "tools/call" => self.tools_call(&params),
            "resources/list" => Ok(self.resources_list()),
            "resources/templates/list" => Ok(json!({ "resourceTemplates": [{
                "uriTemplate": format!("skill://{{name}}@{}", self.version),
                "name": "forklaunch-skill",
                "description": "A ForkLaunch skill by name",
                "mimeType": "text/markdown"
            }]})),
            "resources/read" => self.resources_read(&params),
            "prompts/list" => Ok(self.prompts_list()),
            "prompts/get" => self.prompts_get(&params),
            _ => Err((-32601, format!("Method not found: {method}"))),
        };
        Some(match result {
            Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
            Err((code, msg)) => error(id, code, &msg),
        })
    }

    fn initialize(&self, params: &Value) -> Value {
        let requested = params
            .get("protocolVersion")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let protocol = PROTOCOL_VERSIONS
            .iter()
            .find(|v| **v == requested)
            .copied()
            .unwrap_or(PROTOCOL_VERSIONS[0]);
        json!({
            "protocolVersion": protocol,
            "capabilities": {
                "tools": { "listChanged": false },
                "resources": { "listChanged": false, "subscribe": false },
                "prompts": { "listChanged": false }
            },
            "serverInfo": { "name": SERVER_NAME, "title": "ForkLaunch skills", "version": self.version },
            "instructions": self.instructions()
        })
    }

    fn tools_list(&self) -> Value {
        let version_props = json!({
            "cli_version": {
                "type": "string",
                "description": "The app's CLI version: `cli_version` in .forklaunch/manifest.toml. Preferred."
            },
            "core_version": {
                "type": "string",
                "description": "Fallback when cli_version is unknown: the app's @forklaunch/core version (e.g. 4.2.1 or ~4.2.0). Matched by major.minor."
            }
        });
        let mut get_props = version_props.as_object().cloned().unwrap_or_default();
        get_props.insert(
            "name".into(),
            json!({ "type": "string", "description": "Skill name from list_skills, e.g. backend-patterns" }),
        );
        json!({ "tools": [
            {
                "name": "list_skills",
                "title": "List ForkLaunch skills",
                "description": "List the ForkLaunch skills (name, description, uri, sha256) for an app's CLI version. Call this first, then get_skill for the ones that fit the task.",
                "inputSchema": { "type": "object", "properties": version_props },
                "annotations": { "readOnlyHint": true, "openWorldHint": false }
            },
            {
                "name": "get_skill",
                "title": "Read a ForkLaunch skill",
                "description": "Return the full text of one ForkLaunch skill for an app's CLI version. Follow it when working on that app.",
                "inputSchema": { "type": "object", "properties": get_props, "required": ["name"] },
                "annotations": { "readOnlyHint": true, "openWorldHint": false }
            }
        ]})
    }

    /// Check a request's version arguments against this binary. `Ok(label)` describes how the
    /// version was matched; `Err` is the text of a tool error telling the agent what to run.
    fn check_version(&self, args: &Value) -> Result<String, String> {
        let cli = args
            .get("cli_version")
            .and_then(Value::as_str)
            .map(str::trim);
        let core = args
            .get("core_version")
            .and_then(Value::as_str)
            .map(str::trim);
        if let Some(cli) = cli.filter(|v| !v.is_empty()) {
            let cli = cli.trim_start_matches('v');
            if cli == self.version {
                return Ok(format!("exact: cli_version {cli}"));
            }
            return Err(format!(
                "This server serves the skills of CLI v{v} only; the app is on v{cli}. Run \
                 `npx -y forklaunch@{cli} mcp` for that app, or use the hosted ForkLaunch skills \
                 endpoint, which serves every released version.",
                v = self.version
            ));
        }
        if let Some(core) = core.filter(|v| !v.is_empty()) {
            let ours = major_minor(&self.core_version);
            match (major_minor(core), ours) {
                (Some(theirs), Some(ours)) if theirs == ours => {
                    return Ok(format!(
                        "fallback: matched by @forklaunch/core {}.{} (CLI v{} generates {}); \
                         pass cli_version for an exact match",
                        theirs.0, theirs.1, self.version, self.core_version
                    ));
                }
                (None, _) => return Err(format!("core_version {core:?} is not a version")),
                _ => {
                    return Err(format!(
                        "CLI v{} generates @forklaunch/core {}, not {core}. Pass the app's \
                         cli_version (from .forklaunch/manifest.toml) and run that CLI version's \
                         `mcp`, or use the hosted ForkLaunch skills endpoint.",
                        self.version, self.core_version
                    ));
                }
            }
        }
        Ok(format!(
            "this server's version: cli_version {}",
            self.version
        ))
    }

    fn tools_call(&self, params: &Value) -> Result<Value, (i64, String)> {
        let name = params
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let args = params.get("arguments").cloned().unwrap_or(json!({}));
        let matched = match name {
            "list_skills" | "get_skill" => self.check_version(&args),
            _ => return Err((-32602, format!("Unknown tool: {name}"))),
        };
        let matched = match matched {
            Ok(m) => m,
            Err(text) => return Ok(tool_error(&text)),
        };
        let payload = if name == "list_skills" {
            let mut payload = json!({
                "cli_version": self.version,
                "core_version": self.core_version,
                "matched": matched,
                "source": "embedded in the forklaunch CLI binary",
                "skills": self.skills.iter().map(|s| json!({
                    "name": s.name,
                    "kind": s.kind,
                    "description": s.description,
                    "uri": self.uri(&s.name),
                    "sha256": s.sha256
                })).collect::<Vec<_>>()
            });
            if let Some(pin) = &self.pinned_mismatch {
                payload["warning"] = json!(format!(
                    "The app in this directory is pinned to CLI v{pin}; run `npx -y forklaunch@{pin} mcp`."
                ));
            }
            payload
        } else {
            let wanted = args.get("name").and_then(Value::as_str).unwrap_or_default();
            let Some(skill) = self.find(wanted) else {
                return Ok(tool_error(&format!(
                    "No skill named {wanted:?} in CLI v{}. Call list_skills for the names.",
                    self.version
                )));
            };
            return Ok(json!({ "content": [{
                "type": "text",
                "text": format!(
                    "<!-- skill {} | cli_version {} | sha256 {} | {} -->\n{}",
                    skill.name, self.version, skill.sha256, matched, skill.content
                )
            }]}));
        };
        Ok(json!({ "content": [{
            "type": "text",
            "text": serde_json::to_string_pretty(&payload).unwrap_or_default()
        }]}))
    }

    fn find(&self, name: &str) -> Option<&Skill> {
        let name = name.trim();
        self.skills.iter().find(|s| s.name == name).or_else(|| {
            self.skills
                .iter()
                .find(|s| s.name.eq_ignore_ascii_case(name))
        })
    }

    fn resources_list(&self) -> Value {
        json!({ "resources": self.skills.iter().map(|s| json!({
            "uri": self.uri(&s.name),
            "name": s.name,
            "description": s.description,
            "mimeType": "text/markdown",
            "size": s.content.len()
        })).collect::<Vec<_>>() })
    }

    fn resources_read(&self, params: &Value) -> Result<Value, (i64, String)> {
        let uri = params
            .get("uri")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let parsed = uri
            .strip_prefix("skill://")
            .and_then(|rest| rest.rsplit_once('@'));
        let Some((name, version)) = parsed else {
            return Err((-32602, format!("Not a skill URI: {uri}")));
        };
        if version != self.version {
            return Err((
                -32002,
                format!(
                    "Resource not found: this server serves CLI v{} only (asked for v{version})",
                    self.version
                ),
            ));
        }
        let Some(skill) = self.find(name) else {
            return Err((-32002, format!("Resource not found: {uri}")));
        };
        Ok(json!({ "contents": [{
            "uri": self.uri(&skill.name),
            "mimeType": "text/markdown",
            "text": skill.content
        }]}))
    }

    fn prompts_list(&self) -> Value {
        json!({ "prompts": self.skills.iter().filter(|s| s.kind == "skill").map(|s| json!({
            "name": s.name,
            "description": s.description
        })).collect::<Vec<_>>() })
    }

    fn prompts_get(&self, params: &Value) -> Result<Value, (i64, String)> {
        let name = params
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let Some(skill) = self.find(name) else {
            return Err((-32602, format!("Unknown prompt: {name}")));
        };
        Ok(json!({
            "description": skill.description,
            "messages": [{
                "role": "user",
                "content": {
                    "type": "resource",
                    "resource": {
                        "uri": self.uri(&skill.name),
                        "mimeType": "text/markdown",
                        "text": skill.content
                    }
                }
            }]
        }))
    }

    /// Serve until stdin closes.
    pub(crate) fn serve(&self, input: impl BufRead, mut output: impl Write) -> Result<()> {
        for line in input.lines() {
            let line = line.context("reading stdin")?;
            if line.trim().is_empty() {
                continue;
            }
            let responses: Vec<Value> = match serde_json::from_str::<Value>(&line) {
                Ok(Value::Array(batch)) => batch.iter().filter_map(|m| self.handle(m)).collect(),
                Ok(message) => self.handle(&message).into_iter().collect(),
                Err(_) => vec![error(Value::Null, -32700, "Parse error")],
            };
            for response in responses {
                writeln!(output, "{}", serde_json::to_string(&response)?)?;
            }
            output.flush()?;
        }
        Ok(())
    }
}

fn error(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

fn tool_error(text: &str) -> Value {
    json!({ "content": [{ "type": "text", "text": text }], "isError": true })
}

/// `cli_version` of the nearest app manifest at or above `start`.
fn app_pin(start: &Path) -> Option<String> {
    let mut dir: Option<&Path> = Some(start);
    while let Some(d) = dir {
        let manifest = d.join(".forklaunch").join("manifest.toml");
        if let Ok(content) = std::fs::read_to_string(&manifest) {
            let value: toml::Value = toml::from_str(&content).ok()?;
            return value
                .get("cli_version")
                .and_then(|v| v.as_str())
                .map(str::to_string);
        }
        dir = d.parent();
    }
    None
}

pub(crate) struct McpCommand;

impl McpCommand {
    pub(crate) fn new() -> Self {
        Self
    }
}

impl CliCommand for McpCommand {
    fn command(&self) -> Command {
        command(
            "mcp",
            "Serve the ForkLaunch skills built into this CLI over MCP (stdio), for Claude Desktop, Claude Code, Cursor and other MCP clients.",
        )
        .arg(
            Arg::new("path")
                .short('p')
                .long("path")
                .help("App directory, used only to warn when the app is pinned to another CLI version (defaults to the current directory)"),
        )
    }

    fn handler(&self, matches: &ArgMatches) -> Result<()> {
        let start = match matches.get_one::<String>("path") {
            Some(p) => PathBuf::from(p),
            None => std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
        };
        let server = Server::new(embedded_skills(), cli_version(), app_pin(&start));
        if let Some(pin) = &server.pinned_mismatch {
            eprintln!(
                "forklaunch mcp: this app is pinned to CLI v{pin} but this is v{}; run `npx -y forklaunch@{pin} mcp` for matching skills",
                cli_version()
            );
        }
        let stdin = std::io::stdin();
        let stdout = std::io::stdout();
        server.serve(stdin.lock(), stdout.lock())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server() -> Server {
        Server::new(embedded_skills(), "9.9.9", None)
    }

    fn call(server: &Server, method: &str, params: Value) -> Value {
        server
            .handle(&json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params }))
            .expect("a request gets a response")
    }

    fn tool_text(response: &Value) -> String {
        response["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .to_string()
    }

    #[test]
    fn every_embedded_skill_dir_is_served_with_a_description() {
        let skills = embedded_skills();
        let skill_dirs: Vec<_> = SKILLS
            .dirs()
            .filter(|d| SKILLS.get_file(d.path().join("SKILL.md")).is_some())
            .collect();
        let served: Vec<_> = skills.iter().filter(|s| s.kind == "skill").collect();
        assert_eq!(served.len(), skill_dirs.len());
        for s in served {
            assert!(!s.description.is_empty(), "{} has no description", s.name);
            assert!(!s.description.contains('\n') || s.description.len() > 10);
            assert_eq!(s.sha256.len(), 64);
        }
        assert!(
            skills
                .iter()
                .any(|s| s.name == "SETUP" && s.kind == "guide")
        );
    }

    #[test]
    fn frontmatter_reads_quoted_plain_and_block_values() {
        let doc = "---\nname: x\ndescription: \"a \\\"q\\\" b\"\nallowed-tools:\n  - Read\n  - Bash\nother: |\n  line one\n  line two\nfold: >\n  a\n  b\n---\nbody";
        let fm = frontmatter(doc);
        let get = |k: &str| fm.iter().find(|(key, _)| key == k).map(|(_, v)| v.as_str());
        assert_eq!(get("name"), Some("x"));
        assert_eq!(get("description"), Some("a \"q\" b"));
        assert_eq!(get("other"), Some("line one\nline two"));
        assert_eq!(get("fold"), Some("a b"));
        assert_eq!(get("allowed-tools"), None);
        assert!(frontmatter("no frontmatter").is_empty());
    }

    #[test]
    fn initialize_negotiates_protocol_and_declares_capabilities() {
        let s = server();
        let r = call(&s, "initialize", json!({ "protocolVersion": "2025-06-18" }));
        assert_eq!(r["result"]["protocolVersion"], "2025-06-18");
        assert!(r["result"]["capabilities"]["tools"].is_object());
        assert!(r["result"]["capabilities"]["prompts"].is_object());
        assert!(r["result"]["capabilities"]["resources"].is_object());
        assert_eq!(r["result"]["serverInfo"]["version"], "9.9.9");
        let r = call(&s, "initialize", json!({ "protocolVersion": "1999-01-01" }));
        assert_eq!(r["result"]["protocolVersion"], PROTOCOL_VERSIONS[0]);
    }

    #[test]
    fn notifications_get_no_response_and_unknown_methods_error() {
        let s = server();
        assert!(
            s.handle(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
                .is_none()
        );
        let r = call(&s, "nope", json!({}));
        assert_eq!(r["error"]["code"], -32601);
    }

    #[test]
    fn list_then_get_round_trips_every_skill() {
        let s = server();
        let tools = call(&s, "tools/list", json!({}));
        let names: Vec<_> = tools["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["list_skills", "get_skill"]);

        let list = call(
            &s,
            "tools/call",
            json!({ "name": "list_skills", "arguments": {} }),
        );
        let parsed: Value = serde_json::from_str(&tool_text(&list)).unwrap();
        assert_eq!(parsed["cli_version"], "9.9.9");
        for entry in parsed["skills"].as_array().unwrap() {
            let name = entry["name"].as_str().unwrap();
            assert_eq!(entry["uri"], format!("skill://{name}@9.9.9"));
            let got = call(
                &s,
                "tools/call",
                json!({ "name": "get_skill", "arguments": { "name": name } }),
            );
            assert!(got["result"].get("isError").is_none(), "{name}");
            let text = tool_text(&got);
            let skill = s.find(name).unwrap();
            assert!(text.ends_with(&skill.content));
            assert!(text.contains(entry["sha256"].as_str().unwrap()));
        }
    }

    #[test]
    fn a_different_cli_version_is_refused_with_the_command_to_run() {
        let s = server();
        let r = call(
            &s,
            "tools/call",
            json!({ "name": "get_skill", "arguments": { "name": "cli", "cli_version": "1.2.3" } }),
        );
        assert_eq!(r["result"]["isError"], true);
        assert!(tool_text(&r).contains("npx -y forklaunch@1.2.3 mcp"));
        let ok = call(
            &s,
            "tools/call",
            json!({ "name": "get_skill", "arguments": { "name": "cli", "cli_version": "9.9.9" } }),
        );
        assert!(ok["result"].get("isError").is_none());
        assert!(tool_text(&ok).contains("exact: cli_version 9.9.9"));
    }

    #[test]
    fn core_version_is_a_labelled_fallback() {
        let s = server();
        let (major, minor) = major_minor(CORE_VERSION).unwrap();
        let r = call(
            &s,
            "tools/call",
            json!({ "name": "list_skills", "arguments": { "core_version": format!("{major}.{minor}.7") } }),
        );
        assert!(tool_text(&r).contains("fallback: matched by @forklaunch/core"));
        let r = call(
            &s,
            "tools/call",
            json!({ "name": "list_skills", "arguments": { "core_version": format!("{}.0.0", major + 1) } }),
        );
        assert_eq!(r["result"]["isError"], true);
    }

    #[test]
    fn resources_and_prompts_serve_the_same_text() {
        let s = server();
        let read = call(&s, "resources/read", json!({ "uri": "skill://cli@9.9.9" }));
        let content = read["result"]["contents"][0]["text"].as_str().unwrap();
        assert_eq!(content, s.find("cli").unwrap().content);
        let wrong = call(&s, "resources/read", json!({ "uri": "skill://cli@1.0.0" }));
        assert!(wrong["error"].is_object());
        let prompt = call(&s, "prompts/get", json!({ "name": "cli" }));
        assert_eq!(
            prompt["result"]["messages"][0]["content"]["resource"]["text"],
            content
        );
        let prompts = call(&s, "prompts/list", json!({}));
        assert!(
            prompts["result"]["prompts"]
                .as_array()
                .unwrap()
                .iter()
                .all(|p| p["name"] != "SETUP")
        );
    }

    #[test]
    fn serve_speaks_newline_delimited_json_rpc() {
        let s = server();
        let input = concat!(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            "\n\nnot json\n",
            r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#,
            "\n"
        );
        let mut out = Vec::new();
        s.serve(input.as_bytes(), &mut out).unwrap();
        let lines: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0]["id"], 1);
        assert_eq!(lines[1]["error"]["code"], -32700);
        assert_eq!(lines[2]["id"], 2);
    }

    #[test]
    fn a_mismatched_app_pin_warns() {
        let s = Server::new(embedded_skills(), "9.9.9", Some("1.0.0".into()));
        assert!(s.instructions().contains("npx -y forklaunch@1.0.0 mcp"));
        let same = Server::new(embedded_skills(), "9.9.9", Some("9.9.9".into()));
        assert!(same.pinned_mismatch.is_none());
    }

    #[test]
    fn major_minor_reads_versions_and_ranges() {
        assert_eq!(major_minor("~4.2.0"), Some((4, 2)));
        assert_eq!(major_minor("^4.10.3"), Some((4, 10)));
        assert_eq!(major_minor("4.2"), Some((4, 2)));
        assert_eq!(major_minor("4.2.0-beta.1"), Some((4, 2)));
        assert_eq!(major_minor("latest"), None);
    }
}
