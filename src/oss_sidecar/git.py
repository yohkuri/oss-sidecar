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

import os
import re
import subprocess
import tempfile
from dataclasses import dataclass, field

from . import deadline

# `git worktree list --porcelain -z` needs 2.36.
MIN_VERSION = (2, 36)


class GitError(Exception):
    pass


def run(args: list[str], cwd: str, *, check: bool = True, input: bytes | None = None) -> subprocess.CompletedProcess:
    try:
        proc = deadline.run(["git", "--no-optional-locks", "-c", "core.fsmonitor=false", *args], cwd=cwd, input=input)
    except (FileNotFoundError, NotADirectoryError, PermissionError) as e:
        if not check:
            return subprocess.CompletedProcess(args, 128, b"", str(e).encode())
        raise GitError(f"git {' '.join(args)} in {cwd}: {e.strerror}") from None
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


def toplevel(cwd: str) -> str | None:
    """The root of the working tree that contains cwd, or None."""
    proc = run(["rev-parse", "--show-toplevel"], cwd, check=False)
    if proc.returncode != 0:
        return None
    top = decode(proc.stdout).rstrip("\n")
    return top or None


def is_bare(cwd: str) -> bool:
    return out(["rev-parse", "--is-bare-repository"], cwd, check=False) == "true"


def git_dir(cwd: str) -> str:
    return out(["rev-parse", "--path-format=absolute", "--git-dir"], cwd)


def common_dir(cwd: str) -> str:
    return out(["rev-parse", "--path-format=absolute", "--git-common-dir"], cwd)


def config_get(cwd: str, key: str) -> str | None:
    """A value from the repository's own config only (--local)."""
    proc = run(["config", "--local", "--get", key], cwd, check=False)
    if proc.returncode != 0:
        return None
    return decode(proc.stdout).rstrip("\n")


def config_set(cwd: str, key: str, value: str) -> None:
    run(["config", "--local", key, value], cwd)


def config_keys(cwd: str, pattern: str) -> list[str]:
    proc = run(["config", "--local", "-z", "--name-only", "--get-regexp", pattern], cwd, check=False)
    if proc.returncode != 0:
        return []
    # A subsection may hold spaces, so split on NUL only.
    return sorted({name for name in decode(proc.stdout).split("\0") if name})


def config_unset_all(cwd: str, key: str) -> None:
    proc = run(["config", "--local", "--unset-all", key], cwd, check=False)
    # Exit 5 means the key was already absent.
    if proc.returncode not in (0, 5):
        raise GitError(f"git config --unset-all {key}: {proc.stderr.decode(errors='replace').strip()}")


def ignore_case(cwd: str) -> bool:
    return out(["config", "--bool", "--get", "core.ignorecase"], cwd, check=False) == "true"


def remotes(cwd: str) -> list[str]:
    text = out(["remote"], cwd, check=False)
    return [line for line in text.splitlines() if line]


def remote_fetch_url(cwd: str, name: str) -> str | None:
    """The remote's first fetch URL, with url.<base>.insteadOf applied."""
    proc = run(["remote", "get-url", name], cwd, check=False)
    if proc.returncode != 0:
        return None
    return decode(proc.stdout).splitlines()[0] if proc.stdout else None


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


def worktree_problem(path: str, common: str, expected_git_dir: str | None = None) -> str | None:
    """Why path is not a usable worktree of the clone with this common directory, or None."""
    if not os.path.isdir(path):
        return "its directory is missing"
    top = toplevel(path)
    if top is None or not same_path(top, path):
        return "the directory is not the root of a worktree"
    proc = run(["rev-parse", "--path-format=absolute", "--git-common-dir", "--git-dir"], path, check=False)
    lines = decode(proc.stdout).splitlines()
    if proc.returncode != 0 or len(lines) != 2 or not same_path(lines[0], common):
        return "the directory now belongs to another repository"
    if expected_git_dir is not None and not same_path(lines[1], expected_git_dir):
        return "the directory now belongs to another worktree"
    return None


def has_head(cwd: str) -> bool:
    return run(["rev-parse", "--verify", "--quiet", "HEAD"], cwd, check=False).returncode == 0


def tracked(cwd: str, path: str) -> bool:
    """Whether path, or anything below it, is in the index or in HEAD.

    Under core.ignoreCase the comparison ignores case, since the file system
    then treats `Settings.Local.json` and `settings.local.json` as one file.
    """
    path = path.rstrip("/")
    if not ignore_case(cwd):
        if out(["ls-files", "-z", "--", path], cwd):
            return True
        return has_head(cwd) and bool(out(["ls-tree", "-r", "-z", "--name-only", "HEAD", "--", path], cwd))
    listings = [run(["ls-files", "-z"], cwd).stdout]
    if has_head(cwd):
        listings.append(run(["ls-tree", "-r", "-z", "--name-only", "HEAD"], cwd).stdout)
    folded_path = path.casefold()
    prefix = folded_path + "/"
    return any(
        name == folded_path or name.startswith(prefix)
        for data in listings
        for name in map(str.casefold, decode(data).split("\0"))
        if name
    )


def ignored(cwd: str, path: str, *, directory: bool = False) -> bool:
    """`git check-ignore -q` exits 0. A directory is checked with a trailing slash."""
    if directory and not path.endswith("/"):
        path += "/"
    return run(["check-ignore", "-q", "--", path], cwd, check=False).returncode == 0


def ignore_status(cwd: str, path: str, *, directory: bool = False) -> tuple[bool, tuple[str, str] | None] | None:
    """Whether path is ignored, as `ignored` decides it, and the file and
    pattern behind that, as `git check-ignore -v` names them. The file is
    relative to the worktree for its own `.gitignore` files, and absolute or
    under `.git/` for the rest. A pattern starting with `!` is a negation that
    un-ignores the path; for an existing directory Git reports one only for
    the name without its trailing slash, so a directory is asked both ways,
    in one call. None when `git check-ignore` fails, as it does for a path
    beyond a symlink."""
    names = [path.rstrip("/") + "/", path.rstrip("/")] if directory else [path]
    data = b"".join(name.encode("utf-8", "surrogateescape") + b"\0" for name in names)
    proc = run(["check-ignore", "-v", "-n", "-z", "--stdin"], cwd, check=False, input=data)
    fields = decode(proc.stdout).split("\0")
    # Four fields per name: source, line number, pattern, path; empty without a match.
    matches = [(fields[i], fields[i + 2]) if fields[i] else None for i in range(0, 4 * len(names), 4) if i + 3 < len(fields)]
    if proc.returncode not in (0, 1) or len(matches) != len(names):
        return None
    first = matches[0]
    if first is not None and not first[1].startswith("!"):
        return True, first
    negation = next((m for m in matches if m is not None and m[1].startswith("!")), None)
    return False, negation or first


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
        proc = run(["-c", f"core.excludesFile={f.name}", "check-ignore", "-q", "--", path], cwd, check=False)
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
            paths.update(p for p in decode(proc.stdout).split("\0") if p)
    return sorted(paths)
