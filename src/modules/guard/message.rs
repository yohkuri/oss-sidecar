//! What a message says.

use std::ffi::OsStr;
use std::fs;
use std::path::Path;
use std::str;

use super::policy::{Word, first_in};
use super::{Problem, Result, Stop};
use crate::git::{Git, decode};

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
        .map(|line| (!line.starts_with(comment.as_bytes())).then_some(line));
    check("commit message", lines, encoding.as_deref(), words)
}

/// The string that starts a comment. `core.commentChar` and
/// `core.commentString` are one setting, and the last of either wins. Under
/// `auto`, Git takes `#` unless the message starts a line with it.
fn comment_string(git: &Git, top: &str) -> Result<String> {
    let pattern = r"^core\.comment(char|string)$";
    let Some(output) = git.ask(&["config", "-z", "--get-regexp", pattern], top)? else {
        return Ok("#".to_owned());
    };
    let settings = decode(&output.stdout)?;
    let last = settings.trim_end_matches('\0').rsplit('\0').next();
    let value = last.and_then(|last| Some(last.split_once('\n')?.1));
    let value = value.filter(|value| !value.eq_ignore_ascii_case("auto"));
    Ok(value.unwrap_or("#").to_owned())
}

/// The problems of a message's `lines`, None for one to pass over, which is
/// in `encoding`, UTF-8 when Git names none.
///
/// A word that is not ASCII is found in UTF-8 only, so a message that is
/// not in UTF-8 then stops the command rather than pass unread.
fn check<'l>(
    place: &str,
    lines: impl Iterator<Item = Option<&'l [u8]>>,
    encoding: Option<&str>,
    words: &[Word],
) -> Result<Vec<Problem>> {
    let utf8 = |name: &str| ["utf-8", "utf8"].contains(&name.to_ascii_lowercase().as_str());
    let encoding = encoding.filter(|name| !utf8(name));
    let mut problems = Vec::new();
    for (number, line) in (1..).zip(lines) {
        let Some(line) = line else { continue };
        if let Some(word) = first_in(words, line) {
            problems.push(word.found(&format!("{place} line {number}")));
        } else if let Some(word) = needs_utf8(words)
            && (encoding.is_some() || str::from_utf8(line).is_err())
        {
            let encoding = encoding.map_or(String::new(), |name| format!(" but in {name}"));
            return Err(Stop::new(format!(
                "the {place} is not in UTF-8{encoding}, so {:?} cannot be looked for in it; \
                 write it in UTF-8, with i18n.commitEncoding unset",
                word.text
            )));
        }
    }
    Ok(problems)
}

/// The first of `words` that can only be found in UTF-8.
fn needs_utf8(words: &[Word]) -> Option<&Word> {
    words.iter().find(|word| !word.text.is_ascii())
}
