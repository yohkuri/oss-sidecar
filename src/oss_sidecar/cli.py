"""The `sidecar` command line.

Exit codes: see EPILOG.
"""

from __future__ import annotations

import argparse
import contextlib
import json
import os
import shutil
import sys
import traceback

from . import __version__, git, link, locate, ownership, prelude, unlink, where
from . import agents as ag
from . import connection as conn
from . import manifest as mf
from .modules import guard
from .report import Report, one_line

EPILOG = """\
Every command exits 0 when nothing needs attention, 1 when something does, 2
when it could not do its work, and 130 when interrupted. guard exits 1 to
stop the Git command, hook always exits 0, and codex exits 2 when it does
not start Codex and otherwise as Codex does.

Commands: https://github.com/yohkuri/oss-sidecar#commands
"""


def _parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(
        prog="sidecar",
        description="Link a public checkout to a private sidecar repository.",
        epilog=EPILOG,
        formatter_class=argparse.RawDescriptionHelpFormatter,
    )
    p.add_argument("--version", action="version", version=f"oss-sidecar {__version__}")
    sub = p.add_subparsers(dest="command", required=True, metavar="<command>")

    s = sub.add_parser(
        "new", help="create a sidecar from a template beside the checkout, and link it"
    )
    adopt = sub.add_parser(
        "adopt", help="add a manifest to an existing sidecar, and link it"
    )
    adopt.add_argument("store", metavar="sidecar", help="the sidecar")
    for parser, template_help in (
        (s, "a template in ~/.config/oss-sidecar/templates/"),
        (adopt, "take the manifest's modules from this template"),
    ):
        parser.add_argument("checkout", help="the public checkout")
        parser.add_argument(
            "--public", metavar="<id>", help="the public repository as host/owner/name"
        )
        parser.add_argument("--template", metavar="<name>", help=template_help)
    s.add_argument(
        "--name",
        metavar="<dir>",
        help="the sidecar's directory name (default: the checkout's, with -local)",
    )
    s.add_argument(
        "--remote",
        action="store_true",
        help="also create its GitHub repository, private, and push to it",
    )

    s = sub.add_parser("link", help="create or repair the connection (idempotent)")
    s.add_argument(
        "checkout", nargs="?", help="the checkout, when run from the sidecar"
    )
    s.add_argument(
        "--allow-name",
        action="store_true",
        help="let the guard pass the sidecar's directory name in this clone",
    )

    unlink_parser = sub.add_parser(
        "unlink", help="remove the clone's link and the items the tool owns"
    )

    s = sub.add_parser(
        "doctor",
        help="say what is wrong with the link, the connection and the sidecar; changes nothing",
    )
    s.add_argument(
        "--global",
        dest="include_global",
        action="store_true",
        help="also check the hook registration of each agent and of Git",
    )
    s.add_argument(
        "--codex-live",
        action="store_true",
        help="with --global, ask Codex (codex app-server) whether it runs the hooks; Codex writes its own logs and databases",
    )

    s = sub.add_parser(
        "where",
        help="print the sidecar's or the checkout's root, for scripts in the sidecar",
    )
    what = s.add_subparsers(dest="what", required=True, metavar="<what>")
    what.add_parser("store", help="print the root of the linked sidecar")
    what.add_parser("public", help="print the root of the checkout").add_argument(
        "checkout", nargs="?", help="check this checkout and print its root"
    )

    # Listed for --help only: main routes `hook` before parsing.
    s = sub.add_parser("hook", help="entrypoint for the agent hooks (always exits 0)")
    s.add_argument("agent", choices=list(ag.AGENTS))
    s.add_argument("event")

    s = sub.add_parser(
        "handoff", help="check the current branch's handoff note, or lint every note"
    )
    s.add_argument(
        "action",
        choices=["check", "lint"],
        help="check: the current branch's note; lint: every note",
    )

    s = sub.add_parser(
        "tr",
        help="list, record, promote or prune the translations of the public documents",
    )
    s.set_defaults(dry_run=False)
    tr = s.add_subparsers(dest="action", required=True, metavar="<action>")
    status = tr.add_parser(
        "status", help="list each public document with the state of its translation"
    )
    record = tr.add_parser(
        "record",
        help="record the translation of a document, made for the source with this SHA-256",
    )
    record.add_argument("source", metavar="src", help="the public document translated")
    record.add_argument(
        "--source-sha",
        required=True,
        metavar="<sha>",
        help="the SHA-256 of the source bytes translated",
    )
    promote = tr.add_parser(
        "promote",
        help="copy matching translations from other sets into this branch's set",
    )
    prune = tr.add_parser(
        "prune",
        help="remove translations that sets of no branch hold and other sets keep",
    )
    for parser in (status, promote):
        parser.add_argument(
            "sources", nargs="*", metavar="src", help="only these documents"
        )
    for parser in (unlink_parser, promote, prune):
        parser.add_argument(
            "--dry-run",
            action="store_true",
            help="print the actions without taking them",
        )

    s = sub.add_parser(
        "guard", help="entrypoint for the Git hooks; exits 1 to stop the Git command"
    )
    s.add_argument(
        "hook", metavar="<git-hook>", help="the Git hook, such as pre-commit"
    )
    s.add_argument("args", nargs=argparse.REMAINDER, help="the hook's arguments")

    # Listed for --help only: main routes `codex` before parsing, so Codex gets its arguments as given.
    sub.add_parser(
        "codex",
        help="check .codex/, then start Codex with --add-dir <sidecar> for a new session",
    )

    s = sub.add_parser(
        "setup",
        help="print the global hook snippet for an agent, or the Git config for the guard",
    )
    s.add_argument(
        "agent",
        choices=[*ag.AGENTS, "git"],
        help="the agent, or git for the guard",
    )
    s.add_argument(
        "--exe",
        metavar="<path>",
        help="the sidecar executable the hooks run (default: the one on PATH)",
    )
    return p


def executable(exe: str | None) -> str:
    """The absolute path of the sidecar executable registered hooks run."""
    name = exe or "sidecar"
    exe = os.path.expanduser(exe) if exe and os.sep in exe else shutil.which(name)
    if exe is None:
        raise locate.NotFound(f"{name} is not on PATH; pass --exe with its path")
    exe = os.path.abspath(exe)
    # The registered command exits 0 when the executable is missing, so a wrong path would fail unnoticed.
    if not prelude.executable_file(exe):
        raise locate.NotFound(f"{exe} is not an executable file")
    return exe


def setup(agent: str, exe: str | None) -> dict:
    """The JSON to merge into the agent's user configuration. The tool never
    writes global agent configuration itself."""
    exe = executable(exe)
    return ag.AGENTS[agent].snippet(
        lambda event: {
            "type": "command",
            "command": prelude.agent(agent, event, exe),
            "timeout": ag.timeout(event),
        }
    )


def _config_value(value: str) -> str:
    """value quoted for a Git config file, where `;` and `#` would start a
    comment, with the escapes Git reads back."""
    escaped = (
        value.replace("\\", "\\\\")
        .replace('"', '\\"')
        .replace("\n", "\\n")
        .replace("\t", "\\t")
    )
    return '"' + escaped + '"'


def setup_git(exe: str | None, *, scripts: bool = False) -> str:
    """The lines to add to your global Git config (`git config --global
    --edit`). The tool never edits your Git config itself.

    With scripts, for a Git older than 2.54, one hook script per event
    instead. Git appends `"$@"` to a config-based command; a script passes
    its own arguments on the same way."""
    return _setup_git(executable(exe), scripts=scripts)


def _setup_git(exe: str, *, scripts: bool) -> str:
    if scripts:
        return "\n\n".join(
            f"# {event}\n{prelude.git_guard_script(event, exe)}"
            for event in guard.EVENTS
        )
    lines = []
    for event in guard.EVENTS:
        lines += [
            f'[hook "{guard.HOOK_PREFIX}{event}"]',
            f"\tevent = {event}",
            f"\tcommand = {_config_value(prelude.git_guard(event, exe))}",
        ]
    return "\n".join(lines)


def print_setup_git(exe: str | None) -> None:
    """The config entries, or on a Git without config-based hooks the hook scripts and how to place them."""
    old = git.version() < guard.CONFIG_HOOKS
    exe = executable(exe)
    print(_setup_git(exe, scripts=old))
    if old:
        needed = ".".join(map(str, guard.CONFIG_HOOKS))
        print(
            f"sidecar setup: this Git is older than {needed} and runs no hooks from the config. "
            "Put each command above in the hook of that name in your global core.hooksPath, as the whole script "
            "after #!/bin/sh. Where pre-commit, pre-merge-commit or commit-msg is already there, rename it and run "
            "it first from the new script, keeping its failure: a line such as "
            '`"$(dirname "$0")"/commit-msg.orig "$@" || exit $?` before the command. Not so for pre-push: '
            "the hook already there would use up the refs on standard input and leave the guard none to check. "
            "Rename it to pre-push.orig and use the script below after #!/bin/sh instead, which gives both hooks "
            "the same standard input. A global core.hooksPath replaces each repository's .git/hooks, "
            "and a repository's own core.hooksPath replaces it.\n\n"
            f"{prelude.chained_pre_push(exe)}",
            file=sys.stderr,
        )


def _module_store(
    cwd: str, module: str, kept: str, *, worktree: str | None
) -> tuple[str, mf.Manifest, str | None]:
    """The sidecar, its manifest with the module on, and the linked worktree,
    or None in the sidecar. worktree names the action that needs a linked
    worktree, if one does."""
    root, linked = where.store_or_link(cwd)
    if linked is None:
        if worktree:
            raise locate.NotFound(f"{worktree}; run it in a linked checkout")
        store, manifest = root, mf.load(root)
        top = None
    else:
        target = where.checked_link(root, linked)
        store, manifest, top = target.store, target.manifest, root
    manifest.require_supported()
    if module in manifest.invalid:
        raise mf.ManifestError(
            f"{manifest.path}: [{module}] {manifest.invalid[module]}"
        )
    if getattr(manifest, module) is None:
        raise mf.ManifestError(
            f"{manifest.path}: no [{module}] table, so the sidecar keeps no {kept}"
        )
    return store, manifest, top


@git.per_command
def run_handoff(action: str, cwd: str, report: Report) -> None:
    from .modules import handoff

    git.forbid_lazy_fetch()
    needs = (
        "handoff check compares a note with a worktree" if action == "check" else None
    )
    store, manifest, top = _module_store(cwd, "handoff", "notes", worktree=needs)
    if action == "check":
        assert top is not None
        handoff.check(top, store, report)
    else:
        assert manifest.handoff is not None
        handoff.lint_all(store, manifest.handoff, report)


@git.per_command
def run_tr(args: argparse.Namespace, cwd: str, report: Report) -> None:
    from .modules import translations as tr

    git.forbid_lazy_fetch()
    store, manifest, top = _module_store(
        cwd,
        "translations",
        "translations",
        worktree="sidecar tr reads the public documents of a worktree",
    )
    assert top is not None and manifest.translations is not None
    settings = manifest.translations
    report.dry_run = args.dry_run
    if args.action == "status":
        tr.status(top, cwd, store, settings, args.sources, report)
    elif args.action == "record":
        tr.record(top, cwd, store, settings, args.source, args.source_sha, report)
    elif args.action == "promote":
        tr.promote(top, cwd, store, settings, args.sources, report)
    else:
        tr.prune(top, store, report)


def run_guard(hook: str, args: list[str], cwd: str) -> int:
    """Exit 0 to let the Git command go on, 1 to stop it."""
    is_push = hook == "pre-push"
    try:
        problems = guard.run(
            hook, args, cwd, sys.stdin.buffer.read() if is_push else b""
        )
    except guard.Stop as e:
        print(
            f"sidecar guard: {hook} stopped, since the guard cannot check it: {e}",
            file=sys.stderr,
        )
        return 1
    if not problems:
        return 0
    for problem in problems:
        print(f"sidecar guard: {problem}", file=sys.stderr)
    fix = (
        "Fix the reported commits, destination ref names or tag messages"
        if is_push
        else "Remove them"
    )
    print(
        f"sidecar guard: {hook} stopped; the {'push' if is_push else 'commit'} would carry the sidecar's traces "
        f"into the public repository. {fix}, or, for a directory name meant to be public, run sidecar link --allow-name",
        file=sys.stderr,
    )
    return 1


def run_create(args: argparse.Namespace, report: Report) -> int | None:
    from . import create
    from . import template as tpl

    try:
        if args.command == "new":
            create.new(
                args.checkout,
                name=args.name,
                public=args.public,
                template=args.template,
                remote=args.remote,
                report=report,
            )
        else:
            create.adopt(
                args.store,
                args.checkout,
                public=args.public,
                template=args.template,
                report=report,
            )
    except (create.CreateError, tpl.TemplateError) as e:
        return _command_failed(args.command, e, report)
    return None


def _command_failed(command: str, error: Exception, report: Report) -> int:
    report.print(sys.stderr)  # what was done before the error
    print(one_line(f"sidecar {command}: {error}"), file=sys.stderr)
    return 2


def main(argv: list[str] | None = None) -> int:
    argv = sys.argv[1:] if argv is None else argv
    # before argparse, so the hook always exits 0, as through entry.main
    if argv[:1] == ["hook"]:
        from . import hook

        return hook.main(argv[1:])
    # Python would exit 1 on an uncaught exception and 120 when its flush at
    # exit fails, which a script would read as "needs attention" or not at all.
    # argparse's SystemExit passes with its own code, unless the flush fails.
    try:
        try:
            return _run(argv)
        finally:
            for stream in (sys.stdout, sys.stderr):
                if stream is not None:  # None when started with its fd closed
                    stream.flush()
    except KeyboardInterrupt:
        return 130
    except BrokenPipeError:
        # whoever read stdout or stderr has gone, so nothing more can be said
        _discard_output()
        return 2
    except Exception:  # noqa: BLE001 - any failure is a 2, with its traceback
        try:
            traceback.print_exc()
        except OSError:
            _discard_output()
        return 2


def _discard_output() -> None:
    """Point stdout and stderr at /dev/null, so that Python's flush at exit
    does not fail on a pipe whose reader has gone."""
    with contextlib.suppress(OSError, ValueError):
        devnull = os.open(os.devnull, os.O_WRONLY)
        for stream in (sys.stdout, sys.stderr):
            if stream is not None:
                with contextlib.suppress(OSError, ValueError):
                    os.dup2(devnull, stream.fileno())


def _run(argv: list[str]) -> int:
    if argv[:1] == ["codex"]:
        from . import codex_launch

        return codex_launch.main(argv[1:])
    parser = _parser()
    args = parser.parse_args(argv)
    cwd = os.getcwd()
    report = Report()
    try:
        if args.command == "guard":
            return run_guard(args.hook, args.args, cwd)
        if args.command in ("new", "adopt"):
            if (status := run_create(args, report)) is not None:
                return status
        elif args.command == "link":
            link.run(args.checkout, cwd, report=report, allow_name=args.allow_name)
        elif args.command == "unlink":
            unlink.run(cwd, dry_run=args.dry_run, report=report)
        elif args.command == "handoff":
            run_handoff(args.action, cwd, report)
        elif args.command == "tr":
            from .modules.translations import TranslationError

            try:
                run_tr(args, cwd, report)
            except TranslationError as e:
                return _command_failed(args.command, e, report)
        elif args.command == "doctor":
            if args.codex_live and not args.include_global:
                parser.error("--codex-live needs --global")
            from . import doctor  # not for `guard`, which runs on every commit

            doctor.run(
                cwd,
                include_global=args.include_global,
                codex_live=args.codex_live,
                report=report,
            )
        elif args.command == "where":
            if args.what == "store":
                print(where.store(cwd))
            else:
                print(where.public(cwd, args.checkout))
            return 0
        elif args.command == "setup":
            if args.agent == "git":
                print_setup_git(args.exe)
            else:
                print(json.dumps(setup(args.agent, args.exe), indent=2))
            return 0
        else:  # pragma: no cover - argparse rejects unknown commands
            return 2
    except (
        link.LinkError,
        unlink.UnlinkError,
        locate.NotFound,
        mf.ManifestError,
        git.GitError,
        conn.ConflictError,
        ownership.RecordError,
        OSError,
        UnicodeError,
    ) as e:
        return _command_failed(args.command, e, report)
    except EOFError:
        print(f"sidecar {args.command}: no answer", file=sys.stderr)
        return 2
    report.print()
    if report.incomplete:
        return 2
    return 1 if report.attention else 0


if __name__ == "__main__":  # pragma: no cover
    sys.exit(main())
