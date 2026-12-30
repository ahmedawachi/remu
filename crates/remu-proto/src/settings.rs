//! Persisted user settings and the address book.
//!
//! Every field carries a `#[serde(default)]` so a settings file written by an
//! older build still loads: a missing key takes the default rather than failing
//! the whole parse and silently resetting someone's address book.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::peer::PeerId;

/// The relay a desk uses when nobody has named another: Remu's public server.
pub const DEFAULT_RELAY_URL: &str = "wss://remu.guardyn.dev";

/// What [`DEFAULT_RELAY_URL`] was before the public server existed. A settings
/// file still holding it was, almost always, never edited; see [`migrate`].
pub const LEGACY_DEFAULT_RELAY_URL: &str = "ws://localhost:8765";

/// The settings layout this build writes. A file without a `schema` key
/// predates the field and reads as 0.
pub const CURRENT_SETTINGS_SCHEMA: u32 = 1;

/// How the host answers an incoming session request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AcceptPolicy {
    /// Always show the prompt and wait for a human.
    #[default]
    Prompt,
    /// Accept without a prompt when the controller proves the unattended
    /// password; prompt when it offers none. A wrong one is refused.
    PasswordOrPrompt,
    /// Accept anything. Only sensible on a machine meant to be openly reachable.
    Always,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Theme {
    #[default]
    Dark,
    Light,
    System,
}

/// Video quality preference, traded against bandwidth.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Quality {
    /// Cap resolution and frame rate hard; for constrained links.
    Low,
    /// 1080p-class, 30fps.
    #[default]
    Balanced,
    /// Native resolution, 60fps where the link allows.
    Sharp,
}

impl Quality {
    /// Target bitrate in kbps, and the frame-rate ceiling.
    pub fn targets(self) -> (u32, u32) {
        match self {
            Quality::Low => (800, 15),
            Quality::Balanced => (4_000, 30),
            Quality::Sharp => (12_000, 60),
        }
    }

    /// Longest edge the encoder will scale down to, or `None` for native.
    pub fn max_edge(self) -> Option<u32> {
        match self {
            Quality::Low => Some(1280),
            Quality::Balanced => Some(1920),
            Quality::Sharp => None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnConfig {
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub credential: String,
}

impl TurnConfig {
    pub fn is_configured(&self) -> bool {
        !self.url.trim().is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    /// Which migrations this file has been through. Field-level `default`, so
    /// a file without it reads 0 rather than the container default's current
    /// value, which would skip every migration.
    #[serde(default)]
    pub schema: u32,
    /// Empty means [`DEFAULT_RELAY_URL`]; see [`Settings::effective_relay_url`].
    pub relay_url: String,
    /// Shared secret, when the relay requires one to register.
    pub relay_token: String,
    /// Name shown to peers alongside this desk's ID.
    pub alias: String,
    pub accept_policy: AcceptPolicy,
    /// Empty disables unattended access entirely, whatever the policy says.
    pub unattended_password: String,
    pub allow_input: bool,
    /// Whether a controller waits while the person at this computer uses its
    /// mouse or keyboard. On by default, for a file from before the field too.
    pub local_input_first: bool,
    pub allow_files: bool,
    pub allow_clipboard: bool,
    /// Whether a connected controller may move the session to another of
    /// this desk's displays. Off, it sees only the display the session
    /// started on.
    pub allow_display_switch: bool,
    /// Whether a connected controller hears what this computer plays.
    pub share_sound: bool,
    /// How loud the other desk's sound is played here, in percent. Whole
    /// numbers, so that settings can still be compared exactly.
    pub sound_volume: u8,
    /// The other desk's sound is muted here.
    pub sound_muted: bool,
    pub turn: TurnConfig,
    pub quality: Quality,
    pub theme: Theme,
    pub start_minimized: bool,
    /// While controlling a computer with another system, the shortcuts typed
    /// here mean there what they mean here: the Mac's Command key acts as
    /// Ctrl, and the other way round.
    pub match_shortcuts: bool,
    /// Where received files land. Empty means the OS download directory.
    pub download_dir: String,
    /// The ID each relay gave this desk, by the relay's
    /// [`relay_audience`](crate::identity::relay_audience), to ask for again.
    /// The relay goes by the desk's key; this is for a relay that has none on
    /// record.
    pub desk_ids: BTreeMap<String, PeerId>,
    /// Desks that have signed in here with the unattended password, newest
    /// first. It lets nobody in: it gives them a count of wrong passwords of
    /// their own, which strangers cannot use up.
    pub password_desks: Vec<PeerId>,
    /// Whether a Mac missing a permission opens System Settings by itself at
    /// launch. On by default, so a file from before the field reads as on;
    /// "Not now" on the setup card turns it off for good.
    pub mac_setup_auto_open: bool,
    /// Whether something that happens while Remu is behind other windows is
    /// announced by the system.
    pub notify_in_background: bool,
    /// Whether such a notification may say what a message says. It can be on
    /// a locked screen, or in front of an audience.
    pub notify_previews: bool,
    /// Whether a new chat message makes a sound.
    pub notify_sound: bool,
    /// macOS has been asked, once, to let Remu show notifications.
    pub notifications_asked: bool,
    /// Whether pushing the pointer against the edge of the remote screen
    /// moves to the display that stands there.
    pub follow_displays: bool,
    /// Whether Remu asks its website once a day if there is a newer version.
    pub check_for_updates: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            schema: CURRENT_SETTINGS_SCHEMA,
            relay_url: DEFAULT_RELAY_URL.to_string(),
            relay_token: String::new(),
            alias: String::new(),
            accept_policy: AcceptPolicy::Prompt,
            unattended_password: String::new(),
            allow_input: true,
            local_input_first: true,
            allow_files: true,
            allow_clipboard: true,
            allow_display_switch: true,
            share_sound: true,
            sound_volume: 100,
            sound_muted: false,
            turn: TurnConfig::default(),
            quality: Quality::default(),
            theme: Theme::default(),
            start_minimized: false,
            match_shortcuts: true,
            download_dir: String::new(),
            desk_ids: BTreeMap::new(),
            password_desks: Vec::new(),
            mac_setup_auto_open: true,
            notify_in_background: true,
            notify_previews: true,
            notify_sound: true,
            notifications_asked: false,
            follow_displays: false,
            check_for_updates: true,
        }
    }
}

impl Settings {
    /// The relay to dial: the one named, or the public server when the field
    /// is blank, so clearing it is a way back to the default rather than an
    /// address that cannot be dialled.
    pub fn effective_relay_url(&self) -> &str {
        match self.relay_url.trim() {
            "" => DEFAULT_RELAY_URL,
            named => named,
        }
    }

    /// The token to register with, if any.
    ///
    /// Never sent to the public server: a token belongs to a private relay,
    /// and it must not travel to Remu's server because someone cleared the
    /// address field or pointed it back at the default.
    pub fn relay_token_to_send(&self) -> Option<&str> {
        let token = self.relay_token.as_str();
        (!token.is_empty() && self.effective_relay_url() != DEFAULT_RELAY_URL).then_some(token)
    }

    /// Whether a controller may skip the prompt by proving the password.
    pub fn unattended_enabled(&self) -> bool {
        !self.unattended_password.is_empty()
            && matches!(
                self.accept_policy,
                AcceptPolicy::PasswordOrPrompt | AcceptPolicy::Always
            )
    }

    /// Whether this computer's own mouse and keyboard have to be watched while
    /// it is being controlled. There is nothing to go first of when nobody else
    /// may use them.
    pub fn pauses_for_local_input(&self) -> bool {
        self.allow_input && self.local_input_first
    }

    /// What the host advertises to a connected controller.
    pub fn host_permissions(&self) -> crate::control::HostPermissions {
        crate::control::HostPermissions {
            input: self.allow_input,
            files: self.allow_files,
            clipboard: self.allow_clipboard,
            display_switch: self.allow_display_switch,
            sound: self.share_sound,
        }
    }
}

/// Something [`migrate`] changed that the user should be told about once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Migration {
    /// The relay address was the old built-in `ws://localhost:8765` and now
    /// points at the public server.
    RelayDefaultMovedToPublic,
}

/// Brings settings read from disk up to [`CURRENT_SETTINGS_SCHEMA`].
///
/// Pure: it returns what it changed so the app can tell the user once and save
/// the result. Each step is its own function, run in order from the file's
/// schema; a later change appends a step and bumps the constant.
/// `has_relay_token` is passed in because the token lives in the keychain, not
/// in the file the settings were parsed from.
pub fn migrate(settings: &mut Settings, has_relay_token: bool) -> Vec<Migration> {
    let mut changed = Vec::new();
    if settings.schema < 1 {
        changed.extend(relay_default_moved_to_public(settings, has_relay_token));
        settings.schema = 1;
    }
    changed
}

/// Step 0 -> 1.
///
/// Every 0.1 settings file holds a relay address, because the whole struct was
/// written out, so one that was never touched still says
/// `ws://localhost:8765`, a relay that does not exist on nearly every machine.
/// Those move to the public server. A token is something only a person running
/// their own relay sets, so with one the old address is a choice and stays.
/// Without one, "never touched" and "really runs a relay on localhost with the
/// stock address" look the same on disk; the first is nearly everyone, and the
/// second is told and can put the address back.
fn relay_default_moved_to_public(
    settings: &mut Settings,
    has_relay_token: bool,
) -> Option<Migration> {
    if settings.relay_url.trim() != LEGACY_DEFAULT_RELAY_URL || has_relay_token {
        return None;
    }
    settings.relay_url = DEFAULT_RELAY_URL.to_string();
    Some(Migration::RelayDefaultMovedToPublic)
}

/// One entry in the address book / recent list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionRecord {
    pub peer_id: PeerId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
    /// Unix milliseconds; zero means "saved but never connected".
    #[serde(default)]
    pub last_connected_at: u64,
    #[serde(default)]
    pub favorite: bool,
    /// What the desk called itself when last connected to. Shown only where
    /// this user gave it no name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub announced_name: Option<String>,
}

impl ConnectionRecord {
    pub fn never_connected(&self) -> bool {
        self.last_connected_at == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_a_settings_file_that_predates_every_current_field() {
        // The whole point of `default`: an old file must not wipe the profile.
        let old = r#"{"relayUrl":"wss://relay.example.com","alias":"Reception"}"#;
        let s: Settings = serde_json::from_str(old).unwrap();
        assert_eq!(s.relay_url, "wss://relay.example.com");
        assert_eq!(s.alias, "Reception");
        assert_eq!(s.quality, Quality::Balanced);
        assert!(s.allow_input);
        assert!(s.pauses_for_local_input(), "on without having been asked");
        assert!(s.allow_display_switch);
        assert!(s.match_shortcuts);
        assert!(s.share_sound, "sound is shared unless it is switched off");
        assert_eq!((s.sound_volume, s.sound_muted), (100, false));
        assert_eq!(s.accept_policy, AcceptPolicy::Prompt);
        assert!(
            s.mac_setup_auto_open,
            "a file from before the field still opens System Settings by itself"
        );
        assert!(s.check_for_updates);
    }

    #[test]
    fn turning_off_the_automatic_settings_pane_survives_a_save_and_reload() {
        let s = Settings {
            mac_setup_auto_open: false,
            ..Settings::default()
        };
        let json = serde_json::to_string(&s).unwrap();
        assert!(json.contains(r#""macSetupAutoOpen":false"#), "{json}");
        assert!(
            !serde_json::from_str::<Settings>(&json)
                .unwrap()
                .mac_setup_auto_open
        );
    }

    #[test]
    fn loads_an_entirely_empty_settings_object() {
        let mut s: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(s.schema, 0, "a file without the key predates it");
        assert!(migrate(&mut s, false).is_empty());
        assert_eq!(s, Settings::default());
    }

    #[test]
    fn a_fresh_install_dials_the_public_relay_and_needs_no_migration() {
        let mut s = Settings::default();
        assert_eq!(s.effective_relay_url(), "wss://remu.guardyn.dev");
        assert!(migrate(&mut s, false).is_empty());
        assert_eq!(s, Settings::default());
    }

    #[test]
    fn an_untouched_old_relay_address_moves_to_the_public_server() {
        let old = r#"{"relayUrl":"ws://localhost:8765","alias":"Reception"}"#;
        let mut s: Settings = serde_json::from_str(old).unwrap();
        assert_eq!(
            migrate(&mut s, false),
            vec![Migration::RelayDefaultMovedToPublic]
        );
        assert_eq!(s.relay_url, DEFAULT_RELAY_URL);
        assert_eq!(s.schema, CURRENT_SETTINGS_SCHEMA);
        assert_eq!(s.alias, "Reception", "nothing else is touched");
    }

    #[test]
    fn the_old_address_with_a_token_is_a_choice_and_stays() {
        let mut s: Settings =
            serde_json::from_str(r#"{"relayUrl":"ws://localhost:8765"}"#).unwrap();
        assert!(migrate(&mut s, true).is_empty());
        assert_eq!(s.relay_url, LEGACY_DEFAULT_RELAY_URL);
        assert_eq!(s.schema, CURRENT_SETTINGS_SCHEMA);
    }

    #[test]
    fn a_relay_the_user_typed_is_kept() {
        let mut s: Settings = serde_json::from_str(r#"{"relayUrl":"ws://10.0.0.2:8765"}"#).unwrap();
        assert!(migrate(&mut s, false).is_empty());
        assert_eq!(s.relay_url, "ws://10.0.0.2:8765");
    }

    #[test]
    fn a_migrated_file_is_never_migrated_again() {
        // Someone put the old address back after being moved: at schema 1 that
        // is a decision, not a leftover.
        let mut s: Settings =
            serde_json::from_str(r#"{"schema":1,"relayUrl":"ws://localhost:8765"}"#).unwrap();
        assert!(migrate(&mut s, false).is_empty());
        assert_eq!(s.relay_url, LEGACY_DEFAULT_RELAY_URL);
    }

    #[test]
    fn a_blank_relay_field_means_the_public_server() {
        let s = Settings {
            relay_url: "   ".into(),
            ..Settings::default()
        };
        assert_eq!(s.effective_relay_url(), DEFAULT_RELAY_URL);

        let s = Settings {
            relay_url: " wss://relay.example.com ".into(),
            ..Settings::default()
        };
        assert_eq!(s.effective_relay_url(), "wss://relay.example.com");
    }

    #[test]
    fn a_private_relay_token_never_goes_to_the_public_server() {
        let mut s = Settings {
            relay_url: "wss://relay.example.com".into(),
            relay_token: "s3cret".into(),
            ..Settings::default()
        };
        assert_eq!(s.relay_token_to_send(), Some("s3cret"));

        s.relay_url.clear();
        assert_eq!(s.relay_token_to_send(), None, "cleared field");
        s.relay_url = DEFAULT_RELAY_URL.into();
        assert_eq!(s.relay_token_to_send(), None, "pointed back at the default");

        s.relay_url = "ws://10.0.0.2:8765".into();
        s.relay_token.clear();
        assert_eq!(s.relay_token_to_send(), None, "no token, nothing to send");
    }

    #[test]
    fn round_trips_settings_through_json() {
        let s = Settings {
            alias: "Ahmed's Mac".into(),
            quality: Quality::Sharp,
            accept_policy: AcceptPolicy::PasswordOrPrompt,
            turn: TurnConfig {
                url: "turn:turn.example.com:3478".into(),
                username: "u".into(),
                credential: "c".into(),
            },
            ..Settings::default()
        };
        let json = serde_json::to_string(&s).unwrap();
        assert_eq!(serde_json::from_str::<Settings>(&json).unwrap(), s);
    }

    #[test]
    fn unattended_needs_both_a_password_and_a_permitting_policy() {
        let mut s = Settings::default();
        assert!(!s.unattended_enabled(), "no password, no unattended access");

        s.unattended_password = "hunter2".into();
        assert!(
            !s.unattended_enabled(),
            "a password alone must not bypass the prompt policy"
        );

        s.accept_policy = AcceptPolicy::PasswordOrPrompt;
        assert!(s.unattended_enabled());

        s.unattended_password.clear();
        assert!(
            !s.unattended_enabled(),
            "clearing the password must disable unattended access immediately"
        );
    }

    #[test]
    fn quality_targets_increase_monotonically() {
        let (low_bitrate, low_fps) = Quality::Low.targets();
        let (bal_bitrate, bal_fps) = Quality::Balanced.targets();
        let (sharp_bitrate, sharp_fps) = Quality::Sharp.targets();
        assert!(low_bitrate < bal_bitrate && bal_bitrate < sharp_bitrate);
        assert!(low_fps < bal_fps && bal_fps < sharp_fps);
        assert!(Quality::Sharp.max_edge().is_none());
        assert!(Quality::Low.max_edge() < Quality::Balanced.max_edge());
    }

    #[test]
    fn the_hardware_is_only_watched_for_somebody_it_could_hold_up() {
        let of = |allow_input, local_input_first| Settings {
            allow_input,
            local_input_first,
            ..Settings::default()
        };
        assert!(of(true, true).pauses_for_local_input());
        assert!(!of(true, false).pauses_for_local_input());
        assert!(!of(false, true).pauses_for_local_input());
        let json = serde_json::to_string(&of(true, false)).unwrap();
        assert!(json.contains(r#""localInputFirst":false"#), "{json}");
    }

    #[test]
    fn host_permissions_mirror_the_toggles() {
        let s = Settings {
            allow_input: false,
            ..Settings::default()
        };
        let p = s.host_permissions();
        assert!(!p.input);
        assert!(p.files);
        assert!(p.clipboard);
        assert!(p.display_switch);

        let s = Settings {
            allow_display_switch: false,
            ..Settings::default()
        };
        assert!(!s.host_permissions().display_switch);
        assert!(s.host_permissions().sound);

        let s = Settings {
            share_sound: false,
            ..Settings::default()
        };
        assert!(!s.host_permissions().sound);
    }

    #[test]
    fn a_saved_contact_is_distinguishable_from_a_connected_one() {
        let saved = ConnectionRecord {
            peer_id: PeerId::new(123_456_789).unwrap(),
            alias: Some("Reception".into()),
            last_connected_at: 0,
            favorite: true,
            announced_name: None,
        };
        assert!(saved.never_connected());
        let json = serde_json::to_string(&saved).unwrap();
        assert_eq!(
            serde_json::from_str::<ConnectionRecord>(&json).unwrap(),
            saved
        );
    }
}
