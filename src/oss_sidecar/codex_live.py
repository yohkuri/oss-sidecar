"""Ask Codex which user hooks it loads and trusts, for `doctor --global
--codex-live`.

Codex 0.172.0's `codex app-server` answers the JSON-RPC method `hooks/list`
over stdio, one JSON message per line, with each hook's trust as Codex
itself computes it (source: codex-rs/app-server-protocol, schema
v2/HooksListResponse.json). It answers only while its input stays open, so
the exchange goes one message at a time. Starting it writes Codex's own
databases and logs under its home; `--disable plugins` keeps it from
syncing plugins over the network (measured).
"""

from __future__ import annotations

import contextlib
import json
import os
import selectors
import shutil
import subprocess
import tempfile
import time
from collections.abc import Generator, Mapping
from dataclasses import dataclass

from . import deadline

TIMEOUT = 10.0  # seconds shared by startup, the exchange and the graceful exit wait
MAX_LINE = 16 * 1024 * 1024  # bytes in one JSON message


class LiveError(Exception):
    pass


@dataclass(frozen=True)
class Hook:
    source_path: str
    enabled: bool | None  # None when Codex gave no boolean
    trust: str | None  # None when Codex gave no string


@dataclass(frozen=True)
class HookList:
    by_position: dict[tuple[str, str], list[Hook]]
    warnings: list[str]
    errors: list[str]

    def at(self, event: str, key_position: str) -> list[Hook]:
        wire_event = event[:1].lower() + event[1:]
        return self.by_position.get((wire_event, key_position), [])


@contextlib.contextmanager
def probe_dir() -> Generator[str]:
    """A new, empty directory from Python's tempfile (usually under TMPDIR),
    so that the project doctor runs in does not count; one inside a project
    lets that project's configuration count. Raises LiveError when it cannot
    be made."""
    try:
        path = tempfile.mkdtemp(prefix="oss-sidecar-codex-")
    except OSError as e:
        raise LiveError(f"could not make a directory to ask Codex in: {e}") from None
    try:
        yield os.path.realpath(path)
    finally:
        shutil.rmtree(path, ignore_errors=True)


def anchored(path: str) -> str:
    """A relative path made absolute against this directory as it reads
    here: `..` is not collapsed before symlinks are followed."""
    return path if os.path.isabs(path) else os.path.join(os.getcwd(), path)


def child_env(env: Mapping[str, str]) -> dict[str, str]:
    """The environment for a Codex started in another directory: CODEX_HOME,
    HOME, which Codex makes absolute from where it starts (source), and each
    PATH entry, an empty one included, anchored to this one."""
    child = dict(env)
    for name in ("CODEX_HOME", "HOME"):
        if child.get(name):
            child[name] = anchored(child[name])
    if "PATH" in child:
        child["PATH"] = os.pathsep.join(
            anchored(entry or ".") for entry in child["PATH"].split(os.pathsep)
        )
    return child


def list_hooks(exe: str, env: Mapping[str, str], cwd: str) -> HookList:
    """Ask Codex about user hooks for `cwd`, a directory from probe_dir; `exe`
    and `env` as anchored for it. Raises LiveError if the exchange fails."""
    until = time.monotonic() + TIMEOUT
    try:
        proc = subprocess.Popen(
            [exe, "app-server", "--disable", "plugins"],
            cwd=cwd,
            env=dict(env),
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            start_new_session=True,
        )
    except OSError as e:
        raise LiveError(f"could not start {exe} app-server: {e}") from None
    assert proc.stdin is not None and proc.stdout is not None
    try:
        return _hook_list(_exchange(proc, cwd, until))
    finally:
        try:
            with contextlib.suppress(OSError):
                proc.stdin.close()  # app-server exits at the end of its input
            remaining = until - time.monotonic()
            if remaining > 0:
                with contextlib.suppress(subprocess.TimeoutExpired):
                    proc.wait(min(1, remaining))
        finally:  # also when the wait is interrupted
            deadline.kill_group(proc)
            proc.stdout.close()


def _exchange(proc: subprocess.Popen, cwd: str, until: float) -> object:
    assert proc.stdout is not None

    def call(reader: _Lines, id_: int, method: str, params: dict) -> object:
        _send(proc, {"id": id_, "method": method, "params": params})
        while True:
            message = reader.next()
            # A response, not a request from the server that happens to share the id.
            if (
                isinstance(message, dict)
                and message.get("id") == id_
                and "method" not in message
                and ("result" in message or "error" in message)
            ):
                if "error" in message:
                    raise LiveError(f"{method} failed: {message['error']}")
                return message.get("result")

    with selectors.DefaultSelector() as selector:
        fd = proc.stdout.fileno()
        selector.register(fd, selectors.EVENT_READ)
        reader = _Lines(selector, fd, until)
        call(
            reader,
            1,
            "initialize",
            {"clientInfo": {"name": "oss-sidecar", "version": "0"}},
        )
        _send(proc, {"method": "initialized"})
        return call(reader, 2, "hooks/list", {"cwds": [cwd]})


def _hook_list(result: object) -> HookList:
    data = result.get("data") if isinstance(result, dict) else None
    entry = data[0] if isinstance(data, list) and len(data) == 1 else None
    if not isinstance(entry, dict) or not all(
        isinstance(entry.get(k), list) for k in ("hooks", "warnings", "errors")
    ):
        raise LiveError("hooks/list gave a reply of an unexpected shape")
    if errors := entry["errors"]:
        return HookList(
            {},
            [],
            [
                str(error.get("message") if isinstance(error, dict) else error)
                for error in errors
            ],
        )
    by_position: dict[tuple[str, str], list[Hook]] = {}
    for value in entry["hooks"]:
        if not isinstance(value, dict) or value.get("source") != "user":
            continue
        event, key, path = (
            value.get("eventName"),
            value.get("key"),
            value.get("sourcePath"),
        )
        if not (
            isinstance(event, str)
            and isinstance(key, str)
            and isinstance(path, str)
            and key.startswith(path + ":")
        ):
            continue
        position = key[len(path) + 1 :]  # the event and indexes, after the file's path
        if position.count(":") == 2:
            enabled, trust = value.get("enabled"), value.get("trustStatus")
            hook = Hook(
                path,
                enabled if isinstance(enabled, bool) else None,
                trust if isinstance(trust, str) else None,
            )
            by_position.setdefault((event, position), []).append(hook)
    return HookList(
        by_position, [w for w in entry["warnings"] if isinstance(w, str)], []
    )


def _send(proc: subprocess.Popen, message: dict) -> None:
    assert proc.stdin is not None
    try:
        proc.stdin.write(json.dumps(message).encode() + b"\n")
        proc.stdin.flush()
    except OSError as e:
        raise LiveError(f"app-server stopped reading: {e}") from None


class _Lines:
    """JSON messages from a pipe, one per line, until a monotonic deadline."""

    def __init__(self, selector: selectors.BaseSelector, fd: int, until: float):
        self.selector = selector
        self.fd = fd
        self.until = until
        self.buffer = bytearray()
        self.start = 0

    def next(self) -> object:
        while True:
            line = self._line()
            if not line.strip():
                continue
            try:
                return json.loads(line)
            except ValueError:
                raise LiveError("app-server wrote a line that is not JSON") from None

    def _line(self) -> bytearray:
        end = self.buffer.find(b"\n", self.start)
        if end < 0:
            del self.buffer[: self.start]
            self.start = 0
        while end < 0:
            left = self.until - time.monotonic()
            if left <= 0 or not self.selector.select(left):
                raise LiveError("app-server did not answer in time")
            chunk = os.read(self.fd, 65536)
            if not chunk:
                raise LiveError("app-server exited before it answered")
            scan_from = len(self.buffer)
            self.buffer.extend(chunk)
            end = self.buffer.find(b"\n", scan_from)
            if end < 0 and len(self.buffer) - self.start > MAX_LINE:
                raise LiveError(f"app-server wrote a line over {MAX_LINE} bytes")
        if end - self.start > MAX_LINE:
            raise LiveError(f"app-server wrote a line over {MAX_LINE} bytes")
        start, self.start = self.start, end + 1
        return self.buffer[start:end]
