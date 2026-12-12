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
        targets = {"diff:flow", "vectors:a.json#case", "rust:app/lib/app::m::test"}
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
        self.assertEqual(trace.test_names(listing), {"module::case"})

    def test_removing_a_test_from_one_target_breaks_its_reference(self):
        targets = [
            {"name": name, "kind": ["test"], "test": True}
            for name in ("first", "second")
        ]
        metadata = json.dumps({"packages": [{"name": "app", "targets": targets}]})
        listings = dict.fromkeys(("first", "second"), "round_trip: test")

        def cargo(command, *args):
            if command == "metadata":
                return metadata
            return listings[args[args.index("--test") + 1]]

        ledger = {"tests": {"id": "rust:app/test/first::round_trip"}}
        with patch.object(trace, "cargo", cargo):

            def refs():
                return {"rust:" + name for name in trace.rust_ids()}

            trace.check(ledger, {"id"}, refs(), 0)
            listings["first"] = ""
            self.assertEqual(refs(), {"rust:app/test/second::round_trip"})
            with self.assertRaisesRegex(ValueError, "unknown destination"):
                trace.check(ledger, {"id"}, refs(), 0)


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
        cut = [
            [1, "subject", False],
            [2, "", False],
            [3, "# On branch x", True],
            [4, "body", False],
        ]
        self.assertEqual(rows["cut"]["expected"], cut)
        self.assertEqual(
            rows["auto"]["expected"], [[n, text, False] for n, text, _ in cut]
        )
        self.assertEqual(
            rows["not_cut"]["expected"],
            [
                [1, "a", False],
                [2, "# ------------------------ >8 ------------------------ x", True],
                [3, "b", False],
                [4, "", False],
            ],
        )

    def test_saved_manifest_inputs_replay_in_order(self):
        rows = json.loads((vectors.DIRECTORY / "manifest.json").read_bytes())
        for name, row in rows.items():
            with self.subTest(name=name):
                try:
                    result = vectors.validate_table(*row["args"])
                except vectors.manifest.ManifestError as exc:
                    self.assertEqual(
                        row["error"], {"type": "ManifestError", "message": str(exc)}
                    )
                else:
                    self.assertEqual(
                        json.loads(json.dumps(result, default=vectors.encode)),
                        row["expected"],
                    )
        self.assertEqual(
            rows["unknown_order"]["expected"]["unknown_keys"],
            ["z-extra", "a-extra", "guard.z", "guard.a"],
        )
        self.assertIn(
            "suffix must", rows["invalid"]["expected"]["invalid"]["translations"]
        )

    def test_image_argument_boundaries(self):
        rows = json.loads(vectors.render()["launch.json"])
        self.assertEqual(
            rows["image_many"]["expected"]["argv"],
            ["exec", "--add-dir", "/s", "-i", "a.png", "-", "review"],
        )
        self.assertEqual(
            rows["image_attached"]["expected"]["argv"],
            ["--add-dir", "/s", "-ia.png", "b.png", "login"],
        )
        for name, command in [
            ("image_long_equals", "login"),
            ("image_short_equals", "login"),
            ("image_review", "review"),
        ]:
            self.assertEqual(rows[name]["error"]["type"], "Refused")
            self.assertIn(command, rows[name]["error"]["message"])

    def test_bytes_and_parse_errors_are_lossless(self):
        rows = json.loads(vectors.render()["text.json"])
        self.assertEqual(rows["raw"]["args"], [{"hex": "61ff"}])
        self.assertEqual(rows["unclosed"]["error"]["type"], "ValueError")
