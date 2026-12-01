"""`sidecar hook <agent> <event>`: the entrypoint of the global agent hooks.

The call always exits 0 and writes stdout once, with one JSON object. On an
error or at the deadline it writes `{}`, or at SessionStart the context
prepared so far, and, where a link exists, one notice for you that names
`sidecar doctor`. Nothing about a failure reaches the model. See "Hooks: one
global dispatcher" and "Injected context" in docs/design.md.
"""

from __future__ import annotations

import contextlib
import datetime
import json
import os
import stat
import sys
from typing import BinaryIO, Mapping

# Only light modules here: Antigravity starts this for every model call in
# every repository. Each event's work imports what it needs.
from . import deadline
from .agents import AGENTS, budget
from .state_paths import STATE, open_dir

LOG_NAME = "hook-errors.log"
ERROR_LOG = os.path.join(STATE, LOG_NAME)
PREFIX = "oss-sidecar: "
NOT_UTF8 = f"{PREFIX}a sidecar path is not valid UTF-8, so this session was not pointed at the sidecar; run `sidecar doctor`."
# What `git rev-parse --local-env-vars` lists: variables that choose the
# repository or its config. Inherited from the agent's environment, they
# would make Git read some other repository than the workspace.
REPO_ENV = (
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_CONFIG",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_OBJECT_DIRECTORY",
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_IMPLICIT_WORK_TREE",
    "GIT_GRAFT_FILE",
    "GIT_INDEX_FILE",
    "GIT_NO_REPLACE_OBJECTS",
    "GIT_REPLACE_REF_BASE",
    "GIT_PREFIX",
    "GIT_SHALLOW_FILE",
    "GIT_COMMON_DIR",
)


def readable(text: str) -> str:
    """Text that encodes as UTF-8: bytes of paths that are not UTF-8 written as escapes."""
    return text.encode("utf-8", "backslashreplace").decode("utf-8")


def utf8(text: str) -> bool:
    try:
        text.encode("utf-8")
    except UnicodeEncodeError:
        return False
    return True


class _Call:
    """What one hook call has found so far, for its output on failure."""

    def __init__(self, agent, event: str):
        self.agent = agent
        self.event = event
        self.linked = False  # a link was found, so failures earn a notice
        self.store: str | None = None  # set once the link checks out
        self.context: list[str] = []
        self.notices: list[str] = []
        self.prepared = False
        self.block: str | None = None  # Stop: why the turn goes on, for the model
        # The work is done and its state saved: a deadline that fires after
        # this is no failure, and what is ready is given.
        self.done = False

    def finish(self) -> None:
        self.done = True

    def output(self, failure: str | None = None) -> dict:
        notices = list(self.notices)
        if failure and self.linked:
            notices.append(f"{PREFIX}the hook failed ({failure}); run `sidecar doctor`.")
        context = "\n".join(self.context) if self.prepared else None
        if context and not utf8(context):
            # A path the agent cannot decode would point it nowhere.
            context = None
            notices.append(NOT_UTF8)
        notices = [readable(n) for n in notices]
        # A failure decides nothing, so it never continues the turn.
        block = None
        if self.event == "Stop" and self.done and not failure and self.block:
            block = readable(self.block)
        return self.agent.render(self.event, context, notices, block)


def _dispatch(call: _Call, payload: dict, env: Mapping[str, str], cwd: str) -> None:
    if call.event == "SessionStart":
        from . import session_start

        session_start.run(call, payload, env, cwd)
    elif call.event in call.agent.EVENTS:
        paths = []
        candidates = call.agent.workspaces(payload, env, cwd)
        if call.event == "PostToolUse":
            paths = call.agent.written(payload)
            if not paths:
                if call.event not in call.agent.CODEX_WATCH:
                    return  # most tool calls: nothing more is loaded or run
                from . import repair

                if not repair.drift_near(candidates):
                    return  # no writes reported and no .codex/ drift
        elif call.event == "PreInvocation" and not call.agent.turn_start(call.event, payload):
            from . import session

            # Before every model call in Antigravity: the rest only when notices wait.
            if not session.held_for_next_call(call.agent.NAME, candidates, call.agent.session_id(payload)):
                return
        from . import events

        events.run(call, payload, candidates, cwd, paths, env)


def _log(store: str, agent: str, event: str, failure: str) -> None:
    """Append the failure to the sidecar's ignored `.state/`, if it is ignored and untracked there."""
    from .connection import state_usable
    from .report import one_line

    if not state_usable(store):
        return
    # Neither `.state` nor the log may be a symlink, so the line cannot land
    # anywhere else, such as in the checkout.
    dir_fd = open_dir(store, STATE)
    try:
        flags = os.O_WRONLY | os.O_APPEND | os.O_CREAT | os.O_NOFOLLOW | os.O_NONBLOCK
        fd = os.open(LOG_NAME, flags, 0o600, dir_fd=dir_fd)
    finally:
        os.close(dir_fd)
    try:
        if not stat.S_ISREG(os.fstat(fd).st_mode):
            return
        stamp = datetime.datetime.now(datetime.timezone.utc).isoformat(timespec="seconds")
        # One failure per line, whatever the error message holds.
        os.write(fd, f"{stamp} {agent} {event}: {one_line(failure)}\n".encode("utf-8", "backslashreplace"))
    finally:
        os.close(fd)


def run(
    agent_name: str,
    event: str,
    *,
    stdin: BinaryIO,
    env: Mapping[str, str],
    cwd: str,
) -> dict:
    """The output of one hook call. Never raises, except KeyboardInterrupt."""
    agent = AGENTS.get(agent_name)
    if agent is None:
        return {}
    for name in REPO_ENV:
        os.environ.pop(name, None)  # Git children inherit os.environ
    os.environ["GIT_NO_LAZY_FETCH"] = "1"  # git.forbid_lazy_fetch, without importing git here
    call = _Call(agent, event)
    failure = None
    try:
        with deadline.armed(budget(event)):
            raw = stdin.read()
            payload = json.loads(raw) if raw.strip() else {}
            if not isinstance(payload, dict):
                raise ValueError("the payload is not a JSON object")
            _dispatch(call, payload, env, cwd)
    except deadline.Expired:
        if not call.done:
            failure = "it ran out of time"
    except Exception as e:  # noqa: BLE001 - a failing hook must let the agent go on
        failure = f"{type(e).__name__}: {e}"
    if failure and call.store:
        try:
            with deadline.armed(budget(event)):  # logging only while the call's time remains
                _log(call.store, agent_name, event, failure)
        except (deadline.Expired, Exception):  # noqa: BLE001
            pass
    return call.output(failure)


def main(argv: list[str], *, stdin: BinaryIO | None = None, stdout: BinaryIO | None = None) -> int:
    own = stdout is None
    stdout = stdout or sys.stdout.buffer
    # Only this function writes stdout, once; anything else printed goes to stderr.
    with contextlib.redirect_stdout(sys.stderr):
        try:
            if len(argv) != 2:
                out: dict = {}
            else:
                out = run(argv[0], argv[1], stdin=stdin or sys.stdin.buffer, env=os.environ, cwd=os.getcwd())
        except Exception:  # noqa: BLE001 - os.getcwd() can fail in a removed directory
            out = {}
    # ASCII bytes, whatever PYTHONIOENCODING says.
    data = (json.dumps(out) + "\n").encode("ascii")
    try:
        stdout.write(data)
        stdout.flush()
    except BrokenPipeError:
        # The agent stopped reading. Point stdout at /dev/null, so the flush
        # at exit does not fail again and turn the exit status nonzero.
        if own:
            with contextlib.suppress(OSError, ValueError):
                os.dup2(os.open(os.devnull, os.O_WRONLY), stdout.fileno())
    return 0
