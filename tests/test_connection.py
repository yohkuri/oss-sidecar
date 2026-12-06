import json
import os
import unittest

from helpers import RepoTestCase, read, write

from oss_sidecar import connection as conn


class MergeSettingsTest(RepoTestCase):
    def test_keys_the_tool_did_not_empty_stay(self):
        path = os.path.join(self.tmp, "settings.json")
        write(path, json.dumps({"permissions": {"deny": [], "ask": []}}))
        conn.merge_settings(path, {"additionalDirectories": ["/s"]}, {})
        self.assertEqual(
            json.loads(read(path)),
            {"permissions": {"deny": [], "ask": [], "additionalDirectories": ["/s"]}},
        )
        conn.merge_settings(path, {}, {"additionalDirectories": ["/s"]})
        self.assertEqual(
            json.loads(read(path)), {"permissions": {"deny": [], "ask": []}}
        )

    def test_a_permissions_object_the_tool_emptied_goes(self):
        path = os.path.join(self.tmp, "settings.json")
        write(
            path,
            json.dumps(
                {"model": "x", "permissions": {"additionalDirectories": ["/s"]}}
            ),
        )
        conn.merge_settings(path, {}, {"additionalDirectories": ["/s"]})
        self.assertEqual(json.loads(read(path)), {"model": "x"})

    def test_dry_run_writes_nothing(self):
        path = os.path.join(self.tmp, "settings.json")
        write(path, "{}")
        _, added, _, _ = conn.merge_settings(path, {"deny": ["x"]}, {}, write=False)
        self.assertEqual(added, {"deny": ["x"]})
        self.assertEqual(read(path), "{}")


class ExcludeBlockTest(RepoTestCase):
    def test_lines_outside_and_inside_from_others_stay(self):
        common = os.path.join(self.tmp, "git")
        write(
            conn.exclude_path(common),
            f"*.log\n{conn.EXCLUDE_BEGIN}\nmine\n{conn.EXCLUDE_END}\n/tail\n",
        )
        conn.edit_exclude_block(common, lambda b: b + ["/GEMINI.md"])
        self.assertEqual(conn.read_exclude_block(common), ["mine", "/GEMINI.md"])
        conn.edit_exclude_block(common, lambda b: [x for x in b if x != "/GEMINI.md"])
        self.assertEqual(
            read(conn.exclude_path(common)),
            f"*.log\n{conn.EXCLUDE_BEGIN}\nmine\n{conn.EXCLUDE_END}\n/tail\n",
        )
        conn.edit_exclude_block(common, lambda b: [])
        self.assertEqual(read(conn.exclude_path(common)), "*.log\n/tail\n")

    def test_line_endings_and_other_bytes_survive(self):
        common = os.path.join(self.tmp, "git")
        original = b"*.log\r\n\xff-not-utf8\r\nform\x0cfeed\r\n"
        os.makedirs(os.path.dirname(conn.exclude_path(common)))
        with open(conn.exclude_path(common), "wb") as f:
            f.write(original)
        conn.edit_exclude_block(common, lambda b: b + ["/GEMINI.md"])
        self.assertEqual(conn.read_exclude_block(common), ["/GEMINI.md"])
        conn.edit_exclude_block(common, lambda b: [])
        with open(conn.exclude_path(common), "rb") as f:
            self.assertEqual(f.read(), original)

    def test_hand_over_keeps_the_lines_and_drops_the_markers(self):
        common = os.path.join(self.tmp, "git")
        write(
            conn.exclude_path(common),
            f"*.log\n{conn.EXCLUDE_BEGIN}\n/GEMINI.md\n{conn.EXCLUDE_END}\n",
        )
        conn.hand_over_exclude_block(common)
        self.assertEqual(read(conn.exclude_path(common)), "*.log\n/GEMINI.md\n")

    def test_no_block_and_nothing_to_add_writes_nothing(self):
        common = os.path.join(self.tmp, "git")
        conn.edit_exclude_block(common, lambda b: b)
        self.assertFalse(os.path.exists(conn.exclude_path(common)))


class ContainsTest(RepoTestCase):
    def test_contains(self):
        a = os.path.join(self.tmp, "a")
        os.makedirs(os.path.join(a, "b"))
        self.assertTrue(conn.contains(a, os.path.join(a, "b")))
        self.assertTrue(conn.contains(a, os.path.join(a, "b", "missing")))
        self.assertTrue(conn.contains(a, a))
        self.assertFalse(conn.contains(os.path.join(a, "b"), a))
        self.assertFalse(conn.contains(a, a + "x"))


if __name__ == "__main__":
    unittest.main()
