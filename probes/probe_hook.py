#!/usr/bin/env python3
"""Record what an agent hands a hook, and answer from a plan.

    probe_hook.py --work DIR --agent NAME --event NAME

Appends one JSON line to DIR/hooks.jsonl: the payload read from stdin, the
working directory the hook ran in, and the agent-related environment
variables (values withheld for anything that looks like a credential). Then
answers with the next response listed under "<agent>:<event>" in
DIR/plan.json:

    {"codex:Stop": {"responses": [{"decision": "block", "reason": "..."}],
                    "default": null}}

Responses are used in order, one per call; after the list runs out the hook
answers with "default", and prints nothing when that is null. An entry may
also hold "match", payload fields and the values they must have, such as
{"source": "startup", "cwd": "/path"}; a call whose payload differs gets no
answer and uses up no response. A "cwd" matches the same directory under
another spelling. The plan may also name a "checkout": a call from a hook
that runs in another directory, such as one of a session the agent starts on
its own elsewhere, is appended to DIR/other-hooks.jsonl instead and gets no
answer. That is judged by the directory the hook runs in, not by the
payload, so that a payload without the right "cwd" is still logged as the
checkout's.

A hook that fails can stop a turn, so this never does: any error is logged
and the hook exits 0 with no output. The answer is printed only once the
call is logged; when the log cannot be written, the hook answers nothing,
though the answer counts as used, and when the log or the answer cannot be
written, it says why on stderr.
"""

import argparse
import contextlib
import json
import os
import sys
import time

AGENT_ENV = ("CLAUDE", "CODEX", "GEMINI", "ANTIGRAVITY", "AGY", "PWD")
SECRET = ("TOKEN", "KEY", "SECRET", "AUTH", "PASSWORD", "CRED", "COOKIE")


def environment():
    found = {}
    for name, value in os.environ.items():
        if not name.startswith(AGENT_ENV):
            continue
        found[name] = "<withheld>" if any(s in name for s in SECRET) else value
    return found


def same_directory(one, other):
    """Whether two paths name one directory: by the file itself, so that a
    spelling in another case on a case-insensitive disk matches too, or by
    the paths when one of them does not exist."""
    try:
        return os.path.samefile(one, other)
    except OSError:
        return os.path.realpath(one) == os.path.realpath(other)


def matches(payload, match):
    payload = payload if isinstance(payload, dict) else {}
    for name, value in match.items():
        found = payload.get(name)
        if name == "cwd" and isinstance(found, str):
            if not same_directory(found, value):
                return False
        elif found != value:
            return False
    return True


def read_plan(work):
    try:
        with open(os.path.join(work, "plan.json")) as stream:
            return json.load(stream)
    except FileNotFoundError:
        return {}


def next_response(work, plan, key, payload):
    entry = plan.get(key)
    if entry is None:
        return None
    match = entry.get("match")
    if match and not matches(payload, match):
        return None
    state = os.path.join(work, "state")
    os.makedirs(state, exist_ok=True)
    counter = os.path.join(state, key.replace(":", "-"))
    calls = 0
    if os.path.exists(counter):
        with open(counter) as stream:
            calls = int(stream.read())
    with open(counter, "w") as stream:
        stream.write(str(calls + 1))
    responses = entry.get("responses", [])
    return responses[calls] if calls < len(responses) else entry.get("default")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--work", required=True)
    parser.add_argument("--agent", required=True)
    parser.add_argument("--event", required=True)
    args = parser.parse_args()
    record = {"time": time.time(), "agent": args.agent, "event": args.event}
    log = "hooks.jsonl"
    try:
        # Where the call goes is settled first, so that an error reading it
        # does not put another directory's call in the checkout's log.
        record["cwd"] = os.getcwd()
        plan = read_plan(args.work)
        if "checkout" in plan and not same_directory(record["cwd"], plan["checkout"]):
            log = "other-hooks.jsonl"
        record["env"] = environment()
        raw = sys.stdin.read()
        try:
            record["payload"] = json.loads(raw) if raw.strip() else None
        except ValueError:
            record["payload_raw"] = raw
        if log == "hooks.jsonl":
            record["response"] = next_response(
                args.work, plan, f"{args.agent}:{args.event}", record.get("payload")
            )
    except Exception as error:  # noqa: BLE001 - a probe must never fail the turn
        record["error"] = repr(error)
    try:
        with open(os.path.join(args.work, log), "a") as stream:
            stream.write(json.dumps(record, ensure_ascii=False) + "\n")
        if (response := record.get("response")) is not None:
            # Unbuffered, so that no flush at exit can fail after this, and
            # written to the end, as os.write may write only a part.
            data = json.dumps(response).encode()
            while data:
                data = data[os.write(sys.stdout.fileno(), data) :]
    except Exception as error:  # noqa: BLE001 - nor when the log or answer fails
        with contextlib.suppress(Exception):
            sys.stderr.write(
                f"probe_hook.py: cannot log or answer the call: {error!r}\n"
            )
    return 0


if __name__ == "__main__":
    sys.exit(main())
