---
title: Admin Command
category: CLI Reference
description: Platform operator tools. Assign texting and WhatsApp numbers to organizations, app environments, managed instances and products.
---

## Overview

`forklaunch admin` is for platform operators. Everyone else gets `Only platform operators can manage numbers.` (the platform answers 403).

## numbers

Apps send texts and WhatsApp messages only from numbers their organization owns: the environment's own registered number (see [`forklaunch sms register`](/docs/cli/sms.md)) or a number an operator assigned with `forklaunch admin numbers`. A number assigned to a whole organization serves all of it. One assigned to an app environment, instance or product serves only that.

Say a customer's staging environment needs a test number while its own toll-free registration is with carriers:

```bash
forklaunch admin numbers assign sms \
  --number-id phone-0123456789abcdef0123456789abcdef \
  --phone +14255550100 \
  --app <application-id> -e staging
```

The platform finds the organization from the application, and the environment from its name. The environment must already be deployed with `forklaunch infra add <component> sms` (or `whatsapp`).

### assign

```bash
forklaunch admin numbers assign <sms|whatsapp> --number-id <id> [--phone <e164>] <owner> [--reassign]
```

| Owner flags | Who gets the number |
|---|---|
| `--app <id> -e <env>` | One environment of an application (`-e` alone: this checkout's application) |
| `--org <id>` | A whole organization |
| `--org <id> --instance <id>` | One managed instance in the organization |
| `--org <id> --template <id>` | One product in the organization |

`--number-id` is the AWS phone number id (`phone-...`) for `sms`, or the WhatsApp phone number id for `whatsapp`. `--phone` is the number itself, so replies to it reach the owner. A number that already belongs to another owner is refused (409) unless you pass `--reassign`.

### unassign

```bash
forklaunch admin numbers unassign sms --number-id <id>
```

After this, the platform refuses sends from the number until someone assigns it again.

### list

```bash
forklaunch admin numbers list [--org <id>] [--json]
```

Shows each number, its owner and the operator who assigned it.
