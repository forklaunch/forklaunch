# Security review

[The workflow](../../.github/workflows/security-review.yml) runs on every push, pull request and merge group. The **Security review** job requires all four suites to pass. It also runs on manual dispatch. Selecting that status as a required repository check is a separate branch protection setting.

| Suite | Checks | Local prerequisites |
| --- | --- | --- |
| `framework` | Span attributes, route authorization, tenant binding, filter behavior and in-memory libSQL | Install the locked framework workspace and build `@forklaunch/common` and `@forklaunch/validator` |
| `rust` | Session callbacks, adapter verification order and native policy | Rust 1.100.0 and cached dependencies for `framework-rs/Cargo.lock` |
| `cli` | Security command tests, starter unit tests, temporary application, no overwrites, SDK with fake fetch and zero MCP tools in memory and over standard I/O | Locked framework dependencies and a debug CLI built in `cli/target`. The CLI ignores its lockfile, so CI resolves once and reuses that lock within the job. |
| `iam` | Authorization with a tenant-aware fake, then 15 PostgreSQL assertions covering tenant filtering and directory write rollback | Locked blueprint dependencies and a disposable PostgreSQL fixture on loopback port 55432 as configured in the workflow |

Use Node 26, pnpm 11.28.7 and Python 3.11 or later. CI sets `RUSTUP_TOOLCHAIN=1.100.0` for the Rust and CLI jobs. The workflow includes the exact setup commands. From the repository root, after setup, choose the appropriate suite and an output filename.

```sh
python3 -B -m unittest discover -s scripts/security-review
python3 -B scripts/security-review/review.py framework --output /tmp/framework-review.json
```

The runner makes no installs. The IAM fixture creates and drops a randomly named table in a synthetic database. Keep the test service separate from application databases. The starter checks compile with the versions in the framework lockfile, using temporary links, and reject a mismatch with the generated manifest.

Each suite prints a Markdown table and writes JSON containing fixed check names, outcomes, passing counts and generic failure reasons. A setup failure marks the suite skipped. Empty, skipped, incomplete and failed results block the review. Other checks still run after an individual check fails. CI keeps one JSON artifact per suite for 14 days, including on ordinary test failures. A runner that fails before uploading cannot provide an artifact. To diagnose a failure, run the corresponding test locally in a disposable development environment. Child output, application data and environment values are excluded from the report.

The final job collects four separate JSON artifacts for the same revision and run attempt. It publishes a combined Markdown summary and requires both the matrix and reconciliation to pass. If only a failed job is rerun, the partial set cannot authorize a green result. Rerun the complete workflow to obtain a fresh report.

To reconcile a downloaded set locally, keep one `security-review.json` per suite in separate subdirectories and run `python3 -B scripts/security-review/aggregate.py <directory>`. When set, `GITHUB_SHA` must match the revision under review. The result covers the listed regression tests only. It has no deployment authority.
