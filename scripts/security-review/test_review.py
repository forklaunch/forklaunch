import io
import json
import os
import subprocess
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from unittest.mock import patch

import review


class ReviewTests(unittest.TestCase):
    def invoke(self, checks, skip=False):
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory) / "results.json"
            argv = ["review.py", "fixture", "--output", str(output)]
            stream = io.StringIO()
            with patch.dict(review.SUITES, fixture=checks), patch("sys.argv", argv), \
                    patch.dict(os.environ, SKIP_CHECKS=str(skip).lower()), redirect_stdout(stream):
                status = review.main()
            return status, json.loads(output.read_text()), stream.getvalue()

    def test_pass_requires_actual_results(self):
        status, report, summary = self.invoke({"test": lambda: 4})
        self.assertEqual(status, 0)
        self.assertEqual(report["status"], "passed")
        self.assertIn("| test | passed | 4 |", summary)
        self.assertNotEqual(self.invoke({})[0], 0)
        self.assertNotEqual(self.invoke({"empty": lambda: 0})[0], 0)

    def test_failure_keeps_other_results_and_excludes_child_output(self):
        def bad():
            raise subprocess.CalledProcessError(1, ["private-arg"], "private-out", "private-err")

        status, report, summary = self.invoke({"first": bad, "second": lambda: 1})
        self.assertNotEqual(status, 0)
        self.assertEqual([r["status"] for r in report["checks"]], ["failed", "passed"])
        self.assertNotIn("private-", json.dumps(report) + summary)

    def test_setup_failure_cannot_pass_and_does_not_run_children(self):
        status, report, _ = self.invoke({"blocked": self.fail}, skip=True)
        self.assertNotEqual(status, 0)
        self.assertEqual(report["status"], "skipped")
        self.assertEqual(report["checks"][0]["status"], "skipped")

    def test_skipped_and_missing_vitest_cases_fail(self):
        good = {"success": True, "numPassedTests": 4, "numTotalTests": 4}
        self.assertEqual(review.vitest_count(good, 4), 4)
        for update in [{"numPassedTests": 3}, {"numTotalTests": 5}, {"success": False}]:
            with self.assertRaises(ValueError):
                review.vitest_count({**good, **update}, 4)

    def test_rust_empty_and_ignored_fail(self):
        with patch.object(review, "execute") as run:
            for count, ignored in [(0, 0), (4, 1), (4, 0)]:
                run.return_value = f"test result: ok. {count} passed; 0 failed; {ignored} ignored;"
                result = review.evaluate({"rust": review.SUITES["rust"]["session authorization"]})
                self.assertEqual(result[0]["status"], "passed" if count and not ignored else "failed")
            self.assertIn("auth", run.call_args.args)

    def test_postgres_requires_all_fixture_assertions(self):
        with patch.object(review, "execute") as run:
            for count in [0, 8, 14, 15]:
                run.return_value = f"{count} PostgreSQL tenant assertions passed on synthetic records."
                result = review.evaluate({"postgres": review.postgres})
                self.assertEqual(result[0]["status"], "passed" if count == 15 else "failed")
