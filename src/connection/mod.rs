//! The files that connect a checkout to its sidecar: Python's `connection`,
//! `items` and `item_writes`. Each worktree has items of its own, [`gemini`]
//! and [`codex`], which the tool changes only where they are its own. In the
//! two files that it shares with others, [`exclude`] and [`settings`], it
//! changes only its own entries.

pub mod aside;
pub mod codex;
pub mod exclude;
pub mod gemini;
pub mod settings;
pub mod standing;

use std::fmt;
use std::io;

use crate::ownership;

/// Why an item was not written.
#[derive(Debug)]
pub enum Error {
    /// The record of it could not be, without which the tool writes nothing.
    Record(ownership::Error),
    /// The item itself; the record tells what was left.
    Item(io::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Record(e) => e.fmt(f),
            Error::Item(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for Error {}

impl From<ownership::Error> for Error {
    fn from(e: ownership::Error) -> Error {
        Error::Record(e)
    }
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Error {
        Error::Item(e)
    }
}

/// Something else is where the tool's item was a moment ago.
fn changed_just_now() -> io::Error {
    io::Error::other("changed just now; left alone, so try again")
}

/// The error of making an item at a path that was free a moment ago.
fn not_made(e: io::Error) -> io::Error {
    match e.kind() {
        io::ErrorKind::AlreadyExists => io::Error::new(
            e.kind(),
            "someone else made it just now; left alone, so try again",
        ),
        _ => e,
    }
}
