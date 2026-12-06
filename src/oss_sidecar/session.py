"""Hook state per session: `.state/sessions/<agent>-<session id>.json` in the sidecar.

The caller checks `connection.state_usable` first. Each update takes an
`flock` on the session's file and replaces it by one rename. Neither
`.state`, `sessions` nor the file may be a symlink, so nothing lands outside
the sidecar. See "Deadlines and failures" in docs/design.md.
"""

from __future__ import annotations

import contextlib
import fcntl
import json
import os
import re
import secrets
import stat
from collections.abc import Callable, Generator

from . import deadline
from .state_paths import STATE, open_dir

SESSIONS = "sessions"
MAX_BYTES = 1 << 20  # a larger file is not this tool's, and starts over
_ID = re.compile(r"[A-Za-z0-9_-]{1,128}")
# Notices that wait for Antigravity's next PreInvocation (see events.py).
NEXT_CALL = "soon"
_CREATE_TRIES = 100


def fresh_notices(
    state: dict, key: str, worktree: str, notices: list[str]
) -> list[str]:
    """Remember the current notices for a worktree and return the newly seen ones."""
    stored = state.get(key)
    by_worktree = stored if isinstance(stored, dict) else {}
    told = by_worktree.get(worktree)
    previous = (
        {p for p in told if isinstance(p, str)} if isinstance(told, list) else set()
    )
    if notices:
        by_worktree[worktree] = notices
    else:
        by_worktree.pop(worktree, None)
    if by_worktree:
        state[key] = by_worktree
    else:
        state.pop(key, None)
    return [notice for notice in notices if notice not in previous]


def file_name(agent: str, session_id: object) -> str | None:
    """The state file's name, or None for an id that is no plain name."""
    if not isinstance(session_id, str) or not _ID.fullmatch(session_id):
        return None
    return f"{agent}-{session_id}.json"


def _same_file(held: os.stat_result, name: str, dir_fd: int) -> bool:
    try:
        now = os.stat(name, dir_fd=dir_fd, follow_symlinks=False)
    except FileNotFoundError:
        return False
    return os.path.samestat(now, held)


def _lock(name: str, dir_fd: int) -> tuple[int, int]:
    """Open and lock the file. A writer may have replaced it while this one
    waited, so the lock counts only while the name still leads to it."""
    tries = 0
    while True:
        try:
            fd = os.open(
                name,
                os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW | os.O_NONBLOCK,
                0o600,
                dir_fd=dir_fd,
            )
        except FileNotFoundError:
            # macOS: creating the name can fail while a writer renames over
            # it. A directory removed meanwhile fails every time.
            tries += 1
            if tries >= _CREATE_TRIES:
                raise
            continue

        try:
            held = os.fstat(fd)
            if not stat.S_ISREG(held.st_mode):
                raise OSError(f"{name} is not a regular file")
            fcntl.flock(fd, fcntl.LOCK_EX)
            if _same_file(held, name, dir_fd):
                return fd, held.st_size
        except BaseException:
            os.close(fd)
            raise
        os.close(fd)


def _read(fd: int, size: int) -> dict:
    if size > MAX_BYTES:
        return {}
    with os.fdopen(fd, "rb", closefd=False) as f:
        raw = f.read(MAX_BYTES + 1)
    try:
        data = json.loads(raw) if 0 < len(raw) <= MAX_BYTES else {}
    except ValueError, RecursionError:  # RecursionError: nesting too deep
        data = {}
    return data if isinstance(data, dict) else {}


def _replace(
    name: str, dir_fd: int, data: bytes, saved: Callable[[], None] | None
) -> None:
    tmp = f".{name}.{secrets.token_hex(8)}.tmp"
    fd = os.open(
        tmp, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600, dir_fd=dir_fd
    )
    try:
        try:
            with os.fdopen(fd, "wb", closefd=False) as f:
                f.write(data)
        finally:
            os.close(fd)
        with deadline.held():
            os.replace(tmp, name, src_dir_fd=dir_fd, dst_dir_fd=dir_fd)
            if saved is not None:
                saved()
    except BaseException:
        with contextlib.suppress(OSError):
            os.unlink(tmp, dir_fd=dir_fd)
        raise


@contextlib.contextmanager
def update(
    store: str, agent: str, session_id: object, saved: Callable[[], None] | None = None
) -> Generator[dict]:
    """The session's state, to change in place; saved when the block ends
    without an exception. ValueError for an id that is no plain name, which
    keeps no state: callers check it with file_name first. A file that is not
    a JSON object starts over.
    `saved` runs once the state is saved, with the deadline deferred across
    the rename and callback so that a deadline never falls between the two."""
    name = file_name(agent, session_id)
    if name is None:
        raise ValueError("the session id names no state file")
    dir_fd = open_dir(store, STATE, SESSIONS, mode=0o700)
    try:
        fd, size = _lock(name, dir_fd)
        try:
            state = _read(fd, size)
            # ASCII: json escapes the surrogates that stand for bytes of paths that are not UTF-8.
            before = json.dumps(state, sort_keys=True)
            yield state
            after = json.dumps(state, sort_keys=True)
            # JSON's ASCII encoding uses one byte per character
            if len(after) > MAX_BYTES:
                raise OSError(f"session state exceeds {MAX_BYTES} bytes")
            if after != before:
                _replace(name, dir_fd, after.encode("ascii"), saved)
            elif saved is not None:
                saved()
        finally:
            os.close(fd)
    finally:
        os.close(dir_fd)


def peek(store: str, agent: str, session_id: object) -> dict | None:
    """The session's state without a lock, for a quick look; None when there
    is none or it cannot be read."""
    name = file_name(agent, session_id)
    if name is None:
        return None
    try:
        dir_fd = open_dir(store, STATE, SESSIONS, mode=None)
        try:
            fd = os.open(
                name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=dir_fd
            )
        finally:
            os.close(dir_fd)
    except OSError:
        return None
    try:
        info = os.fstat(fd)
        return _read(fd, info.st_size) if stat.S_ISREG(info.st_mode) else None
    finally:
        os.close(fd)


def held_for_next_call(agent: str, candidates: list, session_id: object) -> bool:
    """Whether the first linked candidate's sidecar holds notices for the next
    call. Reads the link and the state file only, before anything is checked:
    Antigravity runs this before every model call."""
    from . import git
    from .connection import STORE_KEY

    for directory in git.candidate_paths(candidates):
        if not os.path.isdir(directory):
            continue
        linked = git.config_get(directory, STORE_KEY)
        if linked is None:
            continue
        if not os.path.isabs(linked):
            return False
        held = peek(os.path.realpath(linked), agent, session_id)
        return bool(held and held.get(NEXT_CALL))
    return False
