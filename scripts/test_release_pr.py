"""Tests for the 1.0 guard in scripts/release-pr.sh: no version with major >= 1 without STABLE."""
import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).parent / "release-pr.sh"
GIT = ["git", "-c", "user.name=t", "-c", "user.email=t@example.com"]


def run_release(next_version, stable):
    """Runs release-pr.sh with DRY_RUN=1 in a throwaway repository; git-cliff is a stub."""
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp) / "repo"
        bin_dir = Path(tmp) / "bin"
        (root / "scripts").mkdir(parents=True)
        bin_dir.mkdir()
        shutil.copy(SCRIPT, root / "scripts" / "release-pr.sh")
        set_version = root / "scripts" / "set-version.sh"
        set_version.write_text("#!/usr/bin/env bash\nexit 0\n")
        set_version.chmod(0o755)
        cliff = bin_dir / "git-cliff"
        cliff.write_text(
            '#!/usr/bin/env bash\n'
            'if [[ "$1" == "--bumped-version" ]]; then echo "$FAKE_NEXT"; else echo "notes"; fi\n'
        )
        cliff.chmod(0o755)
        if stable is True:
            (root / "STABLE").write_text("2026-12-05 https://example.com/issues/1\n")
        elif stable == "":
            (root / "STABLE").write_text("")
        subprocess.run(["git", "init", "-q"], cwd=root, check=True)
        subprocess.run(GIT + ["add", "-A"], cwd=root, check=True)
        subprocess.run(GIT + ["commit", "-q", "-m", "init"], cwd=root, check=True)
        subprocess.run(["git", "tag", "v0.4.0"], cwd=root, check=True)
        env = dict(
            os.environ,
            DRY_RUN="1",
            FAKE_NEXT=next_version,
            PATH=f"{bin_dir}{os.pathsep}{os.environ['PATH']}",
        )
        return subprocess.run(
            ["bash", "scripts/release-pr.sh"], cwd=root, env=env, capture_output=True, text=True
        )


class ReleaseGuardTests(unittest.TestCase):
    def test_a_version_below_one_is_allowed(self):
        result = run_release("0.5.0", stable=False)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("chore(release): v0.5.0", result.stdout)

    def test_one_point_zero_is_refused_without_stable(self):
        result = run_release("1.0.0", stable=False)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("STABLE", result.stderr)
        self.assertIn("v1.0.0", result.stderr)

    def test_a_later_major_is_refused_without_stable(self):
        result = run_release("2.3.1", stable=False)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("STABLE", result.stderr)

    def test_an_empty_stable_file_does_not_count(self):
        result = run_release("1.0.0", stable="")
        self.assertNotEqual(result.returncode, 0)

    def test_a_leading_zero_is_not_read_as_octal(self):
        result = run_release("08.0.0", stable=False)
        self.assertIn("STABLE", result.stderr)

    def test_one_point_zero_is_allowed_with_stable(self):
        result = run_release("1.0.0", stable=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("chore(release): v1.0.0", result.stdout)


if __name__ == "__main__":
    unittest.main()
