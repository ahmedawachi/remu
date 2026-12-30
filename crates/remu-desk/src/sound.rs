//! What a session does about sound: the host's computer is heard on the
//! controller's.
//!
//! This is the glue between a session and [`remu_audio`], which does the work
//! on threads of its own. The engine tells it what the settings and the other
//! desk say; what came of that is asked for with [`SessionSound::news`].
//!
//! Nothing in here can end a session, and nothing in here waits.

use std::fs::OpenOptions;
use std::path::PathBuf;
use std::sync::Arc;

use remu_audio::capture::{system_sound, OpenSource};
use remu_audio::output::{default_output, OpenOutput};
use remu_audio::{
    AudioError, PlayStatus, SendStatus, SoundPacket, SoundPlayer, SoundSender, Volume,
};
use remu_proto::{ControlMessage, Quality, SessionId, Settings, SoundError, SoundState};
use remu_session::{PeerSession, SessionError, TapEvent};
use tokio::sync::mpsc;

/// Packets on their way from the encoder to the network: a third of a second.
/// Past that the link cannot take them, and older sound is worth nothing.
const PACKETS: usize = 16;

/// Whether the host's computer is heard, as the screens on both desks put it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum SoundUi {
    /// Too early to say.
    #[default]
    Unknown,
    /// Whatever the host's computer plays is heard on the controller's.
    On,
    /// The host's user does not share it.
    Off,
    /// The other desk's Remu is from before there was sound.
    Older,
    /// The host cannot capture its sound.
    Failed(SoundError),
    /// Controller side: this computer cannot play it, and why.
    NoOutput(String),
    /// Controller side: the shared desk is this same computer.
    SameComputer,
}

/// Something one of the sound threads reports, tagged with its session on its
/// way to the engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SoundEvent {
    Capture(SendStatus),
    Playback(PlayStatus),
}

pub(crate) type SoundEvents = mpsc::UnboundedSender<(SessionId, SoundEvent)>;

/// What has changed since it was last asked for.
#[derive(Debug, PartialEq)]
pub(crate) struct News {
    pub shown: SoundUi,
    /// Host side: for the controller.
    pub message: Option<ControlMessage>,
    /// For this desk's user, who would otherwise wonder.
    pub toast: Option<String>,
}

/// The sound cards, for the tests to put others in their place.
struct Devices {
    source: Box<dyn Fn() -> OpenSource + Send + Sync>,
    output: Box<dyn Fn() -> OpenOutput + Send + Sync>,
}

impl Devices {
    fn real() -> Self {
        Self {
            source: Box::new(system_sound),
            output: Box::new(default_output),
        }
    }
}

pub(crate) struct SessionSound {
    id: SessionId,
    devices: Devices,
    side: Side,
    /// The two desks have agreed on a track. `None` until the channels open.
    agreed: Option<bool>,
    told: SoundUi,
    toasted: bool,
}

enum Side {
    Host {
        /// Held so that a controller on this computer finds it.
        _here: Option<Marker>,
        capture: Option<SoundSender>,
        /// The setting, as the capture was last told.
        shared: bool,
        failed: Option<SoundError>,
    },
    Controller {
        player: Option<SoundPlayer>,
        volume: Arc<Volume>,
        /// What the host allows, and what it says became of it.
        shared: bool,
        failed: Option<SoundError>,
        /// Why this computer cannot play it.
        silent: Option<AudioError>,
        same_computer: bool,
    },
}

impl SessionSound {
    pub fn new(id: SessionId, controller: bool) -> Self {
        Self::with(id, controller, Devices::real())
    }

    fn with(id: SessionId, controller: bool, devices: Devices) -> Self {
        let side = if controller {
            Side::Controller {
                player: None,
                volume: Arc::new(Volume::new(100, false)),
                shared: true,
                failed: None,
                silent: None,
                same_computer: false,
            }
        } else {
            Side::Host {
                _here: Marker::put(id),
                capture: None,
                shared: false,
                failed: None,
            }
        };
        Self {
            id,
            devices,
            side,
            agreed: None,
            told: SoundUi::Unknown,
            toasted: false,
        }
    }

    /// The channels are open, so the session is really there: a host starts
    /// sharing, a controller listening.
    pub fn open(&mut self, peer: &Arc<PeerSession>, settings: &Settings, events: &SoundEvents) {
        let agreed = peer.sound_negotiated();
        self.agreed = Some(agreed);
        if let Side::Controller {
            player,
            same_computer,
            volume,
            silent,
            ..
        } = &mut self.side
        {
            volume.set_percent(settings.sound_volume);
            volume.set_muted(settings.sound_muted);
            *same_computer = Marker::path(self.id).exists();
            if !agreed || *same_computer {
                return;
            }
            match listen(peer, (self.devices.output)(), volume, self.id, events) {
                Ok(started) => *player = Some(started),
                Err(err) => *silent = Some(AudioError::Backend(err.to_string())),
            }
        } else {
            self.apply(peer, settings, events);
        }
    }

    /// Settings were saved: the host's switch, or the controller's volume.
    pub fn apply(&mut self, peer: &Arc<PeerSession>, settings: &Settings, events: &SoundEvents) {
        match &mut self.side {
            Side::Controller { volume, .. } => {
                volume.set_percent(settings.sound_volume);
                volume.set_muted(settings.sound_muted);
            }
            Side::Host {
                capture,
                shared,
                failed,
                ..
            } => {
                if self.agreed != Some(true) || *shared == settings.share_sound {
                    return;
                }
                *shared = settings.share_sound;
                *failed = None;
                // Off means that nothing is captured, not that it is captured
                // and thrown away.
                *capture = None;
                if *shared {
                    let bitrate = bitrate(settings.quality);
                    match share(peer, (self.devices.source)(), bitrate, self.id, events) {
                        Ok(started) => *capture = Some(started),
                        Err(err) => {
                            tracing::warn!(%err, "could not start sharing sound");
                            *failed = Some(SoundError::CaptureFailed);
                        }
                    }
                }
            }
        }
    }

    /// One of the threads reports.
    pub fn on_event(&mut self, event: SoundEvent) {
        match (&mut self.side, event) {
            (
                Side::Host {
                    shared: true,
                    failed,
                    ..
                },
                SoundEvent::Capture(status),
            ) => {
                *failed = match status {
                    SendStatus::Sending => None,
                    SendStatus::Failed(why) => {
                        tracing::info!(%why, "this computer's sound is not being shared");
                        Some(reason(&why))
                    }
                }
            }
            (Side::Controller { silent, .. }, SoundEvent::Playback(status)) => {
                *silent = match status {
                    PlayStatus::Playing => None,
                    PlayStatus::Failed(why) => {
                        tracing::info!(%why, "the other desk's sound cannot be played");
                        Some(why)
                    }
                }
            }
            // From a capture that has been switched off since.
            _ => {}
        }
    }

    /// Controller side: the host said what it allows.
    pub fn permitted(&mut self, sound: bool) {
        if let Side::Controller { shared, .. } = &mut self.side {
            *shared = sound;
        }
    }

    /// Controller side: the host said what became of its sound.
    pub fn host_says(&mut self, state: SoundState, reason: Option<SoundError>) {
        if let Side::Controller { shared, failed, .. } = &mut self.side {
            match state {
                SoundState::On => (*shared, *failed) = (true, None),
                SoundState::Off => (*shared, *failed) = (false, None),
                SoundState::Failed => *failed = Some(reason.unwrap_or(SoundError::Other)),
                SoundState::Other => {}
            }
        }
    }

    /// Ends capturing and playing at once, ahead of the session.
    pub fn stop(&self) {
        match &self.side {
            Side::Host { capture, .. } => {
                if let Some(capture) = capture {
                    capture.stop();
                }
            }
            Side::Controller { player, .. } => {
                if let Some(player) = player {
                    player.stop();
                }
            }
        }
    }

    fn state(&self) -> SoundUi {
        match (self.agreed, &self.side) {
            (None, _) => SoundUi::Unknown,
            (Some(false), _) => SoundUi::Older,
            (
                _,
                Side::Controller {
                    same_computer: true,
                    ..
                },
            ) => SoundUi::SameComputer,
            (_, Side::Host { shared: false, .. } | Side::Controller { shared: false, .. }) => {
                SoundUi::Off
            }
            (
                _,
                Side::Host {
                    failed: Some(why), ..
                }
                | Side::Controller {
                    failed: Some(why), ..
                },
            ) => SoundUi::Failed(*why),
            (
                _,
                Side::Controller {
                    silent: Some(why), ..
                },
            ) => SoundUi::NoOutput(why.to_string()),
            _ => SoundUi::On,
        }
    }

    /// What there is to say, if anything has changed since the last time.
    pub fn news(&mut self) -> Option<News> {
        let shown = self.state();
        if shown == self.told {
            return None;
        }
        self.told = shown.clone();
        let host = matches!(self.side, Side::Host { .. });
        let say = |state, reason| Some(ControlMessage::Sound { state, reason });
        let message = match &shown {
            SoundUi::On if host => say(SoundState::On, None),
            SoundUi::Off if host => say(SoundState::Off, None),
            SoundUi::Failed(why) if host => say(SoundState::Failed, Some(*why)),
            _ => None,
        };
        // Once a session, and only for what this user can do something about.
        // What the host cannot do is on the Sound button.
        let toast = match &shown {
            SoundUi::NoOutput(why) if !self.toasted => {
                self.toasted = true;
                Some(format!("You can't hear the other desk: {why}."))
            }
            _ => None,
        };
        Some(News {
            shown,
            message,
            toast,
        })
    }
}

/// Bits a second. Speech and alerts are clear at the first, music at the last.
fn bitrate(quality: Quality) -> i32 {
    match quality {
        Quality::Low => 48_000,
        Quality::Balanced => 96_000,
        Quality::Sharp => 128_000,
    }
}

/// What the controller is told of it.
fn reason(why: &AudioError) -> SoundError {
    match why {
        AudioError::PermissionDenied => SoundError::PermissionDenied,
        AudioError::NoSoundServer => SoundError::NoSoundServer,
        AudioError::NoDevice => SoundError::NoDevice,
        AudioError::UnsupportedFormat => SoundError::UnsupportedFormat,
        AudioError::Codec | AudioError::Unsupported | AudioError::Backend(_) => {
            SoundError::CaptureFailed
        }
    }
}

/// Host side: captures, encodes and sends until it is dropped.
fn share(
    peer: &Arc<PeerSession>,
    source: OpenSource,
    bitrate: i32,
    id: SessionId,
    events: &SoundEvents,
) -> std::io::Result<SoundSender> {
    let (packets, mut sending) = mpsc::channel(PACKETS);
    let events = events.clone();
    let sender = SoundSender::start(
        source,
        bitrate,
        // Never waited for: a packet the network has no room for is one the
        // other side covers up.
        move |sound| {
            !matches!(
                packets.try_send(sound),
                Err(mpsc::error::TrySendError::Closed(_))
            )
        },
        move |status| {
            let _ = events.send((id, SoundEvent::Capture(status)));
        },
    )?;
    let peer = Arc::clone(peer);
    tokio::spawn(async move {
        while let Some(sound) = sending.recv().await {
            let sent = peer
                .write_sound(sound.payload, sound.timestamp, sound.marker)
                .await;
            match sent {
                Ok(()) => {}
                Err(SessionError::Closed) => break,
                Err(err) => tracing::debug!(%err, "a packet of sound was not sent"),
            }
        }
    });
    Ok(sender)
}

/// Controller side: plays what the host sends until it is dropped.
fn listen(
    peer: &Arc<PeerSession>,
    output: OpenOutput,
    volume: &Arc<Volume>,
    id: SessionId,
    events: &SoundEvents,
) -> std::io::Result<SoundPlayer> {
    let events = events.clone();
    let player = SoundPlayer::start(output, Arc::clone(volume), move |status| {
        let _ = events.send((id, SoundEvent::Playback(status)));
    })?;
    let feed = player.feed();
    // Straight from the socket: the engine's own queue waits for slow disks
    // and sheds when it is full.
    peer.set_media_tap(Some(Arc::new(move |event| {
        if let TapEvent::Sound {
            payload,
            timestamp,
            arrived,
            ..
        } = event
        {
            feed(SoundPacket {
                payload,
                timestamp,
                arrived,
            });
        }
    })));
    Ok(player)
}

/// A file that says this computer is the host of a session.
///
/// Two copies of Remu on one computer, which is how it is tried out, would feed
/// the host's sound to the controller, whose speakers the host captures, and so
/// on until somebody pulls the plug. A controller that finds the file for its
/// own session stays silent instead. Only the two desks know the session's ID,
/// and nothing is lost if the file cannot be written.
#[derive(Debug)]
struct Marker(PathBuf);

impl Marker {
    fn path(id: SessionId) -> PathBuf {
        std::env::temp_dir().join(format!("remu-sound-{id}.host"))
    }

    fn put(id: SessionId) -> Option<Self> {
        let path = Self::path(id);
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(_) => Some(Self(path)),
            Err(err) => {
                tracing::debug!(%err, "could not mark this computer as the host");
                None
            }
        }
    }
}

impl Drop for Marker {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    use remu_audio::testing::{last, level, output, source, tone, Played, Plug};
    use remu_proto::PeerId;
    use remu_session::{event_channel, IceConfig, Role, SessionEvent};

    /// A computer with nothing plugged in.
    fn no_devices() -> Devices {
        Devices {
            source: Box::new(|| Box::new(|_| Err(AudioError::NoDevice))),
            output: Box::new(|| Box::new(|_| Err(AudioError::NoDevice))),
        }
    }

    /// One that plays a tone, and writes down what it is given to play.
    fn devices(played: &Played) -> Devices {
        let played = Arc::clone(played);
        let pcm = tone(48_000, 1.0, 440.0, 440.0, 0.3);
        Devices {
            source: Box::new(move || source(48_000, pcm.clone(), Arc::new(Plug::default()))),
            output: Box::new(move || {
                output(48_000, Arc::clone(&played), Arc::new(Plug::default()))
            }),
        }
    }

    async fn desk(role: Role) -> Arc<PeerSession> {
        desk_with(role, event_channel().0).await
    }

    async fn desk_with(role: Role, events: mpsc::Sender<SessionEvent>) -> Arc<PeerSession> {
        let (id, remote) = (SessionId::random(), PeerId::new(123_456_789).unwrap());
        let session = PeerSession::new(id, role, remote, IceConfig::default(), events);
        Arc::new(session.await.expect("a local socket"))
    }

    /// Two desks that have agreed on a session, and on a track for sound in it.
    async fn agreed() -> (Arc<PeerSession>, Arc<PeerSession>) {
        let (controller, host) = (desk(Role::Controller).await, desk(Role::Host).await);
        let offer = controller.create_offer().await.unwrap();
        let answer = host.accept_offer(offer).await.unwrap();
        controller.accept_answer(answer).await.unwrap();
        (controller, host)
    }

    fn settings(share_sound: bool) -> Settings {
        Settings {
            share_sound,
            ..Settings::default()
        }
    }

    fn sound(state: SoundState, reason: Option<SoundError>) -> Option<ControlMessage> {
        Some(ControlMessage::Sound { state, reason })
    }

    #[tokio::test]
    async fn the_host_shares_only_while_its_own_setting_says_so() {
        let (_controller, host) = agreed().await;
        let (events, mut reports) = mpsc::unbounded_channel();
        let id = SessionId::random();
        let mut side = SessionSound::with(id, false, no_devices());
        assert_eq!(side.news(), None, "nothing to say before the session is up");

        side.open(&host, &settings(false), &events);
        let news = side.news().unwrap();
        assert_eq!(news.shown, SoundUi::Off);
        assert_eq!(news.message, sound(SoundState::Off, None));
        assert!(matches!(side.side, Side::Host { capture: None, .. }));

        side.apply(&host, &settings(true), &events);
        assert_eq!(
            side.news().unwrap().message,
            sound(SoundState::On, None),
            "switched on in the middle of a session"
        );
        let (from, event) = reports.recv().await.unwrap();
        assert_eq!(from, id);
        side.on_event(event);
        let news = side.news().unwrap();
        assert_eq!(news.shown, SoundUi::Failed(SoundError::NoDevice));
        assert_eq!(
            news.message,
            sound(SoundState::Failed, Some(SoundError::NoDevice))
        );
        assert_eq!(side.news(), None, "said once");
        side.on_event(SoundEvent::Capture(SendStatus::Sending));
        assert_eq!(side.news().unwrap().shown, SoundUi::On, "it came back");

        side.apply(&host, &settings(false), &events);
        assert_eq!(side.news().unwrap().shown, SoundUi::Off);
        assert!(matches!(side.side, Side::Host { capture: None, .. }));
        // The last word of the capture that was just stopped.
        side.on_event(SoundEvent::Capture(SendStatus::Failed(
            AudioError::NoDevice,
        )));
        assert_eq!(side.news(), None);
    }

    #[tokio::test]
    async fn a_desk_from_before_there_was_sound_is_told_nothing_and_sent_nothing() {
        let (events, _reports) = mpsc::unbounded_channel();
        // Nothing negotiated is what it looks like from both sides.
        for controller in [true, false] {
            let role = if controller {
                Role::Controller
            } else {
                Role::Host
            };
            let peer = desk(role).await;
            let mut side = SessionSound::with(SessionId::random(), controller, no_devices());
            side.open(&peer, &settings(true), &events);
            let news = side.news().unwrap();
            assert_eq!(news.shown, SoundUi::Older);
            assert_eq!((news.message, news.toast), (None, None));
            side.apply(&peer, &settings(false), &events);
            side.apply(&peer, &settings(true), &events);
            assert_eq!(side.news(), None);
            match side.side {
                Side::Host { capture, .. } => assert!(capture.is_none()),
                Side::Controller { player, .. } => assert!(player.is_none()),
            }
        }
    }

    #[tokio::test]
    async fn the_controller_goes_by_what_the_host_says_and_asks_for_nothing() {
        let (controller, _host) = agreed().await;
        let (events, _reports) = mpsc::unbounded_channel();
        let mut side = SessionSound::with(SessionId::random(), true, no_devices());
        side.open(&controller, &settings(true), &events);
        assert_eq!(side.news().unwrap().shown, SoundUi::On);

        side.permitted(false);
        let news = side.news().unwrap();
        assert_eq!((news.shown, news.message), (SoundUi::Off, None));
        side.host_says(SoundState::Off, None);
        assert_eq!(side.news(), None, "the same thing in other words");
        side.permitted(true);
        side.host_says(SoundState::Failed, Some(SoundError::NoSoundServer));
        let news = side.news().unwrap();
        assert_eq!(news.shown, SoundUi::Failed(SoundError::NoSoundServer));
        assert_eq!(news.toast, None, "nothing to be done about it here");
        side.host_says(SoundState::Other, None);
        assert_eq!(side.news(), None, "a word this build does not know");
        side.host_says(SoundState::On, None);
        assert_eq!(side.news().unwrap().shown, SoundUi::On);
    }

    #[tokio::test]
    async fn a_controller_without_speakers_is_told_so_once() {
        let (controller, _host) = agreed().await;
        let (events, _reports) = mpsc::unbounded_channel();
        let mut side = SessionSound::with(SessionId::random(), true, no_devices());
        side.open(&controller, &settings(true), &events);
        side.news();
        let failed = SoundEvent::Playback(PlayStatus::Failed(AudioError::NoDevice));
        side.on_event(failed.clone());
        let news = side.news().unwrap();
        assert_eq!(
            news.toast.as_deref(),
            Some("You can't hear the other desk: there is no sound output device.")
        );
        side.on_event(SoundEvent::Playback(PlayStatus::Playing));
        assert_eq!(side.news().unwrap().shown, SoundUi::On);
        side.on_event(failed);
        let news = side.news().unwrap();
        assert!(matches!(news.shown, SoundUi::NoOutput(_)));
        assert_eq!(news.toast, None, "the button says it from now on");
    }

    #[tokio::test]
    async fn two_desks_on_one_computer_do_not_feed_each_other() {
        let (controller, host) = agreed().await;
        let (events, _reports) = mpsc::unbounded_channel();
        let id = SessionId::random();
        let mut hosting = SessionSound::with(id, false, no_devices());
        hosting.open(&host, &settings(true), &events);
        let mut listening = SessionSound::with(id, true, no_devices());
        listening.open(&controller, &settings(true), &events);
        assert_eq!(listening.news().unwrap().shown, SoundUi::SameComputer);
        assert!(matches!(
            listening.side,
            Side::Controller { player: None, .. }
        ));

        drop(hosting);
        assert!(!Marker::path(id).exists(), "it is cleaned up with the host");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[cfg_attr(
        windows,
        ignore = "runs ICE over a real interface, which Windows' firewall asks about"
    )]
    async fn the_hosts_switch_and_the_controllers_mute_are_heard_in_a_real_session() {
        let ((c_tx, mut c_rx), (h_tx, mut h_rx)) = (event_channel(), event_channel());
        let controller = desk_with(Role::Controller, c_tx).await;
        let host = desk_with(Role::Host, h_tx).await;
        let offer = controller.create_offer().await.unwrap();
        let answer = host.accept_offer(offer).await.unwrap();
        controller.accept_answer(answer).await.unwrap();
        let connected = async {
            let mut open = 0;
            while open < 2 {
                let (event, other) = tokio::select! {
                    Some(event) = c_rx.recv() => (event, &host),
                    Some(event) = h_rx.recv() => (event, &controller),
                };
                match event {
                    SessionEvent::LocalIce(candidate) => {
                        let _ = other.add_ice(candidate).await;
                    }
                    SessionEvent::ChannelsOpen => open += 1,
                    _ => {}
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(20), connected)
            .await
            .expect("the two connected");

        let (events, _reports) = mpsc::unbounded_channel();
        let played = Played::default();
        // Different IDs, or they would find that they are one computer.
        let mut hosting = SessionSound::with(SessionId::random(), false, devices(&played));
        let mut hearing = SessionSound::with(SessionId::random(), true, devices(&played));
        hearing.open(&controller, &settings(true), &events);
        hosting.open(&host, &settings(true), &events);

        let becomes = |heard: bool, what: &'static str| {
            let played = Arc::clone(&played);
            async move {
                let as_wanted = async {
                    loop {
                        let now = level(last(&played.lock().unwrap(), 2_400), 48_000, 0, 440.0);
                        if if heard { now > 0.25 } else { now < 0.001 } {
                            return;
                        }
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                };
                tokio::time::timeout(Duration::from_secs(15), as_wanted)
                    .await
                    .unwrap_or_else(|_| panic!("{what}"));
            }
        };
        becomes(true, "nothing was heard").await;
        hosting.apply(&host, &settings(false), &events);
        becomes(false, "still heard after the host switched it off").await;
        hosting.apply(&host, &settings(true), &events);
        becomes(true, "not heard after it was switched on again").await;
        let muted = Settings {
            sound_muted: true,
            ..Settings::default()
        };
        hearing.apply(&controller, &muted, &events);
        becomes(false, "still heard after it was muted").await;
        hearing.apply(&controller, &settings(true), &events);
        becomes(true, "not heard after the mute was lifted").await;
        hosting.stop();
        becomes(false, "still heard after the session was ended").await;
        controller.close().await;
        host.close().await;
    }

    #[test]
    fn better_pictures_come_with_better_sound() {
        let rates = [Quality::Low, Quality::Balanced, Quality::Sharp].map(bitrate);
        assert!(rates.is_sorted() && rates[0] < rates[2], "{rates:?}");
    }
}
