"""Inventory the Python command name before porting each output.

Run with --write to refresh commands.tsv and review its diff. Each row
identifies a source occurrence, including those that must stay unchanged.
The columns are source coordinates, role, Python spelling, Rust spelling
and a short excerpt. Only apply a change at its recorded site, never to
arbitrary output, file contents, or a caller's explicit --exe argument.
"""

import argparse
import ast
import csv
import io
import re
import sys
import tokenize
import tomllib
from collections import Counter
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
TABLE = Path(__file__).with_suffix(".tsv")
NAME = re.compile(r"\b(?:oss-)?sidecar\b")
COMMAND = re.compile(
    r"sidecar (?:adopt|codex|doctor|guard|handoff|hook|link|new|setup|tr|unlink|where)\b"
)


def occurrences(source):
    # Token positions retain the physical line of each part of a concatenated
    # literal. Exclude docstrings but keep module constants and f-string text.
    docs = {
        node.lineno
        for node in ast.walk(ast.parse(source))
        if isinstance(node, ast.Expr)
        and isinstance(node.value, ast.Constant)
        and isinstance(node.value.value, str)
    }
    lines = source.split("\n")
    for token in tokenize.generate_tokens(io.StringIO(source).readline):
        if token.type not in (tokenize.STRING, tokenize.FSTRING_MIDDLE):
            continue
        line, column = token.start
        if line in docs:
            continue
        for offset, part in enumerate(token.string.split("\n")):
            for match in NAME.finditer(part):
                at = match.start() + (0 if offset else column)
                yield line + offset, at, lines[line + offset - 1]


def classify(before, after):
    if after.startswith("oss-sidecar"):
        return "identifier", "oss-sidecar"
    if before.endswith("."):
        return "path", "sidecar"
    if match := COMMAND.match(after):
        return "command", match.group()
    for prefix in ("sidecar {command}", "sidecar {args.command}"):
        if after.startswith(prefix):
            return "prefix", prefix
    if before.endswith('prog="'):
        return "program", "sidecar"
    if before.endswith(('exe or "', 'exe: str = "')):
        return "default", "sidecar"
    if after.startswith("sidecar executable"):
        return "help", "sidecar"
    return "noun", "sidecar"


def inventory(root):
    scripts = tomllib.loads((root / "pyproject.toml").read_text(encoding="utf-8"))[
        "project"
    ]["scripts"]
    if scripts.get("sidecar") != "oss_sidecar.entry:main":
        raise ValueError("review the Python console entry point")
    yield ("pyproject.toml", "entry", "sidecar", "oss-sidecar", scripts["sidecar"])
    src = root / "src/oss_sidecar"
    for path in sorted(src.rglob("*.py")):
        for number, at, line in occurrences(path.read_text(encoding="utf-8")):
            role, old = classify(line[:at], line[at:])
            new = old if role in ("identifier", "path", "noun") else "oss-" + old
            if not line.startswith(old, at):
                raise ValueError(f"check token position in {path}:{number}")
            before = line[:at]
            after = line[at + len(old) :]
            left = " ".join(before.split()[-5:]) + (" " if before.endswith(" ") else "")
            right = (" " if after.startswith(" ") else "") + " ".join(after.split()[:5])
            excerpt = f"{left}[{old}]{right}".strip()
            yield (
                f"{path.relative_to(src)}:{number}:{at + 1}",
                role,
                old,
                new,
                excerpt,
            )


def render(rows):
    out = io.StringIO()
    writer = csv.writer(out, delimiter="\t", lineterminator="\n")
    writer.writerow(["source", "role", "python", "rust", "context"])
    writer.writerows(rows)
    return out.getvalue()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--write", action="store_true")
    args = parser.parse_args()
    rows = list(inventory(ROOT))
    data = render(rows).encode()
    if args.write:
        TABLE.write_bytes(data)
    elif not TABLE.exists() or TABLE.read_bytes() != data:
        sys.exit(
            "Review command names with python difftest/commands.py --write and git diff"
        )
    print(dict(Counter(row[1] for row in rows)))


if __name__ == "__main__":
    main()
