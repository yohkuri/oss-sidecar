import json
import os
import stat
import unittest
from unittest import mock

from helpers import RepoTestCase, read, write

from oss_sidecar import connection as conn


class MergeSettingsTest(RepoTestCase):
    def setUp(self):
        super().setUp()
        self.root = os.path.join(self.tmp, "root")
        self.path = os.path.join(self.root, conn.SETTINGS)
        self.elsewhere = os.path.join(self.tmp, "elsewhere")
        self.other = os.path.join(self.elsewhere, "settings.local.json")
        write(self.other, "{}\n")

    def test_keys_the_tool_did_not_empty_stay(self):
        write(self.path, json.dumps({"permissions": {"deny": [], "ask": []}}))
        conn.merge_settings(self.root, {"additionalDirectories": ["/s"]}, {})
        self.assertEqual(
            json.loads(read(self.path)),
            {"permissions": {"deny": [], "ask": [], "additionalDirectories": ["/s"]}},
        )
        conn.merge_settings(self.root, {}, {"additionalDirectories": ["/s"]})
        self.assertEqual(
            json.loads(read(self.path)), {"permissions": {"deny": [], "ask": []}}
        )

    def test_a_permissions_object_the_tool_emptied_goes(self):
        write(
            self.path,
            json.dumps(
                {"model": "x", "permissions": {"additionalDirectories": ["/s"]}}
            ),
        )
        conn.merge_settings(self.root, {}, {"additionalDirectories": ["/s"]})
        self.assertEqual(json.loads(read(self.path)), {"model": "x"})

    def test_dry_run_writes_nothing(self):
        write(self.path, "{}")
        _, added, _, _ = conn.merge_settings(
            self.root, {"deny": ["x"]}, {}, write=False
        )
        self.assertEqual(added, {"deny": ["x"]})
        self.assertEqual(read(self.path), "{}")

    def test_the_mode_stays_and_no_temporary_file_is_left(self):
        write(self.path, "{}")
        os.chmod(self.path, 0o640)
        conn.merge_settings(self.root, {"deny": ["x"]}, {})
        self.assertEqual(stat.S_IMODE(os.stat(self.path).st_mode), 0o640)
        self.assertEqual(
            os.listdir(os.path.dirname(self.path)), ["settings.local.json"]
        )

    def test_a_symlinked_claude_dir_is_not_followed(self):
        os.makedirs(self.root)
        os.symlink(self.elsewhere, os.path.join(self.root, ".claude"))
        for call in (
            lambda: conn.merge_settings(self.root, {"deny": ["x"]}, {}),
            lambda: conn.settings_missing(self.root, {"deny": ["x"]}),
        ):
            with self.assertRaises(conn.SettingsError):
                call()
        self.assertEqual(read(self.other), "{}\n")

    def test_a_symlinked_file_is_not_followed(self):
        os.makedirs(os.path.dirname(self.path))
        os.symlink(self.other, self.path)
        for call in (
            lambda: conn.merge_settings(self.root, {"deny": ["x"]}, {}),
            lambda: conn.settings_missing(self.root, {"deny": ["x"]}),
        ):
            with self.assertRaises(conn.SettingsError):
                call()
        self.assertEqual(read(self.other), "{}\n")

    def test_a_file_swapped_for_a_symlink_after_the_read_is_not_written(self):
        write(self.path, "{}\n")
        real = conn._read_settings

        def read_then_swap(dir_fd, path):
            data = real(dir_fd, path)
            if os.path.isfile(self.path) and not os.path.islink(self.path):
                os.unlink(self.path)
                os.symlink(self.other, self.path)
            return data

        with (
            mock.patch.object(conn, "_read_settings", side_effect=read_then_swap),
            self.assertRaises(conn.SettingsError),
        ):
            conn.merge_settings(self.root, {"deny": ["x"]}, {})
        self.assertEqual(read(self.other), "{}\n")

    def test_a_claude_dir_swapped_after_it_was_opened_is_not_reached(self):
        write(self.path, "{}\n")
        claude = os.path.dirname(self.path)
        moved = os.path.join(self.tmp, "moved")
        real = conn._read_settings

        def read_then_swap(dir_fd, path):
            data = real(dir_fd, path)
            if not os.path.islink(claude):
                os.rename(claude, moved)
                os.symlink(self.elsewhere, claude)
            return data

        with mock.patch.object(conn, "_read_settings", side_effect=read_then_swap):
            conn.merge_settings(self.root, {"deny": ["x"]}, {})
        self.assertEqual(read(self.other), "{}\n")
        self.assertEqual(
            json.loads(read(os.path.join(moved, "settings.local.json"))),
            {"permissions": {"deny": ["x"]}},
        )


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
