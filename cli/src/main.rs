use account::AccountCommand;
use admin::AdminCommand;
use alerts::AlertsCommand;
use analyze::AnalyzeCommand;
use anyhow::Result;
use app::AppCommand;
use change::ChangeCommand;
use clap::{ArgMatches, Command, command};
use cloud_account::CloudAccountCommand;
use compliance::ComplianceCommand;
use config::ConfigCommand;
use context::ContextCommand;
use data::DataCommand;
use delete::DeleteCommand;
use depcheck::DepcheckCommand;
use deploy::DeployCommand;
use dlq::DlqCommand;
use drift::DriftCommand;
use eject::EjectCommand;
use environment::EnvironmentCommand;
use evidence::EvidenceCommand;
use gateway::GatewayCommand;
use github::GithubCommand;
use infra::InfraCommand;
use init::InitCommand;
use integrate::IntegrateCommand;
use login::LoginCommand;
use logout::LogoutCommand;
use managed::ManagedCommand;
use mcp::McpCommand;
use notifiers::NotifiersCommand;
use observe::ObserveCommand;
use openapi::OpenApiCommand;
use org::OrgCommand;
use payments::PaymentsCommand;
use release::ReleaseCommand;
use run::{RunCommand, ShellCommand};
use score::ScoreCommand;
use security::SecurityCommand;
use sms::SmsCommand;
use sync::SyncCommand;
use version::VersionCommand;
use whoami::WhoAmICommand;
use worker::WorkerCommand;

use crate::sdk::SdkCommand;

mod alerts;
mod analyze;
mod constants;
mod score;
#[macro_use]
mod core;
mod account;
mod admin;
mod app;
mod change;
mod cloud_account;
mod compliance;
mod config;
mod context;
mod data;
mod delete;
mod depcheck;
mod deploy;
mod dev;
mod dlq;
mod drift;
mod eject;
mod environment;
mod evidence;
mod gateway;
mod github;
mod infra;
mod init;
mod integrate;
mod login;
mod logout;
mod managed;
mod mcp;
mod model;
mod notifiers;
mod observe;
mod openapi;
mod org;
mod payments;
mod prompt;
mod release;
mod run;
mod sdk;
mod security;
mod sms;
mod sync;
mod version;
mod voice;
mod whoami;
mod worker;

pub(crate) trait CliCommand {
    fn command(&self) -> Command;
    fn handler(&self, matches: &ArgMatches) -> Result<()>;
}

fn main() -> Result<()> {
    // inject token into init, config
    let alerts = AlertsCommand::new();
    let init = InitCommand::new();
    let analyze = AnalyzeCommand::new();
    let score = ScoreCommand::new();
    let security = SecurityCommand;
    let change = ChangeCommand::new();
    let account = AccountCommand::new();
    let cloud_account = CloudAccountCommand::new();
    let compliance = ComplianceCommand::new();
    let data = DataCommand::new();
    let config = ConfigCommand::new();
    let context = ContextCommand::new();
    let delete = DeleteCommand::new();
    let depcheck = DepcheckCommand::new();
    let deploy = DeployCommand::new();
    let dev = dev::DevCommand;
    let dlq = DlqCommand::new();
    let drift = DriftCommand::new();
    let eject = EjectCommand::new();
    let environment = EnvironmentCommand::new();
    let infra = InfraCommand::new();
    let github = GithubCommand::new();
    let app = AppCommand::new();
    let integrate = IntegrateCommand::new();
    let login = LoginCommand::new();
    let model = model::ModelCommand;
    let logout = LogoutCommand::new();
    let managed = ManagedCommand::new();
    let mcp = McpCommand::new();
    let notifiers = NotifiersCommand::new();
    let observe = ObserveCommand::new();
    let openapi = OpenApiCommand::new();
    let org = OrgCommand::new();
    let payments = PaymentsCommand::new();
    let evidence = EvidenceCommand::new();
    let sms = SmsCommand::new();
    let gateway = GatewayCommand::new();
    let admin = AdminCommand::new();
    let release = ReleaseCommand::new();
    let run = RunCommand::new();
    let shell = ShellCommand::new();
    let sdk = SdkCommand::new();
    let whoami = WhoAmICommand::new();
    let version = VersionCommand::new();
    let voice = voice::VoiceCommand::new();
    let sync = SyncCommand::new();
    let worker = WorkerCommand::new();

    let cli = command!()
        .propagate_version(true)
        .arg_required_else_help(true)
        .subcommand_required(true)
        .arg(
            clap::Arg::new(crate::core::accounts::ACCOUNT_FLAG)
                .long("account")
                .global(true)
                .value_name("NAME")
                .help(
                    "Run as this account from the keyring (see `forklaunch account`). \
                     Also settable with FORKLAUNCH_ACCOUNT",
                ),
        )
        .subcommand(account.command())
        .subcommand(alerts.command())
        .subcommand(app.command())
        .subcommand(init.command())
        .subcommand(analyze.command())
        .subcommand(score.command())
        .subcommand(security.command())
        .subcommand(delete.command())
        .subcommand(change.command())
        .subcommand(cloud_account.command())
        .subcommand(compliance.command())
        .subcommand(data.command())
        .subcommand(eject.command())
        .subcommand(depcheck.command())
        .subcommand(config.command())
        .subcommand(context.command())
        .subcommand(deploy.command())
        .subcommand(dev.command())
        .subcommand(dlq.command())
        .subcommand(drift.command())
        .subcommand(environment.command())
        .subcommand(infra.command())
        .subcommand(github.command())
        .subcommand(integrate.command())
        .subcommand(openapi.command())
        .subcommand(org.command())
        .subcommand(payments.command())
        .subcommand(evidence.command())
        .subcommand(sms.command())
        .subcommand(gateway.command())
        .subcommand(admin.command())
        .subcommand(release.command())
        .subcommand(run.command())
        .subcommand(shell.command())
        .subcommand(login.command())
        .subcommand(model.command())
        .subcommand(logout.command())
        .subcommand(managed.command())
        .subcommand(mcp.command())
        .subcommand(notifiers.command())
        .subcommand(observe.command())
        .subcommand(sdk.command())
        .subcommand(whoami.command())
        .subcommand(version.command())
        .subcommand(voice.command())
        .subcommand(sync.command())
        .subcommand(worker.command());
    let matches = cli.clone().get_matches();

    // Offline security reviews must never select a login or run a binary
    // pinned by the unrelated workspace where the reviewer was invoked.
    if let Some((cmd, sub_matches)) = matches.subcommand()
        && cmd != "security"
    {
        // Before anything reads a token, and before a pinned binary is
        // re-executed with the account this invocation resolved.
        crate::core::accounts::init_selection(&matches, sub_matches)?;
        crate::core::version_check::precheck_version_in(Some(&cli), sub_matches, cmd)?;
    }

    let result = match matches.subcommand() {
        Some(("account", sub_matches)) => account.handler(sub_matches),
        Some(("alerts", sub_matches)) => alerts.handler(sub_matches),
        Some(("app", sub_matches)) => app.handler(sub_matches),
        Some(("init", sub_matches)) => init.handler(sub_matches),
        Some(("analyze", sub_matches)) => analyze.handler(sub_matches),
        Some(("score", sub_matches)) => score.handler(sub_matches),
        Some(("security", sub_matches)) => security.handler(sub_matches),
        Some(("change", sub_matches)) => change.handler(sub_matches),
        Some(("cloud-account", sub_matches)) => cloud_account.handler(sub_matches),
        Some(("compliance", sub_matches)) => compliance.handler(sub_matches),
        Some(("data", sub_matches)) => data.handler(sub_matches),
        Some(("config", sub_matches)) => config.handler(sub_matches),
        Some(("context", sub_matches)) => context.handler(sub_matches),
        Some(("delete", sub_matches)) => delete.handler(sub_matches),
        Some(("depcheck", sub_matches)) => depcheck.handler(sub_matches),
        Some(("deploy", sub_matches)) => deploy.handler(sub_matches),
        Some(("dev", sub_matches)) => dev.handler(sub_matches),
        Some(("dlq", sub_matches)) => dlq.handler(sub_matches),
        Some(("drift", sub_matches)) => drift.handler(sub_matches),
        Some(("eject", sub_matches)) => eject.handler(sub_matches),
        Some(("environment", sub_matches)) => environment.handler(sub_matches),
        Some(("infra", sub_matches)) => infra.handler(sub_matches),
        Some(("github", sub_matches)) => github.handler(sub_matches),
        Some(("integrate", sub_matches)) => integrate.handler(sub_matches),
        Some(("openapi", sub_matches)) => openapi.handler(sub_matches),
        Some(("org", sub_matches)) => org.handler(sub_matches),
        Some(("payments", sub_matches)) => payments.handler(sub_matches),
        Some(("evidence", sub_matches)) => evidence.handler(sub_matches),
        Some(("sms", sub_matches)) => sms.handler(sub_matches),
        Some(("gateway", sub_matches)) => gateway.handler(sub_matches),
        Some(("admin", sub_matches)) => admin.handler(sub_matches),
        Some(("release", sub_matches)) => release.handler(sub_matches),
        Some(("run", sub_matches)) => run.handler(sub_matches),
        Some(("shell", sub_matches)) => shell.handler(sub_matches),
        Some(("login", sub_matches)) => login.handler(sub_matches),
        Some(("model", sub_matches)) => model.handler(sub_matches),
        Some(("logout", sub_matches)) => logout.handler(sub_matches),
        Some(("managed", sub_matches)) => managed.handler(sub_matches),
        Some(("mcp", sub_matches)) => mcp.handler(sub_matches),
        Some(("notifiers", sub_matches)) => notifiers.handler(sub_matches),
        Some(("observe", sub_matches)) => observe.handler(sub_matches),
        Some(("sdk", sub_matches)) => sdk.handler(sub_matches),
        Some(("whoami", sub_matches)) => whoami.handler(sub_matches),
        Some(("version", sub_matches)) => version.handler(sub_matches),
        Some(("voice", sub_matches)) => voice.handler(sub_matches),
        Some(("sync", sub_matches)) => sync.handler(sub_matches),
        Some(("worker", sub_matches)) => worker.handler(sub_matches),
        _ => unreachable!(),
    };

    match result {
        Ok(_) => result,
        Err(error) => {
            // An outcome that is not a failure (a deploy parked for approval, a
            // wait the CLI gave up on) reports its own exit code so a script can
            // tell it from a real error; everything else stays exit 1.
            let code = crate::core::exit_code::exit_code_for(&error);
            if code == 1 {
                if matches.subcommand_name() == Some("security") {
                    return Err(error);
                }
                // A failure under another organization's login reads like a
                // missing application or a permission problem; say which
                // stored account fits.
                return Err(match crate::core::accounts::current_wrong_account_hint() {
                    Some(hint) => anyhow::anyhow!("{error:#}\n\n{hint}"),
                    None => error,
                });
            }
            eprintln!("{}", error);
            std::process::exit(code);
        }
    }
}
