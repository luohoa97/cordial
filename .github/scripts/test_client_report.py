#!/usr/bin/env python3
"""Tests for the daily client test's issue. No network. Run: python3 .github/scripts/test_client_report.py"""

import io
import json
import pathlib
import sys
import tempfile
import unittest
from contextlib import redirect_stdout
from unittest import mock

sys.path.insert(0, str(pathlib.Path(__file__).parent))
import client_report as cr  # noqa: E402

LOG = 'linker: cannot locate symbol "newthing" referenced by "libroblox.so"\n' * 2 + "```\nlast line\n"


class Report(unittest.TestCase):
    def run_with(self, issues, failed=("Cordial 0.37.8 on x86_64", "main on aarch64")):
        """What `gh` was asked to write, given the open issues."""
        writes = []

        def gh(*args, stdin=None):
            if args[:2] == ("issue", "list"):
                return json.dumps(issues)
            writes.append((args, stdin))
            return "https://example.invalid/1\n"

        with tempfile.TemporaryDirectory() as d, mock.patch.object(cr, "gh", gh), redirect_stdout(io.StringIO()):
            for name in failed:
                result = pathlib.Path(d, name)
                result.mkdir()
                (result / "roblox").write_text("2.750.0.1\n")
                (result / "client.log").write_text(LOG)
                (result / "steps.txt").write_text("FAILED: waited 120 s for the landing page\n")
            cr.main(d, "https://example.invalid/run")
        return writes

    def issue(self, title=cr.TITLE, body="", comments=(), author=cr.BOT):
        return {"number": 7, "title": title, "author": {"login": author}, "body": body,
                "comments": [{"body": c} for c in comments]}

    def test_the_first_failure_opens_an_issue_with_what_is_needed(self):
        [(args, body)] = self.run_with([self.issue(title="Something else"), self.issue(author="somebody")])
        self.assertEqual(args[:2], ("issue", "create"))
        for wanted in ("Roblox 2.750.0.1 failed", "https://example.invalid/run", "waited 120 s", "last line",
                       "Failed with: **Cordial 0.37.8 on x86_64**, **main on aarch64**."):
            self.assertIn(wanted, body)
        self.assertEqual(body.count("`newthing`"), 2)

    def test_a_run_where_only_the_download_failed_says_nothing(self):
        self.assertEqual(self.run_with([], failed=()), [])

    def test_another_version_is_a_comment_on_the_open_issue(self):
        [(args, _)] = self.run_with([self.issue(body="Roblox 2.749.0.9 failed the daily")])
        self.assertEqual(args[:3], ("issue", "comment", "7"))

    def test_a_version_already_there_is_not_repeated(self):
        said = "Roblox 2.750.0.1 failed the daily\n\nFailed with: **Cordial 0.37.8 on x86_64**, **main on aarch64**."
        self.assertEqual(self.run_with([self.issue(body=said)]), [])
        self.assertEqual(self.run_with([self.issue(comments=["other", said])]), [])

    def test_another_client_failing_on_that_version_is_added_alone(self):
        said = "Roblox 2.750.0.1 failed the daily\n\nFailed with: **main on aarch64**."
        [(args, body)] = self.run_with([self.issue(body=said)])
        self.assertEqual(args[:3], ("issue", "comment", "7"))
        self.assertIn("Failed with: **Cordial 0.37.8 on x86_64**.", body)

    def test_one_client_failing_alone_opens_an_issue(self):
        [(args, body)] = self.run_with([], failed=("main on x86_64",))
        self.assertEqual(args[:2], ("issue", "create"))
        self.assertIn("Failed with: **main on x86_64**.", body)

    def test_the_workflow_puts_the_directories_where_this_looks(self):
        # download-artifact drops a lone artifact's own directory, so each holds one.
        workflow = (pathlib.Path(__file__).parents[1] / "workflows/client.yml").read_text()
        self.assertIn("RESULT: /var/tmp/client/results/${{", workflow)
        self.assertIn("path: /var/tmp/client/results\n", workflow)
        self.assertIn("path: results\n          merge-multiple: true\n", workflow)

    def test_a_client_that_left_no_log_is_still_reported(self):
        with tempfile.TemporaryDirectory() as d:
            self.assertIn("Roblox 1.2 failed", cr.report("1.2", [pathlib.Path(d)], "url"))


if __name__ == "__main__":
    unittest.main()
