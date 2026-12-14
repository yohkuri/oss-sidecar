"""Generate portable cases from the Python reference, or check the saved files.

Each file maps stable case names to an operation, positional inputs and either
an expected value or an exception. Bytes are tagged hex, never lossy text.
"""

import argparse
import contextlib
import dataclasses
import errno
import functools
import io
import json
import math
import os
import posixpath
import shlex
import shutil
import stat
import struct
import subprocess
import sys
import tempfile
import unicodedata
from pathlib import Path
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
DIRECTORY = ROOT / "tests" / "vectors"
sys.path.insert(0, str(ROOT / "src"))

from oss_sidecar import (
    cli,
    codex_launch,
    git,
    hook,
    manifest,
    markdown,
    prelude,
    public,
    report,
    state_paths,
)
from oss_sidecar.modules import guard, handoff, translations


def encode(value):
    if isinstance(value, bytes):
        return {"hex": value.hex()}
    if dataclasses.is_dataclass(value) and not isinstance(value, type):
        return dataclasses.asdict(value)
    raise TypeError(type(value))


def matches(repo, url, aliases):
    parsed = public.parse_public(repo)
    assert parsed is not None
    return public.matches(parsed, url, resolve_ssh=aliases.get)


def launch(argv, store):
    parsed = codex_launch.parse(argv)
    return {"parsed": parsed, "argv": parsed.argv(argv, store)}


def status(raw, code):
    proc = subprocess.CompletedProcess([], code, stdout=raw)
    with patch.object(git, "run", return_value=proc):
        return git.status_v2("/", timeout=1)


def placement(docs, suffix, fold, limit):
    key = translations.folded_name if fold else lambda name: name
    with patch.object(translations, "_name_max", return_value=limit):
        return translations._placement_problems("/", docs, suffix, key)


def realpath(path, links):
    # Fixtures use paths relative to a temporary directory on both platforms.
    with tempfile.TemporaryDirectory() as tmp:
        base = Path(tmp).resolve()
        for name, target in links.items():
            (base / name).symlink_to(target)
        return posixpath.relpath(posixpath.realpath(base / path), base)


REPO = "github.com/example/foo"


def cases():
    files = {}

    def add(file, name, operation, function, *args, errors=()):
        rows = files.setdefault(file + ".json", {})
        if name in rows:
            raise ValueError(f"duplicate case {file}#{name}")
        row = rows[name] = {"operation": operation, "args": args}
        try:
            result = function(*args)
        except errors as exc:
            row["error"] = {"type": type(exc).__name__, "message": str(exc)}
        else:
            row["expected"] = result

    add_names_and_urls(add)
    add_documents(add)
    add_text_and_paths(add)
    add_json(add)
    add_text(add)
    add_launch(add)
    add_registration(add, files)
    add_git(add)
    add_translations(add)
    return files


def add_names_and_urls(add):
    for name, branch in {
        "main": "main",
        "slash": "feature/login",
        "upper": "Feature/Login",
        "unicode": "café",
        "limit": "a" * 100,
        "long": "a/" * 40 + "b",
    }.items():
        add("names", name, "note_name", handoff.note_name, "refs/heads/" + branch)

    repo = REPO
    for name, value in {
        "github": repo,
        "nested": "gitlab.com/a/b/c",
        "parent": "github.com/../foo",
        "empty_part": "github.com//foo",
        "port": "host:22/example/foo",
        "wrong_type": 3,
    }.items():
        add("public", "id_" + name, "parse_public", public.parse_public, value)
    for name, url in {
        "scp": "git@github.com:example/foo.git",
        "https": "https://GitHub.com/Example/Foo.git",
        "ssh": "ssh://git@github.com:22/example/foo.git",
        "port": "https://github.com:8443/example/foo",
        "double": "https://h.example/o/n.git.git",
        "slashes": "https://h.example/o/n//",
        "query": "https://github.com/example/foo?x=1",
        "file": "file:///srv/example/foo",
        "alias": "gh:example/foo.git",
        "alias_port": "alt:example/foo",
    }.items():
        add("public", "url_" + name, "parse_url", public.parse_url, url)
        add(
            "public",
            "match_" + name,
            "matches",
            matches,
            repo,
            url,
            {"gh": ["github.com", 22], "alt": ["github.com", 2222]},
        )
    for name, url in [
        ("full", "git@gitlab.com:a/b/c.git"),
        ("partial", "git@gitlab.com:a/b.git"),
    ]:
        add("public", "nested_" + name, "matches", matches, "gitlab.com/a/b/c", url, {})


def ordered_table(data):
    # JSON object order is not portable. Manifest diagnostics follow TOML order.
    return {
        "entries": [
            (k, ordered_table(v) if isinstance(v, dict) else v) for k, v in data.items()
        ]
    }


def validate_table(table, path):
    def decode(value):
        if isinstance(value, dict):
            return {key: decode(item) for key, item in value["entries"]}
        return value

    return manifest.validate(decode(table), path)


def add_documents(add):
    source = b"# Title\r\n~~~py\r\n# code\r\n~~~\r\n"
    for name, data in {
        "closed": source,
        "open": b"## A\n" + b"\x60" * 3 + b"\n# B\n",
        "invalid_byte": b"# \xff\n",
    }.items():
        add("documents", name, "outline", lambda raw: list(markdown.outline(raw)), data)
    for name, translated in {
        "same": source.replace(b"Title", b"A"),
        "level": b"## A\n",
        "code": source.replace(b"code", b"other"),
        "missing": b"# A\n",
    }.items():
        add(
            "documents",
            "structure_" + name,
            "structure_mismatch",
            markdown.structure_mismatch,
            source,
            translated,
        )

    for name, extra in {
        "base": {},
        "future": {"version": 2},
        "boolean": {"version": True},
        "bad_public": {"public": "owner/name"},
        "modules": {
            "handoff": {"sections": ["Next", "Rejected", "Done"]},
            "translations": {"lang": "ja", "suffix": "-ja"},
            "guard": {"forbid": ["private"]},
        },
        "unknown_order": {"z-extra": 1, "a-extra": 2, "guard": {"z": 1, "a": 2}},
        "invalid": {
            "handoff": {"sections": ["A", "B", "A"]},
            "translations": {"lang": "ja", "suffix": "/"},
            "guard": {"forbid": [1]},
            "extra": 1,
        },
    }.items():
        add(
            "manifest",
            name,
            "validate",
            validate_table,
            ordered_table({"public": REPO, "version": 1, **extra}),
            manifest.MANIFEST_PATH,
            errors=(manifest.ManifestError,),
        )


SHELL_TEXT = {
    "empty": "",
    "safe": "docs/a.md",
    "quote": "it's here",
    "control": "a\nb\t\u2028",
    "unicode": "文.md",
}


def add_text_and_paths(add):
    for name, text in SHELL_TEXT.items():
        add("text", "quote_" + name, "shlex.quote", shlex.quote, text)
        add("text", "split_" + name, "shlex.split", shlex.split, shlex.quote(text))
        add("text", "read_" + name, "readable", hook.readable, text)
    add("text", "unclosed", "shlex.split", shlex.split, "'open", errors=(ValueError,))
    add_shell(add)
    add("paths", "absolute", "abspath", posixpath.abspath, "/a/../b")
    # Preserve undecodable path bytes without putting lone surrogates in JSON.
    add(
        "text",
        "raw",
        "readable_bytes",
        lambda raw: hook.readable(raw.decode("utf8", "surrogateescape")),
        b"a\xff",
    )
    for name, path in {
        "empty": "",
        "double": "//host/a/../b",
        "parents": "a/../../c/",
        "root": "///",
    }.items():
        for op in ("normpath", "dirname", "basename", "split", "isabs"):
            add("paths", op + "_" + name, op, getattr(posixpath, op), path)
    add("paths", "relative", "relpath", posixpath.relpath, "/a/b", "/a/c")
    add("paths", "absolute_component", "join", posixpath.join, "/a", "b", "/c")
    add(
        "paths",
        "missing",
        "realpath",
        realpath,
        "link/../file",
        {"link": "missing/sub"},
    )
    add("paths", "loop", "realpath", realpath, "a/file", {"a": "b", "b": "a"})
    add_paths(add)
    add_fsx(add)


def add_shell(add):
    for name, text in {
        "space": "a b",
        "dollar": "$HOME",
        "safe_all": "%+,-./:=@_09AZaz",
        "tilde": "~",
        "quotes": "'\"'",
        "backslash": "a\\b",
        "accent": "caf\N{LATIN SMALL LETTER E WITH ACUTE}",
    }.items():
        add("text", "quote_" + name, "shlex.quote", shlex.quote, text)
    for name, text in {
        "blank": " \t\r\n",
        "words": " a\tb\r\nc  ",
        "empty_quotes": "'' \"\"",
        "joined": "a'b c'\"d\"",
        "escapes": "a\\ b \\'",
        "double_escapes": '"a\\"b\\\\c\\d\\$"',
        "single_backslash": "'a\\b'",
        "hash": "a#b # c",
        "other_space": "a\N{NO-BREAK SPACE}b\x0bc",
        "escaped_newline": "\\\n",
        "unclosed_double": 'a "b',
        "trailing_backslash": "a\\",
        "backslash_in_double": '"a\\',
    }.items():
        add(
            "text",
            "split_raw_" + name,
            "shlex.split",
            shlex.split,
            text,
            errors=(ValueError,),
        )


def expanduser(path, home):
    with patch.dict(os.environ, HOME=home):
        return posixpath.expanduser(path)


def which(command, path, files):
    # Fixtures are relative to a temporary working directory, so that what
    # relative entries find is portable.
    with tempfile.TemporaryDirectory() as tmp:
        base = Path(tmp)
        for name, kind in files.items():
            target = base / name
            target.parent.mkdir(parents=True, exist_ok=True)
            if kind == "dir":
                target.mkdir()
            elif isinstance(kind, dict):
                target.symlink_to(kind["link"])
            else:
                target.write_bytes(b"")
                target.chmod(0o755 if kind == "exec" else 0o644)
        cwd = os.getcwd()
        os.chdir(base)
        try:
            return shutil.which(command, path=path)
        finally:
            os.chdir(cwd)


WHICH_FILES = {
    "tool": "exec",
    "exec/tool": "exec",
    "plain/tool": "file",
    "subdir/tool": "dir",
    "links/tool": {"link": "missing"},
    "links/linked": {"link": "../exec/tool"},
}


def add_paths(add):
    for name, path in {
        "slash": "/",
        "dots": "./a/./b/.",
        "trailing": "/a/b/",
        "inner": "a//b",
        "parent_root": "/../a",
        "two_parents": "//a/../..",
        "plain": "a",
        "dotdot": "..",
        "tilde": "~/x",
        "extension": "a/b.c",
    }.items():
        for op in ("normpath", "dirname", "basename", "split", "isabs"):
            add("paths", op + "_" + name, op, getattr(posixpath, op), path)
    for name, parts in {
        "two": ("a", "b"),
        "slash_end": ("a/", "b"),
        "empty_last": ("a", ""),
        "empty_first": ("", "b"),
        "absolute_middle": ("a", "/b", "c"),
        "double_slash": ("a//", "b"),
    }.items():
        add("paths", "join_" + name, "join", posixpath.join, *parts)
    for name, path in {
        "dot": "/a/./b/..",
        "two_slashes": "//a/b",
        "three_slashes": "///a",
    }.items():
        add("paths", "abspath_" + name, "abspath", posixpath.abspath, path)
    for name, (path, start) in {
        "same": ("/a", "/a"),
        "from_deeper": ("/", "/a/b"),
        "two_slashes": ("//a", "/a"),
        "prefix": ("/ab", "/a"),
        "from_root": ("/a/b/c", "/"),
        "empty": ("", "/a"),
    }.items():
        add(
            "paths",
            "relpath_" + name,
            "relpath",
            posixpath.relpath,
            path,
            start,
            errors=(ValueError,),
        )
    for name, (path, links) in {
        "relative_up": ("up/x", {"up": "a/..", "a": "sub/deeper"}),
        "self": ("self", {"self": "self"}),
        "chain": ("a/x", {"a": "b", "b": "c"}),
        "sibling_of_target": ("a/../a/x", {"a": "d/e"}),
        # The second `a` is the link already resolved.
        "revisit": ("a/../../a/x", {"a": "d/e"}),
        "dot_target": ("a/x", {"a": "."}),
        "nested_loop": ("a/x", {"a": "b/y", "b": "a"}),
    }.items():
        add("paths", "realpath_" + name, "realpath", realpath, path, links)
    for name, (path, home) in {
        "alone": ("~", "/home/example"),
        "slash": ("~/", "/home/example"),
        "home_slash": ("~/a", "/home/x/"),
        "home_empty": ("~", ""),
        "home_root": ("~/a", "/"),
        "not_leading": ("a/~", "/home/example"),
        "nobody": ("~no-such-user-for-vectors/a", "/home/example"),
    }.items():
        add("paths", "expanduser_" + name, "expanduser", expanduser, path, home)
    for name, (command, path) in {
        "found": ("tool", "exec"),
        "skips_plain": ("tool", "plain:exec"),
        "skips_dir_and_links": ("tool", "subdir:links:exec"),
        "through_link": ("linked", "links"),
        "empty_path": ("tool", ""),
        "empty_entry": ("tool", ":"),
        "dot_entry": ("tool", ".:exec"),
        "double_slash": ("tool", "exec//"),
        "not_executable": ("tool", "plain"),
        "with_dir": ("exec/tool", ""),
        "with_dot": ("./tool", ""),
        "with_double_slash": ("exec//tool", ""),
        "with_dir_not_executable": ("plain/tool", "exec"),
        "with_dir_a_dir": ("subdir/tool", ""),
        "missing": ("missing", "exec:plain"),
        "empty_command": ("", "exec"),
    }.items():
        add("paths", "which_" + name, "which", which, command, path, WHICH_FILES)


# The entries of the fsx fixture, made in a new directory for each case.
FSX_ENTRIES = {
    "file": "file",
    "dir": "dir",
    "dir/inner": "file",
    "hard": {"hard": "file"},
    "link-file": {"link": "file"},
    "link-dir": {"link": "dir"},
    "dangling": {"link": "missing"},
    "loop": {"link": "loop"},
    "fifo": "fifo",
}
FSX_NAMES = [*(name for name in FSX_ENTRIES if "/" not in name), "missing"]
KINDS = {
    stat.S_IFREG: "regular",
    stat.S_IFDIR: "directory",
    stat.S_IFLNK: "symlink",
    stat.S_IFIFO: "fifo",
}


@contextlib.contextmanager
def fsx_fixture():
    with tempfile.TemporaryDirectory() as tmp:
        base = os.path.realpath(tmp)
        for name, entry in FSX_ENTRIES.items():
            path = os.path.join(base, name)
            if entry == "file":
                Path(path).write_bytes(b"x")
            elif entry == "dir":
                os.mkdir(path)
            elif entry == "fifo":
                os.mkfifo(path, 0o600)
            elif isinstance(entry, dict) and "hard" in entry:
                os.link(os.path.join(base, entry["hard"]), path)
            elif isinstance(entry, dict):
                os.symlink(entry["link"], path)
            else:
                raise ValueError(entry)
        yield base


def fsx_entries(base):
    """Every entry below base by its relative path, and its type."""
    found = {}

    def fail(error):
        raise error

    for top, dirs, files in os.walk(base, onerror=fail):
        for name in dirs + files:
            path = os.path.join(top, name)
            found[os.path.relpath(path, base)] = KINDS[
                stat.S_IFMT(os.lstat(path).st_mode)
            ]
    return dict(sorted(found.items()))


def fsx_outcome(call):
    """What a system call gave: {"ok": value} or {"error": errno name}."""
    try:
        return {"ok": call()}
    except OSError as e:
        assert e.errno is not None
        return {"error": errno.errorcode[e.errno]}


def fsx_kind_of(fd):
    try:
        return KINDS[stat.S_IFMT(os.fstat(fd).st_mode)]
    finally:
        os.close(fd)


def fsx_case(operation, *args):
    with fsx_fixture() as base:
        at = functools.partial(os.path.join, base)
        dir_fd = os.open(base, state_paths.DIR_FLAGS)
        try:
            if operation == "path_kind":
                return fsx_outcome(
                    lambda: (
                        (mode := state_paths.path_mode(at(args[0])))
                        and KINDS[stat.S_IFMT(mode)]
                        or None
                    )
                )
            if operation == "dir_open":
                return fsx_outcome(lambda: os.close(state_paths.open_dir(at(args[0]))))
            if operation == "open_dir":
                parts, mode = args
                outcome = fsx_outcome(
                    lambda: os.close(state_paths.open_dir(base, *parts, mode=mode))
                )
            elif operation == "read_nofollow":
                flags = os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK
                return fsx_outcome(
                    lambda: fsx_kind_of(os.open(args[0], flags, dir_fd=dir_fd))
                )
            elif operation == "open_lockable":
                flags = os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW | os.O_NONBLOCK
                outcome = fsx_outcome(
                    lambda: fsx_kind_of(os.open(args[0], flags, 0o600, dir_fd=dir_fd))
                )
            elif operation == "create_excl":
                flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW
                outcome = fsx_outcome(
                    lambda: fsx_kind_of(os.open(args[0], flags, 0o600, dir_fd=dir_fd))
                )
            elif operation == "stat_nofollow":
                return fsx_outcome(
                    lambda: KINDS[
                        stat.S_IFMT(
                            os.stat(
                                args[0], dir_fd=dir_fd, follow_symlinks=False
                            ).st_mode
                        )
                    ]
                )
            elif operation == "same_file":
                return fsx_outcome(
                    lambda: os.path.samestat(
                        *(
                            os.stat(n, dir_fd=dir_fd, follow_symlinks=False)
                            for n in args
                        )
                    )
                )
            elif operation == "rename":
                outcome = fsx_outcome(
                    lambda: os.replace(*args, src_dir_fd=dir_fd, dst_dir_fd=dir_fd)
                )
            elif operation == "unlink":
                outcome = fsx_outcome(lambda: os.unlink(args[0], dir_fd=dir_fd))
            else:
                raise ValueError(operation)
        finally:
            os.close(dir_fd)
        return {**outcome, "after": fsx_entries(base)}


def add_fsx(add):
    def case(name, operation, *args):
        add("fsx", name, operation, functools.partial(fsx_case, operation), *args)

    add("fsx", "fixture", "fixture", lambda: FSX_ENTRIES)
    paths = [
        *FSX_NAMES,
        "file/",
        "link-dir/",
        "loop/",
        "file/x",
        "link-dir/inner",
        "missing/x",
        "loop/x",
    ]
    for path in paths:
        for operation in ("path_kind", "dir_open"):
            case(f"{operation}_{path}", operation, path)
    for parts in [
        ["dir"],
        ["missing"],
        ["missing", "deeper"],
        ["dir", "new"],
        ["dir", "inner"],
        ["link-dir"],
        ["link-dir", "new"],
        ["file"],
        ["fifo"],
        ["loop"],
        ["dangling"],
    ]:
        for mode in (None, 0o700):
            name = "/".join(parts) + ("_create" if mode else "")
            case("open_dir_" + name, "open_dir", parts, mode)
    for name in FSX_NAMES:
        for operation in (
            "read_nofollow",
            "create_excl",
            "stat_nofollow",
            "open_lockable",
        ):
            # Opening a FIFO for reading and writing is not portable.
            if operation == "open_lockable" and name == "fifo":
                continue
            case(f"{operation}_{name}", operation, name)
    for a, b in [
        ("file", "file"),
        ("file", "hard"),
        ("file", "link-file"),
        ("dir", "link-dir"),
        ("file", "missing"),
    ]:
        case(f"same_file_{a}_{b}", "same_file", a, b)
    for a, b in [
        ("file", "new"),
        ("file", "hard"),
        ("file", "link-file"),
        ("link-dir", "moved"),
        ("dangling", "moved"),
        ("file", "dir"),
        ("missing", "new"),
    ]:
        case(f"rename_{a}_{b}", "rename", a, b)
    for name in ["file", "hard", "link-dir", "dangling", "fifo", "missing"]:
        case(f"unlink_{name}", "unlink", name)


def json_value(loads):
    # The value as json.dumps writes it: types, key order and float digits.
    return lambda raw: json.dumps(loads(raw))


# The json.dumps options of each kind of output the tool writes.
DUMPS = {
    "hook": {},
    "setup": {"indent": 2},
    "toml": {"ensure_ascii": False},
    "settings": {"indent": 2, "ensure_ascii": False},
    "record": {"indent": 2, "sort_keys": True},
    "session": {"sort_keys": True},
}


def add_json(add):
    readers = {
        "bytes": json_value(json.loads),
        "text": json_value(lambda raw: json.loads(raw.decode("utf-8"))),
    }
    for name, raw in {
        "object": b'{"b": 1, "a": [true, false, null], "c": {"d": "e"}}',
        "repeated_key": b'{"a": 1, "b": 2, "a": 3}',
        "bom": b'\xef\xbb\xbf{"a": 1}',
        "scalar": b" 1 ",
        "numbers": b"[0, -1, 1.0, 1E5, 2.5e-3, 18446744073709551615, "
        b"-9223372036854775808, 1765432109.8123457, -0.0]",
        "escapes": rb'["\u00e9\ud83d\ude00\/\b\f\n\r\t\"\\"]',
        "raw_utf8": '["\N{LATIN SMALL LETTER E WITH ACUTE}\N{GRINNING FACE}"]'.encode(),
        "empty": b"",
        "whitespace": b" \n",
        "trailing_comma": b"[1,]",
        "line_break_in_string": b'["a\nb"]',
        "invalid_utf8": b'["\xff"]',
        "truncated": b'{"a": ',
        "trailing_text": b"{} x",
        "single_quotes": b"{'a': 1}",
    }.items():
        for kind, read in readers.items():
            add(
                "json",
                f"{kind}_{name}",
                f"loads_{kind}",
                read,
                raw,
                errors=(ValueError,),
            )
    text = "".join(map(chr, [0x22, 0x5C, 0, 0x1F, 0x7F, 0xE9, 0x1F600, 0x2028, 0xFEFF]))
    for name, value in {
        "nested": b'{"z": [1, 2.5, {}, []], "a": {"y": null, "b": true}, "m": ""}',
        "strings": json.dumps({"s": text, text: 1}).encode(),
        # Printable ASCII on both sides of each escaped character.
        "mixed": json.dumps("a" + chr(0xE9) + "B" + chr(0x1F600) + "z").encode(),
        "empty_object": b"{}",
        "empty_array": b"[]",
        "string": b'"x"',
        "numbers": b"[1765432109.8123457, 1e16, 1e-05, 0.0001, 123456789012345678, "
        b"-0.0, 5e-324, 1.7976931348623157e308]",
    }.items():
        for kind, options in DUMPS.items():
            add(
                "json",
                f"dumps_{kind}_{name}",
                "dumps",
                lambda raw, options: json.dumps(json.loads(raw), **options),
                value,
                options,
            )
    for x in [
        0.1,
        0.1 + 0.2,
        1e-7,
        1e22,
        2.0**53,
        1765432109.8123457,
        1760564859.3188741,
        -991700824265885.25,
        123456.789,
        1e-4,
        math.nextafter(1e16, 0.0),
        1e16,
        2.0**-24,
    ]:
        add(
            "json",
            "float_" + repr(x),
            "float_repr",
            lambda raw: repr(struct.unpack(">d", raw)[0]),
            struct.pack(">d", x),
        )


def add_text(add):
    samples = {
        "breaks": "a\nb\r\nc\rd\x0be\x0cf\x1cg\x1dh\x1ei\x85j"
        "\N{LINE SEPARATOR}k\N{PARAGRAPH SEPARATOR}l\x1fm",
        "trailing": "a\n\nb\n",
        "carriage": "\r\r\n\n\r",
        "spaces": "\x1c \N{IDEOGRAPHIC SPACE}a b\x85\t\N{ZERO WIDTH SPACE}",
        "controls": "\x00\x1b\x7f\x85\x9f\\ \N{NO-BREAK SPACE}",
        # Unicode 16.0.0, which Python 3.14 has: later tables fold the first
        # and reorder the second.
        "unicode_16": chr(0xA7CE) + " " + chr(0x1AD9) + chr(0x302F),
        "case": "Stra\N{LATIN SMALL LETTER SHARP S}e "
        "\N{GREEK CAPITAL LETTER SIGMA}\N{LATIN SMALL LIGATURE FI} "
        "CAFE\N{COMBINING ACUTE ACCENT} \N{HANGUL CHOSEONG KIYEOK}\N{HANGUL JUNGSEONG A}",
    }
    operations = {
        "splitlines": str.splitlines,
        "strip": str.strip,
        "casefold": str.casefold,
        "nfc": lambda t: unicodedata.normalize("NFC", t),
    }
    for name, text in {"empty": "", **samples}.items():
        for op, fn in operations.items():
            add("text", f"{op}_{name}", op, fn, text)
    for prefix, inputs in (("line", SHELL_TEXT), ("one_line", samples)):
        for name, text in inputs.items():
            add("text", f"{prefix}_{name}", "one_line", report.one_line, text)
    add(
        "text",
        "isspace",
        "isspace",
        lambda: [c for c in range(0x110000) if chr(c).isspace()],
    )
    for name, raw in {
        "ascii": b"\x0b \t{}\r\n\x0c",
        "other": b"\x1c{}\xa0",
        "blank": b" \n ",
    }.items():
        add("text", "bytes_strip_" + name, "bytes.strip", bytes.strip, raw)


def add_launch(add):
    for name, argv in {
        "empty": [],
        "prompt": ["-m", "o3", "fix it"],
        "exec": ["-c", "x=1", "exec", "--json", "go"],
        "short": ["e", "go"],
        "resume": ["exec", "resume", "--last"],
        "profile": ["-p", "work", "exec", "go"],
        "cwd": ["-C", "elsewhere"],
        "separator": ["exec", "--", "resume"],
        "unknown": ["--no-such-option"],
        "image_many": ["exec", "-i", "a.png", "-", "review"],
        "image_attached": ["-ia.png", "b.png", "login"],
        "image_long_equals": ["--image=a.png", "login"],
        "image_short_equals": ["-i=a.png", "login"],
        "image_review": ["-i=a.png", "review", "--help"],
    }.items():
        add(
            "launch",
            name,
            "codex_launch.parse",
            launch,
            argv,
            "/s",
            errors=(codex_launch.Refused,),
        )


def old_git_setup(exe):
    out, err = io.StringIO(), io.StringIO()
    with (
        patch.object(git, "version", return_value=(2, 50, 1)),
        contextlib.redirect_stdout(out),
        contextlib.redirect_stderr(err),
    ):
        cli.print_setup_git(exe)
    return {"stdout": out.getvalue(), "stderr": err.getvalue()}


def add_registration(add, files):
    home = "/home/example"
    exe = home + "/.local/bin/sidecar"
    with (
        patch.dict(os.environ, HOME=home),
        patch.object(prelude, "executable_file", return_value=True),
    ):
        add(
            "paths",
            "tilde",
            "expanduser",
            lambda p, _home: posixpath.expanduser(p),
            "~/docs",
            home,
        )
        for agent, adapter in hook.AGENTS.items():
            for event in adapter.EVENTS:
                add(
                    "registration",
                    agent + "_" + event,
                    "prelude.agent",
                    prelude.agent,
                    agent,
                    event,
                    exe,
                )
            add(
                "registration",
                agent,
                "setup",
                lambda a, p: json.dumps(cli.setup(a, p), indent=2) + "\n",
                agent,
                exe,
            )
        for event in guard.EVENTS:
            add("registration", event, "git_guard", prelude.git_guard, event, exe)
        for scripts in (True, False):
            add(
                "registration",
                "scripts" if scripts else "config",
                "setup_git",
                lambda path, old: cli.setup_git(path, scripts=old) + "\n",
                exe,
                scripts,
            )
        add("registration", "chain", "chained_pre_push", prelude.chained_pre_push, exe)
        for name, path in {
            "space": home + "/my bin/it's",
            "unicode": home + "/\u6587\u5b57/sidecar",
            "newline": home + "/side\ncar",
            "outside": "/opt/bin/sidecar",
            "double_slash": "//opt/bin/sidecar",
            "home_prefix": home + "x/sidecar",
        }.items():
            add(
                "registration",
                "claude@" + name,
                "setup",
                lambda a, p: json.dumps(cli.setup(a, p), indent=2) + "\n",
                "claude",
                path,
            )
            add(
                "registration",
                "config@" + name,
                "setup_git",
                lambda path, old: cli.setup_git(path, scripts=old) + "\n",
                path,
                False,
            )
        add("registration", "old_git", "print_setup_git", old_git_setup, exe)
    files["registration.json"] = {
        name: {"home": home, **row} for name, row in files["registration.json"].items()
    }


def add_git(add):
    oid = "a" * 40
    zero = "0" * 40
    raw = f":000000 100644 {zero} {oid} A\0a b\0:100644 000000 {oid} {zero} D\0gone\0"
    add("git", "raw", "staged_entries", guard.staged_entries, raw)
    add(
        "git",
        "symlink",
        "staged_entries",
        guard.staged_entries,
        f":000000 120000 {zero} {oid} A\0link\0",
    )
    patch_text = "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1,2 +1,3 @@\n-old\n-gone\n+++ looks like a header\n+second\n+third\n\\ No newline at end of file\ndiff --git a/dir/b.txt b/dir/b.txt\nnew file mode 100644\n--- /dev/null\n+++ b/dir/b.txt\n@@ -0,0 +7 @@\n+only\n"
    add(
        "git",
        "hunks",
        "added_lines",
        lambda text: list(guard.added_lines(text)),
        patch_text,
    )
    scissors = "------------------------ >8 ------------------------"
    message = f"subject\n\n# On branch x\nbody\n# {scissors}\n+diff\n"
    for name, text, comment in [
        ("cut", message, "#"),
        ("auto", message.replace("# -", "; -"), "auto"),
        ("not_cut", f"a\n# {scissors} x\nb\n", "#"),
    ]:
        add("git", name, "message_lines", guard.message_lines, text, comment)
    for name, line in {
        "empty": "",
        "multiline": f"HEAD^{{/a\n\nb}} {oid} refs/heads/x {zero}\nmain {oid} refs/heads/main {oid}\n",
        "broken": f"main {oid} refs/heads/main {oid}\ngarbage\n",
        "delete": f"(delete) {zero} refs/heads/x {oid}\n",
    }.items():
        add(
            "git",
            "update_" + name,
            "Update.read",
            guard.Update.read,
            line.encode(),
            errors=(guard.Stop,),
        )
    porcelain = f"# branch.oid {oid}\0# branch.head (detached)\x001 .M N... 100644 100644 100644 {oid} {oid} file a\x002 R. N... 100644 100644 100644 {oid} {oid} R100 new\0old\0? other\0u UU conflict\0"
    add("git", "detached", "status_v2", status, porcelain.encode(), 0)
    add("git", "unborn", "status_v2", status, b"# branch.oid (initial)\0? a\0", 0)
    add("git", "failed", "status_v2", status, b"", 1)


def add_translations(add):
    add(
        "translations",
        "name",
        "translation_name",
        translations.translation_name,
        "docs/a.md",
        "-ja",
    )
    for name, docs, fold in [
        ("case", ["A.md", "a.md", "b.md"], True),
        ("exact", ["A.md", "a.md"], False),
        ("directory", ["x.md", "x-ja.md/y.md", ".record.json/z.md"], False),
        ("unicode", ["café.md", "cafe\u0301.md"], True),
        ("long", ["a" * 250 + ".md", "a" * 249 + ".md"], False),
    ]:
        add("translations", name, "placement", placement, docs, "-ja", fold, 255)


def render():
    return {
        file: (
            json.dumps(
                rows, default=encode, ensure_ascii=False, indent=2, sort_keys=True
            )
            + "\n"
        ).encode()
        for file, rows in cases().items()
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--check", action="store_true", help="report differences without writing"
    )
    args = parser.parse_args()
    if sys.version_info[:2] != (3, 14):
        parser.error("use Python 3.14")
    expected = render()
    if not args.check:
        DIRECTORY.mkdir(exist_ok=True)
        for file, raw in expected.items():
            (DIRECTORY / file).write_bytes(raw)
    changed = [
        name
        for name, raw in expected.items()
        if not (DIRECTORY / name).is_file() or (DIRECTORY / name).read_bytes() != raw
    ]
    changed.extend(p.name for p in DIRECTORY.glob("*.json") if p.name not in expected)
    if changed:
        sys.exit("Unexpected or stale vectors: " + ", ".join(sorted(changed)))
    print(
        f"{sum(len(json.loads(raw)) for raw in expected.values())} cases in {len(expected)} files"
    )


if __name__ == "__main__":
    main()
