//! Sound without a sound card: signals to send, ways to measure what arrived,
//! and devices that are only memory. For the tests of this crate and of the
//! crates that put it in a session.

use std::f64::consts::TAU;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use crate::capture::{OpenSource, SoundSource};
use crate::output::{Feed, OpenOutput, SoundOutput};
use crate::ring::Ring;
use crate::{AudioError, CHANNELS};

/// Interleaved stereo with a sine of its own on each side.
pub fn tone(rate: u32, seconds: f64, left: f64, right: f64, amplitude: f64) -> Vec<f32> {
    let frames = (f64::from(rate) * seconds) as usize;
    (0..frames)
        .flat_map(|n| {
            let t = n as f64 / f64::from(rate);
            [left, right].map(|hertz| ((TAU * hertz * t).sin() * amplitude) as f32)
        })
        .collect()
}

/// How much of a sine at `hertz` one side of `pcm` holds, as its amplitude.
pub fn level(pcm: &[f32], rate: u32, side: usize, hertz: f64) -> f64 {
    let (mut re, mut im, mut count) = (0.0, 0.0, 0.0);
    for (n, sample) in pcm.iter().skip(side).step_by(CHANNELS).enumerate() {
        let angle = TAU * hertz * n as f64 / f64::from(rate);
        re += f64::from(*sample) * angle.cos();
        im += f64::from(*sample) * angle.sin();
        count += 1.0;
    }
    2.0 * f64::hypot(re, im) / f64::max(count, 1.0)
}

/// The last `frames` of `pcm`: once whatever was starting up is over.
pub fn last(pcm: &[f32], frames: usize) -> &[f32] {
    &pcm[pcm.len().saturating_sub(frames * CHANNELS)..]
}

/// Numbers that look random and are the same on every run.
#[derive(Debug)]
pub struct Noise(u64);

impl Noise {
    pub fn new(seed: u64) -> Self {
        Self(seed | 1)
    }

    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 32
    }

    pub fn below(&mut self, limit: usize) -> usize {
        self.next() as usize % limit.max(1)
    }

    pub fn fill(&mut self, bytes: &mut [u8]) {
        for byte in bytes {
            *byte = self.next() as u8;
        }
    }
}

/// Whether a pretend device is plugged in, and what it has been through.
#[derive(Debug, Default)]
pub struct Plug {
    out: Mutex<Option<AudioError>>,
    opened: Mutex<u32>,
    quiet: AtomicBool,
}

impl Plug {
    /// Has a source deliver nothing at all from now on, not even silence, as
    /// Windows does while nothing plays.
    pub fn quiet(&self, on: bool) {
        self.quiet.store(on, Ordering::Relaxed);
    }

    pub fn pull(&self, why: AudioError) {
        *self.out.lock().unwrap_or_else(PoisonError::into_inner) = Some(why);
    }

    pub fn put_back(&self) {
        *self.out.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// How often the device has been opened.
    pub fn opened(&self) -> u32 {
        *self.opened.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn check(&self) -> Result<(), AudioError> {
        match &*self.out.lock().unwrap_or_else(PoisonError::into_inner) {
            Some(why) => Err(why.clone()),
            None => Ok(()),
        }
    }

    fn open(&self) -> Result<(), AudioError> {
        self.check()?;
        *self.opened.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        Ok(())
    }
}

/// Stops its thread when it goes away, as closing a device does.
struct Clock(Arc<AtomicBool>);

impl Clock {
    /// Calls `tick` with a number of frames as often as a device at `rate`
    /// would, until it is dropped.
    fn start(rate: u32, mut tick: impl FnMut(usize) + Send + 'static) -> Self {
        const PERIOD: Duration = Duration::from_millis(10);
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        thread::spawn(move || {
            let frames = rate as usize / 100;
            let started = Instant::now();
            for period in 1.. {
                let due = started + PERIOD * period;
                thread::sleep(due.saturating_duration_since(Instant::now()));
                if stopped.load(Ordering::Relaxed) {
                    return;
                }
                tick(frames);
            }
        });
        Self(stop)
    }
}

impl Drop for Clock {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

struct Pretend {
    rate: u32,
    plug: Arc<Plug>,
    _clock: Clock,
}

impl SoundSource for Pretend {
    fn sample_rate(&self) -> u32 {
        self.rate
    }

    fn check(&mut self) -> Result<(), AudioError> {
        self.plug.check()
    }
}

impl SoundOutput for Pretend {
    fn sample_rate(&self) -> u32 {
        self.rate
    }

    fn check(&mut self) -> Result<(), AudioError> {
        self.plug.check()
    }
}

/// A computer playing `pcm`, over and over.
pub fn source(rate: u32, pcm: Vec<f32>, plug: Arc<Plug>) -> OpenSource {
    let pcm: Arc<[f32]> = pcm.into();
    Box::new(move |ring: &Arc<Ring>| {
        plug.open()?;
        let (pcm, ring, heard) = (Arc::clone(&pcm), Arc::clone(ring), Arc::clone(&plug));
        let mut at = 0;
        let clock = Clock::start(rate, move |frames| {
            if heard.quiet.load(Ordering::Relaxed) {
                return;
            }
            let samples: Vec<f32> = (0..frames * CHANNELS)
                .filter_map(|n| pcm.get((at + n) % pcm.len().max(1)).copied())
                .collect();
            at += samples.len();
            ring.push(&samples);
        });
        Ok(Box::new(Pretend {
            rate,
            plug: Arc::clone(&plug),
            _clock: clock,
        }))
    })
}

/// Everything a pretend output device has played.
pub type Played = Arc<Mutex<Vec<f32>>>;

/// An output device at `rate` that writes down what it is given.
pub fn output(rate: u32, played: Played, plug: Arc<Plug>) -> OpenOutput {
    Box::new(move |feed: &Arc<Feed>| {
        plug.open()?;
        let (played, mut filler) = (Arc::clone(&played), feed.filler());
        let mut buffer = Vec::new();
        let clock = Clock::start(rate, move |frames| {
            buffer.resize(frames * CHANNELS, 0.0);
            filler.fill(&mut buffer, CHANNELS);
            played
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .extend_from_slice(&buffer);
        });
        Ok(Box::new(Pretend {
            rate,
            plug: Arc::clone(&plug),
            _clock: clock,
        }))
    })
}
