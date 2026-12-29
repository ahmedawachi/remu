//! Getting a Mac ready to be controlled.
//!
//! macOS will not let Remu share the screen or move the pointer until the user
//! switches it on in System Settings, and two things make that hard to get
//! right. Screen recording only takes effect after Remu is relaunched, and a
//! copy run from the disk image (or from App Translocation's hidden read-only
//! copy) is given permissions that are gone the next time it starts.
//!
//! Every decision here is a pure function of values the shell gathers itself —
//! the permission states, the executable's path, this process's id — so the
//! views can be drawn from an injected [`crate::state::AppState`] and the logic
//! is tested without a Mac, a bundle or a privacy database.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use remu_input::permissions::PermissionState;

use crate::state::PermissionsUi;

/// Where the copy offered by "Move to Applications" is put.
pub const APPLICATIONS_COPY: &str = "/Applications/Remu.app";

/// One of the two permissions the card has a row for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Permission {
    ScreenRecording,
    Accessibility,
}

impl Permission {
    /// In the order the card lists them: without the picture there is nothing
    /// to click on, so screen recording comes first.
    pub const ALL: [Permission; 2] = [Permission::ScreenRecording, Permission::Accessibility];
}

/// Where the running copy of Remu lives, which decides whether the
/// permissions given to it will last and whether it can relaunch itself.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum AppLocation {
    /// Inside a `.app` bundle somewhere it will still be after a restart.
    Installed(PathBuf),
    /// Inside a `.app` on a mounted disk image or in App Translocation, where
    /// macOS forgets what was granted as soon as the copy stops running.
    Transient(PathBuf),
    /// Not inside a bundle at all: a binary run straight from a build
    /// directory, which `open` cannot relaunch.
    #[default]
    Loose,
}

impl AppLocation {
    /// The bundle to hand to `open` when relaunching, if there is one.
    pub fn bundle(&self) -> Option<&Path> {
        match self {
            AppLocation::Installed(path) | AppLocation::Transient(path) => Some(path),
            AppLocation::Loose => None,
        }
    }
}

/// Works out where the executable at `exe` is running from.
pub fn locate(exe: &Path) -> AppLocation {
    let Some(bundle) = bundle_of(exe) else {
        return AppLocation::Loose;
    };
    if is_transient(bundle) {
        AppLocation::Transient(bundle.to_path_buf())
    } else {
        AppLocation::Installed(bundle.to_path_buf())
    }
}

/// The `.app` directory an executable sits in, from the fixed layout
/// `Name.app/Contents/MacOS/binary`. Anything looser is not a bundle that
/// LaunchServices would open.
fn bundle_of(exe: &Path) -> Option<&Path> {
    let macos = exe.parent()?;
    let contents = macos.parent()?;
    let bundle = contents.parent()?;
    let is_bundle = macos.file_name()? == "MacOS"
        && contents.file_name()? == "Contents"
        && bundle.extension()? == "app";
    is_bundle.then_some(bundle)
}

/// A disk image mounts under `/Volumes`, and Gatekeeper runs a quarantined app
/// it has not seen moved from a random path containing `AppTranslocation`.
fn is_transient(bundle: &Path) -> bool {
    bundle.starts_with("/Volumes")
        || bundle
            .components()
            .any(|part| part.as_os_str() == "AppTranslocation")
}

/// Whether a permission in this state is one the user still has to switch on.
///
/// Only an explicit denial counts. "Not required" is every Windows and Linux
/// machine, and "unknown" is a platform that cannot answer in advance, where
/// asking the user to grant something they cannot find is the very nag this
/// card exists to replace.
pub fn needs_granting(state: PermissionState) -> bool {
    state == PermissionState::Denied
}

/// The setup state the shell keeps for one launch.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MacSetup {
    pub location: AppLocation,
    /// "Not now" was pressed. Lasts until the next launch, deliberately: a
    /// Mac that is never controlled should not be nagged, but one that is
    /// should not lose the card forever to a stray click.
    pub hidden: bool,
    /// "Allow screen recording" was done, by a click or by itself. macOS
    /// applies it only to the next launch, so from then on the card offers to
    /// reopen Remu.
    pub screen_recording_requested: bool,
    /// "Allow accessibility" was done, by a click or by itself. Tracked so
    /// the automatic chain asks once per launch and never loops.
    pub accessibility_requested: bool,
    /// When a connection attempt last opened a pane by itself, for
    /// [`KNOCK_COOLDOWN`].
    pub knock_opened_at: Option<Instant>,
    /// Copying into Applications failed, so the card shows how to do it by
    /// hand instead of a button that would fail again.
    pub move_failed: bool,
}

/// Whether any permission still has to be switched on.
pub fn anything_missing(permissions: &PermissionsUi) -> bool {
    Permission::ALL
        .into_iter()
        .any(|p| needs_granting(permissions.state(p)))
}

/// Whether the home screen shows the setup card.
pub fn card_visible(permissions: &PermissionsUi, setup: &MacSetup) -> bool {
    anything_missing(permissions) && !setup.hidden
}

/// Whether the status bar carries the small reminder that brings the card
/// back. Exactly when the card is hidden but would otherwise show.
pub fn reminder_visible(permissions: &PermissionsUi, setup: &MacSetup) -> bool {
    anything_missing(permissions) && setup.hidden
}

/// Whether the card leads with "Move Remu to Applications first".
pub fn offers_move(setup: &MacSetup) -> bool {
    matches!(setup.location, AppLocation::Transient(_))
}

/// Whether Settings offers the "open by itself" checkbox: only where the
/// platform has these permissions at all, which leaves Windows and Linux
/// exactly as they were.
pub fn has_mac_permissions(permissions: &PermissionsUi) -> bool {
    Permission::ALL.into_iter().any(|p| {
        matches!(
            permissions.state(p),
            PermissionState::Granted | PermissionState::Denied
        )
    })
}

/// How long after the window first shows before the launch chain opens
/// anything, so the card is already on screen behind System Settings.
pub const LAUNCH_DELAY: Duration = Duration::from_secs(1);

/// The least time between two panes opened because someone asked to control
/// this Mac, so a caller retrying does not keep throwing the window up.
pub const KNOCK_COOLDOWN: Duration = Duration::from_secs(60);

/// What the launch chain does on this frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChainStep {
    /// Nothing to open by itself: switched off, already asked this launch,
    /// waiting for accessibility to be switched on, or nothing missing.
    Idle,
    /// Something to open, but not for this much longer.
    Wait(Duration),
    /// Ask for this permission and open its pane now.
    Open(Permission),
}

/// The automatic chain at launch: accessibility first, then, once it has
/// been switched on, screen recording.
///
/// Accessibility goes first because it takes effect at once, so the live
/// re-check sees it turn on and moves the user straight to the next pane;
/// screen recording ends with a relaunch, which would cut the chain short.
/// Each permission is asked for once per launch, whoever asked, so a user who
/// closes System Settings is not chased by it.
pub fn launch_chain(
    permissions: &PermissionsUi,
    setup: &MacSetup,
    auto_open: bool,
    shown_for: Duration,
) -> ChainStep {
    if !auto_open {
        return ChainStep::Idle;
    }
    let next = if needs_granting(permissions.accessibility) {
        (!setup.accessibility_requested).then_some(Permission::Accessibility)
    } else if needs_granting(permissions.screen_recording) {
        (!setup.screen_recording_requested).then_some(Permission::ScreenRecording)
    } else {
        None
    };
    match next {
        None => ChainStep::Idle,
        Some(permission) if shown_for >= LAUNCH_DELAY => ChainStep::Open(permission),
        Some(_) => ChainStep::Wait(LAUNCH_DELAY - shown_for),
    }
}

/// The pane to open because someone just asked to control this Mac, if any.
///
/// Unlike the launch chain this ignores "Not now" and runs again after the
/// chain has: someone is trying to control this Mac right now, so the user
/// clearly wants it to be controllable. Screen recording first, because
/// without it the session cannot start at all. Limited to once per
/// [`KNOCK_COOLDOWN`].
pub fn knock_opens(
    permissions: &PermissionsUi,
    last_opened: Option<Instant>,
    now: Instant,
) -> Option<Permission> {
    let missing = Permission::ALL
        .into_iter()
        .find(|p| needs_granting(permissions.state(*p)))?;
    match last_opened {
        Some(at) if now.saturating_duration_since(at) < KNOCK_COOLDOWN => None,
        _ => Some(missing),
    }
}

/// "Not now": hide the card for this launch and stop opening System Settings
/// by itself at launch for good. The caller persists `settings`.
pub fn not_now(setup: &mut MacSetup, settings: &mut remu_proto::Settings) {
    setup.hidden = true;
    settings.mac_setup_auto_open = false;
}

/// What the card offers once screen recording has been asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reopen {
    /// Nothing to reopen for: not asked yet, or already in effect.
    NotNeeded,
    /// A "Reopen Remu" button that relaunches the bundle.
    Button,
    /// No bundle to relaunch, so the user is told to quit and reopen.
    ByHand,
}

pub fn reopen(permissions: &PermissionsUi, setup: &MacSetup) -> Reopen {
    if !setup.screen_recording_requested || !needs_granting(permissions.screen_recording) {
        Reopen::NotNeeded
    } else if setup.location.bundle().is_some() {
        Reopen::Button
    } else {
        Reopen::ByHand
    }
}

/// How long the relaunch helper waits for this process to exit before giving
/// up: fifty polls, a fifth of a second apart.
const WAIT_POLLS: u32 = 50;

/// The detached command that opens `bundle` once process `pid` has exited.
///
/// It waits for the exit instead of sleeping a fixed second, because the only
/// safe moment to open a fresh copy is when the old one is gone: `-n` makes
/// LaunchServices start a new instance even if it still thinks the old one is
/// alive, and starting it any earlier would leave two Remus sharing one
/// identity. If this process outlives the wait, the helper opens nothing,
/// which leaves one copy running rather than two.
///
/// The pid and the path travel as positional arguments, never spliced into
/// the script, so a bundle path with quotes or spaces cannot break out of it.
pub fn relaunch_command(pid: u32, bundle: &Path) -> Command {
    let script = format!(
        "i=0; while [ \"$i\" -lt {WAIT_POLLS} ]; do \
         kill -0 \"$1\" 2>/dev/null || exec /usr/bin/open -n \"$2\"; \
         sleep 0.2; i=$((i + 1)); done"
    );
    let mut command = Command::new("/bin/sh");
    command
        .arg("-c")
        .arg(script)
        .arg("remu-relaunch")
        .arg(pid.to_string())
        .arg(bundle);
    detach(&mut command);
    command
}

/// The command that copies the running bundle into Applications.
///
/// `--noqtn` drops the quarantine flag on the copy. With it, Gatekeeper would
/// translocate the copy too — it only stops once the user has moved the app
/// themselves in Finder — and the permissions would be lost all over again.
/// The flag only marks where the bundle came from: this is the same code the
/// user has already opened.
pub fn copy_command(from: &Path, to: &Path) -> Command {
    let mut command = Command::new("/usr/bin/ditto");
    command.arg("--noqtn").arg(from).arg(to);
    command
}

/// Cuts a helper loose from Remu: no inherited terminal, and its own process
/// group, so the Ctrl-C that stops a Remu started from a shell does not also
/// stop the helper that was meant to outlive it.
fn detach(command: &mut Command) {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    fn permissions(screen: PermissionState, accessibility: PermissionState) -> PermissionsUi {
        PermissionsUi {
            screen_recording: screen,
            accessibility,
        }
    }

    fn installed() -> MacSetup {
        MacSetup {
            location: AppLocation::Installed("/Applications/Remu.app".into()),
            ..MacSetup::default()
        }
    }

    #[test]
    fn finds_the_bundle_of_an_app_installed_in_applications() {
        assert_eq!(
            locate(Path::new("/Applications/Remu.app/Contents/MacOS/remu")),
            AppLocation::Installed("/Applications/Remu.app".into())
        );
    }

    #[test]
    fn treats_a_copy_on_a_mounted_disk_image_as_transient() {
        assert_eq!(
            locate(Path::new(
                "/Volumes/Remu 0.2.0/Remu.app/Contents/MacOS/remu"
            )),
            AppLocation::Transient("/Volumes/Remu 0.2.0/Remu.app".into())
        );
    }

    #[test]
    fn treats_an_app_translocation_copy_as_transient() {
        let exe = "/private/var/folders/x1/abc/T/AppTranslocation/4F2C-91D0/d/Remu.app/Contents/MacOS/remu";
        assert!(matches!(
            locate(Path::new(exe)),
            AppLocation::Transient(path) if path.ends_with("d/Remu.app")
        ));
    }

    #[test]
    fn a_folder_merely_named_like_a_volume_is_not_a_disk_image() {
        assert_eq!(
            locate(Path::new("/Users/a/Volumes/Remu.app/Contents/MacOS/remu")),
            AppLocation::Installed("/Users/a/Volumes/Remu.app".into())
        );
    }

    #[test]
    fn a_binary_outside_a_bundle_cannot_be_relaunched_by_open() {
        assert_eq!(
            locate(Path::new("/Users/a/remu/target/release/remu")),
            AppLocation::Loose
        );
        // Run from a disk image but not inside a bundle: there is nothing to
        // copy into Applications, so it is not offered as a move either.
        assert_eq!(locate(Path::new("/Volumes/stick/remu")), AppLocation::Loose);
        assert_eq!(locate(Path::new("remu")), AppLocation::Loose);
        assert_eq!(
            locate(Path::new("C:\\Program Files\\Remu\\remu.exe")),
            AppLocation::Loose
        );
    }

    #[test]
    fn a_bundle_needs_the_exact_contents_macos_layout() {
        assert_eq!(
            locate(Path::new("/Applications/Remu.app/Contents/Resources/remu")),
            AppLocation::Loose
        );
        assert_eq!(
            locate(Path::new("/Applications/Remu/Contents/MacOS/remu")),
            AppLocation::Loose
        );
    }

    #[test]
    fn only_a_denied_permission_asks_the_user_for_anything() {
        assert!(needs_granting(PermissionState::Denied));
        assert!(!needs_granting(PermissionState::Granted));
        assert!(!needs_granting(PermissionState::NotRequired));
        assert!(!needs_granting(PermissionState::Unknown));
    }

    #[test]
    fn windows_and_linux_never_see_the_card_or_the_reminder() {
        for screen in [PermissionState::NotRequired, PermissionState::Unknown] {
            let p = permissions(screen, PermissionState::NotRequired);
            for hidden in [false, true] {
                let setup = MacSetup {
                    hidden,
                    ..MacSetup::default()
                };
                assert!(!card_visible(&p, &setup));
                assert!(!reminder_visible(&p, &setup));
            }
        }
    }

    #[test]
    fn a_mac_missing_either_permission_shows_the_card() {
        let setup = installed();
        assert!(card_visible(
            &permissions(PermissionState::Denied, PermissionState::Granted),
            &setup
        ));
        assert!(card_visible(
            &permissions(PermissionState::Granted, PermissionState::Denied),
            &setup
        ));
        assert!(!card_visible(
            &permissions(PermissionState::Granted, PermissionState::Granted),
            &setup
        ));
    }

    #[test]
    fn not_now_swaps_the_card_for_the_status_bar_reminder() {
        let p = permissions(PermissionState::Denied, PermissionState::Denied);
        let mut setup = installed();
        assert!(card_visible(&p, &setup) && !reminder_visible(&p, &setup));
        setup.hidden = true;
        assert!(!card_visible(&p, &setup) && reminder_visible(&p, &setup));
    }

    #[test]
    fn the_reminder_goes_once_everything_is_allowed() {
        let setup = MacSetup {
            hidden: true,
            ..installed()
        };
        let p = permissions(PermissionState::Granted, PermissionState::Granted);
        assert!(!reminder_visible(&p, &setup));
    }

    #[test]
    fn reopen_is_offered_only_after_screen_recording_was_asked_for() {
        let p = permissions(PermissionState::Denied, PermissionState::Granted);
        let mut setup = installed();
        assert_eq!(reopen(&p, &setup), Reopen::NotNeeded);
        setup.screen_recording_requested = true;
        assert_eq!(reopen(&p, &setup), Reopen::Button);
    }

    #[test]
    fn reopen_disappears_once_screen_recording_is_in_effect() {
        let setup = MacSetup {
            screen_recording_requested: true,
            ..installed()
        };
        let p = permissions(PermissionState::Granted, PermissionState::Denied);
        assert_eq!(reopen(&p, &setup), Reopen::NotNeeded);
    }

    #[test]
    fn a_loose_binary_is_told_to_quit_and_reopen_by_hand() {
        let setup = MacSetup {
            screen_recording_requested: true,
            location: AppLocation::Loose,
            ..MacSetup::default()
        };
        let p = permissions(PermissionState::Denied, PermissionState::Denied);
        assert_eq!(reopen(&p, &setup), Reopen::ByHand);
    }

    #[test]
    fn only_a_transient_copy_is_asked_to_move_to_applications() {
        assert!(!offers_move(&installed()));
        assert!(!offers_move(&MacSetup::default()));
        assert!(offers_move(&MacSetup {
            location: AppLocation::Transient("/Volumes/Remu/Remu.app".into()),
            ..MacSetup::default()
        }));
    }

    fn shown(seconds: u64) -> Duration {
        Duration::from_secs(seconds)
    }

    #[test]
    fn the_launch_chain_opens_accessibility_first_once_the_window_has_shown() {
        let p = permissions(PermissionState::Denied, PermissionState::Denied);
        let setup = installed();
        assert_eq!(
            launch_chain(&p, &setup, true, Duration::ZERO),
            ChainStep::Wait(LAUNCH_DELAY),
            "not before the card is on screen behind it"
        );
        assert_eq!(
            launch_chain(&p, &setup, true, shown(2)),
            ChainStep::Open(Permission::Accessibility)
        );
    }

    #[test]
    fn the_launch_chain_waits_for_accessibility_before_screen_recording() {
        let setup = MacSetup {
            accessibility_requested: true,
            ..installed()
        };
        let p = permissions(PermissionState::Denied, PermissionState::Denied);
        assert_eq!(launch_chain(&p, &setup, true, shown(30)), ChainStep::Idle);
        let p = permissions(PermissionState::Denied, PermissionState::Granted);
        assert_eq!(
            launch_chain(&p, &setup, true, shown(30)),
            ChainStep::Open(Permission::ScreenRecording),
            "switching accessibility on moves straight to the next pane"
        );
    }

    #[test]
    fn the_launch_chain_starts_at_screen_recording_when_accessibility_is_already_on() {
        let p = permissions(PermissionState::Denied, PermissionState::Granted);
        assert_eq!(
            launch_chain(&p, &installed(), true, shown(1)),
            ChainStep::Open(Permission::ScreenRecording)
        );
    }

    #[test]
    fn the_launch_chain_asks_for_each_permission_once_per_launch() {
        let setup = MacSetup {
            accessibility_requested: true,
            screen_recording_requested: true,
            ..installed()
        };
        for p in [
            permissions(PermissionState::Denied, PermissionState::Denied),
            permissions(PermissionState::Denied, PermissionState::Granted),
        ] {
            assert_eq!(launch_chain(&p, &setup, true, shown(60)), ChainStep::Idle);
        }
    }

    #[test]
    fn the_launch_chain_never_runs_when_switched_off_or_nothing_is_missing() {
        let missing = permissions(PermissionState::Denied, PermissionState::Denied);
        assert_eq!(
            launch_chain(&missing, &installed(), false, shown(5)),
            ChainStep::Idle
        );
        for p in [
            permissions(PermissionState::Granted, PermissionState::Granted),
            permissions(PermissionState::NotRequired, PermissionState::NotRequired),
            permissions(PermissionState::Unknown, PermissionState::NotRequired),
        ] {
            assert_eq!(
                launch_chain(&p, &MacSetup::default(), true, shown(5)),
                ChainStep::Idle
            );
        }
    }

    #[test]
    fn a_knock_opens_screen_recording_first_when_both_are_missing() {
        let now = Instant::now();
        let both = permissions(PermissionState::Denied, PermissionState::Denied);
        assert_eq!(
            knock_opens(&both, None, now),
            Some(Permission::ScreenRecording)
        );
        let only_input = permissions(PermissionState::Granted, PermissionState::Denied);
        assert_eq!(
            knock_opens(&only_input, None, now),
            Some(Permission::Accessibility)
        );
    }

    #[test]
    fn a_knock_opens_at_most_once_a_minute() {
        let p = permissions(PermissionState::Denied, PermissionState::Granted);
        let opened = Instant::now();
        assert_eq!(knock_opens(&p, Some(opened), opened + shown(59)), None);
        assert_eq!(
            knock_opens(&p, Some(opened), opened + KNOCK_COOLDOWN),
            Some(Permission::ScreenRecording)
        );
    }

    #[test]
    fn a_knock_opens_nothing_where_nothing_is_missing() {
        let now = Instant::now();
        for p in [
            permissions(PermissionState::Granted, PermissionState::Granted),
            permissions(PermissionState::NotRequired, PermissionState::NotRequired),
        ] {
            assert_eq!(knock_opens(&p, None, now), None);
        }
    }

    #[test]
    fn not_now_stops_the_launch_chain_for_good_but_not_a_knock() {
        let mut setup = installed();
        let mut settings = remu_proto::Settings::default();
        assert!(
            settings.mac_setup_auto_open,
            "on until someone says not now"
        );
        not_now(&mut setup, &mut settings);
        assert!(setup.hidden);
        assert!(!settings.mac_setup_auto_open, "persisted with the settings");

        let p = permissions(PermissionState::Denied, PermissionState::Denied);
        assert_eq!(
            launch_chain(&p, &setup, settings.mac_setup_auto_open, shown(5)),
            ChainStep::Idle
        );
        assert_eq!(
            knock_opens(&p, None, Instant::now()),
            Some(Permission::ScreenRecording),
            "someone trying to control this Mac still opens the pane"
        );
    }

    #[test]
    fn the_settings_checkbox_is_offered_only_where_the_permissions_exist() {
        assert!(has_mac_permissions(&permissions(
            PermissionState::Denied,
            PermissionState::Granted
        )));
        assert!(!has_mac_permissions(&permissions(
            PermissionState::NotRequired,
            PermissionState::NotRequired
        )));
        assert!(!has_mac_permissions(&permissions(
            PermissionState::Unknown,
            PermissionState::NotRequired
        )));
    }

    #[test]
    fn the_relaunch_waits_for_this_process_and_opens_a_fresh_copy() {
        let command = relaunch_command(4242, Path::new("/Applications/Remu.app"));
        assert_eq!(command.get_program(), OsStr::new("/bin/sh"));
        let args: Vec<&OsStr> = command.get_args().collect();
        assert_eq!(args[0], "-c");
        let script = args[1].to_string_lossy();
        assert!(script.contains("kill -0 \"$1\""), "{script}");
        assert!(script.contains("open -n \"$2\""), "{script}");
        assert_eq!(
            &args[2..],
            ["remu-relaunch", "4242", "/Applications/Remu.app"]
        );
    }

    #[test]
    fn a_hostile_bundle_path_cannot_reach_the_relaunch_script() {
        let path = "/Volumes/x\"; rm -rf ~; \"/Remu.app";
        let command = relaunch_command(1, Path::new(path));
        let args: Vec<&OsStr> = command.get_args().collect();
        assert!(
            !args[1].to_string_lossy().contains("rm -rf"),
            "the path is an argument, never part of the script"
        );
        assert_eq!(args[4], path);
    }

    #[test]
    fn the_copy_into_applications_drops_the_quarantine_flag() {
        let command = copy_command(
            Path::new("/Volumes/Remu/Remu.app"),
            Path::new(APPLICATIONS_COPY),
        );
        assert_eq!(command.get_program(), OsStr::new("/usr/bin/ditto"));
        let args: Vec<&OsStr> = command.get_args().collect();
        assert_eq!(
            args,
            ["--noqtn", "/Volumes/Remu/Remu.app", APPLICATIONS_COPY]
        );
    }
}
