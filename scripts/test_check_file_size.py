import importlib.util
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


if __name__ == "__main__":
    unittest.main()
