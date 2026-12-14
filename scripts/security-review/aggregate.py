"""Join security-review.json files into a counts-only Markdown gate."""

import argparse
import json
import os
import re
from pathlib import Path

from review import SUITES


def unique_keys(pairs):
    obj = dict(pairs)
    if len(obj) != len(pairs):
        raise ValueError("duplicate key")
    return obj


def inspect_report(report, expected):
    checks = report["checks"]
    if not isinstance(checks, list) or not checks:
        raise ValueError("empty suite")
    rows = {row["check"]: row for row in checks}
    if len(rows) != len(checks) or set(rows) != set(expected):
        raise ValueError("check inventory mismatch")
    passed = tests = 0
    failed = skipped = False
    for label in expected:
        row = rows[label]
        status = row["status"]
        if status == "passed":
            count = row["count"]
            if type(count) is not int or not 0 < count < 100_000:
                raise ValueError("invalid count")
            passed += 1
            tests += count
        elif status in ("failed", "skipped") and "count" not in row:
            failed |= status == "failed"
            skipped |= status == "skipped"
        else:
            raise ValueError("invalid result")
    result = "failed" if failed else "skipped" if skipped else "passed"
    if report["status"] != result:
        raise ValueError("inconsistent summary")
    return result, passed, tests


def aggregate(root):
    revision = os.environ.get("GITHUB_SHA", "")
    pinned = revision if re.fullmatch("[0-9a-f]{40}", revision) else None
    results, revisions = {}, set()
    invalid = 0
    for path in sorted(root.rglob("security-review.json")):
        try:
            if path.is_symlink() or not path.is_file() or path.stat().st_size > 65536:
                raise ValueError("invalid file")
            report = json.loads(path.read_text(encoding="utf-8"), object_pairs_hook=unique_keys)
            suite = report["suite"]
            if suite not in SUITES:
                raise ValueError("unknown suite")
            if suite in results:
                results[suite] = ("duplicate", 0, 0)
                continue
            results[suite] = ("invalid", 0, 0)
            sha = report["revision"]
            if sha is not None and not re.fullmatch("[0-9a-f]{40}", sha):
                raise ValueError("invalid revision")
            if pinned and sha != pinned:
                raise ValueError("wrong revision")
            revisions.add(sha)
            results[suite] = inspect_report(report, SUITES[suite])
        except (KeyError, TypeError, ValueError, OSError, RecursionError):
            invalid += 1

    ready = bool(SUITES) and not invalid and len(revisions) == 1 and all(
        results.get(name, ("missing",))[0] == "passed" for name in SUITES
    )
    print("## ForkLaunch security review · " + ("PASS" if ready else "HOLD"))
    print("\n| Suite | Result | Checks passed | Tests passed | Next step |")
    print("| --- | --- | ---: | ---: | --- |")
    steps = {
        "passed": "Complete",
        "failed": "Review failures and rerun",
        "skipped": "Fix setup and rerun",
        "missing": "Run the missing suite",
        "invalid": "Regenerate evidence for this revision",
        "duplicate": "Use a single run attempt",
    }
    for suite, checks in SUITES.items():
        result, passed, tests = results.get(suite, ("missing", 0, 0))
        print(f"| {suite} | {result} | {passed}/{len(checks)} | {tests} | {steps[result]} |")
    if invalid:
        print(f"\nRejected {invalid} invalid report(s). Regenerate evidence for the same revision.")
    if len(revisions) > 1:
        print("\nMixed revisions. Collect all suites from one revision.")
    return 0 if ready else 1


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    raise SystemExit(aggregate(parser.parse_args().directory))
