import json
import os
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from unittest import mock

from helpers import (
    HANDOFF_MANIFEST,
    MANIFEST,
    SRC,
    TRANSLATIONS_SECTION,
    RepoTestCase,
    call_hook,
    git,
    handoff_note,
    hook_context,
    hook_payload,
    present,
    read,
    run_cli,
    sh,
    write,
)

from oss_sidecar import deadline, events, session, session_start, translation_hooks
from oss_sidecar import git as gitmod
from oss_sidecar.agents import codex
from oss_sidecar.modules import handoff
from oss_sidecar.modules import translations as tr
from oss_sidecar.ownership import sha256


class SessionFileTest(unittest.TestCase):
    def setUp(self):
        self.store = os.path.realpath(
            self.enterContext(tempfile.TemporaryDirectory(prefix="oss-sidecar-test-"))
        )
        self.path = os.path.join(self.store, ".state", "sessions", "claude-s1.json")

    def test_round_trip_and_names(self):
        with session.update(self.store, "claude", "s1") as state:
            state["x"] = 1
        with open(self.path) as f:
            self.assertEqual(json.load(f), {"x": 1})
        self.assertEqual(session.peek(self.store, "claude", "s1"), {"x": 1})
        self.assertIsNone(session.peek(self.store, "claude", "s2"))
        self.assertEqual(os.listdir(os.path.dirname(self.path)), ["claude-s1.json"])
        for bad in ("../x", "", "a b", None, 3, "x" * 129):
            self.assertIsNone(session.file_name("claude", bad))
            with (
                self.assertRaises(ValueError),
                session.update(self.store, "claude", bad),
            ):
                self.fail("entered the block")

    def test_unchanged_state_is_not_rewritten(self):
        with session.update(self.store, "claude", "s1") as state:
            state["x"] = 1
        before = os.stat(self.path).st_ino
        with session.update(self.store, "claude", "s1") as state:
            pass
        self.assertEqual(os.stat(self.path).st_ino, before)

    def test_an_oversized_update_keeps_the_previous_state(self):
        with session.update(self.store, "claude", "s1") as state:
            state["x"] = 1
        with (
            self.assertRaisesRegex(OSError, "session state exceeds"),
            session.update(self.store, "claude", "s1") as state,
        ):
            state["x"] = "x" * session.MAX_BYTES
        self.assertEqual(session.peek(self.store, "claude", "s1"), {"x": 1})

    def test_a_file_that_is_no_object_starts_over(self):
        os.makedirs(os.path.dirname(self.path))
        for content in (b"[1]", b"not json", b"\xff", b" " * (session.MAX_BYTES + 1)):
            with open(self.path, "wb") as f:
                f.write(content)
            with session.update(self.store, "claude", "s1") as state:
                self.assertEqual(state, {})

    def test_nesting_too_deep_starts_over(self):
        write(self.path, "[" * 100000)
        with session.update(self.store, "claude", "s1") as state:
            self.assertEqual(state, {})

    def test_an_error_saves_nothing(self):
        with (
            self.assertRaises(RuntimeError),
            session.update(self.store, "claude", "s1") as state,
        ):
            state["x"] = 1
            raise RuntimeError
        self.assertEqual(session.peek(self.store, "claude", "s1"), {})
        self.assertEqual(os.listdir(os.path.dirname(self.path)), ["claude-s1.json"])

    def test_symlinks_are_not_followed(self):
        outside = os.path.join(self.store, "outside.json")
        write(outside, "{}")
        os.makedirs(os.path.dirname(self.path))
        os.symlink(outside, self.path)
        with (
            self.assertRaises(OSError),
            session.update(self.store, "claude", "s1"),
        ):
            pass
        self.assertIsNone(session.peek(self.store, "claude", "s1"))
        os.unlink(self.path)
        os.rmdir(os.path.dirname(self.path))
        os.symlink(self.store, os.path.dirname(self.path))
        with (
            self.assertRaises(OSError),
            session.update(self.store, "claude", "s1"),
        ):
            pass

    def test_concurrent_updates_lose_nothing(self):
        def bump():
            for _ in range(20):
                with session.update(self.store, "claude", "s1") as state:
                    state["n"] = state.get("n", 0) + 1

        threads = [threading.Thread(target=bump) for _ in range(6)]
        for t in threads:
            t.start()
        for t in threads:
            t.join()
        self.assertEqual(session.peek(self.store, "claude", "s1"), {"n": 120})

    def test_a_removed_directory_fails_rather_than_spins(self):
        os.makedirs(os.path.join(self.store, ".state", "sessions"))
        dir_fd = os.open(
            os.path.join(self.store, ".state", "sessions"), os.O_RDONLY | os.O_DIRECTORY
        )
        self.addCleanup(os.close, dir_fd)
        os.rmdir(os.path.join(self.store, ".state", "sessions"))
        with self.assertRaises(FileNotFoundError):
            session._lock("claude-s1.json", dir_fd)

    def test_only_the_first_link_is_looked_at(self):
        links = {"/a": "/store-a", "/b": "/store-b"}
        held = {"/store-a": {}, "/store-b": {session.NEXT_CALL: ["x"]}}
        with (
            mock.patch("os.path.isdir", return_value=True),
            mock.patch.object(
                gitmod, "config_get", side_effect=lambda d, key: links[d]
            ),
            mock.patch("os.path.realpath", side_effect=lambda p: p),
            mock.patch.object(
                session, "peek", side_effect=lambda store, agent, sid: held[store]
            ),
        ):
            self.assertFalse(
                session.held_for_next_call("antigravity", ["/a", "/b"], "s1")
            )
            self.assertTrue(
                session.held_for_next_call("antigravity", ["/b", "/a"], "s1")
            )


class ChangedPathsTest(unittest.TestCase):
    def test_rename_sources_are_left_out(self):
        data = b"R  new.md\0old.md\0 M a.md\0 R moved.md\0was.md\0?? b c.md\0"
        self.assertEqual(
            list(gitmod.status_paths(data)), ["new.md", "a.md", "moved.md", "b c.md"]
        )
        self.assertEqual(list(gitmod.status_paths(b"")), [])


class PatchPathsTest(unittest.TestCase):
    def test_header_paths_are_trimmed_as_codex_does(self):
        patch = (
            "*** Begin Patch\n*** Add File: a.md  \n+x\n*** Delete File: b.md\n"
            "*** Update File: c.md\n*** Move to: d.md\r\n@@\n-x\n+y\n*** Add File:   \n*** End Patch"
        )
        payload = {"tool_name": "apply_patch", "tool_input": {"command": patch}}
        self.assertEqual(codex.written(payload), ["a.md", "b.md", "c.md", "d.md"])
        self.assertEqual(
            codex.written(
                {**payload, "tool_response": "Exit code: 0\nOutput:\nSuccess."}
            ),
            ["a.md", "b.md", "c.md", "d.md"],
        )
        self.assertEqual(
            codex.written(
                {
                    **payload,
                    "tool_response": "Exit code: 1\nOutput:\nfailed to find context",
                }
            ),
            [],
        )
        self.assertEqual(
            codex.written({"tool_name": "Bash", "tool_input": {"command": patch}}), []
        )


class EventsTest(RepoTestCase):
    manifest = HANDOFF_MANIFEST

    def setUp(self):
        super().setUp()
        self.checkout, self.store = self.make_linked(self.manifest)
        self.note = os.path.join(self.store, "handoff", "main.md")

    def call(self, event, agent="claude", sid="s1", **fields):
        cwd = self.checkout
        return call_hook(agent, event, hook_payload(agent, cwd, sid, **fields), cwd)

    def write_note(self, path=None, ref="refs/heads/main", head=None, body="## Next\n"):
        head = head or git(self.checkout, "rev-parse", "HEAD")
        write(path or self.note, handoff_note(ref, head, body))

    def commit_store(self):
        git(self.store, "add", "-A")
        git(self.store, "commit", "-q", "-m", "note")

    def state(self, agent="claude", sid="s1"):
        return session.peek(self.store, agent, sid)

    def context(self, out):
        return hook_context(out)

    def antigravity_context(self, out):
        [step] = out["injectSteps"]
        return step["systemMessage"]["systemMessage"]

    def start_with_note(self):
        self.write_note()
        self.commit_store()
        self.call("SessionStart")

    def write_payload(self, path):
        return {"tool_name": "Write", "tool_input": {"file_path": path, "content": "x"}}

    def antigravity_write_payload(self, path, text="x"):
        return {
            "toolCall": {"name": "write_file", "args": {"Path": path, "Content": text}}
        }


class StateTest(EventsTest):
    def test_session_start_records_what_it_told(self):
        self.write_note()
        self.commit_store()
        self.call("SessionStart")
        state = self.state()
        self.assertEqual(
            state["told"], {"branch": "refs/heads/main", "note": self.note}
        )
        self.assertEqual(
            state["start"], ["refs/heads/main", git(self.checkout, "rev-parse", "HEAD")]
        )
        self.assertEqual(state["seen"], {self.note: handoff.digest(self.note)})
        # The first prompt right after it adds nothing.
        self.assertEqual(self.call("UserPromptSubmit"), {})

    def test_no_session_id_keeps_no_state(self):
        write(os.path.join(self.store, "draft.md"), "x\n")
        self.assertEqual(self.call("Stop", sid="../x"), {})
        self.call("SessionStart", sid="../x")
        self.assertFalse(os.path.exists(os.path.join(self.store, ".state", "sessions")))

    def test_no_state_where_state_is_not_ignored(self):
        write(os.path.join(self.store, ".gitignore"), "translations/\n")
        self.commit_store()
        write(os.path.join(self.store, "draft.md"), "x\n")
        self.call("SessionStart")
        self.assertEqual(self.call("Stop"), {})
        self.assertFalse(os.path.exists(os.path.join(self.store, ".state")))

    def test_link_that_fails_its_check_gives_a_notice(self):
        git(
            self.checkout,
            "remote",
            "set-url",
            "origin",
            "https://github.com/example/other.git",
        )
        out = self.call("Stop")
        self.assertEqual(list(out), ["systemMessage"])
        self.assertIn("does not check out", out["systemMessage"])

    def test_a_tool_call_without_a_write_runs_no_git(self):
        with mock.patch.object(gitmod, "run") as run:
            out = self.call(
                "PostToolUse", tool_name="Bash", tool_input={"command": "ls"}
            )
        self.assertEqual(out, {})
        run.assert_not_called()

    def test_a_deadline_after_the_work_is_no_failure(self):
        real = events.run

        def finish_late(call, *args):
            real(call, *args)
            raise deadline.Expired()

        self.call("SessionStart")
        git(self.checkout, "checkout", "-q", "-b", "topic")
        with mock.patch.object(events, "run", finish_late):
            out = self.call("UserPromptSubmit")
        self.assertNotIn("systemMessage", out)
        self.assertIn("topic.md (missing)", self.context(out)[0])

    def test_a_deadline_during_the_save_repeats_rather_than_loses(self):
        write(os.path.join(self.store, "draft.md"), "x\n")
        self.call("Stop")
        with mock.patch.object(session, "_replace", side_effect=deadline.Expired()):
            out = self.call("UserPromptSubmit")
        self.assertIn("uncommitted changes: draft.md.", self.context(out)[0])
        self.assertIn("ran out of time", out["systemMessage"])
        self.assertIn(
            "uncommitted changes: draft.md.",
            self.context(self.call("UserPromptSubmit"))[0],
        )

    def test_a_deadline_after_the_save_still_gives_the_notices(self):
        real = session._replace

        def replace_then_expire(*args):
            real(*args)
            raise deadline.Expired()

        write(os.path.join(self.store, "draft.md"), "x\n")
        with mock.patch.object(session, "_replace", replace_then_expire):
            out = self.call("Stop")
        self.assertIn("uncommitted changes: draft.md.", out["systemMessage"])

    def test_held_notices_that_are_not_utf8_are_escaped(self):
        status = subprocess.CompletedProcess([], 0, b"?? \xff.md\0", b"")
        with mock.patch.object(events.git, "status", return_value=status):
            self.call("Stop")
        self.call("SessionStart")
        git(self.checkout, "checkout", "-q", "-b", "topic")
        lines = self.context(self.call("UserPromptSubmit"))
        self.assertIn("uncommitted changes: \\udcff.md.", lines[0])
        self.assertIn("topic.md (missing)", lines[1])

    def test_events_of_another_agent_are_ignored(self):
        write(os.path.join(self.store, "draft.md"), "x\n")
        self.call("Stop", agent="antigravity")
        self.assertEqual(self.call("PreInvocation", agent="codex", invocationNum=0), {})

    def test_an_invocation_with_nothing_held_loads_no_events_module(self):
        code = (
            "import io, json, sys; from oss_sidecar import hook; "
            "payload = {'conversationId': 's1', 'cwd': sys.argv[1], 'workspacePaths': [sys.argv[1]], 'invocationNum': 1}; "
            "out = hook.run('antigravity', 'PreInvocation', stdin=io.BytesIO(json.dumps(payload).encode()), env={}, cwd=sys.argv[1]); "
            "print(json.dumps([out, [m for m in sys.modules if m.startswith('oss_sidecar')]]))"
        )
        proc = sh(
            [sys.executable, "-c", code, self.checkout],
            self.checkout,
            env={**os.environ, "PYTHONPATH": SRC},
        )
        out, loaded = json.loads(proc.stdout)
        self.assertEqual(out, {})
        self.assertFalse(
            {"oss_sidecar.events", "oss_sidecar.link"} & set(loaded), loaded
        )

    def test_a_save_error_keeps_held_notices_for_the_next_call(self):
        write(os.path.join(self.store, "draft.md"), "x\n")
        self.call("Stop")
        with mock.patch.object(session, "_replace", side_effect=OSError("save failed")):
            out = self.call("UserPromptSubmit")
        self.assertNotIn("hookSpecificOutput", out)
        self.assertIn("save failed", out["systemMessage"])
        self.assertIn(
            "uncommitted changes: draft.md.",
            self.context(self.call("UserPromptSubmit"))[0],
        )


class WriteTest(EventsTest):
    def setUp(self):
        super().setUp()
        self.other = os.path.join(self.store, "handoff", "topic.md")

    def test_own_write_to_this_branch_note_is_not_a_change(self):
        self.start_with_note()
        self.write_note(body="## Next\n\n- more\n")
        self.assertEqual(self.call("PostToolUse", **self.write_payload(self.note)), {})
        self.commit_store()
        self.assertEqual(self.call("Stop"), {})

    def test_write_to_another_branch_note_claude(self):
        self.write_note(self.other, ref="refs/heads/topic")
        out = self.call("PostToolUse", **self.write_payload(self.other))
        self.assertEqual(out["hookSpecificOutput"]["hookEventName"], "PostToolUse")
        [line] = self.context(out)
        self.assertIn(
            f"{self.other} is the handoff note of another branch, not of main", line
        )
        self.assertIn(f"this branch's note is {self.note}", line)
        self.assertEqual(out["systemMessage"], line)

    def test_a_path_outside_the_notes_is_left_alone(self):
        text = os.path.join(self.checkout, "notes.txt")
        nested = os.path.join(self.store, "handoff", "sub", "x.md")
        write(nested, "x\n")
        with mock.patch.object(events, "verify") as verify:
            self.assertEqual(self.call("PostToolUse", **self.write_payload(text)), {})
            self.assertEqual(self.call("PostToolUse", **self.write_payload(nested)), {})
        verify.assert_not_called()

    def test_a_public_document_without_the_translations_module(self):
        readme = os.path.join(self.checkout, "README.md")
        write(readme, "# foo\n\nMore.\n")
        with mock.patch.object(events, "verify") as verify:
            self.assertEqual(self.call("PostToolUse", **self.write_payload(readme)), {})
        verify.assert_not_called()
        self.assertNotIn("written", self.state() or {})

    def test_this_branch_note_through_a_symlinked_directory(self):
        real = os.path.join(self.store, "notes")
        os.makedirs(real)
        os.symlink("notes", os.path.join(self.store, "handoff"))
        self.start_with_note()
        self.write_note(body="## Next\n\n- more\n")
        self.assertEqual(
            self.call(
                "PostToolUse", **self.write_payload(os.path.join(real, "main.md"))
            ),
            {},
        )
        self.commit_store()
        self.assertEqual(self.call("Stop"), {})

    def test_deleting_this_branch_note_through_a_symlinked_directory(self):
        os.makedirs(os.path.join(self.store, "notes"))
        os.symlink("notes", os.path.join(self.store, "handoff"))
        self.start_with_note()
        os.remove(self.note)
        patch = f"*** Begin Patch\n*** Delete File: {self.note}\n*** End Patch"
        out = self.call(
            "PostToolUse",
            agent="codex",
            tool_name="apply_patch",
            tool_input={"command": patch},
        )
        self.assertEqual(out, {})

    def test_codex_patch_paths_are_relative_to_the_session(self):
        self.write_note(self.other, ref="refs/heads/topic")
        relative = os.path.relpath(self.other, self.checkout)
        patch = f"*** Begin Patch\n*** Add File: {relative} \n+branch: refs/heads/topic\n*** End Patch"
        out = self.call(
            "PostToolUse",
            agent="codex",
            tool_name="apply_patch",
            tool_input={"command": patch},
        )
        [line] = self.context(out)
        self.assertIn(f"{self.other} is the handoff note of another branch", line)

    def test_antigravity_gives_the_notice_at_the_next_invocation(self):
        self.write_note(self.other, ref="refs/heads/topic")
        self.assertEqual(
            self.call(
                "PostToolUse",
                agent="antigravity",
                **self.antigravity_write_payload(self.other),
            ),
            {},
        )
        out = self.call("PreInvocation", agent="antigravity", invocationNum=1)
        self.assertIn("another branch", self.antigravity_context(out))
        self.assertEqual(
            self.call("PreInvocation", agent="antigravity", invocationNum=2), {}
        )

    def test_antigravity_skips_a_failed_write(self):
        self.write_note(self.other, ref="refs/heads/topic")
        tool = {"name": "edit_file", "args": {"Path": self.other}}
        self.call(
            "PostToolUse", agent="antigravity", toolCall=tool, error="target not found"
        )
        self.assertEqual(
            self.call("PreInvocation", agent="antigravity", invocationNum=1), {}
        )

    def test_an_invocation_with_nothing_held_does_not_check_the_link(self):
        with mock.patch.object(events, "find_link") as find:
            self.assertEqual(
                self.call("PreInvocation", agent="antigravity", invocationNum=3), {}
            )
        find.assert_not_called()

    def test_detached_head_makes_every_note_another(self):
        git(self.checkout, "checkout", "-q", "--detach")
        self.write_note()
        [line] = self.context(self.call("PostToolUse", **self.write_payload(self.note)))
        self.assertIn("HEAD is detached here", line)


class StopTest(EventsTest):
    def test_note_changed_by_another_session_is_told_once(self):
        self.start_with_note()
        self.write_note(body="## Next\n\n- theirs\n")
        self.commit_store()
        out = self.call("Stop")
        # never a decision or context at Stop
        self.assertEqual(list(out), ["systemMessage"])
        self.assertIn(
            f"the handoff note {self.note} changed since this session last read or wrote it",
            out["systemMessage"],
        )
        self.assertEqual(self.call("Stop"), {})
        # The model hears it with the next prompt, once.
        [line] = self.context(self.call("UserPromptSubmit"))
        self.assertEqual(line, out["systemMessage"])
        self.assertEqual(self.call("UserPromptSubmit"), {})

    def test_branch_change_with_a_missing_note(self):
        self.start_with_note()
        git(self.checkout, "checkout", "-q", "-b", "topic")
        topic = os.path.join(self.store, "handoff", "topic.md")
        out = self.call("Stop")
        self.assertIn(
            f"the handoff note for topic is missing: {topic}", out["systemMessage"]
        )
        self.assertEqual(self.call("Stop"), {})
        lines = self.context(self.call("UserPromptSubmit"))
        self.assertEqual(
            lines,
            [
                out["systemMessage"],
                session_start.NOTE.format(path=topic, verdict="missing"),
            ],
        )

    def test_without_session_start_the_first_stop_takes_the_start(self):
        self.write_note()
        self.commit_store()
        self.assertEqual(self.call("Stop"), {})
        self.assertEqual(
            self.state()["start"],
            ["refs/heads/main", git(self.checkout, "rev-parse", "HEAD")],
        )
        git(self.checkout, "checkout", "-q", "-b", "topic")
        self.assertIn(
            "the handoff note for topic is missing", self.call("Stop")["systemMessage"]
        )

    def test_new_commit_makes_the_note_stale(self):
        self.start_with_note()
        write(os.path.join(self.checkout, "a.txt"), "a\n")
        git(self.checkout, "add", "a.txt")
        git(self.checkout, "commit", "-q", "-m", "a")
        self.assertIn(
            "the handoff note for main is stale", self.call("Stop")["systemMessage"]
        )
        # Rewritten by this session: nothing more to say.
        self.write_note()
        self.call("PostToolUse", **self.write_payload(self.note))
        self.commit_store()
        write(os.path.join(self.checkout, "b.txt"), "b\n")
        self.assertEqual(self.call("Stop"), {})

    def test_uncommitted_changes_are_told_when_they_change(self):
        draft = os.path.join(self.store, "draft.md")
        write(draft, "x\n")
        out = self.call("Stop")
        self.assertEqual(
            out["systemMessage"],
            f"oss-sidecar: the sidecar {self.store} has uncommitted changes: draft.md.",
        )
        write(draft, "y\n")  # the same path and state
        self.assertEqual(self.call("Stop"), {})
        for i in range(6):
            write(os.path.join(self.store, f"n{i}.md"), "x\n")
        self.assertIn(
            "draft.md, n0.md, n1.md, n2.md, n3.md and 2 more.",
            self.call("Stop")["systemMessage"],
        )
        self.commit_store()
        self.assertEqual(self.call("Stop"), {})
        self.assertNotIn("uncommitted", self.state())
        write(draft, "z\n")
        self.assertIn("draft.md.", self.call("Stop")["systemMessage"])

    def test_antigravity_hears_stop_notices_at_the_next_turn(self):
        write(os.path.join(self.store, "draft.md"), "x\n")
        self.assertEqual(self.call("Stop", agent="antigravity"), {})
        out = self.call("PreInvocation", agent="antigravity", invocationNum=0)
        self.assertIn("uncommitted changes: draft.md.", self.antigravity_context(out))

    def test_antigravity_keeps_stop_notices_through_a_continued_turn(self):
        write(os.path.join(self.store, "draft.md"), "x\n")
        self.call("Stop", agent="antigravity")
        # Another hook continued the turn: its next call is no turn start.
        self.assertEqual(
            self.call("PreInvocation", agent="antigravity", invocationNum=2), {}
        )
        out = self.call("PreInvocation", agent="antigravity", invocationNum=0)
        self.assertIn("draft.md", self.antigravity_context(out))

    def test_held_notices_are_capped(self):
        with session.update(self.store, "claude", "s1") as state:
            events._hold(
                state, events.NEXT_TURN, [f"m{i}" for i in range(events.HELD_MAX + 5)]
            )
        self.assertEqual(self.state()["pending"][0], "m5")

    def test_session_start_again_keeps_the_start(self):
        self.start_with_note()
        write(os.path.join(self.checkout, "a.txt"), "a\n")
        git(self.checkout, "add", "a.txt")
        git(self.checkout, "commit", "-q", "-m", "a")
        self.call("SessionStart")  # as after compaction
        self.assertIn(
            "the handoff note for main is stale", self.call("Stop")["systemMessage"]
        )

    def test_a_session_started_detached(self):
        git(self.checkout, "checkout", "-q", "--detach")
        self.call("SessionStart")
        git(self.checkout, "checkout", "-q", "-b", "topic")
        self.assertIn(
            "the handoff note for topic is missing", self.call("Stop")["systemMessage"]
        )

    def test_missing_then_stale_at_the_same_head(self):
        self.start_with_note()
        git(self.checkout, "checkout", "-q", "-b", "topic")
        self.assertIn("is missing", self.call("Stop")["systemMessage"])
        topic = os.path.join(self.store, "handoff", "topic.md")
        self.write_note(topic, ref="refs/heads/topic", head="0" * 40)
        self.assertIn("is stale", self.call("Stop")["systemMessage"])

    def test_a_missing_note_needs_no_head(self):
        self.start_with_note()
        git(self.checkout, "checkout", "-q", "-b", "topic")
        with mock.patch.object(handoff, "head_snapshot", return_value=None):
            self.assertIn(
                "the handoff note for topic is missing",
                self.call("Stop")["systemMessage"],
            )

    def test_a_note_that_is_no_file_leaves_other_notices(self):
        self.start_with_note()
        os.remove(self.note)
        os.makedirs(self.note)
        write(os.path.join(self.store, "draft.md"), "x\n")
        message = self.call("Stop")["systemMessage"]
        self.assertIn("draft.md", message)

    def test_failed_status_is_told_once(self):
        real = events.git.run

        def run(args, *rest, **kwargs):
            if args[0] == "status":
                return subprocess.CompletedProcess(
                    args, 128, b"", b"fatal: index file corrupt"
                )
            return real(args, *rest, **kwargs)

        with mock.patch.object(events.git, "run", run):
            self.assertIn(
                "`git status` failed in the sidecar", self.call("Stop")["systemMessage"]
            )
            self.assertEqual(self.call("Stop"), {})


class NextTurnTest(EventsTest):
    def test_branch_change_is_told_once(self):
        self.call("SessionStart")
        git(self.checkout, "checkout", "-q", "-b", "topic")
        topic = os.path.join(self.store, "handoff", "topic.md")
        self.assertEqual(
            self.context(self.call("UserPromptSubmit")),
            [session_start.NOTE.format(path=topic, verdict="missing")],
        )
        self.assertEqual(self.call("UserPromptSubmit"), {})

    def test_detached_head(self):
        self.call("SessionStart")
        git(self.checkout, "checkout", "-q", "--detach")
        self.assertEqual(
            self.context(self.call("UserPromptSubmit")), [session_start.DETACHED]
        )

    def test_antigravity_tells_only_at_the_turn_start(self):
        self.call("SessionStart", agent="antigravity")
        git(self.checkout, "checkout", "-q", "-b", "topic")
        self.assertEqual(
            self.call("PreInvocation", agent="antigravity", invocationNum=1), {}
        )
        out = self.call("PreInvocation", agent="antigravity", invocationNum=0)
        self.assertIn("topic.md (missing)", self.antigravity_context(out))

    def test_sessions_keep_their_own_state(self):
        self.call("SessionStart", sid="a")
        git(self.checkout, "checkout", "-q", "-b", "topic")
        self.call("SessionStart", sid="b")
        self.assertNotEqual(self.call("UserPromptSubmit", sid="a"), {})
        self.assertEqual(self.call("UserPromptSubmit", sid="b"), {})


class NewerManifestTest(EventsTest):
    def test_the_note_is_told_but_not_checked(self):
        write(
            os.path.join(self.store, ".sidecar", "manifest.toml"),
            HANDOFF_MANIFEST.replace("version = 1", "version = 2"),
        )
        self.commit_store()
        self.call("SessionStart")
        self.assertNotIn("start", self.state())
        self.assertNotIn("seen", self.state())
        git(self.checkout, "checkout", "-q", "-b", "topic")
        topic = os.path.join(self.store, "handoff", "topic.md")
        self.assertEqual(self.call("Stop"), {})
        self.assertEqual(
            self.context(self.call("UserPromptSubmit")),
            [session_start.NOTE.format(path=topic, verdict="unknown")],
        )
        self.assertNotIn("seen", self.state())
        other = os.path.join(self.store, "handoff", "other.md")
        self.write_note(other, ref="refs/heads/other")
        self.assertEqual(self.call("PostToolUse", **self.write_payload(other)), {})


class WithoutHandoffTest(EventsTest):
    manifest = MANIFEST

    def test_only_uncommitted_changes(self):
        self.call("SessionStart")
        git(self.checkout, "checkout", "-q", "-b", "topic")
        self.assertEqual(self.call("UserPromptSubmit"), {})
        write(os.path.join(self.store, "draft.md"), "x\n")
        self.assertIn(
            "uncommitted changes: draft.md.", self.call("Stop")["systemMessage"]
        )


class TranslationCase(EventsTest):
    manifest = HANDOFF_MANIFEST + TRANSLATIONS_SECTION

    def setUp(self):
        super().setUp()
        self.readme = os.path.join(self.checkout, "README.md")
        self.target = os.path.join(self.store, "translations", "main", "README-ja.md")
        self.guide = os.path.join(self.checkout, "docs", "guide.md")
        self.guide_obstruction = os.path.join(os.path.dirname(self.target), "docs")

    def edit(self, text="# foo\n\nMore.\n", agent="claude", turn="p1", path=None):
        path = path or self.readme
        write(path, text)
        if agent == "antigravity":
            return self.call(
                "PostToolUse", agent=agent, **self.antigravity_write_payload(path, text)
            )
        if agent == "codex":
            patch = f"*** Begin Patch\n*** Update File: {os.path.relpath(path, self.checkout)}\n*** End Patch"
            return self.codex_patch(patch, turn=turn)
        return self.call("PostToolUse", prompt_id=turn, **self.write_payload(path))

    def codex_patch(self, patch, turn="t1"):
        return self.call(
            "PostToolUse",
            agent="codex",
            tool_name="apply_patch",
            tool_input={"command": patch},
            turn_id=turn,
        )

    def stop(self, active=False, agent="claude", **fields):
        if agent == "antigravity":
            return self.call(
                "Stop",
                agent=agent,
                **{
                    "executionNum": int(active),
                    "terminationReason": "NO_TOOL_CALL",
                    **fields,
                },
            )
        return self.call("Stop", agent=agent, stop_hook_active=active, **fields)

    def translate(self, text="# foo（日本語訳）\n\nもっと。\n"):
        write(self.target, text)
        code, _, err = run_cli(
            self.checkout,
            "tr",
            "record",
            "--source-sha",
            self.digest(),
            "--",
            "README.md",
        )
        self.assertEqual(code, 0, err)

    def digest(self):
        with open(self.readme, "rb") as f:
            return sha256(f.read())

    def detach(self):
        """A detached HEAD, where a write still gets a notice: what is left
        to tell the model right after a write."""
        git(self.checkout, "checkout", "-q", "--detach")

    def record_command(self):
        return f"`sidecar tr record --source-sha {self.digest()} -- {self.readme}`"

    def assert_a_fact(self, line):
        self.assertIn(f"its translation goes in {self.target}", line)
        self.assertIn(
            f"{self.record_command()} records one made for this version", line
        )
        self.assertNotIn("then run", line)


class TranslationTest(TranslationCase):
    def test_a_write_is_told_once_per_turn(self):
        self.detach()
        out = self.edit()
        [line] = self.context(out)
        self.assertIn(f"you changed the public document {self.readme}", line)
        self.assertNotIn("systemMessage", out)
        self.assertEqual(self.edit("# foo\n\nOther.\n"), {})
        self.assertTrue(self.context(self.edit("# foo\n\nThird.\n", turn="p2")))

    def test_without_a_turn_id_once_per_session(self):
        self.detach()
        write(self.readme, "# foo\n\nMore.\n")
        self.assertTrue(
            self.context(self.call("PostToolUse", **self.write_payload(self.readme)))
        )
        self.assertEqual(
            self.call("PostToolUse", **self.write_payload(self.readme)), {}
        )

    def test_codex_tells_by_turn_id(self):
        self.detach()
        self.assertIn(self.readme, self.context(self.edit(agent="codex", turn="t1"))[0])
        self.assertEqual(self.edit(agent="codex", turn="t1"), {})
        self.assertTrue(self.context(self.edit(agent="codex", turn="t2")))

    def test_antigravity_hears_at_the_next_invocation_once_per_turn(self):
        self.detach()
        self.call("PreInvocation", agent="antigravity", invocationNum=0)
        self.assertEqual(self.edit(agent="antigravity"), {})
        out = self.call("PreInvocation", agent="antigravity", invocationNum=1)
        self.assertIn(self.readme, self.antigravity_context(out))
        self.edit("# foo\n\nOther.\n", agent="antigravity")
        self.assertEqual(
            self.call("PreInvocation", agent="antigravity", invocationNum=2), {}
        )
        self.call("PreInvocation", agent="antigravity", invocationNum=0)
        self.edit("# foo\n\nThird.\n", agent="antigravity")
        out = self.call("PreInvocation", agent="antigravity", invocationNum=1)
        self.assertIn("HEAD is detached here", self.antigravity_context(out))

    def test_a_matching_translation_needs_nothing(self):
        write(self.readme, "# foo\n\nMore.\n")
        self.translate()
        self.assertEqual(self.edit(), {})
        self.assertEqual(self.stop(), {})

    def test_an_excluded_document_needs_nothing(self):
        write(
            os.path.join(self.store, ".untranslated"), "# kept in English\nREADME.md\n"
        )
        self.commit_store()
        self.assertEqual(self.edit(), {})
        self.assertEqual(self.stop(), {})

    def test_detached_head(self):
        self.detach()
        [line] = self.context(self.edit())
        self.assertIn(
            "HEAD is detached here: translations are recorded per branch", line
        )
        self.assertNotIn("decision", self.stop())

    def test_a_write_to_another_branch_set(self):
        other = os.path.join(self.store, "translations", "topic", "README-ja.md")
        write(other, "x\n")
        out = self.call("PostToolUse", **self.write_payload(other))
        [line] = self.context(out)
        self.assertIn(
            f"{other} is in the translation set of another branch, topic", line
        )
        self.assertIn(os.path.join(self.store, "translations", "main"), line)
        self.assertEqual(out["systemMessage"], line)
        write(self.target, "x\n")
        self.assertEqual(
            self.call("PostToolUse", **self.write_payload(self.target)), {}
        )

    def test_stop_continues_the_turn_once(self):
        self.assertEqual(self.edit(), {})
        out = self.stop()
        self.assertEqual(out["decision"], "block")
        self.assertIn(self.readme, out["reason"])
        self.assertIn(
            f"write {self.target}, then run {self.record_command()}", out["reason"]
        )
        out = self.stop(active=True)
        self.assertNotIn("decision", out)
        self.assertIn(
            "still has no matching translation after the turn went on",
            out["systemMessage"],
        )
        self.assert_a_fact(out["systemMessage"])
        # Told to you only: the model has the path and command from the continuation.
        context = self.context(self.call("UserPromptSubmit"))
        self.assertNotIn("no matching translation", "\n".join(context))
        self.assertEqual(self.stop(), {})

    def test_a_translation_recorded_ends_it(self):
        self.edit()
        self.translate()
        self.assertEqual(self.stop(), {})
        self.assertNotIn("written", self.state())

    def test_writing_again_blocks_again(self):
        self.edit()
        self.stop()
        self.stop(active=True)
        self.edit("# foo\n\nOther.\n", turn="p2")
        self.assertEqual(self.stop()["decision"], "block")

    def test_after_another_hook_continued_only_a_notice(self):
        self.edit()
        out = self.stop(active=True)
        self.assertNotIn("decision", out)
        self.assertIn(
            "which this session wrote, has no matching translation",
            out["systemMessage"],
        )
        self.assert_a_fact(out["systemMessage"])
        self.assertEqual(self.stop(active=True), {})
        # Held for the next turn, since the model has not heard of it.
        held = self.context(self.call("UserPromptSubmit", prompt_id="p2"))
        [line] = [line for line in held if "no matching translation" in line]
        self.assert_a_fact(line)
        self.assertEqual(self.stop()["decision"], "block")

    def test_a_missing_guard_never_blocks(self):
        self.edit()
        out = self.call("Stop")
        self.assertNotIn("decision", out)
        self.assertIn("has no matching translation", out["systemMessage"])

    def test_a_document_changed_since_the_write_gets_a_notice(self):
        self.edit()
        write(self.readme, "# foo\n\nChanged by a shell.\n")
        out = self.stop()
        self.assertNotIn("decision", out)
        self.assertIn("changed after this session wrote it", out["systemMessage"])
        self.assertEqual(self.stop(), {})

    def test_a_deleted_document_is_dropped(self):
        self.edit(agent="codex")
        self.assertIn("written", self.state("codex"))
        os.remove(self.readme)
        self.codex_patch("*** Begin Patch\n*** Delete File: README.md\n*** End Patch")
        self.assertNotIn("written", self.state("codex"))

    def test_a_rename_destination_blocks(self):
        moved = os.path.join(self.checkout, "GUIDE.md")
        os.rename(self.readme, moved)
        write(moved, "# foo\n\nMoved.\n")
        out = self.codex_patch(
            "*** Begin Patch\n*** Update File: README.md\n*** Move to: GUIDE.md\n*** End Patch"
        )
        self.assertEqual(out, {})
        out = self.stop(agent="codex")
        self.assertEqual(out["decision"], "block")
        self.assertIn(moved, out["reason"])
        self.assertNotIn(self.readme + ":", out["reason"])

    def test_a_new_document_blocks(self):
        new = os.path.join(self.checkout, "docs", "new.md")
        self.assertEqual(self.edit("# New\n", path=new), {})
        self.assertIn(new, self.stop()["reason"])

    def test_a_translation_lost_after_a_matching_write(self):
        write(self.readme, "# foo\n\nMore.\n")
        self.translate()
        self.assertEqual(self.edit(), {})
        os.remove(self.target)
        self.assertEqual(self.stop()["decision"], "block")

    def test_a_spelling_that_differs_in_case(self):
        upper = os.path.join(self.checkout, "readme.md")
        if not os.path.exists(upper):
            self.skipTest("the file system tells case apart")
        self.assertEqual(self.edit(path=upper), {})
        self.assertIn(f"- {self.readme}:", self.stop()["reason"])
        self.edit(
            "# foo\n\nOther.\n",
            path=os.path.join(self.checkout, "README.MD"),
            turn="p2",
        )
        self.assertIn(f"- {self.readme}:", self.stop()["reason"])

    def test_turn_calls_without_an_id_keep_the_turn(self):
        self.detach()
        self.assertTrue(self.context(self.edit()))
        write(self.readme, "# foo\n\nOther.\n")
        self.assertEqual(
            self.call("PostToolUse", **self.write_payload(self.readme)), {}
        )
        self.assertEqual(self.edit("# foo\n\nThird.\n"), {})

    def test_a_call_without_an_id_counts_for_the_turn_named_next(self):
        self.detach()
        self.edit(turn="p0")
        write(self.readme, "# foo\n\nOther.\n")
        # p0's list: no reminder
        self.call("PostToolUse", **self.write_payload(self.readme))
        guide = os.path.join(self.checkout, "guide.md")
        write(guide, "# Guide\n")
        self.assertTrue(
            self.context(self.call("PostToolUse", **self.write_payload(guide)))
        )
        self.assertEqual(self.edit("# Guide\n\nMore.\n", path=guide, turn="p1"), {})

    def test_a_new_turn_seen_through_an_excluded_document(self):
        write(os.path.join(self.store, ".untranslated"), "kept.md\n")
        self.commit_store()
        self.detach()
        self.edit(turn="p1")
        self.edit("# Kept\n", path=os.path.join(self.checkout, "kept.md"), turn="p2")
        write(self.readme, "# foo\n\nOther.\n")
        self.assertTrue(
            self.context(self.call("PostToolUse", **self.write_payload(self.readme)))
        )

    def test_an_unreadable_record_never_blocks(self):
        self.edit()
        write(
            os.path.join(self.store, "translations", "topic", ".record.json"),
            "not json\n",
        )
        out = self.stop()
        self.assertNotIn("decision", out)
        self.assertIn("could not be checked", out["systemMessage"])
        out = self.stop()
        self.assertNotIn("decision", out)
        self.assertNotIn("could not be checked", out.get("systemMessage", ""))
        os.remove(os.path.join(self.store, "translations", "topic", ".record.json"))
        self.assertEqual(self.stop()["decision"], "block")

    def test_a_record_that_names_another_branch_never_blocks(self):
        record = {"version": 1, "ref": "refs/heads/other", "translations": {}}
        write(
            os.path.join(self.store, "translations", "main", ".record.json"),
            json.dumps(record),
        )
        [line] = self.context(self.edit())
        self.assertIn("names refs/heads/other, not refs/heads/main", line)
        self.assertNotIn("tr record", line)
        self.assertEqual(self.stop(), {})

    def test_a_file_where_the_set_needs_a_directory(self):
        write(self.guide_obstruction, "x\n")
        [line] = self.context(self.edit("# Guide\n", path=self.guide))
        self.assertIn("is no directory", line)
        self.assertEqual(self.edit("# Guide\n\nMore.\n", path=self.guide), {})
        self.assertEqual(self.stop(), {})

    def test_stop_reports_a_new_obstruction_once(self):
        self.assertEqual(self.edit("# Guide\n", path=self.guide), {})
        write(self.guide_obstruction, "x\n")
        out = self.stop()
        self.assertNotIn("decision", out)
        self.assertIn("is no directory", out["systemMessage"])
        self.assertEqual(self.stop(), {})

    def test_an_obstruction_after_a_plain_write_is_told_once(self):
        self.assertEqual(self.edit("# Guide\n", path=self.guide), {})
        write(self.guide_obstruction, "x\n")
        [line] = self.context(self.edit("# Guide\n\nMore.\n", path=self.guide))
        self.assertIn("is no directory", line)
        self.assertEqual(self.edit("# Guide\n\nThird.\n", path=self.guide), {})
        os.remove(self.guide_obstruction)
        self.assertEqual(self.edit("# Guide\n\nFourth.\n", path=self.guide), {})
        write(self.guide_obstruction, "x\n")
        self.assertIn("is no directory", self.stop()["systemMessage"])

    def test_hook_checks_placement_collisions_but_skips_unrelated_sources(self):
        guide = os.path.join(self.checkout, "x-ja.md", "guide.md")
        write(os.path.join(self.checkout, "x.md"), "# Collision\n")
        write(os.path.join(self.checkout, "other.md"), "# Unrelated\n")
        with mock.patch.object(tr, "_open_file", wraps=tr._open_file) as opened:
            [notice] = self.context(self.edit("# Guide\n", path=guide))
        self.assertIn(
            "needs a directory x-ja.md/ where the translation of x.md is", notice
        )
        self.assertNotIn(mock.call(self.checkout, "other.md"), opened.call_args_list)

    def test_a_path_that_is_not_utf8_gets_no_command(self):
        cat = mock.Mock(own="main", store=self.store, ref="refs/heads/main")
        doc = mock.Mock(state="missing", source="\udcff.md", digest="0" * 64)
        with mock.patch.object(tr, "record_problem", return_value=None):
            why = translation_hooks._no_command(
                cat, doc, "/x/\udcff.md", "/x/\udcff-ja.md"
            )
        self.assertIn("not valid UTF-8", present(why))

    def test_hand_edited_entries_are_skipped(self):
        self.edit()
        root = os.path.realpath(self.checkout)
        bad = {
            os.path.join(root, "a.md"): {"sha": "x", "worktree": root},
            os.path.join(root, "b.md"): {
                "sha": "0" * 64,
                "worktree": root,
                "stop": "odd",
            },
            os.path.join(root, "c.md"): {
                "sha": "0" * 64,
                "worktree": root,
                "reason": ["no"],
            },
            "": {"sha": "0" * 64, "worktree": root},
        }
        with session.update(self.store, "claude", "s1") as state:
            state["written"].update(bad)
        self.assertEqual(self.stop()["decision"], "block")
        self.assertFalse(bad.keys() & self.state()["written"].keys())

    def test_an_older_or_odd_reminded_shape(self):
        self.detach()
        real = os.path.join(os.path.realpath(self.checkout), "README.md")
        with session.update(self.store, "claude", "s1") as state:
            state["reminded"] = {"turn": "p1", "docs": [real]}
        self.assertEqual(self.edit(), {})
        with session.update(self.store, "claude", "s1") as state:
            state["reminded"] = {"turn": "p1", "docs": [real], "unnamed": {}}
        self.assertEqual(self.edit("# foo\n\nOther.\n"), {})
        with session.update(self.store, "claude", "s1") as state:
            state["reminded"] = {"turn": True, "docs": [real]}
        self.assertTrue(self.context(self.edit("# foo\n\nThird.\n", turn=1)))

    def test_a_failed_check_keeps_one_entry_per_document(self):
        lower = os.path.join(self.checkout, "readme.md")
        if not os.path.exists(lower):
            self.skipTest("the file system tells case apart")
        self.edit()
        with mock.patch.object(
            tr, "untranslated", side_effect=PermissionError("denied")
        ):
            self.edit("# foo\n\nOther.\n", path=lower)
        self.assertEqual(
            list(self.state()["written"]),
            [os.path.join(os.path.realpath(self.checkout), "README.md")],
        )
        self.assertEqual(self.stop()["reason"].count(f"- {self.readme}:"), 1)

    def test_a_failed_check_without_a_digest_drops_the_older_one(self):
        self.edit()
        with (
            mock.patch.object(
                tr, "untranslated", side_effect=PermissionError("denied")
            ),
            mock.patch.object(translation_hooks, "_digest_kept", return_value=None),
        ):
            self.edit("# foo\n\nOther.\n")
        self.assertNotIn("written", self.state())

    def test_a_failed_check_still_sees_the_turn(self):
        self.detach()
        self.edit(turn="p1")
        guide = os.path.join(self.checkout, "guide.md")
        with mock.patch.object(
            tr, "untranslated", side_effect=PermissionError("denied")
        ):
            self.edit("# Guide\n", path=guide, turn="p2")
        write(self.readme, "# foo\n\nOther.\n")
        self.assertTrue(
            self.context(self.call("PostToolUse", **self.write_payload(self.readme)))
        )

    def test_a_document_that_cannot_be_read_again_waits(self):
        self.edit()
        with mock.patch.object(tr, "settled_source_digest", return_value=None):
            out = self.stop()
        self.assertNotIn("decision", out)
        self.assertIn("could not be read again", out["systemMessage"])
        self.assertEqual(self.stop()["decision"], "block")

    def test_a_stop_with_nothing_written_forgets_what_it_could_not_check(self):
        root = os.path.realpath(self.checkout)
        with session.update(self.store, "claude", "s1") as state:
            state["unchecked"] = {root: "earlier", "/elsewhere": "other"}
        self.stop()
        self.assertEqual(self.state()["unchecked"], {"/elsewhere": "other"})

    def test_a_translation_read_error_keeps_the_handoff_update(self):
        self.start_with_note()
        self.write_note(body="## Next\n\n- more\n")
        write(self.readme, "# foo\n\nMore.\n")
        rel = os.path.relpath(self.note, self.checkout)
        patch = f"*** Begin Patch\n*** Update File: {rel}\n*** Update File: README.md\n*** End Patch"
        with mock.patch.object(
            translation_hooks, "after_write", side_effect=PermissionError("denied")
        ):
            out = self.codex_patch(patch)
        self.assertIn("could not be checked (denied)", out["systemMessage"])
        self.assertIn(self.note, self.state("codex")["seen"])

    def test_a_translation_read_error_keeps_other_set_notices(self):
        write(self.readme, "# foo\n\nMore.\n")
        other = os.path.join(self.store, "translations", "topic", "README-ja.md")
        write(other, "# foo\n")
        rel = os.path.relpath(other, self.checkout)
        patch = f"*** Begin Patch\n*** Update File: {rel}\n*** Update File: README.md\n*** End Patch"
        with mock.patch.object(
            tr, "untranslated", side_effect=PermissionError("denied")
        ):
            out = self.codex_patch(patch)
        self.assertIn("could not be checked (denied)", out["systemMessage"])
        self.assertTrue(
            any(
                "translation set of another branch" in line
                for line in self.context(out)
            )
        )

    def test_a_deadline_right_after_the_save_keeps_the_block(self):
        real = os.replace

        def replace_then_fire(*args, **kwargs):
            real(*args, **kwargs)
            # the timer's signal, deferred until the save is done
            deadline._fire(None, None)

        self.edit()
        with mock.patch.object(os, "replace", replace_then_fire):
            out = self.stop()
        self.assertEqual(out["decision"], "block")
        self.assertNotIn("systemMessage", out)
        self.assertEqual(
            self.stop(active=True)["systemMessage"].count(
                "still has no matching translation"
            ),
            1,
        )

    def test_documents_of_another_worktree_wait(self):
        self.edit()
        other = os.path.join(self.work, "wt")
        git(self.checkout, "worktree", "add", "-q", "-b", "topic", other)
        out = call_hook(
            "claude",
            "Stop",
            {"session_id": "s1", "cwd": other, "stop_hook_active": False},
            other,
        )
        self.assertNotIn("decision", out)
        self.assertEqual(self.stop()["decision"], "block")

    def test_codex_blocks(self):
        self.assertEqual(self.edit(agent="codex"), {})
        self.assertEqual(self.stop(agent="codex")["decision"], "block")
        self.assertNotIn("decision", self.stop(agent="codex", active=True))

    def test_antigravity_continues(self):
        self.call("PreInvocation", agent="antigravity", invocationNum=0)
        self.assertEqual(self.edit(agent="antigravity"), {})
        self.assertEqual(
            self.call("PreInvocation", agent="antigravity", invocationNum=1), {}
        )
        out = self.stop(agent="antigravity")
        self.assertEqual(out["decision"], "continue")
        self.assertIn(self.readme, out["reason"])
        self.assertEqual(self.stop(agent="antigravity", active=True), {})
        out = self.call("PreInvocation", agent="antigravity", invocationNum=0)
        context = self.antigravity_context(out) if "injectSteps" in out else ""
        self.assertNotIn("no matching translation", context)

    def test_antigravity_hears_a_stop_notice_at_the_next_turn(self):
        self.call("PreInvocation", agent="antigravity", invocationNum=0)
        self.edit(agent="antigravity")
        out = self.stop(agent="antigravity", terminationReason="ERROR")
        self.assertNotIn("decision", out)
        out = self.call("PreInvocation", agent="antigravity", invocationNum=0)
        lines = self.antigravity_context(out).split("\n")
        [line] = [line for line in lines if "no matching translation" in line]
        self.assert_a_fact(line)

    def test_a_block_is_not_repeated_without_a_new_write(self):
        self.edit()
        self.assertEqual(self.stop()["decision"], "block")
        out = self.stop()
        self.assertNotIn("decision", out)
        self.assertIn(
            "still has no matching translation after the turn went on",
            out["systemMessage"],
        )
        context = self.context(self.call("UserPromptSubmit"))
        self.assertNotIn("no matching translation", "\n".join(context))

    def test_a_plain_write_next_turn_clears_a_reason(self):
        write(self.guide_obstruction, "x\n")
        [line] = self.context(self.edit("# Guide\n", path=self.guide, turn="p1"))
        self.assertIn("is no directory", line)
        os.remove(self.guide_obstruction)
        out = self.edit("# Guide\n\nMore.\n", path=self.guide, turn="p2")
        self.assertEqual(out, {})
        write(self.guide_obstruction, "x\n")
        self.assertIn("is no directory", self.stop()["systemMessage"])

    def test_a_detached_notice_clears_an_earlier_reason(self):
        write(self.guide_obstruction, "x\n")
        [line] = self.context(self.edit("# Guide\n", path=self.guide, turn="p1"))
        self.assertIn("is no directory", line)
        self.detach()
        [line] = self.context(
            self.edit("# Guide\n\nMore.\n", path=self.guide, turn="p2")
        )
        self.assertIn("HEAD is detached here", line)
        git(self.checkout, "checkout", "-q", "main")
        self.assertIn("is no directory", self.stop()["systemMessage"])

    def test_antigravity_does_not_continue_without_a_termination_reason(self):
        self.edit(agent="antigravity")
        self.assertNotIn(
            "decision", self.call("Stop", agent="antigravity", executionNum=0)
        )

    def test_writing_again_after_a_block(self):
        self.edit()
        self.assertEqual(self.stop()["decision"], "block")
        self.edit("# foo\n\nOther.\n")
        out = self.stop(active=True)
        self.assertNotIn("decision", out)
        self.assertIn(
            "which this session wrote, has no matching translation",
            out["systemMessage"],
        )
        self.assertEqual(self.stop()["decision"], "block")

    def test_a_save_error_never_blocks(self):
        self.edit()
        with mock.patch.object(session, "_replace", side_effect=OSError("disk full")):
            out = self.stop()
        self.assertNotIn("decision", out)
        self.assertIn("disk full", out["systemMessage"])
        self.assertEqual(self.stop()["decision"], "block")

    def test_a_read_error_at_the_write_leaves_it_for_stop(self):
        new = os.path.join(self.checkout, "docs", "new.md")
        write(new, "# New\n")
        with mock.patch.object(
            tr, "untranslated", side_effect=PermissionError("denied")
        ):
            out = self.call("PostToolUse", prompt_id="p1", **self.write_payload(new))
        self.assertIn("could not be checked (denied)", self.context(out)[0])
        self.assertIn(new, self.stop()["reason"])

    def test_antigravity_hears_a_read_error_at_the_next_call(self):
        with mock.patch.object(
            tr, "untranslated", side_effect=PermissionError("denied")
        ):
            self.assertEqual(self.edit(agent="antigravity"), {})
        out = self.call("PreInvocation", agent="antigravity", invocationNum=1)
        self.assertIn("could not be checked (denied)", self.antigravity_context(out))

    def test_a_document_changed_during_the_check_does_not_block(self):
        self.edit()
        real = tr.catalog

        def catalog_then_edit(*args, **kwargs):
            found = real(*args, **kwargs)
            write(self.readme, "# foo\n\nChanged meanwhile.\n")
            return found

        with mock.patch.object(tr, "catalog", catalog_then_edit):
            out = self.stop()
        self.assertNotIn("decision", out)
        self.assertIn("changed after this session wrote it", out["systemMessage"])

    def test_a_set_directory_that_cannot_be_inspected(self):
        guide = os.path.join(self.checkout, "docs", "guide.md")
        docs = os.path.join(self.store, "translations", "main", "docs")
        os.makedirs(docs)
        os.chmod(docs, 0)
        self.addCleanup(os.chmod, docs, 0o755)
        [line] = self.context(self.edit("# Guide\n", path=guide))
        self.assertIn("could not be inspected", line)
        self.assertNotIn("decision", self.stop())

    def test_a_failure_never_blocks(self):
        self.edit()
        with mock.patch.object(session, "_replace", side_effect=deadline.Expired()):
            out = self.stop()
        self.assertNotIn("decision", out)
        self.assertIn("ran out of time", out["systemMessage"])
        self.assertEqual(self.stop()["decision"], "block")

    def test_unreadable_translations_give_a_notice(self):
        self.edit()
        with mock.patch.object(
            tr, "untranslated", side_effect=PermissionError("denied")
        ):
            out = self.stop()
        self.assertNotIn("decision", out)
        self.assertIn("could not be checked (denied)", out["systemMessage"])


class ShellWriteTest(TranslationCase):
    """Documents a turn changed without a file tool, found by Stop."""

    def begin(self, turn="p1", agent="claude"):
        if agent == "codex":
            return self.call("UserPromptSubmit", agent=agent, turn_id=turn)
        if agent == "antigravity":
            return self.call("PreInvocation", agent=agent, invocationNum=0)
        return self.call("UserPromptSubmit", prompt_id=turn)

    def test_a_shell_write_continues_the_turn_once(self):
        self.begin()
        write(self.readme, "# foo\n\nMore.\n")
        out = self.stop(prompt_id="p1")
        self.assertEqual(out["decision"], "block")
        self.assertIn(
            f"write {self.target}, then run {self.record_command()}", out["reason"]
        )
        out = self.stop(active=True, prompt_id="p1")
        self.assertNotIn("decision", out)
        self.assert_a_fact(out["systemMessage"])
        # A third Stop in the turn neither adds it again nor tells it again.
        self.assertEqual(self.stop(active=True, prompt_id="p1"), {})
        self.assertEqual(self.begin("p2"), {})
        self.assertEqual(self.stop(prompt_id="p2"), {})

    def test_a_recorded_translation_ends_it(self):
        self.begin()
        write(self.readme, "# foo\n\nMore.\n")
        self.translate()
        self.assertEqual(self.stop(prompt_id="p1"), {})
        self.assertNotIn("written", self.state())

    def test_codex_and_antigravity(self):
        self.begin("t1", agent="codex")
        write(self.readme, "# foo\n\nMore.\n")
        self.assertEqual(self.stop(agent="codex", turn_id="t1")["decision"], "block")
        self.begin(agent="antigravity")
        write(self.readme, "# foo\n\nOther.\n")
        self.assertEqual(self.stop(agent="antigravity")["decision"], "continue")

    def test_without_a_base_nothing(self):
        write(self.readme, "# foo\n\nMore.\n")
        self.assertEqual(self.stop(prompt_id="p1"), {})

    def test_another_turns_base_is_not_used(self):
        self.begin("p1")
        write(self.readme, "# foo\n\nMore.\n")
        self.assertEqual(self.stop(prompt_id="p2"), {})

    def test_a_turn_start_within_the_turn_keeps_the_base(self):
        self.begin("p1")
        write(self.readme, "# foo\n\nMore.\n")
        self.begin("p1")
        self.assertEqual(self.stop(prompt_id="p1")["decision"], "block")

    def test_antigravity_does_not_use_an_earlier_turns_base(self):
        self.begin(agent="antigravity")
        self.assertEqual(self.stop(agent="antigravity"), {})
        # The next turn's start was not seen: the count did not move.
        write(self.readme, "# foo\n\nMore.\n")
        self.assertEqual(self.stop(agent="antigravity"), {})
        self.assertNotIn(translation_hooks.TURN_BASE, self.state("antigravity"))

    def test_a_document_changed_before_the_turn_is_left(self):
        write(self.readme, "# foo\n\nBefore.\n")
        self.begin("p1")
        self.assertEqual(self.stop(prompt_id="p1"), {})
        self.begin("p2")
        write(self.readme, "# foo\n\nIn the turn.\n")
        self.assertEqual(self.stop(prompt_id="p2")["decision"], "block")

    def test_a_change_between_turns_is_left(self):
        self.begin("p1")
        self.assertEqual(self.stop(prompt_id="p1"), {})
        write(self.readme, "# foo\n\nBy hand.\n")
        self.begin("p2")
        self.assertEqual(self.stop(prompt_id="p2"), {})

    def test_a_new_document(self):
        self.begin()
        write(self.guide, "# Guide\n")
        out = self.stop(prompt_id="p1")
        self.assertIn(self.guide, out["reason"])

    def test_a_deleted_document_is_left(self):
        self.begin()
        os.remove(self.readme)
        self.assertEqual(self.stop(prompt_id="p1"), {})

    def test_a_committed_write_is_left(self):
        self.begin()
        write(self.readme, "# foo\n\nMore.\n")
        git(self.checkout, "commit", "-q", "-am", "more")
        self.assertEqual(self.stop(prompt_id="p1"), {})

    def test_a_change_after_a_commit_counts(self):
        self.begin()
        write(self.readme, "# foo\n\nMore.\n")
        git(self.checkout, "commit", "-q", "-am", "more")
        write(self.readme, "# foo\n\nAgain.\n")
        self.assertEqual(self.stop(prompt_id="p1")["decision"], "block")

    def test_a_soft_reset_to_the_same_content_is_left(self):
        write(self.readme, "# foo\n\nMore.\n")
        git(self.checkout, "commit", "-q", "-am", "more")
        self.begin()
        git(self.checkout, "reset", "-q", "--soft", "HEAD~1")
        self.assertEqual(self.stop(prompt_id="p1"), {})

    def test_an_unmerged_document_is_left(self):
        git(self.checkout, "checkout", "-q", "-b", "other")
        write(self.readme, "# foo\n\nOther.\n")
        git(self.checkout, "commit", "-q", "-am", "other")
        git(self.checkout, "checkout", "-q", "main")
        write(self.readme, "# foo\n\nMain.\n")
        git(self.checkout, "commit", "-q", "-am", "main")
        self.begin()
        git(self.checkout, "merge", "-q", "other", check=False)
        self.assertIn("<<<<<<<", read(self.readme))
        self.assertEqual(self.stop(prompt_id="p1"), {})

    def test_too_many_changed_files_keep_no_base(self):
        with mock.patch.object(translation_hooks, "MAX_BASE", 1):
            write(self.guide, "# Guide\n")
            write(self.readme, "# foo\n\nBefore.\n")
            self.begin()
        self.assertNotIn(translation_hooks.TURN_BASE, self.state())
        write(self.readme, "# foo\n\nMore.\n")
        self.assertEqual(self.stop(prompt_id="p1"), {})

    def test_no_time_for_git_keeps_no_base(self):
        with mock.patch.object(deadline, "remaining", return_value=0.4):
            out = self.begin()
        # The turn's other context still comes.
        self.assertIn("The handoff note for this branch", self.context(out)[0])
        self.assertNotIn(translation_hooks.TURN_BASE, self.state())

    def test_pathspec_settings_are_ignored(self):
        write(self.readme, "# foo\n\nMore.\n")
        with mock.patch.dict(os.environ, {"GIT_LITERAL_PATHSPECS": "1"}):
            found = translation_hooks.scan(self.checkout, 10.0)
        assert found is not None
        self.assertEqual(list(found.docs), ["README.md"])

    def test_a_failed_check_keeps_what_stop_found(self):
        self.begin()
        write(self.readme, "# foo\n\nMore.\n")
        with mock.patch.object(tr, "catalog", side_effect=OSError("busy")):
            self.assertIn(
                "could not be checked", self.stop(prompt_id="p1")["systemMessage"]
            )
        self.assertIn(os.path.realpath(self.readme), self.state()["written"])
        self.assertEqual(self.stop(prompt_id="p1")["decision"], "block")

    def test_a_reason_told_after_a_write_is_not_repeated(self):
        write(self.guide_obstruction, "x\n")
        self.begin()
        [line] = self.context(self.edit("# Guide\n", path=self.guide, turn="p1"))
        self.assertIn("is no directory", line)
        write(self.guide, "# Guide\n\nMore.\n")
        self.assertEqual(self.stop(prompt_id="p1"), {})

    def test_a_mode_change_or_untracking_is_left(self):
        self.begin()
        os.chmod(self.readme, 0o755)
        self.assertEqual(self.stop(prompt_id="p1"), {})
        self.begin("p2")
        git(self.checkout, "rm", "-q", "--cached", "README.md")
        self.assertEqual(self.stop(prompt_id="p2"), {})

    def test_a_later_stop_counts_what_changed_since(self):
        self.begin()
        write(self.readme, "# foo\n\nMore.\n")
        self.assertEqual(self.stop(prompt_id="p1")["decision"], "block")
        self.stop(active=True, prompt_id="p1")
        write(self.readme, "# foo\n\nOther.\n")
        out = self.stop(active=True, prompt_id="p1")
        self.assertIn(
            "which this session wrote, has no matching translation",
            out["systemMessage"],
        )

    def test_a_renamed_document_with_a_space(self):
        self.begin()
        git(self.checkout, "mv", "README.md", "Read me.md")
        out = self.stop(prompt_id="p1")
        self.assertIn(os.path.join(self.checkout, "Read me.md"), out["reason"])

    def test_a_detached_head_keeps_no_base(self):
        self.detach()
        self.begin()
        self.assertNotIn(translation_hooks.TURN_BASE, self.state())

    def test_git_running_out_of_time_keeps_no_base(self):
        real = gitmod.run

        def slow(args, *rest, **kw):
            if args[:1] == ["status"]:
                raise subprocess.TimeoutExpired(args, 1.0)
            return real(args, *rest, **kw)

        with mock.patch.object(gitmod, "run", slow):
            self.begin()
        self.assertNotIn(translation_hooks.TURN_BASE, self.state())

    def test_slow_digests_count_against_the_time_limit(self):
        write(self.readme, "# foo\n\nMore.\n")
        write(self.guide, "# Guide\n")
        real = translation_hooks._digest_kept

        def slow(worktree, rel):
            time.sleep(0.3)
            return real(worktree, rel)

        with mock.patch.object(translation_hooks, "_digest_kept", slow):
            self.assertIsNone(translation_hooks.scan(self.checkout, 0.5))

    def test_a_failed_scan_at_stop_drops_the_base(self):
        self.begin()
        write(self.readme, "# foo\n\nMore.\n")
        with mock.patch.object(translation_hooks, "scan", return_value=None):
            self.assertEqual(self.stop(prompt_id="p1"), {})
        self.assertNotIn(translation_hooks.TURN_BASE, self.state())

    def test_a_base_naming_no_object_is_dropped(self):
        state = {
            translation_hooks.TURN_BASE: {
                "turn": "p1",
                "worktree": self.checkout,
                "head": "--output=x",
                "docs": {},
                "stopped": False,
            }
        }
        self.assertIsNone(translation_hooks._turn_base(state))
        self.assertEqual(state, {})

    def test_antigravity_counts_a_later_stop_however_it_ended(self):
        self.begin(agent="antigravity")
        self.assertEqual(self.stop(agent="antigravity"), {})
        write(self.readme, "# foo\n\nMore.\n")
        self.call("Stop", agent="antigravity", executionNum=1)
        self.assertIn(
            os.path.realpath(self.readme), self.state("antigravity")["written"]
        )

    def test_a_file_tool_write_is_counted_once(self):
        self.begin()
        self.edit()
        out = self.stop(prompt_id="p1")
        listed = [line for line in out["reason"].splitlines() if line.startswith("- ")]
        self.assertEqual(len(listed), 1)


if __name__ == "__main__":
    unittest.main()
