"""Run one offline regression suite and retain only bounded test counts and outcomes."""

import argparse
import json
import os
import re
import subprocess
import tempfile
from functools import partial
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]


def execute(directory, *args):
    # Keep setup and hosting credentials out of test processes. Never forward child logs.
    allowed = ("HOME", "PATH", "TMPDIR", "CARGO_HOME", "RUSTUP_HOME", "RUSTUP_TOOLCHAIN",
               "CARGO_INCREMENTAL", "CARGO_PROFILE_DEV_DEBUG", "CARGO_PROFILE_TEST_DEBUG")
    env = {key: os.environ[key] for key in allowed if key in os.environ}
    return subprocess.run(
        args, cwd=ROOT / directory, env={**env, "CI": "1"}, check=True,
        stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=900,
    ).stdout


def validate_count(count, minimum):
    if type(count) is not int or not minimum <= count < 100_000:
        raise ValueError("invalid test count")
    return count


def vitest_count(report, minimum):
    count = validate_count(report["numPassedTests"], minimum)
    if report["success"] is not True or report["numTotalTests"] != count:
        raise ValueError("incomplete Vitest run")
    return count


def vitest(file, minimum):
    with tempfile.TemporaryDirectory() as directory:
        out = Path(directory) / "vitest.json"
        execute("framework", "node", "node_modules/vitest/vitest.mjs", "run",
                f"core/__test__/{file}.test.ts", "--reporter=json", f"--outputFile={out}")
        return vitest_count(json.loads(out.read_text()), minimum)


def matched_count(output, pattern, minimum):
    match = re.search(pattern, output, flags=re.MULTILINE)
    return validate_count(int(match.group(1)) if match else None, minimum)


def cargo(package, selector, minimum):
    cli = package == "forklaunch"
    options = ["--bin", package] if cli else ["-p", package, "--lib"]
    if package == "forklaunch-core":
        options += ["--features", "auth"]
    elif package == "forklaunch-axum":
        options += ["--features", "native"]
    output = execute("cli" if cli else "framework-rs", "cargo", "test",
                     "--locked", "--offline", *options, "--", selector)
    return matched_count(output, r"^test result: ok\. (\d+) passed; 0 failed; 0 ignored;", minimum)


def iam():
    esbuild = execute("blueprint", "node", "-p",
                      "require('node:module').createRequire(require.resolve('tsup')).resolve('esbuild')")
    output = execute("blueprint", "node", "../cli/tests/fixtures/iam_authorization_scope.cjs",
                     esbuild.strip())
    return matched_count(output, r"^(\d+) authorization regressions passed$", 11)


def postgres():
    output = execute("blueprint", "node", "../scripts/security-review/tenant-postgres.mjs")
    return matched_count(output, r"^(\d+) PostgreSQL tenant assertions passed on synthetic records\.$", 15)


def starter(kind):
    output = execute(".", "python3", "-B", "scripts/security-review/scaffolds.py", kind)
    return matched_count(output, r"^(\d+) generated tests passed$", 2 if kind == "mcp" else 1)


SUITES = {
    "framework": {
        name: partial(vitest, name, minimum)
        for name, minimum in (
            ("pinoLoggerQueryPrivacy", 4),
            ("failClosedAuth", 29),
            ("tenantEmEmptyTenant", 10),
            ("tenantFilter", 21),
            ("tenantFilterFailClosed", 8),
        )
    },
    "rust": {
        "session authorization": partial(cargo, "forklaunch-core", "auth::typescript::session::tests::", 4),
        "session adapter": partial(cargo, "forklaunch-axum",
                                   "session::tests::custom_authorizer_runs_only_after_verification", 1),
        "native policy": partial(cargo, "forklaunch-axum", "native::session_policy::tests::", 3),
    },
    "cli": {
        "security commands": partial(cargo, "forklaunch", "security::tests::", 9),
        "timestamp compatibility": partial(cargo, "forklaunch", "core::clock::tests::", 4),
        "starter unit tests": partial(cargo, "forklaunch", "init::integration::tests::", 2),
        "SDK scaffold": partial(starter, "sdk"),
        "MCP scaffold": partial(starter, "mcp"),
    },
    "iam": {
        "IAM authorization": iam,
        "PostgreSQL tenancy": postgres,
    },
}


def evaluate(checks, skip=False):
    results = []
    for label, check in checks.items():
        row = {"check": label}
        if skip:
            row.update(status="skipped", reason="setup incomplete")
        else:
            try:
                count = validate_count(check(), 1)
                row.update(status="passed", count=count)
            except subprocess.TimeoutExpired:
                row.update(status="failed", reason="timeout")
            except subprocess.CalledProcessError:
                row.update(status="failed", reason="command failed")
            except OSError:
                row.update(status="failed", reason="missing tool or file")
            except (ValueError, KeyError, TypeError):
                row.update(status="failed", reason="invalid or incomplete results")
        results.append(row)
    return results


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("suite", choices=SUITES)
    parser.add_argument("--output", required=True, type=Path)
    args = parser.parse_args()
    skip = os.getenv("SKIP_CHECKS") == "true"
    rows = evaluate(SUITES[args.suite], skip)
    passed = bool(rows) and all(row["status"] == "passed" for row in rows)
    revision = os.getenv("GITHUB_SHA", "")
    report = {
        "suite": args.suite,
        "revision": revision if re.fullmatch("[0-9a-f]{40}", revision) else None,
        "status": "skipped" if skip else "passed" if passed else "failed",
        "checks": rows,
    }
    args.output.write_text(json.dumps(report, indent=2) + "\n")
    print(f"### Security review · {args.suite}\n")
    print("| Check | Status | Passed | Detail |\n| --- | --- | ---: | --- |")
    for row in rows:
        print(f"| {row['check']} | {row['status']} | {row.get('count', '—')} | {row.get('reason', '')} |")
    return 0 if passed else 1


if __name__ == "__main__":
    raise SystemExit(main())
