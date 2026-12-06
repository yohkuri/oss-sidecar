"""Ownership records and the clone-wide lock.

Each worktree keeps `oss-sidecar/owned.json` in its Git directory, listing
the items the tool created there. Entries in shared files, and the sidecar's
real path that `link` verified, go in the same file under the common Git
directory; in the main worktree the two are one file. See "Ownership" in
docs/design.md.
"""

from __future__ import annotations

import contextlib
import fcntl
import hashlib
import json
import os
import re
import stat
import tempfile
import time
from collections.abc import Generator

from . import git

RECORD_DIR = "oss-sidecar"
RECORD_FILE = "owned.json"
LOCK_FILE = "lock"
RECORD_VERSION = 1
_SHA256 = re.compile(r"[0-9a-f]{64}")


class RecordError(Exception):
    """An ownership record that cannot be read."""


def record_path(git_dir: str) -> str:
    return os.path.join(git_dir, RECORD_DIR, RECORD_FILE)


def empty() -> dict:
    return {"version": RECORD_VERSION, "items": []}


def load(git_dir: str) -> dict:
    path = record_path(git_dir)
    try:
        with open(path, encoding="utf-8") as f:
            data = json.load(f)
    except FileNotFoundError, NotADirectoryError:
        return empty()
    except (OSError, ValueError) as e:  # ValueError covers JSON and UTF-8 errors
        raise RecordError(f"{path}: {e}") from None
    problem = _shape_problem(data)
    if problem:
        raise RecordError(f"{path}: {problem}")
    return data


def _shape_problem(data: object) -> str | None:
    """Why data is not an ownership record this version can use, or None.
    Fills in an absent items list."""
    if not isinstance(data, dict):
        return "not an ownership record"
    version = data.get("version", RECORD_VERSION)
    if not isinstance(version, int) or isinstance(version, bool) or version < 1:
        return "not an ownership record"
    if version > RECORD_VERSION:
        return f"record version {version} is newer than this tool supports; upgrade oss-sidecar"
    items = data.setdefault("items", [])
    if not isinstance(items, list) or not all(_valid_item(i) for i in items):
        return "items is not a list of entries with a path"
    shared = data.get("shared", [])
    if not isinstance(shared, list) or not all(_valid_shared(e) for e in shared):
        return "shared is not a list of entries with an id"
    if "store" in data and not isinstance(data["store"], str):
        return "store is not a path"
    moved = data.get("moved", [])
    if not isinstance(moved, list) or not all(isinstance(m, str) for m in moved):
        return "moved is not a list of paths"
    return None


def _strings(entry: dict, *keys: str) -> bool:
    """Whether each of keys that entry holds is a string."""
    return all(isinstance(entry[k], str) for k in keys if k in entry)


def _string_list(value: object) -> bool:
    return isinstance(value, list) and all(isinstance(v, str) for v in value)


def _valid_item(item: object) -> bool:
    return (
        isinstance(item, dict)
        and isinstance(item.get("path"), str)
        and _strings(item, "kind", "state", "target", "previous", "sha256")
    )


def _valid_shared(entry: object) -> bool:
    if not (
        isinstance(entry, dict)
        and isinstance(entry.get("id"), str)
        and _strings(entry, "kind", "file", "git_dir", "rel")
    ):
        return False
    if "patterns" in entry and not _string_list(entry["patterns"]):
        return False
    added = entry.get("added", {})
    return isinstance(added, dict) and all(_string_list(v) for v in added.values())


def is_empty(data: dict) -> bool:
    return not (data.get("items") or data.get("shared") or data.get("store"))


def save(git_dir: str, data: dict) -> None:
    """Write the record by one rename, or delete it when nothing is left."""
    path = record_path(git_dir)
    if is_empty(data):
        with contextlib.suppress(FileNotFoundError):
            os.unlink(path)
        return
    os.makedirs(os.path.dirname(path), exist_ok=True)
    write_atomic(path, (json.dumps(data, indent=2, sort_keys=True) + "\n").encode())


def _umask() -> int:
    mask = os.umask(0)
    os.umask(mask)
    return mask


def write_atomic(path: str, content: bytes) -> None:
    """Replace path by one rename, keeping its mode. A symlink is written
    through, so the link itself stays."""
    if os.path.islink(path):
        real = os.path.realpath(path)
        if not os.path.isdir(os.path.dirname(real)):
            raise FileNotFoundError(
                f"{path} is a symlink to {real}, whose directory does not exist"
            )
        path = real
    try:
        mode = stat.S_IMODE(os.stat(path).st_mode)
    except FileNotFoundError:
        mode = 0o666 & ~_umask()
    directory = os.path.dirname(path)
    fd, tmp = tempfile.mkstemp(dir=directory, prefix=".oss-sidecar-", suffix=".tmp")
    try:
        with os.fdopen(fd, "wb") as f:
            f.write(content)
        os.chmod(tmp, mode)
        os.replace(tmp, path)
    except BaseException:
        with contextlib.suppress(FileNotFoundError):
            os.unlink(tmp)
        raise


class LockBusy(Exception):
    """The lock stayed taken for as long as the caller would wait."""


@contextlib.contextmanager
def lock(common_dir: str, wait: float | None = None) -> Generator[None]:
    """An flock on `oss-sidecar/lock` in the common Git directory. The file is never deleted.
    Git lookups under it are answered anew (`git.fresh_answers`). With wait,
    raises LockBusy when the lock is still taken after that many seconds."""
    directory = os.path.join(common_dir, RECORD_DIR)
    os.makedirs(directory, exist_ok=True)
    path = os.path.join(directory, LOCK_FILE)
    fd = os.open(path, os.O_RDWR | os.O_CREAT, 0o644)
    try:
        if wait is None:
            fcntl.flock(fd, fcntl.LOCK_EX)
        else:
            end = time.monotonic() + wait
            while True:
                try:
                    fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
                    break
                except BlockingIOError:
                    left = end - time.monotonic()
                    if left <= 0:
                        raise LockBusy(path) from None
                    time.sleep(min(0.02, left))
        with git.fresh_answers():
            yield
    finally:
        os.close(fd)


def find_item(data: dict, path: str) -> dict | None:
    for item in data["items"]:
        if item.get("path") == path:
            return item
    return None


def put_item(data: dict, item: dict) -> None:
    drop_item(data, item["path"])
    data["items"].append(item)


def drop_item(data: dict, path: str) -> None:
    data["items"] = [i for i in data["items"] if i.get("path") != path]


def find_shared(data: dict, entry_id: str) -> dict | None:
    """A shared-file entry by its id, such as `exclude` or `settings:<git dir>`."""
    for entry in data.get("shared", []):
        if entry.get("id") == entry_id:
            return entry
    return None


def put_shared(data: dict, entry: dict) -> None:
    drop_shared(data, entry["id"])
    data.setdefault("shared", []).append(entry)


def drop_shared(data: dict, entry_id: str) -> None:
    shared = [e for e in data.get("shared", []) if e.get("id") != entry_id]
    if shared:
        data["shared"] = shared
    else:
        data.pop("shared", None)


def sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def valid_sha256(value: object) -> bool:
    return isinstance(value, str) and _SHA256.fullmatch(value) is not None


def sha256_file(path: str) -> str | None:
    try:
        with open(path, "rb") as f:
            return hashlib.file_digest(f, "sha256").hexdigest()
    except OSError:
        return None


def dir_fingerprint(path: str | int) -> dict:
    """The fingerprint of the directory at path, or of the one an open
    descriptor names."""
    st = os.fstat(path) if isinstance(path, int) else os.lstat(path)
    fp = {"dev": st.st_dev, "ino": st.st_ino}
    birth = getattr(st, "st_birthtime", None)
    if birth is not None:
        fp["birth"] = birth
    return fp


def dir_matches(path: str | int, item: dict) -> bool:
    try:
        current = dir_fingerprint(path)
    except OSError:
        return False
    return fingerprint_matches(current, item)


def fingerprint_matches(current: dict, item: dict) -> bool:
    return all(item.get(k) == v for k, v in current.items()) and "ino" in item


def linked_record(common_dir: str, store: str) -> dict | None:
    """The clone's ownership record if link has verified this sidecar."""
    try:
        common = load(common_dir)
    except RecordError:
        return None
    return common if common.get("store") == store else None


def worktree_record(git_dir: str, common_dir: str, common: dict) -> dict:
    """Use the same record object when the worktree shares the clone's file."""
    return common if git.same_path(git_dir, common_dir) else load(git_dir)
