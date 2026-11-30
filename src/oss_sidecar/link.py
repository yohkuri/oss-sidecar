"""`sidecar link`: create or repair the connection between a checkout and its sidecar.

See "Linking" in docs/design.md.
"""

from __future__ import annotations

import contextlib
import os
import sys
from dataclasses import dataclass

from . import connection as conn
from . import git, items, locate, ownership
from . import manifest as mf
from .public import check_checkout
from .report import Report

STORE_KEY = "oss-sidecar.store"  # the link, in each clone's local Git config
# The sidecar's directory name the guard skips in this clone. Only `link` sets
# or clears it: a hook that did would let a staged leak exempt itself.
ALLOW_KEY = "oss-sidecar.allowName"
_LEGACY_POINTERS = {
    "CLAUDE.local.md": " It can stop Claude Code from reading AGENTS.md.",
    "AGENTS.override.md": "",
}


class LinkError(Exception):
    pass


@dataclass
class Target:
    store: str  # real path
    checkout: str  # root of the worktree link ran for
    common_dir: str
    worktrees: list[git.Worktree]
    main: str | None  # the main worktree's root, when known
    manifest: mf.Manifest


# --- checks ---------------------------------------------------------------------


def check_paths(store: str, worktree_paths: list[str]) -> str | None:
    """Why the sidecar's location is unacceptable, or None. store is a real path."""
    home = os.path.expanduser("~")
    if conn.contains(store, home):
        return f"the sidecar {store} is the home directory or contains it"
    for path in worktree_paths:
        if conn.contains(path, store) or conn.contains(store, path):
            return f"the sidecar {store} and the worktree {path} contain one another"
    try:
        if os.stat(store).st_uid != os.getuid():
            return f"the sidecar {store} is not owned by you"
    except OSError as e:
        return f"the sidecar {store}: {e.strerror}"
    return None


def resolve(
    store: str, checkout: str, *, explicit: bool, strict: bool = True, manifest: mf.Manifest | None = None
) -> tuple[Target, str | None]:
    """Load and check everything `link` needs. Returns the target and the
    provisional `public` to record, if any. Raises LinkError. Hooks pass
    strict=False: an invalid module or a newer manifest turns modules off
    there, rather than failing the link. A caller that already loaded the
    sidecar's manifest passes it."""
    if not os.path.isdir(store):
        raise LinkError(f"the sidecar {store} does not exist")
    store = os.path.realpath(store)
    if manifest is None:
        try:
            manifest = mf.load(store)
        except mf.ManifestError as e:
            raise LinkError(str(e)) from None
    problems = manifest.problems() if strict else []
    if problems:
        raise LinkError("; ".join(problems))
    if not os.path.isdir(checkout):
        raise LinkError(f"{checkout} is not a directory")
    top = git.toplevel(checkout)
    if top is None:
        raise LinkError(f"{checkout} is not inside a Git working tree")
    worktrees = git.worktrees(top)
    if not worktrees or worktrees[0].bare:
        raise LinkError("a bare repository with worktrees is not supported")
    common = git.common_dir(top)
    check = check_checkout(manifest.public, top)
    provisional = None
    if not check.ok:
        if not explicit or git.remotes(top):
            raise LinkError(f"{top}: {check.reason}")
        provisional = str(manifest.public)
    main = git.main_root(top, common, worktrees)
    paths = [w.path for w in worktrees[1:]] + [p for p in (main, top) if p]
    reason = check_paths(store, paths)
    if reason:
        raise LinkError(reason)
    return Target(store, top, common, worktrees, main, manifest), provisional


def resolve_existing(store: str, checkout: str) -> Target:
    """Check an existing link, including those with a newer manifest."""
    if not os.path.isabs(store):  # A link may be read from different working directories.
        raise LinkError(f"the link {store} is not an absolute path")
    target, _ = resolve(store, checkout, explicit=False, strict=False)
    return target


def reachable(target: Target, report: Report) -> list[tuple[str, str]]:
    """(root, Git directory) of each worktree whose directory exists and is that worktree."""
    found = []
    for index, wt in enumerate(target.worktrees):
        path = target.main if index == 0 else wt.path
        if path is None:
            report.problem("skipped", "the main worktree: its root is unknown from here (separate Git directory); run the command there")
            continue
        gd, why = git.worktree_git_dir(path, target.common_dir, target.common_dir if index == 0 else None)
        if gd is None:
            missing = why == "its directory is missing"
            report.add("skipped", f"{path}: {why}", attention=not missing)
            continue
        if index > 0 and git.same_path(gd, target.common_dir):
            report.problem("skipped", f"{path}: listed as a linked worktree but holds the main Git directory")
            continue
        found.append((path, gd))
    return found


def name_at_head(top: str, name: str) -> str | None:
    """A tracked path at HEAD, or in the index before the first commit, whose
    name, text or symlink target holds name; None when none does. Files are
    read as the guard reads them: binary ones are skipped, and no attribute
    applies. A partial clone fetches nothing for this: a sparse checkout
    would otherwise fetch every blob outside its cone, one by one. Raises
    GitError, also when an object is missing."""
    env = git.no_lazy_fetch(top)
    head = git.has_head(top, env=env)
    links = {}
    for path, mode, oid in git.tree_entries(top, head=head, env=env):
        if name in path:
            return path
        if mode == git.SYMLINK_MODE:
            links[oid] = path
    targets = git.blobs(top, list(links), env=env)
    if len(targets) < len(links):
        raise git.GitError("some symlinks at HEAD are missing from this partial clone")
    for oid, target in targets.items():
        if name in git.decode(target):
            return links[oid]
    where = ["HEAD"] if head else ["--cached"]
    grep = [*git.plain_attributes(top), "grep", "-l", "-z", "-I", "-F", "--no-color", "--no-textconv", "-e", name, *where, "--"]
    proc = git.run(grep, top, check=False, env=env)
    # A blob it cannot read is only an error message: the exit status stays 1, as for no match.
    if proc.returncode == 1 and not proc.stderr.strip():
        return None
    if proc.returncode != 0:
        raise git.GitError(f"git grep: {git.decode(proc.stderr).strip() or 'exit ' + str(proc.returncode)}")
    return git.decode(proc.stdout.split(b"\0", 1)[0]).removeprefix("HEAD:")


def _ensure_allow_name(target: Target, allow_name: bool, report: Report) -> None:
    """Set the guard's exception for the sidecar's directory name when the
    name is already in the files tracked at HEAD, or when asked; clear it
    otherwise."""
    name = os.path.basename(target.store)
    current = git.config_get(target.checkout, ALLOW_KEY)
    if allow_name:
        why = "as --allow-name asked"
    else:
        try:
            where = name_at_head(target.checkout, name)
        except git.GitError as e:
            report.problem(
                "skipped",
                f"{ALLOW_KEY}: cannot tell whether the files at HEAD already hold {name} ({e}); left as it is. "
                "If they do, run sidecar link --allow-name",
            )
            return
        why = f"since {where} at HEAD already holds it" if where is not None else None
    if why is None:
        if current is not None:
            git.config_unset_all(target.checkout, ALLOW_KEY)
            report.add("unset", f"{ALLOW_KEY}: the guard checks the name {name} again")
        return
    if current != name:
        git.config_set(target.checkout, ALLOW_KEY, name)
        report.add("set", f"{ALLOW_KEY} = {name}: the guard skips the sidecar's directory name in this clone, {why}")
    else:
        report.add("ok", f"{ALLOW_KEY} = {name}, {why}")


# --- items ----------------------------------------------------------------------


def _ensure_exclude(target: Target, worktrees: list[tuple[str, str]], common: dict, report: Report) -> None:
    """Put names the public .gitignore does not cover into the marked info/exclude block.

    The patterns are recorded before the block is written, so a failure in
    between leaves them recognized as the tool's.
    """
    # Drop the anchor but keep a directory's trailing slash for check-ignore.
    names = {pattern.removeprefix("/"): pattern for pattern in conn.PATTERNS.values()}
    remaining = names.copy()
    for path, _ in worktrees:
        if not remaining:
            break
        ignored = git.ignored_among(path, list(remaining))
        unignored = [name for name in remaining if name not in ignored]
        # A tracked path is never ignored, and a pattern would not hide it.
        tracked = git.tracked_among(path, unignored)
        for name in unignored:
            if name not in tracked:
                del remaining[name]
    needed = [pattern for name, pattern in names.items() if name not in remaining]
    if not needed:
        return
    block = conn.read_exclude_block(target.common_dir)
    missing = [pattern for pattern in needed if pattern not in block]
    if not missing:
        return
    file = conn.exclude_path(target.common_dir)
    entry = ownership.find_shared(common, "exclude") or {"id": "exclude", "kind": "exclude", "file": file, "patterns": []}
    entry["patterns"] = sorted(set(entry["patterns"]) | set(missing))
    ownership.put_shared(common, entry)
    ownership.save(target.common_dir, common)
    conn.edit_exclude_block(target.common_dir, lambda block: block + [p for p in missing if p not in block])
    for pattern in missing:
        report.add("added", f"{pattern} to {file}")


def _replace_symlink(path: str, want: str, git_dir: str) -> None:
    """Point the symlink at want by one rename. The temporary link lives in
    the Git directory, which Git never shows, when that is on the same file
    system; otherwise the old link is removed first."""
    tmp_dir = os.path.join(git_dir, ownership.RECORD_DIR)
    os.makedirs(tmp_dir, exist_ok=True)
    if os.stat(tmp_dir).st_dev != os.stat(os.path.dirname(path)).st_dev:
        os.unlink(path)
        os.symlink(want, path)
        return
    tmp = os.path.join(tmp_dir, f"{os.path.basename(path)}.tmp")
    with contextlib.suppress(FileNotFoundError):
        os.unlink(tmp)  # left by an earlier call that was cut off
    os.symlink(want, tmp)
    os.replace(tmp, path)


def _ensure_gemini(wt: str, record: dict, git_dir: str, store: str, report: Report) -> None:
    # Ignored first, so that a path link leaves alone needs no look at HEAD.
    if not git.ignored(wt, conn.GEMINI):
        report.problem("skipped", f"{os.path.join(wt, conn.GEMINI)}: tracked or not ignored here")
        return
    found = items.inspect_gemini(wt, record, store, lambda: True)
    path, want, item = found.path, found.want, found.item
    if found.kind == items.TRACKED:
        report.problem("skipped", f"{path}: tracked or not ignored here")
        return
    if found.kind == items.OK:
        assert item is not None
        if item.get("state") != "done" or item.get("target") != want:
            item.update(state="done", target=want)
            item.pop("previous", None)
            ownership.save(git_dir, record)
        report.add("ok", path)
        return
    if found.kind == items.STALE:
        # Record the replacement first, so a call cut off in between still knows the link.
        ownership.put_item(record, {"path": conn.GEMINI, "kind": "symlink", "target": want, "previous": found.current, "state": "pending"})
        ownership.save(git_dir, record)
        _replace_symlink(path, want, git_dir)
        ownership.put_item(record, {"path": conn.GEMINI, "kind": "symlink", "target": want, "state": "done"})
        ownership.save(git_dir, record)
        report.add("replaced", f"{path} -> {want}")
        return
    if found.kind in (items.USED, items.FOREIGN):
        if item is not None:
            ownership.drop_item(record, conn.GEMINI)  # the record names another target
            ownership.save(git_dir, record)
        if found.kind == items.USED:
            report.add("used", f"{path}: identical to the tool's, but not created by it; unlink leaves it")
        else:
            report.problem("foreign", f"{path}: not the tool's; left alone")
        return
    if found.kind != items.ABSENT:
        raise AssertionError(found.kind)
    item = {"path": conn.GEMINI, "kind": "symlink", "target": want, "state": "pending"}
    ownership.put_item(record, item)
    ownership.save(git_dir, record)
    os.symlink(want, path)  # fails if the path appeared meanwhile
    item["state"] = "done"
    ownership.save(git_dir, record)
    report.add("created", f"{path} -> {want}")


def _move_aside(src: str, target: Target, git_dir: str, common: dict, report: Report) -> bool:
    if not conn.state_usable(target.store):
        report.problem("foreign", f"{src}: cannot move it aside, since .state/ is not an ignored, untracked directory in the sidecar")
        return False
    parts = [conn.clone_id(target.common_dir), conn.worktree_id(git_dir, target.common_dir)]
    try:
        dest = conn.move_aside(src, target.store, parts)
    except OSError as e:
        report.problem("foreign", f"{src}: cannot move it aside: {e}")
        return False
    common.setdefault("moved", []).append(dest)
    ownership.save(target.common_dir, common)
    report.add("moved", f"{src} -> {dest}")
    return True


def _record_codex(record: dict, git_dir: str, directory: str, content: bytes) -> None:
    ownership.put_item(
        record,
        {
            "path": conn.CODEX_DIR,
            "kind": "codex",
            "state": "done",
            "sha256": ownership.sha256(content),
            **ownership.dir_fingerprint(directory),
        },
    )
    ownership.save(git_dir, record)


def _ensure_codex(
    wt: str, record: dict, git_dir: str, target: Target, common: dict, report: Report, previous: str | None = None
) -> bool:
    """Returns whether the tool owns this worktree's .codex/ afterwards.

    previous is the sidecar the link named before this call, whose content a
    record cut off before done may still hold.
    """
    found = items.inspect_codex(
        wt, record, target.store, previous, lambda: git.ignored(wt, conn.CODEX_DIR, directory=True)
    )
    directory, config = found.directory, found.config_path
    where = directory + "/"
    if found.kind == items.TRACKED:
        report.problem("skipped", f"{where}: the project tracks files there; Codex loads them, and the tool writes nothing")
        return False
    if found.kind == items.NOT_DIR:
        report.problem("foreign", f"{where}: not a directory the tool made; left alone")
        return False
    if found.kind == items.NOT_IGNORED:
        report.problem("skipped", f"{where}: not ignored here")
        return False
    if found.kind == items.ABSENT:
        want = found.want
        ownership.put_item(record, {"path": conn.CODEX_DIR, "kind": "codex", "state": "pending"})
        ownership.save(git_dir, record)
        os.mkdir(directory)  # fails if the path appeared meanwhile
        with open(config, "xb") as f:
            f.write(want)
        _record_codex(record, git_dir, directory, want)
        report.add("created", f"{where}{conn.CODEX_CONFIG}")
        return True
    if found.kind in (items.USED, items.FOREIGN):
        if found.item is not None:
            ownership.drop_item(record, conn.CODEX_DIR)
            ownership.save(git_dir, record)
        if found.kind == items.USED:
            report.add("used", f"{where}: identical to the tool's, but not created by it; unlink leaves it")
        else:
            report.problem("foreign", f"{where}: holds content the tool did not write; sidecar codex refuses until you remove it")
        return False
    if found.kind != items.OWNED:
        raise AssertionError(found.kind)

    for name in found.extra:
        _move_aside(os.path.join(directory, name), target, git_dir, common, report)
    # Read config.toml after the moves: on a case-insensitive file system,
    # one of them may have been config.toml under another spelling.
    assert found.item is not None
    state, current = items.codex_config_state(directory, found.item, target.store, found.previous)
    want = found.want
    if state == items.OK:
        report.add("ok", where)
    else:
        # Someone may have removed it since it was read; then there is nothing to clear.
        if state == items.STALE:
            with contextlib.suppress(FileNotFoundError):
                os.unlink(config)  # the tool's own earlier content, e.g. for a previous sidecar
        elif state == items.CHANGED and os.path.lexists(config) and not _move_aside(config, target, git_dir, common, report):
            return True
        with open(config, "xb") as f:
            f.write(want)
        report.add("restored" if current is not None else "created", f"{where}{conn.CODEX_CONFIG}")
    _record_codex(record, git_dir, directory, want)
    return True


def _ensure_settings(root: str, root_git_dir: str, target: Target, deny: bool, common: dict, report: Report) -> None:
    path = os.path.join(root, conn.SETTINGS)
    claude_dir = os.path.dirname(path)
    blocked = conn.settings_path_problem(root)
    if blocked:
        report.problem(*blocked)
        return
    if not git.ignored_untracked(root, conn.SETTINGS):
        report.problem("skipped", f"{path}: tracked or not ignored here")
        return
    wanted = {"additionalDirectories": [target.store]}
    if deny:
        wanted["deny"] = [conn.CODEX_DENY]
    entry_id = f"settings:{root_git_dir}"
    entry = ownership.find_shared(common, entry_id) or {
        "id": entry_id, "kind": "settings", "git_dir": root_git_dir, "rel": conn.SETTINGS, "added": {},
    }
    entry["file"] = path
    # Entries the tool added for a previous sidecar go.
    stale = [d for d in entry["added"].get("additionalDirectories", []) if d != target.store]
    try:
        missing = conn.settings_missing(path, wanted)
    except conn.SettingsError as e:
        report.problem("error", str(e))
        return

    # Record what is about to be added before writing it, so that a failure
    # in between leaves it recognized as the tool's.
    existed = os.path.lexists(path)
    made_dir = not os.path.isdir(claude_dir)
    if made_dir:
        entry["created_dir"] = True
    if not existed:
        entry["created_file"] = True
    for key, values in missing.items():
        entry["added"][key] = sorted(set(entry["added"].get(key, [])) | set(values))
    if missing or stale or made_dir:
        ownership.put_shared(common, entry)
        ownership.save(target.common_dir, common)
    if made_dir:
        with contextlib.suppress(FileExistsError):
            os.mkdir(claude_dir)
    try:
        existed_now, added, removed, _ = conn.merge_settings(path, wanted, {"additionalDirectories": stale} if stale else {})
    except conn.SettingsError as e:
        report.problem("error", str(e))
        return
    if existed_now and not existed:
        entry["created_file"] = False  # someone else created it meanwhile
    for key, values in removed.items():
        entry["added"][key] = [v for v in entry["added"].get(key, []) if v not in values]
    # After the merge no stale entry is in the file, whether it removed one
    # or someone already had, so the record lets go of them all.
    entry["added"]["additionalDirectories"] = [v for v in entry["added"].get("additionalDirectories", []) if v not in stale]
    entry["added"] = {k: v for k, v in entry["added"].items() if v}
    if entry["added"] or entry.get("created_dir"):
        ownership.put_shared(common, entry)
    else:
        ownership.drop_shared(common, entry_id)
    ownership.save(target.common_dir, common)
    for key, values in removed.items():
        for value in values:
            report.add("dropped", f"{key} {value} from {path}")
    for key, values in added.items():
        for value in values:
            report.add("added", f"{key} {value} to {path}")
    if not added and not removed:
        report.add("ok", path)


def removed_worktree_settings(common: dict, common_dir: str) -> list[dict]:
    """Settings entries of linked worktrees that `git worktree remove` deleted.

    Removing a worktree deletes its Git directory and its files, the settings
    file among them, so nothing is left to clean.
    """
    gone = []
    for entry in common.get("shared", []):
        gd = entry.get("git_dir")
        if entry.get("kind") != "settings" or not gd or git.same_path(gd, common_dir):
            continue
        if not os.path.isdir(gd) and not os.path.lexists(entry.get("file", "")):
            gone.append(entry)
    return gone


def report_legacy(wt: str, store: str, report: Report) -> None:
    for name, note in _LEGACY_POINTERS.items():
        path = os.path.join(wt, name)
        if os.path.islink(path) and conn.contains(store, path):
            report.problem("legacy", f"{path} points into the sidecar; remove it by hand once the hooks inject the paths.{note}")


# --- the command ----------------------------------------------------------------


def connect(target: Target, provisional: str | None, report: Report, *, allow_name: bool = False) -> None:
    """Write the link and the connection items. The caller holds the lock."""
    common = ownership.load(target.common_dir)
    previous = common.get("store")
    # Find the worktrees and read their records first, so that an unreadable
    # record stops link before it changes anything.
    worktrees = reachable(target, report)
    records = {gd: common if git.same_path(gd, target.common_dir) else ownership.load(gd) for _, gd in worktrees}
    if git.config_get(target.checkout, STORE_KEY) != target.store:
        git.config_set(target.checkout, STORE_KEY, target.store)
        report.add("set", f"oss-sidecar.store = {target.store}")
    if provisional is not None and git.config_get(target.checkout, "oss-sidecar.public") != provisional:
        git.config_set(target.checkout, "oss-sidecar.public", provisional)
        report.add("set", f"oss-sidecar.public = {provisional} (provisional: the checkout has no remote yet)")
    if previous and previous != target.store:
        report.add("note", f"the link moves from {previous}")
    common["store"] = target.store
    ownership.save(target.common_dir, common)
    _ensure_allow_name(target, allow_name, report)

    for entry in removed_worktree_settings(common, target.common_dir):
        ownership.drop_shared(common, entry["id"])
        ownership.save(target.common_dir, common)
    _ensure_exclude(target, worktrees, common, report)
    owns_codex: dict[str, bool] = {}
    for path, git_dir in worktrees:
        record = records[git_dir]
        _ensure_gemini(path, record, git_dir, target.store, report)
        owns_codex[path] = _ensure_codex(path, record, git_dir, target, common, report, previous)
        report_legacy(path, target.store, report)

    if target.main is None:
        report.problem("skipped", "settings.local.json: the main worktree's root is unknown from here")
    elif conn.settings_per_worktree(target.main):
        for path, git_dir in worktrees:
            _ensure_settings(path, git_dir, target, owns_codex[path], common, report)
    else:
        for path, git_dir in worktrees:
            if git.same_path(git_dir, target.common_dir):
                _ensure_settings(path, git_dir, target, any(owns_codex.values()), common, report)
                break
    if not os.path.isfile(os.path.join(target.store, conn.CONFIG_MD)):
        report.problem("missing", f"{os.path.join(target.store, conn.CONFIG_MD)}: GEMINI.md points at it")


@git.per_command
def run(
    checkout: str | None,
    cwd: str,
    *,
    interactive: bool | None = None,
    report: Report | None = None,
    allow_name: bool = False,
) -> Report:
    """Link and return the report. Pass report to keep what was done when an
    exception stops the run partway."""
    report = report if report is not None else Report()
    git.require()
    if interactive is None:
        interactive = sys.stdin.isatty()
    store = mf.find_store(cwd)
    if store is not None and checkout is None:
        try:
            manifest = mf.load(store)
        except mf.ManifestError as e:
            raise LinkError(str(e)) from None
        checkout = locate.find_checkout(store, manifest, report, interactive=interactive)
    start = checkout or cwd
    if not os.path.isdir(start):
        raise LinkError(f"{start} is not a directory")
    top = git.toplevel(start)
    if top is None:
        raise LinkError(f"{start} is not inside a Git working tree or a sidecar")
    common = git.common_dir(top)
    with ownership.lock(common):
        # Read the link again under the lock: an unlink may have just finished.
        if store is None:
            store = git.config_get(top, STORE_KEY)
            if store is None:
                raise LinkError(f"{top} is not linked yet; run sidecar link from the sidecar")
        target, provisional = resolve(store, top, explicit=True)
        connect(target, provisional, report, allow_name=allow_name)
    return report
