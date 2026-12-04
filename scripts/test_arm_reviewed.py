"""Tests for scripts/arm-reviewed.py, which picks reviewed pull requests to auto-merge."""
import importlib.util
import unittest
from pathlib import Path

SPEC = importlib.util.spec_from_file_location("arm_reviewed", Path(__file__).parent / "arm-reviewed.py")
arm = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(arm)
decide = arm.decide

REPO = "owner/project"
HEAD = "0123456789abcdef0123456789abcdef01234567"
OLD = "fedcba9876543210fedcba9876543210fedcba98"


def pr(**changes):
    base = {
        "number": 7,
        "title": "fix: something",
        "draft": False,
        "auto_merge": None,
        "user": {"login": "owner"},
        "head": {"sha": HEAD, "repo": {"full_name": REPO}},
    }
    base.update(changes)
    return base


def marker(sha=HEAD, association="OWNER", text="findings fixed"):
    return {
        "author_association": association,
        "user": {"login": "owner"},
        "body": f"<!-- code-review: done --> head {sha}: {text}",
    }


class ArmReviewedTests(unittest.TestCase):
    def test_arms_a_reviewed_pull_request(self):
        armed, reason = decide(REPO, pr(), [marker()])
        self.assertTrue(armed, reason)

    def test_the_marker_may_sit_among_other_comments(self):
        chatter = {"author_association": "NONE", "user": {"login": "x"}, "body": "nice"}
        self.assertTrue(decide(REPO, pr(), [chatter, marker(), chatter])[0])

    def test_the_sha_may_be_upper_case(self):
        self.assertTrue(decide(REPO, pr(), [marker(sha=HEAD.upper())])[0])

    def test_no_marker_is_not_armed(self):
        armed, reason = decide(REPO, pr(), [])
        self.assertFalse(armed)
        self.assertIn("marker", reason)

    def test_a_marker_for_an_older_head_does_not_count(self):
        armed, reason = decide(REPO, pr(), [marker(sha=OLD)])
        self.assertFalse(armed)
        self.assertIn("head", reason)

    def test_a_short_sha_does_not_count(self):
        self.assertFalse(decide(REPO, pr(), [marker(sha=HEAD[:12])])[0])

    def test_the_sha_must_stand_alone(self):
        self.assertFalse(decide(REPO, pr(), [marker(sha=HEAD + "0")])[0])
        self.assertFalse(decide(REPO, pr(), [marker(sha="a" + HEAD)])[0])

    def test_a_head_sha_without_the_marker_does_not_count(self):
        comment = dict(marker(), body=f"head {HEAD}: looks fine")
        self.assertFalse(decide(REPO, pr(), [comment])[0])

    def test_only_the_owner_can_mark(self):
        for association in ("MEMBER", "COLLABORATOR", "CONTRIBUTOR", "NONE", "FIRST_TIME_CONTRIBUTOR", None):
            with self.subTest(association=association):
                armed, reason = decide(REPO, pr(), [marker(association=association)])
                self.assertFalse(armed)
                self.assertIn("owner", reason)

    def test_a_draft_is_not_armed(self):
        armed, reason = decide(REPO, pr(draft=True), [marker()])
        self.assertFalse(armed)
        self.assertIn("draft", reason)

    def test_a_fork_is_not_armed(self):
        fork = pr(head={"sha": HEAD, "repo": {"full_name": "stranger/project"}})
        armed, reason = decide(REPO, fork, [marker()])
        self.assertFalse(armed)
        self.assertIn("fork", reason)

    def test_a_deleted_fork_is_not_armed(self):
        gone = pr(head={"sha": HEAD, "repo": None})
        self.assertFalse(decide(REPO, gone, [marker()])[0])

    def test_the_repository_name_is_compared_without_case(self):
        same = pr(head={"sha": HEAD, "repo": {"full_name": "Owner/Project"}})
        self.assertTrue(decide(REPO, same, [marker()])[0])

    def test_a_release_pull_request_is_not_armed(self):
        for title in ("chore(release): v1.2.3", "chore(release): tidy", "  chore(release): v0.1.0"):
            with self.subTest(title=title):
                armed, reason = decide(REPO, pr(title=title), [marker()])
                self.assertFalse(armed)
                self.assertIn("release", reason)

    def test_a_title_mentioning_a_release_later_is_armed(self):
        self.assertTrue(decide(REPO, pr(title="docs: explain chore(release) pull requests"), [marker()])[0])

    def test_an_armed_pull_request_is_left_alone(self):
        armed, reason = decide(REPO, pr(auto_merge={"merge_method": "squash"}), [marker()])
        self.assertFalse(armed)
        self.assertIn("already", reason)

    def test_dependabot_keeps_its_own_path(self):
        for login in ("dependabot[bot]", "app/dependabot"):
            with self.subTest(login=login):
                armed, reason = decide(REPO, pr(user={"login": login}), [marker()])
                self.assertFalse(armed)
                self.assertIn("Dependabot", reason)


class CollectTests(unittest.TestCase):
    def test_follows_pages_until_a_short_one(self):
        pages = {1: [1] * arm.PAGE, 2: [2] * arm.PAGE, 3: [3]}
        self.assertEqual(len(arm.collect(lambda page: pages[page])), 2 * arm.PAGE + 1)

    def test_stops_after_an_empty_page(self):
        pages = {1: [1] * arm.PAGE, 2: []}
        self.assertEqual(len(arm.collect(lambda page: pages[page])), arm.PAGE)


if __name__ == "__main__":
    unittest.main()
