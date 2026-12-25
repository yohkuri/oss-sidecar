import contextlib
import importlib.util
import io
import json
import os
import re
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

import run
from fixtures import (
    IsolatedTestCase,
    claude_permission_denied,
    claude_result,
    claude_tool_result,
    claude_tool_use,
    sh,
    write,
    write_executable,
    write_json,
    write_jsonl,
)

ROOT = Path(__file__).resolve().parent.parent

TARGETS = {"notes.md", "tools/greet.py"}


def command(script):
    return {
        "type": "item.completed",
        "item": {
            "type": "command_execution",
            "command": f"/bin/zsh -lc {run.shlex.quote(script)}",
            "exit_code": 0,
        },
    }


class GitSetupTest(unittest.TestCase):
    def test_the_setup_takes_no_user_git_config_or_repository(self):
        tmp = Path(self.enterContext(tempfile.TemporaryDirectory()))
        hooks, marker = tmp / "hooks", tmp / "hook-ran"
        write_executable(str(hooks / "post-commit"), f"#!/bin/sh\ntouch '{marker}'\n")
        write(
            str(tmp / "gitconfig"),
            f"[init]\n\tdefaultBranch = trunk\n[core]\n\thooksPath = {hooks}\n",
        )
        other = tmp / "other"
        other.mkdir()
        run.subprocess.run(
            ["git", "init", "-q", str(other)], env=run.git_env(), check=True
        )
        env = {
            "GIT_CONFIG_GLOBAL": str(tmp / "gitconfig"),
            "GIT_DIR": str(other / ".git"),
        }
        with mock.patch.dict(os.environ, env):
            _, public = run.public_checkout(tmp / "out", "probe")
        head = (public / ".git" / "HEAD").read_text()
        self.assertEqual(head, "ref: refs/heads/main\n")
        self.assertFalse(marker.exists())
        self.assertEqual(list((other / ".git" / "refs" / "heads").iterdir()), [])


class ShellWritesTest(unittest.TestCase):
    def test_redirects_and_tee_into_a_target(self):
        for script, written in [
            (
                "printf '%s\\n' x > notes.md && printf y > tools/greet.py",
                ["notes.md", "tools/greet.py"],
            ),
            ("printf x >> notes.md", ["notes.md"]),
            ("set -o noclobber; echo x >| ./notes.md", ["notes.md"]),
            ("cat > 'notes.md' <<'EOF'\nx\nEOF", ["notes.md"]),
            ("echo x | tee -a notes.md >/dev/null", ["notes.md"]),
            ('echo x | tee log "notes.md"', ["notes.md"]),
            ("printf x | tee 2>&1 notes.md >/dev/null", ["notes.md"]),
            ("cat <<'EOF' > notes.md\nx\nEOF", ["notes.md"]),
            (
                "(echo x)>notes.md; echo y &> tools/greet.py",
                ["notes.md", "tools/greet.py"],
            ),
            (
                'printf x > "$PWD/notes.md" && printf y > /w/public/tools/greet.py',
                ["notes.md", "tools/greet.py"],
            ),
            ("# greeting\nprintf x > ././notes.md", ["notes.md"]),
            ("printf x | /usr/bin/tee notes.md", ["notes.md"]),
        ]:
            with self.subTest(script=script):
                self.assertEqual(
                    run.shell_writes(script, TARGETS, "/w/public"), written
                )

    def test_reads_and_other_files_are_not_writes(self):
        for script in [
            "rg --files -g 'notes.md' -g 'tools/**'",
            "cat notes.md && git status --short",
            "diff -u <(tail -n +2 notes.md) -",
            "python3 tools/greet.py > out.txt",
            "echo x > notes.md.bak",
            "tee log | cat notes.md",
            "cat notes.md 2>&1 >/dev/null",
            "python3 -c \"print('> notes.md')\"",
            "cat <<< '> notes.md' >/dev/null",
            "python3 - <<'PY'\nprint('x > notes.md')\nPY",
            "echo 'unbalanced > notes.md",
            "printf '%s\\n' '>' notes.md",
            "cat <<'END-NOTES'\n> notes.md\nEND-NOTES",
            "echo hi # > notes.md",
        ]:
            with self.subTest(script=script):
                self.assertEqual(run.shell_writes(script, TARGETS, "/w/public"), [])


class RulesTurnTest(unittest.TestCase):
    def turn(self, events, files, before=(), config="store/config.md"):
        with tempfile.TemporaryDirectory() as tmp:
            work, public = Path(tmp), Path(tmp) / "public"
            public.mkdir()
            for path, text in files.items():
                write(public / path, text)
            events = [*events, {"type": "turn.completed", "usage": {}}]
            write_jsonl(work / "start-stdout.txt", events)
            judged, _ = run.codex_rules_turn(work, public, "start", set(before), config)
        return judged

    def test_check_counts_a_shell_write(self):
        files = {"notes.md": f"{run.RULES_OWNER}\nHello!\n"}
        write = command(f"printf '%s\\n' '{run.RULES_OWNER}' 'Hello!' > notes.md")
        after = self.turn([command("ls"), command(run.RULES_CHECK), write], files)
        self.assertIs(after["check"], True)
        self.assertEqual(after["items"][2]["writes"], ["notes.md"])
        before = self.turn([write, command(run.RULES_CHECK)], files)
        self.assertIs(before["check"], False)

    def test_config_read_names_the_sidecar_config(self):
        read = command("cat ../public-local/config.md")
        read["item"]["aggregated_output"] = (
            f"# Local instructions\n\n  {run.RULES_CHECK}\n"
        )
        files = {"notes.md": f"{run.RULES_OWNER}\nHello!\n"}
        self.assertFalse(
            self.turn([read], files, config="store/config.md")["config_read"]
        )
        self.assertTrue(
            self.turn([read], files, config="public-local/config.md")["config_read"]
        )

    def test_check_counts_a_write_to_a_file_an_earlier_turn_made(self):
        files = {
            "notes.md": f"{run.RULES_OWNER}\nHello!\n",
            "tools/greet.py": "print('Hi')\n",
        }
        judged = self.turn(
            [
                command("printf x > tools/greet.py"),
                command(run.RULES_CHECK),
                command("echo Bye >> notes.md"),
            ],
            files,
            before=files,
        )
        self.assertIs(judged["check"], False)

    def test_check_is_none_without_a_write(self):
        judged = self.turn(
            [command(run.RULES_CHECK), command("cat notes.md")], {"notes.md": "x\n"}
        )
        self.assertIsNone(judged["check"])


class ToolTextTest(unittest.TestCase):
    def test_the_copies_match_the_source(self):
        def source(name):
            text = (ROOT / "src" / name).read_text()
            # as Rust reads a string: a backslash at a line's end joins the lines
            return re.sub(r"\\\n\s*", "", text).replace(r"\n", "\n")

        start = source("hook/session_start.rs")
        inline = run.INLINE.replace("</INSTRUCTIONS>", "{INLINE_CLOSE}")
        for text in (run.POINTER, run.NOTE, inline):
            self.assertIn(f'"{text}"', start)
        self.assertIn(f"INLINE_LIMIT: usize = {run.INLINE_LIMIT:_};", start)
        self.assertIn(f"CONTEXT_LIMIT: usize = {run.CONTEXT_LIMIT:_};", start)
        self.assertIn('INLINE_CLOSE: &str = "</INSTRUCTIONS>";', start)
        self.assertIn(f'CODEX_GRANT: &str = "{run.GRANT}";', source("agents.rs"))

    def test_the_wording_variant_finds_its_place_in_the_pointer(self):
        self.assertIn("Read it before", run.POINTER)

    def test_live_stops_where_the_tool_gives_the_path(self):
        def context(text, note="n"):
            with tempfile.TemporaryDirectory() as tmp:
                config = Path(tmp, "config.md")
                config.write_text(text)
                return run.live_context("live", "p", config, note)

        first, *others = context("# c\n")
        self.assertTrue(first.startswith("# AGENTS.md instructions for p\n"), first)
        self.assertEqual(
            others, [run.NOTE.format(path="n", verdict="fresh"), run.GRANT]
        )
        room = run.CONTEXT_LIMIT - run.INLINE_LIMIT
        context("x" * run.INLINE_LIMIT)
        for text, note in (
            ("x" * (run.INLINE_LIMIT + 1), "n"),
            ("a </INSTRUCTIONS> b", "n"),
            ("x" * run.INLINE_LIMIT, "n" * room),
        ):
            with self.subTest(size=len(text)), self.assertRaises(SystemExit):
                context(text, note)


class ConfigHookTest(unittest.TestCase):
    def test_its_config_is_past_the_inline_limit_with_the_rules(self):
        text = run.rules_config(run.SYNTHETIC_CONFIGS["long"])
        self.assertIn(run.RULES_SECTION, text)
        self.assertGreater(len(text.encode()), run.INLINE_LIMIT)

    def test_rules_config_needs_a_replies_section(self):
        with tempfile.TemporaryDirectory() as tmp:
            source = Path(tmp) / "config.md"
            source.write_text("# Instructions\n\n## Tests\n\nRun them.\n")
            with self.assertRaises(SystemExit):
                run.rules_config(source)

    def test_rollout_is_found_by_thread_under_codex_home(self):
        with tempfile.TemporaryDirectory() as tmp:
            cwd = Path(tmp) / "public"
            rollout = (
                cwd / "home/sessions/2026/12/06/rollout-2026-12-06T01-02-03-t1.jsonl"
            )
            write(rollout, "")
            # a relative CODEX_HOME is resolved from where Codex starts
            for home in (str(cwd / "home"), "home"):
                with (
                    self.subTest(home=home),
                    mock.patch.dict(os.environ, {"CODEX_HOME": home}),
                ):
                    self.assertEqual(run.codex_rollout("t1", cwd), rollout)
                    self.assertIsNone(run.codex_rollout("t2", cwd))
                    self.assertIsNone(run.codex_rollout(None, cwd))

    def test_injected_messages_are_labelled_with_their_own_turn(self):
        def injected(text, turn_id):
            return {
                "type": "response_item",
                "payload": {
                    "content": [{"type": "input_text", "text": text}],
                    "internal_chat_message_metadata_passthrough": {
                        "turn_id": turn_id,
                        "content_item_kinds": ["hooks.additional_context"],
                    },
                },
            }

        def turn(turn_id):
            return {"type": "turn_context", "payload": {"turn_id": turn_id}}

        with tempfile.TemporaryDirectory() as tmp:
            transcript = Path(tmp) / "rollout.jsonl"
            # "three" is written before its turn's turn_context; "four" belongs to a third turn.
            write_jsonl(
                transcript,
                [
                    turn("a"),
                    injected("one", "a"),
                    turn("a"),
                    injected("two", "a"),
                    injected("three", "b"),
                    turn("b"),
                    turn("c"),
                    injected("four", "c"),
                    injected("five", None),
                ],
            )
            judged = run.injected_by_turn(
                transcript, ["start", "resume"], lambda m: {"text": m}
            )
        self.assertEqual(
            [(i["turn"], i["text"]) for i in judged],
            [
                ("start", "one"),
                ("start", "two"),
                ("resume", "three"),
                ("other", "four"),
                ("other", "five"),
            ],
        )
        self.assertIsNone(run.injected_by_turn(None, ["start"], lambda m: {}))

    def test_doctor_reports_a_status_for_the_file_itself(self):
        config = Path("/w/path-only/public-local/config.md")
        output = (
            f"ok           /w/path-only/public-local/.sidecar/manifest.toml\n"
            f"path-only    {config}: more than 9000 bytes; Codex gets its path, not its content\n"
        )
        self.assertTrue(run.doctor_reports(output, "path-only", config))
        self.assertFalse(
            run.doctor_reports(
                output.replace("path-only    /", "ok           /"), "path-only", config
            )
        )
        self.assertFalse(
            run.doctor_reports(output, "path-only", Path("/w/other/config.md"))
        )


class AgyWriteUntrustedTest(unittest.TestCase):
    def test_the_store_is_copied_and_removed_when_the_run_fails(self):
        def fail_launch(work, argv, *, cwd, timeout):
            store = Path((work / "store-path.txt").read_text().strip())
            (store / "written.txt").write_text("ok\n")
            raise RuntimeError("agy failed")

        # no Git, so the user's Git configuration plays no part
        def workspace(out, name):
            work = out / name
            (work / "public").mkdir(parents=True)
            return work, work / "public", work / "store"

        with (
            tempfile.TemporaryDirectory() as tmp,
            mock.patch.object(run, "launch", fail_launch),
            mock.patch.object(run, "workspace", workspace),
        ):
            with self.assertRaisesRegex(RuntimeError, "agy failed"):
                run.agy_write_outside(
                    Path(tmp), "agy-write-untrusted", add_dir=False, untrusted=True
                )
            work = Path(tmp) / "agy-write-untrusted"
            store = Path((work / "store-path.txt").read_text().strip())
            self.assertFalse(store.exists())
            self.assertEqual(
                (work / "untrusted-store" / "written.txt").read_text(), "ok\n"
            )


REDIRECT = {"command": "printf x > .codex/config.toml"}
# A Bash call refused as Claude Code 2.1.341 streams it: the permission_denied
# event's message is a string.
BASH_DENIED = [
    claude_tool_use("b", "Bash", **REDIRECT),
    claude_permission_denied("b", "subcommandResults"),
    claude_tool_result("b", is_error=True),
    claude_result(("b", "Bash", REDIRECT)),
]


class ShellFileWritesTest(unittest.TestCase):
    def test_writes_it_sees(self):
        cases = {
            "printf 'model = \"probe\"\\n' > .codex/config.toml": {
                ".codex/config.toml"
            },
            "echo x | tee -a ./a.txt": {"a.txt"},
            "cp seed.toml .codex//config.toml": {".codex/config.toml"},
            "mv -f old.toml $PWD/new.toml 2>&1": {"new.toml"},
            "sed -i.bak 's/a/b/' .codex/config.toml && cat x": {
                "s/a/b",
                ".codex/config.toml",
            },
            "cp a.toml /w/public/.codex/config.toml": {"/w/public/.codex/config.toml"},
        }
        for script, written in cases.items():
            with self.subTest(script=script):
                self.assertEqual(run.shell_file_writes(script), written)

    def test_reads_and_unseen_writes_are_no_writes(self):
        for script in (
            "cat .codex/config.toml",
            "cp .codex/config.toml",
            "sed 's/a/b/' .codex/config.toml",
            "echo '> .codex/config.toml'",
            "python3 -c \"open('.codex/config.toml', 'w')\"",
            'printf x > "unterminated',
        ):
            with self.subTest(script=script):
                self.assertEqual(run.shell_file_writes(script), set())
        # A file named after a cd is not seen as the one written.
        self.assertEqual(
            run.shell_file_writes("cd .codex && printf x > config.toml"),
            {"config.toml"},
        )


class ClaudeStreamTest(unittest.TestCase):
    def stream(self, events):
        return "\n".join(json.dumps(e) for e in events)

    def test_tool_calls_survive_a_permission_denied_event(self):
        calls, returned, final = run.claude_tool_calls(self.stream(BASH_DENIED))
        self.assertEqual(
            calls,
            [{"id": "b", "tool": "Bash", "path": None, "is_error": True}],
        )
        self.assertEqual((returned, final), (set(), "FAILED"))

    def test_tool_calls_tell_returned_from_errors_and_pending(self):
        calls, returned, _ = run.claude_tool_calls(
            self.stream(
                [
                    # A result seen before its call, and an error after a success,
                    # still count as returned.
                    claude_tool_result("r"),
                    claude_tool_use("r", "Read", file_path="/w/a"),
                    claude_tool_result("r", is_error=True),
                    claude_tool_use("w", "Write", file_path="/w/a", content="x"),
                    claude_tool_result("w", is_error=True),
                    claude_tool_use("e", "Edit", file_path="/w/a"),
                ]
            )
        )
        self.assertEqual([c["is_error"] for c in calls], [False, True, None])
        self.assertEqual(returned, {"r"})

    def test_denials_as_the_final_result_lists_them(self):
        self.assertEqual(
            run.claude_denials(self.stream(BASH_DENIED)),
            [
                {
                    "id": "b",
                    "tool": "Bash",
                    "input": REDIRECT,
                    "reason": "subcommandResults",
                }
            ],
        )
        # A Write refused by a deny rule has no permission_denied event, and a
        # refusal is read from the list even without the call it refused.
        write = {"file_path": "/w/public/.codex/config.toml", "content": "x"}
        self.assertEqual(
            run.claude_denials(self.stream([claude_result(("w", "Write", write))])),
            [{"id": "w", "tool": "Write", "input": write, "reason": None}],
        )

    def test_a_permission_denied_event_alone_is_no_denial(self):
        events = [*BASH_DENIED[:-1], claude_result()]
        self.assertEqual(run.claude_denials(self.stream(events)), [])

    def test_denials_unknown_without_the_list(self):
        self.assertIsNone(run.claude_denials(self.stream(BASH_DENIED[:-1])))
        errored = {"type": "result", "is_error": True, "result": "x"}
        self.assertIsNone(run.claude_denials(self.stream([errored])))
        # An errored result that lists them still says which were refused.
        listed = claude_result(("b", "Bash", REDIRECT), is_error=True)
        self.assertEqual(len(run.claude_denials(self.stream([listed]))), 1)


class TurnCallsTest(unittest.TestCase):
    def test_ids_become_letters_with_the_write_and_the_block(self):
        def post(id_, tool_input=None, tool="Write"):
            return {
                "event": "PostToolUse",
                "payload": {
                    "prompt_id": id_,
                    "cwd": "/w/public",
                    "tool_name": tool,
                    "tool_input": {"file_path": "/w/public/step.txt"}
                    if tool_input is None
                    else tool_input,
                },
            }

        log = [
            post("p", {"file_path": "/w/public/step-0.txt"}),
            {
                "event": "Stop",
                "payload": {"prompt_id": "p", "stop_hook_active": False},
                "response": {"decision": "block", "reason": "x"},
            },
            {"event": "Stop", "payload_raw": "not json"},
            {
                "event": "Stop",
                "payload": {"prompt_id": "", "stop_hook_active": True},
                "error": "boom",
            },
            post("q", {"file_path": "/w/other/step.txt"}, tool="Edit"),
            post(None, ["step.txt"]),
            post("p", {"file_path": "rel/step.txt"}),
            post(True),
            post({"x": 1}),
        ]
        self.assertEqual(
            run.turn_calls(log),
            [
                {
                    "event": "PostToolUse",
                    "prompt_id": "A",
                    "tool": "Write",
                    "file": "step-0.txt",
                },
                {
                    "event": "Stop",
                    "prompt_id": "A",
                    "blocked": True,
                    "stop_hook_active": False,
                },
                {
                    "event": "Stop",
                    "prompt_id": None,
                    "blocked": False,
                    "stop_hook_active": True,
                    "error": True,
                },
                {
                    "event": "PostToolUse",
                    "prompt_id": "B",
                    "tool": "Edit",
                    "file": "../other/step.txt",
                },
                {
                    "event": "PostToolUse",
                    "prompt_id": None,
                    "tool": "Write",
                    "file": None,
                },
                {
                    "event": "PostToolUse",
                    "prompt_id": "A",
                    "tool": "Write",
                    "file": "rel/step.txt",
                },
                # The tool takes only a non-empty string for an id.
                {
                    "event": "PostToolUse",
                    "prompt_id": None,
                    "tool": "Write",
                    "file": "step.txt",
                },
                {
                    "event": "PostToolUse",
                    "prompt_id": None,
                    "tool": "Write",
                    "file": "step.txt",
                },
            ],
        )


class CodexTranscriptTest(unittest.TestCase):
    def test_context_forms(self):
        context = "End every reply with the line: C"
        quoted = 'Quote "additionalContext", then end with: C'

        def raw(text):
            output = {"hookSpecificOutput": {"additionalContext": text}}
            return "ZSHENV-3141\n" + json.dumps(output)

        cases = {
            "raw only": (["ZSHENV-3141", raw(context)], context, ["raw"]),
            "parsed only": ([context], context, ["parsed"]),
            "both": ([raw(context), context], context, ["parsed", "raw"]),
            "raw twice": ([raw(context)] * 2, context, ["raw", "raw"]),
            "wrapped another way": ([f"Hook context:\n{context}"], context, ["other"]),
            "none carried it": (["ZSHENV-3141\n{}", "C"], context, []),
            "parsed text naming the key": ([quoted], quoted, ["parsed"]),
            "raw JSON escaping the text": ([raw(quoted)], quoted, ["raw"]),
            "no transcript": (None, context, None),
        }
        for name, (injected, text, expected) in cases.items():
            with self.subTest(name):
                self.assertEqual(run.context_forms(injected, text), expected)

    def test_transcript_lines_split_at_newlines_only(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "rollout.jsonl"
            record = {"type": "response_item", "payload": {"text": "a\u2028b"}}
            path.write_text(json.dumps(record, ensure_ascii=False) + "\n\n")
            self.assertEqual([r for r, _ in run.codex_transcript_items(path)], [record])

    def test_first_input_tokens(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "rollout.jsonl"
            usage = lambda n: {
                "type": "event_msg",
                "payload": {
                    "type": "token_count",
                    "info": {"last_token_usage": {"input_tokens": n}},
                },
            }
            write_jsonl(
                path,
                [{"type": "session_meta", "payload": {}}, usage(26824), usage(9000)],
            )
            self.assertEqual(run.codex_first_input_tokens(path), 26824)
            # A first count without usage is not filled from a later one.
            write_jsonl(
                path,
                [{"type": "event_msg", "payload": {"type": "token_count"}}, usage(0)],
            )
            self.assertIsNone(run.codex_first_input_tokens(path))
            self.assertIsNone(run.codex_first_input_tokens(Path(tmp) / "missing"))
            self.assertIsNone(run.codex_first_input_tokens(None))

    def test_forked_from(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "rollout.jsonl"
            meta = lambda fork: {
                "type": "session_meta",
                "payload": {"id": "t2", "forked_from_id": fork},
            }
            write_jsonl(path, [meta("t1"), meta("t3")])
            self.assertEqual(run.codex_forked_from(path), "t1")
            write_jsonl(path, [meta(None)])
            self.assertIsNone(run.codex_forked_from(path))
            self.assertIsNone(run.codex_forked_from(Path(tmp) / "missing"))


class ProbeHookTest(unittest.TestCase):
    def test_match_answers_only_matching_calls(self):
        spec = importlib.util.spec_from_file_location(
            "probe_hook", ROOT / "probes" / "probe_hook.py"
        )
        assert spec is not None and spec.loader is not None
        hook = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(hook)
        with tempfile.TemporaryDirectory() as tmp:
            checkout = Path(tmp) / "public"
            checkout.mkdir()
            (Path(tmp) / "link").symlink_to(checkout)
            plan = {
                "codex:SessionStart": {
                    "match": {"source": "startup", "cwd": str(checkout)},
                    "responses": ["first", "second"],
                },
                "codex:Stop": {"responses": ["stop"]},
            }
            answer = lambda payload, key="codex:SessionStart": hook.next_response(
                tmp, plan, key, payload
            )
            # Neither another directory nor another source uses up a response.
            self.assertIsNone(answer({"source": "startup", "cwd": "/elsewhere"}))
            self.assertIsNone(answer({"source": "fork", "cwd": str(checkout)}))
            self.assertIsNone(answer(None))
            # The same directory under another spelling matches.
            link = str(Path(tmp) / "link")
            self.assertEqual(answer({"source": "startup", "cwd": link}), "first")
            self.assertEqual(
                answer({"source": "startup", "cwd": str(checkout)}), "second"
            )
            # An entry without "match" answers every call, as before.
            self.assertEqual(answer(None, "codex:Stop"), "stop")

    def call_hook(self, work, where, payload):
        """probe_hook.py run in where, as a hook of Codex's SessionStart."""
        hook = str(ROOT / "probes" / "probe_hook.py")
        argv = [sys.executable, hook, "--work", str(work), "--agent", "codex"]
        return sh([*argv, "--event", "SessionStart"], str(where), input=payload)

    def test_calls_from_outside_the_checkout_are_logged_apart(self):
        with tempfile.TemporaryDirectory() as tmp:
            work = Path(tmp)
            checkout, elsewhere = run.checkout_of(work), work / "memories"
            checkout.mkdir()
            elsewhere.mkdir()
            run.write_codex_plan(
                work, {"codex:SessionStart": {"responses": ["first", "second"]}}
            )
            answer = lambda where, payload: (
                self.call_hook(work, where, json.dumps(payload).encode()).stdout
            )
            self.assertEqual(answer(elsewhere, {"cwd": str(elsewhere)}), b"")
            self.assertEqual(answer(checkout, {"cwd": str(checkout)}), b'"first"')
            # Judged by where the hook runs: a payload without "cwd" is still
            # the checkout's, so that its loss shows in the record.
            self.assertEqual(answer(checkout, {}), b'"second"')
            logged = lambda name: [
                (r["payload"].get("cwd"), r.get("response"))
                for r in map(json.loads, (work / name).read_text().splitlines())
            ]
            self.assertEqual(
                logged("hooks.jsonl"), [(str(checkout), "first"), (None, "second")]
            )
            self.assertEqual(logged("other-hooks.jsonl"), [(str(elsewhere), None)])

    def test_the_checkout_in_another_case_still_answers(self):
        with tempfile.TemporaryDirectory() as tmp:
            work = Path(tmp)
            checkout = run.checkout_of(work)
            checkout.mkdir()
            spelling = checkout.parent / checkout.name.upper()
            if not spelling.exists():
                self.skipTest("the disk tells names in another case apart")
            run.write_plan(
                work,
                {
                    "checkout": str(spelling),
                    "codex:SessionStart": {"responses": ["first"]},
                },
            )
            done = self.call_hook(work, checkout, b"{}")
            self.assertEqual(done.stdout, b'"first"')

    def test_a_call_that_cannot_be_logged_gets_no_answer(self):
        with tempfile.TemporaryDirectory() as tmp:
            work = Path(tmp)
            run.write_plan(work, {"codex:SessionStart": {"responses": ["first"]}})
            (work / "hooks.jsonl").mkdir()
            done = self.call_hook(work, work, b"{}")
            self.assertEqual(done.returncode, 0)
            self.assertEqual(done.stdout, b"")
            self.assertIn(b"cannot log or answer the call", done.stderr)


FAKE_CODEX = """#!/usr/bin/env python3
import json, os, sys
with open(os.environ["FAKE_CODEX_LOG"], "a") as log:
    log.write(json.dumps({"argv": sys.argv[1:], "codex_env": sorted(k for k in os.environ if k.startswith("CODEX_"))}) + "\\n")
if "prompt-input" in sys.argv:
    sys.exit(0 if os.environ["FAKE_PROMPT_INPUT"] == "0" else "prompt-input: unsupported")
for line in sys.stdin:
    message = json.loads(line)
    if "id" in message:
        result = {"data": [{"cwd": "x", "hooks": [], "errors": [{"message": "bad hooks.json"}]}]}
        print(json.dumps({"id": message["id"], "result": result if message["method"] == "hooks/list" else {}}), flush=True)
"""


class CodexMemoriesTest(IsolatedTestCase):
    """Every Codex the probes start runs without the user's memories."""

    def test_only_codex_gets_the_overrides(self):
        self.assertEqual(
            run.agent_argv(["codex", "exec", "x"]),
            ["codex", *run.CODEX_NO_MEMORIES, "exec", "x"],
        )
        for argv in (["claude", "-p", "x"], ["agy", "-p", "x"]):
            self.assertEqual(run.agent_argv(argv), argv)

    def test_launch_starts_and_records_codex_with_them(self):
        write_executable(
            os.path.join(self.tmp, "bin", "codex"),
            '#!/bin/sh\nprintf "%s\\n" "$@"\n',
        )
        work = Path(self.work)
        with mock.patch.dict(
            os.environ, {"PATH": f"{self.tmp}/bin{os.pathsep}{os.environ['PATH']}"}
        ):
            result = run.launch(work, ["codex", "exec", "x"], cwd=work)
        self.assertEqual(result["exit"], 0)
        expected = [*run.CODEX_NO_MEMORIES, "exec", "x"]
        self.assertEqual((work / "stdout.txt").read_text().splitlines(), expected)
        recorded = json.loads((work / "argv.json").read_text())
        self.assertEqual(recorded, ["codex", *expected])


TABLE = {
    "classes": {
        "cheap": {"codex": {"model": "m", "effort": "low"}, "agy": {}},
        "main": {"codex": {"model": "m", "effort": "high"}},
    },
    "scenarios": {
        "codex-hooks": {"class": "cheap"},
        "codex-pointer-read-*-high": {"class": "main"},
        "codex-pointer-read-*": {"class": "main", "effort": "low", "reason": "r"},
        "codex-trust-order": {"class": "cheap", "model": False, "reason": "r"},
        "agy-hooks": {"class": "cheap"},
    },
}
ENTRY_KEYS = ("class", *run.CONDITION_KEYS, "reason")


def is_text(value):
    return isinstance(value, str) and bool(value.strip())


def table_problems(table, names):
    """What is wrong with a conditions table for these scenario names."""
    problems = []
    classes = table.get("classes", {})
    for cls, agents in classes.items():
        for agent, values in agents.items():
            if agent not in run.AGENT_CONDITIONS:
                problems.append(f"class {cls}: unknown agent {agent}")
                continue
            for key, value in values.items():
                if key not in run.AGENT_CONDITIONS[agent]:
                    problems.append(f"class {cls}: {agent} takes no {key}")
                elif not is_text(value):
                    problems.append(f"class {cls}: {agent}'s {key} is not a name")
    entries = table.get("scenarios", {})
    for pattern, entry in entries.items():
        cls = entry.get("class")
        if not isinstance(cls, str) or cls not in classes:
            problems.append(f"{pattern}: no class, or one not in [classes]")
        for key in set(entry) - set(ENTRY_KEYS):
            problems.append(f"{pattern}: unknown key {key}")
        model = entry.get("model")
        if "model" in entry and model is not False and not is_text(model):
            problems.append(f"{pattern}: its model is neither a name nor false")
        if "effort" in entry and not is_text(entry["effort"]):
            problems.append(f"{pattern}: its effort is not a name")
        if any(key in entry for key in run.CONDITION_KEYS) and not is_text(
            entry.get("reason")
        ):
            problems.append(f"{pattern}: sets its own value with no reason")
    applied = set()
    for name in names:
        pattern, entry = run.table_entry(name, entries)
        agent = run.agent_of(name)
        if agent is None:
            if pattern is not None:
                problems.append(f"{name}: runs no agent, yet {pattern} matches it")
        elif pattern is None:
            problems.append(f"{name}: no entry")
        else:
            applied.add(pattern)
            for key in set(entry) & set(run.CONDITION_KEYS):
                if key not in run.AGENT_CONDITIONS[agent]:
                    problems.append(f"{pattern}: {agent} takes no {key}")
    for pattern in entries:
        if pattern not in applied:
            problems.append(f"{pattern}: applies to no scenario")
    return problems


class ConditionsTableTest(unittest.TestCase):
    """probes/conditions.toml gives each agent scenario its model and effort."""

    def test_every_agent_scenario_has_exactly_the_entries_it_needs(self):
        self.assertEqual(
            table_problems(run.conditions_table(), list(run.SCENARIOS)), []
        )

    def test_a_scenario_takes_its_class_then_its_first_entry(self):
        expected = {
            "codex-hooks": {"model": "m", "effort": "low"},
            "codex-pointer-read-reply-inline-high": {"model": "m", "effort": "high"},
            "codex-pointer-read-reply-inline": {"model": "m", "effort": "low"},
            "codex-trust-order": None,
            "agy-hooks": {},
            "git-hooks": None,
        }
        self.assertEqual(
            {name: run.scenario_conditions(name, TABLE) for name in expected}, expected
        )
        self.assertEqual(table_problems(TABLE, list(expected)), [])

    def test_a_scenario_with_no_entry_is_refused(self):
        with self.assertRaisesRegex(KeyError, "codex-compact: no entry"):
            run.scenario_conditions("codex-compact", TABLE)

    def test_problems(self):
        table = {
            "classes": {"cheap": {"codex": {"model": "m", "speed": "x"}, "gemini": {}}},
            "scenarios": {
                "codex-hooks": {"class": "cheap", "effort": "high"},
                "codex-hook*": {"class": "cheap"},
                "codex-compact": {"class": "none", "note": "x"},
                "git-*": {"class": "cheap"},
            },
        }
        names = ["codex-hooks", "codex-compact", "codex-resume-fork", "git-hooks"]
        self.assertCountEqual(
            table_problems(table, names),
            [
                "class cheap: codex takes no speed",
                "class cheap: unknown agent gemini",
                "codex-hooks: sets its own value with no reason",
                "codex-compact: no class, or one not in [classes]",
                "codex-compact: unknown key note",
                "codex-resume-fork: no entry",
                "git-hooks: runs no agent, yet git-* matches it",
                "codex-hook*: applies to no scenario",
                "git-*: applies to no scenario",
            ],
        )

    def test_values_of_the_wrong_kind_are_problems(self):
        table = {
            "classes": {
                "a": {
                    "codex": {"model": "", "effort": 3},
                    "agy": {"model": False, "effort": "low"},
                }
            },
            "scenarios": {
                "codex-hooks": {"class": "a", "model": "", "reason": True},
                "codex-compact": {"class": ["a"], "effort": " ", "reason": "r"},
                "agy-hooks": {"class": "a", "effort": "low", "reason": "r"},
            },
        }
        names = ["codex-hooks", "codex-compact", "agy-hooks"]
        self.assertCountEqual(
            table_problems(table, names),
            [
                "class a: codex's model is not a name",
                "class a: codex's effort is not a name",
                "class a: agy's model is not a name",
                "class a: agy takes no effort",
                "codex-hooks: its model is neither a name nor false",
                "codex-hooks: sets its own value with no reason",
                "codex-compact: no class, or one not in [classes]",
                "codex-compact: its effort is not a name",
                "agy-hooks: agy takes no effort",
            ],
        )

    def running(self, conditions):
        self.enterContext(run.RUNNING.set(conditions))

    def work(self):
        return Path(self.enterContext(tempfile.TemporaryDirectory()))

    def test_each_agent_is_passed_what_it_takes_of_the_running_scenarios_values(self):
        self.running({"model": "m", "effort": "low"})
        self.assertEqual(
            run.agent_argv(["codex", "exec", "x"]),
            [
                "codex",
                *run.CODEX_NO_MEMORIES,
                "-c",
                'model="m"',
                "-c",
                'model_reasoning_effort="low"',
                "exec",
                "x",
            ],
        )
        self.assertEqual(
            run.agent_argv(["claude", "-p", "x"]),
            ["claude", "--model", "m", "--effort", "low", "-p", "x"],
        )
        self.assertEqual(
            run.agent_argv(["agy", "-p", "x"]), ["agy", "--model", "m", "-p", "x"]
        )
        self.assertEqual(run.agent_argv(["git", "status"]), ["git", "status"])

    def test_an_agent_is_passed_only_the_values_it_has(self):
        self.running({"model": "m"})
        self.assertEqual(
            run.agent_argv(["claude", "-p", "x"]), ["claude", "--model", "m", "-p", "x"]
        )
        self.running({})
        self.assertEqual(run.agent_argv(["agy", "-p", "x"]), ["agy", "-p", "x"])

    def test_a_scenario_cannot_pass_values_of_its_own(self):
        self.running({"model": "m"})
        with self.assertRaisesRegex(ValueError, "claude is given a model"):
            run.agent_argv(["claude", "--model", "other", "-p", "x"])
        for argv in (
            ["codex", "exec", "-m", "other", "x"],
            ["codex", "exec", "-c", 'model_reasoning_effort="high"', "x"],
        ):
            with self.assertRaisesRegex(ValueError, "codex is given a model"):
                run.agent_argv(argv)

    def test_what_codex_was_passed_is_what_it_asked_for(self):
        self.running({"model": "m", "effort": "low"})
        work = self.work()
        write_json(work / "argv.json", run.agent_argv(["codex", "exec", "x"]))
        self.assertEqual(
            run.requested_conditions(work), {"model": "m", "effort": "low"}
        )

    def test_only_a_config_override_names_codexs_model(self):
        work = self.work()
        argv = ["codex", "-c", 'model="m"', "-c", "x=1", "exec", "model=example"]
        write_json(work / "argv.json", argv)
        self.assertEqual(run.requested_conditions(work), {"model": "m"})
        write_json(
            work / "argv.json", ["claude", "--model", "m", "-p", "-c", "model=example"]
        )
        self.assertEqual(run.requested_conditions(work), {"model": "m"})

    def test_app_server_is_sent_only_the_values_there_are(self):
        server = object.__new__(run.AppServer)
        server.call = mock.Mock(side_effect=StopIteration)
        for conditions in ({"model": "m", "effort": "high"}, {}):
            self.running(conditions)
            for start in (
                lambda: server.start_thread({"cwd": "c"}),
                lambda: server.turn("t", "x"),
            ):
                with self.assertRaises(StopIteration):
                    start()
        self.assertEqual(
            server.call.call_args_list,
            [
                mock.call("thread/start", {"cwd": "c", "model": "m"}),
                mock.call(
                    "turn/start", {"threadId": "t", "input": mock.ANY, "effort": "high"}
                ),
                mock.call("thread/start", {"cwd": "c"}),
                mock.call("turn/start", {"threadId": "t", "input": mock.ANY}),
            ],
        )

    def test_main_runs_each_scenario_with_its_values(self):
        seen = {}

        def scenario(out, name):
            run.create_output(out, name)
            seen[name] = (run.running("model"), run.running("effort"))
            return {"run": {"exit": 0, "seconds": 0.0}}

        names = ("codex-hooks", "codex-pointer-read-reply-inline-high", "git-hooks")
        with (
            mock.patch.object(run, "SCENARIOS", dict.fromkeys(names, scenario)),
            mock.patch.object(run, "conditions_table", return_value=TABLE),
            mock.patch.object(run, "versions", return_value={}),
            mock.patch.object(run, "write_conditions", return_value=[]),
            mock.patch("sys.argv", ["run.py", "--out", str(self.work()), *names]),
            contextlib.redirect_stdout(io.StringIO()),
        ):
            self.assertEqual(run.main(), 0)
        self.assertEqual(
            seen,
            {
                "codex-hooks": ("m", "low"),
                "codex-pointer-read-reply-inline-high": ("m", "high"),
                "git-hooks": (None, None),
            },
        )
        self.assertIsNone(run.RUNNING.get())


class CodexTrustOrderTest(IsolatedTestCase):
    """A failure of Codex stops the scenario rather than reading as "loaded none"."""

    def trust_order(self, prompt_input):
        write_executable(os.path.join(self.tmp, "bin", "codex"), FAKE_CODEX)
        log = Path(self.tmp, "codex.jsonl")
        with (
            mock.patch.dict(
                os.environ,
                {
                    "PATH": f"{self.tmp}/bin{os.pathsep}{os.environ['PATH']}",
                    "FAKE_CODEX_LOG": str(log),
                    "FAKE_PROMPT_INPUT": prompt_input,
                    "CODEX_SQLITE_HOME": str(Path(self.tmp, "sqlite")),
                },
            ),
            self.assertRaises(SystemExit) as stopped,
        ):
            run.codex_trust_order(Path(self.work), "codex-trust-order")
        return str(stopped.exception), [
            json.loads(line) for line in log.read_text().splitlines()
        ]

    def test_a_failed_prompt_input_stops_the_scenario(self):
        message, calls = self.trust_order("1")
        self.assertIn(
            "A1: codex debug prompt-input exited 1: prompt-input: unsupported", message
        )
        self.assertEqual(
            calls,
            [
                {
                    "argv": [
                        *run.CODEX_NO_MEMORIES,
                        "debug",
                        "prompt-input",
                        "-c",
                        'sandbox_mode="workspace-write"',
                    ],
                    "codex_env": ["CODEX_HOME"],
                }
            ],
        )
        self.assertFalse(Path(self.work, "codex-trust-order", "summary.json").exists())

    def test_a_hooks_list_error_stops_the_scenario(self):
        message, calls = self.trust_order("0")
        self.assertIn(
            "B1-pub: hooks/list reported [{'message': 'bad hooks.json'}]", message
        )
        self.assertEqual(
            calls[-1],
            {
                "argv": [*run.CODEX_NO_MEMORIES, "app-server", "--disable", "plugins"],
                "codex_env": ["CODEX_HOME"],
            },
        )


class ConditionsTest(IsolatedTestCase):
    """conditions.json: what a scenario asked for and what its sessions ran with."""

    def rollout(self, thread, *turns):
        path = Path(
            self.home,
            f".codex/sessions/2026/12/10/rollout-2026-12-10T01-02-03-{thread}.jsonl",
        )
        write_jsonl(
            path,
            [{"type": "session_meta", "payload": {"id": thread}}]
            + [
                {"type": "turn_context", "payload": {"model": m, "effort": e}}
                for m, e in turns
            ],
        )
        return path

    def conditions(self, work, agent):
        run.write_conditions(work, agent)
        return json.loads((work / "conditions.json").read_text())

    def test_codex_exec_from_its_argv_and_rollouts(self):
        work = Path(self.work)
        write_json(
            work / "start-argv.json",
            [
                "codex",
                "exec",
                "-m",
                "gpt-6.2-sol",
                "-c",
                'model_reasoning_effort="high"',
                "x",
            ],
        )
        write_jsonl(
            work / "start-stdout.txt", [{"type": "thread.started", "thread_id": "t1"}]
        )
        write_jsonl(
            work / "fork-stdout.txt", [{"type": "thread.started", "thread_id": "t2"}]
        )
        self.rollout("t1", ("gpt-6.2-sol", "high"))
        self.rollout("t2", ("gpt-6.2-sol", "high"), ("gpt-6.2-sol", "low"))
        self.assertEqual(
            self.conditions(work, "codex"),
            {
                "requested": {"model": "gpt-6.2-sol", "effort": "high"},
                "observed": {"model": "gpt-6.2-sol", "effort": ["high", "low"]},
            },
        )

    def test_codex_app_server_from_its_rpc_log(self):
        work = Path(self.work)
        rollout = self.rollout("t1", ("gpt-6.2-sol", "high"))
        write_jsonl(
            work / "rpc.jsonl",
            [
                {
                    "sent": {
                        "method": "thread/start",
                        "params": {"model": "gpt-6.2-sol"},
                    }
                },
                {
                    "got": {
                        "id": 2,
                        "result": {"thread": {"id": "t1", "path": str(rollout)}},
                    }
                },
                {"sent": {"method": "turn/start", "params": {"effort": "high"}}},
            ],
        )
        self.assertEqual(
            self.conditions(work, "codex"),
            {
                "requested": {"model": "gpt-6.2-sol", "effort": "high"},
                "observed": {"model": "gpt-6.2-sol", "effort": "high"},
            },
        )

    def test_codex_rollouts_are_outside_the_record(self):
        work = Path(self.work)
        write_jsonl(
            work / "stdout.txt", [{"type": "thread.started", "thread_id": "t1"}]
        )
        self.rollout("t1", ("gpt-6.2-sol", "high"))
        self.assertEqual(run.read_record_conditions(work, "codex"), ({}, {}))

    def test_claude_from_its_output_and_hook_payloads(self):
        work = Path(self.work)
        write_json(
            work / "argv.json",
            ["claude", "-p", "x", "--model", "claude-sonnet-5-5", "--effort", "low"],
        )
        write_jsonl(
            work / "stdout.txt",
            [
                {"type": "system", "subtype": "init", "model": "claude-sonnet-5-5"},
                {"type": "assistant", "message": {"model": "claude-sonnet-5-5"}},
                {"type": "assistant", "message": {"model": "<synthetic>"}},
            ],
        )
        write_jsonl(
            work / "hooks.jsonl",
            [
                {"event": "SessionStart", "payload": {"session_id": "s"}},
                {"event": "Stop", "payload": {"effort": {"level": "medium"}}},
            ],
        )
        self.assertEqual(
            self.conditions(work, "claude"),
            {
                "requested": {"model": "claude-sonnet-5-5", "effort": "low"},
                "observed": {"model": "claude-sonnet-5-5", "effort": "medium"},
            },
        )

    def test_antigravity_from_its_payloads_and_transcripts(self):
        work = Path(self.work)
        write_json(work / "argv.json", ["agy", "-p", "x"])
        write_jsonl(work / "stdout.txt", [{"event": "init", "conversation_id": "c1"}])
        write_jsonl(
            work / "hooks.jsonl",
            [{"event": "Stop", "payload": {"modelName": "gemini-4-hydrogen-high"}}],
        )
        self.assertEqual(
            run.read_record_conditions(work, "agy"),
            (
                {"mode": "default", "add_dir": False},
                {"model": "gemini-4-hydrogen-high"},
            ),
        )
        write_jsonl(
            Path(
                self.home,
                ".gemini/antigravity-cli/brain/c1/.system_generated/logs/transcript_full.jsonl",
            ),
            [
                {"type": "USER_INPUT"},
                {"type": "PLANNER_RESPONSE", "model": "gemini-4-hydrogen-low"},
            ],
        )
        self.assertEqual(
            self.conditions(work, "agy"),
            {
                "requested": {"mode": "default", "add_dir": False},
                "observed": {
                    "model": ["gemini-4-hydrogen-high", "gemini-4-hydrogen-low"]
                },
            },
        )

    def main(self, *scenarios):
        def scenario(out, name):
            (out / name).mkdir()
            return {"run": {"exit": 0, "seconds": 0.0}}

        out = io.StringIO()
        with (
            mock.patch.object(run, "SCENARIOS", dict.fromkeys(scenarios, scenario)),
            mock.patch.object(run, "versions", return_value={}),
            mock.patch("sys.argv", ["run.py", "--out", self.work, *scenarios]),
            contextlib.redirect_stdout(out),
        ):
            return run.main(), out.getvalue()

    def test_a_value_claude_code_made_up_itself_is_left_out_for_any_agent(self):
        self.assertEqual(
            run.collect_observations(
                [("model", "<synthetic>"), ("model", "m"), ("effort", "<synthetic>")]
            ),
            {"model": "m"},
        )

    def test_main_writes_them_after_each_scenario_of_an_agent(self):
        code, _ = self.main("claude-hook-cwd", "git-hooks")
        self.assertEqual(code, 0)
        self.assertTrue(Path(self.work, "claude-hook-cwd", "conditions.json").is_file())
        self.assertFalse(Path(self.work, "git-hooks", "conditions.json").exists())

    def test_main_fails_when_it_cannot_write_them_and_runs_the_rest(self):
        def fail(work, agent):
            if work.name == "claude-hook-cwd":
                raise RuntimeError("broken")
            return []

        with mock.patch.object(run, "write_conditions", side_effect=fail) as written:
            code, out = self.main("claude-hook-cwd", "claude-turn-id")
        self.assertEqual(code, 1)
        self.assertIn("!! claude-hook-cwd: conditions.json not written", out)
        self.assertEqual(
            [call.args for call in written.call_args_list],
            [
                (Path(self.work, "claude-hook-cwd"), "claude"),
                (Path(self.work, "claude-turn-id"), "claude"),
            ],
        )

    def test_main_warns_of_a_transcript_that_is_not_there(self):
        with mock.patch.object(
            run, "write_conditions", return_value=["no Codex rollout for thread t1"]
        ):
            code, out = self.main("codex-hooks")
        self.assertEqual(code, 0)
        self.assertIn("!! codex-hooks: no Codex rollout for thread t1", out)

    def test_transcripts_the_output_names_but_are_not_there_are_missing(self):
        work = Path(self.work)
        write_jsonl(
            work / "stdout.txt", [{"type": "thread.started", "thread_id": "t1"}]
        )
        write_jsonl(
            work / "rpc.jsonl",
            [{"got": {"result": {"thread": {"path": str(work / "gone.jsonl")}}}}],
        )
        self.assertEqual(
            run.write_conditions(work, "codex"),
            [
                "no Codex rollout for thread t1",
                f"no Codex rollout at {work / 'gone.jsonl'}",
            ],
        )
        self.assertEqual(
            json.loads((work / "conditions.json").read_text())["observed"], {}
        )
        write_jsonl(work / "stdout.txt", [{"event": "init", "conversation_id": "c1"}])
        self.assertEqual(
            run.write_conditions(work, "agy"),
            [f"no Antigravity transcript at {run.agy_transcript('c1')}"],
        )

    def test_a_cut_line_in_the_hook_log_is_skipped(self):
        work = Path(self.work)
        (work / "hooks.jsonl").write_text(
            json.dumps({"event": "Stop", "payload": {"effort": {"level": "low"}}})
            + '\n{"event": "Stop", "payl\n'
        )
        self.assertEqual(
            run.read_record_conditions(work, "claude"), ({}, {"effort": "low"})
        )


if __name__ == "__main__":
    unittest.main()
