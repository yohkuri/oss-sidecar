"""Handoff notes: one per branch, and how fresh the current one is.

See "handoff" under Modules in docs/design.md.
"""

from __future__ import annotations

import errno
import hashlib
import os
import re
import stat
from collections.abc import Callable, Iterable

from .. import git, markdown
from ..manifest import heading_title
from ..report import Report

DIR = "handoff"
_PLAIN = re.compile(rb"[a-z0-9._/-]+")
_OTHER = re.compile(rb"[^a-z0-9._-]+")
MAX_PLAIN = 100
KEEP = 40
_HEADER_KEYS = ("branch", "head")
_HEADER_PREFIX_LENGTH = max(map(len, _HEADER_KEYS)) + 1  # the longest key and its colon
UNBORN = "unborn"
HEADER_LINE_MAX = 16 * 1024

FRESH, STALE, UNKNOWN, MISSING = "fresh", "stale", "unknown", "missing"


def branch_name(ref: str) -> str:
    return ref.removeprefix("refs/heads/")


def note_name(ref: str) -> str:
    """The note's file name without `.md`, from the full ref alone."""
    branch = branch_name(ref).encode("utf-8", "surrogateescape")
    plain = branch.replace(b"/", b"%2F")
    if _PLAIN.fullmatch(branch) and len(plain) <= MAX_PLAIN:
        return plain.decode()
    short = _OTHER.sub(b"_", branch)[:KEEP].decode()
    digest = hashlib.sha256(ref.encode("utf-8", "surrogateescape")).hexdigest()[:16]
    return f"{short}+{digest}"


def note_path(store: str, ref: str) -> str:
    return os.path.join(store, DIR, note_name(ref) + ".md")


def written_notes(paths: Iterable[str], store: str) -> list[str]:
    """Real paths of written Markdown notes directly under the handoff directory."""
    directory = os.path.realpath(os.path.join(store, DIR))
    notes = {}
    for real in paths:
        if not real.endswith(".md") or real in notes:
            continue
        parent = os.path.dirname(real)
        if parent == directory or git.same_path(parent, directory):
            notes[real] = None
    return list(notes)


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
    if not name or git.OBJECT_ID.fullmatch(name):
        return None
    ref = f"refs/heads/{name}"
    if (
        git.run(["show-ref", "--verify", "-q", ref], worktree, check=False).returncode
        != 0
    ):
        return None
    return ref


def head_commit(worktree: str) -> str | None:
    """The full commit id of HEAD, or None before the first commit. Raises
    GitError when HEAD names an object that is no readable commit."""
    proc = git.run(
        ["rev-parse", "-q", "--verify", "HEAD^{commit}"], worktree, check=False
    )
    if proc.returncode == 0 and (head := git.decode(proc.stdout).strip()):
        return head
    if git.has_head(worktree):
        raise git.GitError(f"{worktree}: HEAD names no readable commit")
    return None


def head_snapshot(worktree: str) -> str | None:
    """HEAD's commit id, `unborn`, or None when it cannot be read."""
    try:
        return head_commit(worktree) or UNBORN
    except git.GitError:
        return None


def _header_pair(line: str) -> tuple[str, str] | None:
    key, sep, value = line.partition(":")
    if sep and key in _HEADER_KEYS:
        return key, value
    return None


def _open_regular(path: str) -> int | None:
    """A descriptor for the regular file at path, or None when nothing is
    there. Raises OSError for anything else; a FIFO does not block."""
    try:
        fd = os.open(path, os.O_RDONLY | os.O_NONBLOCK)
    except FileNotFoundError, NotADirectoryError:
        return None
    try:
        if not stat.S_ISREG(os.fstat(fd).st_mode):
            raise OSError(errno.EINVAL, "not a regular file", path)
    except BaseException:
        os.close(fd)
        raise
    return fd


def read_header(path: str) -> dict[str, str] | None:
    """The leading `branch:` and `head:` lines, or None when the note is
    missing. Raises OSError when it cannot be read or is no regular file."""
    fd = _open_regular(path)
    if fd is None:
        return None
    # Lines end at LF only: a ref may hold other line separators.
    f = open(fd, encoding="utf-8", errors="surrogateescape", newline="\n")
    header: dict[str, str] = {}
    with f:
        while prefix := f.readline(_HEADER_PREFIX_LENGTH):
            pair = _header_pair(prefix)
            if pair is None:
                break
            key, value = pair
            if not prefix.endswith("\n"):
                rest = f.readline(HEADER_LINE_MAX)
                if len(rest) == HEADER_LINE_MAX and not rest.endswith("\n"):
                    break  # too long for a header line
                value += rest
            header.setdefault(key, markdown.line_text(value).strip(" \t"))
            if len(header) == len(_HEADER_KEYS):
                break
    return header


def compare(header: dict[str, str] | None, ref: str, head: str | None) -> str:
    if header is None:
        return MISSING
    if header.get("branch") != ref or header.get("head") != (head or UNBORN):
        return STALE
    return FRESH if head else UNKNOWN


def digest(path: str) -> str | None:
    """The SHA-256 of the note's bytes, or None when it is missing or no
    regular file."""
    try:
        fd = _open_regular(path)
    except OSError:
        return None
    if fd is None:
        return None
    with open(fd, "rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def start_point(state: dict) -> list | None:
    """The branch and HEAD a session's state says it started from."""
    start = state.get("start")
    return start if isinstance(start, list) and len(start) == 2 else None


def remember_version(state: dict, path: str) -> None:
    """Record in a session's state the version of the note it saw."""
    seen = state.get("seen")
    if not isinstance(seen, dict):
        seen = state["seen"] = {}
    seen[path] = digest(path)


def remember_note(state: dict, told: dict, *, checked: bool) -> None:
    """Record the branch and note a session was told, and the note's version."""
    state["told"] = told
    path = told["note"]
    if checked and path is not None:
        remember_version(state, path)


def verdict(
    path: str,
    ref: str,
    worktree: str,
    read_head: Callable[[], str | None] | None = None,
) -> str:
    """Fresh, stale, unknown or missing: the note's header against the
    worktree. HEAD is read only when the branch matches."""
    try:
        header = read_header(path)
    except OSError:
        return UNKNOWN
    if header is None or header.get("branch") != ref:
        return compare(header, ref, None)
    head = read_head() if read_head is not None else head_snapshot(worktree)
    if head is None:
        return UNKNOWN
    return compare(header, ref, None if head == UNBORN else head)


# --- `sidecar handoff check` ------------------------------------------------------


def check(worktree: str, store: str, report: Report) -> None:
    """The verdict for the worktree's note, as SessionStart and Stop give it."""
    ref = current_branch(worktree)
    if ref is None:
        report.add(
            "detached", f"{worktree}: HEAD is detached, so no branch's note applies"
        )
        return
    path = note_path(store, ref)
    try:
        header = read_header(path)
    except OSError as e:
        report.unchecked("unreadable", f"{path}: {e}")
        return
    if header is None:
        report.problem(MISSING, f"{path}: no note for {ref}")
        return
    try:
        head = head_commit(worktree)
        shown = head or UNBORN
    except git.GitError as e:
        if header.get("branch") == ref:  # the verdict needs HEAD
            report.unchecked("no-head", str(e))
            return
        head, shown = None, "(unreadable)"  # the branch alone makes it stale
    state = compare(header, ref, head)
    if state == STALE:
        written = f"{header.get('branch', '(no branch)')} at {header.get('head', '(no head)')}"
        report.problem(
            STALE, f"{path}: written for {written}; the worktree is on {ref} at {shown}"
        )
    elif state == UNKNOWN:
        report.add(UNKNOWN, f"{path}: the note and {ref} are both unborn")
    else:
        report.add(FRESH, path)


# --- `sidecar handoff lint` -------------------------------------------------------


def notes(store: str) -> list[str]:
    """Every `handoff/*.md` file, sorted. Raises OSError when the directory
    cannot be read."""
    directory = os.path.join(store, DIR)
    try:
        with os.scandir(directory) as entries:
            return sorted(
                e.path for e in entries if e.name.endswith(".md") and e.is_file()
            )
    except FileNotFoundError, NotADirectoryError:
        return []


def _sections(
    lines: Iterable[str], first: int
) -> tuple[list[tuple[int, str, int]], int | None, int | None]:
    """(line number, title, line count) of each `## ` heading outside fenced
    code; the number of the first other non-blank line
    before the first of them, if any; and the number of the line that opens
    a fence left unclosed, if any. A count leaves out the heading and
    trailing blank lines. The scan reads lines, not Markdown's nesting."""
    found: list[tuple[int, str, int]] = []
    section: tuple[int, str] | None = None
    last_nonblank = 0
    stray = None
    fence = None
    fence_start = None
    for n, raw in enumerate(lines, first):
        line = markdown.line_text(raw)
        marker = markdown.fence_after(line, fence)
        if fence is None and marker is not None:
            fence_start = n
        heading = markdown.heading(line) if fence is None and marker is None else None
        fence = marker
        if heading is not None and heading[0] == 2:
            if section is not None:
                start, title = section
                found.append((start, title, last_nonblank - start))
            section = n, heading_title(heading[1])
            last_nonblank = n
            continue
        if not markdown.blank(line):
            last_nonblank = n
            if section is None and stray is None:
                stray = n
    if section is not None:
        start, title = section
        found.append((start, title, last_nonblank - start))
    return found, stray, fence_start if fence is not None else None


def lint(
    path: str, sections: list[str], report: Report, max_lines: int | None = None
) -> None:
    """The header's form, the file's name against `branch:`, the sections
    against the manifest's, and, given `max_lines`, each section's length."""
    try:
        with open(path, encoding="utf-8", newline="\n") as f:
            header = [
                _header_pair(markdown.line_text(f.readline())) for _ in _HEADER_KEYS
            ]
            found, stray, unclosed = _sections(f, len(_HEADER_KEYS) + 1)
    except UnicodeDecodeError as e:
        report.problem("invalid", f"{path}: not valid UTF-8: {e}")
        return
    except OSError as e:
        report.unchecked("unreadable", f"{path}: {e}")
        return
    before = len(report.lines)
    values: dict[str, str] = {}
    for n, (key, pair) in enumerate(zip(_HEADER_KEYS, header), 1):
        if (
            pair is None
            or pair[0] != key
            or not pair[1].startswith(" ")
            or not pair[1].strip()
        ):
            report.problem("header", f"{path}: line {n} must be `{key}: ...`")
        else:
            values[key] = pair[1][1:]
    branch, head = values.get("branch"), values.get("head")
    if branch is not None:
        valid = (
            branch.startswith("refs/heads/")
            and git.run(
                ["check-ref-format", branch], os.path.dirname(path), check=False
            ).returncode
            == 0
        )
        if not valid:
            report.problem(
                "header",
                f"{path}: line 1: {branch!r} is not a full branch ref, refs/heads/...",
            )
        elif (expected := note_name(branch) + ".md") != os.path.basename(path):
            report.problem("name", f"{path}: the note of {branch} is {expected}")
    if head is not None and head != UNBORN and not git.OBJECT_ID.fullmatch(head):
        report.problem(
            "header",
            f"{path}: line 2: {head!r} is neither a full commit id nor {UNBORN}",
        )

    if stray is not None:
        report.problem(
            "outside", f"{path}: line {stray}: text before the first section"
        )
    if unclosed is not None:
        report.problem(
            "fence",
            f"{path}: line {unclosed}: a fence never closed, so the rest is not read for sections",
        )
    seen: set[str] = set()
    for n, title, count in found:
        if title not in sections:
            report.problem(
                "section",
                f"{path}: line {n}: section {title!r} is not one of {', '.join(map(repr, sections))}",
            )
        elif title in seen:
            report.problem("section", f"{path}: line {n}: section {title!r} again")
        seen.add(title)
        if max_lines is not None and count > max_lines:
            report.problem(
                "too-long",
                f"{path}: line {n}: section {title!r} has {count} lines; at most {max_lines}",
            )
    if len(report.lines) == before:
        report.add("ok", path)


def lint_all(store: str, settings: dict, report: Report) -> None:
    try:
        paths = notes(store)
    except OSError as e:
        report.unchecked("unreadable", f"{os.path.join(store, DIR)}/: {e}")
        return
    if not paths:
        report.add("none", f"{os.path.join(store, DIR)}/: no notes")
    sections, max_lines = settings["sections"], settings["max_section_lines"]
    for path in paths:
        lint(path, sections, report, max_lines)


# --- `sidecar doctor` -------------------------------------------------------------


def branch_note_names(top: str, worktrees: list[git.Worktree]) -> set[str]:
    """The names derived from the clone's branches."""
    return {note_name(ref) for ref in git.branch_refs(top, worktrees)}


def report_unmatched(
    store: str, branch_names: Callable[[], set[str]], report: Report
) -> None:
    """The notes no branch of the clone derives, each with the branch its
    header names. The tool never parses a file name back into a branch."""
    try:
        paths = notes(store)
    except OSError as e:
        report.unchecked(
            "unreadable",
            f"{os.path.join(store, DIR)}/: {e}; its notes were not checked against the branches",
        )
        return
    if not paths:
        return
    try:
        names = branch_names()
    except git.GitError as e:
        report.unchecked(
            "unchecked",
            f"{os.path.join(store, DIR)}/: the clone's branches could not be listed: {e}",
        )
        return
    for path in paths:
        if os.path.basename(path).removesuffix(".md") in names:
            continue
        try:
            named = (read_header(path) or {}).get("branch")
            header = f"its header names {named}" if named else "it names no branch"
        except OSError as e:
            header = f"its header could not be read: {e}"
        report.problem(
            "unmatched",
            f"{path}: no branch of this clone has this note, and {header}. "
            "It may belong to another clone or to a renamed or deleted branch; remove it by hand once you are done with it",
        )
