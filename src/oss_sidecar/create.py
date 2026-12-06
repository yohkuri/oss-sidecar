"""`sidecar new` and `sidecar adopt`: set up a sidecar, then link it.

Each checks everything that would make it or `link` refuse before it writes
anything. See "new" and "Where `new` puts the sidecar" under CLI, and
"Adopting a hand-built sidecar", in docs/design.md.
"""

from __future__ import annotations

import contextlib
import os
import shlex
import shutil
import stat
import sys
import unicodedata
from collections.abc import Iterator, Mapping
from functools import cache
from itertools import groupby

from . import connection as conn
from . import git, link, ownership
from . import manifest as mf
from . import template as tpl
from .public import RepoId, matching_remote, parse_public, portable_id, ssh_hostname
from .report import Report
from .state_paths import (
    PRIVATE_DIRS,
    open_dir,
    open_regular,
    path_mode,
    single_component,
    temporary_file,
)

COMMIT_MESSAGE = "chore: initialize sidecar"
GITIGNORE = tpl.GITIGNORE
_VERIFY_CONTENTS = (tpl.MANIFEST, tpl.CONFIG_MD, GITIGNORE)


class CreateError(Exception):
    pass


# --- the checkout and its public repository ------------------------------------------


def _checkout(path: str) -> link.Checkout:
    try:
        return link.checkout_info(link.checkout_root(path))
    except link.LinkError as e:
        raise CreateError(str(e)) from None


def _check_first_link(
    clone: link.Checkout, store: str, provisional: str | None
) -> None:
    try:
        link.check_first_link(clone, store, provisional)
    except link.LinkError as e:
        raise CreateError(str(e)) from None


def _writable(repo: RepoId) -> bool:
    """Whether the manifest can hold the ID: UTF-8, and no control character TOML refuses."""
    text = str(repo)
    try:
        text.encode("utf-8")
    except UnicodeEncodeError:  # bytes of a URL that are not UTF-8
        return False
    return not any(unicodedata.category(c) == "Cc" for c in text)


def _ask(choices: list[RepoId], interactive: bool) -> RepoId:
    if not interactive:
        listed = ", ".join(map(str, choices))
        raise CreateError(
            f"the remotes name {len(choices)} repositories ({listed}); pass --public with one of them"
        )
    print("The remotes name several repositories:", file=sys.stderr)
    numbered = {str(number): choice for number, choice in enumerate(choices, start=1)}
    for number, choice in numbered.items():
        print(f"  {number}. {choice}", file=sys.stderr)
    answer = input("Which one is public? Number: ").strip()
    if answer in numbered:
        return numbered[answer]
    raise CreateError(f"no repository chosen among {', '.join(map(str, choices))}")


def find_public(
    top: str, given: str | None, interactive: bool
) -> tuple[RepoId, str | None]:
    """The public ID and the provisional binding to record, if needed."""
    public = parse_public(given) if given is not None else None
    if given is not None and public is None:
        raise CreateError(f"--public {given}: not host/owner/name")
    names = git.remotes(top, check=True)
    if not names:
        if public is None:
            raise CreateError(f"{top} has no remote; pass --public <host/owner/name>")
        return public, str(public)

    resolve_ssh = cache(ssh_hostname)
    if public is not None:
        if matching_remote(public, top, names, resolve_ssh=resolve_ssh) is None:
            raise CreateError(f"--public {given}: no remote of {top} names it")
        return public, None

    found: dict[tuple[str, tuple[str, ...]], RepoId] = {}
    for name in names:
        # A remote with no fetch URL, such as a push-only one, names no repository.
        url = git.remote_fetch_url(top, name)
        if (
            url is not None
            and (repo := portable_id(url, resolve_ssh=resolve_ssh)) is not None
            and _writable(repo)
        ):
            found.setdefault(repo.key(), repo)
    if not found:
        raise CreateError(
            f"no remote URL of {top} names a repository the tool can match; pass --public <host/owner/name>"
        )
    choices = list(found.values())
    return (choices[0] if len(choices) == 1 else _ask(choices, interactive)), None


# --- files -------------------------------------------------------------------------


def _create_at(dir_fd: int, name: str, data: bytes) -> None:
    """Create the file, complete or not at all, and never over an existing one."""
    with temporary_file(dir_fd, data) as tmp:
        os.link(tmp, name, src_dir_fd=dir_fd, dst_dir_fd=dir_fd, follow_symlinks=False)


def _write_at(dir_fd: int, name: str, data: bytes, *, existed: bool) -> None:
    """Replace a file read before, or create one that was absent, never
    replacing a file that appeared meanwhile."""
    (_replace_at if existed else _create_at)(dir_fd, name, data)


def _replace_at(dir_fd: int, name: str, data: bytes) -> None:
    """Replace the file, or create it, by one rename, keeping its mode."""
    try:
        mode = stat.S_IMODE(os.stat(name, dir_fd=dir_fd, follow_symlinks=False).st_mode)
    except FileNotFoundError:
        mode = None
    with temporary_file(dir_fd, data, final_mode=mode) as tmp:
        os.replace(tmp, name, src_dir_fd=dir_fd, dst_dir_fd=dir_fd)


def _read_at(dir_fd: int, name: str) -> bytes | None:
    """The content of a regular file, or None if absent."""
    fd = open_regular(name, dir_fd=dir_fd)
    if fd is None:
        return None
    with os.fdopen(fd, "rb") as f:
        return f.read()


@contextlib.contextmanager
def _in_dir(store: str, path: str, *, create: bool = True) -> Iterator[tuple[int, str]]:
    """Open the parent of a slash-separated path without following a symlink."""
    *parts, name = path.split("/")
    dir_fd = open_dir(store, *parts, mode=0o777 if create else None)
    try:
        yield dir_fd, name
    finally:
        os.close(dir_fd)


def with_rules(content: bytes, rules: list[str]) -> bytes:
    """The .gitignore with the rules appended last, in its own line endings."""
    newline = b"\r\n" if b"\r\n" in content else b"\n"
    if content and not content.endswith(b"\n"):
        content += newline
    return content + b"".join(rule.encode() + newline for rule in rules)


def _missing_rules(root: str) -> list[str]:
    """The rules for paths the sidecar's own root .gitignore does not ignore."""
    statuses = git.directory_ignore_statuses(root, list(tpl.IGNORE_RULES))
    missing = []
    for rule, status in zip(tpl.IGNORE_RULES.values(), statuses, strict=True):
        ignored, source = status if status is not None else (False, None)
        if not ignored or source is None or source[0] != GITIGNORE:
            missing.append(rule)
    return missing


def _require_private_dirs(root: str) -> None:
    usable = conn.usable_private_dirs(root, list(PRIVATE_DIRS))
    for name in PRIVATE_DIRS:
        if name not in usable:
            raise CreateError(
                f"{os.path.join(root, name)}/: Git does not ignore it in the sidecar, even with the rules added"
            )


# --- new ---------------------------------------------------------------------------


def _build(store: str, template: tpl.Template, manifest: str) -> None:
    """Initialize, commit and verify a sidecar in the empty directory."""
    git.run(["init", "--quiet", "--template="], store)
    for directory in template.empty_dirs:
        os.close(open_dir(store, *directory.split("/")))
    files = {**template.files, tpl.MANIFEST: manifest.encode()}
    for directory, entries in groupby(
        files.items(), key=lambda entry: os.path.dirname(entry[0])
    ):
        fd = open_dir(store, *directory.split("/")) if directory else open_dir(store)
        try:
            for path, data in entries:
                _create_at(fd, os.path.basename(path), data)
        finally:
            os.close(fd)
    rules = (
        _missing_rules(store) if GITIGNORE in files else list(tpl.IGNORE_RULES.values())
    )
    if rules:
        existed = GITIGNORE in files
        files[GITIGNORE] = with_rules(files.get(GITIGNORE, b""), rules)
        with _in_dir(store, GITIGNORE) as (fd, name):
            _write_at(fd, name, files[GITIGNORE], existed=existed)
    git.run(["add", "--all"], store)
    git.run(["commit", "--quiet", "-m", COMMIT_MESSAGE], store)
    _check_commit(store, files)
    _require_private_dirs(store)
    _check_live(store, files)


def _check_commit(store: str, files: dict[str, bytes]) -> None:
    """Every written file is a regular file in HEAD, and the ones the tool reads hold what was written."""
    with git.stored_objects():  # as a clone sees them, without replace refs
        entries = {
            path: (mode, oid) for path, mode, oid in git.tree_entries(store, head=True)
        }
        contents = git.blobs(
            store,
            list(
                dict.fromkeys(
                    entries[path][1] for path in _VERIFY_CONTENTS if path in entries
                )
            ),
        )
    if missing := [path for path in files if path not in entries]:
        raise CreateError(
            f"the first commit lacks {', '.join(missing)}; an ignore rule or a Git hook left them out"
        )
    if odd := [path for path in files if entries[path][0] not in git.REGULAR_MODES]:
        raise CreateError(
            f"the first commit holds {', '.join(odd)} as something other than a regular file"
        )
    for path in _VERIFY_CONTENTS:
        if contents.get(entries[path][1]) != files[path]:
            raise CreateError(
                f"the first commit holds another {path} than the one written; a Git hook or filter changed it"
            )


def _check_live(store: str, files: dict[str, bytes]) -> None:
    """The files the tool reads still hold what was written, after the commit's hooks."""
    for path in _VERIFY_CONTENTS:
        with _in_dir(store, path, create=False) as (fd, name):
            if _read_at(fd, name) != files[path]:
                raise CreateError(
                    f"{os.path.join(store, path)} changed after the first commit; a Git hook changed it"
                )


def _remove_made(path: str, made: os.stat_result) -> None:
    """Remove the directory this run made, if it is still that one."""
    try:
        if os.path.samestat(os.lstat(path), made):
            shutil.rmtree(path)
    except OSError as e:
        print(f"sidecar new: could not remove {path}: {e.strerror}", file=sys.stderr)


def _link(store: str, top: str, report: Report) -> None:
    try:
        link.link_first(store, top, report)
    except (
        link.LinkError,
        git.GitError,
        ownership.RecordError,
        conn.ConflictError,
        OSError,
    ) as e:
        raise CreateError(
            f"{e}; the sidecar {store} stays, and sidecar link {shlex.quote(top)} run there resumes"
        ) from None


@git.path_repositories()
def new(
    checkout: str,
    *,
    name: str | None = None,
    public: str | None = None,
    template: str | None = None,
    remote: bool = False,
    interactive: bool | None = None,
    env: Mapping[str, str] | None = None,
    report: Report,
) -> str:
    """Create a sidecar beside the main checkout and link it. Returns its path."""
    env = os.environ if env is None else env
    interactive = sys.stdin.isatty() if interactive is None else interactive
    if remote:
        from . import remote as rm

        try:
            rm.require_terminal(interactive)
        except rm.RemoteError as e:
            raise CreateError(str(e)) from None
    git.require()
    clone = _checkout(checkout)
    top, main = clone.checkout, clone.main
    if main is None:
        raise CreateError(
            f"the main checkout's root is unknown from {top}; run sidecar new in the main checkout"
        )
    store_name = os.path.basename(main) + "-local" if name is None else name
    if not single_component(store_name):
        raise CreateError(f"--name {store_name!r}: not a single directory name")
    parent = os.path.dirname(main)
    store = os.path.join(parent, store_name)
    if os.path.lexists(store):
        raise CreateError(
            f"{store} already exists; sidecar adopt takes an existing sidecar"
        )
    repo, provisional = find_public(top, public, interactive)
    real = os.path.join(os.path.realpath(parent), store_name)
    paths = git.candidate_paths([w.path for w in clone.worktrees] + [main, top])
    if problem := link.location_problem(real, paths):
        raise CreateError(problem)
    _check_first_link(clone, real, provisional)
    chosen = tpl.load(template, env)
    manifest = chosen.manifest(repo)
    if remote:
        try:
            plan = rm.prepare_confirmed(store_name, env, interactive)
        except rm.RemoteError as e:
            raise CreateError(str(e)) from None

    os.mkdir(real)
    made = os.lstat(real)
    try:
        _build(real, chosen, manifest)
    except BaseException:
        _remove_made(real, made)
        raise
    report.add(
        "created", f"{real}, from the {chosen.name} template, with its first commit"
    )
    if remote:
        rm.publish(
            real, plan, report
        )  # a failure needs attention, and the link still follows
    _link(real, top, report)
    return real


# --- adopt -------------------------------------------------------------------------


def _check_visibility(store: str, report: Report) -> None:
    """Refuse a push target that is not private; say so when one cannot be checked."""
    from . import visibility

    findings = visibility.check(store)
    if not_private := [f.message for f in findings if f.state == "not-private"]:
        raise CreateError(
            "; ".join(not_private) + "; adopt links only a private sidecar"
        )
    for finding in findings:
        report.add("ok" if finding.state == "private" else "note", finding.message)


def _adoptable(store: str) -> str:
    """The sidecar's root, or CreateError for what adopt refuses."""
    if not os.path.isdir(store):
        raise CreateError(f"{store} is not a directory")
    real = os.path.realpath(store)
    top = git.toplevel(real)
    if top is None or not git.same_path(top, real):
        raise CreateError(f"{store} is not the root of a Git working tree")
    if os.path.lexists(os.path.join(real, mf.MANIFEST_PATH)):
        raise CreateError(f"{real} already has a manifest; run sidecar link from it")
    sidecar_dir = os.path.join(real, os.path.dirname(mf.MANIFEST_PATH))
    if (mode := path_mode(sidecar_dir)) and not stat.S_ISDIR(mode):
        raise CreateError(f"{sidecar_dir}: not a directory")
    config = os.path.join(real, conn.CONFIG_MD)
    if not stat.S_ISREG(path_mode(config)):
        raise CreateError(
            f"{config}: adopt needs the sidecar's own config.md, as a regular file"
        )

    if tracked := sorted(git.tracked_among(real, list(PRIVATE_DIRS))):
        raise CreateError(
            f"{', '.join(f'{name}/' for name in tracked)} tracked in {real}; untrack it first, since it holds per-machine files"
        )
    for name in PRIVATE_DIRS:
        path = os.path.join(real, name)
        if (mode := path_mode(path)) and not stat.S_ISDIR(mode):
            raise CreateError(f"{path}: not a directory")
    gitignore = os.path.join(real, GITIGNORE)
    if (mode := path_mode(gitignore)) and not stat.S_ISREG(mode):
        raise CreateError(f"{gitignore}: not a regular file")
    return real


@git.path_repositories()
def adopt(
    store: str,
    checkout: str,
    *,
    public: str | None = None,
    template: str | None = None,
    interactive: bool | None = None,
    env: Mapping[str, str] | None = None,
    report: Report,
) -> str:
    """Add a manifest to an existing sidecar and link it. Returns its path."""
    env = os.environ if env is None else env
    interactive = sys.stdin.isatty() if interactive is None else interactive
    git.require()
    store = _adoptable(store)
    clone = _checkout(checkout)
    top, main = clone.checkout, clone.main
    repo, provisional = find_public(top, public, interactive)
    paths = git.candidate_paths([w.path for w in clone.worktrees] + [main, top])
    if problem := link.check_paths(store, paths):
        raise CreateError(problem)
    _check_first_link(clone, store, provisional)
    chosen = tpl.load(template, env, copy_files=False) if template is not None else None
    manifest = tpl.manifest_text(repo) if chosen is None else chosen.manifest(repo)
    _check_visibility(store, report)

    to_commit = []
    if rules := _missing_rules(store):
        with _in_dir(store, GITIGNORE, create=False) as (fd, name):
            content = _read_at(fd, name)
            _write_at(
                fd, name, with_rules(content or b"", rules), existed=content is not None
            )
        report.add("updated", f"{os.path.join(store, GITIGNORE)}: {', '.join(rules)}")
        to_commit.append(GITIGNORE)
    _require_private_dirs(store)
    with _in_dir(store, tpl.MANIFEST) as (fd, name):
        _create_at(fd, name, manifest.encode())
    report.add(
        "created",
        os.path.join(store, mf.MANIFEST_PATH)
        + (
            f", with the {chosen.name} template's modules" if chosen is not None else ""
        ),
    )
    to_commit.append(tpl.MANIFEST)
    report.add(
        "note", f"adopt commits nothing; commit {' and '.join(to_commit)} in {store}"
    )
    _link(store, top, report)
    return store
