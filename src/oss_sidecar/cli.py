"""The `sidecar` command line.

Exit codes: 0 when nothing needs attention, 1 when something does, 2 when
the command could not do its work.
"""

from __future__ import annotations

import argparse
import os
import sys

from . import __version__, git, link, locate, ownership, unlink, where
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

    s = sub.add_parser("where", help="print the sidecar's or the checkout's root, for scripts in the sidecar")
    s.add_argument("what", choices=["store", "public"])
    s.add_argument("checkout", nargs="?", help="with public: check this checkout and print its root")
    return p


def main(argv: list[str] | None = None) -> int:
    args = _parser().parse_args(argv)
    cwd = os.getcwd()
    report = Report()
    try:
        if args.command == "link":
            link.run(args.checkout, cwd, report=report)
        elif args.command == "unlink":
            unlink.run(cwd, dry_run=args.dry_run, report=report)
        elif args.command == "where":
            if args.what == "store":
                if args.checkout is not None:
                    raise locate.NotFound("where store takes no checkout")
                print(where.store(cwd))
            else:
                print(where.public(cwd, args.checkout))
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
    return 1 if report.attention else 0


if __name__ == "__main__":  # pragma: no cover
    sys.exit(main())
