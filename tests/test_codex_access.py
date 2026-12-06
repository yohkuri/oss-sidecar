import os
import sys
import unittest
from types import SimpleNamespace
from typing import Any
from unittest import mock

from helpers import (
    RepoTestCase,
    call_hook,
    git,
    hook_payload,
    present,
    read,
    stage_codex_rule,
    write,
)
from helpers import (
    write_codex_trust as trust,
)

from oss_sidecar import codex_access
from oss_sidecar import connection as conn

SESSION = "s1"


class DecideTest(RepoTestCase):
    def setUp(self):
        super().setUp()
        self.checkout = self.make_checkout()
        self.env = {"HOME": self.home}

    def decide(self, layer=None, worktree=None):
        config = codex_access.load(self.env)
        assert config is not None
        worktree = worktree or self.checkout
        return codex_access.decide(config, layer or worktree, worktree)

    def test_no_config_file(self):
        self.assertIsNone(codex_access.load(self.env))

    def test_codex_home_is_followed(self):
        other = os.path.join(self.tmp, "codex-home")
        write(
            os.path.join(other, "config.toml"),
            f'[projects."{self.checkout}"]\ntrust_level = "trusted"\n',
        )
        config = present(codex_access.load({"CODEX_HOME": other}))
        self.assertEqual(config.projects, {self.checkout: "trusted"})

    def test_codex_home_as_codex_takes_it(self):
        default = os.path.join(self.home, ".codex")
        not_utf8 = os.fsdecode(os.path.join(os.fsencode(self.tmp), b"\xff"))
        for value in ("", not_utf8):  # Codex counts either as unset
            env = {"HOME": self.home, "CODEX_HOME": value}
            self.assertEqual(
                (codex_access.home(env), codex_access.runtime_home(env)),
                (default, default),
                repr(value),
            )
            self.assertIsNone(codex_access.home_problem(env))
            # no ~/.codex yet: not an error
            self.assertIsNone(codex_access.load_for_trust(env))

    def test_an_empty_home_falls_back_to_the_account(self):
        account = os.path.join(self.tmp, "account")
        trust(account, {self.checkout: "trusted"})
        with mock.patch("pwd.getpwuid", return_value=SimpleNamespace(pw_dir=account)):
            env = {"HOME": ""}
            self.assertEqual(codex_access.home(env), os.path.join(account, ".codex"))
            self.assertEqual(
                present(codex_access.load_for_trust(env)).projects,
                {self.checkout: "trusted"},
            )

    def test_no_home_at_all(self):
        lookups: tuple[dict[str, Any], ...] = (
            {"side_effect": KeyError("uid")},
            {"return_value": SimpleNamespace(pw_dir="")},
        )
        for lookup, env in [
            (lookup, env) for lookup in lookups for env in ({"HOME": ""}, {})
        ]:
            with (
                mock.patch("pwd.getpwuid", **lookup),
                mock.patch.dict(os.environ, clear=False) as environ,
            ):
                environ.pop("HOME", None)
                self.assertIn(
                    "finds no home directory", present(codex_access.home_problem(env))
                )
                with self.assertRaises(codex_access.InvalidHome):
                    codex_access.home(env)
                with self.assertRaises(codex_access.InvalidHome):
                    codex_access.load_for_trust(env)
                other = os.path.join(self.tmp, "codex-home")
                os.makedirs(other, exist_ok=True)
                self.assertIsNone(
                    codex_access.home_problem({"HOME": "", "CODEX_HOME": other})
                )

    def test_a_relative_home_is_made_absolute_from_here(self):
        self.assertEqual(
            codex_access.home({"HOME": "rel/../me"}),
            os.path.join(os.getcwd(), "me", ".codex"),
        )

    def test_a_malformed_config_is_an_error(self):
        write(os.path.join(self.home, ".codex", "config.toml"), "projects = [\n")
        with self.assertRaises(codex_access.ConfigError):
            codex_access.load(self.env)

    def test_trusted_untrusted_and_undecided(self):
        trust(self.home, {self.checkout: "trusted"})
        self.assertTrue(self.decide().trusted)
        trust(self.home, {self.checkout: "untrusted"})
        decision = self.decide()
        self.assertEqual((decision.level, decision.key), ("untrusted", self.checkout))
        trust(self.home, {})
        self.assertEqual(self.decide(), codex_access.Decision(None, None))

    def test_a_trusted_parent_does_not_cover_the_checkout(self):
        trust(self.home, {self.work: "trusted"})
        self.assertFalse(self.decide().trusted)

    def test_a_linked_worktree_inherits_the_main_checkouts_trust(self):
        wt = self.make_worktree(self.checkout, "foo-wt", "foo-wt")
        trust(self.home, {self.checkout: "trusted"})
        self.assertEqual(codex_access.main_root(wt), self.checkout)
        self.assertEqual(self.decide(worktree=wt).key, self.checkout)

    def test_the_worktrees_own_decision_comes_first(self):
        wt = self.make_worktree(self.checkout, "foo-wt", "foo-wt")
        trust(self.home, {self.checkout: "trusted", wt: "untrusted"})
        self.assertEqual(self.decide(worktree=wt).level, "untrusted")

    def test_a_layers_own_decision_comes_first(self):
        sub = os.path.join(self.checkout, "sub")
        os.makedirs(sub)
        trust(self.home, {self.checkout: "untrusted", sub: "trusted"})
        self.assertTrue(self.decide(layer=sub).trusted)
        self.assertFalse(self.decide().trusted)

    def test_the_canonical_spelling_comes_before_the_one_given(self):
        alias = os.path.join(self.tmp, "alias")
        os.symlink(self.checkout, alias)
        trust(self.home, {self.checkout: "untrusted", alias: "trusted"})
        self.assertEqual(self.decide(worktree=alias).level, "untrusted")
        trust(self.home, {alias: "trusted"})
        self.assertTrue(self.decide(worktree=alias).trusted)

    def test_keys_are_not_canonicalized(self):
        alias = os.path.join(self.tmp, "alias")
        os.symlink(self.checkout, alias)
        trust(self.home, {alias: "trusted"})
        self.assertFalse(self.decide().trusted)

    def test_no_main_root_for_a_separate_git_dir(self):
        separate = os.path.join(self.tmp, "separate")
        os.makedirs(separate)
        git(
            separate,
            "init",
            "-q",
            f"--separate-git-dir={os.path.join(self.tmp, 'sep.git')}",
        )
        self.assertIsNone(codex_access.main_root(separate))

    def test_a_moved_worktree_inherits_nothing(self):
        wt = self.make_worktree(self.checkout, "foo-wt", "foo-wt")
        moved = os.path.join(self.tmp, "moved-wt")
        os.rename(wt, moved)
        self.assertIsNone(codex_access.main_root(moved))

    @unittest.skipUnless(
        sys.platform == "darwin", "macOS spells canonical paths as the file system does"
    )
    def test_the_canonical_spelling_follows_the_file_system(self):
        upper = os.path.join(
            os.path.dirname(self.checkout), os.path.basename(self.checkout).upper()
        )
        if not os.path.exists(upper):
            self.skipTest("a case-sensitive file system")
        self.assertEqual(codex_access.canonical(upper), self.checkout)
        trust(self.home, {self.checkout: "untrusted", upper: "trusted"})
        self.assertEqual(self.decide(worktree=upper).level, "untrusted")

    def test_deep_nesting_is_a_config_error(self):
        write(
            os.path.join(self.home, ".codex", "config.toml"),
            "x = " + "[" * 100_000 + "]" * 100_000 + "\n",
        )
        with self.assertRaises(codex_access.ConfigError):
            codex_access.load(self.env)

    def test_relative_roots_are_relative_to_the_config(self):
        write(
            os.path.join(self.home, ".codex", "config.toml"),
            '[sandbox_workspace_write]\nwritable_roots = ["../work"]\n',
        )
        self.assertEqual(
            present(codex_access.load(self.env)).writable_roots,
            (os.path.join(self.home, "work"),),
        )

    def test_a_projects_table_codex_refuses_is_an_error(self):
        for text in (
            "projects = []\n",
            '[projects]\n"/a" = 1\n',
            '[projects."/a"]\ntrust_level = "maybe"\n',
        ):
            write(os.path.join(self.home, ".codex", "config.toml"), text)
            with self.assertRaises(codex_access.ConfigError, msg=text):
                codex_access.load(self.env)

    def test_symlinked_worktree_metadata_inherits_nothing(self):
        wt = self.make_worktree(self.checkout, "foo-wt", "foo-wt")
        git_dir = git(wt, "rev-parse", "--path-format=absolute", "--git-dir").strip()
        commondir = os.path.join(git_dir, "commondir")
        copy = os.path.join(self.tmp, "commondir")
        write(copy, read(commondir))
        os.unlink(commondir)
        os.symlink(copy, commondir)
        self.assertIsNone(codex_access.main_root(wt))

    def test_roots_from_home_and_a_canonical_codex_home(self):
        write(
            os.path.join(self.home, ".codex", "config.toml"),
            '[sandbox_workspace_write]\nwritable_roots = ["~/a", "~"]\n',
        )
        self.assertEqual(
            present(codex_access.load(self.env)).writable_roots,
            (os.path.join(self.home, "a"), self.home),
        )
        real = os.path.join(self.tmp, "real", "codex")
        write(
            os.path.join(real, "config.toml"),
            '[sandbox_workspace_write]\nwritable_roots = ["../b"]\n',
        )
        alias = os.path.join(self.tmp, "alias-home")
        os.symlink(real, alias)
        roots = present(
            codex_access.load({"HOME": self.home, "CODEX_HOME": alias})
        ).writable_roots
        self.assertEqual(roots, (os.path.join(self.tmp, "real", "b"),))

    def test_a_tilde_root_with_a_relative_home_resolves_against_codex_home(self):
        # Codex expands `~` with HOME as written, then resolves the result
        # against the directory of the config file (source).
        other = os.path.join(self.tmp, "codex-home")
        write(
            os.path.join(other, "config.toml"),
            '[sandbox_workspace_write]\nwritable_roots = ["~/a"]\n',
        )
        roots = present(
            codex_access.load({"HOME": "me", "CODEX_HOME": other})
        ).writable_roots
        self.assertEqual(roots, (os.path.join(other, "me", "a"),))

    def test_roots_from_the_accounts_home_when_home_is_empty(self):
        account = os.path.join(self.tmp, "account")
        write(
            os.path.join(account, ".codex", "config.toml"),
            '[sandbox_workspace_write]\nwritable_roots = ["~/a"]\n',
        )
        with mock.patch("pwd.getpwuid", return_value=SimpleNamespace(pw_dir=account)):
            self.assertEqual(
                present(codex_access.load({"HOME": ""})).writable_roots,
                (os.path.join(account, "a"),),
            )

    def test_writable_roots_and_markers(self):
        write(
            os.path.join(self.home, ".codex", "config.toml"),
            'project_root_markers = [".hg"]\n[sandbox_workspace_write]\nwritable_roots = ["/a", "/b/c"]\n',
        )
        config = present(codex_access.load(self.env))
        self.assertTrue(config.markers)
        self.assertEqual(codex_access.replaced_roots(config, "/a"), ["/b/c"])
        self.assertTrue(codex_access.covers(config, "/b/c/d"))
        self.assertFalse(codex_access.covers(config, "/b/cd"))


class TrackedWarningTest(RepoTestCase):
    def setUp(self):
        super().setUp()
        self.checkout, self.store = self.make_linked()

    def track(self, worktree):
        stage_codex_rule(worktree)
        git(worktree, "commit", "-q", "-m", "track")

    def call(self, event="SessionStart", agent="claude", cwd=None, **payload):
        cwd = cwd or self.checkout
        out = call_hook(agent, event, hook_payload(agent, cwd, SESSION, **payload), cwd)
        return out.get("systemMessage", "").splitlines()

    def warning(self, worktree, event="SessionStart"):
        fields = {"stop_hook_active": False} if event == "Stop" else {}
        return [n for n in self.call(event, cwd=worktree, **fields) if "tracks" in n]

    def test_warned_at_session_start_where_trusted(self):
        wt = self.make_worktree(self.checkout, "foo-wt", "foo-wt")
        self.track(wt)
        self.assertEqual(self.warning(wt), [])
        trust(self.home, {self.checkout: "trusted"})
        told = self.warning(wt)
        self.assertEqual(len(told), 1, told)
        self.assertIn(
            f"tracks {os.path.join(wt, '.codex')}/, and Codex trusts {self.checkout}",
            told[0],
        )
        self.assertEqual(len(self.warning(wt)), 1)  # every session start

    def test_a_file_that_became_tracked_unchanged_is_warned(self):
        trust(self.home, {self.checkout: "trusted"})
        git(self.checkout, "add", "-f", ".codex/config.toml")
        self.assertEqual(len(self.warning(self.checkout)), 1)

    def test_stop_warns_after_a_branch_switch_once(self):
        trust(self.home, {self.checkout: "trusted"})
        wt = self.make_worktree(self.checkout, "foo-wt", "foo-wt")
        self.track(wt)
        self.call(cwd=wt)
        git(wt, "switch", "-q", "-c", "plain", "main")
        self.assertEqual(self.warning(wt, "Stop"), [])
        git(wt, "switch", "-q", "foo-wt")
        stop = self.warning(wt, "Stop")
        self.assertEqual(len(stop), 1)
        self.assertEqual(self.warning(wt, "Stop"), [])

    def test_a_check_that_fails_keeps_what_was_told(self):
        trust(self.home, {self.checkout: "trusted"})
        git(self.checkout, "add", "-f", ".codex/config.toml")
        self.assertEqual(len(self.warning(self.checkout)), 1)
        config = os.path.join(self.home, ".codex", "config.toml")
        good = read(config)
        write(config, "projects = [\n")
        self.assertEqual(self.warning(self.checkout, "Stop"), [])
        write(config, good)
        self.assertEqual(self.warning(self.checkout, "Stop"), [])  # not told again

    def test_a_projects_table_codex_refuses_keeps_what_was_told(self):
        trust(self.home, {self.checkout: "trusted"})
        git(self.checkout, "add", "-f", ".codex/config.toml")
        self.assertEqual(len(self.warning(self.checkout)), 1)
        config = os.path.join(self.home, ".codex", "config.toml")
        good = read(config)
        write(config, "projects = []\n")
        self.assertEqual(self.warning(self.checkout, "Stop"), [])
        write(config, good)
        self.assertEqual(self.warning(self.checkout, "Stop"), [])  # not told again

    def test_a_warning_that_cleared_is_told_again_in_a_resumed_session(self):
        trust(self.home, {self.checkout: "trusted"})
        git(self.checkout, "add", "-f", ".codex/config.toml")
        self.assertEqual(len(self.warning(self.checkout)), 1)
        git(self.checkout, "rm", "-q", "--cached", ".codex/config.toml")
        self.assertEqual(self.warning(self.checkout), [])
        git(self.checkout, "add", "-f", ".codex/config.toml")
        self.assertEqual(len(self.warning(self.checkout, "Stop")), 1)

    def test_antigravity_gets_a_warning_present_at_start_at_its_next_turn(self):
        trust(self.home, {self.checkout: "trusted"})
        git(self.checkout, "add", "-f", ".codex/config.toml")
        self.call(agent="antigravity")
        self.call(
            "Stop",
            agent="antigravity",
            terminationReason="NO_TOOL_CALL",
            executionNum=0,
        )
        out = call_hook(
            "antigravity",
            "PreInvocation",
            hook_payload("antigravity", self.checkout, SESSION, invocationNum=0),
            self.checkout,
        )
        self.assertIn(
            "the current branch tracks",
            out["injectSteps"][0]["systemMessage"]["systemMessage"],
        )

    def test_markers_give_no_warning(self):
        trust(
            self.home,
            {self.checkout: "trusted"},
            extra='project_root_markers = [".git"]\n',
        )
        git(self.checkout, "add", "-f", ".codex/config.toml")
        self.assertEqual(self.warning(self.checkout), [])

    def test_antigravity_gets_the_stop_warning_at_its_next_turn(self):
        trust(self.home, {self.checkout: "trusted"})
        self.call(agent="antigravity")
        git(self.checkout, "add", "-f", ".codex/config.toml")
        self.call(
            "Stop",
            agent="antigravity",
            terminationReason="NO_TOOL_CALL",
            executionNum=0,
        )
        out = call_hook(
            "antigravity",
            "PreInvocation",
            hook_payload("antigravity", self.checkout, SESSION, invocationNum=0),
            self.checkout,
        )
        context = out["injectSteps"][0]["systemMessage"]["systemMessage"]
        self.assertIn("the current branch tracks", context)

    def test_no_warning_for_the_tools_own_codex(self):
        trust(self.home, {self.checkout: "trusted"})
        self.assertEqual(self.warning(self.checkout), [])
        self.assertTrue(
            os.path.isfile(
                os.path.join(self.checkout, conn.CODEX_DIR, conn.CODEX_CONFIG)
            )
        )
