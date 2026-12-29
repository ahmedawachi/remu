//! Whether Remu starts when its user signs in, for the Settings screen.
//!
//! The entry itself is `remu-autostart`'s business. This decides which copy
//! of Remu to put in it, and refuses for one that will not be there at the
//! next sign-in.

use std::path::{Path, PathBuf};

use remu_autostart::{LoginItem, Place, Program, State};

use crate::mac_setup::AppLocation;

/// What Settings shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Autostart {
    /// Read from the system.
    Known(State),
    /// It cannot be offered, and why.
    Unavailable(String),
}

impl Default for Autostart {
    fn default() -> Self {
        Autostart::Known(State::Off)
    }
}

/// Reads what the system will do at the next sign-in.
pub fn read(location: &AppLocation) -> Autostart {
    let state = item(location).and_then(|item| item.state().map_err(|err| err.to_string()));
    match state {
        Ok(state) => Autostart::Known(state),
        Err(why) => Autostart::Unavailable(why),
    }
}

/// Adds or removes the entry for this copy of Remu.
pub fn set(location: &AppLocation, on: bool) -> Result<(), String> {
    let item = item(location)?;
    if on { item.enable() } else { item.disable() }.map_err(|err| err.to_string())
}

fn item(location: &AppLocation) -> Result<LoginItem, String> {
    let exe = std::env::current_exe()
        .map_err(|err| format!("Remu could not tell where it is running from: {err}"))?;
    let appimage = std::env::var_os("APPIMAGE").map(PathBuf::from);
    let program = program(location, &exe, appimage.as_deref(), &std::env::temp_dir())?;
    let place = Place::system().map_err(|err| err.to_string())?;
    Ok(LoginItem::new(place, program))
}

/// What to start at sign-in: the bundle on macOS, the image an AppImage was
/// started from, or the program itself.
fn program(
    location: &AppLocation,
    exe: &Path,
    appimage: Option<&Path>,
    temp: &Path,
) -> Result<Program, String> {
    match location {
        AppLocation::Installed(bundle) => return Ok(Program::MacApp(bundle.clone())),
        AppLocation::Transient(_) => {
            return Err(
                "Move Remu to Applications first. This copy is running from a disk image or \
                 a temporary place macOS made for it, and will not be there next time."
                    .to_owned(),
            )
        }
        AppLocation::Loose => {}
    }
    // Inside an AppImage the program runs from a mount that is gone once it
    // quits; the runtime says which file that was mounted from.
    let path = appimage.unwrap_or(exe);
    // Where Windows unpacks a program opened from inside a zip.
    if resolved(path).starts_with(resolved(temp)) {
        return Err(
            "Move Remu out of the temporary folder it is running from first. If you opened \
             it from inside a zip, extract it."
                .to_owned(),
        );
    }
    Ok(Program::Executable(path.to_path_buf()))
}

fn resolved(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEMP: &str = "/tmp-for-this-test";

    #[test]
    fn a_copy_on_a_disk_image_or_translocated_is_refused() {
        for bundle in [
            "/Volumes/Remu/Remu.app",
            "/private/var/folders/x/AppTranslocation/1234/d/Remu.app",
        ] {
            let exe = Path::new(bundle).join("Contents/MacOS/remu");
            let location = crate::mac_setup::locate(&exe);
            let refused = program(&location, &exe, None, Path::new(TEMP));
            assert!(
                refused
                    .as_ref()
                    .is_err_and(|why| why.contains("Applications")),
                "{refused:?}"
            );
            assert!(matches!(read(&location), Autostart::Unavailable(_)));
            assert!(set(&location, true).is_err());
        }
    }

    #[test]
    fn an_installed_app_is_started_as_a_bundle() {
        let exe = Path::new("/Applications/My Apps/Remu.app/Contents/MacOS/remu");
        let location = crate::mac_setup::locate(exe);
        assert_eq!(
            program(&location, exe, None, Path::new(TEMP)),
            Ok(Program::MacApp("/Applications/My Apps/Remu.app".into()))
        );
    }

    #[test]
    fn an_appimage_starts_the_file_and_not_the_mount_inside_it() {
        let mounted = Path::new("/run/mount_RemuAbc/usr/bin/remu");
        let image = Path::new("/home/a user/Remu.AppImage");
        assert_eq!(
            program(&AppLocation::Loose, mounted, Some(image), Path::new(TEMP)),
            Ok(Program::Executable(image.into()))
        );
    }

    #[test]
    fn a_program_opened_from_inside_a_zip_is_refused() {
        let temp = tempfile::tempdir().unwrap();
        let exe = temp.path().join("Temp1_remu.zip/remu.exe");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(&exe, b"").unwrap();
        assert!(program(&AppLocation::Loose, &exe, None, temp.path())
            .is_err_and(|why| why.contains("zip")));
        let elsewhere = tempfile::tempdir().unwrap();
        assert!(program(&AppLocation::Loose, &exe, None, elsewhere.path()).is_ok());
    }
}
