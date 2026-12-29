//! Messages exchanged with the relay server.
//!
//! The relay is a dumb forwarder: it allocates desk IDs and copies envelopes
//! between two peers. It never holds a key, never sees decrypted media, and
//! cannot read the unattended password (see [`crate::auth`]).
//!
//! # Connection handshake
//!
//! ```text
//! controller                  relay                    host
//!     |-- connect ------------->|-- connect ------------>|
//!     |<------------ challenge -|<- challenge (nonce) ---|
//!     |-- offer (sdp, auth) --->|-- offer -------------->|   host verifies auth
//!     |<---------- answer (sdp)-|<- answer --------------|
//!     |<==== ice ==============>|<===== ice ============>|
//!     |<~~~~~~~~ encrypted peer-to-peer media ~~~~~~~~~~>|
//! ```
//!
//! The `connect`/`challenge` exchange is the one structural change from the
//! Electron original, which sent `sha256(password)` inside the offer. That hash
//! was a fixed value: anyone who observed one offer could replay it forever.
//! The host now issues a fresh single-use nonce per attempt, so an observed
//! proof authenticates nothing else. It also lets a busy host decline before
//! the controller spends anything on ICE gathering.

use serde::{Deserialize, Serialize};

use crate::identity::{DeskKey, RegisterNonce, Sig};
use crate::peer::{PeerId, SessionId};

/// Relay messages larger than this are dropped and the sender disconnected.
/// SDP for a screen-share offer runs a few kilobytes; 256 KiB is generous
/// enough to never trip on a legitimate message and small enough that a
/// hostile client cannot exhaust the relay's memory.
pub const MAX_SIGNALING_MESSAGE_BYTES: usize = 256 * 1024;

/// WebSocket close code for a desk whose key has just registered on another
/// connection. A desk that reads it may only come back with `yield` set in its
/// `register`: two copies of one identity would otherwise evict each other
/// forever.
pub const CLOSE_REPLACED: u16 = 4001;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SdpKind {
    Offer,
    Answer,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionDescription {
    #[serde(rename = "type")]
    pub kind: SdpKind,
    pub sdp: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IceCandidate {
    pub candidate: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sdp_mid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sdp_mline_index: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username_fragment: Option<String>,
}

/// Why a session attempt ended before it began.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RejectReason {
    /// A human at the host clicked Decline.
    Declined,
    /// The host is already in a session.
    Busy,
    /// The relay has no such peer connected.
    PeerOffline,
    /// The unattended password proof did not verify.
    BadPassword,
    /// The host could not capture its screen (permission, or no display).
    CaptureFailed,
    /// Nobody answered the prompt in time.
    Timeout,
    /// The controller gave up before the host answered.
    Cancelled,
    /// The two sides do not speak the same protocol version.
    ProtocolMismatch,
    /// Something else; see the accompanying `detail`.
    Other,
    /// The relay refused the attempt because this client has made too many
    /// new ones lately. Sent by the relay in the target's name.
    RateLimited,
    /// A reason from a newer peer. Shown with the sender's own `detail`.
    #[serde(other)]
    Unknown,
}

/// Machine-readable failures reported by the relay itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ErrorCode {
    MalformedMessage,
    NotRegistered,
    AlreadyRegistered,
    UnsupportedProtocol,
    Unauthorized,
    RateLimited,
    MessageTooLarge,
    IdUnavailable,
    PeerOffline,
    /// Another connection holds this key's ID, and `register` said to leave it.
    InUse,
    /// A code from a newer relay. Shown with the relay's own `message`.
    #[serde(other)]
    Unknown,
}

/// How a desk that registered with a key stands with the ID in its `welcome`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum IdStatus {
    /// The ID already belonged to this desk's key.
    Kept,
    /// The ID now belongs to this desk's key: the one it asked for, or a fresh
    /// one when it asked for none.
    New,
    /// The ID now belongs to this desk's key, but it is not the one asked for,
    /// which was someone else's, in use, or held back.
    Reassigned,
    /// The relay could not tie an ID to this key just now. The number works
    /// until the desk disconnects, and nothing holds it after that.
    Temporary,
    /// A status from a newer relay.
    #[serde(other)]
    Unknown,
}

/// One TURN server and the short-lived credential the relay minted for it.
///
/// The credential is a coturn REST credential: `username` is
/// `"<unix expiry>:<label>"` and `credential` is
/// `base64(HMAC-SHA1(secret, username))`. The desk never sees the secret, and
/// the label is not the desk's ID, because the username travels in clear in
/// every STUN message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnServer {
    pub urls: Vec<String>,
    pub username: String,
    pub credential: String,
}

fn is_false(value: &bool) -> bool {
    !value
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum ClientToServer {
    /// First message on every connection. `preferred_id` asks to keep the ID
    /// from a previous connection so saved contacts stay reachable across a
    /// network blip; the relay grants it only if it is currently unused and
    /// was no other desk's.
    ///
    /// With a `key`, the relay answers `register-challenge` and waits for a
    /// `register-proof` before the `welcome`. Without one (every desk before
    /// 0.3) the `welcome` comes at once, and the ID is only borrowed.
    #[serde(rename_all = "camelCase")]
    Register {
        protocol: u16,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        preferred_id: Option<PeerId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        alias: Option<String>,
        /// Shared secret, when the relay is configured to require one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        token: Option<String>,
        /// The desk's public key.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<DeskKey>,
        /// The relay this desk dialled, as
        /// [`relay_audience`](crate::identity::relay_audience) spells it. Part
        /// of what the proof signs.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        audience: Option<String>,
        /// With a key: do not take the ID from another copy of this desk that
        /// is online. The relay answers `in-use` instead. A relay from before
        /// this field takes it over.
        #[serde(rename = "yield", default, skip_serializing_if = "is_false")]
        yields: bool,
    },
    /// Answers `register-challenge`; see
    /// [`register_message`](crate::identity::register_message).
    RegisterProof {
        signature: Sig,
    },
    #[serde(rename_all = "camelCase")]
    Lookup {
        peer_id: PeerId,
    },
    #[serde(rename_all = "camelCase")]
    Connect {
        to: PeerId,
        session_id: SessionId,
    },
    #[serde(rename_all = "camelCase")]
    Challenge {
        to: PeerId,
        session_id: SessionId,
        nonce: String,
        /// Whether the host will require a password proof in the offer.
        needs_password: bool,
    },
    #[serde(rename_all = "camelCase")]
    Offer {
        to: PeerId,
        session_id: SessionId,
        sdp: SessionDescription,
        /// Hex HMAC over the host's nonce; see [`crate::auth`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        auth: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    Answer {
        to: PeerId,
        session_id: SessionId,
        sdp: SessionDescription,
    },
    #[serde(rename_all = "camelCase")]
    Ice {
        to: PeerId,
        session_id: SessionId,
        candidate: IceCandidate,
    },
    #[serde(rename_all = "camelCase")]
    Reject {
        to: PeerId,
        session_id: SessionId,
        reason: RejectReason,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    Bye {
        to: PeerId,
        session_id: SessionId,
    },
    /// Asks for a fresh `ice-servers`. Answered only to a registered desk.
    IceServers,
    Ping,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum ServerToClient {
    #[serde(rename_all = "camelCase")]
    Welcome {
        peer_id: PeerId,
        protocol: u16,
        /// Server name and version, for the client's status bar.
        server: String,
        /// Only for a desk that proved a key. Absent from a relay that does
        /// not know about keys, which keeps no ID for anyone.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id_status: Option<IdStatus>,
    },
    /// Sent to a desk that registered with a key; good for one answer on this
    /// connection.
    RegisterChallenge {
        nonce: RegisterNonce,
    },
    #[serde(rename_all = "camelCase")]
    LookupResult {
        peer_id: PeerId,
        /// Defaulted so that a later relay may answer with a richer presence
        /// field in its place without every v2 desk failing to parse the
        /// answer: absent reads as not known to be online.
        #[serde(default)]
        online: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        alias: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    Connect {
        from: PeerId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from_alias: Option<String>,
        session_id: SessionId,
    },
    #[serde(rename_all = "camelCase")]
    Challenge {
        from: PeerId,
        session_id: SessionId,
        nonce: String,
        needs_password: bool,
    },
    #[serde(rename_all = "camelCase")]
    Offer {
        from: PeerId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from_alias: Option<String>,
        session_id: SessionId,
        sdp: SessionDescription,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        auth: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    Answer {
        from: PeerId,
        session_id: SessionId,
        sdp: SessionDescription,
    },
    #[serde(rename_all = "camelCase")]
    Ice {
        from: PeerId,
        session_id: SessionId,
        candidate: IceCandidate,
    },
    #[serde(rename_all = "camelCase")]
    Reject {
        from: PeerId,
        session_id: SessionId,
        reason: RejectReason,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    Bye {
        from: PeerId,
        session_id: SessionId,
    },
    Error {
        code: ErrorCode,
        message: String,
    },
    Pong,
    /// ICE servers this relay offers the desk. Sent once after `welcome` and
    /// in answer to a request. Both lists may be empty: a relay with no TURN
    /// configured says so by sending the message with nothing in it, so the
    /// desk can tell "none" from "not yet".
    #[serde(rename_all = "camelCase")]
    IceServers {
        #[serde(default)]
        stun: Vec<String>,
        #[serde(default)]
        turn: Vec<TurnServer>,
        /// Seconds the TURN credentials stay valid for *new* allocations; an
        /// allocation made in time outlives them. 0 when there is no TURN.
        #[serde(default)]
        ttl_seconds: u32,
    },
    /// A message type from a newer relay. Ignored, so the next addition to
    /// this enum does not need another protocol bump.
    #[serde(other)]
    Unknown,
}

impl ClientToServer {
    /// The peer this message should be forwarded to, if any.
    ///
    /// The relay routes on this rather than matching every variant at the call
    /// site, so adding a peer-to-peer message type cannot accidentally create
    /// one the relay silently drops.
    pub fn destination(&self) -> Option<PeerId> {
        match self {
            ClientToServer::Connect { to, .. }
            | ClientToServer::Challenge { to, .. }
            | ClientToServer::Offer { to, .. }
            | ClientToServer::Answer { to, .. }
            | ClientToServer::Ice { to, .. }
            | ClientToServer::Reject { to, .. }
            | ClientToServer::Bye { to, .. } => Some(*to),
            ClientToServer::Register { .. }
            | ClientToServer::RegisterProof { .. }
            | ClientToServer::Lookup { .. }
            | ClientToServer::IceServers
            | ClientToServer::Ping => None,
        }
    }

    /// The session this message belongs to, if any.
    pub fn session(&self) -> Option<SessionId> {
        match self {
            ClientToServer::Connect { session_id, .. }
            | ClientToServer::Challenge { session_id, .. }
            | ClientToServer::Offer { session_id, .. }
            | ClientToServer::Answer { session_id, .. }
            | ClientToServer::Ice { session_id, .. }
            | ClientToServer::Reject { session_id, .. }
            | ClientToServer::Bye { session_id, .. } => Some(*session_id),
            ClientToServer::Register { .. }
            | ClientToServer::RegisterProof { .. }
            | ClientToServer::Lookup { .. }
            | ClientToServer::IceServers
            | ClientToServer::Ping => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peer(n: u32) -> PeerId {
        PeerId::new(n).unwrap()
    }

    #[test]
    fn tags_messages_by_type_in_kebab_case() {
        let msg = ClientToServer::Register {
            protocol: 1,
            preferred_id: None,
            alias: Some("Reception PC".into()),
            key: None,
            audience: None,
            token: None,
            yields: false,
        };
        let json = serde_json::to_value(&msg).unwrap();
        assert_eq!(json["type"], "register");
        assert_eq!(json["alias"], "Reception PC");
        // Absent optionals stay out of the wire form entirely.
        assert!(json.get("preferredId").is_none());
        assert!(json.get("token").is_none());
    }

    #[test]
    fn uses_camel_case_field_names_for_cross_language_clients() {
        let msg = ServerToClient::LookupResult {
            peer_id: peer(123_456_789),
            online: true,
            alias: None,
        };
        let json = serde_json::to_value(&msg).unwrap();
        assert_eq!(json["type"], "lookup-result");
        assert_eq!(json["peerId"], "123456789");
    }

    #[test]
    fn routes_every_peer_to_peer_variant_and_no_others() {
        let to = peer(222_222_222);
        let sid = SessionId::random();
        let routed = vec![
            ClientToServer::Connect {
                to,
                session_id: sid,
            },
            ClientToServer::Challenge {
                to,
                session_id: sid,
                nonce: "n".into(),
                needs_password: false,
            },
            ClientToServer::Offer {
                to,
                session_id: sid,
                sdp: SessionDescription {
                    kind: SdpKind::Offer,
                    sdp: "v=0".into(),
                },
                auth: None,
            },
            ClientToServer::Answer {
                to,
                session_id: sid,
                sdp: SessionDescription {
                    kind: SdpKind::Answer,
                    sdp: "v=0".into(),
                },
            },
            ClientToServer::Ice {
                to,
                session_id: sid,
                candidate: IceCandidate {
                    candidate: "candidate:1".into(),
                    sdp_mid: Some("0".into()),
                    sdp_mline_index: Some(0),
                    username_fragment: None,
                },
            },
            ClientToServer::Reject {
                to,
                session_id: sid,
                reason: RejectReason::Busy,
                detail: None,
            },
            ClientToServer::Bye {
                to,
                session_id: sid,
            },
        ];
        for msg in &routed {
            assert_eq!(msg.destination(), Some(to), "{msg:?} should be routed");
            assert_eq!(msg.session(), Some(sid), "{msg:?} should carry a session");
        }

        let local = vec![
            ClientToServer::Register {
                protocol: 1,
                preferred_id: None,
                alias: None,
                key: None,
                audience: None,
                token: None,
                yields: false,
            },
            ClientToServer::RegisterProof {
                signature: Sig::from_bytes([0; 64]),
            },
            ClientToServer::Lookup { peer_id: to },
            ClientToServer::IceServers,
            ClientToServer::Ping,
        ];
        for msg in &local {
            assert_eq!(msg.destination(), None, "{msg:?} should not be routed");
            assert_eq!(msg.session(), None);
        }
    }

    #[test]
    fn round_trips_a_full_offer_through_json() {
        let msg = ServerToClient::Offer {
            from: peer(111_111_111),
            from_alias: Some("Ahmed".into()),
            session_id: SessionId::random(),
            sdp: SessionDescription {
                kind: SdpKind::Offer,
                sdp: "v=0\r\no=- 0 0 IN IP4 127.0.0.1\r\n".into(),
            },
            auth: Some("deadbeef".into()),
        };
        let json = serde_json::to_string(&msg).unwrap();
        assert_eq!(serde_json::from_str::<ServerToClient>(&json).unwrap(), msg);
    }

    #[test]
    fn round_trips_every_reject_reason() {
        for reason in [
            RejectReason::Declined,
            RejectReason::Busy,
            RejectReason::PeerOffline,
            RejectReason::BadPassword,
            RejectReason::CaptureFailed,
            RejectReason::Timeout,
            RejectReason::Cancelled,
            RejectReason::ProtocolMismatch,
            RejectReason::Other,
            RejectReason::RateLimited,
            RejectReason::Unknown,
        ] {
            let json = serde_json::to_string(&reason).unwrap();
            assert_eq!(serde_json::from_str::<RejectReason>(&json).unwrap(), reason);
        }
    }

    #[test]
    fn rejects_an_unknown_message_type() {
        let err = serde_json::from_str::<ClientToServer>(r#"{"type":"shutdown"}"#);
        assert!(err.is_err());
    }

    #[test]
    fn a_server_message_of_an_unknown_type_decodes_as_unknown_instead_of_failing() {
        let bare = serde_json::from_str::<ServerToClient>(r#"{"type":"shutdown"}"#).unwrap();
        assert_eq!(bare, ServerToClient::Unknown);
        // A newer message carries fields of its own; they must not turn the
        // fallback back into a parse error.
        let with_fields = serde_json::from_str::<ServerToClient>(
            r#"{"type":"peer-gone","from":"123456789","sessionId":"x","extra":{"a":[1,2]}}"#,
        )
        .unwrap();
        assert_eq!(with_fields, ServerToClient::Unknown);
    }

    #[test]
    fn a_lookup_result_without_online_still_decodes_as_not_online() {
        let later = serde_json::from_str::<ServerToClient>(
            r#"{"type":"lookup-result","peerId":"123456789","status":"online"}"#,
        )
        .unwrap();
        assert_eq!(
            later,
            ServerToClient::LookupResult {
                peer_id: peer(123_456_789),
                online: false,
                alias: None,
            }
        );
    }

    #[test]
    fn a_server_message_with_no_type_is_still_an_error() {
        assert!(serde_json::from_str::<ServerToClient>(r#"{"peerId":"123456789"}"#).is_err());
        assert!(serde_json::from_str::<ServerToClient>(r#"{"type":7}"#).is_err());
    }

    #[test]
    fn a_reject_reason_or_error_code_from_a_newer_peer_decodes_as_unknown() {
        let reject = serde_json::from_str::<ServerToClient>(
            r#"{"type":"reject","from":"123456789","sessionId":"00000000-0000-4000-8000-000000000000","reason":"two-factor-required","detail":"enter the code"}"#,
        )
        .unwrap();
        assert!(matches!(
            reject,
            ServerToClient::Reject { reason: RejectReason::Unknown, detail: Some(d), .. } if d == "enter the code"
        ));

        let error = serde_json::from_str::<ServerToClient>(
            r#"{"type":"error","code":"quota-exceeded","message":"later"}"#,
        )
        .unwrap();
        assert_eq!(
            error,
            ServerToClient::Error {
                code: ErrorCode::Unknown,
                message: "later".into()
            }
        );
    }

    #[test]
    fn ice_servers_carry_stun_turn_and_a_lifetime_in_camel_case() {
        let msg = ServerToClient::IceServers {
            stun: vec!["stun:remu.guardyn.dev:3478".into()],
            turn: vec![TurnServer {
                urls: vec!["turn:remu.guardyn.dev:3478?transport=udp".into()],
                username: "1798675200:5f0c9a1e7b3d2a48".into(),
                credential: "q0Zt5nXcX0o9a8mM1l8v1J2x3yE=".into(),
            }],
            ttl_seconds: 43_200,
        };
        let json = serde_json::to_value(&msg).unwrap();
        assert_eq!(json["type"], "ice-servers");
        assert_eq!(json["stun"][0], "stun:remu.guardyn.dev:3478");
        assert_eq!(
            json["turn"][0]["urls"][0],
            "turn:remu.guardyn.dev:3478?transport=udp"
        );
        assert_eq!(json["turn"][0]["username"], "1798675200:5f0c9a1e7b3d2a48");
        assert_eq!(
            json["turn"][0]["credential"],
            "q0Zt5nXcX0o9a8mM1l8v1J2x3yE="
        );
        assert_eq!(json["ttlSeconds"], 43_200);
        let back: ServerToClient = serde_json::from_value(json).unwrap();
        assert_eq!(back, msg);
    }

    #[test]
    fn ice_servers_with_nothing_in_them_decode_as_empty_lists_not_an_error() {
        let msg = serde_json::from_str::<ServerToClient>(r#"{"type":"ice-servers"}"#).unwrap();
        assert_eq!(
            msg,
            ServerToClient::IceServers {
                stun: Vec::new(),
                turn: Vec::new(),
                ttl_seconds: 0
            }
        );
    }

    #[test]
    fn a_turn_server_missing_its_credential_is_refused() {
        let err = serde_json::from_str::<ServerToClient>(
            r#"{"type":"ice-servers","turn":[{"urls":["turn:a:3478"],"username":"1:x"}]}"#,
        );
        assert!(err.is_err());
    }

    #[test]
    fn the_ice_servers_request_is_a_bare_type_tag() {
        let json = serde_json::to_string(&ClientToServer::IceServers).unwrap();
        assert_eq!(json, r#"{"type":"ice-servers"}"#);
        assert_eq!(
            serde_json::from_str::<ClientToServer>(&json).unwrap(),
            ClientToServer::IceServers
        );
    }

    #[test]
    fn a_keyless_register_from_0_2_still_reads_and_writes_the_same_json() {
        let json =
            r#"{"type":"register","protocol":2,"preferredId":"123456789","alias":"Reception"}"#;
        let msg = serde_json::from_str::<ClientToServer>(json).unwrap();
        assert!(matches!(
            &msg,
            ClientToServer::Register {
                key: None,
                audience: None,
                ..
            }
        ));
        assert_eq!(serde_json::to_string(&msg).unwrap(), json);
    }

    #[test]
    fn a_welcome_without_an_id_status_is_an_older_relay_and_a_new_status_is_unknown() {
        let old = serde_json::from_str::<ServerToClient>(
            r#"{"type":"welcome","peerId":"123456789","protocol":2,"server":"remu-relay/0.2.0"}"#,
        )
        .unwrap();
        assert!(matches!(
            old,
            ServerToClient::Welcome {
                id_status: None,
                ..
            }
        ));
        let newer = serde_json::from_str::<ServerToClient>(
            r#"{"type":"welcome","peerId":"123456789","protocol":2,"server":"x","idStatus":"leased"}"#,
        )
        .unwrap();
        assert!(matches!(
            newer,
            ServerToClient::Welcome {
                id_status: Some(IdStatus::Unknown),
                ..
            }
        ));
    }

    #[test]
    fn the_register_exchange_is_the_documented_json() {
        let nonce = RegisterNonce::from_bytes([0x5c; 32]);
        assert_eq!(
            serde_json::to_string(&ServerToClient::RegisterChallenge { nonce }).unwrap(),
            format!(
                r#"{{"type":"register-challenge","nonce":"{}"}}"#,
                "5c".repeat(32)
            )
        );
        let signature = Sig::from_bytes([0xe1; 64]);
        assert_eq!(
            serde_json::to_string(&ClientToServer::RegisterProof { signature }).unwrap(),
            format!(
                r#"{{"type":"register-proof","signature":"{}"}}"#,
                "e1".repeat(64)
            )
        );
        let welcome = serde_json::to_value(ServerToClient::Welcome {
            peer_id: peer(123_456_789),
            protocol: 2,
            server: "s".into(),
            id_status: Some(IdStatus::Kept),
        })
        .unwrap();
        assert_eq!(welcome["idStatus"], "kept");
    }

    #[test]
    fn a_register_that_yields_says_so_and_an_ordinary_one_does_not_mention_it() {
        let register = |yields| ClientToServer::Register {
            protocol: 2,
            preferred_id: None,
            alias: None,
            token: None,
            key: None,
            audience: None,
            yields,
        };
        let polite = r#"{"type":"register","protocol":2,"yield":true}"#;
        assert_eq!(serde_json::to_string(&register(true)).unwrap(), polite);
        assert_eq!(
            serde_json::from_str::<ClientToServer>(polite).unwrap(),
            register(true)
        );
        assert_eq!(
            serde_json::to_string(&register(false)).unwrap(),
            r#"{"type":"register","protocol":2}"#
        );
        assert_eq!(
            serde_json::to_string(&ErrorCode::InUse).unwrap(),
            r#""in-use""#
        );
    }
}
