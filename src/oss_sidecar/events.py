"""PostToolUse, Stop and the next turn's context.

Notices about the branch's handoff note and the sidecar's uncommitted
changes, kept per session in `.state/sessions/` (see `session.py`). Stop
never continues a turn here: handoff checks only ever give notices. See
"handoff" under Modules, and "Deadlines and failures" and "Event mapping"
in docs/design.md.
"""

from __future__ import annotations

import os
from typing import Mapping

from . import git, session
from . import manifest as mf
from .connection import state_usable
from .hook import NOT_UTF8, PREFIX, readable, utf8
from .hook_workspace import configured_links, find_link, verify
from .modules import handoff
from .ownership import sha256
from .session_start import note_context

SHOWN = 5  # uncommitted paths named in a notice
HELD_MAX = 20  # notices held in each list, the newest kept
# Held notices: Stop's wait for the next turn; Antigravity's notices after a
# write wait only for its next PreInvocation, which may come within the turn.
NEXT_TURN, NEXT_CALL = "pending", session.NEXT_CALL
STATUS_FAILED = "failed"


def _hold(state: dict, key: str, messages: list[str]) -> None:
    """Keep notices for a later call, as text the agent can decode."""
    messages = [readable(m) for m in messages]
    if not messages:
        return
    if len(messages) >= HELD_MAX:
        state[key] = messages[-HELD_MAX:]
        return
    held = state.get(key)
    held = held if isinstance(held, list) else []
    state[key] = held[len(messages) - HELD_MAX:] + messages


def _take(state: dict, key: str) -> list[str]:
    held = state.pop(key, None)
    return [readable(m) for m in held if isinstance(m, str)] if isinstance(held, list) else []


def _same(a: str, b: str | None) -> bool:
    """The same file, also when spelled differently, as in case on a
    case-insensitive file system or through a symlinked directory."""
    if b is None:
        return False
    if a == b or os.path.realpath(a) == os.path.realpath(b):  # also for a path just deleted
        return True
    try:
        return os.path.samefile(a, b)
    except OSError:
        return False


def _other_note(path: str, ref: str | None, current: str | None) -> str:
    if ref is None:
        return f"{PREFIX}{path} is a handoff note, but HEAD is detached here, so no branch's note applies."
    return (
        f"{PREFIX}{path} is the handoff note of another branch, not of {handoff.branch_name(ref)}, the branch here; "
        f"this branch's note is {current}."
    )


def _post_tool_use(state: dict, store: str, worktree: str, notes: list[str]) -> list[str]:
    """Remember the version of this branch's note the session wrote; a note
    of another branch gets a notice."""
    ref = handoff.current_branch(worktree)
    current = handoff.note_path(store, ref) if ref else None
    messages = []
    wrote_current = False
    for path in notes:
        if _same(path, current):
            wrote_current = True
        else:
            messages.append(_other_note(path, ref, current))
    if wrote_current and current is not None:
        handoff.remember_version(state, current)
    return messages


def _handoff_at_stop(state: dict, store: str, worktree: str) -> list[str]:
    ref = handoff.current_branch(worktree)
    if ref is None:
        return []  # the next turn's context says HEAD is detached
    path = handoff.note_path(store, ref)
    messages = []
    head = handoff.head_snapshot(worktree)
    start = handoff.start_point(state)
    if start is None:
        if head is not None:
            state["start"] = [ref, head]
    else:
        start_ref, start_head = start
        if start_ref != ref or head not in (None, start_head):
            found = handoff.verdict(path, ref, worktree, lambda: head)
            key = [ref, head, found]
            if found in (handoff.MISSING, handoff.STALE) and key != state.get("noticed"):
                messages.append(
                    f"{PREFIX}the branch or HEAD changed in this session, and the handoff note for "
                    f"{handoff.branch_name(ref)} is {found}: {path}."
                )
                state["noticed"] = key
    seen = state.get("seen")
    if isinstance(seen, dict) and path in seen:
        version = handoff.digest(path)
        if version != seen[path]:
            seen[path] = version
            messages.append(
                f"{PREFIX}the handoff note {path} changed since this session last read or wrote it; "
                "re-read it before rewriting it."
            )
    return messages


def _uncommitted_at_stop(state: dict, store: str) -> list[str]:
    """A notice when the sidecar's uncommitted changes, by path and state,
    differ from those at the previous such notice; a clean sidecar starts over."""
    proc = git.status(store)
    if proc.returncode != 0:
        if state.get("uncommitted") == STATUS_FAILED:
            return []
        state["uncommitted"] = STATUS_FAILED
        return [f"{PREFIX}`git status` failed in the sidecar {store}, so its uncommitted changes are unknown; run `sidecar doctor`."]
    if not proc.stdout:
        state.pop("uncommitted", None)
        return []
    version = sha256(proc.stdout)
    if version == state.get("uncommitted"):
        return []
    paths = []
    count = 0
    for count, path in enumerate(git.status_paths(proc.stdout), 1):
        if count <= SHOWN:
            paths.append(path)
    if not paths:
        state.pop("uncommitted", None)
        return []
    state["uncommitted"] = version
    more = f" and {count - SHOWN} more" if count > SHOWN else ""
    return [f"{PREFIX}the sidecar {store} has uncommitted changes: {', '.join(paths)}{more}."]


def _next_note(state: dict, store: str, worktree: str, shown: str | None) -> str | None:
    """The branch's note when it differs from what the session was last told."""
    if shown is None:
        return None
    ref = handoff.current_branch(worktree)
    path = handoff.note_path(store, ref) if ref else None
    told = {"branch": ref, "note": path}
    if state.get("told") == told:
        return None
    line = note_context(path, ref, worktree, shown)
    handoff.remember_note(state, told, checked=shown == mf.NOTE_WITH_FRESHNESS)
    return line


@git.per_command
def run(call, payload: dict, env: Mapping[str, str], cwd: str, written: list[str]) -> None:
    """Fill the call's context and notices after updating the session state."""
    agent, event = call.agent, call.event
    session_id = agent.session_id(payload)
    if session.file_name(agent.NAME, session_id) is None:
        return  # every notice here depends on the session's state
    candidates = agent.workspaces(payload, env, cwd)
    turn_start = agent.turn_start(event, payload)
    found = find_link(configured_links(candidates))
    if found is None:
        return
    call.linked = True
    worktree, linked = found
    notes: list[str] = []
    if event == "PostToolUse":
        base = next((c for c in candidates if isinstance(c, str) and c), cwd)
        notes = handoff.written_notes(written, base, linked)
        if not notes:
            return
    target = verify(call, worktree, linked)
    if target is None:
        return
    store, shown = target.store, target.manifest.handoff_note
    checked = shown == mf.NOTE_WITH_FRESHNESS
    if event == "PostToolUse" and not checked:
        return
    if not state_usable(store):
        return
    given = len(call.notices), len(call.context)
    try:
        with session.update(store, agent.NAME, session_id) as state:
            context, notices = _respond(state, agent, event, store, worktree, turn_start, shown, notes)
            # Given before the state is saved: a deadline during the save gives
            # them now and may give them again, but never loses them.
            call.notices += notices
            call.context += context
            call.prepared = True
    except Exception:
        # The save failed outright and the state keeps what was held: give
        # nothing now. A deadline, which is no Exception, still gives it.
        del call.notices[given[0]:], call.context[given[1]:]
        call.prepared = False
        raise
    call.done = True


def _respond(state: dict, agent, event: str, store: str, worktree: str, turn_start: bool, shown: str | None, notes: list[str]) -> tuple[list[str], list[str]]:
    """The context for the model and the notices for you, updating the state."""
    context: list[str] = []
    notices: list[str] = []
    if event == "PostToolUse":
        messages = _post_tool_use(state, store, worktree, notes)
        if agent.WRITE_NOTICE_NOW:
            context, notices = [readable(m) for m in messages], messages
        else:
            _hold(state, NEXT_CALL, messages)
    elif event == "Stop":
        if shown == mf.NOTE_WITH_FRESHNESS:
            notices += _handoff_at_stop(state, store, worktree)
        notices += _uncommitted_at_stop(state, store)
        _hold(state, NEXT_TURN, notices)
    else:
        context = _take(state, NEXT_CALL)
        if turn_start:
            context += _take(state, NEXT_TURN)
        if turn_start and (line := _next_note(state, store, worktree, shown)) is not None:
            if utf8(line):
                context.append(line)
            else:  # a path the agent cannot decode would point it nowhere
                notices.append(NOT_UTF8)
    return context, notices
