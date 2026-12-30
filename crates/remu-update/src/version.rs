//! Version numbers, compared as numbers.

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// `major.minor.patch`, and whether it is a build from before that release.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Version {
    numbers: [u32; 3],
    /// After the numbers, so `0.4.0-rc.1` sorts below `0.4.0`. What follows
    /// the dash is not kept: Remu never offers one such build over another.
    released: bool,
}

impl Version {
    pub const fn new(major: u32, minor: u32, patch: u32) -> Self {
        Self {
            numbers: [major, minor, patch],
            released: true,
        }
    }

    /// Reads `0.4.0` or `0.4.0-anything`. `None` for any other shape, a sign
    /// or a leading zero included, so that one version has one spelling.
    pub fn parse(text: &str) -> Option<Self> {
        let (numbers, released) = match text.split_once('-') {
            Some((numbers, rest)) if !rest.is_empty() => (numbers, false),
            Some(_) => return None,
            None => (text, true),
        };
        let mut parts = numbers.split('.').map(|part| {
            let digits = !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
            let padded = part.len() > 1 && part.starts_with('0');
            (digits && !padded).then(|| part.parse().ok()).flatten()
        });
        let numbers = [parts.next()??, parts.next()??, parts.next()??];
        parts.next().is_none().then_some(Self { numbers, released })
    }

    /// Whether this is a finished release and not a build from before one.
    pub fn is_release(&self) -> bool {
        self.released
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [major, minor, patch] = self.numbers;
        write!(f, "{major}.{minor}.{patch}")?;
        if !self.released {
            f.write_str("-pre")?;
        }
        Ok(())
    }
}

impl Serialize for Version {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Version {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let text = String::deserialize(d)?;
        Self::parse(&text).ok_or_else(|| serde::de::Error::custom("a version looks like 1.2.3"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    #[test]
    fn versions_are_compared_as_numbers_and_not_as_text() {
        assert!(v("0.10.0") > v("0.9.9"));
        assert!(v("1.0.0") > v("0.99.99"));
        assert!(v("0.3.1") > v("0.3.0"));
        assert_eq!(v("0.3.0"), Version::new(0, 3, 0));
    }

    #[test]
    fn a_build_from_before_a_release_is_older_than_the_release() {
        assert!(v("0.4.0-rc.1") < v("0.4.0"));
        assert!(v("0.4.0-rc.1") > v("0.3.9"));
        assert!(!v("0.4.0-dev.1a2b3c4").is_release());
    }

    #[test]
    fn anything_that_is_not_three_plain_numbers_is_refused() {
        for bad in [
            "",
            "1",
            "1.2",
            "1.2.3.4",
            "1.2.x",
            "v1.2.3",
            " 1.2.3",
            "1.2.3 ",
            "+1.2.3",
            "-1.2.3",
            "01.2.3",
            "1.2.3-",
            "1..3",
            "4294967296.0.0",
            "1.2.3\n",
        ] {
            assert_eq!(Version::parse(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn a_version_survives_being_written_down() {
        for text in ["0.3.0", "12.0.7"] {
            let json = serde_json::to_string(&v(text)).unwrap();
            assert_eq!(json, format!("\"{text}\""));
            assert_eq!(serde_json::from_str::<Version>(&json).unwrap(), v(text));
        }
        let pre: Version =
            serde_json::from_str(&serde_json::to_string(&v("0.4.0-rc.1")).unwrap()).unwrap();
        assert_eq!(pre, v("0.4.0-rc.1"));
    }
}
