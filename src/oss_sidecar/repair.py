"""What hooks repair in a linked worktree.

At session start, a hook creates a worktree's `GEMINI.md` and `.codex/`
where the record does not list them and the path is free, and restores
`config.toml` in a `.codex/` the record shows the tool made. Claude Code's
PostToolUse and Stop restore it too, since Claude Code does not protect
`.codex/`. Anything more is reported for `sidecar link`. See "Worktree
self-repair", "Ownership" and "Keeping `.codex/` the tool's own" in
docs/design.md.
"""

from __future__ import annotations

import os
import stat
from dataclasses import dataclass, field

from . import connection as conn
from . import deadline, git, item_writes, items, ownership
from .hook import PREFIX, utf8

LOCK_WAIT = 1.0  # seconds a hook waits for `link` or another hook to finish
LOCK_MARGIN = 1.0  # seconds kept for the rest of the call
TOLD = "repair"  # the session state's key for the problems last told, by worktree


@dataclass
class Found:
    done: list[str] = field(default_factory=list)  # what the hook changed
    problems: list[str] = field(
        default_factory=list
    )  # what it leaves for `sidecar link`
    start_problems: list[str] = field(
        default_factory=list
    )  # only SessionStart looks for these, and tells them each time


def _load(worktree: str) -> dict | None:
    git_dir = git.git_dir_from_marker(worktree)
    if git_dir is None:
        return None
    try:
        return ownership.load(git_dir)
    except ownership.RecordError:
        return None


def _drifted(worktree: str, item: dict, store: str | None) -> bool:
    if (
        store is not None
        and utf8(store)
        and item.get("sha256") != ownership.sha256(conn.codex_config(store))
    ):
        return True  # written for another sidecar, as by a relink cut off
    directory = os.path.join(worktree, conn.CODEX_DIR)
    if item.get("state") != "done" or not ownership.dir_matches(directory, item):
        return True
    try:
        digest = items.config_digest(directory)
    except OSError:
        return True
    return digest is None or digest != item.get("sha256")


def codex_drifted(worktree: str, store: str | None = None) -> bool:
    """Whether the worktree's .codex/, which the record shows the tool made,
    holds anything but what the tool last wrote, or, given the sidecar the
    link names, what it would write for that one. Starts no Git: Claude Code
    runs this after every tool call in a linked worktree."""
    record = _load(worktree)
    item = ownership.find_item(record, conn.CODEX_DIR) if record is not None else None
    return item is not None and _drifted(worktree, item, store)


def drift_near(candidates: list) -> bool:
    """Whether the tool's .codex/ drifted in the worktree around any of the
    candidate directories, found by looking for `.git` upward, as Git does,
    without starting Git. Before a tool call that wrote no file starts Git."""
    seen = set()
    for directory in git.candidate_paths(candidates):
        if not os.path.isabs(directory):
            continue
        worktree = git.nearest_dot_git(
            os.path.realpath(directory)
        )  # Git walks up the physical path
        if worktree is not None and worktree not in seen:
            seen.add(worktree)
            if codex_drifted(worktree):
                return True
    return False


def _deny_status(target) -> tuple[str | None, bool]:
    """The settings path and whether it holds the deny. A missing main root
    or per-directory settings makes the path unknown to these hooks."""
    if target.main is None or conn.settings_per_worktree(target.main):
        return None, False
    settings = os.path.join(target.main, conn.SETTINGS)
    if conn.settings_path_problem(target.main) is not None:
        return settings, False
    try:
        return settings, not conn.settings_missing(
            settings, {"deny": [conn.CODEX_DENY]}
        )
    except conn.SettingsError:
        return settings, False


def _no_deny(target) -> str | None:
    """Why the hook may not make the tool's .codex/ take effect here, or None."""
    settings, denied = _deny_status(target)
    if settings is None:
        return "the hook cannot tell which settings.local.json Claude Code reads here"
    if not denied:
        return f"{settings} lacks {conn.CODEX_DENY}"
    return None


def run(target, *, startup_record: dict | None = None) -> Found | None:
    """Repair the worktree's items toward the sidecar `link` verified, and
    say what was done and what is left. At session start this also creates
    what is missing and checks the deny; otherwise it only restores
    config.toml in the tool's .codex/. None when it did not look: for a newer
    manifest, a sidecar path that is not UTF-8, which the items could not
    name, a link or record that does not hold under the lock, or a lock that
    stays taken."""
    if target.manifest.newer or not utf8(target.store):
        return None
    worktree = target.checkout
    at_start = startup_record is not None
    found = Found()
    try:
        if at_start:
            marker_dir = git.git_dir_from_marker(worktree)
            try:
                record = (
                    ownership.worktree_record(
                        marker_dir, target.common_dir, startup_record
                    )
                    if marker_dir is not None
                    else None
                )
            except ownership.RecordError:
                record = None
            if record is not None and _settled(target.store, worktree, record):
                # Both items are as the tool made them: no lock and no Git.
                _check_deny(target, worktree, found)
                return found
        wait = min(LOCK_WAIT, deadline.remaining() - LOCK_MARGIN)
        if wait < 0:
            return None
        with ownership.lock(target.common_dir, wait):
            if not _repair(target, worktree, at_start, found):
                return None
    except ownership.LockBusy:
        return None  # a later call tries again
    except (OSError, git.GitError) as e:
        # What was done is still told; the rest waits for `sidecar link`.
        found.problems.append(
            f"{PREFIX}the hook could not finish repairing {worktree} ({e}); run `sidecar doctor`."
        )
    return found


def _settled(store: str, worktree: str, record: dict) -> bool:
    """Whether the record lists both items, done, and each is still what the
    tool made for this sidecar. Read without Git."""
    gemini = ownership.find_item(record, conn.GEMINI)
    want = os.path.join(store, conn.CONFIG_MD)
    if gemini is None or gemini.get("state") != "done" or gemini.get("target") != want:
        return False
    try:
        if os.readlink(os.path.join(worktree, conn.GEMINI)) != want:
            return False
    except OSError:
        return False
    codex = ownership.find_item(record, conn.CODEX_DIR)
    return codex is not None and not _drifted(worktree, codex, store)


def _check_deny(target, worktree: str, found: Found) -> None:
    settings, denied = _deny_status(target)
    if settings is not None and not denied:
        where = os.path.join(worktree, conn.CODEX_DIR) + "/"
        found.start_problems.append(
            f"{PREFIX}{settings} lacks {conn.CODEX_DENY} for the tool's {where}; `sidecar link` adds it."
        )


def _repair(target, worktree: str, at_start: bool, found: Found) -> bool:
    """Returns False when the link or the records do not hold under the lock."""
    from . import manifest as mf

    store = target.store
    # Read again under the lock: an unlink or a relink may have just finished,
    # and a nested worktree may have become a plain directory of another.
    top = git.toplevel(worktree)
    if top is None or not git.same_path(top, worktree):
        return False
    linked = git.config_get(worktree, conn.STORE_KEY)
    if linked is None or not os.path.isabs(linked) or os.path.realpath(linked) != store:
        return False
    dirs = git.worktree_directories(worktree)
    common_dir = dirs[0] if dirs is not None else git.common_dir(worktree)
    if not git.same_path(common_dir, target.common_dir):
        return False  # the worktree is another clone's now
    common = ownership.linked_record(target.common_dir, store)
    if common is None:
        return False  # repairs follow only the sidecar `link` verified
    try:
        if mf.load(store).newer:
            return False
    except mf.ManifestError:
        return False
    try:
        git_dir = dirs[1] if dirs is not None else git.git_dir(worktree)
        record = ownership.worktree_record(git_dir, target.common_dir, common)
    except ownership.RecordError:
        return False  # `doctor` says why
    if at_start:
        _gemini(worktree, record, git_dir, store, found)
    _codex(target, worktree, record, git_dir, common, at_start, found)
    return True


def _gemini(
    worktree: str, record: dict, git_dir: str, store: str, found: Found
) -> None:
    state = items.inspect_writable_gemini(worktree, record, store)
    if state is None:
        return
    path = state.path
    if state.kind == items.ABSENT:
        if state.item is not None:
            found.start_problems.append(_gone(path))
            return
        item_writes.create_gemini(path, state.want, record, git_dir)
        found.done.append(
            f"{PREFIX}created {path} -> {state.want}; Antigravity reads it from its next session."
        )
    elif state.kind == items.STALE:
        found.start_problems.append(
            f"{PREFIX}{path} points at {state.current}, not at this sidecar; `sidecar link` replaces it."
        )
    elif state.kind == items.FOREIGN and state.item is not None:
        found.start_problems.append(
            f"{PREFIX}{path} was changed after the tool made it, and is left alone; run `sidecar doctor`."
        )


def _gone(path: str) -> str:
    return (
        f"{PREFIX}{path}, which the tool made, is gone; `sidecar link` makes it again."
    )


def _codex(
    target,
    worktree: str,
    record: dict,
    git_dir: str,
    common: dict,
    at_start: bool,
    found: Found,
) -> None:
    store = target.store
    state = items.inspect_codex(
        worktree,
        record,
        store,
        None,
        lambda: git.ignored(worktree, conn.CODEX_DIR, directory=True),
    )
    where = state.directory + "/"
    if state.kind == items.ABSENT:
        if state.item is not None:
            found.problems.append(_gone(where))
            return
        if not at_start:
            return
        why = _no_deny(target)
        if why is None:
            item_writes.create_codex(state.directory, state.want, record, git_dir)
            found.done.append(
                f"{PREFIX}created {where}{conn.CODEX_CONFIG}; Codex reads it from its next session."
            )
        else:
            found.start_problems.append(
                f"{PREFIX}{where} was not created, since {why}; run `sidecar link`."
            )
        return
    if state.kind == items.NOT_DIR:
        found.problems.append(
            f"{PREFIX}{where} is not a directory the tool made, and Codex loads what it leads to; left alone."
        )
        return
    if state.kind == items.FOREIGN:
        whose = (
            "is no longer the directory the tool made"
            if state.item is not None
            else "holds content the tool did not write"
        )
        found.problems.append(
            f"{PREFIX}{where} {whose}, and Codex loads it; left alone. Run `sidecar doctor`."
        )
        return
    if state.kind != items.OWNED:
        return  # tracked, not ignored, or used: `link` and `doctor` report these
    assert state.item is not None
    pending = state.item.get("state") == "pending"
    if pending and (why := _no_deny(target)) is not None:
        # A `link` cut off before it finished: its config.toml may never have taken effect.
        found.problems.append(
            f"{PREFIX}{where} was left unfinished, and is not completed, since {why}; run `sidecar link`."
        )
        return
    for name in state.extra:
        found.problems.append(
            f"{PREFIX}{where}{name} was not written by the tool; `sidecar link` moves it aside."
        )
    _restore(target, state, record, git_dir, common, found)
    if at_start:
        _check_deny(target, worktree, found)


def _restore(
    target,
    state: items.CodexState,
    record: dict,
    git_dir: str,
    common: dict,
    found: Found,
) -> None:
    item, config, kind = state.item, state.config_path, state.config
    assert item is not None and kind is not None
    if kind == items.OK:
        assert state.current is not None
        digest = ownership.sha256(state.current)
        if item.get("state") != "done" or item.get("sha256") != digest:
            item_writes.record_codex(
                record, git_dir, ownership.dir_fingerprint(state.directory), digest
            )
        return
    moved = None
    if kind == items.CHANGED:
        try:
            mode = os.lstat(config).st_mode
        except OSError:
            mode = None
        if mode is not None and not (stat.S_ISLNK(mode) or stat.S_ISREG(mode)):
            found.problems.append(
                f"{PREFIX}{config} is not a file; `sidecar link` moves it aside."
            )
            return
        if mode is not None:
            item_writes.check_owned(
                state.directory, item
            )  # raises if .codex/ was swapped meanwhile
            try:
                moved = item_writes.move_aside(
                    config, target.store, target.common_dir, git_dir, common
                )
            except item_writes.MoveError as e:
                found.problems.append(
                    f"{PREFIX}{config} is not what the tool wrote, and cannot be moved aside: {e}."
                )
                return
            if moved is None:
                found.problems.append(
                    f"{PREFIX}{config} is not what the tool wrote, and stays until the sidecar's .state/ is an ignored, "
                    "untracked directory; run `sidecar doctor`."
                )
                return
    item_writes.write_codex_config(
        state.directory, item, kind, state.want, record, git_dir, read=state.current
    )
    found.done.append(
        f"{PREFIX}restored {config}"
        + (f"; the changed file is now {moved}." if moved else ".")
    )
