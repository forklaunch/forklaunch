use anyhow::Result;
use clap::{ArgMatches, Command};
use create::CreateCommand;
use eject::EjectCommand;
use info::InfoCommand;
use list::ListCommand;

use crate::{CliCommand, core::command::command};

mod create;
mod eject;
mod git;
mod info;
mod list;
mod manifest_generator;
pub(crate) mod s3_upload;
mod set_current;
mod shared;

#[derive(Debug)]
pub(crate) struct ReleaseCommand {
    create: CreateCommand,
    set_current: set_current::SetCurrentCommand,
    info: InfoCommand,
    list: ListCommand,
    eject: EjectCommand,
}

impl ReleaseCommand {
    pub(crate) fn new() -> Self {
        Self {
            create: CreateCommand::new(),
            set_current: set_current::SetCurrentCommand::new(),
            info: InfoCommand::new(),
            list: ListCommand::new(),
            eject: EjectCommand::new(),
        }
    }
}

impl CliCommand for ReleaseCommand {
    fn command(&self) -> Command {
        command("release", "Release management")
            .subcommand(self.create.command())
            .subcommand(self.info.command())
            .subcommand(self.list.command())
            .subcommand(self.eject.command())
            .subcommand(self.set_current.command())
    }

    fn handler(&self, matches: &ArgMatches) -> Result<()> {
        match matches.subcommand() {
            Some(("create", sub_matches)) => self.create.handler(sub_matches),
            Some(("info", sub_matches)) => self.info.handler(sub_matches),
            Some(("list", sub_matches)) => self.list.handler(sub_matches),
            Some(("eject", sub_matches)) => self.eject.handler(sub_matches),
            Some(("set-current", sub_matches)) => self.set_current.handler(sub_matches),
            // Default to create for convenience
            None => self.create.handler(matches),
            _ => unreachable!(),
        }
    }
}

mod prebuilt;

mod website;
