"""Hook entry points and tooling must not act on the repository named by git's hook variables."""

from __future__ import annotations

import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

from rskit_tool.paths import ROOT
from rskit_tool.process import child_env, run

# What a hook's child might run: a test fixture creating and configuring its own repository.
FIXTURE = 'cd "$1" && git init -q && git config user.name Fixture && git config user.email fixture@example.invalid'


def git(cwd: Path, *args: str) -> None:
    subprocess.run(["git", *args], cwd=cwd, env=child_env(), check=True, capture_output=True)


class HookEnvironmentTests(unittest.TestCase):
    def setUp(self) -> None:
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.sentinel = Path(directory.name) / "sentinel"
        self.work = Path(directory.name) / "work"
        self.sentinel.mkdir()
        self.work.mkdir()
        git(self.sentinel, "init", "-q")
        self.config = self.sentinel / ".git" / "config"
        self.before = self.config.read_bytes()
        self.hook_env = {
            "GIT_DIR": str(self.sentinel / ".git"),
            "GIT_WORK_TREE": str(self.sentinel),
            "GIT_INDEX_FILE": str(self.sentinel / ".git" / "index"),
        }

    def assert_isolated(self) -> None:
        self.assertEqual(self.config.read_bytes(), self.before, "the sentinel repository changed")
        self.assertTrue((self.work / ".git" / "config").is_file())

    def test_hook_wrapper_clears_repository_variables(self) -> None:
        wrapper = str(ROOT / "scripts" / "without-git-env.sh")
        subprocess.run(
            [wrapper, "sh", "-c", FIXTURE, "sh", str(self.work)],
            cwd=ROOT,
            env={**os.environ, **self.hook_env},
            check=True,
        )
        self.assert_isolated()

    def test_tooling_subprocesses_drop_repository_variables(self) -> None:
        with mock.patch.dict(os.environ, self.hook_env):
            run(["sh", "-c", FIXTURE, "sh", str(self.work)])
        self.assert_isolated()

    @unittest.skipUnless(sys.platform != "win32", "make and sh are required")
    def test_make_recipes_do_not_export_repository_variables(self) -> None:
        completed = subprocess.run(
            ["make", "--no-print-directory", "-f", str(ROOT / "Makefile"), "-f", "-", "print-git-dir"],
            cwd=ROOT,
            env={**os.environ, **self.hook_env},
            input='print-git-dir:\n\t@echo "GIT_DIR=$$GIT_DIR"\n',
            text=True,
            capture_output=True,
            check=True,
        )
        self.assertEqual(completed.stdout.strip(), "GIT_DIR=")


if __name__ == "__main__":
    unittest.main()
