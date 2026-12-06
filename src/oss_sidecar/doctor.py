"""`sidecar doctor`: say what is wrong, and change nothing of the tool's or
the repositories'.

Run in a linked checkout, it checks the link, the clone's connection items
and records, and the sidecar. Run in the sidecar, it checks the sidecar
alone. In a clone the guard checks, it also checks the guard's Git hooks.
`--global` adds the hook registration of each agent. The advice it
gives follows what `link` would do, and what a connection item is, and
whether it is the tool's, comes from `items`, as for `link`. See "doctor"
under CLI in docs/design.md.
"""

from __future__ import annotations

import json
import os
import shlex
import shutil
import stat
import subprocess
import tomllib
from collections.abc import Mapping
from dataclasses import dataclass
from functools import cache

from . import agents as ag
from . import (
    codex_access,
    git,
    items,
    link,
    locate,
    ownership,
    prelude,
    session_start,
    unlink,
)
from . import connection as conn
from . import manifest as mf
from .agents import codex
from .connection import RULE_LIMIT as RULE_LIMIT
from .git_env import REPO_ENV
from .hook import ERROR_LOG, utf8
from .modules import guard, handoff
from .public import PROVISIONAL_KEY
from .report import Report

# Where Claude Code keeps the Project instructions setting, and its default.
INSTRUCTIONS_PLUGINS = ("agents-md@builtin", "cc-plugin-agents-md@builtin")
DEFAULT_INSTRUCTIONS = "claude-md-or-agents-md"
UNREADABLE = "link and unlink stop at it"
_CODEX_RETRUST = "restart Codex and trust the hooks in /hooks"


def _settings_name(path: str, store: str) -> bool:
    """Whether the settings file grants the sidecar."""
    try:
        data = json.loads(items.read_regular(path) or b"{}")
    except ValueError:
        return False
    perms = data.get("permissions") if isinstance(data, dict) else None
    dirs = perms.get("additionalDirectories") if isinstance(perms, dict) else None
    return isinstance(dirs, list) and store in dirs


def _codex_name(path: str, store: str) -> bool:
    """Whether the Codex config gives the sidecar as a writable root."""
    try:
        data = tomllib.loads((items.read_regular(path) or b"").decode("utf-8"))
    except ValueError, UnicodeDecodeError:
        return False
    table = data.get("sandbox_workspace_write")
    roots = table.get("writable_roots") if isinstance(table, dict) else None
    return isinstance(roots, list) and store in roots


# --- the sidecar ----------------------------------------------------------------


def check_sidecar(store: str, manifest: mf.Manifest, report: Report) -> bool:
    """Returns whether the sidecar's .state/ is usable."""
    if not utf8(store):
        report.problem(
            "not-utf8",
            f"{store}: not valid UTF-8, so hooks cannot tell agents the sidecar's paths",
        )
    path = manifest.path
    if manifest.newer:
        report.problem(
            "upgrade",
            f"{path}: version {manifest.version} is newer than this tool supports; upgrade oss-sidecar. "
            "Until then hooks run no module but the guard and repair nothing, and link refuses",
        )
    else:
        for key in manifest.unknown_keys:
            report.problem("unknown", f"{path}: unknown key {key}; hooks ignore it")
    for name, reason in manifest.invalid.items():
        report.problem(
            "invalid",
            f"{path}: [{name}] {reason}; hooks turn the module off, and link refuses",
        )
    if not (manifest.newer or manifest.unknown_keys or manifest.invalid):
        report.add("ok", path)

    config = os.path.join(store, conn.CONFIG_MD)
    try:
        info = os.stat(config)
    except OSError, ValueError:
        info = None
    if info is None or not stat.S_ISREG(info.st_mode):
        report.problem("missing", f"{config}: agents are pointed at it")
    else:
        size_problem = conn.rule_size_problem(config, info.st_size)
        if size_problem:
            report.problem("too-long", size_problem)
        # A sidecar path that is not UTF-8 drops the whole context, reported above.
        reason = codex.read_inline(config)[1] if utf8(store) else None
        if reason:
            report.problem(
                "path-only", f"{config}: {reason}; Codex gets its path, not its content"
            )
        if not (size_problem or reason):
            report.add("ok", config)

    usable = conn.state_usable(store)
    if not usable:
        report.problem(
            "not-ignored",
            f"{os.path.join(store, conn.STATE)}/: not an ignored, untracked directory in the sidecar; "
            "hooks log no failure there, and link moves nothing aside into it",
        )
    if manifest.translations is not None:
        from .modules import translations as tr  # only where a sidecar has translations

        if not tr.translations_usable(store):
            report.problem(
                "not-ignored",
                f"{os.path.join(store, tr.DIR)}/: not an ignored, untracked directory in the sidecar; "
                "sidecar tr records, promotes and prunes nothing until it is",
            )
    changed = session_start.uncommitted(store)
    if changed is None:
        report.unchecked(
            "unchecked",
            f"{store}: git status failed, so changes to config.md and the manifest are unknown",
        )
    elif changed:
        report.problem(
            "uncommitted",
            f"{store}: uncommitted changes to {', '.join(changed)}; they steer later sessions, so review them",
        )

    log = os.path.join(store, ERROR_LOG)
    content = items.read_regular(log) if usable else None
    # One failure per line: hook escapes anything else that would break one.
    lines = [
        line
        for line in (content or b"").decode("utf-8", "replace").split("\n")
        if line.strip()
    ]
    if lines:
        report.problem(
            "logged",
            f"{log}: {len(lines)} hook failure(s), the last: {lines[-1]}; delete the file once read",
        )
    return usable


def check_visibility(store: str, report: Report) -> None:
    """Whether the sidecar's push targets are private; nothing without one."""
    from . import visibility  # only where a sidecar is known

    for finding in visibility.check(store):
        if finding.state == "private":
            report.add("ok", finding.message)
        elif finding.state == "not-private":
            report.problem("not-private", finding.message)
        else:
            report.unchecked("unchecked", finding.message)


# --- the clone ------------------------------------------------------------------


@dataclass
class _Clone:
    store: str
    previous: str | None  # the sidecar the last explicit link verified
    state_usable: bool


def _ignore(
    wt: str, name: str, label: str, *, directory: bool, exists: bool, report: Report
) -> bool:
    """Report a connection path that is not ignored, and note an existing one
    that no .gitignore of the worktree hides, since tools that read only
    .gitignore still see it. Returns whether link can act on the path: it
    adds the tool's pattern to info/exclude, which a negation in a
    .gitignore outranks."""
    status = git.ignore_status(wt, name, directory=directory)
    if status is None:
        report.unchecked(
            "unchecked",
            f"{label}: git check-ignore failed, so whether it is ignored is unknown",
        )
        return False
    ignored, match = status
    if ignored:
        source = match[0] if match else ""
        if (
            exists
            and source
            and (os.path.isabs(source) or os.path.basename(source) != ".gitignore")
        ):
            report.add(
                "note",
                f"{label}: hidden by {source}, not by a .gitignore; tools that read only .gitignore, such as markdownlint, still see it",
            )
        return True
    # A negation in info/exclude itself comes before the tool's block, which link appends.
    in_exclude = match is not None and match[0].endswith(
        os.path.join("info", "exclude")
    )
    if in_exclude or git.would_ignore(
        wt, name, conn.PATTERNS[name], directory=directory
    ):
        report.problem(
            "not-ignored",
            f"{label}: not ignored here; sidecar link adds it to info/exclude",
        )
        return True
    negation = (
        f"{match[1]} in {match[0]}"
        if match is not None and match[1].startswith("!")
        else "a negation in a .gitignore"
    )
    report.problem(
        "not-ignored",
        f"{label}: un-ignored by {negation}; info/exclude cannot override that, so link leaves it alone",
    )
    return False


def _tracked(label: str, leaks: str | None, report: Report, project_note: str) -> None:
    if leaks:
        report.problem(
            "tracked",
            f"{label}: tracked, though {leaks}, so the index or a commit holds the sidecar's path. "
            "Remove it with git rm --cached, and from any commit that holds it",
        )
    else:
        report.add("note", f"{label}: {project_note}")


def _check_gemini(wt: str, record: dict, clone: _Clone, report: Report) -> None:
    path = os.path.join(wt, conn.GEMINI)

    def ignored() -> bool:
        return _ignore(
            wt,
            conn.GEMINI,
            path,
            directory=False,
            exists=os.path.lexists(path),
            report=report,
        )

    found = items.inspect_gemini(wt, record, clone.store, ignored)
    if found.kind == items.TRACKED:
        leaks = (
            "the tool made it"
            if found.item
            else "it points into the sidecar"
            if os.path.islink(path) and conn.contains(clone.store, path)
            else None
        )
        _tracked(
            path,
            leaks,
            report,
            "the project tracks it; Antigravity reads that file and gets the paths by injection",
        )
    elif found.kind == items.ABSENT:
        report.problem(
            "missing",
            f"{path}: {'the tool made it, and it is gone' if found.item else 'absent'}; sidecar link creates it",
        )
    elif found.kind == items.OK:
        report.add("ok", path)
    elif found.kind == items.STALE:
        report.problem(
            "stale",
            f"{path} -> {found.current}: the tool's link to another sidecar; sidecar link replaces it",
        )
    elif found.kind == items.USED:
        report.add(
            "used",
            f"{path}: identical to the tool's, but not created by it; unlink leaves it",
        )
    elif found.kind == items.FOREIGN:
        if os.path.realpath(path) == os.path.realpath(found.want):
            report.problem(
                "foreign",
                f"{path}: not the tool's; left alone. It leads to config.md, so Antigravity reads it",
            )
        else:
            report.problem(
                "foreign",
                f"{path}: not the tool's; left alone, and Antigravity gets the paths by injection",
            )


def _check_codex(
    wt: str,
    record: dict,
    clone: _Clone,
    trust: codex_access.Decision | None,
    report: Report,
) -> items.CodexState:
    """What the worktree's .codex/ is; the tool owns it when OWNED. trust is
    Codex's decision for the checkout, if known."""
    directory = os.path.join(wt, conn.CODEX_DIR)
    where = directory + "/"

    def ignored() -> bool:
        return _ignore(
            wt,
            conn.CODEX_DIR,
            where,
            directory=True,
            exists=os.path.lexists(directory),
            report=report,
        )

    found = items.inspect_codex(wt, record, clone.store, clone.previous, ignored)
    if found.kind == items.TRACKED:
        config = found.config_path
        leaks = (
            "the tool made it"
            if found.item
            else "its config.toml names the sidecar"
            if _codex_name(config, clone.store)
            else None
        )
        _tracked(
            where,
            leaks,
            report,
            "the project tracks files there, so the tool writes nothing",
        )
        if trust is not None and trust.trusted:
            report.problem(
                "loaded",
                f"{where}: the current branch tracks it, and {codex_access.tracked_loads(trust)}; review it",
            )
    elif found.kind == items.NOT_DIR:
        report.problem("foreign", f"{where}: not a directory the tool made; left alone")
    elif found.kind == items.ABSENT:
        report.problem(
            "missing",
            f"{where}: {'the tool made it, and it is gone' if found.item else 'absent'}; sidecar link creates it",
        )
    elif found.kind == items.USED:
        report.add(
            "used",
            f"{where}: identical to the tool's, but not created by it; unlink leaves it",
        )
    elif found.kind == items.FOREIGN:
        report.problem(
            "foreign",
            f"{where}: holds content the tool did not write; left alone, and sidecar codex refuses until it is gone",
        )
    elif found.kind == items.OWNED:
        cannot_move = "link cannot move it aside until the sidecar's .state/ is an ignored, untracked directory"
        for name in found.extra:
            advice = (
                "sidecar link moves it aside"
                if clone.state_usable
                else f"{cannot_move}; move it out by hand"
            )
            report.problem(
                "foreign", f"{where}{name}: not written by the tool; {advice}"
            )
        label = f"{where}{conn.CODEX_CONFIG}"
        if found.config == items.MISSING:
            report.problem("missing", f"{label}: gone; sidecar link writes it again")
        elif found.config == items.STALE:
            report.problem(
                "stale",
                f"{label}: the tool's content for another sidecar; sidecar link replaces it",
            )
        elif found.config == items.CHANGED and clone.state_usable:
            report.problem(
                "changed",
                f"{label}: not what the tool wrote; sidecar link moves it aside and writes its own",
            )
        elif found.config == items.CHANGED:
            report.problem(
                "changed",
                f"{label}: not what the tool wrote; {cannot_move}, so it leaves the file",
            )
        elif not found.extra:
            report.add("ok", where)
    return found


# --- Codex write access ---------------------------------------------------------


def _codex_config(
    env: Mapping[str, str], report: Report
) -> tuple[bool, codex_access.UserConfig | None]:
    """Whether Codex is set up here, and its user configuration when doctor
    can tell from it what Codex trusts; a reason it cannot is said once."""
    try:
        config = codex_access.load_for_trust(env)
    except codex_access.InvalidHome as e:
        report.unchecked(
            "unchecked", f"{e}; Codex refuses it, and what Codex trusts here is unknown"
        )
        return True, None
    except codex_access.ConfigError as e:
        report.unchecked(
            "unchecked", f"{e}; whether Codex trusts the checkout is unknown"
        )
        return True, None
    if config is None:
        return False, None
    if config.markers:
        report.unchecked(
            "unchecked",
            f"{config.path} sets {codex_access.MARKERS_KEY}, so which .codex/ directories Codex loads, "
            "and how it decides trust, is not checked",
        )
        return True, None
    return True, config


def _check_codex_grant(
    wt: str,
    found: items.CodexState,
    trust: codex_access.Decision,
    config: codex_access.UserConfig,
    store: str,
    report: Report,
) -> None:
    """Report the tool's project-layer writable root and the user-level roots."""
    tool_file = False
    if trust.trusted:  # a tracked .codex/ too: Codex loads the tool's file there while it is beside the branch's
        if found.kind in (items.OWNED, items.USED):
            tool_file = found.kind == items.USED or found.config == items.OK
        else:
            try:
                tool_file = items.matches_regular(found.config_path, found.want)
            except OSError as e:
                report.unchecked(
                    "unchecked",
                    f"{found.config_path}: {e.strerror or e}; whether it grants {store} is unknown",
                )
                return
    if tool_file:
        report.add(
            "note",
            f"codex: in {wt}, .codex/config.toml sets {store} as a workspace-write root, also without sidecar codex",
        )
        replaced = codex_access.replaced_roots(config, store)
        if replaced:
            report.add(
                "note",
                f"codex: in {wt}, .codex/config.toml takes the place of the user-level [sandbox_workspace_write] "
                f"writable_roots of {config.path}, so sessions there do not get {', '.join(replaced)} as writable roots",
            )
        return
    why = (
        "the checkout is not trusted"
        if not trust.trusted
        else "its .codex/config.toml is not the tool's for this sidecar"
    )
    message = (
        f"codex: in {wt}, the tool's .codex/config.toml grants nothing, since {why}"
    )
    if codex_access.covers(config, store):
        detail = f"the user-level writable_roots of {config.path} cover {store}"
    else:
        detail = f"sessions started without sidecar codex cannot write {store}, except ones resumed from a session that could"
    report.add("note", f"{message}; {detail}")


def _project_root(parent: str, dirs: list[str], files: list[str]) -> bool:
    """Whether Codex takes the directory as a project root of its own: a
    `.git` file, or a `.git` directory with a HEAD, symlinks followed (source)."""
    if ".git" not in dirs and ".git" not in files:
        return False
    marker = os.path.join(parent, ".git")
    if os.path.isdir(marker):
        return os.path.exists(os.path.join(marker, "HEAD"))
    return os.path.exists(marker)


def nested_codex(root: str) -> tuple[list[str], list[str]]:
    """The `.codex` directories below root, symlinks to one included, and the
    directories that could not be read. It enters ignored directories, since
    Codex loads a `.codex/` regardless of ignore rules, but no `.git`, nested
    repository or worktree, and no `.codex/`."""
    found: list[str] = []
    errors: list[str] = []
    for parent, dirs, files in os.walk(
        root, onerror=lambda e: errors.append(f"{e.filename}: {e.strerror or e}")
    ):
        if parent != root and _project_root(parent, dirs, files):
            dirs[:] = []  # another project root for Codex
            continue
        if parent != root and conn.CODEX_DIR in dirs:
            found.append(os.path.join(parent, conn.CODEX_DIR))
        dirs[:] = [name for name in dirs if name not in (".git", conn.CODEX_DIR)]
    return sorted(found), errors


def _check_nested_codex(
    wt: str,
    config: codex_access.UserConfig | None,
    inherited: codex_access.Decision | None,
    report: Report,
) -> None:
    found, errors = nested_codex(wt)
    for error in errors:
        report.unchecked(
            "unchecked", f"{error}; a .codex/ below it that Codex loads would go unseen"
        )
    for path in found:
        parent = os.path.dirname(path)
        trust = (
            codex_access.decide(config, parent, wt, inherited=inherited)
            if config is not None
            else None
        )
        scope = f"in sessions started in {parent} or below"
        if trust is not None and trust.trusted:
            report.problem(
                "nested",
                f"{path}/: Codex loads it {scope}, since it trusts {trust.key}",
            )
        elif trust is None:
            report.add(
                "note", f"{path}/: Codex loads it {scope}, where it trusts the checkout"
            )
        else:
            report.add(
                "note",
                f"{path}/: Codex would load it {scope}, where it trusted the checkout",
            )


def _check_settings(
    root: str,
    root_git_dir: str,
    deny: bool,
    common: dict,
    clone: _Clone,
    report: Report,
) -> None:
    path = os.path.join(root, conn.SETTINGS)
    blocked = conn.settings_path_problem(root)
    if blocked:
        report.problem(*blocked)
        return
    if git.tracked(root, conn.SETTINGS):
        if _settings_name(path, clone.store):
            _tracked(path, "it holds the tool's entries", report, "")
        else:
            report.problem("tracked", f"{path}: tracked here, so link leaves it alone")
        return
    if not _ignore(
        root,
        conn.SETTINGS,
        path,
        directory=False,
        exists=os.path.lexists(path),
        report=report,
    ):
        return
    entry = ownership.find_shared(common, f"settings:{root_git_dir}")
    added = entry.get("added", {}) if entry else {}
    recorded = [d for d in added.get("additionalDirectories", []) if d != clone.store]
    # One read of the file: the wanted entries and the recorded ones for another sidecar.
    asked = {"additionalDirectories": [clone.store, *recorded]}
    if deny:
        asked["deny"] = [conn.CODEX_DENY]
    try:
        absent = conn.settings_missing(path, asked)
    except conn.SettingsError as e:
        report.problem("invalid", str(e))
        return
    gone = absent.get("additionalDirectories", [])
    missing = {
        "additionalDirectories": [clone.store] if clone.store in gone else [],
        "deny": absent.get("deny", []),
    }
    for key, values in missing.items():
        for value in values:
            if value in added.get(key, []):
                report.problem(
                    "lost",
                    f"{key} {value}: the tool added it to {path}, and it is gone; sidecar link adds it again",
                )
            else:
                report.problem(
                    "missing", f"{key} {value} in {path}; sidecar link adds it"
                )
    stale = [d for d in recorded if d not in gone]
    for value in stale:
        report.problem(
            "stale",
            f"additionalDirectories {value} in {path}: the tool's entry for another sidecar; sidecar link drops it",
        )
    if not any(missing.values()) and not stale:
        report.add("ok", path)


def _load_records(
    common_dir: str, main: str | None
) -> tuple[list[tuple[str, str | None]], dict[str, dict]]:
    """(Git directory, root) of every worktree that has one, and each
    record. Raises RecordError."""
    dirs = unlink.git_dirs(common_dir, main)
    return dirs, {gd: ownership.load(gd) for gd, _ in dirs}


def check_unlinked(top: str, report: Report) -> bool:
    """For a clone with no link: report ownership records left by an
    unfinished unlink. Returns whether there were any to report."""
    try:
        _, records = _load_records(git.common_dir(top), None)
    except ownership.RecordError as e:
        report.unchecked("unreadable", f"{e}; {UNREADABLE}")
        check_git_hooks(
            top, report, repository=True
        )  # an unreadable record keeps the guard on
        return True
    held = [gd for gd, record in records.items() if not ownership.is_empty(record)]
    if held:
        report.problem(
            "unfinished",
            f"{top}: not linked, but ownership records remain in {', '.join(held)}; an unlink did not finish, "
            "and the guard keeps checking this clone. Run sidecar unlink again",
        )
        check_git_hooks(top, report, repository=True)
    return bool(held)


def check_clone(top: str, linked: str, report: Report, env: Mapping[str, str]) -> None:
    """The guard runs in a linked clone whatever else is wrong, so its hooks
    are checked on every path."""
    stop = "hooks inject nothing and repair nothing until it does"
    if not os.path.isabs(linked):
        report.unchecked(
            "failed",
            f"the link {linked} is not an absolute path; {stop}. Run sidecar link from the sidecar",
        )
        check_git_hooks(top, report, repository=True)
        return
    try:
        target, _ = link.resolve(linked, top, explicit=False, strict=False)
    except link.LinkError as e:
        report.unchecked("failed", f"the link does not check out: {e}; {stop}")
        check_git_hooks(top, report, repository=True)
        return
    check_visibility(target.store, report)
    try:
        dirs, records = _load_records(target.common_dir, target.main)
    except ownership.RecordError as e:
        report.unchecked("unreadable", f"{e}; {UNREADABLE}")
        check_git_hooks(top, report, repository=True)
        return
    common = records[target.common_dir]
    store = target.store
    report.add("ok", f"the link to {store}")
    planned = git.config_get(top, PROVISIONAL_KEY)
    if planned is not None:
        if git.remotes(top):
            report.add(
                "note",
                f"{PROVISIONAL_KEY} = {planned} is no longer used, since the checkout has a remote",
            )
        else:
            report.add(
                "provisional",
                f"no remote yet, so the link is checked against {PROVISIONAL_KEY} = {planned}; once a remote exists, its URL must match",
            )
    verified = common.get("store")
    if verified != store:
        named = f"; it verified {verified}" if verified else ""
        report.problem(
            "unverified",
            f"sidecar link has not verified {store}{named}. Hooks repair nothing until it does; run sidecar link",
        )

    _check_allowed_name(top, store, linked, report)
    check_git_hooks(top, report, repository=True)
    usable = check_sidecar(store, target.manifest, report)

    @cache
    def branch_names() -> set[str]:
        return handoff.branch_note_names(top, target.worktrees)

    if target.manifest.handoff is not None:
        handoff.report_unmatched(store, branch_names, report)
    if target.manifest.translations is not None:
        from .modules import translations as tr

        tr.report_doctor(top, store, target.manifest.translations, branch_names, report)
    if not utf8(store):
        report.unchecked(
            "not-utf8",
            "the connection items were not checked, since they would hold the sidecar's path",
        )
        return
    clone = _Clone(store, verified, usable)
    codex_on, codex = _codex_config(env, report)

    worktrees = link.reachable(target, report)
    reached = [gd for _, gd in worktrees]
    others = [path for path, _ in worktrees if not git.same_path(path, top)]
    if others and git.config_bool(
        top, "extensions.worktreeConfig"
    ):  # a worktree's own config may disable a hook
        for path in others:
            check_git_hooks(path, report, repository=True, labelled=True)

    def accounted(gd: str) -> bool:
        """Checked below, or already reported as out of reach."""
        return (
            any(git.same_path(gd, d) for d in reached)
            or target.main is None
            and git.same_path(gd, target.common_dir)
        )

    owns_codex: dict[str, bool] = {}
    for path, gd in worktrees:
        record = next(
            (r for d, r in records.items() if git.same_path(d, gd)), ownership.empty()
        )
        _check_gemini(path, record, clone, report)
        trust = codex_access.decide(codex, path, path) if codex is not None else None
        found = _check_codex(path, record, clone, trust, report)
        owns_codex[path] = found.kind == items.OWNED
        if codex is not None and trust is not None:
            report.add("note", codex_access.trust_note(path, trust))
            _check_codex_grant(path, found, trust, codex, store, report)
        if codex_on:
            _check_nested_codex(path, codex, trust, report)
        link.report_legacy(path, store, report)
    for gd, root in dirs:
        kept = records[gd]["items"]
        if kept and not accounted(gd):
            # The main worktree's record is in the common Git directory, which prune keeps.
            remedy = (
                "run sidecar unlink or link from the main checkout"
                if git.same_path(gd, target.common_dir)
                else "git worktree prune drops the record with the worktree's Git directory"
            )
            report.problem(
                "kept",
                f"{root or gd}: the worktree cannot be reached, and its record keeps {len(kept)} item(s), so unlink stops short; {remedy}",
            )

    if target.main is None:
        report.unchecked(
            "skipped",
            "settings.local.json: the main worktree's root is unknown from here; run sidecar doctor in the main checkout",
        )
    elif conn.settings_per_worktree(target.main):
        for path, gd in worktrees:
            _check_settings(path, gd, owns_codex[path], common, clone, report)
    else:
        for path, gd in worktrees:
            if git.same_path(gd, target.common_dir):
                _check_settings(
                    path, gd, any(owns_codex.values()), common, clone, report
                )
                break
    removed = link.removed_worktree_settings(common, target.common_dir)
    for entry in removed:
        report.add(
            "note",
            f"{entry.get('file')}: its worktree was removed; the next link or unlink closes its record",
        )
    for entry in common.get("shared", []):
        gd = entry.get("git_dir")
        if (
            entry.get("kind") == "settings"
            and entry not in removed
            and gd
            and not accounted(gd)
        ):
            report.problem(
                "kept",
                f"{entry.get('file')}: its worktree cannot be reached; the record keeps the tool's entries there, and unlink stops short",
            )
    for moved in common.get("moved", []):
        report.add("note", f"moved aside earlier, still in the sidecar: {moved}")


# --- hook registration ----------------------------------------------------------


def _check_allowed_name(top: str, store: str, linked: str, report: Report) -> None:
    allowed = git.config_get(top, link.ALLOW_KEY)
    if allowed is None:
        return
    names = guard.directory_names(store, linked)
    if allowed in names:
        report.add(
            "note",
            f"the guard skips the sidecar's directory name {allowed} in this clone ({link.ALLOW_KEY}); it still checks the path",
        )
    else:
        report.add(
            "note",
            f"{link.ALLOW_KEY} = {allowed} names another directory, so the guard checks {', '.join(names)}; the next link clears it",
        )


HOOKDIR = (
    "hook from hookdir"  # how `git hook list` shows a script in the hook directory
)


@dataclass
class _GitHook:
    where: str  # `hook.<name>` or the script's path
    exe: str | None  # None when the command does not start the guard
    current: bool  # the command is what setup git prints now
    disabled: bool


def _hookdir_hook(cwd: str, event: str, env: dict[str, str] | None) -> _GitHook | None:
    """The guard in the hook directory's script for event, as `setup git`
    prints it for an older Git, or None."""
    if env is None:
        path = git.out(
            ["rev-parse", "--path-format=absolute", "--git-path", f"hooks/{event}"],
            cwd,
            check=False,
        )
    else:  # outside a repository only an absolute global core.hooksPath has scripts
        hooks = os.path.expanduser(
            git.config_get_any(cwd, "core.hooksPath", env=env) or ""
        )
        path = os.path.join(hooks, event) if os.path.isabs(hooks) else ""
    try:
        with open(path, encoding="utf-8", errors="surrogateescape") as f:
            script = f.read()
    except OSError:
        return None
    # Line by line, so that a commented-out command does not count and one
    # command does not run into the next; a line that starts the guard counts
    # as current only as setup git prints it.
    found = None
    for line in script.splitlines():
        line = line.strip()
        if line.startswith("#") or (exe := prelude.git_guard_exe(line, event)) is None:
            continue
        hit = _GitHook(
            path, exe, line == f'{prelude.git_guard(event, exe)} "$@"', disabled=False
        )
        if hit.current:
            return hit
        found = found or hit
    return found


def _check_old_git(
    cwd: str, shown: str, report: Report, *, repository: bool, at: str
) -> None:
    """Before Git 2.54 the guard runs only from hook scripts, which doctor
    cannot read; a repository's own core.hooksPath shuts out the global one."""
    if repository:
        proc = git.run(
            ["config", "--show-scope", "--get", "core.hooksPath"], cwd, check=False
        )
        scope, _, own = git.decode(proc.stdout).rstrip("\n").partition("\t")
        read_global = ["config", "--global", "--get", "core.hooksPath"]
        if (
            proc.returncode == 0
            and scope in ("local", "worktree")
            and own != git.out(read_global, cwd, check=False)
        ):
            report.problem(
                "guard",
                f"Git {shown} runs no hooks from the config, and this repository's own core.hooksPath ({own}) "
                f"replaces your global one{at}, so the guard does not run here",
            )
            return
    report.add(
        "note",
        f"Git {shown} runs no hooks from the config; the guard runs only where your global core.hooksPath calls sidecar guard, which doctor does not check",
    )


def check_git_hooks(
    cwd: str, report: Report, *, repository: bool, labelled: bool = False
) -> None:
    """Whether Git runs the guard's hooks here. In a repository, Git reads
    every scope of the config; elsewhere, only the global and system ones,
    whatever repository the environment names. labelled names cwd in each
    finding."""
    env = (
        None
        if repository
        else {k: v for k, v in os.environ.items() if k not in REPO_ENV}
    )
    at = f" in {cwd}" if labelled else ""
    current = git.version()
    if current < guard.CONFIG_HOOKS:
        _check_old_git(
            cwd, ".".join(map(str, current)), report, repository=repository, at=at
        )
        return
    for event in guard.EVENTS:
        proc = git.run(["hook", "list", "-z", event], cwd, check=False, env=env)
        if proc.returncode not in (0, 1):
            report.unchecked(
                "guard",
                f"git hook list {event}{at}: {git.decode(proc.stderr).strip() or 'exit ' + str(proc.returncode)}",
            )
            continue
        hits = []
        for entry in (n for n in git.decode(proc.stdout).split("\0") if n):
            if entry == HOOKDIR:
                if (hit := _hookdir_hook(cwd, event, env)) is not None:
                    hits.append(hit)
                continue
            name = entry.removeprefix("disabled\t")
            command = git.config_get_any(cwd, f"hook.{name}.command", env=env)
            exe = prelude.git_guard_exe(command, event) if command else None
            if exe is not None or name == guard.HOOK_PREFIX + event:
                current = exe is not None and command == prelude.git_guard(event, exe)
                hits.append(
                    _GitHook(f"hook.{name}", exe, current, disabled=entry != name)
                )
        # `git hook list` names no hook directory outside a repository.
        if (
            not repository
            and not any(hit.where.startswith("/") for hit in hits)
            and (hit := _hookdir_hook(cwd, event, env)) is not None
        ):
            hits.append(hit)
        if not hits:
            report.problem(
                "unregistered",
                f"git {event}{at}: the guard is not registered; sidecar setup git prints the config",
            )
            continue
        enabled = [hit for hit in hits if not hit.disabled]
        if len(enabled) > 1:
            report.problem(
                "duplicate", f"git {event}{at}: the guard runs {len(enabled)} times"
            )
        for hit in hits:
            if hit.disabled:
                if any(h.exe is not None for h in enabled):
                    report.add(
                        "note",
                        f"git {event}{at}: {hit.where} is disabled; another entry runs the guard",
                    )
                else:
                    report.problem(
                        "disabled",
                        f"git {event}{at}: {hit.where} is disabled, so the guard does not run",
                    )
            elif hit.exe is None:
                report.problem(
                    "outdated",
                    f"git {event}{at}: {hit.where} does not run sidecar guard; replace it with what sidecar setup git prints",
                )
            elif not prelude.executable_file(hit.exe):
                report.problem(
                    "missing",
                    f"git {event}{at}: {hit.exe} is not an executable file, so {hit.where} stops every Git command it runs for in a clone the guard checks",
                )
            elif not hit.current:
                report.problem(
                    "outdated",
                    f"git {event}{at}: {hit.where} differs from what sidecar setup git prints now; replace it",
                )
            else:
                report.add("ok", f"git {event}{at}")


def _config_dirs(env: Mapping[str, str]) -> dict[str, tuple[str, str]]:
    """Each agent's user configuration directory and the file holding its hooks."""
    home = os.path.expanduser("~")
    claude = env.get("CLAUDE_CONFIG_DIR") or os.path.join(home, ".claude")
    try:
        codex = codex_access.home(env)
    except codex_access.InvalidHome:
        codex = ""  # check_global reports it before it looks here
    gemini = os.path.join(home, ".gemini", "config")
    return {
        "claude": (claude, os.path.join(claude, "settings.json")),
        "codex": (codex, os.path.join(codex, "hooks.json")),
        "antigravity": (gemini, os.path.join(gemini, "hooks.json")),
    }


def registered_exe(command: object, agent: str, event: str) -> str | None:
    """The executable a registered command runs as `<exe> hook <agent> <event>`
    at its end, or None when the command is not that hook."""
    if not isinstance(command, str):
        return None
    try:
        words = shlex.split(command)
    except ValueError:
        return None
    if len(words) < 4 or words[-3:] != ["hook", agent, event]:
        return None
    return prelude.expand_home(words[-4])


@dataclass
class _Hit:
    event: str
    exe: str  # the executable the command runs
    source: str  # the file that registers it
    matcher: object
    handler: dict
    entry: int
    index: int | None  # the handler's index in its entry, when entries hold handlers

    def codex_position(self) -> str:
        """The event and indexes Codex appends to the file path in a trust key."""
        return f"{_snake(self.event)}:{self.entry}:{self.index}"


def _hits(source: str, entries: object, agent: str, event: str) -> list[_Hit]:
    """Each handler in an event's list that runs this hook."""
    found: list[_Hit] = []
    for gi, entry in enumerate(entries if isinstance(entries, list) else []):
        if not isinstance(entry, dict):
            continue
        grouped = isinstance(entry.get("hooks"), list)
        for hi, handler in enumerate(entry["hooks"]) if grouped else [(None, entry)]:
            exe = (
                registered_exe(handler.get("command"), agent, event)
                if isinstance(handler, dict)
                else None
            )
            if exe:
                found.append(
                    _Hit(
                        event,
                        exe,
                        source,
                        entry.get("matcher") if grouped else None,
                        handler,
                        gi,
                        hi,
                    )
                )
    return found


def _expected_matcher(agent: str, event: str) -> str | None:
    if agent == "claude":
        return ag.claude.MATCHERS.get(event)
    if agent == "antigravity" and event in ag.antigravity.GROUPED:
        return "*"
    return None


def _load_json(path: str) -> dict:
    """{} when the file is missing. Raises OSError or ValueError."""
    try:
        with open(path, encoding="utf-8") as f:
            data = json.load(f)
    except FileNotFoundError:
        return {}
    if not isinstance(data, dict):
        raise ValueError("not a JSON object")  # noqa: TRY004 - as json.load says
    return data


def _snake(event: str) -> str:
    return "".join(f"_{c.lower()}" if c.isupper() else c for c in event).lstrip("_")


def _codex_exe(env: Mapping[str, str]) -> str | None:
    """The codex the given environment's PATH finds."""
    return shutil.which("codex", path=env.get("PATH"))


def _codex_hooks_feature(
    config: dict, env: Mapping[str, str], exe: str | None, cwd: str | None = None
) -> bool | None:
    """The effective `features.hooks`: from `codex features list`, run in
    `cwd` when given, when Codex is installed, otherwise from config.toml
    (`hooks`, or its alias `codex_hooks`), or None when neither tells."""
    if exe is not None:
        try:
            proc = subprocess.run(
                [exe, "features", "list"],
                check=False,
                capture_output=True,
                stdin=subprocess.DEVNULL,
                timeout=20,
                env=dict(env),
                cwd=cwd,
            )
        except OSError, subprocess.TimeoutExpired:
            proc = None
        if proc is not None and proc.returncode == 0:
            for line in proc.stdout.decode(errors="replace").splitlines():
                words = line.split()
                if words[:1] == ["hooks"] and words[-1] in ("true", "false"):
                    return words[-1] == "true"
    features = config.get("features")
    if not isinstance(features, dict):
        return None
    for key in ("hooks", "codex_hooks"):
        if isinstance(features.get(key), bool):
            return features[key]
    return None


def _sources(
    agent: str, directory: str, hooks_file: str, report: Report
) -> tuple[list[tuple[str, dict]], dict, dict, set[str]] | None:
    """(file, its event lists) for each file the agent reads hooks from, the
    hooks file's content, Codex's config.toml, and the events registered only
    in a disabled Antigravity entry, already reported. None, reported, when a
    file cannot be read."""
    try:
        data = _load_json(hooks_file)
    except (OSError, ValueError) as e:
        report.unchecked("invalid", f"{hooks_file}: {e}")
        return None
    if agent == "antigravity":
        lists: dict[str, list] = {}
        disabled: set[str] = set()
        for name, named in data.items():
            if not isinstance(named, dict):
                continue
            ours = {
                event
                for event, entries in named.items()
                if _hits(hooks_file, entries, agent, event)
            }
            if named.get("enabled") is False:
                if ours:
                    report.problem(
                        "disabled",
                        f"antigravity: the entry {name} in {hooks_file} is disabled",
                    )
                    disabled |= ours
                continue
            for event, entries in named.items():
                if isinstance(entries, list):
                    lists.setdefault(event, []).extend(entries)
        return [(hooks_file, lists)], data, {}, disabled
    hooks = data.get("hooks")
    sources = [(hooks_file, hooks if isinstance(hooks, dict) else {})]
    config: dict = {}
    if agent == "codex":
        path = os.path.join(directory, "config.toml")
        try:
            config = codex_access.read_config(path) or {}
        except codex_access.ConfigError as e:
            report.unchecked("invalid", str(e))
            return None
        inline = config.get("hooks")
        if isinstance(inline, dict):
            sources.append((path, {k: v for k, v in inline.items() if k != "state"}))
    return sources, data, config, set()


def _codex_key_path(env: Mapping[str, str], source: str) -> str:
    """The file's path as Codex writes it in trust keys and warnings: under
    its home, CODEX_HOME canonicalized or else ~/.codex as written; the file's
    own symlink is not resolved (Codex's hook_key)."""
    return os.path.join(
        os.path.normpath(codex_access.runtime_home(env)), os.path.basename(source)
    )


def _report_codex_feature(feature: bool | None, report: Report) -> None:
    if feature is False:
        report.problem("disabled", "codex: features.hooks is off, so no hook runs")
    elif feature is None:
        report.add("note", "codex: could not tell whether features.hooks is on")


def _check_codex_hooks(
    hits: list[_Hit], config: dict, env: Mapping[str, str], report: Report, live: bool
) -> None:
    exe = _codex_exe(env)
    if live:
        _ask_codex(hits, config, exe, env, report)
        return
    _report_codex_feature(_codex_hooks_feature(config, env, exe), report)
    hooks = config.get("hooks")
    state = hooks.get("state") if isinstance(hooks, dict) else None
    state = state if isinstance(state, dict) else {}
    untrusted = []
    recorded = False
    for hit in hits:
        if hit.index is None:
            report.problem(
                "outdated",
                f"codex {hit.event}: not inside a matcher group, so Codex does not load it; replace it with what sidecar setup codex prints",
            )
            continue
        entry = state.get(f"{_codex_key_path(env, hit.source)}:{hit.codex_position()}")
        entry = entry if isinstance(entry, dict) else {}
        if entry.get("enabled") is False:
            report.problem("disabled", f"codex {hit.event}: turned off in /hooks")
        elif isinstance(entry.get("trusted_hash"), str):
            recorded = True
        else:
            untrusted.append(hit.event)
    if untrusted:
        report.problem(
            "untrusted",
            f"codex {', '.join(untrusted)}: no trust record; {_CODEX_RETRUST}",
        )
    if recorded:
        report.add(
            "note",
            "codex: a trust record may be for another definition of the hook, which Codex does not run; "
            "sidecar doctor --global --codex-live asks Codex itself",
        )


def _ask_codex(
    hits: list[_Hit],
    config: dict,
    exe: str | None,
    env: Mapping[str, str],
    report: Report,
) -> None:
    """Each hook's trust as Codex reports it through `codex app-server`, with
    features.hooks, both read in a new directory from codex_live.probe_dir."""
    from . import codex_live

    try:
        with codex_live.probe_dir() as cwd:
            # Both run in the probe directory, so relative paths are anchored to this one first.
            child_exe, child_env = (
                exe and codex_live.anchored(exe),
                codex_live.child_env(env),
            )
            _report_codex_feature(
                _codex_hooks_feature(config, child_env, child_exe, cwd), report
            )
            if child_exe is None:
                report.unchecked(
                    "unchecked",
                    "codex: no codex on PATH to ask whether it runs the hooks",
                )
                return
            listed = codex_live.list_hooks(child_exe, child_env, cwd)
    except codex_live.LiveError as e:
        report.unchecked(
            "unchecked", f"codex: could not ask {exe} whether it runs the hooks: {e}"
        )
        return
    if errors := listed.errors:
        for error in errors:
            report.unchecked("unchecked", f"codex: {error}")
        return

    @cache
    def realpath(path: str) -> str | None:
        """The path as Codex canonicalizes it, so that case differences on macOS match."""
        try:
            return codex_access.canonical(path)
        except ValueError:  # a NUL in a path Codex gave
            return None

    for hit in hits:
        real = realpath(hit.source)
        found = [
            hook
            for hook in listed.at(hit.event, hit.codex_position())
            if realpath(hook.source_path) == real
        ]
        if not found:
            names = {hit.source, real, _codex_key_path(env, hit.source)}
            why = [
                w for w in listed.warnings if any(name and name in w for name in names)
            ]
            report.problem(
                "undiscovered",
                f"codex {hit.event}: Codex does not load this hook, so it does not run"
                + "".join(f"; {w}" for w in why),
            )
            continue
        if len(found) > 1:
            report.unchecked(
                "unchecked",
                f"codex {hit.event}: Codex lists {len(found)} hooks at its place in {hit.source}",
            )
            continue
        hook = found[0]
        if hook.enabled is None or hook.trust is None:
            report.unchecked(
                "unchecked",
                f"codex {hit.event}: Codex listed it without a usable enabled flag or trust status",
            )
        elif not hook.enabled:
            report.problem("disabled", f"codex {hit.event}: turned off in /hooks")
        elif hook.trust in ("trusted", "managed"):
            report.add("ok", f"codex {hit.event}: Codex runs it")
        elif hook.trust == "modified":
            report.problem(
                "modified",
                f"codex {hit.event}: Codex holds a trust record for another definition, so it does not run it; {_CODEX_RETRUST}",
            )
        elif hook.trust == "untrusted":
            report.problem(
                "untrusted",
                f"codex {hit.event}: not trusted, so Codex does not run it; {_CODEX_RETRUST}",
            )
        else:
            report.unchecked(
                "unchecked",
                f"codex {hit.event}: Codex gave the trust status {hook.trust!r}",
            )


def _instructions(data: dict) -> list[str]:
    """Claude Code's Project instructions values in the user settings, by plugin id."""
    plugins = data.get("pluginConfigs")
    found = []
    for pid in INSTRUCTIONS_PLUGINS:
        plugin = plugins.get(pid) if isinstance(plugins, dict) else None
        options = plugin.get("options") if isinstance(plugin, dict) else None
        value = options.get("instructionFiles") if isinstance(options, dict) else None
        if isinstance(value, str):
            found.append(f"{value} (pluginConfigs.{pid})")
    return found


def _check_agent(
    agent: str, directory: str, hooks_file: str, report: Report
) -> tuple[dict[str, list[_Hit]], dict] | None:
    if not os.path.isdir(directory):
        report.add("note", f"{agent}: {directory} does not exist; skipped")
        return
    loaded = _sources(agent, directory, hooks_file, report)
    if loaded is None:
        return
    sources, data, config, disabled = loaded
    if agent == "claude":
        values = _instructions(data) or [f"{DEFAULT_INSTRUCTIONS} (the default)"]
        report.add("note", f"claude: Project instructions is {', '.join(values)}")
        if data.get("disableAllHooks") is True:
            report.problem(
                "disabled",
                f"claude: disableAllHooks is set in {hooks_file}, so no hook runs",
            )
    module = ag.AGENTS[agent]
    found = {
        event: [
            hit
            for source, lists in sources
            for hit in _hits(source, lists.get(event), agent, event)
        ]
        for event in module.EVENTS
    }
    where = " or ".join(source for source, _ in sources)
    if not any(found.values()) and not disabled:
        report.problem(
            "unregistered",
            f"{agent}: no oss-sidecar hook in {where}; sidecar setup {agent} prints them",
        )
        return
    for event, hits in found.items():
        if not hits and event not in disabled:
            report.problem(
                "unregistered",
                f"{agent} {event}: no oss-sidecar hook in {where}; sidecar setup {agent} prints it",
            )
            continue
        if len(hits) > 1:
            report.problem(
                "duplicate", f"{agent} {event}: registered {len(hits)} times in {where}"
            )
        for hit in hits:
            expected = {
                "type": "command",
                "command": prelude.agent(agent, event, hit.exe),
                "timeout": ag.timeout(event),
            }
            if not prelude.executable_file(hit.exe):
                report.problem(
                    "missing",
                    f"{agent} {event}: {hit.exe} is not an executable file, so the hook does nothing",
                )
            elif hit.handler != expected or (hit.matcher or None) != _expected_matcher(
                agent, event
            ):
                report.problem(
                    "outdated",
                    f"{agent} {event}: differs from what sidecar setup {agent} prints now; replace it",
                )
            else:
                report.add("ok", f"{agent} {event}")
    return found, config


def check_shell(env: Mapping[str, str], report: Report) -> None:
    """Codex runs hook commands through `$SHELL -c`; anything the shell's
    startup prints joins the hook's output."""
    shell = env.get("SHELL")
    if not shell:
        report.add(
            "note", "SHELL is not set; Codex then runs hooks through its default shell"
        )
        return
    try:
        proc = subprocess.run(
            [shell, "-c", "true"],
            check=False,
            capture_output=True,
            stdin=subprocess.DEVNULL,
            timeout=10,
            env=dict(env),
        )
    except (OSError, subprocess.TimeoutExpired) as e:
        report.unchecked("shell", f"{shell} -c true: {e}")
        return
    if proc.stdout:
        shown = proc.stdout[:80].decode("utf-8", "backslashreplace")
        report.problem(
            "shell",
            f"{shell} -c true printed {shown!r}; Codex runs hooks this way, and the text turns their JSON into plain context",
        )
    elif proc.returncode != 0:
        why = proc.stderr[:200].decode("utf-8", "backslashreplace").strip()
        report.problem(
            "shell",
            f"{shell} -c true exited {proc.returncode}{': ' + why if why else ''}; Codex runs hooks this way",
        )
    else:
        report.add("ok", f"{shell} -c true prints nothing")


def check_global(
    env: Mapping[str, str], report: Report, codex_live: bool = False
) -> None:
    for agent, (directory, hooks_file) in _config_dirs(env).items():
        if agent == "codex" and (problem := codex_access.home_problem(env)):
            report.problem(
                "invalid", f"codex: {problem}; Codex refuses to start with it"
            )
            continue
        checked = _check_agent(agent, directory, hooks_file, report)
        if agent == "codex" and checked is not None:
            found, config = checked
            _check_codex_hooks(
                [hit for hits in found.values() for hit in hits],
                config,
                env,
                report,
                codex_live,
            )
    check_shell(env, report)


# --- the command ----------------------------------------------------------------


@git.per_command
def run(
    cwd: str,
    *,
    include_global: bool = False,
    codex_live: bool = False,
    env: Mapping[str, str] | None = None,
    report: Report | None = None,
) -> Report:
    report = report if report is not None else Report()
    env = os.environ if env is None else env
    git.require()
    git.forbid_lazy_fetch()
    top = git.toplevel(cwd) if os.path.isdir(cwd) else None
    guarded = False  # the guard's Git hooks were checked from a clone
    if top is not None and mf.has_manifest(top):
        try:
            manifest = mf.load(top)
        except mf.ManifestError as e:
            report.unchecked("invalid", str(e))
        else:
            check_sidecar(top, manifest, report)
        check_visibility(top, report)
        report.add(
            "note",
            "this is the sidecar; run sidecar doctor in a linked checkout to check its connection",
        )
    elif (
        top is not None and (linked := git.config_get(top, link.STORE_KEY)) is not None
    ):
        check_clone(top, linked, report, env)
        guarded = True
    elif top is not None and check_unlinked(top, report):
        guarded = True
    elif not include_global:
        raise locate.NotFound(
            f"{cwd} is neither a sidecar nor a linked checkout; --global checks only the hook registration"
        )
    if include_global:
        check_global(env, report, codex_live)
        if not guarded:
            check_git_hooks("/", report, repository=False)
    return report
