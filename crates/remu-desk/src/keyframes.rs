//! When a picture on the video track has to be a keyframe.
//!
//! A controller can only start decoding at a keyframe, and the host's encoder
//! makes one when a stream starts and otherwise only when told to. The opening
//! one is also the one most likely to be lost: capture starts before the media
//! path is keyed, and a picture written in that window is dropped by the
//! sender, where the controller cannot see it as loss. RTCP picture-loss
//! reports never reach the host's capture loop either. So the controller asks
//! on the control channel, and this is both halves of that: when the
//! controller asks, and when the host gives it one.

use std::time::{Duration, Instant};

/// The least time between two requests from the controller. A keyframe crosses
/// even a slow link in a fraction of this, so asking faster only buys
/// duplicates.
pub const REQUEST_INTERVAL: Duration = Duration::from_secs(1);

/// The least time between two keyframes the host forces. A keyframe is many
/// times the size of the pictures around it, and a peer that asks without
/// pause must not be able to turn the stream into nothing else.
pub const MIN_FORCED_INTERVAL: Duration = Duration::from_millis(500);

/// The controller's side: when to ask the host for a keyframe.
#[derive(Debug, Default)]
pub struct KeyframeRequests {
    last_asked: Option<Instant>,
}

impl KeyframeRequests {
    /// When the channels open, and on every tick after: whether to ask now,
    /// which it does until a picture has decoded. Before then there is nothing
    /// to lose, so no loss will ever prompt a request.
    pub fn tick(&mut self, now: Instant, decoded_any: bool) -> bool {
        !decoded_any && self.ask(now)
    }

    /// A picture would not decode or arrived with packets missing: what the
    /// controller shows is wrong until the next keyframe.
    pub fn lost(&mut self, now: Instant) -> bool {
        self.ask(now)
    }

    fn ask(&mut self, now: Instant) -> bool {
        if self
            .last_asked
            .is_some_and(|at| now.saturating_duration_since(at) < REQUEST_INTERVAL)
        {
            return false;
        }
        self.last_asked = Some(now);
        true
    }
}

/// The host's side: whether the picture about to be encoded has to be a
/// keyframe.
#[derive(Debug, Default)]
pub struct ForcedKeyframes {
    pending: bool,
    last_forced: Option<Instant>,
}

impl ForcedKeyframes {
    /// The controller asked. Asking again before the answer changes nothing.
    pub fn request(&mut self) {
        self.pending = true;
    }

    /// Whether to force the picture about to be encoded: a new one, or the
    /// last one again when the screen is still. A request that comes inside
    /// [`MIN_FORCED_INTERVAL`] of the last forced keyframe waits out the rest
    /// of it rather than being dropped.
    pub fn due(&self, now: Instant) -> bool {
        self.pending
            && self
                .last_forced
                .is_none_or(|at| now.saturating_duration_since(at) >= MIN_FORCED_INTERVAL)
    }

    /// What the encoder made of a picture. Any keyframe answers the request,
    /// one the encoder made by itself after a resize as much as a forced one,
    /// but only a forced one counts against the interval. A forced picture the
    /// encoder skipped to hold its bitrate leaves the request standing.
    pub fn encoded(&mut self, keyframe: bool, forced: bool, now: Instant) {
        if !keyframe {
            return;
        }
        self.pending = false;
        if forced {
            self.last_forced = Some(now);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    #[test]
    fn the_controller_asks_as_soon_as_the_channels_open_and_every_second_after() {
        let start = Instant::now();
        let mut requests = KeyframeRequests::default();
        assert!(requests.tick(start, false), "asks at once");
        let asked: Vec<u32> = (1..=3500)
            .step_by(250)
            .filter(|&ms| requests.tick(start + ms * MS, false))
            .collect();
        assert_eq!(asked, [1001, 2001, 3001]);
    }

    #[test]
    fn the_controller_stops_asking_on_schedule_once_a_picture_decodes() {
        let start = Instant::now();
        let mut requests = KeyframeRequests::default();
        assert!(requests.tick(start, false));
        assert!(!requests.tick(start + 5000 * MS, true));
        assert!(!requests.tick(start + 60_000 * MS, true));
    }

    #[test]
    fn loss_after_the_first_picture_asks_at_once_and_at_most_once_a_second() {
        let start = Instant::now();
        let mut requests = KeyframeRequests::default();
        assert!(requests.lost(start));
        // A burst of damaged pictures, and the decoder failing on each.
        for ms in [1, 40, 500, 999] {
            assert!(!requests.lost(start + ms * MS), "asked again at {ms} ms");
        }
        assert!(requests.lost(start + 1000 * MS));
    }

    #[test]
    fn the_schedule_and_loss_share_one_limit() {
        let start = Instant::now();
        let mut requests = KeyframeRequests::default();
        assert!(requests.tick(start, false));
        assert!(
            !requests.lost(start + 300 * MS),
            "loss right after a request"
        );
        assert!(requests.lost(start + 1000 * MS));
        assert!(
            !requests.tick(start + 1500 * MS, false),
            "a tick right after"
        );
    }

    #[test]
    fn a_clock_that_goes_backwards_never_makes_the_controller_ask_faster() {
        let start = Instant::now() + 10_000 * MS;
        let mut requests = KeyframeRequests::default();
        assert!(requests.lost(start));
        assert!(!requests.lost(start - 5000 * MS));
    }

    #[test]
    fn the_host_forces_nothing_until_asked() {
        let now = Instant::now();
        let mut forced = ForcedKeyframes::default();
        assert!(!forced.due(now));
        forced.request();
        assert!(forced.due(now));
    }

    #[test]
    fn a_keyframe_answers_every_request_made_before_it() {
        let now = Instant::now();
        let mut forced = ForcedKeyframes::default();
        for _ in 0..100 {
            forced.request();
        }
        forced.encoded(true, true, now);
        assert!(!forced.due(now + 10_000 * MS), "a flood costs one keyframe");
    }

    #[test]
    fn a_request_inside_the_interval_waits_for_it_rather_than_being_dropped() {
        let start = Instant::now();
        let mut forced = ForcedKeyframes::default();
        forced.request();
        forced.encoded(true, true, start);
        forced.request();
        assert!(!forced.due(start + 100 * MS));
        assert!(!forced.due(start + 499 * MS));
        assert!(forced.due(start + 500 * MS));
    }

    #[test]
    fn a_peer_asking_without_pause_gets_two_keyframes_a_second() {
        let start = Instant::now();
        let mut forced = ForcedKeyframes::default();
        let mut keyframes = 0;
        // A request before every picture of a 60 fps stream for three seconds.
        for frame in 0..180u32 {
            let now = start + frame * 16 * MS + frame * 2 * MS / 3;
            forced.request();
            if forced.due(now) {
                forced.encoded(true, true, now);
                keyframes += 1;
            }
        }
        assert!((6..=7).contains(&keyframes), "{keyframes} in three seconds");
    }

    #[test]
    fn a_forced_picture_the_encoder_skipped_leaves_the_request_standing() {
        let start = Instant::now();
        let mut forced = ForcedKeyframes::default();
        forced.request();
        // Rate control dropped it, or it came out as an ordinary picture.
        forced.encoded(false, true, start);
        assert!(forced.due(start), "retried on the very next picture");
        assert!(forced.due(start + 33 * MS));
    }

    #[test]
    fn a_keyframe_the_encoder_made_by_itself_answers_without_using_up_the_interval() {
        let start = Instant::now();
        let mut forced = ForcedKeyframes::default();
        forced.request();
        // A resize rebuilt the encoder, whose first picture is a keyframe.
        forced.encoded(true, false, start);
        assert!(!forced.due(start));
        forced.request();
        assert!(forced.due(start + MS), "no forced keyframe has been spent");
    }
}
