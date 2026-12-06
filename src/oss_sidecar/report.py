"""One line per finding, starting with its state."""

from __future__ import annotations

import sys
import unicodedata
from dataclasses import dataclass, field
from typing import TextIO


@dataclass
class Report:
    dry_run: bool = False
    lines: list[tuple[str, str]] = field(default_factory=list)
    attention: bool = False
    incomplete: bool = False  # something could not be checked

    def add(self, state: str, message: str, *, attention: bool = False) -> None:
        if self.dry_run and state in ACTIONS:
            state = f"would-{ACTIONS[state]}"
        self.lines.append((state, message))
        self.attention = self.attention or attention

    def problem(self, state: str, message: str) -> None:
        self.add(state, message, attention=True)

    def unchecked(self, state: str, message: str) -> None:
        self.problem(state, message)
        self.incomplete = True

    def print(self, stream: TextIO | None = None) -> None:
        # looked up now, so a redirected stdout is followed
        stream = stream or sys.stdout
        width = max((len(s) for s, _ in self.lines), default=0)
        for state, message in self.lines:
            stream.write(f"{state.ljust(width)}  {one_line(message)}\n")

    def print_messages(self, stream: TextIO) -> None:
        for _, message in self.lines:
            print(one_line(message), file=stream)


# Control characters, line and paragraph separators, and the lone surrogates
# that stand for bytes of a path that is not UTF-8.
_ESCAPED = {"Cc", "Zl", "Zp", "Cs"}


def one_line(text: str) -> str:
    """text with what would break a line or the output's encoding escaped, so
    that a finding stays on one line even when a path or an error holds a
    newline, and prints even when a path is not UTF-8."""
    return "".join(
        c.encode("unicode_escape", "backslashreplace").decode("ascii")
        if unicodedata.category(c) in _ESCAPED
        else c
        for c in text
    )


# States that describe an action, and how --dry-run shows them.
ACTIONS = {
    "created": "create",
    "replaced": "replace",
    "removed": "remove",
    "moved": "move",
    "set": "set",
    "unset": "unset",
    "added": "add",
    "dropped": "drop",
    "restored": "restore",
    "copied": "copy",
}
