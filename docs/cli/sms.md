---
title: SMS Command
category: CLI Reference
description: Register a business's own US toll-free texting number with carriers, for a managed instance, a product or an app environment, and check where the registration stands.
---

## Overview

US carriers only deliver texts from a toll-free number verified under the business that sends them, and they refuse one number shared by many brands. So the [managed gateway](/docs/infrastructure/managed-gateway.md#sms) does not text from a number of ForkLaunch's own: each business registers its own. Say Bright Smile Dental's booking app texts appointment reminders. Its owner writes the practice's details in a file and runs:

```bash
forklaunch sms register --file business.yaml -e production
```

ForkLaunch saves the details, requests a toll-free number for the practice and submits its carrier registration. Carriers usually decide within a few business days; until then texts answer `409` saying where the registration stands. Once approved, the practice's texts go out from its own number.

It costs about **$2 a month per number**, plus per-text fees.

`forklaunch sms` works on one of:

| Flag | Whose number |
|---|---|
| `-e, --environment <env>` | An environment of this checkout's platform application (deployed with `forklaunch infra add <component> sms` first) |
| `--instance <id>` | A managed instance |
| `--template <slug>` | A product you publish: its claim and sign-in codes are texted from this number (until it is approved, send codes by email) |

Only organization admins can run `register`; any member can run `status`. The same form is the **Texting number** card in the dashboard.

## register

```bash
forklaunch sms register --file business.yaml -e production
forklaunch sms register --file business.yaml --instance <id> --no-submit   # save a draft only
```

Saves the details (a change: fields you leave out keep what was saved) and submits them. If carriers ask for changes, edit the file and run it again: the same number and registration get a new version.

The file (keys in camelCase or snake_case; the choices are AWS's):

```yaml
companyName: Bright Smile Dental LLC
dbaName: Bright Smile Dental                 # optional
businessType: PRIVATE_PROFIT                 # PRIVATE_PROFIT | PUBLIC_PROFIT | NON_PROFIT | SOLE_PROPRIETOR | GOVERNMENT
taxId: 12-3456789                            # not for sole proprietors
taxIdAuthority: EIN
taxIdCountry: US
website: https://brightsmile.example.com
address1: 100 Main St
address2: Suite 2                            # optional
city: Springfield
state: IL
zipCode: "62701"
isoCountryCode: US
contactFirstName: Dana
contactLastName: Chen
contactEmail: dana@brightsmile.example.com
contactPhone: "+1 217 555 0100"
monthlyMessageVolume: "1,000"                # 10 | 100 | 1,000 | 10,000 | ... | 10,000,000+
useCaseCategory: APPOINTMENT                 # e.g. ONE_TIME_PASSCODES, ACCOUNT_NOTIFICATIONS, HEALTH_CARE, BOOKING
useCaseDetails: Appointment reminders and confirmations for patients.
privacyPolicyUrl: https://brightsmile.example.com/privacy
termsAndConditionsUrl: https://brightsmile.example.com/terms
optInType: DIGITAL_FORM                      # VERBAL | DIGITAL_FORM | PAPER_FORM | TEXT | QR_CODE
optInDescription: Patients tick an unticked box on the online booking form to get text reminders.
optInImage: ./signup.png                     # a screenshot of that opt-in; PNG, JPEG or PDF, up to 2 MB (path relative to this file)
messageSamples:
  - "Bright Smile Dental: your cleaning is tomorrow at 9am. Reply STOP to opt out."
```

## status

```bash
forklaunch sms status -e production
forklaunch sms status --template dental-booking --json
```

Shows the status (draft, with carriers, carriers asked for changes, rejected, approved), the number once requested, the carrier's reason when they ask for changes, and any fields still missing.

## Answers

| Answer | Meaning |
|---|---|
| `400` | A field is missing or not in the form carriers accept (the message names it) |
| `403` | You are not an admin of the organization |
| `409` | Already with carriers or approved; or the environment has not been deployed with SMS yet |
| `502` | AWS refused part of the registration; your details are saved: fix what it names and run `register` again |
| `503` | Texting numbers cannot be registered on this ForkLaunch platform yet |

When the environment is deleted (or the instance destroyed), its number is released and the registration deleted.
