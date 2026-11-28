"""Claude Code: hooks in `~/.claude/settings.json`."""

from __future__ import annotations

from typing import Callable, Mapping

EVENTS = ("SessionStart", "UserPromptSubmit", "PostToolUse", "Stop")
MATCHERS = {"PostToolUse": "Write|Edit|Bash"}
GRANT = None


def wants_pointer(worktree: str, config: str) -> bool:
    """The injection is the only way a session learns of the sidecar."""
    return True


def workspaces(payload: dict, env: Mapping[str, str], cwd: str) -> list:
    """The payload's cwd follows the model's `cd`; CLAUDE_PROJECT_DIR stays at
    the project. The first one inside a linked worktree counts."""
    return [payload.get("cwd") or cwd, env.get("CLAUDE_PROJECT_DIR")]


def render(event: str, context: str | None, notices: list[str]) -> dict:
    """`additionalContext` reaches the model; `systemMessage` is shown to you."""
    out: dict = {}
    if notices:
        out["systemMessage"] = "\n".join(notices)
    if context:
        out["hookSpecificOutput"] = {"hookEventName": event, "additionalContext": context}
    return out


def snippet(handler: Callable[[str], dict]) -> dict:
    """The `hooks` object to merge into `~/.claude/settings.json`. SessionStart
    has no matcher, so it also runs on resume, clear and compact."""
    hooks: dict = {}
    for event in EVENTS:
        entry: dict = {"hooks": [handler(event)]}
        if event in MATCHERS:
            entry = {"matcher": MATCHERS[event], **entry}
        hooks[event] = [entry]
    return {"hooks": hooks}
