//! Losing a session and getting it back, through a real relay and a real peer
//! connection.
//!
//! The controller is the real engine. The host is a script: a real one needs
//! a screen to share, and what matters here is what it says and when it goes
//! quiet, which a script can do to the letter.
//!
//! No display and no internet are needed, only a network interface:
//!
//! ```text
//! cargo test -p remu-desk --test reconnect -- --ignored
//! ```

use std::time::{Duration, Instant};

use remu_desk::reconnect::Reconnect;
use remu_desk::runtime::{Command, Runtime, SessionEnd, Update};
use remu_proto::{
    auth, ClientToServer, ControlMessage, DeskOs, PeerId, RejectReason, ServerToClient, SessionId,
    Settings,
};
use remu_relay::{Relay, RelayConfig};
use remu_session::ice::IceConfig;
use remu_session::peer::{PeerSession, Role, SessionEvent};
use remu_session::{RelayClient, RelayEvent};
use tokio::sync::mpsc;

const PASSWORD: &str = "correct horse battery staple";
const PATIENCE: Duration = Duration::from_secs(30);

/// A relay on a port the OS picks, for as long as the runtime it is on.
fn relay(tokio: &tokio::runtime::Runtime) -> String {
    let relay = tokio.block_on(async {
        Relay::bind(RelayConfig {
            port: 0,
            ..RelayConfig::default()
        })
        .await
        .expect("bind the relay")
    });
    let url = format!("ws://127.0.0.1:{}", relay.local_addr().port());
    tokio.spawn(relay.serve_with_shutdown(std::future::pending()));
    url
}

/// The desk being controlled.
struct Host {
    relay: RelayClient,
    events: mpsc::UnboundedReceiver<RelayEvent>,
    id: PeerId,
}

/// One session it let in.
struct Hosted {
    peer: PeerSession,
    events: mpsc::Receiver<SessionEvent>,
    controller: PeerId,
    session_id: SessionId,
}

impl Host {
    async fn start(url: &str) -> Self {
        let relay = RelayClient::connect(url, Some("host".into()), None);
        let mut events = relay.events().expect("the first to ask");
        let id = loop {
            if let RelayEvent::Welcome { peer_id, .. } = events.recv().await.expect("a relay event")
            {
                break peer_id;
            }
        };
        Self { relay, events, id }
    }

    async fn message(&mut self) -> ServerToClient {
        loop {
            if let RelayEvent::Message(msg) = self.events.recv().await.expect("a relay event") {
                return msg;
            }
        }
    }

    /// Waits for a call and lets it in if it proves the password, the way an
    /// unattended desk does. `info` is what a current desk says about itself;
    /// one that predates it says nothing.
    async fn let_in(&mut self, info: Option<bool>) -> Hosted {
        let mut nonce = String::new();
        let (from, session_id, sdp) = loop {
            match self.message().await {
                ServerToClient::Connect {
                    from, session_id, ..
                } => {
                    nonce = auth::generate_nonce();
                    self.relay.send(ClientToServer::Challenge {
                        to: from,
                        session_id,
                        nonce: nonce.clone(),
                        needs_password: true,
                    });
                }
                ServerToClient::Offer {
                    from,
                    session_id,
                    sdp,
                    auth: proof,
                    ..
                } => {
                    let proof = proof.expect("a proof of the password");
                    assert!(auth::verify(PASSWORD, &nonce, &proof), "the right password");
                    break (from, session_id, sdp);
                }
                _ => {}
            }
        };
        let (tx, mut events) = mpsc::channel(64);
        let peer = PeerSession::new(session_id, Role::Host, from, IceConfig::default(), tx)
            .await
            .expect("a peer connection");
        let sdp = peer.accept_offer(sdp).await.expect("an answer");
        self.relay.send(ClientToServer::Answer {
            to: from,
            session_id,
            sdp,
        });
        loop {
            tokio::select! {
                msg = self.message() => {
                    if let ServerToClient::Ice { candidate, .. } = msg {
                        let _ = peer.add_ice(candidate).await;
                    }
                }
                event = events.recv() => match event.expect("a session event") {
                    SessionEvent::LocalIce(candidate) => self.relay.send(ClientToServer::Ice {
                        to: from,
                        session_id,
                        candidate,
                    }),
                    SessionEvent::ChannelsOpen => break,
                    _ => {}
                },
            }
        }
        if let Some(unattended) = info {
            peer.send_control(&ControlMessage::DeskInfo {
                os: DeskOs::Linux,
                unattended,
                clipboard_offers: false,
                name: Some("Reception\u{202E}\n PC".to_owned()),
            })
            .await
            .expect("the channel is open");
        }
        Hosted {
            peer,
            events,
            controller: from,
            session_id,
        }
    }

    /// What the relay says to the controller when this desk's connection to
    /// it drops: a `bye` nobody meant.
    fn vanish(&self, session: &Hosted) {
        self.relay.send(ClientToServer::Bye {
            to: session.controller,
            session_id: session.session_id,
        });
    }

    /// Whether anyone calls within `time`.
    async fn is_called(&mut self, time: Duration) -> bool {
        tokio::time::timeout(time, async {
            while !matches!(self.message().await, ServerToClient::Connect { .. }) {}
        })
        .await
        .is_ok()
    }
}

fn controller(url: &str) -> Runtime {
    Runtime::start(
        Settings {
            relay_url: url.to_owned(),
            alias: "controller".to_owned(),
            ..Settings::default()
        },
        None,
        || {},
    )
}

fn wait_for<T>(engine: &Runtime, label: &str, mut want: impl FnMut(Update) -> Option<T>) -> T {
    let deadline = Instant::now() + PATIENCE;
    let mut seen = Vec::new();
    while Instant::now() < deadline {
        for update in engine.drain() {
            seen.push(format!("{update:?}"));
            if let Some(value) = want(update) {
                return value;
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("no {label}; saw:\n  {}", seen.join("\n  "));
}

fn wait_for_end(engine: &Runtime) -> SessionEnd {
    wait_for(engine, "end of the session", |u| match u {
        Update::SessionEnded(end) => Some(end),
        _ => None,
    })
}

/// A relay, a controller, a host, and the session between them.
fn connected(info: Option<bool>) -> (tokio::runtime::Runtime, Runtime, Host, Hosted) {
    remu_session::tls::install_process_provider();
    let tokio = tokio::runtime::Runtime::new().expect("a runtime");
    let url = relay(&tokio);
    let engine = controller(&url);
    wait_for(&engine, "desk ID", |u| {
        matches!(u, Update::MyId(_)).then_some(())
    });
    let mut host = tokio.block_on(Host::start(&url));
    engine.send(Command::Connect {
        peer: host.id,
        password: PASSWORD.to_owned(),
    });
    let session = tokio
        .block_on(async { tokio::time::timeout(PATIENCE, host.let_in(info)).await })
        .expect("the first session");
    if info.is_some() {
        // The last thing the host said on connecting has arrived.
        wait_for(&engine, "the host's system", |u| {
            matches!(u, Update::HostOs(_)).then_some(())
        });
    } else {
        wait_for(&engine, "open channels", |u| {
            matches!(u, Update::ChannelsOpen).then_some(())
        });
    }
    (tokio, engine, host, session)
}

#[test]
#[ignore = "binds real sockets and runs ICE; needs a usable network interface; run with --ignored"]
fn an_unattended_desk_that_vanishes_is_called_back_with_the_same_password() {
    let (tokio, engine, mut host, first) = connected(Some(true));
    host.vanish(&first);
    let end = wait_for_end(&engine);
    assert!(end.controller);
    assert!(
        matches!(end.reconnect, Some(Reconnect::Waiting { attempt: 1, .. })),
        "{end:?}"
    );

    // Nobody touches the controller from here; `let_in` checks the password.
    let second = tokio
        .block_on(async { tokio::time::timeout(PATIENCE, host.let_in(Some(true))).await })
        .expect("a second session");
    assert_ne!(first.session_id, second.session_id);
    wait_for(&engine, "the session to be back", |u| {
        matches!(u, Update::ChannelsOpen).then_some(())
    });
}

#[test]
#[ignore = "binds real sockets and runs ICE; needs a usable network interface; run with --ignored"]
fn each_desk_hears_what_the_other_is_called() {
    let (tokio, engine, _host, mut session) = connected(Some(true));
    // `connected` returns at the host's system, and the name goes before it.
    let said = tokio.block_on(async {
        tokio::time::timeout(PATIENCE, async {
            loop {
                let event = session.events.recv().await.expect("a session event");
                if let SessionEvent::Control(ControlMessage::DeskInfo { name, .. }) = event {
                    break name;
                }
            }
        })
        .await
        .expect("the controller says what it is")
    });
    assert_eq!(said.as_deref(), Some("controller"));

    tokio.block_on(async {
        let info = ControlMessage::DeskInfo {
            os: DeskOs::Linux,
            unattended: true,
            clipboard_offers: true,
            name: Some("Front desk".to_owned()),
        };
        session.peer.send_control(&info).await.expect("a channel");
    });
    let name = wait_for(&engine, "the new name", |u| match u {
        Update::RemoteName(name) => Some(name),
        _ => None,
    });
    assert_eq!(name, "Front desk");
}

#[test]
#[ignore = "binds real sockets and runs ICE; needs a usable network interface; run with --ignored"]
fn a_desk_that_says_goodbye_is_left_alone() {
    let (tokio, engine, mut host, session) = connected(Some(true));
    tokio.block_on(async {
        session
            .peer
            .send_control(&ControlMessage::Goodbye)
            .await
            .expect("the channel is open");
    });
    let end = wait_for_end(&engine);
    assert_eq!(end.reconnect, None, "{end:?}");
    // The first pause is two seconds.
    assert!(!tokio.block_on(host.is_called(Duration::from_secs(4))));
}

#[test]
#[ignore = "binds real sockets and runs ICE; needs a usable network interface; run with --ignored"]
fn a_goodbye_that_only_the_relay_carried_counts_too() {
    let (tokio, engine, mut host, session) = connected(Some(true));
    host.relay.send(ClientToServer::Reject {
        to: session.controller,
        session_id: session.session_id,
        reason: RejectReason::Cancelled,
        detail: None,
    });
    assert_eq!(wait_for_end(&engine).reconnect, None);
    assert!(!tokio.block_on(host.is_called(Duration::from_secs(4))));
}

#[test]
#[ignore = "binds real sockets and runs ICE; needs a usable network interface; run with --ignored"]
fn an_attended_desk_that_vanishes_is_called_only_when_the_user_asks() {
    let (tokio, engine, mut host, session) = connected(Some(false));
    host.vanish(&session);
    let end = wait_for_end(&engine);
    assert!(
        matches!(end.reconnect, Some(Reconnect::Offered { .. })),
        "{end:?}"
    );
    assert!(!tokio.block_on(host.is_called(Duration::from_secs(4))));
    engine.send(Command::Reconnect);
    assert!(tokio.block_on(host.is_called(PATIENCE)));
}

#[test]
#[ignore = "binds real sockets and runs ICE; needs a usable network interface; run with --ignored"]
fn an_older_desk_hanging_up_is_taken_at_its_word() {
    let (tokio, engine, mut host, session) = connected(None);
    host.vanish(&session);
    assert_eq!(wait_for_end(&engine).reconnect, None);
    assert!(!tokio.block_on(host.is_called(Duration::from_secs(4))));
}

#[test]
#[ignore = "binds real sockets and runs ICE; needs a usable network interface; run with --ignored"]
fn ending_or_quitting_here_tells_the_other_desk_and_calls_nobody() {
    for quit in [false, true] {
        let (tokio, engine, mut host, mut session) = connected(Some(true));
        let engine = if quit {
            drop(engine);
            None
        } else {
            engine.send(Command::EndSession);
            assert_eq!(wait_for_end(&engine).reconnect, None);
            Some(engine)
        };
        let said_goodbye = tokio.block_on(async {
            tokio::time::timeout(PATIENCE, async {
                while let Some(event) = session.events.recv().await {
                    match event {
                        SessionEvent::Control(ControlMessage::Goodbye) => return true,
                        SessionEvent::Closed { .. } => return false,
                        _ => {}
                    }
                }
                false
            })
            .await
        });
        assert_eq!(said_goodbye, Ok(true), "quit: {quit}");
        assert!(!tokio.block_on(host.is_called(Duration::from_secs(4))));
        drop(engine);
    }
}

#[test]
#[ignore = "binds real sockets and runs ICE; needs a usable network interface; run with --ignored"]
fn moving_on_from_a_lost_session_stops_the_calls() {
    let (tokio, engine, mut host, session) = connected(Some(true));
    host.vanish(&session);
    assert!(wait_for_end(&engine).reconnect.is_some());
    engine.send(Command::ForgetSession);
    assert!(!tokio.block_on(host.is_called(Duration::from_secs(4))));
}
