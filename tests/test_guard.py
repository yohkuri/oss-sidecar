import contextlib
import errno
import io
import os
import shutil
import subprocess
import tempfile
import unittest
from unittest import mock

from helpers import (
    MANIFEST,
    ORIGIN,
    RepoTestCase,
    found,
    git,
    git_version,
    read,
    run_cli,
    sh,
    write,
    write_executable,
    write_launcher,
)

from oss_sidecar import cli, doctor, link, prelude
from oss_sidecar import git as gitlib
from oss_sidecar.modules import guard
from oss_sidecar.report import Report


class ParseTest(unittest.TestCase):
    def test_batches_keep_groups_whole(self):
        groups: list[list[str]] = [["a" * 40_000], ["b" * 30_000, "c" * 30_000], ["d"]]
        batches = guard._batches(groups)
        self.assertEqual(batches, [["a" * 40_000], ["b" * 30_000, "c" * 30_000, "d"]])
        self.assertEqual(guard._batches([["x"], ["y"]]), [["x", "y"]])

    def test_added_lines_follow_hunk_counts(self):
        patch = "\n".join(  # noqa: FLY002
            [
                "diff --git a/a.txt b/a.txt",
                "--- a/a.txt",
                "+++ b/a.txt",
                "@@ -1,2 +1,3 @@",
                "-old",
                "-gone",
                "+++ looks like a header",
                "+second",
                "+third",
                "\\ No newline at end of file",
                "diff --git a/dir/b.txt b/dir/b.txt",
                "new file mode 100644",
                "--- /dev/null",
                "+++ b/dir/b.txt",
                "@@ -0,0 +7 @@",
                "+only",
                "",
            ]
        )
        self.assertEqual(
            list(guard.added_lines(patch)),
            [
                ("a.txt", 1, "++ looks like a header"),
                ("a.txt", 2, "second"),
                ("a.txt", 3, "third"),
                ("dir/b.txt", 7, "only"),
            ],
        )

    def test_message_lines_drop_comments_and_the_diff_below_the_cut(self):
        text = "subject\n\n# On branch x\nbody\n# ------------------------ >8 ------------------------\n+diff\n"
        expected = [
            (1, "subject", False),
            (2, "", False),
            (3, "# On branch x", True),
            (4, "body", False),
        ]
        self.assertEqual(guard.message_lines(text, "#"), expected)
        # Under core.commentChar=auto no line is a comment, but the cut line still ends the message.
        lines = guard.message_lines(text.replace("# -", "; -"), "auto")
        self.assertEqual(lines, [(n, line, False) for n, line, _ in expected])
        # A cut line is the whole line, as Git requires.
        self.assertEqual(
            len(guard.message_lines(f"a\n# {guard.SCISSORS} x\nb\n", "#")), 4
        )

    def test_pre_push_lines_with_a_line_break_in_the_local_ref(self):
        oid = "a" * 40
        updates = guard.Update.read(
            f"HEAD^{{/a\n\nb}} {oid} refs/heads/x {ZERO}\nmain {oid} refs/heads/main {oid}\n".encode()
        )
        self.assertEqual(
            updates,
            [
                guard.Update(oid, "refs/heads/x", ZERO),
                guard.Update(oid, "refs/heads/main", oid),
            ],
        )
        self.assertEqual(guard.Update.read(b""), [])
        with self.assertRaisesRegex(guard.Stop, "cannot read the pre-push line"):
            guard.Update.read(f"main {oid} refs/heads/main {oid}\ngarbage\n".encode())

    def test_refspec_destinations(self):
        match = gitlib.ref_matcher(["refs/remotes/origin/*", "refs/mirror/stable"])
        self.assertTrue(match("refs/remotes/origin/feature/x"))
        self.assertTrue(match("refs/mirror/stable"))
        self.assertFalse(match("refs/mirror/stable/wip"))
        self.assertFalse(match("refs/remotes/originals/main"))
        self.assertEqual(
            gitlib._ref_prefixes(
                [
                    "refs/remotes/origin/*",
                    "refs/remotes/origin/pr-*",
                    "refs/mirror/stable",
                ]
            ),
            ["refs/remotes/origin/", "refs/mirror/stable"],
        )
        # too long: list every ref
        self.assertEqual(
            gitlib._ref_prefixes([f"refs/m/{i:0100}" for i in range(1000)]), []
        )
        self.assertEqual(gitlib._ref_prefixes(["*"]), [])

    def test_path_forms(self):
        with mock.patch.dict(os.environ, {"HOME": "/home/u"}):
            self.assertEqual(
                guard.path_forms("/home/u/src/foo-local"),
                ["/home/u/src/foo-local", "~/src/foo-local"],
            )
            self.assertEqual(
                guard.path_forms("/home/user2/foo-local"), ["/home/user2/foo-local"]
            )
            self.assertEqual(guard.path_forms('/x/a"b'), ['/x/a"b', '/x/a\\"b'])

    def test_path_forms_through_a_symlinked_home(self):
        with tempfile.TemporaryDirectory() as tmp:
            real = os.path.join(os.path.realpath(tmp), "real")
            os.makedirs(real)
            os.symlink(real, os.path.join(tmp, "home"))
            with mock.patch.dict(os.environ, {"HOME": os.path.join(tmp, "home")}):
                self.assertIn(
                    "~/foo-local", guard.path_forms(os.path.join(real, "foo-local"))
                )


class GuardTestCase(RepoTestCase):
    def setUp(self):
        super().setUp()
        self.checkout = self.make_checkout()
        self.store = self.make_sidecar()
        link.run(None, self.store, interactive=False)

    def stage(self, rel, text, repo=None):
        repo = repo or self.checkout
        write(os.path.join(repo, rel), text)
        git(repo, "add", "-f", "--", rel)

    def make_push_destination(self):
        dest = os.path.join(self.work, "dest.git")
        git(self.work, "init", "-q", "--bare", dest)
        return dest

    def pre_commit(self, repo=None):
        return guard.run("pre-commit", [], repo or self.checkout)

    def commit_msg(self, text, repo=None):
        repo = repo or self.checkout
        path = os.path.join(
            git(repo, "rev-parse", "--absolute-git-dir"), "COMMIT_EDITMSG"
        )
        write(path, text)
        return guard.run("commit-msg", [path], repo)


class IndexTest(GuardTestCase):
    def test_a_clean_change_passes(self):
        self.stage("notes.txt", "nothing to see\n")
        self.assertEqual(self.pre_commit(), [])

    def test_the_path_and_the_name_in_added_lines(self):
        self.stage("a.txt", f"see {self.store}/config.md\n")
        self.stage("b.txt", "one\ntwo foo-local\n")
        problems = self.pre_commit()
        self.assertIn(f"a.txt:1: holds the sidecar's path {self.store!r}", problems)
        self.assertIn(
            "b.txt:2: holds the sidecar's directory name 'foo-local'", problems
        )

    def test_paths_of_new_files(self):
        self.stage("docs/foo-local.md", "text\n")
        self.assertEqual(
            self.pre_commit(),
            [
                "docs/foo-local.md (path): holds the sidecar's directory name 'foo-local'"
            ],
        )

    def test_forbidden_words_from_the_manifest(self):
        store = self.make_sidecar(
            "bar-local",
            manifest='version = 1\npublic = "github.com/example/bar"\n[guard]\nforbid = ["handoff/"]\n',
        )
        checkout = self.make_checkout(
            "bar", remote="https://github.com/example/bar.git"
        )
        link.run(None, store, interactive=False)
        self.stage("x.txt", "read handoff/main.md\n", checkout)
        self.assertEqual(
            self.pre_commit(checkout), ["x.txt:1: holds the forbidden word 'handoff/'"]
        )

    def test_a_rename_adds_no_lines(self):
        git(self.checkout, "config", "--local", link.ALLOW_KEY, "unused")
        write(
            os.path.join(self.checkout, "old.txt"),
            "".join(f"line {i}\n" for i in range(20)) + "mentions foo-local\n",
        )
        git(self.checkout, "add", "old.txt")
        git(self.checkout, "commit", "-q", "--no-verify", "-m", "old")
        git(self.checkout, "mv", "old.txt", "new.txt")
        self.assertEqual(self.pre_commit(), [])

    def test_a_copy_of_the_tools_items(self):
        os.symlink(
            os.path.join(self.store, "config.md"),
            os.path.join(self.checkout, "docs-link"),
        )
        git(self.checkout, "add", "docs-link")
        problems = self.pre_commit()
        self.assertIn(
            "docs-link: the same as GEMINI.md, which the tool created in this worktree",
            problems,
        )
        os.makedirs(os.path.join(self.checkout, "conf"))
        shutil.copyfile(
            os.path.join(self.checkout, ".codex", "config.toml"),
            os.path.join(self.checkout, "conf", "c.toml"),
        )
        git(self.checkout, "add", "conf/c.toml")
        self.assertIn(
            "conf/c.toml: the same as .codex/config.toml, which the tool created in this worktree",
            self.pre_commit(),
        )

    def test_the_home_form(self):
        store = self.make_sidecar(
            "baz-local",
            manifest='version = 1\npublic = "github.com/example/baz"\n',
            parent=self.home,
        )
        checkout = self.make_checkout(
            "baz", remote="https://github.com/example/baz.git"
        )
        link.run(checkout, store, interactive=False)
        self.stage("x.txt", "~/baz-local/config.md\n", checkout)
        self.assertEqual(
            self.pre_commit(checkout),
            ["x.txt:1: holds the sidecar's path '~/baz-local'"],
        )

    def test_before_the_first_commit(self):
        checkout = os.path.join(self.work, "fresh")
        os.makedirs(checkout)
        git(checkout, "init", "-q")
        store = self.make_sidecar(
            "fresh-local", manifest='version = 1\npublic = "github.com/example/fresh"\n'
        )
        link.run(checkout, store, interactive=False)
        self.stage("a.txt", "fresh-local\n", checkout)
        self.assertEqual(
            self.pre_commit(checkout),
            ["a.txt:1: holds the sidecar's directory name 'fresh-local'"],
        )

    def test_attributes_do_not_hide_text(self):
        if git_version() < gitlib.ATTR_SOURCE:
            self.skipTest("--attr-source needs Git 2.40")
        write(
            os.path.join(self.checkout, ".gitattributes"),
            "plain.md -diff\nbin.dat -diff\n",
        )
        self.stage("plain.md", "foo-local\n")
        with open(os.path.join(self.checkout, "bin.dat"), "wb") as f:
            f.write(b"foo-local\0binary")
        git(self.checkout, "add", "bin.dat")
        self.assertEqual(
            self.pre_commit(),
            ["plain.md:1: holds the sidecar's directory name 'foo-local'"],
        )

    def test_attributes_git_still_reads_and_big_files(self):
        write(
            os.path.join(self.checkout, ".git", "info", "attributes"), "*.txt -diff\n"
        )
        self.stage("a.txt", f"{self.store}\n")
        with open(os.path.join(self.checkout, "bin.txt"), "wb") as f:
            f.write(b"\0" + self.store.encode())
        git(self.checkout, "add", "bin.txt")
        self.assertEqual(
            self.pre_commit(), [f"a.txt:1: holds the sidecar's path {self.store!r}"]
        )
        os.unlink(os.path.join(self.checkout, ".git", "info", "attributes"))
        git(self.checkout, "config", "--local", "core.bigFileThreshold", "10")
        self.assertEqual(
            self.pre_commit(), [f"a.txt:1: holds the sidecar's path {self.store!r}"]
        )

    def test_a_symlink_under_diff_default_binary(self):
        git(self.checkout, "config", "--local", "diff.default.binary", "true")
        os.symlink(
            os.path.join(self.store, "other.md"),
            os.path.join(self.checkout, "docs-link"),
        )
        git(self.checkout, "add", "docs-link")
        self.assertEqual(
            self.pre_commit(), [f"docs-link:1: holds the sidecar's path {self.store!r}"]
        )

    def test_a_path_with_a_line_break_stops(self):
        checkout = self.make_checkout(
            "my\nfoo", remote="https://github.com/example/bar.git"
        )
        store = self.make_sidecar(
            "bar-local", manifest='version = 1\npublic = "github.com/example/bar"\n'
        )
        link.run(checkout, store, interactive=False)
        self.stage("a.txt", f"{store}\n", checkout)
        with self.assertRaisesRegex(guard.Stop, "line break"):
            self.pre_commit(checkout)

    def test_a_merge_answers_only_for_what_it_adds_to_published_work(self):
        git(self.checkout, "switch", "-q", "-c", "upstream")
        self.stage("up.txt", "foo-local\n")
        git(self.checkout, "commit", "-q", "--no-verify", "-m", "upstream")
        git(self.checkout, "switch", "-q", "main")
        self.stage("mine.txt", "mine\n")
        git(self.checkout, "commit", "-q", "--no-verify", "-m", "mine")
        git(self.checkout, "merge", "-q", "--no-ff", "--no-commit", "upstream")
        # only local
        self.assertEqual(
            self.pre_commit(),
            ["up.txt:1: holds the sidecar's directory name 'foo-local'"],
        )
        git(
            self.checkout,
            "remote",
            "add",
            "private",
            "https://github.com/example/private.git",
        )
        git(self.checkout, "update-ref", "refs/remotes/private/main", "upstream")
        # only on a remote that is not public
        self.assertEqual(len(self.pre_commit()), 1)
        git(self.checkout, "update-ref", "refs/remotes/origin/main", "upstream")
        self.assertEqual(self.pre_commit(), [])
        self.stage("evil.txt", "foo-local\n")  # added by the merge itself
        self.assertEqual(
            self.pre_commit(),
            ["evil.txt:1: holds the sidecar's directory name 'foo-local'"],
        )

    def test_a_merged_annotated_tag_is_checked_for_its_commit(self):
        git(self.checkout, "update-ref", "refs/remotes/origin/main", "HEAD")
        git(self.checkout, "switch", "-q", "-c", "upstream")
        self.stage("up.txt", "foo-local\n")
        git(self.checkout, "commit", "-q", "--no-verify", "-m", "upstream")
        git(self.checkout, "tag", "-a", "-m", "release", "v1")
        git(self.checkout, "switch", "-q", "main")
        self.stage("mine.txt", "mine\n")
        git(self.checkout, "commit", "-q", "--no-verify", "-m", "mine")
        git(self.checkout, "merge", "-q", "--no-ff", "--no-commit", "v1")
        merge_head = os.path.join(gitlib.git_dir(self.checkout), "MERGE_HEAD")
        self.assertEqual(
            read(merge_head).split(), [git(self.checkout, "rev-parse", "v1")]
        )
        self.assertEqual(
            self.pre_commit(),
            ["up.txt:1: holds the sidecar's directory name 'foo-local'"],
        )
        git(self.checkout, "update-ref", "refs/remotes/origin/main", "upstream")
        self.assertEqual(self.pre_commit(), [])

    def test_a_merge_named_only_in_the_environment_exempts_nothing(self):
        git(self.checkout, "switch", "-q", "-c", "upstream")
        self.stage("up.txt", "foo-local\n")
        git(self.checkout, "commit", "-q", "--no-verify", "-m", "upstream")
        git(self.checkout, "update-ref", "refs/remotes/origin/main", "upstream")
        head = git(self.checkout, "rev-parse", "upstream")
        git(self.checkout, "switch", "-q", "main")
        # the same file, but no merge
        git(self.checkout, "checkout", "upstream", "--", "up.txt")
        with mock.patch.dict(
            os.environ,
            {"GIT_REFLOG_ACTION": "merge upstream", f"GITHEAD_{head}": "upstream"},
        ):
            self.assertEqual(len(self.pre_commit()), 1)
            # what Git sets for a real merge
            self.assertEqual(guard.run("pre-merge-commit", [], self.checkout), [])

    def test_a_custom_tracking_destination(self):
        git(
            self.checkout,
            "config",
            "--replace-all",
            "remote.origin.fetch",
            "+refs/heads/*:refs/remotes/upstream-mirror/*",
        )
        git(self.checkout, "switch", "-q", "-c", "upstream")
        self.stage("up.txt", "foo-local\n")
        git(self.checkout, "commit", "-q", "--no-verify", "-m", "upstream")
        git(self.checkout, "update-ref", "refs/mirror/origin/main", "upstream")
        git(self.checkout, "switch", "-q", "main")
        git(self.checkout, "merge", "-q", "--no-ff", "--no-commit", "upstream")
        # outside refs/remotes/, a ref proves nothing
        self.assertEqual(len(self.pre_commit()), 1)
        git(
            self.checkout, "update-ref", "refs/remotes/upstream-mirror/main", "upstream"
        )
        self.assertEqual(self.pre_commit(), [])

    def test_the_binary_re_read_follows_renames(self):
        lines = "".join(f"line {i}\n" for i in range(20))
        self.stage("old.txt", lines)
        git(self.checkout, "commit", "-q", "--no-verify", "-m", "old")
        write(
            os.path.join(self.checkout, ".git", "info", "attributes"), "old.txt -diff\n"
        )
        git(self.checkout, "mv", "old.txt", "new.txt")
        self.stage("new.txt", lines + "foo-local\n")
        self.assertEqual(
            self.pre_commit(),
            ["new.txt:21: holds the sidecar's directory name 'foo-local'"],
        )
        # A move as it is adds no line, also when both names are binary to the diff.
        self.stage("new.txt", lines)
        write(
            os.path.join(self.checkout, ".git", "info", "attributes"), "*.txt -diff\n"
        )
        self.assertEqual(self.pre_commit(), [])

    def test_the_binary_re_read_under_inherited_pathspec_settings(self):
        write(
            os.path.join(self.checkout, ".git", "info", "attributes"), "*.txt -diff\n"
        )
        self.stage("a.txt", "foo-local\n")
        for name in (
            "GIT_LITERAL_PATHSPECS",
            "GIT_GLOB_PATHSPECS",
            "GIT_ICASE_PATHSPECS",
        ):
            with mock.patch.dict(os.environ, {name: "1"}):
                self.assertEqual(
                    self.pre_commit(),
                    ["a.txt:1: holds the sidecar's directory name 'foo-local'"],
                    name,
                )

    def test_a_submodule_path_whatever_the_diff_settings(self):
        git(self.checkout, "config", "--local", "diff.ignoreSubmodules", "all")
        head = git(self.checkout, "rev-parse", "HEAD")
        git(
            self.checkout,
            "update-index",
            "--add",
            "--cacheinfo",
            f"160000,{head},deps/foo-local",
        )
        self.assertEqual(
            self.pre_commit(),
            ["deps/foo-local (path): holds the sidecar's directory name 'foo-local'"],
        )

    def test_a_copy_is_read_as_new_content(self):
        text = "".join(f"line {i}\n" for i in range(20)) + f"{self.store}\n"
        self.stage("src.txt", text)
        git(self.checkout, "commit", "-q", "--no-verify", "-m", "src")
        self.stage("dst.txt", text)
        self.stage("src.txt", text.replace(self.store, "gone"))
        self.assertIn(
            f"dst.txt:21: holds the sidecar's path {self.store!r}", self.pre_commit()
        )

    def test_replace_refs_do_not_move_the_base(self):
        self.stage("private.txt", "foo-local\n")
        tree = git(self.checkout, "write-tree")
        fake = git(self.checkout, "commit-tree", tree, "-p", "HEAD", "-m", "fake")
        git(self.checkout, "replace", "HEAD", fake)
        self.assertEqual(
            self.pre_commit(),
            ["private.txt:1: holds the sidecar's directory name 'foo-local'"],
        )

    def test_a_partial_unlink_keeps_the_guard(self):
        # An unlink cut off after its first step, which removes the link.
        git(self.checkout, "config", "--local", "--unset", link.STORE_KEY)
        self.stage("a.txt", "foo-local\n")
        self.assertEqual(
            self.pre_commit(),
            ["a.txt:1: holds the sidecar's directory name 'foo-local'"],
        )

    def test_a_partial_unlink_reads_no_manifest(self):
        write(
            os.path.join(self.store, ".sidecar", "manifest.toml"),
            MANIFEST + '[guard]\nforbid = ["handoff/", 3]\n',
        )
        git(self.checkout, "config", "--local", "--unset", link.STORE_KEY)
        self.stage("a.txt", "handoff/\n")
        self.assertEqual(self.pre_commit(), [])

    def test_an_unlinked_clone_passes(self):
        checkout = self.make_checkout("plain", remote=None)
        self.stage("a.txt", "foo-local\n", checkout)
        self.assertEqual(self.pre_commit(checkout), [])


class NameExceptionTest(GuardTestCase):
    def test_link_skips_a_name_already_at_head_and_clears_it_later(self):
        write(os.path.join(self.checkout, "CREDITS"), "thanks to foo-local\n")
        git(self.checkout, "add", "CREDITS")
        git(self.checkout, "commit", "-q", "--no-verify", "-m", "credits")
        report = link.run(None, self.store, interactive=False)
        self.assertTrue(
            any(
                m.startswith(f"{link.ALLOW_KEY} = foo-local") and "CREDITS" in m
                for m in found(report, "set")
            ),
            report.lines,
        )
        self.stage("a.txt", f"foo-local again, and {self.store}\n")
        self.assertEqual(
            self.pre_commit(), [f"a.txt:1: holds the sidecar's path {self.store!r}"]
        )

        git(self.checkout, "rm", "-q", "--cached", "a.txt")
        git(self.checkout, "rm", "-q", "CREDITS")
        git(self.checkout, "commit", "-q", "--no-verify", "-m", "drop")
        report = link.run(None, self.store, interactive=False)
        self.assertIn(
            f"{link.ALLOW_KEY}: the guard checks the name foo-local again",
            found(report, "unset"),
        )
        self.assertEqual(
            sh(
                ["git", "config", "--local", "--get", link.ALLOW_KEY],
                self.checkout,
                check=False,
            ).returncode,
            1,
        )

    def test_allow_name_and_a_name_in_a_path(self):
        report = link.run(None, self.store, interactive=False, allow_name=True)
        self.assertTrue(
            any("as --allow-name asked" in m for m in found(report, "set")),
            report.lines,
        )
        self.stage("foo-local.txt", "fine\n")
        self.assertEqual(self.pre_commit(), [])
        self.assertIn(
            "as --allow-name asked",
            "\n".join(
                found(
                    link.run(None, self.store, interactive=False, allow_name=True), "ok"
                )
            ),
        )

    def test_a_name_in_a_symlink_target(self):
        os.symlink("icons/foo-local.svg", os.path.join(self.checkout, "logo"))
        git(self.checkout, "add", "logo")
        # only HEAD counts once it exists
        self.assertIsNone(link.name_at_head(self.checkout, "foo-local"))
        git(self.checkout, "commit", "-q", "--no-verify", "-m", "logo")
        self.assertEqual(link.name_at_head(self.checkout, "foo-local"), "logo")

    def test_a_partial_clone_fetches_nothing_for_the_name(self):
        if git_version() < gitlib.NO_LAZY_FETCH[:2]:
            self.skipTest("GIT_NO_LAZY_FETCH needs Git 2.44.1")
        git(self.checkout, "config", "uploadpack.allowFilter", "true")
        for spec in ("blob:none", "tree:0"):
            clone = os.path.join(self.work, spec.replace(":", "-"))
            sh(
                [
                    "git",
                    "clone",
                    "-q",
                    "--no-checkout",
                    f"--filter={spec}",
                    f"file://{self.checkout}",
                    clone,
                ],
                self.work,
            )
            before = sh(
                ["git", "rev-list", "--objects", "--missing=print", "HEAD"],
                clone,
                env={**os.environ, "GIT_NO_LAZY_FETCH": "1"},
                check=False,
            ).stdout
            with self.assertRaises(gitlib.GitError):
                link.name_at_head(clone, "foo-local")
            after = sh(
                ["git", "rev-list", "--objects", "--missing=print", "HEAD"],
                clone,
                env={**os.environ, "GIT_NO_LAZY_FETCH": "1"},
                check=False,
            ).stdout
            self.assertEqual(before, after, spec)  # nothing was fetched

    def test_a_failed_name_check_leaves_the_record(self):
        git(self.checkout, "config", "--local", link.ALLOW_KEY, "foo-local")
        report = Report()
        with mock.patch.object(
            link, "name_at_head", side_effect=gitlib.GitError("missing")
        ):
            link.run(None, self.store, interactive=False, report=report)
        self.assertIn("left as it is", "\n".join(found(report, "skipped")))
        self.assertEqual(
            git(self.checkout, "config", "--local", "--get", link.ALLOW_KEY),
            "foo-local",
        )

    def test_a_name_in_a_tracked_path(self):
        write(os.path.join(self.checkout, "foo-local", "x"), "x\n")
        git(self.checkout, "add", "foo-local/x")
        git(self.checkout, "commit", "-q", "--no-verify", "-m", "dir")
        self.assertEqual(link.name_at_head(self.checkout, "foo-local"), "foo-local/x")


class MessageTest(GuardTestCase):
    def test_the_message_without_comment_lines(self):
        self.assertEqual(self.commit_msg("fix\n\n# On branch foo-local\n"), [])
        self.assertEqual(
            self.commit_msg(f"fix\n\nsee {self.store}\n"),
            [f"commit message line 3: holds the sidecar's path {self.store!r}"],
        )

    def test_the_comment_string_from_config(self):
        git(self.checkout, "config", "--local", "core.commentChar", ";")
        self.assertEqual(self.commit_msg("fix\n; foo-local\n"), [])
        self.assertEqual(
            self.commit_msg("fix\n# foo-local\n"),
            ["commit message line 2: holds the sidecar's directory name 'foo-local'"],
        )
        git(self.checkout, "config", "--local", "core.commentChar", "AUTO")
        self.assertEqual(len(self.commit_msg("fix\n; foo-local\n")), 1)

    def test_the_last_of_comment_char_and_comment_string_wins(self):
        git(self.checkout, "config", "--global", "core.commentString", "//")
        git(self.checkout, "config", "--local", "core.commentChar", ";")
        self.assertEqual(self.commit_msg("fix\n; foo-local\n"), [])
        self.assertEqual(len(self.commit_msg("fix\n// foo-local\n")), 1)

    def test_the_commit_encoding(self):
        git(self.checkout, "config", "--local", "i18n.commitEncoding", "ISO-8859-1")
        path = os.path.join(self.tmp, "MSG")
        with open(path, "wb") as f:
            f.write("fix\n\nprivé\n".encode("latin-1"))
        problems = guard.check_message(
            self.checkout, path, [guard.Word("the forbidden word", "privé")]
        )
        self.assertEqual(
            problems, ["commit message line 3: holds the forbidden word 'privé'"]
        )

    def test_comment_lines_are_checked_for_the_path(self):
        self.assertEqual(
            self.commit_msg(f"fix\n## see {self.store}\n"),
            [f"commit message line 2: holds the sidecar's path {self.store!r}"],
        )
        self.assertEqual(self.commit_msg("fix\n# On branch foo-local\n"), [])

    def test_comment_string_needs_git_2_45(self):
        git(self.checkout, "config", "--local", "core.commentString", ";")
        with mock.patch.object(guard.git, "version", return_value=(2, 40, 0)):
            # Git keeps the line
            self.assertEqual(len(self.commit_msg("fix\n; foo-local\n")), 1)
            self.assertEqual(self.commit_msg("fix\n# foo-local\n"), [])

    def test_a_utf8_message_under_another_commit_encoding(self):
        word = [guard.Word("the forbidden word", "privé")]
        path = os.path.join(self.tmp, "MSG")
        with open(path, "wb") as f:
            f.write("fix privé\n".encode())
        git(self.checkout, "config", "--local", "i18n.commitEncoding", "ISO-8859-1")
        self.assertEqual(
            guard.check_message(self.checkout, path, word),
            ["commit message line 1: holds the forbidden word 'privé'"],
        )
        # not a text encoding
        git(self.checkout, "config", "--local", "i18n.commitEncoding", "base64")
        self.assertEqual(len(guard.check_message(self.checkout, path, word)), 1)

    def test_commit_msg_checks_the_index_again(self):
        self.stage("late.txt", "foo-local\n")
        self.assertEqual(
            self.commit_msg("fix\n"),
            ["late.txt:1: holds the sidecar's directory name 'foo-local'"],
        )

    def test_the_diff_of_commit_verbose_is_skipped(self):
        text = f"fix\n# ------------------------ >8 ------------------------\n-{self.store}\n"
        self.assertEqual(self.commit_msg(text), [])


class VerifyTest(GuardTestCase):
    def test_an_unverified_link_stops(self):
        other = self.make_sidecar("other-local")
        git(self.checkout, "config", "--local", link.STORE_KEY, other)
        with self.assertRaisesRegex(guard.Stop, "sidecar link verified"):
            self.pre_commit()

    def test_a_link_whose_public_no_longer_matches_stops(self):
        git(
            self.checkout,
            "remote",
            "set-url",
            "origin",
            "https://github.com/example/moved.git",
        )
        with self.assertRaisesRegex(guard.Stop, "does not check out"):
            self.pre_commit()

    def test_an_invalid_guard_table_stops(self):
        write(
            os.path.join(self.store, ".sidecar", "manifest.toml"),
            MANIFEST + '[guard]\nforbid = "x"\n',
        )
        with self.assertRaisesRegex(guard.Stop, r"\[guard\] forbid"):
            self.pre_commit()

    def test_a_readable_manifest_with_an_invalid_public_stops(self):
        write(
            os.path.join(self.store, ".sidecar", "manifest.toml"),
            'version = 1\npublic = "broken"\n',
        )
        with self.assertRaisesRegex(guard.Stop, "does not check out"):
            self.pre_commit()

    def test_a_worktree_inside_the_sidecar_stops(self):
        git(
            self.checkout,
            "worktree",
            "add",
            "-q",
            "-b",
            "inside",
            os.path.join(self.store, "wt"),
        )
        with self.assertRaisesRegex(guard.Stop, "contain one another"):
            self.pre_commit()

    def test_an_unreadable_manifest_still_checks_the_path(self):
        os.unlink(os.path.join(self.store, ".sidecar", "manifest.toml"))
        self.stage("a.txt", f"{self.store}\n")
        self.assertEqual(len(self.pre_commit()), 1)

    def test_an_unknown_hook_stops(self):
        with self.assertRaisesRegex(guard.Stop, "not a hook the guard handles"):
            guard.run("post-commit", [], self.checkout)

    def test_guard_restores_the_git_environment_when_it_stops(self):
        git(self.checkout, "config", "--local", link.STORE_KEY, "relative/path")
        with mock.patch.dict(os.environ, {"GIT_NO_REPLACE_OBJECTS": "0"}):
            os.environ.pop("GIT_GRAFT_FILE", None)
            with self.assertRaises(guard.Stop):
                self.pre_commit()
            self.assertEqual(os.environ["GIT_NO_REPLACE_OBJECTS"], "0")
            self.assertNotIn("GIT_GRAFT_FILE", os.environ)


FORK = {"remote": "fork", "url": "https://github.com/me/foo.git"}
ZERO = "0" * 40


def push_line(repo, local="HEAD", remote_ref="refs/heads/main", remote_oid=None):
    oid = git(repo, "rev-parse", local) if local else ZERO
    return f"{local or '(delete)'} {oid} {remote_ref} {remote_oid or ZERO}\n".encode()


class PushTest(GuardTestCase):
    def commit(self, rel, text, repo=None):
        repo = repo or self.checkout
        self.stage(rel, text, repo)
        git(repo, "commit", "-q", "--no-verify", "-m", "change")

    def pre_push(
        self,
        local="HEAD",
        remote_ref="refs/heads/main",
        remote_oid=None,
        *,
        remote="origin",
        url=ORIGIN,
        repo=None,
    ):
        """Check a single update, with a None local rev for a deletion."""
        repo = repo or self.checkout
        return guard.run(
            "pre-push",
            [remote, url],
            repo,
            push_line(repo, local, remote_ref, remote_oid),
        )

    def test_every_commit_to_be_pushed(self):
        self.assertEqual(self.pre_push(), [])
        self.commit("a.txt", "foo-local\n")
        bad = git(self.checkout, "rev-parse", "HEAD")
        self.commit("b.txt", "fine\n")
        self.assertEqual(
            self.pre_push(),
            [f"{bad[:12]} a.txt:1: holds the sidecar's directory name 'foo-local'"],
        )

    def test_the_full_message(self):
        self.stage("a.txt", "fine\n")
        git(
            self.checkout,
            "commit",
            "-q",
            "--no-verify",
            "--cleanup=verbatim",
            "-m",
            "subject\n\n# foo-local\n# ------------------------ >8 ------------------------\nhandoff/",
        )
        write(
            os.path.join(self.store, ".sidecar", "manifest.toml"),
            MANIFEST + '[guard]\nforbid = ["handoff/"]\n',
        )
        short = git(self.checkout, "rev-parse", "--short=12", "HEAD")
        self.assertEqual(
            self.pre_push(),
            [
                f"{short} commit message line 3: holds the sidecar's directory name 'foo-local'",
                f"{short} commit message line 5: holds the forbidden word 'handoff/'",
            ],
        )

    def test_the_commit_encoding(self):
        self.stage("a.txt", "fine\n")
        git(
            self.checkout,
            "-c",
            "i18n.commitEncoding=ISO-8859-1",
            "commit",
            "-q",
            "--no-verify",
            "-m",
            "x",
        )
        git(self.checkout, "update-ref", "refs/remotes/origin/main", "HEAD")
        data = sh(["git", "cat-file", "commit", "HEAD"], self.checkout).stdout
        self.assertIn(b"\nencoding ISO-8859-1\n", data)
        store = os.path.join(self.work, "f\u00f6o-local")
        os.rename(self.store, store)
        link.run(None, store, interactive=False)
        message = f"see {os.path.basename(store)}\n".encode("latin-1")
        oid = (
            sh(
                ["git", "hash-object", "-t", "commit", "-w", "--stdin"],
                self.checkout,
                input=data.split(b"\n\n", 1)[0] + b"\n\n" + message,
            )
            .stdout.decode()
            .strip()
        )
        git(self.checkout, "update-ref", "refs/heads/latin", oid)
        self.assertEqual(
            self.pre_push("latin", "refs/heads/latin"),
            [
                f"{oid[:12]} commit message line 1: holds the sidecar's directory name 'f\u00f6o-local'"
            ],
        )

    def test_what_the_destination_has_is_skipped(self):
        self.commit("a.txt", "foo-local\n")
        bad = git(self.checkout, "rev-parse", "HEAD")
        self.commit("b.txt", "fine\n")
        # The destination's current tip, when it is here.
        self.assertEqual(self.pre_push(remote_oid=bad), [])
        self.assertEqual(len(self.pre_push(remote_oid="1" * 40)), 1)
        # The destination remote's remote-tracking refs, when Git pushes to its fetch URL.
        git(self.checkout, "remote", "add", FORK["remote"], FORK["url"])
        git(self.checkout, "update-ref", "refs/remotes/fork/main", bad)
        self.assertEqual(self.pre_push(**FORK), [])
        self.assertEqual(
            len(
                self.pre_push(remote="fork", url="https://github.com/me/elsewhere.git")
            ),
            1,
        )
        self.assertEqual(len(self.pre_push(remote=FORK["url"], url=FORK["url"])), 1)

    def test_a_private_remote_does_not_count_but_a_public_one_does(self):
        self.commit("a.txt", "foo-local\n")
        bad = git(self.checkout, "rev-parse", "HEAD")
        git(
            self.checkout,
            "remote",
            "add",
            "private",
            "https://github.com/me/private.git",
        )
        git(self.checkout, "update-ref", "refs/remotes/private/main", bad)
        self.assertEqual(len(self.pre_push(**FORK)), 1)
        git(self.checkout, "update-ref", "refs/remotes/origin/main", bad)  # out already
        self.assertEqual(self.pre_push(**FORK), [])
        # Unless the manifest cannot be read, which leaves no remote public.
        os.unlink(os.path.join(self.store, ".sidecar", "manifest.toml"))
        self.assertEqual(len(self.pre_push(**FORK)), 1)

    def merge_upstream(self):
        """A branch with a forbidden word, merged into main above a commit of
        its own: the base, the branch's tip and the merge."""
        base = git(self.checkout, "rev-parse", "HEAD")
        git(self.checkout, "switch", "-q", "-c", "upstream")
        self.commit("up.txt", "foo-local\n")
        up = git(self.checkout, "rev-parse", "HEAD")
        git(self.checkout, "switch", "-q", "main")
        self.commit("mine.txt", "mine\n")
        git(
            self.checkout,
            "merge",
            "-q",
            "--no-ff",
            "--no-verify",
            "--no-edit",
            "upstream",
        )
        return base, up, git(self.checkout, "rev-parse", "HEAD")

    def test_a_merge_answers_only_for_what_it_adds_to_published_work(self):
        base, up, merge = self.merge_upstream()
        git(self.checkout, "update-ref", "refs/remotes/origin/main", up)
        self.assertEqual(self.pre_push(remote_oid=base), [])
        # When the one walk fails, each parent is checked on its own.
        evidence = guard.evidence

        def no_proof(top, patterns, *, contains=None):
            if contains:
                raise gitlib.GitError("failed")
            return evidence(top, patterns)

        with mock.patch.object(
            gitlib, "reached", side_effect=gitlib.GitError("failed")
        ):
            self.assertEqual(self.pre_push(remote_oid=base), [])
            # Without proof it is published, what the merge took in counts.
            with mock.patch.object(guard, "evidence", side_effect=no_proof):
                self.assertEqual(
                    self.pre_push(remote_oid=base),
                    [
                        f"{merge[:12]} up.txt:1: holds the sidecar's directory name 'foo-local'"
                    ],
                )
        git(self.checkout, "update-ref", "-d", "refs/remotes/origin/main")
        problems = self.pre_push(remote_oid=base)
        self.assertEqual(
            sorted(problems),
            sorted(
                [
                    f"{up[:12]} up.txt:1: holds the sidecar's directory name 'foo-local'",
                    f"{merge[:12]} up.txt:1: holds the sidecar's directory name 'foo-local'",
                ]
            ),
        )

    def test_a_parent_only_the_destination_holds_is_not_published(self):
        # The walk stops at the destination's tip too, so a parent it does
        # not reach may still be one no public remote holds.
        base, up, merge = self.merge_upstream()
        git(self.checkout, "update-ref", "refs/remotes/origin/main", base)
        self.assertEqual(
            self.pre_push(remote_oid=up),
            [f"{merge[:12]} up.txt:1: holds the sidecar's directory name 'foo-local'"],
        )
        git(self.checkout, "update-ref", "refs/remotes/origin/main", up)
        self.assertEqual(self.pre_push(remote_oid=up), [])

    def test_one_walk_answers_for_the_parents_the_push_walk_did_not_reach(self):
        base = git(self.checkout, "rev-parse", "HEAD")
        tips = {}
        for name in ("pub", "dest", "new"):
            git(self.checkout, "switch", "-q", "-c", name, base)
            self.commit(f"{name}.txt", "foo-local\n")
            tips[name] = git(self.checkout, "rev-parse", "HEAD")
        git(self.checkout, "update-ref", "refs/remotes/origin/main", tips["pub"])
        git(self.checkout, "switch", "-q", "main")
        self.commit("mine.txt", "mine\n")
        git(
            self.checkout,
            "merge",
            "-q",
            "--no-verify",
            "--no-edit",
            "pub",
            "dest",
            "new",
        )
        merge = git(self.checkout, "rev-parse", "HEAD")
        # Another branch in the same push merges pub as well.
        git(self.checkout, "switch", "-q", "-c", "side", base)
        self.commit("side.txt", "foo-local\n")
        side = git(self.checkout, "rev-parse", "HEAD")
        git(self.checkout, "merge", "-q", "--no-verify", "--no-edit", "pub")
        side_merge = git(self.checkout, "rev-parse", "HEAD")
        lines = push_line(self.checkout, "main", remote_oid=tips["dest"]) + push_line(
            self.checkout, "side", "refs/heads/side"
        )

        def pre_push():
            return guard.run("pre-push", ["origin", ORIGIN], self.checkout, lines)

        with mock.patch.object(gitlib, "reached", wraps=gitlib.reached) as reached:
            problems = pre_push()
        # pub is published; dest only the destination holds; new is pushed.
        self.assertEqual(reached.call_count, 1)
        self.assertCountEqual(reached.call_args.args[1], [tips["pub"], tips["dest"]])
        word = "holds the sidecar's directory name 'foo-local'"
        self.assertCountEqual(
            problems,
            [
                f"{tips['new'][:12]} new.txt:1: {word}",
                f"{side[:12]} side.txt:1: {word}",
                f"{merge[:12]} dest.txt:1: {word}",
                f"{merge[:12]} new.txt:1: {word}",
            ],
        )
        # When the walk fails, each parent is checked on its own, and one
        # check that fails does not take the others with it.
        git(self.checkout, "update-ref", "refs/remotes/origin/dest", tips["dest"])
        evidence = guard.evidence

        def no_proof_for_pub(top, patterns, *, contains=None):
            if contains == tips["pub"]:
                raise gitlib.GitError("failed")
            return evidence(top, patterns, contains=contains)

        with (
            mock.patch.object(gitlib, "reached", side_effect=gitlib.GitError("x")),
            mock.patch.object(guard, "evidence", side_effect=no_proof_for_pub),
        ):
            problems = pre_push()
        self.assertCountEqual(
            problems,
            [
                f"{tips['new'][:12]} new.txt:1: {word}",
                f"{side[:12]} side.txt:1: {word}",
                f"{merge[:12]} pub.txt:1: {word}",
                f"{merge[:12]} new.txt:1: {word}",
                f"{side_merge[:12]} pub.txt:1: {word}",
            ],
        )

    def test_ref_names_and_tag_messages(self):
        self.assertEqual(
            self.pre_push("HEAD", "refs/heads/foo-local-notes"),
            [
                "refs/heads/foo-local-notes (destination ref): holds the sidecar's directory name 'foo-local'"
            ],
        )
        git(self.checkout, "tag", "-a", "-m", "release\n\nfrom foo-local", "v1")
        git(self.checkout, "tag", "-a", "-m", "points at v1", "v1-again", "v1")
        git(self.checkout, "update-ref", "refs/remotes/origin/main", "HEAD")
        self.assertEqual(
            self.pre_push("v1-again", "refs/tags/v1-again"),
            [
                "refs/tags/v1-again tag message line 3: holds the sidecar's directory name 'foo-local'"
            ],
        )

    def test_deletions_pass_and_what_is_no_commit_stops(self):
        self.assertEqual(self.pre_push(None, "refs/heads/foo-local", "1" * 40), [])
        git(self.checkout, "tag", "-a", "-m", "a tree", "t", "HEAD^{tree}")
        with self.assertRaisesRegex(guard.Stop, "refs/tags/t: .* is not a commit"):
            self.pre_push("t", "refs/tags/t")
        with self.assertRaisesRegex(guard.Stop, "cannot read the pre-push line"):
            guard.run("pre-push", ["origin", ORIGIN], self.checkout, b"garbage\n")
        with self.assertRaisesRegex(guard.Stop, "no remote and URL"):
            guard.run("pre-push", [], self.checkout, b"")

    def test_a_root_commit_and_the_tools_items(self):
        git(self.checkout, "switch", "-q", "--orphan", "fresh")
        self.commit("a.txt", "foo-local\n")
        root = git(self.checkout, "rev-parse", "HEAD")
        self.assertEqual(
            self.pre_push("HEAD", "refs/heads/fresh"),
            [f"{root[:12]} a.txt:1: holds the sidecar's directory name 'foo-local'"],
        )
        os.symlink(
            os.path.join(self.store, "config.md"),
            os.path.join(self.checkout, "copy.md"),
        )
        git(self.checkout, "add", "copy.md")
        git(self.checkout, "commit", "-q", "--no-verify", "-m", "link")
        short = git(self.checkout, "rev-parse", "--short=12", "HEAD")
        problems = self.pre_push("HEAD", "refs/heads/fresh")
        self.assertIn(
            f"{short} copy.md: the same as GEMINI.md, which the tool created in this worktree",
            problems,
        )
        self.assertIn(
            f"{root[:12]} a.txt:1: holds the sidecar's directory name 'foo-local'",
            problems,
        )

    def test_copies_of_the_tools_items_are_read_once_a_batch(self):
        git(self.checkout, "switch", "-q", "--orphan", "fresh")
        link_target = os.path.join(self.store, "config.md")
        codex_config = os.path.join(self.checkout, ".codex", "config.toml")
        shorts = []

        def commit(n, copy):
            if copy == "link":
                os.symlink(link_target, os.path.join(self.checkout, f"copy{n}"))
            if n == 3:
                # The same blob as the symlink above, as a file: read once,
                # and no copy of an item as a file.
                self.stage("same3.txt", link_target)
            elif copy == "file":
                shutil.copyfile(codex_config, os.path.join(self.checkout, f"copy{n}"))
            if copy is None:
                git(self.checkout, "rm", "-q", "word0.txt")
            else:
                git(self.checkout, "add", f"copy{n}")
                self.stage(f"word{n}.txt", f"foo-local {n}\n")
            git(self.checkout, "commit", "-q", "--no-verify", "-m", "copy")
            shorts.append(git(self.checkout, "rev-parse", "--short=12", "HEAD"))

        # The second commit adds nothing, so its batch holds an empty group.
        for n, copy in enumerate(["link", None, "file", "link"]):
            commit(n, copy)
        word = "holds the sidecar's directory name 'foo-local'"
        path = f"holds the sidecar's path '{self.store}'"
        expected = []
        for n, short in reversed(list(enumerate(shorts))):
            if n == 1:
                continue
            item = ".codex/config.toml" if n == 2 else "GEMINI.md"
            # config.toml names the sidecar on its second line.
            expected.append(f"{short} copy{n}:{2 if n == 2 else 1}: {path}")
            if n == 3:
                expected.append(f"{short} same3.txt:1: {path}")
            expected += [
                f"{short} word{n}.txt:1: {word}",
                f"{short} copy{n}: the same as {item}, which the tool created in this worktree",
            ]
        # With room for every blob, one read for the two newest commits' four
        # distinct blobs and one for the oldest's two; with room for three,
        # the newest commits' blobs take two reads.
        for blob_batch, sizes in ((1024, [4, 2]), (3, [3, 1, 2])):
            with (
                mock.patch.object(guard, "_COMMIT_BATCH", 2),
                mock.patch.object(guard, "_BLOB_BATCH", blob_batch),
                mock.patch.object(gitlib, "blobs", wraps=gitlib.blobs) as blobs,
            ):
                problems = self.pre_push("HEAD", "refs/heads/fresh")
            self.assertEqual(problems, expected)
            self.assertEqual([len(c.args[1]) for c in blobs.call_args_list], sizes)
            for call in blobs.call_args_list:
                self.assertEqual(call.kwargs, {"max_size": guard.ITEM_MAX})

    def test_a_shallow_boundary_stops(self):
        self.commit("a.txt", "one\n")
        self.commit("b.txt", "two\n")
        clone = os.path.join(self.work, "shallow")
        git(self.work, "clone", "-q", "--depth=1", f"file://{self.checkout}", clone)
        git(clone, "remote", "set-url", "origin", ORIGIN)
        git(clone, "update-ref", "-d", "refs/remotes/origin/main")  # nothing published
        link.run(clone, self.store, interactive=False)
        with self.assertRaisesRegex(guard.Stop, "shallow clone's boundary"):
            self.pre_push(remote="elsewhere", url=FORK["url"], repo=clone)
        # A commit on top of what the destination has stops short of the boundary.
        old = git(clone, "rev-parse", "HEAD")
        self.commit("c.txt", "three\n", repo=clone)
        self.assertEqual(
            self.pre_push(
                remote_oid=old, remote="elsewhere", url=FORK["url"], repo=clone
            ),
            [],
        )

    def test_a_shallow_boundary_from_the_environment(self):
        self.commit("a.txt", "one\n")
        shallow = os.path.join(self.tmp, "shallow")
        write(shallow, git(self.checkout, "rev-parse", "HEAD") + "\n")
        with (
            mock.patch.dict(os.environ, {"GIT_SHALLOW_FILE": shallow}),
            self.assertRaisesRegex(guard.Stop, "shallow clone's boundary"),
        ):
            self.pre_push(**FORK)

    def test_a_remote_that_fetches_from_public_and_pushes_to_a_fork(self):
        git(
            self.checkout,
            "config",
            "--local",
            "remote.origin.pushurl",
            "git@github.com:me/foo.git",
        )
        self.commit("a.txt", "foo-local\n")
        git(self.checkout, "update-ref", "refs/remotes/origin/main", "HEAD")
        self.assertEqual(self.pre_push(**FORK), [])
        # A merge of what it holds answers only for what the merge adds.
        git(self.checkout, "switch", "-q", "-c", "upstream")
        self.commit("up.txt", "foo-local\n")
        git(self.checkout, "update-ref", "refs/remotes/origin/main", "upstream")
        git(self.checkout, "switch", "-q", "main")
        self.commit("mine.txt", "mine\n")
        git(self.checkout, "merge", "-q", "--no-ff", "--no-commit", "upstream")
        self.assertEqual(guard.run("pre-commit", [], self.checkout), [])

    def test_refs_people_make_prove_nothing(self):
        self.commit("a.txt", "foo-local\n")
        git(
            self.checkout,
            "config",
            "--local",
            "--add",
            "remote.origin.fetch",
            "+refs/tags/*:refs/tags/*",
        )
        git(self.checkout, "tag", "wip")
        self.assertEqual(len(self.pre_push(**FORK)), 1)
        # a mirror
        git(
            self.checkout,
            "config",
            "--local",
            "--replace-all",
            "remote.origin.fetch",
            "+refs/*:refs/*",
        )
        self.assertEqual(len(self.pre_push(**FORK)), 1)
        git(self.checkout, "remote", "add", "fork", FORK["url"])
        git(
            self.checkout,
            "config",
            "--local",
            "--replace-all",
            "remote.fork.fetch",
            "+refs/heads/*:refs/heads/*",
        )
        # nor what the destination seems to have
        self.assertEqual(len(self.pre_push(**FORK)), 1)
        git(
            self.checkout,
            "config",
            "--local",
            "--replace-all",
            "remote.origin.fetch",
            "+refs/notes/*:refs/notes/*",
        )
        git(self.checkout, "notes", "add", "-m", "about foo-local", "HEAD~1")
        problems = self.pre_push("refs/notes/commits", "refs/notes/commits", **FORK)
        self.assertEqual(len(problems), 1)
        # the note itself
        self.assertIn(":1: holds the sidecar's directory name 'foo-local'", problems[0])

    def test_the_tips_of_refs_the_push_deletes(self):
        self.commit("a.txt", "foo-local\n")
        bad = git(self.checkout, "rev-parse", "HEAD")
        lines = push_line(self.checkout, "HEAD", "refs/heads/new") + push_line(
            self.checkout, None, "refs/heads/old", bad
        )
        self.assertEqual(
            guard.run("pre-push", ["origin", ORIGIN], self.checkout, lines), []
        )

    def test_the_tips_of_the_other_refs_the_push_updates(self):
        self.commit("a.txt", "foo-local\n")
        bad = git(self.checkout, "rev-parse", "HEAD")
        self.commit("b.txt", "fine\n")
        lines = push_line(self.checkout, "HEAD", "refs/heads/main", bad) + push_line(
            self.checkout, "HEAD", "refs/heads/new"
        )
        self.assertEqual(
            guard.run("pre-push", ["origin", ORIGIN], self.checkout, lines), []
        )

    def test_a_tag_name_in_the_commit_encoding(self):
        git(self.checkout, "update-ref", "refs/remotes/origin/main", "HEAD")
        store = os.path.join(self.work, "f\u00f6o-local")
        os.rename(self.store, store)
        link.run(None, store, interactive=False)
        git(self.checkout, "config", "--local", "i18n.commitEncoding", "ISO-8859-1")
        tag = f"object {git(self.checkout, 'rev-parse', 'HEAD')}\ntype commit\ntag \u00e0-f\u00f6o-local\ntagger T <t@example.invalid> 0 +0000\n\nrelease\n"
        oid = (
            sh(
                ["git", "hash-object", "-t", "tag", "-w", "--stdin"],
                self.checkout,
                input=tag.encode("latin-1"),
            )
            .stdout.decode()
            .strip()
        )
        git(self.checkout, "update-ref", "refs/tags/v1", oid)
        self.assertEqual(
            self.pre_push("v1", "refs/tags/v1"),
            [
                "refs/tags/v1 tag name: holds the sidecar's directory name 'f\u00f6o-local'"
            ],
        )

    def test_tag_names_and_merged_tags(self):
        git(self.checkout, "update-ref", "refs/remotes/origin/main", "HEAD")
        git(self.checkout, "tag", "-a", "-m", "release", "foo-local-v1")
        self.assertEqual(
            self.pre_push("foo-local-v1", "refs/tags/v1"),
            ["refs/tags/v1 tag name: holds the sidecar's directory name 'foo-local'"],
        )
        head = git(self.checkout, "rev-parse", "HEAD")
        tag = f"object {head}\ntype commit\ntag v2\ntagger T <t@example.invalid> 0 +0000\n\nsigned, from foo-local\n"
        headers = (
            sh(["git", "cat-file", "commit", "HEAD"], self.checkout)
            .stdout.decode()
            .partition("\n\n")[0]
        )
        # continuation lines start with a space
        mergetag = "mergetag " + tag.rstrip("\n").replace("\n", "\n ")
        body = f"{headers}\n{mergetag}\n\nmerge\n"
        oid = (
            sh(
                ["git", "hash-object", "-t", "commit", "-w", "--stdin"],
                self.checkout,
                input=body.encode(),
            )
            .stdout.decode()
            .strip()
        )
        git(self.checkout, "update-ref", "refs/heads/merged", oid)
        self.assertEqual(
            self.pre_push("merged", "refs/heads/merged"),
            [
                f"{oid[:12]} merged tag message line 1: holds the sidecar's directory name 'foo-local'"
            ],
        )

    def test_tracking_refs_are_read_as_refspecs(self):
        self.commit("a.txt", "foo-local\n")
        bad = git(self.checkout, "rev-parse", "HEAD")
        # `*` matches a `/`
        git(self.checkout, "update-ref", "refs/remotes/origin/feature/x", bad)
        self.assertEqual(self.pre_push(**FORK), [])
        git(
            self.checkout,
            "config",
            "--local",
            "--replace-all",
            "remote.origin.fetch",
            "+refs/heads/stable:refs/remotes/origin/stable",
        )
        git(self.checkout, "update-ref", "-d", "refs/remotes/origin/feature/x")
        # outside the exact name
        git(self.checkout, "update-ref", "refs/remotes/origin/stable/wip", bad)
        self.assertEqual(len(self.pre_push(**FORK)), 1)

    def test_grafts_do_not_hide_commits(self):
        self.commit("a.txt", "foo-local\n")
        bad = git(self.checkout, "rev-parse", "HEAD")
        git(self.checkout, "switch", "-q", "--orphan", "public")
        self.commit("p.txt", "public\n")
        published = git(self.checkout, "rev-parse", "HEAD")
        git(self.checkout, "update-ref", "refs/remotes/origin/main", published)
        write(
            os.path.join(self.checkout, ".git", "info", "grafts"),
            f"{published} {bad}\n",
        )
        git(self.checkout, "switch", "-q", "main")
        self.assertEqual(
            self.pre_push("main", **FORK),
            [f"{bad[:12]} a.txt:1: holds the sidecar's directory name 'foo-local'"],
        )

    def test_a_push_that_only_deletes_passes_whatever_the_link(self):
        git(self.checkout, "config", "--local", link.STORE_KEY, "relative/path")
        self.assertEqual(self.pre_push(None, "refs/heads/x", "1" * 40), [])
        with self.assertRaises(guard.Stop):
            self.pre_push("HEAD", "refs/heads/x")


class GitHelpersTest(RepoTestCase):
    def test_an_argument_list_too_long_is_a_git_error(self):
        with mock.patch.object(
            gitlib.deadline,
            "run",
            side_effect=OSError(errno.E2BIG, "Argument list too long"),
        ):
            with self.assertRaisesRegex(gitlib.GitError, "Argument list too long"):
                gitlib.run(["status"], self.tmp)
            self.assertEqual(
                gitlib.run(["status"], self.tmp, check=False).returncode, 128
            )

    def test_objects_skip_names_git_cannot_find(self):
        repo = os.path.join(self.tmp, "r")
        git(self.tmp, "init", "-q", repo)
        self.assertEqual(gitlib.objects(repo, ["not an-oid", "0" * 40]), {})

    def test_present_objects_in_an_older_partial_clone(self):
        repo = self.make_checkout()
        git(repo, "config", "--local", "extensions.partialClone", "origin")
        # Git may try to fetch; let it fail here
        git(repo, "remote", "set-url", "origin", os.path.join(self.tmp, "gone"))
        present = git(repo, "rev-parse", "HEAD")
        with mock.patch.object(gitlib, "version", return_value=(2, 43, 0)):
            self.assertEqual(
                gitlib.present_objects(repo, [present, "1" * 40, present]), {present}
            )


class CliTest(GuardTestCase):
    def main(self, *argv):
        return run_cli(self.checkout, *argv)

    def test_exit_codes_and_messages(self):
        self.assertEqual(self.main("guard", "pre-commit")[0], 0)
        self.stage("a.txt", "foo-local\n")
        code, out, err = self.main("guard", "pre-commit")
        self.assertEqual((code, out), (1, ""))
        self.assertIn(
            "sidecar guard: a.txt:1: holds the sidecar's directory name 'foo-local'",
            err,
        )
        self.assertIn("pre-commit stopped", err)
        git(self.checkout, "config", "--local", link.STORE_KEY, "relative/path")
        code, _, err = self.main("guard", "pre-commit")
        self.assertEqual(code, 1)
        self.assertIn("cannot check it", err)

    def test_pre_push_reads_standard_input(self):
        git(
            self.checkout,
            "commit",
            "-q",
            "--no-verify",
            "--allow-empty",
            "-m",
            "about foo-local",
        )
        with mock.patch(
            "sys.stdin", io.TextIOWrapper(io.BytesIO(push_line(self.checkout)))
        ):
            code, _, err = self.main("guard", "pre-push", "origin", ORIGIN)
        self.assertEqual(code, 1)
        self.assertIn(
            "commit message line 1: holds the sidecar's directory name 'foo-local'", err
        )
        self.assertIn("pre-push stopped; the push would carry", err)


class SetupGitTest(RepoTestCase):
    def setUp(self):
        super().setUp()
        self.exe = os.path.join(self.tmp, "bin", "side\ncar")
        write_executable(self.exe, "#!/bin/sh\n")

    def test_config_that_git_reads_back(self):
        snippet = os.path.join(self.tmp, "snippet")
        write(snippet, cli.setup_git(self.exe) + "\n")
        for event in guard.EVENTS:
            name = f"hook.{guard.HOOK_PREFIX}{event}"
            self.assertEqual(
                git(self.tmp, "config", "--file", snippet, "--get", f"{name}.event"),
                event,
            )
            self.assertEqual(
                git(self.tmp, "config", "--file", snippet, "--get", f"{name}.command"),
                prelude.git_guard(event, self.exe),
            )

    def test_the_form_follows_the_git_version(self):
        for version, scripts in (((2, 54, 0), False), ((2, 50, 1), True)):
            out, err = io.StringIO(), io.StringIO()
            with (
                mock.patch.object(cli.git, "version", return_value=version),
                contextlib.redirect_stdout(out),
                contextlib.redirect_stderr(err),
            ):
                self.assertEqual(cli.main(["setup", "git", "--exe", self.exe]), 0)
            self.assertEqual(
                out.getvalue(), cli.setup_git(self.exe, scripts=scripts) + "\n"
            )
            self.assertEqual("older than 2.54" in err.getvalue(), scripts)
            self.assertEqual(
                prelude.chained_pre_push(self.exe) in err.getvalue(), scripts
            )


class EndToEndTest(GuardTestCase):
    """Real Git commands with the hooks `sidecar setup git` prints."""

    def setUp(self):
        super().setUp()
        self.exe = self.register_config_guard()

    def git(self, *args, repo=None) -> subprocess.CompletedProcess:
        return sh(["git", *args], repo or self.checkout, check=False)

    def test_commit_all_reads_the_temporary_index(self):
        with open(os.path.join(self.checkout, "README.md"), "a", encoding="utf-8") as f:
            f.write("foo-local\n")
        proc = self.git("commit", "-q", "-a", "-m", "change")
        self.assertEqual(proc.returncode, 1, proc.stderr)
        self.assertIn(b"README.md:2: holds the sidecar's directory name", proc.stderr)

    def test_commit_message(self):
        write(os.path.join(self.checkout, "ok.txt"), "fine\n")
        self.git("add", "ok.txt")
        proc = self.git("commit", "-q", "-m", f"see {self.store}")
        self.assertEqual(proc.returncode, 1)
        self.assertIn(b"commit message line 1", proc.stderr)
        proc = self.git("commit", "-q", "-m", "fine")
        self.assertEqual(proc.returncode, 0, proc.stderr)

    def test_merge_commit(self):
        git(self.checkout, "switch", "-q", "-c", "topic")
        write(os.path.join(self.checkout, "t.txt"), "foo-local\n")
        git(self.checkout, "add", "t.txt")
        git(self.checkout, "commit", "-q", "--no-verify", "-m", "topic")
        git(self.checkout, "switch", "-q", "main")
        write(os.path.join(self.checkout, "m.txt"), "main\n")
        git(self.checkout, "add", "m.txt")
        git(self.checkout, "commit", "-q", "-m", "main")
        proc = self.git("merge", "--no-ff", "--no-edit", "topic")
        self.assertNotEqual(proc.returncode, 0)
        self.assertIn(b"t.txt:1: holds the sidecar's directory name", proc.stderr)
        # Once a remote-tracking ref holds the branch, its lines are out already.
        git(self.checkout, "merge", "--abort")
        git(self.checkout, "update-ref", "refs/remotes/origin/topic", "topic")
        proc = self.git("merge", "--no-ff", "--no-edit", "topic")
        self.assertEqual(proc.returncode, 0, proc.stderr)

    def test_pulling_published_work(self):
        upstream = os.path.join(self.work, "upstream")
        git(self.work, "clone", "-q", self.checkout, upstream)
        write(os.path.join(upstream, "up.txt"), "foo-local\n")
        git(upstream, "add", "up.txt")
        # not linked: the guard lets it pass
        git(upstream, "commit", "-q", "-m", "upstream")
        write(os.path.join(self.checkout, "mine.txt"), "mine\n")
        self.git("add", "mine.txt")
        self.assertEqual(self.git("commit", "-q", "-m", "mine").returncode, 0)
        proc = self.git("pull", "-q", "--no-rebase", "--no-edit", upstream, "main")
        self.assertEqual(proc.returncode, 1)  # a path is no public remote
        git(self.checkout, "merge", "--abort")
        # as if origin had it
        git(self.checkout, "fetch", "-q", upstream, "main:refs/remotes/origin/main")
        proc = self.git("pull", "-q", "--no-rebase", "--no-edit", upstream, "main")
        self.assertEqual(proc.returncode, 0, proc.stderr)

    def test_a_later_pre_commit_hook_that_stages_more(self):
        write_executable(
            os.path.join(self.checkout, ".git", "hooks", "pre-commit"),
            "#!/bin/sh\necho foo-local > late.txt\ngit add late.txt\n",
        )
        write(os.path.join(self.checkout, "ok.txt"), "fine\n")
        self.git("add", "ok.txt")
        proc = self.git("commit", "-q", "-m", "fine")
        self.assertEqual(proc.returncode, 1, proc.stderr)
        self.assertIn(b"late.txt:1: holds the sidecar's directory name", proc.stderr)
        self.assertIn(b"commit-msg stopped", proc.stderr)

    def test_push(self):
        dest = self.make_push_destination()
        git(self.checkout, "remote", "add", "dest", dest)
        self.assertEqual(
            self.git("commit", "-q", "--allow-empty", "-m", "fine").returncode, 0
        )
        git(
            self.checkout,
            "commit",
            "-q",
            "--no-verify",
            "--allow-empty",
            "-m",
            "about foo-local",
        )
        proc = self.git("push", "-q", "dest", "HEAD:refs/heads/main")
        self.assertEqual(proc.returncode, 1, proc.stderr)
        self.assertIn(
            b"commit message line 1: holds the sidecar's directory name 'foo-local'",
            proc.stderr,
        )
        self.assertEqual(git(self.checkout, "ls-remote", dest), "")
        proc = self.git(
            "push", "-q", "dest", "HEAD~1:refs/heads/main", "HEAD~1:refs/tags/v1"
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        proc = self.git("push", "-q", "dest", "--delete", "v1")
        self.assertEqual(proc.returncode, 0, proc.stderr)

    def test_doctor_sees_the_registration(self):
        report = doctor.run(self.checkout)
        self.assertEqual(
            [m for m in found(report, "ok") if m.startswith("git ")],
            [f"git {e}" for e in guard.EVENTS],
        )


class ScriptHooksTest(GuardTestCase):
    """The hook scripts `setup git` prints for a Git older than 2.54, in a global core.hooksPath."""

    def setUp(self):
        super().setUp()
        self.exe = os.path.join(self.tmp, "bin", "sidecar")
        write_launcher(self.exe)
        hooks = os.path.join(self.tmp, "hooks")
        for block in cli.setup_git(self.exe, scripts=True).split("\n\n"):
            header, command = block.split("\n", 1)
            write_executable(
                os.path.join(hooks, header.removeprefix("# ")),
                f"#!/bin/sh\n{command}\n",
            )
        git(self.checkout, "config", "--global", "core.hooksPath", hooks)

    def commit(self, repo, message):
        with open(os.path.join(repo, "f.txt"), "a", encoding="utf-8") as f:
            f.write("x\n")
        git(repo, "add", "f.txt")
        return sh(["git", "commit", "-q", "-m", message], repo, check=False)

    def test_pre_push_beside_a_hook_already_there(self):
        """The copy of standard input that `setup git` tells you to give a pre-push hook already there."""
        hooks = os.path.join(self.tmp, "hooks")
        seen = os.path.join(self.tmp, "seen")
        write_executable(
            os.path.join(hooks, "pre-push.orig"), f"#!/bin/sh\ncat > {seen}\n"
        )
        write_executable(
            os.path.join(hooks, "pre-push"),
            f"#!/bin/sh\n{prelude.chained_pre_push(self.exe)}\n",
        )
        dest = self.make_push_destination()
        git(
            self.checkout,
            "commit",
            "-q",
            "--no-verify",
            "--allow-empty",
            "-m",
            "about foo-local",
        )
        proc = sh(
            ["git", "push", "-q", dest, "HEAD:refs/heads/main"],
            self.checkout,
            check=False,
        )
        self.assertEqual(proc.returncode, 1, proc.stderr)
        self.assertIn(b"commit message line 1", proc.stderr)
        self.assertIn(" refs/heads/main ", read(seen))

    def test_the_scripts_pass_the_message_file_on(self):
        self.assertEqual(self.commit(self.checkout, "fine").returncode, 0)
        proc = self.commit(self.checkout, "about foo-local")
        self.assertEqual(proc.returncode, 1)
        self.assertIn(b"commit message line 1", proc.stderr)
        self.assertEqual(
            self.commit(
                self.make_checkout("plain", remote=None), "foo-local"
            ).returncode,
            0,
        )


class DoctorGuardTest(GuardTestCase):
    def setUp(self):
        super().setUp()
        self.exe = os.path.join(self.tmp, "bin", "sidecar")
        write_executable(self.exe, "#!/bin/sh\n")

    def check(self):
        report = Report()
        doctor.check_git_hooks(self.checkout, report, repository=True)
        return report

    def test_unregistered_outdated_disabled_and_missing(self):
        if git_version() < guard.CONFIG_HOOKS:
            self.skipTest("config-based hooks need Git 2.54")
        self.assertEqual(len(found(self.check(), "unregistered")), len(guard.EVENTS))
        self.register_guard(self.exe)
        self.assertFalse(self.check().attention)
        name = f"hook.{guard.HOOK_PREFIX}pre-commit"
        git(self.checkout, "config", "--global", f"{name}.enabled", "false")
        self.assertEqual(
            found(self.check(), "disabled"),
            [f"git pre-commit: {name} is disabled, so the guard does not run"],
        )
        git(self.checkout, "config", "--global", "--unset", f"{name}.enabled")
        old = prelude.git_guard("pre-commit", self.exe)
        git(
            self.checkout,
            "config",
            "--global",
            f"{name}.command",
            old.replace("exit 0; }", "exit 0;  }"),
        )
        self.assertEqual(len(found(self.check(), "outdated")), 1)
        # Git runs the first line
        git(self.checkout, "config", "--global", f"{name}.command", "true\n" + old)
        self.assertEqual(len(found(self.check(), "outdated")), 1)
        git(self.checkout, "config", "--global", f"{name}.command", "true")
        self.assertEqual(
            found(self.check(), "outdated"),
            [
                f"git pre-commit: {name} does not run sidecar guard; replace it with what sidecar setup git prints"
            ],
        )
        git(self.checkout, "config", "--global", f"{name}.command", old)
        os.unlink(self.exe)
        self.assertEqual(len(found(self.check(), "missing")), len(guard.EVENTS))

    def test_a_worktree_config(self):
        if git_version() < guard.CONFIG_HOOKS:
            self.skipTest("config-based hooks need Git 2.54")
        self.register_guard(self.exe)
        git(self.checkout, "config", "--local", "extensions.worktreeConfig", "true")
        wt = os.path.join(self.work, "wt")
        git(self.checkout, "worktree", "add", "-q", "-b", "topic", wt)
        git(
            wt,
            "config",
            "--worktree",
            f"hook.{guard.HOOK_PREFIX}pre-commit.enabled",
            "false",
        )
        disabled = found(doctor.run(self.checkout), "disabled")
        self.assertEqual(
            disabled,
            [
                f"git pre-commit in {wt}: hook.{guard.HOOK_PREFIX}pre-commit is disabled, so the guard does not run"
            ],
        )

    def test_the_global_view_ignores_the_repository_the_environment_names(self):
        if git_version() < guard.CONFIG_HOOKS:
            self.skipTest("config-based hooks need Git 2.54")
        local = self.make_checkout("bar", remote=None)
        self.register_guard(self.exe, os.path.join(local, ".git", "config"))
        report = Report()
        with mock.patch.dict(
            os.environ, {"GIT_DIR": os.path.join(local, ".git"), "GIT_WORK_TREE": local}
        ):
            doctor.check_git_hooks("/", report, repository=False)
        self.assertEqual(len(found(report, "unregistered")), len(guard.EVENTS))

    def test_a_disabled_entry_beside_one_that_runs(self):
        if git_version() < guard.CONFIG_HOOKS:
            self.skipTest("config-based hooks need Git 2.54")
        self.register_guard(self.exe)
        git(
            self.checkout,
            "config",
            "--global",
            f"hook.{guard.HOOK_PREFIX}pre-commit.enabled",
            "false",
        )
        git(self.checkout, "config", "--global", "hook.other.event", "pre-commit")
        git(
            self.checkout,
            "config",
            "--global",
            "hook.other.command",
            prelude.git_guard("pre-commit", self.exe),
        )
        report = self.check()
        self.assertEqual(found(report, "disabled"), [])
        self.assertEqual(found(report, "duplicate"), [])
        self.assertIn(
            f"git pre-commit: hook.{guard.HOOK_PREFIX}pre-commit is disabled; another entry runs the guard",
            found(report, "note"),
        )

    def test_a_hook_script_in_the_hook_directory(self):
        if git_version() < guard.CONFIG_HOOKS:
            self.skipTest("config-based hooks need Git 2.54")
        hooks = os.path.join(self.tmp, "hooks")
        for block in cli.setup_git(self.exe, scripts=True).split("\n\n"):
            header, command = block.split("\n", 1)
            write_executable(
                os.path.join(hooks, header.removeprefix("# ")),
                f"#!/bin/sh\n{command}\n",
            )
        git(self.checkout, "config", "--global", "core.hooksPath", hooks)
        report = self.check()
        self.assertEqual(
            [m for m in found(report, "ok") if m.startswith("git ")],
            [f"git {e}" for e in guard.EVENTS],
        )
        self.assertFalse(report.attention, report.lines)

    def test_a_commented_out_hook_script(self):
        if git_version() < guard.CONFIG_HOOKS:
            self.skipTest("config-based hooks need Git 2.54")
        hooks = os.path.join(self.tmp, "hooks")
        command = prelude.git_guard("pre-commit", self.exe) + ' "$@"'
        write_executable(os.path.join(hooks, "pre-commit"), f"#!/bin/sh\n# {command}\n")
        git(self.checkout, "config", "--global", "core.hooksPath", hooks)
        self.assertIn(
            "git pre-commit: the guard is not registered; sidecar setup git prints the config",
            found(self.check(), "unregistered"),
        )
        write_executable(
            os.path.join(hooks, "pre-commit"),
            f'#!/bin/sh\n[ -n "$X" ] && exec true\n{command}\n',
        )
        self.assertIn("git pre-commit", found(self.check(), "ok"))

    def test_global_hook_scripts_outside_a_repository(self):
        if git_version() < guard.CONFIG_HOOKS:
            self.skipTest("config-based hooks need Git 2.54")
        hooks = os.path.join(self.tmp, "hooks")
        for block in cli.setup_git(self.exe, scripts=True).split("\n\n"):
            header, command = block.split("\n", 1)
            write_executable(
                os.path.join(hooks, header.removeprefix("# ")),
                f"#!/bin/sh\n{command}\n",
            )
        git(self.checkout, "config", "--global", "core.hooksPath", hooks)
        report = Report()
        doctor.check_git_hooks("/", report, repository=False)
        self.assertFalse(report.attention, report.lines)

    def test_blob_head_of_a_missing_object(self):
        with self.assertRaises(gitlib.GitError):
            gitlib.blob_head(self.checkout, "0" * 40, 10)

    def test_hooks_are_checked_when_the_link_fails(self):
        git(
            self.checkout,
            "remote",
            "set-url",
            "origin",
            "https://github.com/example/moved.git",
        )
        report = doctor.run(self.checkout)
        self.assertTrue(found(report, "failed"))
        self.assertTrue(
            found(report, "unregistered")
            or any(m.startswith("Git ") for m in found(report, "note")),
            report.lines,
        )

    def test_a_line_break_in_the_executable(self):
        exe = "/opt/side\ncar"
        self.assertEqual(
            prelude.git_guard_exe(prelude.git_guard("pre-commit", exe), "pre-commit"),
            exe,
        )

    def test_old_git_with_the_repositorys_own_hooks_path(self):
        with mock.patch.object(doctor.git, "version", return_value=(2, 50, 1)):
            self.assertEqual(found(self.check(), "guard"), [])
            git(self.checkout, "config", "--local", "core.hooksPath", ".husky")
            self.assertIn(
                "own core.hooksPath (.husky)", found(self.check(), "guard")[0]
            )
            git(self.checkout, "config", "--global", "core.hooksPath", ".husky")
            # the same path as the global one
            self.assertEqual(found(self.check(), "guard"), [])

    def test_the_name_exception_is_noted(self):
        link.run(None, self.store, interactive=False, allow_name=True)
        notes = found(doctor.run(self.checkout), "note")
        self.assertIn(
            f"the guard skips the sidecar's directory name foo-local in this clone ({link.ALLOW_KEY}); it still checks the path",
            notes,
        )


if __name__ == "__main__":
    unittest.main()
