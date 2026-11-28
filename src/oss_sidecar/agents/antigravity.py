"""Antigravity: a named entry in `~/.gemini/config/hooks.json`."""

from __future__ import annotations

import os
from typing import Callable, Mapping

EVENTS = ("SessionStart", "PreInvocation", "PostToolUse", "Stop")
GROUPED = ("PostToolUse",)  # events whose entries take a matcher
ENTRY = "oss-sidecar"
GRANT = None


def wants_pointer(worktree: str, config: str) -> bool:
    """Antigravity reads GEMINI.md, so the pointer is needed only when that is
    not the tool's symlink to config.md."""
    from ..connection import GEMINI  # not at the top: this module is on the light hook path

    path = os.path.join(worktree, GEMINI)
    return not (os.path.islink(path) and os.path.realpath(path) == os.path.realpath(config))


def workspaces(payload: dict, env: Mapping[str, str], cwd: str) -> list:
    """Antigravity runs hooks in the directory of hooks.json, so the workspace
    comes from the payload alone."""
    paths = payload.get("workspacePaths")
    return [payload.get("cwd"), *(paths if isinstance(paths, list) else [])]


def render(event: str, context: str | None, notices: list[str]) -> dict:
    """Context goes to the model as a `systemMessage` step. Antigravity has no
    channel for notices to you at SessionStart, so they are left out."""
    if not context:
        return {}
    return {"injectSteps": [{"systemMessage": {"systemMessage": context}}]}


def snippet(handler: Callable[[str], dict]) -> dict:
    """The named entry to add to `~/.gemini/config/hooks.json`."""
    hooks = {
        event: [{"matcher": "*", "hooks": [handler(event)]}] if event in GROUPED else [handler(event)]
        for event in EVENTS
    }
    return {ENTRY: hooks}
