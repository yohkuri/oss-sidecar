"""Sidecar filesystem paths and symlink-safe directory access."""

from __future__ import annotations

import contextlib
import os
import secrets
import stat
from collections.abc import Generator

STATE = ".state"
TRANSLATIONS = "translations"
PRIVATE_DIRS = (STATE, TRANSLATIONS)
DIR_FLAGS = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW


def relative_inside(path: str, root: str) -> str | None:
    """A path below root, written with slashes, or None."""
    rel = os.path.relpath(path, root)
    if rel in (os.curdir, os.pardir) or rel.startswith(os.pardir + os.sep):
        return None
    return rel.replace(os.sep, "/")


def single_component(name: str) -> bool:
    return (
        bool(name)
        and name not in (os.curdir, os.pardir)
        and "/" not in name
        and os.sep not in name
        and "\0" not in name
    )


def path_mode(path: str) -> int:
    """The entry's mode without following a symlink, or 0 if absent."""
    try:
        return os.lstat(path).st_mode
    except FileNotFoundError:
        return 0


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


def open_regular(
    name: str, *, dir_fd: int | None = None, shown: str | None = None
) -> int | None:
    """Open a regular file without following a symlink. Return None if absent."""
    try:
        fd = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=dir_fd)
    except FileNotFoundError:
        return None
    try:
        if not stat.S_ISREG(os.fstat(fd).st_mode):
            raise OSError(f"{shown or name} is not a regular file")
    except BaseException:
        os.close(fd)
        raise
    return fd


@contextlib.contextmanager
def temporary_file(
    dir_fd: int, data: bytes, *, mode: int = 0o666, final_mode: int | None = None
) -> Generator[str]:
    """Write bytes to a new sibling and clean up its name on exit."""
    tmp = f".oss-sidecar-{secrets.token_hex(8)}.tmp"
    fd = os.open(
        tmp, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, mode, dir_fd=dir_fd
    )
    try:
        try:
            with os.fdopen(fd, "wb", closefd=False) as f:
                f.write(data)
            if final_mode is not None:
                os.fchmod(fd, final_mode)
        finally:
            os.close(fd)
        yield tmp
    finally:
        with contextlib.suppress(OSError):
            os.unlink(tmp, dir_fd=dir_fd)
