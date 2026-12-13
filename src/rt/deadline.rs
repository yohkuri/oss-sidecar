//! One deadline per hook call, shared by the call's child processes, from
//! Python's `deadline`.
//!
//! Python raises `Expired` in the main thread wherever the work is when a
//! timer fires. Here the work asks instead: at its own steps through
//! [`Deadline::check`], and while it waits for a child, which
//! [`super::proc::run`] bounds by the time left. A [`Deadline::held`] block
//! defers the deadline as Python's `held` does: nothing inside it expires,
//! and the check comes when the block ends without an error.

use std::cell::Cell;
use std::fmt;
use std::time::{Duration, Instant};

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
pub struct Deadline {
    until: Option<Instant>,
    /// While above 0, the deadline is deferred.
    held: Cell<u32>,
}

impl Deadline {
    /// No deadline: nothing expires and children run as long as they take.
    pub const fn unarmed() -> Deadline {
        Deadline {
            until: None,
            held: Cell::new(0),
        }
    }

    /// The deadline `budget` after `started`, the moment the process
    /// started, as Python counts it from the package's import. `Expired`
    /// when that moment has already come.
    pub fn armed(started: Instant, budget: Duration) -> Result<Deadline, Expired> {
        let deadline = Deadline {
            until: Some(started + budget),
            held: Cell::new(0),
        };
        deadline.check()?;
        Ok(deadline)
    }

    /// Whether there is a deadline, held or not.
    pub fn is_armed(&self) -> bool {
        self.until.is_some()
    }

    /// The time left, zero once it passed; `None` when unarmed.
    pub fn remaining(&self) -> Option<Duration> {
        self.until
            .map(|until| until.saturating_duration_since(Instant::now()))
    }

    /// `Expired` once the deadline has passed, unless a held block defers it.
    pub fn check(&self) -> Result<(), Expired> {
        match self.limit() {
            Some(until) if Instant::now() >= until => Err(Expired),
            _ => Ok(()),
        }
    }

    /// Runs `f`, a short block that must finish once begun, with the
    /// deadline deferred; `Expired` when it passed by the time `f` ends
    /// without an error. An error from `f` goes up as it is, as an exception
    /// leaves Python's `held` before its pending alarm raises; the next
    /// check sees the deadline then. Blocks may nest.
    pub fn held<T, E: From<Expired>>(&self, f: impl FnOnce() -> Result<T, E>) -> Result<T, E> {
        let result = {
            let _held = Held::new(&self.held);
            f()
        };
        let value = result?;
        self.check()?;
        Ok(value)
    }

    /// When waiting has to stop for the deadline: `None` when unarmed or
    /// held.
    pub(crate) fn limit(&self) -> Option<Instant> {
        if self.held.get() > 0 {
            return None;
        }
        self.until
    }
}

/// One level of a held block, given back when dropped, a panic included.
struct Held<'a>(&'a Cell<u32>);

impl<'a> Held<'a> {
    fn new(count: &'a Cell<u32>) -> Held<'a> {
        count.set(count.get() + 1);
        Held(count)
    }
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        self.0.set(self.0.get() - 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LONG: Duration = Duration::from_secs(60);

    fn passed() -> Deadline {
        let deadline = Deadline::armed(Instant::now(), Duration::from_millis(20)).unwrap();
        std::thread::sleep(Duration::from_millis(40));
        deadline
    }

    #[test]
    fn started_late_expires_at_once() {
        assert_eq!(
            Deadline::armed(Instant::now(), Duration::ZERO).unwrap_err(),
            Expired
        );
        let started = Instant::now() - Duration::from_secs(3);
        assert!(Deadline::armed(started, Duration::from_secs(2)).is_err());
        assert!(Deadline::armed(started, LONG).is_ok());
    }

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
        let deadline = Deadline::armed(Instant::now(), LONG).unwrap();
        let left = deadline.remaining().unwrap();
        assert!(
            left <= LONG && left > LONG - Duration::from_secs(5),
            "{left:?}"
        );
        assert_eq!(passed().remaining(), Some(Duration::ZERO));
    }

    #[test]
    fn check_expires_once_the_deadline_passes() {
        assert_eq!(
            Deadline::armed(Instant::now(), LONG).unwrap().check(),
            Ok(())
        );
        assert_eq!(passed().check(), Err(Expired));
    }

    #[test]
    fn a_held_block_defers_the_deadline_to_its_end() {
        let deadline = Deadline::armed(Instant::now(), Duration::from_millis(20)).unwrap();
        let inner = deadline.held(|| {
            std::thread::sleep(Duration::from_millis(40));
            Ok::<_, Expired>((deadline.check(), deadline.limit()))
        });
        assert_eq!(inner, Err(Expired));
        assert_eq!(deadline.check(), Err(Expired));
        let deadline = Deadline::armed(Instant::now(), LONG).unwrap();
        assert_eq!(deadline.held(|| deadline.check().map(|()| 7)), Ok(7));
    }

    #[test]
    fn nothing_expires_inside_nested_held_blocks() {
        let deadline = passed();
        let seen = std::cell::RefCell::new(Vec::new());
        let outer = deadline.held(|| {
            seen.borrow_mut().push(deadline.check());
            let inner = deadline.held(|| Ok::<_, Expired>(deadline.check()));
            seen.borrow_mut().push(inner.unwrap_or(Err(Expired)));
            seen.borrow_mut().push(deadline.check());
            Ok::<_, Expired>(())
        });
        assert_eq!(outer, Err(Expired));
        assert_eq!(*seen.borrow(), [Ok(()), Ok(()), Ok(())]);
    }

    #[test]
    fn a_panic_in_a_held_block_gives_the_hold_back() {
        let deadline = passed();
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            deadline.held(|| -> Result<(), Expired> { panic!("inside") })
        }));
        assert!(caught.is_err());
        assert_eq!(deadline.check(), Err(Expired));
    }

    #[derive(Debug, PartialEq)]
    enum Failure {
        Expired,
        Save,
    }

    impl From<Expired> for Failure {
        fn from(_: Expired) -> Failure {
            Failure::Expired
        }
    }

    #[test]
    fn an_error_in_a_held_block_wins_over_the_deadline() {
        let deadline = passed();
        assert_eq!(
            deadline.held(|| Err::<(), _>(Failure::Save)),
            Err(Failure::Save)
        );
        assert_eq!(deadline.held(|| Ok(())), Err(Failure::Expired));
        assert_eq!(deadline.check(), Err(Expired));
    }
}
