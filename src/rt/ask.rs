//! Asking the user before something that only they may decide.

use std::io::{self, IsTerminal};

/// Whether someone can be asked: the question and what is said meanwhile go
/// to stderr, the findings to stdout at the end.
pub fn at_terminal() -> bool {
    io::stdin().is_terminal() && io::stderr().is_terminal()
}

/// Whether the user answers yes to `question`; anything else is a no.
pub fn agreed(question: &str) -> Result<bool, String> {
    eprint!("{question} [y/N] ");
    let mut answer = String::new();
    let read = io::stdin().read_line(&mut answer);
    read.map_err(|e| format!("the answer could not be read: {e}"))?;
    Ok(matches!(answer.trim().to_lowercase().as_str(), "y" | "yes"))
}
