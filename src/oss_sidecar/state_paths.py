"""Sidecar filesystem paths and symlink-safe directory access."""

from __future__ import annotations

import contextlib
import os

STATE = ".state"
TRANSLATIONS = "translations"
DIR_FLAGS = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW


def relative_inside(path: str, root: str) -> str | None:
    """A path below root, written with slashes, or None."""
    rel = os.path.relpath(path, root)
    if rel in (os.curdir, os.pardir) or rel.startswith(os.pardir + os.sep):
        return None
    return rel.replace(os.sep, "/")


def open_dir(store: str, *parts: str, mode: int | None = 0o777) -> int:
    """A descriptor for store/parts..., following no symlink below the store.
    Missing parts are created with `mode`, or not at all when it is None."""
    fd = os.open(store, DIR_FLAGS)  # the caller passes the store's real path
    try:
        for part in parts:
            try:
                child = os.open(part, DIR_FLAGS, dir_fd=fd)
            except FileNotFoundError:
                if mode is None:
                    raise
                with contextlib.suppress(FileExistsError):
                    os.mkdir(part, mode, dir_fd=fd)
                child = os.open(part, DIR_FLAGS, dir_fd=fd)
            os.close(fd)
            fd = child
    except BaseException:
        os.close(fd)
        raise
    return fd
