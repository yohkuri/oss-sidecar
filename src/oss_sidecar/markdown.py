"""What the tool reads of Markdown: fenced code and ATX headings, line by line.

It reads lines, not the nesting of lists, block quotes or HTML, and it
leaves out setext headings, whose `---` underline reads like a thematic
break.
"""

from __future__ import annotations

import re
from collections.abc import Iterator
from dataclasses import dataclass
from itertools import zip_longest

_FENCE = re.compile(r" {0,3}(`{3,}|~{3,})(.*)")
_HEADING = re.compile(r" {0,3}(#{1,6})(?:[ \t]+(.*))?")
_LINE = re.compile(rb"[^\r\n]*(?:\r\n?|\n)|[^\r\n]+$")


def blank(line: str) -> bool:
    return not line.strip(" \t")


def line_text(raw: str) -> str:
    return raw.removesuffix("\n").removesuffix("\r")


def fence_after(line: str, opened: str | None) -> str | None:
    """The enclosing fence marker after reading line, if any."""
    if (match := _FENCE.fullmatch(line)) is None:
        return opened
    marker, tail = match.groups()
    if opened is not None:
        if marker[0] == opened[0] and len(marker) >= len(opened) and blank(tail):
            return None
        return opened
    return None if marker[0] == "`" and "`" in tail else marker


def heading(line: str) -> tuple[int, str] | None:
    """The level and raw title of an ATX heading."""
    if match := _HEADING.fullmatch(line):
        return len(match[1]), match[2] or ""
    return None


@dataclass(frozen=True)
class Item:
    line: int  # where it starts, from 1
    level: int  # a heading's level, 0 for a fenced block
    text: bytes = b""  # a fenced block's lines, fences included, as stored

    def describe(self) -> str:
        return f"a level {self.level} heading" if self.level else "a fenced block"


def outline(data: bytes) -> Iterator[Item]:
    """The ATX headings and fenced blocks, in order. A fence left open runs to the end."""
    opened = None
    start = offset = 0
    for n, raw in enumerate(_LINE.finditer(data), 1):
        line = line_text(raw[0].decode("utf-8", "surrogateescape"))
        marker = fence_after(line, opened)
        if opened is not None:
            if marker is None:
                yield Item(start, 0, data[offset : raw.end()])
        elif marker is not None:
            start, offset = n, raw.start()
        elif h := heading(line):
            yield Item(n, h[0])
        opened = marker
    if opened is not None:
        yield Item(start, 0, data[offset:])


def structure_mismatch(source: bytes, translation: bytes) -> str | None:
    """Where the translation's headings and fenced blocks first differ from
    the source's: heading levels, and fenced blocks byte for byte."""
    for x, y in zip_longest(outline(source), outline(translation)):
        if y is None:
            return f"the translation lacks {x.describe()} for source line {x.line}"
        if x is None:
            return f"translation line {y.line} has {y.describe()} beyond the source's"
        if x.level != y.level or x.text != y.text:
            if x.level == y.level == 0:
                return f"the fenced block at source line {x.line} differs from the one at translation line {y.line}"
            return f"source line {x.line} has {x.describe()}, and translation line {y.line} {y.describe()}"
    return None
