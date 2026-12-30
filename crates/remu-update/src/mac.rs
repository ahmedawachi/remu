//! Updating a Mac: putting a new `Remu.app` where the old one is.
//!
//! The new copy is taken out of the disk image, looked over and tried out in a
//! hidden folder beside the old one, so on the same volume. Then the two
//! change places in one step: whatever goes wrong before leaves the old copy
//! untouched, and there is no moment without a `Remu.app`. The old one is kept
//! until the new one says that it is running; if it dies instead, the helper
//! that reopened it puts the old one back.
//!
//! Only the tools every Mac has are used, by their full paths, and paths
//! travel as arguments, never inside a script.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use std::{fs, io};

use crate::pending::AsksAgain;
use crate::version::Version;

/// How the hidden folder beside the bundle is called.
const STAGING_PREFIX: &str = ".Remu-update-";
const APP: &str = "Remu.app";

/// How long the new copy may take to print its version. The first start of a
/// program is slow while macOS looks it over.
const TRY_OUT: Duration = Duration::from_secs(60);

/// How long the helper waits for the new copy to show any sign of life.
const START_SECONDS: u32 = 120;

#[derive(Debug, thiserror::Error)]
pub enum MacError {
    #[error(
        "This account cannot change {}, where Remu is. Ask an administrator to update it, or \
         download it from the website.", .0.display()
    )]
    NotAllowed(PathBuf),
    #[error("The download could not be opened: {0}")]
    Image(String),
    #[error("The download does not hold the version it should, so nothing was changed.")]
    WrongApp,
    #[error("The new version is damaged, so nothing was changed.")]
    Damaged,
    #[error("The new version does not run on this Mac, so nothing was changed.")]
    DoesNotRun,
    #[error(
        "The new version is not signed the way this one is. macOS would forget that Remu may \
         record the screen and use the keyboard and mouse, so nothing was changed."
    )]
    OtherSigner,
    #[error("macOS did not let Remu replace itself ({0}). Nothing was changed.")]
    Swap(io::Error),
    #[error("The update could not be prepared: {0}")]
    Io(#[from] io::Error),
}

/// What the new bundle has to be.
#[derive(Debug, Clone, Copy)]
pub struct Expected<'a> {
    pub identifier: &'a str,
    pub version: Version,
}

/// A new copy beside the old one, ready to change places with it.
#[derive(Debug)]
pub struct Staged {
    bundle: PathBuf,
    folder: PathBuf,
    done: bool,
}

/// The new copy is in place. The old one is still there, at `kept`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Swapped {
    pub bundle: PathBuf,
    pub kept: PathBuf,
}

/// Whether this account can replace `bundle` at all, so that nobody downloads
/// an update that cannot be installed.
pub fn can_replace(bundle: &Path) -> Result<(), MacError> {
    let folder = make_staging(bundle)?;
    let _ = fs::remove_dir(folder);
    Ok(())
}

/// Takes the app out of the disk image and makes sure of it.
///
/// A copy signed with a certificate only gives way to one macOS takes for the
/// same program, because that is what keeps its permissions. One signed ad hoc
/// has nothing to keep, so the signature over the release is enough to leave it.
pub fn stage(image: &Path, bundle: &Path, want: Expected<'_>) -> Result<Staged, MacError> {
    let staged = Staged {
        folder: make_staging(bundle)?,
        bundle: bundle.to_path_buf(),
        done: false,
    };
    let mounted = Mounted::attach(image, &staged.folder.join("image"))?;
    // Without the quarantine flag, as when Remu moves itself into
    // Applications: the image was checked against a signature that says more.
    // And without Finder's notes, which a disk image can add to every file and
    // codesign does not allow in a bundle.
    let copied = quiet("/usr/bin/ditto")
        .args(["--noqtn", "--norsrc", "--noextattr", "--noacl"])
        .arg(mounted.at.join(APP))
        .arg(staged.new_copy())
        .status()?;
    drop(mounted);
    if !copied.success() {
        return Err(MacError::WrongApp);
    }
    inspect(&staged.new_copy(), want)?;
    if let Some(requirement) = lasting_requirement(bundle) {
        if !satisfies(&staged.new_copy(), &requirement) {
            return Err(MacError::OtherSigner);
        }
    }
    Ok(staged)
}

impl Staged {
    fn new_copy(&self) -> PathBuf {
        self.folder.join(APP)
    }

    /// Where the old copy will be after the swap.
    pub fn kept(&self) -> PathBuf {
        self.new_copy()
    }

    /// Whether macOS will ask the user to allow the new copy things again.
    pub fn asks_again(&self) -> Option<AsksAgain> {
        // A copy that had something to lose only gives way to one that keeps
        // it; see [`stage`].
        forgets_permissions(&self.bundle).then(|| {
            if forgets_permissions(&self.new_copy()) {
                AsksAgain::EveryTime
            } else {
                AsksAgain::LastTime
            }
        })
    }

    /// The step that counts. After an error the old copy is where it was.
    pub fn swap(mut self) -> Result<Swapped, MacError> {
        let new = self.new_copy();
        exchange(&new, &self.bundle).map_err(MacError::Swap)?;
        self.done = true;
        Ok(Swapped {
            bundle: self.bundle.clone(),
            kept: new,
        })
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        if !self.done {
            let _ = fs::remove_dir_all(&self.folder);
        }
    }
}

impl Swapped {
    /// Changes places again, for an update that cannot be finished after all.
    pub fn undo(self) -> Result<(), MacError> {
        exchange(&self.kept, &self.bundle).map_err(MacError::Swap)?;
        remove_kept(&self.bundle, &self.kept);
        Ok(())
    }

    /// The detached command that opens the new copy once process `pid` has
    /// ended, and puts the old one back if the new one does not come up.
    ///
    /// `pending` and `running` are the two files of [`crate::pending`]. While
    /// the first exists the new copy is not up yet. Once the second names a
    /// process there is no hurry, because macOS may be asking the user for the
    /// keychain password; only if that process ends is the update undone.
    pub fn reopen_command(&self, pid: u32, pending: &Path, running: &Path) -> Command {
        self.helper(
            pid,
            pending,
            running,
            Path::new("/usr/bin/open"),
            START_SECONDS,
        )
    }

    fn helper(
        &self,
        pid: u32,
        pending: &Path,
        running: &Path,
        opener: &Path,
        patience: u32,
    ) -> Command {
        const SCRIPT: &str = r#"
old=$1 bundle=$2 kept=$3 pending=$4 running=$5 opener=$6 patience=$7
undo() {
  mv "$bundle" "$kept.failed" && mv "$kept" "$bundle" && "$opener" -n "$bundle"
  exit
}
i=0
while kill -0 "$old" 2>/dev/null; do
  [ "$i" -lt 150 ] || exit 0
  sleep 0.2
  i=$((i + 1))
done
"$opener" -n "$bundle" || undo
i=0
while [ -e "$pending" ]; do
  if new=$(cat "$running" 2>/dev/null) && [ -n "$new" ]; then
    kill -0 "$new" 2>/dev/null || { [ ! -e "$pending" ] || undo; }
  else
    [ "$i" -lt "$patience" ] || undo
    i=$((i + 1))
  fi
  sleep 1
done
"#;
        let mut command = quiet("/bin/sh");
        command
            .args(["-c", SCRIPT, "remu-update"])
            .arg(pid.to_string())
            .args([&self.bundle, &self.kept])
            .args([pending, running, opener])
            .arg(patience.to_string());
        // A Ctrl-C meant for a Remu started from a shell must not end it.
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        command
    }
}

/// Clears away what an update of `bundle` kept or left. Only ever a folder of
/// this module's own making beside that bundle.
pub fn remove_kept(bundle: &Path, kept: &Path) {
    let Some(folder) = kept.parent() else { return };
    let ours = folder.parent() == bundle.parent()
        && folder
            .file_name()
            .and_then(OsStr::to_str)
            .is_some_and(|name| name.starts_with(STAGING_PREFIX));
    if !ours {
        tracing::warn!(path = %kept.display(), "not a folder an update made; left alone");
        return;
    }
    if let Err(err) = fs::remove_dir_all(folder) {
        tracing::warn!(%err, path = %folder.display(), "could not clear away the version before");
    }
}

/// Whether macOS will treat an update of this copy as a different program,
/// and forget that it may record the screen and use the keyboard and mouse.
pub fn forgets_permissions(bundle: &Path) -> bool {
    lasting_requirement(bundle).is_none()
}

/// What macOS remembers this program's permissions by, if a later build can
/// meet it too.
///
/// That is its "designated requirement". For a program signed with a
/// certificate it names the certificate. An ad-hoc signature has none, and
/// then it is the hash of this one build, which no other can have.
fn lasting_requirement(bundle: &Path) -> Option<String> {
    let output = quiet("/usr/bin/codesign")
        .args(["-d", "-r-"])
        .arg(bundle)
        .stdout(Stdio::piped())
        .output()
        .ok()?;
    let text = String::from_utf8(output.stdout).ok()?;
    let requirement = text
        .lines()
        .find_map(|line| line.trim_start_matches("# ").strip_prefix("designated => "))?;
    let names_a_signer = requirement.contains("certificate") || requirement.contains("anchor");
    (names_a_signer && !requirement.contains("cdhash")).then(|| requirement.to_owned())
}

fn satisfies(app: &Path, requirement: &str) -> bool {
    // The equals sign says that this is the requirement and not a file's name.
    quiet("/usr/bin/codesign")
        .args(["--verify", "--deep", "--strict"])
        .arg(format!("-R={requirement}"))
        .arg(app)
        .status()
        .is_ok_and(|status| status.success())
}

fn make_staging(bundle: &Path) -> Result<PathBuf, MacError> {
    let parent = bundle
        .parent()
        .filter(|_| bundle.is_dir())
        .ok_or_else(|| MacError::NotAllowed(bundle.to_path_buf()))?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_nanos());
    let folder = parent.join(format!("{STAGING_PREFIX}{}-{stamp}", std::process::id()));
    fs::create_dir(&folder).map_err(|err| match err.kind() {
        io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem => {
            MacError::NotAllowed(parent.to_path_buf())
        }
        _ => MacError::Io(err),
    })?;
    Ok(folder)
}

/// A mounted disk image, unmounted when dropped.
struct Mounted {
    at: PathBuf,
}

impl Mounted {
    fn attach(image: &Path, at: &Path) -> Result<Self, MacError> {
        fs::create_dir(at)?;
        // Out of Finder's sight, and in our own folder, not in /Volumes where
        // the name may be taken by an image the user has open.
        let output = quiet("/usr/bin/hdiutil")
            .args(["attach", "-readonly", "-nobrowse", "-noautoopen", "-quiet"])
            .arg("-mountpoint")
            .arg(at)
            .arg(image)
            .stderr(Stdio::piped())
            .output()?;
        if !output.status.success() {
            let why = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            return Err(MacError::Image(why));
        }
        Ok(Self {
            at: at.to_path_buf(),
        })
    }
}

impl Drop for Mounted {
    fn drop(&mut self) {
        // Spotlight may be looking at it still, which is what -force is for.
        for force in [None, Some("-force")] {
            let detached = quiet("/usr/bin/hdiutil")
                .args(["detach", "-quiet"])
                .args(force)
                .arg(&self.at)
                .status();
            if detached.is_ok_and(|status| status.success()) {
                return;
            }
        }
        tracing::warn!(at = %self.at.display(), "the update's disk image is still mounted");
    }
}

/// That the copy is the program and version it should be, that it is whole,
/// and that this Mac can run it.
fn inspect(app: &Path, want: Expected<'_>) -> Result<(), MacError> {
    let plist = app.join("Contents/Info.plist");
    if plist_value(&plist, "CFBundleIdentifier").as_deref() != Some(want.identifier) {
        return Err(MacError::WrongApp);
    }
    let version = plist_value(&plist, "CFBundleShortVersionString");
    if version.and_then(|text| Version::parse(&text)) != Some(want.version) {
        return Err(MacError::WrongApp);
    }
    let whole = quiet("/usr/bin/codesign")
        .args(["--verify", "--deep", "--strict"])
        .arg(app)
        .status()?;
    if !whole.success() {
        return Err(MacError::Damaged);
    }
    let name = plist_value(&plist, "CFBundleExecutable").ok_or(MacError::WrongApp)?;
    if !says_version(&app.join("Contents/MacOS").join(name), want.version) {
        return Err(MacError::DoesNotRun);
    }
    Ok(())
}

fn plist_value(plist: &Path, key: &str) -> Option<String> {
    let output = quiet("/usr/bin/plutil")
        .args(["-extract", key, "raw", "-o", "-"])
        .arg(plist)
        .stdout(Stdio::piped())
        .output()
        .ok()?;
    let text = String::from_utf8(output.stdout).ok()?;
    output.status.success().then(|| text.trim().to_owned())
}

/// Runs `exe --version`, which touches nothing of the user's, and looks for
/// the version in what it prints.
fn says_version(exe: &Path, want: Version) -> bool {
    let child = quiet(exe)
        .arg("--version")
        .stdout(Stdio::piped())
        .spawn()
        .inspect_err(|err| tracing::warn!(%err, "the new version does not start"));
    let Ok(mut child) = child else { return false };
    let since = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if since.elapsed() < TRY_OUT => {
                std::thread::sleep(Duration::from_millis(50));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
    // It printed one line, which fits in the pipe, so waiting first is safe.
    let Ok(output) = child.wait_with_output() else {
        return false;
    };
    let said = String::from_utf8_lossy(&output.stdout);
    output.status.success()
        && said
            .split_whitespace()
            .any(|word| Version::parse(word) == Some(want))
}

/// Two directories change places. Both must be on one volume.
fn exchange(a: &Path, b: &Path) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        use rustix::fs::{renameat_with, RenameFlags, CWD};
        match renameat_with(CWD, a, CWD, b, RenameFlags::EXCHANGE) {
            // A volume that cannot do it in one step, such as HFS+ or a share.
            Err(rustix::io::Errno::NOTSUP | rustix::io::Errno::INVAL) => {}
            done => return Ok(done?),
        }
    }
    exchange_in_steps(a, b)
}

/// The same with three renames, each of which is taken back if the next fails.
fn exchange_in_steps(a: &Path, b: &Path) -> io::Result<()> {
    let aside = a.with_extension("aside");
    fs::rename(b, &aside)?;
    if let Err(err) = fs::rename(a, b) {
        fs::rename(&aside, b)?;
        return Err(err);
    }
    fs::rename(&aside, a)
}

fn quiet(program: impl AsRef<OsStr>) -> Command {
    let mut command = Command::new(program);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// Never the real identifier: LaunchServices must not learn of these.
    const ID: &str = "dev.remu.update-test";

    /// A bundle whose program is a script that knows its version.
    fn bundle(at: &Path, version: &str, script: &str) {
        let macos = at.join("Contents/MacOS");
        fs::create_dir_all(&macos).unwrap();
        fs::write(
            at.join("Contents/Info.plist"),
            format!(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>{ID}</string>
<key>CFBundleExecutable</key><string>remu</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleShortVersionString</key><string>{version}</string>
</dict></plist>"#
            ),
        )
        .unwrap();
        let exe = macos.join("remu");
        fs::write(&exe, script).unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn says(version: &str) -> String {
        format!("#!/bin/sh\necho Remu {version}\n")
    }

    fn version_of(app: &Path) -> String {
        let plist = fs::read_to_string(app.join("Contents/Info.plist")).unwrap();
        let after = plist.split("ShortVersionString</key><string>").nth(1);
        after.unwrap().split('<').next().unwrap().to_owned()
    }

    fn staged(parent: &Path, script: &str) -> Staged {
        let installed = parent.join(APP);
        bundle(&installed, "0.3.0", &says("0.3.0"));
        let staged = Staged {
            folder: make_staging(&installed).unwrap(),
            bundle: installed,
            done: false,
        };
        bundle(&staged.new_copy(), "0.4.0", script);
        staged
    }

    fn entries(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn the_new_copy_takes_the_place_and_the_old_one_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let swapped = staged(dir.path(), &says("0.4.0")).swap().unwrap();
        assert_eq!(version_of(&swapped.bundle), "0.4.0");
        assert_eq!(version_of(&swapped.kept), "0.3.0");
        remove_kept(&swapped.bundle, &swapped.kept);
        assert_eq!(entries(dir.path()), [APP]);
        assert_eq!(version_of(&swapped.bundle), "0.4.0");
    }

    #[test]
    fn changing_places_works_the_same_in_three_steps() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a.app"), dir.path().join("b.app"));
        bundle(&a, "0.4.0", "");
        bundle(&b, "0.3.0", "");
        exchange_in_steps(&a, &b).unwrap();
        assert_eq!(version_of(&a), "0.3.0");
        assert_eq!(version_of(&b), "0.4.0");
        assert_eq!(entries(dir.path()), ["a.app", "b.app"]);
    }

    #[test]
    fn a_swap_that_fails_half_way_leaves_the_old_copy_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let (missing, b) = (dir.path().join("missing.app"), dir.path().join("b.app"));
        bundle(&b, "0.3.0", "");
        assert!(exchange_in_steps(&missing, &b).is_err());
        assert!(exchange(&missing, &b).is_err());
        assert_eq!(version_of(&b), "0.3.0");
        assert_eq!(entries(dir.path()), ["b.app"]);
    }

    #[test]
    fn an_update_given_up_before_the_swap_leaves_nothing_behind() {
        let dir = tempfile::tempdir().unwrap();
        drop(staged(dir.path(), &says("0.4.0")));
        assert_eq!(entries(dir.path()), [APP]);
        assert_eq!(version_of(&dir.path().join(APP)), "0.3.0");
    }

    #[test]
    fn a_swap_can_be_taken_back() {
        let dir = tempfile::tempdir().unwrap();
        let swapped = staged(dir.path(), &says("0.4.0")).swap().unwrap();
        swapped.undo().unwrap();
        assert_eq!(version_of(&dir.path().join(APP)), "0.3.0");
        assert_eq!(entries(dir.path()), [APP]);
    }

    #[test]
    fn a_folder_this_account_cannot_write_to_is_refused_up_front() {
        let dir = tempfile::tempdir().unwrap();
        let locked = dir.path().join("Applications");
        bundle(&locked.join(APP), "0.3.0", "");
        assert!(can_replace(&locked.join(APP)).is_ok());
        assert_eq!(entries(&locked), [APP], "looking leaves no trace");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
        let refused = can_replace(&locked.join(APP));
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            matches!(refused, Err(MacError::NotAllowed(_))),
            "{refused:?}"
        );
        assert!(can_replace(&dir.path().join("Nowhere.app")).is_err());
    }

    #[test]
    fn only_a_folder_an_update_made_is_ever_removed() {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join(APP);
        bundle(&app, "0.4.0", "");
        let precious = dir.path().join("Documents/Remu.app");
        bundle(&precious, "0.3.0", "");
        let elsewhere = dir.path().join("Documents/.Remu-update-1/Remu.app");
        bundle(&elsewhere, "0.3.0", "");
        for not_ours in [&precious, &elsewhere, &app, Path::new("/")] {
            remove_kept(&app, not_ours);
        }
        assert!(precious.exists() && elsewhere.exists() && app.exists());
    }

    /// Runs the helper to its end with a stand-in for `open` that notes what
    /// it was asked to open and then does `opens`.
    fn reopened(dir: &Path, swapped: &Swapped, opens: &str) -> Vec<String> {
        let (pending, running) = (dir.join("pending"), dir.join("running"));
        fs::write(&pending, "").unwrap();
        let opener = dir.join("open");
        let log = dir.join("opened");
        fs::write(
            &opener,
            format!(
                "#!/bin/sh\nPENDING='{}' RUNNING='{}'\n\
                 v=$(sed -n 's/.*VersionString<.key><string>\\([^<]*\\).*/\\1/p' \"$2/Contents/Info.plist\")\n\
                 echo \"$1 $v\" >> '{}'\n{opens}\n",
                pending.display(),
                running.display(),
                log.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&opener, fs::Permissions::from_mode(0o755)).unwrap();
        // The copy being replaced: it takes a moment to quit.
        let mut old = Command::new("/bin/sleep").arg("0.5").spawn().unwrap();
        let mut helper = swapped
            .helper(old.id(), &pending, &running, &opener, 2)
            .spawn()
            .unwrap();
        old.wait().unwrap();
        assert!(helper.wait().unwrap().success());
        let opened = fs::read_to_string(log).unwrap();
        opened.lines().map(str::to_owned).collect()
    }

    #[test]
    fn a_new_copy_that_comes_up_stays() {
        let dir = tempfile::tempdir().unwrap();
        let swapped = staged(dir.path(), "").swap().unwrap();
        let opened = reopened(dir.path(), &swapped, r#"rm "$PENDING""#);
        assert_eq!(opened, ["-n 0.4.0"]);
        assert_eq!(version_of(&swapped.bundle), "0.4.0");
        assert_eq!(version_of(&swapped.kept), "0.3.0", "the new copy clears it");
    }

    #[test]
    fn a_new_copy_that_dies_at_its_start_is_replaced_by_the_old_one() {
        let dir = tempfile::tempdir().unwrap();
        let swapped = staged(dir.path(), "").swap().unwrap();
        // It gets far enough to say who it is, then ends. The old copy, back
        // in its place, settles the matter as it always would.
        let opens =
            r#"[ "$v" = 0.4.0 ] || { rm "$PENDING"; exit; }; sleep 0.1 & echo $! > "$RUNNING""#;
        let opened = reopened(dir.path(), &swapped, opens);
        assert_eq!(opened, ["-n 0.4.0", "-n 0.3.0"]);
        assert_eq!(version_of(&swapped.bundle), "0.3.0");
    }

    #[test]
    fn a_new_copy_that_never_shows_itself_is_replaced_by_the_old_one() {
        let dir = tempfile::tempdir().unwrap();
        for opens in ["exit 0", "[ \"$v\" = 0.3.0 ]"] {
            let place = tempfile::tempdir_in(dir.path()).unwrap();
            let swapped = staged(place.path(), "").swap().unwrap();
            let opened = reopened(place.path(), &swapped, opens);
            assert_eq!(opened, ["-n 0.4.0", "-n 0.3.0"], "{opens}");
            assert_eq!(version_of(&swapped.bundle), "0.3.0");
        }
    }

    #[test]
    fn a_new_copy_waiting_for_the_user_is_given_time() {
        let dir = tempfile::tempdir().unwrap();
        let swapped = staged(dir.path(), "").swap().unwrap();
        // Longer than the two seconds this helper waits for a sign of life.
        let opens = r#"(sleep 4; rm "$PENDING"; sleep 1) & echo $! > "$RUNNING""#;
        let opened = reopened(dir.path(), &swapped, opens);
        assert_eq!(opened, ["-n 0.4.0"]);
        assert_eq!(version_of(&swapped.bundle), "0.4.0");
    }

    #[test]
    fn a_program_is_asked_its_version_and_believed_only_if_it_says_the_right_one() {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join(APP);
        let exe = app.join("Contents/MacOS/remu");
        let want = Version::new(0, 4, 0);
        for (script, expected) in [
            (says("0.4.0"), true),
            (says("0.3.0"), false),
            (says("0.4.01"), false),
            ("#!/bin/sh\necho Remu 0.4.0; exit 3\n".to_owned(), false),
            ("#!/no/such/interpreter\n".to_owned(), false),
        ] {
            bundle(&app, "0.4.0", &script);
            assert_eq!(says_version(&exe, want), expected, "{script}");
        }
    }

    #[cfg(target_os = "macos")]
    mod on_a_mac {
        use super::*;

        const WANT: Expected<'_> = Expected {
            identifier: ID,
            version: Version::new(0, 4, 0),
        };

        fn sign(app: &Path) {
            let signed = quiet("/usr/bin/codesign")
                .args(["--force", "--sign", "-"])
                .arg(app)
                .status()
                .unwrap();
            assert!(signed.success());
        }

        #[test]
        fn a_bundle_is_accepted_only_as_the_program_and_version_that_was_signed() {
            let dir = tempfile::tempdir().unwrap();
            let app = dir.path().join(APP);
            bundle(&app, "0.4.0", &says("0.4.0"));
            assert!(
                matches!(inspect(&app, WANT), Err(MacError::Damaged)),
                "not signed at all"
            );
            sign(&app);
            inspect(&app, WANT).unwrap();

            let other = Expected {
                identifier: "com.example.other",
                ..WANT
            };
            assert!(matches!(inspect(&app, other), Err(MacError::WrongApp)));
            let newer = Expected {
                version: Version::new(0, 5, 0),
                ..WANT
            };
            assert!(matches!(inspect(&app, newer), Err(MacError::WrongApp)));

            fs::write(app.join("Contents/Info.plist.extra"), "x").unwrap();
            assert!(inspect(&app, WANT).is_err(), "changed after signing");
        }

        /// Something on every Mac that is signed with a certificate.
        const CALCULATOR: &str = "/System/Applications/Calculator.app";

        #[test]
        fn an_ad_hoc_signature_is_known_not_to_keep_permissions() {
            let dir = tempfile::tempdir().unwrap();
            let app = dir.path().join(APP);
            bundle(&app, "0.4.0", &says("0.4.0"));
            assert!(forgets_permissions(&app), "not signed");
            sign(&app);
            assert!(forgets_permissions(&app), "signed ad hoc");
            assert!(!forgets_permissions(Path::new(CALCULATOR)));
        }

        #[test]
        fn only_the_same_signer_meets_what_a_certificate_asks_for() {
            let dir = tempfile::tempdir().unwrap();
            let app = dir.path().join(APP);
            bundle(&app, "0.4.0", &says("0.4.0"));
            sign(&app);
            let requirement = lasting_requirement(Path::new(CALCULATOR)).unwrap();
            assert!(satisfies(Path::new(CALCULATOR), &requirement));
            assert!(!satisfies(&app, &requirement));
            assert!(satisfies(&app, &format!("identifier \"{ID}\"")));
            assert!(!satisfies(&app, "this is not a requirement"));
        }

        #[test]
        #[ignore = "makes and mounts a disk image; run with: cargo test -p remu-update -- --ignored"]
        fn an_update_goes_from_a_disk_image_into_place() {
            let dir = tempfile::tempdir().unwrap();
            let source = dir.path().join("source");
            bundle(&source.join(APP), "0.4.0", "");
            // A real program: the signature of a script is kept beside it, in
            // attributes the image below would lose.
            let code = dir.path().join("remu.c");
            fs::write(
                &code,
                "#include <stdio.h>\nint main(void) { return puts(\"Remu 0.4.0\") < 0; }\n",
            )
            .unwrap();
            assert!(quiet("/usr/bin/cc")
                .arg("-o")
                .args([&source.join(APP).join("Contents/MacOS/remu"), &code])
                .status()
                .unwrap()
                .success());
            sign(&source.join(APP));
            let image = dir.path().join("Remu-0.4.0-macos-universal.dmg");
            // makehybrid and not create, which mounts what it makes and then
            // says "Resource busy" on some machines more often than not.
            let made = quiet("/usr/bin/hdiutil")
                .args(["makehybrid", "-hfs", "-hfs-volume-name", "Remu", "-o"])
                .args([&image, &source])
                .status()
                .unwrap();
            assert!(made.success());

            let applications = dir.path().join("Applications");
            let installed = applications.join(APP);
            bundle(&installed, "0.3.0", &says("0.3.0"));
            let staged = stage(&image, &installed, WANT).unwrap();
            assert_eq!(staged.asks_again(), Some(AsksAgain::EveryTime));
            let swapped = staged.swap().unwrap();
            assert_eq!(version_of(&installed), "0.4.0");
            assert_eq!(version_of(&swapped.kept), "0.3.0");
            remove_kept(&installed, &swapped.kept);
            assert_eq!(entries(&applications), [APP]);

            // A copy signed with a certificate does not give way to one that
            // is not: here Apple's, standing in for a signed Remu.
            let signed = applications.join("Signed.app");
            std::os::unix::fs::symlink(CALCULATOR, &signed).unwrap();
            assert!(matches!(
                stage(&image, &signed, WANT),
                Err(MacError::OtherSigner)
            ));
            fs::remove_file(&signed).unwrap();
            assert_eq!(entries(&applications), [APP]);

            // A damaged image changes nothing.
            fs::write(&image, "not a disk image").unwrap();
            assert!(matches!(
                stage(&image, &installed, WANT),
                Err(MacError::Image(_))
            ));
            assert_eq!(entries(&applications), [APP]);
        }
    }
}
