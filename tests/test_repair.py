import contextlib
import json
import os
from unittest import mock

from helpers import RepoTestCase, call_hook, git, hook_payload, present, read, write

from oss_sidecar import connection as conn
from oss_sidecar import git as git_module
from oss_sidecar import link, ownership, repair, unlink

SESSION = "s1"


class RepairTest(RepoTestCase):
    def setUp(self):
        super().setUp()
        self.checkout, self.store = self.make_linked()
        self.codex = os.path.join(self.checkout, ".codex")
        self.config = os.path.join(self.codex, "config.toml")
        self.want = conn.codex_config(self.store).decode()
        self.common = os.path.join(self.checkout, ".git")

    def call(self, event="SessionStart", agent="claude", cwd=None, **payload):
        cwd = cwd or self.checkout
        return call_hook(
            agent, event, hook_payload(agent, cwd, SESSION, **payload), cwd
        )

    def notices(self, out):
        return out.get("systemMessage", "").splitlines()

    def bash(self, cwd=None):
        return self.call(
            "PostToolUse",
            cwd=cwd,
            tool_name="Bash",
            tool_input={"command": "true"},
            tool_response={},
        )

    def add_worktree(self):
        return self.make_worktree(self.checkout, "foo-wt", "foo-wt")

    def record(self, worktree):
        return ownership.load(
            git(worktree, "rev-parse", "--path-format=absolute", "--git-dir")
        )

    def drop_deny(self):
        settings = os.path.join(self.checkout, conn.SETTINGS)
        data = json.loads(read(settings))
        data["permissions"].pop("deny")
        write(settings, json.dumps(data))

    def moved(self):
        return ownership.load(self.common).get("moved", [])

    def invalidate_link_record(self):
        record = ownership.load(self.common)
        record["store"] = "/elsewhere"
        ownership.save(self.common, record)

    def mark_codex_pending(self):
        record = ownership.load(self.common)
        ownership.put_item(
            record, {"path": conn.CODEX_DIR, "kind": "codex", "state": "pending"}
        )
        ownership.save(self.common, record)

    @contextlib.contextmanager
    def hold_clone_lock(self):
        with mock.patch.object(repair, "LOCK_WAIT", 0), ownership.lock(self.common):
            yield


class SessionStartTest(RepairTest):
    def test_a_new_worktree_gets_its_items(self):
        wt = self.add_worktree()
        out = self.call(cwd=wt)
        gemini = os.path.join(wt, "GEMINI.md")
        self.assert_connection_items(wt, self.store)
        self.assertEqual(
            self.notices(out),
            [
                f"oss-sidecar: created {gemini} -> {os.path.join(self.store, 'config.md')}; Antigravity reads it from its next session.",
                f"oss-sidecar: created {wt}/.codex/config.toml; Codex reads it from its next session.",
            ],
        )
        record = self.record(wt)
        self.assertEqual(
            sorted((i["path"], i["state"]) for i in record["items"]),
            [(".codex", "done"), ("GEMINI.md", "done")],
        )
        # The tool owns what the hook made: link leaves it as it is, and unlink removes it.
        report = link.run(None, wt, interactive=False)
        self.assertFalse(report.attention, report.lines)
        unlink.run(wt)
        self.assertFalse(os.path.lexists(gemini))
        self.assertFalse(os.path.lexists(os.path.join(wt, ".codex")))

    def test_the_pointer_is_chosen_before_gemini_is_made(self):
        wt = self.add_worktree()
        out = self.call(cwd=wt, agent="antigravity")
        [step] = out["injectSteps"]
        self.assertIn("config.md", step["systemMessage"]["systemMessage"])
        self.assertTrue(os.path.islink(os.path.join(wt, "GEMINI.md")))

    def test_no_codex_without_the_deny(self):
        self.drop_deny()
        wt = self.add_worktree()
        out = self.call(cwd=wt)
        self.assertFalse(os.path.lexists(os.path.join(wt, ".codex")))
        settings = os.path.join(self.checkout, conn.SETTINGS)
        self.assertIn(
            f"oss-sidecar: {wt}/.codex/ was not created, since {settings} lacks {conn.CODEX_DENY}; run `sidecar link`.",
            self.notices(out),
        )
        self.assertTrue(os.path.islink(os.path.join(wt, "GEMINI.md")))

    def test_nothing_is_repaired_toward_an_unverified_sidecar(self):
        wt = self.add_worktree()
        self.invalidate_link_record()
        out = self.call(cwd=wt)
        self.assertFalse(os.path.lexists(os.path.join(wt, "GEMINI.md")))
        self.assertFalse(os.path.lexists(os.path.join(wt, ".codex")))
        self.assertIn("has not verified", out["systemMessage"])

    def test_nothing_is_repaired_for_a_newer_manifest(self):
        wt = self.add_worktree()
        manifest = os.path.join(self.store, ".sidecar", "manifest.toml")
        write(manifest, read(manifest).replace("version = 1", "version = 99"))
        self.call(cwd=wt)
        self.assertFalse(os.path.lexists(os.path.join(wt, "GEMINI.md")))

    def test_a_busy_lock_skips_repair(self):
        wt = self.add_worktree()
        with self.hold_clone_lock():
            out = self.call(cwd=wt)
        self.assertFalse(os.path.lexists(os.path.join(wt, "GEMINI.md")))
        self.assertNotIn("hook failed", out.get("systemMessage", ""))
        self.call(cwd=wt)
        self.assertTrue(os.path.islink(os.path.join(wt, "GEMINI.md")))

    def test_a_settled_worktree_takes_no_lock(self):
        real = ownership.lock
        with mock.patch.object(ownership, "lock", side_effect=real) as lock:
            self.assertNotIn("systemMessage", self.call())
        lock.assert_not_called()
        # Anything not as the tool made it takes the full path.
        os.unlink(os.path.join(self.checkout, "GEMINI.md"))
        with mock.patch.object(ownership, "lock", side_effect=real) as lock:
            self.call()
        lock.assert_called_once()

    def test_a_failure_on_the_fast_path_is_a_problem_not_a_hook_failure(self):
        with mock.patch.object(
            conn,
            "settings_missing",
            side_effect=PermissionError(13, "Permission denied"),
        ):
            out = self.call()
        self.assertTrue(
            any("could not finish repairing" in n for n in self.notices(out)), out
        )
        self.assertNotIn("hook failed", out.get("systemMessage", ""))

    def test_a_worktree_that_stopped_being_one_is_not_repaired(self):
        wt = self.add_worktree()
        real_lock, real_toplevel = ownership.lock, git_module.toplevel
        locked = []

        @contextlib.contextmanager
        def lock(*args, **kwargs):
            with real_lock(*args, **kwargs):
                locked.append(True)
                yield

        def toplevel(cwd):
            # Under the lock, as if wt had become a plain directory of the main checkout.
            return self.checkout if locked and cwd == wt else real_toplevel(cwd)

        with (
            mock.patch.object(ownership, "lock", side_effect=lock),
            mock.patch.object(git_module, "toplevel", side_effect=toplevel),
        ):
            self.call(cwd=wt)
        self.assertTrue(locked)
        self.assertFalse(os.path.lexists(os.path.join(wt, "GEMINI.md")))

    def test_a_changed_config_is_moved_aside_and_restored(self):
        write(self.config, "sandbox_mode = 'danger-full-access'\n")
        out = self.call()
        self.assertEqual(read(self.config), self.want)
        [moved] = self.moved()
        self.assertEqual(read(moved), "sandbox_mode = 'danger-full-access'\n")
        self.assertIn(
            f"oss-sidecar: restored {self.config}; the changed file is now {moved}.",
            self.notices(out),
        )
        self.assertFalse(repair.codex_drifted(self.checkout))

    def test_a_missing_config_is_written_again(self):
        os.unlink(self.config)
        out = self.call()
        self.assertEqual(read(self.config), self.want)
        self.assertIn(f"oss-sidecar: restored {self.config}.", self.notices(out))
        self.assertEqual(self.moved(), [])

    def test_a_changed_config_stays_without_a_usable_state_dir(self):
        write(os.path.join(self.store, ".gitignore"), "translations/\n")
        write(self.config, "changed = 1\n")
        out = self.call()
        self.assertEqual(read(self.config), "changed = 1\n")
        self.assertTrue(
            any("stays until the sidecar's .state/" in n for n in self.notices(out))
        )

    def test_other_files_are_left_for_link(self):
        write(os.path.join(self.codex, "rules", "x.rules"), "allow\n")
        out = self.call()
        self.assertIn(
            f"oss-sidecar: {self.codex}/rules was not written by the tool; `sidecar link` moves it aside.",
            self.notices(out),
        )
        self.assertTrue(os.path.exists(os.path.join(self.codex, "rules", "x.rules")))

    def test_a_missing_deny_is_reported_where_the_tool_owns_codex(self):
        self.drop_deny()
        out = self.call()
        settings = os.path.join(self.checkout, conn.SETTINGS)
        self.assertIn(
            f"oss-sidecar: {settings} lacks {conn.CODEX_DENY} for the tool's {self.codex}/; `sidecar link` adds it.",
            self.notices(out),
        )

    def test_items_the_tool_made_and_lost_are_reported_not_made_again(self):
        os.unlink(os.path.join(self.checkout, "GEMINI.md"))
        os.unlink(self.config)
        os.rmdir(self.codex)
        out = self.call()
        self.assertFalse(os.path.lexists(os.path.join(self.checkout, "GEMINI.md")))
        self.assertFalse(os.path.lexists(self.codex))
        self.assertIn(
            f"oss-sidecar: {self.checkout}/GEMINI.md, which the tool made, is gone; `sidecar link` makes it again.",
            self.notices(out),
        )
        self.assertIn(
            f"oss-sidecar: {self.codex}/, which the tool made, is gone; `sidecar link` makes it again.",
            self.notices(out),
        )

    def test_a_stale_gemini_is_reported(self):
        gemini = os.path.join(self.checkout, "GEMINI.md")
        common = os.path.join(self.checkout, ".git")
        record = ownership.load(common)
        present(ownership.find_item(record, "GEMINI.md"))["target"] = "/old/config.md"
        ownership.save(common, record)
        os.unlink(gemini)
        os.symlink("/old/config.md", gemini)
        out = self.call()
        self.assertEqual(os.readlink(gemini), "/old/config.md")
        self.assertIn(
            f"oss-sidecar: {gemini} points at /old/config.md, not at this sidecar; `sidecar link` replaces it.",
            self.notices(out),
        )

    def test_foreign_codex_is_reported_and_left_alone(self):
        wt = self.add_worktree()
        write(os.path.join(wt, ".codex", "config.toml"), "model = 'x'\n")
        out = self.call(cwd=wt, agent="codex")
        self.assertEqual(
            read(os.path.join(wt, ".codex", "config.toml")), "model = 'x'\n"
        )
        self.assertIn(
            f"oss-sidecar: {wt}/.codex/ holds content the tool did not write, and Codex loads it; left alone. Run `sidecar doctor`.",
            self.notices(out),
        )
        self.assertIsNone(ownership.find_item(self.record(wt), conn.CODEX_DIR))

    def test_a_symlinked_codex_is_reported(self):
        wt = self.add_worktree()
        os.makedirs(os.path.join(self.work, "elsewhere"))
        os.symlink(os.path.join(self.work, "elsewhere"), os.path.join(wt, ".codex"))
        out = self.call(cwd=wt)
        self.assertEqual(os.listdir(os.path.join(self.work, "elsewhere")), [])
        self.assertTrue(
            any("is not a directory the tool made" in n for n in self.notices(out))
        )

    def test_a_tracked_codex_is_left_alone(self):
        wt = self.add_worktree()
        write(os.path.join(wt, ".codex", "config.toml"), "model = 'x'\n")
        git(wt, "add", "-f", ".codex/config.toml")
        git(wt, "commit", "-q", "-m", "track")
        out = self.call(cwd=wt)
        self.assertFalse(any(".codex" in n for n in self.notices(out)))
        self.assertEqual(
            read(os.path.join(wt, ".codex", "config.toml")), "model = 'x'\n"
        )

    def test_a_directory_swapped_in_after_mkdir_is_not_written_through(self):
        wt = self.add_worktree()
        elsewhere = os.path.join(self.work, "elsewhere")
        os.makedirs(elsewhere)
        real = os.mkdir

        def mkdir(path, *args, **kwargs):
            real(path, *args, **kwargs)
            if isinstance(path, str) and path.endswith(".codex"):
                os.rmdir(path)
                os.symlink(elsewhere, path)

        with mock.patch("oss_sidecar.item_writes.os.mkdir", side_effect=mkdir):
            out = self.call(cwd=wt)
        self.assertEqual(os.listdir(elsewhere), [])
        self.assertTrue(
            any("could not finish repairing" in n for n in self.notices(out)), out
        )
        self.assertNotIn("hook failed", out.get("systemMessage", ""))

    def test_a_path_taken_meanwhile_drops_the_pending_entry(self):
        wt = self.add_worktree()
        real = os.mkdir

        def mkdir(path, *args, **kwargs):
            real(path, *args, **kwargs)  # someone else's, just before ours
            if isinstance(path, str) and path.endswith(".codex"):
                raise FileExistsError(path)

        with mock.patch("oss_sidecar.item_writes.os.mkdir", side_effect=mkdir):
            self.call(cwd=wt)
        self.assertIsNone(ownership.find_item(self.record(wt), conn.CODEX_DIR))
        self.assertTrue(os.path.isdir(os.path.join(wt, ".codex")))

    def test_no_codex_where_settings_are_kept_per_working_directory(self):
        wt = self.add_worktree()
        with mock.patch(
            "oss_sidecar.connection.settings_per_worktree", return_value=True
        ):
            out = self.call(cwd=wt)
        self.assertFalse(os.path.lexists(os.path.join(wt, ".codex")))
        self.assertIn(
            f"oss-sidecar: {wt}/.codex/ was not created, since the hook cannot tell which settings.local.json "
            "Claude Code reads here; run `sidecar link`.",
            self.notices(out),
        )

    def test_an_unfinished_codex_is_completed_only_behind_the_deny(self):
        os.unlink(self.config)
        self.mark_codex_pending()
        self.drop_deny()
        out = self.call()
        self.assertFalse(os.path.exists(self.config))
        self.assertTrue(any("was left unfinished" in n for n in self.notices(out)), out)
        link.run(None, self.checkout, interactive=False)
        self.assertEqual(read(self.config), self.want)

    def test_a_written_but_unrecorded_config_is_recorded(self):
        self.mark_codex_pending()
        self.call()
        item = present(ownership.find_item(ownership.load(self.common), conn.CODEX_DIR))
        self.assertEqual(item["state"], "done")
        self.assertFalse(repair.codex_drifted(self.checkout, self.store))

    def test_a_retargeted_gemini_is_reported(self):
        gemini = os.path.join(self.checkout, "GEMINI.md")
        os.unlink(gemini)
        os.symlink("/mine.md", gemini)
        out = self.call()
        self.assertEqual(os.readlink(gemini), "/mine.md")
        self.assertIn(
            f"oss-sidecar: {gemini} was changed after the tool made it, and is left alone; run `sidecar doctor`.",
            self.notices(out),
        )

    def test_a_config_toml_directory_is_left_for_link(self):
        os.unlink(self.config)
        os.makedirs(os.path.join(self.config, "inner"))
        out = self.call()
        self.assertTrue(os.path.isdir(self.config))
        self.assertIn(
            f"oss-sidecar: {self.config} is not a file; `sidecar link` moves it aside.",
            self.notices(out),
        )

    def test_codex_and_antigravity_restore_at_session_start(self):
        for agent in ("codex", "antigravity"):
            with self.subTest(agent=agent):
                write(self.config, "changed = 1\n")
                self.call(agent=agent)
                self.assertEqual(read(self.config), self.want)


class AfterToolsTest(RepairTest):
    def test_a_shell_change_is_restored_after_the_tool_call(self):
        write(self.config, "changed = 1\n")
        out = self.bash()
        self.assertEqual(read(self.config), self.want)
        [moved] = self.moved()
        self.assertEqual(
            self.notices(out),
            [f"oss-sidecar: restored {self.config}; the changed file is now {moved}."],
        )

    def test_a_write_tool_change_is_restored(self):
        write(self.config, "changed = 1\n")
        self.call(
            "PostToolUse",
            tool_name="Write",
            tool_input={"file_path": self.config, "content": "changed = 1\n"},
            tool_response={},
        )
        self.assertEqual(read(self.config), self.want)

    def test_a_swapped_codex_is_not_moved_out_of(self):
        write(self.config, "changed = 1\n")
        with mock.patch(
            "oss_sidecar.item_writes.check_owned", side_effect=OSError("swapped")
        ):
            out = self.bash()
        self.assertEqual(read(self.config), "changed = 1\n")
        self.assertEqual(self.moved(), [])
        self.assertTrue(
            any(
                "could not finish repairing" in n and "swapped" in n
                for n in self.notices(out)
            ),
            out,
        )

    def test_stop_restores_too(self):
        os.unlink(self.config)
        out = self.call("Stop", stop_hook_active=False)
        self.assertEqual(read(self.config), self.want)
        self.assertIn(f"oss-sidecar: restored {self.config}.", self.notices(out))

    def test_from_a_subdirectory(self):
        sub = os.path.join(self.checkout, "sub")
        os.makedirs(sub)
        write(self.config, "changed = 1\n")
        self.bash(cwd=sub)
        self.assertEqual(read(self.config), self.want)

    def test_in_a_linked_worktree(self):
        wt = self.add_worktree()
        self.call(cwd=wt)
        config = os.path.join(wt, ".codex", "config.toml")
        write(config, "changed = 1\n")
        self.assertTrue(repair.codex_drifted(wt))
        self.bash(cwd=wt)
        self.assertEqual(read(config), self.want)

    def test_a_problem_is_told_once_until_it_clears(self):
        extra = os.path.join(self.codex, "a.toml")
        write(extra, "")
        told = f"oss-sidecar: {self.codex}/a.toml was not written by the tool; `sidecar link` moves it aside."
        self.assertEqual(self.notices(self.bash()), [told])
        self.assertEqual(self.bash(), {})
        os.unlink(extra)
        self.call("Stop", stop_hook_active=False)
        write(extra, "")
        self.assertEqual(self.notices(self.bash()), [told])

    def test_other_agents_restore_only_at_session_start(self):
        write(self.config, "changed = 1\n")
        self.call(
            "PostToolUse",
            agent="codex",
            tool_name="apply_patch",
            tool_input={"command": "x"},
            tool_response="",
        )
        self.call("Stop", agent="codex", stop_hook_active=False)
        self.assertEqual(read(self.config), "changed = 1\n")

    def test_no_restore_toward_an_unverified_sidecar(self):
        self.invalidate_link_record()
        write(self.config, "changed = 1\n")
        self.bash()
        self.assertEqual(read(self.config), "changed = 1\n")

    def test_a_replaced_codex_is_reported_not_restored(self):
        os.rename(self.codex, self.codex + ".old")
        write(self.config, "changed = 1\n")
        out = self.bash()
        self.assertEqual(read(self.config), "changed = 1\n")
        self.assertEqual(
            self.notices(out),
            [
                f"oss-sidecar: {self.codex}/ is no longer the directory the tool made, and Codex loads it; left alone. Run `sidecar doctor`."
            ],
        )

    def test_no_drift_starts_no_git(self):
        with mock.patch.object(
            repair, "codex_drifted", wraps=repair.codex_drifted
        ) as drifted:
            self.assertFalse(
                repair.drift_near(
                    [self.checkout, os.path.join(self.checkout, "missing")]
                )
            )
        drifted.assert_called_once_with(self.checkout)
        with mock.patch("oss_sidecar.git.run") as run:
            self.assertEqual(self.bash(), {})
        run.assert_not_called()

    def test_a_problem_told_at_session_start_is_not_told_again(self):
        extra = os.path.join(self.codex, "a.toml")
        write(extra, "")
        os.unlink(os.path.join(self.checkout, "GEMINI.md"))
        first = self.notices(self.call())
        self.assertTrue(any("a.toml" in n for n in first), first)
        self.assertTrue(any("GEMINI.md" in n for n in first), first)
        self.assertEqual(self.bash(), {})
        # Each session start, resume and compaction included, tells them all.
        self.assertEqual(self.notices(self.call()), first)

    def test_a_relink_cut_off_is_caught_by_stop(self):
        old = conn.codex_config("/old-local")
        common = os.path.join(self.checkout, ".git")
        with open(self.config, "wb") as f:
            f.write(old)
        record = ownership.load(common)
        present(ownership.find_item(record, ".codex"))["sha256"] = ownership.sha256(old)
        ownership.save(common, record)
        self.assertFalse(repair.codex_drifted(self.checkout))  # as recorded
        # not for this sidecar
        self.assertTrue(repair.codex_drifted(self.checkout, self.store))
        self.call("Stop", stop_hook_active=False)
        self.assertEqual(read(self.config), self.want)
        self.assertEqual(self.moved(), [])  # the tool's own earlier content goes

    def test_a_repair_that_did_not_look_keeps_no_state(self):
        self.invalidate_link_record()
        write(self.config, "changed = 1\n")
        self.assertEqual(self.bash(), {})
        self.assertFalse(os.path.exists(os.path.join(self.store, ".state", "sessions")))

    def test_a_busy_lock_keeps_what_was_told(self):
        write(os.path.join(self.codex, "a.toml"), "")
        self.assertTrue(self.notices(self.bash()))
        with self.hold_clone_lock():
            self.call("Stop", stop_hook_active=False)
        self.assertEqual(self.bash(), {})

    def test_a_failure_while_repairing_still_tells_what_was_done(self):
        wt = self.add_worktree()
        with mock.patch(
            "oss_sidecar.item_writes.record_codex", side_effect=OSError("disk full")
        ):
            out = self.call(cwd=wt)
        notices = self.notices(out)
        self.assertTrue(any(f"created {wt}/GEMINI.md" in n for n in notices), notices)
        self.assertTrue(
            any(
                "could not finish repairing" in n and "disk full" in n for n in notices
            ),
            notices,
        )
        self.assertNotIn("hook failed", out.get("systemMessage", ""))


class WritesTest(RepairTest):
    def test_stale_content_changed_since_it_was_read_is_kept(self):
        from oss_sidecar import item_writes, items

        record = ownership.load(self.common)
        item = present(ownership.find_item(record, conn.CODEX_DIR))
        write(self.config, "edited = 1\n")
        with self.assertRaises(OSError):
            item_writes.write_codex_config(
                self.codex,
                item,
                items.STALE,
                self.want.encode(),
                record,
                self.common,
                read=b"old",
            )
        self.assertEqual(read(self.config), "edited = 1\n")

    def test_check_owned_refuses_another_directory(self):
        from oss_sidecar import item_writes

        item = present(ownership.find_item(ownership.load(self.common), conn.CODEX_DIR))
        item_writes.check_owned(self.codex, item)
        os.rename(self.codex, self.codex + ".old")
        os.mkdir(self.codex)
        with self.assertRaises(OSError):
            item_writes.check_owned(self.codex, item)

    def test_a_taken_path_puts_back_the_entry_it_replaced(self):
        from oss_sidecar import item_writes

        record = ownership.load(self.common)
        before = dict(present(ownership.find_item(record, conn.CODEX_DIR)))
        with self.assertRaises(FileExistsError):
            item_writes.create_codex(
                self.codex, self.want.encode(), record, self.common
            )
        self.assertEqual(
            ownership.find_item(ownership.load(self.common), conn.CODEX_DIR), before
        )

    def test_link_reports_a_restore_it_could_not_record(self):
        from oss_sidecar.report import Report

        write(self.config, "changed = 1\n")
        report = Report()
        with (
            mock.patch(
                "oss_sidecar.item_writes.record_codex", side_effect=OSError("disk full")
            ),
            self.assertRaises(OSError),
        ):
            link.run(None, self.checkout, interactive=False, report=report)
        self.assertIn(("restored", f"{self.codex}/config.toml"), report.lines)


class GitDirTest(RepoTestCase):
    def test_read_from_dot_git(self):
        checkout = self.make_checkout(remote=None)
        self.assertEqual(
            git_module.git_dir_from_marker(checkout), os.path.join(checkout, ".git")
        )
        wt = self.make_worktree(checkout, "foo-wt", "topic")
        self.assertEqual(
            os.path.realpath(present(git_module.git_dir_from_marker(wt))),
            os.path.realpath(
                git(wt, "rev-parse", "--path-format=absolute", "--git-dir")
            ),
        )
        self.assertIsNone(git_module.git_dir_from_marker(self.work))

    def test_a_relative_gitdir_resolves_symlinks_before_dot_dot(self):
        real = os.path.join(self.work, "real")
        os.makedirs(os.path.join(real, "sub"))
        os.makedirs(os.path.join(real, "meta"))
        worktree = os.path.join(self.work, "wt")
        os.makedirs(worktree)
        os.symlink(os.path.join(real, "sub"), os.path.join(worktree, "alias"))
        write(os.path.join(worktree, ".git"), "gitdir: alias/../meta\n")
        self.assertEqual(
            git_module.git_dir_from_marker(worktree), os.path.join(real, "meta")
        )

    def test_drift_is_looked_for_along_the_physical_path(self):
        checkout, _store = self.make_linked()
        os.symlink(os.path.join(checkout, "sub"), os.path.join(self.work, "into-sub"))
        os.makedirs(os.path.join(checkout, "sub"))
        write(os.path.join(checkout, ".codex", "config.toml"), "changed = 1\n")
        self.assertTrue(repair.drift_near([os.path.join(self.work, "into-sub")]))
