"""oss-sidecar: link a public checkout to a private sidecar repository."""

import time

__version__ = "0.1.0.dev0"

# Hook deadlines count from here, the first module any entrypoint imports.
STARTED = time.monotonic()
