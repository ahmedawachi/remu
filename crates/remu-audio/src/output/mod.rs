//! Where the controller's sound comes out: the default output device, whichever
//! that is at the moment.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

use crate::play::Volume;
use crate::ring::Ring;
use crate::{AudioError, CHANNELS};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;

/// An open device. It stops when it is dropped.
pub trait SoundOutput {
    /// The rate it takes samples at.
    fn sample_rate(&self) -> u32;

    /// Asked a few times a second: whether it still works and is still the
    /// device the user has chosen. After an error it is dropped and opened
    /// again. Must not take long.
    fn check(&mut self) -> Result<(), AudioError>;
}

/// Opens the default output device, which from then on takes its samples from a
/// [`Filler`] of the feed. Called on the thread the device then lives on.
pub type OpenOutput = Box<dyn FnMut(&Arc<Feed>) -> Result<Box<dyn SoundOutput>, AudioError> + Send>;

/// The system's default output device.
pub fn default_output() -> OpenOutput {
    #[cfg(target_os = "macos")]
    return Box::new(macos::open);
    #[cfg(target_os = "windows")]
    return Box::new(windows::open);
    #[cfg(target_os = "linux")]
    return Box::new(linux::open);
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    return Box::new(|_| Err(AudioError::Unsupported));
}

/// What the device takes its samples from.
#[derive(Debug)]
pub struct Feed {
    pub(crate) ring: Ring,
    volume: Arc<Volume>,
    /// How often the device has asked, for how many frames at a time, and how
    /// often there were not that many.
    pub(crate) calls: AtomicU32,
    pub(crate) frames: AtomicU32,
    pub(crate) short: AtomicU32,
}

impl Feed {
    /// Half a second at the fastest rate there is, which is far more than is
    /// ever put in.
    const SAMPLES: usize = 192_000 / 2 * CHANNELS;

    pub(crate) fn new(volume: Arc<Volume>) -> Self {
        Self {
            ring: Ring::new(Self::SAMPLES),
            volume,
            calls: AtomicU32::new(0),
            frames: AtomicU32::new(0),
            short: AtomicU32::new(0),
        }
    }

    /// The device's end of the feed. There is one device, so one of these.
    pub fn filler(self: &Arc<Self>) -> Filler {
        Filler {
            feed: Arc::clone(self),
            gain: 0.0,
        }
    }
}

/// Fills a device's buffers, on the device's own thread: it never waits and
/// never allocates.
#[derive(Debug)]
pub struct Filler {
    feed: Arc<Feed>,
    /// The loudness the last buffer ended on.
    gain: f32,
}

impl Filler {
    /// Fills `out`, which holds `channels` interleaved, with what is there and
    /// with silence for the rest.
    pub fn fill(&mut self, out: &mut [f32], channels: usize) {
        let channels = channels.max(1);
        let frames = out.len() / channels;
        out.fill(0.0);
        self.feed.calls.fetch_add(1, Ordering::Relaxed);
        self.feed.frames.store(frames as u32, Ordering::Relaxed);
        if frames == 0 {
            return;
        }
        // Moved to over the whole buffer: a step in loudness is a click.
        let wanted = self.feed.volume.gain();
        let step = (wanted - self.gain) / frames as f32;

        let mut taken = [0.0; 128 * CHANNELS];
        let mut done = 0;
        for chunk in out.chunks_mut(128 * channels) {
            let want = chunk.len() / channels * CHANNELS;
            let got = self.feed.ring.pop(&mut taken[..want]) / CHANNELS;
            for (slot, frame) in chunk
                .chunks_exact_mut(channels)
                .zip(taken.as_chunks::<CHANNELS>().0)
                .take(got)
            {
                self.gain += step;
                let [left, right] = [frame[0] * self.gain, frame[1] * self.gain];
                match slot {
                    [one] => *one = (left + right) / 2.0,
                    [first, second, ..] => (*first, *second) = (left, right),
                    [] => {}
                }
            }
            done += got;
            if got * CHANNELS < want {
                break;
            }
        }
        if done < frames {
            self.feed.short.fetch_add(1, Ordering::Relaxed);
        }
        self.gain = wanted;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fed(samples: &[f32], volume: Volume) -> Filler {
        let feed = Arc::new(Feed::new(Arc::new(volume)));
        assert!(feed.ring.push(samples));
        let mut filler = feed.filler();
        filler.gain = feed.volume.gain();
        filler
    }

    #[test]
    fn every_number_of_channels_gets_both_sides() {
        let sound = [0.5, -0.25].repeat(4);
        let mut mono = [9.0; 4];
        fed(&sound, Volume::new(100, false)).fill(&mut mono, 1);
        assert_eq!(mono, [0.125; 4]);
        let mut six = [9.0; 24];
        fed(&sound, Volume::new(100, false)).fill(&mut six, 6);
        for frame in six.chunks(6) {
            assert_eq!(frame, [0.5, -0.25, 0.0, 0.0, 0.0, 0.0]);
        }
    }

    #[test]
    fn what_is_missing_is_silence_and_is_counted() {
        let mut filler = fed(&[0.5; 8], Volume::new(100, false));
        let mut out = [9.0; 1024];
        filler.fill(&mut out, 2);
        assert_eq!(out[..8], [0.5; 8]);
        assert!(out[8..].iter().all(|s| *s == 0.0));
        assert_eq!(filler.feed.short.load(Ordering::Relaxed), 1);
        assert_eq!(filler.feed.frames.load(Ordering::Relaxed), 512);
    }

    #[test]
    fn muting_and_the_volume_take_a_buffer_to_get_there_and_hold() {
        let mut filler = fed(&[0.8; 4096], Volume::new(100, false));
        filler.feed.volume.set_muted(true);
        let mut out = [0.0; 1024];
        filler.fill(&mut out, 2);
        let biggest_step = out
            .chunks(2)
            .zip(out.chunks(2).skip(1))
            .map(|(a, b)| (a[0] - b[0]).abs())
            .fold(0.0, f32::max);
        assert!(biggest_step < 0.01, "a step of {biggest_step} is a click");
        filler.fill(&mut out, 2);
        assert!(out.iter().all(|s| *s == 0.0), "muted is silent");
        filler.feed.volume.set_muted(false);
        filler.feed.volume.set_percent(50);
        filler.fill(&mut out, 2);
        filler.fill(&mut out, 2);
        assert!(out.iter().all(|s| (s - 0.2).abs() < 0.001), "{}", out[0]);
    }
}
