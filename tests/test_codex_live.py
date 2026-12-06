import os
import selectors
import time
import unittest
from unittest import mock

from oss_sidecar import codex_live


class LinesTest(unittest.TestCase):
    def lines(self, data: bytes):
        read, write = os.pipe()
        self.addCleanup(os.close, read)
        os.write(write, data)
        os.close(write)
        selector = selectors.DefaultSelector()
        self.addCleanup(selector.close)
        selector.register(read, selectors.EVENT_READ)
        return codex_live._Lines(selector, read, time.monotonic() + 5)

    def test_a_read_that_also_holds_the_next_line(self):
        with mock.patch.object(codex_live, "MAX_LINE", 8):
            reader = self.lines(b'[1]\n\n"abcdef"\n')
            self.assertEqual(reader.next(), [1])
            self.assertEqual(reader.next(), "abcdef")

    def test_a_line_over_the_limit(self):
        for data in (
            b'"abcdefgh"\n',
            b'[1]\n"abcdefgh"\n',
        ):  # alone, and behind a line from the same read
            with self.subTest(data=data), mock.patch.object(codex_live, "MAX_LINE", 8):
                reader = self.lines(data)
                if data.startswith(b"[1]"):
                    self.assertEqual(reader.next(), [1])
                with self.assertRaisesRegex(codex_live.LiveError, "over 8 bytes"):
                    reader.next()

    def test_child_env_anchors_relative_paths(self):
        here = os.getcwd()
        child = codex_live.child_env(
            {"CODEX_HOME": "link/../home", "HOME": "me", "PATH": "bin::/usr/bin"}
        )
        self.assertEqual(child["CODEX_HOME"], os.path.join(here, "link/../home"))
        self.assertEqual(child["HOME"], os.path.join(here, "me"))
        self.assertEqual(
            codex_live.child_env({"HOME": "/abs", "CODEX_HOME": ""}),
            {"HOME": "/abs", "CODEX_HOME": ""},
        )
        self.assertEqual(
            child["PATH"].split(os.pathsep),
            [os.path.join(here, "bin"), os.path.join(here, "."), "/usr/bin"],
        )


if __name__ == "__main__":
    unittest.main()
