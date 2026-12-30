//! Relay signalling and the peer-to-peer session transport.

#![forbid(unsafe_code)]

pub mod backoff;
pub mod bundle;
pub mod dial;
pub mod error;
pub mod https;
pub mod ice;
pub mod peer;
pub mod relay;
pub mod sdp;
pub mod sound;
pub mod tap;
pub mod tls;
pub mod transfer;
pub mod video;

pub use backoff::Backoff;
pub use bundle::{Bundle, BundleError, BundleReceiver, BytesReceiver};
pub use dial::{audience, dial, DialError, DialOptions, RelaySocket};
pub use error::SessionError;
pub use ice::{IceOffer, IceServer, IceWarning};
pub use peer::{
    event_channel, ConnState, IceConfig, PeerSession, Role, SessionEvent, EVENT_CHANNEL_CAPACITY,
};
pub use relay::{RelayClient, RelayEvent, RelayOptions, WELCOME_TIMEOUT};
pub use sound::{offers_sound, MAX_SOUND_PACKET};
pub use tap::{MediaTap, TapEvent};
pub use transfer::{
    BulkSink, CancelToken, FileReceiver, FileSender, TransferProgress, TransferState,
};
