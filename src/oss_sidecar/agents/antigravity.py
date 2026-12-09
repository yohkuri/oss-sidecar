"""Antigravity: a named entry in `~/.gemini/config/hooks.json`."""

from __future__ import annotations

import os
from collections.abc import Callable, Mapping

from .claude import nonempty_text

NAME = "antigravity"  # its key in AGENTS, and in its state files' names
EVENTS = ("SessionStart", "PreInvocation", "PostToolUse", "Stop")
GROUPED = ("PostToolUse",)  # events whose entries take a matcher
ENTRY = "oss-sidecar"
GRANT = None
# `edit_file` names its file `Path` too, with `Replacement` and `Target` (1.5.25, measured by hand).
WRITE_TOOLS = ("write_file", "edit_file")
# Context returned from PostToolUse reaches nothing; notices wait for the next PreInvocation.
WRITE_NOTICE_NOW = False
# Nothing at SessionStart reaches you, so a warning waits for Stop, which holds it for the next turn.
START_NOTICES = False
CODEX_WATCH = ()  # restored at session start only
# No turn id: the hook counts turns, which start at `invocationNum` 0.
turn_id = None


def wants_pointer(worktree: str, config: str) -> bool:
    """Antigravity reads GEMINI.md, so the pointer is needed only when that is
    not the tool's symlink to config.md."""
    # not at the top: this module is on the light hook path
    from ..connection import GEMINI

    path = os.path.join(worktree, GEMINI)
    return not (
        os.path.islink(path) and os.path.realpath(path) == os.path.realpath(config)
    )


def workspaces(payload: dict, env: Mapping[str, str], cwd: str) -> list:
    """Antigravity runs hooks in the directory of hooks.json, so the workspace
    comes from the payload alone."""
    paths = payload.get("workspacePaths")
    return [payload.get("cwd"), *(paths if isinstance(paths, list) else [])]


def session_id(payload: dict) -> object:
    return payload.get("conversationId")


def written(payload: dict) -> list[str]:
    """The path a file tool wrote; none when the call reports an error."""
    if payload.get("error"):
        return []
    call = payload.get("toolCall")
    if not isinstance(call, dict) or call.get("name") not in WRITE_TOOLS:
        return []
    args = call.get("args")
    path = nonempty_text(args.get("Path")) if isinstance(args, dict) else None
    return [path] if path is not None else []


def turn_start(event: str, payload: dict) -> bool:
    """A turn starts at the PreInvocation whose `invocationNum` is 0."""
    num = payload.get("invocationNum")
    return event == "PreInvocation" and type(num) is int and num == 0


def continued(payload: dict) -> bool | None:
    """Whether a Stop hook already continued this turn: `executionNum` counts
    the turn's Stops from 0, while `continuationActive` stays false. None
    unless the turn stopped normally, with `terminationReason` NO_TOOL_CALL."""
    if payload.get("terminationReason") != "NO_TOOL_CALL":
        return None
    num = payload.get("executionNum")
    return num > 0 if type(num) is int and num >= 0 else None


def later_stop(payload: dict) -> bool | None:
    """Whether an earlier Stop came in this turn, however the turn stopped."""
    num = payload.get("executionNum")
    return num > 0 if type(num) is int and num >= 0 else None


def render(
    event: str, context: str | None, notices: list[str], block: str | None = None
) -> dict:
    """Context goes to the model as a `systemMessage` step, and at Stop
    `decision: continue` continues the turn with `reason`. Antigravity has no
    channel for notices to you at these events, so they are left out."""
    out: dict = {}
    if block:
        out.update(decision="continue", reason=block)
    if context:
        out["injectSteps"] = [{"systemMessage": {"systemMessage": context}}]
    return out


def snippet(handler: Callable[[str], dict]) -> dict:
    """The named entry to add to `~/.gemini/config/hooks.json`."""
    hooks = {
        event: [{"matcher": "*", "hooks": [handler(event)]}]
        if event in GROUPED
        else [handler(event)]
        for event in EVENTS
    }
    return {ENTRY: hooks}
