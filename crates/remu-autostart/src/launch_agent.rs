//! The macOS form: a property list in `~/Library/LaunchAgents`.

use std::path::{Path, PathBuf};

use crate::{State, ID};

pub fn file(dir: &Path) -> PathBuf {
    dir.join(format!("{ID}.plist"))
}

/// The agent's property list.
///
/// `RunAtLoad` without `KeepAlive`: it starts once per sign-in and stays
/// closed when its user quits it. `Aqua` keeps it out of sessions with no
/// screen, such as ssh. `AssociatedBundleIdentifiers` is what makes System
/// Settings list it as Remu rather than under the program that opens it.
pub fn render(arguments: &[String]) -> String {
    let arguments: String = arguments
        .iter()
        .map(|a| format!("\t\t<string>{}</string>\n", escape(a)))
        .collect();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Label</key>
	<string>{ID}</string>
	<key>ProgramArguments</key>
	<array>
{arguments}	</array>
	<key>RunAtLoad</key>
	<true/>
	<key>LimitLoadToSessionType</key>
	<string>Aqua</string>
	<key>ProcessType</key>
	<string>Interactive</string>
	<key>AssociatedBundleIdentifiers</key>
	<string>{ID}</string>
</dict>
</plist>
"#
    )
}

/// What an existing property list amounts to for a program started with
/// `arguments`.
pub fn state(text: &str, arguments: &[String]) -> State {
    let compact: String = text.split_whitespace().collect();
    if compact.contains("<key>Disabled</key><true/>") {
        return State::SwitchedOff;
    }
    match program_arguments(text) {
        // Without RunAtLoad it is loaded and never started.
        Some(found) if found == arguments && compact.contains("<key>RunAtLoad</key><true/>") => {
            State::On
        }
        Some(found) => State::Elsewhere(found.join(" ")),
        None => State::Elsewhere("an entry Remu cannot read".to_owned()),
    }
}

/// The strings of the `ProgramArguments` array. Enough of a reader for the
/// file [`render`] writes; anything it cannot follow is `None`.
fn program_arguments(text: &str) -> Option<Vec<String>> {
    let (_, rest) = text.split_once("<key>ProgramArguments</key>")?;
    let (array, _) = rest
        .trim_start()
        .strip_prefix("<array>")?
        .split_once("</array>")?;
    let mut found = Vec::new();
    let mut rest = array;
    while let Some((_, after)) = rest.split_once("<string>") {
        let (value, after) = after.split_once("</string>")?;
        found.push(unescape(value));
        rest = after;
    }
    Some(found)
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn unescape(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arguments() -> Vec<String> {
        vec![
            "/usr/bin/open".into(),
            "/Users/ana maria/A & B <1>/Remu.app".into(),
        ]
    }

    #[test]
    fn a_path_with_spaces_and_markup_is_one_argument() {
        let text = render(&arguments());
        assert!(text.contains("<string>/Users/ana maria/A &amp; B &lt;1&gt;/Remu.app</string>"));
        assert_eq!(program_arguments(&text), Some(arguments()));
    }

    #[test]
    fn an_agent_marked_disabled_or_not_run_at_load_is_not_on() {
        let on = render(&arguments());
        assert_eq!(state(&on, &arguments()), State::On);
        let disabled = on.replace(
            "<key>RunAtLoad</key>",
            "<key>Disabled</key>\n<true/>\n<key>RunAtLoad</key>",
        );
        assert_eq!(state(&disabled, &arguments()), State::SwitchedOff);
        let idle = on.replace("RunAtLoad", "SomethingElse");
        assert!(matches!(state(&idle, &arguments()), State::Elsewhere(_)));
        assert!(matches!(
            state("bplist00", &arguments()),
            State::Elsewhere(_)
        ));
    }

    /// The real parser agrees that it is a property list, spaces and all.
    #[cfg(target_os = "macos")]
    #[test]
    fn macos_reads_the_agent_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = file(dir.path());
        std::fs::write(&path, render(&arguments())).unwrap();
        let read = std::process::Command::new("/usr/bin/plutil")
            .args(["-extract", "ProgramArguments.1", "raw", "-o", "-"])
            .arg(&path)
            .output()
            .unwrap();
        assert!(read.status.success(), "{read:?}");
        assert_eq!(
            String::from_utf8(read.stdout).unwrap().trim_end(),
            arguments()[1]
        );
    }
}
