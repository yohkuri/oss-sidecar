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


# The AST supplies the decoded text. Retain one source position per character
# so an escape or an adjacent string does not move a reported site.
ESCAPE = re.compile(
    r"""\\(?:\n|[\\'"abfnrtv]|[0-7]{1,3}|x..|u.{4}|U.{8}|N\{[^}]+\})|.""",
    re.DOTALL,
)


def positions(source):
    raw = []
    for token in tokenize.generate_tokens(io.StringIO(source).readline):
        text = token.string
        line, col = token.start
        if token.type == tokenize.FSTRING_START:
            raw.append("r" in text.lower())
            continue
        if token.type == tokenize.FSTRING_END:
            raw.pop()
            continue
        if token.type == tokenize.STRING:
            prefix = text[: text.index(text[-1])]
            is_raw = "r" in prefix.lower()
            quotes = 3 if text[len(prefix) :].startswith(("'''", '"""')) else 1
            col += len(prefix) + quotes
            text = text[len(prefix) + quotes : -quotes]
        elif token.type == tokenize.FSTRING_MIDDLE:
            is_raw = raw[-1]
        else:
            continue
        start = line, col
        offsets = []
        for part in text if is_raw else ESCAPE.findall(text):
            if part != "\\\n":
                offsets.append((line, col))
            if part.endswith("\n"):
                line += 1
                col = 0
            else:
                col += len(part)
        yield start, offsets


def roles(tree):
    result = {}
    for node in ast.walk(tree):
        if isinstance(node, ast.keyword) and node.arg == "prog":
            result[node.value] = "program"
        elif isinstance(node, ast.BoolOp) and isinstance(node.op, ast.Or):
            if isinstance(node.values[0], ast.Name) and node.values[0].id == "exe":
                result[node.values[-1]] = "default"
        elif isinstance(node, ast.arguments):
            args = [*node.posonlyargs, *node.args]
            for arg, value in zip(reversed(args), reversed(node.defaults)):
                if arg.arg == "exe":
                    result[value] = "default"
            for arg, value in zip(node.kwonlyargs, node.kw_defaults, strict=True):
                if arg.arg == "exe" and value is not None:
                    result[value] = "default"
    return result


def occurrences(source):
    tree = ast.parse(source)
    special = roles(tree)
    docs = set()
    fields = {}
    for node in ast.walk(tree):
        if isinstance(
            node, (ast.Module, ast.ClassDef, ast.FunctionDef, ast.AsyncFunctionDef)
        ):
            if ast.get_docstring(node, clean=False) is not None:
                first = node.body[0]
                if isinstance(first, ast.Expr):
                    docs.add(first.value)
        elif isinstance(node, ast.JoinedStr):
            for left, right in zip(node.values, node.values[1:]):
                if isinstance(right, ast.FormattedValue):
                    fields[left] = "{" + ast.unparse(right.value) + "}"

    # AST columns count UTF-8 bytes, tokenize columns count characters.
    lines = source.split("\n")

    def point(line, col):
        return line, len(lines[line - 1].encode()[:col].decode())

    parts = list(positions(source))
    rows = []
    for node in ast.walk(tree):
        if not isinstance(node, ast.Constant) or not isinstance(node.value, str):
            continue
        if "sidecar" not in node.value or node in docs:
            continue
        start = point(node.lineno, node.col_offset)
        end = point(node.end_lineno, node.end_col_offset)
        offsets = [pos for key, chunk in parts if start <= key < end for pos in chunk]
        for match in NAME.finditer(node.value):
            at = match.start()
            # A debug field like {value=} appends compiler-generated text
            # to the preceding constant without adding a literal token.
            if at >= len(offsets):
                raise ValueError(f"cannot locate command in string at {start}")
            line, col = offsets[at]
            before = node.value[:at]
            after = node.value[at:] + fields.get(node, "")
            role, old = classify(before, after)
            if node.value == "sidecar" and node in special:
                role = special[node]
            physical = lines[line - 1]
            if physical.startswith(old, col):
                before, after = physical[:col], physical[col:]
            rows.append((line, col, role, old, before, after[len(old) :]))
    return sorted(rows)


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
        for number, at, role, old, before, after in occurrences(
            path.read_text(encoding="utf-8")
        ):
            new = old if role in ("identifier", "path", "noun") else "oss-" + old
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
