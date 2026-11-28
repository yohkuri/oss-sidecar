"""One line per finding, starting with its state."""

from __future__ import annotations

import sys
from dataclasses import dataclass, field
from typing import TextIO


@dataclass
class Report:
    dry_run: bool = False
    lines: list[tuple[str, str]] = field(default_factory=list)
    attention: bool = False

    def add(self, state: str, message: str, *, attention: bool = False) -> None:
        if self.dry_run and state in ACTIONS:
            state = f"would-{ACTIONS[state]}"
        self.lines.append((state, message))
        self.attention = self.attention or attention

    def problem(self, state: str, message: str) -> None:
        self.add(state, message, attention=True)

    def print(self, stream: TextIO = sys.stdout) -> None:
        width = max((len(s) for s, _ in self.lines), default=0)
        for state, message in self.lines:
            stream.write(f"{state.ljust(width)}  {message}\n")

    def print_messages(self, stream: TextIO) -> None:
        for _, message in self.lines:
            print(message, file=stream)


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
}
