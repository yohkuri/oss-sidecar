import contextlib
import io
import os
import unittest
from unittest import mock

from helpers import (
    MANIFEST,
    RepoTestCase,
    found,
    git,
    read,
    run_cli,
    sh,
    write,
    write_executable,
)

from oss_sidecar import create, link
from oss_sidecar import template as tpl
from oss_sidecar.report import Report

JA_HANDOFF = (
    '[handoff]\nsections = ["次にやること", "検討して見送ったこと", "済んだこと"]\n'
)
JA_TRANSLATIONS = '\n[translations]\nlang = "ja"\nsuffix = "-ja"\n'
JA_MANIFEST = JA_HANDOFF + JA_TRANSLATIONS


def read_manifest(store: str) -> str:
    return read(os.path.join(store, tpl.MANIFEST))


class CreateTestCase(RepoTestCase):
    def setUp(self):
        super().setUp()
        self.report = Report()

    def template(self, name: str, files: dict[str, str]) -> str:
        root = os.path.join(self.home, ".config", "oss-sidecar", "templates", name)
        for path, text in files.items():
            write(os.path.join(root, path), text)
        return root

    def new(self, checkout, *, interactive=False, **options):
        return create.new(
            checkout, interactive=interactive, report=self.report, **options
        )

    def adopt(self, store, checkout, **options):
        return create.adopt(
            store, checkout, interactive=False, report=self.report, **options
        )


class NewTest(CreateTestCase):
    def test_creates_commits_and_links(self):
        checkout = self.make_checkout()
        store = self.new(checkout)
        self.assertEqual(store, os.path.join(self.work, "foo-local"))
        manifest = read_manifest(store)
        self.assertEqual(manifest, MANIFEST + "\n" + tpl.BUILTIN_MANIFEST)
        self.assertNotIn("max_section_lines", manifest)
        config = read(os.path.join(store, "config.md"))
        self.assertEqual(config, tpl.BUILTIN_CONFIG)
        self.assertNotIn("at most", config)
        self.assertEqual(
            read(os.path.join(store, ".gitignore")),
            "/.state/\n/translations/\n__pycache__/\n",
        )
        self.assertEqual(git(store, "log", "--format=%s"), "chore: initialize sidecar")
        self.assertEqual(git(store, "status", "--porcelain"), "")
        self.assert_connection_items(checkout, store)
        self.assertEqual(git(checkout, "config", "oss-sidecar.store"), store)

    def test_from_a_linked_worktree_it_goes_beside_the_main_checkout(self):
        checkout = self.make_checkout()
        worktree = self.make_worktree(checkout, "foo-topic", "topic")
        store = self.new(worktree)
        self.assertEqual(store, os.path.join(self.work, "foo-local"))
        self.assert_connection_items(worktree, store)
        self.assert_connection_items(checkout, store)

    def test_name(self):
        checkout = self.make_checkout()
        self.assertEqual(
            self.new(checkout, name="private"), os.path.join(self.work, "private")
        )
        for bad in ("", ".", "..", "a/b"):
            with self.assertRaises(create.CreateError):
                self.new(checkout, name=bad)

    def test_an_existing_path_is_refused(self):
        checkout = self.make_checkout()
        os.symlink("missing", os.path.join(self.work, "foo-local"))
        with self.assertRaisesRegex(create.CreateError, "already exists"):
            self.new(checkout)

    def test_public_without_a_remote(self):
        checkout = self.make_checkout(remote=None)
        with self.assertRaisesRegex(create.CreateError, "no remote"):
            self.new(checkout)
        self.assertFalse(os.path.lexists(os.path.join(self.work, "foo-local")))
        store = self.new(checkout, public="github.com/example/foo")
        self.assertEqual(
            git(checkout, "config", "oss-sidecar.public"), "github.com/example/foo"
        )
        self.assert_connection_items(checkout, store)

    def test_given_public_must_match_a_remote(self):
        checkout = self.make_checkout()
        with self.assertRaisesRegex(create.CreateError, "no remote"):
            self.new(checkout, public="github.com/example/other")
        with self.assertRaisesRegex(create.CreateError, "not host/owner/name"):
            self.new(checkout, public="foo")
        self.assertIn(
            'public = "github.com/Example/Foo"',
            read_manifest(self.new(checkout, public="github.com/Example/Foo")),
        )

    def test_several_repositories_ask(self):
        checkout = self.make_checkout()
        git(
            checkout, "remote", "add", "upstream", "https://github.com/upstream/foo.git"
        )
        git(checkout, "remote", "add", "same", "https://github.com/example/foo")
        with self.assertRaisesRegex(create.CreateError, "2 repositories"):
            self.new(checkout)
        asked = io.StringIO()
        with (
            mock.patch("builtins.input", return_value="2"),
            contextlib.redirect_stderr(asked),
        ):
            store = self.new(checkout, interactive=True)
        self.assertIn("2. github.com/upstream/foo", asked.getvalue())
        self.assertIn('public = "github.com/upstream/foo"', read_manifest(store))

    def test_an_ssh_alias_is_resolved(self):
        checkout = self.make_checkout(remote="work:example/foo.git")
        bin_dir = os.path.join(self.tmp, "bin")
        write_executable(
            os.path.join(bin_dir, "ssh"),
            '#!/bin/sh\nprintf "hostname github.com\\nport 22\\n"\n',
        )
        with mock.patch.dict(
            os.environ, {"PATH": f"{bin_dir}{os.pathsep}{os.environ['PATH']}"}
        ):
            store = self.new(checkout)
        self.assertIn('public = "github.com/example/foo"', read_manifest(store))

    def test_a_personal_template(self):
        self.template(
            "ja",
            {
                ".sidecar/manifest.toml": JA_MANIFEST,
                "config.md": "# 個人的な指示\n",
                ".gitignore": ".DS_Store\n",
                ".untranslated": "# 訳さない\n",
                "docs/translations/notes.md": "nested names are fine\n",
            },
        )
        checkout = self.make_checkout()
        store = self.new(checkout, template="ja")
        self.assertEqual(read(os.path.join(store, "config.md")), "# 個人的な指示\n")
        self.assertTrue(read_manifest(store).endswith(JA_MANIFEST))
        self.assertEqual(
            read(os.path.join(store, ".gitignore")),
            ".DS_Store\n/.state/\n/translations/\n__pycache__/\n",
        )
        tracked = git(store, "ls-files").split("\n")
        self.assertIn("docs/translations/notes.md", tracked)
        self.assertIn(".untranslated", tracked)
        self.assertTrue(found(self.report, "created"))

    def test_bad_templates_are_refused_before_anything_is_written(self):
        checkout = self.make_checkout()
        good = {".sidecar/manifest.toml": JA_MANIFEST, "config.md": "x\n"}
        cases = {
            "missing": {".sidecar/manifest.toml": JA_MANIFEST},
            "version": {**good, ".sidecar/manifest.toml": "version = 1\n"},
            "unknown": {
                **good,
                ".sidecar/manifest.toml": '[translations]\nlang = "ja"\nsufix = "-ja"\n',
            },
            "invalid": {
                **good,
                ".sidecar/manifest.toml": '[handoff]\nsections = ["A", "A", "B"]\n',
            },
            "limit": {
                **good,
                ".sidecar/manifest.toml": JA_HANDOFF
                + "max_section_lines = 0\n"
                + JA_TRANSLATIONS,
            },
            "toml": {**good, ".sidecar/manifest.toml": "[handoff\n"},
            "big": {**good, "config.md": "x" * (tpl.RULE_LIMIT + 1)},
            "state": {**good, ".state/x": ""},
            "translations": {**good, "translations/x.md": ""},
            "git": {**good, "sub/.git/HEAD": ""},
            "ignore": {**good, ".gitignore/x": ""},
        }
        for name, files in cases.items():
            self.template(name, files)
        root = self.template("link", good)
        os.symlink("config.md", os.path.join(root, "alias.md"))
        for name in [*cases, "link", "absent", "../x"]:
            with self.subTest(name), self.assertRaises(tpl.TemplateError):
                self.new(checkout, template=name)
            self.assertFalse(os.path.lexists(os.path.join(self.work, "foo-local")))

    def test_a_failed_commit_removes_only_what_it_made(self):
        checkout = self.make_checkout()
        self.install_hook(checkout, "commit-msg", "#!/bin/sh\necho no >&2\nexit 1\n")
        with self.assertRaises(link.git.GitError):
            self.new(checkout)
        self.assertFalse(os.path.lexists(os.path.join(self.work, "foo-local")))
        self.assertIsNone(link.git.config_get(checkout, "oss-sidecar.store"))

    def test_a_git_template_directory_adds_nothing(self):
        checkout = self.make_checkout()
        templates = os.path.join(self.tmp, "git-template")
        write_executable(
            os.path.join(templates, "hooks", "commit-msg"), "#!/bin/sh\nexit 1\n"
        )
        write(os.path.join(templates, "info", "exclude"), "config.md\n")
        git(checkout, "config", "--global", "init.templateDir", templates)
        store = self.new(checkout)
        self.assertIn("config.md", git(store, "ls-files").split("\n"))

    def test_an_ignored_template_file_is_reported(self):
        self.template(
            "hidden",
            {
                ".sidecar/manifest.toml": "",
                "config.md": "x\n",
                "notes/a.md": "a\n",
                ".gitignore": "notes/\n",
            },
        )
        checkout = self.make_checkout()
        with self.assertRaisesRegex(create.CreateError, "lacks notes/a.md"):
            self.new(checkout, template="hidden")
        self.assertFalse(os.path.lexists(os.path.join(self.work, "foo-local")))

    def test_a_clone_linked_elsewhere_is_refused_first(self):
        checkout, _ = self.make_linked()
        with self.assertRaisesRegex(create.CreateError, "is linked to"):
            self.new(checkout, name="other-local")
        self.assertFalse(os.path.lexists(os.path.join(self.work, "other-local")))

    def test_a_replaced_blob_does_not_hide_what_was_committed(self):
        checkout = self.make_checkout()
        self.install_hook(
            checkout,
            "pre-commit",
            "#!/bin/sh\ncp config.md ../orig\necho changed >> config.md\ngit add config.md\n",
        )
        self.install_hook(
            checkout,
            "post-commit",
            "#!/bin/sh\nmv ../orig config.md\ngit replace -f $(git rev-parse HEAD:config.md) $(git hash-object -w config.md)\n",
        )
        with self.assertRaisesRegex(create.CreateError, "holds another config.md"):
            self.new(checkout)
        self.assertFalse(os.path.lexists(os.path.join(self.work, "foo-local")))

    def test_an_ownership_path_that_is_no_directory_stops_it_first(self):
        checkout = self.make_checkout()
        write(os.path.join(checkout, ".git", "oss-sidecar"), "")
        with self.assertRaisesRegex(create.CreateError, "not a directory"):
            self.new(checkout)
        self.assertFalse(os.path.lexists(os.path.join(self.work, "foo-local")))

    def test_an_id_the_manifest_cannot_hold_is_no_choice(self):
        checkout = self.make_checkout()
        git(checkout, "remote", "add", "odd", "https://github.com/exa\x7fmple/foo.git")
        self.assertIn(
            'public = "github.com/example/foo"', read_manifest(self.new(checkout))
        )

    def test_ssh_resolution_does_not_see_inherited_repository_variables(self):
        checkout = self.make_checkout(remote="work:example/foo.git")
        bin_dir = os.path.join(self.tmp, "bin")
        write_executable(
            os.path.join(bin_dir, "ssh"),
            '#!/bin/sh\nprintf "hostname %s\\nport 22\\n" "${GIT_DIR:-github.com}"\n',
        )
        env = {
            "PATH": f"{bin_dir}{os.pathsep}{os.environ['PATH']}",
            "GIT_DIR": "elsewhere.example",
        }
        with mock.patch.dict(os.environ, env):
            store = self.new(checkout)
        self.assertIn('public = "github.com/example/foo"', read_manifest(store))

    def test_the_resume_command_quotes_the_checkout(self):
        checkout = self.make_checkout("my foo")
        with (
            mock.patch("oss_sidecar.link.connect", side_effect=link.LinkError("boom")),
            self.assertRaisesRegex(
                create.CreateError, f"sidecar link '{checkout}' run there"
            ),
        ):
            self.new(checkout)

    def test_a_failed_link_keeps_the_sidecar(self):
        checkout = self.make_checkout()
        with (
            mock.patch("oss_sidecar.link.connect", side_effect=link.LinkError("boom")),
            self.assertRaisesRegex(
                create.CreateError, "stays, and sidecar link .*foo run there resumes"
            ),
        ):
            self.new(checkout)
        self.assertTrue(os.path.isdir(os.path.join(self.work, "foo-local", ".git")))

    def test_a_hook_that_changes_files_after_the_commit_is_caught(self):
        checkout = self.make_checkout()
        self.install_hook(
            checkout,
            "post-commit",
            "#!/bin/sh\necho 'public = \"github.com/other/foo\"' >> .sidecar/manifest.toml\n",
        )
        with self.assertRaisesRegex(
            create.CreateError, "changed after the first commit"
        ):
            self.new(checkout)
        self.assertFalse(os.path.lexists(os.path.join(self.work, "foo-local")))

    def test_a_file_committed_as_a_symlink_is_caught(self):
        checkout = self.make_checkout()
        self.install_hook(
            checkout,
            "pre-commit",
            '#!/bin/sh\nc=$(cat config.md)\nrm config.md\nln -s "$c" config.md\ngit add config.md\n',
        )
        self.template(
            "short", {".sidecar/manifest.toml": "", "config.md": "short"}
        )  # a symlink's target holds the same bytes
        with self.assertRaisesRegex(create.CreateError, "other than a regular file"):
            self.new(checkout, template="short")
        self.assertFalse(os.path.lexists(os.path.join(self.work, "foo-local")))

    def test_global_excludes_still_get_the_rules_committed(self):
        checkout = self.make_checkout()
        excludes = os.path.join(self.tmp, "excludes")
        write(excludes, ".state/\ntranslations/\n__pycache__/\n")
        git(checkout, "config", "--global", "core.excludesFile", excludes)
        store = self.new(checkout)
        self.assertEqual(
            git(store, "show", "HEAD:.gitignore"),
            "/.state/\n/translations/\n__pycache__/",
        )

    def test_an_unreadable_record_stops_it_before_it_writes(self):
        checkout = self.make_checkout()
        self.make_worktree(checkout, "foo-topic", "topic")
        record = os.path.join(
            checkout, ".git", "worktrees", "foo-topic", "oss-sidecar", "owned.json"
        )
        write(record, "{")
        with self.assertRaises(link.ownership.RecordError):
            self.new(checkout)
        self.assertFalse(os.path.lexists(os.path.join(self.work, "foo-local")))

    def test_remotes_that_name_nothing_usable_are_skipped(self):
        checkout = self.make_checkout()
        git(checkout, "remote", "add", "mirror", "https://example.com/project.git")
        git(
            checkout,
            "config",
            "remote.pushonly.pushurl",
            "https://github.com/example/push.git",
        )
        store = self.new(checkout)
        self.assertIn('public = "github.com/example/foo"', read_manifest(store))

    def test_a_provisional_binding_compares_as_public_does(self):
        checkout = self.make_checkout(remote=None)
        git(checkout, "config", "oss-sidecar.public", "GitHub.com/Example/Foo")
        self.new(checkout, public="github.com/Example/Foo")
        git(checkout, "config", "oss-sidecar.public", "github.com/example/bar")
        with self.assertRaisesRegex(link.LinkError, "bound to"):
            link.link_first(os.path.join(self.work, "foo-local"), checkout, Report())

    def test_an_odd_answer_is_no_answer(self):
        checkout = self.make_checkout()
        git(
            checkout, "remote", "add", "upstream", "https://github.com/upstream/foo.git"
        )
        for answer in ("²", "0", "3", ""):
            with (
                self.subTest(answer),
                mock.patch("builtins.input", return_value=answer),
                contextlib.redirect_stderr(io.StringIO()),
                self.assertRaisesRegex(create.CreateError, "no repository chosen"),
            ):
                self.new(checkout, interactive=True)

    def test_the_cli_ignores_inherited_repository_variables(self):
        checkout = self.make_checkout()
        other = self.make_checkout("other")
        with mock.patch.dict(
            os.environ, {"GIT_DIR": os.path.join(other, ".git"), "GIT_WORK_TREE": other}
        ):
            code, out, err = run_cli(self.work, "new", checkout)
        self.assertEqual(code, 0, err)
        self.assertIn("created", out)
        self.assertEqual(
            git(checkout, "config", "oss-sidecar.store"),
            os.path.join(self.work, "foo-local"),
        )
        self.assertEqual(git(other, "log", "--format=%s"), "init")


class AdoptTest(CreateTestCase):
    def test_a_gitignore_that_appears_meanwhile_is_not_replaced(self):
        checkout = self.make_checkout()
        store = self.hand_built()
        gitignore = os.path.join(store, ".gitignore")

        def absent_then_saved(fd, name):
            write(gitignore, "saved meanwhile\n")

        with (
            mock.patch("oss_sidecar.create._read_at", side_effect=absent_then_saved),
            self.assertRaises(FileExistsError),
        ):
            self.adopt(store, checkout)
        self.assertEqual(read(gitignore), "saved meanwhile\n")
        self.assertFalse(
            os.path.lexists(os.path.join(store, ".sidecar", "manifest.toml"))
        )

    def test_adds_a_manifest_and_ignore_rules_and_commits_nothing(self):
        checkout = self.make_checkout()
        store = self.hand_built()
        self.assertEqual(self.adopt(store, checkout), store)
        self.assertEqual(read_manifest(store), MANIFEST)
        self.assertEqual(
            read(os.path.join(store, ".gitignore")),
            "/.state/\n/translations/\n__pycache__/\n",
        )
        self.assertEqual(read(os.path.join(store, "config.md")), "# mine\n")
        self.assertEqual(git(store, "log", "--format=%s"), "hand-built")
        self.assertIn(
            "adopt commits nothing; commit .gitignore and .sidecar/manifest.toml",
            "\n".join(m for _, m in self.report.lines),
        )
        self.assert_connection_items(checkout, store)

    def test_a_template_gives_the_modules_only(self):
        fragment = JA_HANDOFF + "max_section_lines = 40\n" + JA_TRANSLATIONS
        self.template(
            "ja",
            {
                ".sidecar/manifest.toml": fragment,
                "config.md": "# 雛形\n",
                "extra.md": "x\n",
            },
        )
        checkout = self.make_checkout()
        store = self.hand_built(
            {
                "config.md": "# mine\n",
                ".gitignore": ".state/\ntranslations/\n__pycache__/\n",
            }
        )
        self.adopt(store, checkout, template="ja")
        self.assertEqual(read_manifest(store), MANIFEST + "\n" + fragment)
        self.assertEqual(read(os.path.join(store, "config.md")), "# mine\n")
        self.assertFalse(os.path.exists(os.path.join(store, "extra.md")))
        self.assertEqual(
            read(os.path.join(store, ".gitignore")),
            ".state/\ntranslations/\n__pycache__/\n",
        )

    def test_rules_go_last_in_the_files_line_endings(self):
        checkout = self.make_checkout()
        store = self.hand_built(
            {"config.md": "x\n", ".gitignore": ".state/\r\n!.state/\r\n*.log"}
        )
        self.adopt(store, checkout)
        with open(os.path.join(store, ".gitignore"), "rb") as f:
            self.assertEqual(
                f.read(),
                b".state/\r\n!.state/\r\n*.log\r\n/.state/\r\n/translations/\r\n__pycache__/\r\n",
            )

    def test_keeps_existing_notes_and_translations(self):
        checkout = self.make_checkout()
        store = self.hand_built(
            {
                "config.md": "x\n",
                "handoff/main.md": "branch: refs/heads/main\nhead: unborn\n",
            }
        )
        write(
            os.path.join(store, "translations", "main", "README-ja.md"),
            "# foo（日本語訳）\n",
        )
        self.adopt(store, checkout)
        self.assertEqual(
            read(os.path.join(store, "translations", "main", "README-ja.md")),
            "# foo（日本語訳）\n",
        )
        self.assertEqual(
            git(store, "status", "--porcelain", "--untracked-files=all"),
            "?? .gitignore\n?? .sidecar/manifest.toml",
        )

    def test_refusals_write_nothing(self):
        checkout = self.make_checkout()
        cases = {
            "no config": {"README.md": "x\n"},
            "tracked state": {"config.md": "x\n", ".state/log": "x\n"},
            "tracked translations": {"config.md": "x\n", "translations/a.md": "x\n"},
            "manifest": {"config.md": "x\n", ".sidecar/manifest.toml": MANIFEST},
        }
        for number, (name, files) in enumerate(cases.items()):
            with self.subTest(name):
                store = self.hand_built(files, name=f"refusal-{number}")
                before = git(
                    store, "status", "--porcelain", "--untracked-files=all", "--ignored"
                )
                with self.assertRaises(create.CreateError):
                    self.adopt(store, checkout)
                self.assertEqual(
                    git(
                        store,
                        "status",
                        "--porcelain",
                        "--untracked-files=all",
                        "--ignored",
                    ),
                    before,
                )
                self.assertIsNone(link.git.config_get(checkout, "oss-sidecar.store"))
        store = self.hand_built()
        with self.assertRaisesRegex(create.CreateError, "not the root"):
            self.adopt(os.path.join(store, ".git"), checkout)
        os.symlink("elsewhere", os.path.join(store, ".gitignore"))
        with self.assertRaisesRegex(create.CreateError, "not a regular file"):
            self.adopt(store, checkout)
        self.template(
            "big",
            {".sidecar/manifest.toml": "", "config.md": "x" * (tpl.RULE_LIMIT + 1)},
        )
        os.unlink(os.path.join(store, ".gitignore"))
        with self.assertRaisesRegex(tpl.TemplateError, "bytes"):
            self.adopt(store, checkout, template="big")

    def test_the_manifest_never_lands_through_a_symlink(self):
        checkout = self.make_checkout()
        store = self.hand_built()
        outside = os.path.join(self.tmp, "outside")
        os.makedirs(outside)

        open_parent = create._in_dir

        def swap_before_open(root, path, **options):
            if path == tpl.MANIFEST:
                os.symlink(outside, os.path.join(store, ".sidecar"))
            return open_parent(root, path, **options)

        with (
            mock.patch.object(create, "_in_dir", side_effect=swap_before_open),
            self.assertRaises(OSError),
        ):
            self.adopt(store, checkout)
        self.assertEqual(os.listdir(outside), [])

    def test_a_failed_write_leaves_no_file(self):
        store = self.hand_built()
        fd = os.open(store, os.O_RDONLY)
        self.addCleanup(os.close, fd)
        with (
            mock.patch("os.fdopen", side_effect=OSError(28, "No space left on device")),
            self.assertRaises(OSError),
        ):
            create._create_at(fd, "manifest.toml", b"x")
        self.assertEqual(sorted(os.listdir(store)), [".git", "config.md"])


class EndToEndTest(CreateTestCase):
    """new, link and guard with real Git commands and the registered hooks."""

    def setUp(self):
        super().setUp()
        self.exe = self.register_config_guard()

    def test_new_link_and_guard(self):
        checkout = self.make_checkout()
        worktree = self.make_worktree(checkout, "foo-topic", "topic")
        proc = sh([self.exe, "new", checkout], self.work, check=False)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        store = os.path.join(self.work, "foo-local")
        self.assert_connection_items(worktree, store)
        proc = sh([self.exe, "link"], store, check=False)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        write(os.path.join(worktree, "notes.txt"), f"see {store}\n")
        git(worktree, "add", "notes.txt")
        proc = sh(["git", "commit", "-q", "-m", "notes"], worktree, check=False)
        self.assertEqual(proc.returncode, 1)
        self.assertIn(b"notes.txt:1", proc.stderr)


if __name__ == "__main__":
    unittest.main()
