//! Updating a copy that Remu's installer put on a Windows computer: by
//! running the newer installer over it.
//!
//! The installer asks this copy to quit, waits, replaces it and opens it
//! again; `packaging/windows/remu.iss` has that side. Compiled everywhere, so
//! that what is decided here is tested everywhere.

use std::path::Path;
use std::process::{Command, Stdio};

/// The installer leaves this beside `remu.exe`, saying for whom it installed.
/// A copy without it came out of the zip and is the user's to look after.
pub const MARKER: &str = "installed-by-setup";

/// For whom the installer put Remu on the computer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Installed {
    /// Under Program Files, which takes an administrator to change.
    AllUsers,
    /// In the user's own folder.
    CurrentUser,
}

impl Installed {
    /// What the marker beside `exe` says, if there is one.
    pub fn read(exe: &Path) -> Option<Self> {
        let marker = exe.parent()?.join(MARKER);
        Self::parse(&std::fs::read_to_string(marker).ok()?)
    }

    fn parse(text: &str) -> Option<Self> {
        match text.trim() {
            "all-users" => Some(Self::AllUsers),
            "current-user" => Some(Self::CurrentUser),
            _ => None,
        }
    }

    /// The installer's own switch for installing in the same place again.
    fn switch(self) -> &'static str {
        match self {
            Self::AllUsers => "/ALLUSERS",
            Self::CurrentUser => "/CURRENTUSER",
        }
    }
}

/// Runs the installer over this copy. It shows its progress and asks nothing,
/// except that Windows asks for an administrator where one is needed.
pub fn install_command(setup: &Path, installed: Installed) -> Command {
    let mut command = Command::new(setup);
    command.args([
        "/SILENT",
        "/SUPPRESSMSGBOXES",
        "/SP-",
        "/NORESTART",
        installed.switch(),
    ]);
    command
}

/// Closes the window of every other `remu.exe`, as its own close button would,
/// for the installer to replace a copy too old to be asked with
/// `remu.exe --quit`. `system_root` is `%SystemRoot%`.
pub fn close_command(system_root: &Path, own_pid: u32) -> Command {
    // By full path, so that nothing earlier in the search order runs instead,
    // and without /F, which would kill them in the middle of a session.
    let mut command = Command::new(system_root.join("System32").join("taskkill.exe"));
    command
        .args(["/IM", "remu.exe", "/FI"])
        .arg(format!("PID ne {own_pid}"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

/// Why the installer gave up while this copy was still running, from its exit
/// code. `None` if it says it did not.
///
/// The codes are Inno Setup's, documented under "Setup Exit Codes".
pub fn refusal(code: Option<i32>) -> Option<&'static str> {
    Some(match code {
        Some(0) => return None,
        Some(1) => "The installer could not start, or found a newer Remu already installed.",
        Some(2 | 5) => "The update was cancelled, so nothing was changed.",
        Some(7 | 8) => "The installer could not close Remu or replace it.",
        _ => "The installer stopped before it was done.",
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn only_a_copy_the_installer_put_there_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("remu.exe");
        assert_eq!(Installed::read(&exe), None, "out of the zip");
        for (text, expected) in [
            ("all-users", Some(Installed::AllUsers)),
            ("current-user\r\n", Some(Installed::CurrentUser)),
            ("something else", None),
            ("", None),
        ] {
            std::fs::write(dir.path().join(MARKER), text).unwrap();
            assert_eq!(Installed::read(&exe), expected, "{text:?}");
        }
        assert_eq!(Installed::read(Path::new("remu.exe")), None);
    }

    #[test]
    fn the_installer_is_told_to_ask_nothing_and_to_stay_where_it_was() {
        let setup = Path::new(r"C:\Users\Ana Maria\AppData\Local\Remu\Remu-Setup-0.4.0.exe");
        for (installed, switch) in [
            (Installed::AllUsers, "/ALLUSERS"),
            (Installed::CurrentUser, "/CURRENTUSER"),
        ] {
            let command = install_command(setup, installed);
            assert_eq!(command.get_program(), setup.as_os_str());
            let args: Vec<&OsStr> = command.get_args().collect();
            assert!(args.contains(&OsStr::new(switch)));
            assert!(args.contains(&OsStr::new("/SILENT")));
            assert!(!args
                .iter()
                .any(|a| a.to_string_lossy().contains("DOWNGRADE")));
        }
    }

    #[test]
    fn other_copies_are_asked_to_close_and_never_killed() {
        let command = close_command(Path::new("root"), 4711);
        assert!(Path::new(command.get_program()).starts_with("root"));
        let args: Vec<&OsStr> = command.get_args().collect();
        assert_eq!(args, ["/IM", "remu.exe", "/FI", "PID ne 4711"]);
    }

    #[test]
    fn an_installer_that_did_not_finish_is_explained() {
        assert_eq!(refusal(Some(0)), None);
        assert!(refusal(Some(2)).unwrap().contains("cancelled"));
        for code in [Some(1), Some(3), Some(4), Some(7), Some(99), None] {
            assert!(refusal(code).is_some(), "{code:?}");
        }
    }
}
