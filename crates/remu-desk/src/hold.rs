//! Why nothing pressed or typed here reaches the other desk, in words.
//!
//! Several things can be behind it, some of them this user's own doing and
//! some not, and the picture looks the same in every case. So they are told
//! apart in one place, and everything that stops forwarding, greys out a
//! button or writes a warning asks it.

use remu_proto::{InputDevice, WatchOnly};

use crate::state::SessionUi;

/// The one that applies, the most lasting first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hold {
    /// The other desk has the mouse and keyboard switched off.
    NotAllowed,
    /// This user turned on View only.
    Watching,
    /// A switch to another display is under way: a click would land on
    /// whichever screen won the race.
    Switching,
    /// The display shown cannot be controlled, and what the other desk says
    /// about it. One from before the reasons existed says nothing.
    Unplaceable(Option<WatchOnly>),
    /// The person at the other desk is using it, and goes first.
    PersonThere(InputDevice),
}

impl Hold {
    /// What is holding `session`'s input back now, if anything.
    pub fn of(session: &SessionUi) -> Option<Self> {
        if !session.permissions.input {
            return Some(Self::NotAllowed);
        }
        if session.view_only {
            return Some(Self::Watching);
        }
        if session.switching() {
            return Some(Self::Switching);
        }
        let shown = session.active_display_info();
        if let Some(display) = shown.filter(|display| !display.accepts_input) {
            return Some(Self::Unplaceable(display.input_block));
        }
        session.held_by_person.map(Self::PersonThere)
    }

    /// A few words, for the handle that is there when the toolbar is not.
    pub fn short(self) -> &'static str {
        match self {
            Self::NotAllowed => "They don't allow control",
            Self::Watching => "View only",
            Self::Switching => "Switching display",
            // Not "View only": that is a button here, and pressing it would
            // change nothing.
            Self::Unplaceable(_) => "This screen can only be watched",
            Self::PersonThere(InputDevice::Mouse) => "The person there is using the mouse",
            Self::PersonThere(InputDevice::Keyboard) => "The person there is typing",
            Self::PersonThere(InputDevice::Other) => "The person there is using the computer",
        }
    }

    /// The whole of it, for a button that will not work and for the line under
    /// the toolbar.
    pub fn sentence(self) -> &'static str {
        match self {
            Self::NotAllowed => "The other desk does not allow keyboard and mouse",
            Self::Watching => "View only is on",
            Self::Switching => "Waiting for the other desk to switch displays",
            Self::Unplaceable(why) => match why {
                // A Remu that knows of the reasons always gives one.
                None => {
                    "This screen can only be watched: update Remu on that computer to control it"
                }
                Some(WatchOnly::PlaceUnknown) => {
                    "This screen can only be watched: that computer can't say where it is"
                }
                Some(WatchOnly::TwoAlike) => {
                    "This screen can only be watched: another one there is the same size, \
                     and that computer can't tell them apart"
                }
                Some(WatchOnly::NotAScreen) => {
                    "This can only be watched: it is one window there, not a whole screen"
                }
                Some(WatchOnly::Other) => {
                    "This screen can only be watched: that computer can't put the mouse on it"
                }
            },
            // It passes by itself in a moment, so there is no more to say.
            Self::PersonThere(_) => self.short(),
        }
    }

    /// Whether the user has no way of knowing it unless told: it is not
    /// something they did, and no button here shows it.
    pub fn needs_saying(self) -> bool {
        matches!(self, Self::Unplaceable(_) | Self::PersonThere(_))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::PendingSwitch;
    use remu_proto::{DisplayInfo, PeerId};

    fn session(accepts_input: bool, input_block: Option<WatchOnly>) -> SessionUi {
        let mut session = SessionUi::new(PeerId::new(123_456_789).unwrap(), true);
        session.apply_display_list(
            vec![DisplayInfo {
                id: "display:2".into(),
                name: "HP E24".into(),
                width: 1920,
                height: 1080,
                primary: false,
                accepts_input,
                input_block,
                bounds: None,
            }],
            "display:2".into(),
        );
        session
    }

    #[test]
    fn a_screen_that_takes_input_holds_nothing_back() {
        assert_eq!(Hold::of(&session(true, None)), None);
        // Whatever else it says about it.
        assert_eq!(
            Hold::of(&session(true, Some(WatchOnly::PlaceUnknown))),
            None
        );
    }

    #[test]
    fn a_screen_that_cannot_be_controlled_is_never_called_view_only() {
        let whys = [
            None,
            Some(WatchOnly::PlaceUnknown),
            Some(WatchOnly::TwoAlike),
            Some(WatchOnly::NotAScreen),
            Some(WatchOnly::Other),
        ];
        let mut said = std::collections::HashSet::new();
        for why in whys {
            let hold = Hold::of(&session(false, why)).expect("held");
            assert_eq!(hold, Hold::Unplaceable(why));
            assert!(hold.needs_saying());
            for text in [hold.short(), hold.sentence()] {
                assert!(!text.to_lowercase().contains("view only"), "{text}");
            }
            assert!(said.insert(hold.sentence()), "{why:?} says why");
        }
        // The switch the user turns on keeps its own words.
        assert_eq!(Hold::Watching.short(), "View only");
        assert!(!Hold::Watching.needs_saying());
    }

    #[test]
    fn a_person_at_the_other_desk_is_said_to_do_what_they_do() {
        let mut s = session(true, None);
        s.held_by_person = Some(InputDevice::Mouse);
        let hold = Hold::of(&s).expect("held");
        assert_eq!(hold.short(), "The person there is using the mouse");
        assert!(hold.needs_saying());
        s.held_by_person = Some(InputDevice::Keyboard);
        assert_eq!(
            Hold::of(&s).map(Hold::short),
            Some("The person there is typing")
        );
        s.held_by_person = None;
        assert_eq!(Hold::of(&s), None);
    }

    #[test]
    fn what_lasts_longest_is_what_is_said() {
        let mut s = session(false, Some(WatchOnly::TwoAlike));
        s.held_by_person = Some(InputDevice::Mouse);
        assert_eq!(
            Hold::of(&s),
            Some(Hold::Unplaceable(Some(WatchOnly::TwoAlike))),
            "true whoever is using what"
        );
        s.pending_display = Some(PendingSwitch {
            display_id: "display:1".into(),
            since: std::time::Instant::now(),
        });
        assert_eq!(Hold::of(&s), Some(Hold::Switching));
        s.view_only = true;
        assert_eq!(Hold::of(&s), Some(Hold::Watching));
        s.permissions.input = false;
        assert_eq!(Hold::of(&s), Some(Hold::NotAllowed));
    }
}
