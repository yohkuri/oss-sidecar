"""`sidecar codex [args...]`: check `.codex/`, then start Codex with
`--add-dir <sidecar>` for a new session.

The arguments are read by the options and subcommands of codex-cli 0.173.0
(`--help` and source, hidden aliases included), as clap reads them. See
"Keeping `.codex/` the tool's own" and "Operation" under "Codex write
access" in docs/design.md.
"""

from __future__ import annotations

import contextlib
import os
import re
import secrets
import shutil
import stat
import subprocess
import sys
from dataclasses import dataclass
from itertools import takewhile

from . import connection as conn
from . import codex_access, git, items, locate, ownership, where
from .manifest import ManifestError
from .state_paths import STATE, open_dir, relative_inside

KNOWN_VERSION = "0.173.0"
VERSION_TOLD = "codex-version-told"  # in the sidecar's .state/: the other Codex version last warned of

_SHORT_VALUE = {
    "c": "config",
    "m": "model",
    "p": "profile",
    "s": "sandbox",
    "a": "ask-for-approval",
    "o": "output-last-message",
    "i": "image",
}
# Long options that take a value, at any level. --image takes one or more.
_VALUE = set(_SHORT_VALUE.values()) | {
    "enable",
    "disable",
    "remote-auth-token-env",
    "local-provider",
    "add-dir",
    "thread-source",
    "cyber-access-program",
    "output-schema",
    "color",
    "base",
    "commit",
    "title",
}
_FLAGS = {
    "strict-config",
    "oss",
    "approve-for-me",
    "not-so-yolo",
    "dangerously-bypass-approvals-and-sandbox",
    "yolo",
    "dangerously-bypass-hook-trust",
    "search",
    "no-alt-screen",
    "no-daemon",
    "help",
    "version",
    "last",
    "all",
    "include-non-interactive",
    "skip-git-repo-check",
    "trust",
    "ephemeral",
    "ignore-user-config",
    "ignore-rules",
    "json",
    "experimental-json",
    "uncommitted",
}
_SHORT_FLAGS = set("hV")
# Options that would start the session elsewhere than the directory checked.
_ELSEWHERE = {
    "cd": "-C and --cd start Codex in another directory than the one sidecar codex checks; cd there and run it again",
    "worktree": "--worktree starts Codex in a checkout sidecar codex has not checked; run it in that checkout instead",
    "remote": "--remote runs Codex on an app server whose files sidecar codex cannot check",
}
# A name Codex takes for -p/--profile (`ProfileV2Name`); it refuses any other.
_PROFILE_NAME = re.compile(r"[A-Za-z0-9_-]+")
_PROFILE_SUFFIX = ".config.toml"

# The other top-level subcommands and aliases, hidden ones included.
_OTHER_TOP = {
    "agents",
    "tcp-tunnel",
    "review",
    "login",
    "git-credential",
    "logout",
    "mcp",
    "plugin",
    "app-server",
    "remote-control",
    "app",
    "completion",
    "update",
    "doctor",
    "sandbox",
    "debug",
    "execpolicy",
    "apply",
    "a",
    "queue",
    "archive",
    "delete",
    "migrate-rollouts",
    "migrate-nfs-db",
    "unarchive",
    "cloud",
    "cloud-tasks",
    "responses-api-proxy",
    "exec-server",
    "features",
    "help",
}
_EXEC = {"exec", "e"}
_CONTINUING = {"resume", "fork"}
_EXEC_SUBCOMMANDS = {"review", "help"} | _CONTINUING


class Refused(Exception):
    """sidecar codex will not start Codex with these arguments or here."""


@dataclass(frozen=True)
class Launch:
    # where `--add-dir <sidecar>` goes, or None to pass the arguments through
    grant_at: int | None
    markers: bool = False  # a -c option sets project_root_markers
    profiles: tuple[str, ...] = ()  # every -p/--profile value, at any level

    def argv(self, args: list[str], store: str) -> list[str]:
        if self.grant_at is None:
            return args
        return [*args[: self.grant_at], "--add-dir", store, *args[self.grant_at :]]


def _refuse_elsewhere(name: str) -> None:
    if name in _ELSEWHERE:
        raise Refused(_ELSEWHERE[name])


def _sets_markers(value: str | None) -> bool:
    return (
        value is not None and value.split("=", 1)[0].strip() == codex_access.MARKERS_KEY
    )


def parse(args: list[str]) -> Launch:
    """Where the grant goes, or Refused. A new session gets it: no
    subcommand, or `exec` other than `exec resume` and `exec fork`. A
    continued one does not, since it may belong to another checkout. Any
    argument `resume` or `fork` before `--` counts as one, even where clap
    would read it otherwise, so a misreading never grants."""
    level = "top"  # top, exec, or done once the subcommand is decided
    grant_at: int | None = 0
    greedy = False  # the values of -i/--image go on until the next option
    markers = False
    profiles: list[str] = []
    values = iter(enumerate(args, start=1))
    for i, arg in values:
        if arg == "--":
            break
        if arg.startswith("--"):
            name, attached, value = arg[2:].partition("=")
            _refuse_elsewhere(name)
            greedy = name == "image" and not attached
            if name in _VALUE and not attached:
                _, value = next(values, (0, None))
            elif name not in _VALUE and name not in _FLAGS and not attached:
                raise Refused(
                    f"sidecar codex does not know {arg}, so it cannot tell whether the next argument is its value; "
                    f"give it as {arg}=<value> if it takes one"
                )
            markers = markers or name == "config" and _sets_markers(value)
            if name == "profile" and value is not None:
                profiles.append(value)
            continue
        if arg.startswith("-") and arg != "-":
            greedy = False
            for at, letter in enumerate(arg[1:], start=1):
                if letter == "C":
                    raise Refused(_ELSEWHERE["cd"])
                if letter in _SHORT_FLAGS:
                    continue
                if name := _SHORT_VALUE.get(letter):
                    rest = arg[at + 1 :]
                    value = (
                        next(values, (0, None))[1]
                        if not rest
                        else rest.removeprefix("=")
                    )
                    # As clap does: `-i x` and `-ix` take more values, `-i=x` takes one.
                    greedy = name == "image" and not rest.startswith("=")
                    markers = markers or name == "config" and _sets_markers(value)
                    if name == "profile" and value is not None:
                        profiles.append(value)
                    break  # the rest of the argument is the value
                raise Refused(f"sidecar codex does not know -{letter} in {arg}")
            continue
        if greedy:
            continue  # another value of -i/--image, `-` included
        if level == "top":
            if arg in _EXEC:
                level, grant_at = "exec", i
            elif arg in _CONTINUING:
                level = "done"
            elif arg in _OTHER_TOP:
                raise Refused(
                    f"sidecar codex starts sessions; run codex {arg} directly"
                )
        elif level == "exec" and arg in _EXEC_SUBCOMMANDS:
            if arg == "help":
                raise Refused("run codex exec help directly")
            level = "done"
    if any(arg in _CONTINUING for arg in takewhile(lambda arg: arg != "--", args)):
        grant_at = None
    return Launch(grant_at, markers, tuple(profiles))


# --- the .codex/ directories ----------------------------------------------------


def _layer_dirs(relative: str) -> list[str]:
    """Each directory from the checkout root down to the starting directory."""
    dirs = [""]
    if relative:
        for part in relative.split("/"):
            dirs.append(os.path.join(dirs[-1], part))
    return dirs


def _entries(directory: str) -> dict[str, bool]:
    """The directory and all paths below it, without following symlinks, and whether
    it is an empty directory. Raises OSError."""
    found: dict[str, bool] = {}

    def fail(e: OSError) -> None:
        raise e

    for parent, dirs, files in os.walk(directory, onerror=fail):
        found[parent] = not (dirs or files)
        found.update((os.path.join(parent, name), False) for name in (*dirs, *files))
    return found


@dataclass
class Check:
    foreign: list[
        str
    ]  # "<path>: <reason>", what Codex would load that is not the tool's
    tracked: list[str]  # paths the current branch tracks


def _check_checkout(
    checkout: str, dirs: list[str], want: bytes, result: Check, why: str = ""
) -> None:
    """The `.codex` in each of dirs, which are in the checkout, compared
    with what Git tracks there by exact name."""
    layers = dict.fromkeys(
        layer
        for d in dirs
        if os.path.lexists(
            os.path.join(checkout, layer := os.path.join(d, conn.CODEX_DIR))
        )
    )
    paths: dict[str, bool] = {}
    for layer in layers:
        path = os.path.join(checkout, layer)
        if os.path.isdir(path) and not os.path.islink(path):
            entries = _entries(path)
            paths.update(
                (os.path.relpath(entry, checkout), empty)
                for entry, empty in entries.items()
            )
        else:
            paths[layer] = False
    if not paths:
        return
    tracked = git.tracked_entries(
        checkout, list(layers), [rel for rel, empty in paths.items() if not empty]
    )
    own_config = os.path.join(conn.CODEX_DIR, conn.CODEX_CONFIG)
    for rel, empty in paths.items():
        path = os.path.join(checkout, rel)
        try:
            mode = os.lstat(path).st_mode
        except OSError:
            mode = 0
        if stat.S_ISLNK(mode):
            if rel in layers and not os.path.isdir(path):
                continue  # Codex loads no layer from a .codex that is not a directory
            whose = (
                "the branch tracks it" if rel in tracked else "the tool did not make it"
            )
            result.foreign.append(
                f"{path}: a symlink {whose}; Codex loads what it leads to, which sidecar codex cannot check{why}"
            )
        elif stat.S_ISDIR(mode):
            if empty:  # Git tracks no directory, so not even one a tracked file was removed from
                result.foreign.append(
                    f"{path}/: an empty directory; Codex still takes it as part of a layer{why}"
                )
        elif rel in layers:
            continue  # not a directory, so Codex loads no layer from it
        elif rel in tracked:
            result.tracked.append(path)
        elif rel == own_config and items.matches_regular(path, want):
            continue  # the tool's own config.toml for this sidecar
        else:
            result.foreign.append(
                f"{path}: not written by the tool for this sidecar{why}"
            )


def check(top: str, relative: str, store: str) -> Check:
    """Every `.codex/` from the checkout root down to the relative start directory and, in a linked
    worktree, its counterpart in the main checkout, whose hooks Codex loads
    for it. Untracked content other than the tool's own `config.toml` in a
    root's `.codex/` is foreign, an empty directory included, and so is a
    symlink Codex would follow. Raises OSError or GitError."""
    result = Check([], [])
    want = conn.codex_config(store)
    dirs = _layer_dirs(relative)
    _check_checkout(top, dirs, want, result)
    main = codex_access.main_root(top)
    if (
        main is not None
        and main != top
        and not git.same_path(main, top)
        and os.path.isdir(main)
    ):
        _check_checkout(
            main, dirs, want, result, "; Codex takes this worktree's hooks from it"
        )
    return result


# --- the command ----------------------------------------------------------------


_VERSION = re.compile(r"\d+(?:\.\d+)+(?:[-+][0-9A-Za-z.+-]*)?")


def _version(exe: str, env: dict[str, str]) -> str | None:
    """Codex's version, from `codex --version` run with the environment Codex will get."""
    try:
        proc = subprocess.run(
            [exe, "--version"], capture_output=True, env=env, timeout=10, check=False
        )
    except OSError, subprocess.SubprocessError:
        return None
    words = proc.stdout.decode("utf-8", "replace").split()
    return (
        words[-1]
        if proc.returncode == 0 and words and _VERSION.fullmatch(words[-1])
        else None
    )


def _first_told(store: str, version: str) -> bool:
    """Record in the sidecar's .state/ that this version was warned of, and
    whether it had not been before; True whenever that cannot be told."""
    try:
        if not conn.state_usable(store):
            return True
        dir_fd = open_dir(store, STATE)
        try:
            try:
                fd = os.open(
                    VERSION_TOLD,
                    os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK,
                    dir_fd=dir_fd,
                )
            except FileNotFoundError:
                told = None
            else:
                with os.fdopen(fd, "rb") as f:
                    told = (
                        f.read(256)
                        if stat.S_ISREG(os.fstat(f.fileno()).st_mode)
                        else None
                    )
            if told == version.encode():
                return False
            # A new file renamed over the record, so that a hard link there is replaced, not written through.
            tmp = f".{VERSION_TOLD}.{secrets.token_hex(8)}.tmp"
            fd = os.open(
                tmp,
                os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW,
                0o600,
                dir_fd=dir_fd,
            )
            try:
                with os.fdopen(fd, "wb") as f:
                    f.write(version.encode())
                os.replace(tmp, VERSION_TOLD, src_dir_fd=dir_fd, dst_dir_fd=dir_fd)
            except BaseException:
                with contextlib.suppress(OSError):
                    os.unlink(tmp, dir_fd=dir_fd)
                raise
        finally:
            os.close(dir_fd)
    except OSError, git.GitError, UnicodeError:
        pass
    return True


def version_warning(store: str, version: str | None) -> str | None:
    """The warning for a Codex other than the version the arguments are read
    by: once per version, and every time for one it cannot read."""
    if version == KNOWN_VERSION:
        return None
    if version is None:
        return f"sidecar codex reads Codex's arguments as codex-cli {KNOWN_VERSION} does, and cannot tell this Codex's version"
    if not _first_told(store, version):
        return None
    return (
        f"sidecar codex reads Codex's arguments as codex-cli {KNOWN_VERSION} does, and this is {version}: "
        "it refuses an option it does not know unless given as --name=value, "
        "but may misread a new subcommand that continues a session, or a known option whose number of values changed"
    )


def _refuse_markers(launch: Launch) -> None:
    """Refused where project_root_markers is set: in a -c option, the user's
    config.toml, or the file of any profile given, which Codex merges before
    it looks for the project root. A profile name Codex refuses is left to
    Codex, and so is a profile file that does not exist, which it ignores."""
    if problem := codex_access.home_problem(os.environ):
        raise Refused(f"{problem}; Codex refuses to start with it")
    sources = ["a -c option"] if launch.markers else []
    try:
        base = codex_access.config_path(os.environ)
        if codex_access.MARKERS_KEY in (codex_access.read_config(base) or {}):
            sources.append(base)
    except codex_access.ConfigError as e:
        raise Refused(
            f"{e}; sidecar codex cannot tell whether it sets {codex_access.MARKERS_KEY}"
        ) from None
    home = os.path.dirname(base)
    for name in dict.fromkeys(launch.profiles):
        if not _PROFILE_NAME.fullmatch(name):
            continue
        path = os.path.join(home, name + _PROFILE_SUFFIX)
        try:
            if codex_access.MARKERS_KEY in (codex_access.read_config(path) or {}):
                sources.append(path)
        except codex_access.ConfigError as e:
            raise Refused(
                f"{e}; sidecar codex cannot tell whether --profile {name} sets {codex_access.MARKERS_KEY}"
            ) from None
    if sources:
        raise Refused(
            f"{codex_access.MARKERS_KEY} is set in {', '.join(sources)}, "
            "so Codex may load .codex/ directories other than the ones sidecar codex checks"
        )


@git.per_command
def prepare(args: list[str], cwd: str) -> tuple[list[str], str, list[str]]:
    """Codex's arguments with the grant, the sidecar, and the warnings to
    show first. Raises Refused, or what finding the link raises."""
    launch = parse(args)
    git.forbid_lazy_fetch()
    top, linked = where.store_or_link(cwd)
    if linked is None:
        raise Refused("this is the sidecar; run sidecar codex in a linked checkout")
    real_cwd, real_top = os.path.realpath(cwd), os.path.realpath(top)
    relative = "" if real_cwd == real_top else relative_inside(real_cwd, real_top)
    if relative is None:
        raise Refused(f"Git finds {top}, which does not hold {cwd}")
    try:
        target = where.checked_link(top, linked)
        target.manifest.require_supported()
    except (locate.NotFound, ManifestError) as e:
        raise Refused(str(e)) from None
    store = target.store
    if ownership.linked_record(target.common_dir, store) is None:
        raise Refused(f"sidecar link has not verified {store}; run sidecar link")
    _refuse_markers(launch)
    found = check(top, relative, store)
    if found.foreign:
        raise Refused(
            "Codex would load content in .codex/ that is not the tool's:\n"
            + "\n".join(f"  {line}" for line in found.foreign)
            + "\nMove it out; sidecar link moves foreign files out of the tool's own .codex/, and sidecar doctor shows the rest"
        )
    warnings = []
    if found.tracked:
        warnings.append(
            "the current branch tracks "
            + ", ".join(found.tracked)
            + "; Codex loads it where it trusts the checkout, and the tool never overwrites it"
        )
    return launch.argv(args, store), store, warnings


def main(args: list[str]) -> int:
    from .git_env import clear_repository_variables
    from .report import one_line

    def fail(e: Exception) -> int:
        print(
            one_line(f"sidecar codex: {e}")
            if not isinstance(e, Refused)
            else f"sidecar codex: {e}",
            file=sys.stderr,
        )
        return 2

    # Checked without what would point Git at another repository, then
    # started with the environment as it was, GIT_NO_LAZY_FETCH included.
    before = dict(os.environ)
    clear_repository_variables()
    try:
        argv, store, warnings = prepare(args, os.getcwd())
        exe = shutil.which("codex")
        if exe is None:
            raise Refused("codex is not on PATH")
        if warning := version_warning(store, _version(exe, before)):
            warnings.append(warning)
    except (Refused, locate.NotFound, git.GitError, OSError, UnicodeError) as e:
        return fail(e)
    finally:
        os.environ.clear()
        os.environ.update(before)
    for warning in warnings:
        print(one_line(f"sidecar codex: {warning}"), file=sys.stderr)
    sys.stderr.flush()
    sys.stdout.flush()
    try:
        os.execv(exe, [exe, *argv])
    except OSError as e:
        return fail(e)
    return 2  # pragma: no cover - execv does not return
