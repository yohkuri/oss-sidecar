"""Filesystem paths shared by hook state and the error log."""

from __future__ import annotations

import contextlib
import os

STATE = ".state"
_DIR_FLAGS = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW


def open_dir(store: str, *parts: str, mode: int | None = 0o777) -> int:
    """A descriptor for store/parts..., following no symlink below the store.
    Missing parts are created with `mode`, or not at all when it is None."""
    fd = os.open(store, _DIR_FLAGS)  # the caller passes the store's real path
    try:
        for part in parts:
            try:
                child = os.open(part, _DIR_FLAGS, dir_fd=fd)
            except FileNotFoundError:
                if mode is None:
                    raise
                with contextlib.suppress(FileExistsError):
                    os.mkdir(part, mode, dir_fd=fd)
                child = os.open(part, _DIR_FLAGS, dir_fd=fd)
            os.close(fd)
            fd = child
    except BaseException:
        os.close(fd)
        raise
    return fd
