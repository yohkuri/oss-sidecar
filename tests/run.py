#!/usr/bin/env python3
"""Run the tests in parallel processes.

    python3 tests/run.py [-j N] [-v] [name ...]

A test spends most of its time waiting for the Git commands it starts, so
workers run tests in parallel. Tests that share a class or module fixture
run together in one suite. Names are those `python -m unittest` takes, such
as `test_link` or `test_link.LinkTest`; without any, the whole suite runs.

In parallel, a test may change os.environ for its own run, as it may under
`python -m unittest`, but a module's cleanups added with addModuleCleanup
and a suite its load_tests builds are not kept; with `-j 1` the suite runs
as loaded.
"""

from __future__ import annotations

import argparse
import contextlib
import io
import os
import pickle
import sys
import time
import unittest
from collections.abc import Iterator
from concurrent.futures import FIRST_COMPLETED, ProcessPoolExecutor, wait
from dataclasses import dataclass
from itertools import groupby, islice
from types import ModuleType

from helpers import SRC

HERE = os.path.dirname(os.path.abspath(__file__))
PATHS = [SRC, HERE]
# This checkout first, in this process and in the workers alike.
sys.path[:] = PATHS + [p for p in sys.path if p not in PATHS]


@dataclass
class Outcome:
    progress: str
    run: int
    skipped: int
    expected_failures: int
    problems: list[tuple[str, str, str]]


class Progress(io.StringIO):
    # The shape unittest's own stream wrapper gives writeln.
    def writeln(self, arg: str | None = None, /) -> None:
        self.write((arg or "") + "\n")


def tests_of(suite: unittest.TestSuite) -> Iterator[unittest.TestCase]:
    for test in suite:
        if isinstance(test, unittest.TestSuite):
            yield from tests_of(test)
        else:
            yield test


def fixture_scope(
    test: unittest.TestCase,
) -> type[unittest.TestCase] | ModuleType | int:
    cls = type(test)
    module = sys.modules.get(cls.__module__)
    if module is not None and (
        hasattr(module, "setUpModule") or hasattr(module, "tearDownModule")
    ):
        return module
    if any(
        name in base.__dict__
        for base in cls.__mro__
        if base is not unittest.TestCase
        for name in ("setUpClass", "tearDownClass")
    ):
        return cls
    return id(test)


def outcome(suite: unittest.TestSuite, verbose: bool) -> Outcome:
    """Run the suite with unittest's fixture and output buffering rules."""
    progress = Progress()
    # A result also shows the buffered output on the streams it was made
    # with; make it where those go nowhere.
    with (
        contextlib.redirect_stdout(io.StringIO()),
        contextlib.redirect_stderr(io.StringIO()),
    ):
        result = unittest.TextTestResult(
            progress, descriptions=True, verbosity=2 if verbose else 1
        )
        result.buffer = True
        suite.run(result)
    problems = [("FAIL", str(t), text) for t, text in result.failures]
    problems += [("ERROR", str(t), text) for t, text in result.errors]
    problems += [("UNEXPECTED SUCCESS", str(t), "") for t in result.unexpectedSuccesses]
    return Outcome(
        progress.getvalue(),
        result.testsRun,
        len(result.skipped),
        len(result.expectedFailures),
        problems,
    )


def run_worker(data: bytes, verbose: bool) -> Outcome:
    return outcome(pickle.loads(data), verbose)


def outcomes(
    suites: list[unittest.TestSuite], jobs: int, verbose: bool
) -> Iterator[Outcome]:
    pending = []
    for suite in suites:
        try:
            pending.append(pickle.dumps(suite))
        except pickle.PicklingError, AttributeError, TypeError:
            # For example, unittest synthesizes a local class for a skipped module.
            yield outcome(suite, verbose)
    if len(pending) < 2:
        for data in pending:
            yield run_worker(data, verbose)
        return

    workers = min(jobs, len(pending))
    pool = ProcessPoolExecutor(workers)
    try:
        remaining = iter(pending)
        futures = {
            pool.submit(run_worker, data, verbose)
            for data in islice(remaining, 2 * workers)
        }
        while futures:
            done, futures = wait(futures, return_when=FIRST_COMPLETED)
            for future in done:
                data = next(remaining, None)
                if data is not None:
                    futures.add(pool.submit(run_worker, data, verbose))
                yield future.result()
    except BaseException:
        pool.terminate_workers()
        raise
    else:
        pool.shutdown()


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Run the tests in parallel processes.")
    parser.add_argument(
        "-j",
        "--jobs",
        type=int,
        default=os.process_cpu_count() or 1,
        help="worker processes (default: available CPUs)",
    )
    parser.add_argument(
        "-v",
        "--verbose",
        action="store_true",
        help="show the name and result of each test",
    )
    parser.add_argument(
        "names", nargs="*", help="tests as `python -m unittest` names them"
    )
    args = parser.parse_args(argv)

    loader = unittest.TestLoader()
    suite = (
        loader.loadTestsFromNames(args.names)
        if args.names
        else loader.discover(HERE, top_level_dir=HERE)
    )
    # A module that fails to load comes back as a test that fails, as in unittest.
    suites = [
        unittest.TestSuite(tests)
        for _, tests in groupby(tests_of(suite), fixture_scope)
    ]
    if not suites:
        print("No tests found", file=sys.stderr)
        return 5  # as `python -m unittest` exits
    # The commands the tests start see the same paths.
    os.environ["PYTHONPATH"] = os.pathsep.join(
        [*PATHS, *filter(None, [os.environ.get("PYTHONPATH")])]
    )

    jobs = max(1, min(args.jobs, len(suites)))
    if jobs == 1:
        # The suite as loaded, with what load_tests made of it.
        result = unittest.TextTestRunner(
            verbosity=2 if args.verbose else 1, buffer=True
        ).run(suite)
        return 0 if result.wasSuccessful() else 1

    started = time.monotonic()
    run = skipped = expected_failures = 0
    problems = []
    for result in outcomes(suites, jobs, args.verbose):
        print(result.progress, end="", flush=True)
        run += result.run
        skipped += result.skipped
        expected_failures += result.expected_failures
        problems.extend(result.problems)
    elapsed = time.monotonic() - started

    print()
    for kind, description, text in problems:
        print("=" * 70)
        print(f"{kind}: {description}")
        print("-" * 70)
        print(text)
    print("-" * 70)
    print(f"Ran {run} tests in {elapsed:.3f}s")
    errors = sum(kind == "ERROR" for kind, _, _ in problems)
    counts = {
        "failures": len(problems) - errors,
        "errors": errors,
        "skipped": skipped,
        "expected failures": expected_failures,
    }
    detail = ", ".join(f"{name}={count}" for name, count in counts.items() if count)
    print(("FAILED" if problems else "OK") + (f" ({detail})" if detail else ""))
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
