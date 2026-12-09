"""The translations module in hooks: the record kept after a write to a public
document, and Stop's one continuation for a translation the session left out.
Nothing is asked of the model right after the write, since a request then
outweighed a user's request to change no other file; only what Stop cannot
ask for is told then.

Only the documents the session wrote are checked: those file tools wrote, and
those Stop finds changed since the turn began, as a shell command leaves
them; a full scan belongs to `sidecar tr status` and `doctor`. The session's
state keeps the documents it wrote, with the digest each write left, the
documents told of in the current turn, and the changed Markdown files as the
turn began. See "translations" under Modules, and "Event mapping", in
docs/design.md.
"""

from __future__ import annotations

import os
import subprocess
import time
from collections.abc import Iterable
from dataclasses import dataclass, field
from itertools import chain
from typing import TYPE_CHECKING

from . import deadline, git
from .hook import PREFIX, utf8
from .modules import handoff
from .ownership import sha256, valid_sha256
from .state_paths import TRANSLATIONS, relative_inside

if TYPE_CHECKING:
    from .modules import translations as tr

# Real path -> {"sha": the SHA-256 the session's last write left, "worktree":
# the real root it was written in, "stop": BLOCKED or TOLD once Stop has,
# "reason": why the model was last told it could not record the translation}.
WRITTEN = "written"
# {"turn": the turn last seen, "docs": the real paths reminded of in it,
# "unnamed": those reminded of by calls that named no turn since}
REMINDED = "reminded"
TURN = "turn"  # the turns counted, for an agent that gives no turn id
UNCHECKED = "unchecked"  # worktree root -> why Stop could not check its translations, as last told
BLOCKED, TOLD = "blocked", "told"
# {"turn": the turn it was taken in, "worktree": the real root, "head": HEAD's
# object id or None before the first commit, "docs": {worktree-relative path:
# the SHA-256 of a changed or untracked Markdown file, or None when it is gone
# or could not be read}, "stopped": whether a Stop has used it}. Each Stop
# moves it on to what that Stop saw.
TURN_BASE = "turn_base"
MAX_BASE = 200  # changed Markdown files past which no base is kept


def written_paths(
    paths: Iterable[str], root: str, store: str
) -> tuple[dict[str, str], list[tuple[str, str]]]:
    """The written Markdown paths by worktree-relative name, and the written
    (real path, set name) pairs under translations."""
    sets = os.path.realpath(os.path.join(store, TRANSLATIONS))
    docs: dict[str, str] = {}
    set_files: list[tuple[str, str]] = []
    for real in paths:
        if (rel := relative_inside(real, sets)) is not None:
            if "/" in rel:
                set_files.append((real, rel.split("/", 1)[0]))
        elif (
            real[-3:].lower() == ".md"
            and (rel := relative_inside(real, root)) is not None
        ):
            docs[rel] = real
    return docs, set_files


def _turn_count(state: dict) -> int:
    count = state.get(TURN)
    return count if type(count) is int else 0


def advance_turn(state: dict) -> None:
    state[TURN] = _turn_count(state) + 1


def turn(state: dict, agent, payload: dict) -> str | int | None:
    """What tells this turn from others: the payload's turn id, or the turns
    counted so far. None when neither is known."""
    return _turn_count(state) if agent.turn_id is None else agent.turn_id(payload)


def _valid_entry(path: object, entry: object) -> bool:
    return (
        isinstance(path, str)
        and os.path.isabs(path)
        and isinstance(entry, dict)
        and valid_sha256(entry.get("sha"))
        and isinstance(entry.get("worktree"), str)
        and entry.get("stop") in (None, BLOCKED, TOLD)
        and isinstance(entry.get("reason", ""), str)
    )


def _written(state: dict) -> dict[str, dict]:
    held = state.get(WRITTEN)
    if not isinstance(held, dict):
        return {}
    return {k: v for k, v in held.items() if _valid_entry(k, v)}


def _keep(state: dict, written: dict[str, dict]) -> None:
    if written:
        state[WRITTEN] = written
    else:
        state.pop(WRITTEN, None)


def _turn_value(value: object) -> bool:
    return value is None or type(value) in (str, int)


def _reminded(state: dict, now: object) -> tuple[list, list | None]:
    """The documents reminded of in this turn, and where to note those a call
    naming no turn reminds of. Such a call counts for the turn last seen; when
    a new turn is named next, they count for it instead, since no change of
    turn was seen between them. So a session without turn ids is reminded
    once per document."""
    held = state.get(REMINDED)
    if (
        not isinstance(held, dict)
        or not _turn_value(held.get("turn"))
        or not isinstance(held.get("docs"), list)
    ):
        held: dict = {"turn": now, "docs": []}
    elif not isinstance(held.get("unnamed", []), list):
        held["unnamed"] = []
    if now is not None and held["turn"] is None:
        held["turn"] = now
    elif now is not None and held.get("turn") != now:
        held = {"turn": now, "docs": list(held.get("unnamed", []))}
    if now is None:
        held.setdefault("unnamed", [])
    else:
        held.pop("unnamed", None)
    state[REMINDED] = held
    return held["docs"], held.get("unnamed")


def _no_command(cat: tr.Catalog, doc: tr.Doc, shown: str, target: str) -> str | None:
    """Why no `tr record` can be given for the document, if so."""
    from .modules import translations as tr

    if doc.state == tr.UNPLACEABLE:
        return f"its translation cannot be placed: {doc.reason}"
    if problem := tr.record_problem(cat, doc.source):
        return problem
    if not (utf8(shown) and utf8(target)):
        return "its path or its translation's is not valid UTF-8, so no command can name it here; `sidecar tr status` lists it"
    return None


def _digest_kept(worktree: str, rel: str) -> str | None:
    from .modules.translations import read_source

    try:
        data = read_source(worktree, rel)
    except OSError:
        return None
    return None if data is None else sha256(data)


def _listed(
    worktree: str, root: str, docs: dict[str, str]
) -> tuple[list[str], dict[str, str]]:
    """The names Git lists, and the written documents by the listed name of
    each, with the real path that name gives."""
    from .modules import translations as tr

    names = tr.listed_names(worktree)
    spelled = tr.as_listed(worktree, docs, names)
    found: dict[str, str] = {}
    for given, real in docs.items():
        rel = spelled[given]
        found[rel] = real if rel == given else os.path.join(root, rel)
    return names, found


def unchecked(reason: str) -> str:
    return f"{PREFIX}the translations of the documents this session wrote could not be checked ({reason}); run `sidecar tr status`."


TURN_START_LIMIT, STOP_LIMIT, HEAD_LIMIT = 1.0, 1.5, 1.0  # seconds for each look
STOP_RESERVE = 2.0  # seconds of Stop's budget left for the check that follows


def scan(worktree: str, timeout: float) -> dict | None:
    """{"head": HEAD's object id or None, "docs": {worktree-relative path:
    SHA-256 or None}} for the worktree's changed and untracked Markdown
    files, unmerged ones aside. None on a detached HEAD, past MAX_BASE
    files, or when Git fails or the whole takes longer than timeout."""
    from .modules import translations as tr

    if timeout <= 0:
        return None
    until = time.monotonic() + timeout
    status = git.status_v2(worktree, "*.md", timeout=timeout)
    if status is None or status[1]:
        return None
    docs: dict[str, str | None] = dict.fromkeys(
        p for p in status[2] if tr.valid_path(p)
    )
    if len(docs) > MAX_BASE:
        return None
    for rel in docs:
        docs[rel] = _digest_kept(worktree, rel)
        if time.monotonic() > until:
            return None
    return {"head": status[0], "docs": docs}


def scan_at_turn_start(worktree: str) -> dict | None:
    return scan(worktree, min(TURN_START_LIMIT, deadline.remaining() - 0.5))


def _turn_base(state: dict) -> dict | None:
    held = state.get(TURN_BASE)
    if isinstance(held, dict):
        head, docs = held.get("head"), held.get("docs")
        if (
            type(held.get("turn")) in (str, int)
            and isinstance(held.get("worktree"), str)
            # an object id only: it goes to Git
            and (
                head is None
                or (isinstance(head, str) and git.OBJECT_ID.fullmatch(head))
            )
            and isinstance(docs, dict)
            and all(
                isinstance(k, str) and (v is None or valid_sha256(v))
                for k, v in docs.items()
            )
            and isinstance(held.get("stopped"), bool)
        ):
            return held
    state.pop(TURN_BASE, None)
    return None


def note_turn_start(state: dict, found: dict | None, now: object, root: str) -> None:
    """Keep the changed Markdown files as the turn begins, for Stop to tell
    what the turn changed. A turn start within a turn already noted, as a
    message sent while the turn runs might give, keeps the earlier base;
    without turn ids each start counts a new turn, so that never happens."""
    held = _turn_base(state)
    if held is not None and held["turn"] == now:
        return
    if found is None or now is None or not _turn_value(now):
        state.pop(TURN_BASE, None)  # Stop must not compare with an older turn
        return
    state[TURN_BASE] = {"turn": now, "worktree": root, "stopped": False, **found}


def _digests_at(
    worktree: str, commit: str, rels: list[str], timeout: float
) -> dict[str, str | None] | None:
    """The SHA-256 of each of rels as commit holds it, None for one it holds
    no file at; None for all when Git fails or takes longer than timeout."""
    if timeout <= 0 or any("\n" in rel for rel in rels):
        return None
    query = "".join(f"{commit}:{rel}\n" for rel in rels).encode(
        "utf-8", "surrogateescape"
    )
    try:
        proc = git.run(
            ["cat-file", "--batch"], worktree, check=False, input=query, timeout=timeout
        )
    except subprocess.TimeoutExpired:
        return None
    if proc.returncode != 0:
        return None
    out, at, found = proc.stdout, 0, {}
    for rel in rels:
        end = out.find(b"\n", at)
        if end < 0:
            return None
        header = out[at:end].split()
        at = end + 1
        found[rel] = None  # missing, or no file there
        if len(header) == 3 and header[2].isdigit():
            size = int(header[2])
            if header[1] == b"blob":
                found[rel] = sha256(out[at : at + size])
            at += size + 1
    return found


def _note_write(written: dict[str, dict], real: str, digest: str, root: str) -> dict:
    """Record a write and the digest it left, keeping the reason the model
    was last told it could not record the translation."""
    previous = written.get(real, {})
    entry = written[real] = {"sha": digest, "worktree": root}
    if isinstance(reason := previous.get("reason"), str):
        entry["reason"] = reason
    return entry


def _shell_writes(
    state: dict,
    worktree: str,
    root: str,
    written: dict[str, dict],
    now: object,
    same_turn: bool | None,
) -> None:
    """Add to written the Markdown files the turn changed since it began, or
    since its last Stop, that file tools did not leave as they are, and move
    the turn's base on to what this Stop sees. same_turn says whether an
    earlier Stop came in this turn; a turn id that matched tells it already."""
    held = _turn_base(state)
    if held is None or held["worktree"] != root or held["turn"] != now:
        return
    if held["stopped"] and same_turn is not True:
        # A turn's first Stop with a base an earlier Stop used: the base is
        # from an earlier turn, whose successor's start was not noted.
        state.pop(TURN_BASE, None)
        return
    found = scan(worktree, min(STOP_LIMIT, deadline.remaining() - STOP_RESERVE))
    if found is None:
        state.pop(TURN_BASE, None)
        return
    before, now_docs = held["docs"], found["docs"]
    changed: list[str] = []
    unseen: list[str] = []  # clean as the turn began, or as its last Stop saw
    for rel, digest in now_docs.items():
        if digest is None:
            continue  # gone or unread: nothing to translate from
        if rel not in before:
            unseen.append(rel)
        elif before[rel] != digest:
            changed.append(rel)
    if unseen:
        # Their content then was the HEAD the base was taken at; a file that
        # commit lacks is new.
        at_head = (
            dict.fromkeys(unseen)
            if held["head"] is None
            else _digests_at(
                worktree,
                held["head"],
                unseen,
                min(HEAD_LIMIT, deadline.remaining() - STOP_RESERVE),
            )
        )
        if at_head is not None:
            changed += [rel for rel in unseen if at_head[rel] != now_docs[rel]]
    for rel in changed:
        real = os.path.join(root, rel)
        if written.get(real, {}).get("sha") != now_docs[rel]:
            _note_write(written, real, now_docs[rel], root)
    state[TURN_BASE] = {"turn": now, "worktree": root, "stopped": True, **found}


def after_write(
    state: dict,
    worktree: str,
    store: str,
    settings: dict,
    root: str,
    docs: dict[str, str],
    set_files: list[tuple[str, str]],
    now: object,
) -> tuple[list[str], list[str]]:
    """The context for the model and the notices for you after a write,
    keeping the digest each write to a public document left."""
    context: list[str] = []
    notices: list[str] = []
    from .modules import translations as tr

    cat = None
    written = _written(state)
    if docs:
        names, docs = _listed(worktree, root, docs)
        reminded, unnamed = _reminded(state, now)  # the turn is seen whatever follows
        if not docs.keys() & set(names):
            for real in docs.values():
                written.pop(real, None)  # no public document: nothing for Stop
            docs = {}
    if docs:
        try:
            cat = tr.catalog(worktree, store, settings, docs, listed=names)
        except OSError as e:
            # Kept for Stop, which checks again; whether they are public documents is for it to tell.
            for rel, real in docs.items():
                if (digest := _digest_kept(worktree, rel)) is not None:
                    written[real] = {"sha": digest, "worktree": root}
                else:
                    # no digest of this write: an older one must not stand for it
                    written.pop(real, None)
            message = unchecked(str(e))
            context.append(message)
            notices.append(message)
    if set_files:
        if cat is None:
            ref = handoff.current_branch(worktree)
            own = handoff.note_name(ref) if ref else None
            key = tr.name_key(store)
        else:
            ref, own, key = cat.ref, cat.own, cat.key
        own_key = key(own) if own is not None else None
        destination = None
        if ref is not None and own is not None:
            destination = f"translations for {handoff.branch_name(ref)} go into {tr.set_path(store, own)}."
        for path, name in set_files:
            if key(name) == own_key:
                continue
            if destination is None:
                message = f"{PREFIX}{path} is in the translation set {name}, but HEAD is detached here, so no branch's set takes translations."
            else:
                message = f"{PREFIX}{path} is in the translation set of another branch, {name}; {destination}"
            context.append(message)
            notices.append(message)
    if cat is None:
        _keep(state, written)
        return context, notices
    listed = cat.docs_by_source()
    own = cat.own
    reminded_paths = {path for path in reminded if isinstance(path, str)}
    for rel, real in docs.items():
        doc = listed.get(rel)
        if doc is None or doc.digest is None or doc.state == tr.UNREADABLE:
            written.pop(real, None)  # deleted, no public document, or unread
            continue
        # Kept also when a translation matches now: Stop checks again.
        entry = _note_write(written, real, doc.digest, root)
        if doc.state in (tr.MATCHING, tr.EXCLUDED):
            continue
        told = real in reminded_paths
        if told and (own is None or "reason" not in entry):
            continue  # only a saved obstruction can clear without a new notice
        shown = os.path.join(worktree, rel)
        if own is None:
            why = None
            explanation = (
                "HEAD is detached here: translations are recorded per branch, "
                "so none is written for it here"
            )
        else:
            explanation = why = _no_command(
                cat, doc, shown, cat.translation(own, doc.source)
            )
        if told and explanation is not None:
            # Keep the reason the model heard so Stop can report a new one.
            continue
        if why is None:
            entry.pop("reason", None)
        else:
            entry["reason"] = why
        if explanation is None:
            # Stop asks for the translation once the turn is done.
            continue
        reminded.append(real)
        reminded_paths.add(real)
        if unnamed is not None:
            unnamed.append(real)
        context.append(
            f"{PREFIX}you changed the public document {shown}, but {explanation}."
        )
    _keep(state, written)
    return context, notices


@dataclass
class StopResult:
    reason: str | None = None
    held_notices: list[str] = field(default_factory=list)
    user_notices: list[str] = field(default_factory=list)


def at_stop(
    state: dict,
    worktree: str,
    store: str,
    settings: dict,
    agent,
    payload: dict,
) -> StopResult:
    """Why the turn should go on, for the model; the notices for you that
    are also held for the next turn; and those that are not. It goes on only
    for documents the session wrote, through file tools or as this Stop
    finds them changed since the turn began, still as its last write
    left them and with no matching translation, each once per write, only
    when every translation could be read, and only in a turn no Stop hook
    has continued yet. A document still missing its translation after the
    turn went on for it is told to you only: the model has its path and
    command from the continuation, and a notice held for the next turn can
    outweigh what that turn asks."""
    continued = agent.continued(payload)
    written = _written(state)
    root = os.path.realpath(worktree)
    # Without turn ids, the agent tells whether an earlier Stop came in the turn.
    same_turn = True if agent.turn_id is not None else agent.later_stop(payload)
    _shell_writes(
        state, worktree, root, written, turn(state, agent, payload), same_turn
    )
    _keep(state, written)  # what this Stop found changed stays if the check fails
    here = {
        rel: real
        for real, entry in written.items()
        if entry["worktree"] == root
        and (rel := relative_inside(real, root)) is not None
    }
    if not here:
        _forget_unchecked(state, root)
        return StopResult()
    from .modules import translations as tr

    try:
        cat = tr.catalog(worktree, store, settings, here)
    except OSError as e:
        return StopResult(held_notices=_tell_unchecked(state, root, unchecked(str(e))))
    listed = cat.docs_by_source()
    unread = next(chain(cat.unreadable.values(), cat.problems), None)
    candidates: list[tuple[str, str, str]] = []
    result = StopResult()
    notices = result.held_notices
    waiting = None
    for rel, real in here.items():
        entry = written[real]
        doc = listed.get(rel)
        shown = os.path.join(worktree, rel)
        if doc is None or doc.state in (tr.MATCHING, tr.EXCLUDED) or cat.own is None:
            del written[real]
            continue
        if doc.state == tr.UNREADABLE or doc.digest is None:
            notices.append(
                f"{PREFIX}{shown}, which this session wrote, could not be read to check its translation: {doc.reason}."
            )
        elif doc.digest != entry["sha"]:
            notices.append(
                f"{PREFIX}{shown} changed after this session wrote it, and has no matching translation; `sidecar tr status` lists it."
            )
        elif unread is not None:
            waiting = unread  # a translation that could not be read may match at the next Stop
            continue
        else:
            target = cat.translation(cat.own, doc.source)
            if (why := _no_command(cat, doc, shown, target)) is not None:
                if why != entry.get("reason"):
                    notices.append(
                        f"{PREFIX}{shown}, which this session wrote, has no matching translation, but {why}."
                    )
                del written[real]
                continue
            stop = entry.get("stop")
            if stop == TOLD and continued is not False:
                continue
            command = f"`{tr.record_command(doc.digest, shown)}`"
            if stop != BLOCKED and continued is False:
                candidates.append(
                    (rel, real, f"- {shown}: write {target}, then run {command}")
                )
                continue
            fact = f"its translation goes in {target}, and {command} records one made for this version"
            if stop == BLOCKED:
                result.user_notices.append(
                    f"{PREFIX}{shown} still has no matching translation after the turn went on for it; {fact}."
                )
            else:
                notices.append(
                    f"{PREFIX}{shown}, which this session wrote, has no matching translation; {fact}."
                )
                entry["stop"] = TOLD
                continue
        del written[real]
    blocking = []
    for rel, real, line in candidates:
        # Read again just before deciding: someone may have changed or replaced it while the check ran.
        now = tr.settled_source_digest(worktree, rel)
        shown = os.path.join(worktree, rel)
        if now == written[real]["sha"]:
            written[real]["stop"] = BLOCKED
            blocking.append(line)
        elif now is None:
            # Kept as it is, for the next Stop to check again.
            notices.append(
                f"{PREFIX}{shown} could not be read again to confirm its translation is missing; the next stop checks it again."
            )
        else:
            notices.append(
                f"{PREFIX}{shown} changed after this session wrote it, and has no matching translation; `sidecar tr status` lists it."
            )
            del written[real]
    _keep(state, written)
    if waiting is not None:
        notices += _tell_unchecked(state, root, unchecked(waiting))
    else:
        _forget_unchecked(state, root)
    if blocking:
        result.reason = (
            f"{PREFIX}before you finish, update the translations of these public documents this session wrote, "
            "or say why you leave them as they are. The turn goes on for this only once.\n"
            + "\n".join(blocking)
        )
    return result


def _tell_unchecked(state: dict, root: str, message: str) -> list[str]:
    """The notice that the worktree's translations could not be checked, once until the reason changes."""
    told = state.get(UNCHECKED)
    told = told if isinstance(told, dict) else {}
    if told.get(root) == message:
        return []
    state[UNCHECKED] = {**told, root: message}
    return [message]


def _forget_unchecked(state: dict, root: str) -> None:
    told = state.get(UNCHECKED)
    if not isinstance(told, dict):
        state.pop(UNCHECKED, None)
        return
    told.pop(root, None)
    if not told:
        state.pop(UNCHECKED, None)
