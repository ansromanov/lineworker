"""Tests for scripts/check-needs.py, the fail-closed aggregator of the CI jobs."""
import importlib.util
import re
import unittest
from pathlib import Path

SPEC = importlib.util.spec_from_file_location(
    "check_needs", Path(__file__).parent / "check-needs.py"
)
cn = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(cn)
bad = cn.bad_jobs

SKIPPABLE = {"tests-changed", "issue-linked"}


def needs(**results):
    return {name: {"result": r} for name, r in results.items()}


class CheckNeedsTests(unittest.TestCase):
    def test_all_success_passes(self):
        self.assertEqual(bad(needs(rust="success", deny="success"), SKIPPABLE), [])

    def test_failure_and_cancelled_fail(self):
        self.assertEqual(bad(needs(rust="failure", deny="success"), SKIPPABLE), ["rust"])
        self.assertEqual(bad(needs(rust="cancelled", deny="success"), SKIPPABLE), ["rust"])

    def test_unexpected_result_fails_closed(self):
        self.assertEqual(bad(needs(rust="", deny="success"), SKIPPABLE), ["rust"])
        self.assertEqual(bad(needs(rust="weird", deny="success"), SKIPPABLE), ["rust"])

    def test_skipped_needs_an_allowance(self):
        self.assertEqual(bad(needs(rust="skipped"), SKIPPABLE), ["rust"])
        self.assertEqual(bad(needs(**{"tests-changed": "skipped"}), SKIPPABLE), [])

    def test_allowed_job_still_fails_on_failure(self):
        self.assertEqual(bad(needs(**{"issue-linked": "failure"}), SKIPPABLE), ["issue-linked"])

    def test_pull_request_event_allows_no_skips(self):
        self.assertEqual(
            bad(needs(**{"tests-changed": "skipped"}), SKIPPABLE, "pull_request"),
            ["tests-changed"],
        )
        self.assertEqual(bad(needs(**{"tests-changed": "skipped"}), SKIPPABLE, "push"), [])

    def test_always_skippable_job_may_skip_even_on_a_pull_request(self):
        n = needs(docker="skipped", rust="success")
        self.assertEqual(bad(n, SKIPPABLE, "pull_request", {"docker"}), [])
        self.assertEqual(bad(n, SKIPPABLE, "push", {"docker"}), [])

    def test_always_skippable_is_not_a_blanket_allowance(self):
        n = needs(docker="skipped", rust="skipped")
        self.assertEqual(bad(n, SKIPPABLE, "pull_request", {"docker"}), ["rust"])
        self.assertEqual(bad(needs(docker="failure"), SKIPPABLE, "push", {"docker"}), ["docker"])

    def test_main_rejects_a_needs_that_is_not_an_object(self):
        import os
        from unittest import mock
        for value in ("null", "[]", "x"):
            with mock.patch.dict(os.environ, {"NEEDS": value}), mock.patch("sys.stderr"):
                self.assertEqual(cn.main(), 1)

    def test_no_needs_fails(self):
        self.assertEqual(bad({}, SKIPPABLE), ["(no needed jobs)"])

    def test_workflow_allowance_matches_pull_request_only_jobs(self):
        ci = (Path(__file__).parent.parent / ".github/workflows/ci.yml").read_text()
        pr_only = set(re.findall(
            r"^  ([\w-]+):\n(?:    name:.*\n)?    if: github\.event_name == 'pull_request'", ci, re.M))
        allow = re.search(r"ALLOW_SKIPPED: (\S+)", ci).group(1).split(",")
        self.assertTrue(pr_only)
        self.assertEqual(set(allow), pr_only)


if __name__ == "__main__":
    unittest.main()
