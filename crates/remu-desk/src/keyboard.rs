//! What the keys pressed here become on the other computer.
//!
//! Two systems spell the same wish differently: copying is Command+C on a Mac
//! and Ctrl+C everywhere else. With [`Settings::match_shortcuts`] on, a
//! shortcut typed here arrives as the one that means the same there.
//!
//! **From a Mac to Windows or Linux**, Command acts as Ctrl. The Ctrl key
//! itself is still Ctrl, so everything Windows has under Ctrl is under two
//! keys. The Windows key is on none of them, because Command held for a moment
//! would open the Start menu; it is in the Keys menu. Option is Alt, except
//! with the keys that move or delete by a word, where a Mac says Option and
//! Windows says Ctrl. Option+Left as Alt+Left would leave the web page.
//!
//! **From Windows or Linux to a Mac**, the left Ctrl acts as Command wherever
//! the Mac has the same shortcut under Command, which is with letters, digits,
//! signs, Enter and clicks. Where the Mac says it another way, it becomes
//! that: Ctrl+Left moves by a word, which is Option+Left (Ctrl+Left there
//! changes the desktop), and Ctrl+Home is Command+Up. Where the Mac uses Ctrl
//! too, it stays Ctrl: Tab, Space, Escape, Page Up and Down, the function
//! keys. **The right Ctrl is always Ctrl**, which is what stops a program in a
//! Mac terminal; Ctrl+C from the left copies there, as Command+C does.
//!
//! Which of these a key is for is only known at the next key, so such a
//! modifier waits, and goes down there together with the key it is for. One
//! pressed and let go by itself goes as itself. The keys that compose
//! characters, Option and AltGr, wait for the same reason: a character they
//! made travels as text, and Alt held on Windows while text arrives would
//! swallow it.
//!
//! Nothing may stay down there. Every modifier down on the host is down for
//! one that is down here, what the window reports with each key and click is
//! compared with what was seen, and anything that changes the rules lifts
//! everything first.
//!
//! [`Settings::match_shortcuts`]: remu_proto::Settings::match_shortcuts

use remu_proto::KeyCode as K;
use remu_proto::{DeskOs, InputEvent, KeyCode, KeyModifiers};

/// Something for the host, in the order it happened.
#[derive(Debug, Clone, PartialEq)]
pub enum Sent {
    Input(InputEvent),
    /// The paste shortcut, whole. What is on the clipboard here may have to
    /// get there first, so it is sent when that has happened.
    Paste {
        /// The text on the clipboard, when the window was given it.
        text: Option<String>,
        /// Everything to press and let go of again.
        keys: Vec<InputEvent>,
    },
}

/// Which keys stand for which between two systems.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Keymap {
    rule: Rule,
    from_mac: bool,
    to_mac: bool,
    /// The host repeats a key that is held down there by itself, as X11 does.
    /// Windows and macOS repeat what their keyboards say, not what a program
    /// presses, so there a held Backspace would delete one letter.
    repeats_there: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Rule {
    /// Every key is itself.
    Same,
    MacToPc,
    PcToMac,
}

impl Default for Keymap {
    fn default() -> Self {
        Self::between(DeskOs::Other, None, true)
    }
}

impl Keymap {
    /// The rules from `here` to a host that runs `there`, which is unknown
    /// until the host says, and for good on one too old to say. Guessing would
    /// send it shortcuts that mean something else, so nothing is translated.
    pub fn between(here: DeskOs, there: Option<DeskOs>, matched: bool) -> Self {
        let pc = |os| matches!(os, DeskOs::Windows | DeskOs::Linux);
        let (from_mac, to_mac) = (here == DeskOs::Macos, there == Some(DeskOs::Macos));
        let rule = match there {
            Some(there) if matched && from_mac && pc(there) => Rule::MacToPc,
            Some(DeskOs::Macos) if matched && pc(here) => Rule::PcToMac,
            _ => Rule::Same,
        };
        Self {
            rule,
            from_mac,
            to_mac,
            repeats_there: !matches!(there, Some(DeskOs::Windows | DeskOs::Macos)),
        }
    }

    /// What a modifier goes down as at once, or `None` for one that waits to
    /// see what it is for.
    fn at_once(self, modifier: KeyCode) -> Option<KeyCode> {
        let composes = match modifier {
            K::AltLeft => self.from_mac && !self.to_mac,
            K::AltRight => !(self.from_mac && self.to_mac),
            _ => false,
        };
        if composes {
            return None;
        }
        match (self.rule, modifier) {
            (Rule::MacToPc, K::MetaLeft) => Some(K::ControlLeft),
            (Rule::MacToPc, K::MetaRight) => Some(K::ControlRight),
            (Rule::PcToMac, K::ControlLeft) => None,
            _ => Some(modifier),
        }
    }

    /// What `modifier` is there for a click or the wheel.
    fn for_pointer(self, modifier: KeyCode) -> KeyCode {
        match (self.rule, modifier) {
            // Choosing several things is Ctrl+click here and Command+click
            // there, where Ctrl+click is a right click.
            (Rule::PcToMac, K::ControlLeft) => K::MetaLeft,
            _ => self.at_once(modifier).unwrap_or(modifier),
        }
    }

    /// What `modifier` is there while `key` goes down. `alone` is false when
    /// Ctrl, Command or Alt is held with it as well.
    fn for_key(self, modifier: KeyCode, key: KeyCode, alone: bool) -> KeyCode {
        match (self.rule, modifier) {
            (Rule::MacToPc, K::AltLeft | K::AltRight)
                if alone
                    && matches!(key, K::ArrowLeft | K::ArrowRight | K::Backspace | K::Delete) =>
            {
                K::ControlLeft
            }
            (Rule::PcToMac, K::ControlLeft) => match key {
                K::ArrowLeft
                | K::ArrowRight
                | K::ArrowUp
                | K::ArrowDown
                | K::Backspace
                | K::Delete => K::AltLeft,
                K::Home | K::End | K::Enter => K::MetaLeft,
                key if key.us_legend().is_some() && key != K::Space => K::MetaLeft,
                _ => K::ControlLeft,
            },
            _ => self.at_once(modifier).unwrap_or(modifier),
        }
    }

    /// The key itself, when the Mac has no such key for the same thing.
    fn key(self, key: KeyCode, held: &[Held]) -> KeyCode {
        let ctrl = held.iter().any(|h| h.key == K::ControlLeft);
        match (self.rule, key) {
            (Rule::PcToMac, K::Home) if ctrl => K::ArrowUp,
            (Rule::PcToMac, K::End) if ctrl => K::ArrowDown,
            _ => key,
        }
    }

    /// The key that copies and pastes there with a letter.
    fn command(self) -> KeyCode {
        if self.to_mac {
            K::MetaLeft
        } else {
            K::ControlLeft
        }
    }

    /// Whether `key` is what copies and pastes here.
    fn is_command(self, key: KeyCode) -> bool {
        match key {
            K::MetaLeft | K::MetaRight => self.from_mac,
            K::ControlLeft | K::ControlRight => !self.from_mac,
            _ => false,
        }
    }
}

/// A modifier that is down here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Held {
    key: KeyCode,
    /// It has been held for something, so letting go of it is not a tap.
    used: bool,
    /// The window says one of this kind is held, and nobody saw which: it was
    /// pressed before the keyboard was the host's.
    guessed: bool,
}

/// Whether these are the left and the right of the same modifier.
fn same_kind(a: KeyCode, b: KeyCode) -> bool {
    [
        [K::ShiftLeft, K::ShiftRight],
        [K::ControlLeft, K::ControlRight],
        [K::AltLeft, K::AltRight],
        [K::MetaLeft, K::MetaRight],
    ]
    .iter()
    .any(|kind| kind.contains(&a) && kind.contains(&b))
}

/// A modifier that is down there, and which one here it is down for. `None`
/// for one only a single shortcut needed.
type Down = (KeyCode, Option<KeyCode>);

/// The keyboard as the host sees it.
#[derive(Debug, Clone, Default)]
pub struct Keyboard {
    map: Keymap,
    here: Vec<Held>,
    there: Vec<Down>,
    /// Other keys that are down, as pressed here and as pressed there.
    keys: Vec<(KeyCode, KeyCode)>,
    /// Alt went down there last. Let go of now, Windows would open the
    /// window's menu.
    bare_alt: bool,
    /// The window reported a paste, and the key that asked for it is still
    /// down here.
    pasted: bool,
    /// The command key came up and nothing has been pressed since.
    command_came_up: bool,
    /// Nothing typed here goes there for now.
    waits: bool,
    /// Keys held here since before the host let go of everything. They count
    /// for nothing until they are pressed anew.
    spent: Vec<KeyCode>,
}

impl Keyboard {
    /// Whether anything is down on the host because of this keyboard.
    pub fn holding(&self) -> bool {
        !self.there.is_empty() || !self.keys.is_empty()
    }

    /// Takes new rules. What is down under the old ones is lifted first: the
    /// release would name a key the host is not holding.
    pub fn set_map(&mut self, map: Keymap, out: &mut Vec<Sent>) {
        if map == self.map {
            return;
        }
        if self.holding() {
            out.push(Sent::Input(InputEvent::ReleaseAll));
        }
        self.there.clear();
        self.keys.clear();
        self.here.iter_mut().for_each(|h| h.used = true);
        self.map = map;
    }

    /// Everything is up there, because the host was told to let go of it all.
    pub fn forget(&mut self) {
        *self = Self {
            map: self.map,
            waits: self.waits,
            ..Self::default()
        };
    }

    /// Whether what is typed here is kept from the host, for as long as that
    /// lasts and whatever the reason. Nothing is down there meanwhile, and
    /// nothing pressed here is taken for being down there.
    pub fn hold_back(&mut self, waits: bool) {
        if !waits && !self.waits {
            return;
        }
        self.waits = waits;
        self.let_go();
    }

    /// The host has let go of everything, while the user goes on holding what
    /// they hold here.
    ///
    /// A modifier among that is pressed there again with the next key it is
    /// for. No other key is: a Backspace held all through it would go on
    /// deleting, now on another screen or in what the person there has
    /// written.
    pub fn let_go(&mut self) {
        self.there.clear();
        self.bare_alt = false;
        self.here.iter_mut().for_each(|h| h.used = true);
        for (here, _) in std::mem::take(&mut self.keys) {
            self.spend(here);
        }
    }

    fn spend(&mut self, code: KeyCode) {
        if !self.spent.contains(&code) {
            self.spent.push(code);
        }
    }

    /// A key went down here. `typed` is the text that came with it, and the
    /// answer is whether that has been taken care of.
    pub fn press(
        &mut self,
        code: KeyCode,
        repeat: bool,
        flags: KeyModifiers,
        typed: Option<&str>,
        out: &mut Vec<Sent>,
    ) -> bool {
        self.command_came_up = false;
        if code.is_modifier() {
            if !repeat {
                self.modifier_down(code, out);
            }
            return false;
        }
        if self.waits {
            self.spend(code);
        } else if !repeat {
            self.spent.retain(|spent| *spent != code);
        }
        if self.spent.contains(&code) {
            return true;
        }
        self.reconcile(flags, out);
        if let Some((_, there)) = self.keys.iter().find(|(here, _)| *here == code) {
            // Held down, and reported again and again with its text.
            let there = *there;
            if !(repeat && self.map.repeats_there) {
                self.push_down(there, out);
            }
            return true;
        }
        // Alt+F on a PC opens the File menu, whatever letter the layout has
        // on that key.
        let menu = !self.map.from_mac && self.is_down_here(K::AltLeft);
        let typed_otherwise = typed.is_some_and(|text| !self.types(code, text));
        if typed_otherwise && !menu || repeat && typed.is_none() {
            return false;
        }
        let there = self.map.key(code, &self.here);
        let wanted = self.modifiers_for(code);
        self.reach(wanted, out);
        self.keys.push((code, there));
        self.push_down(there, out);
        self.bare_alt = false;
        typed.is_some()
    }

    /// A key came up here.
    pub fn release(&mut self, code: KeyCode, out: &mut Vec<Sent>) {
        if code.is_modifier() {
            self.modifier_up(code, out);
            return;
        }
        self.spent.retain(|spent| *spent != code);
        if let Some(at) = self.keys.iter().position(|(here, _)| *here == code) {
            let (_, there) = self.keys.remove(at);
            self.push_up(there, out);
            return;
        }
        // The window takes the paste shortcut for itself and reports it as a
        // paste, but only when there is text to paste. With a picture or files
        // on the clipboard it says nothing, and the key coming up without ever
        // having gone down is all there is to see.
        let command = self.here.iter().any(|h| self.map.is_command(h.key));
        let shift_insert = code == K::Insert
            && !self.map.from_mac
            && (self.is_down_here(K::ShiftLeft) || self.is_down_here(K::ShiftRight));
        let asks = code == K::V && (command || self.command_came_up) || shift_insert;
        if asks && !self.pasted {
            self.paste(None, out);
        }
        if matches!(code, K::V | K::Insert) {
            self.pasted = false;
        }
    }

    /// Characters no key press stands for.
    pub fn text(&mut self, value: &str, out: &mut Vec<Sent>) {
        let kept: Vec<Down> = self
            .there
            .iter()
            .copied()
            .filter(|(key, _)| matches!(key, K::ShiftLeft | K::ShiftRight))
            .collect();
        self.reach(kept, out);
        self.here.iter_mut().for_each(|h| h.used = true);
        out.push(Sent::Input(InputEvent::Text {
            value: value.to_owned(),
        }));
    }

    /// Copy or cut, which the window reports instead of the keys.
    pub fn shortcut(&mut self, letter: KeyCode, out: &mut Vec<Sent>) {
        let wanted = self.command_with(letter);
        self.reach(wanted, out);
        self.push_down(letter, out);
        self.push_up(letter, out);
        self.bare_alt = false;
        let owned: Vec<Down> = self
            .there
            .iter()
            .copied()
            .filter(|(_, owner)| owner.is_some())
            .collect();
        self.reach(owned, out);
    }

    /// The window reported a paste, with the text it found.
    pub fn pasted(&mut self, text: &str, out: &mut Vec<Sent>) {
        self.pasted = true;
        self.paste(Some(text.to_owned()), out);
    }

    /// Everything the shortcut needs goes into it, and nothing of it is left
    /// down here in between: by the time it is sent the user may have let go.
    fn paste(&mut self, text: Option<String>, out: &mut Vec<Sent>) {
        let wanted = self.command_with(K::V);
        self.reach(Vec::new(), out);
        let mut keys = Vec::new();
        self.reach(wanted, &mut keys);
        self.push_down(K::V, &mut keys);
        self.push_up(K::V, &mut keys);
        self.reach(Vec::new(), &mut keys);
        let keys = keys
            .into_iter()
            .filter_map(|sent| match sent {
                Sent::Input(event) => Some(event),
                Sent::Paste { .. } => None,
            })
            .collect();
        out.push(Sent::Paste { text, keys });
    }

    /// A button is about to go down, or the wheel to turn.
    pub fn pointer(&mut self, flags: KeyModifiers, out: &mut Vec<Sent>) {
        self.reconcile(flags, out);
        let map = self.map;
        let wanted = self.wanted(|key| map.for_pointer(key));
        self.reach(wanted, out);
        self.bare_alt = false;
    }

    fn is_down_here(&self, key: KeyCode) -> bool {
        self.here.iter().any(|h| h.key == key)
    }

    /// Whether pressing `code` with Shift as it is now types exactly `text`.
    ///
    /// This is what decides which of the two reports of a keystroke is sent.
    /// Anything it cannot vouch for travels as text, which any host can
    /// reproduce, and not as a place that would type something else there. A
    /// capital without Shift is one: Caps Lock is on here, and not there.
    fn types(&self, code: KeyCode, text: &str) -> bool {
        let mut chars = text.chars();
        let (Some(c), None) = (chars.next(), chars.next()) else {
            return false;
        };
        let shift = self.is_down_here(K::ShiftLeft) || self.is_down_here(K::ShiftRight);
        code.us_legend()
            .is_some_and(|(plain, shifted)| c == if shift { shifted } else { plain })
    }

    fn modifiers_for(&mut self, key: KeyCode) -> Vec<Down> {
        let map = self.map;
        let alone = self
            .here
            .iter()
            .filter(|h| !matches!(h.key, K::ShiftLeft | K::ShiftRight))
            .count()
            == 1;
        self.wanted(|modifier| map.for_key(modifier, key, alone))
    }

    /// The modifiers for a copy, cut or paste. Shift+Insert, and a keyboard
    /// with keys of their own for these, ask for them without the command key.
    fn command_with(&mut self, letter: KeyCode) -> Vec<Down> {
        let wanted = self.modifiers_for(letter);
        let commands = [K::ControlLeft, K::ControlRight, K::MetaLeft, K::MetaRight];
        if wanted.iter().any(|(key, _)| commands.contains(key)) {
            wanted
        } else {
            vec![(self.map.command(), None)]
        }
    }

    /// Every modifier down here as `translate` has it, and from now on used.
    fn wanted(&mut self, translate: impl Fn(KeyCode) -> KeyCode) -> Vec<Down> {
        let mut wanted: Vec<Down> = Vec::new();
        for held in &mut self.here {
            held.used = true;
            let there = translate(held.key);
            if !wanted.iter().any(|(key, _)| *key == there) {
                wanted.push((there, Some(held.key)));
            }
        }
        wanted
    }

    /// Presses and lifts modifiers there until exactly `wanted` are down.
    fn reach(&mut self, wanted: Vec<Down>, out: &mut Vec<Sent>) {
        for (key, _) in self.there.clone() {
            if !wanted.iter().any(|(want, _)| *want == key) {
                self.lift(key, out);
            }
        }
        for (key, owner) in wanted {
            match self.there.iter_mut().find(|(down, _)| *down == key) {
                Some(down) => down.1 = owner,
                None => {
                    self.there.push((key, owner));
                    self.push_down(key, out);
                }
            }
        }
    }

    fn lift(&mut self, key: KeyCode, out: &mut Vec<Sent>) {
        if matches!(key, K::AltLeft | K::AltRight) && self.bare_alt && !self.map.to_mac {
            // A key in between is what tells Windows this was not Alt for the
            // menu. Ctrl does nothing by itself.
            self.push_down(K::ControlLeft, out);
            self.push_up(K::ControlLeft, out);
        }
        self.bare_alt = false;
        self.there.retain(|(down, _)| *down != key);
        self.push_up(key, out);
    }

    fn modifier_down(&mut self, code: KeyCode, out: &mut Vec<Sent>) {
        if self.is_down_here(code) {
            return;
        }
        self.here.push(Held {
            key: code,
            used: false,
            guessed: false,
        });
        let Some(there) = self.map.at_once(code) else {
            return;
        };
        if !self.there.iter().any(|(down, _)| *down == there) {
            self.there.push((there, Some(code)));
            self.push_down(there, out);
        }
        self.bare_alt = matches!(there, K::AltLeft | K::AltRight);
    }

    fn modifier_up(&mut self, code: KeyCode, out: &mut Vec<Sent>) {
        let seen = self.here.iter().position(|h| h.key == code);
        let guess = || {
            self.here
                .iter()
                .position(|h| h.guessed && same_kind(h.key, code))
        };
        let Some(at) = seen.or_else(guess) else {
            return;
        };
        let held = self.here.remove(at);
        let code = held.key;
        self.command_came_up |= self.map.is_command(code);
        // Two modifiers pressed together are a shortcut of their own:
        // Alt+Shift changes the language on Windows.
        let waiting: Vec<KeyCode> = self
            .here
            .iter_mut()
            .filter(|h| !h.used && self.map.at_once(h.key).is_none())
            .map(|h| {
                h.used = true;
                h.key
            })
            .collect();
        for key in waiting {
            self.there.push((key, Some(key)));
            self.push_down(key, out);
        }
        if !held.used && self.map.at_once(code).is_none() {
            self.push_down(code, out);
            self.push_up(code, out);
            return;
        }
        self.lift_for(code, out);
    }

    /// Lifts what is down there for `code` alone.
    fn lift_for(&mut self, code: KeyCode, out: &mut Vec<Sent>) {
        let owned: Vec<KeyCode> = self
            .there
            .iter()
            .filter(|(_, owner)| *owner == Some(code))
            .map(|(key, _)| *key)
            .collect();
        for key in owned {
            // Command and Ctrl on a Mac are both Ctrl on Windows, and one of
            // them is still down.
            let other = self
                .here
                .iter()
                .find(|h| self.map.at_once(h.key) == Some(key))
                .map(|h| h.key);
            match other {
                Some(other) => {
                    if let Some(down) = self.there.iter_mut().find(|(down, _)| *down == key) {
                        down.1 = Some(other);
                    }
                }
                None => {
                    // Alt let go of by the user is the user opening the menu.
                    self.bare_alt = false;
                    self.lift(key, out);
                }
            }
        }
    }

    /// Goes by what the window says is held where that differs from what was
    /// seen: a modifier pressed before the keyboard was the host's, or let go
    /// of while another program had it.
    fn reconcile(&mut self, flags: KeyModifiers, out: &mut Vec<Sent>) {
        // AltGr counts as no modifier at all where the layout has one.
        let alt_gr = !self.map.from_mac && self.is_down_here(K::AltRight);
        for (on, keys, told) in [
            (flags.shift, [K::ShiftLeft, K::ShiftRight], true),
            (flags.ctrl, [K::ControlLeft, K::ControlRight], !alt_gr),
            (flags.alt, [K::AltLeft, K::AltRight], !alt_gr),
            // Only macOS reports this one.
            (flags.meta, [K::MetaLeft, K::MetaRight], self.map.from_mac),
        ] {
            if !told {
                continue;
            }
            let down: Vec<KeyCode> = keys.into_iter().filter(|k| self.is_down_here(*k)).collect();
            if on && down.is_empty() {
                self.here.push(Held {
                    key: keys[0],
                    used: true,
                    guessed: true,
                });
            } else if !on {
                for key in down {
                    self.here.retain(|h| h.key != key);
                    self.lift_for(key, out);
                }
            }
        }
    }

    fn flags(&self) -> KeyModifiers {
        let down = |a, b| self.there.iter().any(|(key, _)| *key == a || *key == b);
        KeyModifiers {
            shift: down(K::ShiftLeft, K::ShiftRight),
            ctrl: down(K::ControlLeft, K::ControlRight),
            alt: down(K::AltLeft, K::AltRight),
            meta: down(K::MetaLeft, K::MetaRight),
        }
    }

    fn push_down(&self, code: KeyCode, out: &mut Vec<Sent>) {
        let modifiers = self.flags();
        out.push(Sent::Input(InputEvent::KeyDown { code, modifiers }));
    }

    fn push_up(&self, code: KeyCode, out: &mut Vec<Sent>) {
        let modifiers = self.flags();
        out.push(Sent::Input(InputEvent::KeyUp { code, modifiers }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAC: DeskOs = DeskOs::Macos;
    const WIN: DeskOs = DeskOs::Windows;
    const LINUX: DeskOs = DeskOs::Linux;

    /// Somebody at a keyboard, and a window that reports it the way
    /// egui-winit does: the modifiers held with every other key, and copy,
    /// cut and paste in place of their keys.
    struct Typist {
        keys: Keyboard,
        mac: bool,
        down: Vec<KeyCode>,
        out: Vec<Sent>,
    }

    impl Typist {
        fn new(here: DeskOs, there: DeskOs) -> Self {
            Self::with(here, Keymap::between(here, Some(there), true))
        }

        fn with(here: DeskOs, map: Keymap) -> Self {
            let mut keys = Keyboard::default();
            keys.set_map(map, &mut Vec::new());
            Self {
                keys,
                mac: here == MAC,
                down: Vec::new(),
                out: Vec::new(),
            }
        }

        fn flags(&self) -> KeyModifiers {
            let held = |a, b| self.down.contains(&a) || self.down.contains(&b);
            KeyModifiers {
                shift: held(K::ShiftLeft, K::ShiftRight),
                ctrl: held(K::ControlLeft, K::ControlRight),
                alt: held(K::AltLeft, K::AltRight),
                meta: self.mac && held(K::MetaLeft, K::MetaRight),
            }
        }

        fn command(&self) -> bool {
            let flags = self.flags();
            if self.mac {
                flags.meta
            } else {
                flags.ctrl
            }
        }

        /// Presses `code`, which types `text` under the layout here.
        fn press_typing(&mut self, code: KeyCode, text: Option<&str>) -> &mut Self {
            let flags = self.flags();
            let repeat = self.down.contains(&code);
            let quiet = flags.ctrl || self.command();
            let text = text.filter(|_| !quiet);
            let claimed = self.keys.press(code, repeat, flags, text, &mut self.out);
            if let (Some(text), false) = (text, claimed) {
                self.keys.text(text, &mut self.out);
            }
            if !repeat {
                self.down.push(code);
            }
            self
        }

        fn press(&mut self, code: KeyCode) -> &mut Self {
            let shift = self.flags().shift;
            let text = code
                .us_legend()
                .map(|(plain, shifted)| if shift { shifted } else { plain }.to_string());
            if self.command() && matches!(code, K::C | K::X) {
                self.keys.shortcut(code, &mut self.out);
                self.down.push(code);
                return self;
            }
            self.press_typing(code, text.as_deref())
        }

        fn release(&mut self, code: KeyCode) -> &mut Self {
            self.down.retain(|down| *down != code);
            self.keys.release(code, &mut self.out);
            self
        }

        fn tap(&mut self, code: KeyCode) -> &mut Self {
            self.press(code).release(code)
        }

        fn click(&mut self) -> &mut Self {
            let flags = self.flags();
            self.keys.pointer(flags, &mut self.out);
            self.out.push(Sent::Input(InputEvent::MouseDown {
                button: remu_proto::MouseButton::Left,
                x: 0.0,
                y: 0.0,
            }));
            self
        }

        /// What the host got since the last time, one word each: `+C` down,
        /// `-C` up.
        fn sent(&mut self) -> String {
            fn word(event: &InputEvent) -> String {
                match event {
                    InputEvent::KeyDown { code, .. } => format!("+{code:?}"),
                    InputEvent::KeyUp { code, .. } => format!("-{code:?}"),
                    InputEvent::Text { value } => format!("{value:?}"),
                    InputEvent::MouseDown { .. } => "click".into(),
                    InputEvent::ReleaseAll => "release-all".into(),
                    other => format!("{other:?}"),
                }
            }
            let words: Vec<String> = std::mem::take(&mut self.out)
                .iter()
                .map(|sent| match sent {
                    Sent::Input(event) => word(event),
                    Sent::Paste { text, keys } => {
                        let keys: Vec<String> = keys.iter().map(word).collect();
                        format!("paste({text:?}: {})", keys.join(" "))
                    }
                })
                .collect();
            words
                .join(" ")
                .replace("ControlLeft", "Ctrl")
                .replace("ControlRight", "RCtrl")
                .replace("MetaLeft", "Cmd")
                .replace("ShiftLeft", "Shift")
                .replace("AltLeft", "Alt")
        }
    }

    /// Plays `sent` into a host that keeps count, and says what is still down.
    fn left_down(sent: &[Sent]) -> Vec<KeyCode> {
        let mut down: Vec<KeyCode> = Vec::new();
        let mut take = |event: &InputEvent| match event {
            InputEvent::KeyDown { code, .. } => {
                if !down.contains(code) {
                    down.push(*code);
                }
            }
            InputEvent::KeyUp { code, .. } => {
                // C and V also come and go within a shortcut of their own.
                let known = down.contains(code) || matches!(code, K::C | K::V);
                assert!(known, "{code:?} let go of but never pressed");
                down.retain(|held| held != code);
            }
            InputEvent::ReleaseAll => down.clear(),
            _ => {}
        };
        for sent in sent {
            match sent {
                Sent::Input(event) => take(event),
                Sent::Paste { keys, .. } => keys.iter().for_each(&mut take),
            }
        }
        down
    }

    #[test]
    fn command_on_a_mac_is_ctrl_on_windows_and_linux_and_never_the_windows_key() {
        for there in [WIN, LINUX] {
            let mut t = Typist::new(MAC, there);
            t.press(K::MetaLeft)
                .tap(K::C)
                .tap(K::A)
                .release(K::MetaLeft);
            assert_eq!(t.sent(), "+Ctrl +C -C +A -A -Ctrl");
            t.tap(K::MetaLeft);
            assert_eq!(t.sent(), "+Ctrl -Ctrl", "Command alone opens nothing");
        }
    }

    #[test]
    fn the_ctrl_key_of_a_mac_still_sends_ctrl() {
        let mut t = Typist::new(MAC, WIN);
        t.press(K::ControlLeft).tap(K::C).release(K::ControlLeft);
        assert_eq!(t.sent(), "+Ctrl +C -C -Ctrl");
        t.press(K::ControlLeft).click().release(K::ControlLeft);
        assert_eq!(t.sent(), "+Ctrl click -Ctrl");
    }

    #[test]
    fn command_and_ctrl_held_together_are_one_ctrl_until_both_are_up() {
        let mut t = Typist::new(MAC, WIN);
        t.press(K::MetaLeft)
            .press(K::ControlLeft)
            .release(K::MetaLeft);
        assert_eq!(t.sent(), "+Ctrl");
        t.tap(K::A).release(K::ControlLeft);
        assert_eq!(t.sent(), "+A -A -Ctrl");
    }

    #[test]
    fn option_moves_by_a_word_on_windows_and_is_alt_with_everything_else() {
        let mut t = Typist::new(MAC, WIN);
        t.press(K::AltLeft).tap(K::ArrowLeft).tap(K::Backspace);
        assert_eq!(
            t.sent(),
            "+Ctrl +ArrowLeft -ArrowLeft +Backspace -Backspace",
            "Alt+Left would leave the web page"
        );
        t.tap(K::F4);
        assert_eq!(t.sent(), "-Ctrl +Alt +F4 -F4");
        t.release(K::AltLeft);
        assert_eq!(t.sent(), "-Alt");
        t.press(K::AltLeft).press(K::ShiftLeft).tap(K::ArrowRight);
        assert_eq!(t.sent(), "+Shift +Ctrl +ArrowRight -ArrowRight");
    }

    #[test]
    fn a_character_option_made_travels_as_text_with_no_alt_around_it() {
        let mut t = Typist::new(MAC, WIN);
        t.press(K::AltLeft)
            .press_typing(K::Num2, Some("\u{20ac}"))
            .release(K::Num2)
            .release(K::AltLeft);
        assert_eq!(t.sent(), "\"\u{20ac}\"");
    }

    #[test]
    fn a_modifier_that_waits_goes_as_itself_when_nothing_came_of_it() {
        let mut t = Typist::new(MAC, WIN);
        t.tap(K::AltLeft);
        assert_eq!(t.sent(), "+Alt -Alt");
        t.press(K::AltLeft)
            .press(K::ShiftLeft)
            .release(K::ShiftLeft)
            .release(K::AltLeft);
        assert_eq!(
            t.sent(),
            "+Shift +Alt -Shift -Alt",
            "Alt+Shift changes the keyboard language on Windows"
        );
        let mut t = Typist::new(WIN, MAC);
        t.tap(K::ControlLeft);
        assert_eq!(t.sent(), "+Ctrl -Ctrl");
    }

    #[test]
    fn ctrl_on_a_pc_is_command_on_a_mac_where_the_mac_has_the_same_shortcut() {
        let mut t = Typist::new(WIN, MAC);
        t.press(K::ControlLeft).tap(K::C).tap(K::Z).tap(K::Slash);
        assert_eq!(t.sent(), "+Cmd +C -C +Z -Z +Slash -Slash");
        t.press(K::ShiftLeft).tap(K::T).release(K::ShiftLeft);
        assert_eq!(t.sent(), "+Shift +T -T -Shift");
        t.release(K::ControlLeft);
        assert_eq!(t.sent(), "-Cmd");
        t.press(K::ControlLeft)
            .tap(K::Enter)
            .release(K::ControlLeft);
        assert_eq!(t.sent(), "+Cmd +Enter -Enter -Cmd");
    }

    #[test]
    fn ctrl_with_the_keys_that_move_becomes_what_a_mac_moves_with() {
        let mut t = Typist::new(LINUX, MAC);
        t.press(K::ControlLeft).tap(K::ArrowLeft);
        assert_eq!(
            t.sent(),
            "+Alt +ArrowLeft -ArrowLeft",
            "Ctrl+Left changes the desktop on a Mac"
        );
        t.tap(K::Home).tap(K::End).release(K::ControlLeft);
        assert_eq!(
            t.sent(),
            "-Alt +Cmd +ArrowUp -ArrowUp +ArrowDown -ArrowDown -Cmd"
        );
    }

    #[test]
    fn ctrl_stays_ctrl_on_a_mac_where_the_mac_uses_it_too() {
        for key in [K::Tab, K::Space, K::PageUp, K::Escape, K::F5] {
            let mut t = Typist::new(WIN, MAC);
            t.press(K::ControlLeft).tap(key).release(K::ControlLeft);
            assert_eq!(t.sent(), format!("+Ctrl +{key:?} -{key:?} -Ctrl"));
        }
    }

    #[test]
    fn the_right_ctrl_stops_a_program_in_a_macs_terminal() {
        let mut t = Typist::new(WIN, MAC);
        t.press(K::ControlRight).tap(K::C).release(K::ControlRight);
        assert_eq!(t.sent(), "+RCtrl +C -C -RCtrl");
    }

    #[test]
    fn a_ctrl_click_on_a_pc_chooses_several_things_on_a_mac() {
        let mut t = Typist::new(WIN, MAC);
        t.press(K::ControlLeft).click().release(K::ControlLeft);
        assert_eq!(
            t.sent(),
            "+Cmd click -Cmd",
            "Ctrl+click there is a right click"
        );
        let mut t = Typist::new(MAC, MAC);
        t.press(K::ControlLeft).click().release(K::ControlLeft);
        assert_eq!(t.sent(), "+Ctrl click -Ctrl");
    }

    #[test]
    fn alt_gr_characters_reach_every_host_and_alt_gr_itself_does_not() {
        for there in [WIN, LINUX, MAC] {
            let mut t = Typist::new(WIN, there);
            // Windows reports no modifier at all while AltGr is held on a
            // layout that has one.
            t.keys
                .press(K::AltRight, false, KeyModifiers::NONE, None, &mut t.out);
            let taken = t
                .keys
                .press(K::Q, false, KeyModifiers::NONE, Some("@"), &mut t.out);
            assert!(!taken);
            t.keys.text("@", &mut t.out);
            t.keys.release(K::Q, &mut t.out);
            t.keys.release(K::AltRight, &mut t.out);
            assert_eq!(t.sent(), "\"@\"", "to {there:?}");
        }
    }

    #[test]
    fn text_while_alt_is_down_lifts_it_without_opening_the_windows_menu() {
        let mut t = Typist::with(WIN, Keymap::between(WIN, Some(WIN), true));
        t.press(K::AltLeft);
        // An input method commits text whatever is held.
        t.keys.text("\u{65e5}", &mut t.out);
        assert_eq!(t.sent(), "+Alt +Ctrl -Ctrl -Alt \"\u{65e5}\"");
        t.release(K::AltLeft);
        assert_eq!(t.sent(), "");
    }

    #[test]
    fn alt_and_a_letter_reach_a_pc_menu_under_an_arabic_layout() {
        let mut t = Typist::new(WIN, WIN);
        t.press(K::AltLeft)
            .press_typing(K::F, Some("\u{628}"))
            .release(K::F)
            .release(K::AltLeft);
        assert_eq!(t.sent(), "+Alt +F -F -Alt");
    }

    #[test]
    fn between_two_alike_systems_every_key_is_itself() {
        for os in [MAC, WIN, LINUX] {
            let mut t = Typist::new(os, os);
            t.press(K::ControlLeft)
                .tap(K::ArrowLeft)
                .release(K::ControlLeft);
            assert_eq!(t.sent(), "+Ctrl +ArrowLeft -ArrowLeft -Ctrl", "{os:?}");
        }
        let mut t = Typist::new(MAC, MAC);
        t.press(K::MetaLeft).tap(K::C).release(K::MetaLeft);
        assert_eq!(t.sent(), "+Cmd +C -C -Cmd");
        t.press(K::AltLeft).tap(K::ArrowLeft).release(K::AltLeft);
        assert_eq!(t.sent(), "+Alt +ArrowLeft -ArrowLeft -Alt");
    }

    #[test]
    fn with_matching_off_or_an_unknown_host_nothing_is_translated() {
        for map in [
            Keymap::between(MAC, Some(WIN), false),
            Keymap::between(MAC, None, true),
            Keymap::between(MAC, Some(DeskOs::Other), true),
        ] {
            let mut t = Typist::with(MAC, map);
            t.press(K::MetaLeft).tap(K::A).release(K::MetaLeft);
            assert_eq!(t.sent(), "+Cmd +A -A -Cmd");
        }
    }

    #[test]
    fn a_paste_is_whole_and_leaves_nothing_down_while_it_waits() {
        let mut t = Typist::new(MAC, WIN);
        t.press(K::MetaLeft);
        t.keys.pasted("hello", &mut t.out);
        assert_eq!(
            t.sent(),
            "+Ctrl -Ctrl paste(Some(\"hello\"): +Ctrl +V -V -Ctrl)"
        );
        t.release(K::V);
        assert_eq!(t.sent(), "", "the key coming up is not a second paste");
        t.tap(K::A).release(K::MetaLeft);
        assert_eq!(t.sent(), "+Ctrl +A -A -Ctrl", "Command was still held");
    }

    #[test]
    fn a_paste_the_window_said_nothing_about_is_noticed_when_the_key_comes_up() {
        // A picture on the clipboard: egui finds no text and reports nothing.
        for lifted_first in [false, true] {
            let mut t = Typist::new(MAC, WIN);
            t.press(K::MetaLeft);
            if lifted_first {
                t.release(K::MetaLeft).release(K::V);
            } else {
                t.release(K::V);
            }
            assert!(
                t.sent().ends_with("paste(None: +Ctrl +V -V -Ctrl)"),
                "command up first: {lifted_first}"
            );
        }
    }

    #[test]
    fn typing_under_an_arabic_layout_never_looks_like_a_paste() {
        let mut t = Typist::new(MAC, WIN);
        t.press(K::MetaLeft).tap(K::C).release(K::MetaLeft);
        t.sent();
        // The V key types this letter, so no key goes to the host for it.
        t.press_typing(K::V, Some("\u{631}")).release(K::V);
        assert_eq!(t.sent(), "\"\u{631}\"");
    }

    #[test]
    fn shift_insert_pastes_without_shift_and_keeps_shift_for_what_follows() {
        for (there, paste) in [(WIN, "+Ctrl +V -V -Ctrl"), (MAC, "+Cmd +V -V -Cmd")] {
            let mut t = Typist::new(WIN, there);
            t.press(K::ShiftLeft);
            t.keys.pasted("x", &mut t.out);
            assert_eq!(
                t.sent(),
                format!("+Shift -Shift paste(Some(\"x\"): {paste})")
            );
            t.release(K::Insert).tap(K::A).release(K::ShiftLeft);
            assert_eq!(t.sent(), "+Shift +A -A -Shift");
        }
    }

    #[test]
    fn pasting_without_formatting_keeps_its_shift() {
        let mut t = Typist::new(WIN, WIN);
        t.press(K::ControlLeft).press(K::ShiftLeft);
        t.sent();
        t.keys.pasted("x", &mut t.out);
        assert_eq!(
            t.sent(),
            "-Ctrl -Shift paste(Some(\"x\"): +Ctrl +Shift +V -V -Ctrl -Shift)"
        );
    }

    #[test]
    fn a_held_key_repeats_on_hosts_that_do_not_do_it_themselves() {
        for (there, sent) in [
            (WIN, "+Backspace +Backspace +Backspace -Backspace"),
            (MAC, "+Backspace +Backspace +Backspace -Backspace"),
            (LINUX, "+Backspace -Backspace"),
        ] {
            let mut t = Typist::new(there, there);
            t.press(K::Backspace)
                .press(K::Backspace)
                .press(K::Backspace)
                .release(K::Backspace);
            assert_eq!(t.sent(), sent, "{there:?}");
        }
        let mut t = Typist::new(WIN, WIN);
        t.press(K::A).press(K::A).release(K::A);
        assert_eq!(t.sent(), "+A +A -A", "and its text does not go as well");
        t.press_typing(K::A, Some("\u{634}"))
            .press_typing(K::A, Some("\u{634}"));
        assert_eq!(t.sent(), "\"\u{634}\" \"\u{634}\"");
    }

    #[test]
    fn a_key_held_all_through_the_other_persons_turn_does_not_go_on_after_it() {
        let mut t = Typist::new(WIN, WIN);
        t.press(K::Backspace).press(K::Backspace);
        assert_eq!(t.sent(), "+Backspace +Backspace");
        t.keys.hold_back(true);
        t.press(K::Backspace);
        // One that travels as text is no different.
        t.press_typing(K::A, Some("\u{634}"));
        t.sent();
        t.keys.hold_back(false);
        t.press(K::Backspace)
            .press_typing(K::A, Some("\u{634}"))
            .release(K::Backspace)
            .release(K::A);
        assert_eq!(t.sent(), "", "let go of there when they began");
        t.tap(K::Backspace);
        assert_eq!(t.sent(), "+Backspace -Backspace", "pressed anew");
    }

    #[test]
    fn a_modifier_held_all_through_it_goes_down_there_again_with_the_next_key() {
        let mut t = Typist::new(MAC, WIN);
        t.press(K::MetaLeft);
        assert_eq!(t.sent(), "+Ctrl");
        t.keys.hold_back(true);
        t.press(K::ShiftLeft);
        t.sent();
        t.keys.hold_back(false);
        t.tap(K::A);
        assert_eq!(t.sent(), "+Ctrl +Shift +A -A");
        t.release(K::ShiftLeft).release(K::MetaLeft);
        assert_eq!(t.sent(), "-Shift -Ctrl");
        // And one that was let go of meanwhile is not.
        t.press(K::MetaLeft);
        t.keys.hold_back(true);
        t.release(K::MetaLeft);
        t.keys.hold_back(false);
        t.sent();
        t.tap(K::W);
        assert_eq!(t.sent(), "+W -W");
    }

    #[test]
    fn a_capital_from_caps_lock_travels_as_the_letter_it_is() {
        let mut t = Typist::new(MAC, WIN);
        t.press_typing(K::A, Some("A")).release(K::A);
        assert_eq!(t.sent(), "\"A\"", "Caps Lock is on here and not there");
        t.press(K::ShiftLeft).tap(K::A).release(K::ShiftLeft);
        assert_eq!(t.sent(), "+Shift +A -A -Shift");
    }

    #[test]
    fn a_modifier_pressed_before_the_window_had_the_keyboard_still_counts() {
        let mut t = Typist::new(MAC, WIN);
        t.down.push(K::ShiftLeft);
        t.tap(K::ArrowRight);
        assert_eq!(t.sent(), "+Shift +ArrowRight -ArrowRight");
        // And let go of while another program had it.
        t.down.clear();
        t.tap(K::ArrowRight);
        assert_eq!(t.sent(), "-Shift +ArrowRight -ArrowRight");
    }

    #[test]
    fn changing_the_rules_with_keys_down_lifts_them_and_loses_none() {
        // The host says what it runs while Command is already held, or the
        // setting is switched while a key is.
        let mut t = Typist::with(MAC, Keymap::between(MAC, None, true));
        t.press(K::MetaLeft).press(K::A);
        assert_eq!(t.sent(), "+Cmd +A");
        let matched = Keymap::between(MAC, Some(WIN), true);
        t.keys.set_map(matched, &mut t.out);
        t.keys.set_map(matched, &mut t.out);
        assert_eq!(t.sent(), "release-all", "said once");
        t.release(K::A);
        assert_eq!(t.sent(), "", "already up there");
        t.tap(K::Z).release(K::MetaLeft);
        assert_eq!(t.sent(), "+Ctrl +Z -Z -Ctrl");
    }

    /// Any order of presses, releases, clicks, pastes, lost focus and changes
    /// of rules: once nothing is down here, nothing is down there.
    #[test]
    fn nothing_is_ever_left_down_on_the_host() {
        const KEYS: &[KeyCode] = &[
            K::ShiftLeft,
            K::ControlLeft,
            K::ControlRight,
            K::AltLeft,
            K::AltRight,
            K::MetaLeft,
            K::MetaRight,
            K::A,
            K::C,
            K::V,
            K::Home,
            K::ArrowLeft,
            K::Tab,
            K::Backspace,
        ];
        let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
        let mut next = |below: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            usize::try_from(seed % below as u64).unwrap_or_default()
        };
        let systems = [MAC, WIN, LINUX];
        for _ in 0..3000 {
            let here = systems[next(3)];
            let there = systems[next(3)];
            let mut t = Typist::new(here, there);
            let mut all = Vec::new();
            for _ in 0..24 {
                let key = KEYS[next(KEYS.len())];
                match next(12) {
                    0 => {
                        t.click();
                    }
                    1 => t.keys.pasted("x", &mut t.out),
                    2 => t.keys.text("\u{634}", &mut t.out),
                    3 => {
                        t.keys.forget();
                        t.out.push(Sent::Input(InputEvent::ReleaseAll));
                    }
                    4 => {
                        let map = Keymap::between(here, Some(there), next(2) == 0);
                        t.keys.set_map(map, &mut t.out);
                    }
                    _ if t.down.contains(&key) => {
                        t.release(key);
                    }
                    _ => {
                        t.press(key);
                    }
                }
            }
            for key in t.down.clone() {
                t.release(key);
            }
            all.append(&mut t.out);
            assert_eq!(left_down(&all), [], "{here:?} to {there:?}: {all:?}");
            assert!(!t.keys.holding());
        }
    }
}
