"""The connection items and the shared files the tool edits.

Items in each worktree: `GEMINI.md` (a symlink to the sidecar's `config.md`)
and `.codex/` (holding only `config.toml`). Shared files: the
`.claude/settings.local.json` Claude Code reads, and a marked block in
`.git/info/exclude`.
"""

from __future__ import annotations

import contextlib
import errno
import json
import os
import secrets
import shutil
import stat
import tempfile
import time
import unicodedata
from collections.abc import Callable, Generator
from dataclasses import dataclass

from . import git
from .ownership import _umask, sha256, write_atomic
from .state_paths import STATE, path_mode

STORE_KEY = "oss-sidecar.store"  # the link, in each clone's local Git config

GEMINI = "GEMINI.md"
CODEX_DIR = ".codex"
CODEX_CONFIG = "config.toml"
SETTINGS = ".claude/settings.local.json"
CODEX_DENY = "Edit(/.codex/**)"
CONFIG_MD = "config.md"
# Antigravity truncates rule files, including config.md through GEMINI.md.
RULE_LIMIT = 24_000  # docs bundled with Antigravity 1.5.18

PATTERNS = {
    GEMINI: "/GEMINI.md",
    CODEX_DIR: "/.codex/",
    SETTINGS: "/.claude/settings.local.json",
}
EXCLUDE_BEGIN = "# >>> oss-sidecar: connection files >>>"
EXCLUDE_END = "# <<< oss-sidecar <<<"


class ConflictError(Exception):
    """A shared file kept changing while the tool edited it."""


def toml_string(value: str) -> str:
    # A JSON string is a valid TOML basic string.
    return json.dumps(value, ensure_ascii=False)


def rule_size_problem(path: str, size: int) -> str | None:
    if size > RULE_LIMIT:
        return f"{path}: {size} bytes; Antigravity reads a rule file only up to {RULE_LIMIT} bytes"
    return None


def codex_config(store: str) -> bytes:
    return (
        f"[sandbox_workspace_write]\nwritable_roots = [{toml_string(store)}]\n".encode()
    )


def folded_name(name: str) -> str:
    return unicodedata.normalize("NFC", name).casefold()


def contains(parent: str, child: str) -> bool:
    """Whether child is parent or below it, compared by file identity.

    Comparing identities rather than spellings also holds on case-insensitive
    file systems. A child that does not exist is judged by its nearest
    existing ancestor.
    """
    try:
        target = os.stat(parent)
    except OSError:
        return False
    path = os.path.realpath(child)
    while True:
        try:
            st = os.stat(path)
            if (st.st_dev, st.st_ino) == (target.st_dev, target.st_ino):
                return True
        except OSError:
            pass
        up = os.path.dirname(path)
        if up == path:
            return False
        path = up


def read_bytes(path: str) -> bytes | None:
    try:
        with open(path, "rb") as f:
            return f.read()
    except FileNotFoundError:
        return None


def replace_if_unchanged(
    path: str, original: bytes | None, content: bytes | None
) -> bool:
    """Replace path by one rename (or delete it when content is None), only if
    it still holds original. Returns False when it changed meanwhile."""
    if read_bytes(path) != original:
        return False
    if content is None:
        with contextlib.suppress(FileNotFoundError):
            os.unlink(path)
    else:
        write_atomic(path, content)
    return True


# --- .git/info/exclude ---------------------------------------------------------


def exclude_path(common_dir: str) -> str:
    return os.path.join(common_dir, "info", "exclude")


@dataclass
class _Exclude:
    """info/exclude split around the marked block. Lines keep their own
    endings, and bytes that are not UTF-8 survive a round trip."""

    before: list[str]
    block: list[str] | None  # None when there are no markers
    after: list[str]
    eol: str
    final_newline: bool

    @classmethod
    def parse(cls, data: bytes | None) -> _Exclude:
        text = data.decode("utf-8", "surrogateescape") if data else ""
        lines = text.split("\n")
        final_newline = bool(lines) and lines[-1] == ""
        if final_newline:
            lines.pop()
        eol = "\r\n" if any(line.endswith("\r") for line in lines) else "\n"
        bare = [line.removesuffix("\r") for line in lines]
        if EXCLUDE_BEGIN not in bare:
            return cls(lines, None, [], eol, final_newline)
        start = bare.index(EXCLUDE_BEGIN)
        end = (
            bare.index(EXCLUDE_END, start + 1)
            if EXCLUDE_END in bare[start + 1 :]
            else len(lines)
        )
        return cls(
            lines[:start], bare[start + 1 : end], lines[end + 1 :], eol, final_newline
        )

    def render(self, block: list[str] | None) -> bytes:
        cr = "\r" if self.eol == "\r\n" else ""
        middle = (
            []
            if block is None
            else [f"{line}{cr}" for line in (EXCLUDE_BEGIN, *block, EXCLUDE_END)]
        )
        lines = self.before + middle + self.after
        if not lines:
            return b""
        text = "\n".join(lines) + ("\n" if self.final_newline or middle else "")
        return text.encode("utf-8", "surrogateescape")


def read_exclude_block(common_dir: str) -> list[str]:
    return _Exclude.parse(read_bytes(exclude_path(common_dir))).block or []


def _edit_exclude(
    common_dir: str, change: Callable[[_Exclude], list[str] | None]
) -> None:
    path = exclude_path(common_dir)
    for _ in range(5):
        original = read_bytes(path)
        parsed = _Exclude.parse(original)
        content = parsed.render(change(parsed))
        if content == (original or b""):
            return
        os.makedirs(os.path.dirname(path), exist_ok=True)
        if replace_if_unchanged(path, original, content):
            return
    raise ConflictError(f"{path}: kept changing while the tool edited it")


def edit_exclude_block(
    common_dir: str, change: Callable[[list[str]], list[str]]
) -> None:
    """Rewrite the marked block from its latest content; an empty block removes
    the markers too. Lines outside the block are kept byte for byte."""

    def apply(parsed: _Exclude) -> list[str] | None:
        if parsed.block is None:
            return change([]) or None
        return change(list(parsed.block)) or None

    _edit_exclude(common_dir, apply)


def hand_over_exclude_block(common_dir: str) -> None:
    """Drop the markers but keep the lines inside them, which then belong to you."""

    def apply(parsed: _Exclude) -> None:
        if parsed.block is not None:
            cr = "\r" if parsed.eol == "\r\n" else ""
            parsed.before = parsed.before + [f"{line}{cr}" for line in parsed.block]

    _edit_exclude(common_dir, apply)


# --- .claude/settings.local.json ------------------------------------------------


class SettingsError(Exception):
    pass


_SETTINGS_NAME = os.path.basename(SETTINGS)


@contextlib.contextmanager
def _claude_dir(root: str) -> Generator[int | None]:
    """root's .claude, opened once without following a symlink, so that what
    the tool checked there is what it reads and replaces: a .claude or a file
    swapped for a symlink afterwards makes the tool stop instead of reaching
    another file. None when .claude does not exist. Raises SettingsError."""
    path = os.path.join(root, os.path.dirname(SETTINGS))
    try:
        fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC)
    except FileNotFoundError:
        fd = None
    except OSError as e:
        if e.errno not in (errno.ELOOP, errno.ENOTDIR):
            raise
        raise SettingsError(
            f"{path}: a symlink or not a directory now; left alone"
        ) from None
    try:
        yield fd
    finally:
        if fd is not None:
            os.close(fd)


def _read_settings(dir_fd: int | None, path: str) -> bytes | None:
    """The settings file in dir_fd, read without following a symlink; None
    when it does not exist. Raises SettingsError for anything but a regular
    file."""
    if dir_fd is None:
        return None
    flags = os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_CLOEXEC
    try:
        fd = os.open(_SETTINGS_NAME, flags, dir_fd=dir_fd)
    except FileNotFoundError:
        return None
    except OSError as e:
        if e.errno != errno.ELOOP:
            raise
        raise SettingsError(f"{path}: a symlink now; left alone") from None
    with os.fdopen(fd, "rb") as f:
        if not stat.S_ISREG(os.fstat(f.fileno()).st_mode):
            raise SettingsError(f"{path}: not a regular file now; left alone")
        return f.read()


def _replace_settings(
    dir_fd: int | None, path: str, original: bytes | None, content: bytes | None
) -> bool:
    """Replace the settings file in dir_fd by one rename there, keeping its
    mode, or delete it when content is None, only if it still holds original.
    Returns False when it changed meanwhile."""
    if _read_settings(dir_fd, path) != original:
        return False
    if dir_fd is None:
        if content is None:
            return True
        raise SettingsError(f"{os.path.dirname(path)}: does not exist now")
    if content is None:
        with contextlib.suppress(FileNotFoundError):
            os.unlink(_SETTINGS_NAME, dir_fd=dir_fd)
        return True
    try:
        st = os.stat(_SETTINGS_NAME, dir_fd=dir_fd, follow_symlinks=False)
        mode = stat.S_IMODE(st.st_mode)
    except FileNotFoundError:
        mode = 0o666 & ~_umask()
    tmp = f".oss-sidecar-{secrets.token_hex(6)}.tmp"
    flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW | os.O_CLOEXEC
    fd = os.open(tmp, flags, 0o600, dir_fd=dir_fd)
    try:
        with os.fdopen(fd, "wb") as f:
            f.write(content)
            os.fchmod(f.fileno(), mode)
        os.rename(tmp, _SETTINGS_NAME, src_dir_fd=dir_fd, dst_dir_fd=dir_fd)
    except BaseException:
        with contextlib.suppress(FileNotFoundError):
            os.unlink(tmp, dir_fd=dir_fd)
        raise
    return True


def settings_per_worktree(main: str) -> bool:
    """Whether Claude Code keeps settings.local.json per working directory.

    Since 2.1.211 it is the main checkout's root. When that root is the home
    directory, or the root, its .git or its .claude is not owned by you, each
    working directory keeps its own (docs).
    """
    if git.same_path(main, os.path.expanduser("~")):
        return True
    for sub in ("", ".git", ".claude"):
        with contextlib.suppress(FileNotFoundError):
            if os.lstat(os.path.join(main, sub)).st_uid != os.getuid():
                return True
    return False


def _settings_objects(
    path: str, original: bytes | None, *, shape_error: str | None = None
) -> tuple[dict, dict]:
    try:
        data = json.loads(original) if original and original.strip() else {}
    except (json.JSONDecodeError, UnicodeDecodeError) as e:
        raise SettingsError(f"{path}: invalid JSON: {e}") from None
    if not isinstance(data, dict):
        raise SettingsError(f"{path}: {shape_error or 'not a JSON object'}")
    perms = data.get("permissions", {})
    if not isinstance(perms, dict):
        raise SettingsError(f"{path}: {shape_error or 'permissions is not an object'}")
    return data, perms


def merge_settings(
    root: str,
    add: dict[str, list[str]],
    remove: dict[str, list[str]],
    *,
    delete_if_empty: bool = False,
    write: bool = True,
) -> tuple[bool, dict[str, list[str]], dict[str, list[str]], bool]:
    """Merge the tool's entries into root's settings.local.json, keeping every
    other key.

    Only a list the tool emptied by removing its own entries, and a
    permissions object that became empty that way, are dropped. Returns
    (existed, added, removed, deleted). The file is replaced by one rename,
    and only if it still holds the bytes read; otherwise the merge starts over.
    Neither .claude nor the file is followed if it is a symlink (`_claude_dir`).
    With write=False it only says what it would do.
    """
    path = os.path.join(root, SETTINGS)
    with _claude_dir(root) as dir_fd:
        return _merge_settings(
            dir_fd, path, add, remove, delete_if_empty=delete_if_empty, write=write
        )


def _merge_settings(
    dir_fd: int | None,
    path: str,
    add: dict[str, list[str]],
    remove: dict[str, list[str]],
    *,
    delete_if_empty: bool,
    write: bool,
) -> tuple[bool, dict[str, list[str]], dict[str, list[str]], bool]:
    for _ in range(5):
        original = _read_settings(dir_fd, path)
        data, perms = _settings_objects(path, original)
        for key in set(add) | set(remove):
            if key in perms and not isinstance(perms[key], list):
                raise SettingsError(f"{path}: permissions.{key} is not a list")
        added: dict[str, list[str]] = {}
        removed: dict[str, list[str]] = {}
        for key, values in remove.items():
            current = perms.get(key)
            if not current:
                continue
            kept = [v for v in current if v not in values]
            if len(kept) != len(current):
                removed[key] = [v for v in values if v in current]
                if kept:
                    perms[key] = kept
                else:
                    del perms[key]
        for key, values in add.items():
            current = perms.get(key, [])
            new = [v for v in values if v not in current]
            if new:
                perms[key] = [*current, *new]
                added[key] = new
        if perms:
            data["permissions"] = perms
        elif removed:
            del data["permissions"]
        deleted = delete_if_empty and not data and original is not None
        result = (original is not None, added, removed, deleted)
        if not write or not (added or removed or deleted):
            return result
        content = (
            None
            if deleted
            else (json.dumps(data, indent=2, ensure_ascii=False) + "\n").encode()
        )
        if _replace_settings(dir_fd, path, original, content):
            return result
    raise SettingsError(f"{path}: kept changing while the tool edited it")


def settings_missing(root: str, wanted: dict[str, list[str]]) -> dict[str, list[str]]:
    """The wanted entries root's settings.local.json does not hold yet, read
    as `merge_settings` reads it. Raises SettingsError."""
    path = os.path.join(root, SETTINGS)
    with _claude_dir(root) as dir_fd:
        original = _read_settings(dir_fd, path)
    _, perms = _settings_objects(
        path, original, shape_error="not a JSON object with a permissions object"
    )
    missing = {}
    for key, values in wanted.items():
        current = perms.get(key, [])
        if not isinstance(current, list):
            raise SettingsError(f"{path}: permissions.{key} is not a list")
        new = [v for v in values if v not in current]
        if new:
            missing[key] = new
    return missing


# --- moving content aside -------------------------------------------------------


def clone_id(common_dir: str) -> str:
    return sha256(os.path.realpath(common_dir).encode())[:16]


def worktree_id(git_dir: str, common_dir: str) -> str:
    if git.same_path(git_dir, common_dir):
        return "main"
    return os.path.basename(git_dir.rstrip(os.sep))


def _ensure_real_dir(path: str) -> None:
    try:
        st = os.lstat(path)
    except FileNotFoundError:
        os.mkdir(path, 0o700)
        st = os.lstat(path)
    if not stat.S_ISDIR(st.st_mode):
        raise OSError(f"{path} is not a directory")


def state_usable(store: str) -> bool:
    """Whether the sidecar's .state/ may take what hooks log and what link
    moves aside: ignored and untracked there, and a real directory if it exists."""
    return private_dir_usable(store, STATE)


def private_dir_usable(store: str, name: str) -> bool:
    """Whether a sidecar directory is ignored, untracked and real if it exists."""
    return name in usable_private_dirs(store, [name])


def usable_private_dirs(store: str, names: list[str]) -> set[str]:
    """The ignored, untracked names that are absent or real directories."""
    directories = []
    for name in names:
        mode = path_mode(os.path.join(store, name))
        if not mode or stat.S_ISDIR(mode):
            directories.append(name + "/")
    ignored = [name.rstrip("/") for name in git.ignored_among(store, directories)]
    return set(ignored) - git.tracked_among(store, ignored)


def settings_path_problem(root: str) -> tuple[str, str] | None:
    """Why the tool neither reads nor writes the worktree's settings file:
    (state, message), or None."""
    path = os.path.join(root, SETTINGS)
    claude_dir = os.path.dirname(path)
    if os.path.islink(claude_dir):
        return (
            "skipped",
            f"{claude_dir} is a symlink; Claude Code holds its rules until you trust the folder, and the tool does not go through it",
        )
    if os.path.lexists(claude_dir) and not os.path.isdir(claude_dir):
        return "foreign", f"{claude_dir} is not a directory; left alone"
    if os.path.islink(path) or os.path.lexists(path) and not os.path.isfile(path):
        return (
            "skipped",
            f"{path} is not a regular file; the tool does not go through it",
        )
    return None


def move_aside(src: str, store: str, parts: list[str]) -> str:
    """Move src into a new directory under the sidecar's .state/, never
    overwriting and never following a symlinked parent. Returns the new path.

    The caller checks state_usable.
    """
    path = store
    for part in (STATE, "moved", *parts):
        path = os.path.join(path, part)
        _ensure_real_dir(path)
    dest_dir = tempfile.mkdtemp(dir=path, prefix=time.strftime("%Y%m%dT%H%M%S-"))
    dest = os.path.join(dest_dir, os.path.basename(src))
    shutil.move(src, dest)  # copies and removes across file systems
    return dest
