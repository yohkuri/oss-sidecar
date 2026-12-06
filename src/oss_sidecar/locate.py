"""Finding the checkout from the sidecar, for `link` and `where public`.

See "Finding the checkout" under CLI in docs/design.md. The sidecar keeps no
list of its clones: `link` looks beside the sidecar and, when ghq is
installed, under every ghq root.
"""

from __future__ import annotations

import os
import shutil
import subprocess
import sys

from . import git
from . import manifest as mf
from .public import RepoId, check_checkout
from .report import Report


class NotFound(Exception):
    pass


def _ghq(exe: str, *args: str) -> list[str] | None:
    try:
        proc = subprocess.run(
            [exe, *args],
            check=False,
            capture_output=True,
            timeout=10,
            stdin=subprocess.DEVNULL,
        )
    except OSError, subprocess.TimeoutExpired:
        return None
    if proc.returncode != 0:
        return None
    return [line for line in proc.stdout.decode(errors="replace").splitlines() if line]


def candidates(store: str, manifest: mf.Manifest, report: Report) -> list[str]:
    """Directories that may be the checkout, before checking them against `public`."""
    found = [os.path.join(os.path.dirname(store), manifest.public.path[-1])]
    exe = shutil.which("ghq")
    if exe is None:
        report.add("note", "ghq is not installed; looked only beside the sidecar")
        return found
    roots = _ghq(exe, "root", "--all")
    listed = _ghq(exe, "list", "-p") if roots is not None else None
    if roots is None or listed is None:
        report.add("note", "ghq failed; looked only beside the sidecar")
        return found
    want = manifest.public.key()
    for path in listed:
        for root in roots:
            rel = os.path.relpath(path, root)
            if rel.startswith(".."):
                continue
            parts = rel.split(os.sep)
            if len(parts) >= 3 and RepoId(parts[0], tuple(parts[1:])).key() == want:
                found.append(path)
    return found


def matching(store: str, manifest: mf.Manifest, report: Report) -> list[str]:
    """Working tree roots that match `public` and have a remote, each once."""
    seen: dict[str, str] = {}
    for path in candidates(store, manifest, report):
        if not os.path.isdir(path):
            continue
        top = git.toplevel(path)
        if top is None or not git.same_path(top, path):
            continue
        real = os.path.realpath(top)
        if real in seen:
            continue
        if not git.remotes(top):
            report.add(
                "note",
                f"{top}: no remote, so it cannot be checked against public; pass its path",
            )
            continue
        if check_checkout(manifest.public, top).ok:
            seen[real] = top
    return list(seen.values())


def _notes(report: Report) -> str:
    notes = [message for state, message in report.lines if state == "note"]
    return f" ({'; '.join(notes)})" if notes else ""


def find_checkout(
    store: str, manifest: mf.Manifest, report: Report, *, interactive: bool
) -> str:
    first = len(report.lines)
    found = matching(store, manifest, report)
    if len(found) == 1:
        return found[0]
    what = (
        "no checkout" if not found else f"{len(found)} checkouts ({', '.join(found)})"
    )
    if not interactive:
        raise NotFound(
            f"found {what} of {manifest.public}{_notes(report)}; pass the checkout's path"
        )
    # Show the search notes before asking, and only there.
    notes = Report(lines=report.lines[first:])
    del report.lines[first:]
    notes.print_messages(sys.stderr)
    answer = input(f"Found {what} of {manifest.public}. Checkout path: ").strip()
    if not answer:
        raise NotFound("no checkout given")
    return os.path.abspath(os.path.expanduser(answer))
