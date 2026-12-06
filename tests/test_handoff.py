import json
import os
import shutil

from helpers import (
    MANIFEST,
    RepoTestCase,
    found,
    git,
    run_cli,
    sh,
    write,
    write_executable,
)
from helpers import handoff_note as note

from oss_sidecar import link
from oss_sidecar.manifest import MANIFEST_PATH, heading_title
from oss_sidecar import git as gitmod
from oss_sidecar.modules import handoff
from oss_sidecar.report import Report

SECTIONS = ["Next", "Dropped", "Done"]
HANDOFF_MANIFEST = MANIFEST + f"\n[handoff]\nsections = {json.dumps(SECTIONS)}\n"


class NoteTestCase(RepoTestCase):
    store: str

    def write_note(self, ref: str, text: str) -> str:
        path = handoff.note_path(self.store, ref)
        write(path, text)
        return path


class HandoffTestCase(NoteTestCase):
    def setUp(self):
        super().setUp()
        self.checkout, self.store = self.make_linked(HANDOFF_MANIFEST)
        self.head = git(self.checkout, "rev-parse", "HEAD")

    def main(self, *argv, cwd=None):
        return run_cli(cwd or self.checkout, *argv)


class CheckTest(HandoffTestCase):
    def test_a_fresh_note(self):
        path = self.write_note("refs/heads/main", note("refs/heads/main", self.head))
        code, out, _ = self.main("handoff", "check")
        self.assertEqual(code, 0)
        self.assertEqual(out.split(), ["fresh", path])

    def test_a_stale_note(self):
        path = self.write_note("refs/heads/main", note("refs/heads/main", "a" * 40))
        code, out, _ = self.main("handoff", "check")
        self.assertEqual(code, 1)
        self.assertTrue(out.startswith("stale"), out)
        self.assertIn(
            f"{path}: written for refs/heads/main at {'a' * 40}; the worktree is on refs/heads/main at {self.head}",
            out,
        )

    def test_a_missing_note(self):
        code, out, _ = self.main("handoff", "check")
        self.assertEqual(code, 1)
        self.assertIn(
            f"missing  {handoff.note_path(self.store, 'refs/heads/main')}: no note for refs/heads/main",
            out,
        )

    def test_an_unborn_branch(self):
        git(self.checkout, "switch", "-q", "--orphan", "fresh")
        path = self.write_note("refs/heads/fresh", note("refs/heads/fresh", "unborn"))
        code, out, _ = self.main("handoff", "check")
        self.assertEqual(code, 0)
        self.assertIn(
            f"unknown  {path}: the note and refs/heads/fresh are both unborn", out
        )

    def test_a_detached_head(self):
        git(self.checkout, "switch", "-q", "--detach")
        code, out, _ = self.main("handoff", "check")
        self.assertEqual(code, 0)
        self.assertTrue(out.startswith("detached"), out)

    def test_an_unreadable_note(self):
        os.makedirs(handoff.note_path(self.store, "refs/heads/main"))
        code, out, _ = self.main("handoff", "check")
        self.assertEqual(code, 2)
        self.assertTrue(out.startswith("unreadable"), out)

    def test_a_head_with_no_readable_commit(self):
        git(self.checkout, "switch", "-q", "-c", "broken")
        self.write_note("refs/heads/broken", note("refs/heads/broken", "unborn"))
        write(
            os.path.join(self.checkout, ".git", "refs", "heads", "broken"),
            "1" * 40 + "\n",
        )
        code, out, _ = self.main("handoff", "check")
        self.assertEqual(code, 2)
        self.assertEqual(
            out.split(maxsplit=1),
            ["no-head", f"{self.checkout}: HEAD names no readable commit\n"],
        )
        self.assertEqual(
            handoff.verdict(
                handoff.note_path(self.store, "refs/heads/broken"),
                "refs/heads/broken",
                self.checkout,
            ),
            handoff.UNKNOWN,
        )

    def test_another_branchs_header_is_stale_without_head(self):
        git(self.checkout, "switch", "-q", "-c", "broken")
        path = self.write_note("refs/heads/broken", note("refs/heads/other", self.head))
        write(
            os.path.join(self.checkout, ".git", "refs", "heads", "broken"),
            "1" * 40 + "\n",
        )
        code, out, _ = self.main("handoff", "check")
        self.assertEqual(code, 1)
        self.assertIn(
            f"stale  {path}: written for refs/heads/other at {self.head}; the worktree is on refs/heads/broken at (unreadable)",
            out,
        )
        self.assertEqual(
            handoff.verdict(path, "refs/heads/broken", self.checkout), handoff.STALE
        )

    def test_a_header_line_too_long(self):
        path = self.write_note(
            "refs/heads/main",
            "branch: refs/heads/"
            + "a" * handoff.HEADER_LINE_MAX
            + f"\nhead: {self.head}\n",
        )
        self.assertEqual(handoff.read_header(path), {})

    def test_the_sidecar_has_no_worktree_to_compare(self):
        code, _, err = self.main("handoff", "check", cwd=self.store)
        self.assertEqual(code, 2)
        self.assertIn("run it in a linked checkout", err)

    def test_a_link_that_fails_its_check(self):
        git(
            self.checkout,
            "remote",
            "set-url",
            "origin",
            "https://github.com/example/other.git",
        )
        code, _, err = self.main("handoff", "check")
        self.assertEqual(code, 2)
        self.assertIn("the link does not check out", err)

    def test_no_handoff_table(self):
        write(os.path.join(self.store, ".sidecar", "manifest.toml"), MANIFEST)
        code, _, err = self.main("handoff", "check")
        self.assertEqual(code, 2)
        self.assertIn("no [handoff] table", err)

    def test_an_invalid_handoff_table(self):
        write(
            os.path.join(self.store, ".sidecar", "manifest.toml"),
            MANIFEST + '[handoff]\nsections = ["a"]\n',
        )
        code, _, err = self.main("handoff", "lint", cwd=self.store)
        self.assertEqual(code, 2)
        self.assertIn("[handoff] sections must be three", err)

    def test_a_newer_manifest(self):
        write(
            os.path.join(self.store, ".sidecar", "manifest.toml"),
            HANDOFF_MANIFEST.replace("version = 1", "version = 2"),
        )
        code, _, err = self.main("handoff", "check")
        self.assertEqual(code, 2)
        self.assertIn("upgrade oss-sidecar", err)


class LintTest(NoteTestCase):
    head = "a" * 40

    def setUp(self):
        super().setUp()
        self.store = self.tmp

    def lint(
        self, text: str, ref: str = "refs/heads/main", max_lines: int | None = None
    ) -> Report:
        report = Report()
        handoff.lint(self.write_note(ref, text), SECTIONS, report, max_lines)
        return report

    def test_a_clean_note(self):
        body = "## Next\n\n- **a**\n\n## Dropped\n\n```\n## not a section\n```\n\n## Done\n"
        report = self.lint(note("refs/heads/main", self.head, body))
        self.assertEqual([s for s, _ in report.lines], ["ok"])
        self.assertFalse(report.attention)

    def test_an_unborn_head_and_crlf(self):
        report = self.lint(note("refs/heads/main", "unborn").replace("\n", "\r\n"))
        self.assertEqual([s for s, _ in report.lines], ["ok"], report.lines)

    def test_the_header_form(self):
        report = self.lint("branch: main\nHead: x\n\n## Next\n")
        self.assertEqual(
            [m.split(": ", 1)[1] for m in found(report, "header")],
            [
                "line 2 must be `head: ...`",
                "line 1: 'main' is not a full branch ref, refs/heads/...",
            ],
        )
        report = self.lint(note("refs/heads/main", "abc"))
        self.assertEqual(len(found(report, "header")), 1)
        report = self.lint(note("refs/heads/a..b", self.head))
        self.assertEqual(len(found(report, "header")), 1)

    def test_the_name_follows_the_branch(self):
        report = self.lint(note("refs/heads/feature/login", self.head))
        self.assertEqual(
            found(report, "name"),
            [
                f"{handoff.note_path(self.store, 'refs/heads/main')}: the note of refs/heads/feature/login is feature%2Flogin.md"
            ],
        )

    def test_sections(self):
        body = "## Next\n\n## Other\n\n## Next\n"
        messages = [
            m.split(": ", 1)[1]
            for m in found(
                self.lint(note("refs/heads/main", self.head, body)), "section"
            )
        ]
        self.assertEqual(
            messages,
            [
                "line 6: section 'Other' is not one of 'Next', 'Dropped', 'Done'",
                "line 8: section 'Next' again",
            ],
        )

    def test_text_before_the_first_section(self):
        report = self.lint(note("refs/heads/main", self.head, "# Title\n\n## Next\n"))
        self.assertEqual(
            [m.split(": ", 1)[1] for m in found(report, "outside")],
            ["line 4: text before the first section"],
        )

    def test_section_length(self):
        fits = note(
            "refs/heads/main", self.head, "## Next\n" + "- x\n" * 3 + "\n\n## Done\n"
        )
        self.assertEqual(found(self.lint(fits, max_lines=3), "too-long"), [])
        over = note("refs/heads/main", self.head, "## Next\n" + "- x\n" * 4)
        messages = found(self.lint(over, max_lines=3), "too-long")
        self.assertEqual(
            [m.split(": ", 1)[1] for m in messages],
            ["line 4: section 'Next' has 4 lines; at most 3"],
        )

    def test_no_section_length_without_a_limit(self):
        report = self.lint(
            note("refs/heads/main", self.head, "## Next\n" + "- x\n" * 1000)
        )
        self.assertEqual(found(report, "too-long"), [])
        self.assertEqual(len(found(report, "ok")), 1)

    def test_a_nul_in_the_branch(self):
        report = self.lint(note("refs/heads/main\0", self.head))
        self.assertEqual(len(found(report, "header")), 1)

    def test_closing_hashes_alone_make_an_empty_heading(self):
        report = Report()
        path = self.write_note(
            "refs/heads/main", note("refs/heads/main", self.head, "## ###\n")
        )
        handoff.lint(path, ["###", "b", "c"], report)
        self.assertEqual(
            [m.split(": ", 1)[1] for m in found(report, "section")],
            ["line 4: section '' is not one of '###', 'b', 'c'"],
        )

    def test_heading_titles_as_commonmark_reads_them(self):
        # Checked against markdown-it-py 3.0.0 in CommonMark mode.
        cases = {
            "###": "",
            "### ###": "###",
            "Issue #": "Issue",
            "C#": "C#",
            "a ##  ": "a",
            " Next": "Next",
        }
        for text, title in cases.items():
            with self.subTest(text=text):
                self.assertEqual(heading_title(text), title)

    def test_an_unclosed_fence(self):
        report = self.lint(
            note("refs/heads/main", self.head, "## Next\n\n````\n## Other\n```\n")
        )
        self.assertEqual(
            [m.split(": ", 1)[1] for m in found(report, "fence")],
            ["line 6: a fence never closed, so the rest is not read for sections"],
        )
        self.assertEqual(found(report, "section"), [])

    def test_only_spaces_and_tabs_are_blank(self):
        over = "## Next\n" + "- x\n" * 3 + "\u00a0\n"
        self.assertEqual(
            len(
                found(
                    self.lint(note("refs/heads/main", self.head, over), max_lines=3),
                    "too-long",
                )
            ),
            1,
        )

    def test_not_utf8(self):
        path = handoff.note_path(self.store, "refs/heads/main")
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "wb") as f:
            f.write(b"branch: refs/heads/main\nhead: unborn\n\xff\n")
        report = Report()
        handoff.lint(path, SECTIONS, report)
        self.assertEqual(len(found(report, "invalid")), 1)


class LintCliTest(HandoffTestCase):
    def test_the_command_lints_every_note(self):
        self.write_note("refs/heads/main", note("refs/heads/main", self.head))
        bad = self.write_note(
            "refs/heads/topic", note("refs/heads/topic", self.head, "## Later\n")
        )
        write(os.path.join(self.store, handoff.DIR, "README.txt"), "not a note\n")
        code, out, _ = self.main("handoff", "lint", cwd=self.store)
        self.assertEqual(code, 1)
        self.assertEqual(
            [line.split()[0] for line in out.splitlines()], ["ok", "section"]
        )
        self.assertIn(bad, out)
        self.assertEqual(self.main("handoff", "lint")[0], 1)  # from the checkout too

    def test_the_limit_comes_from_the_manifest(self):
        body = "## Next\n" + "- x\n" * 3 + "\n## Later\n"
        path = self.write_note(
            "refs/heads/main", note("refs/heads/main", self.head, body)
        )
        manifest = os.path.join(self.store, MANIFEST_PATH)
        for limit, kinds in (
            (None, ["section"]),
            (3, ["section"]),
            (2, ["too-long", "section"]),
        ):
            with self.subTest(limit=limit):
                write(
                    manifest,
                    HANDOFF_MANIFEST
                    + (f"max_section_lines = {limit}\n" if limit else ""),
                )
                code, out, _ = self.main("handoff", "lint", cwd=self.store)
                self.assertEqual(code, 1)
                self.assertEqual([line.split()[0] for line in out.splitlines()], kinds)
                self.assertIn(path, out)
                if "too-long" in kinds:
                    self.assertEqual(self.main("handoff", "lint")[:2], (code, out))

    def test_no_limit_by_default(self):
        self.write_note(
            "refs/heads/main",
            note("refs/heads/main", self.head, "## Next\n" + "- x\n" * 41),
        )
        code, out, _ = self.main("handoff", "lint", cwd=self.store)
        self.assertEqual(
            (code, [line.split()[0] for line in out.splitlines()]), (0, ["ok"])
        )

    def test_an_invalid_limit_turns_handoff_off(self):
        write(
            os.path.join(self.store, MANIFEST_PATH),
            HANDOFF_MANIFEST + "max_section_lines = 0\n",
        )
        code, _, err = self.main("handoff", "lint", cwd=self.store)
        self.assertNotEqual(code, 0)
        self.assertIn("max_section_lines must be a positive integer", err)

    def test_no_notes(self):
        code, out, _ = self.main("handoff", "lint", cwd=self.store)
        self.assertEqual(code, 0)
        self.assertTrue(out.startswith("none"), out)


class UnmatchedTest(HandoffTestCase):
    def setUp(self):
        super().setUp()
        exe = os.path.join(self.tmp, "bin", "sidecar")
        write_executable(exe, "#!/bin/sh\n")
        self.register_guard(exe)

    def unmatched(self, *, exit_codes: tuple[int, ...] = (0, 1)) -> list[str]:
        code, out, err = self.main("doctor")
        self.assertIn(code, exit_codes, out + err)
        return [
            line.split(maxsplit=1)[1]
            for line in out.splitlines()
            if line.startswith("unmatched ")
        ]

    def make_unborn_worktree(self) -> str:
        fresh = os.path.join(self.work, "fresh")
        git(self.checkout, "worktree", "add", "-q", "--detach", fresh)
        git(
            fresh, "switch", "-q", "--orphan", "fresh"
        )  # worktree add --orphan needs Git 2.42
        return fresh

    def test_notes_of_the_clones_branches(self):
        self.write_note("refs/heads/main", note("refs/heads/main", self.head))
        git(self.checkout, "branch", "local")
        self.write_note("refs/heads/local", note("refs/heads/local", self.head))
        git(self.checkout, "update-ref", "refs/remotes/origin/feature/x", self.head)
        self.write_note("refs/heads/feature/x", note("refs/heads/feature/x", self.head))
        self.make_unborn_worktree()
        link.run(
            None, self.store, interactive=False
        )  # the new worktree's connection items
        self.write_note("refs/heads/fresh", note("refs/heads/fresh", "unborn"))
        git(self.checkout, "branch", "alpha\u2028beta")
        self.write_note(
            "refs/heads/alpha\u2028beta", note("refs/heads/alpha\u2028beta", self.head)
        )
        self.assertEqual(self.unmatched(exit_codes=(0,)), [])

    def test_a_removed_worktrees_branch_is_gone(self):
        fresh = self.make_unborn_worktree()
        path = self.write_note("refs/heads/fresh", note("refs/heads/fresh", "unborn"))
        shutil.rmtree(fresh)
        self.assertEqual([m.split(":", 1)[0] for m in self.unmatched()], [path])

    def test_other_notes_are_listed_with_their_header(self):
        gone = self.write_note("refs/heads/gone", note("refs/heads/gone", self.head))
        bare = handoff.note_path(self.store, "refs/heads/bare")
        write(bare, "no header\n")
        messages = self.unmatched(exit_codes=(1,))
        self.assertEqual(len(messages), 2)
        self.assertTrue(
            messages[0].startswith(
                f"{bare}: no branch of this clone has this note, and it names no branch."
            ),
            messages,
        )
        self.assertTrue(
            messages[1].startswith(
                f"{gone}: no branch of this clone has this note, and its header names refs/heads/gone."
            ),
            messages,
        )

    def test_a_remotes_head_names_no_branch(self):
        git(self.checkout, "update-ref", "refs/remotes/origin/main", self.head)
        git(
            self.checkout,
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/main",
        )
        path = self.write_note("refs/heads/HEAD", note("refs/heads/HEAD", self.head))
        self.assertEqual([m.split(":", 1)[0] for m in self.unmatched()], [path])

    def test_an_unreadable_handoff_directory(self):
        if os.geteuid() == 0:
            self.skipTest("root reads any directory")
        self.write_note("refs/heads/main", note("refs/heads/main", self.head))
        directory = os.path.join(self.store, handoff.DIR)
        os.chmod(directory, 0)
        self.addCleanup(os.chmod, directory, 0o755)
        code, out, _ = self.main("doctor")
        self.assertEqual(code, 2)
        self.assertIn(f"unreadable  {directory}/: ", out)
        self.assertIn(
            f"ok          {os.path.join(self.checkout, 'GEMINI.md')}", out
        )  # the rest still checked

    def test_no_handoff_table_no_check(self):
        self.write_note("refs/heads/gone", note("refs/heads/gone", self.head))
        write(os.path.join(self.store, ".sidecar", "manifest.toml"), MANIFEST)
        self.assertEqual(self.unmatched(), [])


class RemoteBranchesTest(RepoTestCase):
    def test_refspecs_map_back(self):
        repo = self.make_checkout()
        head = git(repo, "rev-parse", "HEAD")
        for refspec in (
            "+refs/heads/*:refs/remotes/mirror/heads/*",
            "refs/heads/release:refs/keep/release",
            "refs/pull/*:refs/remotes/origin/pr/*",
            "^refs/heads/skip/*",
            "+refs/*:refs/cache/*",
            "refs/heads/short:remotes/vendor/s",
            "short2:refs/keep/short2",
            "heads/h3:refs/keep/h3",
            "HEAD:refs/keep/head",
        ):
            git(repo, "config", "--add", "remote.origin.fetch", refspec)
        git(repo, "remote", "add", "other", "https://example.invalid/other.git")
        refs = (
            "refs/remotes/origin/a/b",
            "refs/remotes/mirror/heads/c",
            "refs/keep/release",
            "refs/remotes/origin/pr/1",
            "refs/remotes/origin/skip/2",
            "refs/remotes/other/d",
            "refs/cache/heads/wide",
            "refs/cache/tags/v1",
            "refs/remotes/vendor/s",
            "refs/remotes/other/skip/3",
            "refs/keep/short2",
            "refs/keep/h3",
            "refs/keep/head",
        )
        updates = "".join(f"create {ref} {head}\n" for ref in refs)
        sh(["git", "update-ref", "--stdin"], repo, input=updates.encode())
        git(repo, "symbolic-ref", "refs/remotes/origin/HEAD", "refs/remotes/origin/a/b")
        self.assertEqual(
            gitmod.branch_refs(repo, gitmod.worktrees(repo)),
            {
                "refs/heads/main",
                "refs/heads/a/b",
                "refs/heads/pr/1",
                "refs/heads/c",
                "refs/heads/release",
                "refs/heads/wide",
                "refs/heads/short",
                "refs/heads/d",
                "refs/heads/skip/3",
                "refs/heads/short2",
                "refs/heads/h3",
            },
        )
