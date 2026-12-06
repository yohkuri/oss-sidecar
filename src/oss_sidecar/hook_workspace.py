"""Find the linked worktree for an agent hook and verify its sidecar."""

from __future__ import annotations

import os
from collections.abc import Iterable, Iterator, Mapping

from . import codex_access, git, link
from .hook import PREFIX


def configured_links(candidates: list) -> Iterator[tuple[str, str]]:
    """The candidates with a local link, in order and without repeats."""
    for directory in git.candidate_paths(candidates):
        if os.path.isdir(directory):
            # The link first: an unlinked directory then costs one Git command.
            store = git.config_get(directory, link.STORE_KEY)
            if store is not None:
                yield directory, store


def find_link(links: Iterable[tuple[str, str]]) -> tuple[str, str] | None:
    """The first linked candidate inside a worktree: (its root, the link)."""
    for directory, store in links:
        top = git.toplevel(directory)
        if top is not None:
            return top, store
    return None


def verify(call, worktree: str, linked: str) -> link.Target | None:
    """The checked link target, which also lets failures be logged there."""
    try:
        target = link.resolve_existing(linked, worktree)
    except link.LinkError:
        call.notices.append(
            f"{PREFIX}the link of this checkout does not check out; run `sidecar doctor`."
        )
        return None
    call.store = target.store
    return target


def codex_warnings(worktree: str, env: Mapping[str, str]) -> list[str] | None:
    warnings = codex_access.tracked_warning(worktree, env)
    return None if warnings is None else [PREFIX + warning for warning in warnings]
