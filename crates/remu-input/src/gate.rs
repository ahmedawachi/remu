//! What of the controller's input goes through, before, during and after a
//! pause.
//!
//! While the person here has the mouse and keyboard, nothing does, and nothing
//! is kept for later. The delicate part is afterwards. Everything the
//! controller held down was let go when the pause began, but on the
//! controller's side a finger may still be on the key. So a release is only
//! passed on for something that is down, and a shortcut whose modifier was
//! pressed before the pause does not go through without it: `Ctrl` let go in
//! the pause and `W` pressed after it is not a wish to type a `w`.

use remu_proto::{InputEvent, KeyCode, KeyModifiers, MouseButton};

/// Follows the controller's keys and buttons, and says which events count.
#[derive(Debug, Default)]
pub struct Gate {
    closed: bool,
    keys: Vec<KeyCode>,
    buttons: Vec<MouseButton>,
    /// Modifiers the controller may be holding since before the gate opened,
    /// which are not down here. Each is settled by the first event that says
    /// where it stands.
    unsure: KeyModifiers,
}

impl Gate {
    pub fn new() -> Self {
        Self::default()
    }

    /// Lets nothing through from here on. The caller lets go of what is held.
    pub fn close(&mut self) {
        self.closed = true;
        self.keys.clear();
        self.buttons.clear();
    }

    /// Lets the controller go on, from nothing held.
    pub fn open(&mut self) {
        self.closed = false;
        self.unsure = KeyModifiers {
            shift: true,
            ctrl: true,
            alt: true,
            meta: true,
        };
    }

    /// Whether `event` is to be injected.
    pub fn admits(&mut self, event: &InputEvent) -> bool {
        if let InputEvent::ReleaseAll = event {
            // Always safe, and what a controller sends when it has lost track.
            self.keys.clear();
            self.buttons.clear();
            return true;
        }
        if self.closed {
            return false;
        }
        match event {
            InputEvent::KeyDown { code, modifiers } => {
                self.settle(*modifiers);
                match modifier(*code) {
                    // Pressed again, so it is down here from now on.
                    Some(kind) => *kind(&mut self.unsure) = false,
                    None if self.half_a_shortcut(*modifiers) => return false,
                    None => {}
                }
                if !self.keys.contains(code) {
                    self.keys.push(*code);
                }
                true
            }
            InputEvent::KeyUp { code, modifiers } => {
                self.settle(*modifiers);
                if let Some(kind) = modifier(*code) {
                    *kind(&mut self.unsure) = false;
                }
                let before = self.keys.len();
                self.keys.retain(|held| held != code);
                self.keys.len() < before
            }
            InputEvent::MouseDown { button, .. } => {
                if !self.buttons.contains(button) {
                    self.buttons.push(*button);
                }
                true
            }
            InputEvent::MouseUp { button, .. } => {
                let before = self.buttons.len();
                self.buttons.retain(|held| held != button);
                self.buttons.len() < before
            }
            InputEvent::MouseMove { .. }
            | InputEvent::MouseClick { .. }
            | InputEvent::Wheel { .. }
            | InputEvent::Text { .. }
            | InputEvent::ReleaseAll => true,
        }
    }

    /// Every key event says which modifiers the controller holds with it. One
    /// it does not hold is no longer in doubt.
    fn settle(&mut self, held: KeyModifiers) {
        self.unsure.shift &= held.shift;
        self.unsure.ctrl &= held.ctrl;
        self.unsure.alt &= held.alt;
        self.unsure.meta &= held.meta;
    }

    /// Whether a key comes with a modifier that is not down here.
    fn half_a_shortcut(&self, held: KeyModifiers) -> bool {
        held.shift && self.unsure.shift
            || held.ctrl && self.unsure.ctrl
            || held.alt && self.unsure.alt
            || held.meta && self.unsure.meta
    }
}

type Field = fn(&mut KeyModifiers) -> &mut bool;

/// Where a modifier key is among the flags, or `None` for any other key.
fn modifier(code: KeyCode) -> Option<Field> {
    match code {
        KeyCode::ShiftLeft | KeyCode::ShiftRight => Some(|m| &mut m.shift),
        KeyCode::ControlLeft | KeyCode::ControlRight => Some(|m| &mut m.ctrl),
        KeyCode::AltLeft | KeyCode::AltRight => Some(|m| &mut m.alt),
        KeyCode::MetaLeft | KeyCode::MetaRight => Some(|m| &mut m.meta),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CTRL: KeyModifiers = KeyModifiers {
        ctrl: true,
        ..KeyModifiers::NONE
    };

    fn down(code: KeyCode, modifiers: KeyModifiers) -> InputEvent {
        InputEvent::KeyDown { code, modifiers }
    }

    fn up(code: KeyCode, modifiers: KeyModifiers) -> InputEvent {
        InputEvent::KeyUp { code, modifiers }
    }

    fn press(button: MouseButton) -> InputEvent {
        InputEvent::MouseDown {
            button,
            x: 0.5,
            y: 0.5,
        }
    }

    fn lift(button: MouseButton) -> InputEvent {
        InputEvent::MouseUp {
            button,
            x: 0.5,
            y: 0.5,
        }
    }

    const MOVE: InputEvent = InputEvent::MouseMove { x: 0.5, y: 0.5 };
    const NONE: KeyModifiers = KeyModifiers::NONE;

    fn admitted(gate: &mut Gate, events: &[InputEvent]) -> Vec<bool> {
        events.iter().map(|event| gate.admits(event)).collect()
    }

    #[test]
    fn an_open_gate_passes_ordinary_work_untouched() {
        let mut gate = Gate::new();
        let work = [
            MOVE,
            press(MouseButton::Left),
            MOVE,
            lift(MouseButton::Left),
            InputEvent::Wheel { dx: 0.0, dy: 1.0 },
            down(KeyCode::ControlLeft, CTRL),
            down(KeyCode::C, CTRL),
            up(KeyCode::C, CTRL),
            up(KeyCode::ControlLeft, NONE),
            InputEvent::Text { value: "é".into() },
            InputEvent::MouseClick {
                button: MouseButton::Right,
                x: 0.1,
                y: 0.1,
                double: false,
            },
            InputEvent::ReleaseAll,
        ];
        assert!(admitted(&mut gate, &work).iter().all(|passed| *passed));
    }

    #[test]
    fn a_closed_gate_passes_nothing_and_keeps_nothing_for_later() {
        let mut gate = Gate::new();
        gate.close();
        let work = [
            MOVE,
            press(MouseButton::Left),
            down(KeyCode::A, NONE),
            up(KeyCode::A, NONE),
            lift(MouseButton::Left),
            InputEvent::Wheel { dx: 0.0, dy: 1.0 },
            InputEvent::Text { value: "x".into() },
        ];
        assert!(!admitted(&mut gate, &work).iter().any(|passed| *passed));
        assert!(
            gate.admits(&InputEvent::ReleaseAll),
            "letting go always goes through"
        );
    }

    #[test]
    fn a_drag_under_way_when_the_pause_began_is_over_when_it_ends() {
        let mut gate = Gate::new();
        assert!(gate.admits(&press(MouseButton::Left)));
        gate.close();
        assert!(!gate.admits(&MOVE));
        gate.open();
        // The finger is still on the button over there. The pointer moves, as
        // pointers do, and the release has nothing to release.
        assert_eq!(
            admitted(&mut gate, &[MOVE, lift(MouseButton::Left)]),
            [true, false]
        );
        // The next press is an ordinary one.
        assert_eq!(
            admitted(
                &mut gate,
                &[press(MouseButton::Left), lift(MouseButton::Left)]
            ),
            [true, true]
        );
    }

    #[test]
    fn a_button_or_key_pressed_in_the_pause_is_not_released_after_it() {
        let mut gate = Gate::new();
        gate.close();
        admitted(
            &mut gate,
            &[press(MouseButton::Right), down(KeyCode::Delete, NONE)],
        );
        gate.open();
        assert_eq!(
            admitted(
                &mut gate,
                &[lift(MouseButton::Right), up(KeyCode::Delete, NONE)]
            ),
            [false, false]
        );
    }

    #[test]
    fn a_shortcut_begun_before_the_pause_is_not_finished_as_a_letter() {
        let mut gate = Gate::new();
        assert!(gate.admits(&down(KeyCode::ControlLeft, CTRL)));
        gate.close();
        gate.open();
        // Still holding Ctrl over there, and now W. Here Ctrl is up.
        assert_eq!(
            admitted(&mut gate, &[down(KeyCode::W, CTRL), up(KeyCode::W, CTRL)]),
            [false, false]
        );
        // Ctrl is let go and pressed again: from here it works.
        assert_eq!(
            admitted(
                &mut gate,
                &[
                    up(KeyCode::ControlLeft, NONE),
                    down(KeyCode::ControlLeft, CTRL),
                    down(KeyCode::W, CTRL),
                    up(KeyCode::W, CTRL),
                    up(KeyCode::ControlLeft, NONE),
                ]
            ),
            [false, true, true, true, true]
        );
    }

    #[test]
    fn a_modifier_pressed_in_the_pause_is_as_missing_as_one_from_before() {
        let mut gate = Gate::new();
        gate.close();
        admitted(&mut gate, &[down(KeyCode::MetaLeft, NONE)]);
        gate.open();
        let meta = KeyModifiers { meta: true, ..NONE };
        assert!(!gate.admits(&down(KeyCode::Q, meta)));
    }

    #[test]
    fn plain_typing_goes_straight_on_after_a_pause() {
        let mut gate = Gate::new();
        gate.close();
        gate.open();
        assert_eq!(
            admitted(
                &mut gate,
                &[
                    down(KeyCode::H, NONE),
                    up(KeyCode::H, NONE),
                    // And that settled every modifier: this Shift is new.
                    down(
                        KeyCode::ShiftLeft,
                        KeyModifiers {
                            shift: true,
                            ..NONE
                        }
                    ),
                    down(
                        KeyCode::I,
                        KeyModifiers {
                            shift: true,
                            ..NONE
                        }
                    ),
                ]
            ),
            [true; 4]
        );
    }

    #[test]
    fn a_peer_that_presses_everything_without_end_fills_nothing() {
        let mut gate = Gate::new();
        for _ in 0..1000 {
            for code in KeyCode::ALL {
                gate.admits(&down(*code, NONE));
            }
            gate.admits(&press(MouseButton::Left));
        }
        assert_eq!(gate.keys.len(), KeyCode::ALL.len());
        assert_eq!(gate.buttons.len(), 1);
    }
}
