"""Negative controls for the differential runner."""

import json
import tempfile
import unittest
from pathlib import Path

from difftest.normalize import owned, tree
from difftest.run import check


class NormalizationTests(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        directory = self.root / ".codex"
        directory.mkdir()
        st = directory.stat()
        self.identity: dict[str, int | float] = {"ino": st.st_ino, "dev": st.st_dev}
        if hasattr(st, "st_birthtime"):
            self.identity["birth"] = st.st_birthtime

    def record(self, **changes):
        item = {"kind": "codex", "state": "done", "path": ".codex"}
        item.update(self.identity)
        item.update(changes)
        return (json.dumps({"items": [item]}, indent=2, sort_keys=True) + "\n").encode()

    def test_only_verified_fields_change(self):
        raw = self.record()
        normalized = owned(raw, self.root)
        self.assertNotEqual(raw, normalized)
        self.assertNotEqual(owned(self.record(sha256="changed"), self.root), normalized)
        for key in self.identity:
            with self.subTest(key=key), self.assertRaises(AssertionError):
                owned(self.record(**{key: -1}), self.root)
        with self.assertRaises(AssertionError):
            owned(raw.rstrip(), self.root)

    def test_state_and_line_order_remain_observable(self):
        file = self.root / "config.json"
        file.write_bytes(b'{"value":1}')
        link = self.root / "link"
        link.symlink_to("absent")
        before = tree(self.root, {}, set())
        file.write_bytes(b'{"value": 1}')
        after = tree(self.root, {}, set())
        self.assertEqual(before["link"][1], b"absent")
        with self.assertRaisesRegex(AssertionError, "config.json"):
            check("files", before, after)
        with self.assertRaisesRegex(AssertionError, "stdout"):
            check("stdout", b"a\nb\n", b"b\na\n")
