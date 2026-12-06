import json
import os
import unittest
from unittest import mock

from helpers import (
    MANIFEST,
    TRANSLATIONS_SECTION,
    RepoTestCase,
    found,
    git,
    present,
    read,
    run_cli,
    write,
)
from helpers import TRANSLATION_SETTINGS as SETTINGS

from oss_sidecar import markdown
from oss_sidecar.modules import translations as tr
from oss_sidecar.ownership import sha256

TR_MANIFEST = MANIFEST + TRANSLATIONS_SECTION
DOC = "# Title\n\nText.\n\n```sh\necho hi\n```\n\n## Part\n"
DOC_JA = "# タイトル\n\n本文。\n\n```sh\necho hi\n```\n\n## 部\n"


def digest(text: str) -> str:
    return sha256(text.encode())


class OutlineTest(unittest.TestCase):
    def mismatch(self, a: str, b: str) -> str | None:
        return markdown.structure_mismatch(a.encode(), b.encode())

    def test_matching_structure(self):
        self.assertIsNone(self.mismatch(DOC, DOC_JA))

    def test_heading_levels(self):
        self.assertIn(
            "level 2 heading", present(self.mismatch("# a\n## b\n", "# a\n### b\n"))
        )
        self.assertIn(
            "lacks a level 2 heading", present(self.mismatch("# a\n## b\n", "# a\n"))
        )
        self.assertIn(
            "beyond the source's", present(self.mismatch("# a\n", "# a\n# b\n"))
        )

    def test_what_is_no_heading(self):
        self.assertIsNone(
            self.mismatch(
                "# a\n", "# a\n#hashtag\n    # indented code\n####### seven\n"
            )
        )

    def test_fenced_blocks_byte_for_byte(self):
        self.assertIn(
            "fenced block",
            present(self.mismatch("```\nx # one\n```\n", "```\nx # 一\n```\n")),
        )
        self.assertIsNone(
            self.mismatch("~~~\n# not a heading\n~~~\n", "~~~\n# not a heading\n~~~\n")
        )

    def test_a_fence_left_open_runs_to_the_end(self):
        self.assertIsNone(self.mismatch("```\n# a\n", "```\n# a\n"))
        self.assertIsNotNone(self.mismatch("```\n# a\n", "```\n# b\n"))

    def test_line_endings_count_in_fenced_blocks(self):
        self.assertIsNotNone(self.mismatch("```\nx\n```\n", "```\nx\n```"))
        self.assertIsNotNone(self.mismatch("```\nx\n```\n", "```\r\nx\r\n```\r\n"))

    def test_cr_alone_ends_a_line(self):
        self.assertIn(
            "lacks a level 2 heading", present(self.mismatch("# a\r## b\r", "# a\r"))
        )

    def test_a_backtick_in_the_info_string_opens_nothing(self):
        self.assertIsNone(self.mismatch("``` a`b\n# x\n", "``` a`b\n# y\n"))


class TranslationsTestCase(RepoTestCase):
    def setUp(self):
        super().setUp()
        self.checkout, self.store = self.make_linked(manifest=TR_MANIFEST)
        write(os.path.join(self.checkout, "docs", "guide.md"), DOC)
        git(self.checkout, "add", "-A")
        git(self.checkout, "commit", "-q", "-m", "docs")

    def main(self, *argv, cwd=None):
        return run_cli(cwd or self.checkout, "tr", *argv)

    def set_file(self, set_name: str, path: str) -> str:
        return tr.set_path(self.store, set_name, path)

    def translate(
        self, source: str = "docs/guide.md", text: str = DOC_JA, set_name: str = "main"
    ) -> str:
        target = self.set_file(
            set_name, tr.translation_name(source, SETTINGS["suffix"])
        )
        write(target, text)
        return target

    def record(self, source: str = "docs/guide.md", text: str | None = None):
        text = text if text is not None else read(os.path.join(self.checkout, source))
        return self.main("record", source, "--source-sha", digest(text))

    def states(self) -> dict[str, str]:
        cat = tr.catalog(self.checkout, self.store, SETTINGS)
        return {d.source: d.state for d in cat.docs}

    def guide(self, settings: dict) -> tr.Doc:
        cat = tr.catalog(self.checkout, self.store, settings)
        return next(d for d in cat.docs if d.source == "docs/guide.md")


class SettledDigestTest(RepoTestCase):
    def test_a_file_replaced_while_hashed(self):
        path = os.path.join(self.tmp, "a.md")
        write(path, "old\n")
        self.assertEqual(tr._settled_digest(self.tmp, "a.md"), digest("old\n"))
        real = tr.hashlib.file_digest

        def replace_then_hash(f, name):
            write(path + ".new", "new\n")
            os.replace(path + ".new", path)
            return real(f, name)

        with mock.patch.object(tr.hashlib, "file_digest", replace_then_hash):
            self.assertIsNone(tr._settled_digest(self.tmp, "a.md"))


class SourcesTest(TranslationsTestCase):
    def test_tracked_untracked_ignored_and_symlinks(self):
        write(os.path.join(self.checkout, "new.md"), "# new\n")
        write(os.path.join(self.checkout, ".gitignore"), "build/\n")
        write(os.path.join(self.checkout, "build", "out.md"), "# out\n")
        os.symlink("README.md", os.path.join(self.checkout, "link.md"))
        self.assertEqual(
            sorted(tr.sources(self.checkout)), ["README.md", "docs/guide.md", "new.md"]
        )

    def test_a_deleted_file_still_in_the_index(self):
        os.remove(os.path.join(self.checkout, "README.md"))
        self.assertNotIn("README.md", tr.sources(self.checkout))

    def test_inherited_pathspec_settings_do_not_apply(self):
        with mock.patch.dict(os.environ, {"GIT_LITERAL_PATHSPECS": "1"}):
            self.assertIn("docs/guide.md", tr.sources(self.checkout))

    def test_untranslated(self):
        write(
            os.path.join(self.store, ".untranslated"),
            "# why\n\n./README.md\n  docs/x.md \n",
        )
        self.assertEqual(tr.untranslated(self.store), {"README.md", "docs/x.md"})


class PlacementTest(TranslationsTestCase):
    def test_names(self):
        self.assertEqual(tr.translation_name("docs/a.md", "-ja"), "docs/a-ja.md")

    def test_meeting_another_translation_by_case(self):
        git(self.store, "config", "core.ignoreCase", "true")
        reasons = tr.unplaceable(self.store, ["A.md", "a.md", "b.md"], "-ja")
        self.assertEqual(sorted(reasons), ["A.md", "a.md"])
        git(self.store, "config", "core.ignoreCase", "false")
        self.assertEqual(tr.unplaceable(self.store, ["A.md", "a.md"], "-ja"), {})

    def test_a_directory_where_a_file_is(self):
        reasons = tr.unplaceable(
            self.store, ["x.md", "x-ja.md/y.md", ".record.json/z.md"], "-ja"
        )
        self.assertIn(
            "needs a directory x-ja.md/ where the translation of x.md is",
            reasons["x-ja.md/y.md"],
        )
        self.assertIn("where the record is", reasons[".record.json/z.md"])
        self.assertNotIn("x.md", reasons)

    def test_normalization_on_macos(self):
        import sys

        git(self.store, "config", "core.ignoreCase", "false")
        nfc, nfd = "caf\u00e9.md", "cafe\u0301.md"
        expected = [nfd, nfc] if sys.platform == "darwin" else []
        self.assertEqual(
            sorted(tr.unplaceable(self.store, [nfc, nfd], "-ja")), sorted(expected)
        )

    def test_a_name_too_long(self):
        long = "a" * 252 + ".md"
        self.assertIn("longer than", tr.unplaceable(self.store, [long], "-ja")[long])


class StatusTest(TranslationsTestCase):
    def test_missing_then_matching(self):
        code, out, _ = self.main("status")
        self.assertEqual(code, 1)
        self.assertIn(
            f"missing  docs/guide.md: no translation of source {digest(DOC)}; write {self.set_file('main', 'docs/guide-ja.md')}",
            out,
        )
        self.translate()
        self.assertEqual(self.record()[0], 0)
        write(os.path.join(self.store, ".untranslated"), "README.md\n")
        code, out, _ = self.main("status")
        self.assertEqual(code, 0, out)
        self.assertIn(
            f"matching  docs/guide.md: {self.set_file('main', 'docs/guide-ja.md')}", out
        )
        self.assertIn("excluded  README.md: listed in .untranslated", out)

    def test_stale_after_the_source_changes(self):
        self.translate()
        self.record()
        write(os.path.join(self.checkout, "docs", "guide.md"), DOC + "More.\n")
        self.assertEqual(self.states()["docs/guide.md"], tr.STALE)

    def test_modified_after_its_record(self):
        target = self.translate()
        self.record()
        write(target, DOC_JA + "追記。\n")
        self.assertEqual(self.states()["docs/guide.md"], tr.MODIFIED)
        _, out, _ = self.main("status", "docs/guide.md")
        self.assertIn("changed after its record", out)
        self.assertIn("sidecar tr record", out)

        git(self.checkout, "switch", "-q", "-c", "feature")
        _, out, _ = self.main("status", "docs/guide.md")
        self.assertIn("changed after its record", out)
        self.assertIn(f"(source {digest(DOC)})", out)
        self.assertNotIn("sidecar tr record", out)

    def test_another_lang_or_suffix_is_stale(self):
        target = self.translate()
        self.record()
        self.assertEqual(self.guide({"lang": "ja-JP", "suffix": "-ja"}).state, tr.STALE)
        doc = self.guide({"lang": "ja", "suffix": ".ja"})
        self.assertEqual((doc.state, doc.stale), (tr.STALE, target))

    def test_an_entry_whose_translation_is_gone_counts_for_nothing(self):
        target = self.translate()
        self.record()
        os.remove(target)
        self.assertEqual(self.states()["docs/guide.md"], tr.MISSING)

    def test_an_edited_own_translation_beside_a_match_elsewhere(self):
        self.translate()
        self.record()
        git(self.checkout, "switch", "-q", "-c", "feature")
        own = self.translate(set_name="feature")
        self.record()
        write(own, DOC_JA + "追記。\n")
        doc = self.guide(SETTINGS)
        self.assertEqual((doc.state, doc.found, doc.edited), (tr.MATCHING, "main", own))
        _, out, _ = self.main("status")
        self.assertNotIn("promotable  docs/guide.md", out)
        self.assertIn(
            f"modified  docs/guide.md: {own} changed after its record, so the translation in main applies",
            out,
        )
        _, out, _ = self.main("promote", "--dry-run")
        self.assertIn("differs from its record", out)

    def test_an_edited_own_translation_of_an_older_source(self):
        git(self.checkout, "switch", "-q", "-c", "feature")
        own = self.translate(set_name="feature")
        self.record()
        write(own, DOC_JA + "追記。\n")
        newer = DOC + "More.\n"
        write(os.path.join(self.checkout, "docs", "guide.md"), newer)
        self.translate(text=DOC_JA, set_name="main")
        tr.save_record(
            self.store,
            "main",
            tr.Record(
                "refs/heads/main",
                {
                    "docs/guide.md": {
                        "source_sha256": digest(newer),
                        "translation_sha256": digest(DOC_JA),
                        "lang": "ja",
                        "suffix": "-ja",
                    }
                },
            ),
        )
        doc = self.guide(SETTINGS)
        self.assertEqual((doc.state, doc.found, doc.edited), (tr.MATCHING, "main", own))
        _, out, _ = self.main("status")
        self.assertIn(
            f"modified  docs/guide.md: {own} changed after its record, so the translation in main applies",
            out,
        )

    def test_an_unreadable_source(self):
        path = os.path.join(self.checkout, "docs", "guide.md")
        os.chmod(path, 0)
        self.addCleanup(os.chmod, path, 0o644)
        self.assertEqual(self.states()["docs/guide.md"], tr.UNREADABLE)
        self.assertEqual(self.main("status")[0], 2)

    def test_a_symlink_before_dotdot_in_an_argument(self):
        write(os.path.join(self.checkout, "else", "guide.md"), "# else\n")
        os.makedirs(os.path.join(self.checkout, "else", "sub"))
        os.symlink(
            os.path.join("..", "else", "sub"),
            os.path.join(self.checkout, "docs", "alias"),
        )
        self.assertEqual(
            tr.resolve_source(self.checkout, self.checkout, "docs/alias/../guide.md"),
            "else/guide.md",
        )

    def test_a_source_below_a_symlinked_directory(self):
        os.rename(
            os.path.join(self.checkout, "docs"), os.path.join(self.tmp, "elsewhere")
        )
        os.symlink(
            os.path.join(self.tmp, "elsewhere"), os.path.join(self.checkout, "docs")
        )
        self.assertNotIn("docs/guide.md", tr.sources(self.checkout))

    def test_excluded_documents_do_not_block_placement(self):
        write(os.path.join(self.checkout, "x.md"), "# x\n")
        write(os.path.join(self.checkout, "x-ja.md", "y.md"), "# y\n")
        self.assertEqual(self.states()["x-ja.md/y.md"], tr.UNPLACEABLE)
        write(os.path.join(self.store, ".untranslated"), "x.md\n")
        self.assertEqual(self.states()["x-ja.md/y.md"], tr.MISSING)

    def test_another_sets_translation_applies_and_is_promotable(self):
        self.translate()
        self.record()
        git(self.checkout, "switch", "-q", "-c", "feature")
        doc = self.guide(SETTINGS)
        self.assertEqual((doc.state, doc.found), (tr.MATCHING, "main"))
        _, out, _ = self.main("status")
        self.assertIn("promotable  docs/guide.md: the translation in main matches", out)

    def test_the_own_set_comes_first(self):
        git(self.checkout, "switch", "-q", "-c", "a")
        self.translate(set_name="a")
        self.record()
        git(self.checkout, "switch", "-q", "-c", "b")
        self.translate(set_name="b")
        self.record()
        self.assertEqual(self.guide(SETTINGS).found, "b")

    def test_detached(self):
        git(self.checkout, "switch", "-q", "--detach")
        _, out, _ = self.main("status")
        self.assertIn("detached", out)
        self.assertIn("HEAD is detached, so no set takes a translation here", out)

    def test_a_symlinked_translation_does_not_match(self):
        self.translate()
        self.record()
        target = self.set_file("main", "docs/guide-ja.md")
        os.rename(target, target + ".real")
        os.symlink(os.path.basename(target) + ".real", target)
        cat = tr.catalog(self.checkout, self.store, SETTINGS)
        self.assertEqual(
            {d.source: d.state for d in cat.docs}["docs/guide.md"], tr.MISSING
        )
        self.assertTrue(cat.problems)
        self.assertEqual(self.main("status")[0], 2)

    def test_an_unreadable_record(self):
        write(self.set_file("main", ".record.json"), "{")
        code, out, _ = self.main("status")
        self.assertEqual(code, 2)
        self.assertIn("not JSON", out)

    def test_an_unknown_document(self):
        code, out, _ = self.main("status", "nope.md")
        self.assertEqual(code, 1)
        self.assertIn("nope.md: not a public document", out)

    def test_an_unknown_document_beside_an_unreadable_record(self):
        write(self.set_file("main", ".record.json"), "{")
        code, out, _ = self.main("status", "nope.md")
        self.assertEqual(code, 2)
        self.assertIn("not JSON", out)

    def test_paths_from_a_subdirectory(self):
        _, out, _ = self.main(
            "status", "guide.md", cwd=os.path.join(self.checkout, "docs")
        )
        self.assertIn("docs/guide.md:", out)
        self.assertIn(f"sidecar tr record --source-sha {digest(DOC)} -- guide.md", out)
        self.assertNotIn("README.md", out)

    def test_the_hint_quotes_the_path(self):
        write(os.path.join(self.checkout, "-a b.md"), "# x\n")
        _, out, _ = self.main("status")
        self.assertIn("-- '-a b.md'", out)
        self.translate("-a b.md", "# y\n")
        self.assertEqual(
            self.main("record", "--source-sha", digest("# x\n"), "--", "-a b.md")[0], 0
        )

    def test_a_named_document_shows_its_digest_when_detached(self):
        self.translate()
        self.record()
        git(self.checkout, "switch", "-q", "--detach")
        write(os.path.join(self.checkout, "docs", "guide.md"), DOC + "More.\n")
        _, out, _ = self.main("status", "docs/guide.md")
        self.assertIn("stale", out)
        self.assertIn(f"(source {digest(DOC + 'More.' + chr(10))})", out)


class RecordTest(TranslationsTestCase):
    def test_the_record(self):
        target = self.translate()
        code, out, _ = self.record()
        self.assertEqual(code, 0, out)
        self.assertTrue(out.startswith("recorded"), out)
        data = json.loads(read(self.set_file("main", ".record.json")))
        self.assertEqual(data["ref"], "refs/heads/main")
        self.assertEqual(
            data["translations"]["docs/guide.md"],
            {
                "source_sha256": digest(DOC),
                "translation_sha256": digest(read(target)),
                "lang": "ja",
                "suffix": "-ja",
            },
        )

    def test_a_changed_source(self):
        self.translate()
        code, _, err = self.main("record", "docs/guide.md", "--source-sha", "0" * 64)
        self.assertEqual(code, 2)
        self.assertIn(
            f"the source changed since; its SHA-256 is now {digest(DOC)}", err
        )

    def test_not_a_sha(self):
        code, _, err = self.main("record", "docs/guide.md", "--source-sha", "ABC")
        self.assertEqual(code, 2)
        self.assertIn("not a SHA-256", err)

    def test_a_structure_mismatch(self):
        self.translate(text="# タイトル\n")
        code, _, err = self.record()
        self.assertEqual(code, 2)
        self.assertIn("the headings and fenced blocks differ", err)

    def test_no_translation(self):
        code, _, err = self.record()
        self.assertEqual(code, 2)
        self.assertIn("no translation there", err)

    def test_detached(self):
        git(self.checkout, "switch", "-q", "--detach")
        code, _, err = self.record()
        self.assertEqual(code, 2)
        self.assertIn("HEAD is detached", err)

    def test_a_record_of_another_ref(self):
        self.translate()
        write(
            self.set_file("main", ".record.json"),
            json.dumps({"version": 1, "ref": "refs/heads/other", "translations": {}}),
        )
        code, _, err = self.record()
        self.assertEqual(code, 2)
        self.assertIn("names refs/heads/other, not refs/heads/main", err)

    def test_translations_must_be_ignored(self):
        write(os.path.join(self.store, ".gitignore"), ".state/\n")
        self.translate()
        code, _, err = self.record()
        self.assertEqual(code, 2)
        self.assertIn("translations/ is not an ignored, untracked directory", err)

    def test_record_paths_must_be_plain(self):
        cases = [
            (path, "-ja")
            for path in ("../x.md", "/abs.md", "a//b.md", "./a.md", "a.txt")
        ]
        for source, suffix in [*cases, ("a.md", "/../x")]:
            entry = {
                "source_sha256": "0" * 64,
                "translation_sha256": "0" * 64,
                "lang": "ja",
                "suffix": suffix,
            }
            rec = {
                "version": 1,
                "ref": "refs/heads/main",
                "translations": {source: entry},
            }
            with self.subTest(source=source, suffix=suffix):
                write(self.set_file("main", ".record.json"), json.dumps(rec))
                with self.assertRaises(tr.TranslationError):
                    tr.load_record(self.store, "main")

    def test_an_entry_of_another_source_for_the_same_file_goes(self):
        from oss_sidecar.report import Report

        write(os.path.join(self.checkout, "a.md"), "# a\n")
        write(os.path.join(self.checkout, "a-old.md"), "# b\n")
        write(self.set_file("main", "a-old-ja.md"), "# い\n")
        tr.record(
            self.checkout,
            self.checkout,
            self.store,
            {"lang": "ja", "suffix": "-old-ja"},
            "a.md",
            digest("# a\n"),
            Report(),
        )
        write(self.set_file("main", "a-old-ja.md"), "# う\n")
        tr.record(
            self.checkout,
            self.checkout,
            self.store,
            SETTINGS,
            "a-old.md",
            digest("# b\n"),
            Report(),
        )
        self.assertEqual(list(tr.load_record(self.store, "main").entries), ["a-old.md"])

    def test_names_that_cannot_be_file_names(self):
        for source, suffix in (("\ud800.md", "-ja"), ("a.md", "-\udc80")):
            write(
                self.set_file("main", ".record.json"),
                json.dumps(
                    {
                        "version": 1,
                        "ref": "refs/heads/main",
                        "translations": {
                            source: {
                                "source_sha256": "0" * 64,
                                "translation_sha256": "0" * 64,
                                "lang": "ja",
                                "suffix": suffix,
                            }
                        },
                    }
                ),
            )
            with (
                self.subTest(source=source, suffix=suffix),
                self.assertRaises(tr.TranslationError),
            ):
                tr.load_record(self.store, "main")

    def test_a_symlink_at_another_translation_is_not_the_same_file(self):
        target = self.translate()
        write(os.path.join(self.checkout, "docs", "other.md"), "# o\n")
        os.symlink(os.path.basename(target), self.set_file("main", "docs/other-ja.md"))
        self.assertEqual(self.record()[0], 0)

    def test_a_document_not_yet_committed(self):
        write(os.path.join(self.checkout, "new.md"), "# new\n")
        self.translate("new.md", "# 新\n")
        self.assertEqual(self.record("new.md")[0], 0)

    def test_from_the_sidecar(self):
        code, _, err = self.main("status", cwd=self.store)
        self.assertEqual(code, 2)
        self.assertIn("run it in a linked checkout", err)

    def test_no_translations_table(self):
        write(os.path.join(self.store, ".sidecar", "manifest.toml"), MANIFEST)
        code, _, err = self.main("status")
        self.assertEqual(code, 2)
        self.assertIn("no [translations] table", err)


class PromoteTest(TranslationsTestCase):
    def setUp(self):
        super().setUp()
        git(self.checkout, "switch", "-q", "-c", "feature")
        write(os.path.join(self.checkout, "docs", "guide.md"), DOC + "New.\n")
        self.translate(set_name="feature", text=DOC_JA + "新。\n")
        self.record()
        git(self.checkout, "commit", "-qam", "more")
        git(self.checkout, "switch", "-q", "main")
        git(self.checkout, "merge", "-q", "--ff-only", "feature")

    def test_copies_into_the_branchs_set(self):
        _, out, _ = self.main("promote", "--dry-run")
        self.assertIn("would-copy", out)
        self.assertFalse(os.path.exists(self.set_file("main", "docs/guide-ja.md")))
        code, out, _ = self.main("promote")
        self.assertEqual(code, 0, out)
        self.assertEqual(
            read(self.set_file("main", "docs/guide-ja.md")), DOC_JA + "新。\n"
        )
        self.assertTrue(os.path.exists(self.set_file("feature", "docs/guide-ja.md")))
        self.assertEqual(self.guide(SETTINGS).found, "main")
        _, out, _ = self.main("status")
        self.assertNotIn("promotable  docs/guide.md", out)

    def make_stale_translation(self) -> str:
        git(self.checkout, "switch", "-q", "--detach", "HEAD~1")
        git(self.checkout, "switch", "-q", "-C", "main")
        target = self.translate()
        self.record()
        git(self.checkout, "merge", "-q", "--ff-only", "feature")
        return target

    def test_replaces_a_stale_translation(self):
        self.make_stale_translation()
        code, out, _ = self.main("promote")
        self.assertEqual(code, 0, out)
        self.assertEqual(
            read(self.set_file("main", "docs/guide-ja.md")), DOC_JA + "新。\n"
        )

    def test_keeps_a_translation_edited_after_its_record(self):
        target = self.make_stale_translation()
        write(target, DOC_JA + "手直し。\n")
        code, out, _ = self.main("promote")
        self.assertEqual(code, 1)
        self.assertIn("differs from its record or has none", out)
        self.assertEqual(read(target), DOC_JA + "手直し。\n")

    def test_a_case_alias_of_the_own_set(self):
        if not os.path.exists(os.path.join(self.store, "TRANSLATIONS")):
            self.skipTest("needs a case-insensitive file system")
        write(
            self.set_file("MAIN", ".record.json"),
            json.dumps({"version": 1, "ref": "refs/heads/other", "translations": {}}),
        )
        _, out, _ = self.main("status", "docs/guide.md")
        self.assertIn("matching  docs/guide.md", out)
        self.assertNotIn("promotable  docs/guide.md", out)
        code, _, err = self.main("promote")
        self.assertEqual(code, 2)
        self.assertIn("names refs/heads/other, not refs/heads/main", err)

    def test_an_unreadable_record_elsewhere(self):
        write(self.set_file("zzz", ".record.json"), "{")
        code, _, err = self.main("promote")
        self.assertEqual(code, 2)
        self.assertIn("not JSON", err)
        self.assertFalse(os.path.exists(self.set_file("main", "docs/guide-ja.md")))

    def test_a_replaced_translation_keeps_its_mode(self):
        target = self.make_stale_translation()
        os.chmod(target, 0o600)
        self.assertEqual(self.main("promote")[0], 0)
        self.assertEqual(os.stat(target).st_mode & 0o777, 0o600)

    def held_aside(self) -> list[str]:
        import glob

        return glob.glob(
            os.path.join(
                self.store,
                ".state",
                "moved",
                "translations",
                "main",
                "*",
                "guide-ja.md",
            )
        )

    def test_the_former_translation_stays_when_the_record_is_not_saved(self):
        self.make_stale_translation()
        with mock.patch.object(tr, "save_record", side_effect=OSError("disk full")):
            code, _, err = self.main("promote")
        self.assertEqual(code, 2)
        # what was done goes with the error
        self.assertIn("since the record was not saved", err)
        [held] = self.held_aside()
        self.assertEqual(read(held), DOC_JA)

    def test_an_edit_to_the_former_translation_after_its_move_is_kept(self):
        self.make_stale_translation()
        real = tr.save_record

        def edit_then_save(*args):
            [held] = self.held_aside()
            write(held, "edited through an open file\n")
            real(*args)

        with mock.patch.object(tr, "save_record", edit_then_save):
            code, out, _ = self.main("promote")
        self.assertEqual(code, 1)
        self.assertIn("changed after it was moved aside", out)
        self.assertEqual(read(self.held_aside()[0]), "edited through an open file\n")

    def test_keeps_an_edited_translation(self):
        self.translate(text="手で書いた訳\n")
        code, out, _ = self.main("promote")
        self.assertEqual(code, 1)
        self.assertIn("differs from its record or has none", out)
        self.assertEqual(
            read(self.set_file("main", "docs/guide-ja.md")), "手で書いた訳\n"
        )


class PruneTest(TranslationsTestCase):
    def setUp(self):
        super().setUp()
        self.translate()
        self.record()
        git(self.checkout, "switch", "-q", "-c", "gone")
        self.translate(set_name="gone")
        self.record()
        write(os.path.join(self.checkout, "only.md"), "# only\n")
        self.translate("only.md", "# 唯一\n", set_name="gone")
        self.record("only.md")
        git(self.checkout, "switch", "-q", "main")
        git(self.checkout, "branch", "-q", "-D", "gone")

    def test_removes_what_another_set_keeps_and_lists_the_rest(self):
        _, out, _ = self.main("prune", "--dry-run")
        self.assertIn(
            f"would-remove  {self.set_file('gone', 'docs/guide-ja.md')}, which main keeps",
            out,
        )
        self.assertTrue(os.path.exists(self.set_file("gone", "docs/guide-ja.md")))
        code, out, _ = self.main("prune")
        self.assertEqual(code, 1, out)
        self.assertFalse(os.path.exists(self.set_file("gone", "docs/guide-ja.md")))
        self.assertIn("only-ja.md: no other set keeps this translation", out)
        self.assertTrue(os.path.exists(self.set_file("gone", "only-ja.md")))
        self.assertEqual(
            list(
                json.loads(read(self.set_file("gone", ".record.json")))["translations"]
            ),
            ["only.md"],
        )

    def remove_unshared_translation(self):
        os.remove(os.path.join(self.checkout, "only.md"))
        rec = tr.load_record(self.store, "gone")
        del rec.entries["only.md"]
        tr.save_record(self.store, "gone", rec)
        os.remove(self.set_file("gone", "only-ja.md"))

    def test_an_emptied_set_goes(self):
        self.remove_unshared_translation()
        code, out, _ = self.main("prune")
        self.assertEqual(code, 0, out)
        self.assertFalse(os.path.exists(self.set_file("gone", "")))

    def test_two_pruned_sets_keep_the_first(self):
        git(self.checkout, "switch", "-q", "-c", "zz")
        self.translate("only.md", "# 唯一\n", set_name="zz")
        write(os.path.join(self.checkout, "only.md"), "# only\n")
        self.record("only.md")
        git(self.checkout, "switch", "-q", "main")
        git(self.checkout, "branch", "-q", "-D", "zz")
        self.main("prune")
        self.assertTrue(os.path.exists(self.set_file("gone", "only-ja.md")))
        self.assertFalse(os.path.exists(self.set_file("zz", "only-ja.md")))

    def test_an_edit_just_before_the_move_is_kept(self):
        real = tr._move_aside
        victim = self.set_file("gone", "docs/guide-ja.md")

        def edit_then_move(store, set_name, path):
            write(victim, "edited at the last moment\n")
            return real(store, set_name, path)

        with mock.patch.object(tr, "_move_aside", edit_then_move):
            _, out, _ = self.main("prune")
        self.assertIn("changed while being pruned", out)
        self.assertEqual(read(victim), "edited at the last moment\n")
        self.assertIn("docs/guide.md", tr.load_record(self.store, "gone").entries)

    def test_an_edit_after_the_move_is_kept(self):
        import glob

        real = tr._settled_digest

        def edit_the_moved_copy(*args):
            for held in glob.glob(
                os.path.join(
                    self.store,
                    ".state",
                    "moved",
                    "translations",
                    "gone",
                    "*",
                    "guide-ja.md",
                )
            ):
                write(held, "edited through an open file\n")
            return real(*args)

        with mock.patch.object(tr, "_settled_digest", edit_the_moved_copy):
            _, out, _ = self.main("prune")
        self.assertIn("changed after it was moved aside", out)
        self.assertIn("docs/guide.md", tr.load_record(self.store, "gone").entries)

    def test_a_kept_copy_replaced_meanwhile(self):
        real = tr._move_aside

        def replace_the_kept_copy(*args):
            moved = real(*args)
            write(self.set_file("main", "docs/guide-ja.md"), "a newer version\n")
            return moved

        with mock.patch.object(tr, "_move_aside", replace_the_kept_copy):
            _, out, _ = self.main("prune")
        self.assertIn("changed meanwhile, so it is back in place", out)
        self.assertEqual(read(self.set_file("gone", "docs/guide-ja.md")), DOC_JA)

    def test_an_unreadable_kept_copy(self):
        kept = self.set_file("main", "docs/guide-ja.md")
        os.chmod(kept, 0)
        self.addCleanup(os.chmod, kept, 0o644)
        code, out, _ = self.main("prune")
        self.assertEqual(code, 2)
        self.assertIn("could not be checked as a copy", out)
        self.assertTrue(os.path.exists(self.set_file("gone", "docs/guide-ja.md")))

    def test_a_live_set_under_another_spelling(self):
        if not os.path.exists(os.path.join(self.store, "TRANSLATIONS")):
            self.skipTest("needs a case-insensitive file system")
        os.rename(self.set_file("main", ""), self.set_file("MAIN", ""))
        _, out, _ = self.main("prune")
        self.assertIn("which MAIN keeps", out)
        self.assertTrue(os.path.exists(self.set_file("MAIN", "docs/guide-ja.md")))
        from oss_sidecar import doctor

        self.assertFalse(
            any("MAIN" in m for m in found(doctor.run(self.checkout), "unmatched"))
        )

    def test_a_symlinked_directory_in_a_pruned_set(self):
        outside = os.path.join(self.tmp, "outside")
        write(os.path.join(outside, "guide-ja.md"), DOC_JA)
        os.rename(self.set_file("gone", "docs"), os.path.join(self.tmp, "moved-docs"))
        os.symlink(outside, self.set_file("gone", "docs"))
        _, out, _ = self.main("prune")
        self.assertEqual(read(os.path.join(outside, "guide-ja.md")), DOC_JA)
        self.assertIn("not a regular file or directory", out)

    def test_dry_runs_change_nothing(self):
        import shutil

        shutil.rmtree(os.path.join(self.store, ".state"), ignore_errors=True)

        def snapshot():
            found = {}
            for directory, _, files in os.walk(self.store):
                if ".git" in directory.split(os.sep):
                    continue
                for name in files:
                    path = os.path.join(directory, name)
                    found[path] = (
                        read(path) if not os.path.islink(path) else os.readlink(path)
                    )
            return found

        before = snapshot()
        self.main("prune", "--dry-run")
        self.main("promote", "--dry-run")
        self.assertEqual(snapshot(), before)
        self.assertFalse(os.path.exists(os.path.join(self.store, ".state")))

    def test_a_dry_run_shows_the_set_going(self):
        self.remove_unshared_translation()
        _, out, _ = self.main("prune", "--dry-run")
        self.assertIn(f"would-remove  {self.set_file('gone', '')}/\n", out)
        self.assertTrue(os.path.exists(self.set_file("gone", "docs/guide-ja.md")))

    def test_an_entry_whose_file_is_gone_is_dropped(self):
        os.remove(self.set_file("gone", "only-ja.md"))
        _, out, _ = self.main("prune")
        self.assertIn("gone; its entry in the set's record is dropped", out)
        self.assertFalse(os.path.exists(self.set_file("gone", "")))

    def test_an_edited_copy_is_kept(self):
        write(self.set_file("gone", "docs/guide-ja.md"), "edited\n")
        _, out, _ = self.main("prune")
        self.assertIn("guide-ja.md: changed after its record", out)
        self.assertTrue(os.path.exists(self.set_file("gone", "docs/guide-ja.md")))


class DoctorTest(TranslationsTestCase):
    def doctor(self):
        from oss_sidecar import doctor

        return doctor.run(self.checkout)

    def test_documents_needing_translations_and_unmatched_sets(self):
        report = self.doctor()
        self.assertTrue(
            any(
                "2 missing; sidecar tr status lists them" in m
                for m in found(report, "translations")
            ),
            report.lines,
        )
        write(
            self.set_file("old", ".record.json"),
            json.dumps({"version": 1, "ref": "refs/heads/old", "translations": {}}),
        )
        self.assertTrue(
            any(
                "old/: no branch of this clone derives this set" in m
                for m in found(self.doctor(), "unmatched")
            )
        )

    def test_translations_not_ignored(self):
        write(os.path.join(self.store, ".gitignore"), ".state/\n")
        self.assertTrue(found(self.doctor(), "not-ignored"))
