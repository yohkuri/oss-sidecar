"""`sidecar unlink`: remove the clone's link and the items the tool owns.

It works from the ownership records alone, so it also works after the
sidecar was moved or deleted, and can run again after a partial failure.
`--dry-run` builds the same plan and changes nothing, not even the lock file.
See "Unlinking" in docs/design.md.
"""

from __future__ import annotations

import contextlib
import os
from dataclasses import dataclass, field

from . import connection as conn
from . import git, link, ownership
from .report import Report


class UnlinkError(Exception):
    pass


@dataclass
class Plan:
    """What is gone (or would be) and what stays, across the clone."""

    gone: set[str] = field(default_factory=set)  # absolute paths removed
    # worktree root -> item paths left behind
    kept: dict[str, set[str]] = field(default_factory=dict)
    # worktree roots that could not be checked
    unreachable: list[str] = field(default_factory=list)


def git_dirs(common_dir: str, main: str | None) -> list[tuple[str, str | None]]:
    """(Git directory, worktree root) for the main worktree and every linked one."""
    found: list[tuple[str, str | None]] = [(common_dir, main)]
    base = os.path.join(common_dir, "worktrees")
    with contextlib.suppress(FileNotFoundError):
        for name in sorted(os.listdir(base)):
            gd = os.path.join(base, name)
            if not os.path.isdir(gd):
                continue  # such as a .DS_Store
            try:
                with open(os.path.join(gd, "gitdir"), encoding="utf-8") as f:
                    target = f.read().strip()
            except OSError:
                found.append((gd, None))
                continue
            # `git worktree add --relative-paths` records it relative to this directory.
            found.append(
                (gd, os.path.dirname(os.path.normpath(os.path.join(gd, target))))
            )
    return found


def _remove_gemini(wt: str, item: dict, plan: Plan, report: Report) -> bool:
    path = os.path.join(wt, conn.GEMINI)
    if not os.path.lexists(path):
        return True
    targets = {item.get("target")}
    if item.get("state") == "pending" and item.get("previous"):
        targets.add(item["previous"])  # a replacement cut off before its rename
    if not os.path.islink(path) or os.readlink(path) not in targets:
        report.problem("changed", f"{path}: no longer the tool's; left alone")
        return False
    if not git.ignored_untracked(wt, conn.GEMINI):
        report.problem("skipped", f"{path}: tracked or not ignored now; left alone")
        return False
    if not report.dry_run:
        os.unlink(path)
    plan.gone.add(path)
    report.add("removed", path)
    return True


def _pending_codex_is_ours(
    directory: str, store: str | None
) -> tuple[bool, str | None]:
    """A .codex/ left by a call cut off before it was recorded as done is the
    tool's only if it holds nothing but what the tool writes. Returns
    (ours, the expected sha256 of config.toml)."""
    names = os.listdir(directory)
    if not names:
        return True, None
    if names != [conn.CODEX_CONFIG] or store is None:
        return False, None
    expected = ownership.sha256(conn.codex_config(store))
    return ownership.sha256_file(
        os.path.join(directory, conn.CODEX_CONFIG)
    ) == expected, expected


def _remove_codex(
    wt: str, item: dict, store: str | None, plan: Plan, report: Report
) -> bool:
    directory = os.path.join(wt, conn.CODEX_DIR)
    if not os.path.lexists(directory):
        return True
    if (
        not os.path.islink(directory)
        and os.path.isdir(directory)
        and item.get("state") == "pending"
    ):
        ours, expected = _pending_codex_is_ours(directory, store)
        item = (
            {**item, "sha256": expected, **ownership.dir_fingerprint(directory)}
            if ours
            else item
        )
    if os.path.islink(directory) or not ownership.dir_matches(directory, item):
        report.problem(
            "changed", f"{directory}/: replaced since the tool made it; left alone"
        )
        return False
    if not git.ignored_untracked(wt, conn.CODEX_DIR, directory=True):
        report.problem(
            "skipped", f"{directory}/: tracked or not ignored now; left alone"
        )
        return False
    config = os.path.join(directory, conn.CODEX_CONFIG)
    others = [n for n in os.listdir(directory) if n != conn.CODEX_CONFIG]
    if os.path.lexists(config):
        if os.path.islink(config) or ownership.sha256_file(config) != item.get(
            "sha256"
        ):
            report.problem(
                "changed", f"{config}: changed since the tool wrote it; left alone"
            )
            return False
        if not report.dry_run:
            os.unlink(config)
        report.add("removed", config)
    if others:
        report.problem(
            "kept",
            f"{directory}/: holds files the tool did not write ({', '.join(sorted(others))})",
        )
        return False
    if not report.dry_run:
        os.rmdir(directory)
    plan.gone.add(directory)
    report.add("removed", f"{directory}/")
    return True


def _settings_root(entry: dict, roots: dict[str, str | None]) -> str | None:
    gd = entry.get("git_dir")
    if not gd:
        return None
    for known, root in roots.items():
        if git.same_path(known, gd):
            return root
    return None


def _clean_settings(
    entry: dict,
    root: str | None,
    common_dir: str,
    keep_deny: bool,
    plan: Plan,
    report: Report,
) -> dict | None:
    """Remove the tool's entries from one settings file. Returns what stays recorded."""
    label = entry.get("file", "settings.local.json")
    if root is None:
        report.problem(
            "kept",
            f"{label}: its worktree cannot be found; the record keeps the entries",
        )
        return entry
    why = git.worktree_problem(root, common_dir, entry.get("git_dir"))
    if why:
        report.problem("kept", f"{label}: {why}; the record keeps the entries")
        return entry
    path = os.path.join(root, entry.get("rel", conn.SETTINGS))
    claude_dir = os.path.dirname(path)
    if not os.path.lexists(path):
        if entry.get("created_dir") and not report.dry_run:
            with contextlib.suppress(OSError):
                os.rmdir(claude_dir)
        return None
    if os.path.islink(claude_dir) or os.path.islink(path) or not os.path.isfile(path):
        report.problem(
            "kept", f"{path}: a symlink or not a regular file now; left alone"
        )
        return entry
    if not git.ignored_untracked(root, conn.SETTINGS):
        report.problem("kept", f"{path}: tracked or not ignored now; left alone")
        return entry
    remove = {
        key: list(values) for key, values in entry.get("added", {}).items() if values
    }
    left = {}
    if keep_deny and conn.CODEX_DENY in remove.get("deny", []):
        deny = remove["deny"]
        left["deny"] = [value for value in deny if value == conn.CODEX_DENY]
        remove["deny"] = [value for value in deny if value != conn.CODEX_DENY]
        if not remove["deny"]:
            del remove["deny"]
    try:
        _, _, removed, deleted = conn.merge_settings(
            root,
            {},
            remove,
            delete_if_empty=bool(entry.get("created_file")) and not left,
            write=not report.dry_run,
        )
    except conn.SettingsError as e:
        report.problem("error", str(e))
        return entry
    for key, values in removed.items():
        for value in values:
            report.add("dropped", f"{key} {value} from {path}")
    if deleted:
        plan.gone.add(path)
        report.add("removed", path)
        if not left and entry.get("created_dir"):
            if report.dry_run:
                if os.listdir(claude_dir) == [os.path.basename(path)]:
                    report.add("removed", f"{claude_dir}/")
            else:
                with contextlib.suppress(OSError):
                    os.rmdir(claude_dir)  # only when empty
                    report.add("removed", f"{claude_dir}/")
    return {**entry, "added": left} if left else None


@git.per_command
def run(cwd: str, *, dry_run: bool = False, report: Report | None = None) -> Report:
    """Unlink and return the report. Pass report to keep what was done when an
    exception stops the run partway."""
    report = report if report is not None else Report()
    report.dry_run = dry_run
    git.require()
    if not os.path.isdir(cwd):
        raise UnlinkError(f"{cwd} is not a directory")
    top = git.toplevel(cwd)
    if top is None:
        raise UnlinkError(f"{cwd} is not inside a Git working tree")
    common_dir = git.common_dir(top)
    plan = Plan()

    lock = contextlib.nullcontext() if dry_run else ownership.lock(common_dir)
    with lock:
        listed = git.worktrees(top)
        main = git.main_root(top, common_dir, listed)
        # Read every record first, so that an unreadable one stops unlink
        # before it changes anything.
        common = ownership.load(common_dir)
        records = git_dirs(common_dir, main)
        loaded = {
            gd: common if gd == common_dir else ownership.load(gd) for gd, _ in records
        }

        # 1. The link and the clone's other oss-sidecar.* keys go first.
        for key in git.config_keys(top, r"^oss-sidecar\."):
            if not dry_run:
                git.config_unset_all(top, key)
            report.add("unset", key)

        roots: dict[str, str | None] = {}

        # 2. Owned items in each worktree whose directory exists and is that worktree.
        for git_dir, path in records:
            record = loaded[git_dir]
            why = (
                "its root is unknown from here"
                if path is None
                else git.worktree_problem(path, common_dir, git_dir)
            )
            roots[git_dir] = path if why is None else None
            if not record["items"]:
                continue
            if why is not None:
                report.problem(
                    "kept",
                    f"{path or git_dir}: {why}; its record keeps {len(record['items'])} item(s)",
                )
                plan.kept[path or git_dir] = {i["path"] for i in record["items"]}
                plan.unreachable.append(path or git_dir)
                continue
            assert path is not None  # a worktree with no known root is unreachable
            remaining = []
            for item in record["items"]:
                if item.get("kind") == "symlink":
                    gone = _remove_gemini(path, item, plan, report)
                elif item.get("kind") == "codex":
                    gone = _remove_codex(path, item, common.get("store"), plan, report)
                else:
                    report.problem("kept", f"{path}: unknown item {item!r}")
                    gone = False
                if not gone:
                    remaining.append(item)
                    plan.kept.setdefault(path, set()).add(item["path"])
            if not dry_run:
                record["items"] = remaining
                if record is not common:
                    ownership.save(git_dir, record)

        # 3. The tool's entries in each settings file it edited.
        removed = {
            entry["id"] for entry in link.removed_worktree_settings(common, common_dir)
        }
        for entry_id in removed if not dry_run else ():
            ownership.drop_shared(common, entry_id)
        shared_file = main is not None and not conn.settings_per_worktree(main)
        settings_open = []
        for entry in [
            e
            for e in common.get("shared", [])
            if e.get("kind") == "settings" and e["id"] not in removed
        ]:
            root = _settings_root(entry, roots)
            # The deny for .codex/ stays while a .codex/ it protects remains.
            if shared_file:
                keep_deny = any(conn.CODEX_DIR in items for items in plan.kept.values())
            else:
                keep_deny = conn.CODEX_DIR in plan.kept.get(root or "", set())
            left = _clean_settings(entry, root, common_dir, keep_deny, plan, report)
            if left is not None:
                settings_open.append(left)
            if not dry_run:
                if left is None:
                    ownership.drop_shared(common, entry["id"])
                else:
                    ownership.put_shared(common, left)

        # 4. The info/exclude block goes last, keeping the patterns that still
        # hide something left behind, the tool's or not.
        still: set[str] = set()
        for name, pattern in conn.PATTERNS.items():
            for root, items in plan.kept.items():
                if name in items or (
                    name == conn.SETTINGS and root in plan.unreachable
                ):
                    still.add(pattern)
            for root in filter(None, roots.values()):
                path = os.path.join(root, name)
                if (
                    os.path.lexists(path)
                    and path not in plan.gone
                    and not git.tracked(root, name)
                ):
                    still.add(pattern)
                    owned = name in plan.kept.get(root, set())
                    if not owned and name != conn.SETTINGS:
                        report.add("left", f"{path}: not the tool's; unlink leaves it")
        # Anything of the tool's still open keeps the record, and with it the block.
        others_open = bool(plan.kept or settings_open)
        entry = ownership.find_shared(common, "exclude")
        if entry is not None:
            ours = set(entry.get("patterns", [])) - still
            remaining = sorted(set(entry.get("patterns", [])) & still)
            block = conn.read_exclude_block(common_dir)
            for pattern in sorted(ours):
                if pattern in block:
                    report.add("dropped", f"{pattern} from {entry['file']}")
            hand_over = bool(remaining) and not others_open
            for pattern in [p for p in remaining if p in block] if hand_over else []:
                report.add(
                    "note",
                    f"{pattern} stays in {entry['file']}, outside the tool's block, since it hides a file left behind",
                )
            if not dry_run:
                conn.edit_exclude_block(
                    common_dir, lambda b: [line for line in b if line not in ours]
                )
                if hand_over:
                    conn.hand_over_exclude_block(common_dir)
                if remaining and not hand_over:
                    ownership.put_shared(common, {**entry, "patterns": remaining})
                else:
                    ownership.drop_shared(common, "exclude")

        # 5. The sidecar's path stays in the common record until its last entry closes.
        moved = list(common.get("moved", []))
        if not dry_run:
            if not common["items"] and not common.get("shared") and not plan.kept:
                common.pop("store", None)
                common.pop("moved", None)
            ownership.save(common_dir, common)

    for path in moved:
        report.add("note", f"moved aside earlier, still in the sidecar: {path}")
    connection_paths = {conn.GEMINI, conn.SETTINGS}
    for ref in git.stash_refs(top):
        held = [
            p
            for p in git.stash_paths(top, ref)
            if p in connection_paths or p.startswith(conn.CODEX_DIR + "/")
        ]
        if held:
            report.problem(
                "stash", f"{ref} holds {', '.join(held)}; popping it brings them back"
            )
    report.add(
        "note", "Codex sessions resumed later keep the sidecar grant they started with"
    )
    return report
