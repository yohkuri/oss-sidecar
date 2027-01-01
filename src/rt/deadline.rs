//! One deadline per hook call, shared by the call's child processes.
//!
//! The work asks for it at its own steps through [`Deadline::check`], and
//! while it waits for a child, which [`super::proc::run`] bounds by the time
//! left. A hook call's deadline also has a [`Watch`], whose watchdog ends
//! the call at the deadline wherever the work is, and stops the child it
//! waits for.

use std::fmt;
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

    /// The time a step may take: `limit`, or less, so as to leave `reserve`
    /// until the deadline; None when that leaves nothing.
    pub fn time_for(&self, limit: Duration, reserve: Duration) -> Option<Duration> {
        share(self.remaining(), limit, reserve)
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

/// [`Deadline::time_for`], with `left` until the deadline, None without one.
pub(crate) fn share(
    left: Option<Duration>,
    limit: Duration,
    reserve: Duration,
) -> Option<Duration> {
    let time = left.map_or(limit, |left| left.saturating_sub(reserve).min(limit));
    (!time.is_zero()).then_some(time)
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
    fn a_step_takes_at_most_what_the_reserve_leaves() {
        let ms = Duration::from_millis;
        let step = |left| share(left, ms(1000), ms(500));
        assert_eq!(step(None), Some(ms(1000)));
        assert_eq!(step(Some(ms(5000))), Some(ms(1000)));
        assert_eq!(step(Some(ms(1200))), Some(ms(700)));
        assert_eq!(step(Some(ms(500))), None);
        assert_eq!(step(Some(ms(400))), None);
        assert_eq!(share(None, Duration::ZERO, ms(500)), None);
        assert_eq!(Deadline::unarmed().time_for(LONG, ms(500)), Some(LONG));
        assert_eq!(Deadline::passed().time_for(LONG, ms(500)), None);
    }

    #[test]
    fn check_expires_once_the_deadline_passes() {
        assert_eq!(Deadline::after(LONG).check(), Ok(()));
        assert_eq!(Deadline::passed().check(), Err(Expired));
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
