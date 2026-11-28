"""Handoff notes: one per branch, and how fresh the current one is.

See "handoff" under Modules in docs/design.md.
"""

from __future__ import annotations

import hashlib
import os
import re

from .. import git

DIR = "handoff"
_PLAIN = re.compile(rb"[a-z0-9._/-]+")
_OTHER = re.compile(rb"[^a-z0-9._-]+")
MAX_PLAIN = 100
KEEP = 40
_HEADER = re.compile(r"(branch|head): ?(.*)")
_OBJECT_ID = re.compile(r"[0-9a-f]{40}|[0-9a-f]{64}")
UNBORN = "unborn"

FRESH, STALE, UNKNOWN, MISSING = "fresh", "stale", "unknown", "missing"


def note_name(ref: str) -> str:
    """The note's file name without `.md`, from the full ref alone."""
    branch = ref.removeprefix("refs/heads/").encode("utf-8", "surrogateescape")
    plain = branch.replace(b"/", b"%2F")
    if _PLAIN.fullmatch(branch) and len(plain) <= MAX_PLAIN:
        return plain.decode()
    short = _OTHER.sub(b"_", branch)[:KEEP].decode()
    digest = hashlib.sha256(ref.encode("utf-8", "surrogateescape")).hexdigest()[:16]
    return f"{short}+{digest}"


def note_path(store: str, ref: str) -> str:
    return os.path.join(store, DIR, note_name(ref) + ".md")


def _read_first_line(path: str) -> str | None:
    try:
        with open(path, encoding="utf-8", errors="surrogateescape") as f:
            return f.readline().removesuffix("\n")
    except OSError:
        return None


def current_branch(worktree: str) -> str | None:
    """The full ref of the worktree's branch: the checked-out one, or the one a
    rebase or bisect started from. None on a detached HEAD."""
    proc = git.run(["symbolic-ref", "-q", "HEAD"], worktree, check=False)
    if proc.returncode == 0:
        # Only Git's newline goes: a ref may end in other whitespace.
        return git.decode(proc.stdout).removesuffix("\n")
    git_dir = git.git_dir(worktree)
    for state in ("rebase-merge/head-name", "rebase-apply/head-name"):
        name = _read_first_line(os.path.join(git_dir, state))
        if name and name.startswith("refs/heads/"):
            return name
    # BISECT_START holds the short branch name, or a full commit id when
    # bisect began detached; a branch named like a commit id counts as detached.
    name = _read_first_line(os.path.join(git_dir, "BISECT_START"))
    if not name or _OBJECT_ID.fullmatch(name):
        return None
    ref = f"refs/heads/{name}"
    if git.run(["show-ref", "--verify", "-q", ref], worktree, check=False).returncode != 0:
        return None
    return ref


def head_commit(worktree: str) -> str | None:
    """The full commit id of HEAD, or None before the first commit."""
    proc = git.run(["rev-parse", "-q", "--verify", "HEAD^{commit}"], worktree, check=False)
    if proc.returncode != 0:
        return None
    return git.decode(proc.stdout).strip() or None


def read_header(path: str) -> dict[str, str] | None:
    """The leading `branch:` and `head:` lines, or None when the note is missing."""
    try:
        with open(path, encoding="utf-8", errors="surrogateescape") as f:
            # Lines end at LF only: a ref may hold other line separators.
            lines = f.read(4096).split("\n")
    except (FileNotFoundError, NotADirectoryError):
        return None
    header: dict[str, str] = {}
    for line in lines:
        m = _HEADER.fullmatch(line.removesuffix("\r").rstrip(" \t"))
        if not m:
            break
        header.setdefault(m.group(1), m.group(2).strip(" \t"))
    return header


def compare(header: dict[str, str] | None, ref: str, head: str | None) -> str:
    if header is None:
        return MISSING
    if header.get("branch") != ref or header.get("head") != (head or UNBORN):
        return STALE
    return FRESH if head else UNKNOWN


def verdict(path: str, ref: str, worktree: str) -> str:
    """Fresh, stale, unknown or missing: the note's header against the worktree."""
    try:
        header = read_header(path)
    except OSError:  # unreadable, such as a directory in its place
        return UNKNOWN
    if header is None or header.get("branch") != ref:
        return compare(header, ref, None)  # decided without HEAD
    return compare(header, ref, head_commit(worktree))
