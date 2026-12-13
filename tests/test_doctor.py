import contextlib
import io
import json
import os
import shutil
import sys
from unittest import mock

from helpers import (
    MANIFEST,
    RepoTestCase,
    found,
    git,
    git_version,
    read,
    run_cli,
    stage_codex_rule,
    write,
    write_codex_trust,
    write_executable,
)

from oss_sidecar import agents as ag
from oss_sidecar import cli, codex_access, codex_live, doctor, link, ownership, prelude
from oss_sidecar import connection as conn
from oss_sidecar.agents import codex
from oss_sidecar.modules import guard
from oss_sidecar.report import Report

CODEX_EVENT_NAMES = {
    "SessionStart": ("sessionStart", "session_start"),
    "UserPromptSubmit": ("userPromptSubmit", "user_prompt_submit"),
    "PostToolUse": ("postToolUse", "post_tool_use"),
    "Stop": ("stop", "stop"),
}


class LinkedTestCase(RepoTestCase):
    def setUp(self):
        super().setUp()
        self.checkout, self.store = self.make_linked()
        exe = os.path.join(self.tmp, "bin", "sidecar")
        write_executable(exe, "#!/bin/sh\n")
        self.register_guard(exe)

    def doctor(self, cwd=None, **kwargs):
        return doctor.run(cwd or self.checkout, **kwargs)

    def main(self, *argv, cwd=None):
        return run_cli(cwd or self.checkout, "doctor", *argv)


class DoctorTest(LinkedTestCase):
    def test_a_fresh_link_needs_nothing(self):
        report = self.doctor()
        self.assertFalse(report.attention, report.lines)
        self.assertIn(f"the link to {self.store}", found(report, "ok"))
        self.assertIn(os.path.join(self.checkout, "GEMINI.md"), found(report, "ok"))
        self.assertIn(os.path.join(self.checkout, ".codex") + "/", found(report, "ok"))
        self.assertIn(os.path.join(self.checkout, conn.SETTINGS), found(report, "ok"))
        code, out, _ = self.main()
        self.assertEqual(code, 0)
        self.assertTrue(out.startswith("ok"))

    def test_items_hidden_only_by_info_exclude_are_noted(self):
        notes = found(self.doctor(), "note")
        self.assertTrue(
            any(
                n.startswith(os.path.join(self.checkout, "GEMINI.md") + ": hidden by")
                for n in notes
            ),
            notes,
        )
        self.assertTrue(
            any(
                n.startswith(os.path.join(self.checkout, ".codex") + "/: hidden by")
                for n in notes
            ),
            notes,
        )

    def test_a_public_gitignore_needs_no_note(self):
        checkout = self.make_checkout(
            "bar",
            remote="https://github.com/example/bar.git",
            gitignore="/GEMINI.md\n/.codex/\n/.claude/settings.local.json\n",
        )
        store = self.make_sidecar(
            "bar-local", manifest='version = 1\npublic = "github.com/example/bar"\n'
        )
        link.run(None, store, interactive=False)
        notes = found(self.doctor(checkout), "note")
        if git_version() < guard.CONFIG_HOOKS:
            # doctor notes that it cannot check the guard
            notes = [n for n in notes if "runs no hooks from the config" not in n]
        self.assertEqual(notes, [])

    def test_missing_and_changed_items(self):
        os.unlink(os.path.join(self.checkout, "GEMINI.md"))
        write(os.path.join(self.checkout, ".codex", "config.toml"), "# edited\n")
        write(os.path.join(self.checkout, ".codex", "rules.toml"), "")
        report = self.doctor()
        self.assertEqual(
            found(report, "missing"),
            [
                f"{os.path.join(self.checkout, 'GEMINI.md')}: the tool made it, and it is gone; sidecar link creates it"
            ],
        )
        self.assertEqual(len(found(report, "changed")), 1)
        self.assertEqual(len(found(report, "foreign")), 1)
        self.assertTrue(report.attention)
        self.assertFalse(report.incomplete)
        # doctor changes nothing.
        self.assertFalse(os.path.lexists(os.path.join(self.checkout, "GEMINI.md")))
        self.assertEqual(self.main()[0], 1)

    def test_foreign_and_identical_items(self):
        # A record that lost the items: the symlink is the tool's content, but
        # not the tool's, and the .codex/ holds someone else's. (Replacing the
        # directory instead would not do on Linux, which may reuse its inode
        # and reports no birth time, so the fingerprint still matches.)
        git_dir = git(self.checkout, "rev-parse", "--absolute-git-dir")
        record = ownership.load(git_dir)
        ownership.drop_item(record, "GEMINI.md")
        ownership.drop_item(record, ".codex")
        ownership.save(git_dir, record)
        write(os.path.join(self.checkout, ".codex", "config.toml"), "model = 'x'\n")
        report = self.doctor()
        self.assertEqual(len(found(report, "used")), 1)
        self.assertEqual(
            found(report, "foreign"),
            [
                f"{os.path.join(self.checkout, '.codex')}/: holds content the tool did not write; left alone, and sidecar codex refuses until it is gone"
            ],
        )

    def test_lost_settings_entry(self):
        path = os.path.join(self.checkout, conn.SETTINGS)
        write(path, json.dumps({"permissions": {"allow": ["Bash(ls)"]}}))
        report = self.doctor()
        # the directory and the deny for .codex/
        self.assertEqual(len(found(report, "lost")), 2)

    def test_a_link_that_fails_its_check_cannot_be_checked(self):
        git(
            self.checkout,
            "remote",
            "set-url",
            "origin",
            "https://github.com/example/other.git",
        )
        report = self.doctor()
        self.assertTrue(report.incomplete)
        self.assertIn(
            "no remote matches github.com/example/foo", found(report, "failed")[0]
        )
        self.assertEqual(self.main()[0], 2)

    def test_unverified_link(self):
        other = self.make_sidecar("foo-local-2")
        git(self.checkout, "config", "--local", link.STORE_KEY, other)
        report = self.doctor()
        self.assertEqual(len(found(report, "unverified")), 1)
        self.assertIn(f"it verified {self.store}", found(report, "unverified")[0])

    def test_unfinished_unlink(self):
        git(self.checkout, "config", "--local", "--unset", link.STORE_KEY)
        report = self.doctor()
        self.assertEqual(len(found(report, "unfinished")), 1)
        self.assertEqual(self.main()[0], 1)

    def test_unreadable_record(self):
        write(
            ownership.record_path(
                git(self.checkout, "rev-parse", "--absolute-git-dir")
            ),
            "{",
        )
        report = self.doctor()
        self.assertTrue(report.incomplete)
        self.assertEqual(len(found(report, "unreadable")), 1)

    def test_unlinked_repository_is_refused_without_global(self):
        other = self.make_checkout("bar")
        code, _, err = self.main(cwd=other)
        self.assertEqual(code, 2)
        self.assertIn("neither a sidecar nor a linked checkout", err)

    def test_provisional_binding(self):
        checkout = self.make_checkout("baz", remote=None)
        store = self.make_sidecar(
            "baz-local", manifest='version = 1\npublic = "github.com/example/baz"\n'
        )
        link.run(checkout, store, interactive=False)
        self.assertEqual(len(found(self.doctor(checkout), "provisional")), 1)
        git(checkout, "remote", "add", "origin", "https://github.com/example/baz.git")
        notes = found(self.doctor(checkout), "note")
        self.assertIn(
            "oss-sidecar.public = github.com/example/baz is no longer used, since the checkout has a remote",
            notes,
        )

    def test_legacy_pointer(self):
        os.symlink(
            os.path.join(self.store, "config.md"),
            os.path.join(self.checkout, "CLAUDE.local.md"),
        )
        git(self.checkout, "config", "--local", "core.excludesFile", os.devnull)
        with open(
            os.path.join(
                self.checkout,
                git(self.checkout, "rev-parse", "--git-common-dir"),
                "info",
                "exclude",
            ),
            "a",
        ) as f:
            f.write("/CLAUDE.local.md\n")
        self.assertEqual(len(found(self.doctor(), "legacy")), 1)

    def test_linked_worktree_items_are_checked(self):
        wt = os.path.join(self.work, "foo-wt")
        git(self.checkout, "worktree", "add", "-q", "-b", "topic", wt)
        report = self.doctor()
        self.assertIn(
            f"{os.path.join(wt, 'GEMINI.md')}: absent; sidecar link creates it",
            found(report, "missing"),
        )
        link.run(None, self.store, interactive=False)
        self.assertFalse(self.doctor(wt).attention)

    def snapshot(self, *roots):
        state = {}
        for root in roots:
            for base, dirs, files in os.walk(root):
                for name in dirs + files:
                    path = os.path.join(base, name)
                    st = os.lstat(path)
                    state[path] = (
                        st.st_mode,
                        st.st_size,
                        st.st_mtime_ns,
                        os.readlink(path) if os.path.islink(path) else None,
                    )
        return state

    def test_doctor_writes_nothing(self):
        os.unlink(os.path.join(self.checkout, "GEMINI.md"))
        write(os.path.join(self.store, "config.md"), "# changed\n")
        before = self.snapshot(self.checkout, self.store)
        self.doctor()
        self.doctor(self.store)
        self.assertEqual(self.snapshot(self.checkout, self.store), before)

    def test_staged_connection_files_leak_the_sidecar(self):
        git(self.checkout, "add", "-f", "GEMINI.md", ".codex/config.toml")
        report = self.doctor()
        self.assertEqual(len(found(report, "tracked")), 2)
        self.assertIn("git rm --cached", found(report, "tracked")[0])
        self.assertEqual(self.main()[0], 1)

    def test_unreachable_worktree_record(self):
        wt = os.path.join(self.work, "foo-wt")
        git(self.checkout, "worktree", "add", "-q", "-b", "topic", wt)
        link.run(None, self.store, interactive=False)
        shutil.rmtree(wt)
        report = self.doctor()
        self.assertEqual(len(found(report, "kept")), 1)
        common = git(
            self.checkout, "rev-parse", "--path-format=absolute", "--git-common-dir"
        )
        write(ownership.record_path(os.path.join(common, "worktrees", "foo-wt")), "{")
        self.assertTrue(self.doctor().incomplete)

    def test_record_shapes(self):
        path = ownership.record_path(
            git(self.checkout, "rev-parse", "--absolute-git-dir")
        )
        for text in ('{"version": 1, "items": [null]}', '{"version": 99, "items": []}'):
            with self.subTest(text=text):
                write(path, text)
                report = self.doctor()
                self.assertTrue(report.incomplete)
                self.assertEqual(len(found(report, "unreadable")), 1)

    def test_negation_link_cannot_override(self):
        write(
            os.path.join(self.checkout, ".gitignore"),
            "!/GEMINI.md\n!/.codex/\n!/.claude/settings.local.json\n",
        )
        os.unlink(os.path.join(self.checkout, conn.SETTINGS))
        report = self.doctor()
        blocked = found(report, "not-ignored")
        self.assertEqual(len(blocked), 3, report.lines)
        self.assertTrue(
            all("info/exclude cannot override that" in m for m in blocked), blocked
        )
        self.assertEqual(found(report, "missing"), [])
        self.assertEqual(found(report, "lost"), [])

    def test_pending_codex_of_the_previous_sidecar(self):
        other = self.make_sidecar("foo-local-2")
        git_dir = git(self.checkout, "rev-parse", "--absolute-git-dir")
        record = ownership.load(git_dir)
        ownership.put_item(
            record, {"path": ".codex", "kind": "codex", "state": "pending"}
        )
        ownership.save(git_dir, record)
        git(self.checkout, "config", "--local", link.STORE_KEY, other)
        report = self.doctor()
        self.assertEqual(found(report, "foreign"), [])
        config = os.path.join(self.checkout, ".codex", "config.toml")
        self.assertIn(
            f"{config}: the tool's content for another sidecar; sidecar link replaces it",
            found(report, "stale"),
        )

    def test_grant_removed_by_hand_before_a_relink(self):
        other = self.make_sidecar("foo-local-2")
        path = os.path.join(self.checkout, conn.SETTINGS)
        settings = json.loads(read(path))
        settings["permissions"]["additionalDirectories"].remove(self.store)
        write(path, json.dumps(settings))
        link.run(None, other, interactive=False)
        report = self.doctor()
        self.assertEqual(found(report, "stale"), [])
        self.assertFalse(report.attention, report.lines)

    def test_settings_that_is_not_a_regular_file(self):
        path = os.path.join(self.checkout, conn.SETTINGS)
        os.unlink(path)
        os.mkfifo(path)
        self.assertEqual(len(found(self.doctor(), "skipped")), 1)

    def test_relative_gemini_that_leads_to_config(self):
        path = os.path.join(self.checkout, "GEMINI.md")
        os.unlink(path)
        os.symlink(
            os.path.relpath(os.path.join(self.store, "config.md"), self.checkout), path
        )
        self.assertIn(
            "It leads to config.md, so Antigravity reads it",
            found(self.doctor(), "foreign")[0],
        )

    def test_identical_unowned_codex_keeps_its_note(self):
        git_dir = git(self.checkout, "rev-parse", "--absolute-git-dir")
        record = ownership.load(git_dir)
        ownership.drop_item(record, ".codex")
        ownership.save(git_dir, record)
        notes = found(self.doctor(), "note")
        self.assertTrue(
            any(
                n.startswith(os.path.join(self.checkout, ".codex") + "/: hidden by")
                for n in notes
            ),
            notes,
        )

    def test_failed_status_cannot_be_checked(self):
        with mock.patch.object(doctor.session_start, "uncommitted", return_value=None):
            report = self.doctor()
        self.assertTrue(report.incomplete)

    def test_separate_git_dir_from_a_linked_worktree(self):
        checkout = os.path.join(self.work, "sep")
        git(
            self.work,
            "init",
            "-q",
            "--separate-git-dir",
            os.path.join(self.tmp, "sep.git"),
            checkout,
        )
        git(checkout, "remote", "add", "origin", "https://github.com/example/sep.git")
        git(checkout, "commit", "-q", "--allow-empty", "-m", "init")
        store = self.make_sidecar(
            "sep-local", manifest='version = 1\npublic = "github.com/example/sep"\n'
        )
        link.run(checkout, store, interactive=False)
        wt = os.path.join(self.work, "sep-wt")
        git(checkout, "worktree", "add", "-q", "-b", "topic", wt)
        report = self.doctor(wt)
        self.assertTrue(report.incomplete)
        self.assertIn(
            "run sidecar doctor in the main checkout", found(report, "skipped")[-1]
        )
        self.assertFalse(self.doctor(checkout).incomplete)

    def test_findings_stay_on_one_line(self):
        out = io.StringIO()
        report = Report()
        report.add("note", "a\nb\u2028c\udcffd")
        report.print(out)
        self.assertEqual(out.getvalue(), "note  a\\nb\\u2028c\\udcffd\n")
        out.getvalue().encode("ascii")  # a path that is not UTF-8 still prints

    def test_a_negation_of_lower_rank_is_overridable(self):
        exclude = os.path.join(
            git(
                self.checkout, "rev-parse", "--path-format=absolute", "--git-common-dir"
            ),
            "info",
            "exclude",
        )
        write(exclude, read(exclude).replace("/GEMINI.md\n", ""))
        user = os.path.join(self.tmp, "user-ignore")
        write(user, "!GEMINI.md\n")
        git(self.checkout, "config", "--local", "core.excludesFile", user)
        report = self.doctor()
        self.assertEqual(
            found(report, "not-ignored"),
            [
                f"{os.path.join(self.checkout, 'GEMINI.md')}: not ignored here; sidecar link adds it to info/exclude"
            ],
        )

    def test_a_negation_for_a_missing_directory(self):
        shutil.rmtree(os.path.join(self.checkout, ".codex"))
        write(os.path.join(self.checkout, ".gitignore"), "!/.codex/\n")
        report = self.doctor()
        self.assertIn(
            "info/exclude cannot override that", found(report, "not-ignored")[0]
        )
        self.assertEqual(found(report, "missing"), [])

    def test_symlinked_codex_is_foreign_only(self):
        elsewhere = os.path.join(self.tmp, "elsewhere")
        os.makedirs(elsewhere)
        shutil.rmtree(os.path.join(self.checkout, ".codex"))
        os.symlink(elsewhere, os.path.join(self.checkout, ".codex"))
        report = self.doctor()
        self.assertEqual(found(report, "not-ignored"), [])
        self.assertEqual(len(found(report, "foreign")), 1)
        self.assertFalse(report.incomplete)

    def test_wrong_value_types_in_a_record(self):
        path = ownership.record_path(
            git(self.checkout, "rev-parse", "--absolute-git-dir")
        )
        record = json.loads(read(path))
        next(e for e in record["shared"] if e["kind"] == "settings")["added"] = []
        write(path, json.dumps(record))
        self.assertEqual(len(found(self.doctor(), "unreadable")), 1)

    def test_lazy_fetch_is_forbidden_only_for_doctor(self):
        self.assertNotIn("GIT_NO_LAZY_FETCH", os.environ)
        link.run(None, self.store, interactive=False)
        self.assertNotIn("GIT_NO_LAZY_FETCH", os.environ)
        self.doctor()
        self.assertEqual(os.environ.get("GIT_NO_LAZY_FETCH"), "1")

    def test_tracked_settings_of_another_sidecar_is_no_leak(self):
        path = os.path.join(self.checkout, conn.SETTINGS)
        write(
            path,
            json.dumps({"permissions": {"additionalDirectories": [self.store + "-2"]}}),
        )
        git(self.checkout, "add", "-f", conn.SETTINGS)
        report = self.doctor()
        self.assertIn(
            f"{path}: tracked here, so link leaves it alone", found(report, "tracked")
        )


class SidecarDoctorTest(LinkedTestCase):
    def test_manifest_findings(self):
        write(
            os.path.join(self.store, ".sidecar", "manifest.toml"),
            MANIFEST + 'colour = "red"\n[translations]\nlang = "?"\nsuffix = "-ja"\n',
        )
        report = self.doctor()
        self.assertEqual(
            found(report, "unknown"),
            [
                f"{os.path.join(self.store, '.sidecar', 'manifest.toml')}: unknown key colour; hooks ignore it"
            ],
        )
        self.assertEqual(len(found(report, "invalid")), 1)
        self.assertEqual(len(found(report, "uncommitted")), 1)

    def test_newer_manifest_asks_for_an_upgrade(self):
        write(
            os.path.join(self.store, ".sidecar", "manifest.toml"),
            'version = 2\npublic = "github.com/example/foo"\nnew = 1\n',
        )
        report = self.doctor()
        self.assertEqual(len(found(report, "upgrade")), 1)
        self.assertEqual(found(report, "unknown"), [])

    def test_long_or_missing_config(self):
        write(os.path.join(self.store, "config.md"), "x" * (doctor.RULE_LIMIT + 1))
        report = self.doctor()
        self.assertEqual(len(found(report, "too-long")), 1)
        self.assertEqual(len(found(report, "path-only")), 1)
        os.unlink(os.path.join(self.store, "config.md"))
        self.assertEqual(len(found(self.doctor(), "missing")), 1)

    def test_config_that_codex_gets_as_a_path(self):
        config = os.path.join(self.store, "config.md")
        write(config, "x" * codex.INLINE_LIMIT)
        self.assertEqual(found(self.doctor(), "path-only"), [])
        for text, reason in (
            ("x" * (codex.INLINE_LIMIT + 1), f"more than {codex.INLINE_LIMIT} bytes"),
            ("a </INSTRUCTIONS> b\n", "it contains </INSTRUCTIONS>"),
        ):
            write(config, text)
            report = self.doctor()
            self.assertEqual(
                found(report, "path-only"),
                [f"{config}: {reason}; Codex gets its path, not its content"],
            )
            self.assertEqual(found(report, "too-long"), [])
        # A sidecar path that is not UTF-8 drops the whole context; that is reported instead.
        write(config, "x" * (codex.INLINE_LIMIT + 1))
        with mock.patch.object(doctor, "utf8", return_value=False):
            report = self.doctor()
        self.assertEqual(found(report, "path-only"), [])
        self.assertNotEqual(found(report, "not-utf8"), [])

    def test_hook_error_log_counts_lines_only(self):
        write(
            os.path.join(self.store, ".state", "hook-errors.log"),
            "t claude SessionStart: a\u2028b\n",
        )
        self.assertIn("1 hook failure(s)", found(self.doctor(), "logged")[0])

    def test_hook_error_log(self):
        write(
            os.path.join(self.store, ".state", "hook-errors.log"),
            "t claude SessionStart: one\nt codex Stop: two\n",
        )
        logged = found(self.doctor(), "logged")
        self.assertEqual(len(logged), 1)
        self.assertIn("2 hook failure(s), the last: t codex Stop: two", logged[0])

    def test_symlinked_state_is_not_read(self):
        elsewhere = os.path.join(self.tmp, "elsewhere")
        write(
            os.path.join(elsewhere, "hook-errors.log"), "t claude SessionStart: one\n"
        )
        os.symlink(elsewhere, os.path.join(self.store, ".state"))
        report = self.doctor()
        self.assertEqual(found(report, "logged"), [])
        self.assertEqual(len(found(report, "not-ignored")), 1)

    def test_state_must_be_ignored(self):
        write(os.path.join(self.store, ".gitignore"), "translations/\n")
        git(self.store, "commit", "-q", "-am", "track state")
        self.assertEqual(len(found(self.doctor(), "not-ignored")), 1)

    def test_from_the_sidecar_only_the_sidecar(self):
        report = self.doctor(self.store)
        self.assertFalse(report.attention, report.lines)
        self.assertNotIn(f"the link to {self.store}", found(report, "ok"))
        self.assertIn("this is the sidecar", found(report, "note")[-1])


class GlobalDoctorTest(RepoTestCase):
    def setUp(self):
        super().setUp()
        self.exe = os.path.join(self.home, ".local", "bin", "sidecar")
        write_executable(self.exe, "#!/bin/sh\n")
        self.shell = os.path.join(self.tmp, "quiet-sh")
        write_executable(self.shell, "#!/bin/sh\nexit 0\n")
        self.codex_bin = os.path.join(self.tmp, "codex-bin")

    def register(self, agent, edit=None):
        snippet = cli.setup(agent, self.exe)
        if edit:
            edit(snippet)
        path = doctor._config_dirs({})[agent][1]
        write(path, json.dumps(snippet))
        return path

    def check(self, env=None, *, codex_live=False):
        report = Report()
        doctor.check_global(
            {"SHELL": self.shell, "PATH": self.codex_bin, **(env or {})},
            report,
            codex_live=codex_live,
        )
        return report

    def test_registered_hooks_are_ok(self):
        for agent in ag.AGENTS:
            self.register(agent)
        self.trust(os.path.join(self.home, ".codex", "hooks.json"))
        report = self.check()
        self.assertFalse(report.attention, report.lines)
        self.assertIn(
            "claude: Project instructions is claude-md-or-agents-md (the default)",
            found(report, "note"),
        )

    def trust(self, source, extra="", entry='trusted_hash = "sha256:x"'):
        """Trust records as Codex writes them, keyed by `source` as Codex names it."""
        write(
            os.path.join(self.home, ".codex", "config.toml"),
            "[features]\nhooks = true\n"
            + extra
            + "".join(
                f'[hooks.state."{source}:{key_event}:0:0"]\n{entry}\n'
                for _, key_event in CODEX_EVENT_NAMES.values()
            ),
        )

    def test_missing_agent_directory_is_skipped(self):
        report = self.check()
        self.assertEqual(len(found(report, "note")), 3)
        self.assertFalse(report.attention)

    def test_unregistered_and_outdated(self):
        def drop_stop(snippet):
            del snippet["hooks"]["Stop"]
            snippet["hooks"]["SessionStart"][0]["hooks"][0]["timeout"] = 99

        self.register("claude", drop_stop)
        report = self.check()
        self.assertEqual(len(found(report, "unregistered")), 1)
        self.assertEqual(
            found(report, "outdated"),
            [
                "claude SessionStart: differs from what sidecar setup claude prints now; replace it"
            ],
        )

    def test_missing_executable(self):
        self.register("claude")
        os.unlink(self.exe)
        self.assertEqual(len(found(self.check(), "missing")), len(ag.claude.EVENTS))

    def test_codex_untrusted_and_disabled(self):
        self.register("codex")
        write(
            os.path.join(self.home, ".codex", "config.toml"),
            "[features]\nhooks = false\n",
        )
        report = self.check()
        self.assertEqual(len(found(report, "disabled")), 1)
        self.assertEqual(len(found(report, "untrusted")), 1)

    def test_codex_feature_from_codex_itself(self):
        self.register("codex")
        codex = os.path.join(self.codex_bin, "codex")
        write_executable(codex, "#!/bin/sh\necho 'hooks    stable    false'\n")
        self.assertEqual(
            found(self.check(), "disabled"),
            ["codex: features.hooks is off, so no hook runs"],
        )

    def test_registered_exe_reads_the_prelude(self):
        command = prelude.agent("codex", "Stop", self.exe)
        self.assertEqual(doctor.registered_exe(command, "codex", "Stop"), self.exe)
        self.assertIsNone(doctor.registered_exe(command, "claude", "Stop"))
        self.assertIsNone(doctor.registered_exe("echo 'unbalanced", "codex", "Stop"))
        for spelling in ("~/", "${HOME}/", '"$HOME"/'):
            command = f"exec {spelling}.local/bin/sidecar hook codex Stop"
            self.assertEqual(doctor.registered_exe(command, "codex", "Stop"), self.exe)

    def test_shell_that_prints(self):
        loud = os.path.join(self.tmp, "loud-sh")
        write_executable(loud, "#!/bin/sh\necho hello\n")
        self.assertIn(
            "printed 'hello\\n'", found(self.check({"SHELL": loud}), "shell")[0]
        )

    def test_global_runs_outside_a_repository(self):
        self.register_guard(self.exe)
        out = io.StringIO()
        with (
            mock.patch("os.getcwd", return_value=self.work),
            contextlib.redirect_stdout(out),
            mock.patch.dict(os.environ, {"SHELL": self.shell}),
        ):
            self.assertEqual(cli.main(["doctor", "--global"]), 0)

    def test_codex_hooks_inline_in_config_toml(self):
        os.makedirs(os.path.join(self.home, ".codex"))
        inline = ""
        for event, entries in cli.setup("codex", self.exe)["hooks"].items():
            handler = entries[0]["hooks"][0]
            inline += f"[[hooks.{event}]]\n[[hooks.{event}.hooks]]\n"
            inline += "".join(f"{k} = {json.dumps(v)}\n" for k, v in handler.items())
        self.trust(os.path.join(self.home, ".codex", "config.toml"), extra=inline)
        report = self.check()
        self.assertFalse(report.attention, report.lines)

    def test_codex_trust_keys_use_the_real_path(self):
        real = os.path.join(self.tmp, "codex-home")
        os.makedirs(real)
        os.symlink(real, os.path.join(self.home, ".codex"))
        self.register("codex")
        self.trust(os.path.join(os.path.realpath(real), "hooks.json"))
        report = self.check({"CODEX_HOME": os.path.join(self.home, ".codex")})
        self.assertEqual(found(report, "untrusted"), [])

    def fake_app_server(
        self, hooks=None, *, warnings=(), errors=(), behaviour="", source=None
    ):
        """A codex on the test PATH that answers app-server's initialize
        and hooks/list as Codex does, but only after `initialized`; `hooks`
        maps an event to the fields that differ from a trusted, enabled hook
        at the event's first place in hooks.json, where "position" replaces
        the indexes. A hook from another file sits at the same place. Before
        its reply it sends a request that shares the reply's id. Its
        `features list` says hooks are on only in doctor's probe directory,
        and it stops unless CODEX_HOME, when set, is absolute. `behaviour` is
        "hang", "exit" or "garbage"."""
        source = source or os.path.join(self.home, ".codex", "hooks.json")
        decoy = os.path.join(self.tmp, "elsewhere", "hooks.json")
        listed = []
        if hooks is None:
            hooks = {event: {} for event in CODEX_EVENT_NAMES}
        for event, fields in hooks.items():
            wire_event, key_event = CODEX_EVENT_NAMES[event]
            fields = dict(fields)
            position = fields.pop("position", "0:0")
            for path in (decoy, source):
                listed.append(
                    {
                        "key": f"{path}:{key_event}:{position}",
                        "sourcePath": path,
                        "source": "user",
                        "eventName": wire_event,
                        "enabled": True,
                        "trustStatus": "trusted",
                        "currentHash": "sha256:x",
                        "displayOrder": 0,
                        "isManaged": False,
                        "timeoutSec": 7,
                        **(fields if path == source else {"trustStatus": "untrusted"}),
                    }
                )
        reply = {"hooks": listed, "warnings": list(warnings), "errors": list(errors)}
        script = os.path.join(self.codex_bin, "codex")
        write_executable(
            script,
            f"""#!{sys.executable}
import json, os, sys, time
home = os.environ.get("CODEX_HOME")
if home is not None and not os.path.isabs(home):
    sys.exit(3)
log = os.path.join(os.path.dirname(os.path.abspath(sys.argv[0])), "cwd.log")
with open(log, "a") as f:
    f.write(sys.argv[1] + " " + os.getcwd() + "\\n")
if sys.argv[1:3] == ["features", "list"]:
    probe = os.path.basename(os.getcwd()).startswith("oss-sidecar-codex-")
    print("hooks    stable    " + ("true" if probe else "false"))
    sys.exit(0)
if sys.argv[1:4] != ["app-server", "--disable", "plugins"]:
    sys.exit(1)
behaviour = {behaviour!r}
reply = {reply!r}
ready = False
for line in sys.stdin:
    message = json.loads(line)
    if behaviour == "hang":
        time.sleep(60)
    if behaviour == "exit":
        sys.exit(0)
    if behaviour == "garbage":
        print("not json", flush=True)
    if message["method"] == "initialize":
        print(json.dumps({{"id": message["id"], "result": {{}}}}), flush=True)
        print(json.dumps({{"method": "remoteControl/status/changed", "params": {{}}}}), flush=True)
    elif message["method"] == "initialized":
        ready = True
    elif message["method"] == "hooks/list":
        if not ready:
            print(json.dumps({{"id": message["id"], "error": {{"message": "not initialized"}}}}), flush=True)
            continue
        print(json.dumps({{"id": message["id"], "method": "item/tool/requestUserInput", "params": {{}}}}), flush=True)
        print("\\n" * 1500, end="")
        print(json.dumps({{"id": message["id"], "result": {{"data": [{{"cwd": message["params"]["cwds"][0], **reply}}]}}}}), flush=True)
""",
        )

    def test_codex_live_runs_the_hooks(self):
        source = self.register("codex")
        self.fake_app_server()
        report = self.check(codex_live=True)
        self.assertFalse(report.attention, report.lines)
        self.assertEqual(
            len([m for m in found(report, "ok") if m.endswith(": Codex runs it")]),
            len(ag.codex.EVENTS),
        )
        self.assertFalse(any("--codex-live" in n for n in found(report, "note")))
        self.assertTrue(os.path.isfile(source))

    def test_codex_live_reports_what_codex_says(self):
        self.register("codex")
        self.fake_app_server(
            {
                "SessionStart": {"trustStatus": "modified"},
                "UserPromptSubmit": {"trustStatus": "untrusted"},
                "PostToolUse": {"enabled": False},
            }
        )
        report = self.check(codex_live=True)
        self.assertEqual(
            found(report, "modified"),
            [
                "codex SessionStart: Codex holds a trust record for another definition, so it does not run it; restart Codex and trust the hooks in /hooks"
            ],
        )
        self.assertEqual(len(found(report, "untrusted")), 1)
        self.assertEqual(
            found(report, "disabled"), ["codex PostToolUse: turned off in /hooks"]
        )
        self.assertEqual(
            found(report, "undiscovered"),
            ["codex Stop: Codex does not load this hook, so it does not run"],
        )
        self.assertFalse(report.incomplete)

    def test_codex_live_names_the_warning_about_the_file(self):
        def insert(snippet):  # the sidecar's Stop hook moves to the second place
            snippet["hooks"]["Stop"].insert(
                0, {"hooks": [{"type": "command", "command": "other"}]}
            )

        source = self.register("codex", insert)
        warning = f'invalid matcher "[" in {source}: unclosed character class'
        self.fake_app_server(warnings=[warning, "x" * 70_000])
        report = self.check(codex_live=True)
        self.assertEqual(
            found(report, "undiscovered"),
            [
                f"codex Stop: Codex does not load this hook, so it does not run; {warning}"
            ],
        )

    def test_codex_live_config_errors_are_unchecked(self):
        self.register("codex")
        self.fake_app_server(errors=[{"path": "config.toml", "message": "bad hooks"}])
        report = self.check(codex_live=True)
        self.assertTrue(report.incomplete)
        self.assertEqual(found(report, "unchecked"), ["codex: bad hooks"])

    def test_codex_live_failures_are_unchecked(self):
        self.register("codex")
        for behaviour in ("hang", "exit", "garbage"):
            with self.subTest(behaviour), mock.patch.object(codex_live, "TIMEOUT", 1.0):
                self.fake_app_server(behaviour=behaviour)
                report = self.check(codex_live=True)
                self.assertTrue(report.incomplete)
                self.assertEqual(len(found(report, "unchecked")), 1, report.lines)
                self.assertNotIn("Codex runs it", " ".join(found(report, "ok")))

    def test_codex_live_without_codex(self):
        self.register("codex")
        report = self.check(codex_live=True)
        self.assertEqual(
            found(report, "unchecked"),
            ["codex: no codex on PATH to ask whether it runs the hooks"],
        )

    def test_codex_live_needs_global(self):
        with (
            contextlib.redirect_stderr(io.StringIO()) as err,
            self.assertRaises(SystemExit) as raised,
        ):
            cli.main(["doctor", "--codex-live"])
        self.assertEqual(raised.exception.code, 2)
        self.assertIn("--codex-live needs --global", err.getvalue())

    def test_codex_live_at_a_later_index(self):
        # the sidecar's Stop handler moves to the second place in its group
        def insert(snippet):
            snippet["hooks"]["Stop"][0]["hooks"].insert(
                0, {"type": "command", "command": "other"}
            )

        self.register("codex", insert)
        self.fake_app_server(
            {**{e: {} for e in CODEX_EVENT_NAMES}, "Stop": {"position": "0:1"}}
        )
        report = self.check(codex_live=True)
        self.assertIn("codex Stop: Codex runs it", found(report, "ok"))
        self.assertEqual(found(report, "undiscovered"), [])

    def test_codex_live_odd_fields_are_unchecked(self):
        self.register("codex")
        self.fake_app_server(
            {**{e: {} for e in CODEX_EVENT_NAMES}, "Stop": {"enabled": "false"}}
        )
        report = self.check(codex_live=True)
        self.assertEqual(
            found(report, "unchecked"),
            [
                "codex Stop: Codex listed it without a usable enabled flag or trust status"
            ],
        )
        self.assertNotIn("codex Stop: Codex runs it", found(report, "ok"))

    def test_codex_live_reads_features_where_it_asks(self):
        self.register("codex")
        self.fake_app_server()
        self.assertEqual(found(self.check(codex_live=True), "disabled"), [])
        with open(os.path.join(self.codex_bin, "cwd.log")) as f:
            runs = [line.split(" ", 1) for line in f.read().splitlines()]
        self.assertEqual([command for command, _ in runs], ["features", "app-server"])
        self.assertEqual(runs[0][1], runs[1][1])
        self.assertIn(
            "codex: features.hooks is off, so no hook runs",
            found(self.check(), "disabled"),
        )

    def test_codex_live_with_relative_paths(self):
        source = os.path.join(os.path.realpath(self.tmp), "codex-home", "hooks.json")
        write(source, json.dumps(cli.setup("codex", self.exe)))
        self.fake_app_server(source=source)
        cwd = os.getcwd()
        os.chdir(self.tmp)
        self.addCleanup(os.chdir, cwd)
        report = self.check(
            {"PATH": "codex-bin", "CODEX_HOME": "codex-home"}, codex_live=True
        )
        self.assertFalse(report.attention, report.lines)
        self.assertEqual(
            len([m for m in found(report, "ok") if m.endswith(": Codex runs it")]),
            len(ag.codex.EVENTS),
        )

    def test_codex_live_with_a_missing_codex_home(self):
        self.register("codex")
        self.fake_app_server()
        missing = os.path.join(self.tmp, "missing")
        report = self.check({"CODEX_HOME": missing}, codex_live=True)
        self.assertEqual(
            found(report, "invalid"),
            [
                f"codex: CODEX_HOME={missing} is not a directory; Codex refuses to start with it"
            ],
        )

    def test_codex_without_any_home(self):
        with mock.patch("pwd.getpwuid", side_effect=KeyError("uid")):
            report = self.check({"HOME": ""})
        self.assertEqual(
            [m for m in found(report, "invalid") if m.startswith("codex:")],
            [
                "codex: Codex finds no home directory: HOME is empty or unset, and the account has none; Codex refuses to start with it"
            ],
        )

    def test_codex_live_without_a_probe_directory(self):
        self.register("codex")
        self.fake_app_server()
        with mock.patch.object(
            codex_live.tempfile, "mkdtemp", side_effect=PermissionError("denied")
        ):
            report = self.check(codex_live=True)
        self.assertEqual(
            found(report, "unchecked"),
            [
                f"codex: could not ask {os.path.join(self.codex_bin, 'codex')} whether it runs the hooks: could not make a directory to ask Codex in: denied"
            ],
        )

    def test_codex_live_drops_rows_whose_key_names_another_file(self):
        source = self.register("codex")
        # the same length, so only the prefix check tells them apart
        other = source.replace("hooks.json", "HOOKS.json")
        self.fake_app_server(
            {**{e: {} for e in CODEX_EVENT_NAMES}, "Stop": {"key": f"{other}:stop:0:0"}}
        )
        report = self.check(codex_live=True)
        self.assertEqual(
            found(report, "undiscovered"),
            ["codex Stop: Codex does not load this hook, so it does not run"],
        )

    def test_codex_live_survives_a_nul_in_a_path(self):
        self.register("codex")
        odd = "/x\0y/hooks.json"
        self.fake_app_server(
            {
                **{e: {} for e in CODEX_EVENT_NAMES},
                "Stop": {"sourcePath": odd, "key": f"{odd}:stop:0:0"},
            }
        )
        report = self.check(codex_live=True)
        self.assertEqual(len(found(report, "undiscovered")), 1)

    def test_codex_live_matches_codex_spelling_of_the_file(self):
        real_home = os.path.join(self.tmp, "real-home")
        target = os.path.join(self.tmp, "dotfiles", "hooks.json")
        write(target, json.dumps(cli.setup("codex", self.exe)))
        os.makedirs(real_home)
        os.symlink(target, os.path.join(real_home, "hooks.json"))
        os.symlink(real_home, os.path.join(self.tmp, "link-home"))
        spelled = os.path.join(codex_access.canonical(real_home), "hooks.json")
        warning = f"invalid matcher in {spelled}"
        self.fake_app_server({}, warnings=[warning], source=spelled)
        report = self.check(
            {"CODEX_HOME": os.path.join(self.tmp, "link-home")}, codex_live=True
        )
        self.assertIn(
            f"codex Stop: Codex does not load this hook, so it does not run; {warning}",
            found(report, "undiscovered"),
        )

    def test_codex_paths_in_the_file_systems_case(self):
        spelled = os.path.join(self.tmp, "CodexHome")
        os.makedirs(spelled)
        typed = os.path.join(self.tmp, "codexhome")
        if not os.path.exists(typed):
            self.skipTest("a case-sensitive file system")
        source = os.path.join(codex_access.canonical(spelled), "hooks.json")
        write(source, json.dumps(cli.setup("codex", self.exe)))
        self.fake_app_server(source=source)
        report = self.check({"CODEX_HOME": typed}, codex_live=True)
        self.assertEqual(
            len([m for m in found(report, "ok") if m.endswith(": Codex runs it")]),
            len(ag.codex.EVENTS),
        )
        self.trust(source)
        os.replace(
            os.path.join(self.home, ".codex", "config.toml"),
            os.path.join(spelled, "config.toml"),
        )
        self.assertEqual(found(self.check({"CODEX_HOME": typed}), "untrusted"), [])

    def test_codex_flat_entry_is_not_loaded(self):
        def flatten(snippet):
            snippet["hooks"]["Stop"] = [snippet["hooks"]["Stop"][0]["hooks"][0]]

        source = self.register("codex", flatten)
        self.trust(source)
        self.assertIn(
            "codex Stop: not inside a matcher group, so Codex does not load it; replace it with what sidecar setup codex prints",
            found(self.check(), "outdated"),
        )

    def test_codex_trust_keys_keep_the_files_own_symlink(self):
        elsewhere = os.path.join(self.tmp, "dotfiles", "hooks.json")
        write(elsewhere, json.dumps(cli.setup("codex", self.exe)))
        os.makedirs(os.path.join(self.home, ".codex"))
        os.symlink(elsewhere, os.path.join(self.home, ".codex", "hooks.json"))
        self.trust(os.path.join(self.home, ".codex", "hooks.json"))
        report = self.check()
        self.assertEqual(found(report, "untrusted"), [])
        self.assertTrue(
            any("--codex-live asks Codex itself" in n for n in found(report, "note"))
        )

    def test_codex_unreadable_config(self):
        self.register("codex")
        write(os.path.join(self.home, ".codex", "config.toml"), "[features\n")
        report = self.check()
        self.assertTrue(report.incomplete)
        self.assertEqual(found(report, "untrusted"), [])

    def test_codex_hooks_alias_and_disabled_without_trust(self):
        self.register("codex")
        self.trust(
            os.path.join(self.home, ".codex", "hooks.json"), entry="enabled = false"
        )
        path = os.path.join(self.home, ".codex", "config.toml")
        with open(path) as f:
            text = f.read().replace("hooks = true", "codex_hooks = false")
        write(path, text)
        report = self.check()
        self.assertIn(
            "codex: features.hooks is off, so no hook runs", found(report, "disabled")
        )
        self.assertEqual(len(found(report, "disabled")), 1 + len(ag.codex.EVENTS))
        self.assertEqual(found(report, "untrusted"), [])
        self.assertFalse(any("trust record" in n for n in found(report, "note")))

    def test_antigravity_disabled_entry(self):
        def disable(snippet):
            snippet["oss-sidecar"]["enabled"] = False

        self.register("antigravity", disable)
        report = self.check()
        self.assertEqual(len(found(report, "disabled")), 1)
        self.assertEqual(found(report, "unregistered"), [])
        self.assertEqual(
            found(report, "ok")[-1:], [f"{self.shell} -c true prints nothing"]
        )

    def test_extra_handler_fields_are_outdated(self):
        def condition(snippet):
            snippet["hooks"]["SessionStart"][0]["hooks"][0]["if"] = "Bash(git *)"

        self.register("claude", condition)
        self.assertEqual(
            found(self.check(), "outdated"),
            [
                "claude SessionStart: differs from what sidecar setup claude prints now; replace it"
            ],
        )

    def test_project_instructions_without_registration(self):
        write(
            os.path.join(self.home, ".claude", "settings.json"),
            json.dumps(
                {
                    "pluginConfigs": {
                        "agents-md@builtin": {
                            "options": {"instructionFiles": "claude-md-and-agents-md"}
                        }
                    }
                }
            ),
        )
        notes = found(self.check(), "note")
        self.assertIn(
            "claude: Project instructions is claude-md-and-agents-md (pluginConfigs.agents-md@builtin)",
            notes,
        )

    def test_failing_shell(self):
        self.assertIn(
            "exited 1", found(self.check({"SHELL": "/usr/bin/false"}), "shell")[0]
        )


class CodexAccessTest(LinkedTestCase):
    def setUp(self):
        super().setUp()
        self.codex_home = os.path.join(self.home, ".codex")

    def trust(self, level="trusted", extra=""):
        write_codex_trust(self.home, {self.checkout: level}, extra)

    def codex_notes(self, report):
        return [n for n in found(report, "note") if n.startswith("codex:")]

    def test_nothing_without_codex(self):
        self.assertEqual(self.codex_notes(self.doctor()), [])

    def test_untrusted(self):
        os.makedirs(self.codex_home)
        notes = self.codex_notes(self.doctor())
        self.assertEqual(
            notes[0],
            f"codex: {self.checkout} is not trusted, so Codex loads none of its .codex/; sidecar codex grants the sidecar without trust",
        )
        self.assertIn("grants nothing, since the checkout is not trusted", notes[1])
        self.trust("untrusted")
        self.assertIn("marked untrusted", self.codex_notes(self.doctor())[0])

    def test_trusted_with_the_tools_file(self):
        self.trust(extra='[sandbox_workspace_write]\nwritable_roots = ["/cache"]\n')
        report = self.doctor()
        self.assertFalse(report.attention, report.lines)
        notes = self.codex_notes(report)
        self.assertIn("is trusted", notes[0])
        self.assertIn(".codex/rules/", notes[0])
        self.assertEqual(
            notes[1],
            f"codex: in {self.checkout}, .codex/config.toml sets {self.store} as a workspace-write root, also without sidecar codex",
        )
        self.assertIn("do not get /cache as writable roots", notes[2])

    def test_a_changed_file_grants_nothing(self):
        self.trust()
        write(os.path.join(self.checkout, ".codex", "config.toml"), "model = 'x'\n")
        self.assertIn(
            "is not the tool's for this sidecar", self.codex_notes(self.doctor())[1]
        )

    def test_the_tools_file_grants_beside_other_files(self):
        self.trust()
        write(os.path.join(self.checkout, ".codex", "README.md"), "")
        self.assertIn(
            f"sets {self.store} as a workspace-write root",
            self.codex_notes(self.doctor())[1],
        )

    def test_an_unreadable_grant_file_is_unchecked(self):
        self.trust()
        stage_codex_rule(self.checkout)
        with mock.patch(
            "oss_sidecar.items.matches_regular",
            side_effect=PermissionError(13, "Permission denied"),
        ):
            report = self.doctor()
        self.assertTrue(report.incomplete)
        self.assertTrue(
            any("whether it grants" in n for n in found(report, "unchecked"))
        )

    def test_an_invalid_codex_home_still_finds_nested_codex(self):
        write(os.path.join(self.checkout, "pkg", ".codex", "config.toml"), "")
        report = self.doctor(env={"CODEX_HOME": os.path.join(self.tmp, "nowhere")})
        self.assertTrue(
            any(
                n.startswith(os.path.join(self.checkout, "pkg", ".codex"))
                for n in found(report, "note")
            )
        )

    def test_a_dangling_head_does_not_make_a_project_root(self):
        os.makedirs(os.path.join(self.checkout, "pkg", ".git"))
        os.symlink(
            os.path.join(self.tmp, "missing"),
            os.path.join(self.checkout, "pkg", ".git", "HEAD"),
        )
        write(os.path.join(self.checkout, "pkg", ".codex", "config.toml"), "")
        os.makedirs(self.codex_home)
        self.assertTrue(
            any(
                n.startswith(os.path.join(self.checkout, "pkg", ".codex"))
                for n in found(self.doctor(), "note")
            )
        )

    def test_a_missing_codex_home(self):
        report = self.doctor(env={"CODEX_HOME": os.path.join(self.tmp, "nowhere")})
        self.assertTrue(report.incomplete)
        self.assertIn("is not a directory", found(report, "unchecked")[0])

    def test_nested_codex_is_found_when_trust_is_unknown(self):
        write(os.path.join(self.checkout, "pkg", ".codex", "config.toml"), "")
        # no HEAD: not a project root for Codex
        os.makedirs(os.path.join(self.checkout, "empty-git", ".git"))
        write(os.path.join(self.checkout, "empty-git", ".codex", "config.toml"), "")
        write(os.path.join(self.codex_home, "config.toml"), "projects = [\n")
        notes = [n for n in found(self.doctor(), "note") if "Codex loads it" in n]
        self.assertEqual(len(notes), 2, notes)

    def test_a_user_level_root_covering_the_sidecar(self):
        write(
            os.path.join(self.codex_home, "config.toml"),
            f'[sandbox_workspace_write]\nwritable_roots = ["{os.path.dirname(self.store)}"]\n',
        )
        self.assertIn("cover", self.codex_notes(self.doctor())[1])

    def test_a_tracked_codex_in_a_trusted_checkout(self):
        wt = self.make_worktree(self.checkout, "foo-wt", "foo-wt")
        stage_codex_rule(wt)
        git(wt, "commit", "-q", "-m", "track")
        self.assertEqual(found(self.doctor(), "loaded"), [])
        self.trust()
        loaded = found(self.doctor(), "loaded")
        self.assertEqual(len(loaded), 1)
        self.assertTrue(
            loaded[0].startswith(
                os.path.join(wt, ".codex") + "/: the current branch tracks it"
            )
        )

    def test_the_tools_file_beside_a_tracked_sibling_still_grants(self):
        self.trust()
        stage_codex_rule(self.checkout)
        report = self.doctor()
        self.assertEqual(len(found(report, "loaded")), 1)
        self.assertIn(
            f"sets {self.store} as a workspace-write root", self.codex_notes(report)[1]
        )

    def test_without_a_grant_resumed_sessions_are_named(self):
        os.makedirs(self.codex_home)
        self.assertIn(
            "except ones resumed from a session that could",
            self.codex_notes(self.doctor())[1],
        )

    def test_nested_codex_directories(self):
        nested = os.path.join(self.checkout, "pkg", ".codex")
        write(os.path.join(nested, "config.toml"), "")
        # ignored or not
        write(
            os.path.join(self.checkout, "node_modules", "x", ".codex", "config.toml"),
            "",
        )
        # another project root
        write(os.path.join(self.checkout, "vendor", "repo", ".git", "HEAD"), "")
        write(
            os.path.join(self.checkout, "vendor", "repo", ".codex", "config.toml"), ""
        )
        os.makedirs(self.codex_home)
        notes = [n for n in found(self.doctor(), "note") if "Codex would load it" in n]
        self.assertEqual(
            [n.split("/: ")[0] for n in notes],
            [os.path.join(self.checkout, "node_modules", "x", ".codex"), nested],
        )
        self.trust()
        self.assertEqual(len(found(self.doctor(), "nested")), 2)

    def test_markers_and_a_malformed_config_are_unchecked(self):
        self.trust(extra='project_root_markers = [".hg"]\n')
        report = self.doctor()
        self.assertTrue(report.incomplete)
        self.assertIn("project_root_markers", found(report, "unchecked")[0])
        write(os.path.join(self.codex_home, "config.toml"), "projects = [\n")
        self.assertTrue(self.doctor().incomplete)

    def test_link_reports_trust(self):
        self.trust()
        report = link.run(self.checkout, self.checkout, interactive=False)
        self.assertTrue(
            any(
                n.startswith(f"codex: {self.checkout} is trusted")
                for n in found(report, "note")
            )
        )
