"""Claude Code: hooks in `~/.claude/settings.json`."""

from __future__ import annotations

from collections.abc import Callable, Mapping

NAME = "claude"  # its key in AGENTS, and in its state files' names
EVENTS = ("SessionStart", "UserPromptSubmit", "PostToolUse", "Stop")
WRITE_TOOLS = ("Write", "Edit")  # the file tools whose paths count
MATCHERS = {"PostToolUse": "|".join((*WRITE_TOOLS, "Bash"))}
GRANT = None
# PostToolUse's `additionalContext` reaches the model within the turn.
WRITE_NOTICE_NOW = True
# SessionStart's notices reach you.
START_NOTICES = True
# Events that compare the tool's .codex/ and restore its config.toml: Claude
# Code does not protect .codex/, and edits it without a prompt in acceptEdits.
CODEX_WATCH = ("PostToolUse", "Stop")


def wants_pointer(worktree: str, config: str) -> bool:
    """The injection is the only way a session learns of the sidecar."""
    return True


def workspaces(payload: dict, env: Mapping[str, str], cwd: str) -> list:
    """The payload's cwd follows the model's `cd`; CLAUDE_PROJECT_DIR stays at
    the project. The first one inside a linked worktree counts."""
    return [payload.get("cwd") or cwd, env.get("CLAUDE_PROJECT_DIR")]


def session_id(payload: dict) -> object:
    return payload.get("session_id")


def written(payload: dict) -> list[str]:
    """The paths a file tool wrote, as the payload gives them."""
    args = payload.get("tool_input")
    if payload.get("tool_name") not in WRITE_TOOLS or not isinstance(args, dict):
        return []
    path = nonempty_text(args.get("file_path"))
    return [path] if path is not None else []


def turn_start(event: str, payload: dict) -> bool:
    return event == "UserPromptSubmit"


def nonempty_text(value: object) -> str | None:
    return value if isinstance(value, str) and value else None


def turn_id(payload: dict) -> str | None:
    """`prompt_id`, the same across a turn's calls and through a Stop continuation."""
    return nonempty_text(payload.get("prompt_id"))


def continued(payload: dict) -> bool | None:
    """Whether a Stop hook already continued this turn: `stop_hook_active`
    stays true for the rest of the turn. None when it cannot be told."""
    active = payload.get("stop_hook_active")
    return active if isinstance(active, bool) else None


def render(
    event: str, context: str | None, notices: list[str], block: str | None = None
) -> dict:
    """`additionalContext` reaches the model; `systemMessage` is shown to you.
    At Stop, `decision: block` continues the turn with `reason` for the model."""
    out: dict = {}
    if block:
        out.update(decision="block", reason=block)
    if notices:
        out["systemMessage"] = "\n".join(notices)
    if context:
        out["hookSpecificOutput"] = {
            "hookEventName": event,
            "additionalContext": context,
        }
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
