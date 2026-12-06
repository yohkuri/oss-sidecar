import os
import unittest

from helpers import RepoTestCase, git, git_version, read, sh, write, write_executable

from oss_sidecar import ownership, prelude


class PreludeTest(RepoTestCase):
    """The preludes start the tool only in a linked repository."""

    def setUp(self):
        super().setUp()
        self.log = os.path.join(self.tmp, "calls.log")
        self.exe = os.path.join(self.tmp, "bin", "fake sidecar")
        write_executable(
            self.exe,
            f'#!/bin/sh\nprintf "%s|" "$@" >> "{self.log}"\ncat >> "{self.log}"\necho >> "{self.log}"\n',
        )
        self.repo = self.make_checkout()

    def calls(self):
        return read(self.log).splitlines() if os.path.exists(self.log) else []

    def run_hook(self, command, cwd, env=None, flags="-c"):
        full = {**os.environ, **(env or {})}
        return sh(["/bin/sh", flags, command], cwd, input=b'{"x":1}', env=full)

    def link(self, repo):
        git(repo, "config", "--local", "oss-sidecar.store", "/somewhere")

    def test_codex_unlinked_starts_nothing(self):
        proc = self.run_hook(
            prelude.agent("codex", "SessionStart", self.exe), self.repo
        )
        self.assertEqual((proc.returncode, proc.stdout), (0, b""))
        self.assertEqual(self.calls(), [])

    def test_codex_linked_passes_args_and_stdin(self):
        self.link(self.repo)
        self.run_hook(prelude.agent("codex", "PostToolUse", self.exe), self.repo)
        self.assertEqual(self.calls(), ['hook|codex|PostToolUse|{"x":1}'])

    def test_global_config_is_not_a_link(self):
        git(self.repo, "config", "--global", "oss-sidecar.store", "/somewhere")
        self.run_hook(
            prelude.agent("codex", "Stop", self.exe),
            self.repo,
            {"GIT_CONFIG_PARAMETERS": "'oss-sidecar.store=/x'"},
        )
        self.assertEqual(self.calls(), [])

    def test_outside_any_repository(self):
        proc = self.run_hook(prelude.agent("codex", "Stop", self.exe), self.home)
        self.assertEqual(proc.returncode, 0)
        self.assertEqual(self.calls(), [])

    def test_claude_looks_in_the_project_dir_too(self):
        self.link(self.repo)
        command = prelude.agent("claude", "Stop", self.exe)
        self.run_hook(command, self.home, {"CLAUDE_PROJECT_DIR": ""})
        self.assertEqual(self.calls(), [])
        self.run_hook(command, self.home, {"CLAUDE_PROJECT_DIR": self.repo})
        self.assertEqual(self.calls(), ['hook|claude|Stop|{"x":1}'])

    def test_claude_under_nounset(self):
        command = prelude.agent("claude", "Stop", self.exe)
        env = {k: v for k, v in os.environ.items() if k != "CLAUDE_PROJECT_DIR"}
        proc = sh(["/bin/sh", "-uc", command], self.repo, input=b"{}", env=env)
        self.assertEqual(proc.returncode, 0)
        self.assertEqual(
            self.run_hook(
                command, self.repo, {"CLAUDE_PROJECT_DIR": ""}, flags="-uc"
            ).returncode,
            0,
        )
        self.assertEqual(self.calls(), [])

    def test_antigravity_always_starts_the_tool(self):
        self.run_hook(
            prelude.agent("antigravity", "PreInvocation", self.exe), self.home
        )
        self.assertEqual(self.calls(), ['hook|antigravity|PreInvocation|{"x":1}'])

    def commit_with_guard(self, repo, message="change"):
        if git_version() < (2, 54):
            self.skipTest("config-based hooks need Git 2.54")
        args = []
        for event in ("pre-commit", "commit-msg"):
            args += [
                "-c",
                f"hook.g-{event}.event={event}",
                "-c",
                f"hook.g-{event}.command={prelude.git_guard(event, self.exe)}",
            ]
        write(os.path.join(repo, "file.txt"), message)
        git(repo, "add", "file.txt")
        return sh(["git", *args, "commit", "-q", "-m", message], repo, check=False)

    def test_guard_unlinked_passes_without_the_tool(self):
        proc = self.commit_with_guard(self.repo)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(self.calls(), [])

    def test_guard_runs_with_a_link_and_gets_the_hook_arguments(self):
        self.link(self.repo)
        proc = self.commit_with_guard(self.repo)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        calls = self.calls()
        self.assertEqual(calls[0], "guard|pre-commit|")
        self.assertTrue(
            calls[1].startswith("guard|commit-msg|")
            and calls[1].endswith("COMMIT_EDITMSG|"),
            calls,
        )

    def test_guard_runs_with_only_a_worktree_record(self):
        wt = os.path.join(self.work, "wt")
        git(self.repo, "worktree", "add", "-q", "-b", "topic", wt)
        gd = git(wt, "rev-parse", "--absolute-git-dir")
        write(
            ownership.record_path(gd),
            '{"version": 1, "items": [{"path": "GEMINI.md"}]}',
        )
        proc = self.commit_with_guard(self.repo)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        calls = self.calls()
        self.assertEqual(len(calls), 2, calls)
        self.assertEqual(calls[0], "guard|pre-commit|")
        self.assertTrue(calls[1].startswith("guard|commit-msg|"), calls)


if __name__ == "__main__":
    unittest.main()
