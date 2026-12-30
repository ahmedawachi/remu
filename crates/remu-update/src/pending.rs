//! What an update leaves on the disk for the copy that starts next.
//!
//! Small files in the desk's own directory. One remembers the newest release
//! ever seen, so that an old notice, still properly signed, cannot be played
//! back later to bring an old version in. Another exists only while an update
//! is under way: the new copy removes it once it is up, and whoever finds it
//! still there knows that did not happen. The third says which process is
//! trying to be that new copy.

use std::path::{Path, PathBuf};
use std::{fs, io};

use serde::{Deserialize, Serialize};

use crate::version::Version;

const SEEN_FILE: &str = "update.json";
const PENDING_FILE: &str = "update-pending.json";
const RUNNING_FILE: &str = "update-running";

#[derive(Debug, Default, Serialize, Deserialize)]
struct Seen {
    newest: Option<Version>,
}

/// An update that was started.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pending {
    pub from: Version,
    pub to: Version,
    /// Where the version before is kept until the new one is up. Mac only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept: Option<PathBuf>,
    /// Whether the user has to allow the new copy things again. Mac only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asks_again: Option<AsksAgain>,
}

/// macOS takes the new version for a program it has not seen, and asks for
/// screen recording and accessibility again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AsksAgain {
    /// Not after the next update: the new version is signed with a certificate.
    LastTime,
    /// After the next update too.
    EveryTime,
}

/// What [`settle`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settled {
    pub outcome: Outcome,
    /// The kept copy, which is no longer needed.
    pub kept: Option<PathBuf>,
    pub asks_again: Option<AsksAgain>,
}

/// How an update turned out, for the first copy to run after it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// This is the version it was for.
    Updated(Version),
    /// This is still, or again, the version from before.
    Undone(Version),
}

/// The newest release this desk has ever seen signed.
pub fn newest_seen(dir: &Path) -> Option<Version> {
    read::<Seen>(&dir.join(SEEN_FILE))?.newest
}

/// Remembers `version` if it is the newest yet.
pub fn remember_seen(dir: &Path, version: Version) -> io::Result<()> {
    if newest_seen(dir).is_some_and(|newest| newest >= version) {
        return Ok(());
    }
    let seen = Seen {
        newest: Some(version),
    };
    write(&dir.join(SEEN_FILE), &seen)
}

/// The file the update's helper watches.
pub fn pending_file(dir: &Path) -> PathBuf {
    dir.join(PENDING_FILE)
}

/// Where the new copy says which process it is.
pub fn running_file(dir: &Path) -> PathBuf {
    dir.join(RUNNING_FILE)
}

pub fn begin(dir: &Path, pending: &Pending) -> io::Result<()> {
    let _ = fs::remove_file(running_file(dir));
    write(&pending_file(dir), pending)
}

/// Called first thing by every copy that starts. During an update it tells the
/// helper that this one is alive, however long it takes from here: macOS may
/// ask for the keychain password before there is a window.
pub fn starting(dir: &Path) {
    if pending_file(dir).exists() {
        if let Err(err) = fs::write(running_file(dir), std::process::id().to_string()) {
            tracing::warn!(%err, "could not say that the new version has started");
        }
    }
}

/// The update came to nothing before anything was replaced.
pub fn abandon(dir: &Path) {
    let _ = fs::remove_file(pending_file(dir));
}

/// Called by a copy that is up and running: ends whatever update led here, and
/// says how it went.
pub fn settle(dir: &Path, current: Version) -> Option<Settled> {
    let file = pending_file(dir);
    let pending = read::<Pending>(&file);
    if pending.is_none() && !file.exists() {
        return None;
    }
    // Gone either way: one that cannot be read must not undo this copy.
    if let Err(err) = fs::remove_file(&file) {
        tracing::warn!(%err, "could not put away the note about the last update");
    }
    let _ = fs::remove_file(running_file(dir));
    let pending = pending?;
    let updated = pending.to == current;
    Some(Settled {
        outcome: if updated {
            Outcome::Updated(current)
        } else {
            Outcome::Undone(pending.to)
        },
        kept: pending.kept,
        // The version from before still has what it was allowed.
        asks_again: pending.asks_again.filter(|_| updated),
    })
}

fn read<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

/// Beside and renamed over, so that a reader never sees half of it.
fn write<T: Serialize>(path: &Path, value: &T) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let partial = path.with_extension("tmp");
    fs::write(&partial, serde_json::to_vec_pretty(value)?)?;
    fs::rename(&partial, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    const OLD: Version = Version::new(0, 3, 0);
    const NEW: Version = Version::new(0, 4, 0);

    #[test]
    fn the_newest_release_seen_only_ever_goes_up() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(newest_seen(dir.path()), None);
        remember_seen(dir.path(), NEW).unwrap();
        remember_seen(dir.path(), OLD).unwrap();
        assert_eq!(newest_seen(dir.path()), Some(NEW));
    }

    fn pending(asks_again: Option<AsksAgain>) -> Pending {
        Pending {
            from: OLD,
            to: NEW,
            kept: Some(PathBuf::from("/Applications/.Remu-update-1/Remu.app")),
            asks_again,
        }
    }

    #[test]
    fn the_new_copy_ends_the_update_and_says_so_once() {
        let dir = tempfile::tempdir().unwrap();
        let pending = pending(Some(AsksAgain::LastTime));
        begin(dir.path(), &pending).unwrap();
        assert!(pending_file(dir.path()).exists());
        let settled = settle(dir.path(), NEW).unwrap();
        assert_eq!(settled.outcome, Outcome::Updated(NEW));
        assert_eq!(settled.kept, pending.kept);
        assert_eq!(settled.asks_again, Some(AsksAgain::LastTime));
        assert!(!pending_file(dir.path()).exists());
        assert_eq!(settle(dir.path(), NEW), None);
    }

    #[test]
    fn the_old_copy_back_in_its_place_knows_the_update_failed() {
        let dir = tempfile::tempdir().unwrap();
        begin(dir.path(), &pending(Some(AsksAgain::EveryTime))).unwrap();
        let settled = settle(dir.path(), OLD).unwrap();
        assert_eq!(settled.outcome, Outcome::Undone(NEW));
        assert_eq!(settled.asks_again, None, "it kept its permissions");
    }

    #[test]
    fn a_copy_says_who_it_is_only_while_there_is_an_update() {
        let dir = tempfile::tempdir().unwrap();
        starting(dir.path());
        assert!(!running_file(dir.path()).exists());
        begin(dir.path(), &pending(None)).unwrap();
        starting(dir.path());
        let pid = fs::read_to_string(running_file(dir.path())).unwrap();
        assert_eq!(pid, std::process::id().to_string());
        settle(dir.path(), NEW).unwrap();
        assert!(!running_file(dir.path()).exists());
    }

    #[test]
    fn a_note_that_cannot_be_read_does_not_undo_a_copy_that_runs() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(pending_file(dir.path()), "{").unwrap();
        assert_eq!(settle(dir.path(), NEW), None);
        assert!(!pending_file(dir.path()).exists());
    }

    #[test]
    fn a_damaged_record_of_what_was_seen_is_written_afresh() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(SEEN_FILE), "{").unwrap();
        assert_eq!(newest_seen(dir.path()), None);
        remember_seen(dir.path(), OLD).unwrap();
        assert_eq!(newest_seen(dir.path()), Some(OLD));
    }
}
