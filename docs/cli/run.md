---
title: Run and Shell Commands
category: CLI Reference
description: Run one command, or open a shell, in a throwaway copy of a component with its environment's real settings.
---

## Overview

Some jobs need a component's real settings: a one-off data fix, a dry run of a migration script, a look at what a service sees. Those settings (database address, encryption key, other secrets) are assembled by the platform when it deploys, and on a scale-to-zero service AWS does not give them back. `forklaunch run` and `forklaunch shell` use them for you.

Say the booking app's `api` service must check every encrypted record before a key change, with a script that is on a branch not yet deployed:

```bash
forklaunch release create --version 2.4.0-reencrypt --yes   # builds the image; deploys nothing
forklaunch run api --environment production --release latest --yes -- pnpm reencrypt:dry-run
```

The platform starts one extra container from that release's image, with exactly the settings the deployed `api` has, in the environment's own network (so it reaches the database and cache). It never receives traffic and never replaces the running service. The command's output is printed as it runs, the CLI exits with the command's exit code, and the container is stopped and removed when the command ends.

## run

```bash
forklaunch run <component> --environment <env> [--region <r>] [--release <id|latest>] \
  [--timeout <seconds>] [--yes|--production] [--json] [--detach] -- <command...>
```

| Option | Meaning |
|---|---|
| `<component>` | The service or worker whose image and settings to use |
| `-e, --environment` | Environment name |
| `--region` | Needed only when the environment runs in more than one region |
| `--release` | Release whose image to run (release id, or `latest` for the newest release). Default: the release deployed there. The release does not have to be deployed |
| `--timeout` | Stop the container after this many seconds, 60 to 3600 (default 900) |
| `-y, --yes`, `--production` | Confirm a production environment without asking: the command sees real data |
| `--json` | Print nothing while it runs, then one JSON object: `id`, `status`, `exitCode`, `component`, `environment`, `region`, `releaseId`, `logs`, `errorMessage` |
| `--detach` | Return as soon as the run is accepted and print its id |
| `--application-id` | Platform application id, when not run from the app's checkout |

The command after `--` is sent as a list of arguments and run without a shell, so quoting and `;` mean nothing special. To use a shell, say so: `-- sh -c 'pnpm a && pnpm b'`.

Only one run or shell per component, environment and region at a time.

### Exit codes

| Code | Meaning |
|---|---|
| the command's own | The command ran; this is what it exited with |
| `124` | It hit `--timeout` and was stopped |
| `130` | It was cancelled (Ctrl-C stops it on the platform too) |
| `77` | Your role lacks the `environment:run` permission (`PERMISSION_REQUIRED`) |
| `3` | The CLI stopped waiting; the platform never reported an end |
| `1` | It could not start, or the platform refused it; the message has the reason and code (`RUN_IN_PROGRESS`, `RUN_NOT_SUPPORTED`, `REGION_REQUIRED`, `NOT_FOUND`, ...) |

### From an agent or CI

`run` never prompts when there is no terminal. A production environment then needs `--yes` (or `--production`); without it the command fails at once naming the flag. Use `--json` for a result to parse.

## shell

```bash
forklaunch shell <component> --environment <env> [--region <r>] [--release <id|latest>] \
  [--timeout <seconds>] [--yes|--production]
```

Opens an interactive shell in a throwaway copy of the component, started the same way as `run` (same image, settings and network, no traffic). The copy stops when you leave the shell, or at `--timeout` (default 1800 seconds, at most 3600).

The connection is an AWS Session Manager session (ECS Exec) that the platform opens for this one copy and hands to the CLI once; no SSH keys are involved. You need:

- the [AWS Session Manager plugin](https://docs.aws.amazon.com/systems-manager/latest/userguide/session-manager-working-with-install-plugin.html) (`session-manager-plugin`) on `PATH`; the CLI checks before it starts anything;
- a terminal. Without one, `shell` exits `2` and points at `forklaunch run`, which runs the same thing non-interactively and returns the exit code. Agents should use `run`.

## Permissions and audit

| Command | Permission |
|---|---|
| `run` | `environment:run` |
| `shell` | `environment:shell` |

The platform checks the permission on every request; HMAC credentials cannot use either command (`forklaunch login` first). Each run and shell is recorded with who asked, when, the component, environment, release and how long it lasted.
