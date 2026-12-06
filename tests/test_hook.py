import io
import json
import os
import shlex
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import unittest
from dataclasses import replace
from pathlib import Path
from unittest import mock

from helpers import (
    HANDOFF_MANIFEST,
    MANIFEST,
    SRC,
    RepoTestCase,
    call_hook,
    git,
    handoff_note,
    hook_context,
    read,
    sh,
    write,
    write_executable,
    write_launcher,
)

from oss_sidecar import agents, cli, deadline, entry, hook, link, prelude, session_start
from oss_sidecar.agents import antigravity, claude, codex
from oss_sidecar.modules import handoff


class NoteNameTest(unittest.TestCase):
    def test_plain_names(self):
        self.assertEqual(handoff.note_name("refs/heads/main"), "main")
        self.assertEqual(
            handoff.note_name("refs/heads/feature/login"), "feature%2Flogin"
        )

    def test_other_names_take_a_digest(self):
        # The example in docs/design.md.
        self.assertEqual(
            handoff.note_name("refs/heads/Feature/Login"),
            "_eature_ogin+4d5585f571b4ae18",
        )
        self.assertRegex(handoff.note_name("refs/heads/café"), r"^caf_\+[0-9a-f]{16}$")

    def test_long_names_are_cut(self):
        name = handoff.note_name("refs/heads/" + "a/" * 40 + "b")
        short, digest = name.split("+")
        self.assertEqual(len(short), handoff.KEEP)
        self.assertEqual(len(digest), 16)
        self.assertEqual(handoff.note_name("refs/heads/" + "a" * 100), "a" * 100)

    def test_compare(self):
        ref, head = "refs/heads/main", "a" * 40
        self.assertEqual(handoff.compare(None, ref, head), handoff.MISSING)
        self.assertEqual(
            handoff.compare({"branch": ref, "head": head}, ref, head), handoff.FRESH
        )
        self.assertEqual(
            handoff.compare({"branch": ref, "head": "b" * 40}, ref, head), handoff.STALE
        )
        self.assertEqual(
            handoff.compare({"branch": "refs/heads/x", "head": head}, ref, head),
            handoff.STALE,
        )
        self.assertEqual(handoff.compare({}, ref, head), handoff.STALE)
        self.assertEqual(
            handoff.compare({"branch": ref, "head": "unborn"}, ref, None),
            handoff.UNKNOWN,
        )
        self.assertEqual(
            handoff.compare({"branch": ref, "head": head}, ref, None), handoff.STALE
        )


class BranchTest(RepoTestCase):
    def setUp(self):
        super().setUp()
        self.repo = self.make_checkout()

    def test_branch_and_detached(self):
        self.assertEqual(handoff.current_branch(self.repo), "refs/heads/main")
        git(self.repo, "checkout", "-q", "--detach")
        self.assertIsNone(handoff.current_branch(self.repo))

    def test_rebase_and_bisect_name_the_branch(self):
        git(self.repo, "checkout", "-q", "--detach")
        git_dir = os.path.join(self.repo, ".git")
        write(os.path.join(git_dir, "BISECT_START"), "main\n")
        self.assertEqual(handoff.current_branch(self.repo), "refs/heads/main")
        write(
            os.path.join(git_dir, "BISECT_START"),
            git(self.repo, "rev-parse", "HEAD") + "\n",
        )
        self.assertIsNone(handoff.current_branch(self.repo))
        write(os.path.join(git_dir, "rebase-merge", "head-name"), "refs/heads/topic\n")
        self.assertEqual(handoff.current_branch(self.repo), "refs/heads/topic")

    def test_bisect_from_a_commit_is_detached_even_with_a_branch_of_that_name(self):
        head = git(self.repo, "rev-parse", "HEAD")
        git(self.repo, "branch", head)
        git(self.repo, "checkout", "-q", "--detach")
        write(os.path.join(self.repo, ".git", "BISECT_START"), head + "\n")
        self.assertIsNone(handoff.current_branch(self.repo))

    def test_refs_keep_unusual_characters(self):
        ref = "refs/heads/topic\u00a0"
        git(self.repo, "checkout", "-q", "-b", ref.removeprefix("refs/heads/"))
        self.assertEqual(handoff.current_branch(self.repo), ref)
        path = os.path.join(self.work, "note.md")
        odd = "refs/heads/a\u2028b"
        write(path, f"branch: {odd}\r\nhead: unborn\n")
        self.assertEqual(handoff.read_header(path), {"branch": odd, "head": "unborn"})

    def test_unborn(self):
        path = os.path.join(self.work, "empty")
        os.makedirs(path)
        git(path, "init", "-q")
        self.assertEqual(handoff.current_branch(path), "refs/heads/main")
        self.assertIsNone(handoff.head_commit(path))


class HookTest(RepoTestCase):
    def setUp(self):
        super().setUp()
        self.checkout, self.store = self.make_linked(HANDOFF_MANIFEST)
        self.note = os.path.join(self.store, "handoff", "main.md")

    def call(
        self, agent="claude", event="SessionStart", payload=None, env=None, cwd=None
    ):
        cwd = cwd or self.checkout
        if payload is None:
            payload = (
                {"cwd": cwd, "workspacePaths": [cwd]}
                if agent == "antigravity"
                else {"cwd": cwd}
            )
        return call_hook(agent, event, payload, cwd, env)

    def context(self, out):
        return hook_context(out)

    def write_note(self, head):
        write(self.note, handoff_note("refs/heads/main", head, "## Next\n"))

    def test_session_start_points_at_config_and_note(self):
        self.write_note(git(self.checkout, "rev-parse", "HEAD"))
        out = self.call()
        self.assertEqual(out["hookSpecificOutput"]["hookEventName"], "SessionStart")
        self.assertEqual(
            self.context(out),
            [
                session_start.POINTER.format(
                    config=os.path.join(self.store, "config.md")
                ),
                f"The handoff note for this branch is {self.note} (fresh).",
            ],
        )
        # config.md is committed, so there is nothing to review.
        self.assertNotIn("systemMessage", out)

    def test_note_verdicts(self):
        self.assertIn(f"{self.note} (missing).", self.context(self.call())[1])
        self.write_note("0" * 40)
        self.assertIn("(stale).", self.context(self.call())[1])

    def test_unreadable_note_path(self):
        # `handoff` is a file, so no note can exist there: missing, not a failure.
        write(os.path.join(self.store, "handoff"), "")
        out = self.call()
        self.assertIn(f"{self.note} (missing).", self.context(out)[1])
        self.assertNotIn("hook failed", out.get("systemMessage", ""))
        os.unlink(os.path.join(self.store, "handoff"))
        # A directory in the note's place cannot be read: freshness unknown, not a failure.
        os.makedirs(self.note)
        out = self.call()
        self.assertIn(f"{self.note} (unknown).", self.context(out)[1])
        self.assertNotIn("hook failed", out.get("systemMessage", ""))

    def test_relative_link_does_not_check_out(self):
        git(
            self.checkout,
            "config",
            "--local",
            "oss-sidecar.store",
            os.path.relpath(self.store, self.checkout),
        )
        out = self.call()
        self.assertEqual(list(out), ["systemMessage"])
        self.assertIn("does not check out", out["systemMessage"])

    def test_detached_head(self):
        git(self.checkout, "checkout", "-q", "--detach")
        self.assertEqual(self.context(self.call())[1], session_start.DETACHED)

    def test_without_handoff_module_only_the_pointer(self):
        write(os.path.join(self.store, ".sidecar", "manifest.toml"), MANIFEST)
        git(self.store, "commit", "-qam", "no handoff")
        self.assertEqual(len(self.context(self.call())), 1)

    def test_invalid_module_is_off_not_a_failure(self):
        write(
            os.path.join(self.store, ".sidecar", "manifest.toml"),
            MANIFEST + "\n[handoff]\nsections = []\n",
        )
        out = self.call()
        self.assertEqual(len(self.context(out)), 1)
        self.assertIn("manifest.toml; review them", out["systemMessage"])

    def inlined(self):
        config = os.path.join(self.store, "config.md")
        return (
            f"# AGENTS.md instructions for {self.checkout}\n\n<INSTRUCTIONS>\n{read(config)}\n</INSTRUCTIONS>\n"
            f"These are the user's own instructions for this project, from {config} in a private sidecar, "
            "as read at session start. If that file changes, read it again."
        )

    def codex_context(self):
        return self.call("codex")["hookSpecificOutput"]["additionalContext"]

    def test_codex_gets_config_content_wrapped_and_the_grant(self):
        self.assertEqual(
            self.codex_context(),
            "\n".join(
                [
                    self.inlined(),
                    f"The handoff note for this branch is {self.note} (missing).",
                    codex.GRANT,
                ]
            ),
        )

    def test_codex_gets_the_pointer_when_config_bytes_cannot_go_inline(self):
        config = Path(self.store) / "config.md"
        pointer = session_start.POINTER.format(config=config)
        cases = {
            "too long": b"x" * (codex.INLINE_LIMIT + 1),
            "not UTF-8": b"# \xff\n",
            "closing tag": b"a </INSTRUCTIONS> b\n",
        }
        for name, data in cases.items():
            with self.subTest(name):
                config.write_bytes(data)
                self.assertEqual(self.codex_context().splitlines()[0], pointer)
        config.write_bytes(b"x" * codex.INLINE_LIMIT)
        self.assertTrue(
            self.codex_context().startswith("# AGENTS.md instructions for ")
        )
        # The limit counts bytes, not characters: each of these takes three.
        wide = "\u3042" * (codex.INLINE_LIMIT // 3)
        config.write_text(wide, encoding="utf-8")
        self.assertTrue(
            self.codex_context().startswith("# AGENTS.md instructions for ")
        )
        config.write_text(wide + "x", encoding="utf-8")
        self.assertEqual(self.codex_context().splitlines()[0], pointer)

    def test_codex_gets_the_pointer_without_a_regular_config_file(self):
        config = Path(self.store) / "config.md"
        pointer = session_start.POINTER.format(config=config)
        config.unlink()
        self.assertEqual(self.codex_context().splitlines()[0], pointer)
        other = Path(self.work) / "other.md"
        other.write_text("# elsewhere\n")
        config.symlink_to(other)
        self.assertEqual(self.codex_context().splitlines()[0], pointer)
        config.unlink()
        config.mkdir()
        self.assertEqual(self.codex_context().splitlines()[0], pointer)

    def test_codex_context_stays_within_the_limit(self):
        unknown = "\n".join(
            [
                self.inlined(),
                f"The handoff note for this branch is {self.note} (unknown).",
                codex.GRANT,
            ]
        )
        limit = len(unknown.encode())
        with mock.patch.object(codex, "CONTEXT_LIMIT", limit):
            self.assertTrue(
                self.codex_context().startswith("# AGENTS.md instructions for ")
            )
            # Out of time while reading the note's freshness: the line still says unknown.
            with mock.patch.object(handoff, "verdict", side_effect=deadline.Expired()):
                out = self.call("codex")
            self.assertEqual(out["hookSpecificOutput"]["additionalContext"], unknown)
        with mock.patch.object(codex, "CONTEXT_LIMIT", limit - 1):
            lines = self.codex_context().splitlines()
        self.assertEqual(
            lines[0],
            session_start.POINTER.format(config=os.path.join(self.store, "config.md")),
        )
        self.assertEqual(
            lines[1:],
            [
                f"The handoff note for this branch is {self.note} (missing).",
                codex.GRANT,
            ],
        )

    def test_codex_keeps_the_pointer_when_reading_config_runs_out_of_time(self):
        with mock.patch.object(codex, "read_inline", side_effect=deadline.Expired()):
            out = self.call("codex")
        self.assertEqual(
            self.context(out),
            [
                session_start.POINTER.format(
                    config=os.path.join(self.store, "config.md")
                ),
                f"The handoff note for this branch is {self.note} (unknown).",
                codex.GRANT,
            ],
        )

    def test_codex_keeps_the_pointer_for_a_checkout_path_that_is_not_utf8(self):
        config = os.path.join(self.store, "config.md")
        target = link.resolve_existing(self.store, self.checkout)
        with mock.patch.object(
            link,
            "resolve_existing",
            return_value=replace(target, checkout=target.checkout + "\udcff"),
        ):
            self.assertEqual(
                self.codex_context().splitlines()[0],
                session_start.POINTER.format(config=config),
            )

    def test_codex_warns_for_a_sidecar_path_that_is_not_utf8(self):
        target = link.resolve_existing(self.store, self.checkout)
        with mock.patch.object(
            link,
            "resolve_existing",
            return_value=replace(target, store=target.store + "\udcff"),
        ):
            out = self.call("codex")
        self.assertNotIn("hookSpecificOutput", out)
        self.assertIn(hook.NOT_UTF8, out["systemMessage"])

    def test_antigravity_gets_the_pointer_only_without_its_gemini(self):
        out = self.call("antigravity")
        [text] = [step["systemMessage"]["systemMessage"] for step in out["injectSteps"]]
        self.assertEqual(
            text.splitlines(),
            [f"The handoff note for this branch is {self.note} (missing)."],
        )
        os.unlink(os.path.join(self.checkout, "GEMINI.md"))
        text = self.call("antigravity")["injectSteps"][0]["systemMessage"][
            "systemMessage"
        ]
        self.assertTrue(
            text.startswith("This checkout is linked to a private sidecar.")
        )

    def test_antigravity_uses_the_payload_not_its_cwd(self):
        out = self.call("antigravity", payload={"cwd": self.checkout}, cwd=self.home)
        self.assertIn("injectSteps", out)
        self.assertEqual(
            self.call(
                "antigravity", payload={"cwd": self.home, "workspacePaths": [self.home]}
            ),
            {},
        )

    def test_claude_falls_back_to_the_project_dir(self):
        out = self.call(
            payload={"cwd": self.home},
            env={"CLAUDE_PROJECT_DIR": self.checkout},
            cwd=self.home,
        )
        self.assertIn("hookSpecificOutput", out)
        self.assertEqual(self.call(payload={"cwd": self.home}, cwd=self.home), {})

    def test_claude_prefers_a_linked_cwd(self):
        other = self.make_checkout("bar", remote="https://github.com/example/bar.git")
        other_store = self.make_sidecar(
            "bar-local", manifest=MANIFEST.replace("example/foo", "example/bar")
        )
        link.run(other, other_store, interactive=False)
        out = self.call(
            payload={"cwd": self.checkout}, env={"CLAUDE_PROJECT_DIR": other}
        )
        self.assertIn(self.store + os.sep, self.context(out)[0])
        out = self.call(
            payload={"cwd": self.home}, env={"CLAUDE_PROJECT_DIR": other}, cwd=self.home
        )
        self.assertIn(other_store + os.sep, self.context(out)[0])

    def test_inherited_git_variables_do_not_choose_the_repository(self):
        plain = self.make_checkout("bar")
        linked = {
            "GIT_DIR": os.path.join(self.checkout, ".git"),
            "GIT_WORK_TREE": self.checkout,
        }
        with mock.patch.dict(os.environ, linked):
            self.assertEqual(self.call(cwd=plain), {})

    def test_unlinked_and_other_events_return_nothing(self):
        plain = self.make_checkout("bar")
        self.assertEqual(self.call(cwd=plain), {})
        for event in ("UserPromptSubmit", "PostToolUse", "Stop"):
            self.assertEqual(self.call(event=event), {})

    def test_bad_input_returns_nothing(self):
        self.assertEqual(self.call(payload=b"not json"), {})
        self.assertEqual(self.call(payload=b"[1]"), {})
        self.assertEqual(self.call(agent="nobody"), {})

    def test_failed_check_gives_a_notice_and_no_context(self):
        git(
            self.checkout,
            "remote",
            "set-url",
            "origin",
            "https://github.com/example/other.git",
        )
        out = self.call()
        self.assertEqual(list(out), ["systemMessage"])
        self.assertIn("sidecar doctor", out["systemMessage"])
        # Antigravity has no notice channel at SessionStart.
        self.assertEqual(self.call("antigravity"), {})

    def test_unverified_link_is_reported(self):
        moved = os.path.join(self.work, "moved-local")
        os.rename(self.store, moved)
        git(self.checkout, "config", "--local", "oss-sidecar.store", moved)
        out = self.call()
        self.assertIn(os.path.join(moved, "config.md"), self.context(out)[0])
        self.assertIn("has not verified", out["systemMessage"])

    def test_uncommitted_config_is_reported(self):
        write(os.path.join(self.store, "config.md"), "# changed\n")
        self.assertIn("uncommitted changes to config.md;", self.call()["systemMessage"])

    def test_newer_manifest_keeps_the_note_with_unknown_freshness(self):
        self.write_note(git(self.checkout, "rev-parse", "HEAD"))
        write(
            os.path.join(self.store, ".sidecar", "manifest.toml"),
            HANDOFF_MANIFEST.replace("version = 1", "version = 2"),
        )
        git(self.store, "commit", "-qam", "newer")
        self.assertEqual(
            self.context(self.call())[1],
            f"The handoff note for this branch is {self.note} (unknown).",
        )

    def test_uncommitted_check_starts_no_fsmonitor(self):
        marker = os.path.join(self.work, "fsmonitor-ran")
        script = os.path.join(self.work, "fsmonitor.sh")
        write_executable(script, f"#!/bin/sh\ntouch {shlex.quote(marker)}\nexit 1\n")
        git(self.store, "config", "core.fsmonitor", script)
        self.call()
        self.assertFalse(os.path.exists(marker))

    def test_slow_branch_lookup_keeps_the_pointer_and_grant(self):
        with mock.patch.object(
            handoff, "current_branch", side_effect=deadline.Expired()
        ):
            out = self.call("codex")
        self.assertEqual(
            self.context(out),
            [
                session_start.POINTER.format(
                    config=os.path.join(self.store, "config.md")
                ),
                codex.GRANT,
            ],
        )
        self.assertIn("ran out of time", out["systemMessage"])

    def test_path_that_is_not_utf8_points_nowhere(self):
        call = hook._Call(claude, "SessionStart")
        call.linked, call.prepared = True, True
        call.context.append("see /tmp/\udcff/config.md")
        out = call.output("GitError: bad /tmp/\udcff")
        self.assertNotIn("hookSpecificOutput", out)
        self.assertIn(hook.NOT_UTF8, out["systemMessage"])
        self.assertIn("\\udcff", out["systemMessage"])
        json.dumps(out, ensure_ascii=False).encode("utf-8")

    def test_deadline_keeps_the_prepared_context(self):
        self.write_note(git(self.checkout, "rev-parse", "HEAD"))

        with mock.patch.object(handoff, "verdict", side_effect=deadline.Expired()):
            out = self.call()
        self.assertIn("(unknown).", self.context(out)[1])
        self.assertIn("ran out of time", out["systemMessage"])

    def test_error_before_the_pointer_is_a_notice_and_a_log(self):
        with mock.patch.object(
            antigravity, "wants_pointer", side_effect=OSError("boom")
        ):
            out = self.call("antigravity")
        self.assertEqual(out, {})
        log = read(os.path.join(self.store, hook.ERROR_LOG))
        self.assertRegex(log, r"antigravity SessionStart: OSError: boom\n$")

    def test_state_names_agree(self):
        from oss_sidecar import connection

        self.assertEqual(hook.STATE, connection.STATE)

    def test_log_keeps_one_failure_per_line(self):
        with mock.patch.object(
            antigravity, "wants_pointer", side_effect=OSError("first\nsecond")
        ):
            self.call("antigravity")
        log = read(os.path.join(self.store, hook.ERROR_LOG))
        self.assertEqual(log.count("\n"), 1)
        self.assertTrue(log.endswith("OSError: first\\nsecond\n"))

    def test_log_does_not_follow_a_symlink(self):
        readme = os.path.join(self.checkout, "README.md")
        os.makedirs(os.path.join(self.store, hook.STATE))
        os.symlink(readme, os.path.join(self.store, hook.ERROR_LOG))
        with mock.patch.object(
            session_start, "uncommitted", side_effect=OSError("boom")
        ):
            out = self.call()
        self.assertIn("OSError: boom", out["systemMessage"])
        self.assertEqual(read(readme), "# foo\n")

    def test_logging_past_the_deadline_leaves_nothing_armed(self):
        def expire(*args):
            deadline.STARTED -= hook.budget(
                "SessionStart"
            )  # arming for the log now raises at once
            raise deadline.Expired()

        with mock.patch.object(handoff, "verdict", expire):
            out = self.call()
        self.assertIn("ran out of time", out["systemMessage"])
        self.assertEqual(deadline.remaining(), float("inf"))

    def test_no_log_where_state_is_not_ignored(self):
        write(os.path.join(self.store, ".gitignore"), "translations/\n")
        git(self.store, "commit", "-qam", "track state")
        with mock.patch.object(
            session_start, "uncommitted", side_effect=OSError("boom")
        ):
            out = self.call()
        self.assertIn("OSError: boom", out["systemMessage"])
        self.assertFalse(os.path.exists(os.path.join(self.store, hook.STATE)))


class EntrypointTest(unittest.TestCase):
    def main(self, argv):
        stdout = io.BytesIO()
        code = hook.main(argv, stdin=io.BytesIO(b"{}"), stdout=stdout)
        return code, stdout.getvalue()

    def test_bad_arguments_still_exit_zero_with_one_object(self):
        self.assertEqual(self.main([]), (0, b"{}\n"))
        self.assertEqual(self.main(["nobody", "Stop"]), (0, b"{}\n"))

    def test_python_m_cli_routes_hook_before_argparse(self):
        proc = sh(
            [sys.executable, "-m", "oss_sidecar.cli", "hook", "nobody", "Stop"],
            os.getcwd(),
            check=False,
            input=b"{}",
            env={**os.environ, "PYTHONPATH": SRC},
        )
        self.assertEqual((proc.returncode, proc.stdout), (0, b"{}\n"))

    def test_closed_reader_still_exits_zero(self):
        class Closed(io.BytesIO):
            def write(self, data):
                raise BrokenPipeError()

        self.assertEqual(
            hook.main(["nobody", "Stop"], stdin=io.BytesIO(b"{}"), stdout=Closed()), 0
        )

    def test_entry_routes_hook_before_argparse(self):
        with mock.patch.object(hook, "main", return_value=0) as main:
            self.assertEqual(entry.main(["hook", "--bogus"]), 0)
        main.assert_called_once_with(["--bogus"])

    def test_hook_path_imports_only_light_modules(self):
        code = "import json, sys; from oss_sidecar import entry, hook; print(json.dumps([m for m in sys.modules if m.startswith('oss_sidecar')]))"
        out = sh(
            [sys.executable, "-c", code],
            os.getcwd(),
            env={**os.environ, "PYTHONPATH": SRC},
        )
        loaded = set(json.loads(out.stdout))
        self.assertFalse(
            loaded & {"oss_sidecar.link", "oss_sidecar.git", "oss_sidecar.cli"}, loaded
        )

    def test_stray_prints_go_to_stderr(self):
        def noisy(*args, **kwargs):
            print("noise")
            return {}

        stdout = io.BytesIO()
        with (
            mock.patch.object(hook, "run", noisy),
            mock.patch("sys.stderr", io.StringIO()) as err,
        ):
            hook.main(["claude", "Stop"], stdin=io.BytesIO(b"{}"), stdout=stdout)
        self.assertEqual(stdout.getvalue(), b"{}\n")
        self.assertEqual(err.getvalue(), "noise\n")


class DeadlineTest(unittest.TestCase):
    def tearDown(self):
        deadline.stop()

    def test_children_are_killed_at_the_deadline(self):
        pidfile = os.path.join(self.enterContext(tempfile.TemporaryDirectory()), "pid")
        deadline.start(time.monotonic() - deadline.STARTED + 0.5)
        began = time.monotonic()
        with self.assertRaises(deadline.Expired):
            deadline.run(["sh", "-c", 'sleep 30 & echo $! > "$1"; wait', "sh", pidfile])
        self.assertLess(time.monotonic() - began, 5)
        with open(pidfile) as f:
            grandchild = int(f.read())
        time.sleep(0.1)
        with self.assertRaises(ProcessLookupError):
            os.kill(grandchild, 0)

    def test_deadline_inside_popen_still_kills_the_child(self):
        real = subprocess.Popen
        spawned = []

        def popen(*args, **kwargs):
            proc = real(*args, **kwargs)
            spawned.append(proc)
            deadline._fire(
                signal.SIGALRM, None
            )  # as if the alarm came before Popen returned
            return proc

        deadline.start(time.monotonic() - deadline.STARTED + 30)
        with (
            mock.patch.object(subprocess, "Popen", popen),
            self.assertRaises(deadline.Expired),
        ):
            deadline.run(["sleep", "30"])
        self.assertIsNotNone(spawned[0].poll())

    def test_deadline_during_the_grace_still_sends_sigkill(self):
        # The child ignores SIGTERM; the deadline passes while kill_group waits out the grace.
        deadline.start(time.monotonic() - deadline.STARTED + 0.3)
        spawned = []
        real = subprocess.Popen

        def popen(*args, **kwargs):
            spawned.append(real(*args, **kwargs))
            return spawned[-1]

        with (
            mock.patch.object(subprocess, "Popen", popen),
            mock.patch.object(deadline, "GRACE", 0.5),
        ):
            with self.assertRaises(deadline.Expired):
                deadline.run(["sh", "-c", "trap '' TERM; sleep 30"], timeout=0.1)
        self.assertEqual(spawned[0].poll(), -signal.SIGKILL)

    def test_started_late_expires_at_once(self):
        with self.assertRaises(deadline.Expired):
            deadline.start(0)

    def test_unarmed_run_just_runs(self):
        self.assertEqual(deadline.run(["sh", "-c", "echo hi"]).stdout, b"hi\n")
        self.assertEqual(deadline.remaining(), float("inf"))

    def test_an_unarmed_timeout_kills_the_whole_group(self):
        pidfile = os.path.join(self.enterContext(tempfile.TemporaryDirectory()), "pid")
        with self.assertRaises(subprocess.TimeoutExpired):
            deadline.run(
                ["sh", "-c", 'sleep 30 & echo $! > "$1"; wait', "sh", pidfile],
                timeout=0.5,
            )
        with open(pidfile) as f:
            grandchild = int(f.read())
        time.sleep(0.1)
        with self.assertRaises(ProcessLookupError):
            os.kill(grandchild, 0)
        self.assertEqual(
            deadline.run(["sh", "-c", "echo hi"], timeout=5).stdout, b"hi\n"
        )


class SetupTest(RepoTestCase):
    def setUp(self):
        super().setUp()
        self.exe = os.path.join(self.home, ".local", "bin", "sidecar")
        write_executable(self.exe, "#!/bin/sh\n")

    def setup(self, agent, exe=None):
        stdout = io.StringIO()
        with mock.patch("sys.stdout", stdout):
            self.assertEqual(cli.main(["setup", agent, "--exe", exe or self.exe]), 0)
        return json.loads(stdout.getvalue())

    def test_claude(self):
        hooks = self.setup("claude")["hooks"]
        self.assertEqual(list(hooks), list(claude.EVENTS))
        [group] = hooks["PostToolUse"]
        self.assertEqual(group["matcher"], "Write|Edit|Bash")
        self.assertNotIn("matcher", hooks["SessionStart"][0])
        [handler] = hooks["SessionStart"][0]["hooks"]
        self.assertEqual(handler["timeout"], 7)
        self.assertTrue(
            handler["command"].endswith(
                '; [ -x "$HOME"/.local/bin/sidecar ] || exit 0; exec "$HOME"/.local/bin/sidecar hook claude SessionStart'
            )
        )
        self.assertEqual(hooks["Stop"][0]["hooks"][0]["timeout"], 7)
        self.assertEqual(hooks["UserPromptSubmit"][0]["hooks"][0]["timeout"], 4)

    def test_codex(self):
        hooks = self.setup("codex")["hooks"]
        self.assertEqual(list(hooks), list(codex.EVENTS))
        self.assertTrue(
            all("matcher" not in e for entries in hooks.values() for e in entries)
        )

    def test_antigravity(self):
        named = self.setup("antigravity")[antigravity.ENTRY]
        self.assertEqual(list(named), list(antigravity.EVENTS))
        self.assertEqual(named["PostToolUse"][0]["matcher"], "*")
        self.assertEqual(named["PreInvocation"][0]["timeout"], 4)
        self.assertEqual(
            named["SessionStart"][0]["command"],
            '[ -x "$HOME"/.local/bin/sidecar ] || exit 0; exec "$HOME"/.local/bin/sidecar hook antigravity SessionStart',
        )

    def test_no_executable(self):
        with (
            mock.patch("oss_sidecar.cli.shutil.which", return_value=None),
            mock.patch("sys.stderr", io.StringIO()) as err,
        ):
            self.assertEqual(cli.main(["setup", "codex"]), 2)
        self.assertIn("pass --exe", err.getvalue())

    def test_exe_must_be_an_executable_file(self):
        for exe in (os.path.join(self.home, "sidecr"), "sidecr"):
            with mock.patch("sys.stderr", io.StringIO()) as err:
                self.assertEqual(cli.main(["setup", "codex", "--exe", exe]), 2)
            self.assertIn("sidecr", err.getvalue())
        with mock.patch("oss_sidecar.cli.shutil.which", return_value=self.exe):
            # A bare name is looked up on PATH.
            command = self.setup("codex", "sidecar")["hooks"]["Stop"][0]["hooks"][0][
                "command"
            ]
            self.assertIn(f"exec {prelude.word(self.exe)} hook", command)

    def test_timeout_rounds_a_fractional_budget_up(self):
        with mock.patch.dict(agents.BUDGETS, {"SessionStart": 4.2}):
            self.assertEqual(agents.timeout("SessionStart"), 7)

    def test_word(self):
        self.assertEqual(
            prelude.word(os.path.join(self.home, "my bin", "sidecar")),
            "\"$HOME\"/'my bin/sidecar'",
        )
        self.assertEqual(prelude.word("/opt/bin/sidecar"), "/opt/bin/sidecar")
        self.assertEqual(prelude.word(self.home + "x/sidecar"), f"{self.home}x/sidecar")


class EndToEndTest(RepoTestCase):
    """The registered command, run through a shell, as an agent would."""

    def setUp(self):
        super().setUp()
        self.checkout = self.make_checkout()
        self.store = self.make_sidecar(manifest=HANDOFF_MANIFEST)
        link.run(None, self.store, interactive=False)
        self.exe = os.path.join(self.tmp, "bin", "sidecar")
        write_launcher(self.exe)

    def session_start(self, shell):
        command = prelude.agent("codex", "SessionStart", self.exe)
        payload = json.dumps(
            {
                "cwd": self.checkout,
                "hook_event_name": "SessionStart",
                "source": "startup",
            }
        ).encode()
        # An inherited GIT_DIR names an unlinked repository; the lookup ignores it.
        plain = self.make_checkout("bar")
        env = {**os.environ, "GIT_DIR": os.path.join(plain, ".git")}
        proc = sh([shell, "-c", command], self.checkout, input=payload, env=env)
        self.assertEqual(proc.stderr, b"")
        out = json.loads(proc.stdout)
        self.assertIn(
            os.path.join(self.store, "config.md"),
            out["hookSpecificOutput"]["additionalContext"],
        )

    def test_codex_session_start(self):
        self.session_start("/bin/sh")

    @unittest.skipUnless(shutil.which("fish"), "fish is not installed")
    def test_codex_session_start_under_fish(self):
        # Codex runs the command through $SHELL.
        self.session_start(shutil.which("fish"))

    def test_a_missing_executable_exits_zero(self):
        plain = os.path.join(self.tmp, "bin", "plain")
        write(plain, "#!/bin/sh\n")
        for exe in (plain, os.path.join(self.tmp, "bin", "missing")):
            command = prelude.agent("codex", "Stop", exe)
            proc = sh(
                ["/bin/sh", "-c", command], self.checkout, check=False, input=b"{}"
            )
            self.assertEqual((proc.returncode, proc.stdout), (0, b""), exe)

    def test_the_tool_replaces_the_shell(self):
        # The agent's timeout kills the process it started; that must be the tool, not a shell around it.
        pidfile = os.path.join(self.tmp, "pid")
        write_executable(
            self.exe, f"#!/bin/sh\necho $$ > {shlex.quote(pidfile)}\nexec sleep 30\n"
        )
        command = prelude.agent("codex", "Stop", self.exe)
        proc = subprocess.Popen(
            ["/bin/sh", "-c", command], cwd=self.checkout, stdin=subprocess.DEVNULL
        )
        self.addCleanup(proc.wait)
        self.addCleanup(proc.kill)
        for _ in range(100):
            if os.path.exists(pidfile) and read(pidfile).strip():
                break
            time.sleep(0.05)
        self.assertEqual(int(read(pidfile)), proc.pid)


if __name__ == "__main__":
    unittest.main()
