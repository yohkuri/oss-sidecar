"""GitHub repository identities and the shared gh process boundary."""

from __future__ import annotations

import json
import os
import re
import subprocess
from collections.abc import Mapping
from dataclasses import dataclass
from itertools import islice
from typing import TypeGuard

from . import deadline, git

HOST = "github.com"
HOST_PATTERN = r"[A-Za-z0-9](?:[A-Za-z0-9.-]*[A-Za-z0-9])?"
TOKEN_VARIABLES = (
    "GH_HOST",
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "GH_ENTERPRISE_TOKEN",
    "GITHUB_ENTERPRISE_TOKEN",
)
# Either one can put gh's request log on its error output before the error
# line; DEBUG counts only while GH_DEBUG is unset (gh 2.106.1,
# utils.IsDebugEnabled).
DEBUG_VARIABLES = ("GH_DEBUG", "DEBUG")
_CREDENTIALS = re.compile(r"(?i)\b([a-z][a-z0-9+.-]*://)[^/@\s]*@")


@dataclass(frozen=True)
class Repository:
    host: str
    owner: str
    name: str

    @property
    def full_name(self) -> str:
        return f"{self.owner}/{self.name}"

    def key(self) -> tuple[str, str]:
        return self.host.lower(), self.full_name.lower()

    def matches(self, full_name: object) -> TypeGuard[str]:
        return (
            isinstance(full_name, str) and full_name.lower() == self.full_name.lower()
        )

    def api_args(self) -> list[str]:
        return ["api", "--hostname", self.host, f"repos/{self.full_name}"]

    def __str__(self) -> str:
        return f"{self.host}/{self.full_name}"


def redact(text: str) -> str:
    """Remove the user information of URLs in text."""
    return _CREDENTIALS.sub(r"\1", text)


def environment(host: str, base: Mapping[str, str] | None = None) -> dict[str, str]:
    """gh's environment: no prompt or debug log, and only the host's stored token
    when calling a host other than github.com."""
    env = dict(git.child_env() or os.environ) if base is None else dict(base)
    env.update(
        GH_PROMPT_DISABLED="1",
        GH_NO_UPDATE_NOTIFIER="1",
        GH_SPINNER_DISABLED="1",
        NO_COLOR="1",
    )
    for name in DEBUG_VARIABLES:
        env.pop(name, None)
    if host != HOST:
        for name in TOKEN_VARIABLES:
            env.pop(name, None)
    return env


def run(
    executable: str,
    args: list[str],
    *,
    timeout: float,
    env: dict[str, str],
    discard_stdout: bool = False,
) -> subprocess.CompletedProcess:
    return deadline.run(
        [executable, *args], timeout=timeout, env=env, discard_stdout=discard_stdout
    )


def json_object(data: bytes) -> dict | None:
    try:
        value = json.loads(data)
    except ValueError, RecursionError:
        # RecursionError: nesting deeper than the parser allows
        return None
    return value if isinstance(value, dict) else None


def error(proc: subprocess.CompletedProcess, *, tail: int = 0) -> str:
    """The first nonblank stderr line, or the last few when tail is set."""
    lines = proc.stderr.decode(errors="replace").splitlines()
    candidates = reversed(lines) if tail else iter(lines)
    nonblank = (text for line in candidates if (text := line.strip()))
    message = (
        "; ".join(reversed(list(islice(nonblank, tail))))
        if tail
        else next(nonblank, "")
    )
    return redact(message or f"exit {proc.returncode}")


def hints(proc: subprocess.CompletedProcess) -> str:
    """gh's last two later lines that start with "gh: ", or an empty string.

    After an HTTP error, gh 2.106.1 ends with such a line naming a scope the
    token lacks and the gh auth refresh command that requests it
    (api.ScopesSuggestion), so the last ones are kept.
    """
    lines = proc.stderr.decode(errors="replace").splitlines()
    nonblank = [text for line in lines if (text := line.strip())]
    later = [" ".join(text.split()) for text in nonblank[1:] if text.startswith("gh: ")]
    return redact("; ".join(later[-2:]))


def failure(proc: subprocess.CompletedProcess) -> str:
    """The first nonblank stderr line, followed by gh's hints."""
    message = error(proc)
    return f"{message}; {hint}" if (hint := hints(proc)) else message
