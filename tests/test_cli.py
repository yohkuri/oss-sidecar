import os
import subprocess
import unittest
from unittest import mock

from helpers import RepoTestCase, present, run_cli, sh, write_launcher


class ExitCodeTest(RepoTestCase):
    def test_an_unexpected_error_exits_2_with_its_traceback(self):
        with mock.patch("oss_sidecar.where.store", side_effect=RuntimeError("boom")):
            code, out, err = run_cli(self.work, "where", "store")
        self.assertEqual((code, out), (2, ""))
        self.assertIn("Traceback", err)
        self.assertIn("RuntimeError: boom", err)

    def test_an_unexpected_error_in_codex_exits_2(self):
        with mock.patch(
            "oss_sidecar.codex_launch.main", side_effect=RuntimeError("boom")
        ):
            code, _, err = run_cli(self.work, "codex")
        self.assertEqual(code, 2)
        self.assertIn("RuntimeError: boom", err)

    def test_an_interrupt_exits_130(self):
        for argv, target in (
            (("where", "store"), "oss_sidecar.where.store"),
            (("codex",), "oss_sidecar.codex_launch.main"),
        ):
            with (
                self.subTest(argv=argv),
                mock.patch(target, side_effect=KeyboardInterrupt),
            ):
                self.assertEqual(run_cli(self.work, *argv)[0], 130)

    def launcher(self) -> str:
        exe = os.path.join(self.tmp, "bin", "sidecar")
        write_launcher(exe)
        return exe

    def run_without_reader(self, argv: list[str], stream: str) -> tuple[int, str]:
        """argv's exit code and the other stream, with no reader on stream
        from the start."""
        read, write = os.pipe()
        os.close(read)
        to_stdout = stream == "stdout"
        with subprocess.Popen(
            argv,
            cwd=self.work,
            stdout=write if to_stdout else subprocess.PIPE,
            stderr=subprocess.PIPE if to_stdout else write,
        ) as proc:
            os.close(write)
            other = proc.stderr if to_stdout else proc.stdout
            text = present(other).read().decode()
            return proc.wait(), text

    def assert_quiet(self, text: str) -> None:
        for word in ("Traceback", "BrokenPipe", "Exception ignored"):
            self.assertNotIn(word, text)

    def test_stdout_with_no_reader_exits_2(self):
        exe = self.launcher()
        for argv in (
            ["--help"],
            ["setup", "git", "--exe", exe],
            ["doctor", "--global"],
        ):
            with self.subTest(argv=argv):
                code, err = self.run_without_reader([exe, *argv], "stdout")
                self.assertEqual(code, 2)
                self.assert_quiet(err)

    def test_stderr_with_no_reader_exits_2(self):
        exe = self.launcher()
        for argv in (["where", "store", "x"], ["where", "store"]):
            with self.subTest(argv=argv):
                code, out = self.run_without_reader([exe, *argv], "stderr")
                self.assertEqual((code, out), (2, ""))

    def test_a_closed_stdout_is_not_an_error(self):
        proc = sh(
            ["sh", "-c", 'exec "$0" --version >&-', self.launcher()],
            self.work,
            check=False,
        )
        self.assertEqual(proc.returncode, 0)
        self.assert_quiet(proc.stderr.decode())


if __name__ == "__main__":
    unittest.main()
