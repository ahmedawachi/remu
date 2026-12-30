//! Changing the rate of a stream of sound, by a fixed ratio or by one that is
//! nudged all the time.
//!
//! The nudging is why this is here. The clock in the host's sound card and the
//! one in the controller's differ by up to a few hundred parts in a million, so
//! left alone the controller slowly runs dry or falls ever further behind.
//! Playing a fraction of a percent faster or slower keeps the two together,
//! and nobody can hear it.

use std::f64::consts::PI;

use crate::CHANNELS;

/// Zero crossings of the filter on each side of a sample.
const CROSSINGS: f64 = 16.0;
/// Positions between two samples the filter is worked out for; what lies
/// between two of those is interpolated.
const PHASES: usize = 256;
/// The shape of the window: how much of what lies above the cutoff is let
/// through against how sharp the edge is. This is about 90 dB down.
const BETA: f64 = 9.0;
/// Where the filter closes, as a part of the lower of the two rates.
const CUTOFF: f64 = 0.45;

pub(crate) struct Resampler {
    /// Input frames per output frame, and the same with the trim in it.
    ratio: f64,
    step: f64,
    /// `PHASES + 1` rows of `taps` weights.
    weights: Vec<f32>,
    taps: usize,
    /// Interleaved input not used up yet, and where in it the next output
    /// frame begins.
    held: Vec<f32>,
    at: f64,
}

impl std::fmt::Debug for Resampler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Resampler")
            .field("ratio", &self.ratio)
            .field("taps", &self.taps)
            .finish_non_exhaustive()
    }
}

/// The modified Bessel function of the first kind, order zero.
fn bessel(x: f64) -> f64 {
    let (mut sum, mut term, mut n) = (1.0, 1.0, 1.0);
    while term > sum * 1e-12 {
        term *= (x / (2.0 * n)).powi(2);
        sum += term;
        n += 1.0;
    }
    sum
}

impl Resampler {
    pub fn new(from: u32, to: u32) -> Self {
        let ratio = f64::from(from.max(1)) / f64::from(to.max(1));
        // Going down, the filter closes lower and has to be longer to stay as
        // sharp.
        let stretch = ratio.max(1.0);
        let cutoff = 2.0 * CUTOFF / stretch;
        let half = CROSSINGS * stretch;
        let taps = 2 * half.ceil() as usize;
        let mut weights = Vec::with_capacity((PHASES + 1) * taps);
        for phase in 0..=PHASES {
            let offset = phase as f64 / PHASES as f64;
            let row: Vec<f64> = (0..taps)
                .map(|tap| {
                    let x = tap as f64 - (taps / 2 - 1) as f64 - offset;
                    let across = x / half;
                    if across.abs() >= 1.0 {
                        return 0.0;
                    }
                    let window = bessel(BETA * (1.0 - across * across).sqrt()) / bessel(BETA);
                    let turn = PI * cutoff * x;
                    let sinc = if turn == 0.0 { 1.0 } else { turn.sin() / turn };
                    sinc * window
                })
                .collect();
            // Every position passes a steady level unchanged.
            let sum: f64 = row.iter().sum();
            weights.extend(row.iter().map(|weight| (weight / sum) as f32));
        }
        Self {
            ratio,
            step: ratio,
            weights,
            taps,
            // Silence before the first sample, so that it comes out at once
            // rather than after half a filter.
            held: vec![0.0; (taps / 2 - 1) * CHANNELS],
            at: 0.0,
        }
    }

    /// Uses the input up faster by `part` of its speed, or slower.
    pub fn set_trim(&mut self, part: f64) {
        self.step = self.ratio * (1.0 + part);
    }

    /// Converts interleaved stereo, appending what is ready to `out`.
    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        self.held.extend_from_slice(input);
        let frames = self.held.len() / CHANNELS;
        while self.at as usize + self.taps <= frames {
            let start = self.at as usize;
            let position = (self.at - start as f64) * PHASES as f64;
            let row = position as usize;
            let between = (position - row as f64) as f32;
            let near = &self.weights[row * self.taps..][..self.taps];
            let far = &self.weights[(row + 1) * self.taps..][..self.taps];
            let window = &self.held[start * CHANNELS..][..self.taps * CHANNELS];
            let (mut left, mut right) = (0.0, 0.0);
            let (window, _) = window.as_chunks::<CHANNELS>();
            for ((frame, near), far) in window.iter().zip(near).zip(far) {
                let weight = near + (far - near) * between;
                left += frame[0] * weight;
                right += frame[1] * weight;
            }
            out.extend([left, right]);
            self.at += self.step;
        }
        let used = (self.at as usize).min(frames);
        self.held.drain(..used * CHANNELS);
        self.at -= used as f64;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{last, level, tone};

    fn converted(from: u32, to: u32, trim: f64, pcm: &[f32]) -> Vec<f32> {
        let mut resampler = Resampler::new(from, to);
        resampler.set_trim(trim);
        let mut out = Vec::new();
        // In uneven pieces, as a device delivers them.
        for piece in pcm.chunks(2 * 331) {
            resampler.process(piece, &mut out);
        }
        out
    }

    #[test]
    fn a_tone_keeps_its_pitch_loudness_and_side_at_every_rate_a_device_has() {
        for rate in [44_100, 48_000, 88_200, 96_000, 192_000] {
            let out = converted(rate, 48_000, 0.0, &tone(rate, 0.5, 440.0, 3000.0, 0.5));
            let frames = out.len() / 2;
            assert!(
                (23_800..=24_000).contains(&frames),
                "{frames} frames from {rate}"
            );
            let steady = last(&out, 18_000);
            for (side, hertz, other) in [(0, 440.0, 3000.0), (1, 3000.0, 440.0)] {
                let right = level(steady, 48_000, side, hertz);
                assert!((right - 0.5).abs() < 0.01, "{rate}: {right} at {hertz} Hz");
                let wrong = level(steady, 48_000, side, other);
                assert!(wrong < 0.01, "{rate}: {wrong} at {other} Hz");
            }
        }
    }

    #[test]
    fn what_the_lower_rate_cannot_hold_is_removed_and_not_folded_back() {
        // 30 kHz recorded at 96 kHz would turn into an audible 18 kHz.
        let out = converted(96_000, 48_000, 0.0, &tone(96_000, 0.3, 30_000.0, 0.0, 0.5));
        let ghost = level(last(&out, 10_000), 48_000, 0, 18_000.0);
        assert!(ghost < 0.001, "{ghost} left of it");
    }

    #[test]
    fn a_trim_changes_how_fast_the_input_is_used_up_and_no_more() {
        let pcm = tone(48_000, 2.0, 440.0, 440.0, 0.5);
        for trim in [-0.005, 0.005] {
            let out = converted(48_000, 48_000, trim, &pcm);
            let expected = 96_000.0 / (1.0 + trim);
            let frames = (out.len() / 2) as f64;
            assert!(
                (frames - expected).abs() < 40.0,
                "{frames} frames, expected {expected}"
            );
            let pitch = 440.0 * (1.0 + trim);
            let steady = last(&out, 48_000);
            assert!((level(steady, 48_000, 0, pitch) - 0.5).abs() < 0.02);
        }
    }

    #[test]
    fn the_first_sample_comes_out_first() {
        let mut resampler = Resampler::new(48_000, 48_000);
        let mut out = Vec::new();
        let mut click = vec![0.0; 200];
        click[0] = 1.0;
        resampler.process(&click, &mut out);
        assert!((out[0] - 0.9).abs() < 0.05, "{}", out[0]);
    }
}
