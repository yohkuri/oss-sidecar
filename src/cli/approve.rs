//! `approve`: lets hooks run the scripts of the sidecar in this clone, as
//! they are now.

use super::roots::{Place, checked_link, place};
use super::{Printed, Result, with_git};
use crate::approval::{self, SCRIPTS};
use crate::base::text::one_line;
use crate::prelude::STORE_KEY;
use crate::report::Report;
use crate::rt::{ask, interrupt};
use crate::{NAME, ownership};

/// Shows the scripts of the sidecar that the current checkout is linked to,
/// asks, and makes them the approved ones of the clone, all together: the
/// copy of one that the sidecar no longer has goes. It asks only about a
/// script that is not approved as it is.
pub(super) fn run() -> Result<Printed> {
    with_git(|git, cwd| {
        let Place::Checkout { top, linked } = place(git, cwd)? else {
            let why = format!("this is a sidecar; run {NAME} approve in the checkout it is for");
            return Err(why.into());
        };
        let link = checked_link(git, &linked, &top)?;
        link.target.manifest.require_supported()?;
        let (store, common_dir) = (&link.target.store, &link.common_dir);
        let mut scripts = Vec::new();
        let mut gone = Vec::new();
        for name in SCRIPTS {
            match approval::offered(store, name)? {
                Some(content) => scripts.push((name, content)),
                None => gone.push(name),
            }
        }
        let mut asked = false;
        for (name, content) in &scripts {
            asked |= !is_approved(common_dir, name, content)?;
        }
        if asked {
            if !ask::at_terminal() {
                return Err("it asks before it approves, and there is no terminal".into());
            }
            let clone = link.main.as_ref().unwrap_or(&top);
            eprint!("{}", consent(clone, store, &scripts));
            if !ask::agreed("Approve them?")? {
                return Err("not approved; nothing was changed".into());
            }
        }
        // Read again under the lock: an answer takes its time, and a link to
        // another sidecar or an unlink takes the copies away.
        let _lock = ownership::lock(common_dir)?;
        if git.config_get(&top, STORE_KEY)?.as_ref() != Some(&linked) {
            return Err("the link changed meanwhile; nothing was approved".into());
        }
        // Another approve may have made a copy of it.
        for name in &gone {
            if approval::offered(store, name)?.is_some() {
                return Err("the sidecar got a script meanwhile; nothing was changed".into());
            }
        }
        // So that Ctrl-C leaves the copies all old or all new.
        let _held = interrupt::hold();
        let mut report = Report::new();
        Ok(
            match save(common_dir, &scripts, &gone, asked, &mut report) {
                Ok(()) => report.into(),
                // After what was done until then.
                Err(why) => Printed::failed("approve", report, &*why),
            },
        )
    })
}

fn is_approved(common_dir: &str, name: &str, content: &str) -> Result<bool> {
    let approved = approval::approved(common_dir, name)?;
    Ok(approved.as_deref() == Some(content.as_bytes()))
}

/// Makes `scripts` the approved ones, which the user was `asked` about unless
/// they all were already, and takes the copies of `gone` away.
fn save(
    common_dir: &str,
    scripts: &[(&str, String)],
    gone: &[&'static str],
    asked: bool,
    report: &mut Report,
) -> Result<()> {
    for (name, content) in scripts {
        let path = approval::approved_path(common_dir, name);
        if is_approved(common_dir, name, content)? {
            report.add("ok", format!("{name}, approved already"));
            continue;
        }
        if !asked {
            return Err("the approval was taken back meanwhile; run this again".into());
        }
        approval::approve(common_dir, name, content).map_err(|e| format!("{path}: {e}"))?;
        report.add("approved", format!("{name}, as {path}"));
    }
    for &name in gone {
        let path = approval::approved_path(common_dir, name);
        let removed = approval::withdraw(common_dir, &[name]);
        if !removed.map_err(|e| format!("{path}: {e}"))?.is_empty() {
            report.add("removed", format!("{path}: the sidecar has none by now"));
        }
    }
    if report.lines.is_empty() {
        report.add("note", "the sidecar has no script for hooks to run");
    }
    Ok(())
}

/// The scripts, and what approving them for the clone at `clone` means.
fn consent(clone: &str, store: &str, scripts: &[(&str, String)]) -> String {
    let mut text = String::new();
    for (name, content) in scripts {
        text += &format!("--- {}\n", one_line(&approval::offered_path(store, name)));
        // Line by line, with its tabs. No other control character reaches the
        // terminal, where it could hide the rest, nor does a CR that ends a
        // line, which keeps the script from running, go unseen.
        for line in content.split_terminator('\n') {
            let line: Vec<String> = line.split('\t').map(one_line).collect();
            text += &(line.join("\t") + "\n");
        }
    }
    text + &format!(
        "---\n\
         Approved, these run by themselves in the clone {}:\n\
         - in all of its worktrees, for every session of Claude Code, Codex and Antigravity that\n\
         \x20 works or writes there, also one that was started only to read\n\
         - with whatever they call in the checkout, such as its scripts, build.rs or tools in\n\
         \x20 target/, as it is at that time: an agent, or a branch of someone else's, can change it\n\
         - outside the agent's sandbox and its permission checks: they can write wherever you can,\n\
         \x20 read your credentials and use the network. One that starts itself again under\n\
         \x20 codex sandbox writes only in the checkout and the temporary directories and has no\n\
         \x20 network, but still reads everything\n\
         This keeps a change in the sidecar from changing what runs. It does not protect you from\n\
         code in the checkout: look at the branches of others in another clone.\n",
        one_line(clone)
    )
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::base::testdir::{TestDir, file, names};

    const SCRIPT: (&str, &str) = ("after-write", "#!/bin/sh\n");
    const COPIES: &str = "oss-sidecar/hooks";

    /// What [`save`] tells, and why it failed.
    fn saved(dir: &TestDir, gone: &[&'static str], asked: bool) -> (Vec<String>, Option<String>) {
        let scripts = match gone {
            [] => vec![(SCRIPT.0, SCRIPT.1.to_owned())],
            _ => Vec::new(),
        };
        let mut report = Report::new();
        let saved = save(dir.path(), &scripts, gone, asked, &mut report);
        let states = report.lines.iter().map(|(state, _)| (*state).to_owned());
        (states.collect(), saved.err().map(|e| e.to_string()))
    }

    #[test]
    fn an_approval_taken_back_meanwhile_does_not_come_back_unasked() {
        let dir = TestDir::new();
        assert_eq!(saved(&dir, &[], true), (vec!["approved".into()], None));
        assert_eq!(saved(&dir, &[], false), (vec!["ok".into()], None));
        fs::remove_file(dir.at("oss-sidecar/hooks/after-write")).unwrap();
        let (states, why) = saved(&dir, &[], false);
        assert!(states.is_empty(), "{states:?}");
        assert!(why.unwrap().contains("taken back meanwhile"));
        assert!(names(&dir.at(COPIES)).is_empty());
    }

    #[test]
    fn a_failure_halfway_tells_which_copies_are_gone() {
        let dir = TestDir::new();
        // A directory is not removed as a file is.
        fs::create_dir_all(dir.at("oss-sidecar/hooks/before-stop")).unwrap();
        file(&dir.at("oss-sidecar/hooks/after-write"), 0o700);
        let (states, why) = saved(&dir, &SCRIPTS, false);
        assert_eq!(states, ["removed"]);
        assert!(why.unwrap().contains("hooks/before-stop: "));
        assert_eq!(names(&dir.at(COPIES)), ["before-stop"]);
    }
}
