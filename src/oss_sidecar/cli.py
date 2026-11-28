"""The `sidecar` command line.

Exit codes: 0 when nothing needs attention, 1 when something does, 2 when
the command could not do its work.
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import sys

from . import __version__, doctor, git, link, locate, ownership, prelude, unlink, where
from . import agents as ag
from . import connection as conn
from . import manifest as mf
from .report import Report


def _parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(prog="sidecar", description="Link a public checkout to a private sidecar repository.")
    p.add_argument("--version", action="version", version=f"oss-sidecar {__version__}")
    sub = p.add_subparsers(dest="command", required=True, metavar="<command>")

    s = sub.add_parser("link", help="create or repair the connection (idempotent)")
    s.add_argument("checkout", nargs="?", help="the checkout, when run from the sidecar")

    s = sub.add_parser("unlink", help="remove the clone's link and the items the tool owns")
    s.add_argument("--dry-run", action="store_true", help="print the actions without taking them")

    s = sub.add_parser("doctor", help="say what is wrong with the link, the connection and the sidecar; changes nothing")
    s.add_argument("--global", dest="include_global", action="store_true", help="also check each agent's hook registration")

    s = sub.add_parser("where", help="print the sidecar's or the checkout's root, for scripts in the sidecar")
    s.add_argument("what", choices=["store", "public"])
    s.add_argument("checkout", nargs="?", help="with public: check this checkout and print its root")

    # Listed for --help only: main routes `hook` before parsing.
    s = sub.add_parser("hook", help="entrypoint for the agent hooks (always exits 0)")
    s.add_argument("agent", choices=list(ag.AGENTS))
    s.add_argument("event")

    s = sub.add_parser("setup", help="print the global hook snippet for an agent")
    s.add_argument("agent", choices=list(ag.AGENTS))
    s.add_argument("--exe", help="the sidecar executable the hooks run (default: the one on PATH)")
    return p


def setup(agent: str, exe: str | None) -> dict:
    """The JSON to merge into the agent's user configuration. The tool never
    writes global agent configuration itself."""
    name = exe or "sidecar"
    exe = os.path.expanduser(exe) if exe and os.sep in exe else shutil.which(name)
    if exe is None:
        raise locate.NotFound(f"{name} is not on PATH; pass --exe with its path")
    exe = os.path.abspath(exe)
    # The registered command exits 0 when the executable is missing, so a wrong path would fail unnoticed.
    if not (os.path.isfile(exe) and os.access(exe, os.X_OK)):
        raise locate.NotFound(f"{exe} is not an executable file")
    return ag.AGENTS[agent].snippet(
        lambda event: {"type": "command", "command": prelude.agent(agent, event, exe), "timeout": ag.timeout(event)}
    )


def main(argv: list[str] | None = None) -> int:
    argv = sys.argv[1:] if argv is None else argv
    if argv[:1] == ["hook"]:  # before argparse, so the hook always exits 0, as through entry.main
        from . import hook

        return hook.main(argv[1:])
    args = _parser().parse_args(argv)
    cwd = os.getcwd()
    report = Report()
    try:
        if args.command == "link":
            link.run(args.checkout, cwd, report=report)
        elif args.command == "unlink":
            unlink.run(cwd, dry_run=args.dry_run, report=report)
        elif args.command == "doctor":
            doctor.run(cwd, include_global=args.include_global, report=report)
        elif args.command == "where":
            if args.what == "store":
                if args.checkout is not None:
                    raise locate.NotFound("where store takes no checkout")
                print(where.store(cwd))
            else:
                print(where.public(cwd, args.checkout))
            return 0
        elif args.command == "setup":
            print(json.dumps(setup(args.agent, args.exe), indent=2))
            return 0
        else:  # pragma: no cover - argparse rejects unknown commands
            return 2
    except (
        link.LinkError,
        unlink.UnlinkError,
        locate.NotFound,
        mf.ManifestError,
        git.GitError,
        conn.ConflictError,
        ownership.RecordError,
        OSError,
        UnicodeError,
    ) as e:
        report.print(sys.stderr)  # what was done before the error
        print(f"sidecar {args.command}: {e}", file=sys.stderr)
        return 2
    except EOFError:
        print(f"sidecar {args.command}: no answer", file=sys.stderr)
        return 2
    except KeyboardInterrupt:
        return 130
    report.print()
    if report.incomplete:
        return 2
    return 1 if report.attention else 0


if __name__ == "__main__":  # pragma: no cover
    sys.exit(main())
