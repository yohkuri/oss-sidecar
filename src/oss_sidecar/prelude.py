"""The POSIX sh preludes inside registered hook commands.

An unlinked repository never starts Python: the prelude asks Git for the
link and exits 0 when there is none. See "Hooks: one global dispatcher" and
"guard" in docs/design.md.
"""

from __future__ import annotations

import os
import re
import shlex

from .git_env import REPO_ENV
from .link import STORE_KEY
from .ownership import record_path

_LOOKUP = f"config --local --get {STORE_KEY} >/dev/null 2>&1"
# The agent's environment must not choose the repository the lookup reads.
# `env -u`, not `unset`: Codex runs the command through $SHELL, which may be
# fish, and fish has no `unset`.
_GIT = "env " + " ".join(f"-u {name}" for name in REPO_ENV) + " git"


def executable_file(path: str) -> bool:
    """Whether path is a file that may be run: what a registered command needs."""
    return os.path.isfile(path) and os.access(path, os.X_OK)


def expand_home(word: str) -> str:
    """A path as the shell expands the home directory at its start."""
    for home in ("$HOME/", "${HOME}/", "~/"):
        if word.startswith(home):
            return os.path.join(os.path.expanduser("~"), word[len(home) :])
    return word


def word(exe: str) -> str:
    """exe as one shell word. A path under the home directory is written from
    $HOME, so the same snippet works for any user name."""
    home = os.path.expanduser("~").rstrip("/")
    if home and exe.startswith(home + "/"):
        return '"$HOME"/' + shlex.quote(exe[len(home) + 1 :])
    return shlex.quote(exe)


def agent(agent: str, event: str, exe: str = "sidecar") -> str:
    """The command to register for one agent event.

    Claude Code's working directory follows the model's `cd`, so its prelude
    also looks in CLAUDE_PROJECT_DIR. Antigravity runs hooks in the directory
    of hooks.json and names the workspace only in the payload, so its prelude
    always starts the tool.

    A missing executable exits 0 here, since a nonzero exit is not neutral to
    the agents. The tool itself is started with `exec`, so the agent's
    timeout reaches it and not only the shell.
    """
    path = word(exe)
    run = f"[ -x {path} ] || exit 0; exec {path} hook {agent} {shlex.quote(event)}"
    if agent == "claude":
        return (
            f"{_GIT} {_LOOKUP} || {{ [ -n \"${{CLAUDE_PROJECT_DIR:-}}\" ] && "
            f"{_GIT} -C \"$CLAUDE_PROJECT_DIR\" {_LOOKUP}; }} || exit 0; {run}"
        )
    if agent == "codex":
        return f"{_GIT} {_LOOKUP} || exit 0; {run}"
    if agent == "antigravity":
        return run
    raise ValueError(f"unknown agent {agent!r}")


def git_guard(hook: str, exe: str = "sidecar") -> str:
    """The command for a config-based Git hook (`hook.<name>.command`).

    It runs the guard in a clone with a link or with any ownership record, so
    a partial `unlink` leaves the guard on, and otherwise exits 0. Git runs a
    command with arguments as `sh -c '<command> "$@"'`, so the body is a
    function and the appended arguments become the function's. Git does not
    tell a config-based hook its event, so each event gets its own command.
    """
    run = _guard_run(word(exe), hook)
    record = shlex.quote(record_path(""))
    return (
        "oss_sidecar_guard() { "
        "d=$(git rev-parse --git-common-dir 2>/dev/null) || exit 0; "
        f"if git {_LOOKUP}; then {run}; fi; "
        f'for f in "$d"/{record} "$d"/worktrees/*/{record}; do '
        f'[ -e "$f" ] && {run}; '
        "done; exit 0; }; oss_sidecar_guard"
    )


def git_guard_script(hook: str, exe: str) -> str:
    """The body of a file-based hook, which passes its own arguments."""
    return f'{git_guard(hook, exe)} "$@"'


def chained_pre_push(exe: str) -> str:
    """Run a renamed pre-push hook first, with the same stdin as the guard."""
    copy = '''in=$(mktemp) || exit
cat >"$in" && "$(dirname "$0")"/pre-push.orig "$@" <"$in" || {
    s=$?
    rm -f "$in"
    exit "$s"
}
exec <"$in"
rm -f "$in"
'''
    return copy + git_guard_script("pre-push", exe)


def _guard_tail(hook: str) -> str:
    """What follows the executable where `git_guard` starts the guard."""
    return f'guard {shlex.quote(hook)} "$@"'


def _guard_run(exe_word: str, hook: str) -> str:
    return f"exec {exe_word} {_guard_tail(hook)}"


def git_guard_exe(command: str, hook: str) -> str | None:
    """The executable a Git hook command starts as the guard for hook, or None."""
    m = re.search("exec (.+?) " + re.escape(_guard_tail(hook)), command, re.DOTALL)
    if m is None:
        return None
    try:
        words = shlex.split(m.group(1))
    except ValueError:
        return None
    return expand_home(words[0]) if len(words) == 1 else None
