//! The Linux form: an XDG desktop entry in `~/.config/autostart`.

use std::path::{Path, PathBuf};

use crate::{State, ID, NAME};

pub fn file(dir: &Path) -> PathBuf {
    dir.join(format!("{ID}.desktop"))
}

pub fn render(arguments: &[String]) -> String {
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name={NAME}\n\
         Comment=Lets this computer be reached when you sign in\n\
         Exec={}\n\
         Icon={ID}\n\
         Terminal=false\n\
         X-GNOME-Autostart-enabled=true\n",
        exec(arguments)
    )
}

/// What an existing entry amounts to for a program started with `arguments`.
///
/// Desktops switch an entry off by editing it rather than deleting it:
/// `Hidden` is the standard's way and the GNOME key is the one its settings
/// have written for years.
pub fn state(text: &str, arguments: &[String]) -> State {
    let value = |key: &str| {
        text.lines()
            .filter_map(|line| line.split_once('='))
            .find(|(k, _)| k.trim() == key)
            .map(|(_, v)| v.trim())
    };
    if value("Hidden") == Some("true") || value("X-GNOME-Autostart-enabled") == Some("false") {
        return State::SwitchedOff;
    }
    match value("Exec") {
        Some(found) if found == exec(arguments) => State::On,
        Some(found) => State::Elsewhere(found.trim_matches('"').to_owned()),
        None => State::Elsewhere("an entry Remu cannot read".to_owned()),
    }
}

/// The `Exec` value. Each argument is quoted, with a backslash before the
/// four characters that stay special inside quotes; then the whole value is
/// escaped again as a string, which doubles every backslash; and `%` is
/// doubled because it introduces a field code.
fn exec(arguments: &[String]) -> String {
    arguments
        .iter()
        .map(|argument| {
            let mut quoted = String::from("\"");
            for c in argument.chars() {
                match c {
                    '"' | '`' | '$' => {
                        quoted.push_str(r"\\");
                        quoted.push(c);
                    }
                    '\\' => quoted.push_str(r"\\\\"),
                    '%' => quoted.push_str("%%"),
                    _ => quoted.push(c),
                }
            }
            quoted.push('"');
            quoted
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(path: &str) -> Vec<String> {
        vec![path.to_owned()]
    }

    #[test]
    fn the_exec_line_quotes_spaces_and_escapes_what_a_desktop_would_act_on() {
        assert_eq!(
            exec(&at("/opt/My Apps/remu.AppImage")),
            r#""/opt/My Apps/remu.AppImage""#
        );
        assert_eq!(exec(&at("/a$b`c\"d")), r#""/a\\$b\\`c\\"d""#);
        assert_eq!(exec(&at(r"/a\b")), r#""/a\\\\b""#);
        assert_eq!(exec(&at("/100%/remu")), r#""/100%%/remu""#);
    }

    #[test]
    fn an_entry_a_desktop_switched_off_is_not_on() {
        let on = render(&at("/opt/remu"));
        assert_eq!(state(&on, &at("/opt/remu")), State::On);
        let gnome = on.replace("enabled=true", "enabled=false");
        assert_eq!(state(&gnome, &at("/opt/remu")), State::SwitchedOff);
        let hidden = format!("{on}Hidden=true\n");
        assert_eq!(state(&hidden, &at("/opt/remu")), State::SwitchedOff);
    }
}
