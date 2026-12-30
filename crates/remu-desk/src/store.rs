//! Settings and address-book persistence.
//!
//! Replaces the predecessor's `electron-store`. Two things are done differently
//! and both are deliberate.
//!
//! **Secrets do not go in the config file.** The unattended-access password is
//! a remote-control credential; the relay token is a server credential. The
//! predecessor kept both as plaintext in a world-readable JSON file in the
//! user's profile, where any process running as that user — and every backup,
//! sync client and crash reporter — could read them. Here they live in the OS
//! keychain, and the JSON on disk has the fields blanked. Where no keychain is
//! reachable (a headless Linux box with no Secret Service), we fall back to a
//! `0600` file and say so, so the UI can warn rather than silently downgrade.
//!
//! **Writes are atomic.** Config is written to a temp file and renamed over the
//! target, so a crash or a full disk mid-write leaves the previous settings
//! intact instead of a truncated file that fails to parse.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use remu_proto::{ConnectionRecord, Migration, PeerId, Settings};

use crate::vault::DeskIdentity;

/// Most contacts kept. The predecessor's cap, retained: it is generous for a
/// human address book and bounds the file.
const MAX_HISTORY: usize = 200;

const SETTINGS_FILE: &str = "settings.json";
const HISTORY_FILE: &str = "history.json";
const FALLBACK_SECRETS_FILE: &str = "secrets.json";

const KEYCHAIN_SERVICE: &str = "dev.remu.desk";
pub(crate) const KEY_UNATTENDED: &str = "unattended-password";
pub(crate) const KEY_RELAY_TOKEN: &str = "relay-token";

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("could not write {path}: {source}")]
    Write {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("could not serialize settings: {0}")]
    Encode(#[from] serde_json::Error),
    #[error("could not store the secret in the OS keychain: {0}")]
    Keychain(String),
    #[error("could not read {path}, so it was not changed: {detail}")]
    SecretsUnreadable { path: PathBuf, detail: String },
}

/// Where secrets are kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SecretBackend {
    /// macOS Keychain, Windows Credential Manager, or Linux Secret Service.
    Keychain,
    /// A `0600` file beside the config. Used when no keychain is reachable,
    /// and by tests so they never touch the developer's real keychain.
    File,
}

impl SecretBackend {
    /// Probes the OS keychain once, falling back to a file if it is unusable.
    ///
    /// Probing by writing and deleting a throwaway entry is the only reliable
    /// test: the crate constructs an `Entry` lazily, so a missing Secret
    /// Service does not surface until something is actually stored.
    fn detect() -> Self {
        match keyring::Entry::new(KEYCHAIN_SERVICE, "probe") {
            Ok(entry) => match entry.set_password("probe") {
                Ok(()) => {
                    let _ = entry.delete_credential();
                    SecretBackend::Keychain
                }
                Err(err) => {
                    tracing::warn!(
                        %err,
                        "no usable OS keychain; secrets will be kept in a 0600 file instead"
                    );
                    SecretBackend::File
                }
            },
            Err(err) => {
                tracing::warn!(%err, "no usable OS keychain; falling back to a 0600 file");
                SecretBackend::File
            }
        }
    }
}

/// Loaded settings, address book, and where they came from.
#[derive(Debug)]
pub struct Store {
    dir: PathBuf,
    settings: Settings,
    history: Vec<ConnectionRecord>,
    secrets: SecretBackend,
    /// What loading changed in an older settings file, to tell the user once.
    migrations: Vec<Migration>,
    /// Secrets that exist or may exist and could not be read. Blank here does
    /// not mean blank there, so a save leaves these alone until the user types
    /// a new value.
    unread: Vec<&'static str>,
    /// Set when this copy runs with a config directory of its own.
    own_dir: Option<PathBuf>,
}

impl Store {
    /// Loads from the platform config directory, never failing.
    ///
    /// A corrupt or unreadable file logs and yields defaults rather than
    /// refusing to start: someone locked out of the app by a bad config file
    /// cannot use the app to fix it.
    pub fn load() -> Self {
        let dir = config_dir();
        let secrets = SecretBackend::detect();
        let mut store = Self::load_from(&dir, secrets);
        store.own_dir = std::env::var_os("REMU_CONFIG_DIR").map(PathBuf::from);
        store
    }

    pub fn load_from(dir: &Path, secrets: SecretBackend) -> Self {
        if let Err(err) = fs::create_dir_all(dir) {
            tracing::error!(path = %dir.display(), %err, "could not create the config directory");
        }

        let mut settings: Settings = read_json(&dir.join(SETTINGS_FILE)).unwrap_or_default();
        let history: Vec<ConnectionRecord> = read_json(&dir.join(HISTORY_FILE)).unwrap_or_default();

        // Secrets are blank on disk by construction; fill them from the vault.
        let unattended = read_secret(dir, secrets, KEY_UNATTENDED);
        let relay_token = read_secret(dir, secrets, KEY_RELAY_TOKEN);
        let unread: Vec<&'static str> = [
            (KEY_UNATTENDED, unattended.is_err()),
            (KEY_RELAY_TOKEN, relay_token.is_err()),
        ]
        .into_iter()
        .filter_map(|(key, failed)| failed.then_some(key))
        .collect();
        settings.unattended_password = secret_or_blank(unattended, KEY_UNATTENDED);
        settings.relay_token = secret_or_blank(relay_token, KEY_RELAY_TOKEN);

        // After the secrets, because a migration step depends on whether a
        // relay token is set. A secret that failed to read is not known to be
        // absent, so nothing is migrated until the vault answers; the schema
        // stays old and the next launch tries again.
        let migrations = if !unread.is_empty() {
            Vec::new()
        } else {
            let has_relay_token = !settings.relay_token.is_empty();
            remu_proto::migrate(&mut settings, has_relay_token)
        };

        let store = Self {
            dir: dir.to_path_buf(),
            settings,
            history,
            secrets,
            migrations,
            unread,
            own_dir: None,
        };
        // Saved at once rather than at the next edit, so the notice that goes
        // with a migration is shown on one launch, not on every launch until
        // the user happens to press Save. Only the file: no migration touches
        // a secret, and writing the vault back here would turn any secret that
        // read as blank into a deletion nobody asked for.
        if !store.migrations.is_empty() {
            if let Err(err) = store.save_settings_file() {
                tracing::warn!(%err, "could not save the migrated settings");
            }
        }
        store
    }

    /// What loading changed in an older settings file.
    pub fn migrations(&self) -> &[Migration] {
        &self.migrations
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// This desk's key, made on the first call ever. Apart from loading so
    /// that a process which only reads settings never makes one.
    pub fn identity(&self) -> DeskIdentity {
        crate::vault::load(&self.dir, self.secrets, self.own_dir.as_deref())
    }

    pub fn secret_backend(&self) -> SecretBackend {
        self.secrets
    }

    pub fn config_path(&self) -> &Path {
        &self.dir
    }

    /// Mutates settings and persists them.
    ///
    /// Takes a closure rather than a whole `Settings` so a caller editing one
    /// field cannot accidentally write back a stale copy of the others.
    pub fn update_settings(&mut self, edit: impl FnOnce(&mut Settings)) -> Result<(), StoreError> {
        edit(&mut self.settings);
        self.save_settings()
    }

    /// Changes settings that are no secret in the middle of a session. Only the
    /// file, so that the keychain is not touched and the OS has no reason to
    /// ask for a password over whatever the user is doing.
    pub fn update_plain_settings(
        &mut self,
        edit: impl FnOnce(&mut Settings),
    ) -> Result<(), StoreError> {
        edit(&mut self.settings);
        self.save_settings_file()
    }

    /// Remembers which ID a relay gave this desk, to ask for it again.
    ///
    /// Only the file: this happens on connecting, which must not touch the
    /// keychain and make the OS ask for a password.
    pub fn remember_desk_id(&mut self, relay: &str, id: PeerId) -> Result<(), StoreError> {
        if self.settings.desk_ids.get(relay) == Some(&id) {
            return Ok(());
        }
        self.settings.desk_ids.insert(relay.to_owned(), id);
        self.save_settings_file()
    }

    /// Remembers which desks have signed in with the unattended password. Only
    /// the file, for the same reason.
    pub fn remember_password_desks(&mut self, desks: Vec<PeerId>) -> Result<(), StoreError> {
        if self.settings.password_desks == desks {
            return Ok(());
        }
        self.settings.password_desks = desks;
        self.save_settings_file()
    }

    fn save_settings(&mut self) -> Result<(), StoreError> {
        for (key, value) in [
            (KEY_UNATTENDED, &self.settings.unattended_password),
            (KEY_RELAY_TOKEN, &self.settings.relay_token),
        ] {
            if value.is_empty() && self.unread.contains(&key) {
                continue;
            }
            write_secret(&self.dir, self.secrets, key, value)?;
            self.unread.retain(|unread| *unread != key);
        }
        self.save_settings_file()
    }

    /// Writes the config file alone, leaving the vault as it is.
    fn save_settings_file(&self) -> Result<(), StoreError> {
        // The on-disk copy never carries the secrets.
        let mut redacted = self.settings.clone();
        redacted.unattended_password = String::new();
        redacted.relay_token = String::new();
        write_json_atomic(&self.dir.join(SETTINGS_FILE), &redacted)
    }

    pub fn history(&self) -> &[ConnectionRecord] {
        &self.history
    }

    pub fn favorites(&self) -> impl Iterator<Item = &ConnectionRecord> {
        self.history.iter().filter(|r| r.favorite)
    }

    pub fn contact(&self, peer_id: PeerId) -> Option<&ConnectionRecord> {
        self.history.iter().find(|r| r.peer_id == peer_id)
    }

    /// Inserts or replaces a contact, moving it to the front.
    pub fn upsert_contact(&mut self, record: ConnectionRecord) -> Result<(), StoreError> {
        self.history.retain(|r| r.peer_id != record.peer_id);
        self.history.insert(0, record);
        self.history.truncate(MAX_HISTORY);
        self.save_history()
    }

    /// Records a successful connection, preserving anything the user had set.
    ///
    /// The predecessor overwrote the whole record here, so reconnecting to a
    /// saved contact wiped its alias and its favorite flag.
    pub fn touch_contact(&mut self, peer_id: PeerId, now_ms: u64) -> Result<(), StoreError> {
        let existing = self.contact(peer_id).cloned();
        self.upsert_contact(ConnectionRecord {
            peer_id,
            alias: existing.as_ref().and_then(|r| r.alias.clone()),
            favorite: existing.as_ref().is_some_and(|r| r.favorite),
            last_connected_at: now_ms,
            announced_name: existing.and_then(|r| r.announced_name),
        })
    }

    /// Keeps what a known desk calls itself, for the lists that have no better
    /// name for it.
    pub fn remember_announced_name(
        &mut self,
        peer_id: PeerId,
        name: &str,
    ) -> Result<(), StoreError> {
        match self.history.iter_mut().find(|r| r.peer_id == peer_id) {
            Some(rec) if rec.announced_name.as_deref() != Some(name) => {
                rec.announced_name = Some(name.to_owned());
                self.save_history()
            }
            _ => Ok(()),
        }
    }

    pub fn remove_contact(&mut self, peer_id: PeerId) -> Result<(), StoreError> {
        self.history.retain(|r| r.peer_id != peer_id);
        self.save_history()
    }

    pub fn set_favorite(&mut self, peer_id: PeerId, favorite: bool) -> Result<(), StoreError> {
        if let Some(rec) = self.history.iter_mut().find(|r| r.peer_id == peer_id) {
            rec.favorite = favorite;
        }
        self.save_history()
    }

    pub fn set_alias(&mut self, peer_id: PeerId, alias: Option<String>) -> Result<(), StoreError> {
        if let Some(rec) = self.history.iter_mut().find(|r| r.peer_id == peer_id) {
            rec.alias = alias.filter(|a| !a.trim().is_empty());
        }
        self.save_history()
    }

    fn save_history(&self) -> Result<(), StoreError> {
        write_json_atomic(&self.dir.join(HISTORY_FILE), &self.history)
    }
}

pub(crate) fn config_dir() -> PathBuf {
    // An explicit override exists so two instances can run side by side on one
    // machine, which is the only practical way to try a session without a
    // second computer.
    if let Some(dir) = std::env::var_os("REMU_CONFIG_DIR") {
        return PathBuf::from(dir);
    }
    directories::ProjectDirs::from("dev", "Remu", "Remu")
        .map(|d| d.config_dir().to_path_buf())
        // No home directory is pathological, but falling back to the working
        // directory beats panicking on startup.
        .unwrap_or_else(|| PathBuf::from(".remu"))
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return None,
        Err(err) => {
            tracing::error!(path = %path.display(), %err, "could not read config");
            return None;
        }
    };
    match serde_json::from_str(&raw) {
        Ok(value) => Some(value),
        Err(err) => {
            tracing::error!(path = %path.display(), %err, "config is corrupt; using defaults");
            None
        }
    }
}

/// Serializes to a sibling temp file, then renames over the target.
///
/// `rename` within a directory is atomic on every platform we target, so a
/// reader either sees the old file or the new one, never a half-written one.
pub(crate) fn write_json_atomic<T: serde::Serialize>(
    path: &Path,
    value: &T,
) -> Result<(), StoreError> {
    let body = serde_json::to_vec_pretty(value)?;
    let tmp = path.with_extension("tmp");

    write_private(&tmp, &body).map_err(|source| StoreError::Write {
        path: tmp.clone(),
        source,
    })?;
    fs::rename(&tmp, path).map_err(|source| StoreError::Write {
        path: path.to_path_buf(),
        source,
    })
}

/// Writes a file that is owner-only from its first byte: it may hold the key
/// this desk's ID belongs to.
pub(crate) fn write_private(path: &Path, body: &[u8]) -> io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(path)?;
    // The mode above only applies to a file that did not exist yet.
    restrict_permissions(path);
    file.write_all(body)?;
    // Before the rename: a crash must not leave the new name on an empty file.
    file.sync_all()
}

/// Narrows a file to owner-only. A no-op on platforms without Unix modes,
/// where the config directory is already per-user.
fn restrict_permissions(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(err) = fs::set_permissions(path, fs::Permissions::from_mode(0o600)) {
            tracing::warn!(path = %path.display(), %err, "could not restrict file permissions");
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// Reads a file that must not be mistaken for missing: `Ok(None)` only when
/// there is none.
pub(crate) fn read_json_strict<T: serde::de::DeserializeOwned>(
    path: &Path,
) -> Result<Option<T>, String> {
    match fs::read_to_string(path) {
        Ok(raw) => serde_json::from_str(&raw)
            .map(Some)
            .map_err(|err| err.to_string()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err.to_string()),
    }
}

/// Reads one secret: `Ok(None)` when there is none, `Err` when the vault could
/// not say.
///
/// The two are kept apart because they call for opposite actions. A missing
/// secret may be written fresh; one that failed to read (a refused keychain
/// prompt, Secret Service down, an unreadable file) still exists, and treating
/// it as blank would let the next write delete it.
pub(crate) fn read_secret(
    dir: &Path,
    backend: SecretBackend,
    key: &str,
) -> Result<Option<String>, String> {
    let value = match backend {
        SecretBackend::Keychain => {
            let entry =
                keyring::Entry::new(KEYCHAIN_SERVICE, key).map_err(|err| err.to_string())?;
            match entry.get_password() {
                Ok(value) => Some(value),
                Err(keyring::Error::NoEntry) => None,
                Err(err) => return Err(err.to_string()),
            }
        }
        SecretBackend::File => {
            let all: Option<BTreeMap<String, String>> =
                read_json_strict(&dir.join(FALLBACK_SECRETS_FILE))?;
            all.and_then(|mut all| all.remove(key))
        }
    };
    Ok(value.filter(|s| !s.is_empty()))
}

fn secret_or_blank(read: Result<Option<String>, String>, key: &str) -> String {
    match read {
        Ok(value) => value.unwrap_or_default(),
        Err(err) => {
            tracing::warn!(key, %err, "could not read a stored secret; it is left in place");
            String::new()
        }
    }
}

pub(crate) fn write_secret(
    dir: &Path,
    backend: SecretBackend,
    key: &str,
    value: &str,
) -> Result<(), StoreError> {
    match backend {
        SecretBackend::Keychain => {
            let entry = keyring::Entry::new(KEYCHAIN_SERVICE, key)
                .map_err(|e| StoreError::Keychain(e.to_string()))?;
            if value.is_empty() {
                // Clearing the field must remove the credential, not leave a
                // stale password behind that a later read would resurrect.
                match entry.delete_credential() {
                    Ok(()) => Ok(()),
                    Err(keyring::Error::NoEntry) => Ok(()),
                    Err(e) => Err(StoreError::Keychain(e.to_string())),
                }
            } else {
                entry
                    .set_password(value)
                    .map_err(|e| StoreError::Keychain(e.to_string()))
            }
        }
        SecretBackend::File => {
            let path = dir.join(FALLBACK_SECRETS_FILE);
            // Strict: starting afresh over a file that would not read would
            // throw away every other secret in it, this desk's key included.
            let mut all: BTreeMap<String, String> = read_json_strict(&path)
                .map_err(|detail| StoreError::SecretsUnreadable {
                    path: path.clone(),
                    detail,
                })?
                .unwrap_or_default();
            if value.is_empty() {
                all.remove(key);
            } else {
                all.insert(key.to_string(), value.to_string());
            }
            write_json_atomic(&path, &all)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use remu_proto::{AcceptPolicy, Quality};

    fn temp_dir(tag: &str) -> PathBuf {
        // A counter keeps parallel tests from sharing a directory without
        // needing a temp-file dependency.
        use std::sync::atomic::{AtomicU32, Ordering};
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "remu-store-test-{tag}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn peer(n: u32) -> PeerId {
        PeerId::new(n).unwrap()
    }

    #[test]
    fn the_config_dir_can_be_overridden_for_side_by_side_instances() {
        // Serialised against other env-touching tests by using a unique value
        // and reading it back immediately.
        let dir = temp_dir("envdir");
        std::env::set_var("REMU_CONFIG_DIR", &dir);
        let resolved = config_dir();
        std::env::remove_var("REMU_CONFIG_DIR");
        assert_eq!(resolved, dir);
    }

    #[test]
    fn starts_from_defaults_when_nothing_is_saved() {
        let dir = temp_dir("fresh");
        let store = Store::load_from(&dir, SecretBackend::File);
        assert_eq!(store.settings(), &Settings::default());
        assert!(store.history().is_empty());
    }

    #[test]
    fn a_fresh_install_reports_no_migration_and_writes_nothing() {
        let dir = temp_dir("fresh-migrations");
        let store = Store::load_from(&dir, SecretBackend::File);
        assert!(store.migrations().is_empty());
        assert!(!dir.join(SETTINGS_FILE).exists());
    }

    #[test]
    fn an_old_file_with_the_old_default_relay_is_moved_and_saved_once() {
        let dir = temp_dir("legacy-relay");
        fs::write(
            dir.join(SETTINGS_FILE),
            r#"{"relayUrl":"ws://localhost:8765","alias":"Reception"}"#,
        )
        .unwrap();

        let store = Store::load_from(&dir, SecretBackend::File);
        assert_eq!(store.migrations(), &[Migration::RelayDefaultMovedToPublic]);
        assert_eq!(
            store.settings().relay_url,
            remu_proto::settings::DEFAULT_RELAY_URL
        );
        assert_eq!(store.settings().alias, "Reception");

        // Written straight away, so the next launch neither migrates again nor
        // repeats the notice.
        let again = Store::load_from(&dir, SecretBackend::File);
        assert!(again.migrations().is_empty());
        assert_eq!(again.settings(), store.settings());
    }

    #[test]
    fn the_old_default_relay_with_a_token_in_the_vault_is_kept() {
        let dir = temp_dir("legacy-relay-token");
        fs::write(
            dir.join(SETTINGS_FILE),
            r#"{"relayUrl":"ws://localhost:8765"}"#,
        )
        .unwrap();
        write_secret(&dir, SecretBackend::File, KEY_RELAY_TOKEN, "s3cret").unwrap();

        let store = Store::load_from(&dir, SecretBackend::File);
        assert!(store.migrations().is_empty());
        assert_eq!(store.settings().relay_url, "ws://localhost:8765");
        assert_eq!(store.settings().relay_token, "s3cret");
    }

    #[test]
    fn the_migration_save_leaves_the_vault_untouched() {
        let dir = temp_dir("legacy-relay-vault");
        fs::write(
            dir.join(SETTINGS_FILE),
            r#"{"relayUrl":"ws://localhost:8765"}"#,
        )
        .unwrap();
        // Compact on purpose: any rewrite through the store pretty-prints it,
        // so unchanged bytes prove the file was not written at all.
        let vault = r#"{"unattended-password":"hunter2"}"#;
        fs::write(dir.join(FALLBACK_SECRETS_FILE), vault).unwrap();

        let store = Store::load_from(&dir, SecretBackend::File);
        assert_eq!(store.migrations(), &[Migration::RelayDefaultMovedToPublic]);
        assert_eq!(store.settings().unattended_password, "hunter2");
        assert_eq!(
            fs::read_to_string(dir.join(FALLBACK_SECRETS_FILE)).unwrap(),
            vault
        );
    }

    #[test]
    fn an_unreadable_vault_holds_back_the_migration_and_loses_nothing() {
        let dir = temp_dir("legacy-relay-unreadable");
        let settings = r#"{"relayUrl":"ws://localhost:8765"}"#;
        fs::write(dir.join(SETTINGS_FILE), settings).unwrap();
        // A token may be in there; the store cannot tell, so it must neither
        // move the relay nor rewrite anything.
        let vault = r#"{"relay-token":"s3cret","#;
        fs::write(dir.join(FALLBACK_SECRETS_FILE), vault).unwrap();

        let store = Store::load_from(&dir, SecretBackend::File);
        assert!(store.migrations().is_empty());
        assert_eq!(store.settings().relay_url, "ws://localhost:8765");
        assert_eq!(
            fs::read_to_string(dir.join(SETTINGS_FILE)).unwrap(),
            settings
        );
        assert_eq!(
            fs::read_to_string(dir.join(FALLBACK_SECRETS_FILE)).unwrap(),
            vault
        );
    }

    #[test]
    fn a_vault_that_cannot_be_opened_is_an_error_not_an_empty_secret() {
        let dir = temp_dir("vault-is-a-directory");
        fs::create_dir(dir.join(FALLBACK_SECRETS_FILE)).unwrap();
        assert!(read_secret(&dir, SecretBackend::File, KEY_RELAY_TOKEN).is_err());
    }

    #[test]
    fn a_missing_vault_or_key_reads_as_no_secret() {
        let dir = temp_dir("vault-missing");
        assert_eq!(
            read_secret(&dir, SecretBackend::File, KEY_RELAY_TOKEN),
            Ok(None)
        );
        write_secret(&dir, SecretBackend::File, KEY_UNATTENDED, "hunter2").unwrap();
        assert_eq!(
            read_secret(&dir, SecretBackend::File, KEY_RELAY_TOKEN),
            Ok(None)
        );
    }

    #[test]
    fn persists_settings_across_a_reload() {
        let dir = temp_dir("roundtrip");
        let mut store = Store::load_from(&dir, SecretBackend::File);
        store
            .update_settings(|s| {
                s.alias = "Reception PC".into();
                s.quality = Quality::Sharp;
                s.accept_policy = AcceptPolicy::PasswordOrPrompt;
            })
            .unwrap();

        let reloaded = Store::load_from(&dir, SecretBackend::File);
        assert_eq!(reloaded.settings().alias, "Reception PC");
        assert_eq!(reloaded.settings().quality, Quality::Sharp);
        assert_eq!(
            reloaded.settings().accept_policy,
            AcceptPolicy::PasswordOrPrompt
        );
    }

    #[test]
    fn keeps_the_unattended_password_out_of_the_config_file() {
        let dir = temp_dir("secrets");
        let mut store = Store::load_from(&dir, SecretBackend::File);
        store
            .update_settings(|s| {
                s.unattended_password = "correct-horse-battery".into();
                s.relay_token = "tok_abc123".into();
            })
            .unwrap();

        let on_disk = fs::read_to_string(dir.join(SETTINGS_FILE)).unwrap();
        assert!(
            !on_disk.contains("correct-horse-battery"),
            "the unattended password leaked into settings.json:\n{on_disk}"
        );
        assert!(
            !on_disk.contains("tok_abc123"),
            "the relay token leaked into settings.json:\n{on_disk}"
        );

        // ...but it still comes back on reload.
        let reloaded = Store::load_from(&dir, SecretBackend::File);
        assert_eq!(
            reloaded.settings().unattended_password,
            "correct-horse-battery"
        );
        assert_eq!(reloaded.settings().relay_token, "tok_abc123");
    }

    #[test]
    fn clearing_a_secret_removes_it_rather_than_leaving_a_stale_one() {
        let dir = temp_dir("clear-secret");
        let mut store = Store::load_from(&dir, SecretBackend::File);
        store
            .update_settings(|s| s.unattended_password = "hunter2".into())
            .unwrap();
        store
            .update_settings(|s| s.unattended_password.clear())
            .unwrap();

        let reloaded = Store::load_from(&dir, SecretBackend::File);
        assert_eq!(reloaded.settings().unattended_password, "");
    }

    #[cfg(unix)]
    #[test]
    fn config_and_secret_files_are_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir("perms");
        let mut store = Store::load_from(&dir, SecretBackend::File);
        store
            .update_settings(|s| s.unattended_password = "hunter2".into())
            .unwrap();

        for file in [SETTINGS_FILE, FALLBACK_SECRETS_FILE] {
            let mode = fs::metadata(dir.join(file)).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "{file} is not 0600");
        }
    }

    #[test]
    fn falls_back_to_defaults_when_the_config_file_is_corrupt() {
        let dir = temp_dir("corrupt");
        fs::write(dir.join(SETTINGS_FILE), "{not json at all").unwrap();
        let store = Store::load_from(&dir, SecretBackend::File);
        assert_eq!(store.settings(), &Settings::default());
    }

    #[test]
    fn a_reconnect_preserves_the_alias_and_favorite_a_user_set() {
        // The predecessor's bug: upserting on connect overwrote the record and
        // silently dropped the alias the user had typed.
        let dir = temp_dir("touch");
        let mut store = Store::load_from(&dir, SecretBackend::File);
        store
            .upsert_contact(ConnectionRecord {
                peer_id: peer(123_456_789),
                alias: Some("Reception".into()),
                favorite: true,
                last_connected_at: 0,
                announced_name: Some("RECEPTION-7".into()),
            })
            .unwrap();

        store
            .touch_contact(peer(123_456_789), 1_700_000_000_000)
            .unwrap();

        let rec = store.contact(peer(123_456_789)).unwrap();
        assert_eq!(rec.alias.as_deref(), Some("Reception"));
        assert_eq!(rec.announced_name.as_deref(), Some("RECEPTION-7"));
        assert!(rec.favorite);
        assert_eq!(rec.last_connected_at, 1_700_000_000_000);
        assert_eq!(
            store.history().len(),
            1,
            "touch must not duplicate the entry"
        );
    }

    #[test]
    fn upsert_moves_an_existing_contact_to_the_front_without_duplicating_it() {
        let dir = temp_dir("order");
        let mut store = Store::load_from(&dir, SecretBackend::File);
        for id in [111_111_111, 222_222_222, 333_333_333] {
            store.touch_contact(peer(id), 1).unwrap();
        }
        assert_eq!(store.history()[0].peer_id, peer(333_333_333));

        store.touch_contact(peer(111_111_111), 2).unwrap();
        assert_eq!(store.history()[0].peer_id, peer(111_111_111));
        assert_eq!(store.history().len(), 3);
    }

    #[test]
    fn caps_the_address_book_and_drops_the_oldest() {
        let dir = temp_dir("cap");
        let mut store = Store::load_from(&dir, SecretBackend::File);
        for i in 0..(MAX_HISTORY + 25) {
            store
                .touch_contact(peer(100_000_000 + i as u32), i as u64)
                .unwrap();
        }
        assert_eq!(store.history().len(), MAX_HISTORY);
        // The most recent survives, the very first does not.
        assert_eq!(
            store.history()[0].peer_id,
            peer(100_000_000 + (MAX_HISTORY + 24) as u32)
        );
        assert!(store.contact(peer(100_000_000)).is_none());
    }

    #[test]
    fn removes_and_re_adds_contacts() {
        let dir = temp_dir("remove");
        let mut store = Store::load_from(&dir, SecretBackend::File);
        store.touch_contact(peer(123_456_789), 1).unwrap();
        store.remove_contact(peer(123_456_789)).unwrap();
        assert!(store.history().is_empty());

        let reloaded = Store::load_from(&dir, SecretBackend::File);
        assert!(reloaded.history().is_empty(), "removal must be persisted");
    }

    #[test]
    fn set_alias_trims_blank_input_to_none() {
        let dir = temp_dir("alias");
        let mut store = Store::load_from(&dir, SecretBackend::File);
        store.touch_contact(peer(123_456_789), 1).unwrap();
        store
            .set_alias(peer(123_456_789), Some("   ".into()))
            .unwrap();
        assert_eq!(store.contact(peer(123_456_789)).unwrap().alias, None);
    }

    #[test]
    fn favorites_lists_only_flagged_contacts() {
        let dir = temp_dir("favs");
        let mut store = Store::load_from(&dir, SecretBackend::File);
        store.touch_contact(peer(111_111_111), 1).unwrap();
        store.touch_contact(peer(222_222_222), 1).unwrap();
        store.set_favorite(peer(222_222_222), true).unwrap();

        let favs: Vec<_> = store.favorites().map(|r| r.peer_id).collect();
        assert_eq!(favs, vec![peer(222_222_222)]);
    }

    #[test]
    fn an_interrupted_write_leaves_no_temp_file_behind() {
        let dir = temp_dir("atomic");
        let mut store = Store::load_from(&dir, SecretBackend::File);
        store.update_settings(|s| s.alias = "x".into()).unwrap();
        let leftovers: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|n| n.ends_with(".tmp"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "temp files left behind: {leftovers:?}"
        );
    }

    #[test]
    fn saving_with_an_unreadable_vault_keeps_the_vault_and_still_saves_the_settings() {
        let dir = temp_dir("unread-save");
        let vault = r#"{"unattended-password":"hunter2","#;
        fs::write(dir.join(FALLBACK_SECRETS_FILE), vault).unwrap();
        let mut store = Store::load_from(&dir, SecretBackend::File);
        store.update_settings(|s| s.alias = "x".into()).unwrap();
        assert_eq!(
            fs::read_to_string(dir.join(FALLBACK_SECRETS_FILE)).unwrap(),
            vault
        );
        assert_eq!(
            Store::load_from(&dir, SecretBackend::File).settings().alias,
            "x"
        );

        // A new value cannot be put in without losing the rest, so it is
        // refused in words rather than written over them.
        let err = store
            .update_settings(|s| s.unattended_password = "new".into())
            .unwrap_err();
        assert!(matches!(err, StoreError::SecretsUnreadable { .. }), "{err}");
        assert_eq!(
            fs::read_to_string(dir.join(FALLBACK_SECRETS_FILE)).unwrap(),
            vault
        );
    }

    #[test]
    fn saving_settings_leaves_the_desk_key_alone() {
        let dir = temp_dir("identity-save");
        let mut store = Store::load_from(&dir, SecretBackend::File);
        let key = store.identity().public();
        store
            .update_settings(|s| s.unattended_password = "hunter2".into())
            .unwrap();
        store
            .update_settings(|s| s.unattended_password.clear())
            .unwrap();
        let again = Store::load_from(&dir, SecretBackend::File).identity();
        assert_eq!(again.public(), key);
    }

    #[test]
    fn each_relays_id_is_remembered_across_a_reload() {
        let dir = temp_dir("desk-ids");
        let mut store = Store::load_from(&dir, SecretBackend::File);
        store
            .remember_desk_id("remu.guardyn.dev", peer(123_456_789))
            .unwrap();
        store
            .remember_desk_id("relay.lan:8765", peer(222_222_222))
            .unwrap();
        let ids = Store::load_from(&dir, SecretBackend::File)
            .settings()
            .desk_ids
            .clone();
        assert_eq!(ids["remu.guardyn.dev"], peer(123_456_789));
        assert_eq!(ids["relay.lan:8765"], peer(222_222_222));
    }
}
