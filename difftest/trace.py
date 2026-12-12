"""Track Python tests during the port.

--add lists new TOML rows for review. --check requires complete coverage
unless a temporary pending budget is supplied. Each test maps to one
destination or an array of destinations. Groups contain concrete targets.
"""

import argparse
import json
import subprocess
import sys
import tomllib
import unittest
from collections import Counter
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
LEDGER = ROOT / "difftest" / "trace.toml"
sys.path[:0] = [str(ROOT / "src"), str(ROOT / "tests"), str(ROOT)]

from difftest.scenarios import SCENARIOS


def test_ids(suite):
    for case in suite:
        if isinstance(case, unittest.TestSuite):
            yield from test_ids(case)
        else:
            yield case.id()


def discover():
    loader = unittest.TestLoader()
    directory = str(ROOT / "tests")
    suite = loader.discover(directory, top_level_dir=directory)
    if loader.errors:
        raise ValueError("\n".join(map(str, loader.errors)))
    ids = list(test_ids(suite))
    if not ids or len(ids) != len(set(ids)) or len(ids) != suite.countTestCases():
        raise ValueError("empty, duplicate or incomplete unittest discovery")
    return set(ids)


def cargo(*args):
    return subprocess.check_output(["cargo", *args], cwd=ROOT, text=True)


def rust_ids():
    """Qualify libtest names as package/kind/target::test."""
    metadata = json.loads(
        cargo("metadata", "--locked", "--no-deps", "--format-version", "1")
    )
    for package in metadata["packages"]:
        name = package["name"]
        for target in package["targets"]:
            if not target["test"]:
                continue
            kind = target["kind"][0]
            if kind in ("bin", "test", "example", "bench"):
                selector = ["--" + kind, target["name"]]
            else:
                kind = "lib"
                selector = ["--lib"]
            listing = cargo("test", "--locked", "-p", name, *selector, "--", "--list")
            for case in test_names(listing):
                yield f"{name}/{kind}/{target['name']}::{case}"


def test_names(output):
    return {
        line.removesuffix(": test")
        for line in output.splitlines()
        if line.endswith(": test")
    }


def destinations():
    targets = {"diff:" + fn.__name__ for fn in SCENARIOS}
    for path in (ROOT / "tests/vectors").glob("*.json"):
        rows = json.loads(path.read_bytes())
        if not isinstance(rows, dict) or not rows:
            raise ValueError(f"invalid vector file {path.name}")
        for name, row in rows.items():
            if (
                not name
                or not isinstance(row, dict)
                or ("expected" in row) == ("error" in row)
            ):
                raise ValueError(f"invalid vector {path.name}#{name}")
            targets.add(f"vectors:{path.name}#{name}")
    if (ROOT / "Cargo.toml").is_file():
        targets.update("rust:" + name for name in rust_ids())
    return targets


def refs(value):
    if isinstance(value, str):
        return [value]
    if (
        not isinstance(value, list)
        or not value
        or not all(isinstance(item, str) for item in value)
    ):
        raise ValueError(f"expected a destination or nonempty array, got {value!r}")
    if len(value) != len(set(value)):
        raise ValueError(f"duplicate targets in {value!r}")
    return value


# Only allow reviewed, non-safety tests to share a group.
GROUPABLE: frozenset[str] = frozenset()


def check(ledger, ids, targets, max_pending):
    tests = ledger.get("tests")
    groups = ledger.get("groups", {})
    if (
        ledger.keys() - {"tests", "groups"}
        or not isinstance(tests, dict)
        or not isinstance(groups, dict)
    ):
        raise ValueError("expected [tests] and optional [groups]")
    errors = [f"missing: {key}" for key in sorted(ids - tests.keys())]
    errors.extend(f"obsolete: {key}" for key in sorted(tests.keys() - ids))
    for name, value in groups.items():
        for ref in refs(value):
            if not name.strip() or ref not in targets:
                errors.append(f"group {name}: unknown destination {ref!r}")
    used = set()
    counts = Counter()
    for key, value in tests.items():
        if value == "pending":
            counts["pending"] += 1
            continue
        for ref in refs(value):
            kind, _, name = ref.partition(":")
            if kind == "group" and name in groups:
                used.add(name)
                if key not in GROUPABLE:
                    errors.append(f"{key}: use an individual target")
            elif kind in ("n/a", "python-only") and name.strip():
                pass
            elif ref not in targets:
                errors.append(f"{key}: unknown destination {ref!r}")
            counts[kind] += 1
    errors.extend(f"unused group: {name}" for name in sorted(groups.keys() - used))
    if counts["pending"] > max_pending:
        errors.append(
            f"{counts['pending']} pending tests exceed the limit of {max_pending}"
        )
    if errors:
        raise ValueError("\n".join(errors))
    return counts


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--check", action="store_true")
    mode.add_argument(
        "--add",
        action="store_true",
        help="print missing rows without rewriting the ledger",
    )
    parser.add_argument("--max-pending", type=int, default=0)
    args = parser.parse_args()
    try:
        ids = discover()
        ledger = (
            tomllib.loads(LEDGER.read_text(encoding="utf-8")) if LEDGER.exists() else {}
        )
        if args.add:
            if "tests" not in ledger:
                print("[tests]")
            for key in sorted(ids - ledger.get("tests", {}).keys()):
                print(f'{json.dumps(key)} = "pending"')
            return
        counts = check(ledger, ids, destinations(), args.max_pending)
    except ValueError as error:
        sys.exit(str(error))
    print(
        f"{len(ids)} Python tests, {counts['pending']} pending. References: {dict(counts)}"
    )


if __name__ == "__main__":
    main()
