//! Whose turn it is: the person at this computer, or the one controlling it.
//!
//! The person here comes first. The moment they use the mouse or the keyboard
//! the controller's input stops, and it comes back by itself once they have
//! stopped. This is that rule and nothing else: it is told what the hardware
//! did and what time it is, by [`crate::watch`] and by the caller, and asks
//! nobody for either.

use std::time::{Duration, Instant};

use remu_proto::InputDevice;

/// How long the person here has to have stopped before the controller goes on.
///
/// Shorter, and it hands the pointer back between two strokes of the same
/// movement or two words of the same sentence, where a hand rests for up to
/// half a second or so. Longer, and the controller sits looking at a screen
/// that nobody is using.
pub const QUIET: Duration = Duration::from_secs(1);

/// The same with a mouse button held down, which is somebody in the middle of
/// a drag however still they hold it. Not for ever, because the release can be
/// lost: a system dialog that takes over the screen swallows it.
pub const QUIET_WITH_BUTTON: Duration = Duration::from_secs(10);

/// How far the pointer has to get, within [`SPAN`], to count as moved by
/// somebody. In pixels, or points on a Mac.
///
/// A knock on the desk shakes a mouse a few pixels and leaves it where it was,
/// so it is the distance gained that counts and not the path. A hand passes
/// this in the first few hundredths of a second.
const TAKES: f64 = 8.0;

/// The same while the person has the mouse already: enough to tell a small
/// careful movement from a mouse trembling on a desk.
const KEEPS: f64 = 3.0;

/// How long a movement may take to add up. Slower than this is drift.
const SPAN: Duration = Duration::from_millis(400);

/// Something the hardware of this computer did.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Activity {
    /// The pointer was moved this far.
    Moved {
        dx: f64,
        dy: f64,
    },
    Button {
        down: bool,
    },
    Wheel,
    /// A key went down or up, or is repeating.
    Key,
}

impl Activity {
    fn device(self) -> InputDevice {
        match self {
            Self::Moved { .. } | Self::Button { .. } | Self::Wheel => InputDevice::Mouse,
            Self::Key => InputDevice::Keyboard,
        }
    }
}

/// What a caller has to act on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    /// The person here started using this. The controller's input stops, and
    /// what it was holding down is let go.
    Taken(InputDevice),
    /// They stopped. The controller goes on.
    GivenBack,
}

/// The state of it.
#[derive(Debug, Default)]
pub struct Priority {
    held: Option<Held>,
    /// Mouse buttons the person has down.
    buttons: u32,
    travel: Travel,
}

#[derive(Debug)]
struct Held {
    by: InputDevice,
    /// The last thing they did.
    last: Instant,
}

impl Priority {
    pub fn new() -> Self {
        Self::default()
    }

    /// What the person here is using, while the controller has to wait.
    pub fn held_by(&self) -> Option<InputDevice> {
        self.held.as_ref().map(|held| held.by)
    }

    /// When [`tick`](Self::tick) has something to say. `None` when only the
    /// person here can change anything, so there is nothing to wait up for.
    pub fn wake_at(&self) -> Option<Instant> {
        let quiet = if self.buttons > 0 {
            QUIET_WITH_BUTTON
        } else {
            QUIET
        };
        self.held.as_ref().map(|held| held.last + quiet)
    }

    /// The hardware did something.
    pub fn saw(&mut self, activity: Activity, now: Instant) -> Option<Change> {
        // Before anything else: a pause that ran out is over, even if whoever
        // was to call `tick` is late, and this begins a new one.
        let over = self.tick(now);
        let counts = match activity {
            Activity::Moved { dx, dy } => {
                let enough = if self.held.is_some() { KEEPS } else { TAKES };
                self.travel.add(dx, dy, now) >= enough
            }
            Activity::Button { down: true } => {
                self.buttons = self.buttons.saturating_add(1);
                true
            }
            Activity::Button { down: false } => {
                self.buttons = self.buttons.saturating_sub(1);
                true
            }
            Activity::Wheel | Activity::Key => true,
        };
        if !counts {
            return over;
        }
        self.travel = Travel::default();
        match self.held.as_mut() {
            Some(held) => {
                held.last = now;
                None
            }
            None => {
                let by = activity.device();
                self.held = Some(Held { by, last: now });
                // If a pause ended just above nobody has heard of it, so for
                // the caller it went on without a gap.
                over.is_none().then_some(Change::Taken(by))
            }
        }
    }

    /// Time has passed.
    pub fn tick(&mut self, now: Instant) -> Option<Change> {
        if self.wake_at().is_none_or(|at| now < at) {
            return None;
        }
        *self = Self::default();
        Some(Change::GivenBack)
    }
}

/// Movement adding up.
#[derive(Debug, Default)]
struct Travel {
    since: Option<Instant>,
    dx: f64,
    dy: f64,
}

impl Travel {
    /// How far the pointer has got since this movement began.
    fn add(&mut self, dx: f64, dy: f64, now: Instant) -> f64 {
        if self
            .since
            .is_none_or(|since| now.saturating_duration_since(since) > SPAN)
        {
            *self = Self {
                since: Some(now),
                ..Self::default()
            };
        }
        // A number no mouse reports adds nothing, rather than poisoning the
        // sum for good.
        if dx.is_finite() && dy.is_finite() {
            self.dx += dx;
            self.dy += dy;
        }
        self.dx.hypot(self.dy)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MOUSE: Option<Change> = Some(Change::Taken(InputDevice::Mouse));
    const KEYBOARD: Option<Change> = Some(Change::Taken(InputDevice::Keyboard));

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    fn moved(dx: f64, dy: f64) -> Activity {
        Activity::Moved { dx, dy }
    }

    #[test]
    fn a_deliberate_move_takes_over_at_once() {
        // An ordinary movement from a mouse that reports 125 times a second.
        let mut p = Priority::new();
        let start = Instant::now();
        let took = (0..100)
            .find(|n| p.saw(moved(3.0, 1.0), start + ms(8 * n)).is_some())
            .expect("it takes over");
        assert!(8 * took <= 30, "after {} ms", 8 * took);
        assert_eq!(p.held_by(), Some(InputDevice::Mouse));

        // And one flick is enough by itself.
        assert_eq!(Priority::new().saw(moved(-40.0, 0.0), start), MOUSE);
    }

    #[test]
    fn a_key_a_click_and_the_wheel_take_over_by_themselves() {
        let now = Instant::now();
        assert_eq!(Priority::new().saw(Activity::Key, now), KEYBOARD);
        assert_eq!(Priority::new().saw(Activity::Wheel, now), MOUSE);
        assert_eq!(
            Priority::new().saw(Activity::Button { down: true }, now),
            MOUSE
        );
    }

    #[test]
    fn a_mouse_trembling_on_a_knocked_desk_does_not() {
        let mut p = Priority::new();
        let start = Instant::now();
        // Two pixels one way and two back, for ten seconds.
        for n in 0..1250_u64 {
            let dx = if n % 2 == 0 { 2.0 } else { -2.0 };
            assert_eq!(p.saw(moved(dx, -dx), start + ms(8 * n)), None, "{n}");
        }
        // Less than a pixel at a time, always the same way: a sensor drifting.
        for n in 0..1000_u64 {
            let at = start + ms(20_000 + 8 * n);
            assert_eq!(p.saw(moved(0.1, 0.0), at), None, "{n}");
        }
        assert_eq!(p.held_by(), None);
    }

    #[test]
    fn small_steps_far_apart_do_not_add_up() {
        let mut p = Priority::new();
        let start = Instant::now();
        for n in 0..100 {
            assert_eq!(p.saw(moved(5.0, 0.0), start + ms(500 * n)), None, "{n}");
        }
    }

    #[test]
    fn the_controller_goes_on_a_second_after_they_stop() {
        let mut p = Priority::new();
        let start = Instant::now();
        assert_eq!(p.wake_at(), None, "nothing to wait for");
        assert_eq!(p.saw(Activity::Key, start), KEYBOARD);
        assert_eq!(p.wake_at(), Some(start + QUIET));
        assert_eq!(p.tick(start + QUIET - ms(1)), None);
        assert_eq!(p.tick(start + QUIET), Some(Change::GivenBack));
        assert_eq!((p.held_by(), p.wake_at()), (None, None));
        assert_eq!(p.tick(start + QUIET * 2), None, "said once");
    }

    #[test]
    fn typing_and_moving_with_pauses_is_one_long_turn() {
        let mut p = Priority::new();
        let start = Instant::now();
        assert_eq!(p.saw(Activity::Key, start), KEYBOARD);
        let mut at = start;
        for n in 0..50 {
            at += ms(700);
            assert_eq!(p.tick(at), None, "{n}");
            let activity = if n % 2 == 0 {
                Activity::Key
            } else {
                moved(4.0, 0.0)
            };
            assert_eq!(p.saw(activity, at), None, "{n}: told once, not each time");
        }
        assert_eq!(p.tick(at + QUIET), Some(Change::GivenBack));
    }

    #[test]
    fn a_trembling_mouse_does_not_keep_what_a_hand_took() {
        let mut p = Priority::new();
        let start = Instant::now();
        assert_eq!(p.saw(moved(30.0, 0.0), start), MOUSE);
        let mut given_back = None;
        for n in 1..300_u64 {
            let now = start + ms(8 * n);
            let dx = if n % 2 == 0 { 1.0 } else { -1.0 };
            given_back = given_back.or(p.saw(moved(dx, 0.0), now)).or(p.tick(now));
        }
        assert_eq!(given_back, Some(Change::GivenBack));
        assert_eq!(p.held_by(), None);
    }

    #[test]
    fn a_small_careful_movement_does_keep_it() {
        let mut p = Priority::new();
        let start = Instant::now();
        assert_eq!(p.saw(moved(30.0, 0.0), start), MOUSE);
        // Ten pixels a second, one at a time: lining something up.
        for n in 1..100_u64 {
            let now = start + ms(100 * n);
            assert_eq!(p.tick(now), None, "{n}");
            assert_eq!(p.saw(moved(1.0, 0.0), now), None, "{n}");
        }
    }

    #[test]
    fn holding_a_button_still_is_still_using_the_mouse() {
        let mut p = Priority::new();
        let start = Instant::now();
        assert_eq!(p.saw(Activity::Button { down: true }, start), MOUSE);
        assert_eq!(p.tick(start + QUIET * 5), None, "mid-drag");
        let up = start + QUIET * 6;
        assert_eq!(p.saw(Activity::Button { down: false }, up), None);
        assert_eq!(p.tick(up + QUIET), Some(Change::GivenBack));
    }

    #[test]
    fn a_release_that_never_came_does_not_lock_the_controller_out() {
        let mut p = Priority::new();
        let start = Instant::now();
        p.saw(Activity::Button { down: true }, start);
        let end = start + QUIET_WITH_BUTTON;
        assert_eq!(p.tick(end), Some(Change::GivenBack));
        // And the button is forgotten with it: the next turn is as long as any.
        assert_eq!(p.saw(Activity::Key, end + QUIET), KEYBOARD);
        assert_eq!(p.wake_at(), Some(end + QUIET + QUIET));
        // A release nobody saw the press of counts, and breaks nothing.
        let mut p = Priority::new();
        assert_eq!(p.saw(Activity::Button { down: false }, start), MOUSE);
        assert_eq!(p.wake_at(), Some(start + QUIET));
    }

    #[test]
    fn a_turn_that_ran_out_unnoticed_goes_on_if_they_are_back() {
        let mut p = Priority::new();
        let start = Instant::now();
        assert_eq!(p.saw(Activity::Key, start), KEYBOARD);
        // The clock was not looked at for three seconds, and then a key.
        assert_eq!(p.saw(Activity::Key, start + QUIET * 3), None);
        assert_eq!(p.held_by(), Some(InputDevice::Keyboard));
        // Or something that does not count: then it is over.
        let later = start + QUIET * 6;
        assert_eq!(p.saw(moved(1.0, 0.0), later), Some(Change::GivenBack));
        assert_eq!(p.held_by(), None);
    }

    #[test]
    fn numbers_no_mouse_reports_do_no_lasting_harm() {
        let mut p = Priority::new();
        let now = Instant::now();
        for d in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(p.saw(moved(d, d), now), None);
        }
        assert_eq!(p.saw(moved(20.0, 0.0), now), MOUSE);
        // A clock that runs backwards neither ends the turn nor panics.
        assert_eq!(p.tick(now - ms(500)), None);
    }
}
