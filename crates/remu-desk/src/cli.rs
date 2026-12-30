//! What Remu does when it is started with an argument: one small thing, without
//! a window, and then it ends.
//!
//! For its installer and for administrators. Each is something only Remu
//! knows how to do properly, so that the installer does not have to know where
//! the settings are or what a startup entry looks like.
//!
//! | | |
//! |---|---|
//! | `--version` | prints `Remu 0.4.0`. An update checks a new Mac copy with it. |
//! | `--quit` | asks the running copy to quit and waits. Exits with 0 if none was running, 10 once it has quit, 11 if it is still there. |
//! | `--start-at-sign-in on` or `off` | the switch in Settings. |
//! | `--remove-settings` | forgets everything about this user, the desk's ID included. |

use std::ffi::OsString;

use crate::instance::Quit;
use crate::{autostart, instance, mac_setup, removal};

/// `packaging/windows/remu.iss` goes by these two.
const EXIT_QUIT: i32 = 10;
const EXIT_STILL_RUNNING: i32 = 11;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Request {
    Version,
    Quit,
    StartAtSignIn(bool),
    RemoveSettings,
}

/// Anything else is no request: macOS and file managers pass arguments of
/// their own, and Remu opens as it always did.
fn parse(args: impl IntoIterator<Item = OsString>) -> Option<Request> {
    let args: Vec<OsString> = args.into_iter().collect();
    let words: Vec<&str> = args.iter().map(|arg| arg.to_str().unwrap_or("")).collect();
    match words.as_slice() {
        ["--version"] => Some(Request::Version),
        ["--quit"] => Some(Request::Quit),
        ["--start-at-sign-in", "on"] => Some(Request::StartAtSignIn(true)),
        ["--start-at-sign-in", "off"] => Some(Request::StartAtSignIn(false)),
        ["--remove-settings"] => Some(Request::RemoveSettings),
        _ => None,
    }
}

/// Does what the arguments ask for, and returns the exit code. `None` if they
/// ask for nothing and Remu should open.
pub fn run(args: impl IntoIterator<Item = OsString>) -> Option<i32> {
    let done = match parse(args)? {
        Request::Version => {
            println!("Remu {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Request::Quit => {
            return Some(match instance::quit() {
                Quit::NotRunning => 0,
                Quit::Done => EXIT_QUIT,
                Quit::Refused => EXIT_STILL_RUNNING,
            })
        }
        Request::StartAtSignIn(on) => {
            let location = std::env::current_exe()
                .map(|exe| mac_setup::locate(&exe))
                .unwrap_or_default();
            autostart::set(&location, on)
        }
        Request::RemoveSettings => removal::remove_settings(),
    };
    Some(match done {
        Ok(()) => 0,
        Err(why) => {
            eprintln!("{why}");
            1
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asked(args: &[&str]) -> Option<Request> {
        parse(args.iter().map(OsString::from))
    }

    #[test]
    fn each_request_is_understood_as_written() {
        assert_eq!(asked(&["--version"]), Some(Request::Version));
        assert_eq!(asked(&["--quit"]), Some(Request::Quit));
        assert_eq!(
            asked(&["--start-at-sign-in", "on"]),
            Some(Request::StartAtSignIn(true))
        );
        assert_eq!(
            asked(&["--start-at-sign-in", "off"]),
            Some(Request::StartAtSignIn(false))
        );
        assert_eq!(asked(&["--remove-settings"]), Some(Request::RemoveSettings));
    }

    #[test]
    fn anything_else_just_opens_remu() {
        for args in [
            &[][..],
            &["-psn_0_12345"],
            &["file.txt"],
            &["--start-at-sign-in"],
            &["--start-at-sign-in", "maybe"],
            &["--remove-settings", "--quit"],
            &["--VERSION"],
        ] {
            assert_eq!(asked(args), None, "{args:?}");
        }
    }

    #[test]
    fn the_version_is_said_in_the_words_an_update_looks_for() {
        let said = format!("Remu {}", env!("CARGO_PKG_VERSION"));
        let found = said
            .split_whitespace()
            .find_map(remu_update::Version::parse)
            .unwrap();
        assert_eq!(found, crate::updates::current());
    }
}
