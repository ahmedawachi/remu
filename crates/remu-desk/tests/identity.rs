//! The desk engine against a real relay: whose ID it is, and who gets in.
//!
//! No display needed. The callers here are bare relay clients, and everything
//! they are refused for is decided before the host would open its screen.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use remu_desk::runtime::{Command, Runtime, Update, Withdrawn};
use remu_desk::state::LinkStatus;
use remu_desk::store::{SecretBackend, Store};
use remu_proto::{
    auth, AcceptPolicy, ClientToServer, DeskSecret, IdStatus, PeerId, RejectReason, SdpKind,
    ServerToClient, SessionDescription, SessionId, Settings,
};
use remu_relay::{Relay, RelayConfig};
use remu_session::{RelayClient, RelayEvent, RelayOptions};
use tokio::sync::mpsc::UnboundedReceiver;

const DEADLINE: Duration = Duration::from_secs(10);
const PASSWORD: &str = "correct horse battery";

/// Serves a relay until its runtime is dropped, which also ends every
/// connection: a relay being restarted.
fn relay(port: u16, data_dir: Option<&Path>) -> (tokio::runtime::Runtime, u16) {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let relay = rt
        .block_on(Relay::bind(RelayConfig {
            host: std::net::Ipv4Addr::LOCALHOST.into(),
            port,
            data_dir: data_dir.map(Path::to_owned),
            ..RelayConfig::default()
        }))
        .unwrap();
    let port = relay.local_addr().port();
    rt.spawn(relay.serve_with_shutdown(std::future::pending()));
    (rt, port)
}

fn wait_for<T>(engine: &Runtime, what: &str, mut want: impl FnMut(Update) -> Option<T>) -> T {
    let deadline = Instant::now() + DEADLINE;
    let mut seen = Vec::new();
    while Instant::now() < deadline {
        for update in engine.drain() {
            seen.push(format!("{update:?}"));
            if let Some(found) = want(update) {
                return found;
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!(
        "timed out waiting for {what}; saw:\n  {}",
        seen.join("\n  ")
    );
}

fn standing(engine: &Runtime) -> (PeerId, Option<IdStatus>) {
    wait_for(engine, "the desk's ID", |update| match update {
        Update::IdStanding { id, status, .. } => Some((id, status)),
        _ => None,
    })
}

fn host_settings(port: u16) -> Settings {
    Settings {
        relay_url: format!("ws://127.0.0.1:{port}"),
        accept_policy: AcceptPolicy::PasswordOrPrompt,
        unattended_password: PASSWORD.into(),
        ..Settings::default()
    }
}

/// Someone calling a desk by hand.
struct Caller {
    relay: RelayClient,
    events: UnboundedReceiver<RelayEvent>,
}

impl Caller {
    async fn new(port: u16) -> Self {
        let options = RelayOptions {
            identity: Some(Arc::new(DeskSecret::generate())),
            ..RelayOptions::default()
        };
        let url = format!("ws://127.0.0.1:{port}");
        let relay = RelayClient::connect_with(&url, None, None, options);
        let events = relay.events().unwrap();
        let mut caller = Self { relay, events };
        caller
            .until(|msg| matches!(msg, ServerToClient::Welcome { .. }).then_some(()))
            .await;
        caller
    }

    async fn until<T>(&mut self, mut want: impl FnMut(&ServerToClient) -> Option<T>) -> T {
        tokio::time::timeout(DEADLINE, async {
            loop {
                if let Some(RelayEvent::Message(msg)) = self.events.recv().await {
                    if let Some(found) = want(&msg) {
                        return found;
                    }
                }
            }
        })
        .await
        .expect("an answer within the deadline")
    }

    /// Calls, and answers the challenge with `password` if one is given.
    /// Returns how the desk refused, before or after the password.
    async fn call(&mut self, to: PeerId, password: Option<&str>) -> (RejectReason, Option<String>) {
        let session_id = self.offer(to, password).await;
        match session_id {
            Err(refused) => refused,
            Ok(session) => self.refusal(session).await,
        }
    }

    async fn offer(
        &mut self,
        to: PeerId,
        password: Option<&str>,
    ) -> Result<SessionId, (RejectReason, Option<String>)> {
        let session_id = SessionId::random();
        self.relay.send(ClientToServer::Connect { to, session_id });
        let nonce = self
            .until(|msg| match msg {
                ServerToClient::Challenge { nonce, .. } => Some(Ok(nonce.clone())),
                ServerToClient::Reject { reason, detail, .. } => {
                    Some(Err((*reason, detail.clone())))
                }
                _ => None,
            })
            .await?;
        self.relay.send(ClientToServer::Offer {
            to,
            session_id,
            sdp: SessionDescription {
                kind: SdpKind::Offer,
                sdp: "v=0\r\n".into(),
            },
            auth: password.map(|p| auth::challenge_response(p, &nonce)),
        });
        Ok(session_id)
    }

    async fn refusal(&mut self, session: SessionId) -> (RejectReason, Option<String>) {
        self.until(|msg| match msg {
            ServerToClient::Reject {
                session_id,
                reason,
                detail,
                ..
            } if *session_id == session => Some((*reason, detail.clone())),
            _ => None,
        })
        .await
    }
}

#[test]
fn a_desk_keeps_its_id_when_it_and_its_relay_restart_and_forget_everything_else() {
    let data = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
    let start = |port| {
        // A fresh store each time, as a fresh process would open it.
        let store = Store::load_from(config.path(), SecretBackend::File);
        let settings = Settings {
            relay_url: format!("ws://127.0.0.1:{port}"),
            ..store.settings().clone()
        };
        assert!(settings.desk_ids.is_empty(), "only the key can be at work");
        Runtime::start(settings, store.identity().secret, || {})
    };

    let (serving, port) = relay(0, Some(data.path()));
    let desk = start(port);
    let (id, status) = standing(&desk);
    assert_eq!(status, Some(IdStatus::New));
    drop(desk);
    let desk = start(port);
    assert_eq!(standing(&desk), (id, Some(IdStatus::Kept)));

    // The relay goes away under a running desk and comes back.
    drop(serving);
    let (_serving, _) = relay(port, Some(data.path()));
    assert_eq!(standing(&desk), (id, Some(IdStatus::Kept)));
}

#[test]
fn a_second_copy_of_a_desk_takes_the_id_and_the_first_says_so_until_told_to_reconnect() {
    let (_serving, port) = relay(0, None);
    let key = Some(Arc::new(DeskSecret::generate()));
    let first = Runtime::start(host_settings(port), key.clone(), || {});
    let (id, _) = standing(&first);
    let second = Runtime::start(host_settings(port), key, || {});
    assert_eq!(standing(&second).0, id);
    wait_for(&first, "word of the other copy", |update| {
        matches!(update, Update::IdInUseElsewhere).then_some(())
    });
    first.send(Command::ConnectRelay(Box::new(host_settings(port))));
    assert_eq!(standing(&first).0, id);
}

#[test]
fn a_desk_asks_for_the_number_it_had_and_hears_when_that_is_someone_elses() {
    let (_serving, port) = relay(0, None);
    let had = PeerId::new(123_456_789).unwrap();
    let mut settings = host_settings(port);
    settings.desk_ids.insert(format!("127.0.0.1:{port}"), had);

    let first = Runtime::start(
        settings.clone(),
        Some(Arc::new(DeskSecret::generate())),
        || {},
    );
    assert_eq!(standing(&first), (had, Some(IdStatus::New)));
    let second = Runtime::start(settings, Some(Arc::new(DeskSecret::generate())), || {});
    let moved_from = wait_for(&second, "the desk's ID", |update| match update {
        Update::IdStanding {
            id,
            previous,
            remember,
            ..
        } => {
            assert!(id != had && remember);
            Some(previous)
        }
        _ => None,
    });
    assert_eq!(moved_from, Some(had));
}

#[test]
fn a_guesser_is_told_to_wait_without_a_prompt_and_without_closing_the_way_to_ask() {
    let (serving, port) = relay(0, None);
    let host = Runtime::start(
        host_settings(port),
        Some(Arc::new(DeskSecret::generate())),
        || {},
    );
    let (id, _) = standing(&host);

    serving.block_on(async {
        let mut caller = Caller::new(port).await;
        for _ in 0..5 {
            let (reason, detail) = caller.call(id, Some("guess")).await;
            assert_eq!(reason, RejectReason::BadPassword, "{detail:?}");
        }
        // Even the right password now, and the next ID along.
        let (reason, detail) = caller.call(id, Some(PASSWORD)).await;
        assert_eq!(reason, RejectReason::RateLimited);
        let detail = detail.expect("a refusal that says how long");
        assert!(detail.contains("Try again in"), "{detail}");
        let mut another = Caller::new(port).await;
        assert_eq!(
            another.call(id, Some("guess")).await.0,
            RejectReason::RateLimited
        );
        for update in host.drain() {
            assert!(
                !matches!(update, Update::Incoming { .. }),
                "a wrong password became a prompt"
            );
        }
        // Asking the person at the desk stays open to everyone.
        another.offer(id, None).await.expect("the prompt opens");
        wait_for(&host, "the prompt", |update| {
            matches!(update, Update::Incoming { .. }).then_some(())
        });
    });
}

#[test]
fn an_open_prompt_and_strangers_calling_do_not_stop_a_caller_with_the_password() {
    let (serving, port) = relay(0, None);
    let host = Runtime::start(
        host_settings(port),
        Some(Arc::new(DeskSecret::generate())),
        || {},
    );
    let (id, _) = standing(&host);

    serving.block_on(async {
        let mut stranger = Caller::new(port).await;
        let asking = stranger.offer(id, None).await.expect("the prompt opens");
        wait_for(&host, "the stranger's prompt", |update| {
            matches!(update, Update::Incoming { .. }).then_some(())
        });
        // With one prompt open, another caller without the password is told.
        let mut second = Caller::new(port).await;
        assert_eq!(second.call(id, None).await.0, RejectReason::Busy);

        // Whether this machine can share its screen is not what is asked here,
        // so how the owner's call goes on after this does not matter.
        let mut owner = Caller::new(port).await;
        owner.offer(id, Some(PASSWORD)).await.expect("let past");
        assert_eq!(stranger.refusal(asking).await.0, RejectReason::Busy);
    });
    wait_for(&host, "the prompt to go", |update| {
        matches!(update, Update::IncomingWithdrawn(Withdrawn::SignedInOver)).then_some(())
    });
}

/// Calls `to` from the app's own engine with the password box left empty, and
/// waits for the person at `host` to be asked.
fn ask_from_the_app(port: u16, host: &Runtime, to: PeerId) {
    let caller = Runtime::start(
        host_settings(port),
        Some(Arc::new(DeskSecret::generate())),
        || {},
    );
    let (caller_id, _) = standing(&caller);
    caller.send(Command::Connect {
        peer: to,
        password: String::new(),
    });
    wait_for(host, "the prompt", |update| match update {
        Update::Incoming {
            from,
            authenticated,
            ..
        } => {
            assert_eq!((from, authenticated), (caller_id, false));
            Some(())
        }
        _ => None,
    });
    wait_for(&caller, "word that it is waiting", |update| {
        matches!(update, Update::Link(LinkStatus::Asking)).then_some(())
    });
}

#[test]
fn the_app_asks_the_person_there_when_its_password_box_is_empty() {
    let (_serving, port) = relay(0, None);
    let key = Some(Arc::new(DeskSecret::generate()));
    let host = Runtime::start(host_settings(port), key, || {});
    let (id, _) = standing(&host);
    ask_from_the_app(port, &host, id);
}

#[test]
fn the_app_can_still_ask_while_guessers_keep_the_password_shut() {
    let (serving, port) = relay(0, None);
    let key = Some(Arc::new(DeskSecret::generate()));
    let host = Runtime::start(host_settings(port), key, || {});
    let (id, _) = standing(&host);
    serving.block_on(async {
        for _ in 0..5 {
            let mut guesser = Caller::new(port).await;
            guesser.call(id, Some("guess")).await;
        }
        let refused = Caller::new(port).await.call(id, Some(PASSWORD)).await;
        assert_eq!(refused.0, RejectReason::RateLimited);
    });
    ask_from_the_app(port, &host, id);
}

#[test]
fn the_app_says_a_wrong_password_was_refused_and_how_else_to_get_in() {
    let (_serving, port) = relay(0, None);
    let key = Some(Arc::new(DeskSecret::generate()));
    let host = Runtime::start(host_settings(port), key, || {});
    let (id, _) = standing(&host);
    let caller = Runtime::start(
        host_settings(port),
        Some(Arc::new(DeskSecret::generate())),
        || {},
    );
    standing(&caller);
    caller.send(Command::Connect {
        peer: id,
        password: "guess".into(),
    });
    let end = wait_for(&caller, "the refusal", |update| match update {
        Update::SessionEnded(end) => Some(end),
        _ => None,
    });
    assert!(end.never_opened);
    assert_eq!(end.reconnect, None, "a refused first call is not repeated");
    assert_eq!(
        end.why,
        "The password is not right. You can also leave the password empty to ask the person there."
    );
}
