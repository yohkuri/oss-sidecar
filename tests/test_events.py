import json
import os
import subprocess
import sys
import tempfile
import threading
import unittest
from unittest import mock

from helpers import HANDOFF_MANIFEST, MANIFEST, SRC, RepoTestCase, call_hook, git, handoff_note, hook_context, sh, write

from oss_sidecar import deadline, events, link, session, session_start
from oss_sidecar import git as gitmod
from oss_sidecar.agents import codex
from oss_sidecar.modules import handoff

class SessionFileTest(unittest.TestCase):
    def setUp(self):
        self.store = os.path.realpath(self.enterContext(tempfile.TemporaryDirectory(prefix="oss-sidecar-test-")))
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
            with session.update(self.store, "claude", bad) as state:
                self.assertIsNone(state)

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
        with self.assertRaisesRegex(OSError, "session state exceeds"):
            with session.update(self.store, "claude", "s1") as state:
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
        with self.assertRaises(RuntimeError):
            with session.update(self.store, "claude", "s1") as state:
                state["x"] = 1
                raise RuntimeError
        self.assertEqual(session.peek(self.store, "claude", "s1"), {})
        self.assertEqual(os.listdir(os.path.dirname(self.path)), ["claude-s1.json"])

    def test_symlinks_are_not_followed(self):
        outside = os.path.join(self.store, "outside.json")
        write(outside, "{}")
        os.makedirs(os.path.dirname(self.path))
        os.symlink(outside, self.path)
        with self.assertRaises(OSError):
            with session.update(self.store, "claude", "s1"):
                pass
        self.assertIsNone(session.peek(self.store, "claude", "s1"))
        os.unlink(self.path)
        os.rmdir(os.path.dirname(self.path))
        os.symlink(self.store, os.path.dirname(self.path))
        with self.assertRaises(OSError):
            with session.update(self.store, "claude", "s1"):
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
        dir_fd = os.open(os.path.join(self.store, ".state", "sessions"), os.O_RDONLY | os.O_DIRECTORY)
        self.addCleanup(os.close, dir_fd)
        os.rmdir(os.path.join(self.store, ".state", "sessions"))
        with self.assertRaises(FileNotFoundError):
            session._lock("claude-s1.json", dir_fd)

    def test_link_keys_agree(self):
        self.assertEqual(session.LINK_KEY, link.STORE_KEY)

    def test_only_the_first_link_is_looked_at(self):
        links = {"/a": "/store-a", "/b": "/store-b"}
        held = {"/store-a": {}, "/store-b": {session.NEXT_CALL: ["x"]}}
        with (
            mock.patch("os.path.isdir", return_value=True),
            mock.patch.object(gitmod, "config_get", side_effect=lambda d, key: links[d]),
            mock.patch("os.path.realpath", side_effect=lambda p: p),
            mock.patch.object(session, "peek", side_effect=lambda store, agent, sid: held[store]),
        ):
            self.assertFalse(session.held_for_next_call("antigravity", ["/a", "/b"], "s1"))
            self.assertTrue(session.held_for_next_call("antigravity", ["/b", "/a"], "s1"))


class ChangedPathsTest(unittest.TestCase):
    def test_rename_sources_are_left_out(self):
        data = b"R  new.md\0old.md\0 M a.md\0 R moved.md\0was.md\0?? b c.md\0"
        self.assertEqual(list(gitmod.status_paths(data)), ["new.md", "a.md", "moved.md", "b c.md"])
        self.assertEqual(list(gitmod.status_paths(b"")), [])


class PatchPathsTest(unittest.TestCase):
    def test_header_paths_are_trimmed_as_codex_does(self):
        patch = (
            "*** Begin Patch\n*** Add File: a.md  \n+x\n*** Delete File: b.md\n"
            "*** Update File: c.md\n*** Move to: d.md\r\n@@\n-x\n+y\n*** Add File:   \n*** End Patch"
        )
        payload = {"tool_name": "apply_patch", "tool_input": {"command": patch}}
        self.assertEqual(codex.written(payload), ["a.md", "b.md", "c.md", "d.md"])
        self.assertEqual(codex.written({**payload, "tool_response": "Exit code: 0\nOutput:\nSuccess."}), ["a.md", "b.md", "c.md", "d.md"])
        self.assertEqual(codex.written({**payload, "tool_response": "Exit code: 1\nOutput:\nfailed to find context"}), [])
        self.assertEqual(codex.written({"tool_name": "Bash", "tool_input": {"command": patch}}), [])


class EventsTest(RepoTestCase):
    manifest = HANDOFF_MANIFEST

    def setUp(self):
        super().setUp()
        self.checkout, self.store = self.make_linked(self.manifest)
        self.note = os.path.join(self.store, "handoff", "main.md")

    def call(self, event, agent="claude", sid="s1", **fields):
        cwd = self.checkout
        if agent == "antigravity":
            payload = {"conversationId": sid, "cwd": cwd, "workspacePaths": [cwd]}
        else:
            payload = {"session_id": sid, "cwd": cwd}
        payload.update(fields)
        return call_hook(agent, event, payload, cwd)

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


class StateTest(EventsTest):
    def test_session_start_records_what_it_told(self):
        self.write_note()
        self.commit_store()
        self.call("SessionStart")
        state = self.state()
        self.assertEqual(state["told"], {"branch": "refs/heads/main", "note": self.note})
        self.assertEqual(state["start"], ["refs/heads/main", git(self.checkout, "rev-parse", "HEAD")])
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
        git(self.checkout, "remote", "set-url", "origin", "https://github.com/example/other.git")
        out = self.call("Stop")
        self.assertEqual(list(out), ["systemMessage"])
        self.assertIn("does not check out", out["systemMessage"])

    def test_a_tool_call_without_a_write_runs_no_git(self):
        with mock.patch.object(gitmod, "run") as run:
            out = self.call("PostToolUse", tool_name="Bash", tool_input={"command": "ls"})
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
        self.assertIn("uncommitted changes: draft.md.", self.context(self.call("UserPromptSubmit"))[0])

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
        proc = sh([sys.executable, "-c", code, self.checkout], self.checkout, env={**os.environ, "PYTHONPATH": SRC})
        out, loaded = json.loads(proc.stdout)
        self.assertEqual(out, {})
        self.assertFalse({"oss_sidecar.events", "oss_sidecar.link"} & set(loaded), loaded)

    def test_a_save_error_keeps_held_notices_for_the_next_call(self):
        write(os.path.join(self.store, "draft.md"), "x\n")
        self.call("Stop")
        with mock.patch.object(session, "_replace", side_effect=OSError("save failed")):
            out = self.call("UserPromptSubmit")
        self.assertNotIn("hookSpecificOutput", out)
        self.assertIn("save failed", out["systemMessage"])
        self.assertIn("uncommitted changes: draft.md.", self.context(self.call("UserPromptSubmit"))[0])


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
        self.assertIn(f"{self.other} is the handoff note of another branch, not of main", line)
        self.assertIn(f"this branch's note is {self.note}", line)
        self.assertEqual(out["systemMessage"], line)

    def test_a_path_outside_the_notes_is_left_alone(self):
        readme = os.path.join(self.checkout, "README.md")
        nested = os.path.join(self.store, "handoff", "sub", "x.md")
        write(nested, "x\n")
        with mock.patch.object(events, "verify") as verify:
            self.assertEqual(self.call("PostToolUse", **self.write_payload(readme)), {})
            self.assertEqual(self.call("PostToolUse", **self.write_payload(nested)), {})
        verify.assert_not_called()

    def test_this_branch_note_through_a_symlinked_directory(self):
        real = os.path.join(self.store, "notes")
        os.makedirs(real)
        os.symlink("notes", os.path.join(self.store, "handoff"))
        self.start_with_note()
        self.write_note(body="## Next\n\n- more\n")
        self.assertEqual(self.call("PostToolUse", **self.write_payload(os.path.join(real, "main.md"))), {})
        self.commit_store()
        self.assertEqual(self.call("Stop"), {})

    def test_deleting_this_branch_note_through_a_symlinked_directory(self):
        os.makedirs(os.path.join(self.store, "notes"))
        os.symlink("notes", os.path.join(self.store, "handoff"))
        self.start_with_note()
        os.remove(self.note)
        patch = f"*** Begin Patch\n*** Delete File: {self.note}\n*** End Patch"
        out = self.call("PostToolUse", agent="codex", tool_name="apply_patch", tool_input={"command": patch})
        self.assertEqual(out, {})

    def test_codex_patch_paths_are_relative_to_the_session(self):
        self.write_note(self.other, ref="refs/heads/topic")
        relative = os.path.relpath(self.other, self.checkout)
        patch = f"*** Begin Patch\n*** Add File: {relative} \n+branch: refs/heads/topic\n*** End Patch"
        out = self.call("PostToolUse", agent="codex", tool_name="apply_patch", tool_input={"command": patch})
        [line] = self.context(out)
        self.assertIn(f"{self.other} is the handoff note of another branch", line)

    def test_antigravity_gives_the_notice_at_the_next_invocation(self):
        self.write_note(self.other, ref="refs/heads/topic")
        tool = {"name": "write_file", "args": {"Path": self.other, "Content": "x"}}
        self.assertEqual(self.call("PostToolUse", agent="antigravity", toolCall=tool), {})
        out = self.call("PreInvocation", agent="antigravity", invocationNum=1)
        self.assertIn("another branch", self.antigravity_context(out))
        self.assertEqual(self.call("PreInvocation", agent="antigravity", invocationNum=2), {})

    def test_antigravity_skips_a_failed_write(self):
        self.write_note(self.other, ref="refs/heads/topic")
        tool = {"name": "edit_file", "args": {"Path": self.other}}
        self.call("PostToolUse", agent="antigravity", toolCall=tool, error="target not found")
        self.assertEqual(self.call("PreInvocation", agent="antigravity", invocationNum=1), {})

    def test_an_invocation_with_nothing_held_does_not_check_the_link(self):
        with mock.patch.object(events, "find_link") as find:
            self.assertEqual(self.call("PreInvocation", agent="antigravity", invocationNum=3), {})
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
        self.assertEqual(list(out), ["systemMessage"])  # never a decision or context at Stop
        self.assertIn(f"the handoff note {self.note} changed since this session last read or wrote it", out["systemMessage"])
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
        self.assertIn(f"the handoff note for topic is missing: {topic}", out["systemMessage"])
        self.assertEqual(self.call("Stop"), {})
        lines = self.context(self.call("UserPromptSubmit"))
        self.assertEqual(lines, [out["systemMessage"], session_start.NOTE.format(path=topic, verdict="missing")])

    def test_without_session_start_the_first_stop_takes_the_start(self):
        self.write_note()
        self.commit_store()
        self.assertEqual(self.call("Stop"), {})
        self.assertEqual(self.state()["start"], ["refs/heads/main", git(self.checkout, "rev-parse", "HEAD")])
        git(self.checkout, "checkout", "-q", "-b", "topic")
        self.assertIn("the handoff note for topic is missing", self.call("Stop")["systemMessage"])

    def test_new_commit_makes_the_note_stale(self):
        self.start_with_note()
        write(os.path.join(self.checkout, "a.txt"), "a\n")
        git(self.checkout, "add", "a.txt")
        git(self.checkout, "commit", "-q", "-m", "a")
        self.assertIn("the handoff note for main is stale", self.call("Stop")["systemMessage"])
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
        self.assertEqual(out["systemMessage"], f"oss-sidecar: the sidecar {self.store} has uncommitted changes: draft.md.")
        write(draft, "y\n")  # the same path and state
        self.assertEqual(self.call("Stop"), {})
        for i in range(6):
            write(os.path.join(self.store, f"n{i}.md"), "x\n")
        self.assertIn("draft.md, n0.md, n1.md, n2.md, n3.md and 2 more.", self.call("Stop")["systemMessage"])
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
        self.assertEqual(self.call("PreInvocation", agent="antigravity", invocationNum=2), {})
        out = self.call("PreInvocation", agent="antigravity", invocationNum=0)
        self.assertIn("draft.md", self.antigravity_context(out))

    def test_held_notices_are_capped(self):
        with session.update(self.store, "claude", "s1") as state:
            events._hold(state, events.NEXT_TURN, [f"m{i}" for i in range(events.HELD_MAX + 5)])
        self.assertEqual(self.state()["pending"][0], "m5")

    def test_session_start_again_keeps_the_start(self):
        self.start_with_note()
        write(os.path.join(self.checkout, "a.txt"), "a\n")
        git(self.checkout, "add", "a.txt")
        git(self.checkout, "commit", "-q", "-m", "a")
        self.call("SessionStart")  # as after compaction
        self.assertIn("the handoff note for main is stale", self.call("Stop")["systemMessage"])

    def test_a_session_started_detached(self):
        git(self.checkout, "checkout", "-q", "--detach")
        self.call("SessionStart")
        git(self.checkout, "checkout", "-q", "-b", "topic")
        self.assertIn("the handoff note for topic is missing", self.call("Stop")["systemMessage"])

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
            self.assertIn("the handoff note for topic is missing", self.call("Stop")["systemMessage"])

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
                return subprocess.CompletedProcess(args, 128, b"", b"fatal: index file corrupt")
            return real(args, *rest, **kwargs)

        with mock.patch.object(events.git, "run", run):
            self.assertIn("`git status` failed in the sidecar", self.call("Stop")["systemMessage"])
            self.assertEqual(self.call("Stop"), {})


class NextTurnTest(EventsTest):
    def test_branch_change_is_told_once(self):
        self.call("SessionStart")
        git(self.checkout, "checkout", "-q", "-b", "topic")
        topic = os.path.join(self.store, "handoff", "topic.md")
        self.assertEqual(self.context(self.call("UserPromptSubmit")), [session_start.NOTE.format(path=topic, verdict="missing")])
        self.assertEqual(self.call("UserPromptSubmit"), {})

    def test_detached_head(self):
        self.call("SessionStart")
        git(self.checkout, "checkout", "-q", "--detach")
        self.assertEqual(self.context(self.call("UserPromptSubmit")), [session_start.DETACHED])

    def test_antigravity_tells_only_at_the_turn_start(self):
        self.call("SessionStart", agent="antigravity")
        git(self.checkout, "checkout", "-q", "-b", "topic")
        self.assertEqual(self.call("PreInvocation", agent="antigravity", invocationNum=1), {})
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
        write(os.path.join(self.store, ".sidecar", "manifest.toml"), HANDOFF_MANIFEST.replace("version = 1", "version = 2"))
        self.commit_store()
        self.call("SessionStart")
        self.assertNotIn("start", self.state())
        self.assertNotIn("seen", self.state())
        git(self.checkout, "checkout", "-q", "-b", "topic")
        topic = os.path.join(self.store, "handoff", "topic.md")
        self.assertEqual(self.call("Stop"), {})
        self.assertEqual(self.context(self.call("UserPromptSubmit")), [session_start.NOTE.format(path=topic, verdict="unknown")])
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
        self.assertIn("uncommitted changes: draft.md.", self.call("Stop")["systemMessage"])


if __name__ == "__main__":
    unittest.main()
