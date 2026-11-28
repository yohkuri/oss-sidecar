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
answers with "default", and prints nothing when that is null. A response may
carry "symlink": [target, link], which creates the link (if absent) before
the rest of the response is printed.

A hook that fails can stop a turn, so this never does: any error is logged
and the hook exits 0 with no output.
"""

import argparse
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


def next_response(work, key):
    plan_path = os.path.join(work, "plan.json")
    if not os.path.exists(plan_path):
        return None
    with open(plan_path) as stream:
        entry = json.load(stream).get(key)
    if entry is None:
        return None
    state = os.path.join(work, "state")
    os.makedirs(state, exist_ok=True)
    counter = os.path.join(state, key.replace(":", "-"))
    calls = int(open(counter).read()) if os.path.exists(counter) else 0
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
    try:
        raw = sys.stdin.read()
        record["cwd"] = os.getcwd()
        record["env"] = environment()
        try:
            record["payload"] = json.loads(raw) if raw.strip() else None
        except ValueError:
            record["payload_raw"] = raw
        response = next_response(args.work, f"{args.agent}:{args.event}")
        if isinstance(response, dict) and "symlink" in response:
            response = dict(response)
            target, link = response.pop("symlink")
            if not os.path.lexists(link):
                os.symlink(target, link)
            record["symlinked"] = [target, link]
        record["response"] = response
        if response is not None:
            sys.stdout.write(json.dumps(response))
    except Exception as error:  # noqa: BLE001 - a probe must never fail the turn
        record["error"] = repr(error)
    with open(os.path.join(args.work, "hooks.jsonl"), "a") as stream:
        stream.write(json.dumps(record, ensure_ascii=False) + "\n")
    return 0


if __name__ == "__main__":
    sys.exit(main())
