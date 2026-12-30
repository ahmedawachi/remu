//! The combinations a controller's own system keeps for itself.
//!
//! Alt+Tab, Cmd+Space and their kind never reach Remu's window: the system
//! the controller sits at acts on them first. The session's Keys menu sends
//! them instead, and which ones it lists follows from the *host's* system,
//! because that is where they have to mean something.

use std::time::Duration;

use remu_proto::KeyCode as K;
use remu_proto::{DeskOs, InputEvent, KeyCode, KeyModifiers};

/// How long the keys stay down. Window managers and the Windows and macOS
/// switchers can miss a chord that goes down and up within one frame.
pub const HOLD: Duration = Duration::from_millis(60);

/// What choosing a menu entry sends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Send {
    /// Press these in order, then release them in reverse.
    Keys(&'static [KeyCode]),
    /// Ask the host to lock its screen itself.
    LockScreen,
}

/// One entry of the Keys menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpecialKey {
    pub label: &'static str,
    /// What it does there, shown on hover.
    pub about: &'static str,
    /// `None` for one that cannot be sent; `about` then says why.
    pub send: Option<Send>,
}

/// A group of entries. Only a host that has not said what it runs gets more
/// than one, each titled with the system it is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub title: Option<&'static str>,
    pub keys: Vec<SpecialKey>,
}

const fn keys(label: &'static str, about: &'static str, codes: &'static [KeyCode]) -> SpecialKey {
    SpecialKey {
        label,
        about,
        send: Some(Send::Keys(codes)),
    }
}

const fn lock(about: &'static str) -> SpecialKey {
    SpecialKey {
        label: "Lock screen",
        about,
        send: Some(Send::LockScreen),
    }
}

const WINDOWS: &[SpecialKey] = &[
    keys(
        "Task Manager (Ctrl+Shift+Esc)",
        "Windows may ignore clicks inside Task Manager unless Remu runs as administrator there.",
        &[K::ControlLeft, K::ShiftLeft, K::Escape],
    ),
    SpecialKey {
        label: "Ctrl+Alt+Del",
        about: "Windows only takes Ctrl+Alt+Del from a real keyboard or a system service, \
                so Remu cannot send it. Use Task Manager (Ctrl+Shift+Esc) instead.",
        send: None,
    },
    keys("Windows key", "Opens the Start menu.", &[K::MetaLeft]),
    keys(
        "Run (Windows+R)",
        "Opens the Run box.",
        &[K::MetaLeft, K::R],
    ),
    keys(
        "Alt+Tab",
        "Switches to the previous window.",
        &[K::AltLeft, K::Tab],
    ),
    keys(
        "Alt+F4",
        "Closes the window in front.",
        &[K::AltLeft, K::F4],
    ),
    keys("Print Screen", "Takes a screenshot.", &[K::PrintScreen]),
];

const WINDOWS_LOCK: SpecialKey = lock(
    "Remu cannot show or type on the Windows sign-in screen: someone there has to \
     unlock it before you can carry on.",
);

const MACOS: &[SpecialKey] = &[
    keys(
        "Stop a program (Control+C)",
        "What Ctrl+C does in a terminal. On a Mac, copying is Cmd+C.",
        &[K::ControlLeft, K::C],
    ),
    keys(
        "Spotlight (Cmd+Space)",
        "Opens Spotlight search.",
        &[K::MetaLeft, K::Space],
    ),
    keys(
        "Cmd+Tab",
        "Switches to the previous app.",
        &[K::MetaLeft, K::Tab],
    ),
    keys(
        "Force Quit (Cmd+Option+Esc)",
        "Opens the list of apps to force quit.",
        &[K::MetaLeft, K::AltLeft, K::Escape],
    ),
    keys("Cmd+Q", "Quits the app in front.", &[K::MetaLeft, K::Q]),
    keys(
        "Screenshot (Cmd+Shift+3)",
        "Macs have no Print Screen key; this saves a picture of the screen.",
        &[K::MetaLeft, K::ShiftLeft, K::Num3],
    ),
];

const MACOS_LOCK: SpecialKey =
    lock("Someone there may have to sign in again before you can carry on.");

/// For a host too old to be asked: the shortcut macOS itself has for it.
const MACOS_LOCK_KEYS: SpecialKey = keys(
    "Lock screen (Ctrl+Cmd+Q)",
    MACOS_LOCK.about,
    MACOS_LOCK_CHORD,
);

/// The shortcut that locks a Mac, which the host injects on its own keyboard.
pub const MACOS_LOCK_CHORD: &[KeyCode] = &[K::ControlLeft, K::MetaLeft, K::Q];

const LINUX: &[SpecialKey] = &[
    keys(
        "Ctrl+Alt+Del",
        "Most desktops answer with the log out dialog.",
        &[K::ControlLeft, K::AltLeft, K::Delete],
    ),
    keys(
        "Super key",
        "Opens the desktop's menu or overview.",
        &[K::MetaLeft],
    ),
    keys(
        "Alt+Tab",
        "Switches to the previous window.",
        &[K::AltLeft, K::Tab],
    ),
    keys(
        "Alt+F4",
        "Closes the window in front.",
        &[K::AltLeft, K::F4],
    ),
    keys("Print Screen", "Takes a screenshot.", &[K::PrintScreen]),
];

const LINUX_LOCK: SpecialKey =
    lock("Someone there may have to sign in again before you can carry on.");

const LINUX_LOCK_KEYS: SpecialKey = keys(
    "Lock screen (Super+L)",
    "The shortcut GNOME and KDE use; other desktops may not have it.",
    &[K::MetaLeft, K::L],
);

/// The menu for a host, from what it said it runs.
///
/// `None` is a host whose Remu predates saying so. Guessing would send it
/// shortcuts that mean something else there, so the menu lists every system's
/// under its name, without the lock a host that old cannot be asked for.
pub fn menu(host: Option<DeskOs>) -> Vec<Section> {
    let section = |title, listed: &[SpecialKey], lock: Option<SpecialKey>| Section {
        title,
        keys: listed.iter().copied().chain(lock).collect(),
    };
    match host {
        Some(DeskOs::Windows) => vec![section(None, WINDOWS, Some(WINDOWS_LOCK))],
        Some(DeskOs::Macos) => vec![section(None, MACOS, Some(MACOS_LOCK))],
        Some(DeskOs::Linux) => vec![section(None, LINUX, Some(LINUX_LOCK))],
        Some(DeskOs::Other) | None => vec![
            section(Some("If it runs Windows"), WINDOWS, None),
            section(Some("If it is a Mac"), MACOS, Some(MACOS_LOCK_KEYS)),
            section(Some("If it runs Linux"), LINUX, Some(LINUX_LOCK_KEYS)),
        ],
    }
}

/// The events that press a chord and the ones that let it go.
///
/// The press starts with a release of everything, because a modifier the user
/// still has down would turn the chord into another one. The release names
/// every key it pressed, newest first, whatever happened in between.
pub fn chord(codes: &[KeyCode]) -> (Vec<InputEvent>, Vec<InputEvent>) {
    let mut modifiers = KeyModifiers::NONE;
    let mut down = vec![InputEvent::ReleaseAll];
    for &code in codes {
        set_modifier(&mut modifiers, code, true);
        down.push(InputEvent::KeyDown { code, modifiers });
    }
    let up = codes
        .iter()
        .rev()
        .map(|&code| {
            set_modifier(&mut modifiers, code, false);
            InputEvent::KeyUp { code, modifiers }
        })
        .collect();
    (down, up)
}

fn set_modifier(modifiers: &mut KeyModifiers, code: KeyCode, down: bool) {
    match code {
        K::ShiftLeft | K::ShiftRight => modifiers.shift = down,
        K::ControlLeft | K::ControlRight => modifiers.ctrl = down,
        K::AltLeft | K::AltRight => modifiers.alt = down,
        K::MetaLeft | K::MetaRight => modifiers.meta = down,
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn every_key(host: Option<DeskOs>) -> Vec<SpecialKey> {
        menu(host).into_iter().flat_map(|s| s.keys).collect()
    }

    fn all_hosts() -> [Option<DeskOs>; 5] {
        [
            None,
            Some(DeskOs::Windows),
            Some(DeskOs::Macos),
            Some(DeskOs::Linux),
            Some(DeskOs::Other),
        ]
    }

    #[test]
    fn every_chord_releases_exactly_what_it_pressed_newest_first() {
        for key in all_hosts().into_iter().flat_map(every_key) {
            let Some(Send::Keys(codes)) = key.send else {
                continue;
            };
            let (down, up) = chord(codes);
            assert_eq!(down.first(), Some(&InputEvent::ReleaseAll), "{}", key.label);
            let pressed: Vec<KeyCode> = down
                .iter()
                .filter_map(|e| match e {
                    InputEvent::KeyDown { code, .. } => Some(*code),
                    _ => None,
                })
                .collect();
            let mut released: Vec<KeyCode> = up
                .iter()
                .map(|e| match e {
                    InputEvent::KeyUp { code, .. } => *code,
                    other => panic!("{}: a release sent {other:?}", key.label),
                })
                .collect();
            released.reverse();
            assert_eq!(pressed, released, "{}", key.label);
            assert!(
                matches!(up.last(), Some(InputEvent::KeyUp { modifiers, .. }) if !modifiers.any()),
                "{} ends with a modifier still flagged",
                key.label
            );
        }
    }

    #[test]
    fn windows_is_never_offered_ctrl_alt_del_and_is_told_why() {
        for host in [None, Some(DeskOs::Windows)] {
            let windows = &menu(host)[0].keys;
            let entry = windows
                .iter()
                .find(|k| k.label == "Ctrl+Alt+Del")
                .expect("listed, so the reason is seen");
            assert_eq!(entry.send, None);
            assert!(entry.about.contains("Ctrl+Shift+Esc"));
            assert!(windows
                .iter()
                .any(|k| k.send == Some(Send::Keys(&[K::ControlLeft, K::ShiftLeft, K::Escape]))));
        }
    }

    #[test]
    fn the_menu_follows_the_hosts_system() {
        let labels = |host| -> Vec<&str> { every_key(host).iter().map(|k| k.label).collect() };
        let mac = labels(Some(DeskOs::Macos));
        assert!(mac.contains(&"Spotlight (Cmd+Space)"));
        assert!(!mac.iter().any(|l| l.contains("Alt+Tab")), "{mac:?}");
        let linux = labels(Some(DeskOs::Linux));
        assert!(linux.contains(&"Ctrl+Alt+Del"));
        assert!(!linux.iter().any(|l| l.contains("Cmd")), "{linux:?}");
        assert_eq!(menu(Some(DeskOs::Windows)).len(), 1);
    }

    #[test]
    fn a_host_that_cannot_be_asked_to_lock_is_not_offered_it() {
        for host in [None, Some(DeskOs::Other)] {
            assert!(
                !every_key(host)
                    .iter()
                    .any(|k| k.send == Some(Send::LockScreen)),
                "an older host drops the request without a word"
            );
            assert!(menu(host).iter().all(|s| s.title.is_some()));
        }
        for host in [DeskOs::Windows, DeskOs::Macos, DeskOs::Linux] {
            assert!(every_key(Some(host))
                .iter()
                .any(|k| k.send == Some(Send::LockScreen)));
        }
    }

    #[test]
    fn this_system_can_inject_every_key_offered_to_it() {
        // Each CI platform checks its own list: a key the host cannot press
        // would be a menu entry that does nothing.
        let offered = every_key(Some(DeskOs::current()));
        for key in offered {
            if let Some(Send::Keys(codes)) = key.send {
                for code in codes {
                    assert!(
                        remu_input::keymap::to_enigo(*code).is_some(),
                        "{}: {code:?} cannot be injected here",
                        key.label
                    );
                }
            }
        }
    }
}
