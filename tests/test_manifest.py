import unittest

from helpers import MANIFEST, present

from oss_sidecar.manifest import NOTE_PATH_ONLY, ManifestError, parse

FULL = """\
version = 1
public = "github.com/example/foo"

[handoff]
sections = ["Next", "Considered and dropped", "Done"]

[translations]
lang = "ja"
suffix = "-ja"

[guard]
forbid = ["handoff/"]
"""


class ManifestTest(unittest.TestCase):
    def test_full(self):
        m = parse(FULL)
        self.assertEqual(str(m.public), "github.com/example/foo")
        self.assertEqual(
            m.handoff,
            {
                "sections": ["Next", "Considered and dropped", "Done"],
                "max_section_lines": None,
            },
        )
        self.assertEqual(m.translations, {"lang": "ja", "suffix": "-ja"})
        self.assertEqual(m.guard_forbid, ["handoff/"])
        self.assertEqual(m.problems(), [])

    def test_modules_are_optional(self):
        m = parse('version = 1\npublic = "github.com/example/foo"\n')
        self.assertIsNone(m.handoff)
        self.assertIsNone(m.translations)
        self.assertEqual(m.guard_forbid, [])

    def test_required_keys(self):
        for text in [
            'public = "github.com/example/foo"',
            "version = 1",
            'version = 0\npublic = "github.com/a/b"',
            'version = true\npublic = "github.com/a/b"',
            'version = 1\npublic = "foo"',
            "version = [",
        ]:
            with self.subTest(text=text), self.assertRaises(ManifestError):
                parse(text)

    def test_section_names_read_as_headings(self):
        base = 'version = 1\npublic = "github.com/example/foo"\n[handoff]\nsections = '
        for bad in ("Next ", " Next", "Issue #", "Issue\t##", "###"):
            with self.subTest(name=bad):
                m = parse(base + f'["{bad}", "b", "c"]\n'.replace("\t", "\\t"))
                self.assertIn("handoff", m.invalid)
        for good in ("C#", "Issue#1", "次にやること"):
            with self.subTest(name=good):
                self.assertNotIn(
                    "handoff", parse(base + f'["{good}", "b", "c"]\n').invalid
                )

    def test_max_section_lines(self):
        base = MANIFEST + '[handoff]\nsections = ["a", "b", "c"]\n'
        parsed = parse(base + "max_section_lines = 1\n")
        self.assertEqual(present(parsed.handoff)["max_section_lines"], 1)
        self.assertEqual(parsed.unknown_keys, [])
        for bad in ("0", "-1", "true", "1.5", '"40"', "[40]"):
            with self.subTest(value=bad):
                m = parse(base + f"max_section_lines = {bad}\n")
                self.assertIsNone(m.handoff)
                self.assertEqual(
                    m.invalid["handoff"], "max_section_lines must be a positive integer"
                )

    def test_a_manifest_number_too_long(self):
        with self.assertRaises(ManifestError):
            parse(f'version = {"1" * 5000}\npublic = "github.com/example/foo"\n')

    def test_invalid_modules(self):
        base = 'version = 1\npublic = "github.com/example/foo"\n'
        cases = {
            "handoff": [
                '[handoff]\nsections = ["a", "b"]',
                '[handoff]\nsections = ["a", "a", "b"]',
                '[handoff]\nsections = ["a", "b", "c\\nd"]',
                '[handoff]\nsections = ["a", "b", " "]',
            ],
            "translations": [
                '[translations]\nlang = "ja"\nsuffix = ""',
                '[translations]\nlang = "ja"\nsuffix = "a/b"',
                '[translations]\nlang = "j"\nsuffix = "-ja"',
                '[translations]\nlang = "ja"\nsuffix = "\\t"',
                '[translations]\nlang = "en-u"\nsuffix = "-en"',
                '[translations]\nlang = "ja\\n"\nsuffix = "-ja"',
                '[translations]\nlang = "ja"\nsuffix = "-\\u0085"',
            ],
            "guard": [
                '[guard]\nforbid = [""]',
                '[guard]\nforbid = "x"',
                '[guard]\nforbid = ["a\\nb"]',
            ],
        }
        for module, texts in cases.items():
            for text in texts:
                with self.subTest(text=text):
                    m = parse(base + text)
                    self.assertIn(module, m.invalid)
                    self.assertTrue(m.problems())

    def test_unknown_keys_are_named_not_fatal(self):
        m = parse(
            'version = 1\npublic = "github.com/example/foo"\nextra = 1\n[guard]\nforbid = []\nother = 2\n'
        )
        self.assertEqual(sorted(m.unknown_keys), ["extra", "guard.other"])
        self.assertEqual(m.problems(), [])

    def test_valid_language_tags(self):
        base = 'version = 1\npublic = "github.com/example/foo"\n[translations]\nsuffix = "-x"\nlang = '
        for tag in [
            "ja",
            "zh-Hant-TW",
            "sr-Latn-RS",
            "de-CH-1996",
            "x-demo",
            "en-a-bbb-x-a-ccc",
            "i-klingon",
            "es-419",
        ]:
            with self.subTest(tag=tag):
                self.assertNotIn("translations", parse(base + f'"{tag}"\n').invalid)

    def test_newer_version(self):
        m = parse(
            'version = 2\npublic = "github.com/example/foo"\n[handoff]\nsections = 3\nmax_section_lines = 0\n[guard]\nforbid = ["handoff/"]\n'
        )
        self.assertTrue(m.newer)
        self.assertNotIn("handoff", m.invalid)  # the other modules are not read
        self.assertEqual(m.handoff_note, NOTE_PATH_ONLY)
        # forbid stays fixed across versions
        self.assertEqual(m.guard_forbid, ["handoff/"])
        self.assertIn("upgrade", m.problems()[0])


if __name__ == "__main__":
    unittest.main()
