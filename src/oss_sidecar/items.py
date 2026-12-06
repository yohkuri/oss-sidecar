"""The connection items in a worktree, `GEMINI.md` and `.codex/`: what is
there, and whether it is the tool's, without writing anything.

`link` acts on what these find and `doctor` reports it, so the two never
disagree about an item. See "Ownership" and "Keeping `.codex/` the tool's
own" in docs/design.md.
"""

from __future__ import annotations

import os
from collections.abc import Callable
from dataclasses import dataclass

from . import connection as conn
from . import git, ownership

# What a worktree's item is, in the order they are decided.
TRACKED = "tracked"  # the project tracks it; the tool writes nothing there
NOT_DIR = "not-dir"  # .codex is a symlink or not a directory
NOT_IGNORED = "not-ignored"
ABSENT = "absent"
OK = "ok"  # GEMINI.md: the tool's, pointing at the sidecar's config.md
STALE = "stale"  # GEMINI.md: the tool's, pointing elsewhere
OWNED = "owned"  # .codex/: the tool's; see CodexState.config
USED = "used"  # identical to the tool's, but not created by it
FOREIGN = "foreign"

# The state of an owned .codex/config.toml.
MISSING = "missing"
CHANGED = "changed"  # neither what the tool writes now nor wrote earlier


def _regular(path: str) -> bool:
    return os.path.isfile(path) and not os.path.islink(path)


def _read(path: str) -> bytes | None:
    try:
        return conn.read_bytes(path)
    except OSError:
        return None


def read_regular(path: str) -> bytes | None:
    """The content of a regular file that is not a symlink, or None."""
    return _read(path) if _regular(path) else None


def matches_regular(path: str, content: bytes) -> bool:
    """Whether a regular file has exactly this content. Propagates read errors."""
    if not _regular(path):
        return False
    try:
        with open(path, "rb") as f:
            return f.read(len(content) + 1) == content
    except FileNotFoundError:
        return False


def gemini_owned(item: dict | None, current: str | None, want: str) -> bool:
    """Whether the symlink at GEMINI.md, pointing at current, is the tool's:
    its recorded target, whether done or cut off before done. A record cut
    off before done also takes what the tool would write, and the previous
    target of a replacement cut off before its rename."""
    if item is None or current is None:
        return False
    pending = item.get("state") == "pending"
    return (
        item.get("target") == current
        or pending
        and current in (want, item.get("previous"))
    )


def config_only(directory: str) -> bool | None:
    """Whether only config.toml is present, or None if the directory is empty."""
    with os.scandir(directory) as entries:
        first = next(entries, None)
        if first is None:
            return None
        return first.name == conn.CODEX_CONFIG and next(entries, None) is None


def looks_like_ours(directory: str, want: bytes, *, allow_empty: bool) -> bool:
    only_config = config_only(directory)
    if only_config is None:
        return allow_empty
    return (
        only_config and read_regular(os.path.join(directory, conn.CODEX_CONFIG)) == want
    )


def config_digest(directory: str) -> str | None:
    """Digest of a regular config.toml in a directory containing only that entry."""
    if not config_only(directory):
        return None
    path = os.path.join(directory, conn.CODEX_CONFIG)
    return ownership.sha256_file(path) if _regular(path) else None


def codex_owned(
    directory: str, item: dict | None, want: bytes, previous: bytes | None
) -> bool:
    """Whether the existing .codex/ directory is the tool's: the recorded one,
    or, for a record cut off before done, one holding only what the tool would
    write now or, as previous, for the sidecar the link named before."""
    if item is None:
        return False
    if item.get("state") != "pending":
        return ownership.dir_matches(directory, item)
    return looks_like_ours(directory, want, allow_empty=True) or (
        previous is not None and looks_like_ours(directory, previous, allow_empty=False)
    )


@dataclass(frozen=True)
class GeminiState:
    kind: str
    item: dict | None  # the record's entry, whatever it says
    path: str
    want: str  # where the tool's symlink points
    current: str | None = None  # where an existing symlink points


def inspect_gemini(
    wt: str, record: dict, store: str, ignored: Callable[[], bool]
) -> GeminiState:
    """What the worktree's GEMINI.md is. ignored says whether the path is
    ignored, or will be once link adds its pattern, and is asked only for a
    path the project does not track."""
    item = ownership.find_item(record, conn.GEMINI)
    path = os.path.join(wt, conn.GEMINI)
    want = os.path.join(store, conn.CONFIG_MD)
    if git.tracked(wt, conn.GEMINI):
        return GeminiState(TRACKED, item, path, want)
    if not ignored():
        return GeminiState(NOT_IGNORED, item, path, want)
    if not os.path.lexists(path):
        return GeminiState(ABSENT, item, path, want)
    current = os.readlink(path) if os.path.islink(path) else None
    owned = gemini_owned(item, current, want)
    if current == want:
        kind = OK if owned else USED
    else:
        kind = STALE if owned else FOREIGN
    return GeminiState(kind, item, path, want, current)


def inspect_writable_gemini(wt: str, record: dict, store: str) -> GeminiState | None:
    """Check whether a write is possible, consulting HEAD only for ignored paths."""
    if not git.ignored(wt, conn.GEMINI):
        return None
    return inspect_gemini(wt, record, store, lambda: True)


@dataclass(frozen=True)
class CodexState:
    kind: str
    item: dict | None  # the record's entry, whatever it says
    directory: str
    store: str
    # another sidecar whose content counts as the tool's earlier content
    previous: str | None
    extra: tuple[str, ...] = ()  # owned: names in it other than config.toml
    config: str | None = None  # owned: OK, MISSING, STALE or CHANGED
    current: bytes | None = None  # owned: config.toml's content, when a regular file

    @property
    def want(self) -> bytes:
        """The content of the tool's config.toml."""
        return conn.codex_config(self.store)

    @property
    def config_path(self) -> str:
        return os.path.join(self.directory, conn.CODEX_CONFIG)


def _not_dir(path: str) -> bool:
    return os.path.islink(path) or not os.path.isdir(path)


def codex_config_state(
    directory: str, item: dict, store: str, previous: str | None
) -> tuple[str, bytes | None]:
    """The state of config.toml in the tool's .codex/, and its content when
    it is a regular file. A caller that changed the directory since
    `inspect_codex`, as by moving other files out, asks again."""
    want = conn.codex_config(store)
    config = os.path.join(directory, conn.CODEX_CONFIG)
    current = read_regular(config)
    if current == want:
        return OK, current
    if current is None and not os.path.lexists(config):
        return MISSING, None
    earlier = {item.get("sha256")}
    if previous is not None:
        earlier.add(ownership.sha256(conn.codex_config(previous)))
    if current is not None and ownership.sha256(current) in earlier:
        # the tool's own earlier content, e.g. for a previous sidecar
        return STALE, current
    return CHANGED, current


def inspect_codex(
    wt: str, record: dict, store: str, previous: str | None, ignored: Callable[[], bool]
) -> CodexState:
    """What the worktree's .codex/ is. previous is the sidecar the link
    named before, whose content a record cut off before done may still hold,
    and which the tool may have written. ignored is as for `inspect_gemini`,
    and is not asked for a symlink either, beyond which Git fails."""
    item = ownership.find_item(record, conn.CODEX_DIR)
    directory = os.path.join(wt, conn.CODEX_DIR)
    previous = previous if previous and previous != store else None

    def state(kind: str) -> CodexState:
        return CodexState(kind, item, directory, store, previous)

    if git.tracked(wt, conn.CODEX_DIR):
        return state(TRACKED)
    if os.path.lexists(directory) and _not_dir(directory):
        return state(NOT_DIR)
    if not ignored():
        return state(NOT_IGNORED)
    # Again, since the path may have changed while Git was asked.
    if not os.path.lexists(directory):
        return state(ABSENT)
    if _not_dir(directory):
        return state(NOT_DIR)
    want = conn.codex_config(store)
    old = conn.codex_config(previous) if previous is not None else None
    if not codex_owned(directory, item, want, old):
        try:
            used = looks_like_ours(directory, want, allow_empty=False)
        except OSError:
            used = False  # unreadable, so not the tool's content
        return state(USED if used else FOREIGN)
    assert item is not None
    extra = tuple(
        sorted(name for name in os.listdir(directory) if name != conn.CODEX_CONFIG)
    )
    config, current = codex_config_state(directory, item, store, previous)
    return CodexState(OWNED, item, directory, store, previous, extra, config, current)
