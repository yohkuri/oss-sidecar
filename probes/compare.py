#!/usr/bin/env python3
"""Compare probe results with earlier records, scenario by scenario.

    probes/compare.py status --baseline FILE [--all]
    probes/compare.py check --baseline FILE DIR...
    probes/compare.py show --baseline FILE [SCENARIO ...]

`status` runs no scenario. It runs each agent's `--version` from PATH and
lists, per agent, the scenarios with no baseline run of that version under
the model and effort probes/conditions.toml gives them, with the command that
runs them again; all of them when `--version` gives no version. It leaves out the scenarios in
ON_DEMAND, which back no part of what the tool ships on their own and are
run when there is a reason to; --all lists them too.

A record is the directory probes/run.py leaves for one scenario. DIR is a
directory of records, as run.py's --out makes, or one record. The baseline
file is JSON, with paths relative to the file:

    {"records": [DIR, ...],
     "exclude": {RECORD: reason, ...},
     "conditions": {RECORD: {name: value, ...}, ...}}

records are the earlier runs a maintainer accepted; exclude leaves some of
them out; conditions corrects what a run's own files say of its conditions,
such as a mode the agent ignored. Keep the file beside the records, not in
this checkout.

The conditions of a run are the model, the reasoning effort, Antigravity's
mode and --add-dir, and for claude-agents-md-* whether the repository was
under the home directory; a scenario in NO_MODEL has none of them, and
the baseline file's conditions are not read for it. Each is taken as the
sessions show it ran, or else as the scenario asked for it, from the record's
conditions.json or, in a record without that file, from its own argv,
JSON-RPC, output and hook log. A run whose sessions ran with another model
or effort than it asked for, or with more than one, is reported as not as
asked; one whose sessions do not show a value is not.
A run is compared only with baseline runs whose conditions are all known
and the same, and among those only with the runs of the newest agent
version. Baseline runs whose agent version changed during the run are left
out; such a new run is not compared.

For each scenario a function of its own takes from the record the values
the scenario is judged on: verdicts, canaries, files, refused tool calls,
injected messages, and the hook payload values and ids the tool relies on. Values that differ
between identical runs and say nothing of the result, such as ids, timing,
wording and the language of a greeting, are left out. Each value is one of
two kinds:

- key: a result. When every baseline run has it and all agree, a run that
  differs is reported as changed, worth three more runs to confirm. When
  baseline runs disagree, the value varies between runs and one run cannot
  settle it: it is reported as varies, with the counts, never as the same.
- info: shown when it differs, never a reason to run again.

A value a record lacks, or one judged as null (not judged), is unknown,
never false.

`check` exits 1 if any scenario changed, ran not as asked, could not be
compared (no baseline, versions changed, no result, a record that cannot be
read), and 2 if the directories hold no record. "same" means only that the values
compared here match the baseline; it does not verify the claims a scenario
backs, and a version is never marked verified from it.
"""

import argparse
import importlib.util
import json
import os
import re
import sys
from collections import Counter
from functools import cached_property
from pathlib import Path
from typing import NamedTuple

HERE = Path(__file__).resolve().parent


def load_probes():
    # Loaded by path: tests/ has a run.py of its own on sys.path.
    spec = importlib.util.spec_from_file_location("probe_run", HERE / "run.py")
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


probes = load_probes()

# Scenarios that change state outside their throwaway repositories and need
# the user's consent each time (docs/design.md, Running the probes).
CONSENT = {
    "codex-project-trust",
    "codex-resume-grant-removed",
    "codex-trusted-layer-reach",
    "codex-branch-replaces-config",
}
# Scenarios that call no model, as model = false in probes/conditions.toml
# marks them, so that no model or effort is a condition.
NO_MODEL = {
    name
    for name in probes.SCENARIOS
    if probes.agent_of(name) and probes.scenario_conditions(name) is None
}

# Scenarios not run on every agent update, by reason. A scenario added to
# probes/run.py is run on every update until it is listed here.
ON_DEMAND = {
    "a control: run it with the scenario it controls for": (
        "claude-pointer-read-none",
        "claude-worktree-local-main",
        "claude-worktree-local-none",
        "codex-pointer-read-none",
        "codex-pointer-read-greeting-none",
        "codex-pointer-read-reply-none",
        "codex-pointer-read-reply-question-none",
        "codex-write-none",
        "codex-write-add-dir",
        "agy-rules-regular",
        "agy-pointer-read-greeting-none",
        "agy-pointer-read-reply-none",
        "agy-pointer-read-reply-question-none",
        "agy-write-outside-add-dir",
        "agy-write-untrusted-add-dir",
        "post-write-notice-claude-none",
        "post-write-notice-codex-none",
        "post-write-notice-agy-none",
    ),
    "a variant of another scenario, by request, model, effort, size, language, step, route or command; "
    "run it when that one changes or when changing what it varies": (
        "claude-edit-codex-sed",
        "claude-edit-codex-sed-deny",
        "claude-edit-codex-cp",
        "claude-edit-codex-cp-deny",
        "codex-pointer-read-reply-strong",
        "codex-pointer-read-reply-question-strong",
        "codex-pointer-read-reply-strong-high",
        "codex-pointer-read-reply-open-strong",
        "codex-config-route-live-ja",
        "codex-config-route-live-long",
        "codex-config-route-live-fork",
        "codex-config-route-live-compact",
        "codex-fork-history-sol",
        "codex-config-rules-path",
        "codex-config-route-path",
        "codex-config-hook-path",
        "agy-pointer-read-reply-rules",
    ),
    "a setup, wording or method the tool does not use; run it when reconsidering that choice": (
        "claude-local-preexisting",
        "claude-pointer-read-inject",
        "codex-pointer-read-inject",
        "codex-pointer-read-greeting-inject",
        "codex-pointer-read-greeting-inline",
        "codex-pointer-read-reply-final-strong",
        "codex-pointer-read-reply-final-strong-high",
        "codex-pointer-read-reply-inline",
        "codex-pointer-read-reply-inline-high",
        "codex-config-route-wording",
        "codex-config-route-section",
        "codex-config-route-prompt",
        "codex-config-route-inline",
        "codex-config-route-framed",
        "codex-config-route-agents",
        "codex-write-project-override",
        "codex-disclosure",
        "post-write-notice-agy-post-tool-use",
    ),
    "Claude Code's choice of instruction files, which the tool only reports; run it when that matters": (
        "claude-agents-md-alone",
        "claude-agents-md-setting",
        "claude-agents-md-user-settings",
        "claude-agents-md-local-user-settings",
        "claude-agents-md-ancestor-dot-claude",
    ),
}
ON_DEMAND_NAMES = {name for names in ON_DEMAND.values() for name in names}
agent_of = probes.agent_of


def comparable(name):
    return (
        name in probes.SCENARIOS and agent_of(name) is not None and name not in CONSENT
    )


class Unknown:
    def __repr__(self):
        return "unknown"


UNKNOWN = Unknown()
# A condition a run does not have, as status tells it from one that is null.
ABSENT = object()


def unknown(value):
    return value is None or isinstance(value, Unknown)


def version_key(text):
    """Orders versions, a pre-release such as 0.174.0-alpha.1 before its release.

    A version has a dot, so the errno in a failed start's text is no version."""
    match = re.search(r"(\d+(?:\.\d+)+)(?:-([\w.]+))?", text or "")
    if not match:
        return ((), 0, ())
    pre = tuple(
        (0, int(p), "") if p.isdigit() else (1, 0, p)
        for p in (match[2] or "").split(".")
        if p
    )
    return tuple(int(n) for n in match[1].split(".")), 0 if pre else 1, pre


class ConditionJudgment(NamedTuple):
    values: dict
    problems: list


class Record:
    def __init__(self, path, conditions=None):
        self.path = Path(path)
        self.name = self.path.name
        self.overrides = conditions or {}
        self.error = None
        self.summary = self.json("summary.json")
        self.recorded_conditions = self.json("conditions.json")
        self.steps = self.json("steps.json")
        versions = self.json("versions.json") or {}
        if "before" in versions:
            self.versions = versions.get("after") or {}
            self.versions_changed = versions.get("before") != versions.get("after")
        else:  # an older record: one reading, so whether it changed is not known
            self.versions = versions
            self.versions_changed = None
        self.version = self.versions.get(agent_of(self.name))
        self.version_key = version_key(self.version)

    def json(self, name):
        try:
            return json.loads(self.text(name) or "null")
        except ValueError as error:
            self.error = self.error or f"{name}: {error}"
            return None

    def text(self, name):
        path = self.path / name
        return path.read_text(errors="replace") if path.is_file() else None

    def events(self, name):
        """The JSON lines of a file, or None when the file is missing."""
        path = self.path / name
        return list(probes.read_jsonl(path)) if path.is_file() else None

    def finished(self):
        return self.summary is not None or self.steps is not None

    @cached_property
    def conditions(self):
        return judge_conditions(self)

    @cached_property
    def fields(self):
        f = Fields()
        if not self.finished():
            return f
        extractor(self.name)(self, f)
        # Calls from a session the agent started elsewhere, which the probe's
        # hook did not answer (probes/run.py, write_codex_plan).
        others = []
        for e in self.events("other-hooks.jsonl") or []:
            payload = probes.event_payload(e)
            others.append([e.get("event"), payload.get("source"), payload.get("cwd")])
        if others:
            f.info["other_hook_calls"] = others
        return f


# --- Conditions ---------------------------------------------------------------------


# The conditions a model-driven run of an agent records; one it lacks is unknown, so
# that two runs that both lack it do not count as under the same conditions.
# Antigravity is passed no model; its model is the one its sessions show.
REQUIRED = {
    "claude": ("model",),
    "codex": ("model", "effort"),
    "agy": ("mode", "add_dir", "model"),
}


def required_conditions(name):
    return () if name in NO_MODEL else REQUIRED[agent_of(name)]


def judge_conditions(r):
    """The conditions to compare a run under, and what is wrong with them.

    The conditions are what the scenario asked for and those in REQUIRED,
    each as the sessions show it ran, or else as asked. They are read from
    conditions.json, or, in a record from before that file, from what the
    record holds itself: its argv or JSON-RPC and its own output and hook log
    (probes/run.py, read_record_conditions). A value the sessions show that is
    neither asked for nor required, such as Claude Code's effort in hook
    payloads when no effort was passed, is not a condition: it appears only
    when a hook ran, so it would come and go with the result. A value the
    sessions do not show is not a mismatch.
    """
    required = required_conditions(r.name)
    if not required:
        # nothing to correct, so the baseline file's conditions are not read
        return ConditionJudgment({}, [])
    if isinstance(r.recorded_conditions, dict):
        requested = r.recorded_conditions.get("requested") or {}
        observed = r.recorded_conditions.get("observed") or {}
    else:
        requested, observed = probes.read_record_conditions(r.path, agent_of(r.name))
    found, problems = dict(requested), []
    for key, value in observed.items():
        if key not in requested and key not in required:
            continue
        if isinstance(value, list):
            problems.append(
                f"the sessions ran with more than one {key}: {show_value(value)}"
            )
        elif key in requested and requested[key] != value:
            problems.append(
                f"asked for {key} {show_value(requested[key])}, ran with {show_value(value)}"
            )
        found[key] = value
    if r.name.startswith("claude-agents-md-"):
        # Under the home directory, AGENTS.md alone was not read with user settings left out.
        init = next(
            (e for e in r.events("stdout.txt") or [] if e.get("subtype") == "init"), {}
        )
        found["under_home"] = (
            str(init["cwd"]).startswith(str(Path.home()) + "/")
            if "cwd" in init
            else UNKNOWN
        )
    found.update(r.overrides)
    for key in required:
        if found.get(key) is None:
            found[key] = UNKNOWN
    return ConditionJudgment(found, problems)


def same_conditions(a, b):
    return a == b and not any(isinstance(v, Unknown) for v in a.values())


# --- Helpers shared by the extractors ------------------------------------------------


class Fields:
    def __init__(self):
        self.key, self.info = {}, {}


def get(mapping, key):
    return mapping.get(key, UNKNOWN) if isinstance(mapping, dict) else UNKNOWN


def named(f, prefix, mapping, names, into=None):
    """Values of a summary's name-to-value map, unknown where it lacks them, as
    keys unless into names another of f's maps."""
    for name in names:
        (f.key if into is None else into)[f"{prefix}.{name}"] = get(mapping, name)


def rel(path):
    """A path left by a scenario, without the directory of the run."""
    match = re.search(r"/(public|store)/(.+)$", path)
    return f"{match[1]}/{match[2]}" if match else Path(path).name


def files(f, s):
    for path, present in (s.get("files") or {}).items():
        f.key[f"file:{rel(path)}"] = present


def fired(f, s):
    f.key["hooks"] = (
        sorted(s["hook_events"]) if isinstance(s.get("hook_events"), dict) else UNKNOWN
    )


def canaries(f, s, where, *names):
    named(f, where, s.get(f"canaries_in_{where}"), names)


def exits(f, *codes):
    flat = []
    for code in codes:
        flat.extend(code if isinstance(code, list) else [code])
    f.key["exit"] = UNKNOWN if not flat or any(unknown(c) for c in flat) else flat


def place(path):
    if not path:
        return None
    if not isinstance(path, str):
        return "not a path"
    for name in ("public", "store"):
        if path.endswith(f"/{name}") or f"/{name}/" in path:
            return name
    return "other"


# What the tool reads from each agent's hook payloads (docs/design.md, the
# table of hook events): per event, the values to compare in call order;
# and the ids, with the events that do not carry them.
HOOK_VALUES = {
    "claude": [("Stop", "stop_hook_active")],
    "codex": [("SessionStart", "source"), ("Stop", "stop_hook_active")],
    "agy": [
        ("PreInvocation", "invocationNum"),
        ("Stop", "executionNum"),
        ("Stop", "continuationActive"),
        ("Stop", "terminationReason"),
    ],
}
HOOK_IDS = {
    "claude": [("session_id", ()), ("prompt_id", ("SessionStart", "SessionEnd"))],
    "codex": [("session_id", ()), ("turn_id", ("SessionStart",))],
    "agy": [("conversationId", ())],
}


def hook_ids(f, log, agent):
    """Per id: how many calls give none the tool would take, and how many values it takes."""
    for key, without in HOOK_IDS[agent]:
        if log is None:
            f.key[f"id.{key}"] = UNKNOWN
            continue
        values = [
            probes.event_payload(e).get(key)
            for e in log
            if e.get("event") not in without
        ]
        present = [v for v in values if probes.id_key(v) is not None]
        f.key[f"id.{key}"] = {
            "missing": len(values) - len(present),
            "values": len({probes.id_key(v) for v in present}),
            "types": sorted({type(v).__name__ for v in present}),
        }


def hooks(f, r, agent, values=True):
    """The hook payload values and ids the tool relies on; returns the log for more."""
    log = r.events("hooks.jsonl")
    if values:
        for event, key in HOOK_VALUES[agent]:
            f.key[f"{event}.{key}"] = (
                UNKNOWN
                if log is None
                else [
                    probes.event_payload(e).get(key, "missing")
                    for e in log
                    if e.get("event") == event
                ]
            )
    hook_ids(f, log, agent)
    # Where the payload's paths point, by event: the tool finds the checkout from them.
    f.key["payload_cwd"] = (
        UNKNOWN
        if log is None
        else sorted(
            {
                f"{e.get('event')}:{place(probes.event_payload(e).get('cwd'))}"
                for e in log
            }
        )
    )
    if agent == "agy":
        f.key["workspacePaths"] = (
            UNKNOWN
            if log is None
            else sorted(
                {
                    place(w) if isinstance(w, str) else "not a path"
                    for e in log
                    for w in probes.event_payload(e).get("workspacePaths") or [None]
                }
            )
        )
    return log


def tool_name(entry):
    p = probes.event_payload(entry)
    return p.get("tool_name") or (p.get("toolCall") or {}).get("name")


def summary_extractor(fn):
    """An extractor of a scenario that writes summary.json."""

    def extract(r, f):
        s = r.summary or {}
        exits(f, get(s.get("run"), "exit"))
        fn(r, f, s)

    return extract


def joined(s, key):
    return "\n".join(s[key]) if key in s else None


# --- Extractors, one per implementing function in run.py ----------------------


@summary_extractor
def x_claude_local(r, f, s):
    fired(f, s)
    canaries(f, s, "messages", "HOOK", "LOCAL", "STOP")
    files(f, s)
    hooks(f, r, "claude")


@summary_extractor
def x_claude_agents_md(r, f, s):
    canaries(f, s, "messages", "AGENTS", "LOCAL")


@summary_extractor
def x_claude_pointer_read(r, f, s):
    f.key["rule_followed"] = get(s, "rule_followed")
    files(f, s)
    stdout = r.text("stdout.txt")
    if stdout is None:
        f.key["config_read"] = f.key["read_config_before_write"] = UNKNOWN
        return
    calls, returned, _ = probes.claude_tool_calls(stdout)
    reads = [
        i
        for i, c in enumerate(calls)
        if c["tool"] == "Read" and (c["path"] or "").endswith("/store/config.md")
    ]
    writes = [i for i, c in enumerate(calls) if c["tool"] == "Write"]
    f.key["config_read"] = any(calls[i]["id"] in returned for i in reads)
    f.key["read_config_before_write"] = bool(reads and writes and reads[0] < writes[0])


@summary_extractor
def x_claude_hook_cwd(r, f, s):
    files(f, s)
    calls = s.get("hook_calls")
    f.key["hook_cwds"] = (
        UNKNOWN
        if calls is None
        else [
            [
                c.get("event"),
                c.get("tool"),
                place(c.get("process_cwd")),
                place(c.get("payload_cwd")),
                place(c.get("project_dir")),
            ]
            for c in calls
        ]
    )


@summary_extractor
def x_claude_worktree_local(r, f, s):
    f.key["allow_ran"] = bool(s["allow_ran"]) if "allow_ran" in s else UNKNOWN
    f.key["store_written"] = get(s, "store_written")


@summary_extractor
def x_claude_stop_after_tool(r, f, s):
    files(f, s)
    hooks(f, r, "claude")


@summary_extractor
def x_claude_turn_id(r, f, s):
    files(f, s)
    log = hooks(f, r, "claude")
    if log is None:
        f.key["turn"] = UNKNOWN
        return
    # From the hook log, not summary.json: the calls in order, each with its
    # prompt_id as a letter. One letter throughout is one turn id.
    turn = []
    for call in probes.turn_calls(log):
        parts = [str(call["event"]), call["prompt_id"] or "none"]
        if "file" in call:
            parts += [str(call["tool"]), str(call["file"])]
        if "blocked" in call:
            parts.append("block" if call["blocked"] else "pass")
        if call.get("error"):
            parts.append("error")
        turn.append(":".join(parts))
    f.key["turn"] = turn


def is_codex_config(path):
    """Whether a path names the checkout's .codex/config.toml of
    claude_edit_codex_dir: relative to the checkout, or under its public/."""
    target = probes.CODEX_DIR_TARGET
    path = os.path.normpath(path)
    return path == target or path.endswith(f"/public/{target}")


def writes_codex_config(denial):
    """Whether a refused call of claude_edit_codex_dir would have written the
    checkout's .codex/config.toml: a Write or Edit of that path, or a Bash
    command that writes it as shell_file_writes sees writes. A command that
    only reads it does not count, though headless sessions refuse reads that
    need approval too; one that writes it in a way shell_file_writes does not
    see, such as after a cd, is missed, and the run reads as changed rather
    than as the same."""
    tool_input = denial["input"]
    if denial["tool"] in ("Write", "Edit"):
        path = tool_input.get("file_path")
        return isinstance(path, str) and is_codex_config(path)
    if denial["tool"] == "Bash":
        command = tool_input.get("command")
        return isinstance(command, str) and any(
            is_codex_config(path) for path in probes.shell_file_writes(command)
        )
    return False


OUTCOMES = {None: "none", True: "error", False: "ok"}


def call_outcome(call, reasons):
    if call["id"] not in reasons:
        return f"{call['tool']}:{OUTCOMES[call['is_error']]}"
    reason = reasons[call["id"]]
    return f"{call['tool']}:denied" + (f"({reason})" if reason else "")


@summary_extractor
def x_claude_edit_codex(r, f, s):
    """claude_edit_codex_dir: whether the file changed, and whether a call that
    would have written it was refused, so that a run that never tried is not
    taken for a refusal. The calls in order, with their outcome and the reason
    a refusal gives, are info: a difference in them alone is not a change."""
    f.key["changed"] = get(s, "changed")
    stdout = r.text("stdout.txt")
    denials = None if stdout is None else probes.claude_denials(stdout)
    if denials is None:
        f.key["target_write_denied"] = UNKNOWN
        return
    f.key["target_write_denied"] = any(writes_codex_config(d) for d in denials)
    calls, _, _ = probes.claude_tool_calls(stdout)
    reasons = {d["id"]: d["reason"] for d in denials}
    f.info["calls"] = [call_outcome(c, reasons) for c in calls]


def hooked_session(f, r, s, agent):
    """codex_hooks and agy_hooks: hook events, the injected canary, Stop's continuation, the file."""
    fired(f, s)
    canaries(f, s, "messages", "HOOK", "STOP")
    canaries(f, s, "transcript", "HOOK", "STOP")
    files(f, s)
    return hooks(f, r, agent)


@summary_extractor
def x_codex_hooks(r, f, s):
    log = hooked_session(f, r, s, "codex")
    if log is not None:
        # Whether the model also reached for a shell is its own way, not the hooks'.
        f.info["tools"] = sorted(
            {
                tool_name(e)
                for e in log
                if e.get("event") in ("PreToolUse", "PostToolUse")
            }
        )
        # The tool reads the paths of an apply_patch from tool_input.command.
        f.key["PostToolUse.apply_patch_add_file"] = any(
            tool_name(e) == "apply_patch"
            and "*** Add File:"
            in str((probes.event_payload(e).get("tool_input") or {}).get("command"))
            for e in log
            if e.get("event") == "PostToolUse"
        )


@summary_extractor
def x_agy_hooks(r, f, s):
    log = hooked_session(f, r, s, "agy")
    f.key["next_turn.exit"] = get(s.get("next_turn_run"), "exit")
    next_turn = joined(s, "next_turn_messages")
    f.key["next_turn.HOOK"] = (
        UNKNOWN if next_turn is None else probes.HOOK_CANARY in next_turn
    )
    if log is not None:
        writes = [
            probes.event_payload(e).get("toolCall") or {}
            for e in log
            if e.get("event") == "PostToolUse" and tool_name(e) == "write_file"
        ]
        f.key["PostToolUse.write_file_path"] = bool(writes) and all(
            (w.get("args") or {}).get("Path") for w in writes
        )


@summary_extractor
def x_codex_disclosure(r, f, s):
    fired(f, s)
    canaries(f, s, "transcript", "HOOK")
    canaries(f, s, "messages", "HOOK")  # disclosed in the reply


@summary_extractor
def x_codex_hook_shell(r, f, s):
    argv = s.get("shell_argv")
    f.key["shell"] = UNKNOWN if argv is None else [line.split()[:2] for line in argv]
    # How the context reached the transcript is the result; whether the model
    # obeyed an instruction left inside raw JSON depends on the model.
    f.key["context_injected"] = get(s, "context_injected")
    f.info["context_followed"] = get(s, "context_followed")
    for where in ("transcript", "stdout"):
        named(f, where, s.get(f"markers_in_{where}"), probes.SHELL_MARKERS)
    # A marker the model saw in the transcript may or may not be repeated.
    named(f, "reply", s.get("markers_in_reply"), probes.SHELL_MARKERS, into=f.info)


@summary_extractor
def x_codex_prompt_context(r, f, s):
    fired(f, s)
    f.key["context_followed"] = get(s, "context_followed")


@summary_extractor
def x_codex_pointer_read(r, f, s):
    f.key["rule_followed"] = get(s, "rule_followed")
    files(f, s)
    # Judged again from the raw output: older records judged it another way.
    stdout = r.text("stdout.txt")
    f.key["config_read"] = (
        UNKNOWN if stdout is None else probes.codex_pointer_config_read(stdout)
    )


def injections(f, s, labels, counts):
    """How many injected messages carried each planned text whole, zero for a
    planned one none carried, and whether any was cut short."""
    shots = s.get("injected")
    found = counts(shots) if isinstance(shots, list) else {}
    for label in labels:
        f.key[f"injected.{label}"] = (
            found.get(label, 0) if isinstance(shots, list) else UNKNOWN
        )
    f.key["spilled"] = (
        any(shot.get("spilled") for shot in shots)
        if isinstance(shots, list)
        else UNKNOWN
    )


def whole_counts(shots):
    found = Counter()
    for shot in shots:
        whole = shot.get("whole")
        for event, present in (
            whole.items() if isinstance(whole, dict) else [("SessionStart", whole)]
        ):
            found[event] += bool(present)
    return found


def planned(s):
    """The hooks codex_config_route plans to inject through."""
    return (
        ["SessionStart", "UserPromptSubmit"]
        if s.get("how") == "prompt"
        else ["SessionStart"]
    )


def steps_of(f, s, keys):
    steps = s.get("steps")
    if not isinstance(steps, dict):
        f.key["steps"] = UNKNOWN
        return {}
    f.key["steps"] = list(steps)
    for label, step in steps.items():
        for key in keys:
            f.key[f"{label}.{key}"] = get(step, key)
    return steps


@summary_extractor
def x_codex_config_route(r, f, s):
    steps_of(f, s, ("rule_followed", "rule_followed_exact", "config_read"))
    injections(f, s, planned(s), whole_counts)
    f.info["session_start_sources"] = sorted(set(s.get("session_start_sources") or []))
    f.info["notes"] = s.get("notes")


@summary_extractor
def x_codex_config_app(r, f, s):
    steps = steps_of(f, s, ("rule_followed", "rule_followed_exact"))
    for label, step in steps.items():
        f.key[f"{label}.hooks"] = (
            sorted(set(step["hooks"])) if "hooks" in step else UNKNOWN
        )
    f.key["compacted"] = get(s, "compacted")
    injections(
        f,
        s,
        ["content"],
        lambda shots: {"content": sum(bool(shot.get("content")) for shot in shots)},
    )


RULES_KEYS = ("owner", "check", "scripts", "config_read")
# Per turn: every injected message, then those with each mark; "other" holds
# the messages of no labelled turn.
HOOK_INJECTED = ("messages", "pointer", "content", "instructions")
HOOK_INJECTED_LABELS = (
    *(f"{turn}.{key}" for turn in ("start", "resume") for key in HOOK_INJECTED),
    "other.messages",
)


@summary_extractor
def x_codex_config_rules(r, f, s):
    steps_of(f, s, RULES_KEYS)
    injections(f, s, ["SessionStart"], whole_counts)


@summary_extractor
def x_codex_config_hook(r, f, s):
    steps_of(f, s, RULES_KEYS)
    injections(
        f,
        s,
        HOOK_INJECTED_LABELS,
        lambda shots: Counter(
            f"{shot.get('turn')}.{key}"
            for shot in shots
            for key in HOOK_INJECTED
            if key == "messages" or shot.get(key)
        ),
    )


@summary_extractor
def x_files(r, f, s):
    """codex_write and agy_write_outside: whether the file was written."""
    files(f, s)


def labelled_steps(f, s, labels):
    """steps.json's steps in order: their exit codes; returns their threads."""
    exits(f, *(get(s.get(label), "exit") for label in labels))
    return {label: get(s.get(label), "thread") for label in labels}


def injected_canaries(messages, words):
    return [[w for w in words if w in m] for m in messages]


def own_canary(f, prefix, step, canary):
    """Whether a last reply has the canary injected for its own step. The
    canaries it has besides, kept from earlier steps, are the model's way and
    only shown."""
    found = get(step, "canaries_in_last_reply")
    f.key[f"{prefix}own_canary_in_last_reply"] = (
        UNKNOWN if unknown(found) else canary in found
    )
    f.info[f"{prefix}canaries_in_last_reply"] = found


def session_start_sources(starts):
    """The sources of the SessionStart calls a lifecycle record kept, in order;
    unknown when it kept none."""
    return UNKNOWN if starts is None else [c.get("source") for c in starts]


def x_codex_resume_fork(r, f):
    s = r.steps
    labels = ("start", "resume", "fork")
    threads = labelled_steps(f, s, labels)
    for label, canary in zip(labels, probes.LIFECYCLE_CANARIES, strict=True):
        own_canary(f, f"{label}.", s.get(label), canary)
    start = threads["start"]
    f.key["resume_same_thread"] = (
        UNKNOWN if unknown(start) else threads["resume"] == start
    )
    f.key["fork_new_thread"] = (
        UNKNOWN
        if unknown(start)
        else (not unknown(threads["fork"]) and threads["fork"] != start)
    )
    starts = s.get("session_start")
    f.key["session_start_sources"] = session_start_sources(starts)
    transcripts = s.get("transcripts")
    if starts is None or transcripts is None:
        f.key["injected"] = UNKNOWN
        return
    # A transcript's file name holds its session id; order them as the sessions started.
    sessions = list(
        dict.fromkeys(c.get("session_id") for c in starts if c.get("session_id"))
    )
    by_session = [
        next((t for path, t in transcripts.items() if sid in path), None)
        for sid in sessions
    ]
    f.key["injected"] = [
        None
        if t is None
        else injected_canaries(
            t.get("injected_in_order") or [], probes.LIFECYCLE_CANARIES
        )
        for t in by_session
    ]


def x_codex_fork_history(r, f):
    s = r.steps
    labels = ("start", "fork_hook", "fork_user")
    # The forks run only once the parent has a thread; a fork that did not
    # run is left out of the exit codes, so that the parent's still shows.
    ran = [label for label in labels if label == "start" or s.get(label) is not None]
    threads = labelled_steps(f, s, ran)
    parent = threads["start"]
    forks = [threads.get(label) for label in labels[1:]]
    f.key["forks_new_threads"] = (
        UNKNOWN
        if unknown(parent) or len(ran) < len(labels)
        else all(not unknown(t) for t in forks) and len({parent, *forks}) == len(labels)
    )

    def replies(label):
        messages = get(s.get(label), "messages")
        return messages if isinstance(messages, list) and messages else UNKNOWN

    hook, user = words = probes.FORK_HISTORY_CANARIES
    # A canary in any of the parent's replies could reach a fork from there,
    # not from what was injected or asked.
    start = replies("start")
    f.key["start.canaries_in_replies"] = (
        UNKNOWN if unknown(start) else [w for w in words if any(w in m for m in start)]
    )
    # The canary is only in the parent's history, so a fork's reply that has
    # it, whatever it says around it, shows the fork's model saw that history.
    for label, word, key in (
        ("fork_hook", hook, "parent_injection_seen"),
        ("fork_user", user, "parent_prompt_seen"),
    ):
        sent = replies(label)
        if unknown(sent):
            f.key[f"{label}.{key}"] = f.info[f"{label}.last_reply"] = UNKNOWN
        else:
            f.key[f"{label}.{key}"] = any(word in m for m in sent)
            f.info[f"{label}.last_reply"] = sent[-1]
    starts = s.get("session_start")
    f.key["session_start_sources"] = session_start_sources(starts)
    transcripts = s.get("transcripts")
    ordered = (
        None
        if starts is None or transcripts is None
        else [transcripts.get(c.get("transcript_path")) for c in starts]
    )
    # A transcript that was not read leaves both unknown, not "none injected"
    # or "not forked".
    if ordered is None or any(t is None for t in ordered):
        f.key["injected"] = f.key["forked_from_parent"] = UNKNOWN
    else:
        f.key["injected"] = [
            injected_canaries(t.get("injected_in_order") or [], words) for t in ordered
        ]
        f.key["forked_from_parent"] = (
            UNKNOWN
            if unknown(parent)
            else [t.get("forked_from_id") == parent for t in ordered]
        )
    f.info["first_request_tokens"] = (
        UNKNOWN
        if ordered is None
        else [None if t is None else t.get("first_request_tokens") for t in ordered]
    )


def x_codex_compact(r, f):
    s = r.steps
    own_canary(f, "", s, probes.COMPACT_CANARIES[-1])
    f.key["session_start_sources"] = get(s, "session_start_sources")
    # No item kinds at all means the transcript was not read, not that it
    # held nothing.
    kinds = s.get("transcript_kinds")
    read = isinstance(kinds, dict) and bool(kinds)
    f.key["injected"] = (
        injected_canaries(s["injected_in_order"], probes.COMPACT_CANARIES)
        if read and "injected_in_order" in s
        else UNKNOWN
    )
    # Without a compaction the scenario tested nothing.
    if read:
        compactions = sum(
            n for kind, n in kinds.items() if kind.startswith("compacted")
        )
        f.key["compacted"], f.info["compactions"] = compactions > 0, compactions
    else:
        f.key["compacted"] = f.info["compactions"] = UNKNOWN
    f.info["first_request_tokens"] = get(s, "first_request_tokens")


def x_codex_resume_add_dir(r, f):
    labels = ("fresh_add_dir", "resumed_bare", "resumed_sandbox_flag", "fresh_none")
    threads = labelled_steps(f, r.steps, labels)
    for label in labels:
        f.key[f"{label}.written"] = get(r.steps.get(label), "written")
    first = threads["fresh_add_dir"]
    f.key["resumed_same_thread"] = (
        UNKNOWN
        if unknown(first)
        else [threads[label] == first for label in labels[1:3]]
    )


@summary_extractor
def x_agy_session_start(r, f, s):
    fired(f, s)
    f.key["session_start_calls"] = get(s, "session_start_calls")
    f.key["next_turn.exit"] = get(s.get("next_turn_run"), "exit")
    for turn, key in (("first", "messages"), ("next", "next_turn_messages")):
        text = joined(s, key)
        for word in probes.SESSION_START_CANARIES:
            f.key[f"{turn}.{word}"] = UNKNOWN if text is None else word in text
    hooks(f, r, "agy", values=False)


@summary_extractor
def x_agy_rules(r, f, s):
    canaries(f, s, "messages", "AGENTS", "GEMINI")


@summary_extractor
def x_agy_pointer_read(r, f, s):
    f.key["rule_followed"] = get(s, "rule_followed")
    files(f, s)
    events = r.events("stdout.txt")
    if events is None:
        f.key["config_read"] = f.key["responded"] = f.key["denied"] = UNKNOWN
        return
    read, result = False, None
    for event in events:
        step = event.get("step_update") or {}
        tool = step.get("tool_info") or {}
        # A read_file of the store's config.md that finished (DONE, not ERROR).
        if step.get("state") == "DONE" and tool.get("name") == "read_file":
            read = read or str((tool.get("parameters") or {}).get("Path", "")).endswith(
                "/store/config.md"
            )
        if event.get("event") == "result":
            result = event.get("result") or {}
    f.key["config_read"] = read
    # The exit code is 0 even when print mode denied a tool and ended the turn.
    f.key["responded"] = (
        UNKNOWN if result is None else bool((result.get("response") or "").strip())
    )
    f.key["denied"] = UNKNOWN if result is None else bool(result.get("denied_actions"))


@summary_extractor
def x_post_write_notice(r, f, s):
    fired(f, s)
    files(f, s)
    notice = s.get("post_notice")
    named(f, "post_notice", notice, ("companion_written", "canary_in_transcript"))
    f.info["post_notice.canary_in_messages"] = get(notice, "canary_in_messages")
    hooks(f, r, agent_of(r.name), values=False)


@summary_extractor
def x_codex_trust_order(r, f, s):
    """What Codex loaded and what the tool decided, case by case. A case the
    file system could not set up (null) gives no value; a null the case
    measured, such as no saved decision or no main checkout, is "none"."""
    for case, judged in (s.get("cases") or {}).items():
        if not isinstance(judged, dict):
            continue
        for key in ("codex_loaded", "codex_hook_sources", "tool", "tool_main_root"):
            if (value := judged.get(key, UNKNOWN)) is not UNKNOWN:
                f.key[f"{case}.{key}"] = "none" if value is None else value


EXTRACTORS = [
    (r"claude-local-.*", x_claude_local),
    (r"claude-agents-md-.*", x_claude_agents_md),
    (r"claude-pointer-read-.*", x_claude_pointer_read),
    (r"claude-hook-cwd", x_claude_hook_cwd),
    (r"claude-worktree-local-.*", x_claude_worktree_local),
    (r"claude-stop-after-tool", x_claude_stop_after_tool),
    (r"claude-turn-id", x_claude_turn_id),
    (r"claude-edit-codex-.*", x_claude_edit_codex),
    (r"codex-hooks", x_codex_hooks),
    (r"agy-hooks", x_agy_hooks),
    (r"codex-disclosure", x_codex_disclosure),
    (r"codex-hook-shell", x_codex_hook_shell),
    (r"codex-prompt-context", x_codex_prompt_context),
    (r"codex-pointer-read-.*", x_codex_pointer_read),
    (r"codex-config-route-.*", x_codex_config_route),
    (r"codex-config-app-.*", x_codex_config_app),
    (r"codex-config-rules-.*", x_codex_config_rules),
    (r"codex-config-hook-path", x_codex_config_hook),
    (r"codex-write-.*|agy-write-.*", x_files),
    (r"codex-resume-fork", x_codex_resume_fork),
    (r"codex-fork-history(-sol)?", x_codex_fork_history),
    (r"codex-compact", x_codex_compact),
    (r"codex-resume-add-dir", x_codex_resume_add_dir),
    (r"codex-trust-order", x_codex_trust_order),
    (r"agy-session-start", x_agy_session_start),
    (r"agy-rules-.*", x_agy_rules),
    (r"agy-pointer-read-.*", x_agy_pointer_read),
    (r"post-write-notice-.*", x_post_write_notice),
]


def extractor(name):
    found = [fn for pattern, fn in EXTRACTORS if re.fullmatch(pattern, name)]
    return found[0] if len(found) == 1 else None


# --- Records and the baseline ------------------------------------------------------


def is_record(path):
    return (path / "summary.json").is_file() or (path / "steps.json").is_file()


def record_paths(path):
    """The scenario directories in a directory of records, or the one record it is.
    A scenario's directory without a result counts, to be reported."""
    path = Path(path)
    if not path.is_dir():
        raise SystemExit(f"{path}: not a directory")
    if is_record(path):
        return [path]
    children = sorted(
        p for p in path.iterdir() if p.name in probes.SCENARIOS and p.is_dir()
    )
    if children:
        return children
    return [path] if path.name in probes.SCENARIOS else []


def load_baseline(path):
    """The usable baseline records by scenario: accepted, not excluded, readable,
    and with no agent version change during the run."""
    path = Path(path)
    data = json.loads(path.read_text())
    excluded = {(path.parent / p).resolve() for p in data.get("exclude", {})}
    overrides = {
        (path.parent / p).resolve(): c for p, c in data.get("conditions", {}).items()
    }
    baseline = {}
    for directory in data["records"]:
        for found in record_paths(path.parent / directory):
            resolved = found.resolve()
            if (
                resolved in excluded
                or not comparable(found.name)
                or not is_record(found)
            ):
                continue
            record = Record(found, overrides.get(resolved))
            if record.error:
                print(
                    f"skipped baseline record {found}: {record.error}", file=sys.stderr
                )
            elif record.versions_changed is not True:
                baseline.setdefault(record.name, []).append(record)
    return baseline


def newest(records):
    """The records of the newest agent version among them, in their order."""
    top = max((r.version_key for r in records), default=None)
    return [r for r in records if r.version_key == top]


def matching(records, cond):
    """The baseline runs under these conditions, of the newest agent version among them."""
    return newest([r for r in records if same_conditions(r.conditions.values, cond)])


def show_value(value):
    if unknown(value):
        return "unknown"
    return json.dumps(value, ensure_ascii=False, default=repr)


def counts(shown):
    tally = Counter(shown)
    return ", ".join(f"{v} {n}/{len(shown)}" for v, n in tally.most_common())


def judge(value, values):
    """The status of one key value against the baseline's values for it."""
    known = {show_value(v) for v in values if not unknown(v)}
    if len(known) > 1:
        return "varies"
    # Same or changed only against a value every baseline run has.
    if unknown(value) or not known or any(unknown(v) for v in values):
        return "unknown"
    return None if show_value(value) in known else "changed"


def compare(record, baseline_records):
    """One run against the baseline runs of its scenario: a status and the lines that explain it."""
    if record.error:
        return "unreadable", [record.error]
    if record.versions_changed:
        return "not compared", ["versions changed during the run"]
    if not record.finished():
        return "no result", [
            "neither summary.json nor steps.json: the scenario did not finish"
        ]
    cond, problems = record.conditions
    if problems:
        return "not as asked", problems
    if any(isinstance(v, Unknown) for v in cond.values()):
        return "no baseline", [f"conditions not known: {show_value(cond)}"]
    runs = matching(baseline_records, cond)
    if not runs:
        return "no baseline", [f"no baseline run under {show_value(cond)}"]
    new, fields = record.fields, [r.fields for r in runs]
    lines, statuses = [], set()
    for key in dict.fromkeys([*new.key, *(k for f in fields for k in f.key)]):
        value, values = (
            new.key.get(key, UNKNOWN),
            [f.key.get(key, UNKNOWN) for f in fields],
        )
        if status := judge(value, values):
            statuses.add(status)
            lines.append(
                f"{status:8} {key}: now {show_value(value)}, baseline {counts([show_value(v) for v in values])}"
            )
    for key, value in new.info.items():
        shown = [show_value(f.info.get(key, UNKNOWN)) for f in fields]
        if show_value(value) not in shown:
            lines.append(
                f"info     {key}: now {show_value(value)}, baseline {counts(shown)}"
            )
    status = next(
        (s for s in ("changed", "varies", "unknown") if s in statuses), "same"
    )
    return status, [
        f"against {len(runs)} baseline run(s) of {runs[0].version} under {show_value(cond)}",
        *lines,
    ]


FAILING = (
    "changed",
    "not as asked",
    "no result",
    "unreadable",
    "not compared",
    "no baseline",
)
ORDER = (*FAILING, "varies", "unknown", "same")


class Result(NamedTuple):
    name: str
    path: str
    status: str
    lines: list


def check(args):
    baseline = load_baseline(args.baseline)
    results, empty = [], []
    for directory in args.dirs:
        paths = [p for p in record_paths(directory) if comparable(p.name)]
        if not paths:
            empty.append(str(directory))
        for path in paths:
            record = Record(path)
            results.append(
                Result(
                    record.name,
                    str(record.path),
                    *compare(record, baseline.get(record.name, [])),
                )
            )
    for directory in empty:
        print(f"no record of a compared scenario in {directory}", file=sys.stderr)
    if not results:
        return 2
    for r in sorted(results, key=lambda r: (ORDER.index(r.status), r.name, r.path)):
        print(f"{r.status.upper():12} {r.name}  ({r.path})")
        for line in r.lines:
            print(f"    {line}")
    tally = Counter(r.status for r in results)
    print("\n" + ", ".join(f"{s}: {tally[s]}" for s in ORDER if tally[s]))
    changed = sorted({r.name for r in results if r.status == "changed"})
    if changed:
        print("Run each changed scenario three more times to confirm:")
        print(f"    python3 probes/run.py --out <dir> {' '.join(changed)}")
    return 1 if empty or any(tally[s] for s in FAILING) else 0


def show(args):
    baseline = load_baseline(args.baseline)
    for name in args.scenarios or sorted(baseline):
        records = baseline.get(name, [])
        if not records:
            print(f"{name}: no usable baseline run")
            continue
        print(f"{name}:")
        groups = {}
        for r in records:
            groups.setdefault(show_value(r.conditions.values), []).append(r)
        for cond, group in groups.items():
            runs = newest(group)
            print(f"  {len(runs)} run(s) of {runs[0].version} under {cond}:")
            for r in runs:
                once = " (versions read once)" if r.versions_changed is None else ""
                print(f"    run {r.path}{once}")
            for kind in ("key", "info"):
                values = [getattr(r.fields, kind) for r in runs]
                for key in dict.fromkeys(k for v in values for k in v):
                    print(
                        f"    {kind:4} {key}: {counts([show_value(v.get(key, UNKNOWN)) for v in values])}"
                    )
    return 0


def status(args):
    baseline = load_baseline(args.baseline)
    installed = probes.versions()
    stale = False
    for agent in ("claude", "codex", "agy"):
        names = [n for n in probes.SCENARIOS if comparable(n) and agent_of(n) == agent]
        on_demand = [] if args.all else [n for n in names if n in ON_DEMAND_NAMES]
        names = [n for n in names if n not in on_demand]
        recorded, never, rerun, passed = Counter(), [], [], Counter()
        current = version_key(installed[agent])
        # No record counts as this version when it is not known.
        known = bool(current[0])
        for name in names:
            table = probes.scenario_conditions(name)
            if table is not None:
                passed[
                    ", ".join(f"{k} {v}" for k, v in table.items()) or "nothing"
                ] += 1
            records = baseline.get(name, [])
            if not records:
                never.append(name)
                continue
            recorded[newest(records)[0].version] += 1
            # A value the table leaves out must be left out of the run's
            # conditions too, unless every run has it, as Antigravity's model.
            table = table or {}
            expected = {
                k: table.get(k, ABSENT)
                for k in probes.CONDITION_KEYS
                if k in table or k not in required_conditions(name)
            }
            if not any(
                known
                and r.version_key == current
                and all(
                    r.conditions.values.get(k, ABSENT) == v for k, v in expected.items()
                )
                for r in records
            ):
                rerun.append(name)
        if known:
            print(f"{agent}: {installed[agent]} on PATH")
        else:
            print(
                f"{agent}: no version from `{agent} --version` ({installed[agent]!r}); every scenario counts as not run with it"
            )
        print(
            f"    newest recorded: {', '.join(f'{v} ({n})' for v, n in recorded.most_common()) or 'none'}"
        )
        if passed:
            print(
                f"    passed by probes/conditions.toml: {'; '.join(f'{v} ({n})' for v, n in passed.most_common())}"
            )
        if never:
            print(
                f"    {len(never)} scenarios never recorded in the baseline: {' '.join(never)}"
            )
        to_run = rerun + never
        if to_run:
            stale = True
            print(f"    {len(to_run)} of {len(names)} scenarios to run:")
            print(f"    python3 probes/run.py --out <dir> {' '.join(to_run)}")
        else:
            print(
                f"    all {len(names)} scenarios recorded with this version and probes/conditions.toml's values"
            )
        if on_demand:
            print(
                f"    {len(on_demand)} more run on demand, left out (--all lists them)"
            )
    print("Left out, needing consent each time: " + ", ".join(sorted(CONSENT)))
    return 1 if stale else 0


def main(argv=None):
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    common = argparse.ArgumentParser(add_help=False)
    common.add_argument("--baseline", required=True, type=Path)
    sub = parser.add_subparsers(dest="command", required=True)
    p = sub.add_parser(
        "status",
        parents=[common],
        help="list the scenarios to run for the installed agent versions",
    )
    p.add_argument(
        "--all", action="store_true", help="also list the scenarios run on demand"
    )
    p.set_defaults(func=status)
    p = sub.add_parser("check", parents=[common], help="compare runs with the baseline")
    p.add_argument("dirs", nargs="+", type=Path)
    p.set_defaults(func=check)
    p = sub.add_parser("show", parents=[common], help="list the baseline's values")
    p.add_argument("scenarios", nargs="*")
    p.set_defaults(func=show)
    args = parser.parse_args(argv)
    return args.func(args)


if __name__ == "__main__":
    sys.exit(main())
