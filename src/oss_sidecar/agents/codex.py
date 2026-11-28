"""Codex: hooks in `~/.codex/hooks.json`."""

from __future__ import annotations

from typing import Callable, Mapping

from . import claude

EVENTS = ("SessionStart", "UserPromptSubmit", "PostToolUse", "Stop")
wants_pointer = claude.wants_pointer
# The hook cannot tell whether the session was started with the grant.
GRANT = (
    "Writing the sidecar needs a grant. If a write there fails with `operation not permitted`, "
    "say so and suggest restarting through `sidecar codex`."
)


def workspaces(payload: dict, env: Mapping[str, str], cwd: str) -> list:
    """Codex runs the hook in the session's working directory."""
    return [cwd]


# The output has the same shape as Claude Code's; `systemMessage` shows as a warning.
render = claude.render


def snippet(handler: Callable[[str], dict]) -> dict:
    """The object for `~/.codex/hooks.json`. Codex hashes the timeout into the
    hook's identity, so changing it means reviewing the hook again."""
    return {"hooks": {event: [{"hooks": [handler(event)]}] for event in EVENTS}}
