---
title: Payments Command
category: CLI Reference
description: Set up Stripe payments (the business owner's onboarding) for a managed instance or an app environment, and check whether it can take payments.
---

## Overview

Before an app can take card payments through the [managed gateway](/docs/infrastructure/managed-gateway.md#payments), the business that gets the money has to tell Stripe who it is and which bank account payouts go to. Say Bright Smile Dental runs a booking app that takes deposits: its owner runs `forklaunch payments onboard -e production`, fills in Stripe's form in the browser, and Stripe sends them back to the ForkLaunch dashboard. The platform creates the business's Stripe account the first time; running `onboard` again continues the same account.

`forklaunch payments` works on one of:

- a **managed instance**: `--instance <id>`;
- an **environment of this checkout's platform application**: `--environment <env>` (`-e`). The application id comes from `.forklaunch/manifest.toml` (see [integrate](/docs/cli/integrate.md)); run it from the application root or pass `--path`.

The dashboard has the same thing as a **Payments** card (the instance's Configuration, or the application page with an environment selected).

## Usage

```bash
forklaunch payments onboard (--instance <id> | -e <env>) [--no-open] [-p <path>]
forklaunch payments status  (--instance <id> | -e <env>) [--json] [-p <path>]
```

| Subcommand | What it does | Who may run it |
| :--------- | :----------- | :------------- |
| `onboard` | Prints a Stripe-hosted onboarding link and opens it in the browser | Organization admins |
| `status` | Shows whether charges and payouts are enabled and what Stripe still needs | Any member |

| Option | Description |
| :----- | :---------- |
| `--instance <id>` | A managed instance |
| `-e, --environment <env>` | An environment of this checkout's platform application |
| `-p, --path <path>` | Application root (with `--environment`) |
| `--no-open` | `onboard` only: print the link without opening a browser, for example to send it to the business owner |
| `--json` | `status` only: print the raw JSON |

## Onboard

```bash
forklaunch payments onboard -e production
```

```
  Stripe onboarding  for environment "production":

  https://connect.stripe.com/setup/e/acct_.../...

  The link works once and expires in a few minutes. When the owner finishes, Stripe returns them to the ForkLaunch dashboard.
  Then check with `forklaunch payments status -e production`.
```

Only organization admins can create the link, because it decides where the business's money goes. An app environment must have been deployed with payments first: `forklaunch infra add <component> payments`, then deploy.

## Status

```bash
forklaunch payments status --instance 3f9a1c2e-...
```

```
  Payments for instance 3f9a1c2e-...: setup incomplete
    Charges:  enabled
    Payouts:  not yet
    Stripe still needs:
      - external_account

  Next: an organization admin runs `forklaunch payments onboard --instance 3f9a1c2e-...`.
```

`requirementsDue` lists Stripe's own names for what is missing (`external_account` is the payout bank account). Before onboarding starts it is `["onboarding"]`.

## Errors

| Status | Meaning |
| :----- | :------ |
| 403 | You are not an admin of the organization (`onboard` only) |
| 404 | No such instance, application or environment in your organization |
| 409 | The environment has not been deployed with payments yet (or its release does not use payments): run `forklaunch infra add <component> payments`, then deploy |
| 503 | Payments are not turned on for this ForkLaunch platform yet |

## Related

- [Managed Gateway](/docs/infrastructure/managed-gateway.md#payments)
- [Infra command](/docs/cli/infra.md)
- [Deploy command](/docs/cli/deploy.md)
