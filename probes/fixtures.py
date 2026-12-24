"""What the tests of the probes share."""

from __future__ import annotations

import json
import os
import shutil
import stat
import subprocess
import tempfile
import unittest
from unittest import mock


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


def write(path: str | os.PathLike[str], text: str) -> None:
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8") as f:
        f.write(text)


def write_json(path, value):
    path.write_text(json.dumps(value))


def write_jsonl(path, values):
    write(path, "".join(json.dumps(value) + "\n" for value in values))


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


def write_executable(path: str, text: str) -> None:
    write(path, text)
    os.chmod(path, os.stat(path).st_mode | stat.S_IXUSR)


class IsolatedTestCase(unittest.TestCase):
    """A throwaway directory and home, with no Git or Codex settings of yours."""

    def setUp(self) -> None:
        self.tmp = os.path.realpath(tempfile.mkdtemp(prefix="oss-sidecar-test-"))
        self.addCleanup(shutil.rmtree, self.tmp, ignore_errors=True)
        self.home = os.path.join(self.tmp, "home")
        self.work = os.path.join(self.tmp, "work")
        config = os.path.join(self.tmp, "gitconfig")
        os.makedirs(self.home)
        os.makedirs(self.work)
        write(config, "[init]\n\tdefaultBranch = main\n")
        env = {
            "HOME": self.home,
            "XDG_CONFIG_HOME": os.path.join(self.home, ".config"),
            "GIT_CONFIG_GLOBAL": config,
            "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_CEILING_DIRECTORIES": os.path.dirname(self.tmp),
        }
        self.enterContext(mock.patch.dict(os.environ, env))
        for key in ("GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "CODEX_HOME"):
            os.environ.pop(key, None)
