//! The sound of a session: what the host's computer plays, heard on the
//! controller's.
//!
//! ```text
//! host        the system's own mix ─▶ ring ─▶ SoundSender ─▶ Opus packets
//! controller  Opus packets ─▶ SoundPlayer ─▶ ring ─▶ the default output device
//! ```
//!
//! Each side is one thread between a callback of the operating system's, which
//! may never wait, and the network, which keeps nobody's time. The rings are
//! what they meet at. Nothing here knows about sessions, sockets or windows.
//!
//! The two directions are the only two there are: this crate opens no
//! microphone, on any system. That is a promise to the user, and on a Mac with
//! a Bluetooth headset it is also what keeps the headset out of its telephone
//! quality mode, which opening its microphone would switch on.
//!
//! No failure here is worth a session. A device that is missing, unplugged or
//! replaced means silence and one report, and is tried again until it is back.

#![deny(unsafe_code)]
#![warn(missing_debug_implementations)]

use std::time::Duration;

pub mod capture;
mod codec;
mod jitter;
pub mod output;
mod play;
// In the tests on a Mac as well: a socket is a socket, and what it says to a
// sound server is all there is to try.
#[cfg(any(target_os = "linux", all(test, target_os = "macos")))]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod pulse;
mod resample;
mod retry;
pub mod ring;
mod send;
#[doc(hidden)]
pub mod testing;

pub use play::{PlayStatus, SoundPacket, SoundPlayer, Volume};
pub use send::{EncodedSound, SendStatus, SoundSender};

/// The rate sound crosses the network at, and the only one Opus is run at.
pub const SAMPLE_RATE: u32 = 48_000;
/// Left and right, interleaved, everywhere in this crate.
pub const CHANNELS: usize = 2;
/// Samples of one channel in one packet.
pub const FRAME: usize = 960;
/// Samples of both.
pub const FRAME_SAMPLES: usize = FRAME * CHANNELS;
/// What one packet lasts.
pub const FRAME_TIME: Duration = Duration::from_millis(20);
/// The largest packet Opus can make (RFC 6716, section 3.4).
pub const MAX_PACKET: usize = 1275;

/// Why there is no sound.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AudioError {
    #[error("the system has not allowed Remu to capture sound")]
    PermissionDenied,
    #[error("no PulseAudio or PipeWire sound server is running")]
    NoSoundServer,
    #[error("there is no sound output device")]
    NoDevice,
    #[error("the sound device uses a format Remu cannot use")]
    UnsupportedFormat,
    /// The codec failed again and again, so it is not tried any more.
    #[error("the sound could not be coded or decoded")]
    Codec,
    #[error("Remu has no sound on this system")]
    Unsupported,
    /// Anything else the system said, for the log.
    #[error("{0}")]
    Backend(String),
}
