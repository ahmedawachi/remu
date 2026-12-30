//! The Remu wire protocol.
//!
//! Everything two Remu peers say to each other, and everything they say to
//! the relay, is defined here. The crate is deliberately free of platform,
//! async and media dependencies so that the relay server, the desk app and any
//! future third-party client all agree on one definition rather than three
//! drifting copies.
//!
//! - [`signaling`] — relay messages: ID allocation, SDP and ICE forwarding.
//! - [`control`] — the peer-to-peer control channel: input, chat, clipboard, files.
//! - [`clipboard`] — clipboard contents too large for one control message.
//! - [`bulk`] — binary framing for file chunks on the second data channel.
//! - [`input`] — platform-neutral keyboard and pointer events.
//! - [`auth`] — replay-resistant unattended-access proofs.
//! - [`name`] — what a desk calls itself, as it may be shown.
//! - [`identity`] — the key a desk's ID belongs to, and what it signs.
//! - [`settings`] — persisted settings and the address book.

#![forbid(unsafe_code)]
#![warn(missing_debug_implementations)]

pub mod auth;
pub mod bulk;
pub mod clipboard;
pub mod control;
pub mod identity;
pub mod input;
pub mod name;
pub mod peer;
pub mod settings;
pub mod signaling;

pub use bulk::{decode_chunk, encode_chunk, BulkChunk, BULK_CHUNK_BYTES};
pub use clipboard::{ClipboardKind, ClipboardOffer, ClipboardRefusal};
pub use control::{
    sanitize_filename, ControlMessage, DeskOs, DisplayBounds, DisplayInfo, DisplaySwitchError,
    HostPermissions, InputBlock, InputDevice, SessionStats, SoundError, SoundState, TransferError,
    WatchOnly, BULK_CHANNEL, CONTROL_CHANNEL, MAX_CONTROL_MESSAGE_BYTES,
};
pub use identity::{
    register_message, relay_audience, DeskKey, DeskSecret, IdentityError, RegisterNonce, Sig,
};
pub use input::{InputEvent, KeyCode, KeyModifiers, MouseButton};
pub use name::claimed_name;
pub use peer::{IdError, PeerId, SessionId, PEER_ID_MAX, PEER_ID_MIN};
pub use settings::{
    migrate, AcceptPolicy, ConnectionRecord, Migration, Quality, Settings, Theme, TurnConfig,
};
pub use signaling::{
    ClientToServer, ErrorCode, IceCandidate, IdStatus, RejectReason, SdpKind, ServerToClient,
    SessionDescription, TurnServer, CLOSE_REPLACED, MAX_SIGNALING_MESSAGE_BYTES,
};

/// Version of the protocol in this crate.
///
/// Sent in `register` and echoed in `welcome`. A mismatch is reported rather
/// than tolerated: two peers that disagree about framing fail at the handshake
/// with a clear message instead of halfway through a session.
///
/// Version 2 added fallbacks for message types, reject reasons and error codes
/// a peer does not know, so that later additions need no further bump. A v1
/// desk fails to parse any relay message it does not know, which is why the
/// change that added them could not itself be compatible.
pub const PROTOCOL_VERSION: u16 = 2;

/// Name and version the relay reports in `welcome`, for the client status bar.
pub fn server_banner() -> String {
    format!("remu-relay/{}", env!("CARGO_PKG_VERSION"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn banner_names_the_server_and_its_version() {
        let banner = server_banner();
        assert!(banner.starts_with("remu-relay/"));
        assert!(banner.len() > "remu-relay/".len());
    }

    #[test]
    fn protocol_version_is_pinned() {
        // A deliberate tripwire: changing the wire format means changing this
        // number, and changing this number means updating the relay's
        // compatibility check and this test together.
        assert_eq!(PROTOCOL_VERSION, 2);
    }
}
