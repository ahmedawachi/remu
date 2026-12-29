//! End-to-end tests: a real relay on an ephemeral port, driven by real
//! WebSocket clients.
//!
//! The unit tests in `src/` prove the registry and the parsers in isolation.
//! These prove the thing an actual desk app talks to: the HTTP upgrade, the
//! JSON on the wire, the routing between two sockets, and what happens to one
//! peer when the other's TCP connection dies.
//!
//! Every wait here is a wait for a specific event with a deadline, never a
//! fixed sleep: a test that sleeps is a test that is slow when it passes and
//! flaky when it fails.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};

use remu_proto::{
    register_message, ClientToServer, DeskSecret, ErrorCode, IceCandidate, IdStatus, PeerId,
    RegisterNonce, RejectReason, SdpKind, ServerToClient, SessionDescription, SessionId, Sig,
    CLOSE_REPLACED, MAX_SIGNALING_MESSAGE_BYTES, PROTOCOL_VERSION,
};
use remu_relay::{
    IceConfig, Relay, RelayConfig, RelayError, RelayHandle, StoreError, DEFAULT_TURN_TTL_SECS,
};

/// Long enough that a loaded CI box does not trip it, short enough that a
/// genuinely missing message fails the run rather than hanging it.
const DEADLINE: Duration = Duration::from_secs(5);

/// How long "nothing else arrives" is observed for. Only used in the negative
/// assertions, where there is no event to wait for by definition.
const QUIET: Duration = Duration::from_millis(300);

fn peer(raw: u32) -> PeerId {
    PeerId::new(raw).expect("a nine-digit test id")
}

/// A relay bound to port 0 and serving, plus everything needed to stop it.
struct TestRelay {
    addr: SocketAddr,
    handle: RelayHandle,
    stop: Option<oneshot::Sender<()>>,
    task: JoinHandle<()>,
}

impl TestRelay {
    async fn start() -> Self {
        Self::start_with(RelayConfig::default()).await
    }

    async fn start_with(config: RelayConfig) -> Self {
        // Loopback rather than the default unspecified address: the tests must
        // not open a listener to the network, and Windows will not connect to
        // 0.0.0.0.
        let config = RelayConfig {
            host: IpAddr::V4(Ipv4Addr::LOCALHOST),
            port: 0,
            ..config
        };
        let relay = Relay::bind(config)
            .await
            .expect("bind on an ephemeral port");
        let addr = relay.local_addr();
        let handle = relay.handle();
        let (stop, stopped) = oneshot::channel();
        let task = tokio::spawn(async move {
            let shutdown = async {
                let _ = stopped.await;
            };
            relay.serve_with_shutdown(shutdown).await.expect("serve");
        });
        Self {
            addr,
            handle,
            stop: Some(stop),
            task,
        }
    }

    fn url(&self) -> String {
        format!("ws://{}/", self.addr)
    }

    async fn client(&self) -> Client {
        Client::connect(&self.url()).await
    }

    /// Connects a client and completes registration, so a test that is not
    /// about registration reads as the scenario it is testing.
    async fn registered(&self, preferred: Option<PeerId>, alias: Option<&str>) -> (Client, PeerId) {
        let mut client = self.client().await;
        let id = client
            .register(ClientToServer::Register {
                protocol: PROTOCOL_VERSION,
                preferred_id: preferred,
                alias: alias.map(str::to_owned),
                key: None,
                audience: None,
                token: None,
                yields: false,
            })
            .await;
        (client, id)
    }

    /// Plain HTTP/1.1 over the same port, for the endpoints that are not
    /// WebSocket. Returns the status line and the body.
    async fn http_get(&self, path: &str) -> (String, String) {
        self.http_get_with(path, "").await
    }

    /// As [`Self::http_get`], with extra header lines, each ending in CRLF.
    async fn http_get_with(&self, path: &str, headers: &str) -> (String, String) {
        let mut socket = TcpStream::connect(self.addr).await.expect("connect");
        let request = format!(
            "GET {path} HTTP/1.1\r\nHost: {}\r\n{headers}Connection: close\r\n\r\n",
            self.addr
        );
        socket
            .write_all(request.as_bytes())
            .await
            .expect("write the request");
        let mut raw = String::new();
        timeout(DEADLINE, socket.read_to_string(&mut raw))
            .await
            .expect("the relay answered within the deadline")
            .expect("read the response");
        let (head, body) = raw.split_once("\r\n\r\n").expect("a complete response");
        let status = head.lines().next().unwrap_or_default().to_owned();
        (status, body.to_owned())
    }
}

impl Drop for TestRelay {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        // Graceful shutdown waits for live connections, and a test that is
        // asserting on a half-dead socket may well still hold one.
        self.task.abort();
    }
}

/// What a client saw when the relay hung up on it.
#[derive(Debug)]
struct Closed {
    /// Signalling messages delivered before the close, if any. A relay that
    /// is supposed to disconnect without answering must leave this empty.
    before: Vec<ServerToClient>,
}

struct Client {
    ws: WebSocketStream<MaybeTlsStream<TcpStream>>,
}

impl Client {
    async fn connect(url: &str) -> Self {
        let (ws, response) = timeout(DEADLINE, connect_async(url))
            .await
            .expect("the upgrade completed within the deadline")
            .expect("the relay accepted the WebSocket upgrade");
        assert_eq!(response.status().as_u16(), 101, "expected a 101 upgrade");
        Self { ws }
    }

    /// Connects as if through a reverse proxy that set `X-Forwarded-For`.
    async fn connect_forwarded(url: &str, forwarded_for: &str) -> Self {
        let mut request = url.into_client_request().expect("a valid test URL");
        request.headers_mut().insert(
            "x-forwarded-for",
            forwarded_for.parse().expect("a valid header value"),
        );
        let (ws, response) = timeout(DEADLINE, connect_async(request))
            .await
            .expect("the upgrade completed within the deadline")
            .expect("the relay accepted the WebSocket upgrade");
        assert_eq!(response.status().as_u16(), 101, "expected a 101 upgrade");
        Self { ws }
    }

    async fn send(&mut self, msg: &ClientToServer) {
        let json = serde_json::to_string(msg).expect("the protocol serializes");
        self.send_raw(json).await;
    }

    async fn send_raw(&mut self, text: String) {
        timeout(DEADLINE, self.ws.send(Message::text(text)))
            .await
            .expect("the send completed within the deadline")
            .expect("the socket accepted the frame");
    }

    /// The next signalling message, as JSON, so a test can assert on the wire
    /// form and not only on what serde was willing to parse.
    async fn recv_json(&mut self) -> serde_json::Value {
        let text = timeout(DEADLINE, self.next_text())
            .await
            .expect("the relay answered within the deadline");
        serde_json::from_str(&text).expect("the relay sent JSON")
    }

    async fn recv(&mut self) -> ServerToClient {
        let value = self.recv_json().await;
        serde_json::from_value(value.clone())
            .unwrap_or_else(|err| panic!("{value} is not a protocol message: {err}"))
    }

    async fn next_text(&mut self) -> String {
        loop {
            let frame = self
                .ws
                .next()
                .await
                .expect("the relay closed the connection instead of answering")
                .expect("reading from the relay failed");
            match frame {
                Message::Text(text) => return text.as_str().to_owned(),
                // The relay heartbeats idle connections; tungstenite answers
                // the ping for us, so it is only noise here.
                Message::Ping(_) | Message::Pong(_) => continue,
                other => panic!("expected a JSON text frame, got {other:?}"),
            }
        }
    }

    /// Sends `register` and asserts the relay welcomed it and then offered
    /// ICE servers, returning the allocated ID.
    async fn register(&mut self, msg: ClientToServer) -> PeerId {
        self.send(&msg).await;
        let id = match self.recv().await {
            ServerToClient::Welcome {
                peer_id, protocol, ..
            } => {
                assert_eq!(protocol, PROTOCOL_VERSION);
                peer_id
            }
            other => panic!("expected a welcome, got {other:?}"),
        };
        match self.recv().await {
            ServerToClient::IceServers { .. } => {}
            other => panic!("expected ice-servers straight after the welcome, got {other:?}"),
        }
        id
    }

    /// Reads until the relay hangs up, collecting anything it said first.
    async fn wait_until_closed(&mut self) -> Closed {
        let collect = async {
            let mut before = Vec::new();
            while let Some(frame) = self.ws.next().await {
                match frame {
                    Ok(Message::Text(text)) => match serde_json::from_str(text.as_str()) {
                        Ok(msg) => before.push(msg),
                        Err(err) => panic!("the relay sent JSON it cannot parse back: {err}"),
                    },
                    // A close frame, or a transport error from a reset: both
                    // mean the relay is done with this connection.
                    Ok(Message::Close(_)) | Err(_) => break,
                    Ok(_) => continue,
                }
            }
            Closed { before }
        };
        timeout(DEADLINE, collect)
            .await
            .expect("the relay hung up within the deadline")
    }

    /// Reads until the relay hangs up and returns the close code it gave,
    /// skipping anything said before it.
    async fn close_code(&mut self) -> Option<u16> {
        let read = async {
            while let Some(frame) = self.ws.next().await {
                match frame {
                    Ok(Message::Close(frame)) => return frame.map(|f| u16::from(f.code)),
                    Ok(_) => continue,
                    Err(_) => return None,
                }
            }
            None
        };
        timeout(DEADLINE, read)
            .await
            .expect("the relay hung up within the deadline")
    }

    /// Asserts the relay stays silent. Used only where the correct behaviour
    /// is the absence of a message, which nothing can be awaited for.
    async fn expect_silence(&mut self) {
        if let Ok(frame) = timeout(QUIET, self.next_text()).await {
            panic!("expected no further message, got {frame}");
        }
    }
}

fn sdp(kind: SdpKind) -> SessionDescription {
    SessionDescription {
        kind,
        sdp: "v=0\r\no=- 0 0 IN IP4 127.0.0.1\r\n".into(),
    }
}

fn candidate(foundation: &str) -> IceCandidate {
    IceCandidate {
        candidate: format!("candidate:{foundation} 1 udp 2130706431 192.0.2.1 5000 typ host"),
        sdp_mid: Some("0".into()),
        sdp_mline_index: Some(0),
        username_fragment: None,
    }
}

#[tokio::test]
async fn two_clients_are_welcomed_with_distinct_nine_digit_ids() {
    let relay = TestRelay::start().await;

    let mut first = relay.client().await;
    let mut second = relay.client().await;
    let open = ClientToServer::Register {
        protocol: PROTOCOL_VERSION,
        preferred_id: None,
        alias: None,
        key: None,
        audience: None,
        token: None,
        yields: false,
    };
    first.send(&open).await;
    second.send(&open).await;

    let mut ids = Vec::new();
    for client in [&mut first, &mut second] {
        let welcome = client.recv_json().await;
        let offer = client.recv_json().await;
        assert_eq!(offer["type"], "ice-servers", "{offer}");
        assert_eq!(welcome["type"], "welcome");
        assert_eq!(welcome["protocol"], PROTOCOL_VERSION);
        assert!(
            welcome["server"]
                .as_str()
                .unwrap_or_default()
                .starts_with("remu-relay/"),
            "the welcome must name the server: {welcome}"
        );
        let raw = welcome["peerId"].as_str().expect("peerId is a JSON string");
        assert_eq!(raw.len(), 9, "peer ids are nine digits: {raw:?}");
        assert!(raw.bytes().all(|b| b.is_ascii_digit()), "{raw:?}");
        ids.push(raw.parse::<PeerId>().expect("a well-formed peer id"));
    }

    assert_ne!(ids[0], ids[1], "two clients must not share an id");
    assert_eq!(relay.handle.connected_clients(), 2);
    assert!(relay.handle.is_online(ids[0]) && relay.handle.is_online(ids[1]));
}

#[tokio::test]
async fn carries_a_whole_connect_to_bye_exchange_between_two_peers() {
    let relay = TestRelay::start().await;
    let (mut controller, controller_id) = relay
        .registered(Some(peer(111_111_111)), Some("Ahmed's Mac"))
        .await;
    let (mut host, host_id) = relay
        .registered(Some(peer(222_222_222)), Some("Reception PC"))
        .await;
    let session = SessionId::random();

    controller
        .send(&ClientToServer::Connect {
            to: host_id,
            session_id: session,
        })
        .await;
    match host.recv().await {
        ServerToClient::Connect {
            from,
            from_alias,
            session_id,
        } => {
            assert_eq!(from, controller_id, "`to` must be rewritten to the sender");
            assert_eq!(from_alias.as_deref(), Some("Ahmed's Mac"));
            assert_eq!(session_id, session);
        }
        other => panic!("expected a connect, got {other:?}"),
    }

    host.send(&ClientToServer::Challenge {
        to: controller_id,
        session_id: session,
        nonce: "a1b2c3".into(),
        needs_password: true,
    })
    .await;
    match controller.recv().await {
        ServerToClient::Challenge {
            from,
            session_id,
            nonce,
            needs_password,
        } => {
            assert_eq!(from, host_id);
            assert_eq!(session_id, session);
            assert_eq!(nonce, "a1b2c3");
            assert!(needs_password);
        }
        other => panic!("expected a challenge, got {other:?}"),
    }

    controller
        .send(&ClientToServer::Offer {
            to: host_id,
            session_id: session,
            sdp: sdp(SdpKind::Offer),
            auth: Some("deadbeef".into()),
        })
        .await;
    match host.recv().await {
        ServerToClient::Offer {
            from,
            from_alias,
            session_id,
            sdp,
            auth,
        } => {
            assert_eq!(from, controller_id);
            assert_eq!(from_alias.as_deref(), Some("Ahmed's Mac"));
            assert_eq!(session_id, session);
            assert_eq!(sdp.kind, SdpKind::Offer);
            assert!(sdp.sdp.starts_with("v=0"), "the SDP must arrive verbatim");
            assert_eq!(
                auth.as_deref(),
                Some("deadbeef"),
                "the relay must forward the auth proof untouched"
            );
        }
        other => panic!("expected an offer, got {other:?}"),
    }

    host.send(&ClientToServer::Answer {
        to: controller_id,
        session_id: session,
        sdp: sdp(SdpKind::Answer),
    })
    .await;
    match controller.recv().await {
        ServerToClient::Answer {
            from,
            session_id,
            sdp,
        } => {
            assert_eq!(from, host_id);
            assert_eq!(session_id, session);
            assert_eq!(sdp.kind, SdpKind::Answer);
        }
        other => panic!("expected an answer, got {other:?}"),
    }

    controller
        .send(&ClientToServer::Ice {
            to: host_id,
            session_id: session,
            candidate: candidate("1"),
        })
        .await;
    host.send(&ClientToServer::Ice {
        to: controller_id,
        session_id: session,
        candidate: candidate("2"),
    })
    .await;
    match host.recv().await {
        ServerToClient::Ice {
            from, candidate, ..
        } => {
            assert_eq!(from, controller_id);
            assert!(candidate.candidate.contains("candidate:1"));
            assert_eq!(candidate.sdp_mid.as_deref(), Some("0"));
            assert_eq!(candidate.sdp_mline_index, Some(0));
        }
        other => panic!("expected ice, got {other:?}"),
    }
    match controller.recv().await {
        ServerToClient::Ice {
            from, candidate, ..
        } => {
            assert_eq!(from, host_id);
            assert!(candidate.candidate.contains("candidate:2"));
        }
        other => panic!("expected ice, got {other:?}"),
    }

    controller
        .send(&ClientToServer::Bye {
            to: host_id,
            session_id: session,
        })
        .await;
    match host.recv().await {
        ServerToClient::Bye { from, session_id } => {
            assert_eq!(from, controller_id);
            assert_eq!(session_id, session);
        }
        other => panic!("expected a bye, got {other:?}"),
    }
}

#[tokio::test]
async fn honours_a_preferred_id_that_is_free_and_refuses_one_that_is_taken() {
    let relay = TestRelay::start().await;
    let wanted = peer(123_456_789);

    let (_holder, granted) = relay.registered(Some(wanted), None).await;
    assert_eq!(granted, wanted, "a free preferred id must be honoured");

    let (_latecomer, other) = relay.registered(Some(wanted), None).await;
    assert_ne!(
        other, wanted,
        "an id another client holds must not be handed out twice"
    );
    assert_eq!(relay.handle.connected_clients(), 2);
}

#[tokio::test]
async fn answers_the_sender_with_peer_offline_when_the_destination_is_not_connected() {
    let relay = TestRelay::start().await;
    let (mut controller, _) = relay.registered(Some(peer(111_111_111)), None).await;
    let absent = peer(999_999_999);
    assert!(!relay.handle.is_online(absent));
    let session = SessionId::random();

    controller
        .send(&ClientToServer::Offer {
            to: absent,
            session_id: session,
            sdp: sdp(SdpKind::Offer),
            auth: None,
        })
        .await;

    match controller.recv().await {
        ServerToClient::Reject {
            from,
            session_id,
            reason,
            ..
        } => {
            assert_eq!(
                from, absent,
                "the reject must read as if it came from the peer that was asked for"
            );
            assert_eq!(session_id, session, "the session must match the attempt");
            assert_eq!(reason, RejectReason::PeerOffline);
        }
        other => panic!("expected a peer-offline reject, got {other:?}"),
    }
}

#[tokio::test]
async fn refuses_every_message_sent_before_register() {
    let relay = TestRelay::start().await;
    let mut client = relay.client().await;

    for msg in [
        ClientToServer::Ping,
        ClientToServer::Lookup {
            peer_id: peer(222_222_222),
        },
        ClientToServer::Connect {
            to: peer(222_222_222),
            session_id: SessionId::random(),
        },
    ] {
        client.send(&msg).await;
        match client.recv().await {
            ServerToClient::Error { code, .. } => {
                assert_eq!(code, ErrorCode::NotRegistered, "for {msg:?}");
            }
            other => panic!("expected not-registered for {msg:?}, got {other:?}"),
        }
    }

    // Refusal, not disconnection: the client may still register afterwards.
    let id = client
        .register(ClientToServer::Register {
            protocol: PROTOCOL_VERSION,
            preferred_id: None,
            alias: None,
            key: None,
            audience: None,
            token: None,
            yields: false,
        })
        .await;
    assert!(relay.handle.is_online(id));
}

#[tokio::test]
async fn refuses_a_register_that_speaks_another_protocol_version() {
    let relay = TestRelay::start().await;
    let mut client = relay.client().await;

    client
        .send(&ClientToServer::Register {
            protocol: PROTOCOL_VERSION.wrapping_add(1),
            preferred_id: None,
            alias: None,
            key: None,
            audience: None,
            token: None,
            yields: false,
        })
        .await;

    match client.recv().await {
        ServerToClient::Error { code, message } => {
            assert_eq!(code, ErrorCode::UnsupportedProtocol);
            assert!(
                message.contains(&PROTOCOL_VERSION.to_string()),
                "the refusal must say which version the relay speaks: {message:?}"
            );
        }
        other => panic!("expected unsupported-protocol, got {other:?}"),
    }
    assert_eq!(
        relay.handle.connected_clients(),
        0,
        "a refused register must not allocate an id"
    );
}

#[tokio::test]
async fn refuses_a_second_register_on_the_same_connection() {
    let relay = TestRelay::start().await;
    let (mut client, id) = relay.registered(Some(peer(111_111_111)), None).await;

    client
        .send(&ClientToServer::Register {
            protocol: PROTOCOL_VERSION,
            preferred_id: Some(peer(222_222_222)),
            alias: None,
            key: None,
            audience: None,
            token: None,
            yields: false,
        })
        .await;

    match client.recv().await {
        ServerToClient::Error { code, .. } => assert_eq!(code, ErrorCode::AlreadyRegistered),
        other => panic!("expected already-registered, got {other:?}"),
    }
    assert_eq!(
        relay.handle.connected_clients(),
        1,
        "the refused second register must not have taken a second id"
    );
    assert!(relay.handle.is_online(id) && !relay.handle.is_online(peer(222_222_222)));

    // The original identity still works.
    client.send(&ClientToServer::Lookup { peer_id: id }).await;
    match client.recv().await {
        ServerToClient::LookupResult { online, .. } => assert!(online),
        other => panic!("expected a lookup result, got {other:?}"),
    }
}

#[tokio::test]
async fn accepts_the_configured_token_and_refuses_a_wrong_or_missing_one() {
    let relay = TestRelay::start_with(RelayConfig {
        token: Some("s3cret-token".into()),
        ..Default::default()
    })
    .await;

    let mut good = relay.client().await;
    let id = good
        .register(ClientToServer::Register {
            protocol: PROTOCOL_VERSION,
            preferred_id: None,
            alias: None,
            key: None,
            audience: None,
            token: Some("s3cret-token".into()),
            yields: false,
        })
        .await;
    assert!(relay.handle.is_online(id));

    for offered in [None, Some("wrong-token".to_owned()), Some(String::new())] {
        let mut client = relay.client().await;
        client
            .send(&ClientToServer::Register {
                protocol: PROTOCOL_VERSION,
                preferred_id: None,
                alias: None,
                key: None,
                audience: None,
                token: offered.clone(),
                yields: false,
            })
            .await;
        match client.recv().await {
            ServerToClient::Error { code, message } => {
                assert_eq!(code, ErrorCode::Unauthorized, "for token {offered:?}");
                assert!(
                    !message.contains("s3cret"),
                    "the refusal must not echo the secret: {message:?}"
                );
            }
            other => panic!("expected unauthorized for {offered:?}, got {other:?}"),
        }
    }

    assert_eq!(
        relay.handle.connected_clients(),
        1,
        "only the authorized client holds an id"
    );
}

#[tokio::test]
async fn disconnects_a_client_that_sends_more_than_the_signalling_size_limit() {
    let relay = TestRelay::start().await;
    let noisy_id = peer(111_111_111);
    let (mut noisy, _) = relay.registered(Some(noisy_id), None).await;
    let (mut witness, witness_id) = relay.registered(Some(peer(222_222_222)), None).await;
    // A live session with a witness turns "the relay dropped it" into an event
    // this test can await, rather than a socket state it has to guess at.
    noisy
        .send(&ClientToServer::Connect {
            to: witness_id,
            session_id: SessionId::random(),
        })
        .await;
    witness.recv().await;

    noisy
        .send_raw("x".repeat(MAX_SIGNALING_MESSAGE_BYTES + 1))
        .await;

    let closed = noisy.wait_until_closed().await;
    assert!(
        closed.before.is_empty(),
        "the relay must hang up rather than answer an oversized message, got {:?}",
        closed.before
    );
    assert!(
        matches!(witness.recv().await, ServerToClient::Bye { from, .. } if from == noisy_id),
        "the oversized sender must be torn down, not merely ignored"
    );
    assert!(!relay.handle.is_online(noisy_id));

    // The relay itself survives: another client can still register.
    let (_survivor, id) = relay.registered(Some(peer(333_333_333)), None).await;
    assert!(relay.handle.is_online(id));
}

#[tokio::test]
async fn tells_the_surviving_peer_when_its_partner_drops_the_socket() {
    let relay = TestRelay::start().await;
    let (mut controller, controller_id) = relay.registered(Some(peer(111_111_111)), None).await;
    let (mut host, host_id) = relay.registered(Some(peer(222_222_222)), None).await;
    let session = SessionId::random();

    controller
        .send(&ClientToServer::Connect {
            to: host_id,
            session_id: session,
        })
        .await;
    host.recv().await;

    drop(controller);

    match host.recv().await {
        ServerToClient::Bye { from, session_id } => {
            assert_eq!(from, controller_id);
            assert_eq!(session_id, session);
        }
        other => panic!("expected a bye for the dead peer, got {other:?}"),
    }
    assert!(!relay.handle.is_online(controller_id));
    assert_eq!(relay.handle.connected_clients(), 1);
}

#[tokio::test]
async fn does_not_repeat_a_bye_for_a_session_the_peers_already_ended() {
    let relay = TestRelay::start().await;
    let (mut controller, _) = relay.registered(Some(peer(111_111_111)), None).await;
    let (mut host, host_id) = relay.registered(Some(peer(222_222_222)), None).await;
    let session = SessionId::random();

    controller
        .send(&ClientToServer::Connect {
            to: host_id,
            session_id: session,
        })
        .await;
    host.recv().await;
    controller
        .send(&ClientToServer::Bye {
            to: host_id,
            session_id: session,
        })
        .await;
    host.recv().await;

    drop(controller);

    host.expect_silence().await;
}

#[tokio::test]
async fn hands_a_disconnected_clients_id_to_the_next_client_that_asks_for_it() {
    let relay = TestRelay::start().await;
    let reused = peer(111_111_111);
    let (mut leaver, _) = relay.registered(Some(reused), None).await;
    let (mut witness, witness_id) = relay.registered(Some(peer(222_222_222)), None).await;

    // Putting the two in a session gives the test an event to wait on: the
    // witness's `bye` is the relay saying it has finished the teardown.
    leaver
        .send(&ClientToServer::Connect {
            to: witness_id,
            session_id: SessionId::random(),
        })
        .await;
    witness.recv().await;
    drop(leaver);
    assert!(matches!(
        witness.recv().await,
        ServerToClient::Bye { from, .. } if from == reused
    ));

    let (_newcomer, granted) = relay.registered(Some(reused), None).await;
    assert_eq!(granted, reused, "a freed id must be allocatable again");
}

#[tokio::test]
async fn healthz_says_ok_and_nothing_about_how_many_desks_are_online() {
    let relay = TestRelay::start().await;
    let (_client, _) = relay.registered(None, None).await;

    let (status, body) = relay.http_get("/healthz").await;

    assert!(
        status.starts_with("HTTP/1.1 200"),
        "status line: {status:?}"
    );
    let json: serde_json::Value = serde_json::from_str(&body).expect("a JSON body");
    assert_eq!(json, serde_json::json!({ "status": "ok" }));
}

#[tokio::test]
async fn stats_answer_a_direct_request_from_this_machine_with_the_counters() {
    let relay = TestRelay::start().await;
    let (mut caller, _) = relay.registered(None, None).await;
    let (mut host, host_id) = relay.registered(None, None).await;
    caller
        .send(&ClientToServer::Connect {
            to: host_id,
            session_id: SessionId::random(),
        })
        .await;
    assert!(matches!(host.recv().await, ServerToClient::Connect { .. }));

    let (status, body) = relay.http_get("/stats").await;

    assert!(
        status.starts_with("HTTP/1.1 200"),
        "status line: {status:?}"
    );
    let json: serde_json::Value = serde_json::from_str(&body).expect("a JSON body");
    assert_eq!(json["status"], "ok");
    assert_eq!(json["registered"], 2);
    assert_eq!(json["sessions"], 1);
    assert_eq!(json["ids"]["lent"], 2);
    assert_eq!(json["ids"]["nearlyFull"], false);
    assert_eq!(json["turn"]["configured"], false);
    assert!(json["uptimeSeconds"].is_u64(), "{json}");
    assert!(json["limiterKeys"].is_u64(), "{json}");
}

#[tokio::test]
async fn stats_are_not_found_for_a_request_that_came_through_the_proxy() {
    let relay = TestRelay::start_with(RelayConfig {
        trusted_proxies: vec![IpAddr::V4(Ipv4Addr::LOCALHOST)],
        ..Default::default()
    })
    .await;

    let (status, body) = relay
        .http_get_with("/stats", "X-Forwarded-For: 198.51.100.1\r\n")
        .await;

    assert!(
        status.starts_with("HTTP/1.1 404"),
        "status line: {status:?}"
    );
    assert!(!body.contains("registered"), "{body}");
}

#[tokio::test]
async fn a_lookup_reports_an_online_peer_with_its_alias_and_an_offline_one_without() {
    let relay = TestRelay::start().await;
    let (_reception, reception_id) = relay
        .registered(Some(peer(222_222_222)), Some("  Reception PC  "))
        .await;
    let (mut asker, _) = relay.registered(Some(peer(111_111_111)), None).await;

    asker
        .send(&ClientToServer::Lookup {
            peer_id: reception_id,
        })
        .await;
    match asker.recv().await {
        ServerToClient::LookupResult {
            peer_id,
            online,
            alias,
        } => {
            assert_eq!(peer_id, reception_id);
            assert!(online);
            assert_eq!(
                alias.as_deref(),
                Some("Reception PC"),
                "the alias must come back trimmed"
            );
        }
        other => panic!("expected a lookup result, got {other:?}"),
    }

    let absent = peer(999_999_999);
    asker
        .send(&ClientToServer::Lookup { peer_id: absent })
        .await;
    match asker.recv().await {
        ServerToClient::LookupResult {
            peer_id,
            online,
            alias,
        } => {
            assert_eq!(peer_id, absent);
            assert!(!online);
            assert_eq!(alias, None, "an offline peer has no alias to report");
        }
        other => panic!("expected a lookup result, got {other:?}"),
    }
}

#[tokio::test]
async fn answers_a_malformed_message_with_an_error_and_keeps_the_connection() {
    let relay = TestRelay::start().await;
    let (mut client, id) = relay.registered(Some(peer(111_111_111)), None).await;

    for bad in [
        "{".to_owned(),
        r#"{"type":"shutdown"}"#.to_owned(),
        r#"{"type":"lookup","peerId":"42"}"#.to_owned(),
    ] {
        client.send_raw(bad.clone()).await;
        match client.recv().await {
            ServerToClient::Error { code, message } => {
                assert_eq!(code, ErrorCode::MalformedMessage, "for {bad}");
                assert!(
                    !message.contains("shutdown") && !message.contains("42"),
                    "the error must not echo what the client sent: {message:?}"
                );
            }
            other => panic!("expected malformed-message for {bad}, got {other:?}"),
        }
    }

    client.send(&ClientToServer::Ping).await;
    assert_eq!(client.recv().await, ServerToClient::Pong);
    assert!(
        relay.handle.is_online(id),
        "the client kept its id throughout"
    );
}

#[tokio::test]
async fn keeps_two_concurrent_sessions_apart() {
    let relay = TestRelay::start().await;
    let (mut alice, alice_id) = relay.registered(Some(peer(111_111_111)), None).await;
    let (mut bob, bob_id) = relay.registered(Some(peer(222_222_222)), None).await;
    let (mut carol, carol_id) = relay.registered(Some(peer(333_333_333)), None).await;
    let with_bob = SessionId::random();
    let with_carol = SessionId::random();

    alice
        .send(&ClientToServer::Connect {
            to: bob_id,
            session_id: with_bob,
        })
        .await;
    alice
        .send(&ClientToServer::Connect {
            to: carol_id,
            session_id: with_carol,
        })
        .await;

    match bob.recv().await {
        ServerToClient::Connect {
            from, session_id, ..
        } => {
            assert_eq!(from, alice_id);
            assert_eq!(session_id, with_bob);
        }
        other => panic!("expected a connect, got {other:?}"),
    }
    match carol.recv().await {
        ServerToClient::Connect {
            from, session_id, ..
        } => {
            assert_eq!(from, alice_id);
            assert_eq!(session_id, with_carol);
        }
        other => panic!("expected a connect, got {other:?}"),
    }

    // Ending one session must not disturb the other.
    alice
        .send(&ClientToServer::Bye {
            to: bob_id,
            session_id: with_bob,
        })
        .await;
    assert!(matches!(
        bob.recv().await,
        ServerToClient::Bye { session_id, .. } if session_id == with_bob
    ));
    drop(alice);
    assert!(matches!(
        carol.recv().await,
        ServerToClient::Bye { from, session_id } if from == alice_id && session_id == with_carol
    ));
    bob.expect_silence().await;
}

#[tokio::test]
async fn refuses_a_binary_frame_without_dropping_the_client() {
    let relay = TestRelay::start().await;
    let (mut client, _) = relay.registered(Some(peer(111_111_111)), None).await;

    timeout(DEADLINE, client.ws.send(Message::binary(vec![0u8, 1, 2])))
        .await
        .expect("the send completed within the deadline")
        .expect("the socket accepted the frame");

    match client.recv().await {
        ServerToClient::Error { code, .. } => assert_eq!(code, ErrorCode::MalformedMessage),
        other => panic!("expected malformed-message, got {other:?}"),
    }
    client.send(&ClientToServer::Ping).await;
    assert_eq!(client.recv().await, ServerToClient::Pong);
}

#[tokio::test]
async fn rate_limits_a_flood_of_messages_from_one_client() {
    let relay = TestRelay::start_with(RelayConfig {
        messages_per_second: 1.0,
        message_burst: 3,
        ..Default::default()
    })
    .await;
    let mut client = relay.client().await;
    // The burst is spent by `register` plus the pings below, so the limit is
    // reached inside one test without waiting for a refill.
    client
        .register(ClientToServer::Register {
            protocol: PROTOCOL_VERSION,
            preferred_id: Some(peer(111_111_111)),
            alias: None,
            key: None,
            audience: None,
            token: None,
            yields: false,
        })
        .await;

    let mut limited = None;
    for _ in 0..6 {
        client.send(&ClientToServer::Ping).await;
        match client.recv().await {
            ServerToClient::Pong => continue,
            ServerToClient::Error { code, .. } => {
                limited = Some(code);
                break;
            }
            other => panic!("expected a pong or an error, got {other:?}"),
        }
    }
    assert_eq!(
        limited,
        Some(ErrorCode::RateLimited),
        "a client past its quota must be told, not silently served"
    );
    assert!(
        relay.handle.is_online(peer(111_111_111)),
        "rate limiting throttles, it does not disconnect"
    );
}

#[tokio::test]
async fn rate_limits_registrations_from_one_address() {
    let relay = TestRelay::start_with(RelayConfig {
        registrations_per_minute: 1.0,
        registration_burst: 2,
        ..Default::default()
    })
    .await;

    let mut outcomes = Vec::new();
    let mut clients = Vec::new();
    for _ in 0..4 {
        let mut client = relay.client().await;
        client
            .send(&ClientToServer::Register {
                protocol: PROTOCOL_VERSION,
                preferred_id: None,
                alias: None,
                key: None,
                audience: None,
                token: None,
                yields: false,
            })
            .await;
        outcomes.push(client.recv().await);
        clients.push(client);
    }

    let welcomed = outcomes
        .iter()
        .filter(|msg| matches!(msg, ServerToClient::Welcome { .. }))
        .count();
    assert_eq!(welcomed, 2, "only the burst may register: {outcomes:?}");
    for refused in &outcomes[2..] {
        match refused {
            ServerToClient::Error { code, .. } => assert_eq!(*code, ErrorCode::RateLimited),
            other => panic!("expected rate-limited, got {other:?}"),
        }
    }
    assert_eq!(
        relay.handle.connected_clients(),
        2,
        "a rate-limited register must not have taken an id"
    );
}

/// Sends a bare `register` and returns whatever the relay answered first.
async fn try_register(client: &mut Client) -> ServerToClient {
    client
        .send(&ClientToServer::Register {
            protocol: PROTOCOL_VERSION,
            preferred_id: None,
            alias: None,
            key: None,
            audience: None,
            token: None,
            yields: false,
        })
        .await;
    client.recv().await
}

fn one_registration_per_address(trusted_proxies: Vec<IpAddr>) -> RelayConfig {
    RelayConfig {
        registrations_per_minute: 1.0,
        registration_burst: 1,
        trusted_proxies,
        ..Default::default()
    }
}

#[tokio::test]
async fn behind_a_trusted_proxy_each_forwarded_client_has_its_own_budget() {
    let relay = TestRelay::start_with(one_registration_per_address(vec![IpAddr::V4(
        Ipv4Addr::LOCALHOST,
    )]))
    .await;

    let mut first = Client::connect_forwarded(&relay.url(), "198.51.100.1").await;
    let mut second = Client::connect_forwarded(&relay.url(), "198.51.100.2").await;
    assert!(matches!(
        try_register(&mut first).await,
        ServerToClient::Welcome { .. }
    ));
    assert!(
        matches!(
            try_register(&mut second).await,
            ServerToClient::Welcome { .. }
        ),
        "a second desk behind the same proxy must not share the first one's budget"
    );

    // The same client again is still limited: the header names who it is.
    let mut again = Client::connect_forwarded(&relay.url(), "10.9.9.9, 198.51.100.1").await;
    match try_register(&mut again).await {
        ServerToClient::Error { code, .. } => assert_eq!(code, ErrorCode::RateLimited),
        other => panic!("expected rate-limited, got {other:?}"),
    }
}

#[tokio::test]
async fn an_untrusted_client_cannot_escape_its_budget_with_a_forged_forwarded_for() {
    let relay = TestRelay::start_with(one_registration_per_address(Vec::new())).await;

    let mut first = Client::connect_forwarded(&relay.url(), "198.51.100.1").await;
    let mut second = Client::connect_forwarded(&relay.url(), "198.51.100.2").await;
    assert!(matches!(
        try_register(&mut first).await,
        ServerToClient::Welcome { .. }
    ));
    match try_register(&mut second).await {
        ServerToClient::Error { code, .. } => assert_eq!(code, ErrorCode::RateLimited),
        other => panic!("a forged header bought a fresh budget: {other:?}"),
    }
}

#[tokio::test]
async fn a_trusted_proxy_that_does_not_name_the_client_is_refused_with_400() {
    let relay = TestRelay::start_with(one_registration_per_address(vec![IpAddr::V4(
        Ipv4Addr::LOCALHOST,
    )]))
    .await;

    let missing = timeout(DEADLINE, connect_async(relay.url()))
        .await
        .expect("the relay answered within the deadline");
    let garbage = {
        let mut request = relay.url().into_client_request().expect("a valid test URL");
        request.headers_mut().insert(
            "x-forwarded-for",
            "unknown".parse().expect("a header value"),
        );
        timeout(DEADLINE, connect_async(request))
            .await
            .expect("the relay answered within the deadline")
    };

    for outcome in [missing, garbage] {
        match outcome {
            Err(tokio_tungstenite::tungstenite::Error::Http(response)) => {
                assert_eq!(response.status().as_u16(), 400);
            }
            Err(other) => panic!("expected an HTTP 400, got {other}"),
            Ok(_) => panic!("the upgrade must be refused, not bucketed as the proxy"),
        }
    }
}

/// A TURN secret in a file of its own, removed with the guard.
struct SecretFile {
    dir: std::path::PathBuf,
    path: std::path::PathBuf,
}

impl SecretFile {
    fn new(name: &str, secret: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("remu-relay-e2e-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a scratch directory");
        let path = dir.join("turn.secret");
        std::fs::write(&path, format!("{secret}\n")).expect("write the secret");
        Self { dir, path }
    }
}

impl Drop for SecretFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

const TURN_SECRET: &str = "pS3kQ0r7m2Vb1xYc9dLzT4wN8hJf6aGe5uKiOlRqWsE";

fn with_turn(secret: &SecretFile) -> RelayConfig {
    RelayConfig {
        ice: IceConfig::build(
            vec!["stun:remu.guardyn.dev:3478".into()],
            vec!["turn:remu.guardyn.dev:3478".into()],
            Some(&secret.path),
            DEFAULT_TURN_TTL_SECS,
        )
        .expect("a valid TURN configuration"),
        ..Default::default()
    }
}

#[tokio::test]
async fn a_registered_desk_is_offered_stun_and_a_turn_credential_coturn_accepts() {
    let secret = SecretFile::new("offer", TURN_SECRET);
    let relay = TestRelay::start_with(with_turn(&secret)).await;
    let mut client = relay.client().await;
    client
        .send(&ClientToServer::Register {
            protocol: PROTOCOL_VERSION,
            preferred_id: Some(peer(123_456_789)),
            alias: None,
            key: None,
            audience: None,
            token: None,
            yields: false,
        })
        .await;
    assert!(matches!(
        client.recv().await,
        ServerToClient::Welcome { .. }
    ));

    let before = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("a clock after 1970")
        .as_secs();
    let offer = client.recv_json().await;
    assert_eq!(offer["type"], "ice-servers");
    assert_eq!(offer["stun"][0], "stun:remu.guardyn.dev:3478");
    assert_eq!(offer["ttlSeconds"], DEFAULT_TURN_TTL_SECS);
    let turn = &offer["turn"][0];
    assert_eq!(turn["urls"][0], "turn:remu.guardyn.dev:3478");

    let username = turn["username"].as_str().expect("a username");
    let (expiry, label) = username.split_once(':').expect("<expiry>:<label>");
    let expiry: u64 = expiry.parse().expect("a unix time");
    let ttl = u64::from(DEFAULT_TURN_TTL_SECS);
    assert!(
        (before + ttl - 5..=before + ttl + 5).contains(&expiry),
        "expiry {expiry} is not {ttl} s from {before}"
    );
    assert!(
        !label.contains("123456789"),
        "the desk ID must not be in the username"
    );

    // What coturn does with `use-auth-secret`: recompute and compare.
    let expected = remu_relay::TurnSecret::from_file(&secret.path)
        .expect("the same secret")
        .mint(label, expiry - ttl, DEFAULT_TURN_TTL_SECS);
    assert_eq!(turn["credential"], expected.1);
}

#[tokio::test]
async fn a_registered_desk_can_ask_for_fresh_ice_servers_and_a_stranger_cannot() {
    let secret = SecretFile::new("request", TURN_SECRET);
    let relay = TestRelay::start_with(with_turn(&secret)).await;

    let mut stranger = relay.client().await;
    stranger.send(&ClientToServer::IceServers).await;
    match stranger.recv().await {
        ServerToClient::Error { code, .. } => assert_eq!(code, ErrorCode::NotRegistered),
        other => panic!("credentials must go only to a registered desk, got {other:?}"),
    }

    let (mut desk, _) = relay.registered(None, None).await;
    desk.send(&ClientToServer::IceServers).await;
    match desk.recv().await {
        ServerToClient::IceServers {
            stun,
            turn,
            ttl_seconds,
        } => {
            assert_eq!(stun.len(), 1);
            assert_eq!(turn.len(), 1);
            assert_eq!(ttl_seconds, DEFAULT_TURN_TTL_SECS);
        }
        other => panic!("expected ice-servers, got {other:?}"),
    }
}

#[tokio::test]
async fn a_relay_with_no_ice_servers_says_so_with_empty_lists() {
    let relay = TestRelay::start().await;
    let mut client = relay.client().await;
    client
        .send(&ClientToServer::Register {
            protocol: PROTOCOL_VERSION,
            preferred_id: None,
            alias: None,
            key: None,
            audience: None,
            token: None,
            yields: false,
        })
        .await;
    assert!(matches!(
        client.recv().await,
        ServerToClient::Welcome { .. }
    ));
    assert_eq!(
        client.recv().await,
        ServerToClient::IceServers {
            stun: Vec::new(),
            turn: Vec::new(),
            ttl_seconds: 0
        }
    );
}

/// The HTTP status an upgrade was refused with.
async fn refused_upgrade_status(request: impl IntoClientRequest + Unpin) -> u16 {
    match timeout(DEADLINE, connect_async(request))
        .await
        .expect("the relay answered within the deadline")
    {
        Err(tokio_tungstenite::tungstenite::Error::Http(response)) => response.status().as_u16(),
        Err(other) => panic!("expected an HTTP refusal, got {other}"),
        Ok(_) => panic!("the upgrade should have been refused"),
    }
}

#[tokio::test]
async fn refuses_an_upgrade_past_one_clients_connection_cap_with_429() {
    let relay = TestRelay::start_with(RelayConfig {
        max_connections_per_ip: 2,
        ..Default::default()
    })
    .await;
    let (_a, _) = relay.registered(None, None).await;
    let (_b, _) = relay.registered(None, None).await;

    assert_eq!(refused_upgrade_status(relay.url()).await, 429);
}

#[tokio::test]
async fn refuses_an_ipv6_48_spread_over_its_64s_past_its_share_with_429() {
    let relay = TestRelay::start_with(RelayConfig {
        trusted_proxies: vec![IpAddr::V4(Ipv4Addr::LOCALHOST)],
        max_connections_per_ipv6_48: 2,
        ..Default::default()
    })
    .await;
    let _a = Client::connect_forwarded(&relay.url(), "2001:db8:1:1::1").await;
    let _b = Client::connect_forwarded(&relay.url(), "2001:db8:1:2::1").await;

    let mut third = relay.url().into_client_request().expect("a valid test URL");
    third.headers_mut().insert(
        "x-forwarded-for",
        "2001:db8:1:3::1".parse().expect("a valid header value"),
    );
    assert_eq!(refused_upgrade_status(third).await, 429);
    let _elsewhere = Client::connect_forwarded(&relay.url(), "2001:db8:2:1::1").await;
}

#[tokio::test]
async fn refuses_every_upgrade_once_the_relay_is_full_with_503() {
    let relay = TestRelay::start_with(RelayConfig {
        max_connections: 1,
        ..Default::default()
    })
    .await;
    let (_only, _) = relay.registered(None, None).await;

    assert_eq!(refused_upgrade_status(relay.url()).await, 503);
}

#[tokio::test]
async fn closes_a_connection_that_never_registers() {
    let relay = TestRelay::start_with(RelayConfig {
        register_timeout: Duration::from_millis(200),
        ..Default::default()
    })
    .await;
    let mut idle = relay.client().await;
    let (mut desk, _) = relay.registered(None, None).await;

    assert_eq!(idle.close_code().await, Some(1008));
    // A registered desk is past the deadline's reach.
    desk.send(&ClientToServer::Ping).await;
    assert_eq!(desk.recv().await, ServerToClient::Pong);
}

#[tokio::test]
async fn holds_a_refused_register_open_then_hangs_up_with_a_code_that_says_whether_to_retry() {
    // Longer than QUIET, so the silence below is read while the socket is
    // still held.
    let linger = Duration::from_millis(800);
    let relay = TestRelay::start_with(RelayConfig {
        token: Some("s3cret-token".into()),
        registrations_per_minute: 1.0,
        registration_burst: 1,
        refusal_linger: linger,
        ..Default::default()
    })
    .await;

    let started = Instant::now();
    let mut wrong_token = relay.client().await;
    assert!(matches!(
        try_register(&mut wrong_token).await,
        ServerToClient::Error {
            code: ErrorCode::Unauthorized,
            ..
        }
    ));
    // Held, not served: nothing it sends now is answered.
    wrong_token.send(&ClientToServer::Ping).await;
    wrong_token.expect_silence().await;
    assert_eq!(wrong_token.close_code().await, Some(1008));
    assert!(
        started.elapsed() >= linger,
        "closed after {:?}, before the linger was over",
        started.elapsed()
    );

    let started = Instant::now();
    let mut too_soon = relay.client().await;
    assert!(matches!(
        try_register(&mut too_soon).await,
        ServerToClient::Error {
            code: ErrorCode::RateLimited,
            ..
        }
    ));
    assert_eq!(too_soon.close_code().await, Some(1013));
    assert!(started.elapsed() >= linger);
}

#[tokio::test]
async fn an_outdated_desk_does_not_spend_the_registrations_of_current_desks_on_its_network() {
    let relay = TestRelay::start_with(one_registration_per_address(Vec::new())).await;

    let mut outdated = relay.client().await;
    for _ in 0..3 {
        outdated
            .send(&ClientToServer::Register {
                protocol: PROTOCOL_VERSION.wrapping_sub(1),
                preferred_id: None,
                alias: None,
                key: None,
                audience: None,
                token: None,
                yields: false,
            })
            .await;
    }
    match outdated.recv().await {
        ServerToClient::Error { code, .. } => assert_eq!(code, ErrorCode::UnsupportedProtocol),
        other => panic!("expected unsupported-protocol, got {other:?}"),
    }
    // One answer per socket: the repeats are ignored while it is held.
    outdated.expect_silence().await;

    let mut current = relay.client().await;
    assert!(matches!(
        try_register(&mut current).await,
        ServerToClient::Welcome { .. }
    ));
}

#[tokio::test]
async fn answers_a_flood_of_connects_with_rate_limited_rejects_in_the_targets_name() {
    let relay = TestRelay::start_with(RelayConfig {
        connects_per_minute: 0.001,
        connect_burst: 2,
        ..Default::default()
    })
    .await;
    let (mut caller, _) = relay.registered(None, None).await;
    let (mut host, host_id) = relay.registered(None, None).await;

    for _ in 0..2 {
        caller
            .send(&ClientToServer::Connect {
                to: host_id,
                session_id: SessionId::random(),
            })
            .await;
        assert!(matches!(host.recv().await, ServerToClient::Connect { .. }));
    }

    let refused = SessionId::random();
    caller
        .send(&ClientToServer::Connect {
            to: host_id,
            session_id: refused,
        })
        .await;
    match caller.recv().await {
        ServerToClient::Reject {
            from,
            session_id,
            reason,
            detail,
        } => {
            assert_eq!(from, host_id);
            assert_eq!(session_id, refused);
            assert_eq!(reason, RejectReason::RateLimited);
            assert!(detail.unwrap_or_default().contains("Wait a minute"));
        }
        other => panic!("expected a rate-limited reject, got {other:?}"),
    }
    host.expect_silence().await;
}

// --- desk keys: who an ID belongs to ---

/// What the test desks say they dialled.
const DIALLED: &str = "relay.example.com";

fn register_with(secret: &DeskSecret, preferred: Option<PeerId>) -> ClientToServer {
    ClientToServer::Register {
        protocol: PROTOCOL_VERSION,
        preferred_id: preferred,
        alias: None,
        token: None,
        key: Some(secret.public()),
        audience: Some(DIALLED.into()),
        yields: false,
    }
}

fn kept_in(dir: &Path) -> RelayConfig {
    RelayConfig {
        data_dir: Some(dir.to_owned()),
        ..RelayConfig::default()
    }
}

impl Client {
    async fn challenge(&mut self, register: &ClientToServer) -> RegisterNonce {
        self.send(register).await;
        match self.recv().await {
            ServerToClient::RegisterChallenge { nonce } => nonce,
            other => panic!("expected a challenge, got {other:?}"),
        }
    }

    async fn prove(&mut self, signature: Sig) -> ServerToClient {
        self.send(&ClientToServer::RegisterProof { signature })
            .await;
        self.recv().await
    }

    /// The whole keyed registration, as a desk does it.
    async fn register_keyed(
        &mut self,
        secret: &DeskSecret,
        preferred: Option<PeerId>,
    ) -> (PeerId, IdStatus) {
        let nonce = self.challenge(&register_with(secret, preferred)).await;
        let got = match self.prove(secret.sign_register(&nonce, DIALLED)).await {
            ServerToClient::Welcome {
                peer_id,
                id_status: Some(status),
                ..
            } => (peer_id, status),
            other => panic!("expected a welcome with a status, got {other:?}"),
        };
        assert!(matches!(
            self.recv().await,
            ServerToClient::IceServers { .. }
        ));
        got
    }
}

impl TestRelay {
    async fn keyed(
        &self,
        secret: &DeskSecret,
        preferred: Option<PeerId>,
    ) -> (Client, PeerId, IdStatus) {
        let mut client = self.client().await;
        let (id, status) = client.register_keyed(secret, preferred).await;
        (client, id, status)
    }

    async fn wait_until_offline(&self, id: PeerId) {
        timeout(DEADLINE, async {
            while self.handle.is_online(id) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the relay noticed the client leave");
    }
}

fn assert_unauthorized(msg: &ServerToClient) {
    assert!(
        matches!(
            msg,
            ServerToClient::Error {
                code: ErrorCode::Unauthorized,
                ..
            }
        ),
        "expected unauthorized, got {msg:?}"
    );
}

#[tokio::test]
async fn a_desk_keeps_its_id_through_its_own_restart_and_the_relays() {
    let dir = tempfile::tempdir().unwrap();
    let desk = DeskSecret::generate();

    let relay = TestRelay::start_with(kept_in(dir.path())).await;
    let (client, id, status) = relay.keyed(&desk, None).await;
    assert_eq!(status, IdStatus::New);
    drop(client);
    relay.wait_until_offline(id).await;
    // A restarted desk that remembers nothing but its key.
    let (client, again, status) = relay.keyed(&desk, None).await;
    assert_eq!((again, status), (id, IdStatus::Kept));
    drop(client);
    drop(relay);

    let relay = TestRelay::start_with(kept_in(dir.path())).await;
    let (_thief, stolen, status) = relay.keyed(&DeskSecret::generate(), Some(id)).await;
    assert_ne!(
        stolen, id,
        "the first to ask after a restart is not the owner"
    );
    assert_eq!(status, IdStatus::Reassigned);
    let (_client, again, status) = relay.keyed(&desk, None).await;
    assert_eq!((again, status), (id, IdStatus::Kept));
}

#[tokio::test]
async fn nobody_else_gets_an_owned_id_whether_its_desk_is_online_or_off() {
    let relay = TestRelay::start().await;
    let desk = DeskSecret::generate();
    let (owner, id, _) = relay.keyed(&desk, Some(peer(123_456_789))).await;
    assert_eq!(id, peer(123_456_789));

    let (_a, keyed, _) = relay.keyed(&DeskSecret::generate(), Some(id)).await;
    let (_b, keyless) = relay.registered(Some(id), None).await;
    assert!(keyed != id && keyless != id);

    drop(owner);
    relay.wait_until_offline(id).await;
    let (_c, keyed, _) = relay.keyed(&DeskSecret::generate(), Some(id)).await;
    let (_d, keyless) = relay.registered(Some(id), None).await;
    assert!(keyed != id && keyless != id);
    assert!(!relay.handle.is_online(id));
}

#[tokio::test]
async fn naming_a_key_without_being_able_to_sign_for_it_gets_nothing() {
    let relay = TestRelay::start_with(RelayConfig {
        refusal_linger: Duration::ZERO,
        ..RelayConfig::default()
    })
    .await;
    let desk = DeskSecret::generate();
    let (_owner, id, _) = relay.keyed(&desk, None).await;

    // The victim's public key, the attacker's signature.
    let mut thief = relay.client().await;
    let nonce = thief.challenge(&register_with(&desk, Some(id))).await;
    let answer = register_message(&nonce, &desk.public(), DIALLED);
    let forged = thief.prove(DeskSecret::generate().sign(&answer)).await;
    assert_unauthorized(&forged);
    assert_eq!(thief.close_code().await, Some(1008));
    assert!(relay.handle.is_online(id), "the owner is undisturbed");
    assert_eq!(relay.handle.connected_clients(), 1);
}

#[tokio::test]
async fn a_signature_seen_on_one_connection_is_worthless_on_another() {
    let relay = TestRelay::start().await;
    let desk = DeskSecret::generate();
    let mut first = relay.client().await;
    let nonce = first.challenge(&register_with(&desk, None)).await;
    let captured = desk.sign_register(&nonce, DIALLED);
    assert!(matches!(
        first.prove(captured).await,
        ServerToClient::Welcome { .. }
    ));

    let mut replay = relay.client().await;
    replay.challenge(&register_with(&desk, None)).await;
    assert_unauthorized(&replay.prove(captured).await);

    // Nor does a wrong answer leave the challenge open for another try.
    let mut retry = relay.client().await;
    let nonce = retry.challenge(&register_with(&desk, None)).await;
    assert_unauthorized(&retry.prove(captured).await);
    retry
        .send(&ClientToServer::RegisterProof {
            signature: desk.sign_register(&nonce, DIALLED),
        })
        .await;
    retry.expect_silence().await;
}

#[tokio::test]
async fn a_proof_with_no_challenge_and_a_second_register_mid_proof_are_errors() {
    let relay = TestRelay::start().await;
    let desk = DeskSecret::generate();
    let mut client = relay.client().await;
    let unasked = client.prove(desk.sign(b"anything")).await;
    assert!(matches!(
        unasked,
        ServerToClient::Error {
            code: ErrorCode::NotRegistered,
            ..
        }
    ));
    let nonce = client.challenge(&register_with(&desk, None)).await;
    client.send(&register_with(&desk, None)).await;
    assert!(matches!(
        client.recv().await,
        ServerToClient::Error {
            code: ErrorCode::AlreadyRegistered,
            ..
        }
    ));
    assert!(matches!(
        client.prove(desk.sign_register(&nonce, DIALLED)).await,
        ServerToClient::Welcome { .. }
    ));
}

#[tokio::test]
async fn a_relay_that_knows_its_name_refuses_a_desk_that_dialled_another() {
    let relay = TestRelay::start_with(RelayConfig {
        public_hosts: vec!["Relay.example.com".into()],
        ..RelayConfig::default()
    })
    .await;
    let desk = DeskSecret::generate();
    relay.keyed(&desk, None).await;

    // A hostile relay passing this one's challenge on to a desk that dialled
    // the hostile one: the desk signs the name it dialled.
    let mut middle = relay.client().await;
    let mut register = register_with(&desk, None);
    if let ClientToServer::Register { audience, .. } = &mut register {
        *audience = Some("evil.example".into());
    }
    middle.send(&register).await;
    assert_unauthorized(&middle.recv().await);

    // Claiming the right name to the relay does not help either.
    let mut middle = relay.client().await;
    let nonce = middle.challenge(&register_with(&desk, None)).await;
    assert_unauthorized(
        &middle
            .prove(desk.sign_register(&nonce, "evil.example"))
            .await,
    );
}

#[tokio::test]
async fn a_second_connection_with_the_same_key_replaces_the_first() {
    let relay = TestRelay::start().await;
    let desk = DeskSecret::generate();
    let (mut old, id, _) = relay.keyed(&desk, None).await;
    let (mut new, again, _) = relay.keyed(&desk, None).await;
    assert_eq!(again, id);
    assert_eq!(old.close_code().await, Some(CLOSE_REPLACED));
    drop(old);
    new.send(&ClientToServer::Ping).await;
    assert_eq!(new.recv().await, ServerToClient::Pong);
    assert!(relay.handle.is_online(id));
}

#[tokio::test]
async fn a_copy_that_yields_waits_for_the_id_instead_of_taking_it() {
    let relay = TestRelay::start().await;
    let desk = DeskSecret::generate();
    let (first, id, _) = relay.keyed(&desk, None).await;
    let mut register = register_with(&desk, None);
    if let ClientToServer::Register { yields, .. } = &mut register {
        *yields = true;
    }

    let mut polite = relay.client().await;
    let nonce = polite.challenge(&register).await;
    let answer = polite.prove(desk.sign_register(&nonce, DIALLED)).await;
    assert!(
        matches!(
            answer,
            ServerToClient::Error {
                code: ErrorCode::InUse,
                ..
            }
        ),
        "{answer:?}"
    );
    assert!(relay.handle.is_online(id), "the first is undisturbed");

    drop(first);
    relay.wait_until_offline(id).await;
    let mut polite = relay.client().await;
    let nonce = polite.challenge(&register).await;
    let answer = polite.prove(desk.sign_register(&nonce, DIALLED)).await;
    assert!(
        matches!(answer, ServerToClient::Welcome { peer_id, .. } if peer_id == id),
        "{answer:?}"
    );
}

#[tokio::test]
async fn a_0_2_desk_registers_as_ever_and_reaches_a_desk_with_a_key() {
    let relay = TestRelay::start().await;
    let (mut host, host_id, _) = relay.keyed(&DeskSecret::generate(), None).await;

    // The bytes 0.2.0 sends, and an answer with nothing in it 0.2.0 never saw.
    let mut old = relay.client().await;
    old.send_raw(
        r#"{"type":"register","protocol":2,"preferredId":"123456789","alias":"Old"}"#.into(),
    )
    .await;
    let welcome = old.recv_json().await;
    assert_eq!(welcome["type"], "welcome");
    assert_eq!(welcome["peerId"], "123456789");
    let mut fields: Vec<_> = welcome.as_object().unwrap().keys().cloned().collect();
    fields.sort();
    assert_eq!(fields, ["peerId", "protocol", "server", "type"]);
    assert_eq!(old.recv_json().await["type"], "ice-servers");

    let session = SessionId::random();
    old.send(&ClientToServer::Connect {
        to: host_id,
        session_id: session,
    })
    .await;
    match host.recv().await {
        ServerToClient::Connect {
            from, session_id, ..
        } => assert_eq!((from, session_id), (peer(123_456_789), session)),
        other => panic!("expected a connect, got {other:?}"),
    }
}

#[tokio::test]
async fn a_sleeping_0_2_desk_does_not_lose_its_number_to_a_key_that_asks_for_it() {
    let relay = TestRelay::start().await;
    let (old, id) = relay.registered(Some(peer(234_567_891)), None).await;
    drop(old);
    relay.wait_until_offline(id).await;
    let (thief, got, status) = relay.keyed(&DeskSecret::generate(), Some(id)).await;
    assert_ne!(got, id);
    assert_eq!(status, IdStatus::Reassigned);
    drop(thief);
    let (_old, again) = relay.registered(Some(id), None).await;
    assert_eq!(again, id);
}

#[tokio::test]
async fn the_first_relay_to_keep_ids_gives_none_for_the_asking() {
    let dir = tempfile::tempdir().unwrap();
    let relay = TestRelay::start_with(kept_in(dir.path())).await;
    let wanted = peer(234_567_891);
    let (_thief, got, status) = relay.keyed(&DeskSecret::generate(), Some(wanted)).await;
    assert_ne!(got, wanted);
    assert_eq!(status, IdStatus::Reassigned);
    let (_old, back) = relay.registered(Some(wanted), None).await;
    assert_eq!(back, wanted, "the 0.2 desk whose number it is");
}

#[tokio::test]
async fn past_the_budget_for_new_ids_a_desk_still_connects_with_a_number_that_is_not_kept() {
    let relay = TestRelay::start_with(RelayConfig {
        new_ids_per_hour: 1.0,
        new_id_burst: 1,
        ..RelayConfig::default()
    })
    .await;
    let known = DeskSecret::generate();
    let (client, id, status) = relay.keyed(&known, None).await;
    assert_eq!(status, IdStatus::New);

    let late = DeskSecret::generate();
    let (_late, _, status) = relay.keyed(&late, Some(id)).await;
    assert_eq!(status, IdStatus::Temporary);

    drop(client);
    relay.wait_until_offline(id).await;
    let (_client, again, status) = relay.keyed(&known, None).await;
    assert_eq!((again, status), (id, IdStatus::Kept));
}

#[tokio::test]
async fn a_full_relay_still_keeps_an_id_for_a_new_desk() {
    let relay = TestRelay::start_with(RelayConfig {
        max_ids: 2,
        ..RelayConfig::default()
    })
    .await;
    let mut gone = Vec::new();
    for _ in 0..2 {
        let desk = DeskSecret::generate();
        let (client, id, status) = relay.keyed(&desk, None).await;
        assert_eq!(status, IdStatus::New);
        drop(client);
        relay.wait_until_offline(id).await;
        gone.push((desk, id));
    }
    let (_new, _, status) = relay.keyed(&DeskSecret::generate(), None).await;
    assert_eq!(status, IdStatus::New);
    for (desk, id) in &gone {
        let (client, again, status) = relay.keyed(desk, None).await;
        assert_eq!((again, status), (*id, IdStatus::Kept));
        drop(client);
        relay.wait_until_offline(*id).await;
    }
}

#[tokio::test]
async fn a_damaged_data_file_stops_the_relay_instead_of_freeing_every_id() {
    let dir = tempfile::tempdir().unwrap();
    let relay = TestRelay::start_with(kept_in(dir.path())).await;
    for _ in 0..2 {
        relay.keyed(&DeskSecret::generate(), None).await;
    }
    drop(relay);
    let path = dir.path().join("relay-store.log");
    let text = std::fs::read_to_string(&path).unwrap();
    assert_eq!(text.lines().count(), 5, "a header, two notes and two desks");
    std::fs::write(&path, text.replacen("\"e\":", "\"e\":1", 1)).unwrap();

    let refused = Relay::bind(RelayConfig {
        host: IpAddr::V4(Ipv4Addr::LOCALHOST),
        port: 0,
        ..kept_in(dir.path())
    })
    .await;
    assert!(matches!(
        refused,
        Err(RelayError::Store(StoreError::Corrupt { line: 2, .. }))
    ));
}
