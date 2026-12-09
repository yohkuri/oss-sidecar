import contextlib
import io
import os
import subprocess
import unittest
from typing import ClassVar
from unittest import mock

from helpers import (
    GH_SCOPE_HINT,
    FakeGh,
    RepoTestCase,
    found,
    git,
    read,
    repo_json,
    run_cli,
    sh,
    write,
    write_executable,
)

from oss_sidecar import create, github, remote
from oss_sidecar.remote import Plan, RemoteError, name_problem
from oss_sidecar.report import Report

URL = "https://github.com/me/foo-local.git"
REPO = {
    **repo_json("me/foo-local"),
    "id": 7,
    "private": True,
    "clone_url": URL,
    "ssh_url": "git@github.com:me/foo-local.git",
}
CREATE = (
    "api",
    "--hostname",
    "github.com",
    "--method",
    "POST",
    "user/repos",
    "-f",
    "name=foo-local",
    "-F",
    "private=true",
    "-F",
    "auto_init=false",
)
READ = ("api", "--hostname", "github.com", "repos/me/foo-local")
USER = ("api", "--hostname", "github.com", "user")
PROTOCOL = ("config", "get", "git_protocol", "--host", "github.com")
CREDENTIAL = ("auth", "git-credential", "get")
TARGET = github.Repository("github.com", "me", "foo-local")


class NameTest(unittest.TestCase):
    def test_names(self):
        for good in ("foo-local", "a", "a.b_c-d", "x" * 100):
            self.assertIsNone(name_problem(good), good)
        for bad in (
            "",
            ".",
            "..",
            "x" * 101,
            "foo local",
            "föo",
            "foo.git",
            "foo.WIKI",
            "a/b",
        ):
            self.assertIsNotNone(name_problem(bad), bad)


class RefusalReasonsTest(unittest.TestCase):
    def test_reasons(self):
        for out, reasons in (
            (b"", ""),
            (b"not json", ""),
            (b"[]", ""),
            (b'{"message": "x"}', ""),
            (b'{"errors": "x"}', ""),
            (
                b'{"errors": [{}, 3, {"code": "x"}, {"message": 4}, {"message": " "}]}',
                "",
            ),
            (b'{"errors": ["x", " ", 3]}', "x"),
            (
                b'{"errors": [{"message": "first\\n  reason"}, {"code": "x"}, "b"]}',
                "first reason; b",
            ),
            (b'{"errors": ["a", "b", "c", "d"]}', "a; b; c"),
            (
                b'{"errors": [{"message": "see https://u:secret@x.example/"}]}',
                "see https://x.example/",
            ),
        ):
            with self.subTest(out=out):
                self.assertEqual(remote._refusal_reasons(out), reasons)


class HintsTest(unittest.TestCase):
    def test_hints(self):
        for err, hints in (
            ("", ""),
            ("gh: Not Found (HTTP 404)", ""),
            ("gh: name taken\nsecond (HTTP 422)", ""),
            (
                f"\n gh: Not Found (HTTP 404)\n\n {GH_SCOPE_HINT}\n",
                GH_SCOPE_HINT.replace("  ", " "),
            ),
            ("gh: a\ngh: b\ngh: c\ngh: d", "gh: c; gh: d"),
            ("gh: x (HTTP 401)\n! Could not refresh the token", ""),
            (
                "gh: a\ngh: see https://u:secret@x.example/",
                "gh: see https://x.example/",
            ),
        ):
            with self.subTest(err=err):
                proc = subprocess.CompletedProcess([], 1, b"", err.encode())
                self.assertEqual(github.hints(proc), hints)

    def test_failure(self):
        proc = subprocess.CompletedProcess([], 1, b"", b"gh: x (HTTP 404)\ngh: y\n")
        self.assertEqual(github.failure(proc), "gh: x (HTTP 404); gh: y")
        proc = subprocess.CompletedProcess([], 1, b"", b"gh: x (HTTP 404)\n")
        self.assertEqual(github.failure(proc), "gh: x (HTTP 404)")


class RefusedTest(unittest.TestCase):
    def test_lines(self):
        for line in (
            "gh: Repository creation failed. (HTTP 422)",
            "gh: HTTP 422",
            "gh: HTTP 404",
        ):
            self.assertTrue(remote._REFUSED.search(line), line)
        for line in (
            "gh: HTTP 502",
            "gh: HTTP 4220",
            "gh: Server Error (HTTP 502)",
            "gh: upstream said (HTTP 422) earlier; Server Error (HTTP 502)",
            "gh: upstream said gh: HTTP 422",
            "gh: name already exists on this account",
            "gh: name already exists (Validation Failed)",
            "exit 1",
        ):
            self.assertFalse(remote._REFUSED.search(line), line)


class RemoteTestCase(RepoTestCase):
    gh_answers: ClassVar[dict] = {USER: {"login": "me"}, PROTOCOL: "https\n"}

    def setUp(self):
        super().setUp()
        self.gh = FakeGh(self.gh_bin, self.gh_answers)


class PublishTestCase(RemoteTestCase):
    gh_answers: ClassVar[dict] = {
        **RemoteTestCase.gh_answers,
        CREATE: REPO,
        READ: REPO,
        CREDENTIAL: "username=me\npassword=token\n",
    }

    def setUp(self):
        super().setUp()
        self.bare = os.path.join(self.tmp, "server.git")
        git(self.tmp, "init", "-q", "--bare", self.bare)
        self.helper_log = os.path.join(self.tmp, "helper.log")
        self.fake_transport()

        invoke = remote.git.invoke

        def invoke_with_transport(args, cwd, *, env=None, **options):
            if "push" in args and env is not None:
                self.assertNotIn("GIT_EXEC_PATH", env)
                env = {**env, "GIT_EXEC_PATH": os.path.join(self.tmp, "exec-path")}
            return invoke(args, cwd, env=env, **options)

        self.enterContext(
            mock.patch.object(remote.git, "invoke", side_effect=invoke_with_transport)
        )

    def fake_transport(self, fail: bool = False) -> None:
        """A fake HTTPS helper that serves the local bare repository."""
        path = os.path.join(self.tmp, "exec-path")
        helper = os.path.join(path, "git-remote-https")
        write_executable(
            helper,
            f"""#!/bin/sh
{{ echo "remote $1"; echo "url $2"; echo "params $GIT_CONFIG_PARAMETERS"; git config --list --show-scope | grep -v '^local'
   env | grep -E '^(GIT_ASKPASS|SSH_ASKPASS|GIT_TRACE[A-Z_]*|GIT_CURL_VERBOSE|GH_TOKEN|GH_ENTERPRISE_TOKEN|GH_DEBUG|DEBUG)=' | sed 's/=.*/ was set/'; }} >> {self.helper_log}
{"exit 1" if fail else ""}
while read line; do
  case "$line" in
    capabilities) printf 'connect\\n\\n' ;;
    "connect git-receive-pack") printf '\\n'; exec git receive-pack {self.bare} ;;
    *) exit 0 ;;
  esac
done
""",
        )

    def new(self, checkout, *, interactive=True, answer="y", **options):
        self.report = Report()
        with (
            mock.patch("builtins.input", return_value=answer),
            contextlib.redirect_stderr(io.StringIO()),
        ):
            return create.new(
                checkout,
                remote=True,
                interactive=interactive,
                report=self.report,
                **options,
            )

    def server_refs(self):
        return git(self.bare, "for-each-ref", "--format=%(refname) %(objectname)")


class PrepareTest(RemoteTestCase):
    def test_settles_host_owner_and_protocol(self):
        self.assertEqual(
            remote.prepare("foo-local", os.environ, True),
            Plan(self.gh.path, TARGET, "https"),
        )
        self.gh.answer(("api", "--hostname", "ghe.example", "user"), {"login": "me2"})
        self.gh.answer(
            ("config", "get", "git_protocol", "--host", "ghe.example"), "ssh\n"
        )
        plan = remote.prepare(
            "foo-local", {**os.environ, "GH_HOST": "GHE.example"}, True
        )
        self.assertEqual(
            plan,
            Plan(
                self.gh.path,
                github.Repository("ghe.example", "me2", "foo-local"),
                "ssh",
            ),
        )

    def test_refusals(self):
        cases = [
            ("foo-local", {}, False, "no terminal"),
            ("foo.git", {}, True, "pass --name"),
            ("foo-local", {"GIT_SSL_NO_VERIFY": "1"}, True, "GIT_SSL_NO_VERIFY"),
            ("foo-local", {"PATH": "/nonexistent"}, True, "needs gh"),
            ("foo-local", {"GH_HOST": "bad host"}, True, "not a host name"),
        ]
        for name, extra, interactive, message in cases:
            with self.subTest(message), self.assertRaisesRegex(RemoteError, message):
                remote.prepare(name, {**os.environ, **extra}, interactive)
        self.gh.answer(PROTOCOL, "git\n")
        with self.assertRaisesRegex(RemoteError, "only https and ssh"):
            remote.prepare("foo-local", os.environ, True)
        self.gh.answer(USER, rc=1, err="gh: Bad credentials (HTTP 401)")
        with self.assertRaisesRegex(RemoteError, "Bad credentials"):
            remote.prepare("foo-local", os.environ, True)
        # How a failed read shows gh's hint; GET user itself needs no scope.
        self.gh.answer(USER, rc=1, err=f"gh: Not Found (HTTP 404)\n{GH_SCOPE_HINT}\n")
        with self.assertRaisesRegex(RemoteError, "Not Found.*; gh: .*-s repo$"):
            remote.prepare("foo-local", os.environ, True)


class PublishTest(PublishTestCase):
    def test_creates_checks_pushes_and_links(self):
        checkout = self.make_checkout()
        store = self.new(checkout)
        head = git(store, "rev-parse", "HEAD")
        self.assertEqual(self.server_refs(), f"refs/heads/main {head}")
        self.assertEqual(git(store, "remote", "get-url", "origin"), URL)
        self.assertEqual(git(store, "rev-parse", "refs/remotes/origin/main"), head)
        self.assertEqual(
            git(store, "rev-parse", "--abbrev-ref", "main@{upstream}"), "origin/main"
        )
        self.assertEqual(git(checkout, "config", "oss-sidecar.store"), store)
        self.assertFalse(self.report.attention, self.report.lines)
        calls = [tuple(call["args"]) for call in self.gh.calls()]
        self.assertEqual(calls[0], USER)
        self.assertEqual(calls.count(CREATE), 1)
        log = read(self.helper_log)
        # the checked URL itself, not the name origin
        self.assertIn(f"remote {URL}", log)
        self.assertIn(f"url {URL}", log)
        self.assertIn("credential.https://github.com.helper", log)
        self.assertIn("http.followredirects=false", log.lower())
        self.assertNotIn("global", log)

    def test_the_users_git_config_does_not_reach_the_push(self):
        elsewhere = os.path.join(self.tmp, "elsewhere.git")
        git(self.tmp, "init", "-q", "--bare", elsewhere)
        with open(self.global_config, "a", encoding="utf-8") as f:
            f.write(f'[url "{elsewhere}"]\n\tinsteadOf = https://github.com/me/\n')
            f.write(
                f'[includeIf "hasconfig:remote.*.url:https://github.com/me/**"]\n\tpath = {os.path.join(self.tmp, "inc")}\n'
            )
            f.write(f'[remote "origin"]\n\tpushurl = {elsewhere}\n')
            f.write(f'[url "{elsewhere}"]\n\tpushInsteadOf = https://github.com/me/\n')
        # What an include activated by origin's URL could do to an HTTPS push.
        write(
            os.path.join(self.tmp, "inc"),
            f'[http]\n\tfollowRedirects = true\n[url "{elsewhere}"]\n\tpushInsteadOf = {URL}\n',
        )
        checkout = self.make_checkout()
        variables = {
            "GIT_EXEC_PATH": self.tmp,
            "GIT_ASKPASS": "/bin/false",
            "SSH_ASKPASS": "/bin/false",
            "GIT_TRACE_PACKET": os.path.join(self.tmp, "trace"),
            "GIT_CURL_VERBOSE": "1",
            "GH_TOKEN": "t",
            "GH_DEBUG": "api",
            "DEBUG": "1",
        }
        with mock.patch.dict(os.environ, variables):
            store = self.new(checkout)
        self.assertTrue(self.gh.calls())
        for call in self.gh.calls():
            self.assertFalse(call["env"]["GH_DEBUG"] or call["env"]["DEBUG"])
        # github.com keeps GH_TOKEN
        self.assertNotIn(
            "was set", read(self.helper_log).replace("GH_TOKEN was set", "")
        )
        self.assertNotIn("followredirects=true", read(self.helper_log).lower())
        self.assertIn("refs/heads/main", self.server_refs())
        self.assertEqual(git(elsewhere, "for-each-ref"), "")
        self.assertEqual(git(store, "config", "--local", "remote.origin.url"), URL)

    def test_ssh_protocol_switches_origin_after_the_push(self):
        self.gh.answer(PROTOCOL, "ssh\n")
        store = self.new(self.make_checkout())
        self.assertEqual(
            git(store, "config", "--local", "remote.origin.url"), REPO["ssh_url"]
        )
        self.assertIn("refs/heads/main", self.server_refs())

    def test_an_unexpected_ssh_url_keeps_https(self):
        self.gh.answer(PROTOCOL, "ssh\n")
        self.gh.answer(
            READ, {**REPO, "ssh_url": "git@elsewhere.example:me/foo-local.git"}
        )
        store = self.new(self.make_checkout())
        self.assertEqual(git(store, "config", "--local", "remote.origin.url"), URL)
        self.assertTrue(
            any("unexpected SSH URL" in m for m in found(self.report, "not-published"))
        )

    def assert_not_pushed(self, store, checkout, message):
        self.assertEqual(self.server_refs(), "")
        self.assertIsNone(
            git(store, "config", "--local", "remote.origin.url", check=False) or None
        )
        problems = found(self.report, "not-published")
        self.assertEqual(len(problems), 1, self.report.lines)
        self.assertIn(message, problems[0])
        self.assertTrue(self.report.attention)
        # still linked
        self.assertEqual(git(checkout, "config", "oss-sidecar.store"), store)

    def test_not_private_is_not_pushed_and_not_deleted(self):
        self.gh.answer(READ, {**REPO, "private": False, "visibility": "public"})
        checkout = self.make_checkout()
        store = self.new(checkout)
        self.assert_not_pushed(store, checkout, "not private")
        self.assertIn("not deleted", found(self.report, "not-published")[0])
        self.assertFalse(any("DELETE" in c["args"] for c in self.gh.calls()))

    def test_another_repository_or_url_is_not_pushed(self):
        cases = (
            ({**REPO, "id": 8}, "another repository"),
            ({**REPO, "full_name": "me/other"}, "another repository"),
            (
                {**REPO, "clone_url": "https://elsewhere.example/me/foo-local.git"},
                "clone URL",
            ),
            ({**REPO, "visibility": None}, "not private"),
        )
        for number, (answer, message) in enumerate(cases, 1):
            with self.subTest(message):
                self.gh.answer(READ, answer)
                checkout = self.make_checkout(f"case-{number}/foo")
                store = self.new(checkout, name="foo-local")
                self.assert_not_pushed(store, checkout, message)

    def test_inexact_answers_are_not_pushed(self):
        cases = (
            ({**REPO, "id": 7.0}, "another repository"),
            ({**REPO, "id": True}, "another repository"),
            (
                {
                    **REPO,
                    "full_name": "ME/foo-local",
                    "clone_url": "https://github.com/ME/foo-local.git",
                },
                "another repository",
            ),
            ("[" * 100000 + "]" * 100000, "could not be read"),
        )
        for number, (answer, message) in enumerate(cases, 1):
            with self.subTest(message=message, number=number):
                self.gh.answer(READ, answer)
                checkout = self.make_checkout(f"case-{number}/foo")
                store = self.new(checkout, name="foo-local")
                self.assert_not_pushed(store, checkout, message)

    def test_a_float_creation_id_is_not_pushed(self):
        self.gh.answer(CREATE, {**REPO, "id": 7.0})  # the read-back answers 7
        checkout = self.make_checkout()
        store = self.new(checkout)
        self.assert_not_pushed(store, checkout, "no repository ID")
        self.assertEqual(self.gh.called(READ), [])

    def test_a_clone_url_differing_only_in_case_is_not_pushed(self):
        self.gh.answer(READ, {**REPO, "clone_url": URL.replace("me/", "ME/")})
        checkout = self.make_checkout()
        store = self.new(checkout)
        self.assert_not_pushed(store, checkout, "clone URL")

    def test_a_creation_under_another_name_is_not_pushed(self):
        self.gh.answer(CREATE, {**REPO, "full_name": "me/foo-local-1"})
        checkout = self.make_checkout()
        store = self.new(checkout)
        self.assert_not_pushed(store, checkout, "another name")
        self.assertEqual(self.gh.called(READ), [])

    def test_a_server_error_may_have_created_it(self):
        self.gh.answer(
            CREATE,
            {"errors": [{"message": "name already exists on this account"}]},
            rc=1,
            err="gh: upstream said (HTTP 422) earlier; Server Error (HTTP 502)",
        )
        checkout = self.make_checkout()
        store = self.new(checkout)
        self.assert_not_pushed(store, checkout, "may exist now")
        problem = found(self.report, "not-published")[0]
        self.assertNotIn("name already exists", problem)

    def test_a_push_url_set_after_origin_stops_the_push(self):
        invoke = remote.git.invoke

        def add_push_url(args, cwd, **options):
            proc = invoke(args, cwd, **options)
            if args[:2] == ["remote", "add"]:
                invoke(
                    ["config", "remote.origin.pushurl", "/elsewhere"], cwd, **options
                )
            return proc

        checkout = self.make_checkout()
        with mock.patch.object(remote.git, "invoke", side_effect=add_push_url):
            store = self.new(checkout)
        problem = found(self.report, "not-published")[0]
        self.assertIn("remote.origin.pushurl", problem)
        self.assertIn("nothing was pushed", problem)
        self.assertEqual(self.server_refs(), "")
        self.assertEqual(git(store, "config", "--local", "remote.origin.url"), URL)

    def test_a_branch_name_is_kept_exactly(self):
        git(self.tmp, "config", "--global", "init.defaultBranch", "main\u00a0")
        store = self.new(self.make_checkout())
        self.assertIn("refs/heads/main\u00a0 ", self.server_refs())
        upstream = sh(
            ["git", "rev-parse", "--abbrev-ref", "main\u00a0@{upstream}"], store
        ).stdout  # git() would strip the space
        self.assertEqual(upstream, "origin/main\u00a0\n".encode())

    def test_a_failed_upstream_says_what_is_left(self):
        invoke = remote.git.invoke

        def fail_upstream(args, cwd, **options):
            if args[:1] == ["branch"]:
                return remote.subprocess.CompletedProcess(args, 1, b"", b"")
            return invoke(args, cwd, **options)

        checkout = self.make_checkout()
        with mock.patch.object(remote.git, "invoke", side_effect=fail_upstream):
            store = self.new(checkout)
        problem = found(self.report, "not-published")[0]
        self.assertIn("origin/main holds it", problem)
        self.assertIn("--set-upstream-to=origin/main", problem)
        self.assertIn("refs/heads/main", self.server_refs())
        self.assertEqual(
            git(store, "rev-parse", "refs/remotes/origin/main"),
            git(store, "rev-parse", "HEAD"),
        )

    def test_push_env_keeps_only_the_hosts_own_token(self):
        with mock.patch.dict(
            os.environ,
            {"GH_TOKEN": "t", "GH_ENTERPRISE_TOKEN": "e", "GIT_CONFIG_COUNT": "1"},
        ):
            self.assertEqual(remote.push_env("github.com")["GH_TOKEN"], "t")
            other = remote.push_env("ghe.example")
        self.assertNotIn("GH_TOKEN", other)
        self.assertNotIn("GH_ENTERPRISE_TOKEN", other)
        self.assertNotIn("GIT_CONFIG_COUNT", other)
        self.assertEqual(
            (other["GIT_CONFIG_GLOBAL"], other["GIT_CONFIG_NOSYSTEM"]),
            (os.devnull, "1"),
        )

    def test_a_refused_creation(self):
        # What gh 2.106.1 wrote for a name already taken on github.com.
        self.gh.answer(
            CREATE,
            '{"message":"Repository creation failed.","errors":[{"resource":"Repository",'
            '"code":"custom","field":"name","message":"name already exists on this account"}],'
            '"documentation_url":"https://docs.github.com/rest/repos/repos'
            '#create-a-repository-for-the-authenticated-user","status":"422"}',
            rc=1,
            err="gh: Repository creation failed. (HTTP 422)",
        )
        checkout = self.make_checkout()
        store = self.new(checkout)
        self.assert_not_pushed(store, checkout, "refused to create")
        problem = found(self.report, "not-published")[0]
        self.assertIn(
            "gh: Repository creation failed. (HTTP 422): name already exists on this account;",
            problem,
        )
        self.assertIn("to finish by hand", problem)
        self.assertIn(f"remote add origin {URL}", problem)
        self.assertEqual(self.gh.called(READ), [])

    def test_a_refusal_with_a_scope_to_request(self):
        self.gh.answer(
            CREATE,
            '{"message": "Not Found"}',
            rc=1,
            err=f"gh: Not Found (HTTP 404)\n{GH_SCOPE_HINT}\n",
        )
        checkout = self.make_checkout()
        store = self.new(checkout)
        self.assert_not_pushed(store, checkout, "refused to create")
        self.assertIn(
            'gh: Not Found (HTTP 404); gh: This API operation needs the "repo" scope.'
            " To request it, run: gh auth refresh -h github.com -s repo;",
            found(self.report, "not-published")[0],
        )

    def test_reasons_come_before_a_scope_to_request(self):
        self.gh.answer(
            CREATE,
            '{"message": "Forbidden", "errors": [{"message": "why"}]}',
            rc=1,
            err=f"gh: Forbidden (HTTP 403)\n{GH_SCOPE_HINT}\n",
        )
        checkout = self.make_checkout()
        store = self.new(checkout)
        self.assert_not_pushed(store, checkout, "refused to create")
        self.assertIn(
            "gh: Forbidden (HTTP 403): why; gh: This API operation",
            found(self.report, "not-published")[0],
        )

    def test_an_unknown_outcome_with_a_scope_to_request(self):
        # gh 2.106.1 gives a list of errors without the status when the body
        # has no message, so the outcome is unknown.
        self.gh.answer(
            CREATE, '{"errors": ["x"]}', rc=1, err=f"gh: x\n{GH_SCOPE_HINT}\n"
        )
        checkout = self.make_checkout()
        store = self.new(checkout)
        self.assert_not_pushed(store, checkout, "may exist now")
        self.assertIn(
            "failed: gh: x; gh: This API operation",
            found(self.report, "not-published")[0],
        )

    def test_a_refusal_without_a_message(self):
        # gh 2.106.1 gives only the status when the body is not sent as JSON.
        self.gh.answer(CREATE, "<html>Bad request</html>", rc=1, err="gh: HTTP 422")
        checkout = self.make_checkout()
        store = self.new(checkout)
        self.assert_not_pushed(store, checkout, "refused to create")
        self.assertIn("gh: HTTP 422;", found(self.report, "not-published")[0])

    def test_a_refusal_hides_url_credentials(self):
        self.gh.answer(
            CREATE,
            rc=1,
            err="gh: Validation Failed, see https://u:secret@x.example/ (HTTP 422)",
        )
        checkout = self.make_checkout()
        store = self.new(checkout)
        self.assert_not_pushed(store, checkout, "refused to create")
        problem = found(self.report, "not-published")[0]
        self.assertIn("see https://x.example/ (HTTP 422);", problem)
        self.assertNotIn("secret", problem)

    def test_a_creation_without_an_answer_may_exist(self):
        self.gh.answer(CREATE, REPO, sleep=2)
        run = remote.github.run

        # Only the creation gets the short limit: the fake gh, a Python script,
        # can take longer than that to start under load.
        def run_with_short_creation(executable, args, *, timeout, **options):
            if "user/repos" in args:
                timeout = 0.5
            return run(executable, args, timeout=timeout, **options)

        with mock.patch.object(
            remote.github, "run", side_effect=run_with_short_creation
        ):
            checkout = self.make_checkout()
            store = self.new(checkout)
        self.assert_not_pushed(store, checkout, "may exist now")

    def test_config_a_hook_added_stops_before_creation(self):
        self.install_hook(
            self.tmp,
            "post-commit",
            "#!/bin/sh\ngit config remote.origin.pushurl /elsewhere\n",
        )
        checkout = self.make_checkout()
        self.new(checkout)
        self.assertIn("remote.origin.pushurl", found(self.report, "not-published")[0])
        self.assertEqual(self.gh.called(CREATE), [])
        self.assertEqual(self.server_refs(), "")

    def test_a_failed_push_keeps_origin_and_says_the_outcome_is_unknown(self):
        self.fake_transport(fail=True)
        checkout = self.make_checkout()
        store = self.new(checkout)
        self.assertEqual(git(store, "config", "--local", "remote.origin.url"), URL)
        problem = found(self.report, "not-published")[0]
        self.assertIn("unknown", problem)
        head = git(store, "rev-parse", "HEAD")
        # the recorded commit, not the branch
        self.assertIn(f"push origin {head}:refs/heads/main", problem)
        self.assertIn(f"prints only {URL}", problem)

    def test_gh_gives_credentials_for_that_host_alone(self):
        store = self.make_sidecar()
        plan = Plan(self.gh.path, TARGET, "https")
        with mock.patch.dict(os.environ, {"GH_DEBUG": "api", "DEBUG": "1"}):
            env = remote.push_env("github.com")
        for host, has_token in (
            ("github.com", True),
            ("elsewhere.example", False),
            ("github.com:8443", False),
        ):
            with self.subTest(host):
                proc = sh(
                    ["git", *remote.transport_config(plan), "credential", "fill"],
                    store,
                    check=False,
                    input=f"protocol=https\nhost={host}\n\n".encode(),
                    env=env,
                )
                self.assertEqual(b"password=token" in proc.stdout, has_token)
        calls = self.gh.called(CREDENTIAL)
        self.assertEqual(
            [c["stdin"].split("\n")[:2] for c in calls],
            [["protocol=https", "host=github.com"]],
        )
        self.assertFalse(calls[0]["env"]["GH_DEBUG"] or calls[0]["env"]["DEBUG"])

    def test_declining_or_no_terminal_writes_nothing(self):
        checkout = self.make_checkout()
        with self.assertRaisesRegex(create.CreateError, "not confirmed"):
            self.new(checkout, answer="n")
        with self.assertRaisesRegex(create.CreateError, "no terminal"):
            self.new(checkout, interactive=False)
        self.assertFalse(os.path.exists(os.path.join(self.work, "foo-local")))
        self.assertEqual(self.gh.called(CREATE), [])

    def test_the_cli_exits_1_when_publication_fails_and_the_link_succeeds(self):
        self.gh.answer(READ, {**REPO, "visibility": "public", "private": False})
        checkout = self.make_checkout()
        with (
            mock.patch("sys.stdin.isatty", return_value=True),
            mock.patch("builtins.input", return_value="y"),
        ):
            code, out, err = run_cli(self.work, "new", checkout, "--remote")
        self.assertEqual(code, 1, err)
        self.assertIn("not-published", out)
        self.assertIn("created", out)
        self.assertEqual(
            git(checkout, "config", "oss-sidecar.store"),
            os.path.join(self.work, "foo-local"),
        )

    def test_the_cli_exits_2_when_publication_and_the_link_both_fail(self):
        self.gh.answer(READ, {**REPO, "visibility": "public", "private": False})
        checkout = self.make_checkout()
        with (
            mock.patch("sys.stdin.isatty", return_value=True),
            mock.patch("builtins.input", return_value="y"),
            mock.patch(
                "oss_sidecar.link.connect", side_effect=create.link.LinkError("boom")
            ),
        ):
            code, _, err = run_cli(self.work, "new", checkout, "--remote")
        self.assertEqual(code, 2)
        self.assertIn("not-published", err)
        self.assertIn("sidecar link", err)


if __name__ == "__main__":
    unittest.main()
