//! A tone played on one desk and measured on the other, through two real
//! sessions: ICE, DTLS, SRTP and Opus over this computer's own network
//! interface, with memory in place of the two sound cards.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use remu_audio::testing::{last, level, output, source, tone, Played, Plug};
use remu_audio::{PlayStatus, SoundPacket, SoundPlayer, SoundSender, Volume};
use remu_proto::{ControlMessage, PeerId, SessionId};
use remu_session::{
    event_channel, IceConfig, PeerSession, Role, SessionError, SessionEvent, TapEvent,
};
use tokio::sync::mpsc::{self, Receiver};
use tokio::time::timeout;

async fn desk(role: Role) -> (Arc<PeerSession>, Receiver<SessionEvent>) {
    let (tx, rx) = event_channel();
    let session = PeerSession::new(
        SessionId::random(),
        role,
        PeerId::new(123_456_789).unwrap(),
        IceConfig::default(),
        tx,
    )
    .await
    .expect("a local socket");
    (Arc::new(session), rx)
}

/// Passes `events`' candidates to `other` until the channels are open, and goes
/// on emptying the queue after that.
async fn trickle(mut events: Receiver<SessionEvent>, other: Arc<PeerSession>) {
    let (opened, open) = tokio::sync::oneshot::channel();
    let mut opened = Some(opened);
    tokio::spawn(async move {
        while let Some(event) = events.recv().await {
            match event {
                SessionEvent::LocalIce(candidate) => {
                    let _ = other.add_ice(candidate).await;
                }
                SessionEvent::ChannelsOpen => {
                    if let Some(opened) = opened.take() {
                        let _ = opened.send(());
                    }
                }
                _ => {}
            }
        }
    });
    open.await.expect("the channels opened");
}

async fn connected() -> (Arc<PeerSession>, Arc<PeerSession>) {
    let (controller, controller_events) = desk(Role::Controller).await;
    let (host, host_events) = desk(Role::Host).await;
    let offer = controller.create_offer().await.expect("offer");
    let answer = host.accept_offer(offer).await.expect("answer");
    controller.accept_answer(answer).await.expect("applied");
    let both = async {
        tokio::join!(
            trickle(controller_events, Arc::clone(&host)),
            trickle(host_events, Arc::clone(&controller)),
        )
    };
    timeout(Duration::from_secs(20), both)
        .await
        .expect("the two connected");
    (controller, host)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[cfg_attr(
    windows,
    ignore = "runs ICE over a real interface, which Windows' firewall asks about"
)]
async fn a_tone_played_on_the_host_is_heard_on_the_controller() {
    let (controller, host) = connected().await;
    assert!(controller.sound_negotiated() && host.sound_negotiated());

    let (played, said) = (Played::default(), Arc::new(Mutex::new(Vec::new())));
    let heard = Arc::clone(&said);
    let player = SoundPlayer::start(
        output(48_000, Arc::clone(&played), Arc::new(Plug::default())),
        Arc::new(Volume::new(100, false)),
        move |status| heard.lock().unwrap().push(status),
    )
    .unwrap();
    let feed = player.feed();
    controller.set_media_tap(Some(Arc::new(move |event| {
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

    let (packets, mut sending) = mpsc::channel(16);
    let sender = SoundSender::start(
        source(
            44_100,
            tone(44_100, 1.0, 440.0, 880.0, 0.3),
            Arc::new(Plug::default()),
        ),
        96_000,
        move |sound| {
            !matches!(
                packets.try_send(sound),
                Err(mpsc::error::TrySendError::Closed(_))
            )
        },
        |_| {},
    )
    .unwrap();
    let writer = Arc::clone(&host);
    tokio::spawn(async move {
        while let Some(sound) = sending.recv().await {
            writer
                .write_sound(sound.payload, sound.timestamp, sound.marker)
                .await
                .expect("the host sends sound");
        }
    });

    // The picture and the messages go on beside it.
    host.write_video(&[0, 0, 0, 1, 0x41, 0xAA, 0x00], Duration::from_millis(33))
        .await
        .expect("the picture is written as ever");
    controller
        .send_control(&ControlMessage::RequestKeyframe)
        .await
        .expect("and so is a message");

    // Over no more than a moment, because the player bends the pitch by up to
    // half a percent to keep in step with the other clock.
    let measure = |hertz, side| {
        let played = played.lock().unwrap();
        level(last(&played, 2_400), 48_000, side, hertz)
    };
    let arrived = timeout(Duration::from_secs(15), async {
        while (measure(440.0, 0) - 0.3).abs() > 0.04 || (measure(880.0, 1) - 0.3).abs() > 0.04 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    let (left, right) = (measure(440.0, 0), measure(880.0, 1));
    arrived.unwrap_or_else(|_| panic!("heard {left} of the left tone and {right} of the right"));
    assert!(measure(880.0, 0) < 0.05, "the sides are not mixed up");

    timeout(Duration::from_secs(5), async {
        while *said.lock().unwrap() != [PlayStatus::Playing] {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("and says so once");

    drop(sender);
    host.close().await;
    assert!(matches!(
        host.write_sound(Vec::new().into(), 0, false).await,
        Err(SessionError::Closed)
    ));
    controller.close().await;
}
