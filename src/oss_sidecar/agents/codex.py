"""Codex: hooks in `~/.codex/hooks.json`."""

from __future__ import annotations

import re
from typing import Callable, Mapping

from . import claude

NAME = "codex"  # its key in AGENTS, and in its state files' names
EVENTS = ("SessionStart", "UserPromptSubmit", "PostToolUse", "Stop")
wants_pointer = claude.wants_pointer
# The hook cannot tell whether the session was started with the grant.
GRANT = (
    "Writing the sidecar needs a grant. If a write there fails with `operation not permitted`, "
    "say so and suggest restarting through `sidecar codex`."
)


# The file lines of an `apply_patch` patch, which `tool_input.command` holds.
_PATCH_PATH = re.compile(r"^\*\*\* (?:Add File|Update File|Delete File|Move to): (.*)$", re.MULTILINE)
# How `tool_response` starts (codex-hooks saw "Exit code: 0" for a patch applied).
# codex-cli 0.173.0 sent no PostToolUse for a patch that failed verification,
# only PreToolUse (measured); the check below is for a version that does.
_EXIT_CODE = re.compile(r"Exit code: (\d+)")
WRITE_NOTICE_NOW = claude.WRITE_NOTICE_NOW
START_NOTICES = claude.START_NOTICES
CODEX_WATCH = ()  # Codex keeps .codex/ read-only inside its writable roots
session_id = claude.session_id
turn_start = claude.turn_start
# `stop_hook_active` is false at the start of each turn and true once a Stop
# hook continued it.
continued = claude.continued


def turn_id(payload: dict) -> str | None:
    """`turn_id`, the same through a Stop continuation."""
    return claude.nonempty_text(payload.get("turn_id"))


def written(payload: dict) -> list[str]:
    """The paths an `apply_patch` call wrote, deleted or moved to; relative
    ones are relative to the session's working directory."""
    args = payload.get("tool_input")
    if payload.get("tool_name") != "apply_patch" or not isinstance(args, dict):
        return []
    patch = args.get("command")
    if not isinstance(patch, str):
        return []
    response = payload.get("tool_response")
    if isinstance(response, str) and (code := _EXIT_CODE.match(response)) and code[1] != "0":
        return []  # the patch failed, so it wrote nothing
    # Codex trims the whitespace around a header's path.
    return [path for match in _PATCH_PATH.finditer(patch) if (path := match[1].strip())]


def workspaces(payload: dict, env: Mapping[str, str], cwd: str) -> list:
    """Codex runs the hook in the session's working directory."""
    return [cwd]


# The output has the same shape as Claude Code's; `systemMessage` shows as a
# warning, and the `reason` of `decision: block` arrives as a user message.
render = claude.render


def snippet(handler: Callable[[str], dict]) -> dict:
    """The object for `~/.codex/hooks.json`. Codex hashes the timeout into the
    hook's identity, so changing it means reviewing the hook again."""
    return {"hooks": {event: [{"hooks": [handler(event)]}] for event in EVENTS}}
