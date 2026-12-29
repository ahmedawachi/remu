//! Starting a program when its user signs in.
//!
//! Each system has its own per-user place for this and none needs an
//! administrator: a LaunchAgent on macOS, the `Run` key on Windows, an XDG
//! autostart entry on Linux. What is written there is the only record. Remu
//! keeps no setting of its own, so what it shows is what the system will do,
//! even after someone changed it with the system's own tools.
//!
//! The place is a value, [`Place`], so tests write to a temporary directory
//! or a key of their own and never to the real login items. The file formats
//! are compiled on every platform for the same reason: a mistake in the Linux
//! quoting shows up on a Mac.

#![forbid(unsafe_code)]

pub mod desktop_entry;
pub mod launch_agent;
#[cfg(target_os = "windows")]
pub mod run_key;

use std::path::{Path, PathBuf};

/// The identifier the entry is filed under, which is also the macOS bundle's.
pub const ID: &str = "dev.remu.desk";
/// The name a person sees in the system's list of startup programs.
pub const NAME: &str = "Remu";

/// What to start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Program {
    /// A program file.
    Executable(PathBuf),
    /// A macOS `.app`, opened the way Finder opens it, so signing in while it
    /// is already running, or being restored, does not start a second copy.
    MacApp(PathBuf),
}

impl Program {
    /// The command line, one argument per item.
    fn arguments(&self) -> Result<Vec<String>, Error> {
        let text = |path: &Path| {
            let text = path
                .to_str()
                .ok_or_else(|| Error::Path(path.to_path_buf()))?;
            // None of the three formats can carry a line break or a NUL.
            if text.chars().any(char::is_control) || !path.is_absolute() {
                return Err(Error::Path(path.to_path_buf()));
            }
            Ok(text.to_owned())
        };
        Ok(match self {
            Program::Executable(path) => vec![text(path)?],
            Program::MacApp(bundle) => vec!["/usr/bin/open".to_owned(), text(bundle)?],
        })
    }
}

/// What the system will do at the next sign-in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    Off,
    /// This program starts.
    On,
    /// There is an entry of ours, and it starts something else: a copy that
    /// has since been moved, or one somewhere else.
    Elsewhere(String),
    /// There is an entry of ours, and the user switched it off with the
    /// system's own tool.
    SwitchedOff,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("this system has no place to list programs that start at sign-in")]
    Unsupported,
    #[error("the location of Remu cannot be written in a startup entry: {}", .0.display())]
    Path(PathBuf),
    #[error("Windows does not start programs whose location is longer than 260 characters")]
    TooLong,
    #[error("could not read or change the startup entry: {0}")]
    Io(#[from] std::io::Error),
}

/// Where the entry is kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    /// A directory of LaunchAgents, normally `~/Library/LaunchAgents`.
    LaunchAgents(PathBuf),
    /// A directory of desktop entries, normally `~/.config/autostart`.
    Autostart(PathBuf),
    /// Two keys under `HKEY_CURRENT_USER`: the programs, and the switch Task
    /// Manager keeps for each of them.
    #[cfg(target_os = "windows")]
    RunKey { run: String, approved: String },
}

impl Place {
    /// The real one for this user.
    #[cfg(target_os = "macos")]
    pub fn system() -> Result<Self, Error> {
        let dirs = directories::BaseDirs::new().ok_or(Error::Unsupported)?;
        Ok(Place::LaunchAgents(
            dirs.home_dir().join("Library/LaunchAgents"),
        ))
    }

    /// The real one for this user.
    #[cfg(target_os = "linux")]
    pub fn system() -> Result<Self, Error> {
        let dirs = directories::BaseDirs::new().ok_or(Error::Unsupported)?;
        Ok(Place::Autostart(dirs.config_dir().join("autostart")))
    }

    /// The real one for this user.
    #[cfg(target_os = "windows")]
    pub fn system() -> Result<Self, Error> {
        Ok(Place::RunKey {
            run: run_key::RUN.to_owned(),
            approved: run_key::APPROVED.to_owned(),
        })
    }

    /// There is none.
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    pub fn system() -> Result<Self, Error> {
        Err(Error::Unsupported)
    }
}

/// One program's entry in one place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginItem {
    place: Place,
    program: Program,
}

impl LoginItem {
    pub fn new(place: Place, program: Program) -> Self {
        Self { place, program }
    }

    /// What the system has now, read fresh.
    pub fn state(&self) -> Result<State, Error> {
        let arguments = self.program.arguments()?;
        match &self.place {
            Place::LaunchAgents(dir) => {
                let entry = read(&launch_agent::file(dir))?;
                Ok(entry.map_or(State::Off, |text| launch_agent::state(&text, &arguments)))
            }
            Place::Autostart(dir) => {
                let entry = read(&desktop_entry::file(dir))?;
                Ok(entry.map_or(State::Off, |text| desktop_entry::state(&text, &arguments)))
            }
            #[cfg(target_os = "windows")]
            Place::RunKey { run, approved } => run_key::state(run, approved, &arguments),
        }
    }

    /// Adds the entry, replacing any earlier one of ours. Takes effect at the
    /// next sign-in; nothing is started now.
    pub fn enable(&self) -> Result<(), Error> {
        let arguments = self.program.arguments()?;
        match &self.place {
            Place::LaunchAgents(dir) => {
                write(&launch_agent::file(dir), &launch_agent::render(&arguments))
            }
            Place::Autostart(dir) => write(
                &desktop_entry::file(dir),
                &desktop_entry::render(&arguments),
            ),
            #[cfg(target_os = "windows")]
            Place::RunKey { run, approved } => run_key::enable(run, approved, &arguments),
        }
    }

    /// Removes the entry, whichever copy it starts. No entry is not an error.
    pub fn disable(&self) -> Result<(), Error> {
        match &self.place {
            Place::LaunchAgents(dir) => remove(&launch_agent::file(dir)),
            Place::Autostart(dir) => remove(&desktop_entry::file(dir)),
            #[cfg(target_os = "windows")]
            Place::RunKey { run, approved } => run_key::disable(run, approved),
        }
    }
}

/// The file's text, or `None` when there is no such file. Text that is not
/// UTF-8 is kept, marked, rather than failing: it is an entry all the same.
fn read(path: &Path) -> Result<Option<String>, Error> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(String::from_utf8_lossy(&bytes).into_owned())),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err.into()),
    }
}

/// Written beside and renamed over, so the system never reads half an entry.
fn write(path: &Path, text: &str) -> Result<(), Error> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let partial = path.with_extension("remu-partial");
    let written = std::fs::write(&partial, text)
        .and_then(|()| readable_by_the_system(&partial))
        .and_then(|()| std::fs::rename(&partial, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&partial);
    }
    Ok(written?)
}

/// launchd refuses an agent others can write to, whatever the umask made it.
#[cfg(unix)]
fn readable_by_the_system(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644))
}

#[cfg(not(unix))]
fn readable_by_the_system(_: &Path) -> std::io::Result<()> {
    Ok(())
}

fn remove(path: &Path) -> Result<(), Error> {
    match std::fs::remove_file(path) {
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => Err(err.into()),
        _ => Ok(()),
    }
}

// Absolute paths are spelled differently on Windows, where these two places
// are never used.
#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn items(dir: &Path, program: &Program) -> [LoginItem; 2] {
        [
            LoginItem::new(Place::LaunchAgents(dir.join("agents")), program.clone()),
            LoginItem::new(Place::Autostart(dir.join("autostart")), program.clone()),
        ]
    }

    const AWKWARD: [&str; 5] = [
        "/Applications/Remu.app/Contents/MacOS/remu",
        "/Users/ana maria/My Apps/Remu 2.app/Contents/MacOS/remu",
        r#"/opt/a "quoted" $HOME `id` \ back/remu"#,
        "/opt/<b>&amp;'x'/100%/remu",
        "/home/أحمد/remu",
    ];

    #[test]
    fn turning_it_on_and_off_is_what_the_state_then_says() {
        for path in AWKWARD {
            let dir = tempfile::tempdir().unwrap();
            for item in items(dir.path(), &Program::Executable(path.into())) {
                assert_eq!(item.state().unwrap(), State::Off, "{path}");
                item.enable().unwrap();
                assert_eq!(item.state().unwrap(), State::On, "{path}");
                item.enable().unwrap();
                assert_eq!(item.state().unwrap(), State::On, "twice is once");
                item.disable().unwrap();
                assert_eq!(item.state().unwrap(), State::Off, "{path}");
                item.disable().unwrap();
            }
        }
    }

    #[test]
    fn an_entry_for_a_copy_that_was_moved_is_not_reported_as_on() {
        let dir = tempfile::tempdir().unwrap();
        let old = Program::Executable("/old place/remu".into());
        let new = Program::Executable("/new place/remu".into());
        for (old, new) in items(dir.path(), &old)
            .into_iter()
            .zip(items(dir.path(), &new))
        {
            old.enable().unwrap();
            match new.state().unwrap() {
                State::Elsewhere(what) => assert!(what.contains("/old place/remu"), "{what}"),
                other => panic!("{other:?}"),
            }
            new.enable().unwrap();
            assert_eq!(new.state().unwrap(), State::On);
            assert!(matches!(old.state().unwrap(), State::Elsewhere(_)));
        }
    }

    #[test]
    fn a_path_no_entry_can_carry_is_refused_and_nothing_is_written() {
        let dir = tempfile::tempdir().unwrap();
        for bad in ["/opt/new\nline/remu", "remu"] {
            for item in items(dir.path(), &Program::Executable(bad.into())) {
                assert!(matches!(item.enable(), Err(Error::Path(_))), "{bad:?}");
            }
        }
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn nothing_else_in_the_folder_is_touched_and_no_partial_file_is_left() {
        let dir = tempfile::tempdir().unwrap();
        let other = dir.path().join("com.example.other.plist");
        std::fs::write(&other, "theirs").unwrap();
        let item = LoginItem::new(
            Place::LaunchAgents(dir.path().to_path_buf()),
            Program::MacApp("/Applications/Remu.app".into()),
        );
        item.enable().unwrap();
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
        item.disable().unwrap();
        assert_eq!(std::fs::read_to_string(&other).unwrap(), "theirs");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn others_cannot_write_the_entry() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        for item in items(dir.path(), &Program::Executable("/opt/remu".into())) {
            item.enable().unwrap();
        }
        let agent = launch_agent::file(&dir.path().join("agents"));
        let mode = std::fs::metadata(agent).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o644);
    }
}
