"""Whether the repositories the sidecar's push URLs name are private.

`adopt` and `doctor` use it. Only a URL in a strict GitHub form is looked
up, and only on `github.com` or a host `gh` has stored credentials for, so
that no token goes to another host. See Visibility under CLI in
docs/design.md.
"""

from __future__ import annotations

import re
import shutil
import subprocess
import time
from collections.abc import Callable
from dataclasses import dataclass
from functools import cache
from typing import Literal

from . import git, github
from .github import Repository as Target
from .github import redact
from .public import valid_components

# GitHub's documented SSH route over the HTTPS port.
SSH_OVER_HTTPS = ("ssh.github.com", 443)
CALL_TIMEOUT = 15.0  # seconds for one gh call
CHECK_TIMEOUT = 45.0  # seconds for the whole check

_HOST = rf"(?P<host>{github.HOST_PATTERN})"
_USER = r"(?:(?P<user>[A-Za-z0-9._-]+)@)?"
_PATH = r"(?P<owner>[A-Za-z0-9._-]+)/(?P<name>[A-Za-z0-9._-]+)"
_HTTPS = re.compile(rf"https://{_HOST}/{_PATH}", re.ASCII)
_SSH = re.compile(
    rf"ssh://{_USER}{_HOST}(?::(?P<port>[0-9]{{1,5}}))?/{_PATH}", re.ASCII
)
_SCP = re.compile(rf"{_USER}{_HOST}:{_PATH}", re.ASCII)
_FULL_NAME = re.compile(r"[A-Za-z0-9._-]+/[A-Za-z0-9._-]+", re.ASCII)

type SSHResolver = Callable[[str, str | None, int | None], tuple[str, int] | None]
type State = Literal["private", "not-private", "unchecked"]


def parse_target(
    url: str, *, resolve_ssh: SSHResolver = git.ssh_hostname
) -> Target | None:
    """The repository a push URL names, or None for any other form.

    An SSH host is resolved with `ssh -G`, given the URL's user and port,
    and must reach port 22, or `ssh.github.com` on port 443."""
    https = _HTTPS.fullmatch(url)
    match = https or _SSH.fullmatch(url) or _SCP.fullmatch(url)
    if match is None:
        return None
    owner, name = match.group("owner"), match.group("name").removesuffix(".git")
    if not valid_components([owner, name]):
        return None
    host = match.group("host").lower()
    if https is None:
        port_text = match.group("port") if match.re is _SSH else None
        port = int(port_text) if port_text else None
        resolved = resolve_ssh(match.group("host"), match.group("user"), port)
        if resolved is None:
            return None
        real, real_port = resolved
        real = real.lower()
        if (real, real_port) == SSH_OVER_HTTPS:
            host = github.HOST
        elif real_port == git.SSH_PORT:
            host = real
        else:
            return None
    return Target(host, owner, name)


@dataclass
class Finding:
    state: State
    message: str


class _Checker:
    def __init__(self, gh: str | None, until: float) -> None:
        self.gh = gh
        self.until = until
        self._envs: dict[bool, dict[str, str]] = {}
        self._auth_problems: dict[str, str | None] = {}
        self._results: dict[tuple[str, str], tuple[State, str]] = {}

    def _call(
        self, args: list[str], host: str, *, discard_stdout: bool = False
    ) -> subprocess.CompletedProcess:
        left = _left(self.until)
        assert self.gh is not None
        is_github = host == github.HOST
        if is_github not in self._envs:
            self._envs[is_github] = github.environment(host)
        return github.run(
            self.gh,
            args,
            timeout=min(CALL_TIMEOUT, left),
            env=self._envs[is_github],
            discard_stdout=discard_stdout,
        )

    def _auth_problem(self, host: str) -> str | None:
        if host == github.HOST:
            return None
        if host not in self._auth_problems:
            try:
                # --no-refresh keeps it local: a refresh would contact the host.
                proc = self._call(
                    ["auth", "token", "--no-refresh", "--hostname", host],
                    host,
                    discard_stdout=True,
                )
            except (subprocess.TimeoutExpired, OSError) as e:
                problem = _gh_failure(e)
            else:
                if proc.returncode == 0:
                    problem = None
                elif b"unknown flag" in proc.stderr:
                    problem = f"this gh has no auth token --no-refresh, so its credentials for {host} are not read"
                else:
                    problem = f"gh has no stored credentials for {host}"
            self._auth_problems[host] = problem
        return self._auth_problems[host]

    def lookup(self, target: Target) -> tuple[State, str]:
        key = target.key()
        if key not in self._results:
            self._results[key] = self._lookup(target)
        return self._results[key]

    def _lookup(self, target: Target) -> tuple[State, str]:
        if self.gh is None:
            return "unchecked", "gh is not installed"
        if problem := self._auth_problem(target.host):
            return "unchecked", problem
        try:
            proc = self._call(target.api_args(), target.host)
        except (subprocess.TimeoutExpired, OSError) as e:
            return "unchecked", _gh_failure(e)
        if proc.returncode != 0:
            return "unchecked", f"gh failed: {github.failure(proc)}"
        data = github.json_object(proc.stdout)
        if data is None:
            return "unchecked", "gh's answer could not be read"
        full_name, visibility = data.get("full_name"), data.get("visibility")
        if not target.matches(full_name):
            # Only a name of the form GitHub gives is shown; anything else may hold anything.
            other = (
                f" {full_name}"
                if isinstance(full_name, str) and _FULL_NAME.fullmatch(full_name)
                else ""
            )
            return (
                "unchecked",
                f"GitHub answered for another repository{other}, as after a rename",
            )
        if visibility == "private":
            return "private", visibility
        if visibility in ("public", "internal"):
            return "not-private", visibility
        return "unchecked", "GitHub gave no visibility the check knows"


def _gh_failure(error: subprocess.TimeoutExpired | OSError) -> str:
    if isinstance(error, subprocess.TimeoutExpired):
        return "gh did not answer in time"
    return f"gh failed: {error.strerror or error}"


def _left(until: float) -> float:
    left = until - time.monotonic()
    if left <= 0:
        raise subprocess.TimeoutExpired([], 0)
    return left


def _push_targets(
    store: str, until: float, findings: list[Finding]
) -> list[tuple[str, str]]:
    unknown = "so whether they push to a private repository is unknown"
    try:
        names = git.remotes(store, check=True, timeout=_left(until))
    except subprocess.TimeoutExpired:
        findings.append(
            Finding(
                "unchecked",
                f"{store}: the remotes could not be listed in time, {unknown}",
            )
        )
        return []
    except git.GitError:  # its message holds Git's arguments and output
        findings.append(
            Finding("unchecked", f"{store}: the remotes could not be listed, {unknown}")
        )
        return []
    targets: list[tuple[str, str]] = []
    for name in names:
        try:
            urls = git.push_urls_checked(store, name, timeout=_left(until))
            problem = "could not be listed" if urls is None else ""
        except subprocess.TimeoutExpired:
            urls = None
            problem = "could not be listed in time"
        if urls is None:
            findings.append(
                Finding(
                    "unchecked",
                    f"{store}: remote {name}: its push URLs {problem}, so whether it pushes to a private repository is unknown",
                )
            )
        else:
            targets.extend((name, url) for url in urls)
    return targets


@git.path_repositories()  # the store's path selects the repository, whatever GIT_DIR says
def check(store: str, *, timeout: float = CHECK_TIMEOUT) -> list[Finding]:
    """One finding per push URL of the sidecar's remotes; none without push targets."""
    until = time.monotonic() + timeout
    findings: list[Finding] = []
    targets = _push_targets(store, until, findings)
    if not targets:
        return findings
    checker = _Checker(shutil.which("gh"), until)

    @cache
    def resolve_ssh(
        host: str, user: str | None, port: int | None
    ) -> tuple[str, int] | None:
        return git.ssh_hostname(
            host, user, port, timeout=min(git.SSH_TIMEOUT, _left(until))
        )

    for name, url in targets:
        shown = f"{store}: remote {name} pushes to {redact(url)}"
        try:
            _left(until)
            target = parse_target(url, resolve_ssh=resolve_ssh)
            if target is None:
                _left(until)
        except subprocess.TimeoutExpired:
            findings.append(
                Finding(
                    "unchecked",
                    f"{shown}: whether it is private is unknown; the check did not finish in time",
                )
            )
            continue
        if target is None:
            findings.append(
                Finding(
                    "unchecked",
                    f"{shown}, which is no GitHub repository URL the check reads; whether it is private is unknown",
                )
            )
            continue
        state, reason = checker.lookup(target)
        if state == "private":
            message = f"{target} is {reason}"
        elif state == "not-private":
            message = f"{target} is {reason}, not private"
        else:
            message = f"whether {target} is private is unknown; {reason}"
        findings.append(Finding(state, f"{shown}: {message}"))
    return findings
