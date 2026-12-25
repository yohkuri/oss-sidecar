//! One deadline per hook call, shared by the call's child processes.
//!
//! The work asks for it at its own steps through [`Deadline::check`], and
//! while it waits for a child, which [`super::proc::run`] bounds by the time
//! left. A hook call's deadline also has a [`Watch`], whose watchdog ends
//! the call at the deadline wherever the work is, and stops the child it
//! waits for. Only the last step of a save is not cut:
//! [`Deadline::commit`].

use std::fmt;
use std::io;
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::watch::Watch;

/// The call's deadline passed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Expired;

impl fmt::Display for Expired {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the deadline passed")
    }
}

impl std::error::Error for Expired {}

/// A call's deadline, or none outside a hook call.
#[derive(Debug)]
pub struct Deadline(State);

#[derive(Debug)]
enum State {
    Unarmed,
    Armed(Instant),
    /// A hook call's, whose watchdog ends the call then.
    Watched(Arc<Watch>),
}

impl Deadline {
    /// No deadline: nothing expires and children run as long as they take.
    pub const fn unarmed() -> Deadline {
        Deadline(State::Unarmed)
    }

    /// The deadline `budget` from now.
    pub fn after(budget: Duration) -> Deadline {
        Deadline(State::Armed(Instant::now() + budget))
    }

    /// The deadline of `watch`, whose watchdog ends the call then.
    pub fn watched(watch: Arc<Watch>) -> Deadline {
        Deadline(State::Watched(watch))
    }

    /// Whether there is a deadline.
    pub fn is_armed(&self) -> bool {
        !matches!(self.0, State::Unarmed)
    }

    fn until(&self) -> Option<Instant> {
        match &self.0 {
            State::Unarmed => None,
            State::Armed(until) => Some(*until),
            State::Watched(watch) => Some(watch.until()),
        }
    }

    /// The time left, zero once it passed; `None` when unarmed.
    pub fn remaining(&self) -> Option<Duration> {
        self.until()
            .map(|until| until.saturating_duration_since(Instant::now()))
    }

    /// `Expired` once the deadline has passed.
    pub fn check(&self) -> Result<(), Expired> {
        let expired = match &self.0 {
            State::Unarmed => false,
            State::Armed(until) => Instant::now() >= *until,
            State::Watched(watch) => watch.expired(),
        };
        if expired { Err(Expired) } else { Ok(()) }
    }

    /// Runs `commit`, the last step of a save, which must finish once
    /// begun, unless the deadline has passed. What it gives, an error
    /// included, stands even if the deadline passes meanwhile: the save was
    /// made or it was not. One commit per call.
    pub fn commit<T>(
        &self,
        commit: impl FnOnce() -> io::Result<T>,
    ) -> Result<io::Result<T>, Expired> {
        if let State::Watched(watch) = &self.0 {
            return watch.commit(commit);
        }
        self.check()?;
        Ok(commit())
    }

    /// The watch of a hook call.
    pub(crate) fn watch(&self) -> Option<&Watch> {
        match &self.0 {
            State::Watched(watch) => Some(watch),
            _ => None,
        }
    }

    /// When waiting has to stop for the deadline: `None` when unarmed, or
    /// when the watchdog stops the wait instead.
    pub(crate) fn limit(&self) -> Option<Instant> {
        match &self.0 {
            State::Armed(until) => Some(*until),
            _ => None,
        }
    }
}

#[cfg(test)]
impl Deadline {
    /// A deadline that has just passed.
    pub(crate) fn passed() -> Deadline {
        Deadline(State::Armed(Instant::now()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LONG: Duration = Duration::from_secs(60);

    #[test]
    fn unarmed_never_expires() {
        let deadline = Deadline::unarmed();
        assert!(!deadline.is_armed());
        assert_eq!(deadline.remaining(), None);
        assert_eq!(deadline.check(), Ok(()));
        assert_eq!(deadline.limit(), None);
    }

    #[test]
    fn remaining_counts_down_to_zero() {
        let deadline = Deadline::after(LONG);
        let left = deadline.remaining().unwrap();
        assert!(
            left <= LONG && left > LONG - Duration::from_secs(5),
            "{left:?}"
        );
        assert_eq!(Deadline::passed().remaining(), Some(Duration::ZERO));
    }

    #[test]
    fn check_expires_once_the_deadline_passes() {
        assert_eq!(Deadline::after(LONG).check(), Ok(()));
        assert_eq!(Deadline::passed().check(), Err(Expired));
    }

    #[test]
    fn a_commit_begins_only_before_the_deadline_and_its_result_stands() {
        let deadline = Deadline::after(LONG);
        assert_eq!(deadline.commit(|| Ok(7)).unwrap().unwrap(), 7);
        let failed = deadline.commit(|| Err::<(), _>(io::Error::other("rename")));
        assert!(failed.unwrap().is_err());
        assert_eq!(Deadline::passed().commit(|| Ok(())).unwrap_err(), Expired);
        assert_eq!(Deadline::unarmed().commit(|| Ok(1)).unwrap().unwrap(), 1);
    }

    #[test]
    fn a_watched_deadline_leaves_waits_to_the_watchdog() {
        let watch = Arc::new(Watch::new(Instant::now() + LONG));
        let deadline = Deadline::watched(watch);
        assert!(deadline.is_armed());
        assert_eq!(deadline.limit(), None);
        assert_eq!(deadline.check(), Ok(()));
        let passed = Deadline::watched(Arc::new(Watch::new(Instant::now())));
        assert_eq!(passed.check(), Err(Expired));
    }
}
