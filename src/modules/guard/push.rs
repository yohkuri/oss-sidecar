//! What a push would publish.

use std::ffi::OsString;
use std::str;

use super::diff::{self, Matches, cut};
use super::message;
use super::policy::{Policy, first_in};
use super::published::Published;
use super::{Problem, Repo, Result, Stop};
use crate::base::text;
use crate::git::{Call, Git, is_object_id};

const REWRITE_COMMIT: &str = "write the commit again with i18n.commitEncoding unset";
const REWRITE_TAG: &str = "make the tag again in UTF-8";
const MERGE_COMMIT: &str = "merge the commit that the tag names instead of the tag";

/// A ref that the push sets at its destination.
pub struct Update<'i> {
    /// The object it is to name; zeros delete the ref.
    local: &'i str,
    remote_ref: &'i [u8],
    /// What it names there now; zeros when it is new.
    remote: &'i str,
}

impl<'i> Update<'i> {
    /// `<local ref> <object> <remote ref> <object>`, read from the right:
    /// the local ref is what the user wrote, which may hold a space, as in
    /// `HEAD^{/fix bug}`.
    fn parse(line: &'i [u8]) -> Option<Update<'i>> {
        let mut fields = line.rsplitn(4, |&b| b == b' ');
        let remote = object_id(fields.next()?)?;
        let remote_ref = fields.next()?;
        let local = object_id(fields.next()?)?;
        fields.next()?;
        Some(Update {
            local,
            remote_ref,
            remote,
        })
    }

    pub fn deletes(&self) -> bool {
        is_zero(self.local)
    }
}

fn object_id(id: &[u8]) -> Option<&str> {
    str::from_utf8(id).ok().filter(|id| is_object_id(id))
}

fn is_zero(id: &str) -> bool {
    id.bytes().all(|b| b == b'0')
}

/// The updates that Git wrote to the hook's standard input. A local ref
/// with a line break in it, as in `HEAD^{/a<LF>b}`, spans lines, and what is
/// needed is on its last.
pub fn updates(input: &[u8]) -> Result<Vec<Update<'_>>> {
    let mut updates = Vec::new();
    let mut unread = None;
    for line in input.split(|&b| b == b'\n') {
        if let Some(update) = Update::parse(line) {
            updates.push(update);
            unread = None;
        } else if !line.is_empty() {
            unread = Some(line);
        }
    }
    match unread {
        None => Ok(updates),
        Some(line) => Err(Stop::new(format!(
            "cannot read what Git pushes from {}",
            text::repr(&String::from_utf8_lossy(line))
        ))),
    }
}

/// What the push adds to its destination: the names of the refs, the
/// annotated tags they name, and each commit that is neither published nor
/// at the destination yet. `args` are the hook's: the destination's name, or
/// its URL when it has none, and its URL.
pub fn check(
    git: &Git,
    repo: &Repo,
    policy: &Policy,
    args: &[OsString],
    updates: &[Update],
) -> Result<Vec<Problem>> {
    let [remote, url] = args else {
        return Err(Stop::new("Git named no destination"));
    };
    let top = &repo.top;
    let push = Push { git, top, policy };
    let mut problems = Vec::new();
    // The walk fetches nothing: a commit that is missing stops the push.
    let mut walk = ["--no-lazy-fetch", "rev-list", "--parents"]
        .map(str::to_owned)
        .to_vec();
    for update in updates.iter().filter(|update| !update.deletes()) {
        let to = String::from_utf8_lossy(update.remote_ref);
        if let Some(word) = first_in(&policy.words, update.remote_ref) {
            problems.push(word.found(&format!("{to} (destination ref)")));
        }
        walk.push(push.check_tags(update.local, &to, &mut problems)?);
    }

    let published = Published::new(git, top, policy.public.as_ref())?;
    walk.push("--not".to_owned());
    walk.extend_from_slice(&published.refs);
    if let (Some(remote), Some(url)) = (remote.to_str(), url.to_str()) {
        walk.extend(published.refs_at(remote, url));
    }
    // Only for what comes after it: the destination may hold what is not
    // here, but a tip that is not here must stop the push.
    walk.push("--ignore-missing".to_owned());
    let theirs = updates.iter().map(|update| update.remote);
    walk.extend(theirs.filter(|id| !is_zero(id)).map(str::to_owned));

    for line in git.out(&walk, top, Call::CHECKED)?.lines() {
        let (id, parents) = line.split_once(' ').unwrap_or((line, ""));
        let parents: Vec<&str> = parents.split_terminator(' ').collect();
        problems.extend(push.check_commit(id, &parents, &published)?);
    }
    Ok(problems)
}

struct Push<'a> {
    git: &'a Git<'a>,
    top: &'a str,
    policy: &'a Policy,
}

impl Push<'_> {
    fn object(&self, kind: &str, id: &str) -> Result<Vec<u8>> {
        let output = self
            .git
            .run(&["cat-file", kind, id], self.top, Call::CHECKED)?;
        Ok(output.stdout)
    }

    /// The commit that the object `id`, pushed to the ref `to`, comes to.
    /// Adds the problems of the annotated tags on the way, published or not.
    fn check_tags(&self, id: &str, to: &str, problems: &mut Vec<Problem>) -> Result<String> {
        let mut id = id.to_owned();
        loop {
            let args = ["cat-file", "-t", &id];
            let kind = self.git.out(&args, self.top, Call::CHECKED)?;
            match kind.as_str() {
                "commit" => return Ok(id),
                "tag" => {
                    let data = self.object("tag", &id)?;
                    let tag = Object::read(&data);
                    // A tag can name another, so which one it is.
                    let place = format!("{to} tag {}", &id[..12]);
                    problems.extend(self.check_tag(&place, &tag, REWRITE_TAG)?);
                    let named = tag.header("object").and_then(object_id);
                    let unread = || Stop::new(format!("{to}: cannot read what the tag {id} names"));
                    id = named.ok_or_else(unread)?.to_owned();
                }
                _ => {
                    return Err(Stop::new(format!(
                        "{to}: {id} is a {kind}, and the guard checks only commits"
                    )));
                }
            }
        }
    }

    /// The problems of a tag's own name, which it keeps under any ref, and
    /// of its message.
    fn check_tag(&self, place: &str, tag: &Object, remedy: &str) -> Result<Vec<Problem>> {
        let text = tag.text(remedy);
        let words = &self.policy.words;
        let name = tag.header("tag").unwrap_or_default();
        let mut problems = Vec::new();
        problems.extend(text.check_line(&format!("{place} name"), name, words)?);
        let place = format!("{place} message");
        problems.extend(text.check(&place, tag.message_lines(), words)?);
        Ok(problems)
    }

    /// The problems of the commit `id`, which the walk saw with `parents`:
    /// its message, and what it adds against its first parent. A merge
    /// answers only for what is new against those of its other parents that
    /// are published too; one that only the destination holds is not.
    fn check_commit(
        &self,
        id: &str,
        parents: &[&str],
        published: &Published,
    ) -> Result<Vec<Problem>> {
        let Push { git, top, policy } = *self;
        let data = self.object("commit", id)?;
        let commit = Object::read(&data);
        // Git runs without grafts and replace refs, so only at the end of a
        // shallow clone's history does the walk see others than are stored.
        if !commit
            .all("parent")
            .eq(parents.iter().map(|id| id.as_bytes()))
        {
            return Err(Stop::new(format!(
                "the push reaches the end of the shallow clone's history at {id}, past which the \
                 guard cannot tell what is published; run git fetch --unshallow"
            )));
        }

        let short = &id[..12];
        let text = commit.text(REWRITE_COMMIT);
        let place = format!("{short} commit message");
        let mut problems = text.check(&place, commit.message_lines(), &policy.words)?;
        // A signed tag that the merge took in, kept whole.
        for tag in commit.all("mergetag") {
            let place = format!("{short} merged tag");
            problems.extend(self.check_tag(&place, &Object::read(tag), MERGE_COMMIT)?);
        }

        let added = diff::of_commit(git, top, None, id)?;
        let mut matches = Matches::find(&added, &policy.words)?;
        let others = parents.get(1..).unwrap_or_default();
        published.keep_new(&mut matches, others, |parent| {
            diff::of_commit(git, top, Some(parent), id)
        })?;
        problems.extend(matches.problems(&format!("{short} ")));
        Ok(problems)
    }
}

/// A commit or an annotated tag as stored.
struct Object<'d> {
    /// Each with its continuation lines, without the space they begin with.
    headers: Vec<(&'d [u8], Vec<u8>)>,
    message: &'d [u8],
}

impl<'d> Object<'d> {
    fn read(data: &'d [u8]) -> Object<'d> {
        let mut headers: Vec<(&[u8], Vec<u8>)> = Vec::new();
        let mut rest = data;
        while !rest.is_empty() {
            let (line, after) = cut(rest, b'\n').unwrap_or((rest, b""));
            rest = after;
            if line.is_empty() {
                break;
            }
            if let (Some(more), Some((_, value))) = (line.strip_prefix(b" "), headers.last_mut()) {
                value.push(b'\n');
                value.extend(more);
            } else {
                let (name, value) = cut(line, b' ').unwrap_or((line, b""));
                headers.push((name, value.to_vec()));
            }
        }
        Object {
            headers,
            message: rest,
        }
    }

    fn all(&self, key: &'static str) -> impl Iterator<Item = &[u8]> {
        let named = self.headers.iter();
        let named = named.filter(move |(name, _)| *name == key.as_bytes());
        named.map(|(_, value)| value.as_slice())
    }

    fn header(&self, key: &'static str) -> Option<&[u8]> {
        self.all(key).next()
    }

    /// How to read its message and its name, with what to do when they
    /// cannot be read.
    fn text<'r>(&self, remedy: &'r str) -> message::Text<'r> {
        let encoding = self.header("encoding");
        message::Text {
            encoding: encoding.map(|name| String::from_utf8_lossy(name).into_owned()),
            remedy,
        }
    }

    fn message_lines(&self) -> impl Iterator<Item = (&'d [u8], usize)> {
        self.message.split(|&b| b == b'\n').zip(1..)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const ZERO: &str = "0000000000000000000000000000000000000000";

    #[test]
    fn updates_are_read_from_the_right() {
        let input = format!(
            "HEAD^{{/a\n\nb c}} {A} refs/heads/x {ZERO}\n(delete) {ZERO} refs/heads/y {B}\n"
        );
        let updates = updates(input.as_bytes()).unwrap();
        let told = updates.iter().map(|u| (u.local, u.remote_ref, u.remote));
        let want = [
            (A, &b"refs/heads/x"[..], ZERO),
            (ZERO, &b"refs/heads/y"[..], B),
        ];
        assert_eq!(told.collect::<Vec<_>>(), want);
        assert_eq!([updates[0].deletes(), updates[1].deletes()], [false, true]);
    }

    #[test]
    fn input_that_is_no_update_is_an_error() {
        assert!(updates(b"").unwrap().is_empty());
        let good = format!("main {A} refs/heads/main {B}\n");
        for input in [
            "garbage\n".to_owned(),
            format!("{good}main {A} refs/heads/main"),
            format!("{A} refs/heads/main {B}\n"),
        ] {
            assert!(updates(input.as_bytes()).is_err(), "{input}");
        }
    }

    #[test]
    fn a_header_keeps_its_continuation_lines() {
        let data =
            b"tree t\nparent a\nparent b\nmergetag object o\n tag v1\n \n signed\n\nm\n\nn\n";
        let commit = Object::read(data);
        let parents: Vec<&[u8]> = commit.all("parent").collect();
        assert_eq!(parents, [b"a", b"b"]);
        assert_eq!(commit.message, b"m\n\nn\n");
        let tag = Object::read(commit.header("mergetag").unwrap());
        assert_eq!(tag.header("tag"), Some(&b"v1"[..]));
        assert_eq!(tag.message, b"signed");
        assert_eq!(commit.text("").encoding, None);
        assert_eq!(Object::read(b"tree t\n").message, b"");
    }
}
