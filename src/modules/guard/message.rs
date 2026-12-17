//! What a message says.

use std::ffi::OsStr;
use std::fs;
use std::path::Path;
use std::str;

use super::policy::{Word, first_in};
use super::{Problem, Result, Stop};
use crate::base::text;
use crate::git::Git;

/// Git's cut line, after the comment string and a space, under `commit
/// --verbose` and `--cleanup=scissors`: it and everything below it, the
/// diff, leave the message.
const SCISSORS: &str = "------------------------ >8 ------------------------";

/// The problems of the message in `file`, which Git gives from `top` before
/// it cleans the message up.
///
/// Its comment lines are passed over: Git's own name the branch and the
/// files, and leave the message. Those that `commit -m` keeps are left to
/// `pre-push`, which checks the saved message.
pub fn check_file(git: &Git, top: &str, file: &OsStr, words: &[Word]) -> Result<Vec<Problem>> {
    let path = Path::new(top).join(file);
    let data = fs::read(&path).map_err(|e| {
        let path = path.display();
        Stop::new(format!("cannot read the commit message {path}: {e}"))
    })?;
    // Nearly every message: no need to ask Git which lines count.
    if needs_utf8(words).is_none() && first_in(words, &data).is_none() {
        return Ok(Vec::new());
    }
    let encoding = if needs_utf8(words).is_some() {
        git.ask_text(&["config", "--get", "i18n.commitEncoding"], top)?
    } else {
        None
    };
    let comment = comment_string(git, top)?;
    let cut = format!("{comment} {SCISSORS}");
    let lines = data
        .split(|&b| b == b'\n')
        .take_while(|line| *line != cut.as_bytes())
        .zip(1..)
        .filter(|(line, _)| !line.starts_with(comment.as_bytes()));
    let text = Text {
        encoding,
        remedy: "write it in UTF-8, with i18n.commitEncoding unset",
    };
    text.check("commit message", lines, words)
}

/// The string that starts a comment. `core.commentChar` and
/// `core.commentString` are one setting, and the last of either wins. Under
/// `auto`, Git takes `#` unless the message starts a line with it.
fn comment_string(git: &Git, top: &str) -> Result<String> {
    let pattern = r"^core\.comment(char|string)$";
    let settings = git.ask_text(&["config", "--get-regexp", pattern], top)?;
    // `<key> <value>` a line; Git takes no line feed in the value.
    let last = settings.as_deref().and_then(|all| all.rsplit('\n').next());
    Ok(match last.and_then(|last| last.split_once(' ')) {
        Some((_, value)) if !value.eq_ignore_ascii_case("auto") => value.to_owned(),
        _ => "#".to_owned(),
    })
}

/// How to read a message or a tag's name.
///
/// A word that is not ASCII is found in UTF-8 only, so text that is not in
/// UTF-8 then stops the command rather than pass unread.
pub struct Text<'a> {
    /// The encoding Git names, if any; UTF-8 otherwise.
    pub encoding: Option<String>,
    /// What to do about text that is not in UTF-8.
    pub remedy: &'a str,
}

impl Text<'_> {
    /// The problems of `lines`, which come with their numbers.
    pub fn check<'l>(
        &self,
        place: &str,
        lines: impl Iterator<Item = (&'l [u8], usize)>,
        words: &[Word],
    ) -> Result<Vec<Problem>> {
        let mut problems = Vec::new();
        for (line, number) in lines {
            if let Some(word) = self.first_in(place, line, words)? {
                problems.push(word.found(&format!("{place} line {number}")));
            }
        }
        Ok(problems)
    }

    /// The problem of one `line` that has no number.
    pub fn check_line(&self, place: &str, line: &[u8], words: &[Word]) -> Result<Option<Problem>> {
        let word = self.first_in(place, line, words)?;
        Ok(word.map(|word| word.found(place)))
    }

    fn first_in<'w>(
        &self,
        place: &str,
        line: &[u8],
        words: &'w [Word],
    ) -> Result<Option<&'w Word>> {
        let found = first_in(words, line);
        if found.is_some() {
            return Ok(found);
        }
        let Some(word) = needs_utf8(words) else {
            return Ok(None);
        };
        let utf8 = |name: &&String| ["utf-8", "utf8"].contains(&name.to_ascii_lowercase().as_str());
        let other = self.encoding.as_ref().filter(|name| !utf8(name));
        if other.is_none() && str::from_utf8(line).is_ok() {
            return Ok(None);
        }
        let other = other.map_or(String::new(), |name| format!(" but in {name}"));
        Err(Stop::new(format!(
            "the {place} is not in UTF-8{other}, so {} cannot be looked for in it; {}",
            text::repr(&word.text),
            self.remedy
        )))
    }
}

/// The first of `words` that can only be found in UTF-8.
fn needs_utf8(words: &[Word]) -> Option<&Word> {
    words.iter().find(|word| !word.text.is_ascii())
}
