"""Tests for scripts/check-needs.py, the fail-closed aggregator of the CI jobs."""
import importlib.util
import unittest
from pathlib import Path

SPEC = importlib.util.spec_from_file_location(
    "check_needs", Path(__file__).parent / "check-needs.py"
)
cn = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(cn)
bad = cn.bad_jobs

SKIPPABLE = {"tests-changed", "review-bot"}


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
        self.assertEqual(bad(needs(**{"review-bot": "failure"}), SKIPPABLE), ["review-bot"])

    def test_no_needs_fails(self):
        self.assertEqual(bad({}, SKIPPABLE), ["(no needed jobs)"])


if __name__ == "__main__":
    unittest.main()
