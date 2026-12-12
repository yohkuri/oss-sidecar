"""Separate reference launcher for scenarios that interrupt one operation."""

import os
import sys
from importlib import import_module
from pathlib import Path


def launch():
    sys.path.insert(0, str(Path(sys.argv.pop(1)).resolve()))
    from oss_sidecar import deadline
    from oss_sidecar.entry import main

    target, action = sys.argv[1:3]
    del sys.argv[1:3]
    module, name = target.rsplit(".", 1)
    owner = import_module(module)
    if not callable(getattr(owner, name)):
        raise TypeError(target)

    def fail(*args, **kwargs):
        if action == "expired":
            raise deadline.Expired()
        if action == "exit":
            os.write(2, f"interrupted {target}\n".encode())
            os._exit(71)
        if action == "error":
            raise OSError(f"injected failure in {target}")
        raise ValueError(action)

    setattr(owner, name, fail)
    return main()


if __name__ == "__main__":
    sys.exit(launch())
