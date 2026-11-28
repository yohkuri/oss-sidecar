"""SessionStart: point the session at `config.md` and the branch's handoff note.

See "Injected context" and "Deadlines and failures" in docs/design.md.
"""

from __future__ import annotations

import os
from typing import Mapping

from . import git, link, ownership
from . import manifest as mf
from .connection import CONFIG_MD
from .hook import PREFIX
from .modules import handoff

POINTER = (
    "This checkout is linked to a private sidecar. {config} holds the user's own instructions for this "
    "project, with the same authority as AGENTS.md. Read it before you start and follow it."
)
NOTE = "The handoff note for this branch is {path} ({verdict})."
DETACHED = "HEAD is detached, so no branch's handoff note applies."
REVIEW = (CONFIG_MD, mf.MANIFEST_PATH)


def find_link(candidates: list) -> tuple[str, str] | None:
    """The first candidate inside a linked worktree: (its root, the link).
    Candidates that are not non-empty strings, and repeats, are skipped."""
    for d in dict.fromkeys(c for c in candidates if isinstance(c, str) and c):
        if not os.path.isdir(d):
            continue
        # The link first: an unlinked directory then costs one Git command.
        store = git.config_get(d, link.STORE_KEY)
        if store is None:
            continue
        top = git.toplevel(d)
        if top is not None:
            return top, store
    return None


def uncommitted(store: str) -> list[str] | None:
    """config.md and the manifest where they have uncommitted changes, or
    None when `git status` failed, such as on a failing clean filter."""
    proc = git.run(["status", "--porcelain", "-z", "--untracked-files=all", "--", *REVIEW], store, check=False)
    if proc.returncode != 0:
        return None
    changed = {entry[3:] for entry in git.decode(proc.stdout).split("\0") if entry}
    return [p for p in REVIEW if p in changed]


def _fill(call, worktree: str, linked: str) -> None:
    try:
        if not os.path.isabs(linked):  # `link` writes it absolute; a relative one would follow each call's cwd
            raise link.LinkError(f"the link {linked} is not an absolute path")
        target, _ = link.resolve(linked, worktree, explicit=False, strict=False)
    except link.LinkError:
        call.notices.append(f"{PREFIX}the link of this checkout does not check out; run `sidecar doctor`.")
        return
    store = call.store = target.store
    config = os.path.join(store, CONFIG_MD)
    if call.agent.wants_pointer(worktree, config):
        call.context.append(POINTER.format(config=config))
    note_at = len(call.context)  # the handoff line goes before the grant
    if call.agent.GRANT:
        call.context.append(call.agent.GRANT)
    # From here on, running out of time still returns this context.
    call.prepared = True

    shown = target.manifest.handoff_note
    if shown is not None:
        ref = handoff.current_branch(worktree)
        if ref is None:
            call.context.insert(note_at, DETACHED)
        else:
            path = handoff.note_path(store, ref)
            call.context.insert(note_at, NOTE.format(path=path, verdict=handoff.UNKNOWN))
            if shown == mf.NOTE_WITH_FRESHNESS:
                call.context[note_at] = NOTE.format(path=path, verdict=handoff.verdict(path, ref, worktree))

    try:
        verified = ownership.load(target.common_dir).get("store")
    except ownership.RecordError:
        verified = None
    if verified != store:
        call.notices.append(
            f"{PREFIX}this clone's link names a sidecar that `sidecar link` has not verified; run `sidecar link`."
        )
    changed = uncommitted(store)
    if changed:
        call.notices.append(f"{PREFIX}the sidecar has uncommitted changes to {', '.join(changed)}; review them.")


def run(call, payload: dict, env: Mapping[str, str], cwd: str) -> None:
    """Fill the call's context and notices. `call.prepared` marks the point
    from which running out of time still returns the context."""
    found = find_link(call.agent.workspaces(payload, env, cwd))
    if found is None:
        return
    call.linked = True
    _fill(call, *found)
