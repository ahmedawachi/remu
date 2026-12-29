//! Getting back into a session that ended without anyone ending it.
//!
//! One [`Redial`] lives in the engine for as long as the app runs. It is told
//! what happens to the desk this one is controlling and answers what to do
//! next and what to show. It touches no socket and reads no clock of its own,
//! so every path through it can be tested.
//!
//! Only a host that said it let this session in without asking anyone is
//! called again by itself. Calling an attended desk over and over would put
//! the same question in front of its user every few seconds; there the user
//! here is offered a button instead.
//!
//! The password that opened the session is kept for this, in memory only, and
//! overwritten as soon as it cannot be needed: when either side ends the
//! session, when the user moves on, and [`WINDOW`] after the session was lost
//! at the latest.

use std::time::{Duration, Instant};

use remu_proto::{PeerId, RejectReason};
use zeroize::{Zeroize, Zeroizing};

/// Pauses before each automatic attempt. Long enough together for the other
/// computer to restart, and short at first for a connection that only blinked.
const PAUSES: [Duration; 7] = [
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(8),
    Duration::from_secs(16),
    Duration::from_secs(30),
    Duration::from_secs(60),
    Duration::from_secs(60),
];

/// How many times an unattended desk is called before giving up.
pub const ATTEMPTS: u32 = PAUSES.len() as u32;

/// How long after a session is lost its password is still kept.
pub const WINDOW: Duration = Duration::from_secs(10 * 60);

/// How long one attempt may go without an answer.
const ANSWER: Duration = Duration::from_secs(30);

/// How long a session has to last for a later loss to be a new one. Anything
/// shorter carries on counting, or a desk that drops every session a second
/// in would be called forever.
const STEADY: Duration = Duration::from_secs(30);

/// How long to wait again when this desk could not call: its own link to the
/// relay is down, or it is answering someone.
const NOT_NOW: Duration = Duration::from_secs(1);

/// Where getting back stands, for the screen a lost session leaves behind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reconnect {
    /// Up to the user.
    Offered {
        /// What came of the last attempt, if there was one.
        note: Option<String>,
        /// The password that got in last time is no longer kept.
        password_gone: bool,
    },
    /// The next automatic attempt is made at `until`.
    Waiting {
        attempt: u32,
        until: Instant,
    },
    Calling,
}

/// What the engine should do about it now.
#[derive(PartialEq, Eq)]
pub enum Step {
    Nothing,
    /// Call this desk.
    Call(PeerId, Zeroizing<String>),
    /// The attempt under way got no answer. Give it up, and show this.
    HangUp(Reconnect),
    /// Only what is shown changed.
    Show(Reconnect),
}

// By hand, to leave the password out.
impl std::fmt::Debug for Step {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Step::Nothing => write!(f, "Nothing"),
            Step::Call(peer, _) => write!(f, "Call({peer})"),
            Step::HangUp(shown) => write!(f, "HangUp({shown:?})"),
            Step::Show(shown) => write!(f, "Show({shown:?})"),
        }
    }
}

#[derive(Debug)]
enum Phase {
    /// The user's own first call, not answered with a session yet.
    First,
    Up {
        since: Instant,
    },
    Offered,
    Waiting {
        until: Instant,
    },
    Calling {
        automatic: bool,
        deadline: Instant,
        /// The offer is out, so the host may be showing it to someone.
        offered: bool,
        answered: bool,
    },
}

struct Kept {
    peer: PeerId,
    password: Zeroizing<String>,
    /// A password was given at all.
    with_password: bool,
    /// The host said it lets sessions in without asking.
    unattended: bool,
    /// Automatic attempts made since the session was last steady.
    attempts: u32,
    lost_at: Option<Instant>,
    phase: Phase,
}

impl Kept {
    fn expires(&self) -> Option<Instant> {
        self.lost_at.map(|at| at + WINDOW)
    }

    fn offer(&mut self, note: Option<String>) -> Reconnect {
        self.phase = Phase::Offered;
        Reconnect::Offered {
            note,
            password_gone: self.with_password && self.password.is_empty(),
        }
    }

    /// Plans the next automatic attempt, or gives up and wipes the password.
    fn plan(&mut self, now: Instant, why: &str) -> Reconnect {
        let expired = self.expires().is_some_and(|at| now >= at);
        match PAUSES.get(self.attempts as usize) {
            Some(pause) if !expired => {
                let until = now + *pause;
                self.phase = Phase::Waiting { until };
                Reconnect::Waiting {
                    attempt: self.attempts + 1,
                    until,
                }
            }
            _ => {
                self.password.zeroize();
                let tries = self.attempts;
                self.offer(Some(format!("Gave up after {tries} attempts. {why}")))
            }
        }
    }
}

/// The desk this one last controlled, and how to get back to it.
#[derive(Default)]
pub struct Redial(Option<Kept>);

// By hand, to leave the password out.
impl std::fmt::Debug for Redial {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.0 {
            Some(kept) => write!(f, "Redial({}, {:?})", kept.peer, kept.phase),
            None => write!(f, "Redial(None)"),
        }
    }
}

impl Redial {
    /// The user is calling a desk. Whatever was kept for another is dropped.
    pub fn first_call(&mut self, peer: PeerId, password: &str) {
        self.0 = Some(Kept {
            peer,
            password: Zeroizing::new(password.to_owned()),
            with_password: !password.is_empty(),
            unattended: false,
            attempts: 0,
            lost_at: None,
            phase: Phase::First,
        });
    }

    /// Nothing is kept any more; the password is overwritten.
    pub fn forget(&mut self) {
        self.0 = None;
    }

    /// Whether an attempt to get back is under way.
    pub fn calling(&self) -> bool {
        matches!(
            self.0,
            Some(Kept {
                phase: Phase::Calling { .. },
                ..
            })
        )
    }

    /// The offer went out.
    pub fn offered(&mut self) {
        if let Some(Phase::Calling { offered, .. }) = self.0.as_mut().map(|k| &mut k.phase) {
            *offered = true;
        }
    }

    /// The host answered it.
    pub fn answered(&mut self) {
        if let Some(Phase::Calling { answered, .. }) = self.0.as_mut().map(|k| &mut k.phase) {
            *answered = true;
        }
    }

    /// The session is up.
    pub fn up(&mut self, now: Instant) {
        if let Some(kept) = self.0.as_mut() {
            kept.phase = Phase::Up { since: now };
            kept.lost_at = None;
        }
    }

    /// What the host said about how it let this session in.
    pub fn host_said(&mut self, unattended: bool) {
        if let Some(kept) = self.0.as_mut() {
            kept.unattended = unattended;
        }
    }

    /// The session, or an attempt to get it back, ended without anyone ending
    /// it. `None` when there is nothing to get back to: the first call never
    /// became a session.
    pub fn lost(&mut self, now: Instant, why: &str) -> Option<Reconnect> {
        let kept = self.0.as_mut()?;
        match kept.phase {
            Phase::First => {
                self.0 = None;
                None
            }
            Phase::Up { since } => {
                if now.saturating_duration_since(since) >= STEADY {
                    kept.attempts = 0;
                }
                kept.lost_at = Some(now);
                Some(if kept.unattended {
                    kept.plan(now, why)
                } else {
                    kept.offer(None)
                })
            }
            Phase::Calling {
                automatic: true, ..
            } => Some(kept.plan(now, why)),
            Phase::Calling { .. } | Phase::Offered | Phase::Waiting { .. } => {
                Some(kept.offer(Some(why.to_owned())))
            }
        }
    }

    /// The attempt under way was refused. `None` when there is none.
    pub fn refused(&mut self, now: Instant, reason: RejectReason, why: &str) -> Option<Reconnect> {
        if !self.calling() {
            return None;
        }
        // Somebody's decision, or an answer that will not change by asking
        // again. Anything else may be over in a moment: a host that has not
        // noticed yet that the last session is dead says it is busy.
        let final_answer = matches!(
            reason,
            RejectReason::Declined
                | RejectReason::BadPassword
                | RejectReason::Cancelled
                | RejectReason::ProtocolMismatch
        );
        if !final_answer {
            return self.lost(now, why);
        }
        let kept = self.0.as_mut()?;
        if reason == RejectReason::BadPassword {
            kept.password.zeroize();
            // Even if none was given: it takes one now.
            kept.with_password = true;
        }
        Some(kept.offer(Some(why.to_owned())))
    }

    /// The user asked to try now.
    pub fn now(&mut self, now: Instant) -> Step {
        match self.0.as_mut() {
            Some(kept) if matches!(kept.phase, Phase::Offered | Phase::Waiting { .. }) => {
                Self::call(kept, now, false)
            }
            _ => Step::Nothing,
        }
    }

    /// The user asked for no more automatic attempts. The password stays, for
    /// the button that is still on the screen, until [`WINDOW`] is over.
    pub fn stop(&mut self) -> Option<Reconnect> {
        let kept = self.0.as_mut()?;
        matches!(kept.phase, Phase::Waiting { .. } | Phase::Calling { .. })
            .then(|| kept.offer(None))
    }

    /// When [`tick`](Self::tick) next has something to do.
    pub fn wake(&self) -> Option<Instant> {
        let kept = self.0.as_ref()?;
        let wipe = kept.expires().filter(|_| !kept.password.is_empty());
        match kept.phase {
            Phase::First | Phase::Up { .. } => None,
            Phase::Offered => wipe,
            Phase::Waiting { until } => Some(until),
            Phase::Calling {
                automatic,
                deadline,
                offered,
                ..
            } => (automatic || !offered).then_some(deadline),
        }
    }

    /// Does what is due. `can_call` is whether this desk could place a call
    /// now.
    pub fn tick(&mut self, now: Instant, can_call: bool) -> Step {
        if self.wake().is_none_or(|at| now < at) {
            return Step::Nothing;
        }
        let Some(kept) = self.0.as_mut() else {
            return Step::Nothing;
        };
        match kept.phase {
            Phase::First | Phase::Up { .. } => Step::Nothing,
            Phase::Offered => {
                kept.password.zeroize();
                Step::Show(kept.offer(None))
            }
            Phase::Waiting { .. } if can_call => Self::call(kept, now, true),
            Phase::Waiting { .. } => {
                // Not counted: nothing was tried.
                if kept.expires().is_some_and(|at| now >= at) {
                    kept.password.zeroize();
                    let note = "Gave up: this computer could not reach the server.";
                    return Step::Show(kept.offer(Some(note.to_owned())));
                }
                kept.phase = Phase::Waiting {
                    until: now + NOT_NOW,
                };
                Step::Nothing
            }
            Phase::Calling {
                automatic: true,
                offered: true,
                answered: false,
                ..
            } => Step::HangUp(
                kept.offer(Some(
                    "The other desk did not answer. It may be asking someone there to let you in."
                        .to_owned(),
                )),
            ),
            Phase::Calling { automatic, .. } => {
                let why = "The other desk did not answer.";
                Step::HangUp(if automatic {
                    kept.plan(now, why)
                } else {
                    kept.offer(Some(why.to_owned()))
                })
            }
        }
    }

    fn call(kept: &mut Kept, now: Instant, automatic: bool) -> Step {
        if automatic {
            kept.attempts += 1;
        }
        kept.phase = Phase::Calling {
            automatic,
            deadline: now + ANSWER,
            offered: false,
            answered: false,
        };
        Step::Call(kept.peer, kept.password.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &str = "correct horse";

    fn desk() -> PeerId {
        PeerId::new(222_222_222).unwrap()
    }

    /// A session that has been up for a while, and the time it is lost at.
    fn session(unattended: bool) -> (Redial, Instant) {
        let start = Instant::now();
        let mut redial = Redial::default();
        redial.first_call(desk(), SECRET);
        redial.up(start);
        redial.host_said(unattended);
        (redial, start + Duration::from_secs(600))
    }

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    fn password(redial: &Redial) -> &str {
        redial.0.as_ref().map_or("", |k| k.password.as_str())
    }

    #[test]
    fn an_unattended_desk_is_called_again_with_growing_pauses_and_then_given_up() {
        let (mut redial, mut now) = session(true);
        let mut shown = redial.lost(now, "It went away.");
        let mut pauses = Vec::new();
        for n in 1..=ATTEMPTS {
            let Some(Reconnect::Waiting { attempt, until }) = shown else {
                panic!("attempt {n}: {shown:?}");
            };
            assert_eq!(attempt, n);
            assert_eq!(redial.wake(), Some(until));
            assert_eq!(redial.tick(until - secs(1), true), Step::Nothing);
            pauses.push(until - now);
            now = until;
            let Step::Call(peer, given) = redial.tick(now, true) else {
                panic!("attempt {n} was not made");
            };
            assert_eq!((peer, given.as_str()), (desk(), SECRET));
            shown = redial.refused(now, RejectReason::PeerOffline, "It is offline.");
        }
        assert!(pauses.windows(2).all(|p| p[0] <= p[1]), "{pauses:?}");
        let Some(Reconnect::Offered {
            note: Some(note),
            password_gone: true,
        }) = shown
        else {
            panic!("{shown:?}");
        };
        assert!(note.contains("Gave up after 7 attempts"), "{note}");
        assert_eq!(password(&redial), "", "wiped once it is over");
        assert_eq!(redial.wake(), None, "and nothing more is planned");
    }

    #[test]
    fn a_desk_with_someone_at_it_is_only_called_when_the_user_asks() {
        let (mut redial, now) = session(false);
        assert_eq!(
            redial.lost(now, "It went away."),
            Some(Reconnect::Offered {
                note: None,
                password_gone: false
            })
        );
        assert_eq!(redial.tick(now + secs(60), true), Step::Nothing);
        assert!(matches!(redial.now(now + secs(61)), Step::Call(..)));
        redial.offered();
        // Whoever is there may take as long as they like.
        assert_eq!(redial.tick(now + secs(500), true), Step::Nothing);
        assert_eq!(
            redial.refused(now + secs(501), RejectReason::Declined, "Declined."),
            Some(Reconnect::Offered {
                note: Some("Declined.".into()),
                password_gone: false
            })
        );
    }

    #[test]
    fn ending_a_session_on_purpose_leaves_nothing_to_go_back_to() {
        let (mut redial, now) = session(true);
        redial.forget();
        assert_eq!(redial.lost(now, "closed"), None);
        assert_eq!(redial.wake(), None);
        assert_eq!(redial.now(now), Step::Nothing);
    }

    #[test]
    fn a_first_call_that_never_became_a_session_is_not_repeated() {
        let mut redial = Redial::default();
        redial.first_call(desk(), SECRET);
        assert_eq!(
            redial.refused(Instant::now(), RejectReason::PeerOffline, "offline"),
            None
        );
        assert_eq!(redial.lost(Instant::now(), "failed"), None);
        assert_eq!(redial.wake(), None);
    }

    #[test]
    fn an_answer_that_will_not_change_stops_the_calls() {
        for (reason, gone) in [
            (RejectReason::Declined, false),
            (RejectReason::BadPassword, true),
            (RejectReason::Cancelled, false),
            (RejectReason::ProtocolMismatch, false),
        ] {
            let (mut redial, now) = session(true);
            redial.lost(now, "gone");
            redial.tick(now + secs(2), true);
            let shown = redial.refused(now + secs(3), reason, "No.");
            assert_eq!(
                shown,
                Some(Reconnect::Offered {
                    note: Some("No.".into()),
                    password_gone: gone
                }),
                "{reason:?}"
            );
            assert_eq!(redial.tick(now + secs(300), true), Step::Nothing);
        }
    }

    #[test]
    fn a_desk_that_starts_asking_a_person_is_not_asked_again() {
        let (mut redial, now) = session(true);
        redial.lost(now, "gone");
        redial.tick(now + secs(2), true);
        redial.offered();
        let step = redial.tick(now + secs(40), true);
        assert!(
            matches!(step, Step::HangUp(Reconnect::Offered { .. })),
            "{step:?}"
        );
    }

    #[test]
    fn an_attempt_that_gets_nowhere_is_given_up_and_the_next_one_planned() {
        let (mut redial, now) = session(true);
        redial.lost(now, "gone");
        redial.tick(now + secs(2), true);
        let step = redial.tick(now + secs(32), true);
        assert!(
            matches!(step, Step::HangUp(Reconnect::Waiting { attempt: 2, .. })),
            "{step:?}"
        );
    }

    #[test]
    fn having_no_link_to_the_relay_uses_up_no_attempts_but_ends_in_time() {
        let (mut redial, now) = session(true);
        redial.lost(now, "gone");
        for s in 2..300 {
            assert_eq!(redial.tick(now + secs(s), false), Step::Nothing);
        }
        let mut late = redial;
        assert!(matches!(late.tick(now + secs(301), true), Step::Call(..)));
        assert_eq!(late.0.as_ref().map(|k| k.attempts), Some(1));

        let (mut redial, now) = session(true);
        redial.lost(now, "gone");
        let step = redial.tick(now + WINDOW + secs(1), false);
        assert!(
            matches!(
                step,
                Step::Show(Reconnect::Offered {
                    password_gone: true,
                    ..
                })
            ),
            "{step:?}"
        );
        assert_eq!(password(&redial), "");
    }

    #[test]
    fn the_password_is_wiped_when_the_offer_is_left_on_the_screen() {
        let (mut redial, now) = session(false);
        redial.lost(now, "gone");
        assert_eq!(password(&redial), SECRET);
        assert_eq!(redial.wake(), Some(now + WINDOW));
        assert_eq!(
            redial.tick(now + WINDOW, true),
            Step::Show(Reconnect::Offered {
                note: None,
                password_gone: true
            })
        );
        assert_eq!(password(&redial), "");
        assert_eq!(redial.wake(), None);
    }

    #[test]
    fn a_session_that_keeps_dropping_does_not_start_the_count_again() {
        let (mut redial, mut now) = session(true);
        redial.lost(now, "gone");
        for n in 1..=ATTEMPTS {
            now = redial.wake().expect("an attempt is planned");
            assert!(matches!(redial.tick(now, true), Step::Call(..)), "{n}");
            redial.up(now);
            now += secs(1);
            redial.lost(now, "gone");
        }
        assert!(matches!(
            redial.0.as_ref().map(|k| &k.phase),
            Some(Phase::Offered)
        ));

        // One that lasted is a new loss, with every attempt ahead of it.
        let (mut redial, now) = session(true);
        redial.lost(now, "gone");
        redial.tick(now + secs(2), true);
        redial.up(now + secs(3));
        assert!(matches!(
            redial.lost(now + secs(60), "gone"),
            Some(Reconnect::Waiting { attempt: 1, .. })
        ));
    }

    #[test]
    fn stopping_ends_the_attempts_and_keeps_the_button_working() {
        let (mut redial, now) = session(true);
        redial.lost(now, "gone");
        assert!(matches!(redial.stop(), Some(Reconnect::Offered { .. })));
        assert_eq!(redial.tick(now + secs(5), true), Step::Nothing);
        assert_eq!(
            redial.now(now + secs(6)),
            Step::Call(desk(), Zeroizing::new(SECRET.into()))
        );
    }

    #[test]
    fn printing_it_never_shows_the_password() {
        let (mut redial, now) = session(true);
        assert!(!format!("{redial:?}").contains(SECRET));
        redial.lost(now, "gone");
        let step = redial.now(now);
        assert!(matches!(step, Step::Call(..)));
        assert!(!format!("{step:?}").contains(SECRET));
    }
}
