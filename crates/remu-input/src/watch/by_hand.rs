//! Telling a hand on the hardware from a program, given what macOS and Windows
//! say about an event. In one place, and away from the calls that ask, because
//! getting it wrong in one direction is the worst thing the watch can do: a
//! controller whose own input counts as the person's locks itself out.

/// The mark enigo leaves on every event it makes, on both systems.
const OURS: u32 = enigo::EVENT_MARKER;

/// macOS names the process every event was posted by, and hardware has none.
#[cfg(any(target_os = "macos", test))]
pub(super) fn on_macos(posted_by: i64, user_data: i64) -> bool {
    posted_by == 0 && user_data != i64::from(OURS)
}

/// Windows marks a mouse event that a program made.
#[cfg(any(target_os = "windows", test))]
pub(super) fn windows_mouse(injected: bool, extra: usize) -> bool {
    !injected && extra != OURS as usize
}

/// A key a program made names no keyboard.
#[cfg(any(target_os = "windows", test))]
pub(super) fn windows_key(from_device: bool, extra: u32) -> bool {
    from_device && extra != OURS
}

/// How far a mouse was moved, on a system that says where it went instead.
///
/// The pointer is also moved by programs, by this one above all, so their
/// moves have to be followed to know where the next one by hand starts from.
#[cfg(any(target_os = "windows", test))]
#[derive(Debug, Default)]
pub(super) struct Track {
    at: Option<(i32, i32)>,
}

#[cfg(any(target_os = "windows", test))]
impl Track {
    /// The pointer went to `to`. How far that was, if anything is known of
    /// where it was before.
    pub(super) fn went(&mut self, to: (i32, i32)) -> Option<(f64, f64)> {
        let from = self.at.replace(to)?;
        Some((
            f64::from(to.0) - f64::from(from.0),
            f64::from(to.1) - f64::from(from.1),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_that_bears_a_mark_of_a_program_counts_as_a_hand() {
        // What the controller does here, as each system hands it back.
        assert!(!on_macos(4242, i64::from(OURS)));
        assert!(!windows_mouse(true, OURS as usize));
        assert!(!windows_key(false, OURS));
        // Either sign is enough by itself, should the other go missing.
        assert!(!on_macos(0, i64::from(OURS)));
        assert!(!windows_mouse(false, OURS as usize));
        assert!(!windows_key(true, OURS));
        // Another program's automation is not a person either.
        assert!(!on_macos(777, 0));
        assert!(!windows_mouse(true, 0));
        assert!(!windows_key(false, 0));
        // The hardware.
        assert!(on_macos(0, 0));
        assert!(windows_mouse(false, 0));
        assert!(windows_key(true, 0));
    }

    #[test]
    fn a_move_by_hand_is_measured_from_where_a_program_left_the_pointer() {
        let mut track = Track::default();
        assert_eq!(track.went((100, 100)), None, "from nowhere known");
        assert_eq!(track.went((103, 96)), Some((3.0, -4.0)));
        // The controller throws it across the desktop, and the hand then
        // nudges the mouse. That is a nudge.
        track.went((-1900, 700));
        assert_eq!(track.went((-1899, 700)), Some((1.0, 0.0)));
        // No pair of places overflows.
        track.went((i32::MIN, i32::MIN));
        let (dx, _) = track.went((i32::MAX, i32::MAX)).expect("a distance");
        assert!(dx > 4e9);
    }
}
