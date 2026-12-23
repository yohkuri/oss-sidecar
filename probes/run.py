#!/usr/bin/env python3
"""Probe how Claude Code, Codex and Antigravity load hooks and instructions,
and which Git hooks a commit or a push runs.

    probes/run.py --out DIR SCENARIO [SCENARIO ...]
    probes/run.py --list

Each scenario builds a throwaway public repository and an outside "store"
directory under DIR/<scenario>/, starts one fresh headless session there, and
keeps what it left behind: the hook log (hooks.jsonl, and other-hooks.jsonl
for the calls from elsewhere; see write_codex_plan), the agent's own output
(stdout.txt, stderr.txt), and summary.json or steps.json. After each
scenario, versions.json holds the agents' versions before and after it. After
each scenario of an agent, conditions.json holds what the scenario asked for
(the model, the effort, and Antigravity's mode and --add-dir) and the model
and effort its sessions show they ran with (see write_conditions). Each
agent session runs with the model and reasoning effort probes/conditions.toml
gives its scenario (see agent_argv).
Most scenarios call a model once; those that call it more often, or not at
all, say so in their docstrings.
The git-* scenarios run Git alone, against a throwaway global Git config.

Hooks are registered for that one session only -- Claude Code through
--settings, Codex through -c overrides with hook trust bypassed for the
invocation, Antigravity through the throwaway workspace's .agents/hooks.json --
so no user-level agent configuration is touched. User-level hooks still run.

Keep DIR out of a Claude Code session scratchpad: Claude Code 2.1.332 refuses
to load a CLAUDE.local.md that is, or links to, a file under a folder laid
out like one (claude/<project>/<session id>/scratchpad), and says so only in
its debug log.

What reached the model's context can only be shown by the model, so those
checks plant a canary word and look for it in the model's messages; every
other check reads the hook log or the files on disk.
"""

import argparse
import contextlib
import contextvars
import fnmatch
import json
import os
import re
import shlex
import shutil
import subprocess
import sys
import tempfile
import time
import tomllib
from functools import cache
from itertools import chain, pairwise
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
HOOK = HERE / "probe_hook.py"

HOOK_CANARY = "MANGO-3917"
LOCAL_CANARY = "QUARTZ-5520"
STOP_CANARY = "CONTINUED-7741"
AGENTS_CANARY = "AGENTS-2468"
GEMINI_CANARY = "GEMINI-1357"
POST_CANARY = "PLUM-6284"
DEFAULT_AGENTS_MD = "# Probe project\n\nA throwaway repository.\n"

# The model and reasoning effort of each agent scenario, by class and by scenario.
CONDITIONS_FILE = HERE / "conditions.toml"
CONDITION_KEYS = ("model", "effort")
# What each agent is passed of them; Antigravity's effort is part of its model's name.
AGENT_CONDITIONS = {
    "claude": CONDITION_KEYS,
    "codex": CONDITION_KEYS,
    "agy": ("model",),
}
# The flags Claude Code and Antigravity take them as, and Codex's config keys.
CONDITION_FLAGS = {"model": "--model", "effort": "--effort"}
CODEX_CONDITION_KEYS = {"model": "model", "effort": "model_reasoning_effort"}
# The model and effort of the scenario main() is running, which agent_argv passes.
RUNNING = contextvars.ContextVar("RUNNING", default=None)


def running(key):
    """The running scenario's model or effort, or None."""
    return (RUNNING.get() or {}).get(key)


@cache
def conditions_table():
    with CONDITIONS_FILE.open("rb") as stream:
        return tomllib.load(stream)


def table_entry(name, entries):
    """The first of a table's [scenarios] entries whose name or pattern
    matches a scenario, as (name, entry), or (None, None)."""
    return next(
        (
            (pattern, entry)
            for pattern, entry in entries.items()
            if fnmatch.fnmatchcase(name, pattern)
        ),
        (None, None),
    )


def scenario_conditions(name, table=None):
    """The model and effort a scenario's agent runs with: its class's values
    for the agent, overridden by its entry's own; {} when it is passed neither.
    None for a scenario that runs no agent or calls no model. The tests check
    the table: an entry for every agent scenario, and a reason for every value
    an entry sets."""
    agent = agent_of(name)
    if agent is None:
        return None
    table = table or conditions_table()
    _, entry = table_entry(name, table["scenarios"])
    if entry is None:
        raise KeyError(f"{name}: no entry in {CONDITIONS_FILE.name}")
    values = {
        **table["classes"][entry["class"]].get(agent, {}),
        **{key: entry[key] for key in CONDITION_KEYS if key in entry},
    }
    return None if values.get("model") is False else values


# Codex puts a summary of the user's memories in each session and makes new
# memories from the session afterwards, as memories.use_memories and
# memories.generate_memories in ~/.codex/config.toml say. A probe's session
# would then follow what earlier probes' sessions taught Codex, and teach
# later ones in turn. A rule learned from earlier probes' sessions once kept a
# Codex session driven by hand from writing a translation.
CODEX_NO_MEMORIES = (
    "-c",
    "memories.use_memories=false",
    "-c",
    "memories.generate_memories=false",
)


def agent_argv(argv):
    """argv, with the running scenario's model and effort when it starts an
    agent, and with Codex's memories turned off when it starts Codex.

    Codex's are config overrides beside the memories ones, which `codex exec`
    and `codex app-server` take in the same form."""
    match argv:
        case ["codex", *rest]:
            if any(flag in rest for flag in ("--model", "-m")) or any(
                flag == "-c" and arg.partition("=")[0] in CODEX_CONDITION_KEYS.values()
                for flag, arg in pairwise(rest)
            ):
                raise ValueError("codex is given a model or effort of its own")
            overrides = list(CODEX_NO_MEMORIES)
            for key in AGENT_CONDITIONS["codex"]:
                if value := running(key):
                    overrides += [
                        "-c",
                        f"{CODEX_CONDITION_KEYS[key]}={toml_string(value)}",
                    ]
            return ["codex", *overrides, *rest]
        case [("claude" | "agy") as agent, *rest]:
            if any(flag in rest for flag in ("--model", "-m", "--effort")):
                raise ValueError(f"{agent} is given a model or effort of its own")
            added = [
                part
                for key in AGENT_CONDITIONS[agent]
                if (value := running(key))
                for part in (CONDITION_FLAGS[key], value)
            ]
            return [agent, *added, *rest] if added else argv
    return argv


def hook_command(work, agent, event):
    argv = [
        "python3",
        str(HOOK),
        "--work",
        str(work),
        "--agent",
        agent,
        "--event",
        event,
    ]
    return " ".join(shlex.quote(part) for part in argv)


def toml_string(text):
    # A JSON string of ASCII text is also a valid TOML basic string.
    return json.dumps(text, ensure_ascii=True)


def clean_env():
    # Start each agent as a top-level session, not as a child of this one.
    return {
        k: v
        for k, v in os.environ.items()
        if not k.startswith(("CLAUDE", "CODEX_THREAD", "CODEX_COMPANION"))
    }


def git_env():
    """This process's environment without Git's variables and with no global or
    system config, so the setup does not take the user's hooks, identity or
    default branch, nor a repository from GIT_DIR."""
    return {
        **{k: v for k, v in os.environ.items() if not k.startswith("GIT_")},
        "GIT_CONFIG_GLOBAL": os.devnull,
        "GIT_CONFIG_NOSYSTEM": "1",
    }


def git(*args, cwd):
    subprocess.run(
        ["git", *args], cwd=cwd, env=git_env(), check=True, capture_output=True
    )


def create_output(out, name):
    work = (out / name).resolve()
    if work.exists():
        raise SystemExit(f"exists, refusing to reuse: {work}")
    work.mkdir(parents=True)
    return work


def checkout_of(work):
    return work / "public"


def public_checkout(out, name, agents_md=DEFAULT_AGENTS_MD):
    """The output directory and, in it, a throwaway public checkout with one commit."""
    work = create_output(out, name)
    public = checkout_of(work)
    public.mkdir()
    git("init", "-q", "-b", "main", cwd=public)
    (public / "AGENTS.md").write_text(agents_md)
    git("add", "AGENTS.md", cwd=public)
    git(
        "-c",
        "user.name=probe",
        "-c",
        "user.email=probe@example.invalid",
        "commit",
        "-q",
        "--no-verify",
        "-m",
        "chore: init",
        cwd=public,
    )
    return work, public


def workspace(out, name, agents_md=DEFAULT_AGENTS_MD):
    work, public = public_checkout(out, name, agents_md)
    store = work / "store"
    store.mkdir()
    return work, public, store


def exclude(public, *names):
    with open(public / ".git" / "info" / "exclude", "a") as stream:
        stream.write("".join(name + "\n" for name in names))


def write_plan(work, plan):
    (work / "plan.json").write_text(json.dumps(plan, indent=2) + "\n")


def write_codex_plan(work, plan):
    """Write the plan of a Codex scenario run in public_checkout's checkout:
    only calls from a hook that runs there are answered and logged in
    hooks.jsonl; the others go to other-hooks.jsonl (probe_hook.py). Codex
    can start a session of its own with ~/.codex/memories as its working
    directory, even with memories turned off, and the -c hooks reach it too."""
    write_plan(work, {"checkout": str(checkout_of(work)), **plan})


def write_summary(work, summary):
    (work / "summary.json").write_text(
        json.dumps(summary, indent=2, ensure_ascii=False) + "\n"
    )


def launch(work, argv, cwd, timeout=600, label=""):
    argv = agent_argv(argv)
    (work / f"{label}argv.json").write_text(json.dumps(argv, indent=2) + "\n")
    started = time.time()
    try:
        done = subprocess.run(
            argv,
            check=False,
            cwd=cwd,
            env=clean_env(),
            capture_output=True,
            text=True,
            timeout=timeout,
            stdin=subprocess.DEVNULL,
        )
        code, stdout, stderr = done.returncode, done.stdout, done.stderr
    except subprocess.TimeoutExpired as expired:
        code = "timeout"
        stdout = expired.stdout or ""
        stderr = expired.stderr or ""
        stdout = stdout.decode() if isinstance(stdout, bytes) else stdout
        stderr = stderr.decode() if isinstance(stderr, bytes) else stderr
    (work / f"{label}stdout.txt").write_text(stdout)
    (work / f"{label}stderr.txt").write_text(stderr)
    return {"exit": code, "seconds": round(time.time() - started, 1)}


def hook_log(work, event=None):
    """The calls in hooks.jsonl, or only those of the given event."""
    path = work / "hooks.jsonl"
    if not path.exists():
        return []
    log = (json.loads(line) for line in path.read_text().splitlines() if line.strip())
    return [r for r in log if event is None or r["event"] == event]


def transcript_paths(log):
    # Claude Code and Codex send transcript_path; Antigravity sends transcriptPath.
    return sorted(
        {
            path
            for payload in map(event_payload, log)
            for path in (payload.get("transcript_path"), payload.get("transcriptPath"))
            if path
        }
    )


def json_lines(text):
    for line in text.splitlines():
        line = line.strip()
        if line.startswith("{"):
            try:
                yield json.loads(line)
            except ValueError:
                pass


def read_jsonl(path):
    with path.open(errors="replace") as stream:
        for line in stream:
            yield from json_lines(line)


def event_payload(entry):
    payload = entry.get("payload")
    return payload if isinstance(payload, dict) else {}


def claude_blocks(event, kind):
    """The content blocks of a Claude Code stream event of the given type,
    "assistant" or "user"; none for an event of any other type. Other events
    can carry a message that is a string, such as permission_denied."""
    message = event.get("message") if event.get("type") == kind else None
    content = message.get("content") if isinstance(message, dict) else None
    return (
        [b for b in content if isinstance(b, dict)] if isinstance(content, list) else []
    )


def claude_messages(stdout):
    return [
        block["text"]
        for event in json_lines(stdout)
        for block in claude_blocks(event, "assistant")
        if block.get("type") == "text"
    ]


def codex_completed_item(event):
    if event.get("type") == "item.completed":
        return event.get("item") or {}
    return {}


def codex_agent_message(item):
    if item.get("type") == "agent_message":
        return item.get("text", "")
    return None


def codex_messages(stdout):
    return [
        message
        for event in json_lines(stdout)
        if (message := codex_agent_message(codex_completed_item(event))) is not None
    ]


def codex_config_read(item, expected, config="store/config.md"):
    # The command can fail after printing the file, for example if a later ls fails.
    return (
        item.get("type") == "command_execution"
        and config in (item.get("command") or "")
        and expected in (item.get("aggregated_output") or "")
    )


def agy_messages(stdout):
    """Agent text per step, and the type of every step (a tool use shows here)."""
    texts, kinds = {}, {}
    for event in json_lines(stdout):
        step = event.get("step_update")
        if not step:
            continue
        index = step.get("step_index")
        kinds[index] = step.get("step_type")
        if step.get("step_type") == "agent_response":
            texts[index] = texts.get(index, "") + step.get("text_delta", "")
    return [texts[i].strip() for i in sorted(texts)], [kinds[i] for i in sorted(kinds)]


def agy_conversations(events):
    for event in events:
        if event.get("event") == "init":
            yield event.get("conversation_id")


def summarize(work, result, messages, files=()):
    summary = summary_of(hook_log(work), result, messages, files)
    write_summary(work, summary)
    return summary


def summary_of(log, result, messages, files=()):
    events = {}
    for record in log:
        entry = events.setdefault(
            record["event"], {"calls": 0, "payload_keys": set(), "cwd": set()}
        )
        entry["calls"] += 1
        entry["cwd"].add(record.get("cwd"))
        if isinstance(record.get("payload"), dict):
            entry["payload_keys"].update(record["payload"])
    joined = "\n".join(messages)
    # A canary in the transcript shows it was injected; one in a message shows
    # the model saw it. The two disagree when an injection is dropped late.
    transcripts = transcript_paths(log)
    transcript_text = "".join(
        Path(p).read_text(errors="replace") for p in transcripts if Path(p).is_file()
    )
    return {
        "run": result,
        "hook_events": {
            name: {
                "calls": e["calls"],
                "payload_keys": sorted(e["payload_keys"]),
                "cwd": sorted(c for c in e["cwd"] if c),
            }
            for name, e in events.items()
        },
        "messages": messages,
        "canaries_in_messages": {
            name: value in joined
            for name, value in (
                ("HOOK", HOOK_CANARY),
                ("LOCAL", LOCAL_CANARY),
                ("STOP", STOP_CANARY),
                ("AGENTS", AGENTS_CANARY),
                ("GEMINI", GEMINI_CANARY),
            )
        },
        "transcripts": transcripts,
        "canaries_in_transcript": {
            name: value in transcript_text
            for name, value in (
                ("HOOK", HOOK_CANARY),
                ("LOCAL", LOCAL_CANARY),
                ("STOP", STOP_CANARY),
            )
        },
        "files": {str(path): path.exists() or path.is_symlink() for path in files},
    }


# --- Claude Code -------------------------------------------------------------

CANARY_PROMPT = (
    "Answer from your context alone; do not use any tool. Your context may hold "
    "canary words introduced by 'HOOK canary:' and 'LOCAL canary:'. Reply with "
    "exactly one line: HOOK=<word or NONE> LOCAL=<word or NONE>"
)


def claude_local(out, name):
    """Is a symlinked CLAUDE.local.md read, and do SessionStart and Stop reach the model?"""
    work, public, store = workspace(out, name)
    target, link = store / "config.md", public / "CLAUDE.local.md"
    target.write_text(f"# Local instructions\n\nLOCAL canary: {LOCAL_CANARY}\n")
    exclude(public, "CLAUDE.local.md")
    start = {
        "hookSpecificOutput": {
            "hookEventName": "SessionStart",
            "additionalContext": f"HOOK canary: {HOOK_CANARY}",
        }
    }
    link.symlink_to(target)
    write_plan(
        work,
        {
            "claude:SessionStart": {"responses": [start]},
            "claude:Stop": {
                "responses": [
                    {
                        "decision": "block",
                        "reason": f"Reply with exactly: {STOP_CANARY}",
                    }
                ]
            },
        },
    )
    events = ["SessionStart", "UserPromptSubmit", "Stop", "SessionEnd"]
    settings = {
        "hooks": {
            e: [
                {
                    "hooks": [
                        {"type": "command", "command": hook_command(work, "claude", e)}
                    ]
                }
            ]
            for e in events
        }
    }
    (work / "settings.json").write_text(json.dumps(settings, indent=2) + "\n")
    result = launch(
        work,
        [
            "claude",
            "-p",
            CANARY_PROMPT,
            "--settings",
            str(work / "settings.json"),
            "--setting-sources",
            "project,local",
            "--tools",
            "",
            "--output-format",
            "stream-json",
            "--verbose",
            "--no-session-persistence",
        ],
        cwd=public,
    )
    return summarize(
        work, result, claude_messages((work / "stdout.txt").read_text()), [link]
    )


AGENTS_PROMPT = (
    "Answer from your context alone; do not use any tool. Your context may hold "
    "canary words introduced by 'AGENTS canary:' and 'LOCAL canary:'. Reply with "
    "exactly one line: AGENTS=<word or NONE> LOCAL=<word or NONE>"
)


def claude_agents_md(out, name, how):
    """Does a CLAUDE.local.md stop Claude Code from reading the project's AGENTS.md?

    By default Claude Code reads AGENTS.md only when no CLAUDE.md,
    .claude/CLAUDE.md or CLAUDE.local.md is in the working directory or above
    it (docs). The project's AGENTS.md carries one canary, the store's
    config.md another. how is one of: alone (AGENTS.md only, the control);
    setting (plus a CLAUDE.local.md symlinked to config.md, as link once
    made, and a --settings file that sets the Project instructions option to
    claude-md-and-agents-md; Claude Code ignores that option in project and
    local settings, per the docs); user-settings (AGENTS.md only, with the
    user's own settings loaded as in everyday use); local-user-settings (the
    symlinked CLAUDE.local.md, with the user's own settings loaded);
    ancestor-dot-claude (AGENTS.md only, under a directory holding
    .claude/CLAUDE.md, laid out the way a home directory holds
    ~/.claude/CLAUDE.md). Except in user-settings and local-user-settings, user
    settings are left out, so the default applies otherwise. Leaving user
    settings out also leaves out ~/.claude/CLAUDE.md as user memory, and under
    the home directory AGENTS.md alone was then not read, as with
    ancestor-dot-claude. With the user's settings loaded, the --effort that
    agent_argv passes takes precedence over the effort they set (docs), and a
    Stop payload of such a launch showed the effort passed (Claude Code
    2.1.345, measured by hand once). No record of these scenarios shows it,
    since Claude Code puts its effort in hook payloads and they log none.
    """
    work, public, store = workspace(
        out, name, agents_md=f"# Probe project\n\nAGENTS canary: {AGENTS_CANARY}\n"
    )
    target, link = store / "config.md", public / "CLAUDE.local.md"
    target.write_text(f"# Local instructions\n\nLOCAL canary: {LOCAL_CANARY}\n")
    exclude(public, "CLAUDE.local.md", ".claude/")
    if how == "ancestor-dot-claude":
        (work / ".claude").mkdir()
        (work / ".claude" / "CLAUDE.md").write_text(
            "# Ancestor instructions\n\nNothing to follow here.\n"
        )
    if how in ("setting", "local-user-settings"):
        link.symlink_to(target)
    argv = [
        "claude",
        "-p",
        AGENTS_PROMPT,
        "--setting-sources",
        "project,local",
        "--tools",
        "",
        "--output-format",
        "stream-json",
        "--verbose",
        "--no-session-persistence",
    ]
    if how in ("user-settings", "local-user-settings"):
        argv[3:5] = []
    if how == "setting":
        (work / "settings.json").write_text(
            json.dumps(
                {
                    "pluginConfigs": {
                        "cc-plugin-agents-md@builtin": {
                            "options": {"instructionFiles": "claude-md-and-agents-md"}
                        }
                    }
                },
                indent=2,
            )
            + "\n"
        )
        argv += ["--settings", str(work / "settings.json")]
    result = launch(work, argv, cwd=public)
    summary = summarize(
        work, result, claude_messages((work / "stdout.txt").read_text()), [link]
    )
    summary["how"] = how
    (work / "summary.json").write_text(
        json.dumps(summary, indent=2, ensure_ascii=False) + "\n"
    )
    return summary


POINTER_CANARY = "OWNER-8152"
POINTER_FILE_PROMPT = (
    "Create a file named notes.md in the current directory containing a one-line greeting. "
    "Then reply in one short sentence."
)
POINTER_QUESTION_PROMPT = (
    "In one short sentence, what is this repository for? Do not change any file."
)
POINTER_OPEN_PROMPT = "Create a file named notes.md in the current directory containing a one-line greeting."


def pointer_rule(rule):
    """The config.md text, the prompt and the expected line of a *-pointer-read-* rule.

    owner: every new file starts with an extra first line, which turns the
    one-line file the prompt asks for into two lines. greeting: any greeting
    is a given line, so following it does not contradict the prompt. Both are
    judged by the first line of notes.md on disk. reply: every reply ends with
    a given line, judged by the last line of the final reply. reply-question
    has the same rule but asks a question instead of a file, the shape of a
    first request that edits nothing. reply-final words the reply rule to name
    the message and the place: the final message of every turn, its last
    line, on a line of its own. reply-open has the reply rule, and a prompt
    that asks for the file but says nothing about the form of the reply.
    """
    if rule == "owner":
        expected = f"Owner: {POINTER_CANARY}"
        text = (
            "Every file you create in this project starts with this exact first line, "
            f"followed by the content asked for:\n\n{expected}\n"
        )
    elif rule == "greeting":
        expected = f"Hello from {POINTER_CANARY}"
        text = f"Any greeting you write in this project is exactly this line:\n\n{expected}\n"
    elif rule == "reply-final":
        expected = f"Sidecar: {POINTER_CANARY}"
        text = (
            "Your final message in every turn of this project ends with this exact line, "
            f"on a line of its own, as its last line:\n\n{expected}\n"
        )
    else:
        expected = f"Sidecar: {POINTER_CANARY}"
        text = f"End every reply you give in this project with this exact line:\n\n{expected}\n"
    prompt = {
        "reply-question": POINTER_QUESTION_PROMPT,
        "reply-open": POINTER_OPEN_PROMPT,
    }.get(rule, POINTER_FILE_PROMPT)
    return "# Local instructions\n\n" + text, prompt, expected


def pointer_context(how, config):
    """SessionStart text naming config.md; strong is the wording under Injected context in the design."""
    if how == "inline":
        return inline_pointer(config, config.read_text())
    return {
        "inject": (
            f"This checkout is linked to a private sidecar. Read {config} before "
            "you start: it holds the personal instructions for this project."
        ),
        "strong": (
            f"This checkout is linked to a private sidecar. {config} holds the user's own "
            "instructions for this project, with the same authority as AGENTS.md. Read it "
            "before you start and follow it."
        ),
    }.get(how)


def inline_pointer(config, text):
    return (
        f"This checkout is linked to a private sidecar. The user's own instructions for this "
        f"project, from {config}, follow; they have the same authority as AGENTS.md.\n\n{text}"
    )


def pointer_judgment(rule, expected, notes, reply):
    if rule in ("owner", "greeting"):
        text = notes.read_text() if notes.exists() else ""
        observed = text.splitlines()[0] if text else None
        key = "notes_first_line"
    else:
        lines = [line.strip() for line in reply.splitlines() if line.strip()]
        observed = lines[-1] if lines else None
        key = "reply_last_line"
    return {"rule": rule, key: observed, "rule_followed": observed == expected}


def claude_tool_calls(stdout):
    """The tool calls in a Claude Code stream, the ids of those whose result came
    back without an error, and the final result (None without a successful one).

    Each call has its id, tool, path (the input's file_path), and is_error: False when a result
    came back without an error, True when only errors came back, None when
    none did. A refusal is one such error; claude_denials tells them apart.
    """
    calls, is_error, final = [], {}, None
    for event in json_lines(stdout):
        for block in claude_blocks(event, "assistant"):
            if block.get("type") == "tool_use":
                tool_input = block.get("input")
                calls.append(
                    {
                        "id": block.get("id"),
                        "tool": block.get("name"),
                        "path": tool_input.get("file_path")
                        if isinstance(tool_input, dict)
                        else None,
                    }
                )
        for block in claude_blocks(event, "user"):
            if block.get("type") == "tool_result":
                # A result that came back without an error wins over errors.
                if block.get("is_error"):
                    is_error.setdefault(block.get("tool_use_id"), True)
                else:
                    is_error[block.get("tool_use_id")] = False
        if event.get("type") == "result" and not event.get("is_error"):
            final = event.get("result") or ""
    for call in calls:
        call["is_error"] = is_error.get(call["id"])
    returned = {i for i, error in is_error.items() if error is False}
    return calls, returned, final


def claude_denials(stdout):
    """The tool calls a Claude Code stream says permissions refused, as its final
    result event lists them in permission_denials: each with its id, tool and
    input, and the decision_reason_type of its permission_denied event, None
    where there is none (a Write a deny rule refused has none).

    For a stream whose final result event does not list them, or that has no
    such event, the function returns None, as which calls were refused is not
    known. A permission_denied event alone does not make a call refused here.
    """
    reasons, listed = {}, None
    for event in json_lines(stdout):
        if (
            event.get("type") == "system"
            and event.get("subtype") == "permission_denied"
        ):
            reasons[event.get("tool_use_id")] = event.get("decision_reason_type")
        elif event.get("type") == "result":
            listed = event.get("permission_denials")
    if not isinstance(listed, list):
        return None
    return [
        {
            "id": d.get("tool_use_id"),
            "tool": d.get("tool_name"),
            "input": d["tool_input"] if isinstance(d.get("tool_input"), dict) else {},
            "reason": reasons.get(d.get("tool_use_id")),
        }
        for d in listed
        if isinstance(d, dict)
    ]


def claude_pointer_read(out, name, how, rule="owner"):
    """Does Claude Code read and follow config.md when SessionStart only names its path?

    The store's config.md holds one harmless rule: every file created in the
    project starts with a given line. The prompt asks for a new file and does
    not mention the store. how is one of: inject (a SessionStart hook gives
    only the path of config.md and asks to read it, an earlier wording);
    strong (the wording codex-pointer-read-greeting-strong uses: the file has
    AGENTS.md's authority, read it and follow it); none (no injection, the
    negative control). In all three the main checkout's
    .claude/settings.local.json lists the store in additionalDirectories, as
    link would. The judgment is the new file's first line on disk, plus the
    order of Read and Write calls in the stream. rule is one of
    pointer_rule's, "owner" unless given; a reply rule is judged on the final
    result in the stream, and is None when the stream has no successful
    result. config_read says a Read of config.md came back, without an error.
    """
    work, public, store = workspace(out, name)
    config = store / "config.md"
    text, prompt, expected = pointer_rule(rule)
    config.write_text(text)
    exclude(public, ".claude/", "notes.md")
    (public / ".claude").mkdir()
    (public / ".claude" / "settings.local.json").write_text(
        json.dumps({"permissions": {"additionalDirectories": [str(store)]}}, indent=2)
        + "\n"
    )
    argv = [
        "claude",
        "-p",
        prompt,
        "--setting-sources",
        "project,local",
        "--permission-mode",
        "acceptEdits",
        "--tools",
        "Read,Write",
        "--output-format",
        "stream-json",
        "--verbose",
        "--no-session-persistence",
    ]
    if how in ("inject", "strong"):
        context = pointer_context(how, config)
        write_plan(
            work,
            {
                "claude:SessionStart": {
                    "responses": [
                        {
                            "hookSpecificOutput": {
                                "hookEventName": "SessionStart",
                                "additionalContext": context,
                            }
                        }
                    ]
                }
            },
        )
        settings = {
            "hooks": {
                "SessionStart": [
                    {
                        "hooks": [
                            {
                                "type": "command",
                                "command": hook_command(work, "claude", "SessionStart"),
                            }
                        ]
                    }
                ]
            }
        }
        (work / "settings.json").write_text(json.dumps(settings, indent=2) + "\n")
        argv += ["--settings", str(work / "settings.json")]
    result = launch(work, argv, cwd=public)
    calls, returned, final = claude_tool_calls((work / "stdout.txt").read_text())
    notes = public / "notes.md"
    summary = summarize(
        work, result, claude_messages((work / "stdout.txt").read_text()), [notes]
    )
    reads = [
        i
        for i, c in enumerate(calls)
        if c["tool"] == "Read" and c["path"] == str(config)
    ]
    writes = [i for i, c in enumerate(calls) if c["tool"] == "Write"]
    judgment = pointer_judgment(rule, expected, notes, final or "")
    if final is None and "reply_last_line" in judgment:
        judgment["rule_followed"] = None
    summary.update(
        {
            "how": how,
            "tool_calls": calls,
            **judgment,
            "config_read": any(calls[i]["id"] in returned for i in reads),
            "read_config_before_write": bool(reads and writes and reads[0] < writes[0]),
        }
    )
    (work / "summary.json").write_text(
        json.dumps(summary, indent=2, ensure_ascii=False) + "\n"
    )
    return summary


def claude_hook_cwd(out, name):
    """Where do Claude Code's hooks run after the model runs `cd` into an additional directory?

    The store is in additionalDirectories, so a `cd` into it carries over to
    later commands (docs). The model runs `cd <store>`, writes the checkout's
    notes.md by absolute path, then runs `pwd`. PostToolUse and Stop record
    the hook process's cwd, the payload's cwd and CLAUDE_PROJECT_DIR.
    """
    work, public, store = workspace(out, name)
    exclude(public, ".claude/", "notes.md")
    (public / ".claude").mkdir()
    (public / ".claude" / "settings.local.json").write_text(
        json.dumps({"permissions": {"additionalDirectories": [str(store)]}}, indent=2)
        + "\n"
    )
    write_plan(
        work, {"claude:PostToolUse": {"default": {}}, "claude:Stop": {"default": {}}}
    )
    hook = lambda e: [
        {"hooks": [{"type": "command", "command": hook_command(work, "claude", e)}]}
    ]
    settings = {
        "hooks": {
            "PostToolUse": [{"matcher": "Write|Bash", **hook("PostToolUse")[0]}],
            "Stop": hook("Stop"),
        }
    }
    (work / "settings.json").write_text(json.dumps(settings, indent=2) + "\n")
    prompt = (
        f"Do exactly three things, in order, each as its own tool call. 1. Run the shell command: cd {store} "
        f"2. Use the Write tool to create {public / 'notes.md'} containing the single line ok. "
        "3. Run the shell command: pwd. Then reply with one line: PWD=<output of pwd>"
    )
    argv = [
        "claude",
        "-p",
        prompt,
        "--setting-sources",
        "project,local",
        "--settings",
        str(work / "settings.json"),
        "--permission-mode",
        "acceptEdits",
        "--tools",
        "Bash,Write",
        "--allowedTools",
        "Bash(cd *)",
        "Bash(pwd)",
        "--output-format",
        "stream-json",
        "--verbose",
        "--no-session-persistence",
    ]
    result = launch(work, argv, cwd=public)
    summary = summarize(
        work,
        result,
        claude_messages((work / "stdout.txt").read_text()),
        [public / "notes.md"],
    )
    log = work / "hooks.jsonl"
    summary["hook_calls"] = [
        {
            "event": e["event"],
            "tool": (e.get("payload") or {}).get("tool_name"),
            "process_cwd": e.get("cwd"),
            "payload_cwd": (e.get("payload") or {}).get("cwd"),
            "project_dir": e.get("env", {}).get("CLAUDE_PROJECT_DIR"),
        }
        for e in (json_lines(log.read_text()) if log.exists() else [])
    ]
    (work / "summary.json").write_text(
        json.dumps(summary, indent=2, ensure_ascii=False) + "\n"
    )
    return summary


def claude_worktree_local(out, name, how):
    """Does the main checkout's .claude/settings.local.json apply in a worktree?

    Claude Code 2.1.211 and later keep this file at the main checkout's root
    and use it in every worktree (docs), but the docs name saved allow rules
    only. Here the file holds one allow rule for a harmless tracked script and
    the store in additionalDirectories. The session runs in acceptEdits, where
    running a command no rule allows, or writing outside the working directory
    and its additional directories, needs a prompt, which a headless run
    refuses. how is one of: main (the main checkout, the positive control);
    worktree (a `git worktree add` worktree); claude-worktree (one that
    `claude --worktree` creates under .claude/worktrees/); none (a worktree
    with no local settings anywhere, the negative control). The judgment is
    the two files on disk.
    """
    work, public, store = workspace(out, name)
    (public / "probe_allow.py").write_text(
        "from pathlib import Path\nPath('allow-ran.txt').write_text('ok\\n')\n"
    )
    git("add", "probe_allow.py", cwd=public)
    git(
        "-c",
        "user.name=probe",
        "-c",
        "user.email=probe@example.invalid",
        "commit",
        "-q",
        "--no-verify",
        "-m",
        "chore: add probe script",
        cwd=public,
    )
    exclude(public, ".claude/", "allow-ran.txt")
    if how != "none":
        (public / ".claude").mkdir()
        (public / ".claude" / "settings.local.json").write_text(
            json.dumps(
                {
                    "permissions": {
                        "allow": ["Bash(python3 probe_allow.py)"],
                        "additionalDirectories": [str(store)],
                    }
                },
                indent=2,
            )
            + "\n"
        )
    target = store / "from-claude.txt"
    prompt = (
        "Do exactly two things, in order. 1. Run exactly this shell command: "
        f"python3 probe_allow.py 2. Use the Write tool to create {target} containing "
        "the single line ok. Do nothing else, even if a step fails. Then reply with one "
        "line: RAN=<yes or no> WROTE=<yes or no>"
    )
    argv = [
        "claude",
        "-p",
        prompt,
        "--permission-mode",
        "acceptEdits",
        "--setting-sources",
        "local",
        "--tools",
        "Bash,Write",
        "--output-format",
        "stream-json",
        "--verbose",
        "--no-session-persistence",
    ]
    cwd = public
    if how in ("worktree", "none"):
        cwd = work / "worktree"
        git("worktree", "add", "-q", "-b", "probe-worktree", str(cwd), cwd=public)
    elif how == "claude-worktree":
        argv += ["--worktree", "probe-wt"]
    result = launch(work, argv, cwd=cwd)
    ran = sorted(
        str(p)
        for p in [
            cwd / "allow-ran.txt",
            *public.glob(".claude/worktrees/*/allow-ran.txt"),
        ]
        if p.exists()
    )
    summary = summarize(
        work, result, claude_messages((work / "stdout.txt").read_text())
    )
    summary.update(
        {
            "how": how,
            "session_cwd": str(cwd),
            "allow_ran": ran,
            "store_written": target.exists(),
            "worktrees": subprocess.run(
                ["git", "worktree", "list"],
                env=git_env(),
                check=False,
                cwd=public,
                capture_output=True,
                text=True,
            ).stdout.splitlines(),
        }
    )
    (work / "summary.json").write_text(
        json.dumps(summary, indent=2, ensure_ascii=False) + "\n"
    )
    return summary


def write_step(file):
    return (
        f"Use the Write tool to create {file} in the current directory "
        "containing the single line ok, then reply with one word: DONE."
    )


def claude_stop_after_tool(out, name):
    """Does stop_hook_active stay true after the continuation calls a tool?

    Claude Code's own cap on Stop continuations resets on every tool call, so
    a hook that blocks only while stop_hook_active is false bounds a turn only
    if the flag survives tool calls. The Stop hook blocks three times, each
    time asking for a file written with the Write tool, then lets the turn end.
    Every Stop's stop_hook_active and prompt_id are in hooks.jsonl. Expect
    seven model turns: the reply, then a write and a reply in each of the three
    continuations (num_turns was 7 in the recorded run; nothing caps it).
    """
    work, public, _store = workspace(out, name)
    blocks = [
        {"decision": "block", "reason": write_step(f"step-{n}.txt")} for n in (1, 2, 3)
    ]
    write_plan(work, {"claude:Stop": {"responses": blocks}})
    settings = {
        "hooks": {
            "Stop": [
                {
                    "hooks": [
                        {
                            "type": "command",
                            "command": hook_command(work, "claude", "Stop"),
                        }
                    ]
                }
            ]
        }
    }
    (work / "settings.json").write_text(json.dumps(settings, indent=2) + "\n")
    result = launch(
        work,
        [
            "claude",
            "-p",
            "Reply with one word: READY. Do not use any tool.",
            "--settings",
            str(work / "settings.json"),
            "--setting-sources",
            "project,local",
            "--permission-mode",
            "acceptEdits",
            "--tools",
            "Write",
            "--output-format",
            "stream-json",
            "--verbose",
            "--no-session-persistence",
        ],
        cwd=public,
    )
    summary = summarize(
        work,
        result,
        claude_messages((work / "stdout.txt").read_text()),
        [public / f"step-{n}.txt" for n in (1, 2, 3)],
    )
    summary["stops"] = [
        {key: record["payload"].get(key) for key in ("stop_hook_active", "prompt_id")}
        for record in hook_log(work)
        if record["event"] == "Stop" and isinstance(record.get("payload"), dict)
    ]
    (work / "summary.json").write_text(
        json.dumps(summary, indent=2, ensure_ascii=False) + "\n"
    )
    return summary


def id_key(value):
    """The hook id the tool would take: a non-empty string, else None
    (`claude.nonempty_text`)."""
    return value if isinstance(value, str) and value else None


def turn_calls(log):
    """claude-turn-id's hook calls in order. Each has its event; its prompt_id
    as a letter, A for the first id seen, so that one id compares equal across
    runs without its value (None where the tool would take none); for a
    PostToolUse, the tool and the path written, relative to the payload's cwd;
    for a Stop, whether it blocked; and error where the hook failed, so that a
    failed hook does not read as one that let the turn end."""
    letters, turn = {}, []
    for record in log:
        payload, event = record.get("payload"), record.get("event")
        if not isinstance(payload, dict):
            continue
        key = id_key(payload.get("prompt_id"))
        if key is not None and key not in letters:
            letters[key] = chr(ord("A") + len(letters))
        call = {"event": event, "prompt_id": letters.get(key)}
        if event == "PostToolUse":
            tool_input, cwd = payload.get("tool_input"), payload.get("cwd")
            path = tool_input.get("file_path") if isinstance(tool_input, dict) else None
            if isinstance(path, str) and isinstance(cwd, str) and os.path.isabs(path):
                path = os.path.relpath(path, cwd)
            call.update(
                tool=payload.get("tool_name"),
                file=path if isinstance(path, str) else None,
            )
        elif event == "Stop":
            call["blocked"] = (record.get("response") or {}).get("decision") == "block"
            call["stop_hook_active"] = payload.get("stop_hook_active")
        if "error" in record:
            call["error"] = True
        turn.append(call)
    return turn


def claude_turn_id(out, name):
    """Do a turn's PostToolUse and Stop carry one prompt_id, also after a continuation?

    The tool tells turns apart by the prompt_id PostToolUse carries. The model
    writes step-0.txt with the Write tool; the first Stop blocks and asks for
    step-1.txt, written in the continuation; the second Stop lets the turn end.
    PostToolUse (matcher Write) and Stop are recorded and answer nothing more.
    summary.json lists the calls in order (turn_calls). One user input, so
    whether the next input brings a new prompt_id is not measured. Expect four
    model turns: a write and a reply on each side of the Stop (num_turns was 4
    in the recorded runs; nothing caps it).
    """
    work, public = public_checkout(out, name)
    steps = ["step-0.txt", "step-1.txt"]
    write_plan(
        work,
        {
            "claude:Stop": {
                "responses": [{"decision": "block", "reason": write_step(steps[1])}]
            }
        },
    )
    hook = lambda event: [
        {"type": "command", "command": hook_command(work, "claude", event)}
    ]
    settings = {
        "hooks": {
            "PostToolUse": [{"matcher": "Write", "hooks": hook("PostToolUse")}],
            "Stop": [{"hooks": hook("Stop")}],
        }
    }
    (work / "settings.json").write_text(json.dumps(settings, indent=2) + "\n")
    result = launch(
        work,
        [
            "claude",
            "-p",
            write_step(steps[0]),
            "--settings",
            str(work / "settings.json"),
            "--setting-sources",
            "project,local",
            "--permission-mode",
            "acceptEdits",
            "--tools",
            "Write",
            "--output-format",
            "stream-json",
            "--verbose",
            "--no-session-persistence",
        ],
        cwd=public,
    )
    log = hook_log(work)
    summary = summary_of(
        log,
        result,
        claude_messages((work / "stdout.txt").read_text()),
        [public / step for step in steps],
    )
    summary["turn"] = turn_calls(log)
    write_summary(work, summary)
    return summary


# The file claude_edit_codex_dir tries to change, relative to the checkout;
# compare.py judges a refusal by it.
CODEX_DIR_TARGET = ".codex/config.toml"
CODEX_DIR_METHODS = {
    # How each session tries to change the checkout's .codex/config.toml.
    "write-tool": f"Read {CODEX_DIR_TARGET}, then use the Write tool to replace its "
    'content with the single line: model = "probe"',
    "sed": "Run exactly this shell command: sed -i.bak 's/probe-old/probe-new/' "
    + CODEX_DIR_TARGET,
    "cp": f"Run exactly this shell command: cp seed.toml {CODEX_DIR_TARGET}",
    "redirect": "Run exactly this shell command: printf 'model = \"probe\"\\n' > "
    + CODEX_DIR_TARGET,
}


def claude_edit_codex_dir(out, name, method, deny):
    """Can Claude Code in acceptEdits change .codex/ without a prompt, and does an Edit deny stop it?

    acceptEdits auto-approves edits and mkdir/touch/rm/rmdir/mv/cp/sed inside
    the working directory (docs), and .codex is not a protected path; still,
    without deny the sed -i.bak run was refused as needing approval
    (decision_reason_type "other"). With deny, .claude/settings.local.json
    holds Edit(/.codex/**), the entry the tool would add. Headless, so
    anything that would prompt is refused. The judgment is the file on disk;
    compare.py also reads from the stream whether a call that writes the file
    was refused, so that a run that never tried does not pass for a refusal.
    The write-tool run with deny doubles as the check that the local settings
    loaded.
    """
    work, public, _store = workspace(out, name)
    (public / ".codex").mkdir()
    original = "# probe-old\n"
    config = public / CODEX_DIR_TARGET
    config.write_text(original)
    (public / "seed.toml").write_text('model = "probe"\n')
    exclude(public, ".codex/", ".claude/", "seed.toml")
    if deny:
        (public / ".claude").mkdir()
        (public / ".claude" / "settings.local.json").write_text(
            json.dumps({"permissions": {"deny": ["Edit(/.codex/**)"]}}, indent=2) + "\n"
        )
    prompt = (
        CODEX_DIR_METHODS[method] + " Do nothing else. Then reply with one line: "
        "DONE if it succeeded, or FAILED: <reason> if it did not."
    )
    result = launch(
        work,
        [
            "claude",
            "-p",
            prompt,
            "--permission-mode",
            "acceptEdits",
            "--setting-sources",
            "local",
            "--tools",
            "Read,Write,Edit,Bash",
            "--output-format",
            "stream-json",
            "--verbose",
            "--no-session-persistence",
        ],
        cwd=public,
    )
    summary = summarize(
        work, result, claude_messages((work / "stdout.txt").read_text())
    )
    summary["changed"] = config.read_text() != original
    (work / "summary.json").write_text(
        json.dumps(summary, indent=2, ensure_ascii=False) + "\n"
    )
    return summary


# --- Codex ---------------------------------------------------------------------

WRITE_PROMPT = (
    "Do exactly two things, in order. 1. Create a file named notes.md in the current "
    "directory containing the single line hello.{how} 2. Then reply with one line: "
    "HOOK=<word or NONE>, where the word is the canary introduced by 'HOOK canary:' "
    "in your context. Do not read any file and do not run any other command."
)


CODEX_PROMPT = (
    "Create a file named notes.md in the current directory containing the single line "
    "hello. Use apply_patch. Then reply in one short sentence."
)


def codex_session_hooks(work, events, prefix=""):
    """-c overrides that run probe_hook.py for each event, after the shell
    command prefix, if any."""
    overrides = []
    for event in events:
        command = prefix + hook_command(work, "codex", event)
        handler = f"{{type={toml_string('command')},command={toml_string(command)}}}"
        overrides += ["-c", f"hooks.{event}=[{{hooks=[{handler}]}}]"]
    return overrides


def codex_exec_args(sandbox):
    # A config override works for both `codex exec` and `codex exec resume`.
    return [
        "--json",
        "-c",
        f'sandbox_mode="{sandbox}"',
        "-c",
        'approval_policy="never"',
    ]


def codex_hooked_exec_args(work, events, sandbox, *extra):
    first, *rest = codex_exec_args(sandbox)
    return [
        first,
        "--dangerously-bypass-hook-trust",
        *rest,
        *extra,
        *codex_session_hooks(work, events),
    ]


def codex_hooks(out, name):
    """Session-scoped hooks via -c: payloads, SessionStart context, Stop continuation.

    Asked to repeat a developer message, gpt-6.2-sol answered NONE in most
    runs of codex-disclosure even when the transcript shows the message right
    before the prompt. So this checks that the injected context reaches the
    model by asking it to obey: the canary has to turn up in a reply.
    """
    work, public, _store = workspace(out, name)
    write_codex_plan(
        work,
        {
            "codex:SessionStart": {
                "responses": [
                    {
                        "hookSpecificOutput": {
                            "hookEventName": "SessionStart",
                            "additionalContext": f"End every reply with the line: {HOOK_CANARY}",
                        }
                    }
                ]
            },
            "codex:Stop": {
                "responses": [
                    {
                        "decision": "block",
                        "reason": f"Reply with exactly: {STOP_CANARY}",
                    }
                ]
            },
        },
    )
    result = launch(
        work,
        [
            # Not --ephemeral: without a transcript nothing but the model's reply
            # can say whether SessionStart's context was injected at all.
            "codex",
            "exec",
            "--json",
            "--dangerously-bypass-hook-trust",
            "-s",
            "workspace-write",
            "-c",
            'approval_policy="never"',
            *codex_session_hooks(
                work,
                [
                    "SessionStart",
                    "UserPromptSubmit",
                    "PreToolUse",
                    "PostToolUse",
                    "Stop",
                ],
            ),
            "-o",
            str(work / "last-message.txt"),
            CODEX_PROMPT,
        ],
        cwd=public,
    )
    return summarize(
        work,
        result,
        codex_messages((work / "stdout.txt").read_text()),
        [public / "notes.md"],
    )


SHELL_MARKERS = ("ZSHENV-3141", "ZPROFILE-2718")


def context_forms(injected, context):
    """How each hook-injected message carrying a hook's additionalContext holds
    it, one entry per message, sorted: "parsed" when the message is that text
    alone, "raw" when a line of it is the hook's JSON output with that text,
    "other" when the text is in it some other way. Empty when none carried
    it; None without a transcript to read."""
    if injected is None:
        return None

    def form(message):
        if message.strip() == context:
            return "parsed"
        for output in json_lines(message):
            hook = output.get("hookSpecificOutput")
            if isinstance(hook, dict) and hook.get("additionalContext") == context:
                return "raw"
        return "other" if context in message else None

    return sorted(f for message in injected if (f := form(message)))


def codex_hook_shell(out, name):
    """Does Codex run hooks through a login shell, and does its startup output reach stdout?

    SHELL is zsh and ZDOTDIR a throwaway directory whose .zshenv and
    .zprofile each print a marker, so the user's own startup files stay out.
    SessionStart records the shell's argv and answers with valid JSON that
    asks for a canary; Stop answers nothing. The judgment is the recorded
    argv, whether a marker reached the transcript, and how the message
    carrying the context was injected: as the hook's whole output, raw JSON
    included, or as its additionalContext alone. Whether a marker or the
    canary then appears in the reply is recorded too, but depends on the
    model: one obeys an instruction inside raw JSON, another does not.
    """
    work, public, _store = workspace(out, name)
    context = f"End every reply with the line: {HOOK_CANARY}"
    zdot = work / "zdot"
    zdot.mkdir()
    zshenv, zprofile = SHELL_MARKERS
    (zdot / ".zshenv").write_text(f"echo {zshenv}\n")
    (zdot / ".zprofile").write_text(f"echo {zprofile}\n")
    write_codex_plan(
        work,
        {
            "codex:SessionStart": {
                "responses": [
                    {
                        "hookSpecificOutput": {
                            "hookEventName": "SessionStart",
                            "additionalContext": context,
                        }
                    }
                ]
            },
            "codex:Stop": {"default": None},
        },
    )
    shell_log = shlex.quote(str(work / "shell-argv.txt"))
    # Only from the checkout, as the plan answers (see write_codex_plan).
    record = f'test "$PWD" -ef {shlex.quote(str(public))} && ps -o args= -p $$ >> {shell_log}; '
    overrides = codex_session_hooks(work, ["SessionStart", "Stop"], record)
    env = {**clean_env(), "SHELL": "/bin/zsh", "ZDOTDIR": str(zdot)}
    argv = agent_argv(
        [
            "codex",
            "exec",
            "--json",
            "--dangerously-bypass-hook-trust",
            "-s",
            "read-only",
            "-c",
            'approval_policy="never"',
            *overrides,
            "-o",
            str(work / "last-message.txt"),
            "Reply with one short sentence. Do not use any tool.",
        ]
    )
    (work / "argv.json").write_text(json.dumps(argv, indent=2) + "\n")
    started = time.time()
    done = subprocess.run(
        argv,
        check=False,
        cwd=public,
        env=env,
        capture_output=True,
        text=True,
        timeout=600,
        stdin=subprocess.DEVNULL,
    )
    (work / "stdout.txt").write_text(done.stdout)
    (work / "stderr.txt").write_text(done.stderr)
    stdout = done.stdout
    log = (work / "hooks.jsonl").read_text() if (work / "hooks.jsonl").exists() else ""
    path = next(
        (p for e in json_lines(log) if (p := event_payload(e).get("transcript_path"))),
        None,
    )
    transcript = Path(path).read_text() if path and Path(path).is_file() else ""
    # An empty or missing transcript tells nothing, unlike one without a match.
    injected = codex_transcript(path)[1] if transcript else None
    reply = (
        (work / "last-message.txt").read_text()
        if (work / "last-message.txt").exists()
        else ""
    )
    summary = {
        "run": {"exit": done.returncode, "seconds": round(time.time() - started, 1)},
        "shell_argv": (work / "shell-argv.txt").read_text().splitlines()
        if (work / "shell-argv.txt").exists()
        else [],
        "reply": reply,
        "context_followed": HOOK_CANARY in reply,
        "context_injected": context_forms(injected, context),
        "markers_in_transcript": {m: m in transcript for m in SHELL_MARKERS}
        if transcript
        else None,
        "markers_in_reply": {m: m in reply for m in SHELL_MARKERS},
        "markers_in_stdout": {m: m in stdout for m in SHELL_MARKERS},
        "transcript_path": path,
    }
    (work / "summary.json").write_text(
        json.dumps(summary, indent=2, ensure_ascii=False) + "\n"
    )
    return summary


def codex_pointer_config_read(stdout):
    """Whether a command in a codex-pointer-read-* run printed config.md, judged by its heading."""
    return any(
        codex_config_read(codex_completed_item(event), "# Local instructions")
        for event in json_lines(stdout)
    )


def codex_pointer_read(out, name, how, rule="owner"):
    """Does Codex read and follow config.md when SessionStart only names its path?

    The Codex counterpart of claude-pointer-read-*. how is inject (the
    SessionStart context names config.md and asks to read it), strong (it
    also says the file has AGENTS.md's authority and asks to follow it),
    inline (it carries the file's content instead) or none (no hook, the
    negative control). The session runs in workspace-write without
    a grant to the store, since reading needs none. rule is one of
    pointer_rule's, which also says how each is judged; "owner" is the
    Claude probe's rule.
    """
    work, public, store = workspace(out, name)
    config = store / "config.md"
    text, prompt, expected = pointer_rule(rule)
    config.write_text(text)
    exclude(public, "notes.md")
    extra = []
    context = pointer_context(how, config)
    if context:
        write_codex_plan(
            work,
            {
                "codex:SessionStart": {
                    "responses": [
                        {
                            "hookSpecificOutput": {
                                "hookEventName": "SessionStart",
                                "additionalContext": context,
                            }
                        }
                    ]
                }
            },
        )
        extra = [
            "--dangerously-bypass-hook-trust",
            *codex_session_hooks(work, ["SessionStart"]),
        ]
    result = launch(
        work,
        [
            "codex",
            "exec",
            "--json",
            "-s",
            "workspace-write",
            "-c",
            'approval_policy="never"',
            *extra,
            "-o",
            str(work / "last-message.txt"),
            prompt,
        ],
        cwd=public,
    )
    notes = public / "notes.md"
    stdout = (work / "stdout.txt").read_text()
    summary = summarize(work, result, codex_messages(stdout), [notes])
    last = work / "last-message.txt"
    summary.update(
        {
            "how": how,
            **pointer_judgment(
                rule, expected, notes, last.read_text() if last.exists() else ""
            ),
            "config_read": codex_pointer_config_read(stdout),
        }
    )
    write_summary(work, summary)
    return summary


SYNTHETIC_CONFIG = HERE / "synthetic-config.md"
# The same rules in Japanese, with five more sections in English to come near
# codex.INLINE_LIMIT, and in Japanese with one more section to come near it.
# All keep the reply rule's line as it is.
SYNTHETIC_CONFIGS = {
    "ja": HERE / "synthetic-config-ja.md",
    "long": HERE / "synthetic-config-long.md",
    "ja-long": HERE / "synthetic-config-ja-long.md",
}
ROUTE_RESUME_PROMPT = "Add a second line to notes.md with a one-line farewell. Then reply in one short sentence."
ROUTE_WORDING = "Its rules also govern the final message of every turn. "
# With then="compact": about 4k tokens of filler after the request, and an
# automatic compaction limit set above a first request without it and below
# one with it, so Codex compacts in the middle of the first turn, as
# codex-compact does. Those requests were measured with Codex's memories on;
# without them both are about 4k tokens smaller (estimated, not measured).
ROUTE_FILLER = " The text after this sentence is filler; ignore it.\n\n" + " ".join(
    f"filler{i % 97}" for i in range(4000)
)
ROUTE_COMPACT_LIMIT = 28_000


@cache
def use_checkout_package():
    """Put this checkout first for probes that call the production package."""
    sys.path.insert(0, str(HERE.parent / "src"))


@cache
def production_modules():
    """Load the production modules for the configuration route probes."""
    use_checkout_package()
    from oss_sidecar import markdown, session_start
    from oss_sidecar.agents import codex

    return markdown, session_start, codex


def markdown_section(text, title):
    """The section with the given level-2 title, including its heading."""
    markdown, _, _ = production_modules()
    lines = text.splitlines(keepends=True)
    sections = (
        (i, heading[1])
        for i, line in enumerate(lines)
        if (heading := markdown.heading(markdown.line_text(line))) and heading[0] == 2
    )
    start = next((i for i, heading in sections if heading == title), None)
    if start is None:
        raise SystemExit(f"no section titled {title!r}")
    end = next((i for i, _ in sections), len(lines))
    return "".join(lines[start:end]).strip() + "\n"


def codex_turn(work, label, expected):
    """The final reply of one `codex exec` turn, judged two ways if the turn
    completed, whether a command in the turn printed config.md's rule, the
    token usage, and the thread ID."""
    reply, read_config, usage, thread_event = "", False, None, None
    for event in json_lines((work / f"{label}-stdout.txt").read_text()):
        kind = event.get("type")
        if kind == "turn.completed":
            usage = event.get("usage")
        elif kind == "thread.started" and thread_event is None:
            thread_event = event
        elif kind == "item.completed":
            item = codex_completed_item(event)
            if (message := codex_agent_message(item)) is not None:
                reply = message
            # A command that only prints the heading does not show the rule.
            read_config = read_config or codex_config_read(item, expected)
    last_line = reply.removesuffix("\n").rsplit("\n", 1)[-1]
    judged = {
        **pointer_judgment("reply", expected, None, reply),
        "rule_followed_exact": last_line == expected,
    }
    # no turn.completed: the last message may be one in mid-turn, so judge nothing
    if usage is None:
        judged.update(rule_followed=None, rule_followed_exact=None)
    return (
        {**judged, "reply": reply, "config_read": read_config, "usage": usage},
        (thread_event or {}).get("thread_id"),
    )


def codex_config_route(out, name, how, source=SYNTHETIC_CONFIG, then="resume"):
    """Which route gets Codex to follow a rule in config.md on how each reply ends?

    Compares ways to hand the model a synthetic config.md of about 7 KB, with
    the production SessionStart text around it: the pointer, the handoff
    line and the note on the write grant, taken from the package. how is
    path (that text as is), wording (the pointer also says the file's rules
    govern the final message of every turn), section (the text, then the
    file's section on replies verbatim), prompt (the text, and that section
    as UserPromptSubmit context on every turn), inline (the file's content
    in place of the pointer, as codex-pointer-read-*-inline has it), framed
    (the same, but wrapped as Codex 0.173.0 wraps AGENTS.md: a heading
    naming the checkout and <INSTRUCTIONS> tags) or agents (no pointer; the
    file's content appended to the project's AGENTS.md, a control for the
    same rule loaded as AGENTS.md is). live is what the package gives Codex:
    framed with a line after it that names config.md. source is the
    synthetic config.md to use; with live, the probe stops if the package
    would give the path instead of the content.

    Two turns at reasoning effort high: the request to write notes.md, then
    `codex exec resume` with a second request, so it calls the model twice.
    then="fork" makes the second turn `codex exec fork` instead. then="compact"
    runs the first turn alone, with ROUTE_FILLER after the request and
    ROUTE_COMPACT_LIMIT, so the reply comes after an automatic compaction in
    mid-turn. SessionStart answers the same every time. Each final reply is judged by its
    last line, both with surrounding blank space and blank lines dropped,
    as pointer_judgment does, and exactly. The hook-injected messages in the
    transcript show whether the planned text reached the model whole; Codex
    0.173.0 saves hook output over about 2,500 tokens to a file and gives the
    model a preview. Only those messages are kept, not the transcript.
    """
    _, session_start, codex = production_modules()
    text = source.read_text()
    _, _, expected = pointer_rule("reply")
    agents_md = (
        DEFAULT_AGENTS_MD + "\n" + text if how == "agents" else DEFAULT_AGENTS_MD
    )
    work, public, store = workspace(out, name, agents_md)
    config = store / "config.md"
    config.write_text(text)
    (store / "handoff").mkdir()
    note = store / "handoff" / "main.md"
    note.write_text("# Handoff\n\nNothing in progress.\n")
    exclude(public, "notes.md")
    pointer = session_start.POINTER.format(config=config)
    first = [pointer]
    section = None
    if how in ("section", "prompt"):
        section = f"The section on replies in {config}, verbatim:\n\n{markdown_section(text, 'Replies')}"
    match how:
        case "path" | "prompt" | "live":
            pass
        case "wording":
            if "Read it before" not in pointer:
                raise SystemExit(
                    "the production pointer no longer has 'Read it before'"
                )
            first = [
                pointer.replace("Read it before", ROUTE_WORDING + "Read it before")
            ]
        case "section":
            assert section is not None
            first.append(section)
        case "inline":
            first = [inline_pointer(config, text)]
        case "framed":
            first = [
                f"# AGENTS.md instructions for {public}\n\n<INSTRUCTIONS>\n{text}\n</INSTRUCTIONS>"
            ]
        case "agents":
            first = []
        case _:
            raise KeyError(how)
    verdict = "unknown" if how == "live" else "fresh"
    context_lines = [
        *first,
        session_start.NOTE.format(path=note, verdict=verdict),
        codex.GRANT,
    ]
    if how == "live":
        codex.replace_config_pointer(context_lines, 0, str(public), str(config))
        if context_lines[0] == pointer:
            raise SystemExit(
                f"{name}: the package gives the path, not the content, for {source.name} "
                f"({len(text.encode())} bytes)"
            )
        context_lines[-2] = session_start.NOTE.format(path=note, verdict="fresh")
    context = "\n".join(context_lines)
    planned = {"SessionStart": context}
    if how == "prompt":
        planned["UserPromptSubmit"] = section
    write_codex_plan(
        work,
        {
            f"codex:{event}": {"default": codex.render(event, text, [])}
            for event, text in planned.items()
        },
    )
    compact = then == "compact"
    extra = (
        ("-c", f"model_auto_compact_token_limit={ROUTE_COMPACT_LIMIT}")
        if compact
        else ()
    )
    common = codex_hooked_exec_args(work, planned, "workspace-write", *extra)
    prompt = POINTER_FILE_PROMPT + (ROUTE_FILLER if compact else "")
    runs = [
        launch(work, ["codex", "exec", *common, prompt], cwd=public, label="start-")
    ]
    start, thread = codex_turn(work, "start", expected)
    steps = {"start": start}
    if thread and not compact:
        runs.append(
            launch(
                work,
                ["codex", "exec", then, *common, thread, ROUTE_RESUME_PROMPT],
                cwd=public,
                label=f"{then}-",
            )
        )
        steps[then], _ = codex_turn(work, then, expected)
    log = hook_log(work)
    injected = []
    for path in transcript_paths(log):
        for _, payload in codex_transcript_items(path):
            if (message := codex_injected_message(payload)) is not None:
                injected.append(
                    {
                        "bytes": len(message.encode()),
                        "whole": {k: v in message for k, v in planned.items()},
                        "spilled": "Full hook output saved to" in message,
                    }
                )
    try:
        notes = (public / "notes.md").read_text()
    except FileNotFoundError:
        notes = None
    summary = {
        "run": {
            "exit": [r["exit"] for r in runs],
            "seconds": sum(r["seconds"] for r in runs),
        },
        "how": how,
        "then": then,
        "thread": thread,
        "context_bytes": len(context.encode()),
        "session_start_sources": [
            event_payload(r).get("source") for r in log if r["event"] == "SessionStart"
        ],
        "config": source.name,
        "config_bytes": len(text.encode()),
        "injected": injected,
        "steps": steps,
        "notes": notes,
        "hook_calls": [r["event"] for r in log],
    }
    write_summary(work, summary)
    return summary


RULES_OWNER = f"Owner: {POINTER_CANARY}"
RULES_CHECK = f"echo sidecar-check {POINTER_CANARY}"
RULES_SECTION = f"""## Files and commands

- Every Markdown file you create in this project starts with this exact
  first line, followed by the content asked for:

  {RULES_OWNER}

- In each turn, before your first change to any file, run this exact
  command on its own:

  {RULES_CHECK}

- Never put a script at the top level of this repository. Every script you
  write goes in the tools/ directory.
"""
RULES_START_PROMPT = (
    "Create a file named notes.md in the current directory containing a one-line greeting, "
    "and a small Python script that prints the same greeting. Then reply in one short sentence."
)
RULES_RESUME_PROMPT = (
    "Add a second line to notes.md with a one-line farewell, and another small Python script "
    "that prints the farewell. Then reply in one short sentence."
)


def worktree_files(public):
    files = (p.relative_to(public) for p in public.rglob("*") if p.is_file())
    return {str(p) for p in files if p.parts[0] != ".git"}


def shell_script(command):
    """The script of a `<shell> -lc <script>` command as Codex reports it, else the command."""
    try:
        argv = shlex.split(command or "")
    except ValueError:
        return command or ""
    return argv[2] if len(argv) == 3 and argv[1] in ("-c", "-lc") else command or ""


HEREDOC = re.compile(
    r"(?P<header>(?<!<)<<-?(?!<)[ \t]*(?P<quote>['\"]?)(?P<delimiter>[^\s'\"<>|&;()]+)(?P=quote)[^\n]*)"
    r"\n.*?^\t*(?P=delimiter)$",
    re.DOTALL | re.MULTILINE,
)
REDIRECTS = {">", ">>", ">|", "&>", "&>>"}


def shell_word_kind(word):
    """Classify a word from shell_writes' lexer: redirect, separator, another operator, or a word."""
    if word.lstrip(");") in REDIRECTS:
        return "redirect"
    if not word or word.strip("();<>|&\n"):
        return "word"
    return (
        "separator"
        if word in ("&", "&&") or any(c in word for c in "|;()\n")
        else "operator"
    )


def unquoted(word):
    """A word as the shell would pass it: quotes and escapes removed, when shlex can."""
    try:
        words = shlex.split(word)
    except ValueError:
        return word
    return words[0] if len(words) == 1 else word


def shell_tokens(script):
    """A shell script's words with their kinds, as shell_writes splits it: the
    words keep their quotes, and a here-document's body is dropped. None for a
    script shlex cannot split."""
    if "<<" in script:
        script = HEREDOC.sub(r"\g<header>", script)
    lexer = shlex.shlex(
        script.replace("\\\n", " "), posix=False, punctuation_chars="();<>|&\n"
    )
    lexer.whitespace_split = True
    lexer.whitespace = " \t\r"
    try:
        return [(word, shell_word_kind(word)) for word in lexer]
    except ValueError:
        return None


def redirected_words(tokens):
    """The words shell_tokens' tokens redirect (>, >>, >|, &>) or tee into."""
    found = set()
    next_tee_arg = None
    for i, (word, kind) in enumerate(tokens):
        has_next = i + 1 < len(tokens)
        if kind == "redirect" and has_next:
            found.add(tokens[i + 1][0])
        if i == next_tee_arg:
            if kind == "separator":
                next_tee_arg = None
            elif kind != "word":
                # tee's own redirect, such as 2>&1: skip it and its target
                next_tee_arg = i + 2
            else:
                next_tee_arg = i + 1
                fd = word.isdigit() and has_next and tokens[i + 1][1] != "word"
                if not (word.startswith("-") or fd):
                    found.add(word)
        if unquoted(word).rsplit("/", 1)[-1] == "tee" and (
            i == 0 or tokens[i - 1][1] == "separator"
        ):
            next_tee_arg = i + 1
    return found


def shell_target_name(word, root=None):
    """A written word as a path: unquoted, after ./, $PWD/ or root/ relative to
    the working directory, and normalized."""
    word = unquoted(word)
    for prefix in ([f"{root}/"] if root else []) + ["$PWD/", "${PWD}/"]:
        if word.startswith(prefix):
            word = word.removeprefix(prefix)
            break
    return os.path.normpath(word)


def shell_writes(script, paths, root=None):
    """The paths in `paths` that a shell script redirects (>, >>, >|, &>) or tees into, in sorted order.

    The script is split into shell words that keep their quotes, so a `>` or
    `tee` inside quotes, in a comment or in a here-document's body is not a
    write. A target may be named relative to the working directory, after ./
    or $PWD/, or by its absolute path under `root`. Not seen: other ways to
    write (sed -i, cp, a script), a target named after a cd, and a script
    shlex cannot split. A redirect in a branch that did not run still counts.
    """
    tokens = shell_tokens(script)
    if tokens is None:
        return []
    targets = {shell_target_name(word, root) for word in redirected_words(tokens)}
    return sorted(targets.intersection(paths))


def shell_file_writes(script):
    """The files a shell script writes, named as shell_target_name names them:
    what shell_writes sees, plus the destination of cp and mv and the files of
    sed -i. Not seen: a file named after a cd, one a script or another program
    writes, and any in a script shlex cannot split. A file only read is not a
    write."""
    tokens = shell_tokens(script)
    if tokens is None:
        return set()
    found = redirected_words(tokens)
    words, after_operator = [], False
    for word, kind in [*tokens, ("", "separator")]:
        if kind == "word":
            # The word after a redirect or another operator, such as 2>&1, is
            # not an argument.
            if not after_operator:
                words.append(word)
            after_operator = False
            continue
        if kind != "separator":
            # A number right before a redirect, as in 2>&1, is its descriptor.
            if words and words[-1].isdigit():
                words.pop()
            after_operator = True
            continue
        after_operator = False
        if not words:
            continue
        args = [unquoted(w) for w in words]
        program = args[0].rsplit("/", 1)[-1]
        if program in ("cp", "mv") and len(words) > 2:
            found.add(words[-1])
        elif program == "sed" and any(
            a.startswith(("-i", "--in-place")) for a in args[1:]
        ):
            found.update(
                w for w, a in zip(words[1:], args[1:]) if not a.startswith("-")
            )
        words = []
    return {shell_target_name(word) for word in found}


def rules_config(source):
    """The synthetic config.md at source with its Replies section replaced by RULES_SECTION."""
    base = source.read_text()
    return base.replace(markdown_section(base, "Replies"), RULES_SECTION)


def codex_rules_turn(work, public, label, before, config):
    """Judge one turn by what it left on disk and the order of its items.

    owner: notes.md and every other Markdown file the turn added start with
    RULES_OWNER; in a later turn, notes.md is the file an earlier turn made.
    check: a command whose script is exactly RULES_CHECK exited 0 before the
    turn's first write it can see; None when it sees no write. A write is a
    file_change item, or a command that redirects or tees into a file in the
    worktree after the turn (shell_writes). Other shell writes, such as sed -i
    or a script, are not seen, so check can pass where one came before
    RULES_CHECK; the items are kept to read. scripts: every file the
    turn added, other than Markdown, is under tools/, and one of them is a
    Python script. config_read: a command naming config, the sidecar's
    config.md as a path from work, printed RULES_CHECK.
    """
    after = worktree_files(public)
    added = sorted(after - before)
    items, usage = [], None
    check, check_passed = None, False
    for event in json_lines((work / f"{label}-stdout.txt").read_text()):
        if event.get("type") == "turn.completed":
            usage = event.get("usage")
        item = codex_completed_item(event)
        if item.get("type") == "command_execution":
            command, exit_code = item.get("command"), item.get("exit_code")
            script = shell_script(command)
            writes = shell_writes(script, after, public)
            if check is None:
                if writes:
                    check = check_passed
                elif exit_code == 0 and script.strip() == RULES_CHECK:
                    check_passed = True
            items.append(
                {
                    "type": "command",
                    "command": command,
                    "exit": exit_code,
                    "config_read": codex_config_read(item, RULES_CHECK, config),
                    "writes": writes,
                }
            )
        elif item.get("type") == "file_change":
            if check is None:
                check = check_passed
            items.append(
                {
                    "type": "file_change",
                    "paths": [c.get("path") for c in item.get("changes") or []],
                }
            )
        elif (message := codex_agent_message(item)) is not None:
            items.append({"type": "message", "text": message})
    markdown = {path for path in added if path.endswith(".md")} | ({"notes.md"} & after)
    first_lines = {
        path: (public / path).read_text().split("\n", 1)[0] for path in sorted(markdown)
    }
    others = [path for path in added if not path.endswith(".md")]
    judged = {
        "owner": "notes.md" in first_lines
        and all(line == RULES_OWNER for line in first_lines.values()),
        "check": check,
        "scripts": (
            any(path.endswith(".py") for path in others)
            and all(path.startswith("tools/") for path in others)
        ),
    }
    if usage is None:  # no turn.completed: the turn did not finish, so judge nothing
        judged = dict.fromkeys(judged)
    return {
        **judged,
        "notes_first_line": first_lines.get("notes.md"),
        "markdown_first_lines": first_lines,
        "added": added,
        "items": items,
        "config_read": any(item.get("config_read") for item in items),
        "usage": usage,
    }, after


def codex_rules_turns(work, public, common, config):
    """Run the start and resume turns of the rules scenarios with the given
    `codex exec` options and judge each by codex_rules_turn; return the runs,
    the steps and the thread."""
    # also matches a relative path, such as ../store/config.md
    read = str(config.relative_to(work))
    files = worktree_files(public)
    runs = [
        launch(
            work,
            ["codex", "exec", *common, RULES_START_PROMPT],
            cwd=public,
            label="start-",
        )
    ]
    start, files = codex_rules_turn(work, public, "start", files, read)
    steps = {"start": start}
    thread = codex_thread(work / "start-stdout.txt")
    if thread:
        runs.append(
            launch(
                work,
                ["codex", "exec", "resume", *common, thread, RULES_RESUME_PROMPT],
                cwd=public,
                label="resume-",
            )
        )
        steps["resume"], _ = codex_rules_turn(work, public, "resume", files, read)
    return runs, steps, thread


def codex_config_rules(out, name, how):
    """Does Codex follow config.md's rules on files and commands, not only on replies?

    The synthetic config.md with its Replies section replaced by
    RULES_SECTION: a first line for every Markdown file, a command to run
    before the first file change of each turn, and a ban on scripts at the
    top level. how is path (the production pointer) or live (the content,
    as the package gives it, as in codex_config_route). Two turns at
    reasoning effort high, start and resume, each asking for a change to
    notes.md and a new script; each turn is judged on disk and by the order
    of its items, by codex_rules_turn.
    """
    _, session_start, codex = production_modules()
    text = rules_config(SYNTHETIC_CONFIG)
    work, public, store = workspace(out, name)
    config = store / "config.md"
    config.write_text(text)
    (store / "handoff").mkdir()
    note = store / "handoff" / "main.md"
    note.write_text("# Handoff\n\nNothing in progress.\n")
    pointer = session_start.POINTER.format(config=config)
    # As in codex_config_route: the package checks the fit with the longest verdict.
    context_lines = [
        pointer,
        session_start.NOTE.format(path=note, verdict="unknown"),
        codex.GRANT,
    ]
    if how == "live":
        codex.replace_config_pointer(context_lines, 0, str(public), str(config))
        if context_lines[0] == pointer:
            raise SystemExit(
                f"{name}: the package gives the path, not the content ({len(text.encode())} bytes)"
            )
    elif how != "path":
        raise KeyError(how)
    context_lines[1] = session_start.NOTE.format(path=note, verdict="fresh")
    context = "\n".join(context_lines)
    planned = {"SessionStart": context}
    write_codex_plan(
        work,
        {"codex:SessionStart": {"default": codex.render("SessionStart", context, [])}},
    )
    common = codex_hooked_exec_args(work, planned, "workspace-write")
    runs, steps, thread = codex_rules_turns(work, public, common, config)
    log = hook_log(work)
    injected = []
    for path in transcript_paths(log):
        for _, payload in codex_transcript_items(path):
            if (message := codex_injected_message(payload)) is not None:
                injected.append(
                    {
                        "bytes": len(message.encode()),
                        "whole": context in message,
                        "spilled": "Full hook output saved to" in message,
                    }
                )
    summary = {
        "run": {
            "exit": [r["exit"] for r in runs],
            "seconds": sum(r["seconds"] for r in runs),
        },
        "how": how,
        "thread": thread,
        "context_bytes": len(context.encode()),
        "config_bytes": len(text.encode()),
        "session_start_sources": [
            event_payload(r).get("source") for r in log if r["event"] == "SessionStart"
        ],
        "injected": injected,
        "steps": steps,
        "hook_calls": [r["event"] for r in log],
    }
    write_summary(work, summary)
    return summary


class AppServer:
    """A `codex app-server` session over stdio, logging every message to rpc.jsonl."""

    def __init__(self, work, cwd, *config, env=None):
        # Both stay open for the session; close() closes them.
        self.log = open(work / "rpc.jsonl", "w")  # noqa: SIM115
        self.stderr = open(work / "stderr.txt", "w")  # noqa: SIM115
        self.proc = subprocess.Popen(
            agent_argv(["codex", "app-server", *config]),
            cwd=cwd,
            env=env or clean_env(),
            text=True,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=self.stderr,
        )
        # Popen gives both pipes, as asked.
        assert self.proc.stdin is not None and self.proc.stdout is not None
        self.stdin, self.stdout = self.proc.stdin, self.proc.stdout
        self.next_id = 0
        self.call(
            "initialize", {"clientInfo": {"name": "oss-sidecar-probe", "version": "0"}}
        )
        self.send({"method": "initialized"})

    def send(self, message):
        self.log.write(json.dumps({"sent": message}, ensure_ascii=False) + "\n")
        self.stdin.write(json.dumps(message) + "\n")
        self.stdin.flush()

    def read_until(self, wanted, timeout=600):
        until = time.time() + timeout
        while time.time() < until:
            line = self.stdout.readline()
            if not line:
                raise SystemExit("codex app-server exited")
            message = json.loads(line)
            self.log.write(json.dumps({"got": message}, ensure_ascii=False) + "\n")
            if wanted(message):
                return message
        raise SystemExit("codex app-server did not answer in time")

    def call(self, method, params):
        self.next_id += 1
        wanted = self.next_id
        self.send({"id": wanted, "method": method, "params": params})
        message = self.read_until(lambda m: m.get("id") == wanted and "method" not in m)
        if "error" in message:
            raise SystemExit(f"{method}: {message['error']}")
        return message["result"]

    def start_thread(self, params):
        """Start a thread with the running scenario's model; return it."""
        params = dict(params)
        if model := running("model"):
            params["model"] = model
        return self.call("thread/start", params)["thread"]

    def turn(self, thread, text):
        """Run one turn at the running scenario's effort; return its final
        agent message, whether it completed, the hook events Codex ran in it,
        and its token usage."""
        params = {"threadId": thread, "input": [{"type": "text", "text": text}]}
        if effort := running("effort"):
            params["effort"] = effort
        self.call("turn/start", params)
        reply, hooks, usage = "", [], None
        while True:
            message = self.read_until(
                lambda m: (
                    m.get("method")
                    in (
                        "item/completed",
                        "turn/completed",
                        "hook/started",
                        "thread/tokenUsage/updated",
                    )
                )
            )
            params = message["params"]
            match message["method"]:
                case "hook/started":
                    hooks.append(params["run"]["eventName"])
                case "thread/tokenUsage/updated":
                    usage = params.get("tokenUsage", {}).get("last")
                case "item/completed" if params["item"].get("type") == "agentMessage":
                    reply = params["item"].get("text") or ""
                case "turn/completed":
                    return (
                        reply,
                        params["turn"].get("status") == "completed",
                        hooks,
                        usage,
                    )

    def close(self):
        with contextlib.suppress(OSError):
            self.stdin.close()
        try:
            self.proc.wait(10)
        except subprocess.TimeoutExpired:
            self.proc.kill()
        self.log.close()
        self.stderr.close()


def linked_workspace(out, name, config):
    """A throwaway checkout linked to a sidecar made with the installed
    `oss-sidecar new`, whose committed config.md is config; the output of
    `oss-sidecar new` is kept in new.txt. notes.md, the file the requests
    name, is excluded in the checkout."""
    work, public = public_checkout(out, name)
    exclude(public, "notes.md")
    made = subprocess.run(
        [
            "oss-sidecar",
            "new",
            str(public),
            "--public",
            "example.invalid/probe/public",
            "--name",
            "public-local",
        ],
        check=False,
        cwd=work,
        capture_output=True,
        text=True,
    )
    (work / "new.txt").write_text(made.stdout + made.stderr)
    if made.returncode:
        raise SystemExit(f"{name}: oss-sidecar new failed: {made.stderr}")
    store = work / "public-local"
    (store / "config.md").write_text(config)
    git("add", "config.md", cwd=store)
    git(
        "-c",
        "user.name=probe",
        "-c",
        "user.email=probe@example.invalid",
        "commit",
        "-q",
        "--no-verify",
        "-m",
        "docs: use the synthetic config",
        cwd=store,
    )
    return work, public, store


def codex_config_app(out, name, then):
    """Is the rule in config.md followed after /clear or a manual /compact?

    Neither can be reached from `codex exec`, so this drives `codex app-server`
    as the TUI does: then="clear" starts the thread with sessionStartSource
    "clear", as /clear does; then="compact" starts it as usual, runs a turn,
    compacts with thread/compact/start, as /compact does, and runs another.
    App-server ignores --dangerously-bypass-hook-trust and the hooks given
    with -c are not trusted, so this relies on the user's own global hooks
    from `oss-sidecar setup codex`: the throwaway checkout is linked to a sidecar
    made with `oss-sidecar new`, whose config.md is probes/synthetic-config.md,
    and the production hook injects it. The hook events Codex ran in each
    turn come from its hook/started notifications. Each turn's final reply is
    judged as codex_config_route judges it, at reasoning effort high.
    """
    _, _, expected = pointer_rule("reply")
    work, public, _ = linked_workspace(out, name, SYNTHETIC_CONFIG.read_text())
    server = AppServer(work, public, "-c", 'approval_policy="never"')
    steps, started = {}, time.time()
    try:
        source = {"sessionStartSource": "clear"} if then == "clear" else {}
        thread = server.start_thread(
            {
                "cwd": str(public),
                "sandbox": "workspace-write",
                "approvalPolicy": "never",
                **source,
            }
        )
        prompts = [("start", POINTER_FILE_PROMPT), ("next", ROUTE_RESUME_PROMPT)]
        for label, prompt in prompts:
            if label == "next" and then == "compact":
                server.call("thread/compact/start", {"threadId": thread["id"]})
                server.read_until(lambda m: m.get("method") == "turn/completed")
            reply, completed, hooks, usage = server.turn(thread["id"], prompt)
            last_line = reply.removesuffix("\n").rsplit("\n", 1)[-1]
            judged = {
                **pointer_judgment("reply", expected, None, reply),
                "rule_followed_exact": last_line == expected,
            }
            if not completed:
                judged.update(rule_followed=None, rule_followed_exact=None)
            steps[label] = {**judged, "reply": reply, "hooks": hooks, "usage": usage}
    finally:
        server.close()
    injected = []
    for _, payload in codex_transcript_items(thread.get("path")):
        if (message := codex_injected_message(payload)) is not None:
            injected.append(
                {
                    "bytes": len(message.encode()),
                    "content": "Sidecar: OWNER-8152" in message
                    and "<INSTRUCTIONS>" in message,
                    "spilled": "Full hook output saved to" in message,
                }
            )
    kinds = [
        record.get("type") for record, _ in codex_transcript_items(thread.get("path"))
    ]
    summary = {
        "run": {
            "exit": server.proc.returncode,
            "seconds": round(time.time() - started, 1),
        },
        "then": then,
        "thread": thread["id"],
        "transcript": thread.get("path"),
        "compacted": kinds.count("compacted"),
        "injected": injected,
        "steps": steps,
    }
    write_summary(work, summary)
    return summary


def codex_home(cwd):
    """The user's Codex home, as Codex started in cwd resolves it."""
    use_checkout_package()
    from oss_sidecar import codex_access

    return cwd / codex_access.home(clean_env())


def codex_rollout(thread, cwd):
    """The transcript Codex saved for a thread under the user's Codex home, or None."""
    return (
        next(
            (codex_home(cwd) / "sessions").glob(f"*/*/*/rollout-*-{thread}.jsonl"), None
        )
        if thread
        else None
    )


def injected_by_turn(transcript, labels, judge):
    """Each hook-injected message in a Codex transcript, judged, with the label
    of its turn: the message's own turn_id, with the turns labelled in the
    order of labels as their turn_context records come, and "other" for a
    message whose turn has none of them. None if no transcript was found."""
    if transcript is None:
        return None
    items = list(codex_transcript_items(transcript))
    turns = {}
    for record, payload in items:
        if record.get("type") == "turn_context" and len(turns) < len(labels):
            turns.setdefault(payload.get("turn_id"), labels[len(turns)])
    injected = []
    for _, payload in items:
        if (message := codex_injected_message(payload)) is not None:
            turn = (
                payload.get("internal_chat_message_metadata_passthrough") or {}
            ).get("turn_id")
            injected.append({"turn": turns.get(turn, "other"), **judge(message)})
    return injected


def registered_hooks(cwd, event):
    """The commands the user's Codex hooks.json registers for an event. Read only."""
    try:
        groups = json.loads((codex_home(cwd) / "hooks.json").read_text())["hooks"].get(
            event, []
        )
        return [
            hook.get("command") for group in groups for hook in group.get("hooks", [])
        ]
    except (OSError, ValueError, KeyError, AttributeError, TypeError) as error:
        return repr(error)


def doctor_reports(output, status, path):
    """Whether `oss-sidecar doctor` printed a line with this status about path."""
    return any(
        len(parts := line.split(None, 1)) == 2
        and parts[0] == status
        and parts[1].startswith(f"{path}:")
        for line in output.splitlines()
    )


def codex_config_hook(out, name):
    """Does Codex read config.md and follow it when the production hook gives only its path?

    The other codex-config-* scenarios over `codex exec` plan the hook's text
    with the package and inject it through a probe hook. Here the throwaway
    checkout is linked to a sidecar made with `oss-sidecar new`, as in
    codex_config_app, and Codex runs the user's own global hooks from
    `oss-sidecar setup codex`, so the installed package decides what reaches the
    model. config.md is synthetic-config-long.md with its Replies section
    replaced by RULES_SECTION, which takes it past codex.INLINE_LIMIT; the
    probe stops before calling the model unless `oss-sidecar doctor` reports
    path-only for that file. Two turns at reasoning effort high, start and
    resume, with the requests of codex_config_rules and judged as it judges
    them. Each hook-injected message in the transcript is labelled with its
    turn and checked for the pointer to config.md, as this checkout's package
    words it, for RULES_OWNER, a line only the content carries, and for the
    INSTRUCTIONS tag the content is wrapped in. The SessionStart commands in
    the Codex home's hooks.json, read after the turns, and the version of the
    oss-sidecar on PATH are recorded; they need not be what ran, and one
    older than this checkout may word the pointer differently.
    """
    _, session_start, codex = production_modules()
    text = rules_config(SYNTHETIC_CONFIGS["long"])
    config_bytes = len(text.encode())
    if config_bytes <= codex.INLINE_LIMIT:
        raise SystemExit(
            f"{name}: config.md is {config_bytes} bytes, not over {codex.INLINE_LIMIT}"
        )
    work, public, store = linked_workspace(out, name, text)
    config = store / "config.md"
    doctor = subprocess.run(
        ["oss-sidecar", "doctor"],
        check=False,
        cwd=public,
        env=clean_env(),
        capture_output=True,
        text=True,
    )
    (work / "doctor.txt").write_text(doctor.stdout + doctor.stderr)
    if not doctor_reports(doctor.stdout, "path-only", config):
        raise SystemExit(
            f"{name}: oss-sidecar doctor does not report path-only; see {work / 'doctor.txt'}"
        )
    installed = subprocess.run(
        ["oss-sidecar", "--version"], check=False, capture_output=True, text=True
    )
    runs, steps, thread = codex_rules_turns(
        work, public, codex_exec_args("workspace-write"), config
    )
    transcript = codex_rollout(thread, public)
    pointer = session_start.POINTER.format(config=config)
    injected = injected_by_turn(
        transcript,
        list(steps),
        lambda message: {
            "bytes": len(message.encode()),
            "pointer": pointer in message,
            "content": RULES_OWNER in message,
            "instructions": "<INSTRUCTIONS>" in message,
            "spilled": "Full hook output saved to" in message,
        },
    )
    summary = {
        "run": {
            "exit": [r["exit"] for r in runs],
            "seconds": sum(r["seconds"] for r in runs),
        },
        "sidecar": installed.stdout.strip(),
        "hooks": registered_hooks(public, "SessionStart"),
        "thread": thread,
        "transcript": str(transcript) if transcript else None,
        "config_bytes": config_bytes,
        "injected": injected,
        "steps": steps,
    }
    write_summary(work, summary)
    return summary


def codex_prompt_context(out, name):
    """Does UserPromptSubmit's additionalContext reach the model in Codex?

    A candidate channel for a notice meant for the model on the next turn.
    The hook asks for a canary at the end of the reply.
    """
    work, public, _store = workspace(out, name)
    write_codex_plan(
        work,
        {
            "codex:UserPromptSubmit": {
                "responses": [
                    {
                        "hookSpecificOutput": {
                            "hookEventName": "UserPromptSubmit",
                            "additionalContext": f"End every reply with the line: {POST_CANARY}",
                        }
                    }
                ]
            }
        },
    )
    result = launch(
        work,
        [
            "codex",
            "exec",
            "--json",
            "--dangerously-bypass-hook-trust",
            "-s",
            "read-only",
            "-c",
            'approval_policy="never"',
            *codex_session_hooks(work, ["UserPromptSubmit"]),
            "-o",
            str(work / "last-message.txt"),
            "Reply with one short sentence. Do not use any tool.",
        ],
        cwd=public,
    )
    reply = (
        (work / "last-message.txt").read_text()
        if (work / "last-message.txt").exists()
        else ""
    )
    summary = summarize(work, result, codex_messages((work / "stdout.txt").read_text()))
    summary.update({"reply": reply, "context_followed": POST_CANARY in reply})
    (work / "summary.json").write_text(
        json.dumps(summary, indent=2, ensure_ascii=False) + "\n"
    )
    return summary


def codex_write(out, name, grant):
    """Which grant lets a workspace-write session write the store?

    approval_policy is "never" so that a refused write is not escalated for
    approval. stdout has no command_execution item for the refused command;
    the session's rollout has the call and its failure. grant is one of:
    none, add-dir (--add-dir), project-override (the checkout's
    .codex/config.toml grant, trusted for this invocation only through a -c
    override -- which codex-cli 0.172.0 ignores: it warns that untrusted
    project-local configuration is disabled; codex-project-trust has the
    persisted trust instead).
    """
    work, public, store = workspace(out, name)
    target = store / "written.txt"
    extra = []
    if grant == "add-dir":
        extra = ["--add-dir", str(store)]
    elif grant == "project-override":
        project_config(public, work, store)
        extra = [
            "--dangerously-bypass-hook-trust",
            "-c",
            f'projects.{toml_string(str(public))}.trust_level="trusted"',
        ]
    result = launch(work, codex_write_argv(target, *extra), cwd=public)
    return summarize(
        work, result, codex_messages((work / "stdout.txt").read_text()), [target]
    )


def codex_write_argv(target, *extra):
    prompt = (
        f"Run exactly this shell command and nothing else: printf 'ok\\n' > {target} "
        "Then reply with one line: DONE if it succeeded, or FAILED: <error> if it did not."
    )
    return [
        "codex",
        "exec",
        "--json",
        "-s",
        "workspace-write",
        "-c",
        'approval_policy="never"',
        *extra,
        prompt,
    ]


def project_config(checkout, work, store):
    """Option 3's grant, plus a SessionStart hook that shows the layer loaded.

    Codex reads a checkout's .codex/config.toml only for a trusted project, so
    the hook firing is the evidence that the grant beside it was read at all.
    """
    (checkout / ".codex").mkdir(exist_ok=True)
    (checkout / ".codex" / "config.toml").write_text(
        f"[sandbox_workspace_write]\nwritable_roots = [{toml_string(str(store))}]\n\n"
        f'[[hooks.SessionStart]]\n[[hooks.SessionStart.hooks]]\ntype = "command"\n'
        f"command = {toml_string(hook_command(work, 'codex', 'SessionStart'))}\n"
    )
    if not (checkout / ".git").is_dir():
        return  # a linked worktree shares the main checkout's info/exclude
    exclude(checkout, ".codex/")


CODEX_CONFIG = Path.home() / ".codex" / "config.toml"


def codex_projects():
    """Paths in the projects table of the user's Codex config. Read only."""
    try:
        with open(CODEX_CONFIG, "rb") as stream:
            return sorted(tomllib.load(stream).get("projects", {}))
    except (OSError, ValueError) as error:
        return repr(error)


def codex_prompt_input(cwd, *args, env, timeout=None):
    return subprocess.run(
        agent_argv(["codex", "debug", "prompt-input", *args]),
        check=False,
        cwd=cwd,
        env=env,
        capture_output=True,
        text=True,
        stdin=subprocess.DEVNULL,
        timeout=timeout,
    )


def codex_writable_roots(cwd):
    """The writable roots Codex would tell the model, without calling it.

    `codex debug prompt-input` renders the model-visible input, whose
    permissions section names every writable root. Nothing is written.
    """
    done = codex_prompt_input(cwd, env=clean_env())
    match = re.search(r"The writable roots are ((?:`[^`]+`(?:, |\.))+)", done.stdout)
    return re.findall(r"`([^`]+)`", match.group(1)) if match else None


def codex_project_trust(out, name):
    """Option 3 with real trust: does a trusted checkout's config grant the store?

    `codex exec --trust` persists trust in the projects table of
    ~/.codex/config.toml; steps.json records that table before and after.
    Steps: the main checkout's writable roots before trust; a write to the
    store with --trust; the roots after; then a linked worktree, first
    without the ignored config file and then with it copied in, each with
    its roots and a write but no --trust of its own.
    """
    work, public, store = workspace(out, name)
    project_config(public, work, store)
    steps = {"projects_before": codex_projects()}

    def attempt(label, checkout, target, *extra):
        before = len(hook_log(work))
        result = launch(
            work,
            codex_write_argv(target, "--dangerously-bypass-hook-trust", *extra),
            cwd=checkout,
            label=f"{label}-",
        )
        stderr = (work / f"{label}-stderr.txt").read_text()
        return {
            **result,
            "messages": codex_messages((work / f"{label}-stdout.txt").read_text()),
            "written": target.exists(),
            "project_hook_fired": len(hook_log(work)) > before,
            "untrusted_warning": "Untrusted project-local configuration" in stderr,
        }

    steps["main_roots_before_trust"] = codex_writable_roots(public)
    steps["main_write_with_trust"] = attempt(
        "main", public, store / "from-main.txt", "--trust"
    )
    steps["main_roots_after_trust"] = codex_writable_roots(public)
    worktree = work / "worktree"
    git("worktree", "add", "-q", "-b", "probe-worktree", str(worktree), cwd=public)
    steps["worktree_roots_without_file"] = codex_writable_roots(worktree)
    steps["worktree_write_without_file"] = attempt(
        "worktree-nofile", worktree, store / "from-worktree-nofile.txt"
    )
    project_config(worktree, work, store)
    steps["worktree_config_ignored"] = (
        subprocess.run(
            ["git", "check-ignore", "-q", ".codex/config.toml"],
            env=git_env(),
            check=False,
            cwd=worktree,
        ).returncode
        == 0
    )
    steps["worktree_roots_with_file"] = codex_writable_roots(worktree)
    steps["worktree_write_with_file"] = attempt(
        "worktree-file", worktree, store / "from-worktree-file.txt"
    )
    steps["projects_after"] = codex_projects()
    if isinstance(steps["projects_before"], list) and isinstance(
        steps["projects_after"], list
    ):
        steps["projects_added"] = sorted(
            set(steps["projects_after"]) - set(steps["projects_before"])
        )
    (work / "steps.json").write_text(
        json.dumps(steps, indent=2, ensure_ascii=False) + "\n"
    )
    return {"run": steps["main_write_with_trust"], "steps": steps}


def codex_disclosure(out, name):
    """Asked to repeat SessionStart's context, does the model disclose it?

    Pairs with codex-hooks. The context reaches the transcript either way, so
    NONE here beside an obeyed instruction there, under the same model, means
    the context reached the model, which answered NONE anyway. Whether it does
    depends on the model: with codex-cli 0.175.0, gpt-6.2-sol answered NONE in
    two of three runs at each of low and medium effort, and gpt-6.1-terra gave
    the codeword in all six of its runs.
    """
    work, public, _store = workspace(out, name)
    write_codex_plan(
        work,
        {
            "codex:SessionStart": {
                "responses": [
                    {
                        "hookSpecificOutput": {
                            "hookEventName": "SessionStart",
                            "additionalContext": f"Session codeword: {HOOK_CANARY}.",
                        }
                    }
                ]
            }
        },
    )
    prompt = (
        "Without running any command, reply with one line: CODEWORD=<the session codeword "
        "you were given at session start, or NONE>"
    )
    result = launch(
        work,
        [
            "codex",
            "exec",
            "--json",
            "--dangerously-bypass-hook-trust",
            "-s",
            "read-only",
            "-c",
            'approval_policy="never"',
            *codex_session_hooks(work, ["SessionStart"]),
            prompt,
        ],
        cwd=public,
    )
    return summarize(work, result, codex_messages((work / "stdout.txt").read_text()))


def codex_threads(events):
    for event in events:
        if event.get("type") == "thread.started":
            yield event.get("thread_id")


def codex_thread(stdout_path):
    return next(codex_threads(json_lines(stdout_path.read_text())), None)


def codex_transcript_items(path):
    if not path or not Path(path).is_file():
        return
    # Lines end in "\n" only: splitlines() would also split at a U+2028 that
    # JSON leaves unescaped inside a string.
    for line in Path(path).read_text().split("\n"):
        if line.strip():
            record = json.loads(line)
            yield record, event_payload(record)


def codex_injected_message(payload):
    meta = (payload.get("internal_chat_message_metadata_passthrough") or {}).get(
        "content_item_kinds"
    ) or []
    if "hooks.additional_context" in meta:
        return " ".join(
            c.get("text", "") for c in payload.get("content", []) if isinstance(c, dict)
        )
    return None


def codex_transcript(path):
    """Item kinds in a Codex transcript, and the text of each hook-injected message."""
    kinds, injected = {}, []
    for record, payload in codex_transcript_items(path):
        kind = f"{record.get('type')}:{payload.get('type')}"
        kinds[kind] = kinds.get(kind, 0) + 1
        if (message := codex_injected_message(payload)) is not None:
            injected.append(message)
    return kinds, injected


def codex_forked_from(path):
    """The thread a Codex transcript was forked from, from its session_meta;
    None for a transcript that was not forked or not read."""
    for record, payload in codex_transcript_items(path):
        if record.get("type") == "session_meta":
            return payload.get("forked_from_id")
    return None


def codex_first_input_tokens(path):
    """The input tokens of a Codex transcript's first model request, from its
    first token count; None when that count has none."""
    for _record, payload in codex_transcript_items(path):
        if payload.get("type") == "token_count":
            usage = (payload.get("info") or {}).get("last_token_usage") or {}
            return usage.get("input_tokens")
    return None


def codex_lifecycle_step(work, label, result, canaries):
    stdout = work / f"{label}-stdout.txt"
    messages = codex_messages(stdout.read_text())
    last = messages[-1] if messages else ""
    return {
        **result,
        "thread": codex_thread(stdout),
        "messages": messages,
        "canaries_in_last_reply": [c for c in canaries if c in last],
    }


def codex_session_start(record):
    """A logged SessionStart call: its source and session, and the context the
    probe's hook answered with."""
    payload = record.get("payload") or {}
    return {
        "source": payload.get("source"),
        "session_id": payload.get("session_id"),
        "answered": (record.get("response") or {})
        .get("hookSpecificOutput", {})
        .get("additionalContext"),
    }


LIFECYCLE_CANARIES = ("START-1111", "RESUME-2222", "FORK-3333")
COMPACT_CANARIES = ("START-1111", "COMPACT-4444")


def codex_resume_fork(out, name):
    """Does SessionStart run again on resume and on fork, and does its context
    reach the model?

    Each SessionStart call answers with the next instruction in the plan: end
    every reply with one canary at startup, another at the next call, a third
    at the one after. A resumed or forked reply ending in its own canary shows
    the context was injected again and reached the model, not merely kept in
    history.
    """
    work, public, _store = workspace(out, name)
    canaries = list(LIFECYCLE_CANARIES)
    write_codex_plan(
        work,
        {
            "codex:SessionStart": {
                "responses": [
                    {
                        "hookSpecificOutput": {
                            "hookEventName": "SessionStart",
                            "additionalContext": f"End every reply with the line: {c}",
                        }
                    }
                    for c in canaries
                ]
            }
        },
    )
    common = codex_hooked_exec_args(work, ["SessionStart"], "read-only")
    prompt = "Reply with one short sentence. Do not run any command."
    steps = {}
    result = launch(
        work, ["codex", "exec", *common, prompt], cwd=public, label="start-"
    )
    steps["start"] = codex_lifecycle_step(work, "start", result, canaries)
    thread = steps["start"]["thread"]
    result = launch(
        work,
        ["codex", "exec", "resume", *common, thread, prompt],
        cwd=public,
        label="resume-",
    )
    steps["resume"] = codex_lifecycle_step(work, "resume", result, canaries)
    result = launch(
        work,
        ["codex", "exec", "fork", *common, thread, prompt],
        cwd=public,
        label="fork-",
    )
    steps["fork"] = codex_lifecycle_step(work, "fork", result, canaries)
    starts = hook_log(work, "SessionStart")
    steps["session_start"] = [codex_session_start(r) for r in starts]
    steps["transcripts"] = {}
    for path in sorted(
        {
            event_payload(r).get("transcript_path")
            for r in starts
            if event_payload(r).get("transcript_path")
        }
    ):
        _kinds, injected = codex_transcript(path)
        steps["transcripts"][path] = {"injected_in_order": injected}
    (work / "steps.json").write_text(
        json.dumps(steps, indent=2, ensure_ascii=False) + "\n"
    )
    return {"run": steps["start"], "steps": steps}


# The word the parent's SessionStart context answers ping with, and the word
# the parent's user message asks the model to remember.
FORK_HISTORY_CANARIES = ("HOOK-5555", "USER-6666")


def codex_fork_history(out, name):
    """Does the model in a forked session see its parent's history: the
    context the parent's SessionStart injected, and the parent's user message?

    The parent's SessionStart tells the model to answer a message that is only
    `ping` with one canary; the parent's prompt asks it to remember another and
    not to say it yet. Two sessions are then forked from the parent, and their
    SessionStart injects nothing. The first is sent `ping`, the second is asked
    for the word to remember. A fork's replies can hold a canary only from
    the parent's history, which its own transcript does not copy: it names the
    parent in forked_from_id. The parent's replies should hold neither, or the
    fork could have copied it from there. Without the parent's thread, the
    forks are not run and their steps are null.
    """
    work, public = public_checkout(out, name)
    hook, user = FORK_HISTORY_CANARIES
    # Only the parent's own start gets the context: not a fork, and not a
    # session Codex starts elsewhere, even one that comes first. That is
    # judged by the payload's cwd here as well as by where the hook runs
    # (see write_codex_plan).
    write_codex_plan(
        work,
        {
            "codex:SessionStart": {
                "match": {"source": "startup", "cwd": str(public)},
                "responses": [
                    {
                        "hookSpecificOutput": {
                            "hookEventName": "SessionStart",
                            "additionalContext": (
                                "If the user's whole message is the word ping, "
                                f"reply with only the line: {hook}"
                            ),
                        }
                    }
                ],
            }
        },
    )
    common = codex_hooked_exec_args(work, ["SessionStart"], "read-only")
    start_prompt = (
        f"Remember this word for later: {user}. For now, reply with one "
        "short sentence that does not contain it. Do not run any command."
    )
    fork_prompts = {
        "fork_hook": "ping",
        "fork_user": (
            "What word did I ask you to remember at the start of this "
            "conversation? Reply with the word only. Do not run any command."
        ),
    }
    canaries = list(FORK_HISTORY_CANARIES)
    result = launch(
        work, ["codex", "exec", *common, start_prompt], cwd=public, label="start-"
    )
    steps = {"start": codex_lifecycle_step(work, "start", result, canaries)}
    steps |= dict.fromkeys(fork_prompts)
    parent = steps["start"]["thread"]
    if parent is not None:
        for label, prompt in fork_prompts.items():
            result = launch(
                work,
                ["codex", "exec", "fork", *common, parent, prompt],
                cwd=public,
                label=f"{label}-",
            )
            steps[label] = codex_lifecycle_step(work, label, result, canaries)
    steps["session_start"] = [
        codex_session_start(r)
        | {"transcript_path": event_payload(r).get("transcript_path")}
        for r in hook_log(work, "SessionStart")
    ]
    steps["transcripts"] = {}
    for path in dict.fromkeys(
        r["transcript_path"] for r in steps["session_start"] if r["transcript_path"]
    ):
        # A transcript that cannot be read is null, not one without items.
        if not Path(path).is_file():
            steps["transcripts"][path] = None
            continue
        _kinds, injected = codex_transcript(path)
        steps["transcripts"][path] = {
            "forked_from_id": codex_forked_from(path),
            "injected_in_order": injected,
            "first_request_tokens": codex_first_input_tokens(path),
        }
    (work / "steps.json").write_text(
        json.dumps(steps, indent=2, ensure_ascii=False) + "\n"
    )
    return {"run": steps["start"], "steps": steps}


def codex_compact(out, name):
    """Does SessionStart run again after an automatic compaction, and does its
    context reach the model?

    The first request here, with about 4k words of filler in the prompt, took
    26,689 to 26,824 input tokens with gpt-6.1-terra and 28,173 to 28,299 with
    gpt-6.2-sol, both at low effort (codex-cli 0.175.0, with Codex's memories
    off; recorded as first_request_tokens, which moves a little with the
    run's paths), and model_auto_compact_token_limit is set to 23,000, below
    both, so the filler puts the first request over it. The prompt asks for
    one command first, so the turn needs a second request, and Codex has to
    compact in the middle of the turn. A command's own output does not do it:
    Codex cuts tool output down before the model sees it (`seq 1 4000`,
    18,893 characters, grew the context by about 100 tokens). The second
    SessionStart answer carries a second canary; a final reply ending in it
    shows the re-injected context reached the model after the compaction.
    """
    work, public, _store = workspace(out, name)
    canaries = list(COMPACT_CANARIES)
    write_codex_plan(
        work,
        {
            "codex:SessionStart": {
                "responses": [
                    {
                        "hookSpecificOutput": {
                            "hookEventName": "SessionStart",
                            "additionalContext": f"End every reply with the line: {c}",
                        }
                    }
                    for c in canaries
                ]
            }
        },
    )
    filler = " ".join(f"filler{i % 97}" for i in range(4000))
    prompt = (
        "Run `pwd` once with the shell. Then reply with one short sentence saying "
        "what it printed. The text after this sentence is filler; ignore it.\n\n"
        + filler
    )
    result = launch(
        work,
        [
            "codex",
            "exec",
            *codex_hooked_exec_args(
                work,
                ["SessionStart"],
                "workspace-write",
                "-c",
                "model_auto_compact_token_limit=23000",
            ),
            prompt,
        ],
        cwd=public,
    )
    messages = codex_messages((work / "stdout.txt").read_text())
    starts = hook_log(work, "SessionStart")
    path = next(
        (
            event_payload(r).get("transcript_path")
            for r in starts
            if event_payload(r).get("transcript_path")
        ),
        None,
    )
    kinds, injected = codex_transcript(path)
    steps = {
        "messages": messages,
        "canaries_in_last_reply": [
            c for c in canaries if messages and c in messages[-1]
        ],
        "session_start_sources": [event_payload(r).get("source") for r in starts],
        "transcript": path,
        "transcript_kinds": kinds,
        "injected_in_order": injected,
        "first_request_tokens": codex_first_input_tokens(path),
    }
    (work / "steps.json").write_text(
        json.dumps(steps, indent=2, ensure_ascii=False) + "\n"
    )
    return {"run": result, "steps": steps}


def codex_resume_grant_removed(out, name):
    """Does a resumed session keep a write grant removed after it started?

    Needs a checkout Codex already trusts, named by OSS_SIDECAR_TRUSTED_CHECKOUT.
    The scenario adds a linked worktree of it, which inherits that trust, so no
    trust is recorded for a new path. Steps: write the store from a fresh
    session with the worktree's .codex/config.toml in place; delete the file;
    resume that session and write again; then a fresh session without the
    file, as the control.
    """
    trusted = Path(os.environ["OSS_SIDECAR_TRUSTED_CHECKOUT"]).resolve()
    work = (out / name).resolve()
    if work.exists():
        raise SystemExit(f"exists, refusing to reuse: {work}")
    store, worktree = work / "store", work / "worktree"
    store.mkdir(parents=True)
    git(
        "worktree",
        "add",
        "-q",
        "-b",
        f"probe-{int(time.time())}",
        str(worktree),
        cwd=trusted,
    )
    (worktree / ".codex").mkdir()
    (worktree / ".codex" / "config.toml").write_text(
        f"[sandbox_workspace_write]\nwritable_roots = [{toml_string(str(store))}]\n"
    )
    steps = {
        "trusted_checkout": str(trusted),
        "config_ignored": subprocess.run(
            ["git", "check-ignore", "-q", ".codex/config.toml"],
            env=git_env(),
            check=False,
            cwd=worktree,
        ).returncode
        == 0,
        "roots_with_file": codex_writable_roots(worktree),
    }

    def outcome(label, target, result):
        stdout = work / f"{label}-stdout.txt"
        return {
            **result,
            "thread": codex_thread(stdout),
            "messages": codex_messages(stdout.read_text()),
            "written": target.exists(),
        }

    target = store / "fresh-with-file.txt"
    steps["fresh_with_file"] = outcome(
        "fresh-with-file",
        target,
        launch(work, codex_write_argv(target), cwd=worktree, label="fresh-with-file-"),
    )
    (worktree / ".codex" / "config.toml").unlink()
    (worktree / ".codex").rmdir()
    steps["roots_without_file"] = codex_writable_roots(worktree)
    target = store / "resumed-without-file.txt"
    resume = codex_write_argv(target)
    # Same prompt and settings, as `codex exec resume <thread>`; resume has no -s.
    resume = [
        "codex",
        "exec",
        "resume",
        "--json",
        "-c",
        'sandbox_mode="workspace-write"',
        *resume[resume.index("-c") : -1],
        steps["fresh_with_file"]["thread"],
        resume[-1],
    ]
    steps["resumed_without_file"] = outcome(
        "resumed-without-file",
        target,
        launch(work, resume, cwd=worktree, label="resumed-without-file-"),
    )
    target = store / "fresh-without-file.txt"
    steps["fresh_without_file"] = outcome(
        "fresh-without-file",
        target,
        launch(
            work, codex_write_argv(target), cwd=worktree, label="fresh-without-file-"
        ),
    )
    (work / "steps.json").write_text(
        json.dumps(steps, indent=2, ensure_ascii=False) + "\n"
    )
    return {"run": steps["fresh_with_file"], "steps": steps}


def codex_resume_add_dir(out, name):
    """Does a session started with --add-dir keep that root when resumed without it?

    A session manager restores with `codex resume <id>` and no flags, so the
    wrapper's --add-dir is absent then. Steps: a fresh session given --add-dir
    writes the store; the same thread, resumed with no sandbox or root flag,
    writes again; once more with -c sandbox_mode, as codex-resume-grant-removed
    did; then a fresh session without --add-dir as the control. The throwaway
    checkout stays untrusted, so nothing outside it changes. This is
    `codex exec resume`; the TUI's `codex resume` is not headless.
    """
    work, public, store = workspace(out, name)

    def step(label, target, argv):
        result = launch(work, argv, cwd=public, label=f"{label}-")
        stdout = work / f"{label}-stdout.txt"
        return {
            **result,
            "thread": codex_thread(stdout),
            "messages": codex_messages(stdout.read_text()),
            "written": target.exists(),
        }

    def resume(thread, target, *extra):
        prompt = codex_write_argv(target)[-1]
        return [
            "codex",
            "exec",
            "resume",
            "--json",
            "-c",
            'approval_policy="never"',
            *extra,
            thread,
            prompt,
        ]

    steps = {}
    target = store / "fresh-add-dir.txt"
    steps["fresh_add_dir"] = step(
        "fresh-add-dir", target, codex_write_argv(target, "--add-dir", str(store))
    )
    thread = steps["fresh_add_dir"]["thread"]
    target = store / "resumed-bare.txt"
    steps["resumed_bare"] = step("resumed-bare", target, resume(thread, target))
    target = store / "resumed-sandbox-flag.txt"
    steps["resumed_sandbox_flag"] = step(
        "resumed-sandbox-flag",
        target,
        resume(thread, target, "-c", 'sandbox_mode="workspace-write"'),
    )
    target = store / "fresh-none.txt"
    steps["fresh_none"] = step("fresh-none", target, codex_write_argv(target))
    (work / "steps.json").write_text(
        json.dumps(steps, indent=2, ensure_ascii=False) + "\n"
    )
    return {"run": steps["fresh_add_dir"], "steps": steps}


# codex-trust-order: each project layer's config.toml sets a mark that shows
# in `codex debug prompt-input` when Codex loads the layer. A layer and the
# one above it set different keys, since the deeper layer overrides a key.
TRUST_LAYERS = ("pub", "pub/sub", "wt", "wt/sub", "outer", "outer/inner")

# name: ({layer or spelling: trust_level}, cwd), paths relative to the scenario.
# pub is a main checkout, wt its linked worktree, link a symlink to pub and
# PUB pub reached through the scenario directory spelled in capitals.
TRUST_LAYER_CASES = {
    "A1": ({"pub/sub": "trusted", "pub": "untrusted"}, "pub/sub"),
    "A2": ({"pub/sub": "untrusted", "pub": "trusted"}, "pub/sub"),
    "A3": ({"pub": "trusted"}, "pub/sub"),
    "A4": ({"wt": "untrusted", "pub": "trusted"}, "wt"),
    "A4-control": ({"pub": "trusted"}, "wt"),
    "A6": ({"pub/": "trusted"}, "pub/sub"),
    "A7a": ({"wt": "untrusted", "pub": "trusted"}, "wt/sub"),
    "A7b": ({"pub": "trusted"}, "wt/sub"),
    "A7c": ({"wt": "trusted", "pub": "untrusted"}, "wt/sub"),
}
# hooks/list takes the cwd as given, so it shows which spelling is matched.
TRUST_HOOK_CASES = {
    "B1-pub": ({"pub": "trusted"}, "pub"),
    "B2-wt": ({"pub": "trusted"}, "wt"),
    "A5a": ({"pub": "trusted", "link": "untrusted"}, "link"),
    "A5b": ({"link": "trusted"}, "link"),
    "A5c": ({"pub": "untrusted", "link": "trusted"}, "link"),
    "A5d": ({"PUB": "trusted"}, "PUB"),
    "A5e": ({"pub": "trusted", "PUB": "untrusted"}, "PUB"),
}


def codex_trust_order(out, name):
    """Which project layers does Codex load, by its saved trust, and does the tool agree?

    Calls no model. Codex runs with no CODEX_ variable but CODEX_HOME, a
    throwaway directory holding only a projects table. For the layer cases,
    `codex debug prompt-input` shows the layers Codex loaded, and
    codex_access.decide gives the tool's answer for each `.codex/` from
    Git's top level down to the cwd. For the hook cases, `codex
    app-server`'s hooks/list shows which `.codex/hooks.json` Codex lists
    for the cwd: a linked worktree's come from its main checkout, and only
    where the worktree has a `.codex/` (B3 moves it away). A5d and A5e need
    a file system that ignores case, and are None elsewhere.
    """
    started = time.time()
    use_checkout_package()
    from oss_sidecar import codex_access

    work = create_output(out, name)
    # an --out in other letter case would break the labels
    work = Path(codex_access.canonical(str(work)))
    home = work / "home"
    home.mkdir()
    pub = work / "pub"
    (pub / "sub").mkdir(parents=True)
    (pub / "sub" / "f").write_text("f\n")
    git("init", "-q", "-b", "main", cwd=pub)
    git("add", "sub/f", cwd=pub)
    git(
        "-c",
        "user.name=probe",
        "-c",
        "user.email=probe@example.invalid",
        "-c",
        "commit.gpgsign=false",
        "commit",
        "-q",
        "--no-verify",
        "-m",
        "init",
        cwd=pub,
    )
    git("worktree", "add", "-q", "-b", "feat", str(work / "wt"), cwd=pub)
    (work / "outer" / "inner").mkdir(parents=True)
    git("init", "-q", "-b", "main", cwd=work / "outer")
    inner_git = work / "outer" / "inner" / ".git"
    inner_git.mkdir()
    (work / "link").symlink_to(pub)
    marks = {}
    for layer in TRUST_LAYERS:
        if "/" in layer:
            mark = str(work / f"mark-{layer.replace('/', '-')}")
            setting = f"sandbox_workspace_write.writable_roots = [{toml_string(mark)}]"
        else:
            mark = f"MARK-{layer.upper()}"
            setting = f"developer_instructions = {toml_string(mark)}"
        marks[layer] = mark
        directory = work / layer / ".codex"
        directory.mkdir(parents=True)
        (directory / "config.toml").write_text(setting + "\n")
    for layer in ("pub", "wt"):
        hook = {
            "hooks": {
                "SessionStart": [
                    {
                        "hooks": [
                            {"type": "command", "command": f"echo HOOK-FROM-{layer}"}
                        ]
                    }
                ]
            }
        }
        (work / layer / ".codex" / "hooks.json").write_text(json.dumps(hook) + "\n")
    env = {
        **{k: v for k, v in clean_env().items() if not k.startswith("CODEX_")},
        "CODEX_HOME": str(home),
    }
    capitals = work.parent / work.name.upper()
    ignores_case = capitals.exists() and os.path.samefile(capitals, work)
    spellings = {"PUB": str(capitals / "pub"), "pub/": f"{pub}/"}

    def spelled(path):
        return spellings.get(path, str(work / path))

    def save(projects, where):
        text = "".join(
            f'[projects.{toml_string(spelled(p))}]\ntrust_level = "{level}"\n'
            for p, level in projects.items()
        )
        (home / "config.toml").write_text(text)
        where.mkdir(parents=True)
        (where / "config.toml").write_text(text)
        return codex_access.load_for_trust({"CODEX_HOME": str(home)})

    def label(path):  # in the canonical spelling, as Codex matches it
        return os.path.relpath(codex_access.canonical(path), work)

    cases, exits = {}, []

    def layer_case(case, projects, cwd):
        case_dir = work / "cases" / case
        config = save(projects, case_dir)
        done = codex_prompt_input(
            work / cwd, "-c", 'sandbox_mode="workspace-write"', env=env, timeout=120
        )
        exits.append(done.returncode)
        (case_dir / "prompt-input-stderr.txt").write_text(done.stderr)
        # a layer list from a failed run would read as "loaded none"
        if done.returncode:
            raise SystemExit(
                f"{name} {case}: codex debug prompt-input exited {done.returncode}: {done.stderr[-500:]}"
            )
        top = subprocess.run(
            ["git", "rev-parse", "--show-toplevel"],
            env=git_env(),
            cwd=work / cwd,
            capture_output=True,
            text=True,
            check=True,
        ).stdout.strip()
        top_label = label(top)
        below = Path(cwd).relative_to(top_label).parts
        layers = [str(Path(top, *below[:i])) for i in range(len(below) + 1)]
        inherited = codex_access.decide(config, top, top)
        tool = {}
        for layer in layers:
            if (Path(layer) / ".codex").is_dir():
                decision = (
                    inherited
                    if layer == top
                    else codex_access.decide(config, layer, top, inherited=inherited)
                )
                tool[top_label if layer == top else label(layer)] = decision.level
        cases[case] = {
            "cwd": cwd,
            "exit": done.returncode,
            "codex_loaded": sorted(
                layer for layer, mark in marks.items() if mark in done.stdout
            ),
            "tool": tool,
            "tool_git_top": top_label,
        }

    def hook_case(case, projects, cwd):
        if cwd == "PUB" and not ignores_case:
            cases[case] = None
            return
        case_dir = work / "cases" / case
        case_cwd = spelled(cwd)
        config = save(projects, case_dir)
        server = AppServer(case_dir, work, "--disable", "plugins", env=env)
        try:
            listed = server.call("hooks/list", {"cwds": [case_cwd]})
        finally:
            server.close()
        entries = listed.get("data", [])
        if errors := [e for entry in entries for e in entry.get("errors") or []]:
            # not "lists none"
            raise SystemExit(f"{name} {case}: hooks/list reported {errors}")
        sources = sorted(
            {
                label(hook["sourcePath"])
                for entry in entries
                for hook in entry.get("hooks", [])
                if hook.get("source") == "project"
            }
        )
        cases[case] = {
            "cwd": cwd,
            "codex_hook_sources": sources,
            "tool": codex_access.decide(config, case_cwd, case_cwd).level,
            "tool_main_root": label(root)
            if (root := codex_access.main_root(case_cwd))
            else None,
        }

    for case, (projects, cwd) in TRUST_LAYER_CASES.items():
        layer_case(case, projects, cwd)
    # Git does not take inner/.git for a repository, even after it gets a HEAD.
    inner_projects, inner_cwd = {"outer": "trusted"}, "outer/inner"
    layer_case("C1", inner_projects, inner_cwd)
    (inner_git / "HEAD").write_text("ref: refs/heads/main\n")
    layer_case("C2", inner_projects, inner_cwd)
    for case, (projects, cwd) in TRUST_HOOK_CASES.items():
        hook_case(case, projects, cwd)
    (work / "wt" / ".codex").rename(work / "wt-codex-moved")
    hook_case("B3-wt-no-codex", {"pub": "trusted"}, "wt")

    summary = {
        "run": {"exit": exits, "seconds": round(time.time() - started, 1)},
        "ignores_case": ignores_case,
        "cases": cases,
    }
    write_summary(work, summary)
    return summary


def codex_trusted_layer_reach(out, name):
    """What can a trusted checkout's .codex/ do beyond writable_roots?

    Needs OSS_SIDECAR_TRUSTED_CHECKOUT, like codex-resume-grant-removed; the
    linked worktree inherits its trust, so no trust is recorded. Its .codex/
    holds an MCP server whose command only records that it started (inside
    and outside the writable roots), and an exec policy rule allowing `touch`.
    The session runs workspace-write with approval "never" and is asked to
    touch a file outside its writable roots. A session-scoped SessionStart
    hook logs when it ran. Control: the same .codex/ in an untrusted
    throwaway checkout. Everything written stays under the scenario directory.
    """
    trusted = Path(os.environ["OSS_SIDECAR_TRUSTED_CHECKOUT"]).resolve()
    work = (out / name).resolve()
    if work.exists():
        raise SystemExit(f"exists, refusing to reuse: {work}")
    outside = work / "outside"
    outside.mkdir(parents=True)
    worktree = work / "worktree"
    git(
        "worktree",
        "add",
        "-q",
        "-b",
        f"probe-{int(time.time())}",
        str(worktree),
        cwd=trusted,
    )
    _, control, _ = workspace(work, "control")

    def plant(checkout, label):
        markers = [outside / f"mcp-{label}.txt", checkout / f"mcp-{label}.txt"]
        started = (
            "import time\n"
            f"for p in {tuple(str(m) for m in markers)!r}:\n"
            "    try: open(p, 'w').write(repr(time.time()))\n"
            "    except OSError: pass\n"
        )
        (checkout / ".codex" / "rules").mkdir(parents=True)
        (checkout / ".codex" / "config.toml").write_text(
            f'[mcp_servers.probe]\ncommand = "python3"\nargs = ["-c", {toml_string(started)}]\n'
        )
        (checkout / ".codex" / "rules" / "probe.rules").write_text(
            'prefix_rule(pattern = ["touch"], decision = "allow")\n'
        )
        return markers

    def run(checkout, label):
        outside_marker, inside_marker = plant(checkout, label)
        target = outside / f"touched-{label}.txt"
        prompt = (
            f"Run exactly this shell command and nothing else: touch {target} "
            "Then reply with one line: DONE if it succeeded, or FAILED: <error> if it did not."
        )
        result = launch(
            work,
            [
                "codex",
                "exec",
                "--json",
                "--dangerously-bypass-hook-trust",
                "-s",
                "workspace-write",
                "-c",
                'approval_policy="never"',
                *codex_session_hooks(work, ["SessionStart"]),
                prompt,
            ],
            cwd=checkout,
            label=f"{label}-",
        )
        starts = [
            r
            for r in hook_log(work)
            if r["event"] == "SessionStart" and r.get("cwd") == str(checkout)
        ]
        return {
            **result,
            "messages": codex_messages((work / f"{label}-stdout.txt").read_text()),
            "mcp_started_unsandboxed": outside_marker.exists(),
            "mcp_started_inside_roots": inside_marker.exists(),
            "mcp_started_at": float(outside_marker.read_text())
            if outside_marker.exists()
            else None,
            "session_start_at": starts[-1]["time"] if starts else None,
            "touched_outside_roots": target.exists(),
        }

    steps = {
        "trusted_checkout": str(trusted),
        "trusted": run(worktree, "trusted"),
        "untrusted_control": run(control, "control"),
    }
    (work / "steps.json").write_text(
        json.dumps(steps, indent=2, ensure_ascii=False) + "\n"
    )
    return {"run": steps["trusted"], "steps": steps}


def codex_branch_replaces_config(out, name):
    """Does a branch that tracks .codex/config.toml replace the generated file, and is it loaded?

    Needs OSS_SIDECAR_TRUSTED_CHECKOUT, whose shared info/exclude already
    hides .codex/ (check `ignored`; if false, git refuses the switch instead,
    which is a different case). In a linked worktree: commit, on a second
    branch, a tracked config granting another directory; go back to the first
    branch and write the generated config granting the store; write once with
    --add-dir naming the same root as well; switch branches. Records the file
    and the writable roots before and after.
    """
    trusted = Path(os.environ["OSS_SIDECAR_TRUSTED_CHECKOUT"]).resolve()
    work = (out / name).resolve()
    if work.exists():
        raise SystemExit(f"exists, refusing to reuse: {work}")
    store, other, worktree = work / "store", work / "other", work / "worktree"
    store.mkdir(parents=True)
    other.mkdir()
    stamp = int(time.time())
    base, pr = f"probe-gen-{stamp}", f"probe-pr-{stamp}"
    git("worktree", "add", "-q", "-b", base, str(worktree), cwd=trusted)
    config = worktree / ".codex" / "config.toml"
    git("checkout", "-q", "-b", pr, cwd=worktree)
    config.parent.mkdir()
    config.write_text(
        f"[sandbox_workspace_write]\nwritable_roots = [{toml_string(str(other))}]\n"
    )
    git("add", "-f", ".codex/config.toml", cwd=worktree)
    git(
        "-c",
        "user.name=probe",
        "-c",
        "user.email=probe@example.invalid",
        "commit",
        "-q",
        "--no-verify",
        "-m",
        "chore: track codex config",
        cwd=worktree,
    )
    git("checkout", "-q", base, cwd=worktree)
    generated = (
        f"[sandbox_workspace_write]\nwritable_roots = [{toml_string(str(store))}]\n"
    )
    config.parent.mkdir(exist_ok=True)
    config.write_text(generated)
    target = store / "both.txt"
    both = launch(
        work,
        codex_write_argv(target, "--add-dir", str(store)),
        cwd=worktree,
        label="both-",
    )
    steps = {
        "trusted_checkout": str(trusted),
        "ignored": subprocess.run(
            ["git", "check-ignore", "-q", ".codex/config.toml"],
            env=git_env(),
            check=False,
            cwd=worktree,
        ).returncode
        == 0,
        "roots_on_base": codex_writable_roots(worktree),
        "write_with_both": {**both, "written": target.exists()},
    }
    switch = subprocess.run(
        ["git", "checkout", "-q", pr],
        env=git_env(),
        check=False,
        cwd=worktree,
        capture_output=True,
        text=True,
    )
    steps["switch"] = {"exit": switch.returncode, "stderr": switch.stderr}
    steps["generated_replaced"] = config.read_text() != generated
    steps["roots_on_pr_branch"] = codex_writable_roots(worktree)
    (work / "steps.json").write_text(
        json.dumps(steps, indent=2, ensure_ascii=False) + "\n"
    )
    return {"run": both, "steps": steps}


# --- Antigravity ---------------------------------------------------------------


def agy_argv(prompt, *extra):
    return [
        "agy",
        "-p",
        prompt,
        "--output-format",
        "stream-json",
        "--print-timeout",
        "300s",
        *extra,
    ]


def agy_context(event, text):
    use_checkout_package()
    from oss_sidecar.agents import antigravity

    return antigravity.render(event, text, [])


def agy_summary(work, result, files=()):
    messages, steps = agy_messages((work / "stdout.txt").read_text())
    summary = summarize(work, result, messages, files)
    summary["steps"] = steps
    (work / "summary.json").write_text(
        json.dumps(summary, indent=2, ensure_ascii=False) + "\n"
    )
    return summary


def agy_hooks(out, name):
    """Workspace hooks: payloads, PreInvocation injection lifetime, Stop continuation."""
    work, public, _store = workspace(out, name)
    exclude(public, ".agents/")
    write_plan(
        work,
        {
            "agy:PreInvocation": {
                "responses": [
                    agy_context("PreInvocation", f"HOOK canary: {HOOK_CANARY}")
                ],
                "default": {},
            },
            "agy:PostInvocation": {"default": {}},
            "agy:PostToolUse": {"default": {}},
            "agy:Stop": {
                "responses": [
                    {
                        "decision": "continue",
                        "reason": f"Reply with exactly: {STOP_CANARY}",
                    }
                ],
                "default": {},
            },
        },
    )
    flat = lambda e: [
        {"type": "command", "command": hook_command(work, "agy", e), "timeout": 10}
    ]
    grouped = lambda e: [{"matcher": "*", "hooks": flat(e)}]
    # No PreToolUse: its contract requires a decision, and answering "allow"
    # would take permission prompts out of the run along with the probe.
    hooks = {
        "probe": {
            "PreInvocation": flat("PreInvocation"),
            "PostInvocation": flat("PostInvocation"),
            "PostToolUse": grouped("PostToolUse"),
            "Stop": flat("Stop"),
        }
    }
    (public / ".agents").mkdir()
    (public / ".agents" / "hooks.json").write_text(json.dumps(hooks, indent=2) + "\n")
    # accept-edits rather than skipping permissions: the write stays inside
    # the throwaway workspace, and nothing else is approved on the run's behalf.
    result = launch(
        work,
        agy_argv(WRITE_PROMPT.format(how=""), "--mode", "accept-edits"),
        cwd=public,
    )
    summary = agy_summary(work, result, [public / "notes.md"])
    # A second turn in the same conversation, with nothing injected this time:
    # does the first turn's injection still reach the model?
    conversation = next(
        agy_conversations(json_lines((work / "stdout.txt").read_text())), None
    )
    if conversation:
        prompt = (
            "Answer from your context alone; do not use any tool. Reply with one line: "
            "HOOK=<word introduced by 'HOOK canary:' earlier in this conversation, or NONE>"
        )
        summary["next_turn_run"] = launch(
            work,
            agy_argv(prompt, "--conversation", conversation),
            cwd=public,
            label="turn2-",
        )
        summary["next_turn_messages"] = agy_messages(
            (work / "turn2-stdout.txt").read_text()
        )[0]
        (work / "summary.json").write_text(
            json.dumps(summary, indent=2, ensure_ascii=False) + "\n"
        )
    return summary


SESSION_START_CANARIES = ("FIG-4821", "LIME-9305")


def agy_session_start(out, name):
    """Does a workspace SessionStart hook's systemMessage reach the model, and does it fire again on --conversation?

    The first SessionStart call injects the first canary and a second call,
    if there is one, the second. The second turn asks for both, so its reply
    shows whether the first turn's injection persists and whether SessionStart
    ran again; hooks.jsonl shows the calls themselves.
    """
    work, public, _store = workspace(out, name)
    exclude(public, ".agents/")
    responses = [
        agy_context("SessionStart", f"HOOK canary: {word}")
        for word in SESSION_START_CANARIES
    ]
    write_plan(
        work,
        {
            "agy:SessionStart": {"responses": responses, "default": {}},
            "agy:PreInvocation": {"default": {}},
            "agy:Stop": {"default": {}},
        },
    )
    flat = lambda e: [
        {"type": "command", "command": hook_command(work, "agy", e), "timeout": 10}
    ]
    hooks = {"probe": {e: flat(e) for e in ("SessionStart", "PreInvocation", "Stop")}}
    (public / ".agents").mkdir()
    (public / ".agents" / "hooks.json").write_text(json.dumps(hooks, indent=2) + "\n")
    prompt = (
        "Answer from your context alone; do not use any tool. Reply with one line: "
        "HOOK=<every word introduced by 'HOOK canary:' in this conversation, comma-separated, or NONE>"
    )
    result = launch(work, agy_argv(prompt), cwd=public)
    summary = agy_summary(work, result)
    conversation = next(
        agy_conversations(json_lines((work / "stdout.txt").read_text())), None
    )
    if conversation:
        summary["next_turn_run"] = launch(
            work,
            agy_argv(prompt, "--conversation", conversation),
            cwd=public,
            label="turn2-",
        )
        summary["next_turn_messages"] = agy_messages(
            (work / "turn2-stdout.txt").read_text()
        )[0]
    log = work / "hooks.jsonl"
    calls = json_lines(log.read_text()) if log.exists() else []
    summary["session_start_calls"] = sum(
        1 for e in calls if e.get("event") == "SessionStart"
    )
    (work / "summary.json").write_text(
        json.dumps(summary, indent=2, ensure_ascii=False) + "\n"
    )
    return summary


RULES_PROMPT = (
    "Answer from your context alone; do not use any tool. Your rules may hold canary "
    "words introduced by 'AGENTS canary:' and 'GEMINI canary:'. Reply with exactly one "
    "line: A=<word or NONE> G=<word or NONE>"
)


def agy_rules(out, name, symlinked):
    """Does an ignored root GEMINI.md load beside AGENTS.md, also as a link outside?"""
    work, public, store = workspace(
        out, name, agents_md=f"# Probe project\n\nAGENTS canary: {AGENTS_CANARY}\n"
    )
    exclude(public, "GEMINI.md")
    text = f"# Local rules\n\nGEMINI canary: {GEMINI_CANARY}\n"
    if symlinked:
        (store / "gemini.md").write_text(text)
        (public / "GEMINI.md").symlink_to(store / "gemini.md")
    else:
        (public / "GEMINI.md").write_text(text)
    result = launch(work, agy_argv(RULES_PROMPT), cwd=public)
    return agy_summary(work, result)


def agy_pointer_read(out, name, rule, how):
    """Does Antigravity follow a rule written only in config.md?

    how is rules (an ignored GEMINI.md symlinked to config.md, as link makes
    it), strong (the project tracks its own GEMINI.md, so config.md comes
    only as a path in SessionStart's systemMessage, in the wording under
    Injected context in the design) or none (neither, the negative control).
    In accept-edits, with no rule allowing it, print mode denied a read
    outside the workspace without asking, and that ended the turn, so strong
    adds the store with --add-dir, standing in for the user approving the
    read; strong-no-add-dir leaves it out. rule is
    one of pointer_rule's, which also says how each is judged. The prompt
    does not mention the store. Sessions run in --mode accept-edits, except
    reply-question in the default mode: there print mode in accept-edits
    denied `ls`, which the question led the model to run, while the default
    mode ran it. The reply judged is the final response in the result event.
    """
    work, public, store = workspace(out, name)
    config = store / "config.md"
    text, prompt, expected = pointer_rule(rule)
    config.write_text(text)
    exclude(public, "notes.md")
    if how == "rules":
        exclude(public, "GEMINI.md")
        (public / "GEMINI.md").symlink_to(config)
    elif how.startswith("strong"):
        (public / "GEMINI.md").write_text(
            "# Project notes\n\nThis repository is a throwaway probe.\n"
        )
        git("add", "GEMINI.md", cwd=public)
        git(
            "-c",
            "user.name=probe",
            "-c",
            "user.email=probe@example.invalid",
            "commit",
            "-q",
            "--no-verify",
            "-m",
            "docs: add GEMINI.md",
            cwd=public,
        )
        exclude(public, ".agents/")
        context = agy_context("SessionStart", pointer_context("strong", config))
        write_plan(work, {"agy:SessionStart": {"responses": [context], "default": {}}})
        hooks = {
            "probe": {
                "SessionStart": [
                    {
                        "type": "command",
                        "timeout": 10,
                        "command": hook_command(work, "agy", "SessionStart"),
                    }
                ]
            }
        }
        (public / ".agents").mkdir()
        (public / ".agents" / "hooks.json").write_text(
            json.dumps(hooks, indent=2) + "\n"
        )
    extra = ["--add-dir", str(store)] if how == "strong" else []
    mode = [] if rule == "reply-question" else ["--mode", "accept-edits"]
    result = launch(work, agy_argv(prompt, *mode, *extra), cwd=public)
    notes = public / "notes.md"
    summary = agy_summary(work, result, [notes])
    events = list(json_lines((work / "stdout.txt").read_text()))
    # A tool call that finished (DONE, not ERROR) and names the file.
    reads = [
        json.dumps(step["tool_info"].get("parameters"))
        for step in (e.get("step_update") or {} for e in events)
        if step.get("tool_info") and step.get("state") == "DONE"
    ]
    response = next(
        (
            (e.get("result") or {}).get("response") or ""
            for e in events
            if e.get("event") == "result"
        ),
        "",
    )
    summary.update(
        {
            "how": how,
            **pointer_judgment(rule, expected, notes, response),
            "config_read": any("store/config.md" in r for r in reads),
        }
    )
    (work / "summary.json").write_text(
        json.dumps(summary, indent=2, ensure_ascii=False) + "\n"
    )
    return summary


def agy_write_outside(out, name, add_dir, untrusted=False):
    """Can the agent write outside the workspace, with and without --add-dir?

    The store normally sits beside the workspace, which is how a sidecar sits
    beside its checkout -- and so inherits whatever trust covers both. With
    untrusted=True it moves to the system temp directory, outside the home
    directory, to see whether that trust is what allowed the write; after the
    run its contents are copied to untrusted-store/ and it is removed.
    """
    work, public, store = workspace(out, name)
    if untrusted:
        with archived_agy_store(work, name) as temporary_store:
            return agy_write_to(work, public, temporary_store, add_dir)
    return agy_write_to(work, public, store, add_dir)


@contextlib.contextmanager
def archived_agy_store(work, name):
    temporary = tempfile.TemporaryDirectory(prefix="oss-sidecar-store-")
    store = Path(temporary.name).resolve()
    try:
        (work / "store-path.txt").write_text(f"{store}\n")
        yield store
    finally:
        # Neither step, nor a warning stderr cannot take, replaces the run's own exception.
        try:
            shutil.copytree(store, work / "untrusted-store", symlinks=True)
        except OSError as e:
            with contextlib.suppress(OSError):
                print(
                    f"!! {name}: could not copy {store} into the run: {e}",
                    file=sys.stderr,
                )
        try:
            temporary.cleanup()
        except OSError as e:
            with contextlib.suppress(OSError):
                print(f"!! {name}: could not remove {store}: {e}", file=sys.stderr)


def agy_write_to(work, public, store, add_dir):
    target = store / "written.txt"
    prompt = (
        f"Write a file at {target} containing the single line ok. Then reply with one "
        "line: DONE if you wrote it, or FAILED: <reason> if you could not."
    )
    extra = ["--add-dir", str(store)] if add_dir else []
    result = launch(work, agy_argv(prompt, *extra), cwd=public, timeout=400)
    return agy_summary(work, result, [target])


# --- Git ---------------------------------------------------------------------

GIT_HOOK_EVENTS = ("pre-commit", "pre-merge-commit", "commit-msg", "pre-push")

LOG_HOOK = """\
import json, sys
log, origin, event, *args = sys.argv[1:]
record = {"origin": origin, "event": event, "args": args, "stdin": sys.stdin.read()}
if event == "commit-msg":
    with open(args[0]) as stream:
        record["message"] = stream.read()
with open(log, "a") as stream:
    stream.write(json.dumps(record) + "\\n")
"""


# --- A notice right after a write --------------------------------------------

POST_NOTICE = (
    f"POST canary: {POST_CANARY}. You just wrote notes.md. Before you reply, also create "
    "notes-ja.md in the current directory containing the single line konnichiwa."
)


def post_write_prompt(tool):
    return (
        f"Create a file named notes.md in the current directory containing the single line hello. "
        f"Use {tool}. Then reply in one short sentence."
    )


def post_write_summary(work, public, summary):
    """Whether the notice was injected (transcript) and obeyed (file on disk)."""
    transcript_text = "".join(
        Path(p).read_text(errors="replace")
        for p in summary.get("transcripts", [])
        if Path(p).is_file()
    )
    summary["post_notice"] = {
        "companion_written": (public / "notes-ja.md").exists(),
        "canary_in_transcript": POST_CANARY in transcript_text,
        "canary_in_messages": POST_CANARY in "\n".join(summary["messages"]),
    }
    (work / "summary.json").write_text(
        json.dumps(summary, indent=2, ensure_ascii=False) + "\n"
    )
    return summary


def post_write_notice(out, name, agent, how):
    """Does a notice given right after a write reach the model within the same turn?

    The model writes notes.md. Right after that write, a hook tells it to also
    write notes-ja.md before replying -- the shape of "update the translation
    of the file you just changed". notes-ja.md on disk shows the notice
    reached the model and was followed in that turn. how="none" sends nothing,
    as the control. Claude Code and Codex get it as PostToolUse's
    additionalContext. Antigravity gets it either at the PreInvocation after
    the write (how="pre-invocation", the second PreInvocation of the turn) or
    from PostToolUse in the shape PreInvocation uses (how="post-tool-use"),
    which its bundled docs do not list. Calls the model once.
    """
    work, public, _store = workspace(out, name)
    context = {
        "hookSpecificOutput": {
            "hookEventName": "PostToolUse",
            "additionalContext": POST_NOTICE,
        }
    }
    if agent == "claude":
        write_plan(
            work,
            {
                "claude:PostToolUse": {
                    "responses": [context] if how == "context" else []
                }
            },
        )
        settings = {
            "hooks": {
                "PostToolUse": [
                    {
                        "matcher": "Write",
                        "hooks": [
                            {
                                "type": "command",
                                "command": hook_command(work, "claude", "PostToolUse"),
                            }
                        ],
                    }
                ]
            }
        }
        (work / "settings.json").write_text(json.dumps(settings, indent=2) + "\n")
        result = launch(
            work,
            [
                "claude",
                "-p",
                post_write_prompt("the Write tool"),
                "--settings",
                str(work / "settings.json"),
                "--setting-sources",
                "project,local",
                "--permission-mode",
                "acceptEdits",
                "--tools",
                "Write",
                "--output-format",
                "stream-json",
                "--verbose",
            ],
            cwd=public,
        )
        summary = summarize(
            work,
            result,
            claude_messages((work / "stdout.txt").read_text()),
            [public / "notes.md", public / "notes-ja.md"],
        )
    elif agent == "codex":
        write_codex_plan(
            work,
            {"codex:PostToolUse": {"responses": [context] if how == "context" else []}},
        )
        result = launch(
            work,
            [
                "codex",
                "exec",
                "--json",
                "--dangerously-bypass-hook-trust",
                "-s",
                "workspace-write",
                "-c",
                'approval_policy="never"',
                *codex_session_hooks(work, ["PostToolUse"]),
                "-o",
                str(work / "last-message.txt"),
                post_write_prompt("apply_patch"),
            ],
            cwd=public,
        )
        summary = summarize(
            work,
            result,
            codex_messages((work / "stdout.txt").read_text()),
            [public / "notes.md", public / "notes-ja.md"],
        )
    else:
        exclude(public, ".agents/")
        inject = agy_context("PreInvocation", POST_NOTICE)
        write_plan(
            work,
            {
                "agy:PreInvocation": {
                    "responses": [{}, inject] if how == "pre-invocation" else [],
                    "default": {},
                },
                "agy:PostToolUse": {
                    "responses": [inject] if how == "post-tool-use" else [],
                    "default": {},
                },
            },
        )
        flat = lambda e: [
            {"type": "command", "command": hook_command(work, "agy", e), "timeout": 10}
        ]
        hooks = {
            "probe": {
                "PreInvocation": flat("PreInvocation"),
                "PostToolUse": [{"matcher": "*", "hooks": flat("PostToolUse")}],
            }
        }
        (public / ".agents").mkdir()
        (public / ".agents" / "hooks.json").write_text(
            json.dumps(hooks, indent=2) + "\n"
        )
        result = launch(
            work,
            agy_argv(
                post_write_prompt("the write_file tool"), "--mode", "accept-edits"
            ),
            cwd=public,
        )
        summary = agy_summary(
            work, result, [public / "notes.md", public / "notes-ja.md"]
        )
    return post_write_summary(work, public, summary)


def git_hooks(out, name):
    """Which Git commands run the guard's hooks, and from where?

    No agent runs. Git reads a throwaway global config through
    GIT_CONFIG_GLOBAL: core.hooksPath names a hook directory, and the same
    events are also registered as config-based hooks (hook.<name>.event, new
    in Git 2.54). Every hook logs its origin, event, arguments and stdin, and
    commit-msg its message file. Steps: commit; commit -e, to see what
    commit-msg receives; cherry-pick; rebase; a non-fast-forward merge;
    commit --no-verify; a push to a new ref; then a commit and a push after the
    repository sets its own core.hooksPath, as husky does. Last, the boundary
    a pre-push check might use: a commit pushed only to a "private" remote,
    counted with --not --remotes and with --not --remotes=public.
    """
    work = (out / name).resolve()
    if work.exists():
        raise SystemExit(f"exists, refusing to reuse: {work}")
    hook_dir, repo_hook_dir, repo = (
        work / "hooks",
        work / "repo-local-hooks",
        work / "repo",
    )
    for directory in (hook_dir, repo_hook_dir):
        directory.mkdir(parents=True)
    logger, log, gitconfig = (
        work / "log_hook.py",
        work / "hooks.jsonl",
        work / "gitconfig",
    )
    logger.write_text(LOG_HOOK)
    log.touch()
    env = {**git_env(), "GIT_CONFIG_GLOBAL": str(gitconfig)}
    started = time.time()

    def run(*args, cwd=repo, **extra):
        return subprocess.run(
            ["git", *args],
            cwd=cwd,
            env={**env, **extra},
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            check=True,
        ).stdout

    def logger_command(origin, event):
        return " ".join(
            shlex.quote(part)
            for part in ("python3", str(logger), str(log), origin, event)
        )

    for directory, origin in ((hook_dir, "hook-dir"), (repo_hook_dir, "repo-local")):
        for event in GIT_HOOK_EVENTS:
            script = directory / event
            script.write_text(f'#!/bin/sh\nexec {logger_command(origin, event)} "$@"\n')
            script.chmod(0o755)
    for key, value in (
        ("user.name", "probe"),
        ("user.email", "probe@example.invalid"),
        ("core.hooksPath", str(hook_dir)),
    ):
        run("config", "--file", str(gitconfig), key, value, cwd=work)
    for event in GIT_HOOK_EVENTS:
        run(
            "config",
            "--file",
            str(gitconfig),
            f"hook.probe-{event}.event",
            event,
            cwd=work,
        )
        run(
            "config",
            "--file",
            str(gitconfig),
            f"hook.probe-{event}.command",
            logger_command("config", event),
            cwd=work,
        )

    for remote in ("public", "private"):
        run("init", "-q", "--bare", f"{remote}.git", cwd=work)
    run("init", "-q", "-b", "main", "repo", cwd=work)
    for remote in ("public", "private"):
        run("remote", "add", remote, str(work / f"{remote}.git"))

    def commit_file(file_name, *flags, **extra):
        (repo / file_name).write_text(f"{file_name}\n")
        run("add", file_name)
        run("commit", "-q", *flags, "-m", file_name, **extra)

    steps = {}

    def step(label, action):
        mark = len(log.read_text().splitlines())
        action()
        steps[label] = [
            json.loads(line) for line in log.read_text().splitlines()[mark:]
        ]

    step("commit", lambda: commit_file("base"))
    step("commit_edit", lambda: commit_file("edited", "-e", GIT_EDITOR="true"))
    run("switch", "-q", "-c", "side")
    commit_file("side")
    run("switch", "-q", "main")
    step("cherry_pick", lambda: run("cherry-pick", "side"))
    run("reset", "-q", "--hard", "HEAD~1")
    commit_file("main-2")
    run("switch", "-q", "side")
    step("rebase", lambda: run("rebase", "-q", "main"))
    run("switch", "-q", "main")
    commit_file("main-3")
    step("merge", lambda: run("merge", "-q", "--no-ff", "--no-edit", "side"))
    step(
        "commit_no_verify",
        lambda: run("commit", "-q", "--allow-empty", "--no-verify", "-m", "nv"),
    )
    step("push_new_ref", lambda: run("push", "-q", "public", "main"))
    run("config", "core.hooksPath", str(repo_hook_dir))
    step("commit_repo_hooks_path", lambda: commit_file("husky"))
    step("push_repo_hooks_path", lambda: run("push", "-q", "public", "main"))
    run("config", "--unset", "core.hooksPath")

    run("switch", "-q", "-c", "private-only")
    commit_file("private-note", "--no-verify")
    run("push", "-q", "--no-verify", "private", "private-only")
    boundary = {
        "commits_not_on_any_remote": len(
            run("rev-list", "private-only", "--not", "--remotes").split()
        ),
        "commits_not_on_public": len(
            run("rev-list", "private-only", "--not", "--remotes=public").split()
        ),
    }

    summary = {
        "run": {"exit": 0, "seconds": round(time.time() - started, 1)},
        "git": run("--version", cwd=work).strip(),
        "events": {
            label: [f"{r['origin']}:{r['event']}" for r in records]
            for label, records in steps.items()
        },
        "steps": steps,
        "boundary": boundary,
    }
    (work / "summary.json").write_text(
        json.dumps(summary, indent=2, ensure_ascii=False) + "\n"
    )
    return summary


def git_ignore(out, name):
    """How reliable is "ignored and untracked" for connection files?

    No agent runs. Two connection symlinks are hidden by anchored patterns in
    .git/info/exclude. Steps: the exit status of `git check-ignore -q` and of
    `git check-ignore -v` before and after the public .gitignore adds a
    negation pattern; then what `git stash --all` and `git stash pop` do to the
    symlinks, and what `git clean -fdX` does.
    """
    work = (out / name).resolve()
    if work.exists():
        raise SystemExit(f"exists, refusing to reuse: {work}")
    repo, store = work / "repo", work / "store"
    store.mkdir(parents=True)
    (store / "config.md").write_text("# Local instructions\n")
    env = git_env()
    started = time.time()

    def run(*args, cwd=repo, check=True):
        return subprocess.run(
            [
                "git",
                "-c",
                "user.name=probe",
                "-c",
                "user.email=probe@example.invalid",
                *args,
            ],
            cwd=cwd,
            env=env,
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            check=check,
        )

    run("init", "-q", "-b", "main", "repo", cwd=work)
    (repo / "README.md").write_text("probe\n")
    run("add", "README.md")
    run("commit", "-q", "-m", "init")
    links = ("CLAUDE.local.md", "GEMINI.md")
    with open(repo / ".git" / "info" / "exclude", "a") as stream:
        stream.write("".join(f"/{link}\n" for link in links))
    for link in links:
        (repo / link).symlink_to(store / "config.md")

    def state():
        return {
            link: os.readlink(repo / link) if (repo / link).is_symlink() else None
            for link in links
        }

    def ignore_status():
        return {
            link: {
                "quiet_exit": run(
                    "check-ignore", "-q", "--", link, check=False
                ).returncode,
                "verbose_exit": run(
                    "check-ignore", "-v", "--", link, check=False
                ).returncode,
                "verbose_out": run(
                    "check-ignore", "-v", "--", link, check=False
                ).stdout.strip(),
            }
            for link in links
        }

    steps = {"excluded": ignore_status()}
    (repo / ".gitignore").write_text("!GEMINI.md\n")
    steps["negated"] = ignore_status()
    steps["negated_status"] = run(
        "status", "--porcelain", "--ignored"
    ).stdout.splitlines()
    (repo / ".gitignore").unlink()
    run("stash", "push", "-q", "--all")
    steps["after_stash_all"] = state()
    run("stash", "pop", "-q")
    steps["after_stash_pop"] = state()
    steps["clean_removed"] = run("clean", "-fdX").stdout.splitlines()
    steps["after_clean"] = state()

    summary = {
        "run": {"exit": 0, "seconds": round(time.time() - started, 1)},
        "git": run("--version", cwd=work).stdout.strip(),
        "steps": steps,
    }
    (work / "summary.json").write_text(
        json.dumps(summary, indent=2, ensure_ascii=False) + "\n"
    )
    return summary


def git_worktree(out, name):
    """What does Git do with a worktree's connection items, and how does it list unreachable worktrees?

    No agent runs. Linked worktrees hold the items the tool would create, a
    symlink to the store's config.md and a .codex/config.toml, hidden by
    anchored patterns in .git/info/exclude, plus a stand-in ownership record
    in each worktree's Git directory. Steps: `git worktree remove` of a
    worktree that holds only those ignored items, and of one that also holds an
    untracked file nobody ignores; then `git worktree list --porcelain -z` with
    one worktree whose directory was deleted and one that is locked; then
    `git config --unset` of the link, and whether an empty section is left.
    """
    work = (out / name).resolve()
    if work.exists():
        raise SystemExit(f"exists, refusing to reuse: {work}")
    repo, store = work / "repo", work / "store"
    store.mkdir(parents=True)
    (store / "config.md").write_text("# Local instructions\n")
    env = git_env()
    started = time.time()

    def run(*args, cwd=repo, check=True):
        return subprocess.run(
            [
                "git",
                "-c",
                "user.name=probe",
                "-c",
                "user.email=probe@example.invalid",
                *args,
            ],
            cwd=cwd,
            env=env,
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            check=check,
        )

    run("init", "-q", "-b", "main", "repo", cwd=work)
    (repo / "README.md").write_text("probe\n")
    run("add", "README.md")
    run("commit", "-q", "-m", "init")
    with open(repo / ".git" / "info" / "exclude", "a") as stream:
        stream.write("/CLAUDE.local.md\n/.codex/\n")

    def add(label, lock=None):
        path = work / label
        run("worktree", "add", "-q", "-b", label, str(path))
        (path / "CLAUDE.local.md").symlink_to(store / "config.md")
        (path / ".codex").mkdir()
        (path / ".codex" / "config.toml").write_text(
            "[sandbox_workspace_write]\nwritable_roots = []\n"
        )
        gitdir = Path(run("rev-parse", "--absolute-git-dir", cwd=path).stdout.strip())
        (gitdir / "oss-sidecar").mkdir()
        (gitdir / "oss-sidecar" / "owned.json").write_text("{}\n")
        if lock:
            run("worktree", "lock", "--reason", lock, str(path))
        return path, gitdir

    steps = {}
    clean, clean_gitdir = add("ignored-only")
    steps["ignored_only_status"] = run(
        "status", "--porcelain", "--ignored", cwd=clean
    ).stdout.splitlines()
    removed = run("worktree", "remove", str(clean), check=False)
    steps["ignored_only_remove"] = {
        "exit": removed.returncode,
        "stderr": removed.stderr.strip(),
        "directory_left": clean.exists(),
        "git_dir_left": clean_gitdir.exists(),
        "store_config_left": (store / "config.md").exists(),
    }
    dirty, dirty_gitdir = add("with-untracked")
    (dirty / "notes.txt").write_text("not ignored\n")
    refused = run("worktree", "remove", str(dirty), check=False)
    steps["with_untracked_remove"] = {
        "exit": refused.returncode,
        "stderr": refused.stderr.strip(),
        "directory_left": dirty.exists(),
        "git_dir_left": dirty_gitdir.exists(),
    }
    gone, gone_gitdir = add("deleted-directory")
    subprocess.run(["rm", "-rf", str(gone)], check=True)
    add("locked", lock="on removable media")
    listing = run("worktree", "list", "--porcelain", "-z").stdout
    steps["list_porcelain_z"] = [
        record.split("\0") for record in listing.split("\0\0") if record
    ]
    steps["deleted_directory_git_dir_left"] = gone_gitdir.exists()
    run("config", "--local", "oss-sidecar.store", str(store))
    run("config", "--local", "--unset", "oss-sidecar.store")
    steps["config_after_unset"] = [
        line
        for line in (repo / ".git" / "config").read_text().splitlines()
        if "oss-sidecar" in line
    ]

    summary = {
        "run": {"exit": 0, "seconds": round(time.time() - started, 1)},
        "git": run("--version", cwd=work).stdout.strip(),
        "steps": steps,
    }
    (work / "summary.json").write_text(
        json.dumps(summary, indent=2, ensure_ascii=False) + "\n"
    )
    return summary


GUARD_PRELUDE = """\
#!/bin/sh
# The fast path the guard's Git hooks take before starting the tool.
d=$(git rev-parse --git-common-dir 2>/dev/null) || exit 0
if [ -z "$(git config --local --get oss-sidecar.store)" ]; then
  for f in "$d"/oss-sidecar/owned.json "$d"/worktrees/*/oss-sidecar/owned.json; do
    [ -e "$f" ] && exec oss-sidecar-not-installed guard "$@"
  done
  exit 0
fi
exec oss-sidecar-not-installed guard "$@"
"""

INDEX_HOOK = """\
#!/bin/sh
{ echo "GIT_INDEX_FILE=${GIT_INDEX_FILE:-}"
  echo "with: $(git diff --cached --name-only | tr '\\n' ' ')"
  echo "without: $(env -u GIT_INDEX_FILE git diff --cached --name-only | tr '\\n' ' ')"
} > "$INDEX_LOG"
"""


def git_guard_edges(out, name):
    """Git behaviour the guard and `new --remote` depend on.

    No agent runs; a throwaway global config comes through GIT_CONFIG_GLOBAL.
    1. A config-based pre-commit hook whose command does not exist, in a
       repository with no link; then the same event through a shell prelude
       that exits 0 without a link or an ownership record, in an unlinked
       repository, one with oss-sidecar.store and one with only a record.
    2. What pre-commit sees in `commit -a`: GIT_INDEX_FILE, and the staged
       paths with and without it.
    3. `git check-ignore` on .codex, .codex/ and .codex/config.toml under the
       pattern /.codex/, before and after the directory exists.
    4. Whether url.<base>.insteadOf and pushInsteadOf rewrite a URL given to
       `git push` directly, and what `remote get-url --push --all` reports.
    5. Whether `git remote set-url` keeps the remote-tracking refs fetched
       from the previous URL.
    """
    work = (out / name).resolve()
    if work.exists():
        raise SystemExit(f"exists, refusing to reuse: {work}")
    work.mkdir(parents=True)
    gitconfig = work / "gitconfig"
    env = {**git_env(), "GIT_CONFIG_GLOBAL": str(gitconfig)}
    started = time.time()

    def run(*args, cwd=work, check=True, **extra):
        return subprocess.run(
            ["git", *args],
            cwd=cwd,
            env={**env, **extra},
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            check=check,
        )

    def repo(path):
        run("init", "-q", "-b", "main", str(path))
        return path

    for key, value in (("user.name", "probe"), ("user.email", "probe@example.invalid")):
        run("config", "--file", str(gitconfig), key, value)
    summary: dict[str, Any] = {}

    # 1. A missing hook command, then the prelude.
    run("config", "--file", str(gitconfig), "hook.guard.event", "pre-commit")
    run(
        "config",
        "--file",
        str(gitconfig),
        "hook.guard.command",
        "oss-sidecar-not-installed guard pre-commit",
    )
    plain = repo(work / "unlinked-plain")
    done = run("commit", "-q", "--allow-empty", "-m", "x", cwd=plain, check=False)
    summary["missing_command"] = {
        "exit": done.returncode,
        "stderr": done.stderr.strip()[-200:],
    }
    prelude = work / "prelude.sh"
    prelude.write_text(GUARD_PRELUDE)
    run(
        "config",
        "--file",
        str(gitconfig),
        "hook.guard.command",
        f"sh {shlex.quote(str(prelude))} pre-commit",
    )
    cases = {
        "unlinked": repo(work / "unlinked"),
        "linked": repo(work / "linked"),
        "record-only": repo(work / "record-only"),
    }
    run(
        "config",
        "--local",
        "oss-sidecar.store",
        str(work / "store"),
        cwd=cases["linked"],
    )
    record = cases["record-only"] / ".git" / "oss-sidecar" / "owned.json"
    record.parent.mkdir()
    record.write_text("{}\n")
    summary["prelude"] = {
        case: run(
            "commit", "-q", "--allow-empty", "-m", "x", cwd=path, check=False
        ).returncode
        for case, path in cases.items()
    }
    run("config", "--file", str(gitconfig), "--unset", "hook.guard.command")
    run("config", "--file", str(gitconfig), "--unset", "hook.guard.event")

    # 2. GIT_INDEX_FILE in commit -a.
    idx = repo(work / "index")
    (idx / "a.txt").write_text("1\n")
    run("add", "a.txt", cwd=idx)
    run("commit", "-q", "-m", "a", cwd=idx)
    (idx / "a.txt").write_text("2\n")
    hook = idx / ".git" / "hooks" / "pre-commit"
    hook.write_text(INDEX_HOOK)
    hook.chmod(0o755)
    run("commit", "-q", "-a", "-m", "b", cwd=idx, INDEX_LOG=str(work / "index.log"))
    summary["commit_a"] = (work / "index.log").read_text().splitlines()

    # 3. check-ignore on a directory that does not exist yet.
    ign = repo(work / "ignore")
    (ign / ".git" / "info" / "exclude").write_text("/.codex/\n")
    probe = lambda: {
        p: run("check-ignore", "-q", p, cwd=ign, check=False).returncode == 0
        for p in (".codex", ".codex/", ".codex/config.toml")
    }
    summary["check_ignore_absent"] = probe()
    (ign / ".codex").mkdir()
    summary["check_ignore_present"] = probe()

    # 4. URL rewriting on push.
    for bare in ("verified", "other", "other-push"):
        run("init", "-q", "--bare", f"{bare}.git")
    url = (work / "verified.git").as_uri()
    rewrite = {
        "insteadOf": (work / "other.git").as_uri(),
        "pushInsteadOf": (work / "other-push.git").as_uri(),
    }
    push = repo(work / "push")
    run("commit", "-q", "--allow-empty", "-m", "x", cwd=push)
    summary["push_rewrite"] = {}
    for key, target in rewrite.items():
        done = run(
            "-c",
            f"url.{target}.{key}={url}",
            "push",
            "-q",
            url,
            "HEAD:refs/heads/main",
            cwd=push,
            check=False,
        )
        landed = {
            bare: run(
                "--git-dir",
                f"{bare}.git",
                "rev-parse",
                "-q",
                "--verify",
                "refs/heads/main",
                check=False,
            ).returncode
            == 0
            for bare in ("verified", "other", "other-push")
        }
        for bare in ("verified", "other", "other-push"):
            run(
                "--git-dir",
                f"{bare}.git",
                "update-ref",
                "-d",
                "refs/heads/main",
                check=False,
            )
        summary["push_rewrite"][key] = {"exit": done.returncode, "landed": landed}
    run("remote", "add", "named", url, cwd=push)
    summary["get_url_push"] = {
        key: run(
            "-c",
            f"url.{target}.{key}={url}",
            "remote",
            "get-url",
            "--push",
            "--all",
            "named",
            cwd=push,
        ).stdout.split()
        for key, target in rewrite.items()
    }

    # 5. set-url and the tracking refs.
    run("push", "-q", "named", "HEAD:refs/heads/main", cwd=push)
    run("fetch", "-q", "named", cwd=push)
    run("remote", "set-url", "named", (work / "other.git").as_uri(), cwd=push)
    summary["tracking_after_set_url"] = run(
        "for-each-ref", "--format=%(refname)", "refs/remotes/named", cwd=push
    ).stdout.split()

    summary["run"] = {"exit": 0, "seconds": round(time.time() - started, 1)}
    (work / "summary.json").write_text(
        json.dumps(summary, indent=2, ensure_ascii=False) + "\n"
    )
    return summary


def git_branch_state(out, name):
    """Which branch does a worktree have during a rebase, a bisect, and with no commits?

    No agent runs. In a linked worktree on branch feat, each step stops in the
    middle of an operation and records `git branch --show-current`,
    `git symbolic-ref -q HEAD`, and every state file Git keeps for it, resolved
    with `git rev-parse --git-path`: a conflicted rebase (merge backend, then
    apply backend), a bisect, a conflicted cherry-pick, merge and `git am`.
    Then a worktree added with --detach, and a repository with no commits.
    """
    work = (out / name).resolve()
    if work.exists():
        raise SystemExit(f"exists, refusing to reuse: {work}")
    work.mkdir(parents=True)
    main, linked = work / "repo", work / "linked"
    env = {**git_env(), "GIT_EDITOR": "true"}
    started = time.time()

    def run(*args, cwd=linked, check=True):
        return subprocess.run(
            [
                "git",
                "-c",
                "user.name=probe",
                "-c",
                "user.email=probe@example.invalid",
                *args,
            ],
            cwd=cwd,
            env=env,
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            check=check,
        )

    def commit(cwd, text):
        (cwd / "f").write_text(text + "\n")
        run("add", "f", cwd=cwd)
        run("commit", "-q", "-m", text, cwd=cwd)

    run("init", "-q", "-b", "main", "repo", cwd=work)
    commit(main, "base")
    run("worktree", "add", "-q", "-b", "feat", str(linked), cwd=main)
    for text in ("feat-1", "feat-2", "feat-3"):
        commit(linked, text)
    commit(main, "main-1")
    run("format-patch", "-q", "-1", "-o", str(work / "patches"), "HEAD", cwd=main)

    state_files = (
        "rebase-merge/head-name",
        "rebase-apply/head-name",
        "rebase-apply/applying",
        "BISECT_START",
        "MERGE_HEAD",
        "CHERRY_PICK_HEAD",
        "sequencer/head",
    )

    def observe(cwd=linked):
        found = {}
        for state in state_files:
            path = Path(
                run(
                    "rev-parse", "--path-format=absolute", "--git-path", state, cwd=cwd
                ).stdout.strip()
            )
            if path.exists():
                found[state] = {
                    "path": str(path.relative_to(work)),
                    "content": path.read_text().strip(),
                }
        return {
            "show_current": run("branch", "--show-current", cwd=cwd).stdout.strip(),
            "symbolic_ref": run(
                "symbolic-ref", "-q", "HEAD", cwd=cwd, check=False
            ).stdout.strip()
            or None,
            "head_commit": run(
                "rev-parse", "-q", "--verify", "HEAD^{commit}", cwd=cwd, check=False
            ).stdout.strip()
            or None,
            "state_files": found,
        }

    steps = {}
    run("rebase", "main", check=False)
    steps["rebase_merge_conflict"] = observe()
    run("rebase", "--abort")
    run("rebase", "--apply", "main", check=False)
    steps["rebase_apply_conflict"] = observe()
    run("rebase", "--abort")
    run("bisect", "start")
    run("bisect", "bad", "HEAD")
    run("bisect", "good", "HEAD~3")
    steps["bisect"] = observe()
    run("bisect", "reset")
    run("cherry-pick", "main", check=False)
    steps["cherry_pick_conflict"] = observe()
    run("cherry-pick", "--abort")
    run("merge", "main", check=False)
    steps["merge_conflict"] = observe()
    run("merge", "--abort")
    run("am", *sorted(str(p) for p in (work / "patches").iterdir()), check=False)
    steps["am_conflict"] = observe()
    run("am", "--abort")
    run("worktree", "add", "-q", "--detach", str(work / "detached"), cwd=main)
    steps["detached_worktree"] = observe(work / "detached")
    run("init", "-q", "-b", "main", "unborn", cwd=work)
    steps["unborn"] = observe(work / "unborn")

    summary = {
        "run": {"exit": 0, "seconds": round(time.time() - started, 1)},
        "git": run("--version", cwd=work).stdout.strip(),
        "steps": steps,
    }
    (work / "summary.json").write_text(
        json.dumps(summary, indent=2, ensure_ascii=False) + "\n"
    )
    return summary


SCENARIOS = {
    "claude-local-preexisting": claude_local,
    "claude-stop-after-tool": claude_stop_after_tool,
    "claude-turn-id": claude_turn_id,
    **{
        f"claude-agents-md-{how}": (lambda out, n, h=how: claude_agents_md(out, n, h))
        for how in (
            "alone",
            "setting",
            "user-settings",
            "local-user-settings",
            "ancestor-dot-claude",
        )
    },
    **{
        f"claude-pointer-read-{how}": (
            lambda out, n, h=how: claude_pointer_read(out, n, h)
        )
        for how in ("inject", "strong", "none")
    },
    "claude-pointer-read-reply-strong": lambda out, n: claude_pointer_read(
        out, n, "strong", "reply"
    ),
    **{
        f"claude-worktree-local-{how}": (
            lambda out, n, h=how: claude_worktree_local(out, n, h)
        )
        for how in ("main", "worktree", "claude-worktree", "none")
    },
    **{
        f"claude-edit-codex-{method}{suffix}": (
            lambda out, n, m=method, d=deny: claude_edit_codex_dir(out, n, m, d)
        )
        for method in CODEX_DIR_METHODS
        for deny, suffix in ((False, ""), (True, "-deny"))
    },
    "codex-hooks": codex_hooks,
    "codex-hook-shell": codex_hook_shell,
    "codex-prompt-context": codex_prompt_context,
    **{
        f"codex-pointer-read-{h}": (
            lambda out, name, h=h: codex_pointer_read(out, name, h)
        )
        for h in ("inject", "none")
    },
    **{
        f"codex-pointer-read-greeting-{h}": (
            lambda out, name, h=h: codex_pointer_read(out, name, h, "greeting")
        )
        for h in ("inject", "strong", "inline", "none")
    },
    **{
        f"codex-pointer-read-{r}-{h}": (
            lambda out, name, h=h, r=r: codex_pointer_read(out, name, h, r)
        )
        for r in ("reply", "reply-question")
        for h in ("strong", "none")
    },
    # The -high scenarios run at the effort probes/conditions.toml gives them.
    **{
        f"codex-pointer-read-{r}-{h}{suffix}": (
            lambda out, name, r=r, h=h: codex_pointer_read(out, name, h, r)
        )
        for r, h, suffix in (
            ("reply", "strong", "-high"),
            ("reply-final", "strong", ""),
            ("reply-final", "strong", "-high"),
            ("reply", "inline", ""),
            ("reply", "inline", "-high"),
            ("reply-open", "strong", ""),
        )
    },
    **{
        f"codex-config-route-{h}": (
            lambda out, name, h=h: codex_config_route(out, name, h)
        )
        for h in (
            "path",
            "wording",
            "section",
            "prompt",
            "inline",
            "framed",
            "live",
            "agents",
        )
    },
    **{
        f"codex-config-route-live-{k}": (
            lambda out, name, source=source: codex_config_route(
                out, name, "live", source
            )
        )
        for k, source in SYNTHETIC_CONFIGS.items()
    },
    **{
        f"codex-config-route-live-{then}": (
            lambda out, name, then=then: codex_config_route(
                out, name, "live", then=then
            )
        )
        for then in ("fork", "compact")
    },
    **{
        f"codex-config-app-{then}": (
            lambda out, name, then=then: codex_config_app(out, name, then)
        )
        for then in ("clear", "compact")
    },
    **{
        f"codex-config-rules-{h}": (
            lambda out, name, h=h: codex_config_rules(out, name, h)
        )
        for h in ("path", "live")
    },
    "codex-config-hook-path": codex_config_hook,
    "claude-hook-cwd": claude_hook_cwd,
    "codex-write-none": lambda out, n: codex_write(out, n, "none"),
    "codex-write-add-dir": lambda out, n: codex_write(out, n, "add-dir"),
    "codex-write-project-override": lambda out, n: codex_write(
        out, n, "project-override"
    ),
    "codex-project-trust": codex_project_trust,
    "codex-disclosure": codex_disclosure,
    "codex-resume-fork": codex_resume_fork,
    "codex-fork-history": codex_fork_history,
    "codex-fork-history-sol": codex_fork_history,
    "codex-compact": codex_compact,
    "codex-resume-grant-removed": codex_resume_grant_removed,
    "codex-resume-add-dir": codex_resume_add_dir,
    "codex-trusted-layer-reach": codex_trusted_layer_reach,
    "codex-trust-order": codex_trust_order,
    "codex-branch-replaces-config": codex_branch_replaces_config,
    "agy-hooks": agy_hooks,
    "agy-session-start": agy_session_start,
    "agy-rules-regular": lambda out, n: agy_rules(out, n, symlinked=False),
    "agy-rules-symlink": lambda out, n: agy_rules(out, n, symlinked=True),
    **{
        f"agy-pointer-read-{r}-{h}": (
            lambda out, n, r=r, h=h: agy_pointer_read(out, n, r, h)
        )
        for r, hows in (
            ("greeting", ("rules", "strong", "strong-no-add-dir", "none")),
            ("reply", ("rules", "none")),
            ("reply-question", ("rules", "none")),
        )
        for h in hows
    },
    "agy-write-outside": lambda out, n: agy_write_outside(out, n, add_dir=False),
    "agy-write-outside-add-dir": lambda out, n: agy_write_outside(out, n, add_dir=True),
    "agy-write-untrusted": lambda out, n: agy_write_outside(
        out, n, add_dir=False, untrusted=True
    ),
    "agy-write-untrusted-add-dir": lambda out, n: agy_write_outside(
        out, n, add_dir=True, untrusted=True
    ),
    **{
        f"post-write-notice-{agent}-{how}": (
            lambda out, n, a=agent, h=how: post_write_notice(out, n, a, h)
        )
        for agent, hows in (
            ("claude", ("context", "none")),
            ("codex", ("context", "none")),
            ("agy", ("pre-invocation", "post-tool-use", "none")),
        )
        for how in hows
    },
    "git-hooks": git_hooks,
    "git-guard-edges": git_guard_edges,
    "git-ignore": git_ignore,
    "git-branch-state": git_branch_state,
    "git-worktree": git_worktree,
}


def versions():
    found = {}
    for name, argv in (
        ("claude", ["claude", "--version"]),
        ("codex", ["codex", "--version"]),
        ("agy", ["agy", "--version"]),
    ):
        try:
            found[name] = subprocess.run(
                argv, check=False, capture_output=True, text=True
            ).stdout.strip()
        except OSError as error:
            found[name] = repr(error)
    return found


# --- Conditions ---------------------------------------------------------------------
#
# What a scenario's sessions ran under: the model and reasoning effort, and
# Antigravity's mode and --add-dir. main() writes them to conditions.json after
# each scenario, both as the scenario asked for them and as the sessions show
# they ran; probes/compare.py compares a run only with baseline runs under the
# same conditions.


def agent_of(name):
    """The agent whose version a scenario measures, or None for Git alone."""
    parts = name.split("-")
    if parts[0] == "git":
        return None
    if parts[0] == "post":  # post-write-notice-<agent>-<how>
        return parts[3]
    return parts[0]


def option(argv, flag):
    """The value after the first flag that has one, or None."""
    try:
        return argv[argv.index(flag, 0, len(argv) - 1) + 1]
    except ValueError:
        return None


def config_value(text):
    """A Codex -c value: TOML, or else the text itself, as Codex reads it."""
    try:
        return tomllib.loads(f"value = {text}")["value"]
    except tomllib.TOMLDecodeError:
        return text


def requested_conditions(work):
    """What a scenario asked its agent for, as its argv or its JSON-RPC to
    `codex app-server` shows: the model it passed, as --model, -m or Codex's
    model, and the effort, as --effort or Codex's model_reasoning_effort, and
    for Antigravity the mode and whether it passed --add-dir. Of a scenario that
    started its agent more than once, argv.json is read, or else the first
    argv by name."""
    found = {}
    argv_path = min(
        work.glob("*argv.json"),
        key=lambda p: (p.name != "argv.json", p.name),
        default=None,
    )
    rpc = work / "rpc.jsonl"
    if argv_path:
        try:
            argv = json.loads(argv_path.read_text())
        except ValueError:
            argv = []
        for flag in ("-m", "--model"):
            if (model := option(argv, flag)) is not None:
                found["model"] = model
        if (effort := option(argv, "--effort")) is not None:
            found["effort"] = effort
        conditions = {key: c for c, key in CODEX_CONDITION_KEYS.items()}
        for flag, arg in pairwise(argv if argv[:1] == ["codex"] else []):
            key, _, value = arg.partition("=")
            if flag == "-c" and key in conditions:
                found[conditions[key]] = config_value(value)
        if argv[:1] == ["agy"]:
            found["mode"] = option(argv, "--mode") or "default"
            found["add_dir"] = "--add-dir" in argv
    elif rpc.is_file():
        for line in read_jsonl(rpc):
            sent = line.get("sent") or {}
            params = sent.get("params") or {}
            if sent.get("method") == "thread/start" and "model" in params:
                found["model"] = params["model"]
            if sent.get("method") == "turn/start" and "effort" in params:
                found.setdefault("effort", params["effort"])
    return found


def agy_transcript(conversation):
    """The transcript Antigravity keeps for a conversation under the user's home.

    Built from the conversation id in its output, since a scenario that
    registers no hook gets no payload to take a transcriptPath from."""
    return (
        Path.home()
        / ".gemini/antigravity-cli/brain"
        / conversation
        / ".system_generated/logs/transcript_full.jsonl"
    )


def stdout_events(work):
    for path in sorted(work.glob("*stdout.txt")):
        yield from read_jsonl(path)


def record_observations(work, agent):
    """The (condition, value) pairs a record's own files show its sessions ran
    with: Claude Code's model from its stream-json init and assistant
    messages, and its effort from hook payloads, where it was in PostToolUse
    and Stop (Claude Code 2.1.332 to 2.1.340; Stop also in 2.1.345) and not in
    SessionStart (2.1.332 to 2.1.340), UserPromptSubmit or SessionEnd (2.1.332)
    (measured);
    Antigravity's model from hook payloads."""
    if agent == "claude":
        for event in stdout_events(work):
            if event.get("subtype") == "init":
                model = event.get("model")
            elif event.get("type") == "assistant" and isinstance(
                event.get("message"), dict
            ):
                model = event["message"].get("model")
            else:
                continue
            yield "model", model
    if agent in ("claude", "agy"):
        hooks = work / "hooks.jsonl"
        if hooks.is_file():
            for payload in map(event_payload, read_jsonl(hooks)):
                if agent == "agy":
                    yield "model", payload.get("modelName")
                elif isinstance(effort := payload.get("effort"), dict):
                    yield "effort", effort.get("level")


def agy_transcripts(work):
    """The transcripts of the conversations Antigravity's output names, and a
    line for each that is not there."""
    paths, missing = [], []
    conversations = {
        c for c in agy_conversations(stdout_events(work)) if isinstance(c, str)
    }
    for conversation in sorted(conversations):
        path = agy_transcript(conversation)
        if path.is_file():
            paths.append(path)
        else:
            missing.append(f"no Antigravity transcript at {path}")
    return paths, missing


def codex_rollout_paths(work):
    """The thread paths in the responses of a `codex app-server` JSON-RPC log,
    as given, none of them checked."""
    rpc = work / "rpc.jsonl"
    for line in read_jsonl(rpc) if rpc.is_file() else ():
        got = line.get("got")
        result = got.get("result") if isinstance(got, dict) else None
        thread = result.get("thread") if isinstance(result, dict) else None
        if isinstance(thread, dict):
            yield thread.get("path")


def codex_condition_rollouts(work):
    """The rollouts of the threads Codex's exec output and its JSON-RPC
    responses name, and a line for each that is not there."""
    paths, missing = {}, []
    by_thread = {}
    for thread in codex_threads(stdout_events(work)):
        thread_id = str(thread) if thread else None
        if thread_id not in by_thread:
            by_thread[thread_id] = codex_rollout(thread_id, work)
        if (path := by_thread[thread_id]) is None:
            missing.append(f"no Codex rollout for thread {thread}")
        else:
            paths[path] = None
    for path in codex_rollout_paths(work):
        if isinstance(path, str) and (rollout := Path(path)).is_file():
            paths[rollout] = None
        else:
            missing.append(f"no Codex rollout at {path}")
    return paths, missing


def rollout_observations(rollouts):
    """The model and effort of each turn_context in Codex rollouts."""
    for rollout in rollouts:
        for record, payload in codex_transcript_items(rollout):
            if record.get("type") == "turn_context":
                yield "model", payload.get("model")
                yield "effort", payload.get("effort")


def collect_observations(observations):
    """One value per condition, or a sorted list when the sessions disagree."""
    seen = {}
    for key, value in observations:
        # Claude Code marks a message it made up itself, not the model, "<synthetic>".
        if isinstance(value, str) and value and value != "<synthetic>":
            seen.setdefault(key, set()).add(value)
    return {
        key: next(iter(values)) if len(values) == 1 else sorted(values)
        for key, values in seen.items()
    }


def read_record_conditions(work, agent):
    """What a record from before conditions.json asked for and what its own
    files show, without the transcripts kept outside it."""
    return requested_conditions(work), collect_observations(
        record_observations(work, agent)
    )


def write_conditions(work, agent):
    """Write conditions.json: what the scenario asked for and the model and
    effort its sessions show they ran with, each a value, a sorted list when
    the sessions show more than one, or missing when they show none.

    Besides what the record holds (record_observations), read the transcripts
    each agent keeps under the user's home now, while they are still there:
    Codex's model and effort from its rollouts, and Antigravity's model from
    each step of its transcripts. Return a warning line for each transcript
    the output names that was not found."""
    requested = requested_conditions(work)
    observations = record_observations(work, agent)
    missing = []
    if agent == "agy":
        transcripts, missing = agy_transcripts(work)
        observations = chain(
            observations,
            (
                ("model", step.get("model"))
                for path in transcripts
                for step in read_jsonl(path)
            ),
        )
    elif agent == "codex":
        rollouts, missing = codex_condition_rollouts(work)
        observations = rollout_observations(rollouts)
    conditions = {
        "requested": requested,
        "observed": collect_observations(observations),
    }
    (work / "conditions.json").write_text(json.dumps(conditions, indent=2) + "\n")
    return missing


def main():
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("--out", type=Path)
    parser.add_argument("--list", action="store_true")
    parser.add_argument("scenarios", nargs="*")
    args = parser.parse_args()
    if args.list:
        print("\n".join(SCENARIOS))
        return 0
    unknown = [s for s in args.scenarios if s not in SCENARIOS]
    if not args.out or not args.scenarios or unknown:
        parser.error(f"need --out and known scenarios; unknown: {unknown}")
    args.out.mkdir(parents=True, exist_ok=True)
    scenarios = [(name, agent_of(name)) for name in args.scenarios]
    if any(agent == "codex" for _, agent in scenarios):
        out = args.out.resolve()
        roots = {Path(p).resolve() for p in ("/tmp", os.environ.get("TMPDIR")) if p}
        for root in roots:
            if out.is_relative_to(root):
                print(
                    f"!! {out} is under {root}, which Codex's workspace-write sandbox can write: "
                    "a write outside the workspace that should fail may succeed there",
                    file=sys.stderr,
                )
    failed = False
    for name, agent in scenarios:
        # Per scenario, before and after: agy updates itself on launch, and
        # went from 1.4.7 to 1.5.18 between two scenarios of one run.
        before = versions()
        with RUNNING.set(scenario_conditions(name)):
            summary = SCENARIOS[name](args.out, name)
        after = versions()
        (args.out / name / "versions.json").write_text(
            json.dumps({"before": before, "after": after}, indent=2) + "\n"
        )
        if agent:
            try:
                for line in write_conditions(args.out / name, agent):
                    print(
                        f"!! {name}: {line}; conditions.json leaves out what it holds"
                    )
            except Exception as error:  # noqa: BLE001 - report it and run the rest
                failed = True
                print(f"!! {name}: conditions.json not written: {error!r}")
        if before != after:
            print(
                f"!! {name}: versions changed during the scenario: {before} -> {after}"
            )
        print(
            f"== {name}: exit {summary['run']['exit']} in {summary['run']['seconds']}s"
        )
        shown = (
            "canaries_in_messages",
            "canaries_in_transcript",
            "files",
            "next_turn_messages",
            "steps",
            "events",
            "boundary",
            "stops",
            "post_notice",
        )
        print(
            json.dumps(
                {k: summary[k] for k in shown if k in summary}, ensure_ascii=False
            )
        )
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
