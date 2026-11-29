import contextlib
import io
import os
import shutil
import subprocess
import tempfile
import unittest
from unittest import mock

from helpers import MANIFEST, RepoTestCase, found, git, git_version, sh, write, write_executable, write_launcher

from oss_sidecar import cli, doctor, link, prelude
from oss_sidecar import git as gitlib
from oss_sidecar.modules import guard
from oss_sidecar.report import Report


class ParseTest(unittest.TestCase):
    def test_batches_keep_groups_whole(self):
        groups = [["a" * 40_000], ["b" * 30_000, "c" * 30_000], ["d"]]
        batches = guard._batches(groups)
        self.assertEqual(batches, [["a" * 40_000], ["b" * 30_000, "c" * 30_000, "d"]])
        self.assertEqual(guard._batches([["x"], ["y"]]), [["x", "y"]])

    def test_added_lines_follow_hunk_counts(self):
        patch = "\n".join(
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
            [("a.txt", 1, "++ looks like a header"), ("a.txt", 2, "second"), ("a.txt", 3, "third"), ("dir/b.txt", 7, "only")],
        )

    def test_message_lines_drop_comments_and_the_diff_below_the_cut(self):
        text = "subject\n\n# On branch x\nbody\n# ------------------------ >8 ------------------------\n+diff\n"
        expected = [(1, "subject", False), (2, "", False), (3, "# On branch x", True), (4, "body", False)]
        self.assertEqual(guard.message_lines(text, "#"), expected)
        # Under core.commentChar=auto no line is a comment, but the cut line still ends the message.
        lines = guard.message_lines(text.replace("# -", "; -"), None)
        self.assertEqual(lines, [(n, line, False) for n, line, _ in expected])
        # A cut line is the whole line, as Git requires.
        self.assertEqual(len(guard.message_lines(f"a\n# {guard.SCISSORS} x\nb\n", "#")), 4)

    def test_path_forms(self):
        with mock.patch.dict(os.environ, {"HOME": "/home/u"}):
            self.assertEqual(guard.path_forms("/home/u/src/foo-local"), ["/home/u/src/foo-local", "~/src/foo-local"])
            self.assertEqual(guard.path_forms("/home/user2/foo-local"), ["/home/user2/foo-local"])
            self.assertEqual(guard.path_forms('/x/a"b'), ['/x/a"b', '/x/a\\"b'])

    def test_path_forms_through_a_symlinked_home(self):
        with tempfile.TemporaryDirectory() as tmp:
            real = os.path.join(os.path.realpath(tmp), "real")
            os.makedirs(real)
            os.symlink(real, os.path.join(tmp, "home"))
            with mock.patch.dict(os.environ, {"HOME": os.path.join(tmp, "home")}):
                self.assertIn("~/foo-local", guard.path_forms(os.path.join(real, "foo-local")))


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

    def pre_commit(self, repo=None):
        return guard.run("pre-commit", [], repo or self.checkout)

    def commit_msg(self, text, repo=None):
        repo = repo or self.checkout
        path = os.path.join(git(repo, "rev-parse", "--absolute-git-dir"), "COMMIT_EDITMSG")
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
        self.assertIn("b.txt:2: holds the sidecar's directory name 'foo-local'", problems)

    def test_paths_of_new_files(self):
        self.stage("docs/foo-local.md", "text\n")
        self.assertEqual(self.pre_commit(), ["docs/foo-local.md (path): holds the sidecar's directory name 'foo-local'"])

    def test_forbidden_words_from_the_manifest(self):
        store = self.make_sidecar("bar-local", manifest='version = 1\npublic = "github.com/example/bar"\n[guard]\nforbid = ["handoff/"]\n')
        checkout = self.make_checkout("bar", remote="https://github.com/example/bar.git")
        link.run(None, store, interactive=False)
        self.stage("x.txt", "read handoff/main.md\n", checkout)
        self.assertEqual(self.pre_commit(checkout), ["x.txt:1: holds the forbidden word 'handoff/'"])

    def test_a_rename_adds_no_lines(self):
        git(self.checkout, "config", "--local", link.ALLOW_KEY, "unused")
        write(os.path.join(self.checkout, "old.txt"), "".join(f"line {i}\n" for i in range(20)) + "mentions foo-local\n")
        git(self.checkout, "add", "old.txt")
        git(self.checkout, "commit", "-q", "--no-verify", "-m", "old")
        git(self.checkout, "mv", "old.txt", "new.txt")
        self.assertEqual(self.pre_commit(), [])

    def test_a_copy_of_the_tools_items(self):
        os.symlink(os.path.join(self.store, "config.md"), os.path.join(self.checkout, "docs-link"))
        git(self.checkout, "add", "docs-link")
        problems = self.pre_commit()
        self.assertIn("docs-link: the same as GEMINI.md, which the tool created in this worktree", problems)
        os.makedirs(os.path.join(self.checkout, "conf"))
        shutil.copyfile(os.path.join(self.checkout, ".codex", "config.toml"), os.path.join(self.checkout, "conf", "c.toml"))
        git(self.checkout, "add", "conf/c.toml")
        self.assertIn("conf/c.toml: the same as .codex/config.toml, which the tool created in this worktree", self.pre_commit())

    def test_the_home_form(self):
        store = self.make_sidecar("baz-local", manifest='version = 1\npublic = "github.com/example/baz"\n', parent=self.home)
        checkout = self.make_checkout("baz", remote="https://github.com/example/baz.git")
        link.run(checkout, store, interactive=False)
        self.stage("x.txt", "~/baz-local/config.md\n", checkout)
        self.assertEqual(self.pre_commit(checkout), ["x.txt:1: holds the sidecar's path '~/baz-local'"])

    def test_before_the_first_commit(self):
        checkout = os.path.join(self.work, "fresh")
        os.makedirs(checkout)
        git(checkout, "init", "-q")
        store = self.make_sidecar("fresh-local", manifest='version = 1\npublic = "github.com/example/fresh"\n')
        link.run(checkout, store, interactive=False)
        self.stage("a.txt", "fresh-local\n", checkout)
        self.assertEqual(self.pre_commit(checkout), ["a.txt:1: holds the sidecar's directory name 'fresh-local'"])

    def test_attributes_do_not_hide_text(self):
        if git_version() < gitlib.ATTR_SOURCE:
            self.skipTest("--attr-source needs Git 2.40")
        write(os.path.join(self.checkout, ".gitattributes"), "plain.md -diff\nbin.dat -diff\n")
        self.stage("plain.md", "foo-local\n")
        with open(os.path.join(self.checkout, "bin.dat"), "wb") as f:
            f.write(b"foo-local\0binary")
        git(self.checkout, "add", "bin.dat")
        self.assertEqual(self.pre_commit(), ["plain.md:1: holds the sidecar's directory name 'foo-local'"])

    def test_attributes_git_still_reads_and_big_files(self):
        write(os.path.join(self.checkout, ".git", "info", "attributes"), "*.txt -diff\n")
        self.stage("a.txt", f"{self.store}\n")
        with open(os.path.join(self.checkout, "bin.txt"), "wb") as f:
            f.write(b"\0" + self.store.encode())
        git(self.checkout, "add", "bin.txt")
        self.assertEqual(self.pre_commit(), [f"a.txt:1: holds the sidecar's path {self.store!r}"])
        os.unlink(os.path.join(self.checkout, ".git", "info", "attributes"))
        git(self.checkout, "config", "--local", "core.bigFileThreshold", "10")
        self.assertEqual(self.pre_commit(), [f"a.txt:1: holds the sidecar's path {self.store!r}"])

    def test_a_path_with_a_line_break_stops(self):
        checkout = self.make_checkout("my\nfoo", remote="https://github.com/example/bar.git")
        store = self.make_sidecar("bar-local", manifest='version = 1\npublic = "github.com/example/bar"\n')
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
        self.assertEqual(self.pre_commit(), ["up.txt:1: holds the sidecar's directory name 'foo-local'"])  # only local
        git(self.checkout, "remote", "add", "private", "https://github.com/example/private.git")
        git(self.checkout, "update-ref", "refs/remotes/private/main", "upstream")
        self.assertEqual(len(self.pre_commit()), 1)  # only on a remote that is not public
        git(self.checkout, "update-ref", "refs/remotes/origin/main", "upstream")
        self.assertEqual(self.pre_commit(), [])
        self.stage("evil.txt", "foo-local\n")  # added by the merge itself
        self.assertEqual(self.pre_commit(), ["evil.txt:1: holds the sidecar's directory name 'foo-local'"])

    def test_a_merge_named_only_in_the_environment_exempts_nothing(self):
        git(self.checkout, "switch", "-q", "-c", "upstream")
        self.stage("up.txt", "foo-local\n")
        git(self.checkout, "commit", "-q", "--no-verify", "-m", "upstream")
        git(self.checkout, "update-ref", "refs/remotes/origin/main", "upstream")
        head = git(self.checkout, "rev-parse", "upstream")
        git(self.checkout, "switch", "-q", "main")
        git(self.checkout, "checkout", "upstream", "--", "up.txt")  # the same file, but no merge
        with mock.patch.dict(os.environ, {"GIT_REFLOG_ACTION": "merge upstream", f"GITHEAD_{head}": "upstream"}):
            self.assertEqual(len(self.pre_commit()), 1)
            self.assertEqual(guard.run("pre-merge-commit", [], self.checkout), [])  # what Git sets for a real merge

    def test_a_custom_tracking_destination(self):
        git(self.checkout, "config", "--replace-all", "remote.origin.fetch", "+refs/heads/*:refs/mirror/origin/*")
        git(self.checkout, "switch", "-q", "-c", "upstream")
        self.stage("up.txt", "foo-local\n")
        git(self.checkout, "commit", "-q", "--no-verify", "-m", "upstream")
        git(self.checkout, "update-ref", "refs/mirror/origin/main", "upstream")
        git(self.checkout, "switch", "-q", "main")
        git(self.checkout, "merge", "-q", "--no-ff", "--no-commit", "upstream")
        self.assertEqual(self.pre_commit(), [])

    def test_the_binary_re_read_follows_renames(self):
        lines = "".join(f"line {i}\n" for i in range(20))
        self.stage("old.txt", lines)
        git(self.checkout, "commit", "-q", "--no-verify", "-m", "old")
        write(os.path.join(self.checkout, ".git", "info", "attributes"), "old.txt -diff\n")
        git(self.checkout, "mv", "old.txt", "new.txt")
        self.stage("new.txt", lines + "foo-local\n")
        self.assertEqual(self.pre_commit(), ["new.txt:21: holds the sidecar's directory name 'foo-local'"])
        # A move as it is adds no line, also when both names are binary to the diff.
        self.stage("new.txt", lines)
        write(os.path.join(self.checkout, ".git", "info", "attributes"), "*.txt -diff\n")
        self.assertEqual(self.pre_commit(), [])

    def test_the_binary_re_read_under_inherited_pathspec_settings(self):
        write(os.path.join(self.checkout, ".git", "info", "attributes"), "*.txt -diff\n")
        self.stage("a.txt", "foo-local\n")
        for name in ("GIT_LITERAL_PATHSPECS", "GIT_GLOB_PATHSPECS", "GIT_ICASE_PATHSPECS"):
            with mock.patch.dict(os.environ, {name: "1"}):
                self.assertEqual(self.pre_commit(), ["a.txt:1: holds the sidecar's directory name 'foo-local'"], name)

    def test_a_submodule_path_whatever_the_diff_settings(self):
        git(self.checkout, "config", "--local", "diff.ignoreSubmodules", "all")
        head = git(self.checkout, "rev-parse", "HEAD")
        git(self.checkout, "update-index", "--add", "--cacheinfo", f"160000,{head},deps/foo-local")
        self.assertEqual(self.pre_commit(), ["deps/foo-local (path): holds the sidecar's directory name 'foo-local'"])

    def test_a_copy_is_read_as_new_content(self):
        text = "".join(f"line {i}\n" for i in range(20)) + f"{self.store}\n"
        self.stage("src.txt", text)
        git(self.checkout, "commit", "-q", "--no-verify", "-m", "src")
        self.stage("dst.txt", text)
        self.stage("src.txt", text.replace(self.store, "gone"))
        self.assertIn(f"dst.txt:21: holds the sidecar's path {self.store!r}", self.pre_commit())

    def test_replace_refs_do_not_move_the_base(self):
        self.stage("private.txt", "foo-local\n")
        tree = git(self.checkout, "write-tree")
        fake = git(self.checkout, "commit-tree", tree, "-p", "HEAD", "-m", "fake")
        git(self.checkout, "replace", "HEAD", fake)
        self.assertEqual(self.pre_commit(), ["private.txt:1: holds the sidecar's directory name 'foo-local'"])

    def test_a_partial_unlink_keeps_the_guard(self):
        # An unlink cut off after its first step, which removes the link.
        git(self.checkout, "config", "--local", "--unset", link.STORE_KEY)
        self.stage("a.txt", "foo-local\n")
        self.assertEqual(self.pre_commit(), ["a.txt:1: holds the sidecar's directory name 'foo-local'"])

    def test_a_partial_unlink_reads_no_manifest(self):
        write(os.path.join(self.store, ".sidecar", "manifest.toml"), MANIFEST + '[guard]\nforbid = ["handoff/", 3]\n')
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
        self.assertTrue(any(m.startswith(f"{link.ALLOW_KEY} = foo-local") and "CREDITS" in m for m in found(report, "set")), report.lines)
        self.stage("a.txt", f"foo-local again, and {self.store}\n")
        self.assertEqual(self.pre_commit(), [f"a.txt:1: holds the sidecar's path {self.store!r}"])

        git(self.checkout, "rm", "-q", "--cached", "a.txt")
        git(self.checkout, "rm", "-q", "CREDITS")
        git(self.checkout, "commit", "-q", "--no-verify", "-m", "drop")
        report = link.run(None, self.store, interactive=False)
        self.assertIn(f"{link.ALLOW_KEY}: the guard checks the name foo-local again", found(report, "unset"))
        self.assertEqual(sh(["git", "config", "--local", "--get", link.ALLOW_KEY], self.checkout, check=False).returncode, 1)

    def test_allow_name_and_a_name_in_a_path(self):
        report = link.run(None, self.store, interactive=False, allow_name=True)
        self.assertTrue(any("as --allow-name asked" in m for m in found(report, "set")), report.lines)
        self.stage("foo-local.txt", "fine\n")
        self.assertEqual(self.pre_commit(), [])
        self.assertIn("as --allow-name asked", "\n".join(found(link.run(None, self.store, interactive=False, allow_name=True), "ok")))

    def test_a_name_in_a_symlink_target(self):
        os.symlink("icons/foo-local.svg", os.path.join(self.checkout, "logo"))
        git(self.checkout, "add", "logo")
        self.assertIsNone(link.name_at_head(self.checkout, "foo-local"))  # only HEAD counts once it exists
        git(self.checkout, "commit", "-q", "--no-verify", "-m", "logo")
        self.assertEqual(link.name_at_head(self.checkout, "foo-local"), "logo")

    def test_a_partial_clone_fetches_nothing_for_the_name(self):
        if git_version() < gitlib.NO_LAZY_FETCH[:2]:
            self.skipTest("GIT_NO_LAZY_FETCH needs Git 2.44.1")
        git(self.checkout, "config", "uploadpack.allowFilter", "true")
        for spec in ("blob:none", "tree:0"):
            clone = os.path.join(self.work, spec.replace(":", "-"))
            sh(["git", "clone", "-q", "--no-checkout", f"--filter={spec}", f"file://{self.checkout}", clone], self.work)
            before = sh(["git", "rev-list", "--objects", "--missing=print", "HEAD"], clone, env={**os.environ, "GIT_NO_LAZY_FETCH": "1"}, check=False).stdout
            with self.assertRaises(gitlib.GitError):
                link.name_at_head(clone, "foo-local")
            after = sh(["git", "rev-list", "--objects", "--missing=print", "HEAD"], clone, env={**os.environ, "GIT_NO_LAZY_FETCH": "1"}, check=False).stdout
            self.assertEqual(before, after, spec)  # nothing was fetched

    def test_a_failed_name_check_leaves_the_record(self):
        git(self.checkout, "config", "--local", link.ALLOW_KEY, "foo-local")
        report = Report()
        with mock.patch.object(link, "name_at_head", side_effect=gitlib.GitError("missing")):
            link.run(None, self.store, interactive=False, report=report)
        self.assertIn("left as it is", "\n".join(found(report, "skipped")))
        self.assertEqual(git(self.checkout, "config", "--local", "--get", link.ALLOW_KEY), "foo-local")

    def test_a_name_in_a_tracked_path(self):
        write(os.path.join(self.checkout, "foo-local", "x"), "x\n")
        git(self.checkout, "add", "foo-local/x")
        git(self.checkout, "commit", "-q", "--no-verify", "-m", "dir")
        self.assertEqual(link.name_at_head(self.checkout, "foo-local"), "foo-local/x")


class MessageTest(GuardTestCase):
    def test_the_message_without_comment_lines(self):
        self.assertEqual(self.commit_msg("fix\n\n# On branch foo-local\n"), [])
        self.assertEqual(self.commit_msg(f"fix\n\nsee {self.store}\n"), [f"commit message line 3: holds the sidecar's path {self.store!r}"])

    def test_the_comment_string_from_config(self):
        git(self.checkout, "config", "--local", "core.commentChar", ";")
        self.assertEqual(self.commit_msg("fix\n; foo-local\n"), [])
        self.assertEqual(self.commit_msg("fix\n# foo-local\n"), ["commit message line 2: holds the sidecar's directory name 'foo-local'"])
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
        problems = guard.check_message(self.checkout, path, [guard.Word("the forbidden word", "privé")])
        self.assertEqual(problems, ["commit message line 3: holds the forbidden word 'privé'"])

    def test_comment_lines_are_checked_for_the_path(self):
        self.assertEqual(self.commit_msg(f"fix\n## see {self.store}\n"), [f"commit message line 2: holds the sidecar's path {self.store!r}"])
        self.assertEqual(self.commit_msg("fix\n# On branch foo-local\n"), [])

    def test_comment_string_needs_git_2_45(self):
        git(self.checkout, "config", "--local", "core.commentString", ";")
        with mock.patch.object(guard.git, "version", return_value=(2, 40, 0)):
            self.assertEqual(len(self.commit_msg("fix\n; foo-local\n")), 1)  # Git keeps the line
            self.assertEqual(self.commit_msg("fix\n# foo-local\n"), [])

    def test_a_utf8_message_under_another_commit_encoding(self):
        word = [guard.Word("the forbidden word", "privé")]
        path = os.path.join(self.tmp, "MSG")
        with open(path, "wb") as f:
            f.write("fix privé\n".encode())
        git(self.checkout, "config", "--local", "i18n.commitEncoding", "ISO-8859-1")
        self.assertEqual(guard.check_message(self.checkout, path, word), ["commit message line 1: holds the forbidden word 'privé'"])
        git(self.checkout, "config", "--local", "i18n.commitEncoding", "base64")  # not a text encoding
        self.assertEqual(len(guard.check_message(self.checkout, path, word)), 1)

    def test_commit_msg_checks_the_index_again(self):
        self.stage("late.txt", "foo-local\n")
        self.assertEqual(self.commit_msg("fix\n"), ["late.txt:1: holds the sidecar's directory name 'foo-local'"])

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
        git(self.checkout, "remote", "set-url", "origin", "https://github.com/example/moved.git")
        with self.assertRaisesRegex(guard.Stop, "does not check out"):
            self.pre_commit()

    def test_an_invalid_guard_table_stops(self):
        write(os.path.join(self.store, ".sidecar", "manifest.toml"), MANIFEST + '[guard]\nforbid = "x"\n')
        with self.assertRaisesRegex(guard.Stop, r"\[guard\] forbid"):
            self.pre_commit()

    def test_a_readable_manifest_with_an_invalid_public_stops(self):
        write(os.path.join(self.store, ".sidecar", "manifest.toml"), 'version = 1\npublic = "broken"\n')
        with self.assertRaisesRegex(guard.Stop, "does not check out"):
            self.pre_commit()

    def test_a_worktree_inside_the_sidecar_stops(self):
        git(self.checkout, "worktree", "add", "-q", "-b", "inside", os.path.join(self.store, "wt"))
        with self.assertRaisesRegex(guard.Stop, "contain one another"):
            self.pre_commit()

    def test_an_unreadable_manifest_still_checks_the_path(self):
        os.unlink(os.path.join(self.store, ".sidecar", "manifest.toml"))
        self.stage("a.txt", f"{self.store}\n")
        self.assertEqual(len(self.pre_commit()), 1)

    def test_an_unknown_hook_stops(self):
        with self.assertRaisesRegex(guard.Stop, "not a hook the guard handles"):
            guard.run("post-commit", [], self.checkout)


class CliTest(GuardTestCase):
    def main(self, *argv):
        out, err = io.StringIO(), io.StringIO()
        with mock.patch("os.getcwd", return_value=self.checkout), contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            code = cli.main(list(argv))
        return code, out.getvalue(), err.getvalue()

    def test_exit_codes_and_messages(self):
        self.assertEqual(self.main("guard", "pre-commit")[0], 0)
        self.stage("a.txt", "foo-local\n")
        code, out, err = self.main("guard", "pre-commit")
        self.assertEqual((code, out), (1, ""))
        self.assertIn("sidecar guard: a.txt:1: holds the sidecar's directory name 'foo-local'", err)
        self.assertIn("pre-commit stopped", err)
        git(self.checkout, "config", "--local", link.STORE_KEY, "relative/path")
        code, _, err = self.main("guard", "pre-commit")
        self.assertEqual(code, 1)
        self.assertIn("cannot check it", err)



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
            self.assertEqual(git(self.tmp, "config", "--file", snippet, "--get", f"{name}.event"), event)
            self.assertEqual(git(self.tmp, "config", "--file", snippet, "--get", f"{name}.command"), prelude.git_guard(event, self.exe))

    def test_the_form_follows_the_git_version(self):
        for version, scripts in (((2, 54, 0), False), ((2, 50, 1), True)):
            out, err = io.StringIO(), io.StringIO()
            with mock.patch.object(cli.git, "version", return_value=version), contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
                self.assertEqual(cli.main(["setup", "git", "--exe", self.exe]), 0)
            self.assertEqual(out.getvalue(), cli.setup_git(self.exe, scripts=scripts) + "\n")
            self.assertEqual("older than 2.54" in err.getvalue(), scripts)


class EndToEndTest(GuardTestCase):
    """Real Git commands with the hooks `sidecar setup git` prints."""

    def setUp(self):
        if git_version() < guard.CONFIG_HOOKS:
            self.skipTest("config-based hooks need Git 2.54")
        super().setUp()
        self.exe = os.path.join(self.tmp, "bin", "sidecar")
        write_launcher(self.exe)
        self.register_guard(self.exe)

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
        git(upstream, "commit", "-q", "-m", "upstream")  # not linked: the guard lets it pass
        write(os.path.join(self.checkout, "mine.txt"), "mine\n")
        self.git("add", "mine.txt")
        self.assertEqual(self.git("commit", "-q", "-m", "mine").returncode, 0)
        proc = self.git("pull", "-q", "--no-rebase", "--no-edit", upstream, "main")
        self.assertEqual(proc.returncode, 1)  # a path is no public remote
        git(self.checkout, "merge", "--abort")
        git(self.checkout, "fetch", "-q", upstream, "main:refs/remotes/origin/main")  # as if origin had it
        proc = self.git("pull", "-q", "--no-rebase", "--no-edit", upstream, "main")
        self.assertEqual(proc.returncode, 0, proc.stderr)

    def test_a_later_pre_commit_hook_that_stages_more(self):
        write_executable(os.path.join(self.checkout, ".git", "hooks", "pre-commit"), "#!/bin/sh\necho foo-local > late.txt\ngit add late.txt\n")
        write(os.path.join(self.checkout, "ok.txt"), "fine\n")
        self.git("add", "ok.txt")
        proc = self.git("commit", "-q", "-m", "fine")
        self.assertEqual(proc.returncode, 1, proc.stderr)
        self.assertIn(b"late.txt:1: holds the sidecar's directory name", proc.stderr)
        self.assertIn(b"commit-msg stopped", proc.stderr)

    def test_doctor_sees_the_registration(self):
        report = doctor.run(self.checkout)
        self.assertEqual([m for m in found(report, "ok") if m.startswith("git ")], [f"git {e}" for e in guard.EVENTS])


class ScriptHooksTest(GuardTestCase):
    """The hook scripts `setup git` prints for a Git older than 2.54, in a global core.hooksPath."""

    def setUp(self):
        super().setUp()
        exe = os.path.join(self.tmp, "bin", "sidecar")
        write_launcher(exe)
        hooks = os.path.join(self.tmp, "hooks")
        for block in cli.setup_git(exe, scripts=True).split("\n\n"):
            header, command = block.split("\n", 1)
            write_executable(os.path.join(hooks, header.removeprefix("# ")), f"#!/bin/sh\n{command}\n")
        git(self.checkout, "config", "--global", "core.hooksPath", hooks)

    def commit(self, repo, message):
        with open(os.path.join(repo, "f.txt"), "a", encoding="utf-8") as f:
            f.write("x\n")
        git(repo, "add", "f.txt")
        return sh(["git", "commit", "-q", "-m", message], repo, check=False)

    def test_the_scripts_pass_the_message_file_on(self):
        self.assertEqual(self.commit(self.checkout, "fine").returncode, 0)
        proc = self.commit(self.checkout, "about foo-local")
        self.assertEqual(proc.returncode, 1)
        self.assertIn(b"commit message line 1", proc.stderr)
        self.assertEqual(self.commit(self.make_checkout("plain", remote=None), "foo-local").returncode, 0)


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
        self.assertEqual(found(self.check(), "disabled"), [f"git pre-commit: {name} is disabled, so the guard does not run"])
        git(self.checkout, "config", "--global", "--unset", f"{name}.enabled")
        old = prelude.git_guard("pre-commit", self.exe)
        git(self.checkout, "config", "--global", f"{name}.command", old.replace("exit 0; }", "exit 0;  }"))
        self.assertEqual(len(found(self.check(), "outdated")), 1)
        git(self.checkout, "config", "--global", f"{name}.command", "true\n" + old)  # Git runs the first line
        self.assertEqual(len(found(self.check(), "outdated")), 1)
        git(self.checkout, "config", "--global", f"{name}.command", "true")
        self.assertEqual(found(self.check(), "outdated"), [f"git pre-commit: {name} does not run sidecar guard; replace it with what sidecar setup git prints"])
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
        git(wt, "config", "--worktree", f"hook.{guard.HOOK_PREFIX}pre-commit.enabled", "false")
        disabled = found(doctor.run(self.checkout), "disabled")
        self.assertEqual(disabled, [f"git pre-commit in {wt}: hook.{guard.HOOK_PREFIX}pre-commit is disabled, so the guard does not run"])

    def test_the_global_view_ignores_the_repository_the_environment_names(self):
        if git_version() < guard.CONFIG_HOOKS:
            self.skipTest("config-based hooks need Git 2.54")
        local = self.make_checkout("bar", remote=None)
        self.register_guard(self.exe, os.path.join(local, ".git", "config"))
        report = Report()
        with mock.patch.dict(os.environ, {"GIT_DIR": os.path.join(local, ".git"), "GIT_WORK_TREE": local}):
            doctor.check_git_hooks("/", report, repository=False)
        self.assertEqual(len(found(report, "unregistered")), len(guard.EVENTS))

    def test_a_disabled_entry_beside_one_that_runs(self):
        if git_version() < guard.CONFIG_HOOKS:
            self.skipTest("config-based hooks need Git 2.54")
        self.register_guard(self.exe)
        git(self.checkout, "config", "--global", f"hook.{guard.HOOK_PREFIX}pre-commit.enabled", "false")
        git(self.checkout, "config", "--global", "hook.other.event", "pre-commit")
        git(self.checkout, "config", "--global", "hook.other.command", prelude.git_guard("pre-commit", self.exe))
        report = self.check()
        self.assertEqual(found(report, "disabled"), [])
        self.assertEqual(found(report, "duplicate"), [])
        self.assertIn(f"git pre-commit: hook.{guard.HOOK_PREFIX}pre-commit is disabled; another entry runs the guard", found(report, "note"))

    def test_a_hook_script_in_the_hook_directory(self):
        if git_version() < guard.CONFIG_HOOKS:
            self.skipTest("config-based hooks need Git 2.54")
        hooks = os.path.join(self.tmp, "hooks")
        for block in cli.setup_git(self.exe, scripts=True).split("\n\n"):
            header, command = block.split("\n", 1)
            write_executable(os.path.join(hooks, header.removeprefix("# ")), f"#!/bin/sh\n{command}\n")
        git(self.checkout, "config", "--global", "core.hooksPath", hooks)
        report = self.check()
        self.assertEqual([m for m in found(report, "ok") if m.startswith("git ")], [f"git {e}" for e in guard.EVENTS])
        self.assertFalse(report.attention, report.lines)

    def test_a_commented_out_hook_script(self):
        if git_version() < guard.CONFIG_HOOKS:
            self.skipTest("config-based hooks need Git 2.54")
        hooks = os.path.join(self.tmp, "hooks")
        command = prelude.git_guard("pre-commit", self.exe) + ' "$@"'
        write_executable(os.path.join(hooks, "pre-commit"), f"#!/bin/sh\n# {command}\n")
        git(self.checkout, "config", "--global", "core.hooksPath", hooks)
        self.assertIn("git pre-commit: the guard is not registered; sidecar setup git prints the config", found(self.check(), "unregistered"))
        write_executable(os.path.join(hooks, "pre-commit"), f'#!/bin/sh\n[ -n "$X" ] && exec true\n{command}\n')
        self.assertIn("git pre-commit", found(self.check(), "ok"))

    def test_global_hook_scripts_outside_a_repository(self):
        if git_version() < guard.CONFIG_HOOKS:
            self.skipTest("config-based hooks need Git 2.54")
        hooks = os.path.join(self.tmp, "hooks")
        for block in cli.setup_git(self.exe, scripts=True).split("\n\n"):
            header, command = block.split("\n", 1)
            write_executable(os.path.join(hooks, header.removeprefix("# ")), f"#!/bin/sh\n{command}\n")
        git(self.checkout, "config", "--global", "core.hooksPath", hooks)
        report = Report()
        doctor.check_git_hooks("/", report, repository=False)
        self.assertFalse(report.attention, report.lines)

    def test_blob_head_of_a_missing_object(self):
        with self.assertRaises(gitlib.GitError):
            gitlib.blob_head(self.checkout, "0" * 40, 10)

    def test_hooks_are_checked_when_the_link_fails(self):
        git(self.checkout, "remote", "set-url", "origin", "https://github.com/example/moved.git")
        report = doctor.run(self.checkout)
        self.assertTrue(found(report, "failed"))
        self.assertTrue(found(report, "unregistered") or any(m.startswith("Git ") for m in found(report, "note")), report.lines)

    def test_a_line_break_in_the_executable(self):
        exe = "/opt/side\ncar"
        self.assertEqual(prelude.git_guard_exe(prelude.git_guard("pre-commit", exe), "pre-commit"), exe)

    def test_old_git_with_the_repositorys_own_hooks_path(self):
        with mock.patch.object(doctor.git, "version", return_value=(2, 50, 1)):
            self.assertEqual(found(self.check(), "guard"), [])
            git(self.checkout, "config", "--local", "core.hooksPath", ".husky")
            self.assertIn("own core.hooksPath (.husky)", found(self.check(), "guard")[0])
            git(self.checkout, "config", "--global", "core.hooksPath", ".husky")
            self.assertEqual(found(self.check(), "guard"), [])  # the same path as the global one

    def test_the_name_exception_is_noted(self):
        link.run(None, self.store, interactive=False, allow_name=True)
        notes = found(doctor.run(self.checkout), "note")
        self.assertIn(f"the guard skips the sidecar's directory name foo-local in this clone ({link.ALLOW_KEY}); it still checks the path", notes)


if __name__ == "__main__":
    unittest.main()
