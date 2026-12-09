import importlib.util
import json
import os
import tempfile
import unittest
from pathlib import Path
from unittest import mock

from helpers import RepoTestCase, write, write_executable, write_jsonl

ROOT = Path(__file__).resolve().parent.parent
spec = importlib.util.spec_from_file_location("probe_run", ROOT / "probes" / "run.py")
assert spec is not None and spec.loader is not None
run = importlib.util.module_from_spec(spec)
spec.loader.exec_module(run)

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


class ConfigHookTest(unittest.TestCase):
    def test_its_config_is_past_the_inline_limit_with_the_rules(self):
        text = run.rules_config(run.SYNTHETIC_CONFIGS["long"])
        _, _, codex = run.production_modules()
        self.assertIn(run.RULES_SECTION, text)
        self.assertGreater(len(text.encode()), codex.INLINE_LIMIT)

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


class AgyContextTest(unittest.TestCase):
    def test_pre_invocation_context_is_a_system_message(self):
        self.assertEqual(
            run.agy_context("PreInvocation", "x"),
            {
                "injectSteps": [{"systemMessage": {"systemMessage": "x"}}],
            },
        )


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


class CodexMemoriesTest(RepoTestCase):
    """Every Codex the probes start runs without the user's memories."""

    def test_only_codex_gets_the_overrides(self):
        self.assertEqual(
            run.codex_argv(["codex", "exec", "x"]),
            ["codex", *run.CODEX_NO_MEMORIES, "exec", "x"],
        )
        for argv in (["claude", "-p", "x"], ["agy", "-p", "x"]):
            self.assertEqual(run.codex_argv(argv), argv)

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


class CodexTrustOrderTest(RepoTestCase):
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


if __name__ == "__main__":
    unittest.main()
