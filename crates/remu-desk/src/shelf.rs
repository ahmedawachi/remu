//! Where files that came through the clipboard wait to be pasted.
//!
//! A clipboard holds the paths of files, not the files, so what the other desk
//! copied has to be somewhere on this disk before it can be pasted. It is a
//! private folder in the system's cache and not Downloads: nobody chose to
//! keep these, and pasting makes the copy that is kept.
//!
//! Nothing tells Remu when a paste has finished, or whether there will be
//! another, so each set stays until newer ones push it out or a day has
//! passed.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use uuid::Uuid;

/// Sets kept, the newest included. More than one because a paste of the one
/// before may still be under way.
const KEPT: usize = 3;
/// How long a set can still be pasted after Remu has quit.
const KEPT_FOR: Duration = Duration::from_secs(24 * 60 * 60);

/// The folder of folders.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shelf {
    root: PathBuf,
}

impl Shelf {
    /// This user's, beside the settings when `REMU_CONFIG_DIR` puts those
    /// somewhere else.
    pub fn of_this_user() -> Self {
        let own = std::env::var_os("REMU_CONFIG_DIR").map(PathBuf::from);
        let cache = directories::ProjectDirs::from("dev", "Remu", "Remu")
            .map(|dirs| dirs.cache_dir().to_path_buf());
        Self::at(
            own.or(cache)
                .unwrap_or_else(|| std::env::temp_dir().join("remu"))
                .join("clipboard"),
        )
    }

    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// Clears out what is over [`KEPT`] and makes sure the root is there, for
    /// this user only. Returns where the set `id` goes, which does not exist
    /// yet.
    pub fn place(&self, id: Uuid) -> std::io::Result<PathBuf> {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(&self.root)?;
        self.clear(KEPT - 1, None);
        Ok(self.root.join(id.to_string()))
    }

    /// Removes the set `id`, if there is one: nobody may paste it.
    pub fn discard(&self, id: Uuid) {
        let set = self.root.join(id.to_string());
        if set.exists() {
            remove(&set);
        }
    }

    /// Removes what is too old to be of use, once when Remu starts.
    pub fn sweep(&self) {
        self.clear(usize::MAX, Some(SystemTime::now()));
    }

    /// Removes all but the newest `keep`, and with `now` those older than
    /// [`KEPT_FOR`]. Only folders named the way [`place`](Self::place) names
    /// them: the root may be a folder somebody pointed Remu at.
    fn clear(&self, keep: usize, now: Option<SystemTime>) {
        let Ok(list) = std::fs::read_dir(&self.root) else {
            return;
        };
        let mut sets: Vec<(SystemTime, PathBuf)> = list
            .flatten()
            .filter(|entry| {
                entry.file_type().is_ok_and(|kind| kind.is_dir())
                    && entry
                        .file_name()
                        .to_str()
                        .is_some_and(|name| Uuid::parse_str(name).is_ok())
            })
            .filter_map(|entry| Some((entry.metadata().ok()?.modified().ok()?, entry.path())))
            .collect();
        sets.sort_by_key(|(made, _)| std::cmp::Reverse(*made));
        for (n, (made, path)) in sets.iter().enumerate() {
            let old =
                now.is_some_and(|now| now.duration_since(*made).is_ok_and(|age| age > KEPT_FOR));
            if n >= keep || old {
                remove(path);
            }
        }
    }
}

fn remove(path: &Path) {
    if let Err(err) = std::fs::remove_dir_all(path) {
        tracing::debug!(%err, path = %path.display(), "could not clear pasted files away");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fill(shelf: &Shelf) -> PathBuf {
        let place = shelf.place(Uuid::new_v4()).unwrap();
        std::fs::create_dir(&place).unwrap();
        std::fs::write(place.join("report.pdf"), "x").unwrap();
        // Folders are told apart by when they were made.
        std::thread::sleep(Duration::from_millis(15));
        place
    }

    #[test]
    fn the_newest_sets_stay_and_the_ones_before_them_go() {
        let dir = tempfile::tempdir().unwrap();
        let shelf = Shelf::at(dir.path().join("clipboard"));
        let sets: Vec<PathBuf> = (0..5).map(|_| fill(&shelf)).collect();
        let there: Vec<bool> = sets.iter().map(|set| set.exists()).collect();
        assert_eq!(there, [false, false, true, true, true]);
    }

    #[test]
    fn only_what_remu_put_there_is_ever_removed() {
        let dir = tempfile::tempdir().unwrap();
        let shelf = Shelf::at(dir.path());
        std::fs::create_dir(dir.path().join("holiday photos")).unwrap();
        std::fs::write(dir.path().join("settings.json"), "{}").unwrap();
        for _ in 0..5 {
            fill(&shelf);
        }
        shelf.sweep();
        assert!(dir.path().join("holiday photos").exists());
        assert!(dir.path().join("settings.json").exists());
    }

    #[test]
    fn a_set_can_be_pasted_for_a_day() {
        let dir = tempfile::tempdir().unwrap();
        let shelf = Shelf::at(dir.path());
        let set = fill(&shelf);
        shelf.sweep();
        assert!(set.exists());
        shelf.clear(
            usize::MAX,
            Some(SystemTime::now() + KEPT_FOR + Duration::from_secs(60)),
        );
        assert!(!set.exists());
    }

    #[cfg(unix)]
    #[test]
    fn nobody_else_on_this_computer_can_look_into_it() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("clipboard");
        Shelf::at(&root).place(Uuid::new_v4()).unwrap();
        let mode = std::fs::metadata(&root).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }
}
