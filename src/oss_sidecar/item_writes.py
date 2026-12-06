"""Create, update and move aside worktree connection items and record the writes."""

from __future__ import annotations

import contextlib
import os
from collections.abc import Callable

from . import connection as conn
from . import deadline, items, ownership
from .state_paths import open_dir


@contextlib.contextmanager
def _creating_item(record: dict, git_dir: str, item: dict):
    """Record intent before creating the path. If the path is taken, put
    back the entry it replaced, or drop it when there was none."""
    previous = ownership.find_item(record, item["path"])
    previous = dict(previous) if previous is not None else None
    ownership.put_item(record, item)
    ownership.save(git_dir, record)
    try:
        yield
    except FileExistsError:
        if previous is not None:
            ownership.put_item(record, previous)
        else:
            ownership.drop_item(record, item["path"])
        ownership.save(git_dir, record)
        raise


def create_gemini(path: str, want: str, record: dict, git_dir: str) -> None:
    """Make the tool's GEMINI.md symlink, recorded as pending before and done after."""
    with deadline.held():
        item = {
            "path": conn.GEMINI,
            "kind": "symlink",
            "target": want,
            "state": "pending",
        }
        with _creating_item(record, git_dir, item):
            os.symlink(want, path)
        item["state"] = "done"
        ownership.save(git_dir, record)


def record_codex(record: dict, git_dir: str, fingerprint: dict, digest: str) -> None:
    """Record the identity and contents of a finished .codex/ directory."""
    ownership.put_item(
        record,
        {
            "path": conn.CODEX_DIR,
            "kind": "codex",
            "state": "done",
            "sha256": digest,
            **fingerprint,
        },
    )
    ownership.save(git_dir, record)


def _write_config(
    dir_fd: int,
    fingerprint: dict,
    want: bytes,
    record: dict,
    git_dir: str,
    written: Callable[[], None] | None = None,
) -> None:
    """Create config.toml exclusively in the open directory, then record it."""
    fd = os.open(
        conn.CODEX_CONFIG,
        os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW,
        0o666,
        dir_fd=dir_fd,
    )
    with os.fdopen(fd, "wb") as f:
        f.write(want)
    if written is not None:
        written()
    record_codex(record, git_dir, fingerprint, ownership.sha256(want))


def create_codex(directory: str, want: bytes, record: dict, git_dir: str) -> None:
    """Make the tool's .codex/ with its config.toml, recorded as pending
    before and done after. The file is written inside the directory just
    made, opened without following a symlink, so a directory swapped in
    meanwhile is never written through."""
    with deadline.held():
        item = {"path": conn.CODEX_DIR, "kind": "codex", "state": "pending"}
        with _creating_item(record, git_dir, item):
            os.mkdir(directory)
        dir_fd = open_dir(directory)
        try:
            _write_config(
                dir_fd, ownership.dir_fingerprint(dir_fd), want, record, git_dir
            )
        finally:
            os.close(dir_fd)


def _open_owned(directory: str, item: dict) -> tuple[int, dict]:
    """The directory opened without following a symlink, and its
    fingerprint, if it is still the one recorded. Raises OSError."""
    dir_fd = open_dir(directory)
    fingerprint = ownership.dir_fingerprint(dir_fd)
    if "ino" in item and not ownership.fingerprint_matches(fingerprint, item):
        os.close(dir_fd)
        raise OSError(f"{directory} is no longer the directory the tool made")
    return dir_fd, fingerprint


def check_owned(directory: str, item: dict) -> None:
    """Raise OSError unless the directory is still the one recorded, right
    before moving something out of it by path."""
    os.close(_open_owned(directory, item)[0])


def _read_config(dir_fd: int) -> bytes | None:
    try:
        fd = os.open(conn.CODEX_CONFIG, os.O_RDONLY | os.O_NOFOLLOW, dir_fd=dir_fd)
    except FileNotFoundError:
        return None
    with os.fdopen(fd, "rb") as f:
        return f.read()


def write_codex_config(
    directory: str,
    item: dict,
    state: str,
    want: bytes,
    record: dict,
    git_dir: str,
    *,
    read: bytes | None = None,
    written: Callable[[], None] | None = None,
) -> None:
    """Write the tool's config.toml where `items.codex_config_state` found
    state, once a changed file is moved out, and record it. It works inside
    the directory opened without following a symlink, and only if that is
    still the one recorded. The tool's own earlier content, which read
    holds, goes, but only if it is still there unchanged; someone may also
    have removed it since. `written` runs once the file is written, before
    it is recorded. Raises OSError."""
    with deadline.held():
        dir_fd, fingerprint = _open_owned(directory, item)
        try:
            if state == items.STALE:
                current = _read_config(dir_fd)
                if current is not None and current != read:
                    raise OSError(
                        f"{os.path.join(directory, conn.CODEX_CONFIG)} changed since it was read"
                    )
                with contextlib.suppress(FileNotFoundError):
                    os.unlink(conn.CODEX_CONFIG, dir_fd=dir_fd)
            _write_config(dir_fd, fingerprint, want, record, git_dir, written)
        finally:
            os.close(dir_fd)


class MoveError(Exception):
    """The file itself could not be moved."""


def move_aside(
    src: str, store: str, common_dir: str, git_dir: str, common: dict
) -> str | None:
    """Move foreign content and record its destination for unlink.

    Return None if the state directory is unusable. Report failures after
    the move separately from a MoveError raised by the move itself.
    """
    if not conn.state_usable(store):
        return None
    try:
        parts = [conn.clone_id(common_dir), conn.worktree_id(git_dir, common_dir)]
        dest = conn.move_aside(src, store, parts)
    except OSError as e:
        raise MoveError(str(e)) from e
    common.setdefault("moved", []).append(dest)
    ownership.save(common_dir, common)
    return dest
