---
title: Moving IAM to iam-base (FIPS-compatible auth)
category: Changing Projects
description: Switch an existing app's identity service to iam-base without signing anyone out, and roll back if you need to.
---

## Overview

Every ForkLaunch app has an identity service, `iam`. It signs people up and in, keeps them signed in, and manages organizations, invitations, teams and roles.

TypeScript apps created with the `iam-better-auth` module run this service on Better Auth, an open-source auth library. Better Auth cannot run under FIPS 140-3, which some customers (US federal agencies, some hospitals) require. `iam-base` serves the same API at the same URLs, with the same cookies, and does all of its cryptography with FIPS-approved algorithms.

Rust apps already run `iam-base`. They get the same Better Auth-compatible sign-in through `forklaunch sync` (see [Rust apps](#rust-apps)).

This page explains how to switch, what your users notice, and how to roll back.

### What your users notice

Almost nothing. Everyone stays signed in, keeps their password, and keeps their organizations, roles, teams and pending invitations. Your frontend and the generated SDKs keep working unchanged.

Three things happen once, at the moment of the switch:

| What | Who | What they see |
|---|---|---|
| A Google sign-in that was in progress | Someone who clicked "Sign in with Google" in the few minutes before the switch | The sign-in fails once ("state_mismatch"). Clicking the button again works. |
| A cached access token | A program (not a browser) that keeps a token for a while | Requests can fail with 401 for up to 15 minutes, until it asks for a fresh token. The frontend templates ask before each request, so browsers are not affected. |
| A password-reset link | Someone who asked for a reset link before the switch | The old link no longer works. They ask for a new one. Email verification links keep working. |

Each password is converted to a FIPS-approved hash (PBKDF2) the next time its owner signs in. They do not have to do anything.

### Glossary

| Term | Meaning |
|---|---|
| **Session cookie** | What keeps a browser signed in. It is signed with `BETTER_AUTH_SECRET`, so that value must not change. |
| **Access token (JWT)** | A short-lived (15 minute) token other services check to know who is calling. |
| **Previous release** | The release that runs `iam-better-auth`, before the switch. |
| **Cutover** | The moment the first `iam-base` task finishes copying Better Auth's data. |

## Switching a TypeScript app

### 1. Preview

From the application root, with a clean git working tree:

```bash
forklaunch change module iam --to iam-base --dryrun
```

This prints the full diff and the deploy plan. Nothing is written.

### 2. Switch

```bash
forklaunch change module iam --to iam-base
```

| Option | Description |
| :----- | :---------- |
| `[name]` | The service to switch. Default `iam`. |
| `--to <module>` | The module to switch to. Only `iam-base` is supported. |
| `-p, --path <path>` | Application root path. |
| `-n, --dryrun` | Show the diff and deploy plan without writing anything. |
| `--force` | Switch even when the service directory has uncommitted changes. Without it the command stops, so that `git diff` shows exactly what the switch changed and `git checkout` undoes it. |

The command:

- Replaces the service's Better Auth code with `iam-base` and removes the Better Auth-only files. The service keeps its name, port, routes, environment variables and database, so other services and the frontend keep working.
- Keeps the client SDK's Better Auth client. `iam-base` answers it the same way.
- Adds a migration, `migrations-postgresql/Migration<timestamp>IamBase.ts`, which creates `iam-base`'s tables next to Better Auth's.
- Adds `scripts/import-better-auth.ts` and the `import:better-auth` script to the service's `package.json`.
- Tells MikroORM to leave Better Auth's tables alone (`schemaGenerator.skipTables` in `mikro-orm.config.ts`), so a later `migrate:create` never plans to drop them.
  One column it cannot protect: if a later `pnpm migrate:create` adds `alter table "organization" drop column "logo"`, delete that line for as long as you may roll back. Better Auth reads `logo`; `iam-base` uses the copy in `logo_url`.
- Sets the service's `variant` to `iam-base` in `.forklaunch/manifest.toml`.

It does not change environment variables. Keep `BETTER_AUTH_SECRET` and `ENCRYPTION_KEY` exactly as they are in every environment. `BETTER_AUTH_ENCRYPTION_KEY` is only needed if Better Auth's stored credentials were encrypted with a different key than the service's current `ENCRYPTION_KEY` (and `LEGACY_ENCRYPTION_KEYS`).

### 3. Check it locally

```bash
cd src/modules        # your modules directory
pnpm install
pnpm build
cd iam && pnpm dev:local
```

On start, the service copies the local Better Auth data and keeps serving it. You can sign in with an existing account to confirm.

### 4. Deploy as usual

Commit, then release and deploy the normal way:

```bash
forklaunch release create --version <version>
forklaunch deploy create --release <version> --environment <env> --region <region>
```

## What happens at deploy

1. **Migration.** The migration step adds `iam-base`'s tables. The `user` and `organization` tables are shared: they get a few new columns with defaults. Nothing is dropped, renamed or narrowed, so the previous release keeps working while the deploy rolls out.
2. **Import.** Each new `iam` task copies Better Auth's data before it accepts traffic: credentials, Google links, unexpired sessions, organization members, invitations, teams, custom roles and Better Auth's public signing keys. Progress is recorded in the `better_auth_import` table. If the copy fails (for example, because `ENCRYPTION_KEY` cannot open Better Auth's stored credentials), the task does not start and the deploy rolls back on its own.
3. **Catching up.** While tasks of the previous release are still draining, people can still sign up or sign in on them. Each new task checks Better Auth's tables once a minute, copies rows created since, and removes sessions that were signed out there. It stops checking once Better Auth's tables have had no changes for 15 minutes.
4. **After the deploy.** Nothing else to do. Better Auth's tables stay in the database for rollback.

To run the import by hand (for example, to see the counts), from the service directory:

```bash
pnpm import:better-auth --dry-run   # what it would read
pnpm import:better-auth             # one more pass, even after it finished
```

## Rolling back

Redeploy the previous release, either by deploying it again or with a rollback of the `iam-base` deployment:

```bash
forklaunch deploy create --release <previous-version> --environment <env> --region <region>
# or
forklaunch deploy rollback --deployment <deployment-id> --target-release <previous-release-id>
```

Better Auth's tables were never changed in a way it notices, so the previous release starts on them as before. Everything that existed before the switch is there.

What is lost is what happened in `iam-base` after the switch:

| Change made after the switch | After rollback |
|---|---|
| Sessions started after the switch | Gone. Those people sign in again. Sessions from before the switch still work. |
| Password changes and resets | Undone. The password from before the switch works again. |
| New accounts | The account exists but has no password, so it cannot sign in with one. It needs a password reset (with the email gateway) or Google sign-in. |
| New or changed organizations, members, invitations, teams and roles | Not visible to Better Auth. A new organization shows up without members. |
| Profile changes (name, image) | Kept. The `user` table is shared. |

To switch again later, deploy the `iam-base` release again. The import picks up what Better Auth gained while it was back (new accounts, sessions, members, invitations) and removes sessions that were signed out there. It does not overwrite rows `iam-base` already has, so a password changed on the previous release during the rollback does not carry over: the password last set on `iam-base` applies.

## Rust apps

Rust apps already run `iam-base` and keep their directory users and organizations. To get the Better Auth-compatible sign-in:

```bash
forklaunch sync
```

RUST_SECTION_PLACEHOLDER

## Related

- [Changing services](./services.md)
- [`forklaunch change`](../cli/change.md)
- [Preconfigured services](../preconfigured-services.md)
