//! One line per finding, starting with its state: Python's `report.Report`.
//!
//! `print_messages` comes with the commands that use it.

use std::fmt;

use crate::base::text::one_line;

/// An action that a dry run only tells of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Removed,
    Unset,
    /// An entry taken out of a file.
    Dropped,
    Copied,
}

/// The findings of a command, in order, and what they add up to.
#[derive(Debug, Default)]
pub struct Report {
    /// Each finding's state and message.
    pub lines: Vec<(&'static str, String)>,
    /// Whether a finding needs the user: the command exits 1.
    pub attention: bool,
    /// Whether something could not be checked: the command exits 2.
    pub incomplete: bool,
    /// Whether the actions are only planned, which their states then say.
    pub dry_run: bool,
}

impl Report {
    pub fn new() -> Report {
        Report::default()
    }

    /// A finding that needs nothing.
    pub fn add(&mut self, state: &'static str, message: impl Into<String>) {
        self.lines.push((state, message.into()));
    }

    /// What was done, or with `dry_run` what would be.
    pub fn did(&mut self, action: Action, message: impl Into<String>) {
        let state = match (action, self.dry_run) {
            (Action::Removed, false) => "removed",
            (Action::Removed, true) => "would-remove",
            (Action::Unset, false) => "unset",
            (Action::Unset, true) => "would-unset",
            (Action::Dropped, false) => "dropped",
            (Action::Dropped, true) => "would-drop",
            (Action::Copied, false) => "copied",
            (Action::Copied, true) => "would-copy",
        };
        self.add(state, message);
    }

    /// A finding that needs the user.
    pub fn problem(&mut self, state: &'static str, message: impl Into<String>) {
        self.add(state, message);
        self.attention = true;
    }

    /// Something that could not be checked.
    pub fn unchecked(&mut self, state: &'static str, message: impl Into<String>) {
        self.problem(state, message);
        self.incomplete = true;
    }
}

/// The findings, the states padded to one width, each message on one line.
impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let width = self.lines.iter().map(|(s, _)| s.len()).max().unwrap_or(0);
        for (state, message) in &self.lines {
            writeln!(f, "{state:<width$}  {}", one_line(message))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn states_line_up_and_findings_stay_on_one_line() {
        let mut report = Report::new();
        report.add("ok", "a");
        report.add("note", "a\nb\u{2028}c");
        assert_eq!(report.to_string(), "ok    a\nnote  a\\nb\\u2028c\n");
        assert_eq!(Report::new().to_string(), "");
    }

    #[test]
    fn a_dry_run_says_what_it_would_do() {
        let mut report = Report {
            dry_run: true,
            ..Report::new()
        };
        report.did(Action::Removed, "a");
        report.add("note", "b");
        assert_eq!(report.to_string(), "would-remove  a\nnote          b\n");
    }

    #[test]
    fn what_could_not_be_checked_needs_the_user_too() {
        let mut report = Report::new();
        report.unchecked("unreadable", "c");
        assert!(report.attention && report.incomplete);
    }

    #[test]
    fn problems_need_the_user_and_unchecked_ones_leave_it_incomplete() {
        let mut report = Report::new();
        report.add("ok", "a");
        assert!(!report.attention && !report.incomplete);
        report.problem("stale", "b");
        assert!(report.attention && !report.incomplete);
        report.unchecked("unreadable", "c");
        assert!(report.attention && report.incomplete);
    }
}
