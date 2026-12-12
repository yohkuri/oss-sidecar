"""Check the boundaries of the proposed command rename on the Python reference."""

import os
import shlex
import sys
import unittest
from unittest.mock import patch

from difftest import commands

sys.path.insert(0, str(commands.ROOT / "src"))

from oss_sidecar import cli, prelude
from oss_sidecar.agents import codex
from oss_sidecar.modules import translations


class CommandTest(unittest.TestCase):
    def test_literals_only_and_independent_decisions_on_one_line(self):
        source = '''"""See sidecar doctor."""
# run sidecar link
notice = ("the sidecar "
          f"{store} needs `sidecar link` from the sidecar")
error = f"sidecar {command}: {error}"
'''
        rows = [
            (number, *commands.classify(line[:at], line[at:]))
            for number, at, line in commands.occurrences(source)
        ]
        self.assertEqual(
            rows,
            [
                (3, "noun", "sidecar"),
                (4, "command", "sidecar link"),
                (4, "noun", "sidecar"),
                (5, "prefix", "sidecar {command}"),
            ],
        )

    def test_stable_names(self):
        for text in ("oss-sidecar.store", "oss-sidecar hook", "oss-sidecar: "):
            self.assertEqual(commands.classify("", text), ("identifier", "oss-sidecar"))
        self.assertEqual(commands.classify(".", "sidecar"), ("path", "sidecar"))
        self.assertEqual(
            commands.classify('metavar="', 'sidecar"'), ("noun", "sidecar")
        )

    @patch.dict(os.environ, HOME="/home/example")
    def test_explicit_executable_and_quoted_document(self):
        path = "/tools/sidecar link/sidecar"
        with patch.object(prelude, "executable_file", return_value=True):
            self.assertEqual(cli.executable(path), path)
            hooks = cli.setup("codex", path)["hooks"]
            for event in codex.EVENTS:
                command = hooks[event][0]["hooks"][0]["command"]
                self.assertIn(f"exec {shlex.quote(path)} hook codex {event}", command)
        self.assertIn(shlex.quote(path), prelude.git_guard("pre-commit", path))
        document = "sidecar doctor/it's here.md"
        argv = shlex.split(translations.record_command("a" * 64, document))
        self.assertEqual(
            argv, ["sidecar", "tr", "record", "--source-sha", "a" * 64, "--", document]
        )

    def test_longer_grant_at_the_inline_limit(self):
        [(old, new)] = [
            (old, new)
            for site, role, old, new, _ in commands.inventory(commands.ROOT)
            if site.startswith("agents/codex.py:") and role == "command"
        ]
        grant = codex.GRANT.replace(old, new)
        self.assertIn("Writing the sidecar needs a grant.", grant)
        self.assertIn("`oss-sidecar codex`", grant)
        self.assertEqual(len(grant.encode()) - len(codex.GRANT.encode()), 4)

        def context(message, padding):
            lines = ["pointer", message, "文" + "x" * padding]
            with patch.object(codex, "read_inline", return_value=("text", None)):
                codex.replace_config_pointer(lines, 0, "/checkout", "/config.md")
            return lines

        padding = 10_000 - len("\n".join(context(grant, 0)).encode())
        exact = context(grant, padding)
        self.assertIn("<INSTRUCTIONS>", exact[0])
        self.assertEqual(len("\n".join(exact).encode()), 10_000)
        self.assertEqual(context(grant, padding + 1)[0], "pointer")
        self.assertIn("<INSTRUCTIONS>", context(codex.GRANT, padding + 1)[0])
