"""Matching the manifest's `public` against a checkout's remotes.

See "Matching `public`" in docs/design.md.
"""

from __future__ import annotations

import re
import subprocess
from dataclasses import dataclass
from typing import Callable
from urllib.parse import urlsplit

from . import deadline, git

DEFAULT_PORTS = {"https": 443, "ssh": 22, "git": 9418}
PROVISIONAL_KEY = "oss-sidecar.public"
CASE_INSENSITIVE_PATH_HOSTS = {"github.com"}
_SCP_LIKE = re.compile(r"^(?:[^@/:]+@)?(?P<host>[^/:\[\]]+|\[[^\]]+\]):(?P<path>.+)$")


@dataclass(frozen=True)
class RepoId:
    host: str
    path: tuple[str, ...]
    ssh: bool = False

    def key(self) -> tuple[str, tuple[str, ...]]:
        host = self.host.lower()
        if host in CASE_INSENSITIVE_PATH_HOSTS:
            return host, tuple(p.lower() for p in self.path)
        return host, self.path

    def __str__(self) -> str:
        return "/".join((self.host, *self.path))


def _valid_components(parts: list[str]) -> bool:
    return all(p and p not in (".", "..") and not any(c.isspace() or ord(c) < 0x20 for c in p) for p in parts)


def parse_public(value: str) -> RepoId | None:
    """`host/owner/name`, with more path components allowed for nested groups."""
    if not isinstance(value, str) or "://" in value or value.startswith("/") or value.endswith("/"):
        return None
    parts = value.split("/")
    if len(parts) < 3 or not _valid_components(parts) or ":" in parts[0]:
        return None
    return RepoId(parts[0], tuple(parts[1:]))


def _strip_path(path: str) -> tuple[str, ...] | None:
    parts = path.lstrip("/").removesuffix("/").removesuffix(".git").split("/")
    if not _valid_components(parts):
        return None
    return tuple(parts)


def parse_url(url: str) -> RepoId | None:
    """A remote URL as host and path, or None for URLs that never match.

    HTTPS, ssh://, scp-like and git:// URLs are read. The user, a default
    port, one trailing slash and then one trailing .git are dropped. A
    non-default port, file://, local paths and remote helpers never match.
    """
    if "#" in url or "?" in url:
        return None  # urlsplit would drop them, while Git may pass them on as part of the path
    if "://" in url:
        try:
            parts = urlsplit(url)
            port = parts.port
        except ValueError:
            return None
        scheme = parts.scheme.lower()
        if scheme not in DEFAULT_PORTS or not parts.hostname:
            return None
        if port is not None and port != DEFAULT_PORTS[scheme]:
            return None
        path = _strip_path(parts.path)
        if path is None:
            return None
        return RepoId(parts.hostname, path, ssh=scheme == "ssh")
    if "::" in url:
        return None  # remote helper, such as `foo::bar`
    m = _SCP_LIKE.match(url)
    if not m:
        return None
    # The pattern needs the colon before any slash; otherwise Git reads a local path.
    host = m.group("host")
    path = _strip_path(m.group("path"))
    if path is None:
        return None
    return RepoId(host.strip("[]"), path, ssh=True)


def ssh_hostname(alias: str) -> tuple[str, int] | None:
    """The host name and port `ssh -G` reports for an alias, or None."""
    try:
        # Without the variables path_repositories strips, which a `Match exec` could read.
        proc = deadline.run(["ssh", "-G", "--", alias], timeout=5, env=git.child_env())
    except (OSError, subprocess.TimeoutExpired):
        return None
    if proc.returncode != 0:
        return None
    found: dict[str, str] = {}
    for line in proc.stdout.decode(errors="replace").splitlines():
        key, _, value = line.partition(" ")
        found.setdefault(key, value.strip())
    try:
        port = int(found["port"]) if "port" in found else DEFAULT_PORTS["ssh"]
    except ValueError:
        return None
    return (found["hostname"], port) if found.get("hostname") else None


def _resolved_alias(remote: RepoId, resolve_ssh: Callable[[str], tuple[str, int] | None]) -> RepoId | None:
    real = resolve_ssh(remote.host)
    if real is not None and real[1] == DEFAULT_PORTS["ssh"]:
        return RepoId(real[0], remote.path)
    return None


def portable_id(url: str, *, resolve_ssh: Callable[[str], tuple[str, int] | None] = ssh_hostname) -> RepoId | None:
    """The public ID a fetch URL names, preferring the resolved SSH host."""
    remote = parse_url(url)
    if remote is None:
        return None
    if remote.ssh:
        remote = _resolved_alias(remote, resolve_ssh) or remote
    return parse_public(str(remote))


def matches(public: RepoId, url: str, *, resolve_ssh: Callable[[str], tuple[str, int] | None] = ssh_hostname) -> bool:
    remote = parse_url(url)
    if remote is None:
        return False
    if remote.key() == public.key():
        return True
    # An alias resolves the host only, so the path must already match before `ssh -G` is worth running.
    if (
        remote.ssh
        and remote.host.lower() != public.host.lower()
        and RepoId(public.host, remote.path).key() == public.key()
    ):
        real = _resolved_alias(remote, resolve_ssh)
        return real is not None and real.key() == public.key()
    return False


@dataclass
class Check:
    ok: bool
    reason: str
    matched_remote: str | None = None
    provisional: bool = False


def matching_remote(
    public: RepoId, checkout: str, names: list[str], *,
    resolve_ssh: Callable[[str], tuple[str, int] | None] = ssh_hostname,
) -> str | None:
    for name in names:
        url = git.remote_fetch_url(checkout, name)
        if url is not None and matches(public, url, resolve_ssh=resolve_ssh):
            return name
    return None


def matches_provisional(public: RepoId, recorded: str) -> bool:
    planned = parse_public(recorded)
    return planned is not None and planned.key() == public.key()


def check_checkout(
    public: RepoId, checkout: str, *, resolve_ssh: Callable[[str], tuple[str, int] | None] = ssh_hostname
) -> Check:
    """Whether the checkout's remotes, or its provisional binding, match `public`."""
    names = git.remotes(checkout)
    if not names:
        recorded = git.config_get(checkout, PROVISIONAL_KEY)
        if recorded is None:
            return Check(False, "the checkout has no remote")
        if matches_provisional(public, recorded):
            return Check(True, f"no remote yet; provisional binding to {recorded}", provisional=True)
        return Check(False, f"the provisional binding {recorded} does not match {public}")
    if (name := matching_remote(public, checkout, names, resolve_ssh=resolve_ssh)) is not None:
        return Check(True, f"remote {name} matches {public}", matched_remote=name)
    return Check(False, f"no remote matches {public}")
