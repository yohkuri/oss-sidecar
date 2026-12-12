"""Synthetic workloads. Setup, reset and validation run outside the timer."""

import json
from collections.abc import Callable
from dataclasses import dataclass
from pathlib import Path

from difftest.harness import Fixture, helpers


def require(value, detail):
    if not value:
        raise AssertionError(detail)


@dataclass
class Case:
    name: str
    cwd: Path
    commands: dict[str, list[str]]
    data: bytes = b""
    code: int = 0
    reset: Callable | None = None
    check: Callable | None = None
    merge: str = ""


class Workloads:
    def __init__(self, f: Fixture, implementations: dict[str, Path]):
        self.f = f
        self.exes = implementations
        self.commands = {}

    def registered(self, impl, agent, event):
        key = impl, agent
        if key not in self.commands:
            exe = self.exes[impl]
            raw = self.f.run(
                self.f.checkout, [exe, "setup", agent, "--exe", exe]
            ).stdout
            if agent == "git":
                self.commands[key] = self.guard_commands(raw)
            else:
                events = next(iter(json.loads(raw).values()))
                self.commands[key] = {
                    name: entry.get("hooks", [entry])[0]["command"]
                    for name, (entry,) in events.items()
                }
        return self.commands[key][event]

    def guard_commands(self, raw):
        if not raw.startswith(b"[hook "):
            return dict(
                block.removeprefix("# ").split("\n", 1)
                for block in raw.decode().strip().split("\n\n")
            )
        # Let Git decode the quoting of the config-based hooks.
        path = self.f.root / "hooks.config"
        path.write_bytes(raw)
        return {
            event: self.f.git(
                self.f.checkout,
                "config",
                "--file",
                str(path),
                "--get",
                f"hook.oss-sidecar-{event}.command",
            )
            .decode()
            .rstrip()
            + ' "$@"'
            for event in ("pre-commit", "commit-msg", "pre-merge-commit", "pre-push")
        }

    def hook(
        self,
        name,
        agent,
        event,
        fields,
        *,
        cwd=None,
        direct=False,
        initial=None,
        prepare=None,
        verify=None,
    ):
        f = self.f
        cwd = cwd or f.checkout
        state = f.store / ".state" / "sessions" / f"{agent}-bench.json"
        state.parent.mkdir(parents=True, exist_ok=True)
        shell = f.env["SHELL"] if agent == "codex" else "/bin/sh"
        commands = {
            impl: (
                [str(exe), "hook", agent, event]
                if direct
                else [shell, "-c", self.registered(impl, agent, event)]
            )
            for impl, exe in self.exes.items()
        }
        payload = (
            {}
            if fields is None
            else helpers.hook_payload(agent, str(cwd), "bench", **fields)
        )

        def reset():
            if initial is None:
                state.unlink(missing_ok=True)
            else:
                state.write_bytes(initial)
            if prepare:
                prepare()

        def check(stdout):
            if name.startswith("B1/") and not direct and agent != "antigravity":
                require(stdout == b"", (name, stdout[:200]))
                return
            out = json.loads(stdout)
            require(
                isinstance(out, dict)
                and b"hook failed" not in stdout
                and b"sidecar doctor" not in stdout,
                (name, stdout[:300]),
            )
            # A lock-only session can leave the newly created file empty.
            saved = json.loads(state.read_bytes() or b"{}") if state.is_file() else {}
            ok = verify(out, saved) if verify else out == {}
            require(ok, (name, stdout[:300], list(saved)))

        return Case(
            name, cwd, commands, json.dumps(payload).encode(), reset=reset, check=check
        )

    def unlinked(self):
        outside = self.f.root / "outside"
        outside.mkdir()
        for cwd, label, code in [
            (outside, "outside", 128),
            (self.f.checkout, "repo", 1),
        ]:
            prefix = f"B1/{label}/"
            yield Case(
                prefix + "git",
                cwd,
                {"git": ["git", "config", "--local", "--get", "oss-sidecar.store"]},
                code=code,
            )
            for agent, event, fields in [
                ("antigravity", "PreInvocation", {"invocationNum": 3}),
                ("antigravity", "PreInvocation", None),
                ("antigravity", "SessionStart", {}),
                ("claude", "SessionStart", {}),
                ("codex", "SessionStart", {}),
            ]:
                for direct in (False, True):
                    suffix = "direct" if direct else "shell"
                    if fields is None:
                        suffix += "-empty"
                    yield self.hook(
                        f"{prefix}{agent}/{event}/{suffix}",
                        agent,
                        event,
                        fields,
                        cwd=cwd,
                        direct=direct,
                    )

    def link(self, *, plain=False, large=False):
        f = self.f
        if plain:
            (f.store / ".sidecar/manifest.toml").write_text(helpers.HANDOFF_MANIFEST)
        (f.store / "config.md").write_text("# fixture\n" + "a" * 6989 + "\n")
        note = f.store / "handoff" / "topic.md"
        note.parent.mkdir()
        note.write_text(
            "branch: refs/heads/topic\nhead: "
            + f.git(f.checkout, "rev-parse", "HEAD").decode()
            + "\n## Next\n"
        )
        f.git(f.store, "add", "-A")
        f.git(f.store, "commit", "-qm", "instructions")
        f.run(f.store, [f.exe, "link", f.checkout])
        require((f.checkout / ".codex/config.toml").is_file(), "missing grant")
        if large:
            self.populate()

    def populate(self):
        f = self.f
        p = f.checkout
        for i in range(50):
            folder = p / str(i)
            folder.mkdir()
            for j in range(1000):
                if i or j:  # README.md is the first document.
                    (folder / f"{j}.{'md' if j < 100 else 'txt'}").write_text("x\n")
        f.git(p, "add", ".")
        f.git(p, "commit", "-qm", "large")
        for j in range(1, 5):
            (p / f"0/{j}.md").write_text("changed\n")
        require(len(f.git(p, "ls-files").splitlines()) == 50000, "file count")
        require(
            len(f.git(p, "ls-files", "*.md").splitlines()) == 5000, "document count"
        )
        require(
            len(f.git(p, "status", "--porcelain").splitlines()) == 4, "changed count"
        )

    def repair(self, agent):
        f = self.f
        wt = f.root / "fresh"

        def prepare():
            if wt.exists():
                f.git(f.checkout, "worktree", "remove", "--force", str(wt))
            f.git(f.checkout, "worktree", "add", "-q", "--detach", str(wt), "HEAD")
            require(not (wt / "GEMINI.md").is_symlink(), "already repaired")

        return self.hook(
            "B4/" + agent + "-repair",
            agent,
            "SessionStart",
            {},
            cwd=wt,
            prepare=prepare,
            verify=lambda out, _: (
                (wt / "GEMINI.md").is_symlink()
                and (wt / ".codex/config.toml").is_file()
                and context(agent, out)
            ),
        )

    def write(self, public):
        path = (
            self.f.checkout / "README.md"
            if public
            else self.f.store / "handoff" / "topic.md"
        )
        return self.hook(
            "B5/public" if public else "B5/handoff",
            "claude",
            "PostToolUse",
            write_fields(path),
            verify=lambda out, state: (
                str(path) in state.get("written", {})
                if public
                else "another branch" in str(out)
            ),
        )

    def stop(self, label):
        # Seed both implementations with the same reference session.
        f = self.f
        if label == "block":
            path = f.checkout / "README.md"
            event = "PostToolUse"
            fields = write_fields(path)
        else:
            event = "UserPromptSubmit"
            fields = {"prompt_id": "p1"}
        state = f.store / ".state/sessions/claude-bench.json"
        state.unlink(missing_ok=True)
        payload = helpers.hook_payload("claude", str(f.checkout), "bench", **fields)
        f.run(
            f.checkout,
            [f.exe, "hook", "claude", event],
            data=json.dumps(payload).encode(),
        )
        initial = state.read_bytes()

        def verify(out, saved):
            if label == "block":
                return (
                    out.get("decision") == "block"
                    and saved["written"][str(f.checkout / "README.md")].get("stop")
                    == "blocked"
                )
            return "decision" not in out and saved["turn_base"]["stopped"]

        return self.hook(
            "B6/" + label,
            "claude",
            "Stop",
            {"prompt_id": "p1", "stop_hook_active": False},
            initial=initial,
            verify=verify,
        )

    def linked(self, group):
        if group == "B2":
            yield self.hook(
                "B2/bash",
                "claude",
                "PostToolUse",
                {
                    "tool_name": "Bash",
                    "tool_input": {"command": "true"},
                    "tool_response": {},
                },
            )
            yield self.hook(
                "B2/codex",
                "codex",
                "PostToolUse",
                {"tool_name": "shell", "tool_input": {"command": "true"}},
            )
            yield self.hook(
                "B2/mid", "antigravity", "PreInvocation", {"invocationNum": 3}
            )
        elif group == "B3":
            yield self.turn("translations")
            yield self.hook(
                "B3/held",
                "antigravity",
                "PreInvocation",
                {"invocationNum": 3},
                initial=b'{"soon":["held-notice"]}',
                verify=lambda out, state: (
                    "held-notice" in str(out) and not state.get("soon")
                ),
            )
        elif group == "B4":
            for agent in ("claude", "codex"):
                yield self.hook(
                    "B4/" + agent,
                    agent,
                    "SessionStart",
                    {},
                    verify=lambda out, _, a=agent: context(a, out),
                )
                yield self.repair(agent)
        elif group == "B5":
            yield self.write(True)
            yield self.write(False)
        elif group == "B6":
            yield self.stop("clean")
            yield self.stop("block")

    def turn(self, label):
        return self.hook(
            "B3/" + label,
            "antigravity",
            "PreInvocation",
            {"invocationNum": 0},
            verify=lambda _, state: (
                bool(state) and ("turn_base" in state) == (label != "plain")
            ),
        )

    def guards(self, depths):
        f = self.f
        p = f.checkout

        def git(*args):
            return f.git(p, *args).decode().strip()

        def guard(label, event, args=(), **kwargs):
            commands = {
                impl: [
                    "/bin/sh",
                    "-c",
                    self.registered(impl, "git", event),
                    "guard",
                    *args,
                ]
                for impl in self.exes
            }
            return Case("B7/" + label, p, commands, **kwargs)

        head = git("rev-parse", "HEAD")
        git("update-ref", "refs/remotes/origin/main", head)
        (p / "change.txt").write_text("a small change\n")
        git("add", "change.txt")
        msg = p / ".git/COMMIT_EDITMSG"
        msg.write_text("fix: update fixture\n")
        topic = git("commit-tree", git("write-tree"), "-p", head, "-m", "topic")
        yield guard("pre-commit", "pre-commit")
        yield guard("commit-msg", "commit-msg", [str(msg)])
        yield guard("pre-merge-commit", "pre-merge-commit", merge=topic)
        if not depths:
            return
        stream = []
        for i in range(1, max(depths) + 1):
            data = f"line {i}\n"
            parent = f"from {head}\n" if i == 1 else ""
            stream.append(
                f"commit refs/heads/bench\ncommitter Fixture <test@example.invalid> {1700000000 + i} +0000\ndata 6\nchange\n{parent}M 100644 inline version.txt\ndata {len(data)}\n{data}\n"
            )
        f.run(p, ["git", "fast-import", "--quiet"], data="".join(stream).encode())
        for n in depths:
            tip = git("rev-parse", f"bench~{max(depths) - n}")
            require(
                int(git("rev-list", "--count", f"{head}..{tip}")) == n, "history length"
            )
            yield guard(
                f"push-{n}",
                "pre-push",
                ["origin", helpers.ORIGIN],
                data=f"refs/heads/bench {tip} refs/heads/main {head}\n".encode(),
            )


def write_fields(path):
    return {
        "tool_name": "Write",
        "tool_input": {"file_path": str(path), "content": path.read_text()},
        "prompt_id": "p1",
    }


def context(agent, out):
    text = out["hookSpecificOutput"]["additionalContext"]
    return "config.md" in text and (agent == "claude" or "a" * 6989 in text)
