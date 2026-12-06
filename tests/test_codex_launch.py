import os
import shutil
import unittest
from unittest import mock

from helpers import (
    RepoTestCase,
    git,
    read,
    run_cli,
    sh,
    stage_codex_rule,
    write,
    write_executable,
    write_launcher,
)

from oss_sidecar import codex_launch, ownership
from oss_sidecar import connection as conn

STORE = "/s"


def grant(*args: str) -> list[str]:
    argv = list(args)
    return codex_launch.parse(argv).argv(argv, STORE)


class ParseTest(unittest.TestCase):
    def refused(self, *args: str) -> str:
        with self.assertRaises(codex_launch.Refused) as e:
            codex_launch.parse(list(args))
        return str(e.exception)

    def test_a_new_session_gets_the_grant_first(self):
        self.assertEqual(grant(), ["--add-dir", STORE])
        self.assertEqual(
            grant("-m", "o3", "fix it"), ["--add-dir", STORE, "-m", "o3", "fix it"]
        )

    def test_exec_gets_the_grant_after_the_subcommand(self):
        self.assertEqual(
            grant("-c", "x=1", "exec", "--json", "go"),
            ["-c", "x=1", "exec", "--add-dir", STORE, "--json", "go"],
        )
        self.assertEqual(grant("e", "go"), ["e", "--add-dir", STORE, "go"])

    def test_exec_review_is_a_new_session(self):
        self.assertEqual(
            grant("exec", "review", "--commit", "abc"),
            ["exec", "--add-dir", STORE, "review", "--commit", "abc"],
        )
        self.assertEqual(
            grant("exec", "review", "--uncommitted"),
            ["exec", "--add-dir", STORE, "review", "--uncommitted"],
        )

    def test_continued_sessions_pass_through(self):
        for args in (
            ["resume", "--last"],
            ["fork", "id"],
            ["exec", "resume", "--last"],
            ["exec", "fork", "id", "go"],
        ):
            self.assertEqual(grant(*args), args)

    def test_a_subcommand_after_a_prompt_counts(self):
        args = ["exec", "fix bug", "resume", "--last"]
        self.assertEqual(grant(*args), args)

    def test_resume_or_fork_anywhere_before_the_separator_withholds_the_grant(self):
        self.assertEqual(grant("-m", "fork"), ["-m", "fork"])
        self.assertEqual(
            grant("exec", "--", "resume"), ["exec", "--add-dir", STORE, "--", "resume"]
        )

    def test_image_values(self):
        # -i takes values up to the next option, `-` included; --image= takes one.
        args = ["exec", "-i", "a.png", "-", "review"]
        self.assertEqual(grant(*args), ["exec", "--add-dir", STORE, *args[1:]])
        self.assertEqual(
            grant("-ia.png", "b.png", "login"),
            ["--add-dir", STORE, "-ia.png", "b.png", "login"],
        )
        self.assertIn("login", self.refused("--image=a.png", "login"))

    def test_a_short_image_value_given_with_equals_takes_one(self):
        self.assertIn("review", self.refused("-i=a.png", "review", "--help"))
        self.assertIn("login", self.refused("-i=a.png", "login"))

    def test_project_root_markers_in_a_config_option(self):
        for args in (
            ["-c", "project_root_markers=[]"],
            ["-cproject_root_markers=[]"],
            ["--config=project_root_markers = []"],
            ["exec", "--config", "project_root_markers=[]"],
        ):
            self.assertTrue(codex_launch.parse(args).markers, args)
        self.assertFalse(codex_launch.parse(["-c", "model=o3"]).markers)

    def test_profiles_are_collected_at_every_level(self):
        for args in (
            ["-p", "a"],
            ["-pa"],
            ["-p=a"],
            ["--profile", "a"],
            ["--profile=a"],
            ["exec", "-pa", "go"],
        ):
            self.assertEqual(codex_launch.parse(args).profiles, ("a",), args)
        self.assertEqual(
            codex_launch.parse(["-p", "a", "exec", "--profile", "b", "go"]).profiles,
            ("a", "b"),
        )
        self.assertEqual(codex_launch.parse(["-m", "o3", "--", "-p", "x"]).profiles, ())

    def test_profiles_of_a_continued_session_are_collected(self):
        for args in (
            ["resume", "-p", "w", "--last"],
            ["fork", "-p", "w", "id"],
            ["exec", "-p", "w", "resume", "--last"],
        ):
            launch = codex_launch.parse(args)
            self.assertEqual(
                (launch.profiles, launch.argv(args, STORE)), (("w",), args), args
            )

    def test_other_subcommands_are_refused(self):
        for name in (
            "login",
            "a",
            "apply",
            "cloud-tasks",
            "tcp-tunnel",
            "responses-api-proxy",
            "review",
            "help",
        ):
            self.assertIn(name, self.refused(name))
        self.assertIn("help", self.refused("exec", "help"))
        self.assertIn("mcp", self.refused("a prompt", "mcp"))

    def test_another_directory_is_refused_in_every_form(self):
        for args in (
            ["-C", "x"],
            ["-Cx"],
            ["--cd", "x"],
            ["--cd=x"],
            ["-hC", "x"],
            ["exec", "-C", "x"],
            ["resume", "--cd=x"],
        ):
            self.assertIn("-C and --cd", self.refused(*args), args)
        self.assertIn("--worktree", self.refused("exec", "--worktree"))
        self.assertIn("--remote", self.refused("--remote", "ws://h:1"))
        self.assertIn("--remote", self.refused("--remote=ws://h:1"))

    def test_c_in_a_value_is_not_refused(self):
        self.assertEqual(grant("-mC", "go"), ["--add-dir", STORE, "-mC", "go"])
        self.assertEqual(grant("-m", "-C"), ["--add-dir", STORE, "-m", "-C"])
        self.assertEqual(grant("--", "-C"), ["--add-dir", STORE, "--", "-C"])

    def test_hidden_aliases_are_known(self):
        self.assertEqual(grant("--yolo", "go"), ["--add-dir", STORE, "--yolo", "go"])
        self.assertEqual(grant("--not-so-yolo"), ["--add-dir", STORE, "--not-so-yolo"])

    def test_unknown_options(self):
        self.assertIn("--new-flag=<value>", self.refused("--new-flag", "go"))
        self.assertEqual(grant("--new=1", "go"), ["--add-dir", STORE, "--new=1", "go"])
        self.assertIn("-x", self.refused("-x"))


class LaunchTest(RepoTestCase):
    def setUp(self):
        super().setUp()
        self.checkout, self.store = self.make_linked()
        self.codex = os.path.join(self.checkout, ".codex")

    def check(self, cwd=None):
        relative = "" if cwd is None else os.path.relpath(cwd, self.checkout)
        return codex_launch.check(self.checkout, relative, self.store)

    def test_the_tools_own_codex_passes(self):
        self.assertEqual(self.check(), codex_launch.Check([], []))

    def test_foreign_content_in_the_root_codex(self):
        write(os.path.join(self.codex, "rules", "a.rules"), "")
        write(os.path.join(self.codex, "config.toml"), "model = 'x'\n")
        os.makedirs(os.path.join(self.codex, "empty"))
        foreign = self.check().foreign
        self.assertEqual(len(foreign), 3, foreign)
        self.assertTrue(
            any(
                line.startswith(os.path.join(self.codex, "empty") + "/:")
                for line in foreign
            )
        )

    def test_the_tools_content_for_another_sidecar_is_foreign(self):
        write(
            os.path.join(self.codex, "config.toml"),
            conn.codex_config("/elsewhere").decode(),
        )
        self.assertEqual(len(self.check().foreign), 1)

    def test_an_empty_config_toml_directory_is_foreign(self):
        os.unlink(os.path.join(self.codex, "config.toml"))
        os.makedirs(os.path.join(self.codex, "config.toml"))
        self.assertEqual(len(self.check().foreign), 1)

    def test_symlinks(self):
        os.unlink(os.path.join(self.codex, "config.toml"))
        target = os.path.join(self.tmp, "elsewhere.toml")
        write(target, "")
        os.symlink(target, os.path.join(self.codex, "config.toml"))
        self.assertIn("a symlink", self.check().foreign[0])
        os.unlink(os.path.join(self.codex, "config.toml"))
        os.rmdir(self.codex)
        other = os.path.join(self.tmp, "other-codex")
        os.makedirs(other)
        os.symlink(other, self.codex)
        self.assertIn("a symlink the tool did not make", self.check().foreign[0])

    def test_a_codex_that_is_a_file_loads_nothing(self):
        os.unlink(os.path.join(self.codex, "config.toml"))
        os.rmdir(self.codex)
        write(self.codex, "")
        self.assertEqual(self.check(), codex_launch.Check([], []))

    def test_layers_down_to_the_start_directory(self):
        sub = os.path.join(self.checkout, "a", "b")
        os.makedirs(sub)
        write(os.path.join(self.checkout, "a", ".codex", "config.toml"), "")
        write(
            os.path.join(self.checkout, "c", ".codex", "config.toml"), ""
        )  # not on the way
        self.assertEqual(
            self.check(sub).foreign,
            [
                f"{os.path.join(self.checkout, 'a', '.codex', 'config.toml')}: not written by the tool for this sidecar"
            ],
        )
        self.assertEqual(self.check().foreign, [])

    def test_a_sibling_starting_with_two_dots_is_on_the_way(self):
        sub = os.path.join(self.checkout, "..pkg")
        write(os.path.join(sub, ".codex", "x"), "")
        self.assertEqual(len(self.check(sub).foreign), 1)

    def test_an_empty_codex_is_foreign(self):
        os.unlink(os.path.join(self.codex, "config.toml"))
        self.assertIn("an empty directory", self.check().foreign[0])

    def test_a_directory_emptied_of_a_tracked_file_is_foreign(self):
        path = stage_codex_rule(self.checkout)
        os.unlink(path)
        foreign = self.check().foreign
        self.assertEqual(len(foreign), 1, foreign)
        self.assertIn("an empty directory", foreign[0])

    def test_a_tracked_descendant_does_not_make_a_file_tracked(self):
        config = os.path.join(self.codex, "config.toml")
        os.unlink(config)
        write(os.path.join(config, "README.md"), "")
        git(self.checkout, "add", "-f", ".codex/config.toml/README.md")
        os.unlink(os.path.join(config, "README.md"))
        os.rmdir(config)
        write(config, "model = 'x'\n")
        self.assertEqual(
            self.check().foreign,
            [f"{config}: not written by the tool for this sidecar"],
        )

    def test_the_main_checkouts_counterpart_in_a_linked_worktree(self):
        from oss_sidecar import link

        wt = self.make_worktree(self.checkout, "foo-wt", "foo-wt")
        link.run(self.checkout, self.checkout, interactive=False)
        self.assertEqual(codex_launch.check(wt, "", self.store).foreign, [])
        write(os.path.join(self.codex, "hooks.json"), "{}")
        foreign = codex_launch.check(wt, "", self.store).foreign
        self.assertEqual(len(foreign), 1)
        self.assertIn("Codex takes this worktree's hooks from it", foreign[0])

    def test_tracked_content_is_a_warning(self):
        path = stage_codex_rule(self.checkout)
        self.assertEqual(self.check(), codex_launch.Check([], [path]))

    def test_a_tracked_symlink_is_refused(self):
        os.symlink("/etc", os.path.join(self.codex, "rules"))
        git(self.checkout, "add", "-f", ".codex/rules")
        self.assertIn("a symlink the branch tracks", self.check().foreign[0])


class MainTest(RepoTestCase):
    def setUp(self):
        super().setUp()
        self.checkout, self.store = self.make_linked()
        self.bin = os.path.join(self.tmp, "bin")
        self.args_file = os.path.join(self.tmp, "args")
        write_executable(
            os.path.join(self.bin, "codex"),
            f'#!/bin/sh\nif [ "$1" = --version ]; then echo "codex-cli {codex_launch.KNOWN_VERSION}"; exit 0; fi\n'
            f'printf "%s\\n" "$@" > {self.args_file}\n',
        )
        self.enterContext(
            mock.patch.dict(
                os.environ, {"PATH": f"{self.bin}{os.pathsep}{os.environ['PATH']}"}
            )
        )

    def launch(self, *args, cwd=None):
        """Run sidecar codex up to the exec, and return what it would run."""
        with mock.patch("os.execv") as execv:
            code, out, err = run_cli(cwd or self.checkout, "codex", *args)
        return code, (execv.call_args.args[1][1:] if execv.called else None), out, err

    def test_starts_codex_with_the_grant(self):
        _code, argv, out, err = self.launch("exec", "--json", "go")
        self.assertEqual(argv, ["exec", "--add-dir", self.store, "--json", "go"])
        self.assertEqual((out, err), ("", ""))

    def test_help_and_separator_go_to_codex(self):
        self.assertEqual(self.launch("--help")[1], ["--add-dir", self.store, "--help"])
        self.assertEqual(
            self.launch("--", "-C")[1], ["--add-dir", self.store, "--", "-C"]
        )

    def test_really_execs(self):
        launcher = os.path.join(self.tmp, "bin", "sidecar")
        write_launcher(launcher)
        sh([launcher, "codex", "resume", "--last"], self.checkout)
        self.assertEqual(read(self.args_file), "resume\n--last\n")

    def test_refusals_exit_2(self):
        write(os.path.join(self.checkout, ".codex", "extra"), "")
        code, argv, _, err = self.launch()
        self.assertEqual((code, argv), (2, None))
        self.assertIn(os.path.join(self.checkout, ".codex", "extra"), err)
        self.assertIn("sidecar link", err)
        os.unlink(os.path.join(self.checkout, ".codex", "extra"))
        code, argv, _, err = self.launch("-C", "/tmp")
        self.assertEqual((code, argv), (2, None))

    def test_only_in_a_verified_linked_checkout(self):
        self.assertIn("this is the sidecar", self.launch(cwd=self.store)[3])
        record = ownership.load(os.path.join(self.checkout, ".git"))
        record["store"] = "/elsewhere"
        ownership.save(os.path.join(self.checkout, ".git"), record)
        code, _, _, err = self.launch()
        self.assertEqual(code, 2)
        self.assertIn("has not verified", err)

    def test_warnings_go_to_stderr(self):
        stage_codex_rule(self.checkout)
        _code, argv, out, err = self.launch("exec", "--json", "go")
        self.assertIsNotNone(argv)
        self.assertEqual(out, "")
        self.assertIn("tracks", err)

    def test_a_newer_manifest_is_refused(self):
        manifest = os.path.join(self.store, ".sidecar", "manifest.toml")
        write(manifest, read(manifest).replace("version = 1", "version = 99"))
        code, argv, _, err = self.launch()
        self.assertEqual((code, argv), (2, None))
        self.assertIn("upgrade oss-sidecar", err)

    def test_project_root_markers_are_refused(self):
        write(
            os.path.join(self.home, ".codex", "config.toml"),
            "project_root_markers = []\n",
        )
        code, _, _, err = self.launch()
        self.assertEqual(code, 2)
        self.assertIn("project_root_markers", err)
        os.unlink(os.path.join(self.home, ".codex", "config.toml"))
        self.assertEqual(self.launch("-c", "project_root_markers=[]")[0], 2)

    def test_project_root_markers_in_a_profile_are_refused(self):
        codex_home = os.path.join(self.home, ".codex")
        write(
            os.path.join(codex_home, "work.config.toml"), "project_root_markers = []\n"
        )
        write(os.path.join(codex_home, "plain.config.toml"), 'model = "o3"\n')
        for args in (
            ["-p", "work"],
            ["--profile=work"],
            ["exec", "-pwork", "go"],
            ["-p", "plain", "exec", "-p", "work", "go"],
        ):
            code, argv, _, err = self.launch(*args)
            self.assertEqual((code, argv), (2, None), args)
            self.assertIn(os.path.join(codex_home, "work.config.toml"), err)
        self.assertEqual(
            self.launch("-p", "plain", "exec", "go")[1],
            ["-p", "plain", "exec", "--add-dir", self.store, "go"],
        )

    def test_a_missing_profile_and_a_name_codex_refuses_are_left_to_codex(self):
        write(os.path.join(self.home, "x.config.toml"), "project_root_markers = []\n")
        self.assertIsNotNone(self.launch("-p", "nosuch")[1])
        self.assertIsNotNone(self.launch("-p", "../x")[1])

    def test_a_broken_profile_is_refused(self):
        write(
            os.path.join(self.home, ".codex", "bad.config.toml"),
            "project_root_markers = [\n",
        )
        code, argv, _, err = self.launch("-p", "bad")
        self.assertEqual((code, argv), (2, None))
        self.assertIn("bad.config.toml", err)

    def test_profiles_are_read_from_codex_home(self):
        codex_home = os.path.join(self.tmp, "codex-home")
        write(
            os.path.join(codex_home, "work.config.toml"), "project_root_markers = []\n"
        )
        self.assertIsNotNone(self.launch("-p", "work")[1])
        with mock.patch.dict(os.environ, {"CODEX_HOME": codex_home}):
            self.assertEqual(self.launch("-p", "work")[0], 2)
            self.assertEqual(self.launch("resume", "-p", "work", "--last")[0], 2)
        # Relative to where Codex starts, which is where the wrapper runs.
        with mock.patch.dict(os.environ, {"CODEX_HOME": os.path.relpath(codex_home)}):
            self.assertEqual(self.launch("-p", "work")[0], 2)

    def test_without_a_home_for_codex_it_is_refused(self):
        with (
            mock.patch.dict(os.environ, {"HOME": ""}),
            mock.patch("pwd.getpwuid", side_effect=KeyError("uid")),
        ):
            code, argv, _, err = self.launch()
        self.assertEqual((code, argv), (2, None))
        self.assertIn("finds no home directory", err)

    def test_an_unreadable_config_toml_is_refused(self):
        write(os.path.join(self.home, ".codex", "config.toml"), "model = [\n")
        code, argv, _, err = self.launch()
        self.assertEqual((code, argv), (2, None))
        self.assertIn(
            "sidecar codex cannot tell whether it sets project_root_markers", err
        )

    def test_git_variables_do_not_redirect_the_check(self):
        other = self.make_checkout("other")
        env = {"GIT_DIR": os.path.join(other, ".git"), "GIT_WORK_TREE": other}
        with mock.patch.dict(os.environ, env):
            write(os.path.join(self.checkout, ".codex", "extra"), "")
            code, argv, _, _err = self.launch()
            self.assertEqual(
                (code, argv), (2, None)
            )  # the checkout it runs in was checked
            self.assertEqual(
                os.environ["GIT_DIR"], env["GIT_DIR"]
            )  # and Codex gets them back

    def test_lazy_fetch_is_given_back_as_it_was(self):
        with mock.patch.dict(os.environ, {"GIT_NO_LAZY_FETCH": "0"}):
            self.launch()
            self.assertEqual(os.environ["GIT_NO_LAZY_FETCH"], "0")
        os.environ.pop("GIT_NO_LAZY_FETCH", None)
        self.launch()
        self.assertNotIn("GIT_NO_LAZY_FETCH", os.environ)

    def test_an_exec_failure_exits_2(self):
        with mock.patch("os.execv", side_effect=OSError("bad interpreter")):
            code, _out, err = run_cli(self.checkout, "codex")
        self.assertEqual(code, 2)
        self.assertIn("bad interpreter", err)

    def set_version(self, script):
        write_executable(os.path.join(self.bin, "codex"), f"#!/bin/sh\n{script}\n")

    def test_another_version_is_warned_once(self):
        self.set_version('echo "codex-cli 9.9.9"')
        _, argv, _, err = self.launch()
        self.assertIsNotNone(argv)
        self.assertIn("this is 9.9.9", err)
        self.assertEqual(self.launch()[3], "")
        self.set_version('echo "codex-cli 9.9.10"')
        self.assertIn("this is 9.9.10", self.launch()[3])
        self.set_version('echo "codex-cli 9.9.9"')
        self.assertIn(
            "this is 9.9.9", self.launch()[3]
        )  # only the version last warned of is kept

    def test_an_unreadable_version_is_warned_every_time(self):
        for script in (
            "exit 1",
            'echo "Codex unavailable"',
            r"printf 'codex-cli \377\n'",
        ):
            self.set_version(script)
            for _ in range(2):
                _, argv, _, err = self.launch()
                self.assertIsNotNone(argv, script)
                self.assertIn("cannot tell this Codex's version", err)
        self.assertFalse(
            os.path.lexists(
                os.path.join(self.store, ".state", codex_launch.VERSION_TOLD)
            )
        )

    def test_a_hard_linked_record_is_replaced_not_written_through(self):
        self.set_version('echo "codex-cli 9.9.9"')
        outside = os.path.join(self.tmp, "outside")
        write(outside, "keep")
        os.makedirs(os.path.join(self.store, ".state"), exist_ok=True)
        os.link(outside, os.path.join(self.store, ".state", codex_launch.VERSION_TOLD))
        self.assertIn("this is 9.9.9", self.launch()[3])
        self.assertEqual(read(outside), "keep")
        self.assertEqual(
            read(os.path.join(self.store, ".state", codex_launch.VERSION_TOLD)), "9.9.9"
        )
        self.assertEqual(
            sorted(os.listdir(os.path.join(self.store, ".state"))),
            [codex_launch.VERSION_TOLD],
        )

    def test_the_version_is_read_with_the_environment_codex_gets(self):
        self.set_version('echo "codex-cli ${GIT_DIR:-9.9.9}"')
        with mock.patch.dict(os.environ, {"GIT_DIR": "1.2.3"}):
            self.assertIn(
                "this is 1.2.3", self.launch()[3]
            )  # and the checks ran without it

    def test_without_a_usable_state_directory_it_warns_every_time(self):
        self.set_version('echo "codex-cli 9.9.9"')
        state = os.path.join(self.store, ".state")
        shutil.rmtree(state, ignore_errors=True)
        os.symlink(self.tmp, state)
        for _ in range(2):
            self.assertIn("this is 9.9.9", self.launch()[3])
        self.assertFalse(
            os.path.lexists(os.path.join(self.tmp, codex_launch.VERSION_TOLD))
        )

    def test_the_known_version_records_nothing(self):
        self.assertEqual(self.launch()[3], "")
        self.assertFalse(
            os.path.lexists(
                os.path.join(self.store, ".state", codex_launch.VERSION_TOLD)
            )
        )
