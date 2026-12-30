//! The file that says what the current release is.
//!
//! It is one JSON object so that the notice and its signature can never be
//! from two different releases, which two files on a web server can. The
//! release itself is a JSON text inside it, and the signature is over exactly
//! those characters: nothing has to agree on how JSON is spelled twice.
//!
//! ```json
//! { "remuUpdate": 1, "release": "{\"version\":\"0.4.0\",…}", "signature": "…" }
//! ```

use std::collections::BTreeMap;

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};

use crate::version::Version;

/// Nothing near this size is ever published. What arrives is read into memory
/// before it can be checked.
pub const MAX_MANIFEST_BYTES: u64 = 64 * 1024;

/// The largest file a manifest may name. Several times what Remu is.
pub const MAX_FILE_BYTES: u64 = 512 * 1024 * 1024;

/// The keys of [`Release::files`].
pub const MACOS: &str = "macos";
pub const WINDOWS: &str = "windows";

const FORMAT: u32 = 1;
/// Opens what is signed, as every signature in Remu says what it is for. The
/// zero byte ends the label, so no label can be a prefix of another.
const LABEL: &[u8] = b"remu/update/v1\0";

const MAX_NOTES: usize = 8;
const MAX_NOTE_CHARS: usize = 240;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ManifestError {
    #[error("the update notice cannot be read: {0}")]
    Unreadable(String),
    #[error("the update notice is in a format this version does not know")]
    UnknownFormat,
    #[error("the update notice is not signed")]
    NotSigned,
    #[error("the update notice is not signed by Remu's own key")]
    BadSignature,
    #[error("the update notice names something Remu will not use: {0}")]
    Refused(String),
}

/// One downloadable file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseFile {
    pub name: String,
    pub size: u64,
    /// 64 lowercase hex characters.
    pub sha256: String,
}

/// A release, as its signature covers it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Release {
    pub version: Version,
    /// The directory under `download/` its files are in.
    pub folder: String,
    /// What is new, a line each.
    #[serde(default)]
    pub notes: Vec<String>,
    /// By system. A key this version does not know is somebody else's file.
    pub files: BTreeMap<String, ReleaseFile>,
}

impl Release {
    /// The address of the file for `system`, and the file.
    pub fn file(&self, site: &str, system: &str) -> Option<(String, &ReleaseFile)> {
        let file = self.files.get(system)?;
        let url = format!("{site}/download/{}/{}", self.folder, file.name);
        Some((url, file))
    }

    /// Checked although it is signed: these become a web address, a file name
    /// and lines on the screen, and a slip in the release script must not
    /// become a path outside the folder.
    fn check(&self) -> Result<(), ManifestError> {
        let refuse = |what: &str| Err(ManifestError::Refused(what.to_owned()));
        if !self.version.is_release() {
            return refuse("a version that is not a release");
        }
        if !is_plain_name(&self.folder) {
            return refuse("a folder name");
        }
        for file in self.files.values() {
            if !is_plain_name(&file.name) {
                return refuse("a file name");
            }
            if file.size == 0 || file.size > MAX_FILE_BYTES {
                return refuse("a file size");
            }
            if !is_lower_hex(&file.sha256, 64) {
                return refuse("a checksum");
            }
        }
        if self.notes.len() > MAX_NOTES {
            return refuse("a list of what is new that is too long");
        }
        let fits = |note: &String| {
            !note.trim().is_empty()
                && note.chars().count() <= MAX_NOTE_CHARS
                && !note.chars().any(char::is_control)
        };
        if !self.notes.iter().all(fits) {
            return refuse("a line about what is new");
        }
        Ok(())
    }
}

/// What a manifest is worth.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    /// Signed by a key this build knows: all of it can be believed.
    Signed(Release),
    /// This build knows no key. Only the version is handed on, so that nothing
    /// else in the file can be shown or downloaded by mistake.
    Unchecked(Version),
}

impl Found {
    pub fn version(&self) -> Version {
        match self {
            Found::Signed(release) => release.version,
            Found::Unchecked(version) => *version,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Envelope {
    #[serde(rename = "remuUpdate")]
    format: u32,
    release: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    signature: Option<String>,
}

fn unreadable(err: serde_json::Error) -> ManifestError {
    ManifestError::Unreadable(err.to_string())
}

/// Reads a manifest, believing only what `keys` signed.
pub fn read(bytes: &[u8], keys: &[&str]) -> Result<Found, ManifestError> {
    if bytes.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(ManifestError::Unreadable("it is too large".to_owned()));
    }
    let envelope: Envelope = serde_json::from_slice(bytes).map_err(unreadable)?;
    if envelope.format != FORMAT {
        return Err(ManifestError::UnknownFormat);
    }
    if keys.is_empty() {
        let release: Release = serde_json::from_str(&envelope.release).map_err(unreadable)?;
        release.check()?;
        return Ok(Found::Unchecked(release.version));
    }
    let signature = envelope.signature.ok_or(ManifestError::NotSigned)?;
    // Before the text is parsed: what no key vouches for gets no further.
    if !keys
        .iter()
        .any(|key| verifies(key, &envelope.release, &signature))
    {
        return Err(ManifestError::BadSignature);
    }
    let release: Release = serde_json::from_str(&envelope.release).map_err(unreadable)?;
    release.check()?;
    Ok(Found::Signed(release))
}

/// Writes a manifest, signed if there is a key. Refuses one that [`read`]
/// would refuse.
pub fn write(release: &Release, key: Option<&SigningKey>) -> Result<String, ManifestError> {
    release.check()?;
    let release = serde_json::to_string(release).map_err(unreadable)?;
    let signature = key.map(|key| hex::encode(key.sign(&message(&release)).to_bytes()));
    let envelope = Envelope {
        format: FORMAT,
        release,
        signature,
    };
    let mut text = serde_json::to_string_pretty(&envelope).map_err(unreadable)?;
    text.push('\n');
    Ok(text)
}

/// Whether `text` is a public key as [`crate::key::keys`] spells them.
pub fn is_key(text: &str) -> bool {
    public_key(text).is_some()
}

fn message(release: &str) -> Vec<u8> {
    [LABEL, release.as_bytes()].concat()
}

fn public_key(text: &str) -> Option<VerifyingKey> {
    if !is_lower_hex(text, 64) {
        return None;
    }
    let mut bytes = [0; 32];
    hex::decode_to_slice(text, &mut bytes).ok()?;
    VerifyingKey::from_bytes(&bytes).ok()
}

/// Strict, so that a key of small order, for which one signature fits many
/// texts, is refused.
fn verifies(key: &str, release: &str, signature: &str) -> bool {
    let (Some(key), true) = (public_key(key), is_lower_hex(signature, 128)) else {
        return false;
    };
    let mut bytes = [0; 64];
    if hex::decode_to_slice(signature, &mut bytes).is_err() {
        return false;
    }
    key.verify_strict(&message(release), &Signature::from_bytes(&bytes))
        .is_ok()
}

fn is_lower_hex(text: &str, len: usize) -> bool {
    text.len() == len
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// A name that means the same in a web address and on every file system.
fn is_plain_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 120
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && !name.ends_with('.')
        && !name.contains("..")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-_+".contains(&b))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::RngCore;

    fn new_key() -> (SigningKey, String) {
        let mut seed = [0; 32];
        rand::rngs::OsRng.fill_bytes(&mut seed);
        let key = SigningKey::from_bytes(&seed);
        let public = hex::encode(key.verifying_key().to_bytes());
        (key, public)
    }

    fn release() -> Release {
        let file = |name: &str| ReleaseFile {
            name: name.to_owned(),
            size: 21_702_714,
            sha256: "ab".repeat(32),
        };
        Release {
            version: Version::new(0, 4, 0),
            folder: "0.4.0-dev.1a2b3c4".to_owned(),
            notes: vec!["Sound from the other desk".to_owned()],
            files: [
                (MACOS.to_owned(), file("Remu-0.4.0-macos-universal.dmg")),
                (WINDOWS.to_owned(), file("Remu-Setup-0.4.0.exe")),
            ]
            .into(),
        }
    }

    #[test]
    fn a_signed_manifest_is_read_back_whole() {
        let (key, public) = new_key();
        let text = write(&release(), Some(&key)).unwrap();
        let found = read(text.as_bytes(), &[&public]).unwrap();
        assert_eq!(found, Found::Signed(release()));
        let (url, file) = release()
            .file("https://example.org", WINDOWS)
            .map(|(url, file)| (url, file.size))
            .unwrap();
        assert_eq!(
            url,
            "https://example.org/download/0.4.0-dev.1a2b3c4/Remu-Setup-0.4.0.exe"
        );
        assert_eq!(file, 21_702_714);
    }

    #[test]
    fn a_manifest_signed_by_someone_else_is_refused() {
        let (key, _) = new_key();
        let (_, ours) = new_key();
        let text = write(&release(), Some(&key)).unwrap();
        assert_eq!(
            read(text.as_bytes(), &[&ours]),
            Err(ManifestError::BadSignature)
        );
    }

    #[test]
    fn changing_anything_under_the_signature_is_noticed() {
        let (key, public) = new_key();
        let text = write(&release(), Some(&key)).unwrap();
        for (from, to) in [
            ("0.4.0-macos", "0.4.1-macos"),
            ("abab", "abaa"),
            ("21702714", "21702715"),
            ("Sound", "sound"),
        ] {
            let changed = text.replacen(from, to, 1);
            assert_ne!(changed, text, "{from}");
            assert_eq!(
                read(changed.as_bytes(), &[&public]),
                Err(ManifestError::BadSignature),
                "{from}"
            );
        }
    }

    #[test]
    fn a_signature_for_something_else_is_no_signature_for_a_release() {
        let (key, public) = new_key();
        let text = serde_json::to_string(&release()).unwrap();
        // The same words without the label that says what they are.
        let bare = hex::encode(key.sign(text.as_bytes()).to_bytes());
        assert!(!verifies(&public, &text, &bare));
    }

    #[test]
    fn a_build_with_a_key_does_not_believe_an_unsigned_manifest() {
        let (_, public) = new_key();
        let text = write(&release(), None).unwrap();
        assert_eq!(
            read(text.as_bytes(), &[&public]),
            Err(ManifestError::NotSigned)
        );
    }

    #[test]
    fn a_build_without_a_key_learns_the_version_and_nothing_else() {
        let (key, _) = new_key();
        for signed in [None, Some(&key)] {
            let text = write(&release(), signed).unwrap();
            assert_eq!(
                read(text.as_bytes(), &[]).unwrap(),
                Found::Unchecked(Version::new(0, 4, 0))
            );
        }
    }

    #[test]
    fn either_of_two_keys_will_do_while_one_replaces_the_other() {
        let (old, old_public) = new_key();
        let (new, new_public) = new_key();
        for key in [&old, &new] {
            let text = write(&release(), Some(key)).unwrap();
            assert!(read(text.as_bytes(), &[&old_public, &new_public]).is_ok());
        }
    }

    #[test]
    fn names_that_would_leave_the_folder_are_refused_even_when_signed() {
        for bad in [
            "",
            "..",
            "../x.exe",
            "a/b.exe",
            r"a\b.exe",
            "x..exe",
            ".hidden",
            "-rf",
            "a b.exe",
            "a?b",
            "a%2fb",
            "remu.exe.",
            "nul:",
        ] {
            let mut in_file = release();
            in_file.files.get_mut(WINDOWS).unwrap().name = bad.to_owned();
            let mut in_folder = release();
            in_folder.folder = bad.to_owned();
            for bad_release in [in_file, in_folder] {
                assert!(
                    matches!(write(&bad_release, None), Err(ManifestError::Refused(_))),
                    "{bad:?}"
                );
            }
        }
    }

    #[test]
    fn a_signed_manifest_that_cannot_be_used_is_still_refused_by_the_reader() {
        // Signed by a script that did not go through `write`.
        let (key, public) = new_key();
        let sound = serde_json::to_string(&release()).unwrap();
        for (from, to) in [
            ("Remu-Setup-0.4.0.exe", "../remu.exe"),
            ("\"version\":\"0.4.0\"", "\"version\":\"0.4.0-rc.1\""),
            ("21702714", "0"),
            ("Sound", "\\u001b[31m"),
            ("abab", "ABAB"),
        ] {
            let text = sound.replacen(from, to, 1);
            assert_ne!(text, sound, "{from}");
            let signature = hex::encode(key.sign(&message(&text)).to_bytes());
            let envelope = serde_json::json!({
                "remuUpdate": 1, "release": text, "signature": signature,
            });
            assert!(
                matches!(
                    read(envelope.to_string().as_bytes(), &[&public]),
                    Err(ManifestError::Refused(_))
                ),
                "{from}"
            );
        }
    }

    #[test]
    fn rubbish_is_an_error_and_not_a_crash() {
        let (_, public) = new_key();
        let keys: [&[&str]; 2] = [&[], &[&public]];
        for keys in keys {
            for bad in [
                &b""[..],
                b"<!doctype html><title>404</title>",
                b"{}",
                b"[]",
                b"\xff\xfe",
                br#"{"remuUpdate":2,"release":"{}"}"#,
                br#"{"remuUpdate":1,"release":"{}"}"#,
                br#"{"remuUpdate":1,"release":"{}","signature":"zz"}"#,
            ] {
                assert!(read(bad, keys).is_err(), "{bad:?}");
            }
            assert!(read(&vec![b' '; MAX_MANIFEST_BYTES as usize + 1], keys).is_err());
        }
    }

    #[test]
    fn a_file_for_a_system_this_version_does_not_know_is_no_obstacle() {
        let (key, public) = new_key();
        let mut release = release();
        let file = release.files[MACOS].clone();
        release.files.insert("haiku".to_owned(), file);
        let text = write(&release, Some(&key)).unwrap();
        assert!(read(text.as_bytes(), &[&public]).is_ok());
    }

    #[test]
    fn keys_are_spelled_one_way() {
        let (_, public) = new_key();
        assert!(is_key(&public));
        assert!(!is_key(&public.to_uppercase()) || public == public.to_uppercase());
        assert!(!is_key(&public[1..]));
        assert!(!is_key(""));
    }
}
