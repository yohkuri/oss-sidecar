//! One line per finding, starting with its state: Python's `report.Report`.
//!
//! The dry-run states and `print_messages` come with the commands that use
//! them.

use std::io::{self, Write};

use crate::base::text::one_line;

/// The findings of a command, in order, and what they add up to.
#[derive(Debug, Default)]
pub struct Report {
    /// Each finding's state and message.
    pub lines: Vec<(&'static str, String)>,
    /// Whether a finding needs the user: the command exits 1.
    pub attention: bool,
    /// Whether something could not be checked: the command exits 2.
    pub incomplete: bool,
}

impl Report {
    pub fn new() -> Report {
        Report::default()
    }

    /// A finding that needs nothing.
    pub fn add(&mut self, state: &'static str, message: impl Into<String>) {
        self.lines.push((state, message.into()));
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

    /// The findings, the states padded to one width, each message on one
    /// line.
    pub fn print(&self, out: &mut impl Write) -> io::Result<()> {
        let width = self.lines.iter().map(|(s, _)| s.len()).max().unwrap_or(0);
        for (state, message) in &self.lines {
            writeln!(out, "{state:<width$}  {}", one_line(message))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn printed(report: &Report) -> String {
        let mut out = Vec::new();
        report.print(&mut out).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn states_line_up_and_findings_stay_on_one_line() {
        let mut report = Report::new();
        report.add("ok", "a");
        report.add("note", "a\nb\u{2028}c");
        assert_eq!(printed(&report), "ok    a\nnote  a\\nb\\u2028c\n");
        assert_eq!(printed(&Report::new()), "");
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
