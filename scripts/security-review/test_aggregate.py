import io
import json
import os
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from unittest.mock import patch

from aggregate import SUITES, aggregate


class AggregateTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.reports = {
            name: dict(suite=name, revision="a" * 40, status="passed",
                       checks=[dict(check=label, status="passed", count=4) for label in checks])
            for name, checks in SUITES.items()
        }

    def check_gate(self, success=False, revision="a" * 40):
        for folder, data in self.reports.items():
            path = self.root / folder / "security-review.json"
            path.parent.mkdir(exist_ok=True)
            path.write_text(data if isinstance(data, str) else json.dumps(data))
        output = io.StringIO()
        with patch.dict(os.environ, GITHUB_SHA=revision), redirect_stdout(output):
            code = aggregate(self.root)
        self.assertEqual(code, 0 if success else 1)
        self.assertIn("PASS" if success else "HOLD", output.getvalue())
        self.assertNotIn("untrusted-marker", output.getvalue())
        return output.getvalue()

    def test_complete_matrix(self):
        summary = self.check_gate(True)
        self.assertEqual(summary, self.check_gate(True))
        for name, checks in SUITES.items():
            count = len(checks)
            self.assertIn(f"| {name} | passed | {count}/{count} | {4 * count} |", summary)

    def test_missing_or_empty(self):
        self.reports.pop(next(iter(SUITES)))
        self.check_gate()
        self.reports[next(iter(self.reports))]["checks"] = []
        self.check_gate()

    def test_malformed_and_unknown(self):
        for data in ["{", "", "null", '{"suite":"untrusted-marker"}', '{"k":1,"k":1}']:
            self.reports["extra"] = data
            self.check_gate()

    def test_duplicate_suite(self):
        self.reports["extra"] = next(iter(self.reports.values()))
        self.assertIn("duplicate", self.check_gate())

    def test_wrong_check_or_duplicate(self):
        first, second, *_ = self.reports.values()
        rows = first["checks"]
        rows[0] = second["checks"][0]
        self.check_gate()
        rows[0] = rows[1]
        self.check_gate()

    def test_rejected_counts_and_statuses(self):
        report = next(iter(self.reports.values()))
        row = report["checks"][0]
        for count in [0, -1, True, "untrusted-marker", 1.5]:
            row["count"] = count
            self.check_gate()
        del row["count"]
        for status in ["failed", "skipped"]:
            report["status"] = row["status"] = status
            row["reason"] = "untrusted-marker"
            self.assertIn(f"| {status} |", self.check_gate())
        report["status"] = "passed"
        self.check_gate()

    def test_revision(self):
        self.check_gate(revision="b" * 40)
        next(iter(self.reports.values()))["revision"] = None
        self.check_gate(revision="")
