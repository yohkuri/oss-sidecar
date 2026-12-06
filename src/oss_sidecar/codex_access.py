"""What Codex grants in a checkout: the trust it saved for the checkout, and
the writable roots of the user's configuration. Read from the user's
`config.toml` only, never written. See "Trust is a permission of its own"
in docs/design.md.

Codex decides, for each `.codex/` it finds between the project root and the
session's working directory, whether to load it: the first saved decision
for the layer's directory, then for the project root, then for the main
checkout's root, trying the canonical spelling of each before the one given
(measured, codex-cli 0.173.0). The project root is the nearest directory with
a `.git` file or a `.git` directory holding `HEAD`, unless
`project_root_markers` says otherwise, which the tool does not follow.
`decide` takes the worktree it is given as the project root; its callers
pass the checkout root Git reports. That differs from Codex's root under a
`.git` directory that holds `HEAD` but that Git does not accept, and where a
profile sets `project_root_markers`.
"""

from __future__ import annotations

import os
import sys
import tomllib
from collections.abc import Mapping
from dataclasses import dataclass

from . import git
from .connection import CODEX_DIR
from .state_paths import relative_inside

TRUSTED = "trusted"
UNTRUSTED = "untrusted"
MARKERS_KEY = "project_root_markers"
TOLD = "codex-tracked"  # the session state's key for the warning last told, by worktree
_GIT_FILE_LIMIT = 64 * 1024  # as Codex reads a .git file or a worktree's metadata


class ConfigError(Exception):
    """The user's Codex configuration could not be read."""


class InvalidHome(ConfigError):
    """An explicit CODEX_HOME is not a directory, or Codex finds no home at
    all; Codex refuses to start either way."""


@dataclass(frozen=True)
class UserConfig:
    path: str
    projects: dict[str, str]  # each saved trust level, by the key as written
    writable_roots: tuple[
        str, ...
    ]  # [sandbox_workspace_write] at user level, as absolute paths
    markers: bool  # project_root_markers is set, so the project root may differ


_NO_HOME = (
    "Codex finds no home directory: HOME is empty or unset, and the account has none"
)


def explicit_home(env: Mapping[str, str]) -> str | None:
    """CODEX_HOME as Codex takes it: Codex reads it with `std::env::var`, so
    an empty value, or one that is not UTF-8, counts as unset (source,
    codex-cli 0.173.0)."""
    value = env.get("CODEX_HOME")
    if not value:
        return None
    try:
        os.fsencode(value).decode("utf-8")
    except UnicodeError:
        return None
    return value


def _raw_user_home(env: Mapping[str, str]) -> str | None:
    """The user's home as Codex's `dirs::home_dir` gives it (source): HOME
    as written unless it is empty or unset, else the account's passwd entry;
    None when there is none. An env without HOME, as tests pass, reads this
    process's."""
    value = env["HOME"] if "HOME" in env else os.environ.get("HOME")
    if value:
        return value
    try:
        import pwd
    except ImportError:  # no passwd database: as Python finds the home
        value = os.path.expanduser("~")
        return None if value == "~" else value
    try:
        return pwd.getpwuid(os.getuid()).pw_dir or None
    except KeyError:
        return None


def user_home(env: Mapping[str, str]) -> str | None:
    """The user's home made absolute from this directory and normalized
    lexically, as Codex makes its default home; None when there is none."""
    raw = _raw_user_home(env)
    return None if raw is None else os.path.abspath(raw)


def home(env: Mapping[str, str]) -> str:
    """Codex's home. Raises InvalidHome when Codex finds none."""
    if explicit := explicit_home(env):
        return explicit
    user = user_home(env)
    if user is None:
        raise InvalidHome(_NO_HOME)
    return os.path.join(user, ".codex")


def runtime_home(env: Mapping[str, str]) -> str:
    """Codex canonicalizes an explicit CODEX_HOME and leaves its default path as written."""
    path = home(env)
    return canonical(path) if explicit_home(env) else path


def home_problem(env: Mapping[str, str]) -> str | None:
    """Why Codex cannot use a home here; Codex refuses to start too."""
    if explicit := explicit_home(env):
        return (
            None
            if os.path.isdir(explicit)
            else f"CODEX_HOME={explicit} is not a directory"
        )
    return _NO_HOME if user_home(env) is None else None


def config_path(env: Mapping[str, str]) -> str:
    return os.path.join(home(env), "config.toml")


def read_config(path: str) -> dict | None:
    """Read Codex's TOML, or return None for a missing file. Raises ConfigError."""
    try:
        with open(path, "rb") as f:
            data = tomllib.load(f)
    except FileNotFoundError:
        return None
    # A TOMLDecodeError and a UnicodeDecodeError are ValueErrors; nesting deep enough recurses too far.
    except (OSError, ValueError, RecursionError) as e:
        raise ConfigError(f"{path}: {e}") from None
    return data


def load(env: Mapping[str, str]) -> UserConfig | None:
    """The user's configuration, or None when there is no file. Raises ConfigError."""
    path = config_path(env)
    data = read_config(path)
    if data is None:
        return None
    projects = {}
    table = data.get("projects", {})
    if not isinstance(table, dict):
        raise ConfigError(f"{path}: projects is not a table, which Codex refuses")
    for key, project in table.items():
        level = project.get("trust_level") if isinstance(project, dict) else project
        if not isinstance(project, dict) or level not in (None, TRUSTED, UNTRUSTED):
            raise ConfigError(
                f"{path}: projects.{key!r} is not a project with a trust_level Codex reads"
            )
        if level is not None:
            projects[key] = level
    sandbox = data.get("sandbox_workspace_write")
    roots = sandbox.get("writable_roots") if isinstance(sandbox, dict) else None
    writable = tuple(
        _resolve_root(root, env)
        for root in (roots if isinstance(roots, list) else ())
        if isinstance(root, str)
    )
    return UserConfig(path, projects, writable, MARKERS_KEY in data)


def _resolve_root(root: str, env: Mapping[str, str]) -> str:
    """A writable root as Codex resolves it: `~` from the user's home as
    written, then a relative path against Codex's home, canonical when
    CODEX_HOME names it."""
    if (root == "~" or root.startswith("~/")) and (
        user := _raw_user_home(env)
    ) is not None:
        root = os.path.join(user, root[1:].lstrip("/"))
    return os.path.normpath(os.path.join(runtime_home(env), root))


def load_for_trust(env: Mapping[str, str]) -> UserConfig | None:
    """The saved settings or Codex's defaults. None when Codex has no home."""
    if problem := home_problem(env):
        raise InvalidHome(problem)
    if not os.path.isdir(home(env)):
        return None
    return load(env) or UserConfig(config_path(env), {}, (), False)


def canonical(path: str) -> str:
    """The path with symlinks resolved and, on macOS, in the file system's
    own spelling, as Codex canonicalizes it."""
    real = os.path.realpath(path)
    if sys.platform != "darwin":
        return real
    import fcntl

    try:
        fd = os.open(real, os.O_RDONLY | os.O_NONBLOCK)
    except OSError:
        return real
    try:
        return os.fsdecode(
            fcntl.fcntl(fd, fcntl.F_GETPATH, b"\0" * 1024).split(b"\0", 1)[0]
        )
    except OSError:
        return real
    finally:
        os.close(fd)


def _keys(path: str) -> list[str]:
    """The canonical spelling, then the one given."""
    return list(dict.fromkeys([canonical(path), path]))


def _read_small(path: str) -> str | None:
    """A small regular file's text, as Codex reads Git metadata: not through a symlink."""
    if os.path.islink(path) or not os.path.isfile(path):
        return None
    try:
        with open(path, "rb") as f:
            data = f.read(_GIT_FILE_LIMIT + 1)
    except OSError:
        return None
    return git.decode(data).strip() if len(data) <= _GIT_FILE_LIMIT else None


def _gitdir_file(dot: str) -> str | None:
    """The directory a `.git` file names, relative to the file's directory."""
    if os.path.islink(dot) or not os.path.isfile(dot):
        return None
    text = _read_small(dot)
    target = git.marker_target(os.path.dirname(dot), text) if text is not None else None
    return os.path.normpath(target) if target is not None else None


def main_root(worktree: str) -> str | None:
    """The main checkout's root as Codex finds it, which a linked worktree
    takes trust and hooks from: the worktree itself for a main checkout, or
    the root the worktree's Git metadata leads to and back from; None where
    Codex finds none, as for a separate Git directory or a moved worktree."""
    dot = os.path.join(worktree, ".git")
    if os.path.isdir(dot) and not os.path.islink(dot):
        return worktree
    git_dir = _gitdir_file(dot)
    if git_dir is None or os.path.islink(git_dir) or not os.path.isdir(git_dir):
        return None
    real_git_dir = canonical(git_dir)
    worktrees = os.path.dirname(real_git_dir)
    if os.path.basename(worktrees) != "worktrees":
        return None
    common = os.path.dirname(worktrees)
    back = _read_small(os.path.join(real_git_dir, "gitdir"))
    commondir = _read_small(os.path.join(real_git_dir, "commondir"))
    if not back or not commondir:
        return None
    back = os.path.join(real_git_dir, back)
    if os.path.basename(back) != ".git":
        return None
    if (
        canonical(os.path.dirname(back)) != canonical(worktree)
        or canonical(os.path.join(real_git_dir, commondir)) != common
    ):
        return None
    root = os.path.dirname(os.path.dirname(os.path.dirname(git_dir)))
    main_dot = os.path.join(root, ".git")
    main_git = main_dot if os.path.isdir(main_dot) else _gitdir_file(main_dot)
    return root if main_git is not None and canonical(main_git) == common else None


@dataclass(frozen=True)
class Decision:
    level: str | None  # TRUSTED, UNTRUSTED, or None when nothing is saved
    key: str | None  # the projects key it came from

    @property
    def trusted(self) -> bool:
        return self.level == TRUSTED


def _saved(config: UserConfig, path: str) -> Decision:
    for key in _keys(path):
        if key in config.projects:
            return Decision(config.projects[key], key)
    return Decision(None, None)


def decide(
    config: UserConfig, layer: str, worktree: str, *, inherited: Decision | None = None
) -> Decision:
    """Codex's saved decision for the `.codex/` in the layer directory of
    the worktree, taking the worktree as the project root."""
    if not config.projects:
        return Decision(None, None)
    decision = _saved(config, layer)
    if decision.level is not None:
        return decision
    if inherited is not None:
        return inherited
    if worktree != layer:
        decision = _saved(config, worktree)
        if decision.level is not None:
            return decision
    root = main_root(worktree)
    return (
        _saved(config, root)
        if root is not None and root not in (layer, worktree)
        else decision
    )


def replaced_roots(config: UserConfig, store: str) -> list[str]:
    """The user-level writable roots, other than the sidecar, that the
    generated `.codex/config.toml` takes the place of where it is in effect."""
    return [root for root in config.writable_roots if not git.same_path(root, store)]


def covers(config: UserConfig, store: str) -> bool:
    """Whether a user-level writable root holds the sidecar."""
    real = os.path.realpath(store)
    for root in config.writable_roots:
        base = os.path.realpath(root)
        if real == base or relative_inside(real, base) is not None:
            return True
    return False


def trust_note(worktree: str, decision: Decision) -> str:
    """What Codex's trust means for the worktree, for `link` and `doctor`."""
    if decision.trusted:
        return (
            f"codex: {worktree} is trusted ({decision.key}), so Codex loads the project layer on every branch: "
            ".codex/config.toml, project hooks and the exec policy rules in .codex/rules/, which may set the sandbox, "
            "approvals and MCP servers"
        )
    if decision.level == UNTRUSTED:
        return f"codex: {worktree} is marked untrusted ({decision.key}), so Codex loads none of its .codex/"
    return f"codex: {worktree} is not trusted, so Codex loads none of its .codex/; sidecar codex grants the sidecar without trust"


def tracked_loads(decision: Decision) -> str:
    """Why a trusted checkout's tracked project layer needs review."""
    return f"Codex trusts {decision.key}, so Codex sessions load it; the tool never overwrites it"


def tracked_warning(worktree: str, env: Mapping[str, str]) -> list[str] | None:
    """The warning, if any, for a current branch that tracks `.codex/` in a
    checkout Codex trusts; None when it could not be told, so that what was
    told before stands. Starts Git only where Codex trusts the checkout."""
    if home_problem(env):
        return None
    try:
        config = load(env)
    except ConfigError:
        return None
    if config is None:
        return []
    if config.markers:
        return None  # which .codex/ Codex loads is not known; `sidecar doctor` says so
    decision = decide(config, worktree, worktree)
    if not decision.trusted:
        return []
    try:
        if not git.tracked(worktree, CODEX_DIR):
            return []
    except git.GitError:
        return None  # `sidecar doctor` says what Git could not
    return [
        (
            f"the current branch tracks {os.path.join(worktree, CODEX_DIR)}/, and {tracked_loads(decision)}. "
            "Review it before starting Codex."
        )
    ]
