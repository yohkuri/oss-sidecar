"""Check the benchmark machinery without imposing timing thresholds on CI."""

import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from difftest import bench


class BenchmarkTest(unittest.TestCase):
    def test_rss_units(self):
        self.assertEqual(
            bench.peak_bytes(b"  1234  maximum resident set size\n", False), 1234
        )
        self.assertEqual(
            bench.peak_bytes(b"Maximum resident set size (kbytes): 1234\n", True),
            1234 * 1024,
        )
        with self.assertRaises(ValueError):
            bench.peak_bytes(b"not available", False)

    def test_percentiles_and_short_runs(self):
        samples = [[i, 10, 20] for i in range(50, 0, -1)]
        result = bench.summary(samples)
        self.assertEqual(result["p50_ms"], 25.5)
        self.assertEqual(result["p95_ms"], 48)
        self.assertEqual(result["max_ms"], 50)
        self.assertIsNone(bench.summary(samples[:3])["p95_ms"])

    def test_paired_order_and_untimed_passes(self):
        case = bench.Case("test", Path("."), {"python": [], "rust": []})
        order = []

        def invoke(f, case, impl, mode):
            order.append((impl, mode))
            return [len(order), 0, 0] if mode == "time" else 1

        with (
            patch.object(bench, "invoke", invoke),
            patch.object(bench, "report") as report,
        ):
            bench.batch(None, [case], 1, 2)
        self.assertEqual(
            order[:4], [(i, m) for i in ("python", "rust") for m in ("trace", "rss")]
        )
        self.assertEqual(
            [i for i, _ in order[4:]],
            ["rust", "python", "python", "rust", "rust", "python"],
        )
        py, rs = report.call_args_list
        self.assertEqual(py.kwargs["samples_ms"], [[7, 0, 0], [10, 0, 0]])
        self.assertEqual(rs.kwargs["samples_ms"], [[8, 0, 0], [9, 0, 0]])

    def run_cases(self, *args):
        result = subprocess.run(
            [
                sys.executable,
                str(bench.HERE / "bench.py"),
                "--smoke",
                "--shell",
                "/bin/sh",
                *args,
            ],
            capture_output=True,
            check=False,
            timeout=180,
        )
        return result

    def test_git_only_never_runs_candidate_setup(self):
        result = self.run_cases(
            "--case", "B1/outside/git", "--impl", "rust", "--rust", sys.executable
        )
        self.assertEqual(result.returncode, 0, result.stderr.decode())
        _, row = map(json.loads, result.stdout.splitlines())
        self.assertEqual(row["impl"], "git")

    def test_outside_direct_can_skip_git_and_setup(self):
        with tempfile.TemporaryDirectory() as tmp:
            exe = Path(tmp) / "candidate"
            bench.helpers.write_executable(
                str(exe),
                """#!/bin/sh
test "$1" = hook || exit 1
echo '{}'
""",
            )
            name = "B1/outside/antigravity/PreInvocation/direct"
            result = self.run_cases(
                "--case", name, "--impl", "rust", "--rust", str(exe)
            )
            self.assertEqual(result.returncode, 0, result.stderr.decode())
            _, row = map(json.loads, result.stdout.splitlines())
            self.assertEqual(row["git_count"], 0)
            self.assertEqual(row["case"], name)

    def test_three_git_calls_do_not_prove_a_guard_check(self):
        with tempfile.TemporaryDirectory() as tmp:
            exe = Path(tmp) / "candidate"
            # The real prelude runs Git twice. The fake guard locates the
            # checkout, then skips all inspection of the pushed commits.
            bench.helpers.write_executable(
                str(exe),
                """#!/bin/sh
if test "$1" = setup; then exec sidecar "$@"; fi
git rev-parse --show-toplevel >/dev/null
""",
            )
            result = self.run_cases(
                "--case", "B7/push-1", "--impl", "rust", "--rust", str(exe)
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertIn(b"guard missed control", result.stderr)
            self.assertEqual(len(result.stdout.splitlines()), 1)

    def test_smoke(self):
        result = self.run_cases()
        self.assertEqual(result.returncode, 0, result.stderr.decode())
        meta, *rows = map(json.loads, result.stdout.splitlines())
        self.assertIn("git_version", meta)
        values = {row["case"]: row for row in rows}
        self.assertEqual(len(values), len(rows))
        self.assertEqual(len(values), 40)
        self.assertEqual(
            values["B1/outside/antigravity/PreInvocation/shell-empty"]["git_count"], 0
        )
        self.assertEqual(values["B1/repo/git"]["git_count"], 1)
        for key in (
            "B2/bash",
            "B3/held",
            "B4/codex-repair",
            "B5/handoff",
            "B6/block",
            "B7/push-1",
        ):
            self.assertIn(key, values)
        for row in rows:
            self.assertEqual(row["n"], 1)
            self.assertEqual(row["warmup"], 0)
            self.assertGreater(row["rss_bytes"], 0)
