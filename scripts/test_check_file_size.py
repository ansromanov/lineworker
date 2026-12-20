import importlib.util
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path


SCRIPT = Path(__file__).with_name("check-file-size.py")
SPEC = importlib.util.spec_from_file_location("check_file_size", SCRIPT)
check_file_size = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(check_file_size)


class CheckFileSizeTests(unittest.TestCase):
    def test_changed_file_under_limit_passes(self):
        problems = check_file_size.check_sizes(
            {"src/small.rs": 12}, {"src/small.rs": 10}, {"src/small.rs"}, 800
        )

        self.assertEqual(problems, [])

    def test_changed_over_limit_file_that_grew_fails(self):
        problems = check_file_size.check_sizes(
            {"src/large.rs": 821}, {"src/large.rs": 820}, {"src/large.rs"}, 800
        )

        self.assertEqual(len(problems), 1)
        self.assertIn("src/large.rs", problems[0])
        self.assertIn("grew from 820 to 821", problems[0])

    def test_changed_over_limit_file_same_size_or_smaller_passes(self):
        for current_size in (820, 819):
            with self.subTest(current_size=current_size):
                problems = check_file_size.check_sizes(
                    {"src/large.rs": current_size},
                    {"src/large.rs": 820},
                    {"src/large.rs"},
                    800,
                )

                self.assertEqual(problems, [])

    def test_changed_file_at_limit_cannot_exceed_it(self):
        problems = check_file_size.check_sizes(
            {"src/limit.rs": 801}, {"src/limit.rs": 800}, {"src/limit.rs"}, 800
        )

        self.assertEqual(len(problems), 1)
        self.assertIn("src/limit.rs", problems[0])

    def test_untouched_over_limit_file_passes_changed_only_check(self):
        problems = check_file_size.check_sizes(
            {"src/small.rs": 12, "src/large.rs": 820},
            {"src/small.rs": 10, "src/large.rs": 820},
            {"src/small.rs"},
            800,
        )

        self.assertEqual(problems, [])

    def test_full_check_fails_over_limit_file(self):
        problems = check_file_size.check_sizes(
            {"src/large.rs": 820}, {}, None, 800
        )

        self.assertEqual(len(problems), 1)
        self.assertIn("src/large.rs", problems[0])
        self.assertIn("820 lines", problems[0])


class GitRepoTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.dir = tmp.name
        self.git("init", "-q", "-b", "main")
        self.git("config", "user.email", "t@example.com")
        self.git("config", "user.name", "t")
        os.makedirs(os.path.join(self.dir, "src"))

    def git(self, *args):
        subprocess.run(["git", *args], cwd=self.dir, check=True, capture_output=True)

    def write(self, name, lines, sep="\n"):
        with open(os.path.join(self.dir, name), "w", newline="") as f:
            f.write(sep.join(f"l{i}" for i in range(lines)) + sep)

    def commit(self, msg):
        self.git("add", "-A")
        self.git("commit", "-q", "-m", msg)

    def run_check(self):
        return subprocess.run(
            [sys.executable, str(SCRIPT), "--changed-from", "main"],
            cwd=self.dir,
            capture_output=True,
            text=True,
        )

    def test_old_size_comes_from_merge_base_not_base_tip(self):
        self.write("src/big.rs", 820)
        self.commit("init")
        self.git("checkout", "-q", "-b", "pr")
        self.write("src/big.rs", 815)
        self.commit("pr shrinks")
        self.git("checkout", "-q", "main")
        self.write("src/big.rs", 810)
        self.commit("base shrinks more")
        self.git("checkout", "-q", "pr")

        result = self.run_check()

        self.assertEqual(result.returncode, 0, result.stdout)

    def test_growth_over_merge_base_fails_even_if_base_tip_is_larger(self):
        self.write("src/big.rs", 820)
        self.commit("init")
        self.git("checkout", "-q", "-b", "pr")
        self.write("src/big.rs", 825)
        self.commit("pr grows")
        self.git("checkout", "-q", "main")
        self.write("src/big.rs", 830)
        self.commit("base grows more")
        self.git("checkout", "-q", "pr")

        result = self.run_check()

        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn("grew from 820 to 825", result.stdout)

    def test_renamed_over_limit_file_not_grown_passes(self):
        self.write("src/old.rs", 820)
        self.commit("init")
        self.git("checkout", "-q", "-b", "pr")
        self.git("mv", "src/old.rs", "src/new.rs")
        self.commit("rename")

        result = self.run_check()

        self.assertEqual(result.returncode, 0, result.stdout)

    def test_renamed_over_limit_file_that_grew_fails(self):
        self.write("src/old.rs", 820)
        self.commit("init")
        self.git("checkout", "-q", "-b", "pr")
        self.git("mv", "src/old.rs", "src/new.rs")
        self.write("src/new.rs", 822)
        self.commit("rename and grow")

        result = self.run_check()

        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn("grew from 820 to 822", result.stdout)

    def test_form_feed_in_base_does_not_hide_growth(self):
        self.write("src/ff.rs", 809)
        with open(os.path.join(self.dir, "src/ff.rs"), "a", newline="") as f:
            f.write("a\x0cb\x85c\n")  # 810 real lines
        self.commit("init")
        self.git("checkout", "-q", "-b", "pr")
        with open(os.path.join(self.dir, "src/ff.rs"), "a", newline="") as f:
            f.write("one more\n")
        self.commit("grow by one line")

        result = self.run_check()

        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn("grew from 810 to 811", result.stdout)

    def test_count_lines_counts_newlines_and_trailing_partial_line(self):
        self.assertEqual(check_file_size.count_lines(b""), 0)
        self.assertEqual(check_file_size.count_lines(b"a\nb\n"), 2)
        self.assertEqual(check_file_size.count_lines(b"a\nb"), 2)
        self.assertEqual(check_file_size.count_lines(b"a\x0cb\r\n"), 1)


if __name__ == "__main__":
    unittest.main()
