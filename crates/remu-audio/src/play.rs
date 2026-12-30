//! The controller's half: packets in, sound out.

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender};
use std::sync::Arc;
use std::time::{Duration, Instant};
use std::{io, thread};

use bytes::Bytes;

use crate::codec::Decoder;
use crate::jitter::{JitterBuffer, Next};
use crate::output::{Feed, OpenOutput, SoundOutput};
use crate::resample::Resampler;
use crate::retry::Retry;
use crate::{AudioError, CHANNELS, FRAME_SAMPLES, SAMPLE_RATE};

/// How often the device is topped up, and how often anything is looked at while
/// none is open.
const TICK: Duration = Duration::from_millis(5);
const IDLE_TICK: Duration = Duration::from_millis(50);
/// How far ahead of the device to stay, in milliseconds: the least, what each
/// time it ran short adds, the most, and how much of what was added is given
/// back each second. A busy computer wakes this thread late.
const LEAD: f64 = 30.0;
const LEAD_STEP: f64 = 10.0;
const LEAD_MOST: f64 = 100.0;
const LEAD_SHRINK: f64 = 1.0;
/// A device that wants more than half of this at a time does not get two of
/// its buffers in advance.
const ASKS_MOST: f64 = 400.0;
/// After this long without sound the device is closed. While it is open, the
/// system keeps the computer awake and wireless headphones to itself.
const CLOSE_AFTER: Duration = Duration::from_secs(10);
/// A device that has not asked for a sample in this long is not playing,
/// whatever it says.
const STALLED: Duration = Duration::from_secs(3);
const CHECK_EVERY: Duration = Duration::from_millis(500);
/// Packets on their way from the network to the player.
const QUEUE: usize = 64;

/// One packet, as it came off the network.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SoundPacket {
    pub payload: Bytes,
    pub timestamp: u32,
    pub arrived: Instant,
}

/// How loud the other desk is here. Shared between whoever holds the slider and
/// the device's callback.
#[derive(Debug)]
pub struct Volume {
    percent: AtomicU8,
    muted: AtomicBool,
}

impl Volume {
    pub fn new(percent: u8, muted: bool) -> Self {
        Self {
            percent: AtomicU8::new(percent.min(100)),
            muted: AtomicBool::new(muted),
        }
    }

    pub fn set_percent(&self, percent: u8) {
        self.percent.store(percent.min(100), Ordering::Relaxed);
    }

    pub fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::Relaxed);
    }

    /// What samples are multiplied by. Squared, because loudness is not heard
    /// in proportion: with a plain product everything happens in the bottom
    /// third of the slider.
    pub(crate) fn gain(&self) -> f32 {
        if self.muted.load(Ordering::Relaxed) {
            return 0.0;
        }
        let part = f32::from(self.percent.load(Ordering::Relaxed)) / 100.0;
        part * part
    }
}

/// What became of the sound on this side.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlayStatus {
    Playing,
    /// Tried again until it works, except after [`AudioError::Codec`].
    Failed(AudioError),
}

/// Plays packets on the default output device, on a thread of its own.
/// Dropping it ends both.
#[derive(Debug)]
pub struct SoundPlayer {
    packets: SyncSender<SoundPacket>,
    stop: Arc<AtomicBool>,
}

impl SoundPlayer {
    /// The device is not opened before there is something to play. `report` is
    /// called from the player's thread, once for each change.
    pub fn start(
        open: OpenOutput,
        volume: Arc<Volume>,
        report: impl Fn(PlayStatus) + Send + 'static,
    ) -> io::Result<Self> {
        let (packets, arriving) = sync_channel(QUEUE);
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        thread::Builder::new()
            .name("remu-audio-play".into())
            .spawn(move || {
                if let Err(why) = run(open, volume, &arriving, &stopped, &report) {
                    report(PlayStatus::Failed(why));
                }
            })?;
        Ok(Self { packets, stop })
    }

    /// Ends it without waiting to be dropped.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    /// Takes packets for the player from any thread, without ever waiting: with
    /// the queue full the packet is lost, as if the network had lost it.
    pub fn feed(&self) -> impl Fn(SoundPacket) + Send + Sync + 'static {
        let packets = self.packets.clone();
        move |packet| {
            let _ = packets.try_send(packet);
        }
    }
}

impl Drop for SoundPlayer {
    fn drop(&mut self) {
        self.stop();
    }
}

/// From packets to samples at the device's rate.
struct Playback {
    jitter: JitterBuffer,
    decoder: Decoder,
    resampler: Resampler,
    frame: [f32; FRAME_SAMPLES],
    ready: Vec<f32>,
}

impl Playback {
    fn new() -> Result<Self, AudioError> {
        Ok(Self {
            jitter: JitterBuffer::new(),
            decoder: Decoder::new()?,
            resampler: Resampler::new(SAMPLE_RATE, SAMPLE_RATE),
            frame: [0.0; FRAME_SAMPLES],
            ready: Vec::new(),
        })
    }

    /// A device was opened that wants samples at `rate`.
    fn start(&mut self, rate: u32) {
        self.resampler = Resampler::new(SAMPLE_RATE, rate);
    }

    /// The next 20 ms, or `None` while there is nothing to play. `queued` and
    /// `lead` are in milliseconds; see [`JitterBuffer::next`].
    fn next(&mut self, now: Instant, queued: f64, lead: f64) -> Result<Option<&[f32]>, AudioError> {
        match self.jitter.next(now, queued, lead) {
            Next::Frame { packet, starts } => {
                self.decoder.decode(Some(&packet), &mut self.frame)?;
                if starts {
                    fade(&mut self.frame[..FRAME_SAMPLES / 4], true);
                }
            }
            Next::Hidden { ends } => {
                self.decoder.decode(None, &mut self.frame)?;
                if ends {
                    fade(&mut self.frame, false);
                }
            }
            Next::Silence => return Ok(None),
        }
        self.resampler.set_trim(self.jitter.trim(lead));
        self.ready.clear();
        self.resampler.process(&self.frame, &mut self.ready);
        Ok(Some(&self.ready))
    }
}

/// Sound that begins or breaks off in the middle of a wave clicks.
fn fade(samples: &mut [f32], rising: bool) {
    let (frames, _) = samples.as_chunks_mut::<CHANNELS>();
    let count = frames.len() as f32;
    for (n, frame) in frames.iter_mut().enumerate() {
        let part = (n as f32 + 0.5) / count;
        let gain = if rising { part } else { 1.0 - part };
        frame.iter_mut().for_each(|sample| *sample *= gain);
    }
}

/// An open device, and what the player keeps count of about it.
struct Device {
    output: Box<dyn SoundOutput>,
    feed: Arc<Feed>,
    lead: f64,
    filled: Instant,
    calls: u32,
    called: Instant,
    short: u32,
    checked: Instant,
    /// Since when nothing has been played on it.
    quiet: Option<Instant>,
}

impl Device {
    fn open(open: &mut OpenOutput, volume: &Arc<Volume>, now: Instant) -> Result<Self, AudioError> {
        let feed = Arc::new(Feed::new(Arc::clone(volume)));
        Ok(Self {
            output: open(&feed)?,
            feed,
            lead: LEAD,
            filled: now,
            calls: 0,
            called: now,
            short: 0,
            checked: now,
            quiet: None,
        })
    }

    fn millis(&self, samples: usize) -> f64 {
        samples as f64 / CHANNELS as f64 * 1000.0 / f64::from(self.output.sample_rate())
    }

    /// Whether it is still there and still taking samples.
    fn check(&mut self, now: Instant) -> Result<(), AudioError> {
        if now < self.checked + CHECK_EVERY {
            return Ok(());
        }
        self.checked = now;
        let calls = self.feed.calls.load(Ordering::Relaxed);
        if calls != self.calls {
            (self.calls, self.called) = (calls, now);
        } else if now > self.called + STALLED {
            return Err(AudioError::NoDevice);
        }
        self.output.check()
    }

    /// Tops the device up.
    fn fill(&mut self, playback: &mut Playback, now: Instant) -> Result<(), AudioError> {
        let passed = now.saturating_duration_since(self.filled).as_secs_f64();
        self.filled = now;
        self.lead = (self.lead - LEAD_SHRINK * passed).max(LEAD);
        let short = self.feed.short.load(Ordering::Relaxed);
        if short != self.short && self.quiet.is_none() {
            self.lead = (self.lead + LEAD_STEP).min(LEAD_MOST);
        }
        self.short = short;
        let asks = self.millis(self.feed.frames.load(Ordering::Relaxed) as usize * CHANNELS);
        let lead = self.lead.max((2.0 * asks).min(ASKS_MOST));
        loop {
            let queued = self.millis(self.feed.ring.len());
            if queued >= lead {
                return Ok(());
            }
            let Some(samples) = playback.next(now, queued, lead)? else {
                self.quiet.get_or_insert(now);
                return Ok(());
            };
            self.quiet = None;
            if !self.feed.ring.push(samples) {
                return Ok(());
            }
        }
    }
}

fn run(
    mut open: OpenOutput,
    volume: Arc<Volume>,
    arriving: &Receiver<SoundPacket>,
    stop: &AtomicBool,
    report: &dyn Fn(PlayStatus),
) -> Result<(), AudioError> {
    let mut playback = Playback::new()?;
    let mut retry = Retry::new();
    let mut device: Option<Device> = None;
    loop {
        let wait = if device.is_some() { TICK } else { IDLE_TICK };
        let first = match arriving.recv_timeout(wait) {
            Ok(packet) => Some(packet),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        };
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        for packet in first.into_iter().chain(arriving.try_iter()) {
            playback
                .jitter
                .push(packet.timestamp, packet.payload, packet.arrived);
        }

        let now = Instant::now();
        if device.is_none() && !playback.jitter.is_empty() && retry.due(now) {
            match Device::open(&mut open, &volume, now) {
                Ok(opened) => {
                    tracing::debug!(rate = opened.output.sample_rate(), "playing sound");
                    playback.start(opened.output.sample_rate());
                    retry.opened(now);
                    device = Some(opened);
                }
                Err(why) => {
                    tracing::debug!(%why, "could not open a sound output");
                    if let Some(why) = retry.failed(why, now) {
                        report(PlayStatus::Failed(why));
                    }
                }
            }
        }
        let Some(current) = device.as_mut() else {
            continue;
        };
        if let Err(why) = current.check(now) {
            tracing::debug!(%why, "the sound output stopped; opening it again");
            device = None;
            playback.jitter.restart();
            if let Some(why) = retry.failed(why, now) {
                report(PlayStatus::Failed(why));
            }
            continue;
        }
        if retry.works(now) {
            report(PlayStatus::Playing);
        }
        current.fill(&mut playback, now)?;
        if current.quiet.is_some_and(|since| now > since + CLOSE_AFTER) {
            tracing::debug!("nothing to play; letting go of the sound output");
            device = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{last, level, output, source, tone, Noise, Played, Plug};
    use crate::SoundSender;
    use std::sync::Mutex;

    /// Packets of a tone at `hertz`, `seconds` long.
    fn packets(hertz: f64, seconds: f64) -> Vec<Bytes> {
        let mut encoder = crate::codec::Encoder::new(96_000).unwrap();
        let mut out = [0; crate::MAX_PACKET];
        tone(SAMPLE_RATE, seconds, hertz, hertz, 0.3)
            .as_chunks::<FRAME_SAMPLES>()
            .0
            .iter()
            .map(|frame| {
                let length = encoder.encode(frame, &mut out);
                Bytes::copy_from_slice(&out[..length.unwrap().unwrap()])
            })
            .collect()
    }

    /// Plays `packets` for a device whose clock runs `fast` times as fast as
    /// the host's, in pretend time, with each arriving up to `jitter`
    /// milliseconds late.
    fn simulated(packets: &[Bytes], fast: f64, jitter: usize) -> (Vec<f32>, usize, f64) {
        let mut noise = Noise::new(5);
        let mut playback = Playback::new().unwrap();
        playback.start(SAMPLE_RATE);
        let start = Instant::now();
        let at = |ms: f64| start + Duration::from_secs_f64(ms / 1000.0);
        let mut arrivals: Vec<(f64, u32)> = (0..packets.len() as u32)
            .map(|n| {
                let late = noise.below(jitter + 1) as f64;
                (f64::from(n) * 20.0 + late, n)
            })
            .collect();
        arrivals.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut arrivals = arrivals.into_iter().peekable();
        let (mut out, mut short, mut queued) = (Vec::new(), 0, 0.0);
        let mut now = 0.0;
        while arrivals.peek().is_some() {
            while let Some((ms, n)) = arrivals.next_if(|(ms, _)| *ms <= now) {
                let packet = packets[n as usize].clone();
                playback.jitter.push(n * 960, packet, at(ms));
            }
            while queued < LEAD {
                let Some(samples) = playback.next(at(now), queued, LEAD).unwrap() else {
                    break;
                };
                queued += samples.len() as f64 / 96.0;
                out.extend_from_slice(samples);
            }
            queued -= TICK.as_secs_f64() * 1000.0 * fast;
            if queued < 0.0 {
                short += usize::from(!out.is_empty());
                queued = 0.0;
            }
            now += TICK.as_secs_f64() * 1000.0;
        }
        (out, short, playback.jitter.trim(LEAD))
    }

    #[test]
    fn clocks_that_disagree_are_followed_for_as_long_as_it_takes() {
        // Far further apart than two sound cards are: 90 ms in a minute, which
        // is more than is held in reserve.
        let packets = packets(440.0, 60.0);
        for fast in [1.0 - 1500e-6, 1.0 + 1500e-6] {
            let (out, short, trim) = simulated(&packets, fast, 4);
            assert_eq!(short, 0, "at {fast} it ran dry");
            // A slow device leaves the sound piling up, so it is played faster.
            let expected = 1.0 / fast - 1.0;
            assert!((trim - expected).abs() < 5e-4, "{trim} at {fast}");
            let held = level(last(&out, 4_800), SAMPLE_RATE, 0, 440.0);
            assert!((held - 0.3).abs() < 0.05, "{held} left of the tone");
        }
    }

    #[test]
    fn an_uneven_network_is_ridden_out_once_it_is_known() {
        let (out, short, _) = simulated(&packets(440.0, 60.0), 1.0, 50);
        assert!(short <= 3, "it ran dry {short} times in a minute");
        assert!(level(last(&out, 48_000), SAMPLE_RATE, 0, 440.0) > 0.25);
    }

    fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
        let until = Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(Instant::now() < until, "never happened: {what}");
            thread::sleep(Duration::from_millis(10));
        }
    }

    /// A host and a controller in one process, with memory for sound cards.
    struct Pair {
        _sender: SoundSender,
        _player: SoundPlayer,
        played: Played,
        host: Arc<Plug>,
        controller: Arc<Plug>,
        volume: Arc<Volume>,
        said: Arc<Mutex<Vec<PlayStatus>>>,
    }

    fn pair(source_rate: u32, output_rate: u32) -> Pair {
        let (host, controller) = (Arc::new(Plug::default()), Arc::new(Plug::default()));
        let (played, said) = (Played::default(), Arc::new(Mutex::new(Vec::new())));
        let volume = Arc::new(Volume::new(100, false));
        let heard = Arc::clone(&said);
        let player = SoundPlayer::start(
            output(output_rate, Arc::clone(&played), Arc::clone(&controller)),
            Arc::clone(&volume),
            move |status| heard.lock().unwrap().push(status),
        )
        .unwrap();
        let feed = player.feed();
        let pcm = tone(source_rate, 1.0, 440.0, 1320.0, 0.3);
        let sender = SoundSender::start(
            source(source_rate, pcm, Arc::clone(&host)),
            96_000,
            move |sound| {
                feed(SoundPacket {
                    payload: sound.payload,
                    timestamp: sound.timestamp,
                    arrived: Instant::now(),
                });
                true
            },
            |_| {},
        )
        .unwrap();
        Pair {
            _sender: sender,
            _player: player,
            played,
            host,
            controller,
            volume,
            said,
        }
    }

    impl Pair {
        /// The loudness of the left tone just now. Over no more than a moment,
        /// because the pitch moves by up to half a percent.
        fn hears(&self, rate: u32) -> f64 {
            let played = self.played.lock().unwrap();
            level(last(&played, rate as usize / 20), rate, 0, 440.0)
        }
    }

    #[test]
    fn what_one_computer_plays_is_heard_on_the_other_at_any_pair_of_rates() {
        let pair = pair(44_100, 96_000);
        wait_for("the tone arriving", || {
            (pair.hears(96_000) - 0.3).abs() < 0.04
        });
        wait_for("it being said", || {
            *pair.said.lock().unwrap() == [PlayStatus::Playing]
        });
        pair.volume.set_muted(true);
        wait_for("silence", || pair.hears(96_000) < 0.001);
        pair.volume.set_muted(false);
        pair.volume.set_percent(50);
        wait_for("a quarter of the loudness", || {
            (pair.hears(96_000) - 0.075).abs() < 0.01
        });
    }

    #[test]
    fn headphones_pulled_out_are_silence_a_message_and_then_sound_again() {
        let pair = pair(48_000, 48_000);
        wait_for("the tone arriving", || pair.hears(48_000) > 0.25);
        pair.controller.pull(AudioError::NoDevice);
        wait_for("it being said", || {
            pair.said
                .lock()
                .unwrap()
                .contains(&PlayStatus::Failed(AudioError::NoDevice))
        });
        pair.controller.put_back();
        pair.played.lock().unwrap().clear();
        wait_for("the tone coming back", || pair.hears(48_000) > 0.25);
        wait_for("that being said too", || {
            pair.said.lock().unwrap().last() == Some(&PlayStatus::Playing)
        });
        let failures = pair
            .said
            .lock()
            .unwrap()
            .iter()
            .filter(|s| **s != PlayStatus::Playing)
            .count();
        assert_eq!(failures, 1, "said once, however often it was tried");
    }

    #[test]
    fn the_device_is_opened_for_sound_and_not_for_a_session() {
        let pair = pair(48_000, 48_000);
        pair.host.quiet(true);
        // At most the few packets from before it went quiet.
        thread::sleep(Duration::from_millis(300));
        let (player, plug) = {
            let plug = Arc::new(Plug::default());
            let player = SoundPlayer::start(
                output(48_000, Played::default(), Arc::clone(&plug)),
                Arc::new(Volume::new(100, false)),
                |_| {},
            );
            (player.unwrap(), plug)
        };
        thread::sleep(Duration::from_millis(200));
        assert_eq!(plug.opened(), 0);
        player.feed()(SoundPacket {
            payload: packets(440.0, 0.02).remove(0),
            timestamp: 0,
            arrived: Instant::now(),
        });
        wait_for("the device being opened", || plug.opened() == 1);
    }
}
