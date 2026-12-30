//! When to try a device again, and when to say that there is none.

use std::time::{Duration, Instant};

use crate::AudioError;

/// The pauses between attempts.
const FIRST: Duration = Duration::from_millis(300);
const LONGEST: Duration = Duration::from_secs(5);
/// How long a device has to last before it counts as working. One that opens
/// and fails at once, over and over, does not.
const STEADY: Duration = Duration::from_secs(1);
/// How long a device that worked may be away before anybody is told: changing
/// from speakers to headphones takes a moment, and is not a failure.
const GRACE: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, PartialEq, Eq)]
enum Told {
    Nothing,
    Works,
    Failed(AudioError),
}

#[derive(Debug)]
pub(crate) struct Retry {
    told: Told,
    pause: Duration,
    /// Not before this.
    next: Option<Instant>,
    opened: Option<Instant>,
    failing_since: Option<Instant>,
}

impl Retry {
    pub fn new() -> Self {
        Self {
            told: Told::Nothing,
            pause: FIRST,
            next: None,
            opened: None,
            failing_since: None,
        }
    }

    /// Whether it is time to open the device.
    pub fn due(&self, now: Instant) -> bool {
        self.next.is_none_or(|next| now >= next)
    }

    pub fn opened(&mut self, now: Instant) {
        self.opened = Some(now);
    }

    /// Called now and then while the device is open. True when somebody should
    /// be told that it works, which is once, and again after a failure they
    /// were told of.
    pub fn works(&mut self, now: Instant) -> bool {
        if self.opened.is_none_or(|at| now < at + STEADY) {
            return false;
        }
        self.pause = FIRST;
        self.failing_since = None;
        let news = self.told != Told::Works;
        self.told = Told::Works;
        news
    }

    /// The device could not be opened, or stopped working. Returns the reason
    /// if somebody should be told it now.
    pub fn failed(&mut self, why: AudioError, now: Instant) -> Option<AudioError> {
        self.opened = None;
        self.next = Some(now + self.pause);
        self.pause = (self.pause * 2).min(LONGEST);
        let since = *self.failing_since.get_or_insert(now);
        let news = match &self.told {
            Told::Nothing => true,
            Told::Works => now >= since + GRACE,
            Told::Failed(before) => *before != why,
        };
        news.then(|| {
            self.told = Told::Failed(why.clone());
            why
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn after(start: Instant, millis: u64) -> Instant {
        start + Duration::from_millis(millis)
    }

    #[test]
    fn a_device_that_was_never_there_is_reported_once_and_tried_ever_less_often() {
        let (start, mut retry) = (Instant::now(), Retry::new());
        assert!(retry.due(start));
        assert_eq!(
            retry.failed(AudioError::NoDevice, start),
            Some(AudioError::NoDevice)
        );
        let (mut now, mut tries) = (start, 0);
        while now < after(start, 60_000) {
            now += Duration::from_millis(100);
            if retry.due(now) {
                tries += 1;
                assert_eq!(retry.failed(AudioError::NoDevice, now), None);
            }
        }
        assert!((12..20).contains(&tries), "{tries} attempts in a minute");
    }

    #[test]
    fn a_different_reason_is_news() {
        let (start, mut retry) = (Instant::now(), Retry::new());
        retry.failed(AudioError::NoSoundServer, start);
        assert_eq!(
            retry.failed(AudioError::NoDevice, after(start, 400)),
            Some(AudioError::NoDevice)
        );
    }

    #[test]
    fn changing_headphones_is_nobodys_business_but_losing_them_is() {
        let (start, mut retry) = (Instant::now(), Retry::new());
        retry.opened(start);
        assert!(!retry.works(after(start, 500)), "too soon to say");
        assert!(retry.works(after(start, 1_000)));
        assert!(!retry.works(after(start, 1_100)), "said once");

        assert_eq!(
            retry.failed(AudioError::NoDevice, after(start, 5_000)),
            None
        );
        retry.opened(after(start, 5_300));
        assert!(!retry.works(after(start, 7_000)), "nobody knew it was gone");

        let mut told = None;
        for tenths in 90..140 {
            let now = after(start, tenths * 100);
            if retry.due(now) {
                told = told.or(retry.failed(AudioError::NoDevice, now).map(|_| tenths));
            }
        }
        assert!((120..=135).contains(&told.expect("told in the end")));
        retry.opened(after(start, 15_000));
        assert!(retry.works(after(start, 16_000)), "and that it is back");
    }

    #[test]
    fn a_device_that_opens_and_dies_at_once_does_not_count_as_working() {
        let (start, mut retry) = (Instant::now(), Retry::new());
        retry.opened(start);
        assert!(retry.works(after(start, 1_000)));
        let mut told = 0;
        for tenths in 20..200 {
            let now = after(start, tenths * 100);
            if retry.due(now) {
                retry.opened(now);
                assert!(!retry.works(now));
                told += usize::from(retry.failed(AudioError::NoDevice, now).is_some());
            }
        }
        assert_eq!(told, 1);
    }
}
