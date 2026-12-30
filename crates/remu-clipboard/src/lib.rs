//! This computer's clipboard: text, pictures and files.
//!
//! arboard reads and writes it. What is added here is what sharing it with
//! another computer needs besides:
//!
//! - **Whether it changed**, without looking at what is on it. macOS counts
//!   changes in `NSPasteboard.changeCount` and Windows in its clipboard
//!   sequence number. X11 counts nothing but can say when somebody copies.
//!   Where even that is missing the answer is "maybe" and the caller compares
//!   contents.
//! - **Whether looking would bother the user.** Since macOS 15.4 a Mac can ask
//!   its user every time one program reads what another one copied, and lists
//!   those programs in System Settings under Privacy & Security, "Paste from
//!   Other Apps". `NSPasteboard.accessBehavior` says how Remu stands there.
//!   See [`Reading`].
//! - **What kind of thing is on it**, again without looking.
//! - **Pictures as PNG files**, with limits on both ends, because the other
//!   computer decides what is in them.

#![forbid(unsafe_code)]
#![warn(missing_debug_implementations)]

use std::path::PathBuf;

use sha2::{Digest, Sha256};

#[cfg(feature = "fake")]
pub mod fake;
mod picture;
mod system;

pub use picture::{Picture, MAX_PIXELS, MAX_SIDE};
pub use system::System;

/// Why the clipboard could not be used.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ClipboardError {
    /// This machine has no clipboard Remu can reach — a Wayland session with
    /// no X11 fallback, or an app started outside the desktop session.
    #[error("no clipboard is available on this system: {0}")]
    Unavailable(String),
    /// The clipboard exists but refused this operation, typically because
    /// another app held it at that moment.
    #[error("the clipboard refused the operation: {0}")]
    Refused(String),
    #[error("the picture is too large to share")]
    PictureTooLarge,
    #[error("the text is too large to share")]
    TextTooLarge,
    #[error("the picture could not be read")]
    BadPicture,
    /// Whoever looks after the clipboard is gone, which only happens at
    /// shutdown.
    #[error("the clipboard worker has stopped")]
    Stopped,
}

/// What was copied.
///
/// A copy often puts the same thing on the clipboard in several forms. The
/// one taken is the first there is of files, text and picture: files copied in
/// Finder come with their names as text, and cells copied in a spreadsheet
/// come with a picture of themselves, and in neither case is that what was
/// meant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Content {
    Text(String),
    Picture(Picture),
    Files(Vec<PathBuf>),
}

impl Content {
    /// Tells two contents apart, for a system that cannot say whether the
    /// clipboard changed.
    pub fn fingerprint(&self) -> Fingerprint {
        let mut hasher = Sha256::new();
        match self {
            Content::Text(text) => {
                hasher.update(b"text\0");
                hasher.update(text.as_bytes());
            }
            Content::Picture(picture) => {
                hasher.update(b"picture\0");
                hasher.update(picture.look());
            }
            Content::Files(paths) => {
                hasher.update(b"files\0");
                for path in paths {
                    hasher.update(path.as_os_str().as_encoded_bytes());
                    hasher.update(b"\0");
                }
            }
        }
        Fingerprint(hasher.finalize().into())
    }
}

/// Longest text that is read, in bytes. The clipboard has no limit of its own,
/// and somebody who has copied a log of a gigabyte is not going to paste it on
/// another computer.
pub const MAX_TEXT_BYTES: usize = 16 * 1024 * 1024;

/// See [`Content::fingerprint`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Fingerprint([u8; 32]);

/// What reading the clipboard would mean for the user of this computer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reading {
    /// Nobody is asked.
    ///
    /// Also the answer on a Mac where Remu has never read what another
    /// program copied. If that Mac asks at all, the first read brings the
    /// question up once, and from then on the answer is [`Reading::Asks`]
    /// until the user allows it for good.
    Free,
    /// macOS asks the user each time, unless the read answers a paste they
    /// made in Remu. So nothing is read except then.
    Asks,
}

/// Which kinds are on the clipboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Kinds {
    pub text: bool,
    pub picture: bool,
    pub files: bool,
}

/// A clipboard. A trait so that nothing that is tested touches the one
/// somebody is using.
pub trait Clipboard: Send {
    /// A number that is another one after every change, or `None` where the
    /// system keeps none. X11 may take a moment to count one.
    fn change(&mut self) -> Option<u64>;

    /// What is on it, or `None` where that takes reading it.
    fn kinds(&mut self) -> Option<Kinds>;

    fn reading(&mut self) -> Reading;

    /// `None` when there is nothing on it Remu shares.
    fn read(&mut self) -> Result<Option<Content>, ClipboardError>;

    fn write(&mut self, content: &Content) -> Result<(), ClipboardError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contents_that_differ_in_kind_or_in_anything_else_have_other_fingerprints() {
        let text = |t: &str| Content::Text(t.into()).fingerprint();
        let files =
            |p: &[&str]| Content::Files(p.iter().map(PathBuf::from).collect()).fingerprint();
        assert_eq!(text("a"), text("a"));
        assert_ne!(text("a"), text("b"));
        assert_ne!(text("/tmp/a"), files(&["/tmp/a"]));
        assert_ne!(files(&["/a", "/b"]), files(&["/a/b"]));
        assert_ne!(files(&["/a", "/b"]), files(&["/b", "/a"]));
    }
}
