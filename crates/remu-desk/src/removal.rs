//! Taking everything Remu keeps about its user off the computer, for the
//! uninstaller when the user asks for it.

use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use crate::instance::{self, Quit};
use crate::store::{self, SecretBackend, KEY_RELAY_TOKEN, KEY_UNATTENDED};
use crate::{updates, vault};

/// Every entry Remu makes in the system's secret store.
const SECRETS: [&str; 3] = [KEY_UNATTENDED, KEY_RELAY_TOKEN, vault::ENTRY];

/// Removes this user's settings, saved desks, passwords and the key this
/// desk's ID belongs to. That ID is then lost for good.
pub fn remove_settings() -> Result<(), String> {
    // A copy with a folder of its own shares some secrets with the ordinary
    // one, so taking them away would reach further than was asked for.
    if std::env::var_os("REMU_CONFIG_DIR").is_some() {
        return Err("REMU_CONFIG_DIR is set. Delete that folder yourself instead.".to_owned());
    }
    if instance::quit() == Quit::Refused {
        return Err("Remu is still running.".to_owned());
    }
    remove(&store::config_dir(), &updates::downloads_dir(), |name| {
        store::write_secret(Path::new(""), SecretBackend::Keychain, name, "")
            .map_err(|err| err.to_string())
    })
}

/// Goes on after something could not be removed, and says so at the end:
/// stopping there would leave the more.
fn remove(
    config: &Path,
    downloads: &Path,
    forget: impl Fn(&str) -> Result<(), String>,
) -> Result<(), String> {
    let mut failures: Vec<String> = SECRETS
        .iter()
        .filter_map(|name| forget(name).err())
        .collect();
    for dir in [config, downloads] {
        match fs::remove_dir_all(dir) {
            Err(err) if err.kind() != ErrorKind::NotFound => {
                failures.push(format!("{}: {err}", dir.display()));
            }
            _ => {}
        }
        for parent in own_parents(dir) {
            // Only if nothing else is in it.
            let _ = fs::remove_dir(parent);
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures.join("; "))
    }
}

/// On Windows the folders sit two levels down, `Remu\Remu\config`.
fn own_parents(dir: &Path) -> Vec<PathBuf> {
    dir.ancestors()
        .skip(1)
        .take_while(|parent| parent.file_name() == Some(OsStr::new("Remu")))
        .map(Path::to_path_buf)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn nothing_of_remus_is_left_and_nothing_else_is_touched() {
        let home = tempfile::tempdir().unwrap();
        let config = home.path().join("Roaming/Remu/Remu/config");
        let downloads = home.path().join("Local/Remu/Remu/cache/updates");
        for dir in [&config, &downloads] {
            fs::create_dir_all(dir).unwrap();
            fs::write(dir.join("file"), "x").unwrap();
        }
        let theirs = home.path().join("Roaming/Other/settings.json");
        fs::create_dir_all(theirs.parent().unwrap()).unwrap();
        fs::write(&theirs, "x").unwrap();

        let forgotten = RefCell::new(Vec::new());
        remove(&config, &downloads, |name| {
            forgotten.borrow_mut().push(name.to_owned());
            Ok(())
        })
        .unwrap();
        assert_eq!(
            *forgotten.borrow(),
            ["unattended-password", "relay-token", "identity-key"]
        );
        assert!(!home.path().join("Roaming/Remu").exists());
        assert!(!downloads.exists());
        assert!(theirs.exists());
        // There may be nothing at all.
        remove(&config, &downloads, |_| Ok(())).unwrap();
    }

    #[test]
    fn one_thing_that_will_not_go_does_not_keep_the_rest() {
        let home = tempfile::tempdir().unwrap();
        let config = home.path().join("config");
        fs::create_dir_all(&config).unwrap();
        let failed = remove(&config, &home.path().join("none"), |name| {
            Err(format!("{name} is locked"))
        });
        assert!(failed.unwrap_err().contains("identity-key is locked"));
        assert!(!config.exists());
    }

    #[test]
    fn a_folder_remu_shares_with_others_stays() {
        let home = tempfile::tempdir().unwrap();
        let config = home.path().join("Remu/config");
        let other = home.path().join("Remu/notes.txt");
        fs::create_dir_all(&config).unwrap();
        fs::write(&other, "x").unwrap();
        remove(&config, &home.path().join("none"), |_| Ok(())).unwrap();
        assert!(other.exists());
    }
}
