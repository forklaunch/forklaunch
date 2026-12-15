---
title: Security Command
category: CLI Reference
description: Check architectural conventions, run platform regression checks, review a saved report card, export a report, or verify a signed release snapshot.
---

## Choose what to review

| Command | Input | Result |
| --- | --- | --- |
| `fl security assess` | Trusted ForkLaunch platform checkout | Regression results for the platform implementation |
| `fl security architecture` | Project directory and optional trusted architecture report | Learned conventions, differences from saved rules and generated Lean theorems |
| `fl security conventions` | Your ForkLaunch service and an earlier trusted commit | Differences in TypeScript controller declarations and the Lean statements checked |
| `fl security watch` | Same checkout | Fresh results on relevant file changes |
| `fl security report --card` | Saved version 3 report card | Historical coverage and unresolved questions |
| `fl security report DIR` | Local report directory | Check file integrity or export one artifact |
| `fl security verify` | Signed release evidence, independent key and expected scope | A decision for the exact release and evaluation time |

These commands skip login, workspace version pinning and uploads. They never start an application or deploy a release. A regression pass cannot establish the security of an arbitrary application. Use `fl score --offline` for the existing local workspace checklist.

## Prepare the reviewer

Except for checking or exporting a report directory, these commands run code from a trusted copy of the ForkLaunch platform repository. Pass `--platform-dir PATH` or set an absolute `FL_PLATFORM_DIR`. The CLI never chooses a checkout based on the working directory. Only use a checkout you trust to execute locally. Keep the release reviewer and approval inputs separate from an untrusted application.

Use Node 26. For change reviews, prepare the platform workspace dependencies, core types and Lean 4.36.0 as described in `src/modules/studio-orchestrator/scripts/security-report/CONTINUOUS.md` in that checkout. For PDF generation, use Python 3 with the pinned ReportLab in that directory's `requirements.txt`. Use absolute paths in `PYTHON` or `LEAN_BIN` if the tools are outside your search path.

```sh
export FL_PLATFORM_DIR=/absolute/path/to/trusted/platform
fl security assess --out ./change-review
fl security watch
```

Use a new directory outside the checkout for each run. Omitting `--out` on `assess` selects a temporary directory. Use `--base FULL_GIT_SHA` to specify the comparison commit and `--previous /path/to/report.json` to compare check outcomes against a clean report for that commit. Relative input and output paths start at the directory where you invoked the CLI.

Watch mode uses Node directory watching on supported systems. It reruns the platform checks when the Studio Orchestrator controllers, domain, rubric, tests, reporting scripts or vendored proof engine change. Each run gets a new directory. Stop with Control-C. Use a single `assess` invocation for CI decisions.

## Learn a repository's architecture

Point `--project` at the project root and choose a new output directory outside the project. Without a baseline, the reviewer learns from the current snapshot alone. It needs no Git history, base commit or ForkLaunch manifest. Install the trusted platform workspace dependencies, including `tsx`, and use Lean 4.36.0.

```sh
fl security architecture --project ./catalog --out ./catalog-review
fl security report ./catalog-review --format lean --out ./catalog.lean
```

For example, if sibling modules usually have a `views` folder, the reviewer can learn that pattern and check it against at least two examples set aside during learning. It also checks file placement, paired files and module boundaries. In JavaScript and TypeScript, the reviewer can recognize a particular local module and imported symbol, including supported TypeScript path aliases. It can also observe simple call ordering and data flow in exported functions.

Lean checks the counts and verdict for each learned rule against the recorded observations. It cannot establish that extraction captured every dependency or that the convention is desirable. An exception can be intentional. When the reviewer generates theorems, the report includes `conventions.lean` for export.

### Check a change against saved conventions

Save a report from a trusted revision, then pass its `report.json` as `--baseline` on future runs. Keep the baseline outside the project under review. For example, to compare two checkouts of the same project, run the following from their parent directory.

```sh
fl security architecture --project ./catalog-main --out ./trusted-review
fl security architecture --project ./catalog-change \
  --baseline ./trusted-review/report.json --out ./change-review
```

The initial report needs at least one fully matching rule checked by Lean. Older reports without baseline metadata must be regenerated. The reviewer carries forward matching rules and previously pinned rules. If a file moves, the reviewer can still check the original expectation even when the changed snapshot would no longer teach it that rule. A partial baseline still leaves gaps in coverage.

In CI, read the trusted report from protected storage and write the new report separately. Review intentional changes before replacing the baseline. These results are advisory and have no effect on the security score.

### Architecture exit codes

| Exit code | Meaning |
| --- | --- |
| 0 | Lean checked the learned rules and the recorded sample matched them all. |
| 1 | An input, output or tool error prevented the review. |
| 2 | The review found deviations. Inspect the affected examples. |
| 3 | Coverage is incomplete. The sample may be insufficient, truncated or partly unknown, or Lean verification may be unavailable. |

## Check service conventions

Choose a service you own. For example, if your controllers live in `src/modules/billing/api/controllers`, point `--project` to `src/modules/billing`. Supply the full 40-character lowercase Git SHA of an earlier trusted commit in that repository. Keep the review output outside the source tree.

```sh
fl security conventions --project ./src/modules/billing \
  --base "$TRUSTED_COMMIT_SHA" --out ../billing-conventions
```

The trusted platform checkout supplies the reviewer. The service supplies TypeScript declarations only. The reviewer learns conventions from the earlier revision and checks the current declarations against them using Lean. A difference may reflect an intentional change. A match alone cannot demonstrate runtime enforcement.

Exit 0 means the checked declarations matched, 2 means differences need review and 3 means coverage is incomplete. The standalone report includes JSON, HTML and Lean files. PDF generation is unavailable for this command.

## Review a saved report card

```sh
fl security report --card ./card.json --app example-api --out ./coverage --pdf
```

The label must start with an ASCII letter or digit and contain at most 64 letters, digits, dots, hyphens or underscores. The coverage review keeps the original score and records gaps in the saved evidence. Even a successfully generated review returns 3 because archived scores cannot establish current deployment conditions. Omit `--pdf` for HTML and JSON only.

## Inspect individual checks on a saved run

The CLI reads the signed-in application's saved results. A command that only inspects a report exits successfully when it can read and validate it, even if some checks failed. Add `--gate` and the expected commit to make the result block CI. These commands never start a new assessment.

```sh
fl app readiness checks --run "$RUN_ID"
fl app readiness checks --card "$CARD_ID" --json
fl app readiness checks --run "$RUN_ID" --gate --commit "$GITHUB_SHA" --json
```

Use a full 40-character commit from the revision you want to release. An older report cannot clear a gate for a new commit. To require specific evidence, repeat `--require-check ID` using IDs from the check list. A required ID needs a passing result even if it was excluded from the original scope. The platform can detect missing results referenced by the saved checklist. It cannot infer an expected test that was never listed.

Select one record. `--run` also checks run completion. `--card` evaluates the saved artifact in its own right. A template publisher can use `--template-run` to inspect a template separately. Template results cannot clear the application's gate. Use `--path` for another application root.

The check gate covers recorded deterministic results. An applicable failure blocks it. Missing, duplicate, inconsistent, unfinished or unresolved evidence prevents a pass. Excluded checks never count as passes. A partial check can pass while the broader requirement remains unverified, and partial passes alone never clear the gate: at least one passing check must fully cover its requirement. Neither the overall score nor a count of formal proofs can substitute for a check.

The JSON output contains `checkGate` (the dashboard export) and `gate` (the CI decision, or `null` for inspection). Read the exit code even when saving the output. If the platform cannot return a valid record the command exits unsuccessfully and may produce no JSON. Keep files and CI logs private because they can contain project paths and saved evidence.

## Check and export an existing report

```sh
fl security report ./change-review
fl security report ./change-review --format pdf --out ./review-copy.pdf
```

The CLI checks the known report files against `SHA256SUMS.txt` before exporting. Available formats depend on what the original run produced. Choose `html`, `json`, `pdf`, `summary`, `lean` for generated convention statements, or `form` for the release review form. Export requires a new filename. File integrity alone cannot authenticate the unsigned manifest or its author. Keep the source directory and its original manifest under trusted control.

## Verify a signed release

```sh
fl security verify --release release.json --signature release.sig \
  --key issuer-public.pem --expect approved-scope.json \
  --out ./release-review --pdf
```

The detached signature covers the exact bytes of the release JSON. Use the independently trusted issuer's public Ed25519 PEM key and the separately approved scope. Only a public key is needed. The platform reviewer's `README.md` documents the scope and receipt schema.

The default evaluation time is current UTC. For historical replay, add `--at 2026-12-12T12:00:00Z`. A historical decision applies only at the specified time. A signature authenticates what the issuer stated. The issuer remains responsible for the accuracy and completeness of the evidence.

## Interpret outcomes

For completed reviewer invocations, 0 means the requested check passed within its scope, 1 indicates invalid inputs or a tool or output error, 2 indicates a failed check or open exception, and 3 means evidence remains incomplete. The CLI preserves the reviewer's exit code. A successful file export indicates only that the file matched its manifest. No command grants deployment permissions.
