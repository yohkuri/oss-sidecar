"""`sidecar where`: print the sidecar's or the checkout's root, for scripts in the sidecar.

See "where" under CLI in docs/design.md. Notes about the search go to
stderr, so that stdout holds only the path.
"""

from __future__ import annotations

import os
import sys

from . import git, link, locate
from . import manifest as mf
from .public import check_checkout
from .report import Report


def store_or_link(cwd: str) -> tuple[str, str | None]:
    """The working-tree root and its configured link, or None for the link
    when the root is itself a sidecar."""
    git.require()
    top = git.toplevel(cwd)
    if top is not None:
        if mf.has_manifest(top):
            return top, None
        linked = git.config_get(top, link.STORE_KEY)
        if linked is not None:
            return top, linked
    raise locate.NotFound(f"{cwd} is neither a sidecar nor a linked checkout")


def checked_link(top: str, linked: str) -> link.Target:
    """A checked existing link, with advice for commands that need it."""
    try:
        return link.resolve_existing(linked, top)
    except link.LinkError as e:
        raise locate.NotFound(
            f"the link does not check out: {e}; run sidecar doctor"
        ) from None


def store(cwd: str) -> str:
    """The sidecar's root, from the sidecar or from a linked checkout whose link checks out."""
    top, linked = store_or_link(cwd)
    if linked is None:
        return top
    try:
        target, _ = link.resolve(linked, top, explicit=False)
    except link.LinkError as e:
        raise locate.NotFound(
            f"the link does not check out: {e}; run sidecar doctor"
        ) from None
    return target.store


def public(cwd: str, checkout: str | None) -> str:
    git.require()
    if checkout is not None:
        if not os.path.isdir(checkout):
            raise locate.NotFound(f"{checkout} is not a directory")
        manifest = mf.load(mf.find_store(cwd) or store(checkout))
        top = git.toplevel(checkout)
        if top is None:
            raise locate.NotFound(f"{checkout} is not inside a Git working tree")
        result = check_checkout(manifest.public, top)
        if not result.ok:
            raise locate.NotFound(f"{top}: {result.reason}")
        return top
    top = git.toplevel(cwd)
    if top is None:
        raise locate.NotFound(f"{cwd} is neither a sidecar nor inside a checkout")
    if not mf.has_manifest(top):
        return top
    manifest = mf.load(top)
    report = Report()
    matches = locate.matching(top, manifest, report)
    report.print_messages(sys.stderr)
    if len(matches) != 1:
        raise locate.NotFound(f"found {len(matches)} checkouts of {manifest.public}")
    return matches[0]
