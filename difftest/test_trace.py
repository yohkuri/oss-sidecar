"""Negative controls for coverage tracking and portable reference cases."""

import json
import unittest
from unittest.mock import patch

from difftest import trace, vectors


class TraceTest(unittest.TestCase):
    def test_inventory_must_match_even_with_a_budget(self):
        with self.assertRaises(ValueError) as error:
            trace.check({"tests": {"old": "pending"}}, {"new"}, set(), 1)
        self.assertIn("missing: new", str(error.exception))
        self.assertIn("obsolete: old", str(error.exception))

    def test_final_check_requires_zero_pending(self):
        ledger = {"tests": {"id": "pending"}}
        self.assertEqual(trace.check(ledger, {"id"}, set(), 1)["pending"], 1)
        with self.assertRaisesRegex(ValueError, "1 pending"):
            trace.check(ledger, {"id"}, set(), 0)

    def test_every_destination_must_exist(self):
        targets = {"diff:flow", "vectors:a.json#case", "rust:m::test"}
        ledger = {"tests": {"id": sorted(targets)}}
        trace.check(ledger, {"id"}, targets, 0)
        for ref in targets:
            with self.subTest(ref=ref), self.assertRaisesRegex(ValueError, "unknown"):
                trace.check(ledger, {"id"}, targets - {ref}, 0)

    def test_malformed_references(self):
        for value in [
            [],
            ["diff:x"] * 2,
            1,
            "n/a: ",
            "python-only:",
            "group:missing",
            ["pending"],
        ]:
            with self.subTest(value=value), self.assertRaises(ValueError):
                trace.check({"tests": {"id": value}}, {"id"}, {"diff:x"}, 1)

    def test_groups_require_review_and_concrete_destinations(self):
        ledger = {"tests": {"id": "group:g"}, "groups": {"g": "diff:x"}}
        with self.assertRaisesRegex(ValueError, "individual"):
            trace.check(ledger, {"id"}, {"diff:x"}, 0)
        with patch.object(trace, "GROUPABLE", {"id"}):
            trace.check(ledger, {"id"}, {"diff:x"}, 0)
            with self.assertRaisesRegex(ValueError, "unknown"):
                trace.check(ledger, {"id"}, set(), 0)

    def test_cargo_listing(self):
        listing = "module::case: test\nspeed: benchmark\n\n1 test, 1 benchmark\n"
        self.assertEqual(trace.rust_ids(listing), {"module::case"})


class VectorTest(unittest.TestCase):
    def test_guard_outcomes_survive_regeneration(self):
        rows = json.loads(vectors.render()["git.json"])
        self.assertEqual(
            rows["hunks"]["expected"],
            [
                ["a.txt", 1, "++ looks like a header"],
                ["a.txt", 2, "second"],
                ["a.txt", 3, "third"],
                ["dir/b.txt", 7, "only"],
            ],
        )
        self.assertEqual(rows["update_broken"]["error"]["type"], "Stop")
        self.assertEqual(rows["update_empty"]["expected"], [])
        self.assertEqual(
            [u["remote_ref"] for u in rows["update_multiline"]["expected"]],
            ["refs/heads/x", "refs/heads/main"],
        )
        self.assertEqual(rows["cut"]["expected"][2], [3, "# On branch x", True])
        self.assertEqual(rows["auto"]["expected"][2], [3, "# On branch x", False])

    def test_bytes_and_parse_errors_are_lossless(self):
        rows = json.loads(vectors.render()["text.json"])
        self.assertEqual(rows["raw"]["args"], [{"hex": "61ff"}])
        self.assertEqual(rows["unclosed"]["error"]["type"], "ValueError")
