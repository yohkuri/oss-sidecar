"""Small command sequences that exercise both output and persistent state."""

import hashlib
import json

from difftest.harness import Fixture, helpers


def hook(f, agent, event):
    data = json.dumps(helpers.hook_payload(agent, str(f.checkout), "session")).encode()
    return f.step(agent + event, "hook", agent, event, data=data)


def unlinked(f: Fixture):
    hook(f, "antigravity", "PreInvocation")
    f.step("invalid", "hook", "claude", "SessionStart", data=b"\xff{")


def link(f: Fixture):
    f.step("link", "link", str(f.checkout), cwd=f.store)
    if not (f.checkout / ".codex/config.toml").is_file():
        raise AssertionError("link did not create the grant")


def lifecycle(f: Fixture):
    worktree = f.root / "topic"
    f.git(f.checkout, "worktree", "add", "-qb", "topic", str(worktree))
    f.repos.append(worktree)
    link(f)
    f.step("repair", "link")
    f.step("where", "where", "store", cwd=worktree)
    for agent in ("claude", "codex", "antigravity"):
        hook(f, agent, "SessionStart")
    f.git(f.store, "remote", "add", "origin", "https://github.com/example/private.git")
    f.gh.answer(
        ("api", "--hostname", "github.com", "repos/example/private"),
        {"full_name": "example/private", "visibility": "private"},
    )
    f.step("doctor", "doctor", code=1)
    if not f.gh.calls():
        raise AssertionError("doctor did not check visibility")
    f.step("preview", "unlink", "--dry-run")
    f.step("unlink", "unlink")


def translations(f: Fixture):
    link(f)
    names = ["z.md", "a.md", "文.md"]
    for name in names:
        (f.checkout / name).write_text(name)
    f.step("missing", "tr", "status", *names, code=1)
    directory = f.store / "translations/main"
    directory.mkdir(parents=True, exist_ok=True)
    for name in names:
        (directory / name.replace(".md", "-ja.md")).write_text("text\n")
        digest = hashlib.sha256(name.encode()).hexdigest()
        f.step(name, "tr", "record", "--source-sha", digest, "--", name)
    f.step("matching", "tr", "status", *names)
    f.step("all", "tr", "status", code=1)
    f.step("prune", "tr", "prune", "--dry-run")


def guard(f: Fixture):
    link(f)
    f.register_guard()
    for name in ("z.txt", "a.txt"):
        (f.checkout / name).write_text(f"{f.store}\n{f.store.name}\n")
    f.git(f.checkout, "add", "-A")
    f.step("blocked", "commit", "-qm", "test", git=True, code=1)
    if not all(name in f.steps["blocked"]["stderr"] for name in (b"a.txt", b"z.txt")):
        raise AssertionError(f.steps["blocked"]["stderr"])
    for name in ("z.txt", "a.txt"):
        (f.checkout / name).write_text("public\n")
    f.git(f.checkout, "add", "-A")
    f.step("allowed", "commit", "-qm", "test", git=True)


def invalid_settings(f: Fixture):
    link(f)
    settings = f.checkout / ".claude/settings.local.json"
    settings.write_text('{"permissions":{"additionalDirectories":0,"deny":0}}')
    f.step("preview", "unlink", "--dry-run", code=1)
    f.step("unlink", "unlink", code=1)


def failures(f: Fixture):
    link(f)
    for action, agent, message in (
        ("expired", "claude", b"ran out of time"),
        ("error", "codex", b"injected failure"),
    ):
        f.launcher("oss_sidecar.session.update", action)
        output = hook(f, agent, "SessionStart")
        if message not in output:
            raise AssertionError(output)
    f.launcher("oss_sidecar.modules.guard.check_index", "exit")
    f.register_guard()
    f.step("interrupted", "commit", "--allow-empty", "-qm", "test", git=True, code=1)
    if (
        b"interrupted oss_sidecar.modules.guard.check_index"
        not in f.steps["interrupted"]["stderr"]
    ):
        raise AssertionError("guard did not reach the failpoint")


SCENARIOS = [unlinked, lifecycle, translations, guard, invalid_settings, failures]
