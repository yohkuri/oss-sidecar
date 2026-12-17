//! The files that connect a checkout to its sidecar: Python's `connection`
//! and `items`. Each worktree has items of its own, [`gemini`] and
//! [`codex`], of which so far only whose they are is told. In the two that
//! the tool shares with others, [`exclude`] and [`settings`], it changes
//! only its own entries.

pub mod codex;
pub mod exclude;
pub mod gemini;
pub mod settings;
pub mod standing;
