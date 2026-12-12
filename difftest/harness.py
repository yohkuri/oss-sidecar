"""Rebuild each side of a comparison at the same absolute paths."""

import json
import os
import shlex
import subprocess
import sys
from pathlib import Path
from typing import TYPE_CHECKING

from difftest.normalize import tree

HERE = Path(__file__).resolve().parent

if TYPE_CHECKING:
    from tests import helpers as helpers
else:
    # An installed tests package can shadow the checkout's namespace directory.
    sys.path.insert(0, str(HERE.parent / "tests"))
    import helpers as helpers


class Fixture:
    def __init__(self, root: Path, *, git: str, seed: int | None, src: Path):
        self.root = root
        self.checkout = root / "checkout"
        self.store = root / "store"
        self.repos = [self.checkout, self.store]
        self.steps = {}
        home = root / "home"
        home.mkdir(parents=True)
        self.config = root / "gitconfig"
        self.config.write_text(
            "[init]\n defaultBranch = main\n[user]\n name = Test\n email = test@example.invalid\n"
        )
        tools = root / "bin"
        tools.mkdir()
        (tools / "git").symlink_to(Path(git).absolute())
        self.gh = helpers.FakeGh(str(tools))
        self.env = {
            "HOME": str(home),
            "PATH": f"{tools}:/usr/bin:/bin",
            "XDG_CONFIG_HOME": str(home / ".config"),
            "GIT_CONFIG_GLOBAL": str(self.config),
            "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_CEILING_DIRECTORIES": str(root),
            "GIT_AUTHOR_DATE": "2026-01-01T00:00:00Z",
            "GIT_COMMITTER_DATE": "2026-01-01T00:00:00Z",
            "GIT_ALLOW_PROTOCOL": "file",
            "LC_ALL": "C",
        }
        flags = "-I"
        if seed is not None:
            self.env["PYTHONHASHSEED"] = str(seed)
            flags = "-P"  # -I would ignore the seed. The environment is built above.
        self.exe = tools / "sidecar"
        self.flags = flags
        self.src = src.resolve()
        self.launcher()
        self.init(self.checkout, {"README.md": "# foo\n"})
        self.git(self.checkout, "remote", "add", "origin", helpers.ORIGIN)
        self.init(
            self.store,
            {
                ".sidecar/manifest.toml": helpers.HANDOFF_MANIFEST
                + helpers.TRANSLATIONS_SECTION,
                ".gitignore": helpers.SIDECAR_GITIGNORE,
                "config.md": "# instructions\n",
            },
        )

    def launcher(self, *failure):
        command = shlex.join(
            [
                sys.executable,
                self.flags,
                "-B",
                "-S",
                str(HERE / ("failpoints.py" if failure else "launch_ref.py")),
                str(self.src),
                *failure,
            ]
        )
        helpers.write_executable(str(self.exe), f'#!/bin/sh\nexec {command} "$@"\n')

    def run(self, cwd, args, data=b"", check=True):
        return subprocess.run(
            args,
            cwd=cwd,
            env=self.env,
            input=data,
            capture_output=True,
            check=check,
            timeout=30,
        )

    def git(self, cwd, *args):
        return self.run(cwd, ["git", *args]).stdout

    def init(self, cwd, files):
        cwd.mkdir()
        self.git(cwd, "init", "-q")
        for name, text in files.items():
            path = cwd / name
            path.parent.mkdir(exist_ok=True)
            path.write_text(text)
        self.git(cwd, "add", "-A")
        self.git(cwd, "commit", "-qm", "init")

    def snapshot(self):
        records = {}
        configs = {}
        git_dirs = set()
        for repo in self.repos:
            git_dir = Path(
                os.fsdecode(
                    self.git(repo, "rev-parse", "--absolute-git-dir").removesuffix(
                        b"\n"
                    )
                )
            )
            if not git_dir.is_relative_to(self.root):
                raise AssertionError(git_dir)
            git_dirs.add(git_dir)
            records[git_dir / "oss-sidecar" / "owned.json"] = repo
            configs[repo.name] = self.git(repo, "config", "--local", "-z", "--list")
        # Linked worktrees keep their records inside the main Git directory.
        entries = tree(self.root, records, git_dirs)
        # The launcher names the source under test, not part of the output.
        entries.pop("bin/sidecar")
        return {"config": configs, "files": entries, "gh": self.gh.calls()}

    def step(self, label, *args, cwd=None, data=b"", code=0, git=False):
        if label in self.steps:
            raise ValueError(label)
        proc = self.run(
            cwd or self.checkout, ["git" if git else self.exe, *args], data, check=False
        )
        if proc.returncode != code:
            raise AssertionError((label, proc.returncode, proc.stdout, proc.stderr))
        self.steps[label] = {
            "exit": proc.returncode,
            "stdout": proc.stdout,
            "stderr": proc.stderr,
            "state": self.snapshot(),
        }
        if args[0] == "hook":
            result = json.loads(proc.stdout)
            if not isinstance(result, dict):
                raise AssertionError(result)
            self.steps[label]["hook"] = result
        return proc.stdout

    def register_guard(self):
        setup = self.step("setup", "setup", "git", "--exe", str(self.exe))
        if setup.startswith(b"[hook "):
            with self.config.open("ab") as stream:
                stream.write(setup)
        else:
            hooks = self.root / "hooks"
            for block in setup.decode().strip().split("\n\n"):
                header, command = block.split("\n", 1)
                name = header.removeprefix("# ")
                if name not in {
                    "pre-commit",
                    "pre-merge-commit",
                    "commit-msg",
                    "pre-push",
                }:
                    raise AssertionError(header)
                helpers.write_executable(str(hooks / name), f"#!/bin/sh\n{command}\n")
            self.git(self.checkout, "config", "--global", "core.hooksPath", str(hooks))
