//! What this desk is called when its user has not said.
//!
//! The computer already has a name, which is what whoever is asked to let it
//! in is most likely to recognise, and what makes a list of twenty desks
//! readable without anybody typing twenty names.

use remu_proto::name::{one_line, MAX_NAME_CHARS};
use remu_proto::Settings;

/// The computer's own name, as its system shows it.
pub fn of_this_computer() -> Option<String> {
    read().as_deref().and_then(tidy)
}

/// Without the `.local` a Mac or a Linux machine adds to be found on its
/// network, which says nothing about which computer it is.
fn tidy(raw: &str) -> Option<String> {
    let name = one_line(raw, MAX_NAME_CHARS);
    let name = name.strip_suffix(".local").unwrap_or(&name);
    let nameless = name.is_empty() || name.eq_ignore_ascii_case("localhost");
    (!nameless).then(|| name.to_owned())
}

#[cfg(target_os = "macos")]
fn read() -> Option<String> {
    // By full path, so nothing earlier in the search order runs instead.
    let output = std::process::Command::new("/usr/sbin/scutil")
        .args(["--get", "ComputerName"])
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(target_os = "windows")]
fn read() -> Option<String> {
    std::env::var("COMPUTERNAME").ok()
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn read() -> Option<String> {
    let pretty = std::fs::read_to_string("/etc/machine-info")
        .ok()
        .and_then(|text| pretty_hostname(&text));
    pretty.or_else(|| std::fs::read_to_string("/etc/hostname").ok())
}

/// The name a Linux user typed, spaces and all, if they typed one.
#[cfg(any(test, not(any(target_os = "macos", target_os = "windows"))))]
fn pretty_hostname(machine_info: &str) -> Option<String> {
    machine_info.lines().find_map(|line| {
        let value = line.trim().strip_prefix("PRETTY_HOSTNAME=")?;
        let value = value.trim_matches(['"', '\'']);
        (!value.is_empty()).then(|| value.to_owned())
    })
}

/// `settings` as the engine is given them: with the computer's name where the
/// user chose none, so the relay and the other desk are always told one.
pub fn named(mut settings: Settings, computer: Option<&str>) -> Settings {
    let chosen = one_line(&settings.alias, MAX_NAME_CHARS);
    settings.alias = if chosen.is_empty() {
        computer.unwrap_or_default().to_owned()
    } else {
        chosen
    };
    settings
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_the_user_chose_wins_over_the_computers() {
        let settings = |alias: &str| Settings {
            alias: alias.into(),
            ..Settings::default()
        };
        assert_eq!(
            named(settings(" IT-1.OFFICE "), Some("WIN-7F3K")).alias,
            "IT-1.OFFICE"
        );
        assert_eq!(named(settings("  "), Some("WIN-7F3K")).alias, "WIN-7F3K");
        assert_eq!(named(settings(""), None).alias, "");
    }

    #[test]
    fn a_name_loses_what_only_its_network_needs() {
        assert_eq!(tidy("front-desk.local\n").as_deref(), Some("front-desk"));
        assert_eq!(tidy("Ahmed's Mac\n").as_deref(), Some("Ahmed's Mac"));
        assert_eq!(tidy("localhost"), None);
        assert_eq!(tidy(" \n"), None);
    }

    #[test]
    fn a_linux_machines_pretty_name_is_read_when_there_is_one() {
        let text = "ICON_NAME=computer\nPRETTY_HOSTNAME=\"Lab machine 2\"\n";
        assert_eq!(pretty_hostname(text).as_deref(), Some("Lab machine 2"));
        assert_eq!(pretty_hostname("PRETTY_HOSTNAME=\n"), None);
        assert_eq!(pretty_hostname(""), None);
    }
}
