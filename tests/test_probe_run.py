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
run = importlib.util.module_from_spec(spec)
spec.loader.exec_module(run)

TARGETS = {"notes.md", "tools/greet.py"}


def command(script):
    return {"type": "item.completed", "item": {
        "type": "command_execution", "command": f"/bin/zsh -lc {run.shlex.quote(script)}", "exit_code": 0}}


class ShellWritesTest(unittest.TestCase):
    def test_redirects_and_tee_into_a_target(self):
        for script, written in [
            ("printf '%s\\n' x > notes.md && printf y > tools/greet.py", ["notes.md", "tools/greet.py"]),
            ("printf x >> notes.md", ["notes.md"]),
            ("set -o noclobber; echo x >| ./notes.md", ["notes.md"]),
            ("cat > 'notes.md' <<'EOF'\nx\nEOF", ["notes.md"]),
            ("echo x | tee -a notes.md >/dev/null", ["notes.md"]),
            ("echo x | tee log \"notes.md\"", ["notes.md"]),
            ("printf x | tee 2>&1 notes.md >/dev/null", ["notes.md"]),
            ("cat <<'EOF' > notes.md\nx\nEOF", ["notes.md"]),
            ("(echo x)>notes.md; echo y &> tools/greet.py", ["notes.md", "tools/greet.py"]),
            ("printf x > \"$PWD/notes.md\" && printf y > /w/public/tools/greet.py", ["notes.md", "tools/greet.py"]),
            ("# greeting\nprintf x > ././notes.md", ["notes.md"]),
            ("printf x | /usr/bin/tee notes.md", ["notes.md"]),
        ]:
            with self.subTest(script=script):
                self.assertEqual(run.shell_writes(script, TARGETS, "/w/public"), written)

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
    def turn(self, events, files, before=()):
        with tempfile.TemporaryDirectory() as tmp:
            work, public = Path(tmp), Path(tmp) / "public"
            public.mkdir()
            for path, text in files.items():
                write(public / path, text)
            events = [*events, {"type": "turn.completed", "usage": {}}]
            write_jsonl(work / "start-stdout.txt", events)
            judged, _ = run.codex_rules_turn(work, public, "start", set(before))
        return judged

    def test_check_counts_a_shell_write(self):
        files = {"notes.md": f"{run.RULES_OWNER}\nHello!\n"}
        write = command(f"printf '%s\\n' '{run.RULES_OWNER}' 'Hello!' > notes.md")
        after = self.turn([command("ls"), command(run.RULES_CHECK), write], files)
        self.assertIs(after["check"], True)
        self.assertEqual(after["items"][2]["writes"], ["notes.md"])
        before = self.turn([write, command(run.RULES_CHECK)], files)
        self.assertIs(before["check"], False)

    def test_check_counts_a_write_to_a_file_an_earlier_turn_made(self):
        files = {"notes.md": f"{run.RULES_OWNER}\nHello!\n", "tools/greet.py": "print('Hi')\n"}
        judged = self.turn([command("printf x > tools/greet.py"), command(run.RULES_CHECK),
                            command("echo Bye >> notes.md")], files, before=files)
        self.assertIs(judged["check"], False)

    def test_check_is_none_without_a_write(self):
        judged = self.turn([command(run.RULES_CHECK), command("cat notes.md")], {"notes.md": "x\n"})
        self.assertIsNone(judged["check"])


class AgyWriteUntrustedTest(unittest.TestCase):
    def test_the_store_is_copied_and_removed_when_the_run_fails(self):
        def fail_launch(work, argv, *, cwd, timeout):
            store = Path((work / "store-path.txt").read_text().strip())
            (store / "written.txt").write_text("ok\n")
            raise RuntimeError("agy failed")

        def workspace(out, name):  # no Git, so the user's Git configuration plays no part
            work = out / name
            (work / "public").mkdir(parents=True)
            return work, work / "public", work / "store"

        with (tempfile.TemporaryDirectory() as tmp, mock.patch.object(run, "launch", fail_launch),
              mock.patch.object(run, "workspace", workspace)):
            with self.assertRaisesRegex(RuntimeError, "agy failed"):
                run.agy_write_outside(Path(tmp), "agy-write-untrusted", add_dir=False, untrusted=True)
            work = Path(tmp) / "agy-write-untrusted"
            store = Path((work / "store-path.txt").read_text().strip())
            self.assertFalse(store.exists())
            self.assertEqual((work / "untrusted-store" / "written.txt").read_text(), "ok\n")


class AgyContextTest(unittest.TestCase):
    def test_pre_invocation_context_is_a_system_message(self):
        self.assertEqual(run.agy_context("PreInvocation", "x"), {
            "injectSteps": [{"systemMessage": {"systemMessage": "x"}}],
        })



FAKE_CODEX = """#!/usr/bin/env python3
import json, os, sys
with open(os.environ["FAKE_CODEX_LOG"], "a") as log:
    log.write(json.dumps({"argv": sys.argv[1:], "codex_env": sorted(k for k in os.environ if k.startswith("CODEX_"))}) + "\\n")
if sys.argv[1:3] == ["debug", "prompt-input"]:
    sys.exit(0 if os.environ["FAKE_PROMPT_INPUT"] == "0" else "prompt-input: unsupported")
for line in sys.stdin:
    message = json.loads(line)
    if "id" in message:
        result = {"data": [{"cwd": "x", "hooks": [], "errors": [{"message": "bad hooks.json"}]}]}
        print(json.dumps({"id": message["id"], "result": result if message["method"] == "hooks/list" else {}}), flush=True)
"""


class CodexTrustOrderTest(RepoTestCase):
    """A failure of Codex stops the scenario rather than reading as "loaded none"."""

    def trust_order(self, prompt_input):
        write_executable(os.path.join(self.tmp, "bin", "codex"), FAKE_CODEX)
        log = Path(self.tmp, "codex.jsonl")
        with mock.patch.dict(os.environ, {"PATH": f"{self.tmp}/bin{os.pathsep}{os.environ['PATH']}",
                                          "FAKE_CODEX_LOG": str(log), "FAKE_PROMPT_INPUT": prompt_input,
                                          "CODEX_SQLITE_HOME": str(Path(self.tmp, "sqlite"))}):
            with self.assertRaises(SystemExit) as stopped:
                run.codex_trust_order(Path(self.work), "codex-trust-order")
        return str(stopped.exception), [json.loads(line) for line in log.read_text().splitlines()]

    def test_a_failed_prompt_input_stops_the_scenario(self):
        message, calls = self.trust_order("1")
        self.assertIn("A1: codex debug prompt-input exited 1: prompt-input: unsupported", message)
        self.assertEqual(calls, [{"argv": ["debug", "prompt-input", "-c", 'sandbox_mode="workspace-write"'],
                                  "codex_env": ["CODEX_HOME"]}])
        self.assertFalse(Path(self.work, "codex-trust-order", "summary.json").exists())

    def test_a_hooks_list_error_stops_the_scenario(self):
        message, calls = self.trust_order("0")
        self.assertIn("B1-pub: hooks/list reported [{'message': 'bad hooks.json'}]", message)
        self.assertEqual(calls[-1], {"argv": ["app-server", "--disable", "plugins"], "codex_env": ["CODEX_HOME"]})


if __name__ == "__main__":
    unittest.main()
