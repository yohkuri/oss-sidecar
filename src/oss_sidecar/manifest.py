"""Reading and validating `.sidecar/manifest.toml`.

See "Manifest" in docs/design.md.
"""

from __future__ import annotations

import os
import re
import tomllib
import unicodedata
from collections.abc import Callable
from dataclasses import dataclass, field
from typing import TypeGuard

from . import git
from .public import RepoId, parse_public

MANIFEST_PATH = os.path.join(".sidecar", "manifest.toml")
SUPPORTED_VERSION = 1
# How hooks show the branch's handoff note: Manifest.handoff_note.
NOTE_WITH_FRESHNESS, NOTE_PATH_ONLY = "with freshness", "path only"
MODULES = ("handoff", "translations", "guard")
# Well-formed tags under RFC 5646, section 2.1, matched case-insensitively.
_LANGTAG = (
    r"(?:[a-z]{2,3}(?:-[a-z]{3}){0,3}|[a-z]{4}|[a-z]{5,8})"  # language, with up to three extlang
    r"(?:-[a-z]{4})?"  # script
    r"(?:-(?:[a-z]{2}|[0-9]{3}))?"  # region
    r"(?:-(?:[a-z0-9]{5,8}|[0-9][a-z0-9]{3}))*"  # variants
    r"(?:-[0-9a-wyz](?:-[a-z0-9]{2,8})+)*"  # extensions
    r"(?:-x(?:-[a-z0-9]{1,8})+)?"  # private use
)
_PRIVATEUSE = r"x(?:-[a-z0-9]{1,8})+"
_IRREGULAR = (
    "en-gb-oed|i-ami|i-bnn|i-default|i-enochian|i-hak|i-klingon|i-lux|i-mingo|i-navajo|i-pwn|i-tao|i-tay|i-tsu"
    "|sgn-be-fr|sgn-be-nl|sgn-ch-de"
)
_BCP47 = re.compile(
    f"(?:{_LANGTAG}|{_PRIVATEUSE}|{_IRREGULAR})", re.IGNORECASE | re.ASCII
)


class ManifestError(Exception):
    pass


class ManifestUnreadable(ManifestError):
    """The file is missing or cannot be opened, as opposed to holding invalid content."""


@dataclass
class Manifest:
    path: str
    version: int
    public: RepoId
    handoff: dict | None = None
    # A newer manifest's tables are not checked, but a `[handoff]` table still
    # names the branch's note, whose name stays fixed across versions.
    has_handoff: bool = False
    translations: dict | None = None
    guard_forbid: list[str] = field(default_factory=list)
    # Module name -> reason. An invalid module is off in hooks and makes `link` fail.
    invalid: dict[str, str] = field(default_factory=dict)
    unknown_keys: list[str] = field(default_factory=list)

    @property
    def newer(self) -> bool:
        return self.version > SUPPORTED_VERSION

    def _version_problem(self) -> str | None:
        if self.newer:
            return f"version {self.version} is newer than this tool supports; upgrade oss-sidecar"
        return None

    def require_supported(self) -> None:
        """Require a manifest this command can act on."""
        if problem := self._version_problem():
            raise ManifestError(f"{self.path}: {problem}")

    @property
    def handoff_note(self) -> str | None:
        """A valid `[handoff]` shows the note with its freshness. A newer
        manifest's `[handoff]` shows only its path, which stays fixed across
        versions. Otherwise there is no note."""
        if self.handoff is not None:
            return NOTE_WITH_FRESHNESS
        if self.newer and self.has_handoff:
            return NOTE_PATH_ONLY
        return None

    def problems(self) -> list[str]:
        """Everything that makes `link` refuse."""
        found = [f"[{name}] {reason}" for name, reason in self.invalid.items()]
        if problem := self._version_problem():
            found.insert(0, f"manifest {problem}")
        return found


def _one_line(value: object) -> bool:
    return isinstance(value, str) and value.splitlines() == [value]


def _positive_integer(value: object) -> TypeGuard[int]:
    return isinstance(value, int) and not isinstance(value, bool) and value > 0


def _has_control(value: str) -> bool:
    return any(unicodedata.category(c) == "Cc" for c in value)


def heading_title(text: str) -> str:
    """The title a `## ` heading with this text gives: without surrounding
    spaces and tabs, and without a closing run of `#`."""
    title = text.strip(" \t")
    before = title.rstrip("#")
    if not before.strip(" \t"):
        return ""
    return before.rstrip(" \t") if before.endswith((" ", "\t")) else title


def _check_handoff(table: object) -> tuple[dict | None, str | None]:
    if not isinstance(table, dict):
        return None, "must be a table"
    sections = table.get("sections")
    if not (
        isinstance(sections, list)
        and len(sections) == 3
        and all(_one_line(s) and s.strip() for s in sections)
    ):
        return None, "sections must be three non-empty, one-line strings"
    if len(set(sections)) != 3:
        return None, "sections must be distinct"
    if any(heading_title(s) != s for s in sections):
        return (
            None,
            "sections must read the same as `## ` headings: no surrounding space or tab, and no closing #s",
        )
    limit = table.get("max_section_lines")
    if limit is not None and not _positive_integer(limit):
        return None, "max_section_lines must be a positive integer"
    return {"sections": list(sections), "max_section_lines": limit}, None


def valid_suffix(value: object) -> bool:
    """A translation suffix: non-empty, with no path separator or control character."""
    return (
        isinstance(value, str)
        and bool(value)
        and not any(c in value for c in "/\\")
        and not _has_control(value)
    )


def _check_translations(table: object) -> tuple[dict | None, str | None]:
    if not isinstance(table, dict):
        return None, "must be a table"
    lang, suffix = table.get("lang"), table.get("suffix")
    if not (isinstance(lang, str) and _BCP47.fullmatch(lang)):
        return None, "lang must be a BCP 47 language tag"
    if not valid_suffix(suffix):
        return (
            None,
            "suffix must be non-empty, with no path separator or control character",
        )
    return {"lang": lang, "suffix": suffix}, None


def _check_guard(table: object) -> tuple[list[str] | None, str | None]:
    if not isinstance(table, dict):
        return None, "must be a table"
    forbid = table.get("forbid", [])
    if not (isinstance(forbid, list) and all(_one_line(w) for w in forbid)):
        return None, "forbid must be a list of non-empty, one-line strings"
    return list(forbid), None


_KNOWN = {
    "": {"version", "public", *MODULES},
    "handoff": {"sections", "max_section_lines"},
    "translations": {"lang", "suffix"},
    "guard": {"forbid"},
}


def parse(text: str, path: str = MANIFEST_PATH) -> Manifest:
    try:
        data = tomllib.loads(text)
    except ValueError as e:  # TOMLDecodeError, or an integer too long to convert
        raise ManifestError(f"{path}: {e}") from None
    return validate(data, path)


def validate(data: dict, path: str) -> Manifest:
    """Read and validate already decoded TOML data."""
    version = data.get("version")
    if not _positive_integer(version):
        raise ManifestError(f"{path}: version must be a positive integer")
    public = parse_public(data.get("public"))
    if public is None:
        raise ManifestError(f"{path}: public must look like host/owner/name")

    m = Manifest(
        path=path,
        version=version,
        public=public,
        has_handoff=isinstance(data.get("handoff"), dict),
    )
    for table, known in _KNOWN.items():
        section = data if table == "" else data.get(table)
        if isinstance(section, dict):
            prefix = f"{table}." if table else ""
            m.unknown_keys += [prefix + k for k in section if k not in known]
    # `[guard] forbid` stays fixed across versions, so it is read even from a newer manifest.
    modules: list[tuple[str, str, Callable[[object], tuple[object, str | None]]]] = [
        ("guard", "guard_forbid", _check_guard)
    ]
    if not m.newer:
        modules += [
            ("handoff", "handoff", _check_handoff),
            ("translations", "translations", _check_translations),
        ]
    for name, field_name, check in modules:
        if name not in data:
            continue
        value, reason = check(data[name])
        if reason:
            m.invalid[name] = reason
        else:
            setattr(m, field_name, value)
    return m


def load(store: str) -> Manifest:
    path = os.path.join(store, MANIFEST_PATH)
    try:
        with open(path, encoding="utf-8") as f:
            text = f.read()
    except FileNotFoundError:
        raise ManifestUnreadable(f"{path}: no manifest") from None
    except OSError as e:
        raise ManifestUnreadable(f"{path}: {e}") from None
    except UnicodeDecodeError as e:
        raise ManifestError(f"{path}: {e}") from None
    return parse(text, path)


def has_manifest(root: str) -> bool:
    return os.path.isfile(os.path.join(root, MANIFEST_PATH))


def find_store(start: str) -> str | None:
    """The sidecar root above start: the working tree root that holds a manifest."""
    top = git.toplevel(start)
    if top and has_manifest(top):
        return top
    return None
