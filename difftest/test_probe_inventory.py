"""Offline checks for the migration inventory. No scenario is executed."""

import csv
import io
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from difftest import probe_inventory as probes


class ProbeInventoryTest(unittest.TestCase):
    def test_saved_inventory_covers_the_registry_without_launching_probes(self):
        with patch("subprocess.Popen", side_effect=AssertionError("unexpected launch")):
            data = probes.render(probes.inventory())
        self.assertEqual(
            (probes.HERE / "probes.tsv").read_bytes(),
            data,
            "Review routes and run python difftest/probe_inventory.py --write",
        )
        rows = list(csv.DictReader(io.StringIO(data.decode()), delimiter="\t"))
        self.assertEqual([r["scenario"] for r in rows], sorted(probes.run.SCENARIOS))
        self.assertEqual(
            {r["scenario"] for r in rows if r["extra consent"] == "yes"},
            probes.compare.CONSENT,
        )
        groups = {r["scenario"]: r["group"] for r in rows}
        self.assertEqual(groups["git-guard-edges"], "A")
        self.assertEqual(groups["codex-config-app-clear"], "B")
        self.assertEqual(groups["codex-config-hook-path"], "B+C")
        self.assertEqual(groups["codex-trust-order"], "C")
        self.assertEqual(groups["codex-write-none"], "C")

    def test_planned_and_installed_wording_are_distinct(self):
        for name in ("codex-config-route-agents", "codex-config-rules-live"):
            route = probes.route(name)
            self.assertEqual(route.cli, "-")
            self.assertEqual(route.hook, "probe_hook.py")
            self.assertIn("codex.GRANT", route.checkout)
        installed = probes.route("codex-config-hook-path")
        self.assertIn("doctor", installed.cli)
        self.assertEqual(installed.wording, "installed hook")
        self.assertIn("session_start.POINTER (judge)", installed.checkout)

    def test_rendering_a_control_is_still_a_checkout_dependency(self):
        control = probes.route("post-write-notice-agy-none")
        self.assertEqual(control.wording, "-")
        self.assertEqual(control.checkout, "antigravity.render")
        self.assertEqual(probes.route("agy-pointer-read-greeting-none").checkout, "-")

    def test_only_exec_thread_ids_need_the_checkout_to_find_rollouts(self):
        run = probes.run
        with (
            tempfile.TemporaryDirectory() as directory,
            patch.object(run, "codex_home") as home,
        ):
            work = Path(directory)
            home.return_value = work
            (work / "rpc.jsonl").write_text(
                '{"got":{"result":{"thread":{"path":"missing"}}}}\n'
            )
            run.codex_condition_rollouts(work)
            home.assert_not_called()
            (work / "stdout.txt").write_text(
                '{"type":"thread.started","thread_id":"example"}\n'
            )
            run.codex_condition_rollouts(work)
            home.assert_called_once_with(work)
