//! WebSocket client for the Remu relay.
//!
//! Owns one background task that keeps a socket to the relay up: it dials
//! through [`crate::dial`], registers, forwards [`ClientToServer`] messages
//! out, publishes [`RelayEvent`]s in, and reconnects with [`crate::backoff`]
//! pacing until [`RelayClient::shutdown`].
//!
//! # Threading
//!
//! [`RelayClient::connect`] is not `async` but spawns onto the ambient Tokio
//! runtime, so it must be called from inside one (`#[tokio::main]`, a
//! `Runtime::block_on`, or any spawned task). This mirrors the original
//! `SignalingClient`, which was constructed synchronously from UI code.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use remu_proto::{
    ClientToServer, PeerId, ServerToClient, MAX_SIGNALING_MESSAGE_BYTES, PROTOCOL_VERSION,
};
use tokio::sync::{mpsc, Notify};
use tokio_tungstenite::tungstenite::Message;

use crate::backoff::Backoff;
use crate::dial::{dial, DialError, DialOptions, RelaySocket};
use crate::ice::IceOffer;

/// How often the client sends an application-level `ping`.
///
/// Distinct from the WebSocket control ping tungstenite answers for us: this
/// one traverses the relay's own message path, so a relay that has stopped
/// processing messages while its socket stays open is still detected.
const HEARTBEAT: Duration = Duration::from_secs(25);

/// How long a relay may take to answer `register` with `welcome`.
///
/// A socket that opens and then says nothing is a relay that is not working,
/// whatever TCP thinks; without a limit the desk would wait on it forever.
pub const WELCOME_TIMEOUT: Duration = Duration::from_secs(10);

/// The soonest a fresh `ice-servers` is asked for after the last one.
///
/// The request is due at half the credential's lifetime; this floor keeps a
/// relay announcing a one-second lifetime from turning the desk into a
/// request loop.
const MIN_ICE_REFRESH: Duration = Duration::from_secs(30);

type SharedOffer = Arc<parking_lot::Mutex<Option<IceOffer>>>;

/// How the relay connection dials and how long it waits.
#[derive(Debug, Clone)]
pub struct RelayOptions {
    /// Timeouts and trust for each dial.
    pub dial: DialOptions,
    /// How long to wait for `welcome` after `register`.
    pub welcome_timeout: Duration,
}

impl Default for RelayOptions {
    fn default() -> Self {
        Self {
            dial: DialOptions::default(),
            welcome_timeout: WELCOME_TIMEOUT,
        }
    }
}

/// What the relay connection reports to the application.
#[derive(Debug, Clone, PartialEq)]
pub enum RelayEvent {
    /// The socket is up. Registration has been sent but not yet acknowledged.
    Connected,
    /// The relay assigned (or reassigned) this desk's ID.
    ///
    /// Emitted in addition to the [`RelayEvent::Message`] carrying the same
    /// `welcome`, because almost every caller wants the ID without matching on
    /// the full message enum.
    Welcome {
        /// The nine-digit ID other desks dial.
        peer_id: PeerId,
    },
    /// A message from the relay, forwarded verbatim.
    Message(ServerToClient),
    /// A dial failed. Its `Display` is the sentence to show; another attempt is
    /// already scheduled unless [`RelayClient::shutdown`] was called.
    Unreachable(DialError),
    /// The socket went down. A reconnect is already scheduled unless
    /// [`RelayClient::shutdown`] was called.
    Disconnected {
        /// Human-readable cause, for the status bar.
        reason: String,
    },
    /// Something went wrong that the user should see: an unreadable message or
    /// a protocol-version mismatch.
    Error {
        /// Human-readable description.
        message: String,
    },
}

/// A live, self-healing connection to the relay.
#[derive(Debug)]
pub struct RelayClient {
    outbound: mpsc::UnboundedSender<ClientToServer>,
    events: parking_lot::Mutex<Option<mpsc::UnboundedReceiver<RelayEvent>>>,
    /// The last ID the relay assigned, or 0 for "none yet". Stored as an atomic
    /// rather than behind the mutex so `peer_id()` is safe to call from a UI
    /// paint loop.
    peer_id: Arc<AtomicU32>,
    /// The latest `ice-servers` from this relay. Kept across a reconnect: the
    /// credential stays good for its lifetime whether or not the socket does.
    ice_offer: SharedOffer,
    shutdown: Arc<AtomicBool>,
    /// Wakes the driver out of a reconnect sleep so `shutdown()` is immediate
    /// rather than waiting out a 30-second backoff.
    wake: Arc<Notify>,
}

impl RelayClient {
    /// Connects to `url`, registering with `alias` and `token`, and starts the
    /// reconnect loop. Returns immediately; watch [`events`](Self::events).
    ///
    /// `url` is a `ws://` or `wss://` address.
    pub fn connect(url: &str, alias: Option<String>, token: Option<String>) -> Self {
        Self::connect_with(url, alias, token, RelayOptions::default())
    }

    /// [`connect`](Self::connect) with explicit timeouts and trust.
    pub fn connect_with(
        url: &str,
        alias: Option<String>,
        token: Option<String>,
        options: RelayOptions,
    ) -> Self {
        let (outbound_tx, outbound_rx) = mpsc::unbounded_channel();
        let (event_tx, event_rx) = mpsc::unbounded_channel();

        let peer_id = Arc::new(AtomicU32::new(0));
        let ice_offer = SharedOffer::default();
        let shutdown = Arc::new(AtomicBool::new(false));
        let wake = Arc::new(Notify::new());

        let driver = Driver {
            url: url.to_string(),
            alias,
            token,
            options,
            outbound: outbound_rx,
            events: event_tx,
            peer_id: Arc::clone(&peer_id),
            ice_offer: Arc::clone(&ice_offer),
            refresh_ice_at: None,
            shutdown: Arc::clone(&shutdown),
            wake: Arc::clone(&wake),
        };
        tokio::spawn(driver.run());

        Self {
            outbound: outbound_tx,
            events: parking_lot::Mutex::new(Some(event_rx)),
            peer_id,
            ice_offer,
            shutdown,
            wake,
        }
    }

    /// Queues a message for the relay.
    ///
    /// Never blocks and never fails: signalling is best-effort, and a message
    /// queued while the socket is down is discarded rather than delivered late
    /// into a session that has since been abandoned.
    pub fn send(&self, msg: ClientToServer) {
        if self.outbound.send(msg).is_err() {
            tracing::debug!("relay driver has stopped; dropping outbound message");
        }
    }

    /// Takes the event stream.
    ///
    /// Single-consumer: the first call yields the receiver and every later one
    /// yields `None`. Returning an `Option` rather than panicking keeps a
    /// double-take an application bug the caller can handle, not a crash.
    pub fn events(&self) -> Option<mpsc::UnboundedReceiver<RelayEvent>> {
        self.events.lock().take()
    }

    /// The ID the relay last assigned, if registration has completed.
    pub fn peer_id(&self) -> Option<PeerId> {
        PeerId::new(self.peer_id.load(Ordering::Relaxed)).ok()
    }

    /// The ICE servers this relay last offered, if it has offered any.
    pub fn ice_offer(&self) -> Option<IceOffer> {
        self.ice_offer.lock().clone()
    }

    /// Stops the driver and prevents any further reconnect. Idempotent.
    pub fn shutdown(&self) {
        self.shutdown.store(true, Ordering::SeqCst);
        self.wake.notify_waiters();
    }
}

impl Drop for RelayClient {
    fn drop(&mut self) {
        // Without this, dropping the handle would leave the driver task
        // reconnecting to a relay nobody is listening to for the rest of the
        // process's life.
        self.shutdown();
    }
}

struct Driver {
    url: String,
    alias: Option<String>,
    token: Option<String>,
    options: RelayOptions,
    outbound: mpsc::UnboundedReceiver<ClientToServer>,
    events: mpsc::UnboundedSender<RelayEvent>,
    peer_id: Arc<AtomicU32>,
    ice_offer: SharedOffer,
    /// When to ask the relay for fresh ICE servers, on this socket.
    refresh_ice_at: Option<tokio::time::Instant>,
    shutdown: Arc<AtomicBool>,
    wake: Arc<Notify>,
}

impl Driver {
    async fn run(mut self) {
        let mut backoff = Backoff::default();

        while !self.stopping() {
            let attempt = tokio::select! {
                attempt = dial(&self.url, &self.options.dial) => Some(attempt),
                _ = self.wake.notified() => None,
            };
            match attempt {
                // Woken by `shutdown` mid-dial; the loop condition ends it.
                None => continue,
                Some(Ok(socket)) => {
                    self.emit(RelayEvent::Connected);
                    let reason = self.pump(socket, &mut backoff).await;
                    self.emit(RelayEvent::Disconnected { reason });
                }
                Some(Err(err)) => {
                    tracing::debug!(url = %self.url, %err, "relay dial failed");
                    self.emit(RelayEvent::Unreachable(err));
                }
            }

            if self.stopping() {
                break;
            }

            let delay = backoff.next_delay();
            tracing::debug!(
                ?delay,
                attempt = backoff.attempt(),
                "relay reconnect pending"
            );
            tokio::select! {
                _ = tokio::time::sleep(delay) => {}
                _ = self.wake.notified() => {}
                // Messages produced while offline are drained and dropped here
                // rather than piling up to be flushed into a stale session.
                Some(stale) = self.outbound.recv() => {
                    tracing::debug!(?stale, "discarding a message queued while offline");
                }
            }
        }

        tracing::debug!("relay driver stopped");
    }

    /// Runs one connected socket to completion. Returns why it ended.
    ///
    /// The backoff is reset when `welcome` arrives, not when the socket opens:
    /// a relay that accepts and immediately drops every connection would
    /// otherwise be redialled at the base delay forever.
    async fn pump(&mut self, socket: RelaySocket, backoff: &mut Backoff) -> String {
        let (mut sink, mut stream) = socket.split();

        // `preferred_id` is what keeps a saved contact reachable across a blip:
        // the relay hands back the same nine digits if nobody else took them.
        let register = ClientToServer::Register {
            protocol: PROTOCOL_VERSION,
            preferred_id: PeerId::new(self.peer_id.load(Ordering::Relaxed)).ok(),
            alias: self.alias.clone(),
            key: None,
            audience: None,
            token: self.token.clone(),
        };
        if let Err(reason) = send_json(&mut sink, &register).await {
            return reason;
        }

        let mut heartbeat = tokio::time::interval(HEARTBEAT);
        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        heartbeat.tick().await; // the first tick is immediate; skip it

        let welcome_deadline = tokio::time::sleep(self.options.welcome_timeout);
        tokio::pin!(welcome_deadline);
        let mut welcomed = false;
        // A registration brings a fresh offer unasked; any refresh scheduled on
        // the previous socket is moot.
        self.refresh_ice_at = None;

        loop {
            if self.stopping() {
                let _ = sink.close().await;
                return "closed by the local user".to_string();
            }
            let refresh_ice_at = self.refresh_ice_at;

            tokio::select! {
                incoming = stream.next() => match incoming {
                    Some(Ok(Message::Text(text))) => {
                        if self.on_text(text.as_str()) && !welcomed {
                            welcomed = true;
                            backoff.reset();
                        }
                    }
                    Some(Ok(Message::Binary(_))) => {
                        // Signalling is JSON text only. A binary frame means the
                        // peer is not a Remu relay, so say so instead of
                        // silently ignoring it forever.
                        self.emit(RelayEvent::Error {
                            message: "the relay sent a binary frame; signalling is JSON text".into(),
                        });
                    }
                    Some(Ok(Message::Close(frame))) => {
                        return frame
                            .map(|f| format!("relay closed the connection: {} {}", f.code, f.reason))
                            .unwrap_or_else(|| "relay closed the connection".to_string());
                    }
                    // Ping/Pong/Frame are handled by tungstenite itself.
                    Some(Ok(_)) => {}
                    Some(Err(err)) => return format!("socket error: {err}"),
                    None => return "socket closed".to_string(),
                },
                outgoing = self.outbound.recv() => match outgoing {
                    Some(msg) => {
                        if let Err(reason) = send_json(&mut sink, &msg).await {
                            return reason;
                        }
                    }
                    None => return "the client handle was dropped".to_string(),
                },
                _ = heartbeat.tick() => {
                    if let Err(reason) = send_json(&mut sink, &ClientToServer::Ping).await {
                        return reason;
                    }
                }
                _ = sleep_until(refresh_ice_at), if refresh_ice_at.is_some() => {
                    self.refresh_ice_at = None;
                    if let Err(reason) = send_json(&mut sink, &ClientToServer::IceServers).await {
                        return reason;
                    }
                }
                _ = &mut welcome_deadline, if !welcomed => {
                    let _ = sink.close().await;
                    return format!(
                        "the relay did not answer the registration within {} seconds",
                        self.options.welcome_timeout.as_secs().max(1)
                    );
                }
                _ = self.wake.notified() => {
                    let _ = sink.close().await;
                    return "closed by the local user".to_string();
                }
            }
        }
    }

    /// Handles one text frame. Returns whether it was a `welcome`.
    fn on_text(&mut self, text: &str) -> bool {
        // Checked before parsing: a hostile relay must not be able to make the
        // client allocate an unbounded serde tree.
        if text.len() > MAX_SIGNALING_MESSAGE_BYTES {
            self.emit(RelayEvent::Error {
                message: format!(
                    "relay message is {} bytes, over the {MAX_SIGNALING_MESSAGE_BYTES}-byte limit",
                    text.len()
                ),
            });
            return false;
        }

        let msg: ServerToClient = match serde_json::from_str(text) {
            Ok(msg) => msg,
            Err(err) => {
                self.emit(RelayEvent::Error {
                    message: format!("could not read a relay message: {err}"),
                });
                return false;
            }
        };

        if msg == ServerToClient::Unknown {
            // A newer relay's message type. Nothing here can act on it, and it
            // is not an error: that is what the fallback exists for.
            tracing::debug!("ignoring a relay message of a type this client does not know");
            return false;
        }

        let welcome = matches!(msg, ServerToClient::Welcome { .. });
        if let ServerToClient::IceServers {
            stun,
            turn,
            ttl_seconds,
        } = &msg
        {
            self.keep_ice_offer(stun, turn, *ttl_seconds);
        }
        if let ServerToClient::Welcome {
            peer_id, protocol, ..
        } = &msg
        {
            self.peer_id.store(peer_id.get(), Ordering::Relaxed);
            if *protocol != PROTOCOL_VERSION {
                self.emit(RelayEvent::Error {
                    message: format!(
                        "protocol mismatch: the relay speaks v{protocol}, this client speaks \
                         v{PROTOCOL_VERSION}. Update whichever is older."
                    ),
                });
            }
            self.emit(RelayEvent::Welcome { peer_id: *peer_id });
        }

        self.emit(RelayEvent::Message(msg));
        welcome
    }

    fn keep_ice_offer(&mut self, stun: &[String], turn: &[remu_proto::TurnServer], ttl: u32) {
        let ttl = Duration::from_secs(u64::from(ttl));
        *self.ice_offer.lock() = Some(IceOffer {
            stun: stun.to_vec(),
            turn: turn.to_vec(),
            ttl,
            received: std::time::Instant::now(),
        });
        self.refresh_ice_at = (!turn.is_empty() && !ttl.is_zero())
            .then(|| tokio::time::Instant::now() + (ttl / 2).max(MIN_ICE_REFRESH));
    }

    fn emit(&self, event: RelayEvent) {
        if self.events.send(event).is_err() {
            // The application dropped its receiver; stop doing work for it.
            self.shutdown.store(true, Ordering::SeqCst);
        }
    }

    fn stopping(&self) -> bool {
        self.shutdown.load(Ordering::SeqCst)
    }
}

/// Sleeps until `at`, or forever when there is nothing scheduled.
async fn sleep_until(at: Option<tokio::time::Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

/// Serializes and writes one message, mapping either failure to a reason string.
async fn send_json<S>(sink: &mut S, msg: &ClientToServer) -> Result<(), String>
where
    S: futures_util::Sink<Message, Error = tokio_tungstenite::tungstenite::Error> + Unpin,
{
    let json = match serde_json::to_string(msg) {
        Ok(json) => json,
        // Only reachable if a `ClientToServer` variant gains a non-serializable
        // field, which would be a compile-time-visible protocol change.
        Err(err) => return Err(format!("could not encode {msg:?}: {err}")),
    };
    sink.send(Message::text(json))
        .await
        .map_err(|err| format!("could not write to the relay: {err}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use remu_proto::{ErrorCode, SessionId};

    /// The driver's inbound handling is the part worth testing without a
    /// socket: build one wired to channels and feed it text directly.
    fn driver() -> (Driver, mpsc::UnboundedReceiver<RelayEvent>) {
        let (_outbound_tx, outbound_rx) = mpsc::unbounded_channel();
        let (event_tx, event_rx) = mpsc::unbounded_channel();
        let driver = Driver {
            url: "ws://relay.invalid".into(),
            alias: None,
            token: None,
            options: RelayOptions::default(),
            outbound: outbound_rx,
            events: event_tx,
            peer_id: Arc::new(AtomicU32::new(0)),
            ice_offer: SharedOffer::default(),
            refresh_ice_at: None,
            shutdown: Arc::new(AtomicBool::new(false)),
            wake: Arc::new(Notify::new()),
        };
        (driver, event_rx)
    }

    fn drain(rx: &mut mpsc::UnboundedReceiver<RelayEvent>) -> Vec<RelayEvent> {
        let mut out = Vec::new();
        while let Ok(event) = rx.try_recv() {
            out.push(event);
        }
        out
    }

    #[test]
    fn a_welcome_records_the_peer_id_and_is_announced_twice() {
        let (mut driver, mut events) = driver();
        driver.on_text(
            &format!(
                r#"{{"type":"welcome","peerId":"123456789","protocol":{PROTOCOL_VERSION},"server":"remu-relay/0.1.0"}}"#
            ),
        );

        assert_eq!(driver.peer_id.load(Ordering::Relaxed), 123_456_789);
        let seen = drain(&mut events);
        assert_eq!(
            seen[0],
            RelayEvent::Welcome {
                peer_id: PeerId::new(123_456_789).unwrap()
            }
        );
        assert!(matches!(
            seen[1],
            RelayEvent::Message(ServerToClient::Welcome { .. })
        ));
        assert_eq!(seen.len(), 2);
    }

    #[test]
    fn a_protocol_mismatch_is_surfaced_as_an_error_before_the_welcome() {
        let (mut driver, mut events) = driver();
        driver.on_text(
            r#"{"type":"welcome","peerId":"123456789","protocol":99,"server":"remu-relay/9"}"#,
        );

        let seen = drain(&mut events);
        match &seen[0] {
            RelayEvent::Error { message } => {
                assert!(message.contains("v99"), "unhelpful message: {message}");
                assert!(
                    message.contains(&format!("v{PROTOCOL_VERSION}")),
                    "unhelpful message: {message}"
                );
            }
            other => panic!("expected an error first, got {other:?}"),
        }
        assert!(matches!(seen[1], RelayEvent::Welcome { .. }));
    }

    #[test]
    fn an_ordinary_message_is_forwarded_without_extra_events() {
        let (mut driver, mut events) = driver();
        let sid = SessionId::random();
        let json = serde_json::to_string(&ServerToClient::Bye {
            from: PeerId::new(222_222_222).unwrap(),
            session_id: sid,
        })
        .unwrap();
        driver.on_text(&json);

        let seen = drain(&mut events);
        assert_eq!(seen.len(), 1);
        assert_eq!(
            seen[0],
            RelayEvent::Message(ServerToClient::Bye {
                from: PeerId::new(222_222_222).unwrap(),
                session_id: sid
            })
        );
    }

    #[test]
    fn unparseable_text_becomes_an_error_and_does_not_kill_the_connection() {
        let (mut driver, mut events) = driver();
        driver.on_text("}{ not json");
        driver.on_text(r#"{"type":"pong"}"#);

        let seen = drain(&mut events);
        assert!(matches!(seen[0], RelayEvent::Error { .. }));
        assert_eq!(seen[1], RelayEvent::Message(ServerToClient::Pong));
    }

    #[test]
    fn an_oversized_message_is_refused_before_it_is_parsed() {
        let (mut driver, mut events) = driver();
        // Valid JSON, but far past the cap: it must be rejected on length alone.
        let huge = format!(
            r#"{{"type":"error","code":"rate-limited","message":"{}"}}"#,
            "x".repeat(MAX_SIGNALING_MESSAGE_BYTES)
        );
        driver.on_text(&huge);

        let seen = drain(&mut events);
        assert_eq!(seen.len(), 1);
        match &seen[0] {
            RelayEvent::Error { message } => assert!(message.contains("over the")),
            other => panic!("expected a size error, got {other:?}"),
        }
    }

    #[test]
    fn a_message_of_an_unknown_type_is_ignored_without_an_error() {
        let (mut driver, mut events) = driver();
        driver.on_text(r#"{"type":"peer-gone","from":"222222222","sessionId":"x"}"#);
        driver.on_text(r#"{"type":"pong"}"#);

        let seen = drain(&mut events);
        assert_eq!(seen, vec![RelayEvent::Message(ServerToClient::Pong)]);
    }

    #[test]
    fn an_ice_servers_offer_is_kept_and_a_refresh_is_scheduled_at_half_life() {
        let (mut driver, mut events) = driver();
        let before = tokio::time::Instant::now();
        driver.on_text(
            r#"{"type":"ice-servers","stun":["stun:remu.guardyn.dev:3478"],
                "turn":[{"urls":["turn:remu.guardyn.dev:3478?transport=udp"],
                         "username":"1798675200:5f0c","credential":"q0Zt="}],
                "ttlSeconds":43200}"#,
        );

        let offer = driver.ice_offer.lock().clone().expect("the offer is kept");
        assert_eq!(offer.stun, vec!["stun:remu.guardyn.dev:3478"]);
        assert_eq!(offer.turn[0].username, "1798675200:5f0c");
        assert_eq!(offer.ttl, Duration::from_secs(43_200));
        let refresh = driver.refresh_ice_at.expect("a refresh is scheduled");
        assert!(refresh >= before + Duration::from_secs(21_600));
        assert!(refresh <= tokio::time::Instant::now() + Duration::from_secs(21_600));
        // Still forwarded, for anyone else who wants to see it.
        assert!(matches!(
            drain(&mut events)[..],
            [RelayEvent::Message(ServerToClient::IceServers { .. })]
        ));
    }

    #[test]
    fn a_tiny_lifetime_cannot_turn_the_refresh_into_a_request_loop() {
        let (mut driver, _events) = driver();
        driver.on_text(
            r#"{"type":"ice-servers","turn":[{"urls":["turn:a.example"],"username":"u","credential":"c"}],"ttlSeconds":1}"#,
        );
        let refresh = driver.refresh_ice_at.expect("scheduled");
        assert!(refresh >= tokio::time::Instant::now() + MIN_ICE_REFRESH - Duration::from_secs(1));
    }

    #[test]
    fn an_offer_without_turn_schedules_no_refresh() {
        let (mut driver, _events) = driver();
        driver.on_text(r#"{"type":"ice-servers","stun":[],"turn":[],"ttlSeconds":0}"#);
        assert!(driver.ice_offer.lock().is_some(), "none is an answer too");
        assert_eq!(driver.refresh_ice_at, None);
    }

    #[test]
    fn a_relay_error_reaches_the_application_verbatim() {
        let (mut driver, mut events) = driver();
        driver.on_text(r#"{"type":"error","code":"id-unavailable","message":"taken"}"#);
        assert_eq!(
            drain(&mut events)[0],
            RelayEvent::Message(ServerToClient::Error {
                code: ErrorCode::IdUnavailable,
                message: "taken".into()
            })
        );
    }

    #[tokio::test]
    async fn the_event_stream_is_handed_out_exactly_once() {
        let client = RelayClient::connect("ws://127.0.0.1:1/never", None, None);
        assert!(client.events().is_some());
        assert!(client.events().is_none());
        client.shutdown();
    }

    #[tokio::test]
    async fn a_failed_connect_is_reported_and_then_retried() {
        // Port 1 is reserved and never listening, so the connect always fails.
        let client = RelayClient::connect("ws://127.0.0.1:1/relay", None, None);
        let mut events = client.events().expect("first take");

        let first = tokio::time::timeout(Duration::from_secs(5), events.recv())
            .await
            .expect("an error event within five seconds")
            .expect("the channel stays open");
        assert_eq!(
            first,
            RelayEvent::Unreachable(DialError::Refused {
                host: "127.0.0.1".into(),
                port: 1
            })
        );

        // The driver must still be alive and trying again, not give up silently.
        let second = tokio::time::timeout(Duration::from_secs(5), events.recv())
            .await
            .expect("a second attempt within five seconds")
            .expect("the channel stays open");
        assert!(
            matches!(second, RelayEvent::Unreachable(_)),
            "got {second:?}"
        );

        client.shutdown();
    }

    async fn next_event(events: &mut mpsc::UnboundedReceiver<RelayEvent>) -> RelayEvent {
        tokio::time::timeout(Duration::from_secs(5), events.recv())
            .await
            .expect("an event within five seconds")
            .expect("the channel stays open")
    }

    #[tokio::test]
    async fn a_relay_that_never_welcomes_is_dropped_and_redialled() {
        // Accepts the WebSocket, reads nothing, says nothing: the half-working
        // relay a TCP-level check would call healthy.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((tcp, _)) = listener.accept().await {
                if let Ok(ws) = tokio_tungstenite::accept_async(tcp).await {
                    held.push(ws);
                }
            }
        });

        let options = RelayOptions {
            welcome_timeout: Duration::from_millis(200),
            ..RelayOptions::default()
        };
        let client = RelayClient::connect_with(&format!("ws://{addr}"), None, None, options);
        let mut events = client.events().expect("first take");

        assert_eq!(next_event(&mut events).await, RelayEvent::Connected);
        match next_event(&mut events).await {
            RelayEvent::Disconnected { reason } => {
                assert!(
                    reason.contains("registration"),
                    "unhelpful reason: {reason}"
                )
            }
            other => panic!("expected the silent relay to be dropped, got {other:?}"),
        }
        assert_eq!(next_event(&mut events).await, RelayEvent::Connected);

        client.shutdown();
        server.abort();
    }

    #[tokio::test]
    async fn shutdown_during_a_slow_dial_ends_the_driver_at_once() {
        // Accepts TCP and never completes the upgrade, so the dial would sit
        // out its whole handshake timeout if shutdown could not interrupt it.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((tcp, _)) = listener.accept().await {
                held.push(tcp);
            }
        });

        let client = RelayClient::connect(&format!("ws://{addr}"), None, None);
        let mut events = client.events().expect("first take");
        tokio::time::sleep(Duration::from_millis(100)).await;
        client.shutdown();

        let closed = tokio::time::timeout(Duration::from_secs(2), async {
            while events.recv().await.is_some() {}
        })
        .await;
        assert!(closed.is_ok(), "shutdown waited for the dial to time out");
        server.abort();
    }

    #[tokio::test]
    async fn shutdown_stops_the_driver_and_closes_the_event_stream() {
        let client = RelayClient::connect("ws://127.0.0.1:1/relay", None, None);
        let mut events = client.events().expect("first take");
        client.shutdown();

        // Whatever is already queued drains, then the sender is dropped and the
        // stream ends — it must not stay open forever on a dead driver.
        let closed = tokio::time::timeout(Duration::from_secs(5), async {
            while events.recv().await.is_some() {}
        })
        .await;
        assert!(closed.is_ok(), "the driver kept the event stream alive");
    }

    #[tokio::test]
    async fn peer_id_is_none_until_the_relay_says_otherwise() {
        let client = RelayClient::connect("ws://127.0.0.1:1/relay", None, None);
        assert_eq!(client.peer_id(), None);
        client.shutdown();
    }
}
