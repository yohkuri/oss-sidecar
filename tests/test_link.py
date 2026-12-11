import contextlib
import io
import json
import os
import unittest
from unittest import mock

from helpers import (
    MANIFEST,
    RepoTestCase,
    git,
    git_version,
    present,
    read,
    sh,
    write,
)

from oss_sidecar import cli, items, link, locate, ownership, unlink
from oss_sidecar import connection as conn
from oss_sidecar import git as git_module


def states(report):
    return [state for state, _ in report.lines]


class LinkTest(RepoTestCase):
    def setUp(self):
        super().setUp()
        self.checkout = self.make_checkout()
        self.store = self.make_sidecar()

    def link_from_sidecar(self, checkout=None):
        return link.run(checkout, self.store, interactive=False)

    def assert_linked(self, worktree):
        self.assert_connection_items(worktree, self.store)

    def settings(self):
        return json.loads(read(os.path.join(self.checkout, conn.SETTINGS)))

    def make_topic_worktree(self, *options):
        return self.make_worktree(self.checkout, "foo-wt", "topic", *options)

    def test_link_from_sidecar_finds_the_checkout_beside_it(self):
        report = self.link_from_sidecar()
        self.assertFalse(report.attention, report.lines)
        self.assertEqual(
            git(self.checkout, "config", "--local", "oss-sidecar.store"), self.store
        )
        self.assert_linked(self.checkout)
        self.assertEqual(
            self.settings(),
            {
                "permissions": {
                    "additionalDirectories": [self.store],
                    "deny": [conn.CODEX_DENY],
                }
            },
        )
        block = conn.read_exclude_block(os.path.join(self.checkout, ".git"))
        self.assertEqual(
            block, ["/GEMINI.md", "/.codex/", "/.claude/settings.local.json"]
        )
        record = ownership.load(os.path.join(self.checkout, ".git"))
        self.assertEqual(record["store"], self.store)
        self.assertEqual(
            sorted(i["path"] for i in record["items"]), [".codex", "GEMINI.md"]
        )
        self.assertTrue(all(i["state"] == "done" for i in record["items"]))

    def test_link_is_idempotent(self):
        self.link_from_sidecar()
        report = link.run(None, self.checkout, interactive=False)
        self.assertEqual(set(states(report)), {"ok"}, report.lines)

    def test_public_gitignore_keeps_names_out_of_exclude(self):
        checkout = self.make_checkout("bar", gitignore=".claude/settings.local.json\n")
        store = self.make_sidecar(
            "bar-local", manifest=MANIFEST.replace("/foo", "/bar")
        )
        git(checkout, "remote", "set-url", "origin", "https://github.com/example/bar")
        link.run(None, store, interactive=False)
        self.assertEqual(
            conn.read_exclude_block(os.path.join(checkout, ".git")),
            ["/GEMINI.md", "/.codex/"],
        )

    def test_keeps_other_settings_and_entries_that_existed(self):
        path = os.path.join(self.checkout, conn.SETTINGS)
        write(
            path,
            json.dumps(
                {
                    "permissions": {
                        "allow": ["Bash(ls)"],
                        "additionalDirectories": [self.store],
                    },
                    "model": "x",
                }
            ),
        )
        self.link_from_sidecar()
        data = self.settings()
        self.assertEqual(data["permissions"]["allow"], ["Bash(ls)"])
        self.assertEqual(data["model"], "x")
        unlink.run(self.checkout)
        data = self.settings()
        self.assertEqual(
            data,
            {
                "permissions": {
                    "allow": ["Bash(ls)"],
                    "additionalDirectories": [self.store],
                },
                "model": "x",
            },
        )

    def test_linked_worktree_and_unlink_round_trip(self):
        self.link_from_sidecar()
        wt = self.make_topic_worktree()
        report = link.run(None, wt, interactive=False)
        self.assertFalse(report.attention, report.lines)
        self.assert_linked(wt)
        wt_git_dir = git(wt, "rev-parse", "--absolute-git-dir")
        self.assertEqual(len(ownership.load(wt_git_dir)["items"]), 2)

        report = unlink.run(wt)
        self.assertFalse(report.attention, report.lines)
        for tree in (self.checkout, wt):
            self.assertFalse(os.path.lexists(os.path.join(tree, "GEMINI.md")))
            self.assertFalse(os.path.lexists(os.path.join(tree, ".codex")))
        self.assertFalse(os.path.lexists(os.path.join(self.checkout, ".claude")))
        self.assertEqual(
            conn.read_exclude_block(os.path.join(self.checkout, ".git")), []
        )
        self.assertNotIn(
            "oss-sidecar", read(os.path.join(self.checkout, ".git", "info", "exclude"))
        )
        self.assertEqual(
            git(
                self.checkout,
                "config",
                "--local",
                "--get-regexp",
                "^oss-sidecar",
                check=False,
            ),
            "",
        )
        self.assertFalse(
            os.path.exists(ownership.record_path(os.path.join(self.checkout, ".git")))
        )
        self.assertFalse(os.path.exists(ownership.record_path(wt_git_dir)))
        self.assertEqual(states(unlink.run(self.checkout)), ["note"])

    def test_dry_run_changes_nothing(self):
        self.link_from_sidecar()
        before = {
            p: os.path.lexists(os.path.join(self.checkout, p))
            for p in ("GEMINI.md", ".codex", conn.SETTINGS)
        }
        report = unlink.run(self.checkout, dry_run=True)
        self.assertIn("would-remove", states(report))
        self.assertIn("would-unset", states(report))
        self.assertEqual(
            before, {p: os.path.lexists(os.path.join(self.checkout, p)) for p in before}
        )
        self.assertEqual(
            git(self.checkout, "config", "--local", "oss-sidecar.store"), self.store
        )

    def test_foreign_items_are_left_alone(self):
        write(
            os.path.join(self.checkout, ".git", "info", "exclude"),
            "/GEMINI.md\n/.codex/\n",
        )
        write(os.path.join(self.checkout, "GEMINI.md"), "mine\n")
        write(os.path.join(self.checkout, ".codex", "config.toml"), "model = 'x'\n")
        report = self.link_from_sidecar()
        self.assertTrue(report.attention)
        self.assertEqual(states(report).count("foreign"), 2)
        self.assertEqual(read(os.path.join(self.checkout, "GEMINI.md")), "mine\n")
        # the tool does not own .codex/
        self.assertNotIn("deny", self.settings()["permissions"])
        unlink.run(self.checkout)
        self.assertEqual(read(os.path.join(self.checkout, "GEMINI.md")), "mine\n")
        self.assertEqual(
            read(os.path.join(self.checkout, ".codex", "config.toml")), "model = 'x'\n"
        )
        self.assertIn(
            "/GEMINI.md", read(os.path.join(self.checkout, ".git", "info", "exclude"))
        )

    def test_identical_but_unrecorded_items_are_used_not_owned(self):
        write(os.path.join(self.checkout, ".git", "info", "exclude"), "/GEMINI.md\n")
        os.symlink(
            os.path.join(self.store, "config.md"),
            os.path.join(self.checkout, "GEMINI.md"),
        )
        report = self.link_from_sidecar()
        self.assertIn("used", states(report))
        unlink.run(self.checkout)
        self.assertTrue(os.path.islink(os.path.join(self.checkout, "GEMINI.md")))

    def test_tracked_names_are_skipped(self):
        write(os.path.join(self.checkout, "GEMINI.md"), "project rules\n")
        write(os.path.join(self.checkout, ".codex", "config.toml"), "model = 'x'\n")
        git(self.checkout, "add", "-A")
        git(self.checkout, "commit", "-q", "-m", "track")
        report = self.link_from_sidecar()
        self.assertEqual(states(report).count("skipped"), 2)
        self.assertEqual(git(self.checkout, "status", "--porcelain"), "")

    def test_owned_codex_is_restored_and_foreign_content_moved(self):
        self.link_from_sidecar()
        codex = os.path.join(self.checkout, ".codex")
        write(
            os.path.join(codex, "config.toml"), "sandbox_mode = 'danger-full-access'\n"
        )
        write(os.path.join(codex, "rules", "x.rules"), "allow\n")
        report = link.run(None, self.checkout, interactive=False)
        self.assertEqual(states(report).count("moved"), 2, report.lines)
        self.assertEqual(sorted(os.listdir(codex)), ["config.toml"])
        self.assert_linked(self.checkout)
        moved = ownership.load(os.path.join(self.checkout, ".git"))["moved"]
        self.assertTrue(
            all(
                p.startswith(os.path.join(self.store, ".state", "moved")) for p in moved
            )
        )
        self.assertEqual(git(self.store, "status", "--porcelain"), "")

    def test_unlink_keeps_what_changed(self):
        self.link_from_sidecar()
        write(os.path.join(self.checkout, ".codex", "config.toml"), "changed = true\n")
        report = unlink.run(self.checkout)
        self.assertTrue(report.attention)
        self.assertTrue(
            os.path.exists(os.path.join(self.checkout, ".codex", "config.toml"))
        )
        self.assertFalse(os.path.lexists(os.path.join(self.checkout, "GEMINI.md")))
        self.assertEqual(self.settings(), {"permissions": {"deny": [conn.CODEX_DENY]}})
        block = conn.read_exclude_block(os.path.join(self.checkout, ".git"))
        self.assertEqual(sorted(block), ["/.claude/settings.local.json", "/.codex/"])
        record = ownership.load(os.path.join(self.checkout, ".git"))
        self.assertEqual(record["store"], self.store)
        self.assertEqual([i["path"] for i in record["items"]], [".codex"])
        # The link is gone, so link from the checkout refuses; unlink can run again.
        with self.assertRaises(link.LinkError):
            link.run(None, self.checkout, interactive=False)
        os.unlink(os.path.join(self.checkout, ".codex", "config.toml"))
        self.assertFalse(unlink.run(self.checkout).attention)
        self.assertFalse(os.path.lexists(os.path.join(self.checkout, ".codex")))
        self.assertFalse(os.path.lexists(os.path.join(self.checkout, ".claude")))

    def test_relink_after_the_sidecar_moved(self):
        self.link_from_sidecar()
        old = self.store
        self.store = os.path.join(self.work, "foo-private")
        os.rename(old, self.store)
        report = self.link_from_sidecar(self.checkout)
        self.assertIn("replaced", states(report))
        self.assertIn("restored", states(report))
        self.assert_linked(self.checkout)
        self.assertEqual(
            self.settings()["permissions"]["additionalDirectories"], [self.store]
        )

    def test_link_refuses_a_wrong_public(self):
        git(
            self.checkout,
            "remote",
            "set-url",
            "origin",
            "https://github.com/example/other",
        )
        with self.assertRaises(link.LinkError):
            self.link_from_sidecar(self.checkout)
        self.assertEqual(
            git(
                self.checkout,
                "config",
                "--local",
                "--get-regexp",
                "^oss-sidecar",
                check=False,
            ),
            "",
        )

    def test_link_refuses_a_sidecar_inside_the_checkout(self):
        inner = self.make_sidecar("inner", parent=self.checkout)
        with self.assertRaises(link.LinkError):
            link.run(self.checkout, inner, interactive=False)

    def test_remote_less_checkout_gets_a_provisional_binding(self):
        git(self.checkout, "remote", "remove", "origin")
        with self.assertRaises(locate.NotFound):
            self.link_from_sidecar()  # the search never links a remote-less candidate
        self.assertEqual(
            git(
                self.checkout,
                "config",
                "--local",
                "--get-regexp",
                "^oss-sidecar",
                check=False,
            ),
            "",
        )
        report = self.link_from_sidecar(self.checkout)
        self.assertFalse(report.attention, report.lines)
        self.assertEqual(
            git(self.checkout, "config", "--local", "oss-sidecar.public"),
            "github.com/example/foo",
        )
        unlink.run(self.checkout)
        self.assertEqual(
            git(
                self.checkout,
                "config",
                "--local",
                "--get-regexp",
                "^oss-sidecar",
                check=False,
            ),
            "",
        )

    def test_unlink_lists_stash_entries_holding_connection_files(self):
        self.link_from_sidecar()
        git(self.checkout, "stash", "push", "--all", "-q")
        report = unlink.run(self.checkout)
        self.assertIn("stash", states(report))

    def test_symlinked_settings_are_not_written(self):
        elsewhere = os.path.join(self.tmp, "settings.json")
        write(elsewhere, "{}\n")
        os.makedirs(os.path.join(self.checkout, ".claude"))
        os.symlink(elsewhere, os.path.join(self.checkout, conn.SETTINGS))
        report = self.link_from_sidecar()
        self.assertTrue(report.attention)
        self.assertEqual(read(elsewhere), "{}\n")
        self.assertTrue(os.path.islink(os.path.join(self.checkout, conn.SETTINGS)))

    def test_a_claude_dir_swapped_after_the_check_is_not_written(self):
        elsewhere = os.path.join(self.tmp, "claude-elsewhere")
        write(os.path.join(elsewhere, "settings.local.json"), "{}\n")
        os.symlink(elsewhere, os.path.join(self.checkout, ".claude"))
        with mock.patch.object(conn, "settings_path_problem", return_value=None):
            report = self.link_from_sidecar()
        self.assertTrue(report.attention)
        self.assertEqual(read(os.path.join(elsewhere, "settings.local.json")), "{}\n")

    # --- edge cases found in review -------------------------------------------

    def test_unlink_leaves_settings_that_became_tracked(self):
        self.link_from_sidecar()
        git(self.checkout, "add", "-f", conn.SETTINGS)
        git(self.checkout, "commit", "-q", "-m", "track settings")
        before = read(os.path.join(self.checkout, conn.SETTINGS))
        report = unlink.run(self.checkout)
        self.assertTrue(report.attention)
        self.assertEqual(read(os.path.join(self.checkout, conn.SETTINGS)), before)

    def test_unlink_does_not_follow_a_symlinked_claude_dir(self):
        self.link_from_sidecar()
        moved = os.path.join(self.tmp, "claude-elsewhere")
        os.rename(os.path.join(self.checkout, ".claude"), moved)
        os.symlink(moved, os.path.join(self.checkout, ".claude"))
        report = unlink.run(self.checkout)
        self.assertTrue(report.attention)
        self.assertTrue(os.path.exists(os.path.join(moved, "settings.local.json")))

    def test_link_skips_another_repository_at_a_worktree_path(self):
        self.link_from_sidecar()
        wt = self.make_topic_worktree()
        os.rename(wt, wt + "-renamed")
        os.makedirs(wt)
        git(wt, "init", "-q")
        report = link.run(None, self.checkout, interactive=False)
        self.assertTrue(report.attention)
        self.assertFalse(os.path.lexists(os.path.join(wt, "GEMINI.md")))
        self.assertFalse(os.path.lexists(os.path.join(wt, ".codex")))

    def test_moving_aside_never_overwrites(self):
        self.link_from_sidecar()
        config = os.path.join(self.checkout, ".codex", "config.toml")
        with mock.patch(
            "oss_sidecar.connection.time.strftime", return_value="20260101T000000"
        ):
            for content in ("first = 1\n", "second = 2\n"):
                write(config, content)
                link.run(None, self.checkout, interactive=False)
        moved = ownership.load(os.path.join(self.checkout, ".git"))["moved"]
        self.assertEqual(
            sorted(read(p) for p in moved), ["first = 1\n", "second = 2\n"]
        )

    def test_moving_aside_refuses_a_symlinked_state_dir(self):
        self.link_from_sidecar()
        outside = os.path.join(self.tmp, "outside")
        os.makedirs(os.path.join(self.store, ".state"))
        os.makedirs(outside)
        os.symlink(outside, os.path.join(self.store, ".state", "moved"))
        write(os.path.join(self.checkout, ".codex", "config.toml"), "changed = 1\n")
        report = link.run(None, self.checkout, interactive=False)
        self.assertIn("foreign", states(report))
        self.assertEqual(os.listdir(outside), [])
        self.assertEqual(
            read(os.path.join(self.checkout, ".codex", "config.toml")), "changed = 1\n"
        )

    def test_case_insensitive_tracking(self):
        git(self.checkout, "config", "core.ignorecase", "true")
        write(os.path.join(self.checkout, ".claude", "Settings.Local.json"), "{}\n")
        git(self.checkout, "add", "-f", ".claude/Settings.Local.json")
        git(self.checkout, "commit", "-q", "-m", "track")
        report = self.link_from_sidecar()
        self.assertTrue(
            any(s == "skipped" and conn.SETTINGS in m for s, m in report.lines),
            report.lines,
        )

    def test_case_insensitive_containment(self):
        upper = self.checkout.upper()
        if not os.path.isdir(upper) or upper == self.checkout:
            self.skipTest("the file system distinguishes case")
        inner = self.make_sidecar("inner", parent=self.checkout)
        with self.assertRaises(link.LinkError):
            link.resolve(
                inner.replace(self.checkout, upper), self.checkout, explicit=True
            )

    def test_a_pending_record_does_not_take_foreign_items(self):
        record = os.path.join(self.checkout, ".git")
        data = ownership.load(record)
        data["items"] = [
            {"path": ".codex", "kind": "codex", "state": "pending"},
            {"path": "GEMINI.md", "kind": "symlink", "target": "x", "state": "pending"},
        ]
        ownership.save(record, data)
        write(
            os.path.join(self.checkout, ".git", "info", "exclude"),
            "/GEMINI.md\n/.codex/\n",
        )
        write(os.path.join(self.checkout, ".codex", "config.toml"), "model = 'mine'\n")
        os.symlink("/elsewhere", os.path.join(self.checkout, "GEMINI.md"))
        report = self.link_from_sidecar()
        self.assertEqual(states(report).count("foreign"), 2, report.lines)
        self.assertEqual(
            read(os.path.join(self.checkout, ".codex", "config.toml")),
            "model = 'mine'\n",
        )
        self.assertEqual(
            os.readlink(os.path.join(self.checkout, "GEMINI.md")), "/elsewhere"
        )
        self.assertEqual(ownership.load(record)["items"], [])

    def test_a_symlinked_codex_dir_is_foreign_not_unignored(self):
        # Git fails for a path beyond a symlink, so this is decided first.
        elsewhere = os.path.join(self.tmp, "elsewhere")
        os.makedirs(elsewhere)
        os.symlink(elsewhere, os.path.join(self.checkout, ".codex"))
        report = self.link_from_sidecar()
        lines = [
            (state, text)
            for state, text in report.lines
            if text.startswith(os.path.join(self.checkout, ".codex"))
        ]
        self.assertEqual(
            lines,
            [
                (
                    "foreign",
                    f"{os.path.join(self.checkout, '.codex')}/: not a directory the tool made; left alone",
                )
            ],
        )
        self.assertEqual(os.listdir(elsewhere), [])
        self.assertEqual(os.readlink(os.path.join(self.checkout, ".codex")), elsewhere)
        record = ownership.load(os.path.join(self.checkout, ".git"))
        self.assertEqual([i["path"] for i in record["items"]], ["GEMINI.md"])
        self.assertNotIn("deny", self.settings()["permissions"])

    def test_an_unignored_gemini_needs_no_look_at_head(self):
        write(os.path.join(self.checkout, ".gitignore"), "!/GEMINI.md\n")
        real = git_module.tracked

        def tracked(cwd, path):
            if path == conn.GEMINI:
                raise git_module.GitError("HEAD cannot be read")
            return real(cwd, path)

        with mock.patch("oss_sidecar.git.tracked", side_effect=tracked):
            report = self.link_from_sidecar()
        self.assertIn(
            (
                "skipped",
                f"{os.path.join(self.checkout, 'GEMINI.md')}: tracked or not ignored here",
            ),
            report.lines,
        )
        self.assertTrue(
            os.path.isfile(os.path.join(self.checkout, ".codex", "config.toml"))
        )

    def own_codex_with(self, content: bytes) -> None:
        """Make the recorded content of the tool's .codex/config.toml another."""
        git_dir = os.path.join(self.checkout, ".git")
        record = ownership.load(git_dir)
        present(ownership.find_item(record, ".codex"))["sha256"] = ownership.sha256(
            content
        )
        ownership.save(git_dir, record)

    def test_config_toml_is_read_after_moving_other_files_out(self):
        self.link_from_sidecar()
        codex = os.path.join(self.checkout, ".codex")
        config = os.path.join(codex, "config.toml")
        old = b'[sandbox_workspace_write]\nwritable_roots = ["/old"]\n'
        with open(config, "wb") as f:
            f.write(old)
        self.own_codex_with(old)  # so the tool's own, for another sidecar
        write(os.path.join(codex, "a.toml"), "")
        real = link._move_aside

        def move_aside(src, *args):
            moved = real(src, *args)
            if src.endswith("a.toml"):
                write(config, "edited = true\n")  # by someone else meanwhile
            return moved

        with mock.patch("oss_sidecar.link._move_aside", side_effect=move_aside):
            report = link.run(None, self.checkout, interactive=False)
        self.assertEqual(states(report).count("moved"), 2, report.lines)
        self.assert_linked(self.checkout)
        moved = ownership.load(os.path.join(self.checkout, ".git"))["moved"]
        self.assertIn("edited = true\n", [read(p) for p in moved if os.path.isfile(p)])

    def test_config_toml_removed_after_it_was_read_is_written_again(self):
        for content in (
            b'[sandbox_workspace_write]\nwritable_roots = ["/old"]\n',
            b"edited = true\n",
        ):
            with self.subTest(content=content):
                self.link_from_sidecar()
                config = os.path.join(self.checkout, ".codex", "config.toml")
                with open(config, "wb") as f:
                    f.write(content)
                if b"/old" in content:
                    self.own_codex_with(content)  # stale, not changed
                real = items.codex_config_state
                calls = []

                # Called only inside this iteration, but bound early all the same.
                def config_state(*args, real=real, calls=calls, config=config):
                    found = real(*args)
                    calls.append(found)
                    if len(calls) == 2:  # link's read, after inspect_codex's
                        os.unlink(config)  # by someone else, right after the read
                    return found

                with mock.patch(
                    "oss_sidecar.items.codex_config_state", side_effect=config_state
                ):
                    report = link.run(None, self.checkout, interactive=False)
                self.assertEqual(len(calls), 2)
                self.assertNotIn("moved", states(report), report.lines)
                self.assertIn(
                    ("restored", f"{os.path.dirname(config)}/config.toml"), report.lines
                )
                self.assert_linked(self.checkout)

    def test_config_toml_moved_out_under_another_spelling_is_written_again(self):
        self.link_from_sidecar()
        codex = os.path.join(self.checkout, ".codex")
        os.rename(
            os.path.join(codex, "config.toml"), os.path.join(codex, "Config.toml")
        )
        if not os.path.exists(os.path.join(codex, "config.toml")):
            self.skipTest("the file system distinguishes case")
        report = link.run(None, self.checkout, interactive=False)
        self.assertIn("moved", states(report))
        self.assertIn(("created", f"{codex}/config.toml"), report.lines)
        self.assertEqual(os.listdir(codex), ["config.toml"])
        self.assert_linked(self.checkout)

    def test_a_failure_after_writing_settings_still_lets_unlink_clean_up(self):
        real = conn.merge_settings

        def write_then_fail(*args, **kwargs):
            real(*args, **kwargs)
            raise OSError("cut off")

        with (
            mock.patch(
                "oss_sidecar.link.conn.merge_settings", side_effect=write_then_fail
            ),
            self.assertRaises(OSError),
        ):
            self.link_from_sidecar()
        self.link_from_sidecar()
        unlink.run(self.checkout)
        self.assertFalse(os.path.lexists(os.path.join(self.checkout, conn.SETTINGS)))

    def test_link_from_a_checkout_rereads_the_link_under_the_lock(self):
        self.link_from_sidecar()
        real_lock = ownership.lock
        calls = []

        @contextlib.contextmanager
        def unlink_first(common_dir):
            # ownership.lock is shared, so the unlink inside takes this path too.
            calls.append(common_dir)
            if len(calls) == 1:
                unlink.run(self.checkout)
            with real_lock(common_dir):
                yield

        with (
            mock.patch("oss_sidecar.link.ownership.lock", unlink_first),
            self.assertRaises(link.LinkError),
        ):
            link.run(None, self.checkout, interactive=False)
        self.assertFalse(os.path.lexists(os.path.join(self.checkout, "GEMINI.md")))

    def test_per_worktree_settings_follow_a_moved_worktree(self):
        # Claude Code then keeps settings per working directory
        os.environ["HOME"] = self.checkout
        self.link_from_sidecar()
        wt = self.make_topic_worktree()
        link.run(None, wt, interactive=False)
        self.assertTrue(os.path.exists(os.path.join(wt, conn.SETTINGS)))
        moved = wt + "-moved"
        git(self.checkout, "worktree", "move", wt, moved)
        report = unlink.run(self.checkout)
        self.assertFalse(report.attention, report.lines)
        self.assertFalse(os.path.lexists(os.path.join(moved, conn.SETTINGS)))

    def test_locked_worktree_is_cleaned(self):
        self.link_from_sidecar()
        wt = self.make_topic_worktree("--lock")
        link.run(None, self.checkout, interactive=False)
        self.assertTrue(os.path.islink(os.path.join(wt, "GEMINI.md")))
        self.assertFalse(unlink.run(self.checkout).attention)
        self.assertFalse(os.path.lexists(os.path.join(wt, "GEMINI.md")))

    def test_relative_paths_worktree_is_cleaned(self):
        if git_version() < (2, 48):
            self.skipTest("--relative-paths needs Git 2.48")
        self.link_from_sidecar()
        wt = self.make_topic_worktree("--relative-paths")
        link.run(None, self.checkout, interactive=False)
        self.assertFalse(unlink.run(wt).attention)
        self.assertFalse(os.path.lexists(os.path.join(wt, "GEMINI.md")))

    def test_separate_git_dir(self):
        checkout = os.path.join(self.work, "bar")
        meta = os.path.join(self.tmp, "bar.git")
        os.makedirs(checkout)
        git(checkout, "init", "-q", "--separate-git-dir", meta)
        git(checkout, "remote", "add", "origin", "https://github.com/example/bar")
        git(checkout, "commit", "-q", "--allow-empty", "-m", "init")
        store = self.make_sidecar(
            "bar-local", manifest=MANIFEST.replace("/foo", "/bar")
        )
        report = link.run(None, store, interactive=False)
        self.assertFalse(report.attention, report.lines)
        self.assertTrue(os.path.islink(os.path.join(checkout, "GEMINI.md")))

    def test_unlink_keeps_patterns_that_hide_files_left_behind(self):
        self.link_from_sidecar()
        settings = os.path.join(self.checkout, conn.SETTINGS)
        data = self.settings()
        data["permissions"]["allow"] = ["Bash(ls)"]
        write(settings, json.dumps(data))
        report = unlink.run(self.checkout)
        self.assertFalse(report.attention, report.lines)
        # The pattern still hides the file, but outside the tool's block, and no record is left.
        exclude = read(os.path.join(self.checkout, ".git", "info", "exclude"))
        self.assertIn("/.claude/settings.local.json\n", exclude)
        self.assertNotIn("oss-sidecar", exclude)
        self.assertEqual(git(self.checkout, "status", "--porcelain"), "")
        self.assertFalse(
            os.path.exists(ownership.record_path(os.path.join(self.checkout, ".git")))
        )

    def test_unlink_lists_a_stash_with_a_staged_connection_file(self):
        self.link_from_sidecar()
        git(self.checkout, "add", "-f", "GEMINI.md")
        git(self.checkout, "stash", "-q")
        self.assertIn("stash", states(unlink.run(self.checkout)))

    def test_old_git_is_refused(self):
        with (
            mock.patch("oss_sidecar.git.version", return_value=(2, 44, 1)),
            self.assertRaises(Exception) as cm,
        ):
            self.link_from_sidecar()
        self.assertIn("2.45", str(cm.exception))

    def test_dry_run_plans_like_the_real_run_and_writes_nothing(self):
        fresh = self.make_checkout("bar")
        unlink.run(fresh, dry_run=True)
        self.assertFalse(os.path.exists(os.path.join(fresh, ".git", "oss-sidecar")))
        self.link_from_sidecar()
        planned = [
            m
            for s, m in unlink.run(self.checkout, dry_run=True).lines
            if s.startswith("would-")
        ]
        done = [
            m
            for s, m in unlink.run(self.checkout).lines
            if s in ("unset", "removed", "dropped")
        ]
        self.assertEqual(sorted(planned), sorted(done))

    def test_claude_dir_that_is_a_file(self):
        write(os.path.join(self.checkout, ".git", "info", "exclude"), "/.claude\n")
        write(os.path.join(self.checkout, ".claude"), "not a directory\n")
        report = self.link_from_sidecar()
        self.assertIn("foreign", states(report))

    def test_cli_reports_a_missing_checkout_without_a_traceback(self):
        proc = sh(
            [
                "python3",
                "-m",
                "oss_sidecar.cli",
                "link",
                os.path.join(self.work, "nope"),
            ],
            self.store,
            check=False,
            env={
                **os.environ,
                "PYTHONPATH": os.path.join(os.path.dirname(cli.__file__), ".."),
            },
        )
        self.assertEqual(proc.returncode, 2)
        self.assertNotIn(b"Traceback", proc.stderr)

    # --- edge cases found in the second review ----------------------------------

    def test_unlink_removes_a_codex_dir_left_pending(self):
        with (
            mock.patch(
                "oss_sidecar.item_writes.record_codex", side_effect=OSError("cut off")
            ),
            self.assertRaises(OSError),
        ):
            self.link_from_sidecar()
        record = ownership.load(os.path.join(self.checkout, ".git"))
        self.assertEqual(
            present(ownership.find_item(record, conn.CODEX_DIR))["state"], "pending"
        )
        report = unlink.run(self.checkout)
        self.assertFalse(report.attention, report.lines)
        self.assertFalse(os.path.lexists(os.path.join(self.checkout, ".codex")))
        self.assertFalse(
            os.path.exists(ownership.record_path(os.path.join(self.checkout, ".git")))
        )

    def test_a_removed_worktree_does_not_hold_unlink_open(self):
        os.environ["HOME"] = self.checkout  # settings per working directory
        self.link_from_sidecar()
        wt = self.make_topic_worktree()
        link.run(None, wt, interactive=False)
        git(self.checkout, "worktree", "remove", "--force", wt)
        report = unlink.run(self.checkout)
        self.assertFalse(report.attention, report.lines)
        self.assertFalse(
            os.path.exists(ownership.record_path(os.path.join(self.checkout, ".git")))
        )

    def test_tracked_project_files_leave_no_block_behind(self):
        write(os.path.join(self.checkout, "GEMINI.md"), "project rules\n")
        git(self.checkout, "add", "GEMINI.md")
        git(self.checkout, "commit", "-q", "-m", "track")
        self.link_from_sidecar()
        self.assertNotIn(
            "/GEMINI.md", conn.read_exclude_block(os.path.join(self.checkout, ".git"))
        )
        report = unlink.run(self.checkout)
        self.assertNotIn("left", states(report))
        self.assertNotIn(
            "oss-sidecar", read(os.path.join(self.checkout, ".git", "info", "exclude"))
        )

    def test_a_link_already_pointing_at_the_new_sidecar_is_not_held_by_an_old_record(
        self,
    ):
        self.link_from_sidecar()
        old = self.store
        self.store = os.path.join(self.work, "foo-private")
        os.rename(old, self.store)
        gemini = os.path.join(self.checkout, "GEMINI.md")
        os.unlink(gemini)
        os.symlink(os.path.join(self.store, "config.md"), gemini)  # relinked by hand
        report = self.link_from_sidecar(self.checkout)
        self.assertIn("used", states(report))
        self.assertIsNone(
            ownership.find_item(
                ownership.load(os.path.join(self.checkout, ".git")), "GEMINI.md"
            )
        )
        report = unlink.run(self.checkout)
        self.assertNotIn("changed", states(report))

    def test_a_replacement_cut_off_before_the_rename_is_still_the_tools(self):
        self.link_from_sidecar()
        old = self.store
        self.store = os.path.join(self.work, "foo-private")
        os.rename(old, self.store)
        with (
            mock.patch(
                "oss_sidecar.link._replace_symlink", side_effect=OSError("cut off")
            ),
            self.assertRaises(OSError),
        ):
            self.link_from_sidecar(self.checkout)
        self.assertFalse(unlink.run(self.checkout, dry_run=True).attention)
        self.assertIn("replaced", states(self.link_from_sidecar(self.checkout)))
        self.assert_linked(self.checkout)

    def test_replacing_leaves_no_temporary_file_in_the_worktree(self):
        self.link_from_sidecar()
        old = self.store
        self.store = os.path.join(self.work, "foo-private")
        os.rename(old, self.store)
        self.link_from_sidecar(self.checkout)
        self.assertEqual(
            sorted(n for n in os.listdir(self.checkout) if n.startswith("GEMINI")),
            ["GEMINI.md"],
        )

    def test_a_stray_file_in_the_worktrees_dir(self):
        self.link_from_sidecar()
        self.make_topic_worktree()
        write(os.path.join(self.checkout, ".git", "worktrees", ".DS_Store"), "")
        self.assertFalse(unlink.run(self.checkout).attention)

    def test_an_unreadable_record_stops_unlink_before_it_changes_anything(self):
        self.link_from_sidecar()
        write(ownership.record_path(os.path.join(self.checkout, ".git")), "{")
        with self.assertRaises(ownership.RecordError):
            unlink.run(self.checkout)
        self.assertEqual(
            git(self.checkout, "config", "--local", "oss-sidecar.store"), self.store
        )
        proc = sh(
            ["python3", "-m", "oss_sidecar.cli", "unlink"],
            self.checkout,
            check=False,
            env={
                **os.environ,
                "PYTHONPATH": os.path.join(os.path.dirname(cli.__file__), ".."),
            },
        )
        self.assertEqual(proc.returncode, 2)
        self.assertNotIn(b"Traceback", proc.stderr)

    def test_writes_keep_the_file_mode(self):
        exclude = os.path.join(self.checkout, ".git", "info", "exclude")
        os.chmod(exclude, 0o644)
        self.link_from_sidecar()
        self.assertEqual(os.stat(exclude).st_mode & 0o777, 0o644)

    def test_a_symlinked_exclude_stays_a_symlink(self):
        exclude = os.path.join(self.checkout, ".git", "info", "exclude")
        real = os.path.join(self.tmp, "exclude-real")
        os.rename(exclude, real)
        os.symlink(real, exclude)
        self.link_from_sidecar()
        self.assertTrue(os.path.islink(exclude))
        self.assertIn("/GEMINI.md", read(real))

    def test_per_worktree_deny_follows_its_own_codex(self):
        os.environ["HOME"] = self.checkout
        self.link_from_sidecar()
        wt = self.make_topic_worktree()
        link.run(None, wt, interactive=False)
        write(os.path.join(self.checkout, ".codex", "config.toml"), "changed = 1\n")
        unlink.run(self.checkout)
        self.assertFalse(os.path.lexists(os.path.join(wt, conn.SETTINGS)))
        self.assertIn(conn.CODEX_DENY, self.settings()["permissions"]["deny"])

    def test_link_errors_exit_2(self):
        self.link_from_sidecar()
        with (
            mock.patch(
                "oss_sidecar.link.ownership.lock",
                side_effect=PermissionError(13, "Permission denied"),
            ),
            self.assertRaises(OSError),
        ):
            link.run(None, self.checkout, interactive=False)
        with mock.patch(
            "oss_sidecar.cli.link.run",
            side_effect=PermissionError(13, "Permission denied"),
        ):
            self.assertEqual(cli.main(["link"]), 2)

    def test_unlink_handles_a_subsection_with_spaces(self):
        self.link_from_sidecar()
        git(self.checkout, "config", "--local", "oss-sidecar.my sidecar.skip", "true")
        self.assertFalse(unlink.run(self.checkout).attention)
        self.assertEqual(
            git(
                self.checkout,
                "config",
                "--local",
                "--get-regexp",
                "^oss-sidecar",
                check=False,
            ),
            "",
        )

    # --- edge cases found in the third review -----------------------------------

    def test_items_cut_off_before_done_follow_a_moved_sidecar(self):
        self.link_from_sidecar()
        record_dir = os.path.join(self.checkout, ".git")
        data = ownership.load(record_dir)
        for item in data["items"]:
            if item["path"] == "GEMINI.md":
                item["state"] = "pending"
        data["items"] = [
            i
            if i["path"] != ".codex"
            else {"path": ".codex", "kind": "codex", "state": "pending"}
            for i in data["items"]
        ]
        ownership.save(record_dir, data)
        old = self.store
        self.store = os.path.join(self.work, "foo-private")
        os.rename(old, self.store)
        report = self.link_from_sidecar(self.checkout)
        self.assertNotIn("foreign", states(report), report.lines)
        self.assertNotIn("moved", states(report), report.lines)
        self.assert_linked(self.checkout)

    def test_dry_run_matches_unlink_after_a_worktree_was_removed(self):
        os.environ["HOME"] = self.checkout
        self.link_from_sidecar()
        wt = self.make_topic_worktree()
        link.run(None, wt, interactive=False)
        git(self.checkout, "worktree", "remove", "--force", wt)
        planned = unlink.run(self.checkout, dry_run=True)
        self.assertFalse(planned.attention, planned.lines)
        self.assertFalse(unlink.run(self.checkout).attention)

    def test_an_unreadable_worktree_record_stops_link_before_it_changes_anything(self):
        wt = self.make_topic_worktree()
        gd = git(wt, "rev-parse", "--absolute-git-dir")
        write(ownership.record_path(gd), "{")
        with self.assertRaises(ownership.RecordError):
            self.link_from_sidecar()
        self.assertEqual(
            git(
                self.checkout,
                "config",
                "--local",
                "--get-regexp",
                "^oss-sidecar",
                check=False,
            ),
            "",
        )
        self.assertFalse(os.path.lexists(os.path.join(self.checkout, "GEMINI.md")))

    def test_the_cli_shows_what_was_done_before_an_error(self):
        real = conn.merge_settings

        def write_then_fail(*args, **kwargs):
            real(*args, **kwargs)
            raise OSError("cut off")

        err = io.StringIO()
        with (
            mock.patch(
                "oss_sidecar.link.conn.merge_settings", side_effect=write_then_fail
            ),
            mock.patch("os.getcwd", return_value=self.store),
            contextlib.redirect_stderr(err),
        ):
            self.assertEqual(cli.main(["link"]), 2)
        self.assertIn("created", err.getvalue())
        self.assertIn("cut off", err.getvalue())

    def test_a_dangling_symlinked_exclude_is_a_clear_error(self):
        exclude = os.path.join(self.checkout, ".git", "info", "exclude")
        os.unlink(exclude)
        os.symlink(os.path.join(self.tmp, "missing", "exclude"), exclude)
        with self.assertRaises(FileNotFoundError) as cm:
            self.link_from_sidecar()
        self.assertIn("whose directory does not exist", str(cm.exception))

    def test_no_hand_over_note_for_a_line_already_gone(self):
        self.link_from_sidecar()
        common = os.path.join(self.checkout, ".git")
        conn.edit_exclude_block(common, lambda b: [x for x in b if x != "/GEMINI.md"])
        os.unlink(os.path.join(self.checkout, "GEMINI.md"))
        write(os.path.join(self.checkout, "GEMINI.md"), "mine\n")
        report = unlink.run(self.checkout)
        self.assertFalse(any("stays in" in m for _, m in report.lines), report.lines)

    def test_legacy_pointer_is_reported(self):
        os.symlink(
            os.path.join(self.store, "config.md"),
            os.path.join(self.checkout, "CLAUDE.local.md"),
        )
        write(
            os.path.join(self.checkout, ".git", "info", "exclude"), "/CLAUDE.local.md\n"
        )
        report = self.link_from_sidecar()
        self.assertIn("legacy", states(report))


if __name__ == "__main__":
    unittest.main()
