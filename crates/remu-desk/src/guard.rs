//! What stands between a stranger and the unattended password.
//!
//! [`PasswordGuard`] counts wrong passwords. [`Challenges`] keeps the nonce of
//! every attempt in flight, so one caller cannot cancel another's.
//!
//! The guard has to slow a guesser down without giving the guesser a way to
//! shut the owner out, and those pull against each other: a single count of
//! wrong passwords is exactly such a way. So desks that have signed in here
//! before are counted each on their own, and only the rest share a budget.
//! A stranger can use up the strangers' budget and nothing else.
//!
//! Who is calling is the relay's word. A relay that lies about it can spend a
//! known desk's tries, which it could also do by not delivering the call; it
//! gets no more guesses than [`LONGEST`] allows.
//!
//! No clock is read here, so every rule is a unit test.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use remu_proto::{auth, PeerId, SessionId};

/// Wrong passwords in a row before a desk has to wait.
const TRIES: u32 = 5;

/// The first wait. It doubles with every further wrong password.
const FIRST_WAIT: Duration = Duration::from_secs(60);

/// The longest a desk ever waits, and so the longest anyone can keep a known
/// desk out by pretending to be it.
const LONGEST: Duration = Duration::from_secs(15 * 60);

/// Wrong passwords older than this no longer count against a desk.
const FORGET: Duration = Duration::from_secs(24 * 3600);

/// Wrong passwords all unknown desks together may try back to back, and how
/// soon each comes back.
const STRANGER_TRIES: f64 = 5.0;
const STRANGER_REFILL: Duration = Duration::from_secs(30);

/// After this many wrong passwords in a row from unknown desks somebody is
/// guessing, and tries come back slower: about 720 a day. No slower, because
/// the owner on a computer never used before waits in this same queue.
const GUESSING: u32 = 20;
const SLOW_REFILL: Duration = Duration::from_secs(120);

/// Quiet for this long, the guessing is over.
const CALM: Duration = Duration::from_secs(3600);

/// The most desks remembered as having signed in.
const MAX_KNOWN: usize = 50;

/// The most unknown desks with a count of their own. Dropping one is safe: the
/// shared budget still holds for it.
const MAX_STRANGERS: usize = 256;

#[derive(Debug, Clone, Copy)]
struct Record {
    wrong: u32,
    last: Instant,
    closed_until: Option<Instant>,
}

/// Limits wrong unattended passwords, per desk and overall.
#[derive(Debug)]
pub struct PasswordGuard {
    /// Desks that have signed in with the password, newest first.
    known: Vec<PeerId>,
    records: HashMap<PeerId, Record>,
    /// Tries left to all unknown desks together, as of `refilled`.
    stranger_tries: f64,
    refilled: Option<Instant>,
    strangers_wrong: u32,
}

impl PasswordGuard {
    pub fn new(known: Vec<PeerId>) -> Self {
        let mut known = known;
        known.truncate(MAX_KNOWN);
        Self {
            known,
            records: HashMap::new(),
            stranger_tries: STRANGER_TRIES,
            refilled: None,
            strangers_wrong: 0,
        }
    }

    pub fn known(&self) -> &[PeerId] {
        &self.known
    }

    /// How long this desk has to wait before a password from it is looked at.
    pub fn wait(&mut self, from: PeerId, now: Instant) -> Option<Duration> {
        let own = self
            .records
            .get(&from)
            .and_then(|record| record.closed_until)
            .map(|until| until.saturating_duration_since(now))
            .filter(|wait| !wait.is_zero());
        if self.known.contains(&from) {
            return own;
        }
        self.refill(now);
        let shared = (self.stranger_tries < 1.0)
            .then(|| self.refill_time().mul_f64(1.0 - self.stranger_tries));
        own.max(shared)
    }

    /// Records a wrong password. Returns how long the desk now has to wait.
    pub fn wrong(&mut self, from: PeerId, now: Instant) -> Option<Duration> {
        let known = self.known.contains(&from);
        if !known {
            self.refill(now);
            self.stranger_tries = (self.stranger_tries - 1.0).max(0.0);
            self.strangers_wrong = self.strangers_wrong.saturating_add(1);
            self.make_room(from);
        }
        let record = self.records.entry(from).or_insert(Record {
            wrong: 0,
            last: now,
            closed_until: None,
        });
        if now.saturating_duration_since(record.last) >= FORGET {
            record.wrong = 0;
        }
        record.wrong = record.wrong.saturating_add(1);
        record.last = now;
        if let Some(over) = record.wrong.checked_sub(TRIES) {
            let wait = FIRST_WAIT
                .saturating_mul(2u32.saturating_pow(over))
                .min(LONGEST);
            record.closed_until = Some(now + wait);
        }
        self.wait(from, now)
    }

    /// Records a right password: from now on this desk is known.
    pub fn right(&mut self, from: PeerId) {
        self.records.remove(&from);
        if !self.known.contains(&from) {
            self.strangers_wrong = 0;
        }
        self.known.retain(|known| *known != from);
        self.known.insert(0, from);
        self.known.truncate(MAX_KNOWN);
    }

    fn refill_time(&self) -> Duration {
        if self.strangers_wrong >= GUESSING {
            SLOW_REFILL
        } else {
            STRANGER_REFILL
        }
    }

    fn refill(&mut self, now: Instant) {
        let since = self
            .refilled
            .map_or(Duration::ZERO, |at| now.saturating_duration_since(at));
        self.refilled = Some(now);
        // At the pace in force while the time passed.
        let back = since.as_secs_f64() / self.refill_time().as_secs_f64();
        self.stranger_tries = (self.stranger_tries + back).min(STRANGER_TRIES);
        let quiet = self
            .records
            .iter()
            .filter(|(peer, _)| !self.known.contains(peer))
            .all(|(_, record)| now.saturating_duration_since(record.last) >= CALM);
        if quiet {
            self.strangers_wrong = 0;
        }
    }

    fn make_room(&mut self, newcomer: PeerId) {
        if self.records.contains_key(&newcomer) || self.records.len() < MAX_STRANGERS + MAX_KNOWN {
            return;
        }
        let oldest = self
            .records
            .iter()
            .filter(|(peer, _)| !self.known.contains(peer))
            .min_by_key(|(_, record)| record.last)
            .map(|(peer, _)| *peer);
        if let Some(oldest) = oldest {
            self.records.remove(&oldest);
        }
    }
}

/// "4 minutes", "30 seconds": a wait as a person would say it, rounded up so
/// that trying again after it works.
pub fn in_words(wait: Duration) -> String {
    let seconds = wait.as_secs() + u64::from(wait.subsec_nanos() > 0);
    let (count, unit) = if seconds > 90 {
        (seconds.div_ceil(60), "minute")
    } else {
        (seconds.max(1), "second")
    };
    let plural = if count == 1 { "" } else { "s" };
    format!("{count} {unit}{plural}")
}

/// How long a challenge waits for its offer. The caller gathers its addresses
/// in between, which can take many seconds behind a slow network.
const CHALLENGE_LIFE: Duration = Duration::from_secs(60);

/// Attempts kept at once. One per calling desk, so filling this takes as many
/// registered desks, inside the second an honest attempt needs.
const MAX_CHALLENGES: usize = 64;

#[derive(Debug)]
struct Challenge {
    from: PeerId,
    session: SessionId,
    nonce: String,
    issued: Instant,
}

/// The nonces handed out and not yet used, one per calling desk.
#[derive(Debug, Default)]
pub struct Challenges(Vec<Challenge>);

impl Challenges {
    pub fn issue(&mut self, from: PeerId, session: SessionId, now: Instant) -> String {
        self.0
            .retain(|c| c.from != from && now.saturating_duration_since(c.issued) < CHALLENGE_LIFE);
        if self.0.len() >= MAX_CHALLENGES {
            self.0.remove(0);
        }
        let nonce = auth::generate_nonce();
        self.0.push(Challenge {
            from,
            session,
            nonce: nonce.clone(),
            issued: now,
        });
        nonce
    }

    /// Takes the nonce this offer answers. Single use: a replayed offer finds
    /// nothing to be checked against.
    pub fn take(&mut self, from: PeerId, session: SessionId, now: Instant) -> Option<String> {
        let at = self
            .0
            .iter()
            .position(|c| c.from == from && c.session == session)?;
        let challenge = self.0.remove(at);
        (now.saturating_duration_since(challenge.issued) < CHALLENGE_LIFE)
            .then_some(challenge.nonce)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: Duration = Duration::from_secs(1);

    fn peer(n: u32) -> PeerId {
        PeerId::new(100_000_000 + n).unwrap()
    }

    fn wrong_times(guard: &mut PasswordGuard, from: PeerId, times: u32, now: Instant) {
        for _ in 0..times {
            guard.wrong(from, now);
        }
    }

    #[test]
    fn five_wrong_passwords_close_the_door_and_each_further_one_doubles_the_wait() {
        let owner = peer(1);
        let mut guard = PasswordGuard::new(vec![owner]);
        let mut now = Instant::now();
        wrong_times(&mut guard, owner, 4, now);
        assert_eq!(guard.wait(owner, now), None);
        let mut waits = Vec::new();
        for _ in 0..7 {
            let wait = guard.wrong(owner, now).expect("closed");
            assert!(guard.wait(owner, now + wait - SECOND).is_some());
            now += wait;
            assert_eq!(guard.wait(owner, now), None, "open again after the wait");
            waits.push(wait.as_secs());
        }
        assert_eq!(waits, [60, 120, 240, 480, 900, 900, 900]);
    }

    #[test]
    fn a_right_password_clears_the_count() {
        let owner = peer(1);
        let mut guard = PasswordGuard::new(vec![owner]);
        let now = Instant::now();
        wrong_times(&mut guard, owner, 4, now);
        guard.right(owner);
        wrong_times(&mut guard, owner, 4, now);
        assert_eq!(guard.wait(owner, now), None);
    }

    #[test]
    fn strangers_share_one_budget_however_many_ids_they_use() {
        let mut guard = PasswordGuard::new(Vec::new());
        let now = Instant::now();
        for n in 0..5 {
            assert_eq!(guard.wait(peer(n), now), None);
            guard.wrong(peer(n), now);
        }
        assert_eq!(guard.wait(peer(99), now), Some(STRANGER_REFILL));
        assert_eq!(guard.wait(peer(99), now + STRANGER_REFILL), None);
    }

    #[test]
    fn a_stranger_guessing_for_a_day_never_shuts_out_a_known_desk() {
        let owner = peer(1);
        let mut guard = PasswordGuard::new(vec![owner]);
        let start = Instant::now();
        let mut guesses = 0;
        for minute in 0..24 * 60 {
            let now = start + SECOND * 60 * minute;
            for n in 0..20 {
                let stranger = peer(1000 + minute * 20 + n);
                if guard.wait(stranger, now).is_none() {
                    guard.wrong(stranger, now);
                    guesses += 1;
                }
            }
            assert_eq!(guard.wait(owner, now), None, "minute {minute}");
        }
        assert!(guesses <= 760, "{guesses} guesses in a day");
        assert!(guard.records.len() <= MAX_STRANGERS + MAX_KNOWN);
    }

    #[test]
    fn a_new_computer_is_never_more_than_two_minutes_from_a_try() {
        let mut guard = PasswordGuard::new(Vec::new());
        let mut now = Instant::now();
        for n in 0..200 {
            if let Some(wait) = guard.wait(peer(n), now) {
                assert!(wait <= SLOW_REFILL, "{wait:?}");
                now += wait;
            }
            guard.wrong(peer(n), now);
        }
    }

    #[test]
    fn someone_posing_as_a_known_desk_locks_it_for_fifteen_minutes_at_most() {
        let owner = peer(1);
        let mut guard = PasswordGuard::new(vec![owner]);
        let now = Instant::now();
        wrong_times(&mut guard, owner, 1000, now);
        assert_eq!(guard.wait(owner, now), Some(LONGEST));
    }

    #[test]
    fn an_hour_of_quiet_ends_the_slow_pace() {
        let mut guard = PasswordGuard::new(Vec::new());
        let now = Instant::now();
        wrong_times(&mut guard, peer(1), GUESSING, now);
        assert_eq!(guard.wait(peer(2), now), Some(SLOW_REFILL));
        let later = now + CALM;
        wrong_times(&mut guard, peer(2), 5, later);
        assert_eq!(guard.wait(peer(3), later), Some(STRANGER_REFILL));
    }

    #[test]
    fn a_desk_that_signs_in_is_known_from_then_on_and_the_list_is_bounded() {
        let mut guard = PasswordGuard::new(Vec::new());
        for n in 0..60 {
            guard.right(peer(n));
        }
        guard.right(peer(30));
        assert_eq!(guard.known().len(), MAX_KNOWN);
        assert_eq!(guard.known()[0], peer(30));
        assert_eq!(guard.known()[1], peer(59));
    }

    #[test]
    fn a_wait_reads_as_a_person_would_say_it() {
        for (seconds, words) in [
            (0, "1 second"),
            (45, "45 seconds"),
            (60, "60 seconds"),
            (91, "2 minutes"),
            (900, "15 minutes"),
        ] {
            assert_eq!(in_words(SECOND * seconds), words);
        }
    }

    #[test]
    fn one_callers_attempt_does_not_cancel_anothers() {
        let mut challenges = Challenges::default();
        let now = Instant::now();
        let owners = SessionId::random();
        let nonce = challenges.issue(peer(1), owners, now);
        for _ in 0..1000 {
            challenges.issue(peer(2), SessionId::random(), now);
        }
        assert_eq!(challenges.take(peer(1), owners, now), Some(nonce));
        assert_eq!(challenges.take(peer(1), owners, now), None, "single use");
    }

    #[test]
    fn a_challenge_is_good_only_for_its_caller_its_session_and_a_minute() {
        let mut challenges = Challenges::default();
        let now = Instant::now();
        let session = SessionId::random();
        challenges.issue(peer(1), session, now);
        assert_eq!(challenges.take(peer(2), session, now), None);
        assert_eq!(challenges.take(peer(1), SessionId::random(), now), None);
        assert_eq!(
            challenges.take(peer(1), session, now + CHALLENGE_LIFE),
            None
        );
    }

    #[test]
    fn a_flood_of_callers_keeps_the_list_bounded() {
        let mut challenges = Challenges::default();
        let now = Instant::now();
        for n in 0..10_000 {
            challenges.issue(peer(n), SessionId::random(), now);
        }
        assert_eq!(challenges.0.len(), MAX_CHALLENGES);
    }
}
