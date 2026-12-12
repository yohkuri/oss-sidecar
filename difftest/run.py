"""Compare two Python source trees with Python 3.14. Both default to this checkout's src for a self-check."""

import argparse
import shutil
import sys
import tempfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from difftest.harness import HERE, Fixture
from difftest.scenarios import SCENARIOS, invalid_settings


def execute(root, scenario, **options):
    # Recreate the fixture rather than copying stale ownership records.
    root.mkdir()
    try:
        fixture = Fixture(root, **options)
        scenario(fixture)
        return fixture.steps
    finally:
        shutil.rmtree(root)


def compare(scenario, reference, candidate, git):
    with tempfile.TemporaryDirectory() as parent:
        root = Path(parent).resolve() / "case"
        # With two invalid permissions Python reports the first key in a set.
        # Fix the seed only here. Comparing sorted lines would hide other errors.
        seed = 0 if scenario is invalid_settings else None
        first = execute(root, scenario, seed=seed, src=reference, git=git)
        second = execute(root, scenario, seed=seed, src=candidate, git=git)
        check(scenario.__name__, first, second)
        return scenario.__name__


def check(path, first, second):
    if isinstance(first, dict) and isinstance(second, dict):
        if first.keys() != second.keys():
            raise AssertionError(
                f"{path}: different keys {first.keys() ^ second.keys()}"
            )
        for key in first:
            check(f"{path}/{key}", first[key], second[key])
    elif first != second:
        raise AssertionError(f"{path}: {first!r} != {second!r}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("-j", type=int, default=2)
    parser.add_argument(
        "--git", default="git", help="Git executable (default: git on PATH)"
    )
    parser.add_argument("--reference-src", type=Path, default=HERE.parent / "src")
    parser.add_argument("--candidate-src", type=Path, default=HERE.parent / "src")
    args = parser.parse_args()
    if sys.version_info[:2] != (3, 14):
        parser.error("use Python 3.14")
    git = shutil.which(args.git)
    if not git:
        parser.error(f"Git executable not found: {args.git}")
    for src in (args.reference_src, args.candidate_src):
        if not (src / "oss_sidecar" / "entry.py").is_file():
            parser.error(f"not an oss-sidecar source directory: {src}")
    if args.reference_src.samefile(args.candidate_src):
        print("Self-check: reference and candidate use the same source directory")
    with ThreadPoolExecutor(args.j) as pool:
        for name in pool.map(
            lambda scenario: compare(
                scenario, args.reference_src, args.candidate_src, git
            ),
            SCENARIOS,
        ):
            print(f"ok {name}")


if __name__ == "__main__":
    main()
