//! What the host's computer is playing: the system's own mix, as it goes to the
//! speakers. Never a microphone.

use std::sync::Arc;

use crate::ring::Ring;
use crate::AudioError;
#[cfg(any(target_os = "windows", test))]
use crate::CHANNELS;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
pub(crate) mod windows;

/// An open capture. It stops when it is dropped.
pub trait SoundSource {
    /// The rate it delivers at.
    fn sample_rate(&self) -> u32;

    /// Asked twice a second: whether it still works and still hears what the
    /// user hears. After an error it is dropped and opened again. Must not take
    /// long.
    fn check(&mut self) -> Result<(), AudioError>;
}

/// Starts capturing into the ring, as interleaved stereo. Called on the thread
/// the capture then lives on.
pub type OpenSource = Box<dyn FnMut(&Arc<Ring>) -> Result<Box<dyn SoundSource>, AudioError> + Send>;

/// Everything this computer plays, except what Remu does.
///
/// It asks for no permission. On a Mac that has not allowed Remu to record the
/// screen, which sharing it needs anyway, opening it fails.
pub fn system_sound() -> OpenSource {
    #[cfg(target_os = "macos")]
    return Box::new(macos::open);
    #[cfg(target_os = "windows")]
    return Box::new(windows::open);
    #[cfg(target_os = "linux")]
    return Box::new(linux::open);
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    return Box::new(|_| Err(AudioError::Unsupported));
}

/// Mixes `channels` interleaved ones down to two and queues them. The order is
/// the one Windows has them in: front left and right, centre, low, then the
/// pairs behind and beside. A full ring loses the rest.
#[cfg(any(target_os = "windows", test))]
fn queue_mixed(samples: &[f32], channels: usize, ring: &Ring) {
    /// Three decibels down, for a sound that comes out of both.
    const HALF: f32 = std::f32::consts::FRAC_1_SQRT_2;
    let channels = channels.max(1);
    let mut mixed = [0.0; 128 * CHANNELS];
    for chunk in samples.chunks(128 * channels) {
        let mut frames = 0;
        let (slots, _) = mixed.as_chunks_mut::<CHANNELS>();
        for (out, frame) in slots.iter_mut().zip(chunk.chunks_exact(channels)) {
            *out = match frame {
                [one] => [*one; 2],
                [left, right, centre, _low, behind @ ..] if channels >= 6 => {
                    let side = |n| {
                        let around: f32 = behind.iter().skip(n).step_by(2).sum();
                        (centre + around) * HALF
                    };
                    [left + side(0), right + side(1)]
                }
                [left, right, ..] => [*left, *right],
                [] => [0.0; 2],
            };
            frames += 1;
        }
        if !ring.push(&mixed[..frames * CHANNELS]) {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mixed(samples: &[f32], channels: usize) -> Vec<f32> {
        let ring = Ring::new(1 << 14);
        queue_mixed(samples, channels, &ring);
        let mut out = vec![0.0; ring.len()];
        ring.pop(&mut out);
        out
    }

    #[test]
    fn every_layout_of_speakers_ends_up_on_two() {
        assert_eq!(mixed(&[0.5, 0.25], 1), [0.5, 0.5, 0.25, 0.25]);
        assert_eq!(mixed(&[0.5, 0.25], 2), [0.5, 0.25]);
        assert_eq!(mixed(&[0.5, 0.25, 0.9, 0.9], 4), [0.5, 0.25]);
        // A voice in the centre of a film is on both sides, the rumble on none.
        let film = mixed(&[0.1, 0.2, 0.5, 0.9, 0.0, 0.1], 6);
        assert!((film[0] - (0.1 + 0.3536)).abs() < 1e-3, "{film:?}");
        assert!((film[1] - (0.2 + 0.4243)).abs() < 1e-3, "{film:?}");
        assert_eq!(mixed(&[0.1; 8 * 300], 8).len(), 600);
        assert!(mixed(&[], 2).is_empty());
        assert!(mixed(&[0.1; 5], 6).is_empty(), "not even one frame");
    }

    /// Captures for two seconds and plays nothing, so it can run beside
    /// somebody using the computer. What is measured is that sound is
    /// delivered at the rate it says; whether it is silence is up to them.
    #[test]
    #[ignore = "captures this computer's sound; needs the screen recording permission on a Mac"]
    fn this_computers_sound_arrives_at_the_rate_it_says() {
        let ring = Arc::new(Ring::new(1 << 20));
        let mut source = system_sound()(&ring).expect("the capture starts");
        let started = std::time::Instant::now();
        std::thread::sleep(std::time::Duration::from_secs(2));
        source.check().expect("and keeps going");
        let seconds = started.elapsed().as_secs_f64();
        let frames = (ring.len() / 2) as f64;
        drop(source);
        println!(
            "{frames} frames in {seconds:.2} s, at {} a second",
            frames / seconds
        );
        // Windows delivers nothing while nothing plays.
        if frames > 0.0 || cfg!(not(target_os = "windows")) {
            assert!(frames > 48_000.0, "only {frames} frames");
        }
    }
}
