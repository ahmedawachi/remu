//! This desk's own key, in the secret store.
//!
//! The key is made once and owns this desk's ID at the relay. Losing it loses
//! the number everyone saved, so the one thing this module must never do is
//! make a second key while the first may still exist. "There is none" and "I
//! could not look" are different answers, and only the first makes a key.
//!
//! The secret store alone cannot always tell them apart: when the keychain is
//! unreachable the app falls back to a file, and a file that was never used
//! says, truthfully, that it holds no key. So a note beside the settings
//! records that a key was made and where it was put.

use std::path::Path;
use std::sync::Arc;

use remu_proto::{DeskKey, DeskSecret};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::store::{read_json_strict, read_secret, write_json_atomic, write_secret, SecretBackend};

pub(crate) const ENTRY: &str = "identity-key";
const NOTE_FILE: &str = "identity.json";

/// What became of this desk's key at start.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum KeyStatus {
    /// Nothing has looked yet.
    #[default]
    Unknown,
    /// The key made earlier was read back.
    Kept,
    /// The first start: a key was made and stored.
    Created,
    /// A key was made before and is gone from the store it was put in, so this
    /// desk has a new one, and will have a new ID.
    Remade,
    /// A key exists or may exist and could not be read. Nothing was
    /// overwritten; until it can be read this desk borrows IDs.
    Unreadable(String),
    /// A key could not be stored, so none is used.
    NotSaved(String),
}

/// This desk's key, if it has one it can rely on.
#[derive(Debug, Clone)]
pub struct DeskIdentity {
    pub secret: Option<Arc<DeskSecret>>,
    pub status: KeyStatus,
}

impl DeskIdentity {
    pub fn public(&self) -> Option<DeskKey> {
        self.secret.as_ref().map(|secret| secret.public())
    }

    fn with(secret: DeskSecret, status: KeyStatus) -> Self {
        Self {
            secret: Some(Arc::new(secret)),
            status,
        }
    }

    fn without(status: KeyStatus) -> Self {
        Self {
            secret: None,
            status,
        }
    }
}

/// That a key was made, and where it was put. Holds nothing secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Note {
    key: DeskKey,
    store: SecretBackend,
}

/// The entry the key lives under.
///
/// Keychain entries belong to the user, not to a config directory, so two
/// copies run side by side with their own `REMU_CONFIG_DIR` would share one
/// identity and evict each other. `own_dir` gives such a copy its own entry.
fn entry(own_dir: Option<&Path>) -> String {
    let Some(dir) = own_dir else {
        return ENTRY.to_owned();
    };
    let dir = std::path::absolute(dir).unwrap_or_else(|_| dir.to_owned());
    let digest = Sha256::digest(dir.as_os_str().as_encoded_bytes());
    format!(
        "{ENTRY}@{:02x}{:02x}{:02x}{:02x}",
        digest[0], digest[1], digest[2], digest[3]
    )
}

/// Reads this desk's key, making it on the first start.
pub fn load(dir: &Path, backend: SecretBackend, own_dir: Option<&Path>) -> DeskIdentity {
    load_with(
        dir,
        backend,
        &entry(own_dir),
        |from, name| read_secret(dir, from, name),
        |name, value| write_secret(dir, backend, name, value).map_err(|err| err.to_string()),
    )
}

fn load_with(
    dir: &Path,
    backend: SecretBackend,
    entry: &str,
    read: impl Fn(SecretBackend, &str) -> Result<Option<String>, String>,
    write: impl Fn(&str, &str) -> Result<(), String>,
) -> DeskIdentity {
    // The usual place first, then the file a machine without a keychain used
    // before it got one.
    let places: &[SecretBackend] = match backend {
        SecretBackend::Keychain => &[SecretBackend::Keychain, SecretBackend::File],
        SecretBackend::File => &[SecretBackend::File],
    };
    for place in places {
        match read(*place, entry) {
            Ok(None) => {}
            Ok(Some(text)) => {
                let Ok(secret) = DeskSecret::from_hex(&text) else {
                    return DeskIdentity::without(KeyStatus::Unreadable(
                        "the stored key is damaged".into(),
                    ));
                };
                note(dir, &secret, *place);
                return DeskIdentity::with(secret, KeyStatus::Kept);
            }
            Err(err) => return DeskIdentity::without(KeyStatus::Unreadable(err)),
        }
    }

    let earlier = match read_json_strict::<Note>(&dir.join(NOTE_FILE)) {
        Ok(earlier) => earlier,
        Err(err) => {
            return DeskIdentity::without(KeyStatus::Unreadable(format!("{NOTE_FILE}: {err}")))
        }
    };
    // No key here, but one was put somewhere this start cannot reach.
    if earlier
        .as_ref()
        .is_some_and(|note| !places.contains(&note.store))
    {
        return DeskIdentity::without(KeyStatus::Unreadable(
            "the system keychain that holds it is not reachable".into(),
        ));
    }
    let status = if earlier.is_some() {
        KeyStatus::Remade
    } else {
        KeyStatus::Created
    };

    let secret = DeskSecret::generate();
    let text = secret.to_hex();
    // Read back, because a key that does not outlive this run would bind an ID
    // that nobody could ever claim again.
    let stored = write(entry, &text).and_then(|()| match read(backend, entry)? {
        Some(back) if back == text => Ok(()),
        _ => Err("the secret store did not keep it".to_owned()),
    });
    if let Err(err) = stored {
        return DeskIdentity::without(KeyStatus::NotSaved(err));
    }
    note(dir, &secret, backend);
    DeskIdentity::with(secret, status)
}

/// Records where the key is, if that is not already on record.
fn note(dir: &Path, secret: &DeskSecret, store: SecretBackend) {
    let path = dir.join(NOTE_FILE);
    let note = Note {
        key: secret.public(),
        store,
    };
    if matches!(read_json_strict::<Note>(&path), Ok(Some(known)) if known == note) {
        return;
    }
    if let Err(err) = write_json_atomic(&path, &note) {
        tracing::warn!(%err, "could not note where this desk's key is kept");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;

    const FILE: SecretBackend = SecretBackend::File;
    const KEYCHAIN: SecretBackend = SecretBackend::Keychain;

    /// Secret stores that can be told to fail, one per backend.
    #[derive(Default)]
    struct Fake {
        entries: RefCell<HashMap<(bool, String), String>>,
        read_fails: bool,
        write_fails: bool,
    }

    impl Fake {
        fn load(&self, dir: &Path, backend: SecretBackend) -> DeskIdentity {
            let slot = |backend, name: &str| (backend == KEYCHAIN, name.to_owned());
            load_with(
                dir,
                backend,
                ENTRY,
                |from, name| {
                    if self.read_fails {
                        return Err("denied".into());
                    }
                    Ok(self.entries.borrow().get(&slot(from, name)).cloned())
                },
                |name, value| {
                    if self.write_fails {
                        return Err("full".into());
                    }
                    self.entries
                        .borrow_mut()
                        .insert(slot(backend, name), value.to_owned());
                    Ok(())
                },
            )
        }
    }

    #[test]
    fn the_key_is_made_once_and_read_back_ever_after() {
        let dir = tempfile::tempdir().unwrap();
        let first = load(dir.path(), FILE, None);
        assert_eq!(first.status, KeyStatus::Created);
        let again = load(dir.path(), FILE, None);
        assert_eq!(again.status, KeyStatus::Kept);
        assert_eq!(again.public().unwrap(), first.public().unwrap());
    }

    #[test]
    fn a_failed_read_makes_no_new_key_and_overwrites_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Fake::default();
        let first = store.load(dir.path(), KEYCHAIN);
        let before = store.entries.borrow().clone();

        store.read_fails = true;
        let refused = store.load(dir.path(), KEYCHAIN);
        assert!(refused.secret.is_none());
        assert_eq!(refused.status, KeyStatus::Unreadable("denied".into()));
        assert_eq!(*store.entries.borrow(), before);

        store.read_fails = false;
        assert_eq!(
            store.load(dir.path(), KEYCHAIN).public(),
            first.public(),
            "the old identity is back once the store answers"
        );
    }

    #[test]
    fn a_keychain_that_vanished_is_not_taken_for_a_first_start() {
        // The app fell back to the file store, which honestly has no key.
        let dir = tempfile::tempdir().unwrap();
        let store = Fake::default();
        let first = store.load(dir.path(), KEYCHAIN);
        let fallen_back = store.load(dir.path(), FILE);
        assert!(fallen_back.secret.is_none());
        assert!(matches!(fallen_back.status, KeyStatus::Unreadable(_)));
        assert_eq!(store.entries.borrow().len(), 1, "nothing was written");
        assert_eq!(store.load(dir.path(), KEYCHAIN).public(), first.public());
    }

    #[test]
    fn a_key_kept_in_the_file_is_still_found_once_there_is_a_keychain() {
        let dir = tempfile::tempdir().unwrap();
        let store = Fake::default();
        let first = store.load(dir.path(), FILE);
        for _ in 0..2 {
            let later = store.load(dir.path(), KEYCHAIN);
            assert_eq!(later.status, KeyStatus::Kept);
            assert_eq!(later.public(), first.public());
        }
    }

    #[test]
    fn a_key_deleted_from_its_store_is_replaced_and_said_to_be() {
        let dir = tempfile::tempdir().unwrap();
        let store = Fake::default();
        let first = store.load(dir.path(), KEYCHAIN);
        store.entries.borrow_mut().clear();
        let second = store.load(dir.path(), KEYCHAIN);
        assert_eq!(second.status, KeyStatus::Remade);
        assert_ne!(second.public(), first.public());
    }

    #[test]
    fn a_key_that_could_not_be_stored_is_not_used() {
        let dir = tempfile::tempdir().unwrap();
        let store = Fake {
            write_fails: true,
            ..Fake::default()
        };
        let identity = store.load(dir.path(), KEYCHAIN);
        assert!(identity.secret.is_none());
        assert_eq!(identity.status, KeyStatus::NotSaved("full".into()));
        assert!(!dir.path().join(NOTE_FILE).exists());
    }

    #[test]
    fn a_damaged_key_or_vault_or_note_is_left_exactly_as_it_is() {
        let damages: [(&str, &str); 3] = [
            ("secrets.json", r#"{"identity-key":"not hex"}"#),
            ("secrets.json", r#"{"identity-key":"#),
            (NOTE_FILE, "{"),
        ];
        for (file, content) in damages {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join(file);
            std::fs::write(&path, content).unwrap();
            let identity = load(dir.path(), FILE, None);
            assert!(identity.secret.is_none(), "{content}");
            assert!(matches!(identity.status, KeyStatus::Unreadable(_)));
            assert_eq!(std::fs::read_to_string(&path).unwrap(), content);
        }
    }

    #[test]
    fn copies_with_their_own_config_directory_have_their_own_key() {
        assert_eq!(entry(None), "identity-key");
        let a = entry(Some(Path::new("/tmp/remu-a")));
        let b = entry(Some(Path::new("/tmp/remu-b")));
        assert_ne!(a, b);
        assert!(a.starts_with("identity-key@") && a.len() == "identity-key@".len() + 8);
        assert_eq!(a, entry(Some(Path::new("/tmp/remu-a"))));
    }
}
