"""Only mask identities after checking the record against the live directory."""

import hashlib
import json
import os
import re
import stat
from pathlib import Path


def owned(raw: bytes, worktree: Path) -> bytes:
    record = json.loads(raw)

    # Re-encoding a noncanonical record could hide a formatting regression.
    def encode():
        return (json.dumps(record, indent=2, sort_keys=True) + "\n").encode()

    if encode() != raw:
        raise AssertionError(f"unexpected ownership serialization: {raw!r}")
    for item in record["items"]:
        if item.get("kind") != "codex" or item.get("state") != "done":
            continue
        if item["path"] != ".codex":
            raise AssertionError(item)
        directory = worktree / item["path"]
        st = directory.lstat()
        expected = {"ino": st.st_ino, "dev": st.st_dev}
        if hasattr(st, "st_birthtime"):
            expected["birth"] = st.st_birthtime
        if not stat.S_ISDIR(st.st_mode):
            raise AssertionError(directory)
        for key, value in expected.items():
            if type(item.get(key)) is not type(value) or item[key] != value:
                raise AssertionError(f"{directory}: expected {key}={value}, got {item}")
            item[key] = f"<{directory}:{key}>"
    return encode()


def tree(root: Path, records: dict[Path, Path], git_dirs: set[Path]) -> dict:
    entries = {}

    def visit(file):
        rel = str(file.relative_to(root))
        mode = file.lstat().st_mode
        value = None
        if stat.S_ISLNK(mode):
            value = os.readlink(os.fsencode(file))
        elif stat.S_ISDIR(mode):
            if file in git_dirs:
                for extra in (file / "oss-sidecar", file / "info" / "exclude"):
                    if os.path.lexists(extra):
                        visit(extra)
            else:
                for child in file.iterdir():
                    visit(child)
        elif stat.S_ISREG(mode):
            raw = file.read_bytes()
            if file in records:
                raw = owned(raw, records[file])
            elif rel == "store/.state/hook-errors.log":
                raw = re.sub(
                    rb"(?m)^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\+00:00 ", b"<UTC> ", raw
                )
            value = hashlib.sha256(raw).hexdigest()
            if file.suffix == ".json":
                try:
                    value = (value, json.loads(raw))
                except ValueError:
                    pass  # Preserve the digest even for invalid fixture input.
        entries[rel] = (mode, value)

    visit(root)
    for directory in git_dirs:
        if directory.parent.name == "worktrees":
            visit(directory)
    return entries
