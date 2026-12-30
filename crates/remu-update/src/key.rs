//! The keys a release manifest may be signed with.

/// The public half of the key Remu's own releases are signed with. The
/// private half is on no server and in no repository.
const REMU: &str = "af6462741660f84ed290da0a0dca7aef4d3619db8cdaeff688e98482b674a7bd";

/// The keys this build was given, 64 lowercase hex characters each.
///
/// `REMU_UPDATE_KEY` in the environment of the build replaces Remu's own, for
/// a fork that publishes its releases itself: one key, or several with commas
/// between them so that a key can be replaced (ship a release that knows the
/// old and the new one, sign with the new one from the next release on). Set
/// to nothing it builds a Remu without a key, which says that there is a newer
/// version and offers the download page, and never installs anything.
const BUILT_IN: &str = match option_env!("REMU_UPDATE_KEY") {
    Some(keys) => keys,
    None => REMU,
};

// A slip in that variable would make a build that refuses every update and
// says nothing about it until the next release.
const _: () = assert!(
    is_key_list(BUILT_IN),
    "REMU_UPDATE_KEY must be empty, or keys of 64 lowercase hex characters with commas between"
);

/// Those keys, one by one.
pub fn keys() -> Vec<&'static str> {
    BUILT_IN.split(',').filter(|key| !key.is_empty()).collect()
}

const fn is_key_list(list: &str) -> bool {
    let bytes = list.as_bytes();
    if bytes.is_empty() {
        return true;
    }
    if !(bytes.len() + 1).is_multiple_of(65) {
        return false;
    }
    let mut i = 0;
    while i < bytes.len() {
        let right = if i % 65 == 64 {
            bytes[i] == b','
        } else {
            matches!(bytes[i], b'0'..=b'9' | b'a'..=b'f')
        };
        if !right {
            return false;
        }
        i += 1;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_key_built_in_is_one_that_can_be_used() {
        for key in keys() {
            assert!(crate::manifest::is_key(key), "{key}");
        }
        assert!(crate::manifest::is_key(REMU));
    }

    #[test]
    fn a_build_takes_no_key_one_key_or_several_and_nothing_else() {
        let other = "0".repeat(64);
        for good in ["", REMU, &format!("{REMU},{other}")] {
            assert!(is_key_list(good), "{good}");
        }
        for bad in [
            ",",
            "none",
            &REMU[1..],
            &REMU.to_uppercase(),
            &format!("{REMU},"),
            &format!("{REMU} {other}"),
            &format!("{REMU}{other}"),
        ] {
            assert!(!is_key_list(bad), "{bad}");
        }
    }
}
