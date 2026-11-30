import os
from unittest import mock

from helpers import RepoTestCase, git, write

from oss_sidecar import git as g


class TrackedTest(RepoTestCase):
    def setUp(self) -> None:
        super().setUp()
        self.repo = os.path.join(self.work, "repo")
        os.makedirs(self.repo)
        git(self.repo, "init", "-q")
        git(self.repo, "config", "core.ignoreCase", "false")

    def commit(self, *paths: str) -> None:
        for path in paths:
            write(os.path.join(self.repo, path), "x\n")
        git(self.repo, "add", "-A")
        git(self.repo, "commit", "-q", "-m", "c")

    def test_index_without_head(self):
        write(os.path.join(self.repo, ".codex", "config.toml"), "x\n")
        git(self.repo, "add", "-A")
        self.assertEqual(g.tracked_among(self.repo, [".codex", "GEMINI.md"]), {".codex"})

    def test_head_without_index(self):
        self.commit("GEMINI.md", "README.md")
        git(self.repo, "rm", "-q", "--cached", "GEMINI.md")
        self.assertTrue(g.tracked(self.repo, "GEMINI.md"))
        self.assertFalse(g.tracked(self.repo, "GEMINI"))

    def test_a_directory_with_or_without_a_slash(self):
        self.commit(".claude/settings.local.json")
        self.assertEqual(g.tracked_among(self.repo, [".claude/", ".clau", ".claude/settings.local.json"]), {".claude/", ".claude/settings.local.json"})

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
        self.assertEqual(g.tracked_among(self.repo, [".claude/settings.local.json", ".codex"]), {".claude/settings.local.json"})
        git(self.repo, "commit", "-q", "-m", "c")
        git(self.repo, "rm", "-q", "--cached", "-r", ".claude")
        self.assertTrue(g.tracked(self.repo, ".claude/settings.local.json"))

    def test_a_broken_head_is_an_error(self):
        self.commit("README.md")
        tree = git(self.repo, "rev-parse", "HEAD^{tree}")
        os.remove(os.path.join(self.repo, ".git", "objects", tree[:2], tree[2:]))
        with self.assertRaises(g.GitError):
            g.tracked(self.repo, "GEMINI.md")


class TrackedEdgeTest(RepoTestCase):
    def setUp(self) -> None:
        super().setUp()
        self.repo = os.path.join(self.work, "repo")
        os.makedirs(self.repo)
        git(self.repo, "init", "-q")
        git(self.repo, "config", "core.ignoreCase", "false")
        for path in ("GEMINI.md", ".codex/config.toml", "other/deep/file"):
            write(os.path.join(self.repo, path), "x\n")
        git(self.repo, "add", "-A")
        git(self.repo, "commit", "-q", "-m", "c")

    def test_pathspec_settings_from_the_environment_are_dropped(self):
        for name in g.PATHSPEC_ENV:
            with self.subTest(name=name), mock.patch.dict(os.environ, {name: "1"}):
                self.assertEqual(g.tracked_among(self.repo, ["GEMINI.md", ".codex/"]), {"GEMINI.md", ".codex/"})

    def test_head_is_read_only_along_the_names(self):
        # As in a partial clone without the trees nobody asked for.
        git(self.repo, "rm", "-q", "--cached", "GEMINI.md")
        tree = git(self.repo, "rev-parse", "HEAD:other")
        os.remove(os.path.join(self.repo, ".git", "objects", tree[:2], tree[2:]))
        self.assertEqual(g.tracked_among(self.repo, ["GEMINI.md", ".claude/settings.local.json"]), {"GEMINI.md"})

    def test_paths_as_written(self):
        self.assertEqual(g.tracked_among(self.repo, ["./GEMINI.md", ".codex//", "nothing"]), {"./GEMINI.md", ".codex//"})
        self.assertTrue(g.tracked(os.path.join(self.repo, "other"), "deep"))


class IgnoredTest(RepoTestCase):
    def setUp(self) -> None:
        super().setUp()
        self.repo = os.path.join(self.work, "repo")
        os.makedirs(self.repo)
        git(self.repo, "init", "-q")
        write(os.path.join(self.repo, ".gitignore"), "/GEMINI.md\n/.codex/\n")

    def test_names_and_directories(self):
        os.makedirs(os.path.join(self.repo, ".codex"))
        found = g.ignored_among(self.repo, ["GEMINI.md", ".codex/", ".claude/settings.local.json"])
        self.assertEqual(found, {"GEMINI.md", ".codex/"})
        self.assertEqual(g.ignored_among(self.repo, [".claude/settings.local.json"]), set())

    def test_a_path_git_cannot_check_is_asked_alone(self):
        os.symlink(self.work, os.path.join(self.repo, "link"))
        self.assertEqual(g.ignored_among(self.repo, ["link/x", "GEMINI.md"]), {"GEMINI.md"})
