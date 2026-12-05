---
title: Evidence Command
category: CLI Reference
description: Create, list and revoke your organization's Evidence Engine keys, and see or change its Evidence plan.
---

## Overview

The Evidence Engine searches medical evidence (PubMed abstracts, ClinicalTrials.gov, FDA drug labels and US clinical guidelines) and answers as an MCP server at `https://evidence.forklaunch.com/mcp`. Microsoft Copilot, Claude, or your own app connect to it with a key.

Say a clinic wants to ask Copilot about the evidence behind a treatment. Its admin runs:

```bash
forklaunch evidence keys create "Microsoft Copilot" --output copilot.key
```

and pastes the key from `copilot.key` into Copilot as the header `Authorization: Bearer <key>`. Later, `forklaunch evidence plan` shows how many searches the clinic used this month. If the key leaks, `forklaunch evidence keys revoke <id>` stops it within a minute.

Everything acts on the organization of the signed-in account. Use `--account <name>` to pick another account from your keyring. Any member can list keys and see the plan; only organization admins can create or revoke keys or upgrade. The same controls are on the dashboard's **Evidence Engine** page (Organization Settings, Billing).

## keys create

```bash
forklaunch evidence keys create <label> [--output <file>] [--json]
```

Creates a key and shows it **once**. ForkLaunch keeps only a fingerprint (a SHA-256 hash), so a lost key cannot be shown again: revoke it and create a new one.

| Flag | What it does |
|---|---|
| `-o, --output <file>` | Write the key to a new file readable only by you (mode 600) instead of printing it. The file must not already exist; the CLI checks this before creating the key. |
| `--json` | Print `{ id, label, keyPrefix, key }` (or `output` instead of `key` with `--output`). |

Each plan allows a number of active keys (Free: 2). Past it, `create` says so; revoke a key you no longer use or upgrade.

## keys list

```bash
forklaunch evidence keys list [--json]
```

Shows each key's id, label, first characters, when it was created and last used, and whether it was revoked. Key values are never shown again.

## keys revoke

```bash
forklaunch evidence keys revoke <key-id> [--yes]
```

Asks first unless `--yes` is given (without a terminal, `--yes` is required). Anything using the key stops working within a minute.

## plan

```bash
forklaunch evidence plan [--upgrade developer|team] [--json]
```

Shows the plan, this month's searches and claim checks against its limits, active keys, and requests per minute, followed by the plans you can switch to. `--upgrade` prints a Stripe checkout link for that plan (organization admins); the plan changes within a minute of paying. Enterprise plans are arranged with ForkLaunch directly.
