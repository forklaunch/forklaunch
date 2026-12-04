---
title: Database Snapshots
category: CLI Reference
description: Take and list snapshots of a deployed Postgres database before a risky change.
---

## Overview

Before a data cleanup, a migration or anything else you might want to undo, take a snapshot of the database:

```bash
forklaunch data db snapshot create --resource <resource-id> --reason "before the data cleanup" --wait
```

The platform picks the kind of snapshot from where the database lives:

| Where the database lives | What you get |
|---|---|
| Its own RDS instance | An RDS snapshot of that instance |
| A shared database (the platform's or your organization's pool) | A dump (`pg_dump`, custom format) of each of your application's own databases on it, encrypted, and nothing of any other application's |

Snapshots are kept for 30 days, then deleted. The same list, and a **Take snapshot** button, are on the database's **Data Explorer** tab in the dashboard.

To restore from a snapshot, contact ForkLaunch support (self-service restore is planned).

## create

```bash
forklaunch data db snapshot create --resource <id> [--reason <text>] [--wait] \
  [--application-id <id>] [--path <dir>] [--json]
```

| Option | Meaning |
|---|---|
| `--resource` | The database resource id (as in `forklaunch data db tables --resource`) |
| `--reason` | Why; kept with the snapshot and in the environment's audit log |
| `--wait` | Wait until the snapshot is available or failed (exits non-zero if it failed) |
| `--application-id` | The platform application id; by default read from `.forklaunch/manifest.toml` |
| `--json` | Print the platform's JSON answer |

Without `--wait` the command prints the snapshot id and returns; follow it with `info`.

## list

```bash
forklaunch data db snapshot list --resource <id> [--application-id <id>] [--json]
```

The database's snapshots, newest first: id, status (`queued`, `taking snapshot`, `available`, `failed`, `expired`), kind, size, when taken, when it expires.

## info

```bash
forklaunch data db snapshot info <snapshot-id> [--application-id <id>] [--json]
```

## Limits and permissions

- Taking a snapshot needs an organization admin role. Viewers can list them.
- At most 5 snapshots of one database in 24 hours (failed ones count), and one at a time.
- A dump of a shared database needs the environment to have been deployed at least once.
- Every request is recorded in the environment's audit log.
