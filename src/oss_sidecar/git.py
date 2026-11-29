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
from dataclasses import dataclass, field

from . import deadline

# `git worktree list --porcelain -z` needs 2.36.
MIN_VERSION = (2, 36)
# `--attr-source`, which reads attributes from a tree instead of the worktree.
ATTR_SOURCE = (2, 40)
SYMLINK_MODE = "120000"


class GitError(Exception):
    pass


def run(
    args: list[str], cwd: str, *, check: bool = True, input: bytes | None = None, env: dict[str, str] | None = None
) -> subprocess.CompletedProcess:
    try:
        proc = deadline.run(["git", "--no-optional-locks", "-c", "core.fsmonitor=false", *args], cwd=cwd, input=input, env=env)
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


def config_get_any(cwd: str, key: str, *, env: dict[str, str] | None = None) -> str | None:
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


def config_bool(cwd: str, key: str) -> bool:
    """A boolean setting as Git reads it; False when unset."""
    return out(["config", "--type=bool", "--get", key], cwd, check=False) == "true"


def ignore_case(cwd: str) -> bool:
    return config_bool(cwd, "core.ignorecase")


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


def has_head(cwd: str, *, env: dict[str, str] | None = None) -> bool:
    return run(["rev-parse", "--verify", "--quiet", "HEAD"], cwd, check=False, env=env).returncode == 0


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


def blobs(cwd: str, ids: list[str], *, max_size: int | None = None, env: dict[str, str] | None = None) -> dict[str, bytes]:
    """The content of each blob among ids, as stored; with max_size, only
    those no larger. A missing object is left out. Raises GitError."""
    ids = list(dict.fromkeys(ids))
    if max_size is not None and ids:
        listing = run(["cat-file", "--batch-check=%(objectname) %(objecttype) %(objectsize)"], cwd, input="".join(f"{i}\n" for i in ids).encode(), env=env)
        small = []
        for line in decode(listing.stdout).splitlines():
            fields = line.split()
            if len(fields) == 3:
                oid, kind, size = fields
                if kind == "blob" and int(size) <= max_size:
                    small.append(oid)
        ids = small
    if not ids:
        return {}
    data = run(["cat-file", "--batch"], cwd, input="".join(f"{i}\n" for i in ids).encode(), env=env).stdout
    found: dict[str, bytes] = {}
    pos = 0
    while pos < len(data):
        end = data.index(b"\n", pos)
        header = data[pos:end].decode().split()
        if len(header) != 3:  # "<oid> missing"
            pos = end + 1
            continue
        oid, kind, size = header
        start = end + 1
        stop = start + int(size)
        if kind == "blob":
            found[oid] = data[start:stop]
        pos = stop + 1
    return found


def blob_head(cwd: str, oid: str, size: int) -> bytes:
    """The first size bytes of a blob, without reading the rest. Raises
    GitError when the blob cannot be read."""
    argv = ["git", "--no-optional-locks", "-c", "core.fsmonitor=false", "cat-file", "blob", oid]
    with subprocess.Popen(argv, cwd=cwd, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE) as proc:
        assert proc.stdout is not None and proc.stderr is not None
        head = proc.stdout.read(size)
        if len(head) == size:
            proc.kill()  # it may have more to write
            return head
        error = proc.stderr.read()
        if proc.wait() != 0:
            raise GitError(f"git cat-file blob {oid}: {decode(error).strip() or 'exit ' + str(proc.returncode)}")
    return head


# The first Git that honours GIT_NO_LAZY_FETCH.
NO_LAZY_FETCH = (2, 44, 1)


def no_lazy_fetch(cwd: str) -> dict[str, str]:
    """An environment in which Git fetches no missing object of a partial
    clone. Raises GitError in a partial clone whose Git would fetch anyway."""
    if version() < NO_LAZY_FETCH and config_get(cwd, "extensions.partialClone") is not None:
        raise GitError(f"this partial clone would fetch missing objects, which Git {'.'.join(map(str, version()))} cannot be told not to")
    return {**os.environ, "GIT_NO_LAZY_FETCH": "1"}


def tree_entries(cwd: str, *, head: bool, env: dict[str, str] | None = None) -> list[tuple[str, str, str]]:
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
    return ["-c", "core.attributesFile=/dev/null", f"--attr-source={empty_tree(cwd, object_format)}"]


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
