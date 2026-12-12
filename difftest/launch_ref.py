"""Run the reference source with no installed packages or user startup code."""

import sys
from pathlib import Path


def launch():
    sys.path.insert(0, str(Path(sys.argv.pop(1)).resolve()))
    from oss_sidecar.entry import main

    return main()


if __name__ == "__main__":
    sys.exit(launch())
