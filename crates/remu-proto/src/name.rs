//! What a desk calls itself.
//!
//! The name is a claim: whoever sets it up types it, and it is shown on
//! somebody else's screen. So a peer's is cut down to a short line of visible
//! text before anything draws it, and one that could be taken for a desk's ID
//! is dropped, because the ID is what a person checks to know who is calling.

/// Longest name kept, in characters. The relay's own limit is the same.
pub const MAX_NAME_CHARS: usize = 64;

/// Bidirectional-text controls. Not `char::is_control`, which covers category
/// Cc only, and able to make a line read as something it is not.
pub(crate) const BIDI_CONTROLS: &[char] = &[
    '\u{061C}', '\u{200E}', '\u{200F}', '\u{202A}', '\u{202B}', '\u{202C}', '\u{202D}', '\u{202E}',
    '\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}',
];

/// Characters that take part in no script and draw nothing, so a name made of
/// them looks like no name at all. The joiners U+200C and U+200D stay: Persian
/// spelling and joined emoji need them.
fn draws_nothing(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{034F}'
            | '\u{115F}'
            | '\u{1160}'
            | '\u{17B4}'
            | '\u{17B5}'
            | '\u{180B}'..='\u{180F}'
            | '\u{200B}'
            | '\u{2060}'..='\u{2065}'
            | '\u{206A}'..='\u{206F}'
            | '\u{2800}'
            | '\u{3164}'
            | '\u{FEFF}'
            | '\u{FFA0}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{E0000}'..='\u{E0FFF}'
    )
}

/// `raw` as one line of visible text of at most `max` characters: line breaks
/// and runs of spaces become one space, and what draws nothing or turns the
/// line around is gone.
pub fn one_line(raw: &str, max: usize) -> String {
    let mut line = String::new();
    let mut kept = 0;
    let mut space = false;
    for c in raw.chars() {
        if c.is_whitespace() || c.is_control() {
            space = kept > 0;
            continue;
        }
        if BIDI_CONTROLS.contains(&c) || draws_nothing(c) {
            continue;
        }
        let room = kept + usize::from(space) + 1;
        if room > max {
            break;
        }
        if std::mem::take(&mut space) {
            line.push(' ');
            kept += 1;
        }
        line.push(c);
        kept += 1;
    }
    line
}

/// Whether a name could be read as a desk's ID: digits, enough for one, and no
/// letter to say otherwise.
pub fn reads_as_an_id(name: &str) -> bool {
    name.chars().filter(|c| c.is_numeric()).count() >= 9 && !name.chars().any(char::is_alphabetic)
}

/// A name another desk gave itself, as it may be shown, or `None` if nothing
/// of it is worth showing.
pub fn claimed_name(raw: &str) -> Option<String> {
    let name = one_line(raw, MAX_NAME_CHARS);
    (!name.is_empty() && !reads_as_an_id(&name)).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinary_names_are_left_alone() {
        for name in [
            "IT-1.OFFICE",
            "Ahmed's MacBook Pro",
            "مكتب أحمد",
            "می\u{200C}خواهم",
            "Lab \u{1F469}\u{200D}\u{1F52C}",
            "PC 2024-12-30-01",
            "7",
        ] {
            assert_eq!(claimed_name(name).as_deref(), Some(name));
        }
    }

    #[test]
    fn a_name_is_one_line_with_single_spaces() {
        assert_eq!(
            claimed_name("  Front\r\n\tdesk \u{7}  PC\u{0} ").as_deref(),
            Some("Front desk PC")
        );
    }

    #[test]
    fn a_name_that_turns_the_line_around_is_straightened() {
        assert_eq!(
            claimed_name("PC \u{202E}321 654\u{2066}!").as_deref(),
            Some("PC 321 654!")
        );
    }

    #[test]
    fn a_name_that_draws_nothing_is_no_name() {
        for blank in [
            "",
            "   ",
            "\u{200B}\u{2060}\u{FEFF}",
            "\u{3164}\u{2800}",
            "\u{E0041}\u{E0042}",
            "\n\t\u{0}",
        ] {
            assert_eq!(claimed_name(blank), None, "{blank:?}");
        }
    }

    #[test]
    fn a_name_that_reads_as_an_id_is_not_shown_as_one() {
        for number in [
            "987 654 321",
            "987654321",
            "987-654-321",
            "(987) 654.321 ",
            "\u{0669}\u{0668}\u{0667} \u{0666}\u{0665}\u{0664} \u{0663}\u{0662}\u{0661}",
        ] {
            assert_eq!(claimed_name(number), None, "{number:?}");
        }
    }

    #[test]
    fn a_long_name_is_cut_by_characters_and_stays_whole_text() {
        let long = claimed_name(&"\u{1F642} ".repeat(5_000)).expect("a name");
        assert!(long.chars().count() <= MAX_NAME_CHARS);
        assert!(!long.ends_with(' '));
        assert_eq!(one_line("abcdef", 3), "abc");
        assert_eq!(one_line("ab cdef", 3), "ab");
    }
}
