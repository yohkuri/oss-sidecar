"""The translations module in hooks: the reminder after a write to a public
document, and Stop's one continuation for a translation the session left out.

Only the documents the session wrote through file tools are checked; a full
scan belongs to `sidecar tr status` and `doctor`. The session's state keeps
the documents it wrote, with the digest each write left, and the documents
reminded of in the current turn. See "translations" under Modules, and
"Event mapping", in docs/design.md.
"""

from __future__ import annotations

import os
import shlex
from collections.abc import Iterable
from itertools import chain
from typing import TYPE_CHECKING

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


def _record_hint(cat: tr.Catalog, doc: tr.Doc, shown: str) -> str:
    from .modules.translations import record_command

    assert cat.own is not None
    assert doc.digest is not None
    return (
        f"write {cat.translation(cat.own, doc.source)}, then run "
        f"`{record_command(doc.digest, shown)}`"
    )


def _no_command(cat: tr.Catalog, doc: tr.Doc, shown: str) -> str | None:
    """Why no `tr record` can be given for the document, if so."""
    from .modules import translations as tr

    if doc.state == tr.UNPLACEABLE:
        return f"its translation cannot be placed: {doc.reason}"
    if problem := tr.record_problem(cat, doc.source):
        return problem
    assert cat.own is not None
    if not (utf8(shown) and utf8(cat.translation(cat.own, doc.source))):
        return "its path or its translation's is not valid UTF-8, so no command can name it here; `sidecar tr status` lists it"
    return None


def _reminder(cat: tr.Catalog, doc: tr.Doc, shown: str, why: str | None) -> str:
    from .modules.translations import record_command

    if cat.own is None:
        return (
            f"{PREFIX}you changed the public document {shown}, but HEAD is detached here: "
            "translations are recorded per branch, so none is written for it here."
        )
    if why:
        return f"{PREFIX}you changed the public document {shown}, but {why}."
    assert doc.digest is not None
    return (
        f"{PREFIX}you changed the public document {shown}. In this turn, update its translation "
        f"{cat.translation(cat.own, doc.source)}, and after your last edit to the document run "
        f"`{record_command(doc.digest, shown)}`. That digest is the document as "
        f"this write left it; after later edits, `sidecar tr status -- {shlex.quote(shown)}` prints the current one."
    )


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
    reminded_paths = {path for path in reminded if isinstance(path, str)}
    for rel, real in docs.items():
        doc = listed.get(rel)
        if doc is None or doc.digest is None or doc.state == tr.UNREADABLE:
            written.pop(real, None)  # deleted, no public document, or unread
            continue
        # Kept also when a translation matches now: Stop checks again.
        previous = written.get(real, {})
        entry = written[real] = {"sha": doc.digest, "worktree": root}
        if isinstance(reason := previous.get("reason"), str):
            entry["reason"] = reason
        if doc.state in (tr.MATCHING, tr.EXCLUDED):
            continue
        if real in reminded_paths:
            continue
        reminded.append(real)
        reminded_paths.add(real)
        if unnamed is not None:
            unnamed.append(real)
        shown = os.path.join(worktree, rel)
        why = None if cat.own is None else _no_command(cat, doc, shown)
        if why is None:
            entry.pop("reason", None)
        else:
            entry["reason"] = why
        context.append(_reminder(cat, doc, shown, why))
    _keep(state, written)
    return context, notices


def at_stop(
    state: dict, worktree: str, store: str, settings: dict, continued: bool | None
) -> tuple[str | None, list[str]]:
    """Why the turn should go on, for the model, and the notices for you.
    It goes on only for documents the session wrote, still as its last write
    left them and with no matching translation, each once per write, only
    when every translation could be read, and only in a turn no Stop hook
    has continued yet."""
    written = _written(state)
    root = os.path.realpath(worktree)
    here = {
        rel: real
        for real, entry in written.items()
        if entry["worktree"] == root
        and (rel := relative_inside(real, root)) is not None
    }
    if not here:
        _keep(state, written)
        _forget_unchecked(state, root)
        return None, []
    from .modules import translations as tr

    try:
        cat = tr.catalog(worktree, store, settings, here)
    except OSError as e:
        return None, _tell_unchecked(state, root, unchecked(str(e)))
    listed = cat.docs_by_source()
    unread = next(chain(cat.unreadable.values(), cat.problems), None)
    candidates: list[tuple[str, str, str]] = []
    notices: list[str] = []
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
        elif (why := _no_command(cat, doc, shown)) is not None:
            if why != entry.get("reason"):
                notices.append(
                    f"{PREFIX}{shown}, which this session wrote, has no matching translation, but {why}."
                )
        else:
            stop = entry.get("stop")
            if stop == TOLD and continued is not False:
                continue
            hint = _record_hint(cat, doc, shown)
            if stop == BLOCKED:
                notices.append(
                    f"{PREFIX}{shown} still has no matching translation after the turn went on for it: {hint}."
                )
            elif continued is False:
                candidates.append((rel, real, f"- {shown}: {hint}"))
                continue
            else:
                notices.append(
                    f"{PREFIX}{shown}, which this session wrote, has no matching translation: {hint}."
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
    if not blocking:
        return None, notices
    reason = (
        f"{PREFIX}before you finish, update the translations of these public documents this session wrote, "
        "or say why you leave them as they are. The turn goes on for this only once.\n"
        + "\n".join(blocking)
    )
    return reason, notices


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
