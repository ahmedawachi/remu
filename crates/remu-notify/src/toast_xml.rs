//! What a Windows toast is written in.

use super::Note;

/// The toast for `note`. `icon` is a [`file_address`].
pub fn toast(note: &Note, icon: Option<&str>) -> String {
    let icon = icon.map_or_else(String::new, |src| {
        format!(
            r#"<image placement="appLogoOverride" src="{}"/>"#,
            escaped(src)
        )
    });
    let audio = if note.sound {
        r#"<audio src="ms-winsoundevent:Notification.IM"/>"#
    } else {
        r#"<audio silent="true"/>"#
    };
    format!(
        r#"<toast launch="{}"><visual><binding template="ToastGeneric"><text>{}</text><text>{}</text>{icon}</binding></visual>{audio}</toast>"#,
        escaped(note.tag),
        escaped(&note.title),
        escaped(&note.body),
    )
}

/// The address of the file at `path`, which on Windows may hold what an address
/// may not.
pub fn file_address(path: &str) -> String {
    let mut address = String::from("file:///");
    for c in path.chars() {
        match c {
            '\\' => address.push('/'),
            '%' => address.push_str("%25"),
            ' ' => address.push_str("%20"),
            '#' => address.push_str("%23"),
            '?' => address.push_str("%3F"),
            _ => address.push(c),
        }
    }
    address
}

/// `text` as it may stand in an element or an attribute. Another desk wrote
/// some of it, and one character XML does not allow makes Windows refuse the
/// whole toast.
fn escaped(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\t' | '\n' | '\r' => out.push(c),
            '\u{0}'..='\u{1F}' | '\u{FFFE}' | '\u{FFFF}' => {}
            _ => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(title: &str, body: &str) -> Note {
        Note {
            tag: "chat",
            title: title.into(),
            body: body.into(),
            sound: false,
        }
    }

    #[test]
    fn a_message_cannot_write_its_own_toast() {
        let xml = toast(
            &note(
                "</text><image src=\"http://192.0.2.1/x\"/>",
                "a & b\u{0}\u{8}\u{FFFF} 'c'",
            ),
            None,
        );
        assert!(!xml.contains("<image"), "{xml}");
        assert!(xml.contains("&lt;/text&gt;&lt;image src=&quot;"), "{xml}");
        assert!(
            xml.contains("<text>a &amp; b &apos;c&apos;</text>"),
            "{xml}"
        );
        assert_eq!(xml.matches("<text>").count(), 2);
    }

    #[test]
    fn a_path_becomes_an_address_whatever_its_folders_are_called() {
        assert_eq!(
            file_address(r"C:\Users\Ana M\100% #1\remu-icon.png"),
            "file:///C:/Users/Ana%20M/100%25%20%231/remu-icon.png"
        );
    }

    #[test]
    fn a_toast_is_silent_unless_a_sound_was_asked_for() {
        assert!(toast(&note("a", "b"), None).contains(r#"<audio silent="true"/>"#));
        let loud = Note {
            sound: true,
            ..note("a", "b")
        };
        let xml = toast(&loud, Some(r"file:///C:/Users/O'Neil/remu.png"));
        assert!(!xml.contains("silent"));
        assert!(xml.contains("O&apos;Neil/remu.png"), "{xml}");
    }
}
