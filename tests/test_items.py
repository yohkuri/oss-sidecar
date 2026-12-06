import os
from unittest import mock

from helpers import RepoTestCase, git, write

from oss_sidecar import connection as conn
from oss_sidecar import items, ownership


def ignored():
    return True


def not_ignored():
    return False


def never_asked():
    raise AssertionError("ignored() was asked")


class ItemsTestCase(RepoTestCase):
    def setUp(self):
        super().setUp()
        self.checkout = self.make_checkout()
        self.store = os.path.join(self.work, "foo-local")
        self.record = ownership.empty()

    def track(self, name: str, text: str) -> None:
        write(os.path.join(self.checkout, name), text)
        git(self.checkout, "add", "-A")
        git(self.checkout, "commit", "-q", "-m", "track")


class GeminiTest(ItemsTestCase):
    def setUp(self):
        super().setUp()
        self.path = os.path.join(self.checkout, conn.GEMINI)
        self.want = os.path.join(self.store, conn.CONFIG_MD)

    def inspect(self, ignored=ignored):
        return items.inspect_gemini(self.checkout, self.record, self.store, ignored)

    def own(self, target, **extra):
        ownership.put_item(
            self.record,
            {
                "path": conn.GEMINI,
                "kind": "symlink",
                "target": target,
                "state": "done",
                **extra,
            },
        )

    def test_tracked_is_decided_before_ignore(self):
        self.track(conn.GEMINI, "project rules\n")
        self.assertEqual(self.inspect(never_asked).kind, items.TRACKED)

    def test_not_ignored(self):
        self.assertEqual(self.inspect(not_ignored).kind, items.NOT_IGNORED)

    def test_absent_keeps_the_record(self):
        self.own(self.want)
        found = self.inspect()
        self.assertEqual(found.kind, items.ABSENT)
        self.assertEqual(found.item["target"], self.want)

    def test_ok(self):
        self.own(self.want)
        os.symlink(self.want, self.path)
        self.assertEqual(self.inspect().kind, items.OK)

    def test_a_pending_record_takes_what_the_tool_would_write(self):
        self.own("/old", state="pending")
        os.symlink(self.want, self.path)
        self.assertEqual(self.inspect().kind, items.OK)

    def test_stale(self):
        self.own("/old")
        os.symlink("/old", self.path)
        found = self.inspect()
        self.assertEqual((found.kind, found.current), (items.STALE, "/old"))

    def test_used(self):
        os.symlink(self.want, self.path)
        self.assertEqual(self.inspect().kind, items.USED)

    def test_a_record_naming_another_target_does_not_own_it(self):
        self.own("/old")
        os.symlink(self.want, self.path)
        self.assertEqual(self.inspect().kind, items.USED)

    def test_foreign(self):
        write(self.path, "mine\n")
        found = self.inspect()
        self.assertEqual((found.kind, found.current), (items.FOREIGN, None))


class CodexTest(ItemsTestCase):
    def setUp(self):
        super().setUp()
        self.directory = os.path.join(self.checkout, conn.CODEX_DIR)
        self.config = os.path.join(self.directory, conn.CODEX_CONFIG)
        self.want = conn.codex_config(self.store)
        self.previous = os.path.join(self.work, "old-local")

    def inspect(self, ignored=ignored, previous=None):
        return items.inspect_codex(
            self.checkout, self.record, self.store, previous, ignored
        )

    def make(self, content: bytes) -> None:
        os.mkdir(self.directory)
        with open(self.config, "wb") as f:
            f.write(content)

    def own(self, content: bytes) -> None:
        """Record the directory as made by the tool with content."""
        ownership.put_item(
            self.record,
            {
                "path": conn.CODEX_DIR,
                "kind": "codex",
                "state": "done",
                "sha256": ownership.sha256(content),
                **ownership.dir_fingerprint(self.directory),
            },
        )

    def test_tracked_is_decided_before_ignore(self):
        self.track(os.path.join(conn.CODEX_DIR, conn.CODEX_CONFIG), "model = 'x'\n")
        self.assertEqual(self.inspect(never_asked).kind, items.TRACKED)

    def test_a_symlink_is_decided_before_ignored_is_asked(self):
        os.mkdir(os.path.join(self.work, "elsewhere"))
        os.symlink(os.path.join(self.work, "elsewhere"), self.directory)
        self.assertEqual(self.inspect(never_asked).kind, items.NOT_DIR)

    def test_a_file_is_not_a_directory(self):
        write(self.directory, "x\n")
        self.assertEqual(self.inspect(never_asked).kind, items.NOT_DIR)

    def test_not_ignored(self):
        self.assertEqual(self.inspect(not_ignored).kind, items.NOT_IGNORED)

    def test_a_symlink_that_appears_while_git_is_asked(self):
        os.mkdir(self.directory)
        ownership.put_item(
            self.record, {"path": conn.CODEX_DIR, "kind": "codex", "state": "pending"}
        )
        elsewhere = os.path.join(self.work, "elsewhere")
        os.mkdir(elsewhere)

        def ignored():
            os.rmdir(self.directory)
            os.symlink(elsewhere, self.directory)
            return True

        self.assertEqual(self.inspect(ignored).kind, items.NOT_DIR)

    def test_absent(self):
        self.assertEqual(self.inspect().kind, items.ABSENT)

    def test_used(self):
        self.make(self.want)
        self.assertEqual(self.inspect().kind, items.USED)

    def test_foreign(self):
        self.make(b"model = 'x'\n")
        self.assertEqual(self.inspect().kind, items.FOREIGN)

    def test_a_recorded_directory_replaced_since_is_foreign(self):
        self.make(self.want)
        self.own(self.want)
        os.rename(self.directory, self.directory + ".old")
        self.make(b"model = 'x'\n")
        self.assertEqual(self.inspect().kind, items.FOREIGN)

    def test_an_unreadable_directory_in_place_of_the_tools_is_foreign(self):
        self.make(self.want)
        self.own(self.want)
        os.rename(self.directory, self.directory + ".old")
        self.make(self.want)
        os.chmod(self.directory, 0)
        self.addCleanup(os.chmod, self.directory, 0o755)
        self.assertEqual(self.inspect().kind, items.FOREIGN)

    def test_the_content_is_made_only_when_needed(self):
        self.track(os.path.join(conn.CODEX_DIR, conn.CODEX_CONFIG), "model = 'x'\n")
        os.mkdir(os.path.join(self.work, "other"))
        other = os.path.join(self.work, "other")
        git(other, "init", "-q")
        with mock.patch(
            "oss_sidecar.connection.codex_config",
            side_effect=UnicodeEncodeError("utf-8", "", 0, 1, "x"),
        ):
            self.assertEqual(self.inspect().kind, items.TRACKED)
            found = items.inspect_codex(
                other, self.record, self.store, None, not_ignored
            )
            self.assertEqual(found.kind, items.NOT_IGNORED)

    def test_owned_and_ok(self):
        self.make(self.want)
        self.own(self.want)
        found = self.inspect()
        self.assertEqual(
            (found.kind, found.config, found.extra), (items.OWNED, items.OK, ())
        )

    def test_extra_names(self):
        self.make(self.want)
        self.own(self.want)
        write(os.path.join(self.directory, "rules", "x.rules"), "allow\n")
        write(os.path.join(self.directory, "a.toml"), "")
        found = self.inspect()
        self.assertEqual((found.config, found.extra), (items.OK, ("a.toml", "rules")))

    def test_missing(self):
        self.make(self.want)
        self.own(self.want)
        os.unlink(self.config)
        found = self.inspect()
        self.assertEqual((found.config, found.current), (items.MISSING, None))

    def test_the_recorded_content_is_stale(self):
        old = conn.codex_config(self.previous)
        self.make(old)
        self.own(old)
        found = self.inspect()
        self.assertEqual((found.config, found.current), (items.STALE, old))

    def test_the_previous_sidecars_content_is_stale(self):
        self.make(self.want)
        self.own(self.want)
        old = conn.codex_config(self.previous)
        with open(self.config, "wb") as f:
            f.write(old)
        self.assertEqual(self.inspect(previous=self.previous).config, items.STALE)
        self.assertEqual(self.inspect().config, items.CHANGED)

    def test_changed(self):
        self.make(self.want)
        self.own(self.want)
        with open(self.config, "wb") as f:
            f.write(b"sandbox_mode = 'danger-full-access'\n")
        self.assertEqual(self.inspect().config, items.CHANGED)

    def test_a_symlinked_config_is_changed_with_no_content(self):
        self.make(self.want)
        self.own(self.want)
        os.unlink(self.config)
        os.symlink(os.path.join(self.work, "elsewhere.toml"), self.config)
        found = self.inspect()
        self.assertEqual((found.config, found.current), (items.CHANGED, None))

    def test_a_pending_record_takes_an_empty_directory(self):
        os.mkdir(self.directory)
        ownership.put_item(
            self.record, {"path": conn.CODEX_DIR, "kind": "codex", "state": "pending"}
        )
        found = self.inspect()
        self.assertEqual((found.kind, found.config), (items.OWNED, items.MISSING))

    def test_a_pending_record_takes_the_previous_sidecars_content(self):
        old = conn.codex_config(self.previous)
        self.make(old)
        ownership.put_item(
            self.record, {"path": conn.CODEX_DIR, "kind": "codex", "state": "pending"}
        )
        self.assertEqual(self.inspect().kind, items.FOREIGN)
        found = self.inspect(previous=self.previous)
        self.assertEqual((found.kind, found.config), (items.OWNED, items.STALE))
