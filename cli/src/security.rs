//! Local review commands. Only the explicitly selected platform checkout can
//! supply executable code. A report directory is always treated as data.
use std::{
    collections::BTreeMap,
    env,
    fs::{self, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf, absolute},
    process::{Command as Process, Stdio},
};

use anyhow::{Context, Result, bail, ensure};
use clap::{Arg, ArgAction, ArgMatches, Command};

use crate::{
    CliCommand,
    core::{exit_code::ExitWith, forklaunch_state::sha256_hex},
};

pub(crate) struct SecurityCommand;

const STUDIO: &str = "src/modules/studio-orchestrator";
const WATCH: [&str; 6] = [
    "api/controllers",
    "scripts/security-report",
    "domain",
    "rubric",
    "__test__",
    "vendor/proof-engine",
];
const ARTIFACTS: [(&str, &str); 6] = [
    ("json", "report.json"),
    ("html", "report.html"),
    ("summary", "summary.md"),
    ("pdf", "report.pdf"),
    ("form", "scope-and-retest.pdf"),
    ("lean", "conventions.lean"),
];

fn option(name: &'static str, help: &'static str) -> Arg {
    Arg::new(name).long(name).help(help)
}

impl CliCommand for SecurityCommand {
    fn command(&self) -> Command {
        Command::new("security")
            .about("Review platform changes, repository architecture, service conventions, saved report cards or signed releases offline")
            .subcommand_required(true)
            .arg_required_else_help(true)
            .arg(option("platform-dir","Trusted platform repository root (or absolute FL_PLATFORM_DIR). Runs code from this checkout.").global(true))
            .subcommand(Command::new("assess")
                .about("Run regression checks on the ForkLaunch platform checkout only")
                .arg(option("out","New report directory outside the checkout (default: a fresh temporary directory)"))
                .arg(option("previous","Prior clean report.json for the comparison base"))
                .arg(option("base","Full Git commit to compare against")))
            .subcommand(Command::new("architecture")
                .about("Learn conventions from the current repository and check the sampled observations with Lean")
                .arg(option("project","Directory containing the project to review").required(true))
                .arg(option("baseline","Trusted architecture report.json with prior conventions to check").value_name("PATH"))
                .arg(option("out","New report directory outside the source tree").required(true)))
            .subcommand(Command::new("conventions")
                .about("Check your ForkLaunch service's TypeScript controller declarations against a trusted commit")
                .arg(option("project","Owned service directory containing api/controllers").required(true))
                .arg(option("base","Full Git SHA of an earlier trusted revision").required(true))
                .arg(option("out","New directory for the JSON, HTML and Lean review").required(true)))
            .subcommand(Command::new("watch")
                .about("Rerun the platform checks on relevant saves until interrupted"))
            .subcommand(Command::new("report")
                .about("Check report file integrity, export a file, or review a saved v3 card")
                .arg(Arg::new("directory").value_name("DIR")
                    .help("Report directory containing SHA256SUMS.txt. Checksums alone do not verify a release.")
                    .required_unless_present("card").conflicts_with("card"))
                .arg(option("card","Saved v3 report card for offline coverage review").requires_all(["app","out"]))
                .arg(option("app","Short application identifier for the saved card").requires("card"))
                .arg(option("pdf","Generate a PDF coverage review of the saved card").requires("card").action(ArgAction::SetTrue))
                .arg(option("format","Export one checksummed artifact").requires_all(["directory","out"])
                    .value_parser(ARTIFACTS.map(|(kind,_)| kind)))
                .arg(option("out","New file for export, or a new report directory with --card")))
            .subcommand(Command::new("verify")
                .about("Verify a signed release snapshot against an independently approved scope")
                .arg(option("release","Signed release JSON").required(true))
                .arg(option("signature","Detached Ed25519 signature").required(true))
                .arg(option("key","Trusted issuer public key in PEM format").required(true))
                .arg(option("expect","Independently approved scope JSON").required(true))
                .arg(option("at","UTC time for historical replay (default: current UTC time)"))
                .arg(option("out","New release report directory").required(true))
                .arg(option("pdf","Also generate the PDF report and review form").action(ArgAction::SetTrue)))
    }

    fn handler(&self, matches: &ArgMatches) -> Result<()> {
        let (action, args) = matches.subcommand().context("Choose a security command")?;
        if action == "report" && args.contains_id("directory") {
            return export_report(args);
        }
        let home = checkout(
            args.get_one::<String>("platform-dir"),
            env::var_os("FL_PLATFORM_DIR").map(PathBuf::from),
        )?;
        let status = reviewer(&home, action, args)?.status().context(
            "Cannot run the local reviewer. Check Node and the trusted platform checkout",
        )?;
        review_status(action, status.code())
    }
}

fn review_status(action: &str, code: Option<i32>) -> Result<()> {
    match code {
        Some(0) => Ok(()),
        Some(2) if action == "architecture" => Err(ExitWith::new(
            2,
            "The review found exceptions to the repository's architectural conventions.",
        )),
        Some(3) if action == "architecture" => Err(ExitWith::new(
            3,
            "The architecture review is incomplete. Check the sample coverage and Lean results.",
        )),
        Some(2) if action == "conventions" => Err(ExitWith::new(
            2,
            "Controller declarations differ from the learned conventions. Review the changes.",
        )),
        Some(2) => Err(ExitWith::new(
            2,
            "The review found a failure or open exception.",
        )),
        Some(3) => Err(ExitWith::new(3, "The review requires additional evidence.")),
        Some(other) => Err(ExitWith::new(
            other,
            "The local reviewer could not complete.",
        )),
        None => bail!("The local reviewer was interrupted."),
    }
}

fn checkout(flag: Option<&String>, from_env: Option<PathBuf>) -> Result<PathBuf> {
    let root = match flag {
        Some(path) if !path.trim().is_empty() => PathBuf::from(path),
        None if from_env.as_ref().is_some_and(|path| path.is_absolute()) => from_env.unwrap(),
        _ => bail!(
            "Select a trusted platform checkout with --platform-dir PATH or an absolute FL_PLATFORM_DIR."
        ),
    };
    let root = root
        .canonicalize()
        .context("Cannot open the platform checkout")?;
    let studio = root
        .join(STUDIO)
        .canonicalize()
        .context("Missing platform Studio Orchestrator directory")?;
    ensure!(
        studio.starts_with(&root),
        "The module directory is outside the selected checkout."
    );
    let package: serde_json::Value =
        serde_json::from_slice(&read_file(&studio.join("package.json"), 1024 * 1024)?)?;
    ensure!(
        package["name"] == "@forklaunch-platform/studio-orchestrator",
        "The selected directory is not the platform checkout."
    );
    Ok(studio)
}

fn reviewer(studio: &Path, action: &str, args: &ArgMatches) -> Result<Process> {
    let script = match action {
        "assess" | "watch" => "change.mjs",
        "architecture" => "architecture/review.mts",
        "conventions" => "run-conventions.mjs",
        "verify" | "report" => "run.mjs",
        _ => bail!("Unknown local review command."),
    };
    let entry = studio
        .join("scripts/security-report")
        .join(script)
        .canonicalize()
        .context("Missing reviewer in this platform checkout")?;
    ensure!(
        entry.starts_with(studio) && entry.is_file(),
        "Invalid reviewer entry point."
    );
    let mut process = Process::new("node");
    process.env_clear().current_dir(studio).stdin(Stdio::null());
    // Keep injection hooks (in particular NODE_OPTIONS), account selection,
    // cloud tokens and application secrets out of the review process.
    for name in [
        "PATH",
        "HOME",
        "TMPDIR",
        "TEMP",
        "TMP",
        "SystemRoot",
        "LEAN_BIN",
        "PYTHON",
    ] {
        if let Some(value) = env::var_os(name) {
            process.env(name, value);
        }
    }
    if action == "watch" {
        for area in WATCH {
            process.arg(format!("--watch-path={area}"));
        }
    }
    if action == "architecture" {
        process.args(["--import", "tsx"]);
    }
    process.arg(entry);
    // Resolve caller-relative files before switching the child's directory.
    let paths: &[&str] = match action {
        "assess" => &["previous", "out"],
        "architecture" => &["project", "baseline", "out"],
        "conventions" => &["project", "out"],
        "verify" => &["release", "signature", "key", "expect", "out"],
        "report" => &["card", "out"],
        _ => &[],
    };
    for &name in paths {
        if let Some(file) = args.get_one::<String>(name) {
            ensure!(!file.is_empty(), "An empty path is invalid.");
            let path = absolute(file)?;
            if name == "out" {
                ensure!(!path.try_exists()?, "Choose a new output directory.");
            }
            process.arg(format!("--{name}")).arg(path);
        }
    }
    match action {
        "assess" | "conventions" => {
            if let Some(base) = args.get_one::<String>("base") {
                ensure!(
                    base.len() == 40
                        && base
                            .bytes()
                            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
                    "Supply a full lowercase Git SHA."
                );
                process.arg("--base").arg(base);
            }
        }
        "verify" => {
            let at = args
                .get_one::<String>("at")
                .cloned()
                .unwrap_or_else(crate::core::clock::signed_now);
            process.arg("--at").arg(at);
            if args.get_flag("pdf") {
                process.arg("--pdf");
            }
        }
        "report" => {
            process.arg("--app").arg(
                args.get_one::<String>("app")
                    .context("Missing card label")?,
            );
            if args.get_flag("pdf") {
                process.arg("--pdf");
            }
        }
        _ => {}
    }
    Ok(process)
}

fn read_file(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let metadata = path
        .symlink_metadata()
        .context("Required local file unavailable")?;
    ensure!(
        metadata.is_file() && metadata.len() <= limit,
        "Expected a bounded, regular file."
    );
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(limit + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        !bytes.is_empty() && bytes.len() as u64 <= limit,
        "Empty or oversized file."
    );
    Ok(bytes)
}

fn artifacts(dir: &Path) -> Result<BTreeMap<&'static str, Vec<u8>>> {
    let manifest = String::from_utf8(read_file(&dir.join("SHA256SUMS.txt"), 4096)?)?;
    let mut files = BTreeMap::new();
    for line in manifest.lines() {
        let (hash, file) = line.split_once("  ").context("Invalid checksum entry")?;
        let (kind, name) = ARTIFACTS
            .into_iter()
            .find(|(_, n)| *n == file)
            .context("Unexpected report filename")?;
        ensure!(!files.contains_key(kind), "Duplicate checksum entry.");
        let bytes = read_file(&dir.join(name), 32 * 1024 * 1024)?;
        ensure!(sha256_hex(&bytes) == hash, "Checksum mismatch for {name}.");
        files.insert(kind, bytes);
    }
    ensure!(
        files.contains_key("json") && files.contains_key("html"),
        "Missing required report checksums."
    );
    for (kind, name) in ARTIFACTS {
        if !files.contains_key(kind) {
            ensure!(
                !dir.join(name).try_exists()?,
                "Missing checksum for {name}."
            );
        }
    }
    Ok(files)
}

fn export_report(args: &ArgMatches) -> Result<()> {
    let directory = args
        .get_one::<String>("directory")
        .context("Missing report directory")?;
    let files = artifacts(Path::new(directory))?;
    if let Some(out) = args.get_one::<String>("out") {
        let kind = args
            .get_one::<String>("format")
            .context("Select --format to export a report file")?;
        let data = files
            .get(kind.as_str())
            .context("Requested format was not produced by this run")?;
        let mut options = OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        options
            .open(out)
            .context("Choose a new output file")?
            .write_all(data)?;
        println!("Exported {kind} from the checked report.");
    }
    println!(
        "{} report files match the unsigned checksum manifest. Use 'security verify' for a signed release.",
        files.len()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::exit_code::exit_code_for;
    use tempfile::{TempDir, tempdir};

    fn parse(args: &[&str]) -> ArgMatches {
        SecurityCommand
            .command()
            .try_get_matches_from(args)
            .unwrap()
    }

    fn studio_fixture() -> TempDir {
        let dir = tempdir().unwrap();
        let studio = dir.path().join(STUDIO);
        let scripts = studio.join("scripts/security-report");
        fs::create_dir_all(scripts.join("architecture")).unwrap();
        fs::write(
            studio.join("package.json"),
            r#"{"name":"@forklaunch-platform/studio-orchestrator"}"#,
        )
        .unwrap();
        for file in [
            "change.mjs",
            "run.mjs",
            "run-conventions.mjs",
            "architecture/review.mts",
        ] {
            fs::write(scripts.join(file), b"// fixture").unwrap();
        }
        dir
    }

    #[test]
    fn trust_requires_an_explicit_checkout() {
        assert!(checkout(None, None).is_err());
        assert!(checkout(None, Some(PathBuf::from("."))).is_err());
        let dir = studio_fixture();
        let studio = checkout(None, Some(dir.path().to_owned())).unwrap();
        assert_eq!(studio, dir.path().join(STUDIO).canonicalize().unwrap());
        fs::write(studio.join("package.json"), "{}").unwrap();
        assert!(checkout(None, Some(dir.path().to_owned())).is_err());
    }

    #[test]
    fn assess_and_watch_use_the_same_platform_change_review() {
        let dir = studio_fixture();
        let studio = checkout(None, Some(dir.path().to_owned())).unwrap();
        let matches = parse(&[
            "security",
            "assess",
            "--previous",
            "earlier report.json",
            "--platform-dir",
            "/trusted",
        ]);
        let (action, args) = matches.subcommand().unwrap();
        assert_eq!(args.get_one::<String>("platform-dir").unwrap(), "/trusted");
        let cmd = reviewer(&studio, action, args).unwrap();
        assert_eq!(cmd.get_current_dir(), Some(studio.as_path()));
        let argv = cmd.get_args().map(PathBuf::from).collect::<Vec<_>>();
        assert!(argv[0].ends_with("scripts/security-report/change.mjs"));
        assert_eq!(argv[2], absolute("earlier report.json").unwrap());
        let watch = parse(&["security", "watch"]);
        let cmd = reviewer(&studio, "watch", watch.subcommand().unwrap().1).unwrap();
        assert_eq!(cmd.get_args().count(), WATCH.len() + 1);
        assert_eq!(cmd.get_args().last().unwrap(), argv[0].as_os_str());
    }

    #[test]
    fn architecture_runs_the_trusted_typescript_reviewer_on_the_current_snapshot() {
        let dir = studio_fixture();
        let studio = checkout(None, Some(dir.path().to_owned())).unwrap();
        let out = dir.path().join("architecture report");
        let matches = parse(&[
            "security",
            "architecture",
            "--project",
            "my project",
            "--out",
            out.to_str().unwrap(),
        ]);
        let (action, args) = matches.subcommand().unwrap();
        let cmd = reviewer(&studio, action, args).unwrap();
        assert_eq!(cmd.get_program(), "node");
        assert_eq!(cmd.get_current_dir(), Some(studio.as_path()));
        assert_eq!(
            cmd.get_args().map(PathBuf::from).collect::<Vec<_>>(),
            vec![
                PathBuf::from("--import"),
                PathBuf::from("tsx"),
                studio.join("scripts/security-report/architecture/review.mts"),
                PathBuf::from("--project"),
                absolute("my project").unwrap(),
                PathBuf::from("--out"),
                absolute(&out).unwrap(),
            ]
        );
        fs::create_dir(&out).unwrap();
        assert!(reviewer(&studio, action, args).is_err());
    }

    #[test]
    fn architecture_forwards_the_callers_baseline_to_the_local_reviewer() {
        let dir = studio_fixture();
        let studio = checkout(None, Some(dir.path().to_owned())).unwrap();
        let out = dir.path().join("new review");
        let select = |baseline: &str| {
            let matches = parse(&[
                "security",
                "architecture",
                "--project",
                "catalog",
                "--baseline",
                baseline,
                "--out",
                out.to_str().unwrap(),
            ]);
            let (action, args) = matches.subcommand().unwrap();
            reviewer(&studio, action, args)
        };
        let baseline = "previous review/report.json";
        let cmd = select(baseline).unwrap();
        let argv = cmd.get_args().map(PathBuf::from).collect::<Vec<_>>();
        assert_eq!(
            &argv[3..],
            &[
                PathBuf::from("--project"),
                absolute("catalog").unwrap(),
                PathBuf::from("--baseline"),
                absolute(baseline).unwrap(),
                PathBuf::from("--out"),
                absolute(&out).unwrap(),
            ]
        );
        assert!(select("").is_err());
    }

    #[test]
    fn conventions_use_a_trusted_runner_and_explicit_service_revision() {
        let dir = studio_fixture();
        let studio = checkout(None, Some(dir.path().to_owned())).unwrap();
        let out = dir.path().join("new report");
        let select = |sha: &str| {
            let m = parse(&[
                "security",
                "conventions",
                "--project",
                "my service",
                "--base",
                sha,
                "--out",
                out.to_str().unwrap(),
            ]);
            let (action, args) = m.subcommand().unwrap();
            reviewer(&studio, action, args)
        };
        let sha = "a".repeat(40);
        let cmd = select(&sha).unwrap();
        let argv = cmd.get_args().map(PathBuf::from).collect::<Vec<_>>();
        assert_eq!(
            argv,
            vec![
                studio.join("scripts/security-report/run-conventions.mjs"),
                PathBuf::from("--project"),
                absolute("my service").unwrap(),
                PathBuf::from("--out"),
                absolute(&out).unwrap(),
                PathBuf::from("--base"),
                PathBuf::from(&sha),
            ]
        );
        assert!(select("HEAD").is_err());
        assert!(
            SecurityCommand
                .command()
                .try_get_matches_from([
                    "security",
                    "conventions",
                    "--project",
                    ".",
                    "--out",
                    "review"
                ])
                .is_err()
        );
        fs::create_dir(&out).unwrap();
        assert!(select(&sha).is_err());
    }

    #[test]
    fn saved_cards_and_signed_releases_have_distinct_inputs() {
        let dir = studio_fixture();
        let studio = checkout(None, Some(dir.path().to_owned())).unwrap();
        let out = dir.path().join("new report");
        let out = out.to_str().unwrap();
        for (matches, expected, excluded) in [
            (
                parse(&[
                    "security",
                    "report",
                    "--card",
                    "saved.json",
                    "--app",
                    "example",
                    "--out",
                    out,
                    "--pdf",
                ]),
                "--card",
                "--release",
            ),
            (
                parse(&[
                    "security",
                    "verify",
                    "--release",
                    "data",
                    "--signature",
                    "sig",
                    "--key",
                    "pub",
                    "--expect",
                    "scope",
                    "--out",
                    out,
                    "--pdf",
                ]),
                "--release",
                "--card",
            ),
        ] {
            let (action, args) = matches.subcommand().unwrap();
            let cmd = reviewer(&studio, action, args).unwrap();
            assert!(
                Path::new(cmd.get_args().next().unwrap())
                    .ends_with("scripts/security-report/run.mjs")
            );
            assert!(cmd.get_args().any(|arg| arg == expected));
            assert!(!cmd.get_args().any(|arg| arg == excluded));
            assert!(cmd.get_args().any(|arg| arg == "--pdf"));
            assert_eq!(cmd.get_args().any(|arg| arg == "--at"), action == "verify");
        }
    }

    #[test]
    fn reject_mixed_or_incomplete_commands() {
        for args in [
            vec!["security", "architecture", "--project", "."],
            vec!["security", "architecture", "--out", "review"],
            vec![
                "security",
                "architecture",
                "--project",
                ".",
                "--out",
                "review",
                "--base",
                "HEAD",
            ],
            vec!["security", "verify", "--release", "data", "--out", "x"],
            vec![
                "security", "report", "folder", "--card", "input", "--app", "app", "--out", "out",
            ],
            vec!["security", "report", "folder", "--format", "html"],
            vec!["security", "report", "--card", "saved.json", "--out", "out"],
            vec!["security", "watch", "--out", "reuse"],
        ] {
            assert!(
                SecurityCommand
                    .command()
                    .try_get_matches_from(args)
                    .is_err()
            );
        }
    }

    fn manifest(dir: &Path) -> String {
        let mut text = String::new();
        for (name, body) in [
            ("report.json", "{}"),
            ("report.html", "<p>Review</p>"),
            ("conventions.lean", "-- convention"),
        ] {
            fs::write(dir.join(name), body).unwrap();
            text += &format!("{}  {name}\n", sha256_hex(body.as_bytes()));
        }
        fs::write(dir.join("SHA256SUMS.txt"), &text).unwrap();
        text
    }

    #[test]
    fn checksums_are_required_before_export_and_outputs_are_exclusive() {
        let dir = tempdir().unwrap();
        manifest(dir.path());
        let dest = dir.path().join("export.lean");
        let matches = parse(&[
            "security",
            "report",
            dir.path().to_str().unwrap(),
            "--format",
            "lean",
            "--out",
            dest.to_str().unwrap(),
        ]);
        SecurityCommand.handler(&matches).unwrap();
        assert_eq!(fs::read_to_string(&dest).unwrap(), "-- convention");
        assert!(SecurityCommand.handler(&matches).is_err());
        fs::write(dir.path().join("report.json"), "changed").unwrap();
        assert!(artifacts(dir.path()).is_err());
    }

    #[test]
    fn duplicate_unlisted_and_out_of_directory_files_are_refused() {
        let dir = tempdir().unwrap();
        let sums = manifest(dir.path());
        for extra in [sums.clone(), format!("{}  ../file\n", sha256_hex(b"x"))] {
            fs::write(dir.path().join("SHA256SUMS.txt"), format!("{sums}{extra}")).unwrap();
            assert!(artifacts(dir.path()).is_err());
        }
        manifest(dir.path());
        fs::write(dir.path().join("report.pdf"), b"unchecked").unwrap();
        assert!(artifacts(dir.path()).is_err());
    }

    #[test]
    fn preserves_failure_and_incomplete_exit_codes() {
        for action in ["architecture", "conventions", "assess", "verify"] {
            assert!(review_status(action, Some(0)).is_ok());
            for code in [1, 2, 3] {
                let error = review_status(action, Some(code)).unwrap_err();
                assert_eq!(exit_code_for(&error), code);
            }
            assert!(review_status(action, None).is_err());
        }
    }
}
