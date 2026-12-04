---
title: Gateway Command
category: CLI Reference
description: Show and change an app environment's managed gateway settings (email, SMS, WhatsApp, voice, payments, models) up to ForkLaunch's ceilings.
---

## Overview

An app that uses the [managed gateway](/docs/infrastructure/managed-gateway.md) starts each environment on small default limits. Say a clinic's booking app sends appointment reminders from `production`, and 200 emails a day is too few. An editor runs:

```bash
forklaunch gateway settings set email dailyQuota=5000 -e production
```

and the next reminder counts against 5,000. No redeploy is needed.

ForkLaunch caps what you can set (the **ceiling**): 10,000 emails a day, 20 million model tokens a month, and so on. A value above a ceiling is refused with a message that names it; ask ForkLaunch support to go higher. When ForkLaunch sets a value for you, it wins over yours and `get` shows it as *set by ForkLaunch*.

The command works on an environment of this checkout's platform application: the application id comes from `.forklaunch/manifest.toml` (see [integrate](/docs/cli/integrate.md)); run it from the application root or pass `--path`. The dashboard has the same settings as a **Gateway** card on the application page with an environment selected.

## Usage

```bash
forklaunch gateway settings get [<feature>] -e <env> [--json] [-p <path>]
forklaunch gateway settings set <feature> <key>=<value>... -e <env> [--json] [-p <path>]
forklaunch gateway settings set <feature> --clear -e <env>
```

| Subcommand | What it does | Who may run it |
| :--------- | :----------- | :------------- |
| `get` | Shows, for each feature the environment's release declares (or one), what is in force now, who set each value (default, you, or ForkLaunch) and the ceiling | Any member |
| `set` | Changes the keys named; `key=` returns one key to its default; `--clear` returns them all | Organization editors and admins |

`set` changes only the keys you name: the others keep their values.

## What you can set

| Feature | Keys |
| :------ | :--- |
| `email` | `dailyQuota`, `perMinute` |
| `sms` | `monthlySegmentCap`, `messagesPerMinute` (a dedicated number is assigned by ForkLaunch support) |
| `whatsapp` | `originationPhoneNumberId` (a number ForkLaunch has assigned to your organization or this environment), `requestsPerMinute`, `enabled` |
| `voice` | `maxConcurrentCalls`, `monthlyMinutes` (call flows live in your repo: `forklaunch infra add <component> voice --flow <name>`) |
| `payments` | `applicationFee.percent`, `applicationFee.amount` (cents; never below the fee in force), `requestsPerMinute` |
| `models` | `models` (comma-separated names from the model catalog), `monthlyTokenBudget`, `requestsPerMinute` |

## Examples

```bash
# Everything the production environment declares
forklaunch gateway settings get -e production

# One feature, as JSON
forklaunch gateway settings get models -e production --json

# More models and a bigger budget
forklaunch gateway settings set models models=luna,terra monthlyTokenBudget=2000000 -e production

# Link the WhatsApp number ForkLaunch assigned to you
forklaunch gateway settings set whatsapp originationPhoneNumberId=phone-number-id-abc -e production

# Charge 2.5% plus 30 cents on each payment
forklaunch gateway settings set payments applicationFee.percent=2.5 applicationFee.amount=30 -e production

# One key back to its default; then the whole feature
forklaunch gateway settings set email perMinute= -e production
forklaunch gateway settings set email --clear -e production
```

## Errors

| Answer | Meaning |
| :----- | :------ |
| `400` | A value is above its ceiling (the message names it), below the fee in force, or not a key you can set |
| `403` | You are a read-only member; only editors and admins can `set` |
| `404` | The application or environment does not exist in your organization |
| `409` | The environment has not been deployed with that feature: run `forklaunch infra add <component> <feature>`, then deploy. Or a WhatsApp number is not assigned to you |

## Related

- [Managed gateway](/docs/infrastructure/managed-gateway.md)
- [Payments command](/docs/cli/payments.md)
- [Infra command](/docs/cli/infra.md)
