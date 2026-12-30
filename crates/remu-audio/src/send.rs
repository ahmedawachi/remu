//! The host's half: what its computer plays, in packets.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use std::{io, thread};

use bytes::Bytes;

use crate::capture::{OpenSource, SoundSource};
use crate::codec::Encoder;
use crate::resample::Resampler;
use crate::retry::Retry;
use crate::ring::Ring;
use crate::{AudioError, FRAME, FRAME_SAMPLES, FRAME_TIME, MAX_PACKET, SAMPLE_RATE};

/// How often captured sound is picked up. Half a packet, so that a packet is
/// never held back by more than that.
const TICK: Duration = Duration::from_millis(10);
/// The loudest a sample may be and still count as silence: 80 dB below full.
const SILENCE: f32 = 1e-4;
/// Silent packets sent before sending stops, half a second. It is what covers
/// the end of an echo.
const SILENT_PACKETS: u32 = 25;
/// A source that has delivered nothing for this long has nothing to deliver.
/// Windows does that whenever no program plays; it is not a fault. Shorter than
/// that, it may as well be a busy computer that delivers late.
const DRY: Duration = Duration::from_millis(60);
const CHECK_EVERY: Duration = Duration::from_millis(500);
/// Room for more than a second of stereo at 48 kHz.
const RING: usize = 1 << 17;

/// One packet for the network.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncodedSound {
    pub payload: Bytes,
    /// In samples. It moves on through a pause, in which nothing is sent.
    pub timestamp: u32,
    /// The first packet after a pause.
    pub marker: bool,
}

/// What became of the capture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendStatus {
    /// Captured, and sent whenever something plays.
    Sending,
    /// Tried again until it works, except after [`AudioError::Codec`].
    Failed(AudioError),
}

/// Captures what this computer plays and encodes it, on a thread of its own.
/// Dropping it ends both the thread and the capture.
#[derive(Debug)]
pub struct SoundSender {
    stop: Arc<AtomicBool>,
}

impl SoundSender {
    /// `bitrate` is in bits a second. `send` gets each packet, must not wait,
    /// and answers false once nobody wants any more; `report` is called once
    /// for each change. Both are called from the sender's thread.
    pub fn start(
        open: OpenSource,
        bitrate: i32,
        send: impl FnMut(EncodedSound) -> bool + Send + 'static,
        report: impl Fn(SendStatus) + Send + 'static,
    ) -> io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        thread::Builder::new()
            .name("remu-audio-send".into())
            .spawn(move || {
                if let Err(why) = run(open, bitrate, send, &stopped, &report) {
                    report(SendStatus::Failed(why));
                }
            })?;
        Ok(Self { stop })
    }

    /// Ends it without waiting to be dropped.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Drop for SoundSender {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Cuts sound into packets and leaves out the silent ones.
struct Packer {
    encoder: Encoder,
    /// Samples short of a whole packet.
    pending: Vec<f32>,
    timestamp: u32,
    silent: u32,
    /// Nothing has been sent since the last pause began.
    paused: bool,
}

impl Packer {
    fn new(bitrate: i32, timestamp: u32) -> Result<Self, AudioError> {
        Ok(Self {
            encoder: Encoder::new(bitrate)?,
            pending: Vec::with_capacity(2 * FRAME_SAMPLES),
            timestamp,
            silent: 0,
            paused: true,
        })
    }

    fn push(
        &mut self,
        samples: &[f32],
        send: &mut impl FnMut(EncodedSound) -> bool,
    ) -> Result<bool, AudioError> {
        let mut pending = std::mem::take(&mut self.pending);
        pending.extend_from_slice(samples);
        let (frames, rest) = pending.as_chunks::<FRAME_SAMPLES>();
        let mut wanted = true;
        for frame in frames {
            wanted &= self.frame(frame, send)?;
        }
        self.pending.extend_from_slice(rest);
        Ok(wanted)
    }

    fn frame(
        &mut self,
        pcm: &[f32; FRAME_SAMPLES],
        send: &mut impl FnMut(EncodedSound) -> bool,
    ) -> Result<bool, AudioError> {
        let timestamp = self.timestamp;
        self.timestamp = timestamp.wrapping_add(FRAME as u32);
        if pcm.iter().any(|sample| sample.abs() > SILENCE) {
            self.silent = 0;
        } else {
            self.silent = self.silent.saturating_add(1);
            // Nothing before it needs covering either.
            if self.paused || self.silent > SILENT_PACKETS {
                self.paused = true;
                return Ok(true);
            }
        }
        let mut packet = [0; MAX_PACKET];
        let Some(length) = self.encoder.encode(pcm, &mut packet)? else {
            return Ok(true);
        };
        Ok(send(EncodedSound {
            payload: Bytes::copy_from_slice(&packet[..length]),
            timestamp,
            marker: std::mem::take(&mut self.paused),
        }))
    }

    /// The source has delivered nothing for `time`, all of it now over. What is
    /// left of the last packet goes out padded with silence.
    fn skip(
        &mut self,
        time: Duration,
        send: &mut impl FnMut(EncodedSound) -> bool,
    ) -> Result<bool, AudioError> {
        let mut frames = (time.as_micros() / FRAME_TIME.as_micros()) as u32;
        let mut wanted = true;
        if !self.pending.is_empty() {
            let mut last = [0.0; FRAME_SAMPLES];
            last[..self.pending.len()].copy_from_slice(&self.pending);
            self.pending.clear();
            wanted = self.frame(&last, send)?;
            frames = frames.saturating_sub(1);
        }
        self.timestamp = self
            .timestamp
            .wrapping_add(frames.wrapping_mul(FRAME as u32));
        self.paused = true;
        Ok(wanted)
    }
}

/// An open capture, the ring it fills, and the way from its rate to ours.
struct Capture {
    source: Box<dyn SoundSource>,
    ring: Arc<Ring>,
    resampler: Option<Resampler>,
    checked: Instant,
}

impl Capture {
    fn open(open: &mut OpenSource, now: Instant) -> Result<Self, AudioError> {
        let ring = Arc::new(Ring::new(RING));
        let source = open(&ring)?;
        let rate = source.sample_rate();
        tracing::debug!(rate, "capturing this computer's sound");
        Ok(Self {
            source,
            ring,
            resampler: (rate != SAMPLE_RATE).then(|| Resampler::new(rate, SAMPLE_RATE)),
            checked: now,
        })
    }

    /// What has been captured since last time, at our rate.
    fn take(&mut self, samples: &mut Vec<f32>, converted: &mut Vec<f32>) -> bool {
        samples.resize(self.ring.len(), 0.0);
        let count = self.ring.pop(samples);
        samples.truncate(count);
        if let Some(resampler) = &mut self.resampler {
            converted.clear();
            resampler.process(samples, converted);
            std::mem::swap(samples, converted);
        }
        count > 0
    }

    /// Whether it still works, if it is time to ask.
    fn check(&mut self, now: Instant) -> Result<(), AudioError> {
        if now < self.checked + CHECK_EVERY {
            return Ok(());
        }
        self.checked = now;
        self.source.check()
    }
}

fn run(
    mut open: OpenSource,
    bitrate: i32,
    mut send: impl FnMut(EncodedSound) -> bool,
    stop: &AtomicBool,
    report: &dyn Fn(SendStatus),
) -> Result<(), AudioError> {
    // Anything will do, and a clock is at hand.
    let first = std::time::UNIX_EPOCH
        .elapsed()
        .map_or(0, |since| since.subsec_nanos());
    let mut packer = Packer::new(bitrate, first)?;
    let mut retry = Retry::new();
    let mut capture: Option<Capture> = None;
    // Everything before this has been given a timestamp.
    let mut covered = Instant::now();
    let (mut samples, mut converted) = (Vec::new(), Vec::new());
    while !stop.load(Ordering::Relaxed) {
        let now = Instant::now();
        if capture.is_none() && retry.due(now) {
            match Capture::open(&mut open, now) {
                Ok(opened) => {
                    retry.opened(now);
                    capture = Some(opened);
                }
                Err(why) => {
                    tracing::debug!(%why, "could not capture this computer's sound");
                    if let Some(why) = retry.failed(why, now) {
                        report(SendStatus::Failed(why));
                    }
                }
            }
        }
        if let Some(current) = capture.as_mut() {
            if current.take(&mut samples, &mut converted) {
                covered = now;
                if !packer.push(&samples, &mut send)? {
                    return Ok(());
                }
            }
            if let Err(why) = current.check(now) {
                tracing::debug!(%why, "capturing sound stopped; starting it again");
                capture = None;
                if let Some(why) = retry.failed(why, now) {
                    report(SendStatus::Failed(why));
                }
            } else if retry.works(now) {
                report(SendStatus::Sending);
            }
        }
        let dry = now.saturating_duration_since(covered);
        if dry >= DRY {
            let whole = dry.as_micros() / FRAME_TIME.as_micros() * FRAME_TIME.as_micros();
            let whole = Duration::from_micros(whole as u64);
            if !packer.skip(whole, &mut send)? {
                return Ok(());
            }
            covered += whole;
        }
        thread::sleep(TICK);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{source, tone, Plug};
    use std::sync::Mutex;

    fn packed(packer: &mut Packer, samples: &[f32]) -> Vec<EncodedSound> {
        let mut sent = Vec::new();
        packer
            .push(samples, &mut |sound| {
                sent.push(sound);
                true
            })
            .unwrap();
        sent
    }

    #[test]
    fn sound_in_uneven_pieces_becomes_packets_with_no_gap_between_them() {
        let mut packer = Packer::new(96_000, u32::MAX - 1_000).unwrap();
        let sent: Vec<_> = tone(SAMPLE_RATE, 1.0, 440.0, 440.0, 0.3)
            .chunks(2 * 441)
            .flat_map(|piece| packed(&mut packer, piece))
            .collect();
        assert_eq!(sent.len(), 50);
        for (one, next) in sent.iter().zip(&sent[1..]) {
            assert_eq!(next.timestamp.wrapping_sub(one.timestamp), 960);
        }
        assert!(sent[0].marker && !sent[1].marker);
    }

    #[test]
    fn silence_is_sent_for_half_a_second_and_then_costs_nothing() {
        let mut packer = Packer::new(96_000, 0).unwrap();
        assert!(
            packed(&mut packer, &vec![0.0; 100 * FRAME_SAMPLES]).is_empty(),
            "nothing has been played yet"
        );
        let sound = tone(SAMPLE_RATE, 0.2, 440.0, 440.0, 0.3);
        assert_eq!(packed(&mut packer, &sound)[0].timestamp, 100 * 960);
        let quiet = packed(&mut packer, &vec![1e-5; 500 * FRAME_SAMPLES]);
        assert_eq!(quiet.len(), SILENT_PACKETS as usize);

        let again = packed(&mut packer, &sound);
        assert!(again[0].marker, "the first after a pause");
        assert_eq!(again[0].timestamp, (100 + 10 + 500) * 960);
    }

    #[test]
    fn a_source_that_says_nothing_moves_the_time_on_and_sends_the_rest() {
        let mut packer = Packer::new(96_000, 0).unwrap();
        let sound = tone(SAMPLE_RATE, 0.05, 440.0, 440.0, 0.3);
        assert_eq!(packed(&mut packer, &sound).len(), 2);
        let mut sent = Vec::new();
        let mut send = |sound| {
            sent.push(sound);
            true
        };
        packer.skip(Duration::from_millis(60), &mut send).unwrap();
        packer.skip(Duration::from_secs(10), &mut send).unwrap();
        assert_eq!(sent.len(), 1, "the half packet that was left");
        assert_eq!(sent[0].timestamp, 2 * 960);
        let again = packed(&mut packer, &tone(SAMPLE_RATE, 0.02, 440.0, 440.0, 0.3));
        assert_eq!(again[0].timestamp, (2 + 3 + 500) * 960);
        assert!(again[0].marker);
    }

    #[test]
    fn a_device_that_comes_and_goes_is_reported_and_picked_up_again() {
        let (plug, sent) = (Arc::new(Plug::default()), Arc::new(Mutex::new(0)));
        let said = Arc::new(Mutex::new(Vec::new()));
        plug.pull(AudioError::NoDevice);
        let (count, heard) = (Arc::clone(&sent), Arc::clone(&said));
        let sender = SoundSender::start(
            source(
                48_000,
                tone(48_000, 1.0, 440.0, 440.0, 0.3),
                Arc::clone(&plug),
            ),
            96_000,
            move |_| {
                *count.lock().unwrap() += 1;
                true
            },
            move |status| heard.lock().unwrap().push(status),
        )
        .unwrap();
        let wait_for = |done: &dyn Fn() -> bool| {
            let until = Instant::now() + Duration::from_secs(10);
            while !done() {
                assert!(Instant::now() < until, "{:?}", said.lock().unwrap());
                thread::sleep(Duration::from_millis(10));
            }
        };
        wait_for(&|| !said.lock().unwrap().is_empty());
        assert_eq!(*sent.lock().unwrap(), 0);
        plug.put_back();
        wait_for(&|| said.lock().unwrap().len() == 2);
        assert_eq!(
            *said.lock().unwrap(),
            [
                SendStatus::Failed(AudioError::NoDevice),
                SendStatus::Sending
            ]
        );
        assert!(*sent.lock().unwrap() > 20);

        drop(sender);
        thread::sleep(Duration::from_millis(100));
        let after = *sent.lock().unwrap();
        thread::sleep(Duration::from_millis(200));
        assert_eq!(*sent.lock().unwrap(), after, "dropping it ends it");
    }
}
