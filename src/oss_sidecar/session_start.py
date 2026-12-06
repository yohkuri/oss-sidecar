"""SessionStart: point the session at `config.md`, or give Codex its content,
and at the branch's handoff note, repair the worktree's connection items
(see `repair.py`), and warn of a current branch that tracks `.codex/` where
Codex trusts the checkout (see `codex_access.py`).

See "Injected context" and "Deadlines and failures" in docs/design.md.
"""

from __future__ import annotations

import os
from collections.abc import Callable, Mapping
from functools import cache

from . import codex_access, git, ownership, repair, session
from . import manifest as mf
from .connection import CONFIG_MD, state_usable
from .hook import PREFIX
from .hook_workspace import codex_warnings, configured_links, find_link, verify
from .modules import handoff

POINTER = (
    "This checkout is linked to a private sidecar. {config} holds the user's own instructions for this "
    "project, with the same authority as AGENTS.md. Read it before you start and follow it."
)
NOTE = "The handoff note for this branch is {path} ({verdict})."
DETACHED = "HEAD is detached, so no branch's handoff note applies."
REVIEW = (CONFIG_MD, mf.MANIFEST_PATH)


def uncommitted(store: str) -> list[str] | None:
    """config.md and the manifest where they have uncommitted changes, or
    None when `git status` failed, such as on a failing clean filter."""
    proc = git.status(store, REVIEW)
    if proc.returncode != 0:
        return None
    changed = set(git.status_paths(proc.stdout))
    return [p for p in REVIEW if p in changed]


def note_context(
    path: str | None,
    ref: str | None,
    worktree: str,
    shown: str,
    read_head: Callable[[], str | None] | None = None,
) -> str:
    if path is None or ref is None:
        return DETACHED
    verdict = (
        handoff.verdict(path, ref, worktree, read_head)
        if shown == mf.NOTE_WITH_FRESHNESS
        else handoff.UNKNOWN
    )
    return NOTE.format(path=path, verdict=verdict)


def _record_start(
    agent,
    store: str,
    worktree: str,
    session_id: object,
    told: dict | None,
    read_head: Callable[[], str | None] | None,
    problems: list[str] | None,
    tracked: list[str] | None,
) -> None:
    """Record the note shown, keep the first SessionStart's branch and HEAD,
    and remember the repair problems told, so that later calls in the
    session tell only what changes. Session start itself tells them all."""
    if session.file_name(agent.NAME, session_id) is None or not state_usable(store):
        return
    with session.update(store, agent.NAME, session_id) as state:
        assert state is not None  # file_name checked the id above
        if told is not None:
            if (
                read_head is not None
                and handoff.start_point(state) is None
                and (head := read_head()) is not None
            ):
                state["start"] = [told["branch"], head]
            handoff.remember_note(state, told, checked=read_head is not None)
        if problems is not None:
            session.fresh_notices(state, repair.TOLD, worktree, problems)
        if tracked is not None:  # what could not be told keeps what was told before
            session.fresh_notices(state, codex_access.TOLD, worktree, tracked)


def _remembered(store: str, agent, session_id: object, worktree: str) -> bool:
    """Whether the session remembers a tracked-.codex/ warning told for the worktree."""
    state = session.peek(store, agent.NAME, session_id)
    told = state.get(codex_access.TOLD) if isinstance(state, dict) else None
    return isinstance(told, dict) and worktree in told


def _fill(
    call, worktree: str, linked: str, session_id: object, env: Mapping[str, str]
) -> None:
    target = verify(call, worktree, linked)
    if target is None:
        return
    store = target.store
    config = os.path.join(store, CONFIG_MD)
    pointer_at = None
    if call.agent.wants_pointer(worktree, config):
        pointer_at = len(call.context)
        call.context.append(POINTER.format(config=config))
    note_at = len(call.context)  # the handoff line goes before the grant
    if call.agent.GRANT:
        call.context.append(call.agent.GRANT)
    # From here on, running out of time still returns this context.
    call.prepared = True

    shown = target.manifest.handoff_note
    told = None
    read_head = (
        cache(lambda: handoff.head_snapshot(worktree))
        if shown == mf.NOTE_WITH_FRESHNESS
        else None
    )
    if shown is not None:
        ref = handoff.current_branch(worktree)
        path = handoff.note_path(store, ref) if ref is not None else None
        told = {"branch": ref, "note": path}
        call.context.insert(
            note_at, note_context(path, ref, worktree, mf.NOTE_PATH_ONLY)
        )
    if pointer_at is not None and (
        replace_pointer := getattr(call.agent, "replace_config_pointer", None)
    ):
        replace_pointer(call.context, pointer_at, target.checkout, config)
    if read_head is not None and path is not None:
        call.context[note_at] = note_context(
            path, ref, worktree, mf.NOTE_WITH_FRESHNESS, read_head
        )

    common = ownership.linked_record(target.common_dir, store)
    result = None
    if common is None:
        call.notices.append(
            f"{PREFIX}this clone's link names a sidecar that `sidecar link` has not verified; run `sidecar link`."
        )
    else:
        # After the pointer above was chosen: a GEMINI.md made now is read
        # only from Antigravity's next session.
        result = repair.run(target, startup_record=common)
        if result is not None:
            call.notices += result.done + result.start_problems + result.problems
    # Apart from repair, which looks no further where the tool's .codex/ is intact.
    tracked = codex_warnings(target.checkout, env)
    call.notices += tracked or []
    if tracked and not call.agent.START_NOTICES:
        tracked = None  # not told, so not remembered as told
    # A warning that cleared is forgotten, so that it is told again if it comes back.
    forget = tracked == [] and _remembered(
        store, call.agent, session_id, target.checkout
    )
    changed = uncommitted(store)
    if changed:
        call.notices.append(
            f"{PREFIX}the sidecar has uncommitted changes to {', '.join(changed)}; review them."
        )
    problems = result.problems if result is not None else None
    # no state file just to say nothing is wrong
    if told is not None or problems or tracked or forget:
        _record_start(
            call.agent,
            store,
            target.checkout,
            session_id,
            told,
            read_head,
            problems,
            tracked,
        )


@git.per_command
def run(call, payload: dict, env: Mapping[str, str], cwd: str) -> None:
    """Fill the call's context and notices. `call.prepared` marks the point
    from which running out of time still returns the context."""
    found = find_link(configured_links(call.agent.workspaces(payload, env, cwd)))
    if found is None:
        return
    call.linked = True
    _fill(call, *found, call.agent.session_id(payload), env)
