#[cfg(unix)]
use std::os::unix::prelude::PermissionsExt;
use std::{
    env::{args, current_dir},
    fs::{File, create_dir_all, metadata, read_to_string, rename, set_permissions},
    io::{Write, copy},
    path::PathBuf,
    process::{Command as OsCommand, Stdio, exit},
};

use anyhow::{Context, Result};
use clap::{ArgMatches, Command, parser::ValueSource};
use reqwest::blocking::Client;
use termcolor::{ColorChoice, StandardStream, WriteColor};

use super::base_path::{find_nearest_manifest_from, find_nearest_manifest_root_unbounded};
use crate::prompt::{ArrayCompleter, prompt_for_confirmation};

#[derive(Debug)]
pub(crate) enum VersionCheckOutcome {
    SkipNoManifest,
    SkipWhitelisted,
    Ok,
    ReexecNotSupported,
}

fn current_cli_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

fn parse_required_cli_version(manifest_root: &PathBuf) -> Option<String> {
    let manifest_path = manifest_root.join(".forklaunch").join("manifest.toml");
    let content = read_to_string(&manifest_path).ok()?;
    let value: toml::Value = toml::from_str(&content).ok()?;
    value
        .get("cli_version")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
}

fn platform_triple() -> Result<&'static str> {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        return Ok("darwin-aarch64");
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        return Ok("darwin-x86_64");
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        return Ok("linux-aarch64");
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        return Ok("linux-x86_64");
    }
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        return Ok("windows-x86_64");
    }
    #[allow(unreachable_code)]
    Err(anyhow::anyhow!("Unsupported platform"))
}

/// Where a project-pinned CLI version lives on this machine.
///
/// Each version has its own file. It used to be installed over
/// `~/.forklaunch/bin/forklaunch` itself, which meant that running one
/// command in a project with an old pin silently downgraded the CLI for
/// every other project, and took the account keyring away with it.
fn pinned_binary_path(required_version: &str) -> Result<PathBuf> {
    let dir = dirs::home_dir()
        .map(|p| p.join(".forklaunch").join("bin"))
        .context("Failed to resolve install directory")?;
    let name = if platform_triple()?.starts_with("windows") {
        format!("forklaunch-{required_version}.exe")
    } else {
        format!("forklaunch-{required_version}")
    };
    Ok(dir.join(name))
}

/// The exact command that runs this invocation with the pinned CLI.
fn pinned_command(required_version: &str) -> String {
    pinned_command_for(required_version, args().skip(1))
}

fn pinned_command_for(required_version: &str, rest: impl Iterator<Item = String>) -> String {
    let rest: Vec<String> = rest
        .map(|arg| {
            if arg.is_empty() || arg.contains(|c: char| c.is_whitespace() || c == '\'' || c == '"')
            {
                format!("'{}'", arg.replace('\'', "'\\''"))
            } else {
                arg
            }
        })
        .collect();
    format!("npx -y forklaunch@{} {}", required_version, rest.join(" "))
        .trim_end()
        .to_string()
}

fn download_binary(required_version: &str) -> Result<PathBuf> {
    let platform = platform_triple()?;
    let artifact_name = if platform.starts_with("windows") {
        format!("forklaunch-{}.exe", platform)
    } else {
        format!("forklaunch-{}", platform)
    };
    let url = format!(
        "https://github.com/forklaunch/forklaunch-js/releases/download/cli-v{}/{}",
        required_version, artifact_name
    );

    let binary_path = pinned_binary_path(required_version)?;
    if let Some(dir) = binary_path.parent() {
        create_dir_all(dir).ok();
    }

    let client = Client::builder().build()?;
    let mut resp = client.get(&url).send()?;
    if !resp.status().is_success() {
        anyhow::bail!(
            "Failed to download forklaunch v{} ({}): HTTP {}",
            required_version,
            platform,
            resp.status()
        );
    }
    // Write to a temp file first, then atomically rename into place, so a
    // concurrent command never executes a half-written binary.
    let tmp_path = binary_path.with_extension(format!("tmp{}", std::process::id()));
    let mut file = File::create(&tmp_path)?;
    copy(&mut resp, &mut file)?;
    drop(file);
    #[cfg(unix)]
    {
        let mut perms = metadata(&tmp_path)?.permissions();
        perms.set_mode(0o755);
        set_permissions(&tmp_path, perms)?;
    }
    rename(&tmp_path, &binary_path)?;

    Ok(binary_path)
}

/// The application root an invocation targets: `--base_path`/`--path` on the
/// deepest subcommand when given, else the nearest manifest above the
/// working directory.
pub(crate) fn invocation_manifest_root(matches: &ArgMatches) -> Option<PathBuf> {
    let mut current_matches = matches;

    while let Some((_, sub_matches)) = current_matches.subcommand() {
        current_matches = sub_matches;
    }

    let start_path: PathBuf = if current_matches.try_get_one::<String>("base_path").is_ok()
        && let Some(base_path) = current_matches.get_one::<String>("base_path")
    {
        PathBuf::from(base_path)
    } else if current_matches.try_get_one::<String>("path").is_ok()
        && let Some(path) = current_matches.get_one::<String>("path")
    {
        PathBuf::from(path)
    } else {
        current_dir().unwrap_or_else(|_| PathBuf::from("."))
    };

    find_nearest_manifest_from(&start_path).or_else(|| find_nearest_manifest_root_unbounded())
}

/// Does this (older, project-pinned) binary know about the account keyring?
/// Asked of the binary itself, because the alternative is a version table
/// that has to be right about every release ever cut.
fn supports_accounts(binary_path: &PathBuf) -> bool {
    OsCommand::new(binary_path)
        .args(["account", "--help"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

/// Drop `--account <name>` / `--account=<name>` from an argument list bound
/// for a binary that would reject the flag.
fn without_account_flag(args: impl Iterator<Item = String>) -> Vec<String> {
    let mut kept = Vec::new();
    let mut skip_value = false;
    for arg in args {
        if skip_value {
            skip_value = false;
        } else if arg == "--account" {
            skip_value = true;
        } else if !arg.starts_with("--account=") {
            kept.push(arg);
        }
    }
    kept
}

/// The subcommand path an invocation names (`["deploy", "create"]`) and the
/// long flags it passed on the command line to the deepest one, as this CLI
/// defines them. Hidden flags and the global `--account` (handled on its own
/// above) are left out: a pinned binary's help would not list them.
fn invoked_path_and_flags(
    cli: &Command,
    matches: &ArgMatches,
    subcommand: &str,
) -> (Vec<String>, Vec<String>) {
    let mut path = vec![subcommand.to_string()];
    let Some(mut definition) = cli.find_subcommand(subcommand) else {
        return (path, Vec::new());
    };
    let mut current = matches;
    while let Some((name, sub_matches)) = current.subcommand() {
        let Some(child) = definition.find_subcommand(name) else {
            break;
        };
        path.push(name.to_string());
        definition = child;
        current = sub_matches;
    }
    let flags = definition
        .get_arguments()
        .filter(|arg| !arg.is_hide_set() && !arg.is_global_set())
        .filter(|arg| arg.get_id().as_str() != super::accounts::ACCOUNT_FLAG)
        .filter(|arg| {
            current
                .try_contains_id(arg.get_id().as_str())
                .unwrap_or(false)
                && current.value_source(arg.get_id().as_str()) == Some(ValueSource::CommandLine)
        })
        .filter_map(|arg| arg.get_long().map(|long| format!("--{long}")))
        .collect();
    (path, flags)
}

/// Whether help text lists `flag` as a whole word (`--yes` is not found in
/// `--yes-really`).
fn help_mentions_flag(help: &str, flag: &str) -> bool {
    let boundary = |c: Option<char>| c.is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '-'));
    help.match_indices(flag).any(|(at, _)| {
        boundary(help[..at].chars().next_back()) && boundary(help[at + flag.len()..].chars().next())
    })
}

/// What the pinned binary's `--help` says about this invocation.
#[derive(Debug, PartialEq)]
enum PinnedSupport {
    /// It knows the command and every flag passed (or could not be asked).
    Supported,
    /// It has no such command.
    UnknownCommand,
    /// It knows the command but not these flags.
    UnknownFlags(Vec<String>),
}

fn pinned_support(help: Option<&str>, flags: &[String]) -> PinnedSupport {
    let Some(help) = help else {
        return PinnedSupport::UnknownCommand;
    };
    let unknown: Vec<String> = flags
        .iter()
        .filter(|flag| !help_mentions_flag(help, flag))
        .cloned()
        .collect();
    if unknown.is_empty() {
        PinnedSupport::Supported
    } else {
        PinnedSupport::UnknownFlags(unknown)
    }
}

/// `<pinned> <path...> --help`: `Some(help)` when it answers, `None` when it
/// says the command does not exist, and `Err` when it could not be asked at
/// all (then nothing is concluded and the command re-executes as before).
fn pinned_help(binary_path: &PathBuf, path: &[String]) -> std::result::Result<Option<String>, ()> {
    let output = OsCommand::new(binary_path)
        .args(path)
        .arg("--help")
        .stdin(Stdio::null())
        .output()
        .map_err(|_| ())?;
    if output.status.success() {
        return Ok(Some(String::from_utf8_lossy(&output.stdout).into_owned()));
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    if stderr.contains("unrecognized subcommand") {
        Ok(None)
    } else {
        Err(())
    }
}

/// The plain explanation for a command the pinned CLI would reject with a
/// bare clap error.
fn pin_lacks_message(
    support: &PinnedSupport,
    path: &[String],
    required_version: &str,
    current: &str,
) -> Option<String> {
    let command = format!("forklaunch {}", path.join(" "));
    let what = match support {
        PinnedSupport::Supported => return None,
        PinnedSupport::UnknownCommand => format!("`{command}`"),
        PinnedSupport::UnknownFlags(flags) => format!(
            "{} on `{command}`",
            flags
                .iter()
                .map(|f| format!("`{f}`"))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    };
    Some(format!(
        "This project pins forklaunch CLI v{required_version} (cli_version in .forklaunch/manifest.toml), so your command would run with v{required_version}, which does not have {what}. You ran v{current}, which does.\n\
         To use it, bump the pin: forklaunch change application --cli-version {current}\n\
         Or run the command without it."
    ))
}

pub(crate) fn precheck_version(
    matches: &ArgMatches,
    subcommand: &str,
) -> Result<VersionCheckOutcome> {
    precheck_version_in(None, matches, subcommand)
}

/// `precheck_version`, with this CLI's command definition so a command the
/// pinned binary lacks is explained before it is handed over.
pub(crate) fn precheck_version_in(
    cli: Option<&Command>,
    matches: &ArgMatches,
    subcommand: &str,
) -> Result<VersionCheckOutcome> {
    if subcommand == "init" {
        if let Some((child, _)) = matches.subcommand() {
            if child == "application" {
                return Ok(VersionCheckOutcome::SkipWhitelisted);
            }
        }
    }

    // The keyring belongs to the machine, not to the project the command
    // happens to be typed in. Handing these to a project-pinned older CLI
    // would give `account` to a binary that has never heard of it.
    if matches!(subcommand, "account" | "login" | "logout" | "model") {
        return Ok(VersionCheckOutcome::SkipWhitelisted);
    }

    // `mcp` speaks JSON-RPC on stdout, so it must never print the pin prompt there or re-exec a
    // pinned binary that may predate the command. It serves its own embedded skills and tells
    // the agent which `npx -y forklaunch@<pin> mcp` to run when the app is pinned elsewhere.
    if subcommand == "mcp" {
        return Ok(VersionCheckOutcome::SkipWhitelisted);
    }

    // Changing the pin must run in the explicitly invoked CLI, not the old
    // pinned binary that the user is replacing. Other changes remain pinned.
    if subcommand == "change"
        && let Some(("application", application)) = matches.subcommand()
        && application
            .try_get_one::<String>("cli-version")
            .ok()
            .flatten()
            .is_some()
    {
        return Ok(VersionCheckOutcome::SkipWhitelisted);
    }

    let manifest_root = invocation_manifest_root(matches);
    let Some(manifest_root) = manifest_root else {
        return Ok(VersionCheckOutcome::SkipNoManifest);
    };
    let Some(required_version) = parse_required_cli_version(&manifest_root) else {
        return Ok(VersionCheckOutcome::Ok);
    };

    let current = current_cli_version();
    if current == required_version || current == "0.0.0" {
        return Ok(VersionCheckOutcome::Ok);
    }

    let mut stdout = StandardStream::stdout(ColorChoice::Always);
    let cached = pinned_binary_path(&required_version)?;
    let binary_path = if cached.exists() {
        cached
    } else {
        log_warn!(
            stdout,
            "This project requires forklaunch CLI v{}, but you are running v{}.",
            required_version,
            current
        );

        // Nobody to ask (an agent, CI): installing the version the project
        // pins is what the person would have said yes to, so do it.
        if crate::core::interactive::is_interactive() {
            let mut line_editor =
                rustyline::Editor::<ArrayCompleter, rustyline::history::DefaultHistory>::new()?;
            let confirm = prompt_for_confirmation(
                &mut line_editor,
                "Do you want to install the required version now? [y/n]: ",
                "--non-interactive",
            )?;
            if !confirm {
                anyhow::bail!(
                    "Version mismatch. Aborting as per user choice. Run it with the pinned CLI instead: {}",
                    pinned_command(&required_version)
                );
            }
        } else {
            log_info!(
                stdout,
                "No terminal to ask: installing forklaunch CLI v{} automatically.",
                required_version
            );
        }

        let platform = platform_triple()?;
        log_info!(
            stdout,
            "Installing forklaunch CLI v{} for {}...",
            required_version,
            platform
        );

        let binary_path = download_binary(&required_version).map_err(|error| {
            anyhow::anyhow!(
                "Could not install forklaunch CLI v{}: {}. Run it with the pinned CLI instead: {}",
                required_version,
                error,
                pinned_command(&required_version)
            )
        })?;

        log_ok!(
            stdout,
            "Installed forklaunch CLI v{} at {}",
            required_version,
            binary_path.display()
        );
        binary_path
    };

    // A flag (or command) this CLI has and the pinned one lacks would end in
    // a bare "unexpected argument" from the pinned binary. Say why instead.
    if let Some(cli) = cli {
        let (path, flags) = invoked_path_and_flags(cli, matches, subcommand);
        if let Ok(help) = pinned_help(&binary_path, &path) {
            let support = pinned_support(help.as_deref(), &flags);
            if let Some(message) = pin_lacks_message(&support, &path, &required_version, current)
            {
                anyhow::bail!(message);
            }
        }
    }

    log_info!(
        stdout,
        "Re-executing your command with forklaunch v{}...",
        required_version
    );

    // The pinned binary runs as the account this invocation resolved. One
    // that knows the keyring is simply told which; one that predates it only
    // ever reads `~/.forklaunch/token`, so that path is held on the account
    // until the command finishes.
    let selection = super::accounts::selection()?;
    let mut command = OsCommand::new(&binary_path);
    let handoff = if supports_accounts(&binary_path) {
        if selection.source != super::accounts::AccountSource::Default
            && let Some(name) = &selection.name
        {
            command.env(super::accounts::ACCOUNT_ENV, name);
        }
        command.args(args().skip(1));
        None
    } else {
        command.args(without_account_flag(args().skip(1)));
        command.env_remove(super::accounts::ACCOUNT_ENV);
        super::accounts::handoff(&super::accounts::forklaunch_dir()?, &selection)?
    };

    let mut child = command
        .current_dir(current_dir().unwrap_or_else(|_| PathBuf::from(".")))
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .spawn()?;

    let status = child.wait()?;
    // `exit` runs no destructors, and the hand-off must be released first.
    drop(handoff);

    match status.code() {
        Some(code) => {
            exit(code);
        }
        None => {
            log_warn!(
                stdout,
                "forklaunch v{} at {} was stopped by a signal. Please re-run your command.",
                required_version,
                binary_path.display()
            );
            Ok(VersionCheckOutcome::ReexecNotSupported)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fallback_names_the_exact_pinned_command() {
        let args = ["depcheck", "-p", "my app"].iter().map(|s| s.to_string());
        assert_eq!(
            pinned_command_for("1.42.2", args),
            "npx -y forklaunch@1.42.2 depcheck -p 'my app'"
        );
    }

    fn cli() -> Command {
        use clap::{Arg, ArgAction};
        Command::new("forklaunch")
            .arg(Arg::new("account").long("account").global(true))
            .subcommand(
                Command::new("deploy").subcommand(
                    Command::new("create")
                        .arg(Arg::new("release").long("release"))
                        .arg(Arg::new("yes").long("yes").action(ArgAction::SetTrue))
                        .arg(
                            Arg::new("acknowledge-dedicated")
                                .long("acknowledge-dedicated")
                                .action(ArgAction::SetTrue),
                        )
                        .arg(Arg::new("timeout").long("timeout").default_value("45"))
                        .arg(Arg::new("secret").long("secret").hide(true)),
                ),
            )
    }

    fn path_and_flags(argv: &[&str]) -> (Vec<String>, Vec<String>) {
        let cli = cli();
        let matches = cli.clone().try_get_matches_from(argv).unwrap();
        let (cmd, sub) = matches.subcommand().unwrap();
        invoked_path_and_flags(&cli, sub, cmd)
    }

    #[test]
    fn the_flags_passed_to_the_deepest_command_are_collected() {
        let (path, flags) = path_and_flags(&[
            "forklaunch",
            "deploy",
            "create",
            "--release",
            "1.0.0",
            "--acknowledge-dedicated",
            "--secret",
            "x",
            "--account",
            "pact",
        ]);
        assert_eq!(path, ["deploy", "create"]);
        // Not the defaulted --timeout, the hidden --secret or the global --account.
        assert_eq!(flags, ["--release", "--acknowledge-dedicated"]);
    }

    #[test]
    fn flags_are_matched_as_whole_words() {
        let help = "Options:\n      --yes-really  x\n      --release <RELEASE>  y\n  -y, --yes\n";
        assert!(help_mentions_flag(help, "--release"));
        assert!(help_mentions_flag(help, "--yes"));
        assert!(!help_mentions_flag("      --yes-really  x\n", "--yes"));
        assert!(!help_mentions_flag("      --cluster-type <T>\n", "--cluster"));
        assert!(!help_mentions_flag("", "--yes"));
    }

    /// 2026-12-05: a newer CLI's `deploy create --acknowledge-dedicated` was
    /// handed to a project's pinned older binary, which answered with a bare
    /// "unexpected argument".
    #[test]
    fn a_flag_the_pinned_cli_lacks_is_explained() {
        let help = "Usage: forklaunch deploy create [OPTIONS]\n      --release <RELEASE>\n  -y, --yes\n";
        let flags = vec!["--release".to_string(), "--acknowledge-dedicated".to_string()];
        let support = pinned_support(Some(help), &flags);
        assert_eq!(
            support,
            PinnedSupport::UnknownFlags(vec!["--acknowledge-dedicated".to_string()])
        );
        let path = vec!["deploy".to_string(), "create".to_string()];
        let message = pin_lacks_message(&support, &path, "1.40.0", "1.46.0").unwrap();
        assert!(message.contains("pins forklaunch CLI v1.40.0"), "{message}");
        assert!(
            message.contains("does not have `--acknowledge-dedicated` on `forklaunch deploy create`"),
            "{message}"
        );
        assert!(message.contains("You ran v1.46.0"), "{message}");
        assert!(
            message.contains("forklaunch change application --cli-version 1.46.0"),
            "{message}"
        );
    }

    #[test]
    fn a_command_the_pinned_cli_lacks_is_explained() {
        let path = vec!["config".to_string(), "copy".to_string()];
        let message =
            pin_lacks_message(&pinned_support(None, &[]), &path, "1.40.0", "1.46.0").unwrap();
        assert!(message.contains("does not have `forklaunch config copy`"), "{message}");
    }

    #[test]
    fn nothing_is_said_when_the_pinned_cli_knows_everything() {
        let support = pinned_support(Some("  -y, --yes\n"), &["--yes".to_string()]);
        assert_eq!(support, PinnedSupport::Supported);
        assert!(pin_lacks_message(&support, &[], "1.40.0", "1.46.0").is_none());
    }

    /// The pinned binary is asked through its own `--help`: a stand-in
    /// script answers the way clap does.
    #[cfg(unix)]
    #[test]
    fn the_pinned_binary_is_asked_through_its_help() {
        let dir = std::env::temp_dir().join(format!("pin-help-{}", std::process::id()));
        create_dir_all(&dir).unwrap();
        let binary = dir.join("forklaunch-1.40.0");
        std::fs::write(
            &binary,
            "#!/bin/sh\nif [ \"$2\" = copy ]; then echo \"error: unrecognized subcommand 'copy'\" >&2; exit 2; fi\nif [ \"$2\" = broken ]; then echo boom >&2; exit 1; fi\necho \"      --release <RELEASE>\"\n",
        )
        .unwrap();
        let mut perms = metadata(&binary).unwrap().permissions();
        perms.set_mode(0o755);
        set_permissions(&binary, perms).unwrap();

        let args = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let help = pinned_help(&binary, &args(&["deploy", "create"])).unwrap();
        assert!(help.unwrap().contains("--release"));
        assert_eq!(pinned_help(&binary, &args(&["config", "copy"])), Ok(None));
        // Any other failure concludes nothing.
        assert_eq!(pinned_help(&binary, &args(&["config", "broken"])), Err(()));
        let _ = std::fs::remove_dir_all(dir);
    }

    fn strip(list: &[&str]) -> Vec<String> {
        without_account_flag(list.iter().map(|s| s.to_string()))
    }

    /// A pinned binary that predates the keyring rejects `--account`, so the
    /// flag (in either spelling) is dropped and nothing else is touched.
    #[test]
    fn the_account_flag_is_stripped_for_a_binary_that_would_reject_it() {
        assert_eq!(
            strip(&["--account", "pact", "release", "create", "--yes"]),
            ["release", "create", "--yes"]
        );
        assert_eq!(
            strip(&["deploy", "create", "--account=pact", "--yes"]),
            ["deploy", "create", "--yes"]
        );
        assert_eq!(
            strip(&["cloud-account", "link", "--account-id", "1"]),
            ["cloud-account", "link", "--account-id", "1"]
        );
    }
}
