//! Watching through a mouse hook and raw keyboard input. How, and why those
//! two, is in `remu_win32`; here is what is made of what they see.

use remu_win32::{MouseKind, Seen};

use super::by_hand::{self, Track};
use super::{Sink, WatchError};
use crate::priority::Activity;

#[derive(Debug)]
pub(super) struct Watch {
    _hooks: remu_win32::Watch,
}

impl Watch {
    pub(super) fn start(mut sink: Sink) -> Result<Self, WatchError> {
        let mut track = Track::default();
        let hooks = remu_win32::Watch::start(Box::new(move |seen| {
            if let Some(activity) = activity(seen, &mut track) {
                sink(activity);
            }
        }))
        .map_err(|error| WatchError::Refused(error.to_string()))?;
        Ok(Self { _hooks: hooks })
    }
}

/// What the hardware did, or `None` for anything a program did.
fn activity(seen: Seen, track: &mut Track) -> Option<Activity> {
    match seen {
        Seen::Key(key) => by_hand::windows_key(key.from_device, key.extra).then_some(Activity::Key),
        Seen::Mouse(mouse) => {
            // Followed whoever moved it.
            let went = track.went((mouse.x, mouse.y));
            if !by_hand::windows_mouse(mouse.injected, mouse.extra) {
                return None;
            }
            match mouse.kind {
                MouseKind::Move => went.map(|(dx, dy)| Activity::Moved { dx, dy }),
                MouseKind::Down => Some(Activity::Button { down: true }),
                MouseKind::Up => Some(Activity::Button { down: false }),
                MouseKind::Wheel => Some(Activity::Wheel),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use remu_win32::{Key, Mouse};

    fn mouse(kind: MouseKind, x: i32, injected: bool) -> Seen {
        Seen::Mouse(Mouse {
            kind,
            x,
            y: 0,
            injected,
            extra: 0,
        })
    }

    #[test]
    fn a_controller_moving_the_pointer_is_followed_and_not_reported() {
        let mut track = Track::default();
        let mut see = |seen| activity(seen, &mut track);
        assert_eq!(see(mouse(MouseKind::Move, 100, true)), None);
        assert_eq!(see(mouse(MouseKind::Move, 900, true)), None);
        assert_eq!(
            see(mouse(MouseKind::Move, 902, false)),
            Some(Activity::Moved { dx: 2.0, dy: 0.0 })
        );
        assert_eq!(see(mouse(MouseKind::Down, 902, true)), None);
        assert_eq!(
            see(mouse(MouseKind::Down, 902, false)),
            Some(Activity::Button { down: true })
        );
    }

    #[test]
    fn a_key_counts_when_it_came_from_a_keyboard() {
        let mut track = Track::default();
        let key = |from_device| {
            Seen::Key(Key {
                from_device,
                extra: 0,
            })
        };
        assert_eq!(activity(key(true), &mut track), Some(Activity::Key));
        assert_eq!(activity(key(false), &mut track), None);
    }
}
