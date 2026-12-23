//! Handoff notes: one per branch, how fresh the current one is, and the
//! lint of their form. From Python's `modules/handoff`; see "handoff" under
//! Modules in docs/design.md.
//!
//! What sessions record of the notes comes with the hooks, and the notes no
//! branch derives with doctor.
//!
//! Unlike Python, a note's lines end at CR, LF or CRLF throughout, its
//! header is line 1 `branch:` and line 2 `head:`, and a header line is
//! limited in bytes. A header line that is not UTF-8 holds no field.

use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::{self, Read};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::str;

use serde_json::{Map, Value, json};

use crate::base::digest::sha256;
use crate::base::posix_path::{basename, dirname, join, realpath};
use crate::base::text::{self, repr};
use crate::fsx::{self, FileType};
use crate::git::{self, Git, is_object_id};
use crate::manifest::HandoffSettings;
use crate::markdown::{self, Fence, heading_title};
use crate::report::Report;
use crate::rt::Expired;

/// The sidecar's directory of notes.
pub const DIR: &str = "handoff";
/// What `head:` says before the branch's first commit.
pub const UNBORN: &str = "unborn";
/// The longest header line read, in bytes.
pub const HEADER_LINE_MAX: usize = 16 * 1024;

/// The most read of a file Git leaves for a rebase or bisect.
const GIT_STATE_MAX: u64 = 16 * 1024;

/// The longest name a plain branch keeps as it is.
const MAX_PLAIN: usize = 100;
/// How much of another branch's name its note's name keeps.
const KEEP: usize = 40;

/// How a note stands against the worktree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Written for this branch at this HEAD.
    Fresh,
    /// Written for another branch or HEAD.
    Stale,
    /// Not known: unreadable, or both unborn.
    Unknown,
    /// No note.
    Missing,
}

impl Verdict {
    /// The word reports and hooks show.
    pub fn as_str(self) -> &'static str {
        match self {
            Verdict::Fresh => "fresh",
            Verdict::Stale => "stale",
            Verdict::Unknown => "unknown",
            Verdict::Missing => "missing",
        }
    }
}

/// The fields a note's header gives.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Header {
    pub branch: Option<String>,
    pub head: Option<String>,
}

/// The branch's name, from its full ref.
pub fn branch_name(full_ref: &str) -> &str {
    full_ref.strip_prefix("refs/heads/").unwrap_or(full_ref)
}

fn is_plain(b: u8) -> bool {
    matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b'-')
}

/// The note's file name without `.md`, from the full ref alone: a plain
/// branch name with `/` as `%2F`, or else a cut of it and a digest of the
/// ref.
pub fn note_name(full_ref: &str) -> String {
    let branch = branch_name(full_ref);
    let plain = branch.replace('/', "%2F");
    if !branch.is_empty()
        && branch.bytes().all(|b| is_plain(b) || b == b'/')
        && plain.len() <= MAX_PLAIN
    {
        return plain;
    }
    // Each run of other bytes, `/` included, becomes one `_`.
    let mut name = String::new();
    let mut in_run = false;
    for b in branch.bytes() {
        let kept = is_plain(b);
        if kept {
            name.push(b as char);
        } else if !in_run {
            name.push('_');
        }
        in_run = !kept;
    }
    name.truncate(KEEP);
    name.push('+');
    name.push_str(&sha256(full_ref.as_bytes())[..16]);
    name
}

/// Where the ref's note is in the sidecar `store`.
pub fn note_path(store: &str, full_ref: &str) -> String {
    join(&join(store, DIR), &(note_name(full_ref) + ".md"))
}

/// The names that the branches of the clone of the worktree at `top` derive
/// ([`Git::branch_refs`]).
pub fn branch_note_names(git: &Git, top: &str) -> Result<HashSet<String>, git::Error> {
    let worktrees = git.worktrees(top)?;
    let refs = git.branch_refs(top, &worktrees)?;
    Ok(refs.iter().map(|full_ref| note_name(full_ref)).collect())
}

/// Those of `names`, each of what is at its `path` in the sidecar, that are
/// not in `live`, the names that the clone's branches derive. One that a live
/// name opens under another spelling, as on a file system that ignores case,
/// is live.
pub fn unmatched<'n>(
    names: &'n [String],
    live: &HashSet<String>,
    path: impl Fn(&str) -> String,
) -> Vec<&'n str> {
    let place = |name: &str| {
        let meta = fs::symlink_metadata(path(name)).ok()?;
        Some((meta.dev(), meta.ino()))
    };
    let mut candidates = names.iter().filter(|name| !live.contains(*name)).peekable();
    if candidates.peek().is_none() {
        return Vec::new();
    }
    let live: Vec<_> = live.iter().filter_map(|name| place(name)).collect();
    candidates
        .filter(|name| place(name).is_none_or(|found| !live.contains(&found)))
        .map(String::as_str)
        .collect()
}

/// Whether the error says nothing is at the path.
fn is_missing(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}

/// At most `limit` bytes of the regular file at `path`, or None when
/// nothing is there. Anything else is an error; a FIFO does not block.
fn read_regular(path: &str, limit: u64) -> io::Result<Option<Vec<u8>>> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(e) if is_missing(&e) => {
            return Ok(None);
        }
        Err(e) => return Err(e),
    };
    if fsx::fstat(&file)?.kind() != FileType::RegularFile {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    let mut data = Vec::new();
    file.take(limit).read_to_end(&mut data)?;
    Ok(Some(data))
}

/// The value of a header line for `key`: after the colon, without
/// surrounding spaces and tabs.
fn field(line: &[u8], key: &str) -> Option<String> {
    let line = str::from_utf8(line).ok()?;
    let value = line.strip_prefix(key)?.strip_prefix(':')?;
    Some(value.trim_matches([' ', '\t']).to_owned())
}

/// The header of the note at `path`, or None when there is none. Errors
/// when it cannot be read or is no regular file. A line over
/// [`HEADER_LINE_MAX`] ends the header.
pub fn read_header(path: &str) -> io::Result<Option<Header>> {
    // Two lines, and their ends: a line cut short here is over the limit.
    let Some(data) = read_regular(path, 2 * (HEADER_LINE_MAX as u64 + 2))? else {
        return Ok(None);
    };
    let mut header = Header::default();
    for (line, (key, value)) in
        markdown::lines(&data).zip([("branch", &mut header.branch), ("head", &mut header.head)])
    {
        if line.len() > HEADER_LINE_MAX {
            break;
        }
        *value = field(line, key);
    }
    Ok(Some(header))
}

/// How the note's header stands against the branch `full_ref` at `head`,
/// None for an unborn one.
pub fn compare(header: Option<&Header>, full_ref: &str, head: Option<&str>) -> Verdict {
    let Some(header) = header else {
        return Verdict::Missing;
    };
    if header.branch.as_deref() != Some(full_ref)
        || header.head.as_deref() != Some(head.unwrap_or(UNBORN))
    {
        return Verdict::Stale;
    }
    if head.is_some() {
        Verdict::Fresh
    } else {
        Verdict::Unknown
    }
}

/// The full ref of the worktree's branch: the checked-out one, or the one a
/// rebase or bisect started from. None on a detached HEAD. Unlike Python,
/// Git's failure is an error, not a detached HEAD.
pub fn current_branch(git: &Git, worktree: &str) -> Result<Option<String>, git::Error> {
    // Only Git's line feed goes: a ref may end in other whitespace.
    if let Some(name) = git.ask_text(&["symbolic-ref", "-q", "HEAD"], worktree)? {
        return Ok(Some(name));
    }
    let git_dir = git.git_dir(worktree)?;
    for state in ["rebase-merge/head-name", "rebase-apply/head-name"] {
        if let Some(name) = first_line(&join(&git_dir, state))
            && name.starts_with("refs/heads/")
        {
            return Ok(Some(name));
        }
    }
    // BISECT_START holds the short branch name, or a full commit id when
    // bisect began detached; a branch named like a commit id counts as
    // detached.
    let Some(name) = first_line(&join(&git_dir, "BISECT_START")) else {
        return Ok(None);
    };
    if name.is_empty() || is_object_id(&name) {
        return Ok(None);
    }
    let full_ref = format!("refs/heads/{name}");
    let args = ["show-ref", "--verify", "-q", &full_ref];
    Ok(git.ask(&args, worktree)?.map(|_| full_ref))
}

/// The first line of a regular file Git wrote, if it can be read as text.
fn first_line(path: &str) -> Option<String> {
    let data = read_regular(path, GIT_STATE_MAX).ok()??;
    let line = markdown::lines(&data).next().unwrap_or_default();
    str::from_utf8(line).ok().map(str::to_owned)
}

/// The full commit id of HEAD, or None before the first commit. An error
/// when HEAD names an object that is no readable commit, or Git fails.
pub fn head_commit(git: &Git, worktree: &str) -> Result<Option<String>, git::Error> {
    let args = ["rev-parse", "-q", "--verify", "HEAD^{commit}"];
    if let Some(output) = git.ask(&args, worktree)? {
        let head = text::strip(git::decode(&output.stdout)?);
        if !head.is_empty() {
            return Ok(Some(head.to_owned()));
        }
    }
    if git.has_head(worktree)? {
        return Err(git::Error::Failed(format!(
            "{worktree}: HEAD names no readable commit"
        )));
    }
    Ok(None)
}

/// HEAD as a note's `head:` names it, a commit id or [`UNBORN`], or None
/// when it cannot be read.
pub fn head_snapshot(git: &Git, worktree: &str) -> Result<Option<String>, Expired> {
    match head_commit(git, worktree) {
        Ok(head) => Ok(Some(head.unwrap_or_else(|| UNBORN.to_owned()))),
        Err(git::Error::Expired) => Err(Expired),
        Err(_) => Ok(None),
    }
}

/// The note's header against the worktree's branch `full_ref`. HEAD is read,
/// as [`head_snapshot`] gives it, only when the branch matches.
pub fn verdict(
    path: &str,
    full_ref: &str,
    read_head: impl FnOnce() -> Result<Option<String>, Expired>,
) -> Result<Verdict, Expired> {
    let header = match read_header(path) {
        Ok(Some(header)) => header,
        Ok(None) => return Ok(Verdict::Missing),
        Err(_) => return Ok(Verdict::Unknown),
    };
    if header.branch.as_deref() != Some(full_ref) {
        return Ok(Verdict::Stale);
    }
    Ok(match read_head()? {
        None => Verdict::Unknown,
        Some(head) => {
            let head = (head != UNBORN).then_some(head.as_str());
            compare(Some(&header), full_ref, head)
        }
    })
}

// --- What sessions record --------------------------------------------------

/// Those of the real paths `paths`, each given once, that are Markdown
/// notes directly in the handoff directory of the sidecar `store`.
pub fn written_notes(paths: &[String], store: &str) -> io::Result<Vec<String>> {
    let mut notes: Vec<String> = Vec::new();
    let mut directory = None;
    for real in paths {
        if !real.ends_with(".md") {
            continue;
        }
        let directory = match &directory {
            Some(directory) => directory,
            None => directory.insert(realpath(&join(store, DIR))?),
        };
        let parent = dirname(real);
        if parent == directory || fsx::same_path(parent, directory)? {
            notes.push(real.clone());
        }
    }
    Ok(notes)
}

/// The SHA-256 of the note's bytes, or None when it is missing or no
/// regular file.
pub fn digest(path: &str) -> Option<String> {
    let data = read_regular(path, u64::MAX).ok()??;
    Some(sha256(&data))
}

/// The branch and HEAD that a session's state says it started from.
pub fn start_point(state: &Map<String, Value>) -> Option<&[Value]> {
    let start = state.get("start")?.as_array()?;
    (start.len() == 2).then_some(start.as_slice())
}

/// Records in a session's state the version of the note at `path` that it
/// saw.
pub fn remember_version(state: &mut Map<String, Value>, path: &str) {
    let mut seen = match state.remove("seen") {
        Some(Value::Object(seen)) => seen,
        _ => Map::new(),
    };
    seen.insert(path.to_owned(), digest(path).into());
    state.insert("seen".into(), Value::Object(seen));
}

/// Records in a session's state the branch `full_ref` and HEAD it started
/// from, unless it has them; `head` reads HEAD, as [`head_snapshot`] gives
/// it.
pub fn remember_start(
    state: &mut Map<String, Value>,
    full_ref: Option<&str>,
    head: impl FnOnce() -> Result<Option<String>, Expired>,
) -> Result<(), Expired> {
    if start_point(state).is_some() {
        return Ok(());
    }
    if let Some(head) = head()? {
        state.insert("start".into(), json!([full_ref, head]));
    }
    Ok(())
}

/// Updates the version of the note at `path` that a session's state says
/// it saw, if it saw one; whether that changed.
pub fn update_seen_version(state: &mut Map<String, Value>, path: &str) -> bool {
    let Some(known) = state
        .get_mut("seen")
        .and_then(Value::as_object_mut)
        .and_then(|seen| seen.get_mut(path))
    else {
        return false;
    };
    let version = Value::from(digest(path));
    if *known == version {
        return false;
    }
    *known = version;
    true
}

/// What a session's state keeps of the branch `full_ref` and the note
/// `path` it was told of.
fn told(full_ref: Option<&str>, path: Option<&str>) -> Value {
    json!({"branch": full_ref, "note": path})
}

/// Whether a session's state says it was told of the branch `full_ref`
/// and the note `path`.
pub fn was_told(state: &Map<String, Value>, full_ref: Option<&str>, path: Option<&str>) -> bool {
    state.get("told") == Some(&told(full_ref, path))
}

/// Records the branch `full_ref` and the note `path` a session was told of,
/// and, when its freshness was `checked`, the note's version.
pub fn remember_note(
    state: &mut Map<String, Value>,
    full_ref: Option<&str>,
    path: Option<&str>,
    checked: bool,
) {
    state.insert("told".into(), told(full_ref, path));
    if let Some(path) = path.filter(|_| checked) {
        remember_version(state, path);
    }
}

// --- `handoff check` ---------------------------------------------------------

/// The verdict for the note of the worktree's branch in the sidecar
/// `store`, as the hooks give it, with what it rests on. Unlike Python, a
/// note of another branch is stale without HEAD being read or shown. It
/// serves the command line, which has no deadline: a passed one would read
/// as a HEAD that cannot be read.
pub fn check(
    git: &Git,
    worktree: &str,
    store: &str,
    report: &mut Report,
) -> Result<(), git::Error> {
    let Some(full_ref) = current_branch(git, worktree)? else {
        report.add(
            "detached",
            format!("{worktree}: HEAD is detached, so no branch's note applies"),
        );
        return Ok(());
    };
    let path = note_path(store, &full_ref);
    let header = match read_header(&path) {
        Ok(header) => header,
        Err(e) => {
            report.unchecked("unreadable", format!("{path}: {e}"));
            return Ok(());
        }
    };
    let branch = header.as_ref().and_then(|h| h.branch.as_deref());
    let same_branch = branch == Some(&full_ref);
    let head = if same_branch {
        match head_commit(git, worktree) {
            Ok(head) => head,
            Err(e) => {
                report.unchecked("no-head", e.to_string());
                return Ok(());
            }
        }
    } else {
        None
    };
    let verdict = compare(header.as_ref(), &full_ref, head.as_deref());
    let state = verdict.as_str();
    match verdict {
        Verdict::Fresh => report.add(state, path),
        Verdict::Unknown => report.add(
            state,
            format!("{path}: the note and {full_ref} are both unborn"),
        ),
        Verdict::Missing => report.problem(state, format!("{path}: no note for {full_ref}")),
        Verdict::Stale => {
            let written = header.unwrap_or_default();
            let branch = written.branch.as_deref().unwrap_or("(no branch)");
            let written = written.head.as_deref().unwrap_or("(no head)");
            let mut message =
                format!("{path}: written for {branch} at {written}; the worktree is on {full_ref}");
            if same_branch {
                message += " at ";
                message += head.as_deref().unwrap_or(UNBORN);
            }
            report.problem(state, message);
        }
    }
    Ok(())
}

// --- `handoff lint` ----------------------------------------------------------

/// Every `*.md` file in the sidecar's [`DIR`], sorted. One whose name is
/// not UTF-8, or that cannot be told to be a file, is an error.
pub fn notes(store: &str) -> io::Result<Vec<String>> {
    let directory = join(store, DIR);
    let entries = match fs::read_dir(&directory) {
        Ok(entries) => entries,
        Err(e) if is_missing(&e) => {
            return Ok(Vec::new());
        }
        Err(e) => return Err(e),
    };
    let mut paths = Vec::new();
    for entry in entries {
        let name = entry?.file_name();
        if !name.as_bytes().ends_with(b".md") {
            continue;
        }
        let Some(name) = name.to_str() else {
            let shown = name.to_string_lossy();
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{shown}: the name is not UTF-8"),
            ));
        };
        let path = join(&directory, name);
        match fs::metadata(&path) {
            Ok(meta) if meta.is_file() => paths.push(path),
            Ok(_) => {}
            // Gone since it was listed.
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    paths.sort();
    Ok(paths)
}

/// A `## ` section: where its heading is, its title, and its lines after
/// the heading up to the last that is not blank.
struct Section {
    line: usize,
    title: String,
    count: usize,
}

/// What the lines from line `first` on hold for the lint: the `## `
/// sections outside fenced code, the first other line that is not blank
/// before them, and the line that opens a fence left unclosed.
struct Outline {
    sections: Vec<Section>,
    stray: Option<usize>,
    unclosed: Option<usize>,
}

fn outline<'a>(lines: impl Iterator<Item = &'a str>, first: usize) -> Outline {
    let mut found = Outline {
        sections: Vec::new(),
        stray: None,
        unclosed: None,
    };
    // The fence the next line is in, and the line that opened it.
    let mut fence: Option<(Fence, usize)> = None;
    for (n, line) in (first..).zip(lines) {
        let inside = fence.is_some();
        let start = fence.map_or(n, |(_, start)| start);
        fence = markdown::fence_after(line.as_bytes(), fence.map(|(f, _)| f)).map(|f| (f, start));
        if !inside
            && fence.is_none()
            && let Some((2, title)) = markdown::heading(line.as_bytes())
        {
            // The line is UTF-8 and split at ASCII bytes.
            let title = str::from_utf8(title).expect("a UTF-8 line");
            found.sections.push(Section {
                line: n,
                title: heading_title(title).to_owned(),
                count: 0,
            });
        } else if !markdown::blank(line.as_bytes()) {
            match found.sections.last_mut() {
                Some(section) => section.count = n - section.line,
                None => {
                    found.stray.get_or_insert(n);
                }
            }
        }
    }
    found.unclosed = fence.map(|(_, start)| start);
    found
}

/// The lint of one note: the header's form, the file's name against
/// `branch:`, the sections against the manifest's, and, given a limit,
/// each section's length. A branch Git could not check leaves the lint
/// incomplete. It serves the command line, which has no deadline: a passed
/// one would read as such a failure.
pub fn lint(git: &Git, path: &str, settings: &HandoffSettings, report: &mut Report) {
    let data = match read_regular(path, u64::MAX) {
        Ok(Some(data)) => data,
        Ok(None) => return report.unchecked("unreadable", format!("{path}: no such file")),
        Err(e) => return report.unchecked("unreadable", format!("{path}: {e}")),
    };
    let text = match str::from_utf8(&data) {
        Ok(text) => text,
        Err(e) => return report.problem("invalid", format!("{path}: not valid UTF-8: {e}")),
    };
    // Split at ASCII bytes, the lines of UTF-8 text are UTF-8.
    let mut lines =
        markdown::lines(text.as_bytes()).map(|line| str::from_utf8(line).expect("a UTF-8 line"));
    let before = report.lines.len();
    lint_header(git, path, &mut lines, report);
    lint_sections(path, &outline(lines, 3), settings, report);
    if report.lines.len() == before {
        report.add("ok", path);
    }
}

/// The header's form, and the file's name against `branch:`.
fn lint_header<'a>(
    git: &Git,
    path: &str,
    lines: &mut impl Iterator<Item = &'a str>,
    report: &mut Report,
) {
    // `key: value`, with one space after the colon.
    let mut field = |n: usize, key: &str| {
        let value = lines
            .next()
            .and_then(|line| line.strip_prefix(key)?.strip_prefix(": "))
            .filter(|value| !text::strip(value).is_empty());
        if value.is_none() {
            report.problem("header", format!("{path}: line {n} must be `{key}: ...`"));
        }
        value
    };
    let branch = field(1, "branch");
    let head = field(2, "head");
    if let Some(branch) = branch {
        match valid_branch(git, path, branch) {
            Ok(true) => {
                let expected = note_name(branch) + ".md";
                if basename(path) != expected {
                    report.problem(
                        "name",
                        format!("{path}: the note of {branch} is {expected}"),
                    );
                }
            }
            Ok(false) => report.problem(
                "header",
                format!(
                    "{path}: line 1: {} is not a full branch ref, refs/heads/...",
                    repr(branch)
                ),
            ),
            Err(e) => report.unchecked(
                "unchecked",
                format!("{path}: line 1: git could not check the branch: {e}"),
            ),
        }
    }
    if let Some(head) = head.filter(|h| *h != UNBORN && !is_object_id(h)) {
        report.problem(
            "header",
            format!(
                "{path}: line 2: {} is neither a full commit id nor {UNBORN}",
                repr(head)
            ),
        );
    }
}

/// The sections against the manifest's, and, given a limit, each one's
/// length.
fn lint_sections(path: &str, found: &Outline, settings: &HandoffSettings, report: &mut Report) {
    if let Some(n) = found.stray {
        report.problem(
            "outside",
            format!("{path}: line {n}: text before the first section"),
        );
    }
    if let Some(n) = found.unclosed {
        report.problem(
            "fence",
            format!("{path}: line {n}: a fence never closed, so the rest is not read for sections"),
        );
    }
    let mut seen = [false; 3];
    for section in &found.sections {
        let (n, title) = (section.line, section.title.as_str());
        match settings.sections.iter().position(|s| s == title) {
            None => {
                let names: Vec<String> = settings.sections.iter().map(|s| repr(s)).collect();
                report.problem(
                    "section",
                    format!(
                        "{path}: line {n}: section {} is not one of {}",
                        repr(title),
                        names.join(", ")
                    ),
                );
            }
            Some(i) if seen[i] => report.problem(
                "section",
                format!("{path}: line {n}: section {} again", repr(title)),
            ),
            Some(i) => seen[i] = true,
        }
        if let Some(max) = settings.max_section_lines
            && section.count as i64 > max
        {
            report.problem(
                "too-long",
                format!(
                    "{path}: line {n}: section {} has {} lines; at most {max}",
                    repr(title),
                    section.count
                ),
            );
        }
    }
}

/// Whether `branch` is a full branch ref Git accepts. Git checks it from
/// the note's directory, which need be in no repository.
fn valid_branch(git: &Git, path: &str, branch: &str) -> Result<bool, git::Error> {
    // No program takes a NUL, and no ref holds one.
    if !branch.starts_with("refs/heads/") || branch.contains('\0') {
        return Ok(false);
    }
    Ok(git
        .ask(&["check-ref-format", branch], dirname(path))?
        .is_some())
}

/// The lint of every note of the sidecar `store`.
pub fn lint_all(git: &Git, store: &str, settings: &HandoffSettings, report: &mut Report) {
    let paths = match notes(store) {
        Ok(paths) => paths,
        Err(e) => return report.unchecked("unreadable", format!("{}/: {e}", join(store, DIR))),
    };
    if paths.is_empty() {
        report.add("none", format!("{}/: no notes", join(store, DIR)));
    }
    for path in paths {
        lint(git, &path, settings, report);
    }
}

/// Reports each note of the sidecar `store` whose name is not in `live`, those
/// that the clone's branches derive, with the branch that its header names.
pub fn report_unmatched(store: &str, live: &HashSet<String>, report: &mut Report) {
    let paths = match notes(store) {
        Ok(paths) => paths,
        Err(e) => return report.unchecked("unreadable", format!("{}/: {e}", join(store, DIR))),
    };
    let names = paths
        .iter()
        .filter_map(|path| basename(path).strip_suffix(".md"));
    let names: Vec<String> = names.map(str::to_owned).collect();
    let path = |name: &str| join(&join(store, DIR), &format!("{name}.md"));
    for path in unmatched(&names, live, path).into_iter().map(path) {
        let named = match read_header(&path) {
            Ok(Some(Header {
                branch: Some(branch),
                ..
            })) => format!("its header names {branch}"),
            Ok(_) => "it names no branch".to_owned(),
            Err(e) => format!("its header cannot be read: {e}"),
        };
        let why = "no branch of this clone has this note";
        let then = "it may be another clone's, or that of a branch renamed or deleted; remove it \
                    by hand once you are done with it";
        report.problem("unmatched", format!("{path}: {why}, and {named}; {then}"));
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::symlink;

    use super::*;
    use crate::base::testdir::{TestDir, fifo};
    use crate::git::fixture::Fixture;
    use crate::rt::Deadline;

    const SECTIONS: [&str; 3] = ["Next", "Dropped", "Done"];

    /// Python's `handoff_note` in tests/helpers.py.
    fn note(branch: &str, head: &str, body: &str) -> String {
        format!("branch: {branch}\nhead: {head}\n\n{body}")
    }

    fn plain_note(branch: &str, head: &str) -> String {
        note(branch, head, "## Next\n\n- **Do it.**\n")
    }

    /// Writes `data` as the note of `full_ref` in the sidecar `store`.
    fn write_note(store: &str, full_ref: &str, data: impl AsRef<[u8]>) -> String {
        let path = note_path(store, full_ref);
        write_file(&path, data);
        path
    }

    /// Writes `data` at `path`, making its directory first.
    fn write_file(path: &str, data: impl AsRef<[u8]>) {
        fs::create_dir_all(dirname(path)).unwrap();
        fs::write(path, data).unwrap();
    }

    fn settings(sections: [&str; 3], max_section_lines: Option<i64>) -> HandoffSettings {
        HandoffSettings {
            sections: sections.map(str::to_owned),
            max_section_lines,
        }
    }

    /// Python's `LintTest`: a note of `main` with this text, linted.
    struct Lint {
        fx: Fixture,
    }

    impl Lint {
        fn new() -> Lint {
            Lint { fx: Fixture::new() }
        }

        fn store(&self) -> &str {
            self.fx.path()
        }

        fn run(&self, full_ref: &str, data: impl AsRef<[u8]>, max: Option<i64>) -> Report {
            self.run_with(full_ref, data, settings(SECTIONS, max))
        }

        fn run_with(
            &self,
            full_ref: &str,
            data: impl AsRef<[u8]>,
            settings: HandoffSettings,
        ) -> Report {
            let path = write_note(self.store(), full_ref, data);
            self.lint(&path, &settings)
        }

        fn main(&self, data: impl AsRef<[u8]>) -> Report {
            self.run("refs/heads/main", data, None)
        }

        /// A note of `main` at [`HEAD`] with this body, linted.
        fn body(&self, body: &str) -> Report {
            self.main(note("refs/heads/main", HEAD, body))
        }

        /// The note at `path`, linted against [`SECTIONS`].
        fn run_path(&self, path: &str) -> Report {
            self.lint(path, &settings(SECTIONS, None))
        }

        fn lint(&self, path: &str, settings: &HandoffSettings) -> Report {
            let mut report = Report::new();
            lint(&self.fx.git(), path, settings, &mut report);
            // Every finding but ok needs the user.
            let found = report.lines.iter().any(|(state, _)| *state != "ok");
            assert_eq!(report.attention, found, "{:?}", report.lines);
            report
        }

        /// Every note of the store, linted against [`SECTIONS`].
        fn all(&self) -> Report {
            let mut report = Report::new();
            lint_all(
                &self.fx.git(),
                self.store(),
                &settings(SECTIONS, None),
                &mut report,
            );
            report
        }
    }

    const HEAD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    /// The messages of the findings in `state`, without the path before
    /// them.
    fn found(report: &Report, state: &str) -> Vec<String> {
        report
            .lines
            .iter()
            .filter(|(s, _)| *s == state)
            .map(|(_, message)| message.split_once(": ").map_or("", |(_, m)| m).to_owned())
            .collect()
    }

    fn states(report: &Report) -> Vec<&str> {
        report.lines.iter().map(|(s, _)| *s).collect()
    }

    // --- names ------------------------------------------------------------

    #[test]
    fn note_names_keep_plain_branches_and_digest_others() {
        // Each from Python; tests/vectors/names.json has more. A plain name
        // keeps up to 100 bytes once `/` is `%2F`.
        assert_eq!(
            note_name(&format!("refs/heads/{}", "a".repeat(101))),
            format!("{}+dd155e9c663644a3", "a".repeat(40))
        );
        assert_eq!(
            note_name(&format!("refs/heads/a/{}", "b".repeat(96))),
            format!("a%2F{}", "b".repeat(96))
        );
        assert_eq!(
            note_name(&format!("refs/heads/a/{}", "b".repeat(97))),
            format!("a_{}+d6def188d09a9569", "b".repeat(38))
        );
        // From Python: a run of other bytes is one `_`, even after a `_`.
        assert_eq!(
            note_name("refs/heads/a_\u{c9}\u{c9}b"),
            "a__b+5d430d4ba828208b"
        );
        assert_eq!(note_name("refs/heads/"), "+2f45e9004837ac63");
        assert_eq!(
            note_path("/s", "refs/heads/feature/login"),
            format!("/s/{DIR}/feature%2Flogin.md")
        );
    }

    // --- the header ---------------------------------------------------------

    fn header(data: impl AsRef<[u8]>) -> Option<Header> {
        let dir = TestDir::new();
        let path = join(dir.path(), "note.md");
        fs::write(&path, data).unwrap();
        read_header(&path).unwrap()
    }

    fn fields(branch: &str, head: &str) -> Option<Header> {
        Some(Header {
            branch: Some(branch.to_owned()),
            head: Some(head.to_owned()),
        })
    }

    #[test]
    fn the_header_is_branch_then_head_with_spaces_and_tabs_around_values() {
        assert_eq!(
            header("branch: refs/heads/a\nhead: unborn\n"),
            fields("refs/heads/a", "unborn")
        );
        assert_eq!(
            header("branch:\t refs/heads/a \t\nhead:unborn"),
            fields("refs/heads/a", "unborn")
        );
        assert_eq!(header(""), Some(Header::default()));
        // Unlike Python, the order is fixed: a field elsewhere is none.
        assert_eq!(header("head: x\nbranch: a\n"), Some(Header::default()));
        assert_eq!(header("\nbranch: a\n"), Some(Header::default()));
    }

    #[test]
    fn header_lines_end_at_cr_lf_or_crlf() {
        assert_eq!(
            header("branch: refs/heads/a\r\nhead: unborn\r\n"),
            fields("refs/heads/a", "unborn")
        );
        // Python ended them at LF only, so this note was stale.
        assert_eq!(
            header("branch: refs/heads/a\rhead: unborn\r"),
            fields("refs/heads/a", "unborn")
        );
    }

    #[test]
    fn a_header_line_that_is_not_utf8_holds_no_field() {
        let got = header(b"branch: refs/heads/\xff\nhead: unborn\n").unwrap();
        assert_eq!(got.branch, None);
        assert_eq!(got.head.as_deref(), Some("unborn"));
        // The body does not count.
        assert_eq!(
            header(b"branch: refs/heads/a\nhead: unborn\n\xff\xfe\n"),
            fields("refs/heads/a", "unborn")
        );
    }

    // Python's CheckTest.test_a_header_line_too_long.
    #[test]
    fn a_header_line_holds_16_kib() {
        // `branch: ` is 8 bytes.
        let fits = format!(
            "branch: {}\r\nhead: {}\r\n",
            "a".repeat(16376),
            "b".repeat(16378)
        );
        let got = header(fits).unwrap();
        assert_eq!(got.branch.map(|b| b.len()), Some(16376));
        assert_eq!(got.head.map(|h| h.len()), Some(16378));
        let over = format!("branch: {}\nhead: unborn\n", "a".repeat(16377));
        assert_eq!(header(over), Some(Header::default()));
    }

    #[test]
    fn a_header_line_too_long_ends_the_header() {
        let long = format!(
            "branch: refs/heads/{}\nhead: {HEAD}\n",
            "a".repeat(HEADER_LINE_MAX)
        );
        assert_eq!(header(long), Some(Header::default()));
        let fits = "a".repeat(HEADER_LINE_MAX - "branch: refs/heads/".len());
        let got = header(format!("branch: refs/heads/{fits}\nhead: {HEAD}\n")).unwrap();
        assert_eq!(got.head.as_deref(), Some(HEAD));
        // Unlike Python, the limit counts bytes: 9,000 `é` are 18,000.
        let wide = "\u{e9}".repeat(9000);
        assert_eq!(
            header(format!("branch: {wide}\nhead: unborn\n")),
            Some(Header::default())
        );
        let got = header(format!(
            "branch: a\nhead: {}",
            "b".repeat(HEADER_LINE_MAX + 10)
        ))
        .unwrap();
        assert_eq!(got.branch.as_deref(), Some("a"));
        assert_eq!(got.head, None);
    }

    #[test]
    fn a_missing_note_has_no_header_and_what_is_no_regular_file_is_an_error() {
        let dir = TestDir::new();
        let missing = join(dir.path(), "none.md");
        assert!(read_header(&missing).unwrap().is_none());
        assert!(read_header(&join(&missing, "below.md")).unwrap().is_none());
        let file = join(dir.path(), "file");
        fs::write(&file, "").unwrap();
        assert!(read_header(&join(&file, "below.md")).unwrap().is_none());
        assert!(read_header(dir.path()).is_err());
        let pipe = join(dir.path(), "pipe.md");
        fifo(&pipe);
        // Opened without blocking, then refused.
        assert!(read_header(&pipe).is_err());
        let link = join(dir.path(), "link.md");
        fs::write(join(dir.path(), "target"), "branch: refs/heads/a\n").unwrap();
        symlink("target", &link).unwrap();
        assert_eq!(
            read_header(&link).unwrap().unwrap().branch.as_deref(),
            Some("refs/heads/a")
        );
    }

    // Python's test_hook.NoteNameTest.test_compare.
    #[test]
    fn compare_the_header_with_the_branch_and_head() {
        let (r, head) = ("refs/heads/main", HEAD);
        let b = "b".repeat(40);
        assert_eq!(compare(None, r, Some(head)), Verdict::Missing);
        assert_eq!(
            compare(fields(r, head).as_ref(), r, Some(head)),
            Verdict::Fresh
        );
        assert_eq!(
            compare(fields(r, &b).as_ref(), r, Some(head)),
            Verdict::Stale
        );
        assert_eq!(
            compare(fields("refs/heads/x", head).as_ref(), r, Some(head)),
            Verdict::Stale
        );
        assert_eq!(
            compare(Some(&Header::default()), r, Some(head)),
            Verdict::Stale
        );
        assert_eq!(
            compare(fields(r, UNBORN).as_ref(), r, None),
            Verdict::Unknown
        );
        assert_eq!(compare(fields(r, head).as_ref(), r, None), Verdict::Stale);
    }

    // --- the branch and HEAD ------------------------------------------------

    fn branch(fx: &Fixture) -> Option<String> {
        current_branch(&fx.git(), fx.path()).unwrap()
    }

    // Python's test_hook.BranchTest.
    #[test]
    fn the_branch_or_none_when_detached() {
        let fx = Fixture::repo_with_commit();
        assert_eq!(branch(&fx).as_deref(), Some("refs/heads/main"));
        fx.setup(&["checkout", "-q", "--detach"]);
        assert_eq!(branch(&fx), None);
    }

    #[test]
    fn a_rebase_or_bisect_names_the_branch() {
        let fx = Fixture::repo_with_commit();
        let head = fx.head();
        fx.setup(&["checkout", "-q", "--detach"]);
        let git_dir = join(fx.path(), ".git");
        write_file(&join(&git_dir, "BISECT_START"), "main\n");
        assert_eq!(branch(&fx).as_deref(), Some("refs/heads/main"));
        write_file(&join(&git_dir, "BISECT_START"), "gone\n");
        assert_eq!(branch(&fx), None);
        write_file(&join(&git_dir, "BISECT_START"), format!("{head}\n"));
        assert_eq!(branch(&fx), None);
        write_file(&join(&git_dir, "rebase-apply/head-name"), "topic\n");
        assert_eq!(branch(&fx), None);
        write_file(
            &join(&git_dir, "rebase-apply/head-name"),
            "refs/heads/applied\r\n",
        );
        assert_eq!(branch(&fx).as_deref(), Some("refs/heads/applied"));
        write_file(
            &join(&git_dir, "rebase-merge/head-name"),
            "refs/heads/topic\n",
        );
        assert_eq!(branch(&fx).as_deref(), Some("refs/heads/topic"));
    }

    #[test]
    fn a_bisect_from_a_commit_is_detached_even_with_a_branch_of_that_name() {
        let fx = Fixture::repo_with_commit();
        let head = fx.head();
        fx.setup(&["branch", &head]);
        fx.setup(&["checkout", "-q", "--detach"]);
        write_file(&join(fx.path(), ".git/BISECT_START"), format!("{head}\n"));
        assert_eq!(branch(&fx), None);
    }

    #[test]
    fn refs_keep_unusual_characters() {
        let fx = Fixture::repo_with_commit();
        fx.setup(&["checkout", "-q", "-b", "topic\u{a0}"]);
        assert_eq!(branch(&fx).as_deref(), Some("refs/heads/topic\u{a0}"));
        let odd = "refs/heads/a\u{2028}b";
        assert_eq!(
            header(format!("branch: {odd}\r\nhead: unborn\n")),
            fields(odd, "unborn")
        );
    }

    #[test]
    fn an_unborn_branch_has_no_head_commit() {
        let fx = Fixture::repo();
        fx.setup(&["symbolic-ref", "HEAD", "refs/heads/main"]);
        assert_eq!(branch(&fx).as_deref(), Some("refs/heads/main"));
        assert_eq!(head_commit(&fx.git(), fx.path()).unwrap(), None);
        assert_eq!(
            head_snapshot(&fx.git(), fx.path()).unwrap().as_deref(),
            Some(UNBORN)
        );
    }

    /// A repository on `broken`, whose ref names no object.
    fn broken() -> Fixture {
        let fx = Fixture::repo_with_commit();
        fx.setup(&["switch", "-q", "-c", "broken"]);
        write_file(
            &join(fx.path(), ".git/refs/heads/broken"),
            format!("{}\n", "1".repeat(40)),
        );
        fx
    }

    #[test]
    fn a_head_with_no_readable_commit_is_an_error() {
        let fx = broken();
        let error = head_commit(&fx.git(), fx.path()).unwrap_err();
        assert_eq!(
            error.to_string(),
            format!("{}: HEAD names no readable commit", fx.path())
        );
        assert_eq!(head_snapshot(&fx.git(), fx.path()).unwrap(), None);
        let fx = Fixture::repo_with_commit();
        let head = fx.head();
        assert_eq!(
            head_commit(&fx.git(), fx.path()).unwrap(),
            Some(head.clone())
        );
        assert_eq!(head_snapshot(&fx.git(), fx.path()).unwrap(), Some(head));
    }

    #[test]
    fn a_passed_deadline_is_no_snapshot() {
        let mut fx = Fixture::repo_with_commit();
        fx.deadline = Deadline::passed();
        assert!(head_snapshot(&fx.git(), fx.path()).is_err());
    }

    #[test]
    fn a_git_state_file_that_is_no_regular_file_names_no_branch() {
        let fx = Fixture::repo_with_commit();
        fx.setup(&["checkout", "-q", "--detach"]);
        let git_dir = join(fx.path(), ".git");
        fs::create_dir_all(join(&git_dir, "rebase-merge")).unwrap();
        // Read without blocking.
        fifo(&join(&git_dir, "rebase-merge/head-name"));
        fifo(&join(&git_dir, "BISECT_START"));
        assert_eq!(branch(&fx), None);
    }

    #[test]
    fn git_failing_is_an_error_not_a_detached_or_unborn_head() {
        let fx = Fixture::repo_with_commit();
        let head = fx.head();
        let r = "refs/heads/main";
        let dir = TestDir::new();
        let path = write_note(dir.path(), r, plain_note(r, &head));
        let config = join(fx.path(), ".git/config");
        let mut text = fs::read_to_string(&config).unwrap();
        text.push_str("[broken");
        fs::write(&config, text).unwrap();
        assert!(matches!(
            current_branch(&fx.git(), fx.path()),
            Err(git::Error::Failed(_))
        ));
        assert!(matches!(
            head_commit(&fx.git(), fx.path()),
            Err(git::Error::Failed(_))
        ));
        assert_eq!(head_snapshot(&fx.git(), fx.path()).unwrap(), None);
        let got = verdict(&path, r, || head_snapshot(&fx.git(), fx.path()));
        assert_eq!(got.unwrap(), Verdict::Unknown);
    }

    #[test]
    fn git_failing_to_look_up_the_bisect_branch_is_an_error() {
        let dir = TestDir::new();
        let git_dir = join(dir.path(), "gitdir");
        write_file(&join(&git_dir, "BISECT_START"), "main\n");
        let body = format!(
            "#!/bin/sh\ncase \"$*\" in\n*symbolic-ref*) exit 1 ;;\n*--git-dir*) echo '{git_dir}' ;;\n*show-ref*) exit 128 ;;\nesac\n"
        );
        let fx = Fixture::with_program("git", Some(&body));
        let got = current_branch(&fx.git(), fx.path());
        assert!(matches!(got, Err(git::Error::Failed(_))), "{got:?}");
    }

    #[test]
    fn outside_a_repository_the_branch_is_an_error() {
        let fx = Fixture::new();
        assert!(current_branch(&fx.git(), fx.path()).is_err());
    }

    // --- the verdict ----------------------------------------------------------

    fn verdict_of(store: &str, full_ref: &str, head: Option<&str>) -> Verdict {
        let path = note_path(store, full_ref);
        verdict(&path, full_ref, || Ok(head.map(str::to_owned))).unwrap()
    }

    #[test]
    fn the_verdict_reads_head_only_for_the_note_s_branch() {
        let dir = TestDir::new();
        let store = dir.path();
        let r = "refs/heads/main";
        assert_eq!(verdict_of(store, r, Some(HEAD)), Verdict::Missing);
        write_note(store, r, plain_note(r, HEAD));
        assert_eq!(verdict_of(store, r, Some(HEAD)), Verdict::Fresh);
        assert_eq!(verdict_of(store, r, Some(&"b".repeat(40))), Verdict::Stale);
        assert_eq!(verdict_of(store, r, Some(UNBORN)), Verdict::Stale);
        // HEAD could not be read.
        assert_eq!(verdict_of(store, r, None), Verdict::Unknown);
        write_note(store, r, plain_note(r, UNBORN));
        assert_eq!(verdict_of(store, r, Some(UNBORN)), Verdict::Unknown);
        // Another branch's note is stale without reading HEAD.
        write_note(store, r, plain_note("refs/heads/other", HEAD));
        let path = note_path(store, r);
        let got = verdict(&path, r, || panic!("HEAD was read"));
        assert_eq!(got.unwrap(), Verdict::Stale);
        // A passed deadline is not a verdict.
        write_note(store, r, plain_note(r, HEAD));
        assert!(verdict(&path, r, || Err(Expired)).is_err());
    }

    #[test]
    fn a_note_that_cannot_be_read_is_unknown() {
        let dir = TestDir::new();
        let r = "refs/heads/main";
        fs::create_dir_all(note_path(dir.path(), r)).unwrap();
        assert_eq!(verdict_of(dir.path(), r, Some(HEAD)), Verdict::Unknown);
    }

    // Python's CheckTest.test_a_head_with_no_readable_commit, for the verdict.
    #[test]
    fn a_head_with_no_readable_commit_is_unknown() {
        let fx = broken();
        let dir = TestDir::new();
        let r = "refs/heads/broken";
        let path = write_note(dir.path(), r, plain_note(r, UNBORN));
        let got = verdict(&path, r, || head_snapshot(&fx.git(), fx.path()));
        assert_eq!(got.unwrap(), Verdict::Unknown);
    }

    // --- the lint (Python's LintTest) ---------------------------------------------

    #[test]
    fn a_clean_note() {
        let body = "## Next\n\n- **a**\n\n## Dropped\n\n```\n## not a section\n```\n\n## Done\n";
        let report = Lint::new().body(body);
        assert_eq!(states(&report), ["ok"]);
    }

    #[test]
    fn an_unborn_head_and_crlf() {
        let text = plain_note("refs/heads/main", UNBORN).replace('\n', "\r\n");
        assert_eq!(states(&Lint::new().main(text)), ["ok"]);
    }

    #[test]
    fn the_header_form() {
        let case = Lint::new();
        let report = case.main("branch: main\nHead: x\n\n## Next\n");
        assert_eq!(
            found(&report, "header"),
            [
                "line 2 must be `head: ...`",
                "line 1: 'main' is not a full branch ref, refs/heads/...",
            ]
        );
        assert_eq!(
            found(&case.main(plain_note("refs/heads/main", "abc")), "header"),
            ["line 2: 'abc' is neither a full commit id nor unborn"]
        );
        for branch in ["refs/heads/a..b", "refs/tags/v1", "main/x"] {
            let report = case.main(plain_note(branch, HEAD));
            assert_eq!(found(&report, "header").len(), 1, "{branch}");
        }
        for text in ["branch:refs/heads/main\n", "branch:  \n"] {
            let report = case.main(text);
            assert_eq!(
                found(&report, "header")[0],
                "line 1 must be `branch: ...`",
                "{text:?}"
            );
        }
    }

    #[test]
    fn the_name_follows_the_branch() {
        let case = Lint::new();
        let report = case.main(plain_note("refs/heads/feature/login", HEAD));
        assert_eq!(
            report.lines,
            [(
                "name",
                format!(
                    "{}: the note of refs/heads/feature/login is feature%2Flogin.md",
                    note_path(case.store(), "refs/heads/main")
                )
            )]
        );
    }

    #[test]
    fn sections() {
        let report = Lint::new().main(note(
            "refs/heads/main",
            HEAD,
            "## Next\n\n## Other\n\n## Next\n",
        ));
        assert_eq!(
            found(&report, "section"),
            [
                "line 6: section 'Other' is not one of 'Next', 'Dropped', 'Done'",
                "line 8: section 'Next' again",
            ]
        );
    }

    #[test]
    fn text_before_the_first_section() {
        let report = Lint::new().body("# Title\n\n## Next\n");
        assert_eq!(
            found(&report, "outside"),
            ["line 4: text before the first section"]
        );
        let report = Lint::new().body("\n# Title\ntext\n## Next\n");
        assert_eq!(
            found(&report, "outside"),
            ["line 5: text before the first section"]
        );
    }

    #[test]
    fn section_length() {
        let case = Lint::new();
        // From Python: a blank line inside a section counts, the ones after
        // it do not.
        let inner = note(
            "refs/heads/main",
            HEAD,
            "## Next\n- x\n\n- x\n\n\n## Done\n",
        );
        assert_eq!(
            found(&case.run("refs/heads/main", inner, Some(2)), "too-long"),
            ["line 4: section 'Next' has 3 lines; at most 2"]
        );
        let fits = note(
            "refs/heads/main",
            HEAD,
            &format!("## Next\n{}\n\n## Done\n", "- x\n".repeat(3)),
        );
        assert_eq!(
            found(&case.run("refs/heads/main", fits, Some(3)), "too-long"),
            Vec::<String>::new()
        );
        let over = note(
            "refs/heads/main",
            HEAD,
            &format!("## Next\n{}", "- x\n".repeat(4)),
        );
        assert_eq!(
            found(&case.run("refs/heads/main", over, Some(3)), "too-long"),
            ["line 4: section 'Next' has 4 lines; at most 3"]
        );
    }

    #[test]
    fn no_section_length_without_a_limit() {
        let text = note(
            "refs/heads/main",
            HEAD,
            &format!("## Next\n{}", "- x\n".repeat(1000)),
        );
        assert_eq!(states(&Lint::new().main(text)), ["ok"]);
    }

    #[test]
    fn a_nul_in_the_branch() {
        let report = Lint::new().main(plain_note("refs/heads/main\0", HEAD));
        assert_eq!(
            found(&report, "header"),
            ["line 1: 'refs/heads/main\\x00' is not a full branch ref, refs/heads/..."]
        );
    }

    #[test]
    fn closing_hashes_alone_make_an_empty_heading() {
        let text = note("refs/heads/main", HEAD, "## ###\n");
        let report =
            Lint::new().run_with("refs/heads/main", text, settings(["###", "b", "c"], None));
        assert_eq!(
            found(&report, "section"),
            ["line 4: section '' is not one of '###', 'b', 'c'"]
        );
    }

    #[test]
    fn an_unclosed_fence() {
        let report = Lint::new().main(note(
            "refs/heads/main",
            HEAD,
            "## Next\n\n````\n## Other\n```\n",
        ));
        assert_eq!(
            found(&report, "fence"),
            ["line 6: a fence never closed, so the rest is not read for sections"]
        );
        assert_eq!(found(&report, "section"), Vec::<String>::new());
    }

    #[test]
    fn only_spaces_and_tabs_are_blank() {
        let over = format!("## Next\n{}\u{a0}\n", "- x\n".repeat(3));
        let report = Lint::new().run(
            "refs/heads/main",
            note("refs/heads/main", HEAD, &over),
            Some(3),
        );
        assert_eq!(found(&report, "too-long").len(), 1);
    }

    #[test]
    fn not_utf8() {
        let report = Lint::new().main(b"branch: refs/heads/main\nhead: unborn\n\xff\n");
        assert_eq!(states(&report), ["invalid"]);
        assert!(report.attention && !report.incomplete);
    }

    #[test]
    fn a_lone_cr_ends_a_line_in_the_lint_too() {
        // Python read `Next\r## Other` as one title.
        let report = Lint::new().body("## Next\r## Other\r");
        assert_eq!(
            found(&report, "section"),
            ["line 5: section 'Other' is not one of 'Next', 'Dropped', 'Done'"]
        );
        let text = plain_note("refs/heads/main", HEAD).replace('\n', "\r");
        assert_eq!(states(&Lint::new().main(text)), ["ok"]);
    }

    #[test]
    fn a_branch_git_cannot_check_leaves_the_lint_incomplete() {
        // Git that does not start, and Git that fails, such as on a broken
        // config.
        for body in [None, Some("#!/bin/sh\nexit 128\n")] {
            let case = Lint {
                fx: Fixture::with_program("git", body),
            };
            let report = case.main(plain_note("refs/heads/main", HEAD));
            assert_eq!(states(&report), ["unchecked"], "{body:?}");
            assert!(report.incomplete);
        }
    }

    #[test]
    fn a_note_that_is_no_regular_file_is_not_read() {
        let case = Lint::new();
        let path = note_path(case.store(), "refs/heads/main");
        fs::create_dir_all(dirname(&path)).unwrap();
        fifo(&path);
        // Read without blocking, then refused.
        let report = case.run_path(&path);
        assert_eq!(states(&report), ["unreadable"]);
        let report = case.run_path(&format!("{path}.gone"));
        assert_eq!(states(&report), ["unreadable"]);
    }

    #[test]
    fn a_note_that_cannot_be_listed_leaves_the_lint_incomplete() {
        let case = Lint::new();
        let store = case.store();
        write_note(
            store,
            "refs/heads/main",
            plain_note("refs/heads/main", HEAD),
        );
        // A symlink to itself: Python's is_file raises too.
        symlink("loop.md", join(&join(store, DIR), "loop.md")).unwrap();
        assert!(notes(store).is_err());
        let report = case.all();
        assert_eq!(states(&report), ["unreadable"]);
        assert!(report.incomplete);
    }

    // macOS refuses such a name.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_note_whose_name_is_not_utf8_is_an_error() {
        use std::ffi::OsStr;
        let case = Lint::new();
        let dir = join(case.store(), DIR);
        fs::create_dir_all(&dir).unwrap();
        let name = OsStr::from_bytes(b"main\xff.md");
        fs::write(std::path::Path::new(&dir).join(name), "").unwrap();
        let error = notes(case.store()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn a_note_that_cannot_be_read_leaves_the_lint_incomplete() {
        let case = Lint::new();
        let path = note_path(case.store(), "refs/heads/main");
        fs::create_dir_all(&path).unwrap();
        let report = case.all();
        // A directory named like a note is not one.
        assert_eq!(states(&report), ["none"]);
        let report = case.run_path(&path);
        assert_eq!(states(&report), ["unreadable"]);
        assert!(report.incomplete);
    }

    #[test]
    fn every_note_is_linted_in_order() {
        let case = Lint::new();
        let store = case.store();
        let report = case.all();
        assert_eq!(
            report.lines,
            [("none", format!("{store}/{DIR}/: no notes"))]
        );
        write_note(
            store,
            "refs/heads/main",
            plain_note("refs/heads/main", HEAD),
        );
        write_note(store, "refs/heads/b", plain_note("refs/heads/b", "x"));
        fs::write(join(&join(store, DIR), "notes.txt"), "").unwrap();
        let report = case.all();
        assert_eq!(states(&report), ["header", "ok"]);
        assert_eq!(
            notes(store).unwrap(),
            [
                note_path(store, "refs/heads/b"),
                note_path(store, "refs/heads/main")
            ]
        );
    }

    #[test]
    fn a_handoff_directory_that_cannot_be_read_leaves_the_lint_incomplete() {
        let case = Lint::new();
        fs::write(join(case.store(), DIR), "").unwrap();
        assert_eq!(notes(case.store()).unwrap(), Vec::<String>::new());
        fs::remove_file(join(case.store(), DIR)).unwrap();
        symlink(DIR, join(case.store(), DIR)).unwrap();
        let report = case.all();
        assert_eq!(states(&report), ["unreadable"]);
        assert!(report.incomplete);
    }
}
