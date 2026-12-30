//! Where received media leaves the session for whoever plays it.
//!
//! [`SessionEvent`](crate::SessionEvent)s go through a queue the application
//! drains between other work, writing a received file included, and shed when
//! it falls behind. Neither will do for sound, where a late packet is a gap
//! somebody hears. So a tap is called at the socket's own pace, ahead of every
//! queue that may drop.

use std::sync::Arc;
use std::time::Instant;

use bytes::Bytes;

/// Something the host sent, as it arrived.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TapEvent {
    /// One whole Annex-B access unit.
    Video {
        data: Bytes,
        arrived: Instant,
        /// Packets went missing between the previous unit and this one, so it
        /// may not decode cleanly before the next keyframe.
        after_loss: bool,
    },
    /// The payload of one sound packet: an Opus packet, if the host is honest.
    Sound {
        payload: Bytes,
        /// The RTP sequence number and timestamp, both of which wrap.
        sequence: u16,
        timestamp: u32,
        arrived: Instant,
    },
}

/// Called on the reactor, which every socket waits for: it must hand the event
/// on without waiting and return.
pub type MediaTap = Arc<dyn Fn(TapEvent) + Send + Sync>;
