//! Whether Windows lets this program type and click into the window in front.
//!
//! A window that runs with more rights than the program sending it input gets
//! none of it: an elevated prompt, Task Manager, an installer. Windows does
//! not say so. `SendInput` reports every event as sent, the pointer moves, and
//! nothing happens, which from the other end of a session looks like a
//! keyboard that is broken. Comparing the two integrity levels is the only way
//! to know.

#[cfg(target_os = "windows")]
use remu_win32::InFront;

/// The same shape as the real one, so that the rule is tested everywhere.
#[cfg(all(test, not(target_os = "windows")))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InFront {
    Level(u32),
    Refused,
    Nobody,
}

#[cfg(any(test, target_os = "windows"))]
fn keeps_out(ours: Option<u32>, front: InFront) -> bool {
    match (ours, front) {
        (_, InFront::Nobody) => false,
        // Not knowing about ourselves, no claim is made about others.
        (None, _) => false,
        (Some(ours), InFront::Level(theirs)) => theirs > ours,
        // An administrator is not refused.
        (Some(ours), InFront::Refused) => ours < 0x3000,
    }
}

/// Whether what this program types now goes nowhere, because the window in
/// front runs with more rights. Always false on systems without the rule.
pub fn keeps_input_out() -> bool {
    #[cfg(target_os = "windows")]
    {
        keeps_out(remu_win32::own_level(), remu_win32::in_front())
    }
    #[cfg(not(target_os = "windows"))]
    {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORDINARY: Option<u32> = Some(0x2000);
    const ADMINISTRATOR: Option<u32> = Some(0x3000);

    #[test]
    fn only_a_window_with_more_rights_keeps_input_out() {
        assert!(!keeps_out(ORDINARY, InFront::Level(0x2000)));
        assert!(
            !keeps_out(ORDINARY, InFront::Level(0x1000)),
            "a browser tab"
        );
        assert!(keeps_out(ORDINARY, InFront::Level(0x3000)));
        assert!(keeps_out(ORDINARY, InFront::Refused));
        assert!(!keeps_out(ADMINISTRATOR, InFront::Level(0x3000)));
        assert!(!keeps_out(ADMINISTRATOR, InFront::Refused));
    }

    #[test]
    fn nothing_is_claimed_that_is_not_known() {
        assert!(!keeps_out(ORDINARY, InFront::Nobody));
        assert!(!keeps_out(None, InFront::Level(0x3000)));
        assert!(!keeps_out(None, InFront::Refused));
    }

    #[test]
    fn asking_works_on_every_system() {
        // Whatever is in front of whoever runs this, it must not fail. Only
        // Windows has the rule.
        let kept_out = keeps_input_out();
        if cfg!(not(target_os = "windows")) {
            assert!(!kept_out);
        }
    }
}
