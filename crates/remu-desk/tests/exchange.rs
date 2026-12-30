//! The clipboard through a real relay and a real peer connection, both ways.
//!
//! The controller is the real engine with a clipboard in memory. The host is a
//! script with the same clipboard code behind it: a real one needs a screen to
//! share. Neither touches the clipboard of the machine running this.
//!
//! ```text
//! cargo test -p remu-desk --test exchange -- --ignored
//! ```

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use remu_clipboard::fake::FakeClipboard;
use remu_desk::clipboard::{ClipboardWorker, Content, Picture};
use remu_desk::exchange::{Allowed, Exchange, Note, Rules};
use remu_desk::exchange_io::{Event, Io};
use remu_desk::runtime::{Command, Runtime, Update};
use remu_desk::shelf::Shelf;
use remu_desk::state::TransferPhase;
use remu_desk::transfers::Inbound;
use remu_proto::{
    auth, ClientToServer, ControlMessage, DeskOs, HostPermissions, InputBlock, InputEvent, KeyCode,
    KeyModifiers, PeerId, ServerToClient, SessionId, Settings,
};
use remu_relay::{Relay, RelayConfig};
use remu_session::ice::IceConfig;
use remu_session::peer::{PeerSession, Role, SessionEvent};
use remu_session::{RelayClient, RelayEvent};
use tokio::sync::mpsc;

const PASSWORD: &str = "correct horse battery staple";
const PATIENCE: Duration = Duration::from_secs(30);

fn key(code: KeyCode) -> InputEvent {
    InputEvent::KeyDown {
        code,
        modifiers: KeyModifiers::NONE,
    }
}

/// Input that arrived, and what was on the host's clipboard then.
type Typed = (InputEvent, Option<Content>);

/// What a test may look at while the host runs.
#[derive(Clone, Default)]
struct Seen(Arc<Mutex<Vec<Typed>>>);

impl Seen {
    fn typed(&self) -> Vec<Typed> {
        self.0.lock().unwrap().clone()
    }
}

/// Lets one caller in and then behaves as a current desk does with whatever
/// arrives, for as long as the runtime it is on.
async fn host(
    url: String,
    ids: mpsc::UnboundedSender<PeerId>,
    clipboard: FakeClipboard,
    folder: std::path::PathBuf,
    seen: Seen,
) {
    let relay = RelayClient::connect(&url, Some("host".into()), None);
    let mut signals = relay.events().expect("the first to ask");
    let mut nonce = String::new();
    let (tx, mut session) = mpsc::channel(64);
    let (events_tx, mut events) = mpsc::unbounded_channel::<(SessionId, Event)>();
    let io = Io {
        clipboard: ClipboardWorker::with(clipboard.clone()),
        shelf: Shelf::at(folder),
        events: events_tx,
    };
    let mut exchange = Exchange::new(false, "controller".into());
    let on = Allowed {
        clipboard: true,
        files: true,
    };
    let rules = Rules {
        here: on,
        there: on,
    };
    let mut peer: Option<(Arc<PeerSession>, PeerId, SessionId)> = None;
    let mut open = false;
    let mut tick = tokio::time::interval(Duration::from_millis(100));
    loop {
        let todo = tokio::select! {
            Some(signal) = signals.recv() => {
                match signal {
                    RelayEvent::Welcome { peer_id, .. } => {
                        let _ = ids.send(peer_id);
                    }
                    RelayEvent::Message(ServerToClient::Connect { from, session_id, .. }) => {
                        nonce = auth::generate_nonce();
                        relay.send(ClientToServer::Challenge {
                            to: from,
                            session_id,
                            nonce: nonce.clone(),
                            needs_password: true,
                        });
                    }
                    RelayEvent::Message(ServerToClient::Offer {
                        from, session_id, sdp, auth: proof, ..
                    }) => {
                        assert!(auth::verify(PASSWORD, &nonce, &proof.expect("a proof")));
                        let new = PeerSession::new(
                            session_id, Role::Host, from, IceConfig::default(), tx.clone(),
                        );
                        let new = Arc::new(new.await.expect("a peer connection"));
                        let sdp = new.accept_offer(sdp).await.expect("an answer");
                        relay.send(ClientToServer::Answer { to: from, session_id, sdp });
                        peer = Some((new, from, session_id));
                    }
                    RelayEvent::Message(ServerToClient::Ice { candidate, .. }) => {
                        if let Some((peer, ..)) = &peer {
                            let _ = peer.add_ice(candidate).await;
                        }
                    }
                    _ => {}
                }
                Vec::new()
            }
            Some(event) = session.recv() => match event {
                SessionEvent::LocalIce(candidate) => {
                    if let Some((_, to, session_id)) = &peer {
                        relay.send(ClientToServer::Ice {
                            to: *to, session_id: *session_id, candidate,
                        });
                    }
                    Vec::new()
                }
                SessionEvent::ChannelsOpen => {
                    let (peer, ..) = peer.as_ref().expect("a session");
                    open = true;
                    for message in [
                        ControlMessage::DeskInfo {
                            os: DeskOs::Windows,
                            unattended: true,
                            clipboard_offers: true,
                            name: Some("Reception PC".into()),
                        },
                        ControlMessage::Permissions(HostPermissions::default()),
                        ControlMessage::InputStatus { blocked: Some(InputBlock::NotAllowed) },
                    ] {
                        peer.send_control(&message).await.expect("the channel is open");
                    }
                    Vec::new()
                }
                SessionEvent::Control(ControlMessage::DeskInfo { clipboard_offers, .. }) => {
                    exchange.peer_takes_offers(clipboard_offers);
                    Vec::new()
                }
                SessionEvent::Control(ControlMessage::Clipboard { text }) => {
                    let mark = io.clipboard.put(Content::Text(text.clone())).await;
                    exchange.text_placed(&text, mark.expect("a clipboard in memory"))
                }
                SessionEvent::Control(ControlMessage::Input { event }) => {
                    exchange.remote_input(&event, Instant::now());
                    seen.0.lock().unwrap().push((event, clipboard.content()));
                    Vec::new()
                }
                SessionEvent::Control(message) => {
                    exchange.on_message(message, rules, Instant::now())
                }
                SessionEvent::BulkChunk { transfer_id, seq, payload } => {
                    if let Some(inbox) = exchange.inbox(transfer_id) {
                        let _ = inbox.send(Inbound::Chunk { seq, payload }).await;
                    }
                    Vec::new()
                }
                _ => Vec::new(),
            },
            Some((_, event)) = events.recv() => event.tell(&mut exchange, rules, Instant::now()),
            _ = tick.tick(), if open => {
                if let (true, Some((.., id))) = (exchange.wants_watching(rules), &peer) {
                    io.watch(*id);
                }
                Vec::new()
            }
        };
        if let Some((peer, _, id)) = &peer {
            io.run(todo, false, *id, peer, &|_: Note| {}).await;
        }
    }
}

struct Session {
    controller: Runtime,
    here: FakeClipboard,
    there: FakeClipboard,
    seen: Seen,
    folder: tempfile::TempDir,
    updates: Vec<Update>,
    _tokio: tokio::runtime::Runtime,
}

impl Session {
    fn open() -> Self {
        remu_session::tls::install_process_provider();
        let tokio = tokio::runtime::Runtime::new().expect("a runtime");
        let relay = tokio
            .block_on(Relay::bind(RelayConfig {
                port: 0,
                ..RelayConfig::default()
            }))
            .expect("bind the relay");
        let url = format!("ws://127.0.0.1:{}", relay.local_addr().port());
        tokio.spawn(relay.serve_with_shutdown(std::future::pending()));

        let folder = tempfile::tempdir().expect("a folder");
        let (here, there, seen) = (FakeClipboard::new(), FakeClipboard::new(), Seen::default());
        let (ids, mut id) = mpsc::unbounded_channel();
        tokio.spawn(host(
            url.clone(),
            ids,
            there.clone(),
            folder.path().join("there"),
            seen.clone(),
        ));
        let controller = Runtime::start_with(
            Settings {
                relay_url: url,
                alias: "controller".to_owned(),
                ..Settings::default()
            },
            None,
            ClipboardWorker::with(here.clone()),
            Shelf::at(folder.path().join("here")),
            || {},
        );
        let peer = tokio.block_on(id.recv()).expect("the host's id");
        let mut session = Self {
            controller,
            here,
            there,
            seen,
            folder,
            updates: Vec::new(),
            _tokio: tokio,
        };
        session.wait("the relay", |s| {
            s.updates.iter().any(|u| matches!(u, Update::MyId(_)))
        });
        // The engine is ready a moment after it has its ID.
        std::thread::sleep(Duration::from_millis(100));
        session.controller.send(Command::Connect {
            peer,
            password: PASSWORD.into(),
        });
        session.wait("the session", |s| {
            s.updates
                .iter()
                .any(|u| matches!(u, Update::Permissions(_)))
        });
        session
    }

    fn wait(&mut self, what: &str, done: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + PATIENCE;
        while !done(self) {
            assert!(
                Instant::now() < deadline,
                "no {what}; saw {:?}",
                self.updates
            );
            let new: Vec<Update> = self.controller.drain().collect();
            self.updates.extend(new);
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn paste(&self) {
        self.controller.send(Command::Paste {
            text: None,
            keys: vec![key(KeyCode::V)],
        });
    }

    /// What the host's clipboard held each time the paste was pressed there.
    fn pasted(&self) -> Vec<Option<Content>> {
        self.seen
            .typed()
            .into_iter()
            .filter(|(event, _)| *event == key(KeyCode::V))
            .map(|(_, clipboard)| clipboard)
            .collect()
    }
}

fn picture() -> Content {
    // Noise, so that it stays a few megabytes when packed.
    let mut seed = 1u32;
    let rgba: Vec<u8> = (0..1600 * 900 * 4)
        .map(|_| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 24) as u8
        })
        .collect();
    Content::Picture(Picture::from_pixels(1600, 900, &rgba).expect("a picture"))
}

#[test]
#[ignore = "binds real sockets and runs ICE; needs a usable network interface; run with --ignored"]
fn copies_cross_a_real_session_both_ways_and_pastes_find_them() {
    let mut session = Session::open();
    session.wait("word that the host takes no input", |s| {
        s.updates
            .iter()
            .any(|u| matches!(u, Update::InputBlocked(Some(InputBlock::NotAllowed))))
    });

    // Text, before anybody pastes.
    session.here.copy(Content::Text("copied here".into()));
    session.controller.send(Command::ClipboardFocus(true));
    session.wait("text on the host's clipboard", |s| {
        s.there.content() == Some(Content::Text("copied here".into()))
    });

    // A picture of a few megabytes, copied while the window has the keyboard.
    session.here.copy(picture());
    let copied = Instant::now();
    session.wait("a picture on the host's clipboard", |s| {
        s.there.content() == Some(picture())
    });
    println!("the picture took {:?}", copied.elapsed());
    session.paste();
    let enter = Command::RemoteInput(key(KeyCode::Enter));
    session.controller.send(enter);
    session.wait("the paste", |s| s.pasted().len() == 1);
    assert_eq!(session.pasted(), [Some(picture())]);

    // A folder and a file, only when they are pasted.
    let out = session.folder.path().join("out");
    std::fs::create_dir_all(out.join("project/src")).unwrap();
    std::fs::write(out.join("project/src/main.rs"), vec![b'/'; 3_000_000]).unwrap();
    std::fs::write(out.join("notes.txt"), "take these").unwrap();
    session.here.copy(Content::Files(vec![
        out.join("project"),
        out.join("notes.txt"),
    ]));
    std::thread::sleep(Duration::from_millis(900));
    assert_eq!(session.there.content(), Some(picture()));
    session.paste();
    let pasted = Instant::now();
    session.wait("the files to be pasted", |s| s.pasted().len() == 2);
    println!("3 MB of files took {:?}", pasted.elapsed());
    let Some(Some(Content::Files(paths))) = session.pasted().pop() else {
        panic!("{:?}", session.pasted());
    };
    assert_eq!(
        std::fs::read(paths[0].join("src/main.rs")).unwrap(),
        vec![b'/'; 3_000_000]
    );
    assert_eq!(std::fs::read_to_string(&paths[1]).unwrap(), "take these");
    session.wait("the row to say so", |s| {
        s.updates
            .iter()
            .any(|u| matches!(u, Update::Transfer(row) if row.phase == TransferPhase::OnClipboard))
    });
    let order: Vec<InputEvent> = session.seen.typed().into_iter().map(|(e, _)| e).collect();
    assert_eq!(
        order,
        [key(KeyCode::V), key(KeyCode::Enter), key(KeyCode::V),],
        "Enter waited for the paste before it"
    );

    // And back: a file copied there with the mouse.
    let theirs = session.folder.path().join("theirs.txt");
    std::fs::write(&theirs, "from there").unwrap();
    session.there.copy(Content::Files(vec![theirs]));
    session.wait("the host's file on the clipboard here", |s| {
        matches!(s.here.content(), Some(Content::Files(paths))
            if paths[0].starts_with(s.folder.path().join("here"))
                && std::fs::read_to_string(&paths[0]).unwrap() == "from there")
    });
}
