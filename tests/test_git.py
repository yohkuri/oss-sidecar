import os
from unittest import mock

from helpers import RepoTestCase, git, write

from oss_sidecar import git as g


class GitRepoTest(RepoTestCase):
    def setUp(self) -> None:
        super().setUp()
        self.repo = os.path.join(self.work, "repo")
        os.makedirs(self.repo)
        git(self.repo, "init", "-q")


class ReachedTest(GitRepoTest):
    def test_the_commits_one_of_the_tips_reaches(self):
        def commit(name: str) -> str:
            git(self.repo, "commit", "-q", "--allow-empty", "-m", name)
            return git(self.repo, "rev-parse", "HEAD")

        a, b = commit("a"), commit("b")
        git(self.repo, "switch", "-q", "--orphan", "other")
        c = commit("c")
        self.assertEqual(g.reached(self.repo, [a, b, c], [b]), {a, b})
        self.assertEqual(g.reached(self.repo, [a, b, c], [a, c]), {a, c})
        self.assertEqual(g.reached(self.repo, [a, b], []), set())
        self.assertEqual(g.reached(self.repo, [], [b]), set())
        with self.assertRaises(g.GitError):
            g.reached(self.repo, ["1" * 40, a], [b])


class TrackedRepoTest(GitRepoTest):
    def setUp(self) -> None:
        super().setUp()
        git(self.repo, "config", "core.ignoreCase", "false")

    def commit(self, *paths: str) -> None:
        for path in paths:
            write(os.path.join(self.repo, path), "x\n")
        git(self.repo, "add", "-A")
        git(self.repo, "commit", "-q", "-m", "c")

    def remove_tree(self, ref: str) -> None:
        tree = git(self.repo, "rev-parse", ref)
        os.remove(os.path.join(self.repo, ".git", "objects", tree[:2], tree[2:]))


class TrackedTest(TrackedRepoTest):
    def test_index_without_head(self):
        write(os.path.join(self.repo, ".codex", "config.toml"), "x\n")
        git(self.repo, "add", "-A")
        self.assertEqual(
            g.tracked_among(self.repo, [".codex", "GEMINI.md"]), {".codex"}
        )

    def test_head_without_index(self):
        self.commit("GEMINI.md", "README.md")
        git(self.repo, "rm", "-q", "--cached", "GEMINI.md")
        self.assertTrue(g.tracked(self.repo, "GEMINI.md"))
        self.assertFalse(g.tracked(self.repo, "GEMINI"))

    def test_a_directory_with_or_without_a_slash(self):
        self.commit(".claude/settings.local.json")
        self.assertEqual(
            g.tracked_among(
                self.repo, [".claude/", ".clau", ".claude/settings.local.json"]
            ),
            {".claude/", ".claude/settings.local.json"},
        )

    def test_a_name_is_no_pattern(self):
        self.commit("a*b.md")
        self.assertFalse(g.tracked(self.repo, "*.md"))
        self.assertTrue(g.tracked(self.repo, "a*b.md"))

    def test_case_counts_only_under_ignore_case(self):
        self.commit(".claude/Settings.Local.json")
        self.assertFalse(g.tracked(self.repo, ".claude/settings.local.json"))
        git(self.repo, "config", "core.ignoreCase", "true")
        self.assertTrue(g.tracked(self.repo, ".claude/settings.local.json"))
        self.assertTrue(g.tracked(self.repo, ".claude/Settings.Local.json"))
        self.assertFalse(g.tracked(self.repo, "GEMINI.md"))

    def test_case_beyond_ascii(self):
        # U+017F folds to "s", as a case-insensitive file system may fold it.
        write(os.path.join(self.repo, ".claude", "\u017fettings.local.json"), "x\n")
        git(self.repo, "add", "-A")
        git(self.repo, "config", "core.ignoreCase", "true")
        self.assertEqual(
            g.tracked_among(self.repo, [".claude/settings.local.json", ".codex"]),
            {".claude/settings.local.json"},
        )
        git(self.repo, "commit", "-q", "-m", "c")
        git(self.repo, "rm", "-q", "--cached", "-r", ".claude")
        self.assertTrue(g.tracked(self.repo, ".claude/settings.local.json"))

    def test_a_failing_index_is_an_error_even_without_head(self):
        write(os.path.join(self.repo, ".git", "index"), "not an index\n")
        with self.assertRaises(g.GitError):
            g.tracked_among(self.repo, ["HEAD", "GEMINI.md"])

    def test_ignore_case_is_read_for_each_check(self):
        self.commit(".CODEX/config.toml")

        @g.per_command
        def command() -> list[bool]:
            first = g.tracked(self.repo, ".codex")
            git(self.repo, "config", "core.ignoreCase", "true")
            return [first, g.tracked(self.repo, ".codex")]

        self.assertEqual(command(), [False, True])

    def test_a_broken_head_is_an_error(self):
        self.commit("README.md")
        self.remove_tree("HEAD^{tree}")
        with self.assertRaises(g.GitError):
            g.tracked(self.repo, "GEMINI.md")


class TrackedEdgeTest(TrackedRepoTest):
    def setUp(self) -> None:
        super().setUp()
        self.commit("GEMINI.md", ".codex/config.toml", "other/deep/file")

    def test_pathspec_settings_from_the_environment_are_dropped(self):
        # Names a glob or a case-insensitive pathspec would match, the first
        # in the index and the second in HEAD alone.
        self.commit("aXb.md", ".CLAUDE/settings.local.json")
        git(self.repo, "rm", "-q", "--cached", ".CLAUDE/settings.local.json")
        asked = ["GEMINI.md", ".codex/", "a*b.md", ".claude"]
        for name in g.PATHSPEC_ENV:
            with self.subTest(name=name), mock.patch.dict(os.environ, {name: "1"}):
                self.assertEqual(
                    g.tracked_among(self.repo, asked), {"GEMINI.md", ".codex/"}
                )
                self.assertFalse(g.tracked(self.repo, "a*b.md"))
                self.assertFalse(g.tracked(self.repo, ".codex/CONFIG.toml"))

    def test_head_is_read_only_along_the_names(self):
        # As in a partial clone without the trees nobody asked for.
        self.commit("other/deep/settings.json", "other/more/file")
        git(self.repo, "rm", "-q", "--cached", "GEMINI.md", "other/deep/settings.json")
        self.remove_tree("HEAD:other/more")
        found = g.tracked_among(
            self.repo,
            ["GEMINI.md", "other/deep/settings.json", ".claude/settings.local.json"],
        )
        self.assertEqual(found, {"GEMINI.md", "other/deep/settings.json"})

    def test_a_sparse_index_stays_sparse(self):
        git(self.repo, "sparse-checkout", "set", "--cone", "--sparse-index", ".codex")
        self.remove_tree("HEAD:other")
        # A path in the cone is answered without expanding the index; Git
        # expands it for any other path, as it did for one asked alone.
        self.assertTrue(g.tracked(self.repo, ".codex/config.toml"))

    def test_paths_as_written(self):
        self.assertEqual(
            g.tracked_among(self.repo, ["./GEMINI.md", ".codex//", "nothing"]),
            {"./GEMINI.md", ".codex//"},
        )
        self.assertTrue(g.tracked(os.path.join(self.repo, "other"), "deep"))


class IgnoredTest(GitRepoTest):
    def setUp(self) -> None:
        super().setUp()
        write(os.path.join(self.repo, ".gitignore"), "/GEMINI.md\n/.codex/\n")

    def test_names_and_directories(self):
        os.makedirs(os.path.join(self.repo, ".codex"))
        found = g.ignored_among(
            self.repo, ["GEMINI.md", ".codex/", ".claude/settings.local.json"]
        )
        self.assertEqual(found, {"GEMINI.md", ".codex/"})
        self.assertEqual(
            g.ignored_among(self.repo, [".claude/settings.local.json"]), set()
        )

    def test_a_path_git_cannot_check_is_asked_alone(self):
        os.symlink(self.work, os.path.join(self.repo, "link"))
        self.assertEqual(
            g.ignored_among(self.repo, ["link/x", "GEMINI.md"]), {"GEMINI.md"}
        )


class PerCommandTest(GitRepoTest):
    def test_lookups_are_answered_once_per_command(self):
        repo = self.repo
        git(repo, "remote", "add", "origin", "https://example.invalid/a.git")

        @g.per_command
        def command() -> list:
            first = g.remotes(repo)
            first.append("changed by a caller")
            return [
                g.toplevel(repo),
                g.toplevel(repo),
                g.remotes(repo),
                g.remotes(repo),
            ]

        with mock.patch.object(g, "run", wraps=g.run) as run:
            self.assertEqual(command(), [repo, repo, ["origin"], ["origin"]])
            self.assertEqual(run.call_count, 2)
            # A new command, or none, asks again.
            command()
            self.assertEqual(run.call_count, 4)
            g.toplevel(repo)
            g.toplevel(repo)
            self.assertEqual(run.call_count, 6)


class FreshAnswersTest(GitRepoTest):
    def test_a_lock_asks_again(self):
        from oss_sidecar import ownership

        repo = self.repo

        @g.per_command
        def command() -> None:
            g.remotes(repo)
            g.remotes(repo)
            with ownership.lock(g.common_dir(repo)):
                g.remotes(repo)
                g.remotes(repo)

        with mock.patch.object(g, "run", wraps=g.run) as run:
            command()
        self.assertEqual(
            [c.args[0][0] for c in run.call_args_list],
            ["remote", "rev-parse", "remote"],
        )
