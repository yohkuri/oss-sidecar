import os
import re
import unittest
from unittest import mock

from helpers import (
    GH_SCOPE_HINT,
    FakeGh,
    RepoTestCase,
    found,
    git,
    present,
    read,
    repo_json,
    run_cli,
    write,
)

from oss_sidecar import create, ownership, visibility
from oss_sidecar.report import Report
from oss_sidecar.visibility import Target, parse_target, redact


def resolver(answer, calls=None):
    def resolve(host, user=None, port=None):
        if calls is not None:
            calls.append((host, user, port))
        return answer

    return resolve


URL = "https://github.com/me/foo-local.git"
READ = ("api", "--hostname", "github.com", "repos/me/foo-local")
READ_OPEN = ("api", "--hostname", "github.com", "repos/me/open")


class ParseTargetTest(unittest.TestCase):
    def test_https(self):
        self.assertEqual(
            parse_target("https://github.com/Me/foo-local.git"),
            Target("github.com", "Me", "foo-local"),
        )
        self.assertEqual(
            parse_target("https://GitHub.com/me/foo"), Target("github.com", "me", "foo")
        )

    def test_other_forms_are_not_read(self):
        for url in (
            "https://github.com:443/me/foo",
            "https://user:secret@github.com/me/foo",
            "https://github.com/me/foo/extra",
            "https://github.com//me/foo",
            "https://github.com/me/foo/",
            "https://github.com/me/%66oo",
            "https://github.com/me/..",
            "https://github.com/me/.git",
            "https://github.com/me/foo?x",
            "http://github.com/me/foo",
            "git://github.com/me/foo",
            "file:///srv/foo",
            "/srv/foo.git",
            "../foo",
            "ext::sh -c foo",
        ):
            self.assertIsNone(
                parse_target(url, resolve_ssh=resolver(("github.com", 22))), url
            )

    def test_ssh_passes_user_and_port(self):
        calls = []
        self.assertEqual(
            parse_target(
                "ssh://git@work:2222/me/foo.git",
                resolve_ssh=resolver(("github.com", 22), calls),
            ),
            Target("github.com", "me", "foo"),
        )
        self.assertEqual(
            parse_target(
                "work:me/foo", resolve_ssh=resolver(("GitHub.com", 22), calls)
            ),
            Target("github.com", "me", "foo"),
        )
        self.assertEqual(calls, [("work", "git", 2222), ("work", None, None)])

    def test_ssh_must_reach_port_22_or_githubs_443_route(self):
        self.assertEqual(
            parse_target(
                "git@github.com:me/foo", resolve_ssh=resolver(("ssh.github.com", 443))
            ),
            Target("github.com", "me", "foo"),
        )
        self.assertIsNone(
            parse_target(
                "git@github.com:me/foo", resolve_ssh=resolver(("github.com", 2222))
            )
        )
        self.assertIsNone(
            parse_target("git@github.com:me/foo", resolve_ssh=resolver(None))
        )

    def test_redact(self):
        self.assertEqual(
            redact("see https://u:tok@h.example/x and ssh://git@h/y"),
            "see https://h.example/x and ssh://h/y",
        )


class CheckTest(RepoTestCase):
    def setUp(self):
        super().setUp()
        self.gh = FakeGh(self.gh_bin)
        self.store = self.make_sidecar()

    def check(self, **options):
        return [(f.state, f.message) for f in visibility.check(self.store, **options)]

    def test_no_push_target_needs_no_lookup(self):
        self.assertEqual(self.check(), [])
        self.assertEqual(self.gh.calls(), [])

    def test_private_public_and_internal(self):
        git(self.store, "remote", "add", "origin", URL)
        git(self.store, "remote", "add", "pub", "git@github.com:me/open.git")
        git(self.store, "remote", "add", "org", "https://github.com/co/inner")
        self.gh.answer(READ, repo_json("me/foo-local"))
        self.gh.answer(READ_OPEN, repo_json("me/open", "public"))
        self.gh.answer(
            ("api", "--hostname", "github.com", "repos/co/inner"),
            repo_json("CO/Inner", "internal"),
        )
        states = {
            present(re.search(r"remote (\S+) pushes", m))[1]: s for s, m in self.check()
        }
        self.assertEqual(
            states, {"origin": "private", "pub": "not-private", "org": "not-private"}
        )

    def test_every_push_url_counts_and_each_repository_is_asked_once(self):
        git(self.store, "remote", "add", "origin", URL)
        git(
            self.store,
            "remote",
            "set-url",
            "--add",
            "--push",
            "origin",
            URL.removesuffix(".git"),
        )
        git(
            self.store,
            "remote",
            "set-url",
            "--add",
            "--push",
            "origin",
            "https://github.com/ME/Foo-Local",
        )
        git(
            self.store,
            "remote",
            "set-url",
            "--add",
            "--push",
            "origin",
            "https://github.com/me/open",
        )
        self.gh.answer(READ, repo_json("me/foo-local"))
        self.gh.answer(READ_OPEN, repo_json("me/open", "public"))
        findings = self.check()
        self.assertEqual(
            [s for s, _ in findings], ["private", "private", "not-private"]
        )
        self.assertIn("github.com/ME/Foo-Local is private", findings[1][1])
        self.assertEqual([tuple(c["args"]) for c in self.gh.calls()], [READ, READ_OPEN])

    def test_rewrites_apply(self):
        git(self.store, "remote", "add", "origin", URL)
        git(
            self.store,
            "config",
            "--global",
            "url.https://github.com/me/open.insteadOf",
            URL.removesuffix(".git"),
        )
        self.gh.answer(READ_OPEN, repo_json("me/open", "public"))
        self.assertEqual([s for s, _ in self.check()], ["not-private"])

    def test_unknowns_are_unchecked(self):
        git(self.store, "remote", "add", "origin", "https://github.com/me/renamed")
        git(self.store, "remote", "add", "odd", "https://github.com/me/odd")
        git(self.store, "remote", "add", "gone", "https://github.com/me/gone")
        git(
            self.store, "remote", "add", "lab", "https://u:secret@gitlab.example/me/foo"
        )
        git(self.store, "remote", "add", "disk", "/srv/backup.git")
        self.gh.answer(
            ("api", "--hostname", "github.com", "repos/me/renamed"),
            repo_json("me/new-name"),
        )
        self.gh.answer(
            ("api", "--hostname", "github.com", "repos/me/odd"),
            repo_json("me/odd", "secret"),
        )
        findings = self.check()
        self.assertEqual([s for s, _ in findings], ["unchecked"] * 5)
        text = "\n".join(m for _, m in findings)
        self.assertIn("rename", text)
        self.assertIn("Not Found", text)
        self.assertNotIn("secret@", text)

    def test_a_scope_to_request_is_shown(self):
        git(self.store, "remote", "add", "origin", URL)
        self.gh.answer(
            READ,
            rc=1,
            err=f"gh: Not Found (HTTP 404)\n{GH_SCOPE_HINT}\n",
        )
        [(state, message)] = self.check()
        self.assertEqual(state, "unchecked")
        self.assertIn("Not Found (HTTP 404); gh: This API operation", message)
        self.assertIn("gh auth refresh -h github.com -s repo", message)

    def test_odd_answers_show_nothing_unchecked(self):
        git(self.store, "remote", "add", "origin", URL)
        self.gh.answer(
            READ, {"full_name": "https://u:secret@x.example/", "visibility": "private"}
        )
        git(self.store, "remote", "add", "pub", "https://github.com/me/open")
        self.gh.answer(
            READ_OPEN,
            {"full_name": "me/open", "visibility": "https://u:secret2@x.example/"},
        )
        findings = self.check()
        self.assertEqual([s for s, _ in findings], ["unchecked", "unchecked"])
        self.assertNotIn("secret", "\n".join(m for _, m in findings))

    def test_a_remote_name_starting_with_a_dash(self):
        git(self.store, "remote", "add", "--", "-demo", "https://github.com/me/open")
        self.gh.answer(READ_OPEN, repo_json("me/open", "public"))
        self.assertEqual([s for s, _ in self.check()], ["not-private"])

    def test_without_gh_or_time_everything_is_unchecked(self):
        git(self.store, "remote", "add", "origin", URL.removesuffix(".git"))
        with mock.patch.object(visibility.shutil, "which", return_value=None):
            self.assertIn("gh is not installed", self.check()[0][1])
        self.assertIn("in time", self.check(timeout=0)[0][1])

    def test_ssh_has_only_the_time_left_after_listing(self):
        git(self.store, "remote", "add", "first", "one:me/foo")
        git(self.store, "remote", "add", "second", "two:me/foo")
        clock = iter((0.0, 0.0, 0.25, 0.5, 0.75, 0.75, 1.25, 1.25))
        with (
            mock.patch.object(
                visibility.time, "monotonic", side_effect=lambda: next(clock)
            ),
            mock.patch.object(visibility.git, "ssh_hostname", return_value=None) as ssh,
        ):
            findings = self.check(timeout=1.0)
        ssh.assert_called_once_with("one", None, None, timeout=0.25)
        self.assertEqual([state for state, _ in findings], ["unchecked", "unchecked"])
        self.assertTrue(
            all("did not finish in time" in message for _, message in findings)
        )
        self.assertEqual(self.gh.calls(), [])

    def test_a_remote_whose_urls_cannot_be_listed(self):
        git(
            self.store,
            "config",
            "--global",
            "remote.ghost.fetch",
            "+refs/heads/*:refs/remotes/ghost/*",
        )
        findings = self.check()
        self.assertEqual(findings[0][0], "unchecked")
        self.assertIn("remote ghost", findings[0][1])

    def test_another_host_needs_stored_credentials_and_gets_no_environment_token(self):
        git(self.store, "remote", "add", "origin", "https://ghe.example/me/foo-local")
        git(
            self.store,
            "remote",
            "add",
            "other",
            "https://elsewhere.example/me/foo-local",
        )
        tokens = {
            "GH_TOKEN": "t1",
            "GITHUB_TOKEN": "t2",
            "GH_ENTERPRISE_TOKEN": "t3",
            "GITHUB_ENTERPRISE_TOKEN": "t4",
            "GH_HOST": "ghe.example",
        }
        os.environ.update(tokens)
        self.gh.answer(
            ("auth", "token", "--no-refresh", "--hostname", "ghe.example"), "stored\n"
        )
        self.gh.answer(
            ("api", "--hostname", "ghe.example", "repos/me/foo-local"),
            repo_json("me/foo-local"),
        )
        findings = self.check()
        self.assertEqual([s for s, _ in findings], ["private", "unchecked"])
        self.assertIn("no stored credentials for elsewhere.example", findings[1][1])
        self.assertEqual(
            self.gh.called(
                ("api", "--hostname", "elsewhere.example", "repos/me/foo-local")
            ),
            [],
        )
        for call in self.gh.calls():
            self.assertEqual(
                [k for k, present in call["env"].items() if k in tokens and present], []
            )
            self.assertTrue(call["env"]["GH_PROMPT_DISABLED"])

    def test_github_keeps_the_environment_token(self):
        git(self.store, "remote", "add", "origin", URL.removesuffix(".git"))
        os.environ["GH_TOKEN"] = "t1"
        self.gh.answer(READ, repo_json("me/foo-local"))
        self.check()
        self.assertTrue(self.gh.calls()[0]["env"]["GH_TOKEN"])

    def test_gh_runs_without_its_debug_log(self):
        git(self.store, "remote", "add", "origin", URL.removesuffix(".git"))
        os.environ.update(GH_DEBUG="api", DEBUG="1")
        self.gh.answer(READ, repo_json("me/foo-local"))
        self.check()
        env = self.gh.calls()[0]["env"]
        self.assertFalse(env["GH_DEBUG"] or env["DEBUG"])

    def test_a_gh_that_cannot_skip_refreshing_reads_no_credentials(self):
        git(self.store, "remote", "add", "origin", "https://ghe.example/me/foo-local")
        self.gh.answer(
            ("auth", "token", "--no-refresh", "--hostname", "ghe.example"),
            rc=1,
            err="unknown flag: --no-refresh",
        )
        findings = self.check()
        self.assertEqual(findings[0][0], "unchecked")
        self.assertIn("no auth token --no-refresh", findings[0][1])
        self.assertEqual(len(self.gh.calls()), 1)  # no retry that could refresh

    def test_an_answer_nested_too_deep_is_unchecked(self):
        git(self.store, "remote", "add", "origin", URL)
        self.gh.answer(READ, "[" * 100000 + "]" * 100000)
        self.assertEqual(self.check()[0][0], "unchecked")

    def test_the_store_path_selects_the_repository(self):
        checkout = self.make_checkout()  # its origin is a public repository
        git(self.store, "remote", "add", "origin", URL)
        self.gh.answer(READ, repo_json("me/foo-local", "public"))
        with mock.patch.dict(
            os.environ,
            {"GIT_DIR": os.path.join(checkout, ".git"), "GIT_WORK_TREE": checkout},
        ):
            findings = self.check()
        self.assertEqual([s for s, _ in findings], ["not-private"])
        self.assertIn("me/foo-local", findings[0][1])


class DoctorTest(RepoTestCase):
    def test_exit_status(self):
        gh = FakeGh(self.gh_bin)
        store = self.make_sidecar()
        git(store, "remote", "add", "origin", URL.removesuffix(".git"))
        gh.answer(READ, repo_json("me/foo-local", "public"))
        code, out, _ = run_cli(store, "doctor")
        self.assertEqual(code, 1, out)
        self.assertIn("not-private", out)
        git(store, "remote", "add", "lab", "https://gitlab.example/me/foo")
        code, out, _ = run_cli(store, "doctor")
        self.assertEqual(code, 2, out)  # an incomplete check wins
        self.assertIn("not-private", out)
        gh.answer(READ, repo_json("me/foo-local"))
        git(store, "remote", "remove", "lab")
        code, out, _ = run_cli(store, "doctor")
        self.assertEqual(code, 0, out)

    def test_from_a_linked_checkout_even_with_unreadable_records(self):
        FakeGh(self.gh_bin)
        checkout, store = self.make_linked()
        git(store, "remote", "add", "origin", URL.removesuffix(".git"))
        code, out, _ = run_cli(checkout, "doctor")
        self.assertEqual(code, 2)
        self.assertIn("remote origin pushes to https://github.com/me/foo-local", out)
        write(
            ownership.record_path(git(checkout, "rev-parse", "--absolute-git-dir")), "{"
        )
        code, out, _ = run_cli(checkout, "doctor")
        self.assertEqual(code, 2)
        self.assertIn("unreadable", out)
        self.assertIn("remote origin pushes to", out)


class AdoptTest(RepoTestCase):
    def test_refuses_a_public_push_target_before_writing(self):
        gh = FakeGh(self.gh_bin)
        checkout = self.make_checkout()
        store = self.hand_built()
        git(store, "remote", "add", "origin", URL.removesuffix(".git"))
        gh.answer(READ, repo_json("me/foo-local", "public"))
        with self.assertRaisesRegex(create.CreateError, "public, not private"):
            create.adopt(store, checkout, interactive=False, report=Report())
        self.assertFalse(os.path.exists(os.path.join(store, ".sidecar")))
        self.assertFalse(os.path.exists(os.path.join(store, ".gitignore")))

    def test_an_unchecked_target_is_a_note(self):
        checkout = self.make_checkout()
        store = self.hand_built()
        git(store, "remote", "add", "origin", URL.removesuffix(".git"))
        report = Report()
        create.adopt(store, checkout, interactive=False, report=report)
        notes = found(report, "note")
        self.assertTrue(any("is unknown" in m for m in notes), report.lines)
        self.assertFalse(report.attention)
        self.assertIn("public", read(os.path.join(store, ".sidecar", "manifest.toml")))


if __name__ == "__main__":
    unittest.main()
