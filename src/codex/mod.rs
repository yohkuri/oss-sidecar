//! What the tool knows of Codex beyond its hooks: how it reads its
//! arguments ([`args`]), what it loads from `.codex/` ([`layers`]), what
//! the user has it [`trust`], and what it says of the hooks itself ([`live`]).

pub mod args;
pub mod layers;
pub mod live;
pub mod trust;
