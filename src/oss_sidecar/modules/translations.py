"""Translations of the public Markdown documents, one set per branch.

A set is `translations/<name>/` in the sidecar, with `<name>` derived from
the branch's full ref as for handoff notes. Its `.record.json` holds the
ref and, for each translation, the SHA-256 of the source it was made for,
that of the translation itself, and the `lang` and `suffix` it was made
with. `translations/` is ignored in the sidecar, so all of it stays on each
machine. Files in the sets and in the worktree are reached through no
symlink, and moved, replaced and removed through open directories. See
"translations" under Modules in docs/design.md.
"""

from __future__ import annotations

import contextlib
import errno
import fcntl
import hashlib
import json
import os
import posixpath
import secrets
import shlex
import stat
import sys
import time
import unicodedata
from collections import Counter, defaultdict
from collections.abc import Callable, Generator, Iterable, Iterator
from dataclasses import dataclass, field
from functools import cached_property

from .. import git, markdown
from ..connection import folded_name, private_dir_usable, state_usable
from ..manifest import valid_suffix
from ..ownership import sha256, valid_sha256
from ..report import Report
from ..state_paths import (
    DIR_FLAGS,
    STATE,
    TRANSLATIONS,
    open_dir,
    open_regular,
    relative_inside,
    temporary_file,
)
from . import handoff

DIR = TRANSLATIONS
RECORD = ".record.json"
RECORD_VERSION = 1
UNTRANSLATED = ".untranslated"
LOCK = "translations.lock"
_DIGEST_FIELDS = ("source_sha256", "translation_sha256")
_FIELDS = frozenset((*_DIGEST_FIELDS, "lang", "suffix"))

MATCHING, MISSING, STALE, MODIFIED, EXCLUDED, UNPLACEABLE, UNREADABLE = (
    "matching",
    "missing",
    "stale",
    "modified",
    "excluded",
    "unplaceable",
    "unreadable",
)
NEEDS_WORK = (MISSING, STALE, MODIFIED, UNPLACEABLE)


class TranslationError(Exception):
    """A `tr` command refuses."""


def _parts(path: str) -> list[str]:
    return path.split("/")


def _encodes(text: str, errors: str) -> bool:
    try:
        text.encode("utf-8", errors)
    except UnicodeEncodeError:
        return False
    return True


def valid_path(path: object) -> bool:
    """A relative path of plain names, ending in `.md`, as `git ls-files` lists
    them: one that names a file, bytes that are not UTF-8 included."""
    return (
        isinstance(path, str)
        and path.endswith(".md")
        and "\0" not in path
        and all(part not in ("", ".", "..") for part in _parts(path))
        and _encodes(path, "surrogateescape")
    )


# --- files reached through no symlink ------------------------------------------------


def _open_file(root: str, *parts: str) -> int | None:
    """A descriptor for a regular file reached through no symlink, or None
    if it is missing. Raises OSError when something else is in the way."""
    try:
        dir_fd = open_dir(root, *parts[:-1], mode=None)
        try:
            return open_regular(
                parts[-1], dir_fd=dir_fd, shown=os.path.join(root, *parts)
            )
        finally:
            os.close(dir_fd)
    except FileNotFoundError:
        return None


def _read(root: str, *parts: str) -> bytes | None:
    """The bytes of the regular file, or None when nothing is there. Raises
    OSError when something else is."""
    fd = _open_file(root, *parts)
    if fd is None:
        return None
    with open(fd, "rb") as f:
        return f.read()


def _digest(root: str, *parts: str) -> str | None:
    fd = _open_file(root, *parts)
    if fd is None:
        return None
    with open(fd, "rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def _lstat(root: str, *parts: str) -> os.stat_result | None:
    """What is at the path, reached through no symlink; None when nothing is."""
    try:
        dir_fd = open_dir(root, *parts[:-1], mode=None)
        try:
            return os.stat(parts[-1], dir_fd=dir_fd, follow_symlinks=False)
        finally:
            os.close(dir_fd)
    except OSError:
        return None


def _settled_digest(root: str, *parts: str) -> str | None:
    """The SHA-256 of the regular file, only when the path still names the
    file hashed and it did not change meanwhile; else None."""
    try:
        fd = _open_file(root, *parts)
    except OSError:
        return None
    if fd is None:
        return None
    with open(fd, "rb") as f:
        before = os.fstat(fd)
        digest = hashlib.file_digest(f, "sha256").hexdigest()
        after = os.fstat(fd)
    now = _lstat(root, *parts)
    same = (before.st_size, before.st_mtime_ns, before.st_ctime_ns) == (
        after.st_size,
        after.st_mtime_ns,
        after.st_ctime_ns,
    )
    return digest if same and now is not None and os.path.samestat(now, after) else None


def read_source(worktree: str, source: str) -> bytes | None:
    return _read(worktree, *_parts(source))


def _read_in(store: str, set_name: str, path: str) -> bytes | None:
    return _read(store, DIR, set_name, *_parts(path))


def _digest_in(store: str, set_name: str, path: str) -> str | None:
    """The SHA-256 of the file in the set, or None when nothing is there.
    Raises OSError when something else is."""
    return _digest(store, DIR, set_name, *_parts(path))


def _mode_of(dir_fd: int, name: str) -> int:
    try:
        return stat.S_IMODE(os.stat(name, dir_fd=dir_fd, follow_symlinks=False).st_mode)
    except FileNotFoundError:
        mask = os.umask(0)
        os.umask(mask)
        return 0o666 & ~mask


@contextlib.contextmanager
def _temporary(
    store: str, set_name: str, path: str, data: bytes, mode: int | None = None
) -> Generator[tuple[int, str, str]]:
    parts = _parts(path)
    name = parts[-1]
    dir_fd = open_dir(store, DIR, set_name, *parts[:-1])
    try:
        mode = _mode_of(dir_fd, name) if mode is None else mode
        with temporary_file(dir_fd, data, mode=0o600, final_mode=mode) as tmp:
            yield dir_fd, tmp, name
    finally:
        os.close(dir_fd)


def _replace_in(store: str, set_name: str, path: str, data: bytes) -> None:
    """Replace the file at path in the set by one rename, keeping its mode,
    creating the directories it needs."""
    with _temporary(store, set_name, path, data) as (dir_fd, tmp, name):
        os.replace(tmp, name, src_dir_fd=dir_fd, dst_dir_fd=dir_fd)


def _create_in(
    store: str, set_name: str, path: str, data: bytes, mode: int | None = None
) -> None:
    """Place a new file at path in the set, creating the directories it
    needs. Raises FileExistsError when something is there already."""
    with _temporary(store, set_name, path, data, mode) as (dir_fd, tmp, name):
        os.link(tmp, name, src_dir_fd=dir_fd, dst_dir_fd=dir_fd, follow_symlinks=False)


@dataclass
class _Aside:
    """A file moved from a set into `.state/moved/translations/<set>/<dir>/`."""

    store: str
    set_name: str
    path: str  # where it was, in the set
    dir_parts: list[str]  # below the store

    @property
    def name(self) -> str:
        return _parts(self.path)[-1]

    def shown(self) -> str:
        return os.path.join(self.store, *self.dir_parts, self.name)

    def digest(self) -> str | None:
        try:
            return _digest(self.store, *self.dir_parts, self.name)
        except OSError:
            return None

    def delete(self, digest: str) -> str | None:
        """Delete the moved file if it is still the one with this digest;
        else keep it and say where."""
        if self.digest() != digest:
            return f"it changed after it was moved aside, and is kept at {self.shown()}"
        dir_fd = open_dir(self.store, *self.dir_parts, mode=None)
        try:
            os.unlink(self.name, dir_fd=dir_fd)
        finally:
            os.close(dir_fd)
        with contextlib.suppress(OSError):
            self.delete_dir()
        return None

    def changed_since(self, digest: str) -> str | None:
        """If the moved file differs, restore it or say where it is kept."""
        if self.digest() == digest:
            return None
        return "" if self.restore() else f"; it is kept at {self.shown()}"

    def restore(self) -> bool:
        """Put the file back where it was, unless something is there now."""
        try:
            back = open_dir(self.store, DIR, self.set_name, *_parts(self.path)[:-1])
            try:
                held = open_dir(self.store, *self.dir_parts, mode=None)
                try:
                    os.link(
                        self.name,
                        self.name,
                        src_dir_fd=held,
                        dst_dir_fd=back,
                        follow_symlinks=False,
                    )
                    os.unlink(self.name, dir_fd=held)
                finally:
                    os.close(held)
            finally:
                os.close(back)
            with contextlib.suppress(OSError):
                self.delete_dir()
            return True
        except OSError:
            return False

    def delete_dir(self) -> None:
        dir_fd = open_dir(self.store, *self.dir_parts[:-1], mode=None)
        try:
            os.rmdir(self.dir_parts[-1], dir_fd=dir_fd)
        finally:
            os.close(dir_fd)


def _move_aside(store: str, set_name: str, path: str) -> _Aside:
    """Move the file at path in the set into a new directory under `.state/`
    by one rename. Raises OSError when it cannot, as across file systems;
    the file then stays."""
    parts = _parts(path)
    base = [STATE, "moved", DIR, set_name]
    parent = open_dir(store, *base, mode=0o700)
    try:
        held = f"{time.strftime('%Y%m%dT%H%M%S')}-{secrets.token_hex(4)}"
        os.mkdir(held, 0o700, dir_fd=parent)
        try:
            destination = os.open(held, DIR_FLAGS, dir_fd=parent)
            try:
                source = open_dir(store, DIR, set_name, *parts[:-1], mode=None)
                try:
                    os.rename(
                        parts[-1], parts[-1], src_dir_fd=source, dst_dir_fd=destination
                    )
                finally:
                    os.close(source)
            finally:
                os.close(destination)
        except BaseException:
            with contextlib.suppress(OSError):
                os.rmdir(held, dir_fd=parent)
            raise
    finally:
        os.close(parent)
    return _Aside(store, set_name, path, [*base, held])


def _scan(dir_fd: int, prefix: str, files: list[str], odd: list[str]) -> None:
    with os.scandir(dir_fd) as entries:
        for entry in sorted(entries, key=lambda e: e.name):
            path = f"{prefix}{entry.name}"
            try:
                if entry.is_dir(follow_symlinks=False):
                    child = os.open(entry.name, DIR_FLAGS, dir_fd=dir_fd)
                    try:
                        _scan(child, f"{path}/", files, odd)
                    finally:
                        os.close(child)
                elif entry.is_file(follow_symlinks=False):
                    files.append(path)
                else:
                    odd.append(path)
            except OSError:
                odd.append(path)


def _contents(store: str, set_name: str) -> tuple[list[str], list[str]]:
    """The regular files of the set, the record left out, and whatever else
    is there or could not be read, as paths from its root."""
    files: list[str] = []
    odd: list[str] = []
    dir_fd = open_dir(store, DIR, set_name, mode=None)
    try:
        _scan(dir_fd, "", files, odd)
    finally:
        os.close(dir_fd)
    return [f for f in files if f != RECORD], odd


def _empty(dir_fd: int) -> bool:
    """Remove the empty directories below; whether the directory is empty then."""
    empty = True
    for name in os.listdir(dir_fd):
        if stat.S_ISDIR(os.stat(name, dir_fd=dir_fd, follow_symlinks=False).st_mode):
            child = os.open(name, DIR_FLAGS, dir_fd=dir_fd)
            try:
                gone = _empty(child)
            finally:
                os.close(child)
            if gone:
                with contextlib.suppress(OSError):
                    os.rmdir(name, dir_fd=dir_fd)
                    continue
        empty = False
    return empty


def _remove_set(store: str, set_name: str) -> bool:
    """Remove the set's record and its empty directories, then the set if it is empty."""
    parent = open_dir(store, DIR, mode=None)
    try:
        dir_fd = os.open(set_name, DIR_FLAGS, dir_fd=parent)
        try:
            with contextlib.suppress(FileNotFoundError):
                os.unlink(RECORD, dir_fd=dir_fd)
            empty = _empty(dir_fd)
        finally:
            os.close(dir_fd)
        if empty:
            os.rmdir(set_name, dir_fd=parent)
        return empty
    finally:
        os.close(parent)


# --- the public documents ---------------------------------------------------------


def sources(worktree: str) -> list[str]:
    """The worktree's public Markdown documents, tracked or not yet added,
    as paths from its root: regular files reached through no symlink, left
    unread."""
    return _public_sources(worktree, _source_names(worktree))


def _source_names(worktree: str) -> Iterator[str]:
    names = git.ls_files(
        worktree, "--cached", "--others", "--exclude-standard", "--", "*.md"
    )
    # unmerged paths are listed per stage
    return (name for name in dict.fromkeys(names) if valid_path(name))


def _public_sources(worktree: str, names: Iterable[str]) -> list[str]:
    found = []
    for name in names:
        try:
            fd = _open_file(worktree, *_parts(name))
        except OSError as e:
            # A symlink, or one in the way, or no regular file: not a document.
            # Anything else, such as no permission, is one that cannot be read.
            if e.errno not in (None, errno.ELOOP, errno.ENOTDIR, errno.EMLINK):
                found.append(name)
            continue
        if fd is not None:
            os.close(fd)
            found.append(name)
    return found


def untranslated(store: str) -> set[str]:
    """The paths `.untranslated` lists, relative to the checkout's root.
    Raises OSError when it cannot be read."""
    try:
        with open(os.path.join(store, UNTRANSLATED), "rb") as f:
            lines = (
                raw.decode("utf-8", "surrogateescape").strip(" \t\r\n") for raw in f
            )
            return {
                posixpath.normpath(line)
                for line in lines
                if line and not line.startswith("#")
            }
    except FileNotFoundError:
        return set()


def translation_name(source: str, suffix: str) -> str:
    """The translation's path in a set: the source's, with the suffix before `.md`."""
    return source.removesuffix(".md") + suffix + ".md"


def name_key(store: str) -> Callable[[str], str]:
    """A path as the sidecar's file system compares names: folding case where
    Git found it case-insensitive, and Unicode normalization on macOS too."""
    if git.ignore_case(store):
        return folded_name
    if sys.platform == "darwin":
        return lambda path: unicodedata.normalize("NFC", path)
    return lambda path: path


def _name_max(store: str) -> int:
    try:
        limit = os.pathconf(store, "PC_NAME_MAX")
    except OSError, ValueError:
        return 255
    return limit if limit and limit > 0 else 255


def unplaceable(store: str, docs: Iterable[str], suffix: str) -> dict[str, str]:
    """Why a document's translation cannot be placed in a set: it would meet
    another translation, or the record, as the sidecar's file system compares
    names; it needs a directory where one of those is; or its name is too long."""
    return _placement_problems(store, docs, suffix, name_key(store))


def _placement_problems(
    store: str, docs: Iterable[str], suffix: str, key: Callable[[str], str]
) -> dict[str, str]:
    targets = {doc: translation_name(doc, suffix) for doc in docs}
    # a set's file -> its document, None for the record
    files: dict[str, str | None] = {key(RECORD): None}
    reasons: dict[str, str] = {}
    for doc, target in targets.items():
        other = files.setdefault(key(target), doc)
        assert other is not None  # a translation ends in .md, the record does not
        if other != doc:
            reasons[doc] = f"its translation {target} would meet that of {other}"
            reasons.setdefault(other, f"its translation would meet that of {doc}")
    limit = _name_max(store)
    for doc, target in targets.items():
        parts = _parts(target)
        for end in range(1, len(parts)):
            directory = "/".join(parts[:end])
            if (k := key(directory)) in files:
                held = (
                    "the record"
                    if files[k] is None
                    else f"the translation of {files[k]}"
                )
                reasons.setdefault(
                    doc,
                    f"its translation needs a directory {directory}/ where {held} is",
                )
        if len(os.fsencode(parts[-1])) > limit:
            reasons.setdefault(
                doc,
                f"its translation's name, {parts[-1]}, is longer than {limit} bytes",
            )
    return reasons


# --- sets and records ----------------------------------------------------------------


def set_names(store: str) -> list[str]:
    """The sets in `translations/`, in byte order of their names. Raises
    OSError when `translations/` cannot be read or is no directory."""
    try:
        dir_fd = open_dir(store, DIR, mode=None)
    except FileNotFoundError:
        return []
    try:
        with os.scandir(dir_fd) as entries:
            names = [
                e.name
                for e in entries
                if not e.name.startswith(".") and e.is_dir(follow_symlinks=False)
            ]
    finally:
        os.close(dir_fd)
    return sorted(names, key=os.fsencode)


def _aliases(store: str, names: list[str], own: str) -> list[str]:
    """The listed names that are the own set's directory under another spelling."""
    try:
        here = os.stat(os.path.join(store, DIR, own), follow_symlinks=False)
    except OSError:
        return []
    found = []
    for name in names:
        with contextlib.suppress(OSError):
            if name != own and os.path.samestat(
                os.stat(os.path.join(store, DIR, name), follow_symlinks=False), here
            ):
                found.append(name)
    return found


def unmatched_sets(store: str, names: Iterable[str], live: set[str]) -> list[str]:
    """The listed sets no live name derives, where a directory that a live
    name opens under another spelling counts as live."""
    candidates = [n for n in names if n not in live]
    if not candidates:
        return []
    live_dirs = [
        st
        for n in live
        if (st := _lstat(store, DIR, n)) is not None and stat.S_ISDIR(st.st_mode)
    ]
    return [
        n
        for n in candidates
        if not (
            (st := _lstat(store, DIR, n)) is not None
            and any(os.path.samestat(st, d) for d in live_dirs)
        )
    ]


def set_path(store: str, set_name: str, path: str = "") -> str:
    root = os.path.join(store, DIR, set_name)
    return os.path.join(root, path) if path else root


@dataclass
class Record:
    ref: str | None
    entries: dict[str, dict] = field(default_factory=dict)  # source path -> _FIELDS

    def target(self, source: str) -> str:
        return translation_name(source, self.entries[source]["suffix"])


def _valid_entry(source: object, entry: object) -> bool:
    return (
        valid_path(source)
        and isinstance(entry, dict)
        and entry.keys() == _FIELDS
        and all(isinstance(entry[k], str) for k in _FIELDS)
        and all(valid_sha256(entry[k]) for k in _DIGEST_FIELDS)
        and valid_suffix(entry["suffix"])
        # as the manifest, which is TOML, gives it
        and _encodes(entry["suffix"], "strict")
    )


def load_record(store: str, set_name: str) -> Record:
    """The set's record; an empty one with no ref when it has none. Raises
    TranslationError when it is not one the tool wrote, or cannot be read."""
    shown = set_path(store, set_name, RECORD)
    try:
        data = _read_in(store, set_name, RECORD)
    except OSError as e:
        raise TranslationError(f"{shown}: {e}") from None
    if data is None:
        return Record(None)
    try:
        value = json.loads(data)
    except (ValueError, RecursionError) as e:
        raise TranslationError(f"{shown}: not JSON: {e}") from None
    if not (
        isinstance(value, dict)
        and value.get("version") == RECORD_VERSION
        and isinstance(ref := value.get("ref"), str)
        and ref.startswith("refs/heads/")
        and isinstance(entries := value.get("translations"), dict)
        and all(_valid_entry(s, e) for s, e in entries.items())
    ):
        raise TranslationError(f"{shown}: not a record this tool wrote")
    return Record(ref, entries)


def save_record(store: str, set_name: str, record: Record) -> None:
    value = {
        "version": RECORD_VERSION,
        "ref": record.ref,
        "translations": record.entries,
    }
    # ASCII: json escapes the surrogates that stand for bytes of paths that are not UTF-8.
    _replace_in(
        store,
        set_name,
        RECORD,
        (json.dumps(value, indent=2, sort_keys=True) + "\n").encode("ascii"),
    )


def _own_record(store: str, own: str, ref: str) -> Record:
    """The branch's set's record, read from its directory as it is now."""
    rec = load_record(store, own)
    if problem := _ref_problem(store, own, ref, rec):
        raise TranslationError(problem)
    return rec


def _ref_problem(store: str, own: str, ref: str, rec: Record) -> str | None:
    if rec.ref is not None and rec.ref != ref:
        return f"{set_path(store, own, RECORD)} names {rec.ref}, not {ref}"
    return None


def _drop_same_target(
    rec: Record, source: str, target: str, key: Callable[[str], str]
) -> None:
    """Drop the entries of other sources whose translation is the same file."""
    expected = key(target)
    for other in [
        s for s in rec.entries if s != source and key(rec.target(s)) == expected
    ]:
        del rec.entries[other]


def translations_usable(store: str) -> bool:
    """Whether `translations/` is ignored and untracked in the sidecar, and a
    real directory if it exists."""
    return private_dir_usable(store, DIR)


def _check_usable(store: str) -> None:
    if not translations_usable(store):
        raise TranslationError(
            f"{os.path.join(store, DIR)}/ is not an ignored, untracked directory in the sidecar"
        )
    if not state_usable(store):
        raise TranslationError(
            f"{os.path.join(store, STATE)}/ is not an ignored, untracked directory in the sidecar"
        )


@contextlib.contextmanager
def writing(store: str, *, dry_run: bool = False) -> Generator[None]:
    """An flock on `.state/translations.lock`, for a command that writes
    translations or records. What it checks is checked again under the
    lock. A dry run takes no lock and creates nothing."""
    _check_usable(store)
    if dry_run:
        yield
        return
    dir_fd = open_dir(store, STATE, mode=0o700)
    try:
        fd = os.open(LOCK, os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW, 0o600, dir_fd=dir_fd)
    finally:
        os.close(dir_fd)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX)
        with git.fresh_answers():
            _check_usable(store)
            yield
    finally:
        os.close(fd)


# --- which translation applies -------------------------------------------------------


@dataclass
class Doc:
    source: str
    state: str
    digest: str | None = None  # the source's SHA-256
    found: str | None = None  # the set a matching or modified translation is in
    stale: str | None = None  # for stale: a translation of another version
    edited: str | None = None  # the own set's translation, changed after its record
    reason: str = ""

    def edited_aside(self, own: str | None) -> bool:
        """The own set's translation was edited, and the state does not say so."""
        return self.edited is not None and not (
            self.state == MODIFIED and self.found == own
        )

    def matches_elsewhere(self, own: str | None) -> bool:
        return own is not None and self.state == MATCHING and self.found != own


@dataclass
class Catalog:
    """Every document of a worktree, against every set."""

    store: str
    suffix: str
    own: str | None  # the worktree's branch's set, None when detached
    ref: str | None
    docs: list[Doc]
    records: dict[str, Record]
    unreadable: dict[str, str]  # set -> why its record was not read
    problems: list[str]  # files that could not be read
    names: list[str]  # directory names, including aliases and unreadable records
    key: Callable[[str], str]

    def translation(self, set_name: str, source: str) -> str:
        return set_path(self.store, set_name, translation_name(source, self.suffix))

    def docs_by_source(self) -> dict[str, Doc]:
        return {doc.source: doc for doc in self.docs}

    @cached_property
    def record_unavailable(self) -> str | None:
        try:
            _check_usable(self.store)
        except TranslationError as e:
            return str(e)
        return _own_record_problem(self)


def _overwrite_problem(
    store: str, own: str, rec: Record, target: str, digest: str, there: str | None
) -> str | None:
    """Why the file at target in the own set may not become the translation
    with this digest: only a missing file, the same one, or one that still
    matches an entry of the own record for that path may."""
    if there is None or there == digest:
        return None
    if any(
        rec.target(s) == target and rec.entries[s]["translation_sha256"] == there
        for s in rec.entries
    ):
        return None
    return f"{set_path(store, own, target)} differs from its record or has none; move it aside to promote"


def _own_record_problem(cat: Catalog) -> str | None:
    own, ref = cat.own, cat.ref
    assert own is not None and ref is not None
    if problem := cat.unreadable.get(own):
        return problem
    if (rec := cat.records.get(own)) is not None:
        return _ref_problem(cat.store, own, ref, rec)
    return None


def _promotion_block(cat: Catalog, doc: Doc) -> str | None:
    return doc.reason or _own_record_problem(cat)


def _promotion_problem(cat: Catalog, doc: Doc) -> str | None:
    if problem := _promotion_block(cat, doc):
        return problem
    own = cat.own
    assert own is not None and doc.found is not None
    target = translation_name(doc.source, cat.suffix)
    digest = cat.records[doc.found].entries[doc.source]["translation_sha256"]
    try:
        there = _digest_in(cat.store, own, target)
    except OSError as e:
        return f"{set_path(cat.store, own, target)}: {e}"
    return _overwrite_problem(
        cat.store, own, cat.records.get(own) or Record(None), target, digest, there
    )


def _load_records(
    store: str, names: Iterable[str]
) -> tuple[dict[str, Record], dict[str, str]]:
    records = {}
    unreadable = {}
    for name in names:
        try:
            records[name] = load_record(store, name)
        except TranslationError as e:
            unreadable[name] = str(e)
    return records, unreadable


def _sets_by_source(
    records: dict[str, Record], wanted: set[str] | None = None
) -> dict[str, list[str]]:
    sets: dict[str, list[str]] = defaultdict(list)
    for name, rec in records.items():
        sources = rec.entries.keys() if wanted is None else rec.entries.keys() & wanted
        for source in sources:
            sets[source].append(name)
    return sets


def _placement_sources(
    names: Iterable[str],
    wanted: set[str],
    excluded: set[str],
    suffix: str,
    key: Callable[[str], str],
) -> Iterator[str]:
    """Keep wanted sources and those that can occupy their file or a parent."""
    positions = set()
    for source in wanted - excluded:
        target = translation_name(source, suffix)
        while target and target != "/":
            positions.add(key(target))
            target = posixpath.dirname(target)
    return (
        name
        for name in names
        if name in wanted
        or name not in excluded
        and key(translation_name(name, suffix)) in positions
    )


def listed_names(worktree: str) -> list[str]:
    """The Markdown paths Git lists in the worktree, tracked or not yet
    added, before symlinks and missing files are left out."""
    return list(_source_names(worktree))


def as_listed(worktree: str, paths: Iterable[str], names: list[str]) -> dict[str, str]:
    """Each path from the worktree's root, as the name Git lists for the
    same file where only case or Unicode normalization differs, and the file
    is the same on disk; else as given. Reads the worktree only."""
    listed = set(names)
    by_fold: dict[str, list[str]] = defaultdict(list)
    for name in names:
        by_fold[folded_name(name)].append(name)
    spelled = {}
    for path in paths:
        if path in listed:
            spelled[path] = path
            continue
        same = []
        for name in by_fold.get(folded_name(path), ()):
            try:
                if os.path.samefile(
                    os.path.join(worktree, name), os.path.join(worktree, path)
                ):
                    same.append(name)
            except OSError:
                continue
        spelled[path] = same[0] if len(same) == 1 else path
    return spelled


def settled_source_digest(worktree: str, source: str) -> str | None:
    """The source's SHA-256, only when the path still names the file hashed
    and it did not change meanwhile; None when it cannot be told."""
    return _settled_digest(worktree, *_parts(source))


def catalog(
    worktree: str,
    store: str,
    settings: dict,
    wanted: Iterable[str] | None = None,
    *,
    listed: list[str] | None = None,
) -> Catalog:
    """Each public document's state, or only the wanted ones'. listed is
    `listed_names(worktree)` when the caller has it. Raises OSError when
    `translations/` or `.untranslated` cannot be read."""
    lang, suffix = settings["lang"], settings["suffix"]
    wanted = None if wanted is None else set(wanted)
    ref = handoff.current_branch(worktree)
    own = handoff.note_name(ref) if ref else None
    source_names: Iterable[str] = _source_names(worktree) if listed is None else listed
    key = name_key(store)
    excluded = untranslated(store)
    if wanted is not None:
        source_names = _placement_sources(source_names, wanted, excluded, suffix, key)
    docs_all = _public_sources(worktree, source_names)
    placement = _placement_problems(
        store, (d for d in docs_all if d not in excluded), suffix, key
    )
    physical_names = names = set_names(store)
    if own is not None:
        aliases = _aliases(store, names, own)
        names = [n for n in names if n not in aliases]
        if (
            aliases
            or own in names
            or os.path.isdir(set_path(store, own))
            and not os.path.islink(set_path(store, own))
        ):
            names = [own] + [n for n in names if n != own]
    records, unreadable = _load_records(store, names)
    by_source = _sets_by_source(records, wanted)
    problems: list[str] = []

    def current(name: str, path: str) -> str | None:
        try:
            return _digest_in(store, name, path)
        except OSError as e:
            problems.append(str(e))
            return None

    docs = []
    for source in docs_all:
        if wanted is not None and source not in wanted:
            continue
        try:
            digest = _digest(worktree, *_parts(source))
        except OSError as e:
            docs.append(Doc(source, UNREADABLE, reason=str(e)))
            continue
        if digest is None:
            docs.append(
                Doc(
                    source,
                    UNREADABLE,
                    reason=f"{os.path.join(worktree, source)}: gone while being read",
                )
            )
            continue
        doc = Doc(source, MISSING, digest, reason=placement.get(source, ""))
        docs.append(doc)
        if source in excluded:
            doc.state = EXCLUDED
            continue
        modified = None
        for name in by_source.get(source, ()):
            rec = records[name]
            entry = rec.entries[source]
            path = rec.target(source)
            there = current(name, path)
            if there is None:
                continue  # an entry whose translation is gone counts for nothing
            edited = there != entry["translation_sha256"]
            if edited and name == own:
                doc.edited = set_path(store, name, path)  # told whatever else applies
            if (entry["source_sha256"], entry["lang"], entry["suffix"]) != (
                doc.digest,
                lang,
                suffix,
            ):
                doc.stale = doc.stale or set_path(store, name, path)
            elif not edited:
                doc.found = doc.found or name
            elif modified is None or name == own:
                modified = name
        if doc.found is not None:
            doc.state = MATCHING
        elif doc.reason:
            doc.state = UNPLACEABLE
        elif modified is not None:
            doc.state, doc.found = MODIFIED, modified
        elif doc.stale is not None:
            doc.state = STALE
    return Catalog(
        store,
        suffix,
        own,
        ref,
        docs,
        records,
        unreadable,
        problems,
        physical_names,
        key,
    )


def record_problem(cat: Catalog, source: str) -> str | None:
    """Why `tr record` would refuse a translation of source in the worktree's
    own set, whatever the translation says: no set takes it, the set's
    record is not this branch's, or something other than a directory or a
    regular file is in the way of its path."""
    own, ref = cat.own, cat.ref
    if own is None or ref is None:
        return "HEAD is detached, so no set takes a translation here"
    if problem := cat.record_unavailable:
        return problem
    *parents, name = _parts(translation_name(source, cat.suffix))
    path = os.path.join(cat.store, DIR)
    try:
        fd = open_dir(cat.store, DIR, mode=None)
        try:
            for part in (own, *parents):
                path = os.path.join(path, part)
                found = os.stat(part, dir_fd=fd, follow_symlinks=False)
                if not stat.S_ISDIR(found.st_mode):
                    return f"{path} is no directory"
                child = os.open(part, DIR_FLAGS, dir_fd=fd)
                os.close(fd)
                fd = child
            path = os.path.join(path, name)
            found = os.stat(name, dir_fd=fd, follow_symlinks=False)
            if not stat.S_ISREG(found.st_mode):
                return f"{path} is no regular file"
        finally:
            os.close(fd)
    except FileNotFoundError:
        pass  # nothing in the way yet: `tr record` creates no directory, but the agent writing it does
    except OSError as e:
        return f"{path} could not be inspected: {e.strerror or e}"
    return None


def _argument(worktree: str, cwd: str, source: str) -> str:
    """The source as a command run in cwd takes it."""
    full = os.path.join(worktree, source)
    rel = os.path.relpath(full, cwd)
    return full if rel == os.pardir or rel.startswith(os.pardir + os.sep) else rel


def record_command(digest: str, path: str) -> str:
    """A shell command to record the translation of path for this digest."""
    return f"sidecar tr record --source-sha {digest} -- {shlex.quote(path)}"


def describe(
    cat: Catalog, doc: Doc, worktree: str, cwd: str, *, show_digest: bool = False
) -> str:
    """One line about the document, for `tr status`."""
    record_here = cat.own is not None and (
        doc.state in (MISSING, STALE) or doc.state == MODIFIED and doc.found == cat.own
    )
    record_hint = ""
    if record_here:
        assert doc.digest is not None  # only an unreadable document has none
        record_hint = record_command(doc.digest, _argument(worktree, cwd, doc.source))
    if doc.state == MATCHING:
        assert doc.found is not None  # a matching document names its set
        detail = cat.translation(doc.found, doc.source)
    elif doc.state == EXCLUDED:
        detail = f"listed in {UNTRANSLATED}"
    elif doc.state in (UNPLACEABLE, UNREADABLE):
        detail = doc.reason
    elif doc.state == MODIFIED:
        assert doc.found is not None  # a modified document names its set
        detail = f"{cat.translation(doc.found, doc.source)} changed after its record"
        if record_here:
            detail += f"; once it is right, run {record_hint}"
    else:
        where = (
            f"write {cat.translation(cat.own, doc.source)} and run {record_hint}"
            if record_here
            else "HEAD is detached, so no set takes a translation here"
        )
        if doc.state == STALE:
            detail = f"translations exist only for other versions of the source, such as {doc.stale}; {where}"
        else:
            detail = f"no translation of source {doc.digest}; {where}"
    if show_digest and doc.digest and not (record_here or doc.state == MISSING):
        detail += f" (source {doc.digest})"
    return f"{doc.source}: {detail}"


def resolve_source(worktree: str, cwd: str, path: str) -> str:
    """A path given on the command line, as a path from the worktree's root."""
    parent, base = os.path.split(os.path.join(cwd, path))
    if base in ("", os.curdir, os.pardir):
        raise TranslationError(f"{path} names no file")
    # realpath resolves each symlink before the `..` after it, as the OS does.
    full = os.path.join(os.path.realpath(parent), base)
    rel = relative_inside(full, worktree)
    if rel is None:
        raise TranslationError(f"{path} is not inside the worktree {worktree}")
    return rel


def _resolve_sources(worktree: str, cwd: str, paths: list[str]) -> list[str] | None:
    return [resolve_source(worktree, cwd, path) for path in paths] or None


def _unknown_source(source: str) -> str:
    return f"{source}: not a public document; git ls-files lists no such Markdown file"


def _report_unknown(cat: Catalog, wanted: list[str] | None, report: Report) -> None:
    if not wanted:
        return
    listed = {d.source for d in cat.docs}
    for source in wanted:
        if source not in listed:
            report.problem("unknown", _unknown_source(source))


def _report_unread(cat: Catalog, report: Report) -> None:
    for why in cat.unreadable.values():
        report.unchecked("unreadable", f"{why}; its translations were not checked")
    for why in dict.fromkeys(cat.problems):
        report.unchecked("unreadable", why)


# --- `sidecar tr status` -------------------------------------------------------------


def status(
    worktree: str,
    cwd: str,
    store: str,
    settings: dict,
    paths: list[str],
    report: Report,
) -> None:
    wanted = _resolve_sources(worktree, cwd, paths)
    try:
        cat = catalog(worktree, store, settings, wanted)
    except OSError as e:
        report.unchecked("unreadable", str(e))
        return
    _report_unknown(cat, wanted, report)
    if cat.own is None:
        report.add(
            "detached",
            f"{worktree}: HEAD is detached; translations are recorded per branch, so none is written here",
        )
    _report_unread(cat, report)
    for doc in cat.docs:
        message = describe(cat, doc, worktree, cwd, show_digest=wanted is not None)
        if doc.state == UNREADABLE:
            report.unchecked(doc.state, message)
        else:
            report.add(doc.state, message, attention=doc.state in NEEDS_WORK)
        if doc.edited_aside(cat.own):
            applies = (
                f"so the translation in {doc.found} applies"
                if doc.state == MATCHING
                else "and no recorded translation applies"
            )
            report.problem(
                MODIFIED,
                f"{doc.source}: {doc.edited} changed after its record, {applies}",
            )
    for doc in cat.docs:
        if doc.matches_elsewhere(cat.own) and not _promotion_problem(cat, doc):
            hint = f"sidecar tr promote -- {shlex.quote(_argument(worktree, cwd, doc.source))}"
            report.add(
                "promotable",
                f"{doc.source}: the translation in {doc.found} matches; {hint} copies it into {cat.own}",
            )


# --- `sidecar tr record` -------------------------------------------------------------


def record(
    worktree: str,
    cwd: str,
    store: str,
    settings: dict,
    path: str,
    source_sha: str,
    report: Report,
) -> None:
    """Record the translation of path, made for the source bytes whose SHA-256 is source_sha."""
    if not valid_sha256(source_sha):
        raise TranslationError(
            f"--source-sha {source_sha}: not a SHA-256 in lowercase hex"
        )
    source = resolve_source(worktree, cwd, path)
    suffix = settings["suffix"]
    with writing(store):
        ref = handoff.current_branch(worktree)
        if ref is None:
            raise TranslationError(
                "HEAD is detached; translations are recorded per branch, so none is recorded here"
            )
        own = handoff.note_name(ref)
        docs = sources(worktree)
        if source not in docs:
            raise TranslationError(_unknown_source(source))
        excluded = untranslated(store) - {source}
        placed = [d for d in docs if d not in excluded]
        key = name_key(store)
        if why := _placement_problems(store, placed, suffix, key).get(source):
            raise TranslationError(f"{source}: {why}")

        def source_now() -> bytes:
            try:
                data = read_source(worktree, source)
            except OSError as e:
                raise TranslationError(str(e)) from None
            actual = None if data is None else sha256(data)
            if actual != source_sha:
                detail = "gone" if actual is None else f"its SHA-256 is now {actual}"
                raise TranslationError(
                    f"{source}: the source changed since; {detail}. Update the translation to it first"
                )
            assert data is not None
            return data

        original = source_now()
        target = translation_name(source, suffix)
        shown = set_path(store, own, target)
        try:
            translated = _read_in(store, own, target)
        except OSError as e:
            raise TranslationError(str(e)) from None
        if translated is None:
            raise TranslationError(f"{shown}: no translation there")
        if mismatch := markdown.structure_mismatch(original, translated):
            raise TranslationError(
                f"{shown}: the headings and fenced blocks differ from {source}: {mismatch}"
            )
        identity = _lstat(store, DIR, own, *_parts(target))
        if identity is not None:
            for other in placed:
                other_target = translation_name(other, suffix)
                there = (
                    None
                    if other == source
                    else _lstat(store, DIR, own, *_parts(other_target))
                )
                if there is not None and os.path.samestat(identity, there):
                    raise TranslationError(
                        f"{shown} is the same file as {set_path(store, own, other_target)} on disk"
                    )
        rec = _own_record(store, own, ref)
        _drop_same_target(rec, source, target, key)
        rec.ref = ref
        rec.entries[source] = {
            "source_sha256": source_sha,
            "translation_sha256": sha256(translated),
            "lang": settings["lang"],
            "suffix": suffix,
        }
        # What was checked is still so just before the record says it.
        source_now()
        if handoff.current_branch(worktree) != ref:
            raise TranslationError(
                "the branch changed meanwhile; run the command again"
            )
        if _read_in(store, own, target) != translated:
            raise TranslationError(f"{shown} changed meanwhile; run the command again")
        save_record(store, own, rec)
    report.add("recorded", f"{shown} for {source} at {source_sha}")


# --- `sidecar tr promote` ------------------------------------------------------------


def _place(
    store: str, own: str, target: str, data: bytes, allowed: str | None
) -> tuple[str | None, _Aside | None]:
    """Put data at target in the own set: create it when nothing is there,
    or replace the file whose digest is allowed, which is moved aside first,
    put back when it changed, and otherwise returned for the caller to
    delete once the record is saved. Why it was not placed, or None."""
    shown = set_path(store, own, target)
    if allowed is None:
        try:
            _create_in(store, own, target, data)
        except FileExistsError:
            return f"{shown} appeared meanwhile; not replaced", None
        return None, None
    held = _lstat(store, DIR, own, *_parts(target))
    mode = stat.S_IMODE(held.st_mode) if held is not None else None
    try:
        aside = _move_aside(store, own, target)
    except OSError as e:
        return f"{shown}: it could not be moved aside to be replaced: {e}", None
    if (where := aside.changed_since(allowed)) is not None:
        return f"{shown} changed meanwhile; not replaced{where}", None
    try:
        _create_in(store, own, target, data, mode)
    except BaseException:
        if not aside.restore():
            raise TranslationError(
                f"{shown} could not be replaced, and the former translation is kept at {aside.shown()}"
            ) from None
        raise
    return None, aside


def promote(
    worktree: str,
    cwd: str,
    store: str,
    settings: dict,
    paths: list[str],
    report: Report,
) -> None:
    """Copy matching translations from other sets into the branch's set."""
    wanted = _resolve_sources(worktree, cwd, paths)
    with writing(store, dry_run=report.dry_run):
        cat = catalog(worktree, store, settings, wanted)
        if cat.own is None or cat.ref is None:
            raise TranslationError(
                "HEAD is detached; translations are recorded per branch, so nothing is promoted here"
            )
        _report_unknown(cat, wanted, report)
        own = _own_record(store, cat.own, cat.ref)
        if unread := [*cat.unreadable.values(), *cat.problems]:
            # Which translation applies is unknown while one cannot be read.
            raise TranslationError(
                f"{unread[0]}; nothing is promoted until it can be read"
            )
        if not report.dry_run and handoff.current_branch(worktree) != cat.ref:
            raise TranslationError(
                "the branch changed meanwhile; run the command again"
            )
        changed = False
        asides: list[tuple[_Aside, str]] = []
        for doc in cat.docs:
            if not doc.matches_elsewhere(cat.own):
                if wanted:
                    report.add(
                        "skipped",
                        f"{doc.source}: {doc.state}, with no translation in another set to promote",
                    )
                continue
            if problem := _promotion_block(cat, doc):
                report.problem("kept", problem)
                continue
            assert doc.found is not None  # a matching document names its set
            entry = cat.records[doc.found].entries[doc.source]
            target = translation_name(doc.source, cat.suffix)
            shown = set_path(store, cat.own, target)
            try:
                data = _read_in(store, doc.found, target)
                there = _digest_in(store, cat.own, target)
            except OSError as e:
                report.problem("kept", str(e))
                continue
            if data is None or sha256(data) != entry["translation_sha256"]:
                report.problem(
                    "changed",
                    f"{cat.translation(doc.found, doc.source)} changed meanwhile; not promoted",
                )
                continue
            try:
                source_now = _digest(worktree, *_parts(doc.source))
            except OSError:
                source_now = None
            if source_now != doc.digest:
                report.problem(
                    "changed", f"{doc.source} changed meanwhile; not promoted"
                )
                continue
            if problem := _overwrite_problem(
                store, cat.own, own, target, entry["translation_sha256"], there
            ):
                report.problem("kept", problem)
                continue
            if not report.dry_run and there != entry["translation_sha256"]:
                problem, aside = _place(store, cat.own, target, data, there)
                if problem:
                    report.problem("kept", problem)
                    continue
                if aside is not None and there is not None:
                    asides.append((aside, there))
            _drop_same_target(own, doc.source, target, cat.key)
            own.entries[doc.source] = dict(entry)
            report.add("copied", f"{cat.translation(doc.found, doc.source)} to {shown}")
            changed = True
        if changed and not report.dry_run:
            own.ref = cat.ref
            try:
                save_record(store, cat.own, own)
            except BaseException:
                for aside, _ in asides:
                    report.problem(
                        "kept",
                        f"the former {aside.path} is kept at {aside.shown()}, since the record was not saved",
                    )
                raise
        # The former translations go only once the record no longer names them.
        for aside, digest in asides:
            if problem := aside.delete(digest):
                report.problem(
                    "kept",
                    f"{set_path(store, cat.own, aside.path)}: the former translation {problem}",
                )


# --- `sidecar tr prune` --------------------------------------------------------------


def prune(top: str, store: str, report: Report) -> None:
    """Delete the translations of unmatched sets that another set keeps an
    identical copy of, and list the rest."""
    with writing(store, dry_run=report.dry_run):
        branches = handoff.branch_note_names(top, git.worktrees(top))
        names = set_names(store)
        pruned = unmatched_sets(store, names, branches)
        live = set(names) - set(pruned)
        if not pruned:
            report.add(
                "ok",
                f"{os.path.join(store, DIR)}/: every set belongs to a branch of this clone",
            )
            return
        records, unreadable = _load_records(store, names)
        for name, why in unreadable.items():
            if name in live:
                report.unchecked(
                    "unreadable", f"{why}; its translations do not count as kept copies"
                )
            else:
                report.unchecked("unreadable", f"{why}; the set is kept")
        key = name_key(store)
        by_source = _sets_by_source(records)
        for name in pruned:
            if name in records:
                _prune_set(store, name, records, by_source, live, key, report)


def _prune_set(
    store: str,
    name: str,
    records: dict[str, Record],
    by_source: dict[str, list[str]],
    live: set[str],
    key: Callable[[str], str],
    report: Report,
) -> None:
    rec = records[name]
    unread: list[str] = []

    def current(set_name: str, path: str) -> str | None:
        """The digest of a kept copy, only while its path still names the
        file hashed, so a copy replaced meanwhile does not count."""
        digest = _settled_digest(store, DIR, set_name, *_parts(path))
        if digest is None and _lstat(store, DIR, set_name, *_parts(path)) is not None:
            unread.append(set_path(store, set_name, path))
        return digest

    shared = Counter(key(rec.target(s)) for s in rec.entries)
    name_bytes = os.fsencode(name)
    removed: set[str] = set()  # sources whose translation goes, also in a dry run
    for source in sorted(rec.entries):
        entry = rec.entries[source]
        digest = entry["translation_sha256"]
        target = rec.target(source)
        shown = set_path(store, name, target)
        try:
            there = _digest_in(store, name, target)
        except OSError as e:
            report.problem("kept", str(e))
            continue
        if there is None:
            report.add(
                "dropped", f"{shown}: gone; its entry in the set's record is dropped"
            )
            removed.add(source)
            continue
        if there != digest:
            report.problem("kept", f"{shown}: changed after its record")
            continue
        if shared[key(target)] > 1:
            report.problem(
                "kept",
                f"{shown}: another entry of the set's record names the same file",
            )
            continue
        peers = [
            other
            for other in by_source[source]
            if other != name and records[other].entries.get(source) == entry
        ]
        keepers = [
            other
            for other in peers
            if other in live and current(other, target) == digest
        ]
        if not keepers:
            # Names are in byte order. A later unmatched set cannot displace this one.
            earlier = next(
                (
                    other
                    for other in peers
                    if os.fsencode(other) < name_bytes
                    and current(other, target) == digest
                ),
                None,
            )
            if earlier is not None:
                keepers = [earlier]
        if not keepers:
            if unread:
                report.unchecked(
                    "unreadable",
                    f"{shown}: kept, since {unread[-1]} could not be checked as a copy",
                )
            else:
                report.problem("kept", f"{shown}: no other set keeps this translation")
            continue
        if report.dry_run:
            report.add("removed", f"{shown}, which {keepers[0]} keeps")
            removed.add(source)
            continue
        try:
            aside = _move_aside(store, name, target)
        except OSError as e:
            report.problem("kept", f"{shown}: it could not be moved aside: {e}")
            continue
        if (where := aside.changed_since(digest)) is not None:
            report.problem("kept", f"{shown}: changed while being pruned{where}")
            continue
        kept = next((k for k in keepers if current(k, target) == digest), None)
        if kept is None:
            where = (
                "it is back in place"
                if aside.restore()
                else f"it is kept at {aside.shown()}"
            )
            report.problem(
                "kept",
                f"{shown}: the copy in {keepers[0]} changed meanwhile, so {where}",
            )
            continue
        if problem := aside.delete(digest):
            report.problem("kept", f"{shown}: {problem}")
            continue
        removed.add(source)
        report.add("removed", f"{shown}, which {kept} keeps")
    remaining = rec.entries.keys() - removed
    changed = bool(removed) and not report.dry_run
    if changed:
        for source in removed:
            del rec.entries[source]
    try:
        files, odd = _contents(store, name)
    except OSError as e:
        report.problem("kept", f"{set_path(store, name)}/: {e}")
        return
    # A dry run keeps the entries it would remove, and their files are still there.
    recorded = {key(rec.target(s)) for s in rec.entries}
    left = [f for f in files if key(f) not in recorded]
    for path in left:
        report.problem(
            "kept", f"{set_path(store, name, path)}: not in the set's record"
        )
    for path in odd:
        report.problem(
            "kept",
            f"{set_path(store, name, path)}: not a regular file or directory, or could not be read",
        )
    if remaining or left or odd:
        if changed:
            save_record(store, name, rec)
        return
    if report.dry_run or _remove_set(store, name):
        report.add("removed", f"{set_path(store, name)}/")
    elif changed:
        save_record(store, name, rec)


# --- `sidecar doctor` ---------------------------------------------------------------


def report_doctor(
    top: str,
    store: str,
    settings: dict,
    branch_names: Callable[[], set[str]],
    report: Report,
) -> None:
    """The worktree's documents that need a translation, and sets no branch derives."""
    try:
        cat = catalog(top, store, settings)
    except (OSError, git.GitError) as e:
        report.unchecked("unchecked", f"translations: {e}")
        return
    _report_unread(cat, report)
    counts: Counter[str] = Counter()
    for doc in cat.docs:
        counts[doc.state] += 1
        if doc.edited_aside(cat.own):
            counts[MODIFIED] += 1
        if doc.state == UNREADABLE:
            report.unchecked("unreadable", doc.reason)
    needing = {state: counts[state] for state in NEEDS_WORK if counts[state]}
    if needing:
        listed = ", ".join(f"{n} {state}" for state, n in needing.items())
        report.problem("translations", f"{top}: {listed}; sidecar tr status lists them")
    elif not counts[UNREADABLE]:
        report.add(
            "ok",
            f"{top}: every public document has a matching translation or is excluded",
        )
    if not cat.names:
        return
    try:
        live = branch_names()
    except git.GitError as e:
        report.unchecked(
            "unchecked",
            f"{os.path.join(store, DIR)}/: the sets were not checked against the branches: {e}",
        )
        return
    for name in unmatched_sets(store, cat.names, live):
        report.problem(
            "unmatched",
            f"{set_path(store, name)}/: no branch of this clone derives this set. It may belong to a renamed or deleted branch; "
            "sidecar tr prune removes what other sets keep, and lists the rest",
        )
