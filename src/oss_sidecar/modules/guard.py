"""`sidecar guard <git-hook>`: stop a commit that would carry the sidecar's
path, its directory name or a forbidden word into the public repository.

It runs from Git hooks in a clone with a link or with ownership records, and
reads Git's environment as the hook got it: `GIT_INDEX_FILE` names the index
being committed, a temporary one under `git commit -a`. Every match stops the
command, and so does a link the guard cannot verify. Git may still fetch a
partial clone's missing objects here: refusing would stop every commit that
touches one. See "guard" under Modules in docs/design.md.
"""

from __future__ import annotations

import codecs
import os
import re
from dataclasses import dataclass

from .. import connection as conn
from .. import git, link, ownership, unlink
from .. import manifest as mf
from ..link import ALLOW_KEY, STORE_KEY
from ..public import matches

# The hooks `sidecar setup git` registers, in the order Git runs them, and
# the prefix of their names in the Git config.
EVENTS = ("pre-commit", "pre-merge-commit", "commit-msg")
HOOK_PREFIX = "oss-sidecar-"
# The first Git that runs hooks from the config (`hook.<name>.command`).
CONFIG_HOOKS = (2, 54)
# Git's cut line under `commit --verbose` and `--cleanup=scissors`: it and
# everything below it, the diff, leave the message.
SCISSORS = "------------------------ >8 ------------------------"
# Characters `core.commentChar=auto` picks from (Git's builtin/commit.c).
AUTO_COMMENT = "#;@!$%^&|:"
# No item the tool creates is larger: a symlink target or a short config.toml.
ITEM_MAX = 4096
# Git takes a file for binary when a NUL byte is among its first 8000 bytes (xdiff-interface.c).
BINARY_PROBE = 8000
# `core.commentString`, before which Git reads only `core.commentChar`.
COMMENT_STRING = (2, 45)
_HUNK = re.compile(r"@@ -\d+(?:,(\d+))? \+(\d+)(?:,(\d+))? @@")
_REGULAR = ("100644", "100755")


class Stop(Exception):
    """The guard cannot check this commit, which stops it."""


@dataclass
class Word:
    label: str
    text: str
    # Also looked for in a message's comment lines, which Git keeps under
    # `commit -m`. Only the path is: Git's own comments there name the
    # branch and files, which may hold the name or a forbidden word.
    in_comments: bool = False


def matched(where: str, word: Word) -> str:
    return f"{where}: holds {word.label} {word.text!r}"


@dataclass
class Repo:
    """What one `git rev-parse` tells about the worktree the hook runs in."""

    top: str
    git_dir: str
    common_dir: str
    object_format: str

    @classmethod
    def find(cls, cwd: str) -> Repo | None:
        """None in a bare repository, where nothing is committed. Raises Stop
        when the paths cannot be read, as when one holds a line break."""
        args = ["rev-parse", "--path-format=absolute", "--show-toplevel", "--git-dir", "--git-common-dir", "--show-object-format"]
        proc = git.run(args, cwd, check=False)
        if proc.returncode != 0:
            if git.is_bare(cwd):
                return None
            raise Stop(f"git rev-parse: {git.decode(proc.stderr).strip() or 'exit ' + str(proc.returncode)}")
        values = git.decode(proc.stdout).split("\n")
        if len(values) != 5 or values[4] or not all(values[:4]):
            raise Stop("cannot read the repository's paths from git rev-parse; does one hold a line break?")
        return cls(*values[:4])


def path_forms(path: str) -> list[str]:
    """path as the tool or a person may write it: as it is, from `~` (also
    when the home directory is reached through a symlink), and escaped as
    in the JSON and TOML strings the tool writes."""
    home = os.path.expanduser("~").rstrip("/")
    forms = [path]
    for h in (home, os.path.realpath(home)) if home else ():
        if h != "/" and path.startswith(h + "/"):
            forms.append("~" + path[len(h) :])
    forms += [conn.toml_string(f)[1:-1] for f in forms]
    return list(dict.fromkeys(forms))


def directory_names(store: str, linked: str | None) -> list[str]:
    """The sidecar's directory name, and the link's own spelling of it when
    the link reaches the sidecar through a symlink under another name."""
    names = [os.path.basename(store)]
    if linked is not None and os.path.isabs(linked):
        other = os.path.basename(linked.rstrip("/"))
        if other and other not in names:
            names.append(other)
    return names


def _any_record(common_dir: str) -> bool:
    try:
        dirs = unlink.git_dirs(common_dir, None)
        return any(not ownership.is_empty(ownership.load(gd)) for gd, _ in dirs)
    except ownership.RecordError:
        return True  # an unreadable record is one the guard must not ignore


@dataclass
class Policy:
    words: list[Word]  # most specific first
    # The remote-tracking refs, as `for-each-ref` patterns, of the remotes
    # whose fetch URL matches `public`: what they hold is published. Another
    # remote, such as a private one, is not.
    public_refs: list[str]


def tracking_refs(top: str, remote: str) -> list[str]:
    """Where a remote's fetch refspecs store what they fetch."""
    refspecs = git.out(["config", "--get-all", f"remote.{remote}.fetch"], top, check=False).splitlines()
    found = []
    for refspec in refspecs:
        _, sep, dst = refspec.lstrip("+").partition(":")
        if sep and dst and not refspec.startswith("^"):
            found.append(dst)
    return found or [f"refs/remotes/{remote}/"]


def _verified_manifest(store: str, linked: str, top: str) -> mf.Manifest | None:
    """The manifest, once the link checks out as the agent hooks check it.
    A manifest that cannot be read gives None; one that is invalid, and a
    link that fails, stop the command."""
    try:
        manifest = mf.load(store)
    except mf.ManifestUnreadable:
        return None
    except mf.ManifestError as e:
        raise Stop(f"the link does not check out: {e}; run sidecar doctor") from None
    try:
        link.resolve(linked, top, explicit=False, strict=False, manifest=manifest)
    except link.LinkError as e:
        raise Stop(f"the link does not check out: {e}; run sidecar doctor") from None
    if "guard" in manifest.invalid:
        raise Stop(f"{manifest.path}: [guard] {manifest.invalid['guard']}")
    return manifest


def policy(repo: Repo) -> Policy | None:
    """What the guard looks for in this clone, or None when the clone has
    neither a link nor an ownership record. Raises Stop.

    The sidecar's path comes from the common ownership record, which holds
    the one the last explicit `link` verified. After an unfinished `unlink`,
    with no link left, no manifest is read: only the path and the name are
    checked, and no remote counts as public.
    """
    linked = git.config_get(repo.top, STORE_KEY)
    if linked is None and not _any_record(repo.common_dir):
        return None
    try:
        common = ownership.load(repo.common_dir)
    except ownership.RecordError as e:
        raise Stop(str(e)) from None
    store = common.get("store")
    if store is None:
        if linked is not None:
            raise Stop(f"sidecar link has not verified the link to {linked}; run sidecar link")
        raise Stop("ownership records remain, but none names the sidecar; run sidecar unlink")

    manifest = None
    if linked is not None:
        if not (os.path.isabs(linked) and os.path.realpath(linked) == store):
            raise Stop(f"the link names {linked}, but sidecar link verified {store}; run sidecar link")
        manifest = _verified_manifest(store, linked, repo.top)
    public_refs = []
    if manifest is not None:
        for name in git.remotes(repo.top):
            url = git.remote_fetch_url(repo.top, name)
            if url is not None and matches(manifest.public, url):
                public_refs += tracking_refs(repo.top, name)

    found = [Word("the sidecar's path", form, True) for p in dict.fromkeys(p for p in (store, linked) if p) for form in path_forms(p)]
    allowed = git.config_get(repo.top, ALLOW_KEY)
    found += [Word("the sidecar's directory name", n) for n in directory_names(store, linked) if n != allowed]
    found += [Word("the forbidden word", w) for w in (manifest.guard_forbid if manifest else [])]
    unique: dict[str, Word] = {}
    for word in found:
        unique.setdefault(word.text, word)  # the first, most specific label wins
    return Policy(list(unique.values()), public_refs)


def first_match(text: str, found: list[Word]) -> Word | None:
    return next((w for w in found if w.text in text), None)


# --- what a commit adds ---------------------------------------------------------


def _diff_options(repo: Repo) -> list[str]:
    """Read objects as stored: no external diff, no textconv, no settings
    from the user's config that change paths, prefixes, submodules or which
    files show, the whole tree and not only the subdirectory, and, where Git
    allows, no attributes, so that a `.gitattributes` cannot pass a text file
    off as binary. Git still treats a file with a NUL byte as binary."""
    return [
        "-c",
        "core.quotePath=false",
        *git.plain_attributes(repo.top, repo.object_format),
        "diff",
        "--cached",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--no-relative",
        "--ignore-submodules=none",
        "--submodule=short",
    ]


def staged_entries(raw: str) -> list[tuple[str, str, str, str]]:
    """(status, path, mode, object id) of each entry a `--raw -z --no-renames`
    diff adds or changes. A rename shows as its destination added."""
    fields = raw.split("\0")
    entries = []
    for i in range(0, len(fields) - 1, 2):
        meta, path = fields[i], fields[i + 1]
        parts = meta.lstrip(":").split()
        if len(parts) != 5:
            continue
        _old_mode, mode, _old_oid, oid, status = parts
        if status != "D":
            entries.append((status, path, mode, oid))
    return entries


def added_lines(patch: str):
    """(file, line number, text) of each added line of a `-U0` patch.

    Hunks are read by their line counts, so an added line that starts with
    `++ ` is not taken for a file header, and a header is never taken for
    content. Binary files carry no lines and are out of scope.
    """
    lines = iter(patch.split("\n"))
    name = "?"
    for line in lines:
        if line.startswith("+++ "):
            name = line[4:].removeprefix("b/")
            continue
        m = _HUNK.match(line)
        if not m:
            continue  # a header, or the "\ No newline at end of file" after a hunk
        old = int(m.group(1)) if m.group(1) is not None else 1
        number = int(m.group(2))
        new = int(m.group(3)) if m.group(3) is not None else 1
        while old > 0 or new > 0:
            body = next(lines, None)
            if body is None:
                return
            if body.startswith("\\"):
                continue
            if body.startswith("+"):
                yield name, number, body[1:]
                number += 1
                new -= 1
            elif body.startswith("-"):
                old -= 1
            else:
                number += 1
                old -= 1
                new -= 1


def owned_copies(repo: Repo, entries: list[tuple[str, str, str, str]]) -> list[str]:
    """Staged entries that match an item in this worktree's ownership record
    by mode and content, whatever their path. Raises Stop."""
    try:
        items = ownership.load(repo.git_dir)["items"]
    except ownership.RecordError as e:
        raise Stop(str(e)) from None
    targets = {i["target"]: i["path"] for i in items if i.get("kind") == "symlink" and "target" in i}
    digests = {i["sha256"]: f"{i['path']}/{conn.CODEX_CONFIG}" for i in items if i.get("kind") == "codex" and "sha256" in i}
    wanted = [e for e in entries if (e[2] == git.SYMLINK_MODE and targets) or (e[2] in _REGULAR and digests)]
    if not wanted:
        return []
    blobs = git.blobs(repo.top, [oid for *_, oid in wanted], max_size=ITEM_MAX)
    found = []
    for _, path, mode, oid in wanted:
        content = blobs.get(oid)
        if content is None:
            continue
        item = targets.get(git.decode(content)) if mode == git.SYMLINK_MODE else digests.get(ownership.sha256(content))
        if item is not None:
            found.append(f"{path}: the same as {item}, which the tool created in this worktree")
    return found


_OBJECT_ID = re.compile(r"[0-9a-f]{40}|[0-9a-f]{64}")


def merge_heads(repo: Repo, hook: str, public_refs: list[str]) -> list[str]:
    """The commits being merged in that a public remote's remote-tracking
    ref already holds. What they added is out already, and is not the
    merge's to answer for; a branch that is only local, or only on another
    remote, is not, and its lines count.

    An automatic merge commit writes no MERGE_HEAD before `pre-merge-commit`,
    but Git names each commit it merges in GITHEAD_<object id>; by
    `commit-msg`, and for `git commit` concluding a merge, MERGE_HEAD holds
    them (seen with Git 2.54). Nothing else counts: a merge named in an
    inherited environment must not exempt a commit that merges nothing.

    A remote-tracking ref fetched before `git remote set-url` pointed its
    remote at the public repository still counts until the next fetch, as
    under `pre-push`."""
    if not public_refs:
        return []
    if hook == "pre-merge-commit":
        heads = [key[len("GITHEAD_") :] for key in os.environ if key.startswith("GITHEAD_")]
    else:
        try:
            with open(os.path.join(repo.git_dir, "MERGE_HEAD"), encoding="ascii") as f:
                heads = f.read().split()
        except (OSError, UnicodeDecodeError):
            heads = []
    heads = [h for h in dict.fromkeys(heads) if _OBJECT_ID.fullmatch(h)]
    return [h for h in heads if git.out(["for-each-ref", "--count=1", "--contains", h, *public_refs], repo.top, check=False)]


# Pathspec settings a hook may inherit; the re-read passes paths literally.
_PATHSPEC_ENV = ("GIT_GLOB_PATHSPECS", "GIT_NOGLOB_PATHSPECS", "GIT_ICASE_PATHSPECS", "GIT_LITERAL_PATHSPECS")
# Keep each re-read's arguments well below any system's limit.
_ARGS_MAX = 64 * 1024


def _batches(groups: list[list[str]]) -> list[list[str]]:
    """The groups' paths in batches of bounded length, no group split."""
    batches: list[list[str]] = []
    size = _ARGS_MAX
    for group in groups:
        length = sum(len(p.encode("utf-8", "surrogateescape")) + 1 for p in group)
        if size + length > _ARGS_MAX:
            batches.append([])
            size = 0
        batches[-1] += group
        size += length
    return batches


def _binary_text(repo: Repo, options: list[str], base: list[str], entries: list[tuple[str, str, str, str]]) -> list[list[str]]:
    """The files the diff took for binary that Git itself would read as
    text, which an attribute in `info/attributes` or the system file, or
    `core.bigFileThreshold`, made binary: each as its path, or a rename's
    source and destination, the same pairs the patch makes."""
    fields = git.decode(git.run([*options, *base, "--numstat", "-z", "-M"], repo.top).stdout).split("\0")
    oids = {path: (mode, oid) for _, path, mode, oid in entries}
    probed: dict[str, bool] = {}
    found, i = [], 0
    while i < len(fields) and fields[i]:
        added, deleted, path = (fields[i].split("\t", 2) + ["", ""])[:3]
        group = [path] if path else fields[i + 1 : i + 3]  # a rename: source, then destination
        i += 1 if path else 3
        mode, oid = oids.get(group[-1], ("", ""))
        if (added, deleted) != ("-", "-") or mode not in _REGULAR:
            continue
        if oid not in probed:
            probed[oid] = b"\0" not in git.blob_head(repo.top, oid, BINARY_PROBE)
        if probed[oid]:
            found.append(group)
    return found


def _additions(repo: Repo, options: list[str], base: list[str]) -> tuple[list[tuple[str, str, str, str]], list[tuple[str, int, str]]]:
    """The entries the index adds or changes against base (HEAD when empty),
    and its added lines, where only renames count as moves and a copy's lines
    are read as added."""
    entries = staged_entries(git.decode(git.run([*options, *base, "--raw", "-z", "--no-renames", "--no-abbrev"], repo.top).stdout))
    patch = ["-M", "-U0", "--src-prefix=a/", "--dst-prefix=b/"]
    lines = list(added_lines(git.decode(git.run([*options, *base, *patch], repo.top).stdout)))
    groups = _binary_text(repo, options, base, entries)
    if groups:
        env = {k: v for k, v in os.environ.items() if k not in _PATHSPEC_ENV}
        env["GIT_LITERAL_PATHSPECS"] = "1"
        for batch in _batches(groups):
            again = git.run([*options, *base, "--text", *patch, "--", *batch], repo.top, env=env).stdout
            lines += added_lines(git.decode(again))
    return entries, lines


def check_index(repo: Repo, rules: Policy, hook: str) -> list[str]:
    """What the index Git is about to commit adds that the guard stops: the
    paths it adds, renames included, its added lines, and copies of the
    tool's items. While merging a commit that a public remote's
    remote-tracking ref holds, a path or a line counts only if it is new
    against that commit as well. Raises GitError."""
    found = rules.words
    options = _diff_options(repo)
    entries, lines = _additions(repo, options, [])
    added = [path for status, path, _, _ in entries if status == "A"]
    for head in merge_heads(repo, hook, rules.public_refs):
        theirs, their_lines = _additions(repo, options, [head])
        new = {path for status, path, _, _ in theirs if status == "A"}
        added = [p for p in added if p in new]
        known = {(name, number) for name, number, _ in their_lines}
        lines = [line for line in lines if line[:2] in known]
    problems = [matched(f"{path} (path)", word) for path in added if (word := first_match(path, found))]
    problems += [matched(f"{name}:{number}", word) for name, number, text in lines if (word := first_match(text, found))]
    return problems + owned_copies(repo, entries)


# --- the commit message ---------------------------------------------------------


def comment_string(top: str) -> str | None:
    """The comment string Git strips from an edited message, or None under
    `auto`. `core.commentChar` and `core.commentString` are one setting,
    and the last of either wins; Git before 2.45 knows only the first.
    Under `auto` Git picks one per commit, which the hook cannot know, so
    no line counts as a comment then."""
    keys = "(char|string)" if git.version() >= COMMENT_STRING else "char"
    last = git.config_last(top, rf"^core\.comment{keys}$")
    value = last[1] if last else "#"
    return None if value.lower() == "auto" else value


def message_lines(text: str, comment: str | None) -> list[tuple[int, str, bool]]:
    """(line number, text, whether a comment) of each line of the message
    before a cut line, which must be the whole line, as Git requires. With
    no comment string (`auto`), no line is a comment, and a cut line may
    start with any character `auto` picks from."""
    cuts = {f"{c} {SCISSORS}" for c in ([comment] if comment is not None else AUTO_COMMENT)}
    kept = []
    for number, line in enumerate(text.split("\n"), 1):
        if line in cuts:
            break
        kept.append((number, line, comment is not None and line.startswith(comment)))
    return kept


def _message_texts(top: str, data: bytes) -> list[str]:
    """The message decoded as Git stores it, in `i18n.commitEncoding`, and
    as UTF-8, in which `-m` passes it whatever that setting says. An
    encoding Git knows through iconv but Python does not, such as
    ARMSCII-8, is read as UTF-8 only."""
    texts = [data.decode("utf-8", "surrogateescape")]
    encoding = git.config_get_any(top, "i18n.commitEncoding")
    if encoding:
        try:
            if codecs.lookup(encoding)._is_text_encoding:
                texts.append(data.decode(encoding, "surrogateescape"))
        except (LookupError, UnicodeError):
            pass
    return list(dict.fromkeys(texts))


def check_message(top: str, path: str, found: list[Word]) -> list[str]:
    """Comment lines are checked for the sidecar's path only (see Word)."""
    try:
        with open(os.path.join(top, path), "rb") as f:
            data = f.read()
    except OSError as e:
        raise Stop(f"cannot read the commit message {path}: {e.strerror}") from None
    comment = comment_string(top)
    in_comments = [w for w in found if w.in_comments]
    problems: dict[str, None] = {}
    for text in _message_texts(top, data):
        for number, line, is_comment in message_lines(text, comment):
            if (word := first_match(line, in_comments if is_comment else found)) is not None:
                problems[matched(f"commit message line {number}", word)] = None
    return list(problems)


# --- the command ----------------------------------------------------------------


def run(hook: str, args: list[str], cwd: str) -> list[str]:
    """Why this Git command must stop; empty when it may go on. Raises Stop.

    `commit-msg` checks the index too: a `pre-commit` hook that runs after
    the guard's may have staged more."""
    if hook not in EVENTS:
        raise Stop(f"{hook} is not a hook the guard handles")
    if hook == "commit-msg" and not args:
        raise Stop("commit-msg got no message file")
    # Replace refs would make the diff start from another tree than the commit's parent.
    os.environ["GIT_NO_REPLACE_OBJECTS"] = "1"
    try:
        repo = Repo.find(cwd)
        rules = policy(repo) if repo is not None else None
        if rules is None:
            return []
        problems = check_message(repo.top, args[0], rules.words) if hook == "commit-msg" else []
        return problems + check_index(repo, rules, hook)
    except git.GitError as e:
        raise Stop(str(e)) from None
