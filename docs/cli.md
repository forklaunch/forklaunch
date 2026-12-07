---
title: CLI Reference
category: References
description: Reference for the ForkLaunch CLI commands.
---

## Overview

The ForkLaunch CLI provides commands for managing your application development.

## Project Management Commands

| Command | Description | Alias |
| :------ | :---------- | :---- |
| `forklaunch init` | Initialize a new ForkLaunch project | - |
| `forklaunch add` | Add new components to existing project | - |
| `forklaunch change` | Modify existing project components | - |
| `forklaunch delete` | Delete project components | `del` |
| `forklaunch sync` | Sync existing project components with artifacts | - |
| `forklaunch infra add\|remove` | Add or remove a capability (object store, cache, email, sms, whatsapp, voice, payments, models) in a service's code | - |

## Development Commands

| Command | Description | Alias |
| :------ | :---------- | :---- |
| `forklaunch depcheck` | Check dependency alignment across projects | - |
| `forklaunch eject` | Eject dependencies from ForkLaunch management | - |
| `forklaunch config` | Manage application configuration | - |
| `forklaunch compliance audit-tenancy` | Find code that can reach another tenant's rows ([details](/docs/compliance/overview.md#tenant-isolation-check)) | - |

## Platform Commands

| Command | Description | Alias |
| :------ | :---------- | :---- |
| `forklaunch login` | Login to ForkLaunch platform | - |
| `forklaunch logout` | Log out of ForkLaunch platform | - |
| `forklaunch whoami` | Show current logged in user | - |

## Utility Commands

| Command | Description | Alias |
| :------ | :---------- | :---- |
| `forklaunch version` | Show CLI version | - |
| `forklaunch help` | Show help information | - |

## Global Options

| Option | Description |
| :----- | :---------- |
| `-h, --help` | Show help |
| `-V, --version` | Show version |

## Using the CLI from an agent

Coding agents, CI and scripts run the CLI with no terminal. The CLI treats a run as
non-interactive when stdin is not a terminal, or `CI` or `FORKLAUNCH_NONINTERACTIVE`
is set (to anything but `0`/`false`). In that mode it never waits on a prompt:

- A prompt with a safe, documented default uses it (`deploy create`: `NODE_ENV`
  is `production`, `--compute` is `auto`; `release create`: local packaging;
  a pinned CLI version is installed and the command re-runs with it).
- Any other prompt fails at once with one line naming what to pass:
  `missing --node-env <production|development>; no terminal to ask (...)`.
- Destructive or irreversible prompts never default to yes. Pass `--yes`
  (`delete`, `eject`, `infra delete|stop`, `environment delete`, `config unset`,
  `org members remove`), `--confirm` (`sync`, `change` when it must purge
  runtime files, `managed instance destroy`) or `--confirm-host`.
- `sync` prompts are answered with `--prompts '{"<project>":{"<field>":"<value>"}}'`.
- A deploy the platform refuses prints the platform's message and exits non-zero.
- `run` (one command in a copy of a component with its environment's settings) needs
  `--yes` for production and exits with the command's own exit code; `shell` needs a
  terminal and points agents at `run`. See [run and shell](/docs/cli/run.md).

A fresh app, start to finish, with no prompts:

```bash
forklaunch init application my-app --path ./my-app -o src/modules -d postgresql -v zod \
  -f prettier -l oxlint -F express -r node -t vitest -D "My app" -A "Me" -L MIT
cd my-app
forklaunch init service records -d postgresql -D "Records" -p .
forklaunch app create --name my-app --description "My app" --path .
forklaunch release create --version 0.1.0 --local --yes
forklaunch deploy create --release 0.1.0 -e staging --region us-east-1 \
  --create-environment --node-env production --cluster-type platform-shared
```

## Detailed Documentation

For detailed information about specific commands:

### Project Management
- [init](/docs/cli/init.md) - Project initialization
- [Adding Projects](/docs/adding-projects.md) - Add components to projects, sync existing or new components
- [Changing Projects](/docs/changing-projects.md) - Modify existing components
- [delete](/docs/cli/delete.md) - Delete project components
- [Deleting Projects](/docs/deleting-projects.md) - Comprehensive deletion guide, clean up project artifacts
- [infra](/docs/cli/infra.md) - Add or remove a capability in a service or worker
- [Managed Gateway](/docs/infrastructure/managed-gateway.md) - Email, SMS, WhatsApp, voice, payments and AI models with no vendor keys
- [Voice Flows](/docs/infrastructure/voice-flows.md) - Call flows written in the repo: `forklaunch voice flows list|validate`

### Development Tools
- [depcheck](/docs/cli/depcheck.md) - Dependency management
- [eject](/docs/cli/eject.md) - Dependency ejection
- [config](/docs/cli/config.md) - Configuration options

### Authentication & Platform
- [authentication](/docs/cli/authentication.md) - Login, logout, and user management
- [domain](/docs/cli/domain.md) - Custom domain, subdomain routes and custom email sender (`app domain`)
- [payments](/docs/cli/payments.md) - Stripe payments onboarding and status for an instance or app environment
- [sms](/docs/cli/sms.md) - Register your own toll-free texting number with carriers (instance, product or app environment)
- [evidence](/docs/cli/evidence.md) - Your organization's Evidence Engine keys and plan (`evidence keys`, `evidence plan`)
- [gateway](/docs/cli/gateway.md) - An app environment's managed gateway settings: limits, models, fees (`gateway settings`)
- [admin](/docs/cli/admin.md) - Platform operators: assign texting and WhatsApp numbers (`admin numbers`)



### Common Commands

**Create New Project:**
```bash
forklaunch init application my-app --path ./my-app --database postgresql --runtime node
```

**Add Components:**
You can use `forklaunch init` or `forklaunch add` to add projects to your application:
```bash
forklaunch add service billing --database postgresql
forklaunch add worker email-processor --type bullmq
forklaunch add router api-v1
forklaunch add library utils
```

**Modify Components:**
```bash
forklaunch change service billing --database mysql
forklaunch change worker email-processor --type kafka
forklaunch change router api-v1 --new-name api-v2
forklaunch change library utils --description "Shared utilities"
```

**Remove Components:**
```bash
forklaunch delete service old-billing
forklaunch delete worker deprecated-processor
forklaunch delete router legacy-api
forklaunch delete library unused-utils
```

**Sync Components:**
```bash
forklaunch sync all
forklaunch sync service new-billing
forklaunch sync worker custom-processer
forklaunch sync library new-utils
```

**Development Utilities:**
```bash
forklaunch depcheck                    # Check dependencies
forklaunch eject                       # Eject from ForkLaunch
forklaunch config --show               # Show configuration
```

**Platform Integration:**
```bash
forklaunch login                       # Login to platform
forklaunch login --start               # From an agent: prints a link to approve, then exits
forklaunch login --finish              #   ...then saves the login once approved
forklaunch whoami                      # Check current user
forklaunch logout                      # Logout
```


## Detailed Documentation

For detailed information about specific commands:

### Project Management
- [init](/docs/cli/init.md) - Project initialization
- [Adding Projects](/docs/adding-projects.md) - Add components to projects, sync existing or new components
- [Changing Projects](/docs/changing-projects.md) - Modify existing components
- [delete](/docs/cli/delete.md) - Delete project components
- [Deleting Projects](/docs/deleting-projects.md) - Comprehensive deletion guide, clean up project artifacts
- [sync](/docs/cli/sync.md) - Synchronize application directories with artifacts

### Development Tools
- [depcheck](/docs/cli/depcheck.md) - Dependency management
- [eject](/docs/cli/eject.md) - Dependency ejection
- [config](/docs/cli/config.md) - Configuration options
- [environment](/docs/cli/environment.md) - Environment variable management
- [openapi](/docs/cli/openapi.md) - OpenAPI specification export
- [sdk](/docs/cli/sdk.md) - SDK generation configuration

### Authentication & Platform
- [authentication](/docs/cli/authentication.md) - Login, logout, and user management
- [domain](/docs/cli/domain.md) - Custom domain, subdomain routes and custom email sender (`app domain`)
- [payments](/docs/cli/payments.md) - Stripe payments onboarding and status for an instance or app environment
- [sms](/docs/cli/sms.md) - Register your own toll-free texting number with carriers (instance, product or app environment)
- [evidence](/docs/cli/evidence.md) - Your organization's Evidence Engine keys and plan (`evidence keys`, `evidence plan`)
- [gateway](/docs/cli/gateway.md) - An app environment's managed gateway settings: limits, models, fees (`gateway settings`)
- [admin](/docs/cli/admin.md) - Platform operators: assign texting and WhatsApp numbers (`admin numbers`)
- [integrate](/docs/cli/integrate.md) - Link local app with platform
- [release](/docs/cli/release.md) - Create and manage releases
- [deploy](/docs/cli/deploy.md) - Deploy releases to environments
- [run and shell](/docs/cli/run.md) - Run one command, or open a shell, in a throwaway copy of a component with its environment's settings
- [database snapshots](/docs/cli/snapshot.md) - Take and list snapshots of a deployed Postgres database


