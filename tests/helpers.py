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
# What gh 2.106.1 writes after an HTTP error when the token lacks a scope.
GH_SCOPE_HINT = (
    'gh: This API operation needs the "repo" scope. To request it, run:  '
    "gh auth refresh -h github.com -s repo"
)
SRC = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "src")
SIDECAR_GITIGNORE = ".state/\ntranslations/\n"


def present[T](value: T | None) -> T:
    """The value, which the test expects to be there."""
    assert value is not None
    return value


def sh(
    args: list[str],
    cwd: str,
    *,
    check: bool = True,
    input: bytes | None = None,
    env: dict | None = None,
) -> subprocess.CompletedProcess:
    proc = subprocess.run(
        args, check=False, cwd=cwd, capture_output=True, input=input, env=env
    )
    if check and proc.returncode != 0:
        raise AssertionError(
            f"{args} failed in {cwd}:\n{proc.stdout.decode()}\n{proc.stderr.decode()}"
        )
    return proc


def git(cwd: str, *args: str, check: bool = True) -> str:
    return sh(["git", *args], cwd, check=check).stdout.decode().strip()


def git_version() -> tuple[int, ...]:
    text = subprocess.run(
        ["git", "--version"], check=False, capture_output=True, text=True
    ).stdout
    return tuple(int(x) for x in text.split()[2].split(".")[:2])


def write(path: str | os.PathLike[str], text: str) -> None:
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8") as f:
        f.write(text)


def write_json(path, value):
    path.write_text(json.dumps(value))


def write_jsonl(path, values):
    write(path, "".join(json.dumps(value) + "\n" for value in values))


# Events of a Claude Code stream-json output, as the probes read them.


def claude_tool_use(id_, name, **tool_input):
    return {
        "type": "assistant",
        "message": {
            "content": [
                {"type": "tool_use", "id": id_, "name": name, "input": tool_input}
            ]
        },
    }


def claude_tool_result(id_, is_error=False):
    return {
        "type": "user",
        "message": {
            "content": [
                {"type": "tool_result", "tool_use_id": id_, "is_error": is_error}
            ]
        },
    }


def claude_permission_denied(id_, reason):
    """A refusal's own event; its message is a string, unlike other events'."""
    return {
        "type": "system",
        "subtype": "permission_denied",
        "tool_use_id": id_,
        "decision_reason_type": reason,
        "message": "Permission to use the tool has been denied.",
    }


def claude_result(*denied, is_error=False):
    """The final result event; denied holds (id, tool, input) as it lists them."""
    return {
        "type": "result",
        "is_error": is_error,
        "result": "FAILED",
        "permission_denials": [
            {"tool_name": tool, "tool_use_id": id_, "tool_input": tool_input}
            for id_, tool, tool_input in denied
        ],
    }


def write_codex_trust(home: str, entries: dict[str, str], extra: str = "") -> None:
    """Write the user's Codex config with these saved trust levels."""
    lines = [extra] if extra else []
    for key, level in entries.items():
        lines.append(
            f'[projects.{json.dumps(key, ensure_ascii=False)}]\ntrust_level = "{level}"\n'
        )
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
    write_executable(
        path,
        f'#!/bin/sh\nPYTHONPATH={shlex.quote(SRC)} exec {shlex.quote(sys.executable)} -m oss_sidecar.entry "$@"\n',
    )


_FAKE_GH = """\
import json, os, sys, time
args = sys.argv[1:]
stdin = sys.stdin.read() if args[:2] == ["auth", "git-credential"] else ""
keys = ("GH_HOST", "GH_TOKEN", "GITHUB_TOKEN", "GH_ENTERPRISE_TOKEN", "GITHUB_ENTERPRISE_TOKEN", "GH_PROMPT_DISABLED", "GH_DEBUG", "DEBUG")
with open({log!r}, "a") as f:
    f.write(json.dumps({{"args": args, "env": {{k: k in os.environ for k in keys}}, "stdin": stdin}}) + "\\n")
with open({spec!r}) as f:
    spec = json.load(f)
answer = spec.get(json.dumps(args), {{"rc": 1, "err": "gh: Not Found (HTTP 404)"}})
if (delay := answer.get("sleep", 0)) > 0:
    time.sleep(delay)
out = answer.get("out", "")
sys.stdout.write(out if isinstance(out, str) else json.dumps(out))
if answer.get("err"):
    sys.stderr.write(answer["err"] + "\\n")
sys.exit(answer.get("rc", 0))
"""


class FakeGh:
    """A `gh` that answers each argument list from a table and logs every call."""

    def __init__(
        self, directory: str, initial: dict[tuple[str, ...], object] | None = None
    ) -> None:
        self.path = os.path.join(directory, "gh")
        self.spec = os.path.join(directory, "gh-spec.json")
        self.log = os.path.join(directory, "gh-log.jsonl")
        self.answers = {
            json.dumps(args): {"out": out} for args, out in (initial or {}).items()
        }
        self._save()
        script = _FAKE_GH.format(log=self.log, spec=self.spec)
        command = shlex.join([sys.executable, "-I", "-c", script])
        write_executable(self.path, f'#!/bin/sh\nexec {command} "$@"\n')

    def answer(
        self,
        args: tuple[str, ...],
        out="",
        *,
        rc: int = 0,
        err: str = "",
        sleep: float = 0,
    ) -> None:
        self.answers[json.dumps(args)] = {
            "out": out,
            "rc": rc,
            "err": err,
            "sleep": sleep,
        }
        self._save()

    def _save(self) -> None:
        write(self.spec, json.dumps(self.answers))

    def calls(self) -> list[dict]:
        if not os.path.exists(self.log):
            return []
        with open(self.log, encoding="utf-8") as f:
            return [json.loads(line) for line in f]

    def called(self, args: tuple[str, ...]) -> list[dict]:
        return [call for call in self.calls() if tuple(call["args"]) == args]


def repo_json(full_name: str, visibility: str = "private") -> dict:
    return {"full_name": full_name, "visibility": visibility}


def found(report, state: str) -> list[str]:
    """The messages of a report's findings in one state."""
    return [message for s, message in report.lines if s == state]


def run_cli(cwd: str, *argv: str) -> tuple[int, str, str]:
    from oss_sidecar import cli

    out, err = io.StringIO(), io.StringIO()
    with (
        mock.patch("os.getcwd", return_value=cwd),
        contextlib.redirect_stdout(out),
        contextlib.redirect_stderr(err),
    ):
        code = cli.main(list(argv))
    return code, out.getvalue(), err.getvalue()


def call_hook(
    agent: str, event: str, payload, cwd: str, env: dict | None = None
) -> dict:
    from oss_sidecar import deadline, hook

    stdin = io.BytesIO(
        payload if isinstance(payload, bytes) else json.dumps(payload).encode()
    )
    # The budget counts from the package's import; give each call a fresh start.
    # A loaded machine running tests in parallel can take more than the real
    # budget; the tests of the deadline set their own.
    with (
        mock.patch.object(deadline, "STARTED", time.monotonic()),
        mock.patch.object(hook, "budget", lambda event: 60.0),
    ):
        return hook.run(agent, event, stdin=stdin, env=env or {}, cwd=cwd)


def hook_payload(agent: str, default_cwd: str, sid: str, **fields) -> dict:
    if agent == "antigravity":
        return {
            "conversationId": sid,
            "cwd": default_cwd,
            "workspacePaths": [default_cwd],
            **fields,
        }
    return {"session_id": sid, "cwd": default_cwd, **fields}


def hook_context(out: dict) -> list[str]:
    return out["hookSpecificOutput"]["additionalContext"].splitlines()


def handoff_note(
    branch: str, head: str, body: str = "## Next\n\n- **Do it.**\n"
) -> str:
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
        write(
            self.global_config,
            "[init]\n\tdefaultBranch = main\n[user]\n\tname = Test\n\temail = test@example.invalid\n",
        )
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
        # gh's token variables too, so that no real token reaches a fake gh's log.
        for key in (
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_INDEX_FILE",
            "CLAUDE_PROJECT_DIR",
            "CODEX_HOME",
            "GH_HOST",
            "GH_TOKEN",
            "GITHUB_TOKEN",
            "GH_ENTERPRISE_TOKEN",
            "GITHUB_ENTERPRISE_TOKEN",
        ):
            os.environ.pop(key, None)
        # No ghq unless a test provides one.
        real_which = shutil.which
        which = mock.patch(
            "oss_sidecar.locate.shutil.which",
            side_effect=lambda name, *a, **k: (
                None if name == "ghq" else real_which(name, *a, **k)
            ),
        )
        self.enterContext(which)
        self.work = os.path.join(self.tmp, "work")
        os.makedirs(self.work)
        # No real gh: a test that needs one writes its own over this stub.
        self.gh_bin = os.path.join(self.tmp, "gh-bin")
        write_executable(
            os.path.join(self.gh_bin, "gh"),
            "#!/bin/sh\necho 'gh: not in tests' >&2\nexit 4\n",
        )
        os.environ["PATH"] = f"{self.gh_bin}{os.pathsep}{os.environ['PATH']}"

    def register_guard(self, exe: str, config: str | None = None) -> None:
        """Add what `sidecar setup git` prints for exe to a Git config file, the global one by default."""
        from oss_sidecar import cli

        with open(config or self.global_config, "a", encoding="utf-8") as f:
            f.write(cli.setup_git(exe) + "\n")

    def need_config_hooks(self) -> None:
        """Skip the test on a Git that runs no config-based hook.

        The CI job pinned to the first Git that runs them sets
        REQUIRE_CONFIG_HOOKS, so that a Git other than the pinned one fails
        these tests there instead.
        """
        from oss_sidecar.modules import guard

        version = git_version()
        if version >= guard.CONFIG_HOOKS:
            return
        needed = ".".join(map(str, guard.CONFIG_HOOKS))
        message = f"config-based hooks need Git {needed}"
        if os.environ.get("REQUIRE_CONFIG_HOOKS"):
            self.fail(f"{message}, not {'.'.join(map(str, version))}")
        self.skipTest(message)

    def register_config_guard(self) -> str:
        self.need_config_hooks()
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

    def hand_built(
        self, files: dict[str, str] | None = None, *, name: str = "foo-local"
    ) -> str:
        return self.init_repo(
            os.path.join(self.work, name),
            files or {"config.md": "# mine\n"},
            "hand-built",
        )

    def install_hook(self, checkout: str, event: str, script: str) -> None:
        hooks = os.path.join(self.tmp, "hooks")
        write_executable(os.path.join(hooks, event), script)
        git(checkout, "config", "--global", "core.hooksPath", hooks)

    def make_checkout(
        self,
        name: str = "foo",
        remote: str | None = ORIGIN,
        gitignore: str | None = None,
    ) -> str:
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

    def make_worktree(
        self, checkout: str, name: str, branch: str, *options: str
    ) -> str:
        path = os.path.join(self.work, name)
        git(checkout, "worktree", "add", "-q", *options, "-b", branch, path)
        return path

    def assert_connection_items(self, worktree: str, store: str) -> None:
        gemini = os.path.join(worktree, "GEMINI.md")
        self.assertEqual(os.readlink(gemini), os.path.join(store, "config.md"))
        config = read(os.path.join(worktree, ".codex", "config.toml"))
        self.assertEqual(
            config, f'[sandbox_workspace_write]\nwritable_roots = ["{store}"]\n'
        )
        self.assertEqual(git(worktree, "status", "--porcelain"), "")

    def make_sidecar(
        self,
        name: str = "foo-local",
        manifest: str = MANIFEST,
        parent: str | None = None,
    ) -> str:
        return self.init_repo(
            os.path.join(parent or self.work, name),
            {
                ".sidecar/manifest.toml": manifest,
                ".gitignore": SIDECAR_GITIGNORE,
                "config.md": "# instructions\n",
            },
            "init",
        )

    def make_linked(self, manifest: str = MANIFEST) -> tuple[str, str]:
        """A checkout and its linked sidecar."""
        from oss_sidecar import link

        checkout = self.make_checkout()
        store = self.make_sidecar(manifest=manifest)
        link.run(None, store, interactive=False)
        return checkout, store
