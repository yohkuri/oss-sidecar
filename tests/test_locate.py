import os
import shutil
import unittest
from unittest import mock

from helpers import RepoTestCase, git, run_cli, write_executable

from oss_sidecar import link, locate, where
from oss_sidecar import manifest as mf
from oss_sidecar.report import Report


class LocateTest(RepoTestCase):
    def setUp(self):
        super().setUp()
        self.store = self.make_sidecar()
        self.ghq_root = os.path.join(self.tmp, "ghq")

    def fake_ghq(self, listed):
        exe = os.path.join(self.tmp, "bin", "ghq")
        lines = "\\n".join(listed)
        write_executable(
            exe,
            f'#!/bin/sh\ncase "$1" in root) echo "{self.ghq_root}";; list) printf "{lines}\\n";; esac\n',
        )
        real_which = shutil.which
        patcher = mock.patch(
            "oss_sidecar.locate.shutil.which",
            side_effect=lambda n, *a, **k: (
                exe if n == "ghq" else real_which(n, *a, **k)
            ),
        )
        self.enterContext(patcher)

    def clone_under_ghq(self, url="https://github.com/example/foo.git"):
        path = os.path.join(self.ghq_root, "github.com", "example", "foo")
        os.makedirs(path)
        git(path, "init", "-q")
        git(path, "remote", "add", "origin", url)
        return path

    def find(self):
        report = Report()
        return locate.matching(self.store, mf.load(self.store), report), report

    def test_without_ghq_it_says_so(self):
        checkout = self.make_checkout()
        found, report = self.find()
        self.assertEqual(found, [checkout])
        self.assertIn("ghq is not installed", report.lines[0][1])

    def test_finds_a_clone_under_a_ghq_root(self):
        clone = self.clone_under_ghq()
        self.fake_ghq([clone])
        found, report = self.find()
        self.assertEqual(found, [clone])
        self.assertEqual(report.lines, [])

    def test_a_clone_found_twice_counts_once(self):
        clone = self.clone_under_ghq()
        # beside the clone, under the ghq root
        self.store = self.make_sidecar(parent=os.path.dirname(clone))
        self.fake_ghq([clone, self.store])
        found, _ = self.find()
        self.assertEqual(found, [clone])

    def test_several_candidates_need_a_path(self):
        self.make_checkout()
        clone = self.clone_under_ghq("git@github.com:example/foo.git")
        self.fake_ghq([clone])
        found, _ = self.find()
        self.assertEqual(len(found), 2)
        with self.assertRaises(locate.NotFound):
            link.run(None, self.store, interactive=False)

    def test_candidates_that_do_not_match_are_dropped(self):
        clone = self.clone_under_ghq("https://github.com/example/other.git")
        self.fake_ghq([clone])
        found, _ = self.find()
        self.assertEqual(found, [])

    def test_where(self):
        checkout = self.make_checkout()
        link.run(None, self.store, interactive=False)
        sub = os.path.join(checkout, "sub")
        os.makedirs(sub)
        self.assertEqual(where.store(sub), self.store)
        self.assertEqual(where.store(self.store), self.store)
        self.assertEqual(where.public(sub, None), checkout)
        self.assertEqual(where.public(self.store, None), checkout)
        self.assertEqual(where.public(self.store, sub), checkout)
        with self.assertRaises(locate.NotFound):
            where.store(self.home)

    def test_where_on_the_command_line(self):
        checkout = self.make_checkout()
        link.run(None, self.store, interactive=False)
        self.assertEqual(
            run_cli(checkout, "where", "store"), (0, self.store + "\n", "")
        )
        self.assertEqual(
            run_cli(self.store, "where", "public", checkout), (0, checkout + "\n", "")
        )
        with self.assertRaises(SystemExit) as cm:
            run_cli(checkout, "where", "store", checkout)
        self.assertEqual(cm.exception.code, 2)

    def test_where_store_checks_the_link(self):
        checkout = self.make_checkout()
        link.run(None, self.store, interactive=False)
        os.rename(self.store, self.store + "-moved")
        with self.assertRaises(locate.NotFound):
            where.store(checkout)

    def test_where_public_in_any_checkout_prints_its_root(self):
        other = self.make_checkout("other", remote=None)
        self.assertEqual(where.public(other, None), other)

    def test_where_refuses_old_git(self):
        checkout = self.make_checkout()
        with (
            mock.patch("oss_sidecar.git.version", return_value=(2, 44, 1)),
            self.assertRaises(Exception) as cm,
        ):
            where.store(checkout)
        self.assertIn("2.45", str(cm.exception))

    def test_search_notes_are_shown_once_when_asking(self):
        checkout = self.make_checkout("elsewhere")
        report = Report()
        with (
            mock.patch("builtins.input", return_value=checkout),
            mock.patch("sys.stderr"),
        ):
            found = locate.find_checkout(
                self.store, mf.load(self.store), report, interactive=True
            )
        self.assertEqual(found, checkout)
        self.assertEqual(report.lines, [])

    def test_a_failed_search_keeps_the_ghq_note(self):
        with self.assertRaises(locate.NotFound) as cm:
            link.run(None, self.store, interactive=False)
        self.assertIn("ghq is not installed", str(cm.exception))


if __name__ == "__main__":
    unittest.main()
