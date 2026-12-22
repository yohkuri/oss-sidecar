//! What the tool knows of Codex beyond its hooks: how it reads its
//! arguments ([`args`]), what it loads from `.codex/` ([`layers`]) and what
//! the user has it [`trust`].

pub mod args;
pub mod layers;
pub mod trust;
