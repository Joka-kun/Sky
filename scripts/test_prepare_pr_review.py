"""Offline safety tests for prepare-pr-review.py."""
import importlib.util
from pathlib import Path
import shutil
import subprocess
import sys
import time
import tempfile
import unittest
from unittest.mock import patch

SCRIPT = Path(__file__).with_name("prepare-pr-review.py")
spec = importlib.util.spec_from_file_location("prepare_pr_review", SCRIPT)
review = importlib.util.module_from_spec(spec)
spec.loader.exec_module(review)
SHA = "a" * 40


class PrepareTests(unittest.TestCase):
    def test_silent_diff_times_out_during_read(self):
        popen = subprocess.Popen
        children = []

        def stall(_command, **kwargs):
            children.append(popen([sys.executable, "-c", "import time; time.sleep(5)"], **kwargs))
            return children[-1]

        start = time.monotonic()
        with patch.object(review, "COMMAND_TIMEOUT", 0.15), patch.object(subprocess, "Popen", stall):
            with self.assertRaisesRegex(RuntimeError, "timed out"):
                review.diff_bytes(Path.cwd(), SHA, SHA, 100)
        self.assertLess(time.monotonic() - start, 3)
        self.assertIsNotNone(children[0].returncode)

    def fake_git(self, directory, calls, *, fetched=SHA, dirty=b"", merge=0):
        def run(root, *args, check=True):
            calls.append(args)
            if args[:2] == ("rev-parse", "--show-toplevel"):
                return type("Result", (), {"returncode": 0, "stdout": str(directory).encode()})()
            if args[:2] == ("status", "--porcelain"):
                return type("Result", (), {"returncode": 0, "stdout": dirty})()
            if args[:3] == ("rev-parse", "--verify", "HEAD"):
                return type("Result", (), {"returncode": 0, "stdout": SHA.encode()})()
            if args[:2] == ("rev-parse", "--verify"):
                return type("Result", (), {"returncode": 0, "stdout": fetched.encode()})()
            if args[:1] == ("merge-base",):
                return type("Result", (), {"returncode": merge, "stdout": b"base"})()
            return type("Result", (), {"returncode": 0, "stdout": b""})()
        return run

    def test_mocked_fetch_pinning_and_cleanup(self):
        with tempfile.TemporaryDirectory() as tmp:
            output = Path(tmp) / "review.diff"
            calls = []
            fake = self.fake_git(Path(tmp), calls)
            with patch.object(review, "git", side_effect=fake), patch.object(review, "diff_bytes", return_value=b"patch") as diff:
                self.assertEqual(review.prepare(17, SHA, output, root=tmp), 5)
            self.assertEqual(output.read_bytes(), b"patch")
            self.assertEqual(output.stat().st_mode & 0o777, 0o600)
            statuses = [call for call in calls if call[0] == "status"]
            self.assertEqual(len(statuses), 3)
            self.assertTrue(all("--ignore-submodules=none" in call for call in statuses))
            fetch = next(call for call in calls if call[0] == "fetch")
            self.assertIn("--no-recurse-submodules", fetch)
            self.assertIn("--refmap=", fetch)
            self.assertIn("--no-write-fetch-head", fetch)
            refspec = fetch[-1]
            temp_ref = refspec.split(":", 1)[1]
            self.assertTrue(refspec.startswith("+refs/pull/17/head:refs/sky/pr-review/"))
            self.assertIn(("update-ref", "-d", temp_ref), calls)
            self.assertIn(("merge-base", SHA, SHA), calls)
            diff.assert_called_once_with(Path(tmp), SHA, SHA, review.DEFAULT_MAX_BYTES)

    def test_checkout_name_preserves_trailing_space(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "project "
            fake = self.fake_git(str(root) + "\n", [])
            with patch.object(review, "git", side_effect=fake), patch.object(review, "diff_bytes", return_value=b"patch") as diff:
                review.prepare(1, SHA, Path(tmp) / "out", root=root)
            diff.assert_called_once_with(root, SHA, SHA, review.DEFAULT_MAX_BYTES)

    def test_mocks_reject_bad_sha_dirty_checkout_and_mergebase(self):
        with tempfile.TemporaryDirectory() as tmp:
            output = Path(tmp) / "out"
            calls = []
            with patch.object(review, "git", side_effect=self.fake_git(Path(tmp), calls, fetched="b" * 40)), patch.object(review, "diff_bytes") as diff:
                with self.assertRaisesRegex(ValueError, "does not match"):
                    review.prepare(1, SHA, output, root=tmp)
                diff.assert_not_called()
            with patch.object(review, "git", side_effect=self.fake_git(Path(tmp), [], dirty=b"?? file\n")):
                with self.assertRaisesRegex(ValueError, "clean"):
                    review.prepare(1, SHA, output, root=tmp)
            with patch.object(review, "git", side_effect=self.fake_git(Path(tmp), [], merge=1)):
                with self.assertRaisesRegex(ValueError, "merge base"):
                    review.prepare(1, SHA, output, root=tmp)
            output.write_text("keep")
            with self.assertRaisesRegex(ValueError, "already exists"):
                review.prepare(1, SHA, output, root=tmp)

    def test_mock_overflow_does_not_create_output(self):
        with tempfile.TemporaryDirectory() as tmp:
            output = Path(tmp) / "out"
            with patch.object(review, "git", side_effect=self.fake_git(Path(tmp), [])), patch.object(review, "diff_bytes", side_effect=ValueError("overflow")):
                with self.assertRaisesRegex(ValueError, "overflow"):
                    review.prepare(1, SHA, output, root=tmp)
            self.assertFalse(output.exists())

    @unittest.skipUnless(shutil.which("git"), "git unavailable")
    def test_real_offline_fetch_pin_success_overflow_and_ref_cleanup(self):
        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp)
            repo, origin = base / "repo", base / "origin.git"

            def git(*args, cwd=None):
                return subprocess.run(["git", *args], cwd=cwd, check=True, stdout=subprocess.PIPE,
                                      stderr=subprocess.PIPE, timeout=review.COMMAND_TIMEOUT).stdout.decode().strip()

            git("init", "--bare", str(origin))
            git("init", str(repo))
            git("config", "user.name", "Offline Test", cwd=repo)
            git("config", "user.email", "offline@example.invalid", cwd=repo)
            (repo / "file.txt").write_text("base\n")
            git("add", "file.txt", cwd=repo)
            git("commit", "-m", "base", cwd=repo)
            base_sha = git("rev-parse", "HEAD", cwd=repo)
            git("remote", "add", "origin", str(origin), cwd=repo)
            git("push", "origin", "HEAD:refs/heads/main", cwd=repo)
            (repo / "file.txt").write_text("changed\n" * 100)
            git("commit", "-am", "PR change", cwd=repo)
            pr_sha = git("rev-parse", "HEAD", cwd=repo)
            git("push", "origin", f"{pr_sha}:refs/pull/17/head", cwd=repo)
            git("reset", "--hard", base_sha, cwd=repo)

            def assert_refs_removed():
                refs = git("for-each-ref", "--format=%(refname)", "refs/sky/pr-review", cwd=repo)
                self.assertEqual(refs, "")

            wrong_output = base / "wrong.diff"
            with self.assertRaisesRegex(ValueError, "does not match"):
                review.prepare(17, "0" * 40, wrong_output, root=repo)
            self.assertFalse(wrong_output.exists())
            assert_refs_removed()

            git("config", "color.diff", "always", cwd=repo)
            output = base / "review.diff"
            size = review.prepare(17, pr_sha, output, root=repo)
            self.assertGreater(size, 0)
            self.assertIn(b"changed", output.read_bytes())
            self.assertNotIn(b"\x1b[", output.read_bytes())
            git("apply", "--check", str(output), cwd=repo)
            self.assertEqual(output.stat().st_mode & 0o777, 0o600)
            assert_refs_removed()

            git("config", "diff.noprefix", "true", cwd=repo)
            without_prefix = base / "noprefix.diff"
            review.prepare(17, pr_sha, without_prefix, root=repo)
            self.assertIn(b"diff --git a/file.txt b/file.txt", without_prefix.read_bytes())
            self.assertEqual(without_prefix.read_bytes(), output.read_bytes())
            git("apply", "--check", str(without_prefix), cwd=repo)
            assert_refs_removed()

            overflow = base / "overflow.diff"
            with self.assertRaisesRegex(ValueError, "exceeds"):
                review.prepare(17, pr_sha, overflow, max_bytes=1, root=repo)
            self.assertFalse(overflow.exists())
            assert_refs_removed()

    @unittest.skipUnless(shutil.which("git"), "git unavailable")
    def test_gitlink_only_diff_ignores_local_display_preferences(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp)

            def git(*args):
                return subprocess.check_output(
                    ["git", "-c", "user.name=Test", "-c", "user.email=test@example.invalid",
                     "-c", "commit.gpgsign=false", *args], cwd=repo, timeout=review.COMMAND_TIMEOUT,
                ).decode().strip()

            git("init", "-q")
            git("commit", "-qm", "base", "--allow-empty")
            refs = []
            for name in ("before", "after"):
                sha = git("rev-parse", "HEAD")
                git("update-index", "--add", "--cacheinfo", f"160000,{sha},module")
                git("commit", "-qm", name)
                refs.append(git("rev-parse", "HEAD"))
            git("config", "diff.ignoreSubmodules", "none")
            expected = review.diff_bytes(repo, *refs, review.DEFAULT_MAX_BYTES)
            self.assertIn(b"Subproject commit", expected)
            git("config", "diff.ignoreSubmodules", "all")
            git("config", "diff.submodule", "log")
            self.assertEqual(review.diff_bytes(repo, *refs, review.DEFAULT_MAX_BYTES), expected)

    def test_validates_bounds_and_positive_pr(self):
        with tempfile.TemporaryDirectory() as tmp:
            for pr, limit in ((0, 10), (1, review.HARD_MAX_BYTES + 1)):
                with self.assertRaises(ValueError):
                    review.prepare(pr, SHA, Path(tmp) / "out", limit, root=tmp)


if __name__ == "__main__":
    unittest.main()
