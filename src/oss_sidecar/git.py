"""Thin wrappers around the git command line.

Every call passes --no-optional-locks, so that `git status` and friends never
write the index or hold index.lock against the user's own commands, and
turns core.fsmonitor off, so that none starts a daemon that outlives it.
Hooks and `doctor` also set GIT_NO_LAZY_FETCH (`forbid_lazy_fetch`), so a
partial clone does not fetch missing objects, which would write packs and
wait on the network; a command that needs them fails. `link` and `unlink`
write anyway, so they let Git fetch.
"""

from __future__ import annotations

import functools
import hashlib
import os
import re
import subprocess
import tempfile
from collections.abc import Callable, Generator, Iterator
from contextlib import contextmanager
from contextvars import ContextVar
from dataclasses import dataclass, field

from . import deadline
from .git_env import REPO_ENV

# `git worktree list --porcelain -z` needs 2.36.
MIN_VERSION = (2, 36)
# `--attr-source`, which reads attributes from a tree instead of the worktree.
ATTR_SOURCE = (2, 40)
REGULAR_MODES = ("100644", "100755")
SYMLINK_MODE = "120000"
# Keep variable argument lists well below the system limit.
ARGS_MAX = 64 * 1024
OBJECT_ID = re.compile(r"[0-9a-f]{40}|[0-9a-f]{64}")
SSH_PORT = 22
SSH_TIMEOUT = 5.0

# A path that cannot be a file: even /dev/null triggers Git's graft warning.
_STORED_OBJECTS_ENV = {
    "GIT_NO_REPLACE_OBJECTS": "1",
    "GIT_GRAFT_FILE": os.path.join(os.devnull, "grafts"),
}
_stored_env: ContextVar[dict[str, str] | None] = ContextVar(
    "stored_objects_env", default=None
)
_answers: ContextVar[dict | None] = ContextVar("answers", default=None)
_path_repositories = ContextVar("path_repositories", default=False)


class GitError(Exception):
    pass


class LazyFetchUnavailable(GitError):
    """This Git cannot stop a partial clone from fetching on demand."""


@contextmanager
def stored_objects() -> Generator[None]:
    """Run Git commands without replace refs or grafts for this operation."""
    with _stored_env.set({**os.environ, **_STORED_OBJECTS_ENV}):
        yield


@contextmanager
def fresh_answers() -> Generator[None]:
    """Answer `_remembered` lookups anew inside the block, and remember them
    until it ends. Taking a lock starts one, so that what a command checks
    under the lock is read under it."""
    with _answers.set({}):
        yield


def per_command[**P, R](command: Callable[P, R]) -> Callable[P, R]:
    """Run command inside `fresh_answers`.

    Each Git command costs a process start, several milliseconds on macOS,
    and one command of the tool asks the same repositories the same things
    many times. Use this for commands that do not move worktrees, change
    remotes or make commits, so the answers hold while the command runs.
    """

    return fresh_answers()(command)


def _remembered[**P, R](lookup: Callable[P, R]) -> Callable[P, R]:
    """Inside a `per_command` command, answer each set of arguments once."""

    @functools.wraps(lookup)
    def wrapper(*args: P.args, **kwargs: P.kwargs) -> R:
        answers = _answers.get()
        if answers is None:
            return lookup(*args, **kwargs)
        key = (lookup, args, frozenset(kwargs.items()))
        if key not in answers:
            answers[key] = lookup(*args, **kwargs)
        return answers[key]

    return wrapper


@contextmanager
def path_repositories() -> Generator[None]:
    """Let explicit working directories select the repositories Git works on."""
    with _path_repositories.set(True):
        yield


def child_env() -> dict[str, str] | None:
    """The environment for a child that is not Git but may start it or read
    its variables, such as `ssh -G`; None to inherit this process's."""
    return _command_env(None)


def ssh_hostname(
    alias: str,
    user: str | None = None,
    port: int | None = None,
    *,
    timeout: float = SSH_TIMEOUT,
) -> tuple[str, int] | None:
    """The hostname and port ssh would use for the remote, if it resolves."""
    args = ["ssh", "-G"]
    if user is not None:
        args.extend(("-l", user))
    if port is not None:
        args.extend(("-p", str(port)))
    try:
        # A Match exec must not see the variables path_repositories strips.
        proc = deadline.run([*args, "--", alias], timeout=timeout, env=child_env())
    except OSError, subprocess.TimeoutExpired:
        return None
    if proc.returncode != 0:
        return None
    found: dict[str, str] = {}
    for line in proc.stdout.decode(errors="replace").splitlines():
        key, _, value = line.partition(" ")
        if key in ("hostname", "port"):
            found.setdefault(key, value.strip())
            if len(found) == 2:
                break
    try:
        resolved_port = int(found["port"]) if "port" in found else SSH_PORT
    except ValueError:
        return None
    return (found["hostname"], resolved_port) if found.get("hostname") else None


def _command_env(env: dict[str, str] | None = None) -> dict[str, str] | None:
    stored_env = _stored_env.get()
    if _path_repositories.get():
        source = os.environ if env is None else env
        env = {key: value for key, value in source.items() if key not in REPO_ENV}
    if env is None:
        return stored_env
    return {**env, **_STORED_OBJECTS_ENV} if stored_env is not None else env


def invoke(
    args: list[str],
    cwd: str,
    *,
    input: bytes | None = None,
    env: dict[str, str] | None = None,
    timeout: float | None = None,
) -> subprocess.CompletedProcess:
    """Run Git, leaving process startup errors and the exit status to the caller."""
    return deadline.run(
        ["git", "--no-optional-locks", "-c", "core.fsmonitor=false", *args],
        cwd=cwd,
        input=input,
        env=_command_env(env),
        timeout=timeout,
    )


def run(
    args: list[str],
    cwd: str,
    *,
    check: bool = True,
    input: bytes | None = None,
    env: dict[str, str] | None = None,
    timeout: float | None = None,
) -> subprocess.CompletedProcess:
    try:
        proc = invoke(args, cwd, input=input, env=env, timeout=timeout)
    except (
        OSError,
        ValueError,
    ) as e:  # also E2BIG, for an argument list too long, and a NUL in an argument
        if not check:
            return subprocess.CompletedProcess(args, 128, b"", str(e).encode())
        raise GitError(
            f"git {' '.join(args)} in {cwd}: {getattr(e, 'strerror', None) or e}"
        ) from None
    if check and proc.returncode != 0:
        msg = proc.stderr.decode(errors="replace").strip()
        raise GitError(f"git {' '.join(args)}: {msg or 'exit ' + str(proc.returncode)}")
    return proc


def forbid_lazy_fetch() -> None:
    """From now on, Git commands of this process fetch no missing object."""
    os.environ["GIT_NO_LAZY_FETCH"] = "1"


def decode(data: bytes) -> str:
    """Git output as text; paths that are not UTF-8 survive as surrogates."""
    return data.decode("utf-8", "surrogateescape")


def out(args: list[str], cwd: str, *, check: bool = True) -> str:
    return decode(run(args, cwd, check=check).stdout).rstrip("\n")


def status(cwd: str, paths: tuple[str, ...] = ()) -> subprocess.CompletedProcess:
    args = ["status", "--porcelain", "-z", "--untracked-files=all"]
    if paths:
        args.extend(("--", *paths))
    return run(args, cwd, check=False)


def status_paths(data: bytes) -> Iterator[str]:
    """The paths in porcelain status, leaving out rename and copy sources."""
    fields = iter(decode(data).split("\0"))
    for entry in fields:
        if len(entry) > 3:
            yield entry[3:]
            if "R" in entry[:2] or "C" in entry[:2]:
                next(fields, None)


def status_v2(
    cwd: str, *specs: str, timeout: float
) -> tuple[str | None, bool, list[str]] | None:
    """From porcelain v2 status: HEAD's object id, None before the first
    commit; whether HEAD is detached; and the changed and untracked paths
    matching specs, leaving out unmerged ones and rename and copy sources.
    None when Git fails or takes longer than timeout."""
    args = ["status", "--porcelain=v2", "-z", "--branch", "--no-ahead-behind"]
    args += ["--untracked-files=all", "--", *specs]
    try:
        proc = run(args, cwd, check=False, env=own_pathspecs_env(), timeout=timeout)
    except subprocess.TimeoutExpired:
        return None
    if proc.returncode != 0:
        return None
    head, detached, paths = None, False, []
    fields = iter(decode(proc.stdout).split("\0"))
    for entry in fields:
        if entry == "# branch.head (detached)":
            detached = True
        elif entry.startswith("# branch.oid "):
            oid = entry.removeprefix("# branch.oid ")
            head = oid if OBJECT_ID.fullmatch(oid) else None
        elif entry.startswith("1 "):
            paths.append(entry.split(" ", 8)[-1])
        elif entry.startswith("2 "):
            paths.append(entry.split(" ", 9)[-1])
            next(fields, None)  # the rename's or copy's source
        elif entry.startswith("? "):
            paths.append(entry[2:])
    return head, detached, paths


@functools.cache
def version() -> tuple[int, ...]:
    text = out(["--version"], "/")
    m = re.search(r"(\d+)\.(\d+)(?:\.(\d+))?", text)
    if not m:
        raise GitError(f"cannot read the Git version from {text!r}")
    return tuple(int(x) for x in m.groups() if x is not None)


def require(minimum: tuple[int, ...] = MIN_VERSION) -> None:
    current = version()
    if current < minimum:
        raise GitError(
            f"Git {'.'.join(map(str, current))} is too old; oss-sidecar needs Git {'.'.join(map(str, minimum))} or later"
        )


@_remembered
def toplevel(cwd: str) -> str | None:
    """The root of the working tree that contains cwd, or None."""
    proc = run(["rev-parse", "--show-toplevel"], cwd, check=False)
    if proc.returncode != 0:
        return None
    top = decode(proc.stdout).rstrip("\n")
    return top or None


def is_bare(cwd: str) -> bool:
    return out(["rev-parse", "--is-bare-repository"], cwd, check=False) == "true"


@_remembered
def git_dir(cwd: str) -> str:
    return out(["rev-parse", "--path-format=absolute", "--git-dir"], cwd)


@_remembered
def common_dir(cwd: str) -> str:
    return out(["rev-parse", "--path-format=absolute", "--git-common-dir"], cwd)


def worktree_directories(cwd: str) -> tuple[str, str] | None:
    """Read the common and worktree Git directories together, when unambiguous."""
    proc = run(
        ["rev-parse", "--path-format=absolute", "--git-common-dir", "--git-dir"],
        cwd,
        check=False,
    )
    lines = decode(proc.stdout).removesuffix("\n").split("\n")
    if proc.returncode == 0 and len(lines) == 2:
        return lines[0], lines[1]
    return None


def git_dir_from_marker(worktree: str) -> str | None:
    """Read the worktree's .git marker, without running Git."""
    dot = os.path.join(worktree, ".git")
    if os.path.isdir(dot):
        return dot
    try:
        with open(dot, "rb") as f:
            text = decode(f.read()).rstrip("\r\n")
    except OSError:
        return None
    target = marker_target(worktree, text)
    # As Git does: symlinks resolved before `..`, relative to the worktree.
    return os.path.realpath(target) if target is not None else None


def marker_target(worktree: str, text: str) -> str | None:
    """The path named by a Git worktree marker, before resolving it."""
    if text.startswith("gitdir: "):
        return os.path.join(worktree, text.removeprefix("gitdir: "))
    return None


def nearest_dot_git(directory: str) -> str | None:
    """The nearest enclosing directory with a .git marker, without running Git."""
    while not os.path.lexists(os.path.join(directory, ".git")):
        parent = os.path.dirname(directory)
        if parent == directory:
            return None
        directory = parent
    return directory


def candidate_paths(candidates: list) -> Iterator[str]:
    """The non-empty path candidates, in order and without repeats."""
    return iter(
        dict.fromkeys(path for path in candidates if isinstance(path, str) and path)
    )


def config_get(cwd: str, key: str) -> str | None:
    """A value from the repository's own config only (--local)."""
    proc = run(["config", "--local", "--get", key], cwd, check=False)
    if proc.returncode != 0:
        return None
    return decode(proc.stdout).rstrip("\n")


def config_get_any(
    cwd: str, key: str, *, env: dict[str, str] | None = None
) -> str | None:
    """A value as Git itself reads it, from every scope; the last one wins.
    A value may span lines."""
    proc = run(["config", "-z", "--get", key], cwd, check=False, env=env)
    if proc.returncode != 0:
        return None
    return decode(proc.stdout).removesuffix("\0")


def config_last(cwd: str, pattern: str) -> tuple[str, str] | None:
    """(key, value) of the last entry, in the order Git reads the config,
    whose key matches the regular expression pattern."""
    proc = run(["config", "-z", "--get-regexp", pattern], cwd, check=False)
    entries = [e for e in decode(proc.stdout).split("\0") if e]
    if proc.returncode != 0 or not entries:
        return None
    key, _, value = entries[-1].partition("\n")
    return key, value


def config_set(cwd: str, key: str, value: str) -> None:
    run(["config", "--local", key, value], cwd)


def config_keys(
    cwd: str,
    pattern: str | None = None,
    *,
    env: dict[str, str] | None = None,
    timeout: float | None = None,
) -> list[str]:
    """List local config keys. A full listing must succeed."""
    options = ["--list"] if pattern is None else ["--get-regexp", pattern]
    proc = run(
        ["config", "--local", "-z", "--name-only", *options],
        cwd,
        check=pattern is None,
        env=env,
        timeout=timeout,
    )
    if proc.returncode != 0:
        return []
    # A subsection may hold spaces, so split on NUL only.
    return sorted(set(_names(proc.stdout)))


def config_unset_all(cwd: str, key: str) -> None:
    proc = run(["config", "--local", "--unset-all", key], cwd, check=False)
    # Exit 5 means the key was already absent.
    if proc.returncode not in (0, 5):
        raise GitError(
            f"git config --unset-all {key}: {proc.stderr.decode(errors='replace').strip()}"
        )


def config_bool(cwd: str, key: str) -> bool:
    """A boolean setting as Git reads it; False when unset."""
    return out(["config", "--type=bool", "--get", key], cwd, check=False) == "true"


def ignore_case(cwd: str) -> bool:
    return config_bool(cwd, "core.ignorecase")


def remotes(
    cwd: str, *, check: bool = False, timeout: float | None = None
) -> list[str]:
    return list(_remote_names(cwd, check, timeout))


@_remembered
def _remote_names(cwd: str, check: bool, timeout: float | None) -> tuple[str, ...]:
    proc = run(["remote"], cwd, check=check, timeout=timeout)
    return _remote_lines(proc.stdout)


def _remote_lines(data: bytes) -> tuple[str, ...]:
    # a name may hold U+2028
    return tuple(line for line in decode(data).split("\n") if line)


@_remembered
def _remote_urls(
    cwd: str, name: str, *options: str, timeout: float | None = None
) -> tuple[str, ...] | None:
    # a name may start with -
    proc = run(
        ["remote", "get-url", *options, "--", name], cwd, check=False, timeout=timeout
    )
    return _remote_lines(proc.stdout) if proc.returncode == 0 else None


def remote_fetch_url(cwd: str, name: str) -> str | None:
    """The remote's first fetch URL, with url.<base>.insteadOf applied."""
    urls = _remote_urls(cwd, name)
    return urls[0] if urls else None


def remote_push_urls(cwd: str, name: str) -> list[str]:
    """Every URL Git pushes to through the remote, with url.<base>.insteadOf
    and pushInsteadOf applied."""
    return list(push_urls_checked(cwd, name) or ())


def push_urls_checked(
    cwd: str, name: str, *, timeout: float | None = None
) -> list[str] | None:
    """remote_push_urls, or None when Git could not list them, as for a
    remote that only a global config names, without a URL."""
    urls = _remote_urls(cwd, name, "--push", "--all", timeout=timeout)
    return list(urls) if urls is not None else None


def _parse_fetch_refspec(refspec: str) -> tuple[str, str, bool]:
    """The source, destination and whether the refspec excludes the source."""
    if refspec.startswith("^"):
        return refspec[1:], "", True
    src, _, dst = refspec.lstrip("+").partition(":")
    return src, dst, False


def tracking_refs(cwd: str, remote: str) -> list[str]:
    """The destination refspecs of a remote's fetch, with the default
    tracking namespace when no destination is configured."""
    refspecs = out(
        ["config", "--get-all", f"remote.{remote}.fetch"], cwd, check=False
    ).split("\n")
    found = []
    for refspec in refspecs:
        _, dst, _ = _parse_fetch_refspec(refspec)
        if dst:
            found.append(dst)
    return found or [f"refs/remotes/{remote}/*"]


def arg_size(args: list[str]) -> int:
    return sum(len(os.fsencode(arg)) + 1 for arg in args)


def _ref_prefixes(patterns: list[str]) -> list[str]:
    """Arguments that list at least every matching ref. An empty list asks
    Git for every ref, including when the arguments would be too long."""
    prefixes = []
    for p in patterns:
        head, star, _ = p.partition("*")
        prefixes.append(head[: head.rfind("/") + 1] if star else p)
    unique = list(dict.fromkeys(prefixes))
    return [] if "" in unique or arg_size(unique) > ARGS_MAX else unique


def _matches_wildcard(ref: str, before: str, after: str) -> bool:
    return (
        len(ref) >= len(before) + len(after)
        and ref.startswith(before)
        and ref.endswith(after)
    )


def ref_matcher(patterns: list[str]):
    """A refspec's `*` matches any string, `/` included. A name without one
    matches only itself. `for-each-ref` reads both differently."""
    exact = {p for p in patterns if "*" not in p}
    globs = [tuple(p.split("*", 1)) for p in patterns if "*" in p]
    return lambda ref: (
        ref in exact or any(_matches_wildcard(ref, a, b) for a, b in globs)
    )


def matching_refs(
    cwd: str, patterns: list[str], *, contains: str | None = None
) -> Iterator[tuple[str, str]]:
    """(object id, name) of each ref matching the destination refspecs, and
    holding the given commit, when specified. Raises GitError."""
    if patterns:
        query = ["--contains", contains] if contains else []
        output = run(
            [
                "for-each-ref",
                "--format=%(objectname) %(refname)",
                *query,
                *_ref_prefixes(patterns),
            ],
            cwd,
        ).stdout
        match = ref_matcher(patterns)
        for line in decode(output).split("\n"):  # not splitlines: a ref may hold U+2028
            oid, _, ref = line.partition(" ")
            if ref and match(ref):
                yield oid, ref


def _fetch_destination(dst: str) -> str:
    """A fetch refspec's destination as Git expands a short one."""
    if dst.startswith("refs/"):
        return dst
    if dst.startswith(("heads/", "tags/", "remotes/")):
        return "refs/" + dst
    return "refs/heads/" + dst


def _fetch_source(src: str) -> str:
    """A fetch refspec's source that names no pattern, as a full ref. Git
    tries a short one against several namespaces on the remote; this takes
    the branch."""
    if src.startswith("refs/") or "*" in src or src == "HEAD":
        return src
    if src.startswith(("heads/", "tags/", "remotes/")):
        return "refs/" + src
    return "refs/heads/" + src


def branch_refs(cwd: str, worktrees: list[Worktree]) -> set[str]:
    """Local branches, worktree branches (including unborn ones), and
    branches represented by remote-tracking refs, less those a negative
    refspec of the same remote excludes. Raises GitError."""
    exact: dict[str, set[tuple[str, str]]] = {}
    wildcards = []
    negative: dict[str, list[str]] = {}
    patterns = ["refs/heads/*"]
    fetch_keys = {f"remote.{remote}.fetch" for remote in remotes(cwd)}
    config = (
        out(["config", "-z", "--get-regexp", r"^remote\..+\.fetch$"], cwd, check=False)
        if fetch_keys
        else ""
    )
    for entry in config.split("\0"):
        key, _, value = entry.partition("\n")
        if key not in fetch_keys:
            continue
        for refspec in value.split("\n"):
            src, dst, exclude = _parse_fetch_refspec(refspec)
            if exclude:
                negative.setdefault(key, []).append(src)
                continue
            src = _fetch_source(src)
            stars = src.count("*")
            if (
                not (src.startswith("refs/") and dst)
                or stars > 1
                or stars != dst.count("*")
            ):
                continue
            if stars:
                dst_before, dst_after = dst.split("*", 1)
                src_before, src_after = src.split("*", 1)
                wildcards.append((dst_before, dst_after, src_before, src_after, key))
            else:
                dst = _fetch_destination(dst)
                exact.setdefault(dst, set()).add((src, key))
            patterns.append(dst)

    # A prunable worktree is gone but for its administrative files.
    branches = {w.branch for w in worktrees if w.branch and not w.prunable}
    remote_branches = set()
    output = out(
        ["for-each-ref", "--format=%(symref) %(refname)", *_ref_prefixes(patterns)], cwd
    )
    for line in output.split("\n"):
        symref, _, ref = line.partition(" ")
        if ref.startswith("refs/heads/"):
            branches.add(ref)
        # Symbolic refs, such as a remote's HEAD, stand for no branch.
        if symref or not ref:
            continue
        remote_branches.update(exact.get(ref, ()))
        for dst_before, dst_after, src_before, src_after, key in wildcards:
            if _matches_wildcard(ref, dst_before, dst_after):
                middle = ref[len(dst_before) : len(ref) - len(dst_after)]
                remote_branches.add((src_before + middle + src_after, key))
    excluded = {key: ref_matcher(patterns) for key, patterns in negative.items()}
    branches.update(
        ref
        for ref, key in remote_branches
        if ref.startswith("refs/heads/")
        and not (key in excluded and excluded[key](ref))
    )
    return branches


def rev_list_parents(cwd: str, tip: str, exclude: list[str]) -> dict[str, list[str]]:
    """Commits reachable from tip and from none of exclude, with their
    parents as seen by the walk."""
    return {
        fields[0]: fields[1:]
        for line in _rev_list(cwd, ["--parents"], [tip], exclude).splitlines()
        if (fields := line.split())
    }


def reached(cwd: str, commits: list[str], tips: list[str]) -> set[str]:
    """Those of commits the walk from them stops short of, at what one of
    tips reaches: one walk for them all, where `for-each-ref --contains`
    would take one each. The walk trusts commit dates to stop, so where they
    run backwards it can walk to a commit a tip reaches, which is then left
    out. commits must be commit ids: the walk names the commit a tag points
    at, never the tag, so a tag's id always counts as reached. Raises
    GitError."""
    if not commits or not tips:
        return set()
    walked = set(_rev_list(cwd, [], commits, tips).split())
    return {c for c in commits if c not in walked}


def _rev_list(
    cwd: str, options: list[str], include: list[str], exclude: list[str]
) -> str:
    """`git rev-list` from include down to what exclude reaches, with the
    revisions on standard input. Raises GitError."""
    revisions = [*include, *(f"^{oid}" for oid in exclude)]
    return decode(
        run(
            ["rev-list", *options, "--stdin"], cwd, input=_batch_input(revisions)
        ).stdout
    )


@dataclass
class Worktree:
    path: str
    bare: bool = False
    prunable: bool = False
    locked: bool = False
    branch: str | None = None
    head: str | None = None
    labels: dict[str, str] = field(default_factory=dict)


def worktrees(cwd: str) -> list[Worktree]:
    """`git worktree list --porcelain -z`; the main worktree comes first."""
    data = decode(run(["worktree", "list", "--porcelain", "-z"], cwd).stdout)
    result: list[Worktree] = []
    current: Worktree | None = None
    for item in data.split("\0"):
        if item == "":
            if current is not None:
                result.append(current)
                current = None
            continue
        key, _, value = item.partition(" ")
        if key == "worktree":
            current = Worktree(path=value)
        elif current is None:
            continue
        elif key == "bare":
            current.bare = True
        elif key == "prunable":
            current.prunable = True
        elif key == "locked":
            current.locked = True
        elif key == "branch":
            current.branch = value
        elif key == "HEAD":
            current.head = value
        else:
            current.labels[key] = value
    if current is not None:
        result.append(current)
    return result


def same_path(a: str, b: str) -> bool:
    try:
        return os.path.samefile(a, b)
    except OSError:
        return os.path.realpath(a) == os.path.realpath(b)


def main_root(cwd: str, common: str, listed: list[Worktree]) -> str | None:
    """The main worktree's root, or None when it cannot be known from here.

    With `git init --separate-git-dir`, Git lists the metadata directory as
    the main worktree; only a command run inside the main worktree knows its
    root then.
    """
    if not listed or listed[0].bare:
        return None
    path = listed[0].path
    if not same_path(path, common):
        return path
    top = toplevel(cwd)
    if top is not None and same_path(git_dir(top), common):
        return top
    return None


def worktree_git_dir(
    path: str, common: str, expected_git_dir: str | None = None
) -> tuple[str | None, str | None]:
    """(its Git directory, None) when path is a usable worktree of the clone
    with this common directory, or (None, why it is not)."""
    if not os.path.isdir(path):
        return None, "its directory is missing"
    top = toplevel(path)
    if top is None or not same_path(top, path):
        return None, "the directory is not the root of a worktree"
    dirs = worktree_directories(path)
    if dirs is None or not same_path(dirs[0], common):
        return None, "the directory now belongs to another repository"
    if expected_git_dir is not None and not same_path(dirs[1], expected_git_dir):
        return None, "the directory now belongs to another worktree"
    return dirs[1], None


def worktree_problem(
    path: str, common: str, expected_git_dir: str | None = None
) -> str | None:
    """Why path is not a usable worktree of the clone with this common directory, or None."""
    return worktree_git_dir(path, common, expected_git_dir)[1]


def has_head(cwd: str, *, env: dict[str, str] | None = None) -> bool:
    return (
        run(
            ["rev-parse", "--verify", "--quiet", "HEAD"], cwd, check=False, env=env
        ).returncode
        == 0
    )


def _at_or_below(name: str, path: str) -> bool:
    return name == path or name.startswith(path + "/")


def _names(data: bytes) -> list[str]:
    return [name for name in decode(data).split("\0") if name]


# Settings that change how Git reads pathspecs.
PATHSPEC_ENV = (
    "GIT_GLOB_PATHSPECS",
    "GIT_NOGLOB_PATHSPECS",
    "GIT_ICASE_PATHSPECS",
    "GIT_LITERAL_PATHSPECS",
)


def own_pathspecs_env(*, literal: bool = False) -> dict[str, str]:
    """os.environ without the settings that change how Git reads pathspecs,
    for a command that writes its own, magic included. With literal=True,
    all pathspecs are plain paths."""
    env = {k: v for k, v in os.environ.items() if k not in PATHSPEC_ENV}
    if literal:
        env["GIT_LITERAL_PATHSPECS"] = "1"
    return env


def _listing(args: list[str], cwd: str, env: dict[str, str]) -> list[str]:
    """Names `git ls-files` or `git ls-tree` lists. Asking HEAD before the
    first commit lists nothing; any other failure raises GitError."""
    try:
        return _names(run(args, cwd, env=env).stdout)
    except GitError:
        if args[0] == "ls-tree" and not has_head(cwd):
            return []
        raise


def ls_files(cwd: str, *args: str) -> list[str]:
    """Paths listed by ls-files, with pathspecs interpreted as given."""
    return _listing(["ls-files", "-z", *args], cwd, own_pathspecs_env())


_TRACKED_LISTINGS = (["ls-files", "-z"], ["ls-tree", "-r", "-z", "--name-only", "HEAD"])


def _tracked_listing(
    args: list[str], cwd: str, specs: list[str], env: dict[str, str]
) -> list[str]:
    return _listing([*args, "--", *specs] if specs else args, cwd, env)


def tracked_among(cwd: str, paths: list[str]) -> set[str]:
    """Those of paths that are, or have anything below them, in the index or in HEAD.

    Under core.ignoreCase the comparison ignores case, since the file system
    then treats `Settings.Local.json` and `settings.local.json` as one file.
    Git's own icase pathspec folds ASCII only, so the whole index, and HEAD
    when the index does not answer, are compared with casefold(). Otherwise
    only the paths asked about are read, so neither a sparse index nor a
    partial clone missing other trees gets in the way. HEAD is read only for
    paths the index lacks. Paths are compared as Git lists them, so pass them
    relative to cwd and inside it, without `.` or `..` parts.
    """
    if not paths:
        return set()
    wanted = {path: os.path.normpath(path) for path in paths}
    env = own_pathspecs_env(literal=True)
    ignoring = ignore_case(cwd)
    fold = str.casefold if ignoring else (lambda name: name)
    asked = {path: fold(name) for path, name in wanted.items()}
    specs = [] if ignoring else list(wanted.values())
    found: set[str] = set()
    for args in _TRACKED_LISTINGS:
        names = [fold(name) for name in _tracked_listing(args, cwd, specs, env)]
        found.update(
            path
            for path, name in asked.items()
            if any(_at_or_below(n, name) for n in names)
        )
        if len(found) == len(wanted):
            break
        if specs:
            specs = [wanted[path] for path in wanted if path not in found]
    return found


def tracked_entries(cwd: str, roots: list[str], paths: list[str]) -> set[str]:
    """Those of paths that are exactly a name in the index or HEAD, not
    merely above one. Git's pathspecs are the given roots, to keep the
    argument list small. Paths use the comparison rules of tracked_among."""
    if not paths:
        return set()
    ignoring = ignore_case(cwd)
    fold: Callable[[str], str] = str.casefold if ignoring else (lambda name: name)
    normalized = [os.path.normpath(root) for root in roots]
    specs = [] if ignoring else normalized
    folded_roots = list(map(fold, normalized))
    exact = {path: fold(path) for path in paths}
    files: set[str] = set()
    env = own_pathspecs_env(literal=True)
    for args in _TRACKED_LISTINGS:
        listed = map(fold, _tracked_listing(args, cwd, specs, env))
        names = {
            name
            for name in listed
            if any(_at_or_below(name, root) for root in folded_roots)
        }
        files.update(path for path, name in exact.items() if name in names)
        if len(files) == len(exact):
            break
    return files


def tracked(cwd: str, path: str) -> bool:
    """Whether path, or anything below it, is in the index or in HEAD; see `tracked_among`."""
    return path in tracked_among(cwd, [path])


def _batch_input(names: list[str]) -> bytes:
    return "".join(f"{name}\n" for name in dict.fromkeys(names)).encode()


def object_info(
    cwd: str, ids: list[str], *, env: dict[str, str] | None = None
) -> dict[str, tuple[str, int]]:
    """(type, size) of each object among ids, without reading its body.
    A missing object is left out. Raises GitError."""
    if not ids:
        return {}
    data = run(
        ["cat-file", "--batch-check"], cwd, input=_batch_input(ids), env=env
    ).stdout
    found = {}
    for line in decode(data).splitlines():
        fields = line.split()
        if len(fields) == 3 and fields[2].isdigit():
            oid, kind, size = fields
            found[oid] = (kind, int(size))
    return found


def objects(
    cwd: str, ids: list[str], *, env: dict[str, str] | None = None
) -> dict[str, tuple[str, bytes]]:
    """(type, content) of each object among ids, as stored. A missing object
    is left out. Raises GitError."""
    if not ids:
        return {}
    data = run(["cat-file", "--batch"], cwd, input=_batch_input(ids), env=env).stdout
    found: dict[str, tuple[str, bytes]] = {}
    pos = 0
    while pos < len(data):
        end = data.index(b"\n", pos)
        header = data[pos:end].decode(errors="replace").split()
        # "<name> missing", where the name may hold spaces
        if len(header) != 3 or not header[2].isdigit():
            pos = end + 1
            continue
        oid, kind, size = header
        start = end + 1
        stop = start + int(size)
        found[oid] = (kind, data[start:stop])
        pos = stop + 1
    return found


def blobs(
    cwd: str,
    ids: list[str],
    *,
    max_size: int | None = None,
    env: dict[str, str] | None = None,
) -> dict[str, bytes]:
    """The content of each blob among ids, as stored; with max_size, only
    those no larger. A missing object is left out. Raises GitError."""
    if max_size is not None:
        ids = [
            oid
            for oid, (kind, size) in object_info(cwd, ids, env=env).items()
            if kind == "blob" and size <= max_size
        ]
    return {
        oid: content
        for oid, (kind, content) in objects(cwd, ids, env=env).items()
        if kind == "blob"
    }


def blob_head(cwd: str, oid: str, size: int) -> bytes:
    """The first size bytes of a blob, without reading the rest. Raises
    GitError when the blob cannot be read."""
    argv = [
        "git",
        "--no-optional-locks",
        "-c",
        "core.fsmonitor=false",
        "cat-file",
        "blob",
        oid,
    ]
    with subprocess.Popen(
        argv,
        cwd=cwd,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        env=_command_env(),
    ) as proc:
        assert proc.stdout is not None and proc.stderr is not None
        head = proc.stdout.read(size)
        if len(head) == size:
            proc.kill()  # it may have more to write
            return head
        error = proc.stderr.read()
        if proc.wait() != 0:
            raise GitError(
                f"git cat-file blob {oid}: {decode(error).strip() or 'exit ' + str(proc.returncode)}"
            )
    return head


# The first Git that honours GIT_NO_LAZY_FETCH.
NO_LAZY_FETCH = (2, 44, 1)


def no_lazy_fetch(cwd: str) -> dict[str, str]:
    """An environment in which Git fetches no missing object of a partial
    clone. Raises GitError in a partial clone whose Git would fetch anyway."""
    if (
        version() < NO_LAZY_FETCH
        and config_get(cwd, "extensions.partialClone") is not None
    ):
        raise LazyFetchUnavailable(
            f"this partial clone would fetch missing objects, which Git {'.'.join(map(str, version()))} cannot be told not to"
        )
    return {**os.environ, "GIT_NO_LAZY_FETCH": "1"}


def present_objects(cwd: str, ids: list[str]) -> set[str]:
    """The requested IDs already stored locally, without fetching where Git
    can be told not to. Before 2.44.1 a partial clone may fetch one, which
    the guard allows: listing every local object instead costs seconds in a
    large repository."""
    if not ids:
        return set()
    try:
        env = no_lazy_fetch(cwd)
    except LazyFetchUnavailable:
        env = None
    return set(object_info(cwd, ids, env=env))


def tree_entries(
    cwd: str, *, head: bool, env: dict[str, str] | None = None
) -> list[tuple[str, str, str]]:
    """(path, mode, object id) of every file at HEAD, or in the index."""
    listing = ["ls-tree", "-r", "-z", "HEAD"] if head else ["ls-files", "-s", "-z"]
    entries = []
    for record in decode(run(listing, cwd, env=env).stdout).split("\0"):
        meta, _, path = record.partition("\t")
        fields = meta.split()
        if not path or len(fields) != 3:
            continue
        if head:
            mode, _kind, oid = fields
        else:
            mode, oid, _stage = fields
        entries.append((path, mode, oid))
    return entries


def empty_tree(cwd: str, object_format: str | None = None) -> str:
    """The id of the empty tree, computed for the repository's object format."""
    if object_format is None:
        object_format = out(["rev-parse", "--show-object-format"], cwd)
    if object_format in ("sha1", "sha256"):
        return hashlib.new(object_format, b"tree 0\0").hexdigest()
    return out(["hash-object", "-t", "tree", "--stdin"], cwd)


def plain_attributes(cwd: str, object_format: str | None = None) -> list[str]:
    """Options that keep every `.gitattributes`, tracked or not, and the
    user's attributes file from applying, where Git allows it, so that
    no attribute can pass a text file off as binary or convert it."""
    if version() < ATTR_SOURCE:
        return []
    return [
        "-c",
        "core.attributesFile=/dev/null",
        f"--attr-source={empty_tree(cwd, object_format)}",
    ]


def ignored(cwd: str, path: str, *, directory: bool = False) -> bool:
    """`git check-ignore -q` exits 0. A directory is checked with a trailing slash."""
    if directory and not path.endswith("/"):
        path += "/"
    return run(["check-ignore", "-q", "--", path], cwd, check=False).returncode == 0


def _check_ignore(
    cwd: str, paths: list[str], *options: str
) -> subprocess.CompletedProcess:
    data = "".join(path + "\0" for path in paths).encode("utf-8", "surrogateescape")
    return run(
        ["check-ignore", *options, "-z", "--stdin"], cwd, check=False, input=data
    )


def ignored_among(cwd: str, paths: list[str]) -> set[str]:
    """Those of paths that `ignored` finds ignored, a path ending in `/` as
    a directory, in one `git check-ignore`. Git stops at the first path it
    cannot check, such as one beyond a symlink, so then each is asked alone."""
    if len(paths) <= 1:
        return {path for path in paths if ignored(cwd, path)}
    proc = _check_ignore(cwd, paths)
    if proc.returncode not in (0, 1):
        return {path for path in paths if ignored(cwd, path)}
    return set(_names(proc.stdout)).intersection(paths)


type IgnoreStatus = tuple[bool, tuple[str, str] | None]


def _ignore_matches(cwd: str, names: list[str]) -> list[tuple[str, str] | None] | None:
    proc = _check_ignore(cwd, names, "-v", "-n")
    fields = decode(proc.stdout).split("\0")
    if proc.returncode not in (0, 1) or len(fields) != 4 * len(names) + 1:
        return None
    # Each answer contains source, line number, pattern and path.
    return [
        (fields[i], fields[i + 2]) if fields[i] else None
        for i in range(0, 4 * len(names), 4)
    ]


def _ignore_result(matches: list[tuple[str, str] | None]) -> IgnoreStatus:
    first = matches[0]
    if first is not None and not first[1].startswith("!"):
        return True, first
    negation = next(
        (m for m in matches if m is not None and m[1].startswith("!")), None
    )
    return False, negation or first


def ignore_status(
    cwd: str, path: str, *, directory: bool = False
) -> IgnoreStatus | None:
    """Whether path is ignored, as `ignored` decides it, and the file and
    pattern behind that, as `git check-ignore -v` names them. The file is
    relative to the worktree for its own `.gitignore` files, and absolute or
    under `.git/` for the rest. A pattern starting with `!` is a negation that
    un-ignores the path; for an existing directory Git reports one only for
    the name without its trailing slash, so a directory is asked both ways,
    in one call. None when `git check-ignore` fails, as it does for a path
    beyond a symlink."""
    names = [path.rstrip("/") + "/", path.rstrip("/")] if directory else [path]
    matches = _ignore_matches(cwd, names)
    return _ignore_result(matches) if matches is not None else None


def directory_ignore_statuses(cwd: str, paths: list[str]) -> list[IgnoreStatus | None]:
    """Each directory's ignore status, batching both spellings per directory."""
    names = [
        name for path in paths for name in (path.rstrip("/") + "/", path.rstrip("/"))
    ]
    matches = _ignore_matches(cwd, names)
    if matches is None:
        return [ignore_status(cwd, path, directory=True) for path in paths]
    return [_ignore_result(matches[i : i + 2]) for i in range(0, len(matches), 2)]


def would_ignore(cwd: str, path: str, pattern: str, *, directory: bool = False) -> bool:
    """Whether path would be ignored with pattern added below every ignore
    file of the repository. Git reads the pattern as core.excludesFile, the
    lowest of them, from a temporary file outside the repository; a pipe
    will not do, since Git reads as many bytes as fstat reports, which is 0
    for a pipe on Linux. A negation in a .gitignore, which outranks
    info/exclude, keeps the path from being ignored."""
    if directory and not path.endswith("/"):
        path += "/"
    with tempfile.NamedTemporaryFile(prefix="oss-sidecar-", suffix=".ignore") as f:
        f.write(pattern.encode("utf-8", "surrogateescape") + b"\n")
        f.flush()
        proc = run(
            ["-c", f"core.excludesFile={f.name}", "check-ignore", "-q", "--", path],
            cwd,
            check=False,
        )
    return proc.returncode == 0


def ignored_untracked(cwd: str, path: str, *, directory: bool = False) -> bool:
    return ignored(cwd, path, directory=directory) and not tracked(cwd, path)


def stash_refs(cwd: str) -> list[str]:
    text = out(["stash", "list", "--format=%gd"], cwd, check=False)
    return [line for line in text.splitlines() if line]


def stash_paths(cwd: str, ref: str) -> list[str]:
    """Paths a stash entry adds or changes: in its worktree and index changes,
    and among the untracked and ignored files of its third parent."""
    paths: set[str] = set()
    for args in (
        ["diff", "--no-renames", "--name-only", "-z", f"{ref}^1", ref],
        ["diff", "--no-renames", "--name-only", "-z", f"{ref}^1", f"{ref}^2"],
        ["ls-tree", "-r", "-z", "--name-only", f"{ref}^3"],
    ):
        proc = run(args, cwd, check=False)
        if proc.returncode == 0:
            paths.update(_names(proc.stdout))
    return sorted(paths)
