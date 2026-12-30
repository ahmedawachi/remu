//! Updating Remu: which version there is, whether it is genuine, and putting
//! it in the place of this one.
//!
//! The download site publishes one small file, `download/update.json`. It
//! names the current version, what is new in it, and each file's name, size
//! and SHA-256, and it is signed with an Ed25519 key that is on no server.
//! A build that was given the public half ([`key::keys`]) installs only what
//! that signature covers, so neither the site, nor whoever sits between it and
//! this computer, nor a stolen GitHub login can hand out a build of their own.
//! A build without a key can only say that there is a newer version.
//!
//! Nothing here touches the network or the screen. Fetching is
//! `remu_session::https`; asking the user is the desk app.

#![forbid(unsafe_code)]

pub mod download;
pub mod key;
pub mod mac;
pub mod manifest;
pub mod pending;
pub mod version;
pub mod windows;

pub use download::{Checked, DownloadError, Incoming};
pub use manifest::{Found, ManifestError, Release, ReleaseFile, MAX_MANIFEST_BYTES};
pub use version::Version;

/// Where Remu is downloaded from.
pub const SITE: &str = "https://remu.guardyn.dev";

/// The page a person downloads it from by hand.
pub const DOWNLOAD_PAGE: &str = "https://remu.guardyn.dev/";

/// The manifest's address on a site.
pub fn manifest_url(site: &str) -> String {
    format!("{site}/download/update.json")
}
