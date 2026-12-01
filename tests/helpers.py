"""Throwaway repositories for the tests.

Each test gets its own temporary directory with a fake home, and Git reads
neither the user's global nor the system config.
"""

from __future__ import annotations

import contextlib
import io
import json
import os
import shlex
import shutil
import stat
import subprocess
import sys
import tempfile
import time
import unittest
from unittest import mock

MANIFEST = 'version = 1\npublic = "github.com/example/foo"\n'
HANDOFF_MANIFEST = MANIFEST + '\n[handoff]\nsections = ["Next", "Rejected", "Done"]\n'
TRANSLATION_SETTINGS = {"lang": "ja", "suffix": "-ja"}
TRANSLATIONS_SECTION = "\n[translations]\n" + "".join(
    f"{key} = {json.dumps(value)}\n" for key, value in TRANSLATION_SETTINGS.items()
)
ORIGIN = "https://github.com/example/foo.git"
SRC = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "src")
SIDECAR_GITIGNORE = ".state/\ntranslations/\n"


def sh(args: list[str], cwd: str, *, check: bool = True, input: bytes | None = None, env: dict | None = None) -> subprocess.CompletedProcess:
    proc = subprocess.run(args, cwd=cwd, capture_output=True, input=input, env=env)
    if check and proc.returncode != 0:
        raise AssertionError(f"{args} failed in {cwd}:\n{proc.stdout.decode()}\n{proc.stderr.decode()}")
    return proc


def git(cwd: str, *args: str, check: bool = True) -> str:
    return sh(["git", *args], cwd, check=check).stdout.decode().strip()


def git_version() -> tuple[int, ...]:
    text = subprocess.run(["git", "--version"], capture_output=True, text=True).stdout
    return tuple(int(x) for x in text.split()[2].split(".")[:2])


def write(path: str, text: str) -> None:
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8") as f:
        f.write(text)


def write_codex_trust(home: str, entries: dict[str, str], extra: str = "") -> None:
    """Write the user's Codex config with these saved trust levels."""
    lines = [extra] if extra else []
    for key, level in entries.items():
        lines.append(f'[projects.{json.dumps(key, ensure_ascii=False)}]\ntrust_level = "{level}"\n')
    write(os.path.join(home, ".codex", "config.toml"), "\n".join(lines))


def stage_codex_rule(worktree: str) -> str:
    name = ".codex/rules/a.rules"
    path = os.path.join(worktree, name)
    write(path, "")
    git(worktree, "add", "-f", name)
    return path


def write_executable(path: str, text: str) -> None:
    write(path, text)
    os.chmod(path, os.stat(path).st_mode | stat.S_IXUSR)


def write_launcher(path: str) -> None:
    """An executable that runs this checkout's `sidecar` with its arguments."""
    write_executable(path, f'#!/bin/sh\nPYTHONPATH={shlex.quote(SRC)} exec {shlex.quote(sys.executable)} -m oss_sidecar.entry "$@"\n')


def found(report, state: str) -> list[str]:
    """The messages of a report's findings in one state."""
    return [message for s, message in report.lines if s == state]


def run_cli(cwd: str, *argv: str) -> tuple[int, str, str]:
    from oss_sidecar import cli

    out, err = io.StringIO(), io.StringIO()
    with mock.patch("os.getcwd", return_value=cwd), contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
        code = cli.main(list(argv))
    return code, out.getvalue(), err.getvalue()


def call_hook(agent: str, event: str, payload, cwd: str, env: dict | None = None) -> dict:
    from oss_sidecar import deadline, hook

    stdin = io.BytesIO(payload if isinstance(payload, bytes) else json.dumps(payload).encode())
    # The budget counts from the package's import; give each call a fresh start.
    # A loaded machine running tests in parallel can take more than the real
    # budget; the tests of the deadline set their own.
    with mock.patch.object(deadline, "STARTED", time.monotonic()), mock.patch.object(hook, "budget", lambda event: 60.0):
        return hook.run(agent, event, stdin=stdin, env=env or {}, cwd=cwd)


def hook_payload(agent: str, default_cwd: str, sid: str, **fields) -> dict:
    if agent == "antigravity":
        return {"conversationId": sid, "cwd": default_cwd, "workspacePaths": [default_cwd], **fields}
    return {"session_id": sid, "cwd": default_cwd, **fields}


def hook_context(out: dict) -> list[str]:
    return out["hookSpecificOutput"]["additionalContext"].splitlines()


def handoff_note(branch: str, head: str, body: str = "## Next\n\n- **Do it.**\n") -> str:
    return f"branch: {branch}\nhead: {head}\n\n{body}"


def read(path: str) -> str:
    with open(path, encoding="utf-8") as f:
        return f.read()


class RepoTestCase(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = os.path.realpath(tempfile.mkdtemp(prefix="oss-sidecar-test-"))
        self.addCleanup(shutil.rmtree, self.tmp, ignore_errors=True)
        self.home = os.path.join(self.tmp, "home")
        os.makedirs(self.home)
        self.global_config = os.path.join(self.tmp, "gitconfig")
        write(self.global_config, "[init]\n\tdefaultBranch = main\n[user]\n\tname = Test\n\temail = test@example.invalid\n")
        env = {
            "HOME": self.home,
            "XDG_CONFIG_HOME": os.path.join(self.home, ".config"),
            "GIT_CONFIG_GLOBAL": self.global_config,
            "GIT_CONFIG_NOSYSTEM": "1",
            # Keep Git from finding a repository that encloses the temporary directory.
            "GIT_CEILING_DIRECTORIES": os.path.dirname(self.tmp),
            "GIT_AUTHOR_DATE": "2026-01-01T00:00:00Z",
            "GIT_COMMITTER_DATE": "2026-01-01T00:00:00Z",
        }
        self.enterContext(mock.patch.dict(os.environ, env))
        for key in ("GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "CLAUDE_PROJECT_DIR", "CODEX_HOME"):
            os.environ.pop(key, None)
        # No ghq unless a test provides one.
        real_which = shutil.which
        which = mock.patch("oss_sidecar.locate.shutil.which", side_effect=lambda name, *a, **k: None if name == "ghq" else real_which(name, *a, **k))
        self.enterContext(which)
        self.work = os.path.join(self.tmp, "work")
        os.makedirs(self.work)

    def register_guard(self, exe: str, config: str | None = None) -> None:
        """Add what `sidecar setup git` prints for exe to a Git config file, the global one by default."""
        from oss_sidecar import cli

        with open(config or self.global_config, "a", encoding="utf-8") as f:
            f.write(cli.setup_git(exe) + "\n")

    def register_config_guard(self) -> str:
        from oss_sidecar.modules import guard

        if git_version() < guard.CONFIG_HOOKS:
            self.skipTest("config-based hooks need Git 2.54")
        exe = os.path.join(self.tmp, "bin", "sidecar")
        write_launcher(exe)
        self.register_guard(exe)
        return exe

    def init_repo(self, path: str, files: dict[str, str], message: str) -> str:
        os.makedirs(path)
        git(path, "init", "-q")
        for name, text in files.items():
            write(os.path.join(path, name), text)
        git(path, "add", "-A")
        git(path, "commit", "-q", "-m", message)
        return path

    def make_checkout(self, name: str = "foo", remote: str | None = ORIGIN, gitignore: str | None = None) -> str:
        path = os.path.join(self.work, name)
        os.makedirs(path)
        git(path, "init", "-q")
        if remote:
            git(path, "remote", "add", "origin", remote)
        write(os.path.join(path, "README.md"), "# foo\n")
        if gitignore is not None:
            write(os.path.join(path, ".gitignore"), gitignore)
        git(path, "add", "-A")
        git(path, "commit", "-q", "-m", "init")
        return path

    def make_worktree(self, checkout: str, name: str, branch: str, *options: str) -> str:
        path = os.path.join(self.work, name)
        git(checkout, "worktree", "add", "-q", *options, "-b", branch, path)
        return path

    def assert_connection_items(self, worktree: str, store: str) -> None:
        gemini = os.path.join(worktree, "GEMINI.md")
        self.assertEqual(os.readlink(gemini), os.path.join(store, "config.md"))
        config = read(os.path.join(worktree, ".codex", "config.toml"))
        self.assertEqual(config, f'[sandbox_workspace_write]\nwritable_roots = ["{store}"]\n')
        self.assertEqual(git(worktree, "status", "--porcelain"), "")

    def make_sidecar(self, name: str = "foo-local", manifest: str = MANIFEST, parent: str | None = None) -> str:
        return self.init_repo(os.path.join(parent or self.work, name), {
            ".sidecar/manifest.toml": manifest,
            ".gitignore": SIDECAR_GITIGNORE,
            "config.md": "# instructions\n",
        }, "init")


    def make_linked(self, manifest: str = MANIFEST) -> tuple[str, str]:
        """A checkout and its linked sidecar."""
        from oss_sidecar import link

        checkout = self.make_checkout()
        store = self.make_sidecar(manifest=manifest)
        link.run(None, store, interactive=False)
        return checkout, store
