"""List dependencies of probes/run.py without launching a probe.

A needs no product code. B needs the installed CLI or a registered product
hook. C imports the checkout, even if only to find a Codex transcript after
a thread.started event. B+C needs both. The hook column describes the route
under test, not every user hook that might also run or proof of its binary.
The wording column describes hook text, excluding prompts and fixture files.

Review the routes below when a scenario changes. Use --write to refresh the
table. The consent flag tracks compare.py's extra per-run consent list.
"""

import argparse
import csv
import importlib.util
import io
import sys
from collections import Counter
from pathlib import Path
from typing import NamedTuple

HERE = Path(__file__).resolve().parent
# Load by path as tests/test_probe_compare.py does. Both tests and probes
# have a run.py, and compare loads the matching runner by path.
spec = importlib.util.spec_from_file_location(
    "probe_compare", HERE.parent / "probes/compare.py"
)
assert spec is not None and spec.loader is not None
compare = importlib.util.module_from_spec(spec)
spec.loader.exec_module(compare)
run = compare.probes


class Route(NamedTuple):
    hook: str = "-"
    wording: str = "-"
    checkout: str = "-"
    cli: str = "-"


PROBE = "probe_hook.py"


def route(name):
    if name in ("codex-config-app-clear", "codex-config-app-compact"):
        return Route("global SessionStart", "installed hook", cli="oss-sidecar new")
    if name == "codex-config-hook-path":
        return Route(
            "global SessionStart",
            "installed hook",
            "markdown, codex.INLINE_LIMIT, session_start.POINTER (judge), codex_access.home",
            "oss-sidecar new, doctor, --version",
        )
    if name.startswith(("codex-config-route-", "codex-config-rules-")):
        parts = ["session_start.NOTE", "codex.GRANT", "codex.render"]
        if name.endswith(("-agents", "-inline", "-framed")):
            parts.append("session_start.POINTER (unused)")
        else:
            parts.append("session_start.POINTER")
        if "-live" in name:
            parts.append("codex.replace_config_pointer")
        if "-rules-" in name or name.endswith(("-section", "-prompt")):
            parts.append("markdown")
        return Route(PROBE, "checkout + probe", ", ".join(parts))
    if name == "codex-trust-order":
        return Route("hooks/list only", checkout="codex_access (trust decisions)")
    if name in ("codex-project-trust", "codex-write-project-override"):
        return Route("project probe_hook.py")
    if name.startswith(
        ("agy-pointer-read-greeting-strong", "post-write-notice-agy-")
    ) or name in ("agy-hooks", "agy-session-start"):
        # Even the no-notice control constructs the response before discarding it.
        return Route(
            PROBE, "-" if name.endswith("-none") else "probe", "antigravity.render"
        )
    if name.startswith(("claude-pointer-read-", "codex-pointer-read-")):
        return Route() if name.endswith("-none") else Route(PROBE, "probe")
    if name.startswith(("post-write-notice-claude-", "post-write-notice-codex-")):
        return Route(PROBE, "-" if name.endswith("-none") else "probe")
    if name in ("claude-hook-cwd", "codex-trusted-layer-reach"):
        return Route(PROBE)
    if name in (
        "claude-local-preexisting",
        "claude-stop-after-tool",
        "claude-turn-id",
        "codex-hooks",
        "codex-hook-shell",
        "codex-prompt-context",
        "codex-disclosure",
        "codex-resume-fork",
        "codex-fork-history",
        "codex-fork-history-sol",
        "codex-compact",
    ):
        return Route(PROBE, "probe")
    if name == "git-hooks":
        return Route("log_hook.py")
    if name == "git-guard-edges":
        return Route("missing command, shell prelude, index hook")
    if name.startswith(
        (
            "claude-agents-md-",
            "claude-worktree-local-",
            "claude-edit-codex-",
            "agy-rules-",
            "agy-write-",
            "agy-pointer-read-",
        )
    ) or name in (
        "git-ignore",
        "git-branch-state",
        "git-worktree",
        "codex-write-none",
        "codex-write-add-dir",
        "codex-resume-grant-removed",
        "codex-resume-add-dir",
        "codex-branch-replaces-config",
    ):
        return Route()
    raise ValueError(f"review the dependencies of {name}")


def inventory():
    for name in sorted(run.SCENARIOS):
        path = route(name)
        # write_conditions follows thread IDs from exec via codex_rollout.
        # App-server provides paths directly in RPC replies. Trust-order
        # inspects hooks and settings without starting a turn.
        observer = "-"
        if (
            run.agent_of(name) == "codex"
            and name not in compare.NO_MODEL
            and not name.startswith("codex-config-app-")
        ):
            observer = "codex_access.home if thread ID"
        installed = path.cli != "-" or path.hook == "global SessionStart"
        checkout = path.checkout != "-" or observer != "-"
        group = (
            "+".join(key for key, used in [("B", installed), ("C", checkout)] if used)
            or "A"
        )
        _, entry = run.table_entry(name, run.conditions_table()["scenarios"])
        kind = "no model" if run.scenario_conditions(name) is None else entry["class"]
        yield (
            name,
            group,
            kind,
            "yes" if name in compare.CONSENT else "-",
            path.cli,
            path.hook,
            path.wording,
            path.checkout,
            observer,
        )


def render(rows):
    out = io.StringIO()
    writer = csv.writer(out, delimiter="\t", lineterminator="\n")
    writer.writerow(
        [
            "scenario",
            "group",
            "run",
            "extra consent",
            "product CLI",
            "hook route",
            "hook wording",
            "checkout in scenario",
            "checkout in conditions",
        ]
    )
    writer.writerows(rows)
    return out.getvalue().encode()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--write", action="store_true")
    args = parser.parse_args()
    table = HERE / "probes.tsv"
    rows = list(inventory())
    data = render(rows)
    if args.write:
        table.write_bytes(data)
    elif not table.exists() or table.read_bytes() != data:
        sys.exit(
            "Review probe dependencies and run python difftest/probe_inventory.py --write"
        )
    print(f"{len(rows)} scenarios: {dict(Counter(row[1] for row in rows))}")


if __name__ == "__main__":
    main()
