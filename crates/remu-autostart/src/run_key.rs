//! The Windows form: a value under the user's `Run` key.

use std::io::ErrorKind;

use winreg::enums::{HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE};
use winreg::RegKey;

use crate::{Error, State, NAME};

pub const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
/// Where Task Manager and Settings record which of them are switched off.
pub const APPROVED: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";

/// The longest command the `Run` key starts.
const MAX_COMMAND: usize = 260;

/// The value's text. Quoted, or a path with a space in it is cut at the
/// space and Windows tries `C:\Program`. A Windows path cannot hold a quote.
fn command(arguments: &[String]) -> Result<String, Error> {
    let command = arguments
        .iter()
        .map(|a| format!("\"{a}\""))
        .collect::<Vec<_>>()
        .join(" ");
    if command.encode_utf16().count() > MAX_COMMAND {
        return Err(Error::TooLong);
    }
    Ok(command)
}

pub fn state(run: &str, approved: &str, arguments: &[String]) -> Result<State, Error> {
    let user = RegKey::predef(HKEY_CURRENT_USER);
    let found = missing_is_none(
        user.open_subkey(run)
            .and_then(|key| key.get_value::<String, _>(NAME)),
    )?;
    let Some(found) = found else {
        return Ok(State::Off);
    };
    let switch = missing_is_none(
        user.open_subkey(approved)
            .and_then(|key| key.get_raw_value(NAME)),
    )?;
    // The first byte is even while it is on and odd once it is switched off;
    // no value at all means nobody has touched the switch.
    if switch.is_some_and(|value| value.bytes.first().is_some_and(|b| b & 1 == 1)) {
        return Ok(State::SwitchedOff);
    }
    if command(arguments).is_ok_and(|ours| ours.eq_ignore_ascii_case(&found)) {
        return Ok(State::On);
    }
    Ok(State::Elsewhere(found.trim_matches('"').to_owned()))
}

pub fn enable(run: &str, approved: &str, arguments: &[String]) -> Result<(), Error> {
    let command = command(arguments)?;
    let user = RegKey::predef(HKEY_CURRENT_USER);
    let (key, _) = user.create_subkey_with_flags(run, KEY_READ | KEY_SET_VALUE)?;
    key.set_value(NAME, &command)?;
    // Someone who ticks the box in Remu means it to start, so a switch left
    // off in Task Manager goes back to on.
    delete(approved)
}

pub fn disable(run: &str, approved: &str) -> Result<(), Error> {
    delete(run)?;
    delete(approved)
}

fn delete(key: &str) -> Result<(), Error> {
    missing_is_none(
        RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey_with_flags(key, KEY_SET_VALUE)
            .and_then(|key| key.delete_value(NAME)),
    )?;
    Ok(())
}

fn missing_is_none<T>(result: std::io::Result<T>) -> Result<Option<T>, Error> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{LoginItem, Place, Program};
    use winreg::enums::RegType;
    use winreg::RegValue;

    /// Keys of the test's own under HKCU, removed when it ends.
    struct Scratch(String);

    impl Scratch {
        fn new(name: &str) -> Self {
            Self(format!(r"Software\Remu-test-{}-{name}", std::process::id()))
        }

        fn item(&self, exe: &str) -> LoginItem {
            LoginItem::new(
                Place::RunKey {
                    run: format!(r"{}\Run", self.0),
                    approved: format!(r"{}\Approved", self.0),
                },
                Program::Executable(exe.into()),
            )
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = RegKey::predef(HKEY_CURRENT_USER).delete_subkey_all(&self.0);
        }
    }

    const EXE: &str = r"C:\Program Files\Remu 2\remu.exe";

    #[test]
    fn a_path_with_spaces_is_quoted_and_read_back_as_on() {
        let scratch = Scratch::new("spaces");
        let item = scratch.item(EXE);
        assert_eq!(item.state().unwrap(), State::Off);
        item.enable().unwrap();
        assert_eq!(item.state().unwrap(), State::On);
        let written: String = RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey(format!(r"{}\Run", scratch.0))
            .unwrap()
            .get_value(NAME)
            .unwrap();
        assert_eq!(written, format!("\"{EXE}\""));
        assert!(matches!(
            scratch.item(r"D:\remu.exe").state().unwrap(),
            State::Elsewhere(what) if what == EXE
        ));
        item.disable().unwrap();
        assert_eq!(item.state().unwrap(), State::Off);
        item.disable().unwrap();
    }

    #[test]
    fn a_program_switched_off_in_task_manager_is_not_on_until_ticked_again() {
        let scratch = Scratch::new("switched-off");
        let item = scratch.item(EXE);
        item.enable().unwrap();
        let (approved, _) = RegKey::predef(HKEY_CURRENT_USER)
            .create_subkey(format!(r"{}\Approved", scratch.0))
            .unwrap();
        let switch = |first: u8| RegValue {
            bytes: [first, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0].to_vec(),
            vtype: RegType::REG_BINARY,
        };
        approved.set_raw_value(NAME, &switch(3)).unwrap();
        assert_eq!(item.state().unwrap(), State::SwitchedOff);
        approved.set_raw_value(NAME, &switch(2)).unwrap();
        assert_eq!(item.state().unwrap(), State::On);
        approved.set_raw_value(NAME, &switch(3)).unwrap();
        item.enable().unwrap();
        assert_eq!(item.state().unwrap(), State::On);
    }

    #[test]
    fn a_path_windows_would_not_start_is_refused() {
        let scratch = Scratch::new("long");
        let item = scratch.item(&format!(r"C:\{}\remu.exe", "a".repeat(300)));
        assert!(matches!(item.enable(), Err(Error::TooLong)));
        assert_eq!(item.state().unwrap(), State::Off);
    }
}
