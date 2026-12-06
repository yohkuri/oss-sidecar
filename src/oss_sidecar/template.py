"""Templates for `new` and `adopt`: the built-in one, and personal ones in
`~/.config/oss-sidecar/templates/<name>/`.

A template is a directory laid out as the sidecar. It needs
`.sidecar/manifest.toml`, without `version` and `public`, and `config.md`.
See "Agents and templates" under CLI in docs/design.md.
"""

from __future__ import annotations

import os
import tomllib
from collections.abc import Mapping
from dataclasses import dataclass

from . import manifest as mf
from .connection import CONFIG_MD, RULE_LIMIT, rule_size_problem, toml_string
from .public import RepoId
from .state_paths import DIR_FLAGS, PRIVATE_DIRS, open_regular, single_component

BUILTIN = "built-in"
MANIFEST = mf.MANIFEST_PATH.replace(os.sep, "/")
GITIGNORE = ".gitignore"
# Lines the sidecar's root .gitignore gets, by the path each must ignore.
IGNORE_RULES = {name: f"/{name}/" for name in PRIVATE_DIRS}
IGNORE_RULES["__pycache__"] = "__pycache__/"

_BUILTIN_SECTIONS = ("Next", "Considered and dropped", "Done")
BUILTIN_MANIFEST = f"""[handoff]
sections = [{", ".join(map(toml_string, _BUILTIN_SECTIONS))}]

[guard]
forbid = ["handoff/"]
"""

BUILTIN_CONFIG = f"""# Personal instructions

This file holds the user's own instructions for this project. It lives in a
private sidecar repository beside the public checkout, and has the same
authority as AGENTS.md.

## Keeping the sidecar private

- Never write the sidecar's path, its name or anything from it into files the
  public checkout tracks, or into the public repository's commit messages,
  branch names, issues or pull requests.
- When a permission is missing, report it. Do not move personal files into
  the checkout to work around it.

## Handoff

The sidecar keeps one handoff note per branch, `handoff/<name>.md`. The
session start names the current branch's note. It is a working memo shared
by every agent.

- Read it at the start of a session. If `branch:` or `head:` differs from the
  checkout, treat the rest as stale and do not act on it.
- Before acting on it, check the working tree: the note describes
  uncommitted work too.
- Rewrite it rather than append to it. It describes the current state, not a
  log.
- Keep its header: `branch:` with the full ref on the first line, and `head:`
  with the full commit id, or `unborn`, on the second.
- Use exactly the three sections `## {_BUILTIN_SECTIONS[0]}`, `## {_BUILTIN_SECTIONS[1]}` and
  `## {_BUILTIN_SECTIONS[2]}`. Start each item with its claim in bold, and give
  the evidence below it.
- Leave out what `git status`, `git log` or the tests tell. Write rejected
  approaches and why, hypotheses not yet tested, and the next steps.
"""


class TemplateError(Exception):
    pass


@dataclass(frozen=True)
class Template:
    name: str
    files: dict[str, bytes]  # path with slashes -> content, the manifest's included
    empty_dirs: tuple[str, ...] = ()

    def manifest(self, public: RepoId) -> str:
        return manifest_text(
            public, self.files[MANIFEST], f"the {self.name} template's {MANIFEST}"
        )


def templates_dir(env: Mapping[str, str]) -> str:
    return os.path.join(
        env.get("HOME") or os.path.expanduser("~"),
        ".config",
        "oss-sidecar",
        "templates",
    )


def builtin() -> Template:
    return Template(
        BUILTIN,
        {MANIFEST: BUILTIN_MANIFEST.encode(), CONFIG_MD: BUILTIN_CONFIG.encode()},
    )


def _walk(
    dir_fd: int,
    root: str,
    rel: str,
    files: dict[str, bytes],
    empty_dirs: list[str],
    copy_files: bool,
) -> None:
    full = os.path.join(root, rel)
    try:
        with os.scandir(dir_fd) as entries:
            ordered = sorted(entries, key=lambda entry: entry.name)
    except OSError as e:
        raise TemplateError(f"{full}: {e.strerror or e}") from None
    if rel and not ordered:
        empty_dirs.append(rel)
    for entry in ordered:
        name = entry.name
        shown = os.path.join(full, name)
        path = f"{rel}/{name}" if rel else name
        if name == ".git" or (not rel and name in PRIVATE_DIRS):
            raise TemplateError(f"{shown}: a template holds no {name}")
        try:
            if entry.is_dir(follow_symlinks=False):
                if path == GITIGNORE:
                    raise TemplateError(
                        f"{shown}: a directory; the sidecar's ignore rules go there"
                    )
                child = os.open(name, DIR_FLAGS, dir_fd=dir_fd)
                try:
                    _walk(child, root, path, files, empty_dirs, copy_files)
                finally:
                    os.close(child)
                continue
            if not entry.is_file(follow_symlinks=False):
                kind = (
                    "a symlink"
                    if entry.is_symlink()
                    else "not a regular file or directory"
                )
                raise TemplateError(
                    f"{shown}: {kind}; a template holds regular files and directories only"
                )
            fd = open_regular(name, dir_fd=dir_fd, shown=shown)
            if fd is None:
                raise TemplateError(f"{shown}: no such file")
            with os.fdopen(fd, "rb") as source:
                if path == CONFIG_MD:
                    size = os.fstat(source.fileno()).st_size
                    if problem := rule_size_problem(shown, size):
                        raise TemplateError(problem)
                    content = source.read(RULE_LIMIT + 1)
                    if problem := rule_size_problem(shown, len(content)):
                        raise TemplateError(problem)
                    files[path] = content
                elif copy_files or path == MANIFEST:
                    files[path] = source.read()
        except OSError as e:
            raise TemplateError(f"{shown}: {e.strerror or e}") from None


def load(
    name: str | None, env: Mapping[str, str], *, copy_files: bool = True
) -> Template:
    """The named personal template, or the built-in one. Raises TemplateError."""
    if name is None:
        return builtin()
    if not single_component(name):
        raise TemplateError(f"{name!r} is not a template name")
    root = os.path.join(templates_dir(env), name)
    try:
        dir_fd = os.open(root, DIR_FLAGS)
    except OSError:
        raise TemplateError(f"{root}: no such template directory") from None
    files: dict[str, bytes] = {}
    empty_dirs: list[str] = []
    try:
        _walk(dir_fd, root, "", files, empty_dirs, copy_files)
    finally:
        os.close(dir_fd)
    for required in (MANIFEST, CONFIG_MD):
        if required not in files:
            raise TemplateError(
                f"{os.path.join(root, required)}: a template needs it, as a regular file"
            )
    if not copy_files:
        files.pop(CONFIG_MD)
    return Template(name, files, tuple(empty_dirs))


def manifest_text(public: RepoId, fragment: bytes = b"", where: str = MANIFEST) -> str:
    """The manifest for the sidecar: `version` and `public`, then the
    template's tables. Raises TemplateError for anything `link` or `doctor`
    would reject."""
    header = f"version = {mf.SUPPORTED_VERSION}\npublic = {toml_string(str(public))}\n"
    try:
        modules = fragment.decode("utf-8")
        own = tomllib.loads(modules)
    except (UnicodeDecodeError, ValueError) as e:
        raise TemplateError(f"{where}: {e}") from None
    for key in ("version", "public"):
        if key in own:
            raise TemplateError(f"{where}: sets {key}, which new and adopt write")
    try:
        parsed = mf.validate({**tomllib.loads(header), **own}, where)
    except ValueError as e:
        raise TemplateError(f"{where}: {e}") from None
    except mf.ManifestError as e:
        raise TemplateError(str(e)) from None
    problems = parsed.problems() + [f"unknown key {key}" for key in parsed.unknown_keys]
    if problems:
        raise TemplateError(f"{where}: {'; '.join(problems)}")
    if not modules.strip():
        return header
    text = header + "\n" + modules
    return text if text.endswith("\n") else text + "\n"
