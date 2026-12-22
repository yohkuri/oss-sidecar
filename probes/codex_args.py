#!/usr/bin/env python3
"""Compare the installed Codex's `--help` with the argument tables of `oss-sidecar codex`.

    probes/codex_args.py [CODEX]

Reads the help of the top level and of each subcommand `oss-sidecar codex` reads
arguments of, and lists every subcommand, alias or option that the help shows
and the tables lack, and every option the tables read with another number of
values, aliases and options under any `... Options:` heading included.
It also checks which words after `-i` Codex takes for more images, which the help does not tell.
Exits 1 when there is any. The tables also hold hidden options and aliases
from the source, which no help shows, so nothing is listed the other way. Run it when Codex is updated, then update
src/codex/codex-args.json, its version included, from the help and the source.
The Python `sidecar codex` keeps the older tables in src/oss_sidecar/codex_launch.py.
"""

import json
import re
import subprocess
import sys
from pathlib import Path

TABLE = json.loads(
    (Path(__file__).parents[1] / "src/codex/codex-args.json").read_text()
)
# The subcommands that src/codex/args.rs follows.
FOLLOWED = {"exec", "e", "resume", "fork"}
EXEC_SUBCOMMANDS = {"review", "resume", "fork", "help"}
# Each level whose options apply. Only the top level and `exec` may be followed by a subcommand.
LEVELS = [
    (),
    ("exec",),
    ("resume",),
    ("fork",),
    ("exec", "resume"),
    ("exec", "fork"),
    ("exec", "review"),
]
ENTRY = re.compile(r"^ {2,6}\S")
OPTION = re.compile(r"^\s*(?:-(\w)(?:,\s*|(?=\s|$|[<\[=])))?(?:--([\w-]+))?(.*)$")
ALIASES = re.compile(r"\[(?:short )?alias(?:es)?: ([^\]]+)\]")
# How an option takes values, as clap shows it after the name.
NONE, ATTACHED, ONE, MANY, OTHER = (
    "no value",
    "a value given with =",
    "one value",
    "one or more values",
    "values",
)


def help_text(codex: str, level: tuple[str, ...]) -> str:
    return subprocess.run(
        [codex, *level, "--help"], capture_output=True, text=True, check=True
    ).stdout


def sections(text: str) -> dict[str, list[str]]:
    """The lines under each heading, such as `Commands:` or `Session Options:`, joined
    into entries: an entry's wrapped lines and description, indented deeper, go with it."""
    found: dict[str, list[str]] = {}
    current = None
    for line in text.splitlines():
        if line and not line[0].isspace():
            current = line[:-1] if line.endswith(":") else None
            if current:
                found.setdefault(current, [])
        elif current is not None and line.strip():
            if ENTRY.match(line) or not found[current]:
                found[current].append(line)
            else:
                found[current][-1] += "\n" + line.strip()
    return found


def aliases(entry: str) -> list[str]:
    return [
        a.strip()
        for found in ALIASES.findall(entry)
        for a in found.split(",")
        if a.strip()
    ]


def commands(entries: list[str]) -> set[str]:
    """Each command and alias."""
    names = set()
    for entry in entries:
        names.add(entry.split()[0])
        names.update(aliases(entry))
    return names


def value_kind(suffix: str) -> str:
    spec = suffix.split("  ", 1)[
        0
    ].strip()  # two spaces or a line break come before the description
    if not spec:
        return NONE
    if spec.startswith(("=", "[=")):
        return ATTACHED
    if re.fullmatch(r"<[^>]+>", spec):
        return ONE
    if re.fullmatch(r"<[^>]+>\.\.\.", spec):
        return MANY
    return OTHER


def options(entries: list[str]) -> dict[str, str]:
    """Each option, `-x` or `--name`, aliases included, and how it takes values."""
    found = {}
    for entry in entries:
        head = entry.lstrip()
        if not head.startswith("-"):
            continue
        m = OPTION.match(head.split("\n", 1)[0])
        if not m or not (m.group(1) or m.group(2)):
            continue
        kind = value_kind(m.group(3))
        names = [f"-{m.group(1)}"] * bool(m.group(1)) + [f"--{m.group(2)}"] * bool(
            m.group(2)
        )
        for alias in aliases(entry):
            names.append(
                alias
                if alias.startswith("-")
                else (f"-{alias}" if len(alias) == 1 else f"--{alias}")
            )
        for name in names:
            found[name] = kind
    return found


def long_name(option: str) -> str | None:
    """The long name of the option, or None for a letter the tables lack."""
    name = option.lstrip("-")
    return TABLE["short"].get(name) if len(option) == 2 else name


def expected(name: str | None) -> set[str] | None:
    """How the tables read the option of that name, or None when they lack it."""
    if name in TABLE["values"]:
        return {ONE, MANY} if name == "image" else {ONE}
    if name in TABLE["flags"]:
        return {NONE, ATTACHED}  # a value given with = is never the next argument
    return None


def main() -> int:
    codex = sys.argv[1] if len(sys.argv) > 1 else "codex"
    version = subprocess.run(
        [codex, "--version"], check=False, capture_output=True, text=True
    ).stdout.strip()
    print(f"{version}; the tables follow codex-cli {TABLE['version']}")
    problems = []
    for level in LEVELS:
        parts = sections(help_text(codex, level))
        where = " ".join(("codex", *level))
        listed = commands(parts.get("Commands", []))
        if level == ():
            known = FOLLOWED | set(TABLE["subcommands"])
        elif level == ("exec",):
            known = EXEC_SUBCOMMANDS
        else:
            known = set()
        for name in sorted(listed - known):
            problems.append(f"{where}: subcommand {name} is not in the tables")
        found = {}
        for heading, entries in parts.items():
            if heading.endswith("Options"):
                found.update(options(entries))
        for option, kind in sorted(found.items()):
            name = long_name(option)
            if name in TABLE["elsewhere"]:
                continue
            want = expected(name)
            if want is None:
                problems.append(f"{where}: {option} is not in the tables")
            elif kind not in want:
                problems.append(f"{where}: {option} takes {kind}, unlike the tables")
    # Whether `exec` after an image is the subcommand, or one more image.
    for image, inner in ((("-i", "x"), False), (("-ix",), True), (("-i=x",), True)):
        shown = help_text(codex, (*image, "exec"))
        if ("Usage: codex exec " in shown) != inner:
            words = " ".join(image)
            problems.append(f"codex {words} exec: read unlike src/codex/args.rs does")
    for problem in dict.fromkeys(problems):
        print(problem)
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
