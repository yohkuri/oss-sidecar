"""PostToolUse, Stop and the next turn's context.

Notices about the branch's handoff note, the translations of the public
documents the session wrote (see `translation_hooks.py`), and the sidecar's
uncommitted changes, kept per session in `.state/sessions/` (see
`session.py`); in Claude Code, also the restore of the tool's `.codex/` (see
`repair.py`); at Stop, a current branch that tracks `.codex/` where Codex
trusts the checkout (see `codex_access.py`). Stop continues a turn only for a missing translation; handoff
checks only ever give notices. See "handoff" and "translations" under
Modules, and "Deadlines and failures" and "Event mapping" in docs/design.md.
"""

from __future__ import annotations

import os
from collections.abc import Mapping
from dataclasses import dataclass

from . import codex_access, deadline, git, repair, session
from . import manifest as mf
from .connection import state_usable
from .hook import NOT_UTF8, PREFIX, readable, utf8
from .hook_workspace import codex_warnings, configured_links, find_link, verify
from .link import Target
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
    state[key] = held[len(messages) - HELD_MAX :] + messages


def _take(state: dict, key: str) -> list[str]:
    held = state.pop(key, None)
    return (
        [readable(m) for m in held if isinstance(m, str)]
        if isinstance(held, list)
        else []
    )


def _same(a: str, b: str | None) -> bool:
    """The same file, also when spelled differently, as in case on a
    case-insensitive file system or through a symlinked directory."""
    if b is None:
        return False
    # also for a path just deleted
    if a == b or os.path.realpath(a) == os.path.realpath(b):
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


def _post_tool_use(
    state: dict, store: str, worktree: str, notes: list[str]
) -> list[str]:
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
            if found in (handoff.MISSING, handoff.STALE) and key != state.get(
                "noticed"
            ):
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
        return [
            f"{PREFIX}`git status` failed in the sidecar {store}, so its uncommitted changes are unknown; run `sidecar doctor`."
        ]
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
    return [
        f"{PREFIX}the sidecar {store} has uncommitted changes: {', '.join(paths)}{more}."
    ]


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


@dataclass
class _Writes:
    """What a PostToolUse call wrote that a module reads: handoff notes, the
    Markdown files in the worktree, and files in translation sets."""

    notes: list[str]
    root: str
    docs: dict[str, str]
    set_files: list[tuple[str, str]]

    def empty(self) -> bool:
        return not (self.notes or self.docs or self.set_files)


def _translations_on(store: str) -> bool:
    """Whether the sidecar's manifest, read before its link is checked, has
    `[translations]`; False when it cannot be read, as no module can then use
    the write. The link check reads the manifest again from where the link
    resolves, so what it checks is never this early read."""
    if not os.path.isabs(store):
        return False
    try:
        return mf.load(store).translations is not None
    except mf.ManifestError, OSError:
        return False


@git.per_command
def run(
    call,
    payload: dict,
    candidates: list,
    cwd: str,
    written: list[str],
    env: Mapping[str, str],
) -> None:
    """Fill the call's context and notices after updating the session state."""
    agent, event = call.agent, call.event
    session_id = agent.session_id(payload)
    if session.file_name(agent.NAME, session_id) is None:
        return  # every notice here depends on the session's state
    found = find_link(configured_links(candidates))
    if found is None:
        return
    call.linked = True
    worktree, linked = found
    watch = event in agent.CODEX_WATCH
    # Without starting Git: Claude Code runs this after every tool call. The
    # link names the sidecar whose content .codex/ should hold.
    drifted = watch and repair.codex_drifted(
        worktree, os.path.realpath(linked) if os.path.isabs(linked) else None
    )
    writes = None
    post_tool = event == "PostToolUse"
    if post_tool:
        if written:
            from . import translation_hooks

            root = os.path.realpath(worktree)
            base = next((c for c in candidates if isinstance(c, str) and c), cwd)
            paths = dict.fromkeys(
                os.path.realpath(os.path.join(base, path)) for path in written
            )
            docs, set_files = translation_hooks.written_paths(paths, root, linked)
            writes = _Writes(
                handoff.written_notes(paths, linked), root, docs, set_files
            )
        if not drifted and (
            writes is None
            or writes.empty()
            or not (writes.notes or _translations_on(linked))
        ):
            return  # neither a watched write nor a possible repair: no link check
    target = verify(call, worktree, linked)
    if target is None:
        return
    # An empty list clears earlier problems when the watched directory has settled.
    problems: list[str] | None = [] if watch else None
    if drifted:
        result = repair.run(target)
        problems = None if result is None else result.problems
        if result is not None:
            # what was restored stays told, whatever follows
            call.notices += result.done
    store, shown = target.store, target.manifest.handoff_note
    settings = target.manifest.translations
    if writes is not None:
        if shown != mf.NOTE_WITH_FRESHNESS:
            writes.notes = []
        if settings is None:
            writes.docs.clear()
            writes.set_files.clear()
    if (
        post_tool
        and (writes is None or writes.empty())
        and (not drifted or problems is None)
    ):
        return  # nothing to keep: a repair-only call that did not look writes no state
    # A branch switched within the turn shows here, whatever repair saw.
    tracked = codex_warnings(target.checkout, env) if event == "Stop" else None
    if not state_usable(store):
        # without state, told each time
        call.notices += (problems or []) + (tracked or [])
        return
    turn_start = event not in ("PostToolUse", "Stop") and agent.turn_start(
        event, payload
    )
    found = None
    if turn_start and settings is not None:
        from . import translation_hooks

        # Before the state's lock, and bounded, so that the turn's other
        # context is not lost to a slow `git status`.
        found = translation_hooks.scan(
            target.checkout, min(1.0, deadline.remaining() - 0.5)
        )
    given = len(call.notices), len(call.context)
    try:
        with session.update(store, agent.NAME, session_id, saved=call.finish) as state:
            if post_tool:
                context, notices = (
                    _after_write(state, agent, payload, target, writes)
                    if writes is not None
                    else ([], [])
                )
            elif event == "Stop":
                context = []
                # Among Stop's notices, so that they are also held for the next turn.
                call.block, notices = _at_stop(state, agent, payload, target, tracked)
            else:
                if settings is not None and turn_start:
                    from . import translation_hooks

                    if agent.turn_id is None:
                        translation_hooks.advance_turn(state)
                    translation_hooks.note_turn_start(
                        state,
                        found,
                        translation_hooks.turn(state, agent, payload),
                        os.path.realpath(target.checkout),
                        agent.turn_id is not None,
                    )
                context, notices = _next_context(state, target, turn_start)
            if problems is not None:
                # Problems a repair leaves are told when they change. Stop
                # looks every turn, so one that cleared is told again later.
                notices = notices + session.fresh_notices(
                    state, repair.TOLD, target.checkout, problems
                )
            # Given before the state is saved: a deadline during the save gives
            # them now and may give them again, but never loses them. It gives
            # no block, since a failure decides nothing.
            call.notices += notices
            call.context += context
            call.prepared = True
    except Exception:
        # The save failed outright and the state keeps what was held: give
        # nothing now. A deadline, which is no Exception, still gives it.
        del call.notices[given[0] :], call.context[given[1] :]
        call.prepared = False
        raise


def _after_write(
    state: dict, agent, payload: dict, target: Target, writes: _Writes
) -> tuple[list[str], list[str]]:
    notices = (
        _post_tool_use(state, target.store, target.checkout, writes.notes)
        if writes.notes
        else []
    )
    context = notices.copy()
    if writes.docs or writes.set_files:
        from . import translation_hooks

        settings = target.manifest.translations
        assert settings is not None
        turn = translation_hooks.turn(state, agent, payload) if writes.docs else None
        try:
            more_context, more_notices = translation_hooks.after_write(
                state,
                target.checkout,
                target.store,
                settings,
                writes.root,
                writes.docs,
                writes.set_files,
                turn,
            )
        except OSError as e:
            # The handoff's update above is still saved.
            more_context = more_notices = [translation_hooks.unchecked(str(e))]
        context += more_context
        notices += more_notices
    if not agent.WRITE_NOTICE_NOW:
        _hold(state, NEXT_CALL, context)
        return [], []
    return [readable(m) for m in context], notices


def _at_stop(
    state: dict, agent, payload: dict, target: Target, tracked: list[str] | None
) -> tuple[str | None, list[str]]:
    store, worktree = target.store, target.checkout
    notices = (
        []
        if tracked is None
        else session.fresh_notices(state, codex_access.TOLD, worktree, tracked)
    )
    notices += (
        _handoff_at_stop(state, store, worktree)
        if target.manifest.handoff_note == mf.NOTE_WITH_FRESHNESS
        else []
    )
    notices += _uncommitted_at_stop(state, store)
    result = None
    if (settings := target.manifest.translations) is not None:
        from . import translation_hooks

        # Last, so that the documents are read as close to the decision as can be.
        result = translation_hooks.at_stop(
            state,
            worktree,
            store,
            settings,
            agent.continued(payload),
            translation_hooks.turn(state, agent, payload),
            agent.turn_id is not None,
            getattr(agent, "later_stop", agent.continued)(payload),
        )
        notices.extend(result.held_notices)
    _hold(state, NEXT_TURN, notices)
    if result is not None:
        notices.extend(result.user_notices)
        return result.reason, notices
    return None, notices


def _next_context(
    state: dict, target: Target, turn_start: bool
) -> tuple[list[str], list[str]]:
    context = _take(state, NEXT_CALL)
    if not turn_start:
        return context, []
    context += _take(state, NEXT_TURN)
    line = _next_note(
        state, target.store, target.checkout, target.manifest.handoff_note
    )
    if line is None:
        return context, []
    if utf8(line):
        context.append(line)
        return context, []
    return context, [NOT_UTF8]
