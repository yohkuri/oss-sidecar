import unittest

from helpers import present

from oss_sidecar.public import RepoId, matches, parse_public, parse_url

FOO = RepoId("github.com", ("example", "foo"))


class ParseUrlTest(unittest.TestCase):
    def test_forms_that_match(self):
        for url in [
            "https://github.com/example/foo",
            "https://github.com/example/foo.git",
            "https://github.com/example/foo/",
            "https://github.com/example/foo.git/",
            "https://user@github.com/example/foo.git",
            "https://github.com:443/example/foo",
            "ssh://git@github.com/example/foo.git",
            "ssh://git@github.com:22/example/foo.git",
            "git@github.com:example/foo.git",
            "github.com:example/foo",
            "git://github.com/example/foo.git",
            "https://GitHub.com/Example/Foo.git",
        ]:
            with self.subTest(url=url):
                self.assertTrue(matches(FOO, url, resolve_ssh=lambda h: None))

    def test_forms_that_never_match(self):
        for url in [
            "https://github.com:8443/example/foo",
            "ssh://git@github.com:2222/example/foo.git",
            "file:///srv/example/foo",
            "/srv/github.com/example/foo",
            "./github.com:example/foo",
            "../foo",
            "persistent-https::https://github.com/example/foo",
            "https://github.com/example/foo-bar",
            "https://github.com/example/foo/sub",
            "https://gitlab.com/example/foo",
            "http://github.com/example/foo",
            "ssh://git@github.com/example/foo#archived.git",
            "https://github.com/example/foo?x=1",
        ]:
            with self.subTest(url=url):
                self.assertFalse(matches(FOO, url, resolve_ssh=lambda h: None))

    def test_only_one_trailing_suffix_is_dropped(self):
        self.assertEqual(
            present(parse_url("https://h.example/o/n.git.git")).path, ("o", "n.git")
        )
        self.assertIsNone(parse_url("https://h.example/o/n//"))

    def test_path_case_matters_off_github(self):
        public = present(parse_public("git.example.org/Group/Repo"))
        self.assertTrue(matches(public, "https://GIT.example.org/Group/Repo.git"))
        self.assertFalse(matches(public, "https://git.example.org/group/repo.git"))

    def test_nested_groups_are_compared_in_full(self):
        public = present(parse_public("gitlab.com/a/b/c"))
        self.assertTrue(matches(public, "git@gitlab.com:a/b/c.git"))
        self.assertFalse(matches(public, "git@gitlab.com:a/b.git"))

    def test_ssh_alias(self):
        resolve = {"gh": ("github.com", 22), "gh-alt": ("github.com", 2222)}.get
        self.assertTrue(matches(FOO, "gh:example/foo.git", resolve_ssh=resolve))
        self.assertTrue(matches(FOO, "ssh://gh/example/foo", resolve_ssh=resolve))
        self.assertFalse(matches(FOO, "https://gh/example/foo", resolve_ssh=resolve))
        self.assertFalse(matches(FOO, "other:example/foo.git", resolve_ssh=resolve))
        self.assertFalse(matches(FOO, "gh-alt:example/foo.git", resolve_ssh=resolve))

    def test_ssh_alias_is_resolved_only_when_the_path_matches(self):
        asked = []
        self.assertFalse(
            matches(
                FOO, "gh:example/other.git", resolve_ssh=lambda host: asked.append(host)
            )
        )
        self.assertEqual(asked, [])


class ParsePublicTest(unittest.TestCase):
    def test_valid(self):
        self.assertEqual(
            parse_public("github.com/example/foo"),
            RepoId("github.com", ("example", "foo")),
        )
        self.assertEqual(
            present(parse_public("gitlab.com/a/b/c")).path, ("a", "b", "c")
        )

    def test_invalid(self):
        for value in [
            "",
            "github.com/foo",
            "https://github.com/example/foo",
            "/github.com/example/foo",
            "github.com/example/foo/",
            "github.com//foo",
            "github.com/../foo",
            "github.com/ex ample/foo",
            "host:22/example/foo",
            None,
            3,
        ]:
            with self.subTest(value=value):
                self.assertIsNone(parse_public(value))


if __name__ == "__main__":
    unittest.main()
