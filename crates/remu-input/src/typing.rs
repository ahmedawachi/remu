//! Which key, or which character, a protocol key press becomes here.
//!
//! The protocol names a key by its place on a US keyboard, and a controller
//! only sends a letter that way when that is also what its user typed. The
//! host may have another layout switched on, and then the place and the letter
//! part ways. Two rules settle it:
//!
//! - **Typing** is about the character. If some key gives it under the layout
//!   in use, with Shift as it is now, that key is pressed, so that programs
//!   that read keys work too. If none does, because the host is switched to
//!   Arabic, the character is typed as text.
//! - **A shortcut**, with Ctrl, Alt or Command down, is about the key. It is
//!   never typed as text, which no program would take for a shortcut.
//!
//! Asking enigo for the key of a character, which is what this replaces, went
//! wrong on both systems. On a Mac it answers with the *last* key that gives
//! the character, which for a digit is on the keypad, where Shift does
//! nothing: Shift+1 typed `1`. For a character the layout does not have it
//! answers key 0, so with Arabic on, every letter was the same one and Cmd+C
//! was Cmd+A. On Windows it typed such a character as text on the press and
//! once more on the release, and pressed nothing at all for one that needs
//! Shift.

use enigo::Key;
use remu_proto::KeyCode;

use crate::keymap;

/// What to do for one key.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Stroke {
    Key(Key),
    /// Typed as text when the key goes down; there is nothing to let go of.
    #[cfg_attr(
        not(any(test, target_os = "macos", target_os = "windows")),
        expect(dead_code, reason = "X11 always finds a key; see `stroke`")
    )]
    Char(char),
}

/// The keys the controller has down, and what each became.
///
/// A release has to lift what the press put down, even if the layout or Shift
/// has changed since.
#[derive(Debug, Default)]
pub(crate) struct Typing {
    down: Vec<(KeyCode, Stroke)>,
}

impl Typing {
    /// What pressing `code` does now, or again when it is already down.
    /// `None` for a key this system does not have.
    pub fn press(&mut self, code: KeyCode) -> Option<Stroke> {
        if let Some((_, stroke)) = self.down.iter().find(|(held, _)| *held == code) {
            return Some(*stroke);
        }
        let stroke = self.stroke(code)?;
        self.down.push((code, stroke));
        Some(stroke)
    }

    /// What letting go of `code` has to undo.
    pub fn release(&mut self, code: KeyCode) -> Option<Stroke> {
        match self.down.iter().position(|(held, _)| *held == code) {
            Some(at) => Some(self.down.remove(at).1),
            None => keymap::to_enigo(code).map(Stroke::Key),
        }
    }

    pub fn clear(&mut self) {
        self.down.clear();
    }

    fn stroke(&self, code: KeyCode) -> Option<Stroke> {
        // On X11 enigo finds the character among the layouts, and gives it a
        // spare key for the moment when none has it, so there the key it finds
        // is always the right one.
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        if let Some(stroke) = self.under_this_layout(code) {
            return Some(stroke);
        }
        keymap::to_enigo(code).map(Stroke::Key)
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    fn under_this_layout(&self, code: KeyCode) -> Option<Stroke> {
        use KeyCode as K;
        let held = |any: &[KeyCode]| self.down.iter().any(|(code, _)| any.contains(code));
        // Space has a key of its own on every layout.
        let legend = code.us_legend().filter(|_| code != K::Space)?;
        system::stroke(Press {
            code,
            legend,
            shift: held(&[K::ShiftLeft, K::ShiftRight]),
            shortcut: held(&[
                K::ControlLeft,
                K::ControlRight,
                K::AltLeft,
                K::AltRight,
                K::MetaLeft,
                K::MetaRight,
            ]),
        })
    }
}

/// A key with something printed on it, going down.
#[cfg(any(test, target_os = "macos", target_os = "windows"))]
#[derive(Debug, Clone, Copy)]
struct Press {
    code: KeyCode,
    /// What a US keyboard has on it, without Shift and with.
    legend: (char, char),
    shift: bool,
    shortcut: bool,
}

#[cfg(any(test, target_os = "macos", target_os = "windows"))]
impl Press {
    /// The character its user meant.
    fn wanted(self) -> char {
        if self.shift {
            self.legend.1
        } else {
            self.legend.0
        }
    }
}

#[cfg(target_os = "macos")]
mod system {
    use super::{mac, Press, Stroke};

    pub fn stroke(press: Press) -> Option<Stroke> {
        mac::stroke(press, |c| {
            u16::try_from(enigo::Key::Unicode(c)).unwrap_or_default()
        })
    }
}

#[cfg(target_os = "windows")]
mod system {
    use super::{win, Press, Stroke};
    use windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY;

    pub fn stroke(press: Press) -> Option<Stroke> {
        win::stroke(press, |c| {
            VIRTUAL_KEY::try_from(enigo::Key::Unicode(c))
                .ok()
                .map(|key| key.0)
        })
    }
}

/// Compiled for the tests everywhere, so that a mistake in one system's rules
/// shows on the others.
#[cfg(any(test, target_os = "macos"))]
mod mac {
    use super::{Press, Stroke};
    use enigo::Key;
    use remu_proto::KeyCode;

    /// The keypad's key codes, which give digits and signs whatever Shift does.
    const KEYPAD: std::ops::RangeInclusive<u16> = 65..=92;

    /// `find` is enigo's search: the last key giving a character, with Shift
    /// or without, and 0 when there is none.
    pub fn stroke(press: Press, find: impl Fn(char) -> u16) -> Option<Stroke> {
        let place = place(press.code)?;
        let (plain, shifted) = press.legend;
        // Key 0 is a real key. When it is the answer for two letters it is not
        // an answer: no layout has both on one key.
        let latin = find('b') != 0 || find('c') != 0;
        let here = |c: char| find(c) == place;
        let hidden = |c: char| KEYPAD.contains(&find(c));
        let as_printed = latin
            && match (hidden(plain), hidden(shifted)) {
                (false, false) => here(plain) && here(shifted),
                (true, false) => here(shifted),
                (false, true) => here(plain),
                // The keypad has both of what is on 8 and on =, so the key
                // beside it speaks for it.
                (true, true) => match press.code {
                    KeyCode::Num8 => Some(find('&')) == self::place(KeyCode::Num7),
                    KeyCode::Equal => Some(find('_')) == self::place(KeyCode::Minus),
                    _ => false,
                },
            };
        if as_printed {
            return Some(key(place));
        }
        if !press.shortcut {
            return Some(Stroke::Char(press.wanted()));
        }
        // A shortcut goes by the letter where the layout has one, and by the
        // place where it does not: macOS reads Arabic keys as Latin ones while
        // Command is down.
        let elsewhere = find(plain);
        let letter = plain.is_ascii_alphabetic() && latin;
        Some(key(if letter { elsewhere } else { place }))
    }

    fn key(code: u16) -> Stroke {
        Stroke::Key(Key::Other(u32::from(code)))
    }

    /// Where the key is: the `kVK_ANSI_` codes, which name places as the
    /// protocol does.
    pub(super) fn place(code: KeyCode) -> Option<u16> {
        use KeyCode as K;
        Some(match code {
            K::A => 0,
            K::S => 1,
            K::D => 2,
            K::F => 3,
            K::H => 4,
            K::G => 5,
            K::Z => 6,
            K::X => 7,
            K::C => 8,
            K::V => 9,
            K::B => 11,
            K::Q => 12,
            K::W => 13,
            K::E => 14,
            K::R => 15,
            K::Y => 16,
            K::T => 17,
            K::Num1 => 18,
            K::Num2 => 19,
            K::Num3 => 20,
            K::Num4 => 21,
            K::Num6 => 22,
            K::Num5 => 23,
            K::Equal => 24,
            K::Num9 => 25,
            K::Num7 => 26,
            K::Minus => 27,
            K::Num8 => 28,
            K::Num0 => 29,
            K::BracketRight => 30,
            K::O => 31,
            K::U => 32,
            K::BracketLeft => 33,
            K::I => 34,
            K::P => 35,
            K::L => 37,
            K::J => 38,
            K::Quote => 39,
            K::K => 40,
            K::Semicolon => 41,
            K::Backslash => 42,
            K::Comma => 43,
            K::Slash => 44,
            K::N => 45,
            K::M => 46,
            K::Period => 47,
            K::Backquote => 50,
            _ => return None,
        })
    }
}

#[cfg(any(test, target_os = "windows"))]
mod win {
    use super::{Press, Stroke};
    use enigo::Key;
    use remu_proto::KeyCode;

    /// `find` is `VkKeyScanEx` for the window in front: the virtual key that
    /// gives a character in the low byte and what has to be held with it in
    /// the high one, where 1 is Shift alone.
    pub fn stroke(press: Press, find: impl Fn(char) -> Option<u16>) -> Option<Stroke> {
        let key = |vk: u16| Stroke::Key(Key::Other(u32::from(vk)));
        let split = |found: u16| (found >> 8, found & 0xff);
        if !press.shortcut {
            let wanted = press.wanted();
            return Some(match find(wanted).map(split) {
                Some((needs, vk)) if needs == u16::from(press.shift) => key(vk),
                _ => Stroke::Char(wanted),
            });
        }
        // Letters and digits have virtual keys of their own on every layout,
        // Arabic ones included, and shortcuts are read from those.
        let plain = press.legend.0;
        if plain.is_ascii_alphanumeric() {
            return u16::try_from(u32::from(plain.to_ascii_uppercase()))
                .ok()
                .map(key);
        }
        match find(plain).map(split) {
            Some((0, vk)) => Some(key(vk)),
            _ => sign(press.code).map(key),
        }
    }

    /// The `VK_OEM_` key a US keyboard has in that place.
    fn sign(code: KeyCode) -> Option<u16> {
        use KeyCode as K;
        Some(match code {
            K::Semicolon => 0xBA,
            K::Equal => 0xBB,
            K::Comma => 0xBC,
            K::Minus => 0xBD,
            K::Period => 0xBE,
            K::Slash => 0xBF,
            K::Backquote => 0xC0,
            K::BracketLeft => 0xDB,
            K::Backslash => 0xDC,
            K::BracketRight => 0xDD,
            K::Quote => 0xDE,
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(code: KeyCode, shift: bool, shortcut: bool) -> Press {
        Press {
            code,
            legend: code.us_legend().expect("a printable key"),
            shift,
            shortcut,
        }
    }

    fn printable() -> impl Iterator<Item = KeyCode> {
        KeyCode::ALL
            .iter()
            .copied()
            .filter(|c| *c != KeyCode::Space && c.us_legend().is_some())
    }

    fn mac_key(code: u16) -> Stroke {
        Stroke::Key(Key::Other(u32::from(code)))
    }

    /// What enigo's search says on a Mac with the US layout, as read from one:
    /// the keypad wins over the number row.
    fn mac_us(c: char) -> u16 {
        const KEYPAD: &[(char, u16)] = &[
            ('0', 82),
            ('1', 83),
            ('2', 84),
            ('3', 85),
            ('4', 86),
            ('5', 87),
            ('6', 88),
            ('7', 89),
            ('8', 91),
            ('9', 92),
            ('.', 65),
            ('*', 67),
            ('+', 70),
            ('/', 77),
            ('-', 78),
            ('=', 81),
        ];
        if let Some((_, code)) = KEYPAD.iter().find(|(k, _)| *k == c) {
            return *code;
        }
        printable()
            .find(|code| {
                let (plain, shifted) = code.us_legend().unwrap();
                plain == c || shifted == c
            })
            .and_then(mac::place)
            .unwrap_or(0)
    }

    /// A Mac switched to Arabic has none of the Latin letters, and 0 is what
    /// enigo says for "none".
    fn mac_arabic(c: char) -> u16 {
        match c {
            '0'..='9' | '.' | '*' | '+' | '/' | '-' | '=' => mac_us(c),
            _ => 0,
        }
    }

    /// French: A and Q, Z and W change places, and digits need Shift.
    fn mac_french(c: char) -> u16 {
        match c {
            'a' | 'A' => 12,
            'q' | 'Q' => 0,
            'z' | 'Z' => 13,
            'w' | 'W' => 6,
            'm' | 'M' => 41,
            ',' | '?' => 46,
            ';' => 43,
            ':' | '/' => 47,
            '!' => 44,
            '&' => 18,
            c if c.is_ascii_alphabetic() || c.is_ascii_digit() => mac_us(c),
            _ => 0,
        }
    }

    #[test]
    fn every_printable_key_has_a_place_on_a_mac_and_no_two_share_one() {
        let mut seen = Vec::new();
        for code in printable() {
            let place = mac::place(code).unwrap_or_else(|| panic!("{code:?} has no place"));
            assert!(!seen.contains(&place), "{code:?} shares key {place}");
            seen.push(place);
        }
        assert_eq!(seen.len(), 47);
    }

    #[test]
    fn a_us_mac_presses_the_key_itself_and_never_the_keypads() {
        for code in printable() {
            for (shift, shortcut) in [(false, false), (true, false), (false, true), (true, true)] {
                assert_eq!(
                    mac::stroke(press(code, shift, shortcut), mac_us),
                    mac::place(code).map(mac_key),
                    "{code:?} shift={shift} shortcut={shortcut}: Shift does nothing on the keypad"
                );
            }
        }
    }

    #[test]
    fn a_mac_switched_to_arabic_types_the_letters_that_were_typed() {
        let typed = |code, shift| mac::stroke(press(code, shift, false), mac_arabic);
        for (code, letter) in [(KeyCode::A, 'a'), (KeyCode::B, 'b'), (KeyCode::Z, 'z')] {
            assert_eq!(typed(code, false), Some(Stroke::Char(letter)));
        }
        assert_eq!(typed(KeyCode::H, true), Some(Stroke::Char('H')));
        assert_eq!(typed(KeyCode::Num1, true), Some(Stroke::Char('!')));
    }

    #[test]
    fn copy_on_a_mac_switched_to_arabic_is_not_select_all() {
        for (code, place) in [(KeyCode::C, 8), (KeyCode::V, 9), (KeyCode::A, 0)] {
            assert_eq!(
                mac::stroke(press(code, false, true), mac_arabic),
                Some(mac_key(place)),
                "{code:?}"
            );
        }
    }

    #[test]
    fn a_french_mac_gets_the_letter_and_not_the_place() {
        let shortcut = |code| mac::stroke(press(code, false, true), mac_french);
        assert_eq!(shortcut(KeyCode::A), Some(mac_key(12)));
        assert_eq!(shortcut(KeyCode::Q), Some(mac_key(0)));
        assert_eq!(shortcut(KeyCode::C), Some(mac_key(8)));
        let typed = |code, shift| mac::stroke(press(code, shift, false), mac_french);
        assert_eq!(typed(KeyCode::A, false), Some(Stroke::Char('a')));
        assert_eq!(typed(KeyCode::C, false), Some(mac_key(8)));
        assert_eq!(typed(KeyCode::Num1, false), Some(Stroke::Char('1')));
    }

    /// `VkKeyScanEx` with the US layout.
    fn win_us(c: char) -> Option<u16> {
        printable().find_map(|code| {
            let (plain, shifted) = code.us_legend()?;
            let Some(Stroke::Key(Key::Other(vk))) = win::stroke(press(code, false, true), |_| None)
            else {
                return None;
            };
            let vk = u16::try_from(vk).ok()?;
            match c {
                c if c == plain => Some(vk),
                c if c == shifted => Some(0x100 | vk),
                _ => None,
            }
        })
    }

    #[test]
    fn a_us_windows_presses_the_key_for_every_character() {
        for code in printable() {
            let plain = win::stroke(press(code, false, false), win_us);
            let shifted = win::stroke(press(code, true, false), win_us);
            assert!(matches!(plain, Some(Stroke::Key(_))), "{code:?}: {plain:?}");
            assert_eq!(plain, shifted, "{code:?}: the same key, with Shift down");
        }
        assert_eq!(
            win::stroke(press(KeyCode::Num1, true, false), win_us),
            Some(Stroke::Key(Key::Other(0x31)))
        );
    }

    #[test]
    fn a_windows_switched_to_arabic_types_the_letter_once_and_still_takes_shortcuts() {
        let arabic = |c: char| win_us(c).filter(|_| c.is_ascii_digit());
        assert_eq!(
            win::stroke(press(KeyCode::A, false, false), arabic),
            Some(Stroke::Char('a')),
            "text has no release, so it cannot come out twice"
        );
        assert_eq!(
            win::stroke(press(KeyCode::C, false, true), arabic),
            Some(Stroke::Key(Key::Other(0x43)))
        );
        assert_eq!(
            win::stroke(press(KeyCode::Slash, false, true), arabic),
            Some(Stroke::Key(Key::Other(0xBF)))
        );
    }

    #[test]
    fn a_digit_that_needs_shift_on_a_french_windows_is_typed_without_it() {
        // VkKeyScan answers Shift plus the 1 key; the user is not holding Shift.
        let french = |c: char| match c {
            '1' => Some(0x131),
            '!' => Some(0xDF),
            c => win_us(c),
        };
        assert_eq!(
            win::stroke(press(KeyCode::Num1, false, false), french),
            Some(Stroke::Char('1'))
        );
        assert_eq!(
            win::stroke(press(KeyCode::Num1, true, false), french),
            Some(Stroke::Char('!'))
        );
        assert_eq!(
            win::stroke(press(KeyCode::Num1, false, true), french),
            Some(Stroke::Key(Key::Other(0x31)))
        );
    }

    #[test]
    fn a_release_lifts_what_the_press_put_down_whatever_changed_since() {
        let mut typing = Typing::default();
        typing.down.push((KeyCode::A, Stroke::Char('a')));
        assert_eq!(typing.press(KeyCode::A), Some(Stroke::Char('a')));
        assert_eq!(typing.release(KeyCode::A), Some(Stroke::Char('a')));
        assert_eq!(
            typing.release(KeyCode::A),
            keymap::to_enigo(KeyCode::A).map(Stroke::Key),
            "a release out of nowhere still lifts the key it names"
        );
    }

    #[test]
    fn keys_with_nothing_printed_on_them_are_pressed_as_they_are() {
        let mut typing = Typing::default();
        for code in [
            KeyCode::Enter,
            KeyCode::Backspace,
            KeyCode::Delete,
            KeyCode::ArrowLeft,
            KeyCode::Tab,
            KeyCode::Space,
            KeyCode::F5,
        ] {
            assert_eq!(
                typing.press(code),
                keymap::to_enigo(code).map(Stroke::Key),
                "{code:?}"
            );
        }
    }

    /// Reads the layout of the Mac running it and presses nothing.
    #[cfg(target_os = "macos")]
    #[test]
    fn this_macs_layout_answers_for_every_printable_key() {
        for code in printable() {
            for shortcut in [false, true] {
                assert!(
                    system::stroke(press(code, false, shortcut)).is_some(),
                    "{code:?}"
                );
            }
        }
    }
}
