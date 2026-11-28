"""The `sidecar` executable.

`sidecar hook` is routed before anything else is imported or parsed: it runs
for every model call in Antigravity, must exit 0 and must keep stdout to one
JSON object, even on bad arguments. Everything else goes to the CLI.
"""

from __future__ import annotations

import sys


def main(argv: list[str] | None = None) -> int:
    argv = sys.argv[1:] if argv is None else argv
    if argv[:1] == ["hook"]:
        from . import hook

        return hook.main(argv[1:])
    from . import cli

    return cli.main(argv)


if __name__ == "__main__":  # pragma: no cover
    sys.exit(main())
