"""`sidecar new --remote`: create the sidecar's repository on a GitHub host,
private, and push the first commit to it.

`prepare` settles everything before `new` writes anything; `publish` runs
after the first commit is checked and before the link. The push runs apart
from the user's Git configuration, so it reaches the URL that was checked.
See `new --remote` under CLI in docs/design.md.
"""

from __future__ import annotations

import os
import re
import shlex
import shutil
import subprocess
from collections.abc import Mapping
from dataclasses import dataclass
from itertools import islice

from . import git, github
from .report import Report

GH_TIMEOUT = 60.0  # seconds for one gh call
GIT_TIMEOUT = 30.0  # seconds for a local Git command
PUSH_TIMEOUT = 300.0

_NAME = re.compile(r"[A-Za-z0-9._-]{1,100}", re.ASCII)
_HOST = re.compile(github.HOST_PATTERN, re.ASCII)
_LOGIN = re.compile(r"[A-Za-z0-9-]+", re.ASCII)
# gh's first line for a client error, which means GitHub made nothing: the
# body's message with the status, or the status alone when the body has neither
# a message nor errors, or is not sent as JSON (gh 2.106.1, pkg/cmd/api/api.go).
# Errors that are a string, or a list when the body has no message, come
# without the status, and a JSON body gh cannot read gives gh's own error, so
# those refusals count as unknown.
_REFUSED = re.compile(r"^gh: (?:.*\(HTTP 4[0-9]{2}\)|HTTP 4[0-9]{2})$")

# Keys `git init` writes, the only ones the sidecar's config may hold before
# publication adds `origin`.
INIT_KEYS = frozenset(
    {
        "core.repositoryformatversion",
        "core.filemode",
        "core.bare",
        "core.logallrefupdates",
        "core.ignorecase",
        "core.precomposeunicode",
        "core.symlinks",
        "extensions.objectformat",
        "extensions.refstorage",
    }
)
# What the config may hold once publication has added `origin`.
ORIGIN_KEYS = INIT_KEYS | {"remote.origin.url", "remote.origin.fetch"}
# Variables that would change what the push runs, prompt, or trace it.
REMOVED = ("GIT_EXEC_PATH", "GIT_ASKPASS", "SSH_ASKPASS", "GIT_CURL_VERBOSE")


class RemoteError(Exception):
    """A refusal before anything is written."""


@dataclass(frozen=True)
class Plan:
    gh: str
    repository: github.Repository
    protocol: str  # "https" or "ssh"

    def __str__(self) -> str:
        return str(self.repository)


def name_problem(name: str) -> str | None:
    """Why GitHub would not keep the name as it is, or None."""
    if not _NAME.fullmatch(name) or name in (".", ".."):
        return "GitHub keeps only 1 to 100 ASCII letters, digits, -, _ and ., and not . or .."
    if name.lower().endswith((".git", ".wiki")):
        return "GitHub changes or refuses a name ending in .git or .wiki"
    return None


def _gh_read(gh: str, args: list[str], what: str, env: dict[str, str]) -> bytes:
    try:
        proc = github.run(gh, args, timeout=GH_TIMEOUT, env=env)
    except subprocess.TimeoutExpired:
        raise RemoteError(f"gh did not answer in time for {what}") from None
    except OSError as e:
        raise RemoteError(f"gh failed for {what}: {e.strerror or e}") from None
    if proc.returncode != 0:
        raise RemoteError(f"gh failed for {what}: {github.failure(proc)}")
    return proc.stdout


def _gh_json(gh: str, args: list[str], what: str, env: dict[str, str]) -> dict:
    data = github.json_object(_gh_read(gh, args, what, env))
    if data is None:
        raise RemoteError(f"gh's answer for {what} could not be read")
    return data


def require_terminal(interactive: bool) -> None:
    if not interactive:
        raise RemoteError(
            "--remote asks before it creates the repository, and there is no terminal"
        )


def prepare(name: str, env: Mapping[str, str], interactive: bool) -> Plan:
    """Everything publication depends on, settled before anything is written."""
    require_terminal(interactive)
    if problem := name_problem(name):
        raise RemoteError(
            f"--remote: the name {name!r} does not suit a GitHub repository: {problem}; pass --name"
        )
    if env.get("GIT_SSL_NO_VERIFY"):
        raise RemoteError(
            "--remote: GIT_SSL_NO_VERIFY is set, so the push could not check the host"
        )
    gh = shutil.which("gh", path=env.get("PATH"))
    if gh is None:
        raise RemoteError("--remote needs gh, the GitHub CLI, logged in to the host")
    gh = os.path.abspath(gh)
    host = (env.get("GH_HOST") or github.HOST).lower()
    if not _HOST.fullmatch(host):
        raise RemoteError(f"--remote: GH_HOST {host!r} is not a host name")
    gh_env = github.environment(host, env)
    user = _gh_json(
        gh, ["api", "--hostname", host, "user"], f"the account on {host}", gh_env
    )
    owner = user.get("login")
    if not isinstance(owner, str) or not _LOGIN.fullmatch(owner):
        raise RemoteError(f"gh's account on {host} has no login the tool can use")
    output = _gh_read(
        gh,
        ["config", "get", "git_protocol", "--host", host],
        f"the git_protocol setting on {host}",
        gh_env,
    )
    protocol = output.decode(errors="replace").strip() or "https"
    if protocol not in ("https", "ssh"):
        raise RemoteError(
            f"gh's git_protocol for {host} is {protocol!r}; --remote knows only https and ssh"
        )
    return Plan(gh, github.Repository(host, owner, name), protocol)


def prepare_confirmed(name: str, env: Mapping[str, str], interactive: bool) -> Plan:
    plan = prepare(name, env, interactive)
    answer = input(
        f"Create the private repository {plan} as {plan.repository.owner}, and push the first commit to it? [y/N] "
    )
    if answer.strip().lower() not in ("y", "yes"):
        raise RemoteError(f"{plan} not confirmed; nothing was written")
    return plan


# --- publication -------------------------------------------------------------------


def push_env(host: str) -> dict[str, str]:
    """Git's environment for publication: no global or system config, none
    added through variables, no prompt, no tracing. For a host other than
    github.com, gh's credential helper gets only that host's stored token,
    as the API calls do."""
    env = {
        key: value
        for key, value in github.environment(host).items()
        if not key.startswith(("GIT_CONFIG", "GIT_TRACE")) and key not in REMOVED
    }
    env.update(
        GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1", GIT_TERMINAL_PROMPT="0"
    )
    return env


def _git_out(store: str, args: list[str], env: dict[str, str]) -> str | None:
    try:
        proc = git.invoke(args, store, timeout=GIT_TIMEOUT, env=env)
    except subprocess.TimeoutExpired, OSError:
        return None
    return (
        proc.stdout.decode(errors="replace").strip() if proc.returncode == 0 else None
    )


def transport_config(plan: Plan) -> list[str]:
    """No hooks, no redirects, and gh's credentials for that host alone."""
    return [
        "-c",
        f"core.hooksPath={os.devnull}",
        "-c",
        "http.followRedirects=false",
        "-c",
        "credential.helper=",
        "-c",
        f"credential.https://{plan.repository.host}.helper=!{shlex.quote(plan.gh)} auth git-credential",
    ]


class _Stop(Exception):
    """Publication stops; the message says what is left."""


class _CreationFailed(_Stop):
    """Creating the repository failed or its outcome is unknown."""


def publish(store: str, plan: Plan, report: Report) -> None:
    """Create, check and push. A failure is reported as needing attention,
    with what exists and how to finish by hand."""
    try:
        _publish(store, plan, report)
    except _Stop as e:
        report.problem("not-published", str(e))


def _git_line(store: str, args: list[str], env: dict[str, str]) -> str | None:
    """Git's one line of output exactly, without the newline that ends it."""
    try:
        proc = git.invoke(args, store, timeout=GIT_TIMEOUT, env=env)
        line = proc.stdout.removesuffix(b"\n").decode()
    except subprocess.TimeoutExpired, OSError, UnicodeDecodeError:
        return None
    return line if proc.returncode == 0 and line and "\n" not in line else None


def _head(store: str, env: dict[str, str]) -> tuple[str, str]:
    commit = _git_line(
        store, ["rev-parse", "--verify", "--quiet", "HEAD^{commit}"], env
    )
    ref = _git_line(store, ["symbolic-ref", "--quiet", "HEAD"], env)
    if (
        commit is None
        or not git.OBJECT_ID.fullmatch(commit)
        or ref is None
        or not ref.startswith("refs/heads/")
    ):
        raise _Stop(
            f"{store}: HEAD is not a commit on a branch, so nothing was created"
        )
    return commit, ref.removeprefix("refs/heads/")


def _git_at(store: str) -> str:
    return f"git -C {shlex.quote(store)}"


def _push_by_hand(store: str, url: str, commit: str, branch: str) -> str:
    """The push to finish by hand: the recorded commit, through origin once
    your own configuration is seen to send it to the checked URL."""
    return (
        f"check that {_git_at(store)} remote get-url --push --all origin prints only {url}, "
        f"then run {_git_at(store)} push origin {commit}:refs/heads/{shlex.quote(branch)}"
    )


def _refusal_reasons(stdout: bytes) -> str:
    """GitHub's reasons for refusing, such as a name already taken, or an empty string.

    gh writes only the body's top-level message to stderr; the reasons are in
    its errors list, as objects with a message or as strings, and gh prints the
    whole body on stdout. An entry with only a code says too little to show.
    """
    data = github.json_object(stdout)
    errors = data.get("errors") if data else None
    if not isinstance(errors, list):
        return ""
    texts = (item.get("message") if isinstance(item, dict) else item for item in errors)
    reasons = (
        github.redact(text)
        for item in texts
        if isinstance(item, str) and (text := " ".join(item.split()))
    )
    # As few as Git's lines, so that a large body keeps the report short.
    return "; ".join(islice(reasons, 3))


def _created(plan: Plan, env: dict[str, str]) -> int:
    """The new repository's ID."""
    args = [
        "api",
        "--hostname",
        plan.repository.host,
        "--method",
        "POST",
        "user/repos",
        "-f",
        f"name={plan.repository.name}",
        "-F",
        "private=true",
        "-F",
        "auto_init=false",
    ]
    try:
        proc = github.run(plan.gh, args, timeout=GH_TIMEOUT, env=env)
    except subprocess.TimeoutExpired:
        raise _CreationFailed(
            f"gh did not answer in time while creating {plan}; it may exist now, so check it first"
        ) from None
    except OSError as e:
        raise _CreationFailed(
            f"gh failed to start to create {plan}: {e.strerror or e}"
        ) from None
    if proc.returncode != 0:
        message = github.error(proc)
        refused = _REFUSED.search(message)
        if refused and (reasons := _refusal_reasons(proc.stdout)):
            message = f"{message}: {reasons}"
        if hint := github.hints(proc):
            message = f"{message}; {hint}"
        if refused:
            raise _CreationFailed(f"GitHub refused to create {plan}: {message}")
        raise _CreationFailed(
            f"creating {plan} failed: {message}; it may exist now, so check it first"
        )
    data = github.json_object(proc.stdout)
    if data is None or "id" not in data:
        raise _Stop(
            f"gh's answer after creating {plan} could not be read; check {plan} before you push to it"
        )
    repo_id = data["id"]
    if type(repo_id) is not int:
        raise _Stop(
            f"gh's answer after creating {plan} has no repository ID; check {plan} before you push to it"
        )
    if data.get("full_name") != plan.repository.full_name:
        raise _Stop(
            f"GitHub created a repository under another name than {plan}; nothing was pushed, so inspect your repositories"
        )
    return repo_id


@dataclass(frozen=True)
class _Verified:
    full_name: str
    url: str
    ssh_url: object


def _verified(plan: Plan, repo_id: int, env: dict[str, str]) -> _Verified:
    """The repository read again, if it is the one created and private."""
    keep = f"{plan} stays on the server; origin was not added and nothing was pushed to it, so inspect it"
    try:
        data = _gh_json(
            plan.gh, plan.repository.api_args(), f"reading {plan} again", env
        )
    except RemoteError as e:
        raise _Stop(f"{e}; {keep}") from None
    found = data.get("id")
    if (
        type(found) is not int
        or found != repo_id
        or data.get("full_name") != plan.repository.full_name
    ):
        raise _Stop(
            f"GitHub answered for another repository than the one created; {keep}"
        )
    visibility = data.get("visibility")
    if data.get("private") is not True or visibility != "private":
        shown = visibility if isinstance(visibility, str) else "of unknown visibility"
        raise _Stop(
            f"GitHub says {plan} is {github.redact(shown)!r}, not private; it is not deleted, since that needs a scope gh does not ask for by default. {keep}"
        )
    expected = _expected_url(plan)
    if data.get("clone_url") != expected:
        raise _Stop(f"GitHub gave another clone URL than {expected}; {keep}")
    return _Verified(plan.repository.full_name, expected, data.get("ssh_url"))


def _expected_url(plan: Plan) -> str:
    return f"https://{plan.repository.host}/{plan.repository.full_name}.git"


def _check_config(
    store: str, env: dict[str, str], allowed: frozenset[str], keep: str
) -> None:
    try:
        keys = git.config_keys(store, timeout=GIT_TIMEOUT, env=env)
    except git.GitError, subprocess.TimeoutExpired:
        raise _Stop(f"{store}: its Git config could not be read; {keep}") from None
    if extra := sorted({key.lower() for key in keys} - allowed):
        # a URL in a key may hold credentials
        shown = ", ".join(github.redact(key) for key in extra)
        raise _Stop(
            f"{store}: its Git config holds {shown}, which new did not write, as a hook of the first commit could add; "
            f"publication stops. {keep}"
        )


def _publish(store: str, plan: Plan, report: Report) -> None:
    env = push_env(plan.repository.host)
    commit, branch = _head(store, env)
    _check_config(store, env, INIT_KEYS, "nothing was created")
    gh_env = github.environment(plan.repository.host)
    try:
        repo_id = _created(plan, gh_env)
    except _CreationFailed as e:
        url = _expected_url(plan)
        raise _Stop(
            f"{e}; to finish by hand, create {plan}, private, run {_git_at(store)} remote add origin {url}, "
            f"{_push_by_hand(store, url, commit, branch)}"
        ) from None
    try:
        verified = _verified(plan, repo_id, gh_env)
    except _Stop:
        report.add("created", f"{plan} on the server")
        raise
    report.add("created", f"{plan}, private, on the server")
    url = verified.url

    try:
        proc = git.invoke(
            ["remote", "add", "origin", url], store, timeout=GIT_TIMEOUT, env=env
        )
    except subprocess.TimeoutExpired:
        problem = "it did not finish in time"
    except OSError as e:
        problem = f"Git failed to start: {e.strerror or e}"
    else:
        problem = github.error(proc, tail=3) if proc.returncode else None
    if problem is not None:
        removed = (
            _git_out(
                store, ["config", "--local", "--remove-section", "remote.origin"], env
            )
            is not None
        )
        state = "it was removed" if removed else "origin may be left partly set"
        raise _Stop(
            f"git remote add origin failed: {problem}; {state}, and nothing was pushed to {plan}"
        )

    # Pushing to the checked URL itself, not to the name origin, so that a
    # push URL set meanwhile is not used; the config is checked once more.
    _check_config(
        store,
        env,
        ORIGIN_KEYS,
        f"origin stays at {url}, and nothing was pushed to {plan}",
    )
    push = [
        *transport_config(plan),
        "push",
        "--no-verify",
        "--no-follow-tags",
        "--recurse-submodules=no",
        "--quiet",
        url,
        f"{commit}:refs/heads/{branch}",
    ]
    try:
        proc = git.invoke(push, store, timeout=PUSH_TIMEOUT, env=env)
    except subprocess.TimeoutExpired:
        problem = "did not finish in time"
    except OSError as e:
        problem = f"failed to start: {e.strerror or e}"
    else:
        problem = f"failed: {github.error(proc, tail=3)}" if proc.returncode else None
    if problem is not None:
        raise _Stop(
            f"the push to {plan} {problem}; origin stays, and what reached {plan} is unknown; "
            f"compare its {branch} with {commit}; to push again, {_push_by_hand(store, url, commit, branch)}"
        )
    report.add("pushed", f"{branch} at {commit[:12]} to {plan}")

    upstream = f"--set-upstream-to=origin/{branch}"
    set_upstream = (
        f"{_git_at(store)} branch {shlex.quote(upstream)} -- {shlex.quote(branch)}"
    )
    if (
        _git_out(store, ["update-ref", f"refs/remotes/origin/{branch}", commit], env)
        is None
    ):
        raise _Stop(
            f"the push to {plan} succeeded, but origin/{branch} could not be set to it, so {branch} has no upstream; "
            f"run {_git_at(store)} fetch origin, then {set_upstream}"
        )
    if _git_out(store, ["branch", upstream, "--", branch], env) is None:
        raise _Stop(
            f"the push to {plan} succeeded and origin/{branch} holds it, but {branch} has no upstream yet; run {set_upstream}"
        )
    if plan.protocol == "ssh":
        ssh_url = f"git@{plan.repository.host}:{verified.full_name}.git"
        if verified.ssh_url != ssh_url:
            raise _Stop(
                f"the push to {plan} succeeded, but GitHub gave an unexpected SSH URL, so origin stays at {url}; set it yourself"
            )
        if _git_out(store, ["remote", "set-url", "origin", ssh_url], env) is None:
            now = _git_out(
                store, ["config", "--local", "--get-all", "remote.origin.url"], env
            )
            urls = [github.redact(u) for u in (now or "").split("\n") if u]
            if not urls:
                state = "what it is now is unknown"
            elif len(urls) == 1:
                state = f"it is {urls[0]}"
            else:
                state = f"it has several URLs, {', '.join(urls)}; check them"
            raise _Stop(
                f"the push to {plan} succeeded, but changing origin to {ssh_url} failed; {state}"
            )
        url = ssh_url
    report.add("set", f"origin to {url}, as {branch}'s upstream")
