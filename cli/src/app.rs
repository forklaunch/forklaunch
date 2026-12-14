use anyhow::Result;
use clap::{ArgMatches, Command};
use compute::ComputeCommand;
use controller::ControllerCommand;
use controls::ControlsCommand;
use create::CreateCommand;
use domain::DomainCommand;
use hosting::HostingCommand;
use log_limit::LogLimitCommand;
use readiness::ReadinessCommand;
use resize::ResizeCommand;
use route::RouteCommand;
use schedule::ScheduleCommand;
use services::ServicesCommand;
use website::WebsiteCommand;

use crate::{CliCommand, core::command::command};

mod compute;
mod controller;
mod controls;
mod create;
mod domain;
mod hosting;
mod log_limit;
mod readiness;
mod resize;
mod route;
mod schedule;
mod services;
mod website;

#[derive(Debug)]
pub(crate) struct AppCommand {
    controls: ControlsCommand,
    create: CreateCommand,
    compute: ComputeCommand,
    services: ServicesCommand,
    domain: DomainCommand,
    hosting: HostingCommand,
    log_limit: LogLimitCommand,
    readiness: ReadinessCommand,
    resize: ResizeCommand,
    route: RouteCommand,
    schedule: ScheduleCommand,
    controller: ControllerCommand,
    website: WebsiteCommand,
}

impl AppCommand {
    pub(crate) fn new() -> Self {
        Self {
            controls: ControlsCommand,
            create: CreateCommand::new(),
            compute: ComputeCommand::new(),
            services: ServicesCommand::new(),
            domain: DomainCommand::new(),
            hosting: HostingCommand::new(),
            log_limit: LogLimitCommand::new(),
            readiness: ReadinessCommand::new(),
            resize: ResizeCommand::new(),
            route: RouteCommand::new(),
            schedule: ScheduleCommand::new(),
            controller: ControllerCommand::new(),
            website: WebsiteCommand::new(),
        }
    }
}

impl CliCommand for AppCommand {
    fn command(&self) -> Command {
        command("app", "Manage platform applications")
            .subcommand_required(true)
            .subcommand(self.controls.command())
            .subcommand(self.create.command())
            .subcommand(self.compute.command())
            .subcommand(self.services.command())
            .subcommand(self.domain.command())
            .subcommand(self.hosting.command())
            .subcommand(self.log_limit.command())
            .subcommand(self.readiness.command())
            .subcommand(self.resize.command())
            .subcommand(self.route.command())
            .subcommand(self.schedule.command())
            .subcommand(self.controller.command())
            .subcommand(self.website.command())
    }

    fn handler(&self, matches: &ArgMatches) -> Result<()> {
        match matches.subcommand() {
            Some(("controls", matches)) => self.controls.handler(matches),
            Some(("create", matches)) => self.create.handler(matches),
            Some(("compute", matches)) => self.compute.handler(matches),
            Some(("services", matches)) => self.services.handler(matches),
            Some(("domain", matches)) => self.domain.handler(matches),
            Some(("hosting", matches)) => self.hosting.handler(matches),
            Some(("log-limit", matches)) => self.log_limit.handler(matches),
            Some(("readiness", matches)) => self.readiness.handler(matches),
            Some(("resize", matches)) => self.resize.handler(matches),
            Some(("route", matches)) => self.route.handler(matches),
            Some(("schedule", matches)) => self.schedule.handler(matches),
            Some(("controller", matches)) => self.controller.handler(matches),
            Some(("website", matches)) => self.website.handler(matches),
            _ => unreachable!(),
        }
    }
}
