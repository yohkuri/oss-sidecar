"""Check the benchmark machinery without imposing timing thresholds on CI."""

import json
import subprocess
import sys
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

    def test_smoke(self):
        result = subprocess.run(
            [
                sys.executable,
                str(bench.HERE / "bench.py"),
                "--smoke",
                "--shell",
                "/bin/sh",
            ],
            capture_output=True,
            check=False,
            timeout=180,
        )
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
