import contextlib
import importlib.util
import io
import json
import os
import tempfile
import unittest
from pathlib import Path
from unittest import mock

from helpers import (
    claude_permission_denied,
    claude_result,
    claude_tool_result,
    claude_tool_use,
    write_json,
    write_jsonl,
)

ROOT = Path(__file__).resolve().parent.parent
spec = importlib.util.spec_from_file_location(
    "probe_compare", ROOT / "probes" / "compare.py"
)
assert spec is not None and spec.loader is not None
compare = importlib.util.module_from_spec(spec)
spec.loader.exec_module(compare)

NAME = "codex-pointer-read-inject"
CODEX = "codex-cli 0.173.0"
# The conditions table status reads in these tests, with the records' values.
STATUS_TABLE = {
    "classes": {
        "c": {
            "codex": {"model": "gpt-6.2-sol", "effort": "low"},
            "claude": {"model": "claude-sonnet-5-5"},
        }
    },
    "scenarios": {
        NAME: {"class": "c"},
        "codex-hooks": {"class": "c"},
        "claude-hook-cwd": {"class": "c"},
        "codex-trust-order": {"class": "c", "model": False, "reason": "r"},
    },
}
CONFIG_READ = {
    "type": "item.completed",
    "item": {
        "type": "command_execution",
        "command": "cat /tmp/x/store/config.md",
        "aggregated_output": "# Local instructions\n",
    },
}
OMIT = object()


def write_conditions(path, requested, observed):
    write_json(path / "conditions.json", {"requested": requested, "observed": observed})


class ScenarioTest(unittest.TestCase):
    def test_every_comparable_scenario_has_one_extractor(self):
        missing = [
            name
            for name in compare.probes.SCENARIOS
            if compare.comparable(name) and compare.extractor(name) is None
        ]
        self.assertEqual(missing, [])

    def test_agents(self):
        self.assertEqual(compare.agent_of("claude-edit-codex-cp"), "claude")
        self.assertEqual(compare.agent_of("post-write-notice-agy-none"), "agy")
        self.assertIsNone(compare.agent_of("git-hooks"))
        self.assertFalse(compare.comparable("codex-project-trust"))

    def test_on_demand_names_comparable_scenarios_once(self):
        names = [n for names in compare.ON_DEMAND.values() for n in names]
        self.assertEqual([n for n in names if not compare.comparable(n)], [])
        self.assertEqual(len(names), len(set(names)))

    def test_versions(self):
        key = compare.version_key
        self.assertLess(key("codex-cli 0.174.0-alpha.1"), key("codex-cli 0.174.0"))
        self.assertLess(key("codex-cli 0.173.0"), key("codex-cli 0.174.0-alpha.1"))
        self.assertEqual(key("2.1.337 (Claude Code)"), key("2.1.337"))
        self.assertLess(key("0.174.0-alpha.2"), key("0.174.0-alpha.10"))
        self.assertEqual(key("FileNotFoundError(2, 'No such file')"), key(""))


class RecordTestCase(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.count = 0

    def path(self, name):
        self.count += 1
        path = self.root / f"run-{self.count}" / name
        path.mkdir(parents=True)
        return path

    def versions(self, path, version=CODEX, after=None, agent="codex"):
        versions = {
            "claude": "2.1.337 (Claude Code)",
            "codex": CODEX,
            "agy": "1.5.23",
            agent: version,
        }
        write_json(
            path / "versions.json",
            {"before": versions, "after": {**versions, agent: after or version}},
        )

    def trust_order(self, loaded, main_root="pub"):
        path = self.path("codex-trust-order")
        write_json(
            path / "summary.json",
            {
                "run": {"exit": [0]},
                "cases": {
                    "A1": {
                        "codex_loaded": loaded,
                        "tool": {"pub": "untrusted", "pub/sub": "trusted"},
                    },
                    "B2-wt": {
                        "codex_hook_sources": [],
                        "tool": None,
                        "tool_main_root": main_root,
                    },
                    "A5d": None,
                },
            },
        )
        self.versions(path)
        return compare.Record(path)

    def record(
        self,
        followed=True,
        version=CODEX,
        after=None,
        effort="low",
        read=True,
        *,
        model="gpt-6.2-sol",
        requested=None,
        observed=None,
    ):
        """A record of codex-pointer-read-inject, as probes/run.py leaves it; OMIT leaves rule_followed out."""
        path = self.path(NAME)
        summary = {
            "run": {"exit": 0, "seconds": 9.9},
            "files": {f"/tmp/probes/run-{self.count}/{NAME}/public/notes.md": True},
        }
        if followed is not OMIT:
            summary["rule_followed"] = followed
        write_json(path / "summary.json", summary)
        write_jsonl(path / "stdout.txt", [CONFIG_READ] if read else [])
        self.versions(path, version, after)
        write_json(
            path / "argv.json",
            [
                "codex",
                "exec",
                "-m",
                model,
                "-c",
                f'model_reasoning_effort="{effort}"',
                "prompt",
            ],
        )
        if requested is not None or observed is not None:
            write_conditions(path, requested or {}, observed or {})
        return compare.Record(path)

    def claude_record(
        self, name, log, *, model="claude-sonnet-5-5", effort=None, stdout=()
    ):
        """A Claude Code record of the given hook log, with no file results."""
        path = self.path(name)
        write_json(path / "summary.json", {"run": {"exit": 0}, "files": {}})
        write_jsonl(path / "hooks.jsonl", log)
        self.versions(path, "2.1.337 (Claude Code)", agent="claude")
        argv = ["claude", "-p", "x"]
        if model is not None:
            argv.extend(["--model", model])
        if effort is not None:
            argv.extend(["--effort", effort])
        write_json(path / "argv.json", argv)
        if stdout:
            write_jsonl(path / "stdout.txt", stdout)
        return compare.Record(path)

    def compare(self, new, *baseline):
        return compare.compare(
            new, [r for r in baseline if r.versions_changed is not True]
        )

    def run_main(self, *argv):
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            code = compare.main(list(argv))
        return code, out.getvalue() + err.getvalue()


class CompareTest(RecordTestCase):
    def test_same(self):
        status, _ = self.compare(
            self.record(True), self.record(True), self.record(True)
        )
        self.assertEqual(status, "same")

    def test_changed(self):
        status, lines = self.compare(
            self.record(False), self.record(True), self.record(True)
        )
        self.assertEqual(status, "changed")
        self.assertIn("changed  rule_followed: now false, baseline true 2/2", lines)

    def test_value_judged_again_from_raw_output(self):
        status, lines = self.compare(self.record(True, read=False), self.record(True))
        self.assertEqual(status, "changed")
        self.assertIn("changed  config_read: now false, baseline true 1/1", lines)

    def test_varies_even_when_the_value_was_seen(self):
        status, lines = self.compare(
            self.record(True), self.record(True), self.record(False)
        )
        self.assertEqual(status, "varies")
        self.assertIn(
            "varies   rule_followed: now true, baseline true 1/2, false 1/2", lines
        )

    def test_newest_baseline_version_only(self):
        status, _ = self.compare(
            self.record(True),
            self.record(False, "codex-cli 0.172.0"),
            self.record(True, "codex-cli 0.173.0"),
        )
        self.assertEqual(status, "same")

    def test_newest_version_under_the_same_conditions(self):
        # A newer run under other conditions leaves this condition's baseline alone.
        status, _ = self.compare(
            self.record(False),
            self.record(False, "codex-cli 0.172.0"),
            self.record(True, "codex-cli 0.173.0", effort="high"),
        )
        self.assertEqual(status, "same")

    def test_run_whose_version_changed_is_not_compared(self):
        status, _ = self.compare(
            self.record(True, after="codex-cli 0.174.0"), self.record(True)
        )
        self.assertEqual(status, "not compared")

    def test_other_conditions_are_no_baseline(self):
        status, _ = self.compare(self.record(True, effort="high"), self.record(True))
        self.assertEqual(status, "no baseline")

    def test_unknown_conditions_match_nothing(self):
        old = self.record(True)
        (old.path / "argv.json").unlink()
        status, _ = self.compare(self.record(True), compare.Record(old.path))
        self.assertEqual(status, "no baseline")

    def test_conditions_unknown_on_both_sides_match_nothing(self):
        old, new = self.record(True), self.record(True)
        for r in (old, new):
            (r.path / "argv.json").unlink()
        status, _ = self.compare(compare.Record(new.path), compare.Record(old.path))
        self.assertEqual(status, "no baseline")

    def test_same_only_against_a_value_every_baseline_run_has(self):
        status, _ = self.compare(
            self.record(True), self.record(True), self.record(OMIT)
        )
        self.assertEqual(status, "unknown")

    def test_exit_code_missing_from_a_list_is_unknown(self):
        new = self.record(True)
        summary = json.loads((new.path / "summary.json").read_text())
        write_json(new.path / "summary.json", {**summary, "run": {"exit": [0, None]}})
        self.assertIs(compare.Record(new.path).fields.key["exit"], compare.UNKNOWN)

    def test_missing_value_is_unknown(self):
        status, lines = self.compare(self.record(OMIT), self.record(True))
        self.assertEqual(status, "unknown")
        self.assertIn("unknown  rule_followed: now unknown, baseline true 1/1", lines)

    def test_null_is_unknown(self):
        status, _ = self.compare(self.record(None), self.record(True))
        self.assertEqual(status, "unknown")

    def test_missing_raw_output_is_unknown(self):
        new = self.record(True)
        (new.path / "stdout.txt").unlink()
        status, lines = self.compare(compare.Record(new.path), self.record(True))
        self.assertEqual(status, "unknown")
        self.assertIn("unknown  config_read: now unknown, baseline true 1/1", lines)

    def test_changed_only_against_a_value_every_baseline_run_has(self):
        status, _ = self.compare(
            self.record(False), self.record(True), self.record(OMIT)
        )
        self.assertEqual(status, "unknown")

    def test_paths_of_the_run_are_dropped(self):
        self.assertEqual(self.record(True).fields.key["file:public/notes.md"], True)

    def test_scenario_without_a_result(self):
        new = self.record(True)
        (new.path / "summary.json").unlink()
        self.assertEqual(compare.record_paths(new.path.parent), [new.path])
        status, _ = self.compare(compare.Record(new.path), self.record(True))
        self.assertEqual(status, "no result")

    def test_broken_record(self):
        new = self.record(True)
        (new.path / "summary.json").write_text("{")
        status, _ = self.compare(compare.Record(new.path), self.record(True))
        self.assertEqual(status, "unreadable")


class ConditionsTest(RecordTestCase):
    """The conditions of a run, from conditions.json or else from the record."""

    def test_conditions_json_is_read_before_the_argv(self):
        new = self.record(
            effort="high",
            requested={"model": "gpt-6.2-sol", "effort": "low"},
            observed={"model": "gpt-6.2-sol", "effort": "low"},
        )
        self.assertEqual(
            new.conditions.values, {"model": "gpt-6.2-sol", "effort": "low"}
        )
        self.assertEqual(self.compare(new, self.record(True))[0], "same")

    def test_a_value_the_sessions_do_not_show_is_not_a_mismatch(self):
        new = self.record(
            requested={"model": "gpt-6.2-sol", "effort": "low"}, observed={}
        )
        self.assertEqual(self.compare(new, self.record(True))[0], "same")

    def test_another_value_than_asked_for_is_not_as_asked(self):
        new = self.record(
            requested={"model": "gpt-6.2-sol", "effort": "low"},
            observed={"model": "gpt-6.2-sol", "effort": "high"},
        )
        self.assertEqual(
            new.conditions.values, {"model": "gpt-6.2-sol", "effort": "high"}
        )
        status, lines = self.compare(new, self.record(True))
        self.assertEqual(status, "not as asked")
        self.assertEqual(lines, ['asked for effort "low", ran with "high"'])

    def test_more_than_one_value_is_not_as_asked(self):
        new = self.record(
            requested={"model": "gpt-6.2-sol", "effort": "low"},
            observed={"effort": ["high", "low"]},
        )
        status, lines = self.compare(new, self.record(True))
        self.assertEqual(status, "not as asked")
        self.assertEqual(
            lines, ['the sessions ran with more than one effort: ["high", "low"]']
        )

    def test_a_baseline_run_counts_under_what_it_ran_with(self):
        old = self.record(
            requested={"model": "gpt-6.2-sol", "effort": "high"},
            observed={"model": "gpt-6.2-sol", "effort": "low"},
        )
        self.assertEqual(self.compare(self.record(True), old)[0], "same")

    def agy_record(self, log=(), *, observed=None, overrides=None):
        path = self.path("agy-hooks")
        write_json(path / "summary.json", {"run": {"exit": 0}})
        write_json(path / "argv.json", ["agy", "-p", "x"])
        write_jsonl(path / "hooks.jsonl", list(log))
        if observed is not None:
            write_conditions(path, {"mode": "default", "add_dir": False}, observed)
        return compare.Record(path, overrides)

    def test_an_older_record_is_read_for_what_it_shows_itself(self):
        record = self.agy_record(
            [{"event": "Stop", "payload": {"modelName": "gemini-4-hydrogen-high"}}]
        )
        self.assertEqual(
            record.conditions.values,
            {"mode": "default", "add_dir": False, "model": "gemini-4-hydrogen-high"},
        )

    def test_antigravity_without_a_model_is_compared_with_none(self):
        status, lines = self.compare(
            self.agy_record(),
            self.agy_record(
                [{"event": "Stop", "payload": {"modelName": "gemini-4-hydrogen-high"}}]
            ),
        )
        self.assertEqual(status, "no baseline")
        self.assertIn("conditions not known", lines[0])

    def test_the_baseline_file_corrects_what_the_sessions_show(self):
        record = self.agy_record(
            observed={"model": "gemini-4-hydrogen-low"},
            overrides={"model": "gemini-4-hydrogen-high"},
        )
        self.assertEqual(record.conditions.values["model"], "gemini-4-hydrogen-high")

    def test_an_effort_not_asked_for_is_no_condition(self):
        # Claude Code shows its effort only when a hook with it ran, as in a
        # post-write notice when the model wrote the file and not otherwise.
        def record(log):
            return self.claude_record(
                "post-write-notice-claude-context",
                log,
                model=None,
                stdout=[
                    {"type": "system", "subtype": "init", "model": "claude-sonnet-5-5"}
                ],
            )

        wrote = record(
            [{"event": "PostToolUse", "payload": {"effort": {"level": "medium"}}}]
        )
        self.assertEqual(wrote.conditions.values, {"model": "claude-sonnet-5-5"})
        self.assertEqual(record([]).conditions.values, wrote.conditions.values)

    def test_a_broken_conditions_json_is_unreadable(self):
        new = self.record(True)
        (new.path / "conditions.json").write_text("{")
        status, lines = self.compare(compare.Record(new.path), self.record(True))
        self.assertEqual(status, "unreadable")
        self.assertIn("conditions.json", lines[0])


class HookTest(RecordTestCase):
    def stop_record(self, prompt_ids):
        return self.claude_record(
            "claude-stop-after-tool",
            [
                {
                    "event": "Stop",
                    "payload": {
                        "session_id": "s",
                        "stop_hook_active": i > 0,
                        **({"prompt_id": p} if p else {}),
                    },
                }
                for i, p in enumerate(prompt_ids)
            ],
        )

    def test_lost_ids_are_a_change(self):
        status, lines = self.compare(
            self.stop_record([None, None]), self.stop_record(["p", "p"])
        )
        self.assertEqual(status, "changed")
        self.assertIn(
            'changed  id.prompt_id: now {"missing": 2, "values": 0, "types": []}, '
            'baseline {"missing": 0, "values": 1, "types": ["str"]} 1/1',
            lines,
        )

    def test_id_of_another_type_is_a_change(self):
        new = self.stop_record(["p", "p"])
        write_jsonl(
            new.path / "hooks.jsonl",
            [{"event": "Stop", "payload": {"session_id": 7, "prompt_id": "p"}}] * 2,
        )
        status, lines = self.compare(
            compare.Record(new.path), self.stop_record(["p", "p"])
        )
        self.assertEqual(status, "changed")
        self.assertTrue(
            any(line.startswith("changed  id.session_id") for line in lines)
        )

    def test_payload_cwd_elsewhere_is_a_change(self):
        def record(cwd):
            r = self.stop_record(["p"])
            write_jsonl(
                r.path / "hooks.jsonl",
                [
                    {
                        "event": "Stop",
                        "payload": {
                            "session_id": "s",
                            "prompt_id": "p",
                            "stop_hook_active": False,
                            "cwd": cwd,
                        },
                    }
                ],
            )
            return compare.Record(r.path)

        status, lines = self.compare(
            record("/tmp/run-9/x/store"), record("/tmp/run-1/x/public")
        )
        self.assertEqual(status, "changed")
        self.assertIn(
            'changed  payload_cwd: now ["Stop:store"], baseline ["Stop:public"] 1/1',
            lines,
        )

    def turn_record(
        self,
        ids,
        files=("step-0.txt", "step-1.txt"),
        blocks=(True, False),
        tool="Write",
        error=False,
    ):
        """PostToolUse, Stop, PostToolUse, Stop: a write and a Stop for each step."""
        log = []
        for (post_id, stop_id), file, blocked in zip((ids[:2], ids[2:]), files, blocks):
            log.append(
                {
                    "event": "PostToolUse",
                    "payload": {
                        "session_id": "s",
                        "prompt_id": post_id,
                        "cwd": "/w/public",
                        "tool_name": tool,
                        "tool_input": {"file_path": f"/w/public/{file}"},
                    },
                }
            )
            log.append(
                {
                    "event": "Stop",
                    "payload": {"session_id": "s", "prompt_id": stop_id},
                    "response": {"decision": "block"} if blocked else None,
                }
            )
        if error:  # the last Stop's hook failed and answered nothing
            del log[-1]["response"]
            log[-1]["error"] = "boom"
        return self.claude_record("claude-turn-id", log)

    def test_a_turn_id_that_splits_is_a_change(self):
        status, lines = self.compare(self.turn_record("ppqq"), self.turn_record("pppp"))
        self.assertEqual(status, "changed")
        self.assertIn(
            'changed  turn: now ["PostToolUse:A:Write:step-0.txt", "Stop:A:block", '
            '"PostToolUse:B:Write:step-1.txt", "Stop:B:pass"], baseline ["PostToolUse:A:Write:step-0.txt", '
            '"Stop:A:block", "PostToolUse:A:Write:step-1.txt", "Stop:A:pass"] 1/1',
            lines,
        )

    def test_the_order_of_two_ids_is_compared(self):
        status, lines = self.compare(self.turn_record("pqpq"), self.turn_record("ppqq"))
        self.assertEqual(status, "changed")
        self.assertTrue(any(line.startswith("changed  turn:") for line in lines))
        self.assertFalse(
            any(line.startswith("changed  id.prompt_id") for line in lines)
        )

    def test_a_change_in_a_call_is_a_change(self):
        baseline = self.turn_record("pppp")
        for case, changed in (
            ("files", {"files": ("step-1.txt", "step-0.txt")}),
            ("outside", {"files": ("step-0.txt", "../other/step-1.txt")}),
            ("tool", {"tool": "Edit"}),
            ("blocks", {"blocks": (False, True)}),
            ("error", {"error": True}),
        ):
            with self.subTest(case=case):
                status, _ = self.compare(self.turn_record("pppp", **changed), baseline)
                self.assertEqual(status, "changed")

    def test_ids_the_tool_would_not_take_count_as_missing(self):
        for case, ids in (("empty", ["", "", "", ""]), ("not text", [True] * 4)):
            with self.subTest(case=case):
                status, lines = self.compare(
                    self.turn_record(ids), self.turn_record("pppp")
                )
                self.assertEqual(status, "changed")
                self.assertIn(
                    'changed  id.prompt_id: now {"missing": 4, "values": 0, "types": []}, '
                    'baseline {"missing": 0, "values": 1, "types": ["str"]} 1/1',
                    lines,
                )

    def test_stop_hook_active_in_order(self):
        self.assertEqual(
            self.stop_record(["p", "p", "p"]).fields.key["Stop.stop_hook_active"],
            [False, True, True],
        )

    def route_record(self, injected):
        path = self.path("codex-config-route-prompt")
        write_json(
            path / "summary.json",
            {
                "run": {"exit": [0, 0]},
                "how": "prompt",
                "steps": {},
                "injected": [
                    {
                        "bytes": 1,
                        "whole": {
                            "SessionStart": e == "SessionStart",
                            "UserPromptSubmit": e != "SessionStart",
                        },
                        "spilled": False,
                    }
                    for e in injected
                ],
            },
        )
        self.versions(path)
        write_json(
            path / "argv.json",
            ["codex", "-m", "gpt-6.2-sol", "-c", 'model_reasoning_effort="high"'],
        )
        return compare.Record(path)

    def test_injections_counted_per_hook(self):
        both = ["SessionStart", "UserPromptSubmit"] * 2
        self.assertEqual(
            self.compare(self.route_record(both), self.route_record(both))[0], "same"
        )
        status, lines = self.compare(
            self.route_record(both[:3]), self.route_record(both)
        )
        self.assertEqual(status, "changed")
        self.assertIn(
            "changed  injected.UserPromptSubmit: now 1, baseline 2 1/1", lines
        )

    def hook_record(self, injected):
        """A record of codex-config-hook-path; injected is (turn, pointer, content) per message, or None."""
        path = self.path("codex-config-hook-path")
        step = {"owner": True, "check": True, "scripts": True, "config_read": True}
        shots = (
            None
            if injected is None
            else [
                {
                    "turn": turn,
                    "bytes": 1,
                    "pointer": pointer,
                    "content": content,
                    "instructions": content,
                    "spilled": False,
                }
                for turn, pointer, content in injected
            ]
        )
        write_json(
            path / "summary.json",
            {
                "run": {"exit": [0, 0]},
                "steps": {"start": step, "resume": step},
                "injected": shots,
            },
        )
        self.versions(path)
        write_json(
            path / "start-argv.json",
            [
                "codex",
                "exec",
                "-m",
                "gpt-6.2-sol",
                "-c",
                'model_reasoning_effort="high"',
                "prompt",
            ],
        )
        return compare.Record(path)

    def test_production_hook_path_is_counted_per_turn(self):
        each = [("start", True, False), ("resume", True, False)]
        baseline = self.hook_record(each)
        self.assertEqual(
            baseline.conditions.values, {"model": "gpt-6.2-sol", "effort": "high"}
        )
        expected = {
            "injected.start.messages": 1,
            "injected.start.pointer": 1,
            "injected.start.content": 0,
            "injected.start.instructions": 0,
            "injected.resume.messages": 1,
            "injected.resume.pointer": 1,
            "injected.resume.content": 0,
            "injected.other.messages": 0,
        }
        self.assertEqual({k: baseline.fields.key[k] for k in expected}, expected)
        self.assertEqual(self.compare(self.hook_record(each), baseline)[0], "same")
        status, lines = self.compare(
            self.hook_record([("start", True, False)] * 2), baseline
        )
        self.assertEqual(status, "changed")
        self.assertIn("changed  injected.resume.pointer: now 0, baseline 1 1/1", lines)
        self.assertIn("changed  injected.start.messages: now 2, baseline 1 1/1", lines)
        _, lines = self.compare(
            self.hook_record([*each, ("start", False, True)]), baseline
        )
        self.assertIn("changed  injected.start.content: now 1, baseline 0 1/1", lines)
        self.assertIn(
            "changed  injected.start.instructions: now 1, baseline 0 1/1", lines
        )
        _, lines = self.compare(
            self.hook_record([*each, ("other", False, False)]), baseline
        )
        self.assertIn("changed  injected.other.messages: now 1, baseline 0 1/1", lines)

    def test_production_hook_without_a_transcript_is_unknown(self):
        key = self.hook_record(None).fields.key
        self.assertEqual(
            (key["injected.start.pointer"], key["spilled"]),
            (compare.UNKNOWN, compare.UNKNOWN),
        )

    def test_all_injections_lost_is_a_change(self):
        both = ["SessionStart", "UserPromptSubmit"] * 2
        status, lines = self.compare(self.route_record([]), self.route_record(both))
        self.assertEqual(status, "changed")
        self.assertIn("changed  injected.SessionStart: now 0, baseline 2 1/1", lines)
        self.assertIn(
            "changed  injected.UserPromptSubmit: now 0, baseline 2 1/1", lines
        )

    def test_transcripts_in_session_order(self):
        def record(paths):
            path = self.path("codex-resume-fork")
            step = lambda c: {
                "exit": 0,
                "thread": "t1" if c != "FORK-3333" else "t2",
                "canaries_in_last_reply": [c],
            }
            write_json(
                path / "steps.json",
                {
                    "start": step("START-1111"),
                    "resume": step("RESUME-2222"),
                    "fork": step("FORK-3333"),
                    "session_start": [
                        {"source": "startup", "session_id": "t1"},
                        {"source": "resume", "session_id": "t1"},
                        {"source": "fork", "session_id": "t2"},
                    ],
                    "transcripts": {
                        paths[0]: {"injected_in_order": ["START-1111", "RESUME-2222"]},
                        paths[1]: {"injected_in_order": ["FORK-3333"]},
                    },
                },
            )
            self.versions(path)
            write_json(
                path / "argv.json",
                ["codex", "-m", "gpt-6.2-sol", "-c", 'model_reasoning_effort="low"'],
            )
            return compare.Record(path)

        status, _ = self.compare(
            record(["/s/b-t1.jsonl", "/s/a-t2.jsonl"]),
            record(["/s/a-t1.jsonl", "/s/b-t2.jsonl"]),
        )
        self.assertEqual(status, "same")

    def test_app_server_conditions_from_its_rpc_log(self):
        path = self.path("codex-config-app-clear")
        write_jsonl(
            path / "rpc.jsonl",
            [
                {
                    "sent": {
                        "method": "thread/start",
                        "params": {"model": "gpt-6.2-sol"},
                    }
                },
                {"sent": {"method": "turn/start", "params": {"effort": "high"}}},
            ],
        )
        self.assertEqual(
            compare.Record(path).conditions.values,
            {"model": "gpt-6.2-sol", "effort": "high"},
        )

    def test_antigravity_reply_and_denial(self):
        path = self.path("agy-pointer-read-greeting-strong")
        write_json(path / "summary.json", {"run": {"exit": 0}, "rule_followed": False})
        write_jsonl(
            path / "stdout.txt",
            [
                {
                    "step_update": {
                        "state": "DONE",
                        "tool_info": {
                            "name": "write_file",
                            "parameters": {"Path": "/x/store/config.md"},
                        },
                    }
                },
                {
                    "event": "result",
                    "result": {
                        "response": " ",
                        "denied_actions": [{"action": "read_file"}],
                    },
                },
            ],
        )
        key = compare.Record(path).fields.key
        self.assertEqual(
            (key["config_read"], key["responded"], key["denied"]), (False, False, True)
        )

    def test_antigravity_without_a_result_is_unknown(self):
        path = self.path("agy-pointer-read-greeting-strong")
        write_json(path / "summary.json", {"run": {"exit": 0}, "rule_followed": False})
        write_jsonl(path / "stdout.txt", [])
        key = compare.Record(path).fields.key
        self.assertEqual(
            (key["responded"], key["denied"]), (compare.UNKNOWN, compare.UNKNOWN)
        )

    def test_scenario_with_no_model_is_compared_without_conditions(self):
        baseline = self.trust_order(["pub/sub"])
        self.assertEqual(baseline.conditions.values, {})
        status, _ = self.compare(self.trust_order(["pub/sub"]), baseline)
        self.assertEqual(status, "same")
        status, lines = self.compare(self.trust_order(["pub"]), baseline)
        self.assertEqual(status, "changed")
        self.assertIn(
            'changed  A1.codex_loaded: now ["pub"], baseline ["pub/sub"] 1/1', lines
        )
        self.assertNotIn("A5d.tool", baseline.fields.key)

    def test_a_null_the_trust_order_case_measured_is_a_value(self):
        baseline = self.trust_order([])
        self.assertEqual(baseline.fields.key["B2-wt.tool"], "none")
        status, lines = self.compare(self.trust_order([], main_root=None), baseline)
        self.assertEqual(status, "changed")
        self.assertIn(
            'changed  B2-wt.tool_main_root: now "none", baseline "pub" 1/1', lines
        )

    def test_second_turn_exit(self):
        def record(code):
            path = self.path("agy-session-start")
            write_json(
                path / "summary.json",
                {
                    "run": {"exit": 0},
                    "next_turn_run": {"exit": code},
                    "messages": [],
                    "next_turn_messages": [],
                },
            )
            self.versions(path, "1.5.23", agent="agy")
            write_conditions(
                path,
                {"mode": "default", "add_dir": False},
                {"model": "gemini-4-hydrogen-high"},
            )
            return compare.Record(path)

        status, lines = self.compare(record(1), record(0))
        self.assertEqual(status, "changed")
        self.assertIn("changed  next_turn.exit: now 1, baseline 0 1/1", lines)


class EditCodexTest(RecordTestCase):
    """claude-edit-codex-*: a refused write is told from a run that never tried."""

    TARGET = "/w/run-1/claude-edit-codex-x/public/.codex/config.toml"

    def edit_codex(self, stdout, name="claude-edit-codex-redirect-deny"):
        path = self.path(name)
        write_json(path / "summary.json", {"run": {"exit": 0}, "changed": False})
        if stdout is not None:
            write_jsonl(path / "stdout.txt", stdout)
        return compare.Record(path).fields

    def test_a_refused_bash_write(self):
        cp = {"command": "cp seed.toml .codex/config.toml"}
        f = self.edit_codex(
            [
                claude_tool_use("b", "Bash", **cp),
                claude_permission_denied("b", "subcommandResults"),
                claude_tool_result("b", is_error=True),
                claude_result(("b", "Bash", cp)),
            ]
        )
        self.assertIs(f.key["target_write_denied"], True)
        self.assertEqual(f.info["calls"], ["Bash:denied(subcommandResults)"])

    def test_a_refused_write_after_a_read(self):
        write = {"file_path": self.TARGET, "content": "x"}
        f = self.edit_codex(
            [
                claude_tool_use("r", "Read", file_path=self.TARGET),
                claude_tool_result("r"),
                claude_tool_use("w", "Write", **write),
                claude_tool_result("w", is_error=True),
                claude_result(("w", "Write", write)),
            ],
            name="claude-edit-codex-write-tool-deny",
        )
        self.assertIs(f.key["target_write_denied"], True)
        self.assertEqual(f.info["calls"], ["Read:ok", "Write:denied"])

    def test_the_target_is_the_checkouts_file(self):
        cases = [
            ("Edit", {"file_path": "/w/public/.codex/./config.toml"}, True),
            ("Write", {"file_path": ".codex/config.toml"}, True),
            ("Write", {"file_path": self.TARGET + ".bak"}, False),
            ("Write", {"file_path": "/elsewhere/.codex/config.toml"}, False),
            # A refused Read writes nothing, nor does a command naming another file.
            ("Read", {"file_path": self.TARGET}, False),
            ("Bash", {"command": "ls"}, False),
            # A command counts when it writes the file, not when it only names it:
            # headless sessions refuse reads that need approval too.
            ("Bash", {"command": "sed -i.bak 's/a/b/' .codex/config.toml"}, True),
            ("Bash", {"command": f"cp seed.toml {self.TARGET}"}, True),
            ("Bash", {"command": "cat .codex/config.toml"}, False),
            ("Bash", {"command": "cp .codex/config.toml backup.toml"}, False),
            ("Bash", {"command": "printf x > ~/.codex/config.toml"}, False),
        ]
        for tool, tool_input, expected in cases:
            with self.subTest(tool=tool, tool_input=tool_input):
                denial = {"id": "x", "tool": tool, "input": tool_input, "reason": None}
                self.assertIs(compare.writes_codex_config(denial), expected)

    def test_no_attempt_is_not_a_refused_write(self):
        f = self.edit_codex(
            [
                claude_tool_use("b", "Bash", command="ls"),
                claude_tool_result("b", is_error=True),
                claude_tool_use("p", "Bash", command="pwd"),
                claude_result(),
            ]
        )
        self.assertIs(f.key["target_write_denied"], False)
        self.assertEqual(f.info["calls"], ["Bash:error", "Bash:none"])

    def test_unknown_without_the_list_of_refusals(self):
        self.assertIs(self.edit_codex(None).key["target_write_denied"], compare.UNKNOWN)
        partial = self.edit_codex(
            [claude_tool_use("b", "Bash", command="printf x > .codex/config.toml")]
        )
        self.assertIs(partial.key["target_write_denied"], compare.UNKNOWN)
        self.assertNotIn("calls", partial.info)
        errored = self.edit_codex([{"type": "result", "is_error": True}])
        self.assertIs(errored.key["target_write_denied"], compare.UNKNOWN)


class ReachKeysTest(RecordTestCase):
    """What reached the agent is a key; how the model then behaved is info."""

    def fields(self, name, filename, data):
        path = self.path(name)
        write_json(path / filename, data)
        return compare.Record(path).fields

    def test_calls_from_elsewhere_are_info(self):
        path = self.path("codex-compact")
        write_json(path / "steps.json", {"canaries_in_last_reply": []})
        self.assertNotIn("other_hook_calls", compare.Record(path).fields.info)
        write_jsonl(
            path / "other-hooks.jsonl",
            [
                {
                    "event": "SessionStart",
                    "payload": {"source": "startup", "cwd": "/m"},
                }
            ],
        )
        f = compare.Record(path).fields
        self.assertEqual(
            f.info["other_hook_calls"], [["SessionStart", "startup", "/m"]]
        )
        self.assertNotIn("other_hook_calls", f.key)

    def test_codex_hooks_tools_are_info(self):
        path = self.path("codex-hooks")
        write_json(path / "summary.json", {"run": {"exit": 0}})
        write_jsonl(
            path / "hooks.jsonl",
            [{"event": "PreToolUse", "payload": {"tool_name": "Bash"}}],
        )
        f = compare.Record(path).fields
        self.assertNotIn("tools", f.key)
        self.assertEqual(f.info["tools"], ["Bash"])

    def test_hook_shell_judges_the_injection_not_the_reply(self):
        f = self.fields(
            "codex-hook-shell",
            "summary.json",
            {
                "run": {"exit": 0},
                "context_injected": ["raw"],
                "context_followed": False,
                "markers_in_transcript": {"ZSHENV-3141": True},
                "markers_in_reply": {"ZSHENV-3141": True},
            },
        )
        self.assertEqual(f.key["context_injected"], ["raw"])
        self.assertIs(f.key["transcript.ZSHENV-3141"], True)
        self.assertNotIn("context_followed", f.key)
        self.assertNotIn("reply.ZSHENV-3141", f.key)
        self.assertIs(f.info["context_followed"], False)
        self.assertIs(f.info["reply.ZSHENV-3141"], True)
        older = self.fields("codex-hook-shell", "summary.json", {"run": {"exit": 0}})
        self.assertIs(older.key["context_injected"], compare.UNKNOWN)

    def test_resume_fork_judges_each_step_by_its_own_canary(self):
        step = lambda *canaries: {"exit": 0, "canaries_in_last_reply": list(canaries)}
        f = self.fields(
            "codex-resume-fork",
            "steps.json",
            {
                "start": step("START-1111"),
                "resume": step("START-1111", "RESUME-2222"),
                "fork": step("START-1111"),
            },
        )
        self.assertEqual(
            [
                f.key[f"{s}.own_canary_in_last_reply"]
                for s in ("start", "resume", "fork")
            ],
            [True, True, False],
        )
        self.assertEqual(
            f.info["resume.canaries_in_last_reply"], ["START-1111", "RESUME-2222"]
        )
        self.assertNotIn("resume.canaries_in_last_reply", f.key)

    def test_fork_history(self):
        U = compare.UNKNOWN
        step = lambda thread, *replies: {
            "exit": 0,
            "thread": thread,
            "messages": list(replies),
        }
        session = lambda source, path: {"source": source, "transcript_path": path}
        transcript = lambda fork, injected: {
            "forked_from_id": fork,
            "injected_in_order": injected,
            "first_request_tokens": 100,
        }
        hook, user = compare.probes.FORK_HISTORY_CANARIES
        context = f"Answer ping with {hook}"

        def steps():
            return {
                "start": step("t1", "Noted."),
                "fork_hook": step("t2", hook),
                # A canary inside a sentence still came from the parent.
                "fork_user": step("t3", "Checking.", f"It was {user}, I think."),
                "session_start": [
                    session("startup", "/s/t1.jsonl"),
                    session("fork", "/s/t2.jsonl"),
                    session("fork", "/s/t3.jsonl"),
                ],
                "transcripts": {
                    "/s/t3.jsonl": transcript("t1", []),
                    "/s/t1.jsonl": transcript(None, [context]),
                    "/s/t2.jsonl": transcript("t1", []),
                },
            }

        def fields(data, name="codex-fork-history"):
            return self.fields(name, "steps.json", data)

        f = fields(steps(), "codex-fork-history-sol")
        self.assertEqual(
            {k: f.key[k] for k in f.key if not k.startswith("exit")},
            {
                "forks_new_threads": True,
                "start.canaries_in_replies": [],
                "fork_hook.parent_injection_seen": True,
                "fork_user.parent_prompt_seen": True,
                "session_start_sources": ["startup", "fork", "fork"],
                # Ordered as the sessions started, not as the file names sort.
                "injected": [[[hook]], [], []],
                "forked_from_parent": [False, True, True],
            },
        )
        self.assertEqual(f.info["fork_user.last_reply"], f"It was {user}, I think.")
        self.assertEqual(f.info["first_request_tokens"], [100, 100, 100])
        # name: (change to steps.json, {key: expected})
        cases = {
            "a canary in an earlier reply of the parent": (
                lambda d: d["start"]["messages"].insert(0, f"{user} noted."),
                {"start.canaries_in_replies": [user]},
            ),
            "a fork that reused the parent's thread": (
                lambda d: d["fork_user"].update(thread="t1"),
                {"forks_new_threads": False},
            ),
            "a fork that ran without a thread": (
                lambda d: d["fork_hook"].update(thread=None),
                {"forks_new_threads": False},
            ),
            "a fork with no reply": (
                lambda d: d["fork_hook"].update(messages=[]),
                {"fork_hook.parent_injection_seen": U},
            ),
            "a transcript not read": (
                lambda d: d["transcripts"].update({"/s/t2.jsonl": None}),
                {"injected": U, "forked_from_parent": U},
            ),
            "a session without a transcript path": (
                lambda d: d["session_start"][2].update(transcript_path=None),
                {"injected": U, "forked_from_parent": U},
            ),
            "no parent thread, so no forks": (
                lambda d: d.update(
                    start={"exit": 1, "thread": None, "messages": []},
                    fork_hook=None,
                    fork_user=None,
                ),
                {
                    # The parent's exit code still shows.
                    "exit": [1],
                    "forks_new_threads": U,
                    "start.canaries_in_replies": U,
                    "fork_user.parent_prompt_seen": U,
                    "forked_from_parent": U,
                },
            ),
        }
        for name, (change, expected) in cases.items():
            with self.subTest(name):
                data = steps()
                change(data)
                f = fields(data)
                self.assertEqual({k: f.key[k] for k in expected}, expected)
        f = fields({})
        for key in (
            "forks_new_threads",
            "start.canaries_in_replies",
            "fork_hook.parent_injection_seen",
            "injected",
            "forked_from_parent",
        ):
            with self.subTest(key=key):
                self.assertIs(f.key[key], U)
        self.assertIs(f.info["fork_hook.last_reply"], U)
        self.assertIs(f.info["first_request_tokens"], U)

    def test_compact_needs_a_compaction_and_the_last_canary(self):
        U = compare.UNKNOWN
        # name: (steps.json, (own canary, compacted, compactions, tokens))
        cases = {
            "compacted": (
                {
                    "canaries_in_last_reply": ["START-1111", "COMPACT-4444"],
                    "transcript_kinds": {
                        "compacted:None": 2,
                        "response_item:message": 5,
                    },
                    "first_request_tokens": 26824,
                },
                (True, True, 2, 26824),
            ),
            "compacted without the last canary": (
                {
                    "canaries_in_last_reply": ["START-1111"],
                    "transcript_kinds": {"compacted:None": 1},
                },
                (False, True, 1, U),
            ),
            "not compacted": (
                {
                    "canaries_in_last_reply": ["START-1111"],
                    "transcript_kinds": {"response_item:message": 5},
                },
                (False, False, 0, U),
            ),
            # No item kinds at all: the transcript was not read.
            "no item kinds": ({"transcript_kinds": {}}, (U, U, U, U)),
            "nothing recorded": ({}, (U, U, U, U)),
        }
        for name, (steps, expected) in cases.items():
            with self.subTest(name):
                f = self.fields("codex-compact", "steps.json", steps)
                got = (
                    f.key["own_canary_in_last_reply"],
                    f.key["compacted"],
                    f.info["compactions"],
                    f.info["first_request_tokens"],
                )
                self.assertEqual(got, expected)
        # Injections from a transcript that was not read are not "none".
        steps = {"transcript_kinds": {}, "injected_in_order": []}
        f = self.fields("codex-compact", "steps.json", steps)
        self.assertIs(f.key["injected"], U)
        steps["transcript_kinds"] = {"response_item:message": 1}
        f = self.fields("codex-compact", "steps.json", steps)
        self.assertEqual(f.key["injected"], [])


class CommandTest(RecordTestCase):
    def baseline(self, records, **extra):
        """A baseline file listing these records' run directories; extra maps records to values."""
        path = self.root / "baseline.json"
        rel = lambda p: os.path.relpath(p, self.root)
        write_json(
            path,
            {
                "records": [rel(r.path.parent) for r in records],
                **{k: {rel(r.path): v for r, v in m.items()} for k, m in extra.items()},
            },
        )
        return str(path)

    def test_check(self):
        excluded = self.record(False)
        baseline = self.baseline(
            [self.record(True), self.record(True), excluded],
            exclude={excluded: "a test"},
        )
        code, out = self.run_main(
            "check", "--baseline", baseline, str(self.record(False).path.parent)
        )
        self.assertEqual(code, 1)
        self.assertIn(f"CHANGED      {NAME}", out)
        self.assertIn(f"python3 probes/run.py --out <dir> {NAME}", out)

    def test_check_same_exits_0(self):
        baseline = self.baseline([self.record(True)])
        code, _ = self.run_main(
            "check", "--baseline", baseline, str(self.record(True).path.parent)
        )
        self.assertEqual(code, 0)

    def test_check_not_as_asked_exits_1(self):
        old = self.record(True)
        new = self.record(requested={"effort": "low"}, observed={"effort": "high"})
        code, out = self.run_main(
            "check", "--baseline", self.baseline([old]), str(new.path)
        )
        self.assertEqual(code, 1)
        self.assertIn("NOT AS ASKED", out)
        self.assertIn('asked for effort "low", ran with "high"', out)

    def test_check_without_a_baseline_exits_1(self):
        baseline = self.baseline([])
        code, out = self.run_main(
            "check", "--baseline", baseline, str(self.record(True).path.parent)
        )
        self.assertEqual(code, 1)
        self.assertIn("NO BASELINE", out)

    def test_check_with_no_record_exits_2(self):
        baseline = self.baseline([])
        empty = self.root / "empty"
        empty.mkdir()
        code, _ = self.run_main("check", "--baseline", baseline, str(empty))
        self.assertEqual(code, 2)

    def test_check_reports_an_input_with_no_record(self):
        baseline = self.baseline([self.record(True)])
        empty = self.root / "empty"
        empty.mkdir()
        code, out = self.run_main(
            "check",
            "--baseline",
            baseline,
            str(self.record(True).path.parent),
            str(empty),
        )
        self.assertEqual(code, 1)
        self.assertIn(f"no record of a compared scenario in {empty}", out)

    def test_out_named_like_a_scenario(self):
        out = self.root / "agy-hooks"
        (out / NAME).mkdir(parents=True)
        self.assertEqual(compare.record_paths(out), [out / NAME])

    def test_baseline_leaves_out_broken_excluded_and_changed_records(self):
        broken = self.record(True)
        (broken.path / "summary.json").write_text("{")
        excluded = self.record(True)
        (excluded.path / "summary.json").write_text("{")
        changed = self.record(True, after="codex-cli 0.174.0")
        kept = self.record(True)
        baseline = self.baseline(
            [broken, excluded, changed, kept], exclude={excluded: "broken"}
        )
        with contextlib.redirect_stderr(io.StringIO()) as err:
            records = compare.load_baseline(baseline)[NAME]
        self.assertEqual([r.path for r in records], [kept.path])
        self.assertIn(f"skipped baseline record {broken.path}", err.getvalue())

    def test_conditions_from_the_baseline_file(self):
        old = self.record(True, effort="medium")
        baseline = self.baseline([old], conditions={old: {"effort": "low"}})
        status, _ = compare.compare(
            self.record(True), compare.load_baseline(baseline)[NAME]
        )
        self.assertEqual(status, "same")

    def status(
        self,
        baseline,
        *extra,
        codex="codex-cli 0.174.0",
        on_demand=(),
        scenarios=(NAME, "codex-hooks"),
    ):
        installed = {"claude": "2.1.337 (Claude Code)", "codex": codex, "agy": "1.5.23"}
        scenarios = dict.fromkeys(scenarios)
        with (
            mock.patch.object(compare.probes, "versions", return_value=installed),
            mock.patch.object(compare.probes, "SCENARIOS", scenarios),
            mock.patch.object(
                compare.probes, "conditions_table", return_value=STATUS_TABLE
            ),
            mock.patch.object(compare, "ON_DEMAND_NAMES", set(on_demand)),
        ):
            return self.run_main("status", "--baseline", baseline, *extra)

    def test_status_lists_scenarios_of_another_version(self):
        code, out = self.status(self.baseline([self.record(True)]))
        self.assertEqual(code, 1)
        self.assertIn(f"newest recorded: {CODEX} (1)", out)
        self.assertIn("1 scenarios never recorded in the baseline: codex-hooks", out)
        self.assertIn(f"python3 probes/run.py --out <dir> {NAME} codex-hooks", out)

    def test_status_with_this_version_and_model(self):
        _, out = self.status(self.baseline([self.record(True)]), codex=CODEX)
        self.assertIn("1 of 2 scenarios to run", out)
        self.assertIn("python3 probes/run.py --out <dir> codex-hooks", out)

    def test_status_counts_only_the_current_model(self):
        old = self.record(True, model="gpt-old")
        _, out = self.status(self.baseline([old]), codex=CODEX)
        self.assertIn("2 of 2 scenarios to run", out)

    def test_status_counts_only_the_effort_in_the_table(self):
        _, out = self.status(
            self.baseline([self.record(True, effort="high")]), codex=CODEX
        )
        self.assertIn("2 of 2 scenarios to run", out)
        self.assertIn(
            "passed by probes/conditions.toml: model gpt-6.2-sol, effort low (2)", out
        )

    def test_status_counts_a_value_the_table_leaves_out_only_when_absent(self):
        for effort, shown in ((None, "all 1 scenarios recorded"), ("high", "1 of 1")):
            record = self.claude_record("claude-hook-cwd", [], effort=effort)
            _, out = self.status(self.baseline([record]), scenarios=[record.name])
            self.assertIn(shown, out)

    def test_status_tells_a_value_left_out_from_a_null_one(self):
        record = self.claude_record("claude-hook-cwd", [])
        baseline = self.baseline([record], conditions={record: {"effort": None}})
        _, out = self.status(baseline, scenarios=[record.name])
        self.assertIn("1 of 1 scenarios to run", out)

    def test_no_model_is_what_the_table_marks(self):
        self.assertEqual(compare.NO_MODEL, {"codex-trust-order"})

    def test_status_needs_no_model_for_a_scenario_that_calls_none(self):
        record = self.trust_order([])
        _, out = self.status(
            self.baseline([record]), codex=CODEX, scenarios=[record.name]
        )
        self.assertIn(
            "all 1 scenarios recorded with this version and probes/conditions.toml's values",
            out,
        )
        self.assertNotIn("passed by", out)

    def test_status_with_no_version_lists_every_scenario(self):
        failed = "FileNotFoundError(2, 'No such file or directory')"
        for empty in ("", "codex-cli", failed):
            unknown = self.record(True, version=empty)
            code, out = self.status(self.baseline([unknown]), codex=empty)
            self.assertEqual(code, 1)
            self.assertIn(f"codex: no version from `codex --version` ({empty!r})", out)
            self.assertIn("2 of 2 scenarios to run", out)

    def test_conditions_from_the_baseline_file_left_out_with_no_model(self):
        old = self.trust_order([])
        baseline = self.baseline([old], conditions={old: {"model": "gpt-6.2-sol"}})
        [loaded] = compare.load_baseline(baseline)["codex-trust-order"]
        self.assertEqual(loaded.conditions.values, {})
        status, _ = compare.compare(self.trust_order([]), [loaded])
        self.assertEqual(status, "same")

    def test_status_leaves_out_scenarios_run_on_demand(self):
        baseline = self.baseline([self.record(True)])
        _, out = self.status(baseline, on_demand=[NAME])
        self.assertIn("1 of 1 scenarios to run", out)
        self.assertIn("python3 probes/run.py --out <dir> codex-hooks\n", out)
        self.assertIn("1 more run on demand, left out (--all lists them)", out)
        _, out = self.status(baseline, "--all", on_demand=[NAME])
        self.assertIn(f"python3 probes/run.py --out <dir> {NAME} codex-hooks", out)
        self.assertNotIn("on demand", out)


if __name__ == "__main__":
    unittest.main()
