"""One deadline per hook call, shared by the call's child processes.

`start` arms a timer on the monotonic clock, counted from the moment the
package was imported. When it fires, `Expired` is raised in the main
thread, wherever the work is. A child started through `run` gets its own
process group, so at the deadline the group, descendants included, gets
SIGTERM and then SIGKILL after a short grace. While `run` holds a child it
has no handle for yet, or is cleaning one up, the deadline waits and fires
when that is done. Outside a hook call nothing is armed: `run` waits as
long as the child takes, or, given a timeout, runs the child in its own
process group and kills the group when the timeout passes or anything else
interrupts the wait. See "Deadlines and failures" in docs/design.md.
"""

from __future__ import annotations

import contextlib
import os
import signal
import subprocess
import time
from collections.abc import Iterator

from . import STARTED

GRACE = 0.2  # seconds between SIGTERM and SIGKILL

_until: float | None = None
_held = 0  # while above 0, the deadline is deferred
_pending = False  # it passed while deferred


class Expired(BaseException):
    """The call's deadline passed. A BaseException, so `except Exception` cannot swallow it."""


def _fire(signum, frame):
    global _pending
    if _held:
        _pending = True
    else:
        raise Expired()


def _raise_pending() -> None:
    global _pending
    if _pending and not _held:
        _pending = False
        raise Expired()


def start(budget: float) -> None:
    """Arm the deadline: `budget` seconds after the package was imported."""
    global _until, _pending
    _until = STARTED + budget
    _pending = False
    signal.signal(signal.SIGALRM, _fire)
    left = remaining()
    if left <= 0:
        raise Expired()
    signal.setitimer(signal.ITIMER_REAL, left)


def stop() -> None:
    global _until, _pending
    _until = None
    _pending = False
    signal.setitimer(signal.ITIMER_REAL, 0)
    # A signal already on its way must not raise after the call has ended.
    signal.signal(signal.SIGALRM, signal.SIG_IGN)


@contextlib.contextmanager
def armed(budget: float) -> Iterator[None]:
    """The deadline armed for the block, and stopped after it, even when
    arming itself raises because the time is already up."""
    try:
        start(budget)
        yield
    finally:
        stop()


@contextlib.contextmanager
def held() -> Iterator[None]:
    """The deadline deferred for a short block that must finish once begun;
    if it passed meanwhile, Expired is raised when the block ends."""
    global _held
    _held += 1
    try:
        yield
    finally:
        _held -= 1
    _raise_pending()


def remaining() -> float:
    if _until is None:
        return float("inf")
    return _until - time.monotonic()


def kill_group(proc: subprocess.Popen) -> None:
    with contextlib.suppress(ProcessLookupError, PermissionError):
        os.killpg(proc.pid, signal.SIGTERM)
    with contextlib.suppress(subprocess.TimeoutExpired):
        proc.wait(GRACE)
    # The group may outlive its leader, so SIGKILL goes to the group either way.
    with contextlib.suppress(ProcessLookupError, PermissionError):
        os.killpg(proc.pid, signal.SIGKILL)
    with contextlib.suppress(subprocess.TimeoutExpired):
        proc.wait(GRACE)


def run(
    argv: list[str],
    *,
    cwd: str | None = None,
    input: bytes | None = None,
    timeout: float | None = None,
    env: dict[str, str] | None = None,
    discard_stdout: bool = False,
) -> subprocess.CompletedProcess:
    """Run a child with captured output and no terminal input. Under an armed
    deadline it runs in its own process group, which is killed if the
    deadline passes while it runs. `timeout` raises TimeoutExpired, after the
    child's process group is killed, so no descendant outlives it. env, when
    given, replaces the environment. Discard stdout when only the exit
    status or stderr is needed."""
    global _held
    output = subprocess.DEVNULL if discard_stdout else subprocess.PIPE
    if _until is None and timeout is None:
        feed = {"input": input} if input is not None else {"stdin": subprocess.DEVNULL}
        return subprocess.run(
            argv,
            check=False,
            cwd=cwd,
            stdout=output,
            stderr=subprocess.PIPE,
            env=env,
            **feed,
        )
    if _until is None:
        proc = subprocess.Popen(
            argv,
            cwd=cwd,
            env=env,
            stdin=subprocess.PIPE if input is not None else subprocess.DEVNULL,
            stdout=output,
            stderr=subprocess.PIPE,
            start_new_session=True,
        )
        try:
            stdout, stderr = proc.communicate(input, timeout)
        except (
            BaseException
        ):  # the timeout, or an interrupt the child's own group does not get
            kill_group(proc)
            for pipe in (proc.stdin, proc.stdout, proc.stderr):
                if pipe:
                    pipe.close()
            raise
        return subprocess.CompletedProcess(argv, proc.returncode, stdout, stderr)
    # Deferred from before the child exists until it is cleaned up, except
    # while waiting for it: a deadline inside Popen or the grace wait would
    # otherwise leave the child running.
    _held += 1
    try:
        proc = subprocess.Popen(
            argv,
            cwd=cwd,
            env=env,
            stdin=subprocess.PIPE if input is not None else subprocess.DEVNULL,
            stdout=output,
            stderr=subprocess.PIPE,
            start_new_session=True,
        )
        try:
            try:
                _held -= 1
                _raise_pending()
                stdout, stderr = proc.communicate(input, timeout)
            finally:
                _held += 1
        except BaseException:
            kill_group(proc)
            for pipe in (proc.stdin, proc.stdout, proc.stderr):
                if pipe:
                    pipe.close()
            raise
    finally:
        _held -= 1
        _raise_pending()
    return subprocess.CompletedProcess(argv, proc.returncode, stdout, stderr)
