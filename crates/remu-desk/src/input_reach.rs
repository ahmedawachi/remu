//! Whether this desk's system lets the controller's keys and clicks through.
//!
//! On a Mac without the Accessibility permission nothing the controller
//! presses does anything, and nothing says so: the picture is there, the
//! pointer moves on their side, and typing goes nowhere. So the host finds out
//! before the first key arrives, tells the controller, and tells them again
//! when it is put right, which takes no new session. Windows keeps input out
//! of single windows, those that run as administrator, and says as little.

use std::time::{Duration, Instant};

use remu_proto::InputBlock;

/// How often a system that lets nothing in is asked again, and one that does
/// is asked whether it still does. Permissions change while a session runs:
/// that is when somebody goes and grants one.
const RECHECK: Duration = Duration::from_millis(750);

/// The way in, once there is one, and what was last said about it.
#[derive(Debug)]
pub struct Reach<I> {
    injector: Option<I>,
    said: Option<InputBlock>,
    asked: Option<Instant>,
}

impl<I> Default for Reach<I> {
    fn default() -> Self {
        Self {
            injector: None,
            said: None,
            asked: None,
        }
    }
}

impl<I> Reach<I> {
    /// The way in, if there is one.
    pub fn injector(&mut self) -> Option<&mut I> {
        self.injector.as_mut()
    }

    /// Asks the system if it is time to. `open` makes a way in, and `blocked`
    /// says why one that is there would do nothing now. Returns what the
    /// controller should be told, when it is something else than before.
    pub fn check(
        &mut self,
        now: Instant,
        open: impl FnOnce() -> Result<I, InputBlock>,
        blocked: impl FnOnce() -> Option<InputBlock>,
    ) -> Option<Option<InputBlock>> {
        if self
            .asked
            .is_some_and(|at| now.saturating_duration_since(at) < RECHECK)
        {
            return None;
        }
        self.asked = Some(now);
        let found = if self.injector.is_none() {
            match open() {
                Ok(injector) => {
                    self.injector = Some(injector);
                    blocked()
                }
                Err(why) => Some(why),
            }
        } else {
            blocked()
        };
        if found == Some(InputBlock::NotAllowed) {
            // Made again once it is allowed, rather than trusted to notice.
            self.injector = None;
        }
        (found != self.said).then(|| {
            self.said = found;
            found
        })
    }
}

/// Why input that is sent now would do nothing, as far as the system says.
pub fn blocked() -> Option<InputBlock> {
    use remu_input::permissions::{accessibility, PermissionState};
    if accessibility() == PermissionState::Denied {
        Some(InputBlock::NotAllowed)
    } else if remu_input::foreground::keeps_input_out() {
        Some(InputBlock::Elevated)
    } else {
        None
    }
}

/// A way in, or why there is none.
pub fn open() -> Result<remu_input::InputInjector, InputBlock> {
    remu_input::InputInjector::new().map_err(|err| {
        tracing::warn!(%err, "cannot inject input");
        blocked().unwrap_or(InputBlock::Unavailable)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const DENIED: Option<InputBlock> = Some(InputBlock::NotAllowed);

    #[test]
    fn a_system_that_lets_input_in_is_not_worth_a_word() {
        let mut reach = Reach::default();
        let start = Instant::now();
        assert_eq!(reach.check(start, || Ok("way in"), || None), None);
        assert_eq!(reach.injector(), Some(&mut "way in"));
    }

    #[test]
    fn the_controller_hears_once_that_nothing_gets_in_and_once_that_it_does_again() {
        let mut reach = Reach::default();
        let start = Instant::now();
        let refused = || Err::<(), _>(InputBlock::NotAllowed);
        assert_eq!(reach.check(start, refused, || DENIED), Some(DENIED));
        assert_eq!(reach.injector(), None);
        for n in 1..5 {
            assert_eq!(reach.check(start + RECHECK * n, refused, || DENIED), None);
        }
        assert_eq!(
            reach.check(start + RECHECK * 5, || Ok(()), || None),
            Some(None),
            "allowed while the session was running"
        );
        assert!(reach.injector().is_some());
    }

    #[test]
    fn a_permission_taken_away_during_a_session_is_noticed() {
        let mut reach = Reach::default();
        let start = Instant::now();
        reach.check(start, || Ok(()), || None);
        assert_eq!(
            reach.check(start + RECHECK, || Ok(()), || DENIED),
            Some(DENIED)
        );
        assert_eq!(reach.injector(), None);
    }

    #[test]
    fn a_window_input_cannot_reach_does_not_cost_the_way_in() {
        let mut reach = Reach::default();
        let start = Instant::now();
        reach.check(start, || Ok(()), || None);
        let elevated = Some(InputBlock::Elevated);
        assert_eq!(
            reach.check(start + RECHECK, || Ok(()), || elevated),
            Some(elevated)
        );
        assert!(reach.injector().is_some(), "the next window may be another");
        assert_eq!(
            reach.check(start + RECHECK * 2, || Ok(()), || None),
            Some(None)
        );
    }

    #[test]
    fn the_system_is_not_asked_for_every_key() {
        let mut reach = Reach::default();
        let start = Instant::now();
        let mut asked = 0;
        for n in 0..500 {
            let now = start + Duration::from_millis(n * 3);
            reach.check(
                now,
                || {
                    asked += 1;
                    Err::<(), _>(InputBlock::Unavailable)
                },
                || None,
            );
        }
        assert_eq!(asked, 2);
    }
}
