//! Turning packets that arrive when they please into sound that never stops.
//!
//! A network delivers in clumps, late, twice or not at all, while a sound card
//! wants its next 20 ms at an exact moment. Between the two sit a few packets
//! held back on purpose: enough that a late one is still in time, and no more,
//! because every one of them is delay. How many is worked out all the time from
//! how unevenly packets have been arriving.
//!
//! Nothing here waits, reads a clock or knows what is in a packet, so all of it
//! can be tested without either.

use std::collections::BTreeMap;
use std::time::Instant;

use bytes::Bytes;

use crate::{FRAME, SAMPLE_RATE};

/// Packets held at most, whatever the other side sends: 1.28 seconds.
const MOST: usize = 64;
/// The least and the most delay added for the network's sake, in milliseconds.
const LEAST_DELAY: f64 = 40.0;
const MOST_DELAY: f64 = 200.0;
/// How fast a delay that has turned out too long shrinks, in milliseconds a
/// second. It grows at once.
const SHRINK: f64 = 1.0;
/// More than this over what is wanted when sound starts is thrown away. A sound
/// that came while the device was still being opened keeps its beginning.
const SPARE_AT_START: f64 = 120.0;
/// And this in the middle of it, where it can only be a network that stood
/// still: from then on everything would be late for good.
const SPARE: f64 = 200.0;
/// Frames made up at most when nothing arrives, and when a hole lies ahead of
/// packets that did.
const HIDE_DRY: u32 = 3;
const HIDE_HOLE: u32 = 5;
/// Packets too old to play, one after the other, that mean the other side has
/// started counting again.
const RESTART: u32 = 10;
/// The most a playing speed is changed by. Half a percent is under a tenth of a
/// semitone.
const MOST_TRIM: f64 = 0.005;

const FRAME_TICKS: u64 = FRAME as u64;
const TICKS_PER_MS: f64 = SAMPLE_RATE as f64 / 1000.0;
/// Where counting starts: far enough up that a packet from before the first one
/// is still a positive number.
const START: u64 = 1 << 40;

/// What to play for the next 20 ms.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Next {
    /// This packet. `starts` when silence or a hole came before it.
    Frame { packet: Bytes, starts: bool },
    /// Something made up from what came before. `ends` when silence follows.
    Hidden { ends: bool },
    /// Nothing at all: there is no sound, or not yet enough of it.
    Silence,
}

#[derive(Debug)]
pub(crate) struct JitterBuffer {
    /// By timestamp, counted without wrapping.
    packets: BTreeMap<u64, Bytes>,
    /// The timestamp that arrived last, which the next is counted from.
    reference: Option<u64>,
    /// The next timestamp to play, while playing.
    position: Option<u64>,
    /// Where playing ran dry. What arrives from before it was late.
    ran_dry: Option<u64>,
    /// Since when the oldest packet has been waiting for playing to start.
    waiting: Option<Instant>,
    hidden: u32,
    late: u32,
    /// The delay wanted, and what it is made of, in milliseconds.
    delay: f64,
    uneven: f64,
    learned: f64,
    arrival: Option<(Instant, u64)>,
    /// Sound on this side that has not been played, averaged.
    depth: f64,
}

fn millis(ticks: u64) -> f64 {
    ticks as f64 / TICKS_PER_MS
}

impl JitterBuffer {
    pub fn new() -> Self {
        Self {
            packets: BTreeMap::new(),
            reference: None,
            position: None,
            ran_dry: None,
            waiting: None,
            hidden: 0,
            late: 0,
            delay: LEAST_DELAY,
            uneven: 0.0,
            learned: 0.0,
            arrival: None,
            depth: 0.0,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.packets.is_empty()
    }

    /// Forgets the sound held and starts over, keeping what was learned about
    /// the network.
    pub fn restart(&mut self) {
        self.packets.clear();
        self.stop(None);
    }

    fn stop(&mut self, ran_dry: Option<u64>) {
        self.position = None;
        self.ran_dry = ran_dry;
        self.waiting = None;
        self.hidden = 0;
        self.late = 0;
    }

    pub fn push(&mut self, timestamp: u32, packet: Bytes, now: Instant) {
        let reference = self.reference.unwrap_or(START | u64::from(timestamp));
        let moved = timestamp.wrapping_sub(reference as u32) as i32;
        let at = reference.saturating_add_signed(i64::from(moved));
        self.reference = Some(at);
        self.learn(at, now);

        if let Some(position) = self.position.filter(|position| at < *position) {
            self.late += 1;
            if self.late == 1 {
                self.too_short(millis(position - at));
            }
            if self.late >= RESTART {
                self.restart();
            } else {
                return;
            }
        }
        self.late = 0;
        if let Some(dry) = self.ran_dry.take().filter(|dry| at < *dry) {
            self.too_short(millis(dry - at));
        }
        if self.packets.is_empty() {
            self.waiting = Some(now);
        }
        self.packets.insert(at, packet);
        if self.packets.len() > MOST {
            self.packets.pop_first();
        }
    }

    /// Follows how unevenly packets arrive, as RTP's own reports work it out
    /// (RFC 3550, section 6.4.1).
    fn learn(&mut self, at: u64, now: Instant) {
        if let Some((then, before)) = self.arrival.replace((now, at)) {
            let passed = now.saturating_duration_since(then).as_secs_f64() * 1000.0;
            let sent = (at as f64 - before as f64) / TICKS_PER_MS;
            let off = (passed - sent).abs().min(MOST_DELAY);
            self.uneven += (off - self.uneven) / 16.0;
            self.learned = (self.learned - SHRINK * passed / 1000.0).max(0.0);
            self.delay -= SHRINK * passed / 1000.0;
        }
        let wanted = LEAST_DELAY + 2.0 * self.uneven + self.learned;
        self.delay = self.delay.max(wanted).clamp(LEAST_DELAY, MOST_DELAY);
    }

    /// A packet came `by` milliseconds after its turn, so the delay was that
    /// much too short. One that is later than any delay would have helped says
    /// nothing about the network.
    fn too_short(&mut self, by: f64) {
        if by > MOST_DELAY {
            return;
        }
        self.learned = (self.learned + by).min(MOST_DELAY - LEAST_DELAY);
        self.delay = (self.delay + by).min(MOST_DELAY);
    }

    fn held(&self, from: u64) -> f64 {
        let end = self
            .packets
            .last_key_value()
            .map(|(at, _)| at + FRAME_TICKS);
        millis(end.unwrap_or(from).saturating_sub(from))
    }

    /// Drops the oldest packets until no more than `most` milliseconds are
    /// held.
    fn shorten(&mut self, most: f64) {
        while let Some((oldest, _)) = self.packets.first_key_value() {
            if self.packets.len() == 1 || self.held(*oldest) <= most {
                break;
            }
            self.packets.pop_first();
        }
    }

    /// The next 20 ms. `queued` milliseconds have been taken from here and not
    /// been heard yet, of the `lead` the device is to be kept ahead by.
    pub fn next(&mut self, now: Instant, queued: f64, lead: f64) -> Next {
        let wanted = self.delay + lead;
        let mut starts = false;
        let position = match self.position {
            Some(position) => {
                if self.held(position) + queued > wanted + SPARE {
                    self.shorten(wanted);
                    starts = true;
                    self.packets
                        .first_key_value()
                        .map_or(position, |(at, _)| *at)
                } else {
                    position
                }
            }
            None => {
                let Some((oldest, _)) = self.packets.first_key_value() else {
                    return Next::Silence;
                };
                // A short sound with nothing behind it is played all the same.
                let waited = self.waiting.map_or(0.0, |since| {
                    now.saturating_duration_since(since).as_secs_f64() * 1000.0
                });
                if self.held(*oldest) < wanted && waited < wanted {
                    return Next::Silence;
                }
                self.shorten(wanted + SPARE_AT_START);
                starts = true;
                let oldest = self.packets.first_key_value().map_or(START, |(at, _)| *at);
                self.depth = self.held(oldest) + queued;
                oldest
            }
        };
        self.position = Some(position);
        self.depth += (self.held(position) + queued - self.depth) / 64.0;

        match self.packets.first_key_value().map(|(at, _)| *at) {
            Some(at) if at > position + FRAME_TICKS / 2 && self.hidden < HIDE_HOLE => {
                self.hidden += 1;
                self.position = Some(position + FRAME_TICKS);
                Next::Hidden {
                    ends: self.hidden == HIDE_HOLE,
                }
            }
            Some(at) => {
                starts |= self.hidden == HIDE_HOLE;
                self.hidden = 0;
                self.position = Some(at + FRAME_TICKS);
                let packet = self.packets.remove(&at).unwrap_or_default();
                Next::Frame { packet, starts }
            }
            None if self.hidden < HIDE_DRY => {
                self.hidden += 1;
                self.position = Some(position + FRAME_TICKS);
                Next::Hidden {
                    ends: self.hidden == HIDE_DRY,
                }
            }
            None => {
                self.stop(Some(position));
                Next::Silence
            }
        }
    }

    /// How much faster than recorded to play, so that the delay is what is
    /// wanted: a part of the speed, negative for slower.
    pub fn trim(&self, lead: f64) -> f64 {
        if self.position.is_none() {
            return 0.0;
        }
        let wanted = self.delay + lead;
        (0.01 * (self.depth - wanted) / wanted).clamp(-MOST_TRIM, MOST_TRIM)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const LEAD: f64 = 30.0;

    fn packet(n: u32) -> Bytes {
        Bytes::copy_from_slice(&n.to_be_bytes())
    }

    /// A buffer, a device taking 20 ms every 20 ms, and a pretend clock.
    struct Bench {
        buffer: JitterBuffer,
        start: Instant,
        /// Every packet played, by the number it was sent with.
        played: Vec<u32>,
        hidden: usize,
        silent: usize,
        starts: usize,
    }

    impl Bench {
        fn new() -> Self {
            Self {
                buffer: JitterBuffer::new(),
                start: Instant::now(),
                played: Vec::new(),
                hidden: 0,
                silent: 0,
                starts: 0,
            }
        }

        fn at(&self, millis: f64) -> Instant {
            self.start + Duration::from_secs_f64(millis / 1000.0)
        }

        fn arrives(&mut self, n: u32, millis: f64) {
            let now = self.at(millis);
            self.buffer.push(n.wrapping_mul(960), packet(n), now);
        }

        fn take(&mut self, millis: f64) {
            match self.buffer.next(self.at(millis), LEAD, LEAD) {
                Next::Frame { packet, starts } => {
                    self.played
                        .push(u32::from_be_bytes(packet.as_ref().try_into().unwrap()));
                    self.starts += usize::from(starts);
                }
                Next::Hidden { .. } => self.hidden += 1,
                Next::Silence => self.silent += 1,
            }
        }

        /// The latest packets were played, one after the other, with no more
        /// than `held` still to come of the `sent` there have been.
        fn keeps_up_with(&self, sent: u32, held: u32) {
            let last = *self.played.last().expect("something was played");
            assert!((sent - held..sent).contains(&last), "{last} of {sent}");
            let run: Vec<_> = (last - 20..=last).collect();
            assert!(self.played.ends_with(&run), "{:?}", self.played);
        }

        /// Plays while each of `arrivals` comes at its time, in milliseconds.
        fn play(&mut self, mut arrivals: Vec<(f64, u32)>) {
            arrivals.sort_by(|a, b| a.0.total_cmp(&b.0));
            let end = arrivals.last().map_or(0.0, |(at, _)| *at) + 400.0;
            let mut arrivals = arrivals.into_iter().peekable();
            let mut now = 0.0;
            while now < end {
                while let Some((at, n)) = arrivals.next_if(|(at, _)| *at <= now) {
                    self.arrives(n, at);
                }
                self.take(now);
                now += 20.0;
            }
        }
    }

    fn steady(count: u32) -> Vec<(f64, u32)> {
        (0..count).map(|n| (f64::from(n) * 20.0 + 5.0, n)).collect()
    }

    #[test]
    fn packets_on_time_are_played_once_each_and_in_order() {
        let mut bench = Bench::new();
        bench.play(steady(100));
        assert_eq!(bench.played, (0..100).collect::<Vec<_>>());
        assert_eq!(bench.starts, 1);
        assert_eq!(bench.hidden, HIDE_DRY as usize, "only after the last one");
    }

    #[test]
    fn packets_out_of_order_twice_and_missing_are_put_right_or_covered_for() {
        let mut arrivals = steady(100);
        // Two pairs swapped, one packet twice, one lost.
        for (a, b) in [(20, 21), (40, 42)] {
            let (first, second) = (arrivals[a].1, arrivals[b].1);
            (arrivals[a].1, arrivals[b].1) = (second, first);
        }
        arrivals.push((1005.0, 49));
        arrivals.retain(|(_, n)| *n != 70);
        let mut bench = Bench::new();
        bench.play(arrivals);
        let expected: Vec<_> = (0..100).filter(|n| *n != 70).collect();
        assert_eq!(bench.played, expected);
        assert_eq!(bench.hidden, 1 + HIDE_DRY as usize);
    }

    #[test]
    fn a_short_sound_with_nothing_behind_it_is_still_played() {
        let mut bench = Bench::new();
        bench.play(steady(1));
        assert_eq!(bench.played, [0]);
    }

    #[test]
    fn the_delay_grows_with_a_network_that_delivers_unevenly_and_shrinks_again() {
        let mut bench = Bench::new();
        let mut noise = crate::testing::Noise::new(3);
        let arrivals = (0..500)
            .map(|n| (f64::from(n) * 20.0 + noise.below(60) as f64, n))
            .collect();
        bench.play(arrivals);
        let uneven = bench.buffer.delay;
        assert!((60.0..=160.0).contains(&uneven), "{uneven} ms");
        assert!(
            bench.played.len() > 480,
            "{} of 500 were in time",
            bench.played.len()
        );

        let mut arrivals = steady(5_000);
        for (at, n) in &mut arrivals {
            *at += 20_000.0;
            *n += 1_000;
        }
        for (at, n) in arrivals {
            bench.arrives(n, at);
            bench.take(at + 10.0);
        }
        assert!(bench.buffer.delay < uneven - 15.0);
    }

    #[test]
    fn a_network_that_stops_for_a_moment_costs_a_gap_and_not_lasting_delay() {
        let mut bench = Bench::new();
        let arrivals = steady(300)
            .into_iter()
            .map(|(at, n)| (if (100..125).contains(&n) { 2_505.0 } else { at }, n))
            .collect();
        bench.play(arrivals);
        assert!(bench.starts >= 2, "it went quiet and came back");
        let last = bench.played.len();
        assert_eq!(bench.played[last - 100..], (200..300).collect::<Vec<_>>());
        let held = bench.buffer.depth;
        assert!(
            held < MOST_DELAY + LEAD + SPARE_AT_START,
            "{held} ms behind"
        );
    }

    #[test]
    fn a_pause_of_the_hosts_is_silence_and_not_loss() {
        let mut bench = Bench::new();
        let mut arrivals = steady(20);
        // The timestamp has moved on by as much as the clock has.
        arrivals.extend((0..20).map(|n| (5_005.0 + f64::from(n) * 20.0, 250 + n)));
        bench.play(arrivals);
        assert_eq!(bench.played.len(), 40);
        assert_eq!(bench.hidden, 2 * HIDE_DRY as usize);
        assert!(bench.buffer.delay < 55.0, "{} ms", bench.buffer.delay);
    }

    #[test]
    fn the_timestamp_may_wrap_in_the_middle_of_a_sound() {
        let mut bench = Bench::new();
        let first = u32::MAX / 960 - 10;
        for n in 0..50 {
            let stamp = (first + n).wrapping_mul(960);
            let now = bench.at(f64::from(n) * 20.0);
            bench.buffer.push(stamp, packet(n), now);
            bench.take(f64::from(n) * 20.0);
        }
        assert_eq!(bench.played, (0..47).collect::<Vec<_>>());
    }

    #[test]
    fn a_host_that_starts_counting_again_is_followed() {
        let mut bench = Bench::new();
        for n in 0..50 {
            bench.arrives(1_000_000 + n, f64::from(n) * 20.0);
            bench.take(f64::from(n) * 20.0);
        }
        for n in 50..150 {
            bench.arrives(n, f64::from(n) * 20.0);
            bench.take(f64::from(n) * 20.0);
        }
        bench.keeps_up_with(150, 6);
    }

    #[test]
    fn a_flood_and_senseless_timestamps_take_no_more_than_their_share() {
        let mut noise = crate::testing::Noise::new(11);
        let mut bench = Bench::new();
        for round in 0..50_000 {
            let now = bench.at(f64::from(round) / 100.0);
            bench.buffer.push(noise.next() as u32, packet(round), now);
            assert!(bench.buffer.packets.len() <= MOST);
            if round % 200 == 0 {
                bench.take(f64::from(round) / 100.0);
            }
        }
        assert!(bench.buffer.delay <= MOST_DELAY);
        assert!(bench.buffer.trim(LEAD).abs() <= MOST_TRIM);
        // And afterwards it still plays for a host that has come to its senses.
        for n in 0..200 {
            bench.arrives(n, 1_000.0 + f64::from(n) * 20.0);
            bench.take(1_000.0 + f64::from(n) * 20.0);
        }
        bench.keeps_up_with(200, 13);
    }
}
