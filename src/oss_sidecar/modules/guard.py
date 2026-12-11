"""`sidecar guard <git-hook>`: stop a commit or a push that would carry the
sidecar's path, its directory name or a forbidden word into the public
repository.

It runs from Git hooks in a clone with a link or with ownership records, and
reads Git's environment as the hook got it: `GIT_INDEX_FILE` names the index
being committed, a temporary one under `git commit -a`. `pre-push` checks
again what the commit-time hooks missed or never saw. Every match stops the
command, and so does a link the guard cannot verify. Git may still fetch a
partial clone's missing objects here: refusing would stop every commit that
touches one. See "guard" under Modules in docs/design.md.
"""

from __future__ import annotations

import codecs
import os
import re
from dataclasses import dataclass
from functools import cached_property

from .. import connection as conn
from .. import git, link, ownership, unlink
from .. import manifest as mf
from ..link import ALLOW_KEY, STORE_KEY
from ..public import RepoId, matches

# The hooks `sidecar setup git` registers, in the order Git runs them, and
# the prefix of their names in the Git config.
EVENTS = ("pre-commit", "pre-merge-commit", "commit-msg", "pre-push")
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
# Blobs read by one Git call when looking for copies of the tool's items,
# so that a batch of commits does not read every candidate in one go.
_BLOB_BATCH = 1024
# Git takes a file for binary when a NUL byte is among its first 8000 bytes (xdiff-interface.c).
BINARY_PROBE = 8000
# `core.commentString`, before which Git reads only `core.commentChar`.
COMMENT_STRING = (2, 45)
_HUNK = re.compile(r"@@ -\d+(?:,(\d+))? \+(\d+)(?:,(\d+))? @@")
_TEXT_MODES = (*git.REGULAR_MODES, git.SYMLINK_MODE)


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
        args = [
            "rev-parse",
            "--path-format=absolute",
            "--show-toplevel",
            "--git-dir",
            "--git-common-dir",
            "--show-object-format",
        ]
        proc = git.run(args, cwd, check=False)
        if proc.returncode != 0:
            if git.is_bare(cwd):
                return None
            raise Stop(
                f"git rev-parse: {git.decode(proc.stderr).strip() or 'exit ' + str(proc.returncode)}"
            )
        values = git.decode(proc.stdout).split("\n")
        if len(values) != 5 or values[4] or not all(values[:4]):
            raise Stop(
                "cannot read the repository's paths from git rev-parse; does one hold a line break?"
            )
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
    public: RepoId | None


# The only refs that count as evidence of what a remote holds. Elsewhere,
# as under refs/heads/, refs/tags/, refs/notes/ or refs/stash, people and
# their commands make refs themselves, whatever a refspec stores there.
_EVIDENCE = "refs/remotes/"


@dataclass
class TrackingRefs:
    """Refspec destinations of remote-tracking refs, by what they show."""

    # Remotes whose fetch URL matches `public`. A push through one that
    # pushes elsewhere updates them too, but the guard checked that push.
    published: list[str]
    destination: list[str]  # the remote the push goes to, at its fetch URL


def _tracking_refspecs(
    top: str, public: RepoId | None, destination: tuple[str, str] | None = None
) -> TrackingRefs:
    found = TrackingRefs([], [])
    for name in git.remotes(top):
        if public is None and (destination is None or name != destination[0]):
            continue
        fetch_url = git.remote_fetch_url(top, name)
        is_public = (
            public is not None and fetch_url is not None and matches(public, fetch_url)
        )
        is_destination = destination == (name, fetch_url)
        if is_public or is_destination:
            refs = git.tracking_refs(top, name)
            if is_public:
                found.published.extend(refs)
            if is_destination:
                found.destination.extend(refs)
    return found


def evidence(
    top: str, patterns: list[str], *, contains: str | None = None
) -> dict[str, str]:
    """Name and object id of each remote-tracking ref the refspec
    destinations match, holding the given commit, when specified."""
    return {
        ref: oid
        for oid, ref in git.matching_refs(top, patterns, contains=contains)
        if ref.startswith(_EVIDENCE)
    }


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
            raise Stop(
                f"sidecar link has not verified the link to {linked}; run sidecar link"
            )
        raise Stop(
            "ownership records remain, but none names the sidecar; run sidecar unlink"
        )

    manifest = None
    if linked is not None:
        if not (os.path.isabs(linked) and os.path.realpath(linked) == store):
            raise Stop(
                f"the link names {linked}, but sidecar link verified {store}; run sidecar link"
            )
        manifest = _verified_manifest(store, linked, repo.top)
    found = [
        Word("the sidecar's path", form, True)
        for p in dict.fromkeys(p for p in (store, linked) if p)
        for form in path_forms(p)
    ]
    allowed = git.config_get(repo.top, ALLOW_KEY)
    found += [
        Word("the sidecar's directory name", n)
        for n in directory_names(store, linked)
        if n != allowed
    ]
    found += [
        Word("the forbidden word", w)
        for w in (manifest.guard_forbid if manifest else [])
    ]
    unique: dict[str, Word] = {}
    for word in found:
        unique.setdefault(word.text, word)  # the first, most specific label wins
    return Policy(list(unique.values()), manifest.public if manifest else None)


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
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--no-relative",
        "--ignore-submodules=none",
        "--submodule=short",
    ]


# What staged_entries gives for each entry
type Entry = tuple[str, str, str, str]


def staged_entries(raw: str) -> list[Entry]:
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


def merge_heads(repo: Repo, hook: str) -> list[str]:
    """The commits being merged in, or the annotated tags merged in for
    them, which MERGE_HEAD names as such. An automatic merge commit writes no
    MERGE_HEAD before `pre-merge-commit`,
    but Git names each commit it merges in GITHEAD_<object id>; by
    `commit-msg`, and for `git commit` concluding a merge, MERGE_HEAD holds
    them (seen with Git 2.54). Nothing else counts: a merge named in an
    inherited environment must not exempt a commit that merges nothing."""
    if hook == "pre-merge-commit":
        heads = [
            key[len("GITHEAD_") :] for key in os.environ if key.startswith("GITHEAD_")
        ]
    else:
        try:
            with open(os.path.join(repo.git_dir, "MERGE_HEAD"), encoding="ascii") as f:
                heads = f.read().split()
        except OSError, UnicodeDecodeError:
            heads = []
    return [h for h in heads if git.OBJECT_ID.fullmatch(h)]


class PublishedRefs:
    """The remote-tracking refs that show what `public` holds."""

    def __init__(self, top: str, refs: TrackingRefs):
        self.top = top
        self.patterns = refs.published

    @cached_property
    def tips(self) -> list[str]:
        """Object id of each ref that counts. Raises GitError."""
        return list(evidence(self.top, self.patterns).values())

    def holds(self, rev: str) -> bool:
        """Whether a ref that counts holds the commit, or the commit a tag
        points at."""
        try:
            return bool(evidence(self.top, self.patterns, contains=rev))
        except git.GitError:
            # Without proof it is published, the change still counts.
            return False

    def commits(self, candidates: list[str]) -> set[str]:
        """Those of the candidate commits a ref that counts holds: one walk
        for them all, or one check each when the walk fails."""
        try:
            return git.reached(self.top, candidates, self.tips)
        except git.GitError:
            return {c for c in candidates if self.holds(c)}


def _batches(groups: list[list[str]]) -> list[list[str]]:
    """The groups' paths in batches of bounded length, no group split."""
    batches: list[list[str]] = []
    size = git.ARGS_MAX
    for group in groups:
        length = git.arg_size(group)
        if size + length > git.ARGS_MAX:
            batches.append([])
            size = 0
        batches[-1] += group
        size += length
    return batches


def _binary_text(
    repo: Repo,
    numstat: bytes,
    entries: list[Entry],
    probed: dict[str, bool],
) -> list[list[str]]:
    """The files and symlinks the diff took for binary that Git itself would
    read as text, which an attribute in `info/attributes` or the system
    file, `diff.default.binary` or `core.bigFileThreshold` made binary: each
    as its path, or a rename's source and destination, the same pairs the
    patch makes."""
    fields = git.decode(numstat).split("\0")
    oids = {path: (mode, oid) for _, path, mode, oid in entries}
    found, i = [], 0
    while i < len(fields) and fields[i]:
        added, deleted, path = (fields[i].split("\t", 2) + ["", ""])[:3]
        # a rename: source, then destination
        group = [path] if path else fields[i + 1 : i + 3]
        i += 1 if path else 3
        mode, oid = oids.get(group[-1], ("", ""))
        if (added, deleted) != ("-", "-") or mode not in _TEXT_MODES:
            continue
        if oid not in probed:
            probed[oid] = b"\0" not in git.blob_head(repo.top, oid, BINARY_PROBE)
        if probed[oid]:
            found.append(group)
    return found


def _additions(
    repo: Repo, options: list[str], base: list[str], probed: dict[str, bool]
) -> tuple[list[Entry], list[tuple[str, int, str]]]:
    """The entries a comparison adds or changes, and
    its added lines, where only renames count as moves and a copy's lines
    are read as added."""
    entries = staged_entries(
        git.decode(
            git.run(
                [*options, *base, "--raw", "-z", "--no-renames", "--no-abbrev"],
                repo.top,
            ).stdout
        )
    )
    if not entries:
        return [], []
    patch = ["-M", "-U0", "--src-prefix=a/", "--dst-prefix=b/"]
    combined = git.run([*options, *base, "--numstat", "-z", *patch], repo.top).stdout
    # Git leaves an empty NUL-terminated record between numstat and the patch.
    numstat, _, diff = combined.partition(b"\0\0")
    lines = list(added_lines(git.decode(diff)))
    groups = _binary_text(repo, numstat, entries, probed)
    if groups:
        env = git.own_pathspecs_env(literal=True)
        for batch in _batches(groups):
            again = git.run(
                [*options, *base, "--text", *patch, "--", *batch], repo.top, env=env
            ).stdout
            lines += added_lines(git.decode(again))
    return entries, lines


class ChangeCheck:
    """The diff options, owned items and blob probes shared by a hook's comparisons."""

    def __init__(self, repo: Repo, words: list[Word]):
        self.repo = repo
        self.words = words
        self._probed: dict[str, bool] = {}

    @cached_property
    def tag_encoding(self) -> str | None:
        """How to read a tag's name and message: a tag declares no encoding,
        and `git tag` keeps the bytes it was given."""
        return git.config_get_any(self.repo.top, "i18n.commitEncoding")

    @cached_property
    def _options(self) -> list[str]:
        return _diff_options(self.repo)

    @cached_property
    def _owned_items(self) -> tuple[dict[str, str], dict[str, str]]:
        try:
            items = ownership.load(self.repo.git_dir)["items"]
        except ownership.RecordError as e:
            raise Stop(str(e)) from None
        targets = {
            i["target"]: i["path"]
            for i in items
            if i.get("kind") == "symlink" and "target" in i
        }
        digests = {
            i["sha256"]: f"{i['path']}/{conn.CODEX_CONFIG}"
            for i in items
            if i.get("kind") == "codex" and "sha256" in i
        }
        return targets, digests

    def owned_copies(self, groups: list[list[Entry]]) -> list[list[str]]:
        """For each group of entries, in order, the problems of those that
        match an item in this worktree's ownership record by mode and
        content, whatever their path. The blobs of all groups are read
        together, _BLOB_BATCH at a time, since each read starts Git up to
        twice. Raises Stop and GitError."""
        targets, digests = self._owned_items
        wanted = [
            [
                e
                for e in entries
                if (e[2] == git.SYMLINK_MODE and targets)
                or (e[2] in git.REGULAR_MODES and digests)
            ]
            for entries in groups
        ]
        # The item each blob matches as a symlink's target and as a file;
        # the blobs themselves are dropped once read.
        items: dict[str, tuple[str | None, str | None]] = {}
        ids = list(dict.fromkeys(oid for group in wanted for *_, oid in group))
        for start in range(0, len(ids), _BLOB_BATCH):
            chunk = ids[start : start + _BLOB_BATCH]
            items.update(
                {
                    oid: (
                        targets.get(git.decode(content)) if targets else None,
                        digests.get(ownership.sha256(content)) if digests else None,
                    )
                    for oid, content in git.blobs(
                        self.repo.top, chunk, max_size=ITEM_MAX
                    ).items()
                }
            )
        found = []
        for group in wanted:
            problems = []
            for _, path, mode, oid in group:
                as_link, as_file = items.get(oid, (None, None))
                item = as_link if mode == git.SYMLINK_MODE else as_file
                if item is not None:
                    problems.append(
                        f"{path}: the same as {item}, which the tool created in this worktree"
                    )
            found.append(problems)
        return found

    def check(self, base: list[str], merged: list[list[str]]) -> list[str]:
        """Paths and lines added against the base and every published merge
        parent, plus any copies of the tool's items. Raises GitError."""
        problems, entries = self.matches(base, merged)
        return problems + self.owned_copies([entries])[0]

    def matches(
        self, base: list[str], merged: list[list[str]]
    ) -> tuple[list[str], list[Entry]]:
        """Paths and lines added against the base and every published merge
        parent that hold a word, and the entries the base comparison adds or
        changes, for owned_copies. Raises GitError."""
        entries, lines = _additions(self.repo, self._options, base, self._probed)
        added = [path for status, path, _, _ in entries if status == "A"]
        for comparison in merged:
            if not added and not lines:
                break
            theirs, their_lines = _additions(
                self.repo, self._options, comparison, self._probed
            )
            new = {path for status, path, _, _ in theirs if status == "A"}
            added = [p for p in added if p in new]
            known = {(name, number) for name, number, _ in their_lines}
            lines = [line for line in lines if line[:2] in known]
        problems = [
            matched(f"{path} (path)", word)
            for path in added
            if (word := first_match(path, self.words))
        ]
        problems += [
            matched(f"{name}:{number}", word)
            for name, number, text in lines
            if (word := first_match(text, self.words))
        ]
        return problems, entries


def check_index(repo: Repo, rules: Policy, hook: str) -> list[str]:
    """What the index Git is about to commit adds that the guard stops."""
    heads = merge_heads(repo, hook) if rules.public is not None else []
    merged = []
    if heads:
        public = PublishedRefs(repo.top, _tracking_refspecs(repo.top, rules.public))
        # One check each: MERGE_HEAD names an annotated tag merged in, which a
        # walk would not name.
        merged = [["--cached", h] for h in dict.fromkeys(heads) if public.holds(h)]
    return ChangeCheck(repo, rules.words).check(["--cached"], merged)


# --- the commit message ---------------------------------------------------------


def comment_string(top: str) -> str:
    """The comment string Git sets for an edited message, possibly `auto`.
    `core.commentChar` and `core.commentString` are one setting, and the last
    of either wins. Git before 2.45 knows only the first."""
    keys = "(char|string)" if git.version() >= COMMENT_STRING else "char"
    last = git.config_last(top, rf"^core\.comment{keys}$")
    return last[1] if last else "#"


def message_lines(text: str, comment: str | None) -> list[tuple[int, str, bool]]:
    """(line number, text, whether a comment) before a whole cut line.
    None reads a saved message in full. Under `auto` the hook cannot know
    the comment string, so every line is checked and a cut line may start
    with any character Git picks from."""
    if comment is not None and comment.lower() == "auto":
        cut_prefixes = AUTO_COMMENT
        comment = None
    else:
        cut_prefixes = () if comment is None else (comment,)
    cuts = {f"{c} {SCISSORS}" for c in cut_prefixes}
    kept = []
    for number, line in enumerate(text.split("\n"), 1):
        if line in cuts:
            break
        kept.append((number, line, comment is not None and line.startswith(comment)))
    return kept


def _message_texts(data: bytes, encoding: str | None) -> list[str]:
    """The message decoded as UTF-8, in which `-m` passes it whatever
    `i18n.commitEncoding` says, and in encoding, the one Git declares for
    it. An encoding Git knows through iconv but Python does not, such as
    ARMSCII-8, is read as UTF-8 only."""
    texts = [data.decode("utf-8", "surrogateescape")]
    if encoding:
        try:
            codec = codecs.lookup(encoding)
            if codec._is_text_encoding and codec.name != "utf-8":
                texts.append(data.decode(encoding, "surrogateescape"))
        except LookupError, UnicodeError:
            pass
    return list(dict.fromkeys(texts))


def check_message(top: str, path: str, found: list[Word]) -> list[str]:
    """Comment lines are checked for the sidecar's path only (see Word)."""
    try:
        with open(os.path.join(top, path), "rb") as f:
            data = f.read()
    except OSError as e:
        raise Stop(f"cannot read the commit message {path}: {e.strerror}") from None
    return _check_message(
        "commit message",
        data,
        git.config_get_any(top, "i18n.commitEncoding"),
        found,
        comment_string(top),
    )


def _check_message(
    where: str,
    data: bytes,
    encoding: str | None,
    found: list[Word],
    comment: str | None = None,
) -> list[str]:
    in_comments = [w for w in found if w.in_comments]
    problems: dict[str, None] = {}
    for text in _message_texts(data, encoding):
        for number, line, is_comment in message_lines(text, comment):
            if (
                word := first_match(line, in_comments if is_comment else found)
            ) is not None:
                problems[matched(f"{where} line {number}", word)] = None
    return list(problems)


# --- what a push publishes ------------------------------------------------------


@dataclass
class Update:
    """The object IDs and destination ref Git passes to `pre-push`."""

    local: str
    remote_ref: str
    remote: str

    @classmethod
    def parse(cls, line: str) -> Update | None:
        # From the right: the local ref is the push command's own spelling,
        # which may hold a space, as in HEAD^{/fix bug}.
        fields = line.rsplit(" ", 3)
        if (
            len(fields) != 4
            or not git.OBJECT_ID.fullmatch(fields[1])
            or not git.OBJECT_ID.fullmatch(fields[3])
        ):
            return None
        return cls(*fields[1:])

    @classmethod
    def read(cls, data: bytes) -> list[Update]:
        """Every line Git passed. Git writes the local ref unescaped, so one
        written with a line break, as in HEAD^{/a<LF>b}, spans lines. The
        fields we need are all on its last line. Raises Stop."""
        updates, pending = [], []
        for line in git.decode(data).split("\n"):
            if (update := cls.parse(line)) is not None:
                updates.append(update)
                pending.clear()
            elif line or pending:
                pending.append(line)
        if pending:
            incomplete = "\n".join(pending)
            raise Stop(f"cannot read the pre-push line {incomplete!r}")
        return updates


def _zero(oid: str) -> bool:
    return not oid.strip("0")


def _headers(data: bytes) -> tuple[dict[str, list[bytes]], bytes]:
    """A commit or tag object's headers, each value with its continuation
    lines, and its message. A `mergetag` value is a whole tag object."""
    head, _, message = data.partition(b"\n\n")
    headers: dict[str, list[bytes]] = {}
    last: list[bytes] | None = None
    for line in head.split(b"\n"):
        if line.startswith(b" ") and last:
            last[-1] += b"\n" + line[1:]
        elif line:
            key, _, value = line.partition(b" ")
            last = headers.setdefault(key.decode("ascii", "replace"), [])
            last.append(value)
    return headers, message


def _check_tag(
    where: str, data: bytes, encoding: str | None, found: list[Word]
) -> list[str]:
    """A tag object's name, which the tag carries wherever a ref points at
    it, and its message, both read as a message is."""
    headers, message = _headers(data)
    problems = [
        matched(f"{where} name", word)
        for name in headers.get("tag", [])[:1]
        if (
            word := next(
                (
                    w
                    for text in _message_texts(name, encoding)
                    if (w := first_match(text, found))
                ),
                None,
            )
        )
    ]
    return problems + _check_message(f"{where} message", message, encoding, found)


def _peel(
    repo: Repo, oid: str, info: dict[str, tuple[str, int]]
) -> tuple[str, list[bytes]]:
    """The commit a pushed object comes to, and the annotated tag objects on
    the way. Raises Stop when it comes to no commit."""
    tags = []
    seen = set()
    while oid not in seen:
        seen.add(oid)
        kind, _ = info.get(oid, ("missing", 0))
        if kind == "missing":
            raise Stop(f"cannot read {oid}")
        if kind == "commit":
            return oid, tags
        if kind != "tag":
            break
        kind, data = git.objects(repo.top, [oid]).get(oid, ("missing", b""))
        if kind != "tag":
            raise Stop(f"cannot read {oid}")
        tags.append(data)
        oid = _headers(data)[0].get("object", [b""])[0].decode("ascii", "replace")
        if not git.OBJECT_ID.fullmatch(oid):
            raise Stop(f"a tag points at {oid!r}, which is no object id")
        if oid not in info:
            info.update(git.object_info(repo.top, [oid]))
    raise Stop(f"{oid} is not a commit, and the guard checks only commits")


def check_commit(
    change: ChangeCheck,
    published: set[str],
    commit: str,
    data: bytes,
    walked: list[str],
) -> tuple[list[str], list[Entry]]:
    """A pushed commit: its full message, and what it adds against its first
    parent or, for a root commit, the empty tree. A merge answers only for
    what is new against those of its parents in published as well, the ones
    a public remote's remote-tracking ref holds. walked are its parents as
    the walk saw them; others than it stores mean a shallow clone's boundary,
    past which nothing is known. Returns the problems, without copies of
    the tool's items, and the entries the commit adds or changes against its
    first parent or the empty tree, for ChangeCheck.owned_copies. Raises
    Stop and GitError."""
    headers, message = _headers(data)
    parents = [p.decode("ascii", "replace") for p in headers.get("parent", [])]
    if parents != walked:
        raise Stop(
            f"the push reaches the shallow clone's boundary at {commit}, past which the guard cannot tell what is published; run git fetch --unshallow"
        )
    # Git reads a single-line header from its first line only.
    encoding = (
        headers.get("encoding", [b""])[0].split(b"\n")[0].decode("ascii", "replace")
        or None
    )
    short = commit[:12]
    problems = _check_message(
        f"{short} commit message", message, encoding, change.words
    )
    # a signed tag a merge took in, kept whole as `git tag` wrote it
    for tag in headers.get("mergetag", []):
        problems += _check_tag(
            f"{short} merged tag", tag, change.tag_encoding, change.words
        )
    repo = change.repo
    base = parents[0] if parents else git.empty_tree(repo.top, repo.object_format)
    merged = [
        [parent, commit] for parent in dict.fromkeys(parents[1:]) if parent in published
    ]
    found, entries = change.matches([base, commit], merged)
    problems += [f"{short} {p}" for p in found]
    return problems, entries


# Commits read at a time, so that a long push does not hold every message.
_COMMIT_BATCH = 256


def check_push(
    repo: Repo, rules: Policy, remote: str, url: str, updates: list[Update]
) -> list[str]:
    """What the push would publish that the guard stops: the destination ref
    names, the messages of annotated tags, and every commit it would add,
    walked down from each pushed tip to what is published or what the
    destination already has. Raises Stop and GitError."""
    refs = _tracking_refspecs(repo.top, rules.public, (remote, url))
    public = PublishedRefs(repo.top, refs)
    has = evidence(repo.top, refs.destination).values()
    # What the destination's refs this push updates or deletes hold now, if it is here.
    current = git.present_objects(
        repo.top, [u.remote for u in updates if not _zero(u.remote)]
    )
    skip = list(dict.fromkeys([*public.tips, *has, *current]))
    updates = [u for u in updates if not _zero(u.local)]
    info = git.object_info(repo.top, [u.local for u in updates])
    change = ChangeCheck(repo, rules.words)

    problems: list[str] = []
    commits: dict[str, list[str]] = {}
    for u in updates:
        if (word := first_match(u.remote_ref, rules.words)) is not None:
            problems.append(matched(f"{u.remote_ref} (destination ref)", word))
        try:
            tip, tags = _peel(repo, u.local, info)
        except Stop as e:
            raise Stop(f"{u.remote_ref}: {e}") from None
        for tag in tags:
            problems += _check_tag(
                f"{u.remote_ref} tag", tag, change.tag_encoding, rules.words
            )
        commits.update(git.rev_list_parents(repo.top, tip, skip))
    # A parent the walk reached is not published, since the walk stops at
    # what is. One it did not reach is held by something it stops at, which
    # can be the destination's refs as well as the published ones.
    published = public.commits(
        list(
            dict.fromkeys(
                p for ps in commits.values() for p in ps[1:] if p not in commits
            )
        )
    )
    ids = list(commits)
    for start in range(0, len(ids), _COMMIT_BATCH):
        batch = ids[start : start + _COMMIT_BATCH]
        saved = git.objects(repo.top, batch)
        results = []
        for commit in batch:
            kind, data = saved.get(commit, ("missing", b""))
            if kind != "commit":
                raise Stop(f"cannot read the commit {commit}")
            results.append(
                check_commit(change, published, commit, data, commits[commit])
            )
        copies = change.owned_copies([entries for _, entries in results])
        for commit, (found, _), owned in zip(batch, results, copies, strict=True):
            problems += found + [f"{commit[:12]} {p}" for p in owned]
    return problems


# --- the command ----------------------------------------------------------------


@git.per_command
def run(hook: str, args: list[str], cwd: str, stdin: bytes = b"") -> list[str]:
    """Why this Git command must stop; empty when it may go on. Raises Stop.

    `commit-msg` checks the index too: a `pre-commit` hook that runs after
    the guard's may have staged more. `pre-push` reads what Git pushes from
    stdin."""
    if hook not in EVENTS:
        raise Stop(f"{hook} is not a hook the guard handles")
    if hook == "commit-msg" and not args:
        raise Stop("commit-msg got no message file")
    if hook == "pre-push" and len(args) < 2:
        raise Stop("pre-push got no remote and URL")
    updates = Update.read(stdin) if hook == "pre-push" else []
    if hook == "pre-push" and all(_zero(u.local) for u in updates):
        return []  # ref deletions pass, whatever the link's state
    try:
        with git.stored_objects():
            repo = Repo.find(cwd)
            if repo is None:
                return []
            rules = policy(repo)
            if rules is None:
                return []
            if hook == "pre-push":
                return check_push(repo, rules, args[0], args[1], updates)
            problems = (
                check_message(repo.top, args[0], rules.words)
                if hook == "commit-msg"
                else []
            )
            return problems + check_index(repo, rules, hook)
    except git.GitError as e:
        raise Stop(str(e)) from None
