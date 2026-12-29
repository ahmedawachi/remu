//! Everything the desk UI knows, and everything it can ask for.
//!
//! The views in [`crate::views`] are pure functions of [`AppState`]: they read
//! it and push [`Action`]s, and they never mutate anything. That split is what
//! makes the UI testable without a GPU, a relay or a peer — a test builds a
//! state, runs a view, and asserts on the actions that came out.
//!
//! The price of purity is that typing into a text box cannot write straight
//! into the state, so an edit is reported as [`Action::Edit`] and applied by
//! the runtime through [`AppState::apply_edit`]. The widget still shows the
//! character in the frame it was typed, because the view edits its own clone
//! of the field before reporting it.

use std::path::PathBuf;
use std::time::Instant;

use remu_input::permissions::PermissionState;
use remu_proto::{
    ConnectionRecord, DeskOs, DisplayInfo, HostPermissions, IdStatus, InputEvent, PeerId,
    SessionId, SessionStats, Settings, TransferError,
};
use uuid::Uuid;

use crate::autostart::Autostart;
use crate::mac_setup::{MacSetup, Permission};
use crate::reconnect::Reconnect;
use crate::runtime::SessionEnd;
use crate::special_keys;
use crate::stage_view::ViewMode;
use crate::theme::{Palette, StatusTone};
use crate::vault::KeyStatus;

impl SessionEnd {
    /// What to say when it leaves no way back to show.
    pub fn toast(&self) -> (ToastKind, String) {
        if self.never_opened {
            (ToastKind::Error, format!("Could not connect. {}", self.why))
        } else {
            (ToastKind::Info, format!("Session ended: {}", self.why))
        }
    }
}

/// Which screen is showing.
///
/// The predecessor also had a "Discovered" screen that only ever said LAN
/// discovery was not implemented. It is not reproduced: a navigation entry
/// that leads to an apology is worse than no entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Route {
    #[default]
    NewConnection,
    Recent,
    AddressBook,
    Settings,
    About,
    Session,
}

impl Route {
    /// The sidebar entries, in order. [`Route::Session`] is absent because a
    /// session is entered by connecting, not by navigating.
    pub const NAV: &'static [Route] = &[
        Route::NewConnection,
        Route::Recent,
        Route::AddressBook,
        Route::Settings,
        Route::About,
    ];

    /// The sidebar label, which is also the top-bar title.
    pub fn label(self) -> &'static str {
        match self {
            Route::NewConnection => "New Connection",
            Route::Recent => "Recent Sessions",
            Route::AddressBook => "Address Book",
            Route::Settings => "Settings",
            Route::About => "About",
            Route::Session => "Remote Session",
        }
    }

    /// A glyph from the subset egui's bundled fonts are documented to carry,
    /// so a missing icon can never render as tofu.
    pub fn icon(self) -> &'static str {
        match self {
            Route::NewConnection => "+",
            Route::Recent => "🕓",
            Route::AddressBook => "🗐",
            Route::Settings => "🔘",
            Route::About => "❓",
            Route::Session => "🖵",
        }
    }
}

/// Whether this desk's ID is really its own, and why not when it is not.
///
/// The number itself is [`AppState::my_id`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DeskIdUi {
    /// What became of the desk's key at start.
    pub key: KeyStatus,
    /// The key's short form, to compare over the phone. `None` without a key.
    pub fingerprint: Option<String>,
    pub standing: IdStanding,
}

/// How the relay in use holds this desk's ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IdStanding {
    /// Not registered yet, or the relay said something this version does not
    /// know.
    #[default]
    Unknown,
    /// Tied to this desk's key: it survives restarts and nobody else can have
    /// it.
    Own,
    /// As [`IdStanding::Own`], but a different number from the one this desk
    /// had before on this relay.
    Moved { from: PeerId },
    /// The relay could not keep it just now; it lasts until the desk
    /// disconnects.
    Temporary,
    /// Nothing ties it to this desk: there is no key, or the relay is from
    /// before keys.
    Borrowed,
    /// Another running copy of this desk has it.
    InUseElsewhere,
}

/// Something wrong with this desk's ID that its user should know.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdNotice {
    /// A few words, for a line or a badge.
    pub short: &'static str,
    pub detail: String,
}

impl DeskIdUi {
    pub fn standing_of(status: Option<IdStatus>, previous: Option<PeerId>) -> IdStanding {
        match status {
            None => IdStanding::Borrowed,
            Some(IdStatus::Temporary) => IdStanding::Temporary,
            Some(IdStatus::Unknown) => IdStanding::Unknown,
            Some(IdStatus::Kept | IdStatus::New | IdStatus::Reassigned) => match previous {
                Some(from) => IdStanding::Moved { from },
                None => IdStanding::Own,
            },
        }
    }

    /// What to show for as long as it lasts, or `None` when all is well.
    ///
    /// A borrowed ID from a relay without keys is not a fault of this desk and
    /// is not one of these; [`DeskIdUi::standing`] still says it.
    pub fn notice(&self) -> Option<IdNotice> {
        if self.standing == IdStanding::InUseElsewhere {
            return Some(IdNotice {
                short: "Desk in use elsewhere",
                detail: "Another running copy of Remu has this desk's identity and took its ID \
                         over. This one gets the ID back within a few minutes of that copy closing. To \
                         take it back now, use Reconnect relay in Settings."
                    .into(),
            });
        }
        match &self.key {
            KeyStatus::Unreadable(why) => {
                return Some(IdNotice {
                    short: "Temporary ID",
                    detail: format!(
                        "Remu could not read this desk's identity ({why}). It has a temporary ID \
                         until that is fixed; its own ID is not lost. Restart Remu to try again."
                    ),
                })
            }
            KeyStatus::NotSaved(why) => {
                return Some(IdNotice {
                    short: "Temporary ID",
                    detail: format!(
                        "Remu could not store an identity for this desk ({why}), so its ID will \
                         change when it restarts."
                    ),
                })
            }
            KeyStatus::Unknown | KeyStatus::Kept | KeyStatus::Created | KeyStatus::Remade => {}
        }
        (self.standing == IdStanding::Temporary).then(|| IdNotice {
            short: "Temporary ID",
            detail: "The relay cannot keep an ID for this desk right now, so this one may change \
                     the next time Remu connects."
                .into(),
        })
    }
}

/// How the desk is doing on the relay, and in a session.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum LinkStatus {
    #[default]
    Offline,
    Connecting,
    Ready,
    Calling,
    /// The offer is out with no password, so it is up to the other desk.
    Asking,
    Incoming,
    Negotiating,
    Connected,
    Failed(String),
}

impl LinkStatus {
    pub fn label(&self) -> &str {
        match self {
            LinkStatus::Offline => "Disconnected",
            LinkStatus::Connecting => "Connecting…",
            LinkStatus::Ready => "Ready",
            LinkStatus::Calling => "Calling…",
            LinkStatus::Asking => "Waiting to be let in…",
            LinkStatus::Incoming => "Incoming…",
            LinkStatus::Negotiating => "Negotiating…",
            LinkStatus::Connected => "Connected",
            // A failure with nothing to say still needs a word in the pill.
            LinkStatus::Failed(reason) if reason.trim().is_empty() => "Error",
            LinkStatus::Failed(reason) => reason,
        }
    }

    pub fn tone(&self) -> StatusTone {
        match self {
            LinkStatus::Offline => StatusTone::Idle,
            LinkStatus::Connecting
            | LinkStatus::Calling
            | LinkStatus::Asking
            | LinkStatus::Negotiating => StatusTone::Working,
            LinkStatus::Ready | LinkStatus::Connected => StatusTone::Good,
            LinkStatus::Incoming => StatusTone::Warn,
            LinkStatus::Failed(_) => StatusTone::Bad,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastKind {
    Ok,
    Info,
    Error,
}

impl ToastKind {
    pub fn tone(self) -> StatusTone {
        match self {
            ToastKind::Ok => StatusTone::Good,
            ToastKind::Info => StatusTone::Working,
            ToastKind::Error => StatusTone::Bad,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Toast {
    pub id: u64,
    pub kind: ToastKind,
    pub text: String,
    pub expires_at: Instant,
}

impl Toast {
    pub fn is_expired(&self, now: Instant) -> bool {
        self.expires_at <= now
    }
}

/// A peer asking to control this desk, awaiting the user's answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncomingRequest {
    pub from: PeerId,
    pub from_alias: Option<String>,
    pub session_id: SessionId,
    /// True when the host's policy would have let a correct unattended
    /// password in without asking, so the prompt can say the peer did not
    /// present one.
    pub needs_password: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatLine {
    pub mine: bool,
    pub text: String,
    /// Unix milliseconds.
    pub at: u64,
}

/// Where a transfer stands, from this desk's side of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransferPhase {
    /// Outgoing, held back until fewer of this desk's files are waiting on
    /// the other desk's answer.
    Queued,
    /// Outgoing, announced, waiting for the other desk to answer.
    Waiting,
    /// Incoming, waiting for this desk's user to accept or decline it.
    Offered,
    /// Accepted, and no bytes have moved yet.
    Accepted,
    /// Bytes are moving.
    Active,
    /// Outgoing: every byte, and the digest, are on their way. There is no
    /// receipt in the protocol, so this is as far as a sender can know.
    Sent,
    /// Incoming: verified, and saved at this path.
    Saved(PathBuf),
    /// Incoming: this desk's user declined it.
    Declined,
    Cancelled {
        by_peer: bool,
    },
    Failed(TransferFailure),
}

/// Why a transfer failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransferFailure {
    /// The other desk refused or abandoned it, for this reason.
    Peer(TransferError),
    /// It failed on this desk; the text says how, in words for the user.
    Local(String),
}

impl TransferPhase {
    /// How far along the phase is. A row only ever moves forward, because
    /// progress and the final word come from different tasks and a late
    /// progress report must not reopen a finished row.
    fn rank(&self) -> u8 {
        match self {
            Self::Queued => 0,
            Self::Waiting | Self::Offered => 1,
            Self::Accepted => 2,
            Self::Active => 3,
            Self::Sent
            | Self::Saved(_)
            | Self::Declined
            | Self::Cancelled { .. }
            | Self::Failed(_) => 4,
        }
    }

    pub fn is_terminal(&self) -> bool {
        self.rank() == 4
    }

    pub fn is_failure(&self) -> bool {
        matches!(self, Self::Failed(_))
    }

    /// Whether a row in this phase may be replaced by one in `next`.
    ///
    /// A finished row stays finished, with one exception: "sent" is only what
    /// the sender knows, and the receiver can still report that the file
    /// arrived damaged or that it stopped it.
    fn may_become(&self, next: &TransferPhase) -> bool {
        match self {
            Self::Sent => matches!(next, Self::Failed(_) | Self::Cancelled { by_peer: true }),
            finished if finished.is_terminal() => false,
            _ => next.rank() >= self.rank(),
        }
    }
}

/// A refusal from the other desk, in words.
pub fn peer_refusal_text(reason: TransferError) -> &'static str {
    match reason {
        TransferError::NotPermitted => "the other desk does not accept files",
        TransferError::Declined => "declined by the other desk",
        TransferError::TooLarge => "too large for the other desk",
        TransferError::WriteFailed => "the other desk could not save it",
        TransferError::ChecksumMismatch => "arrived damaged; the other desk discarded it",
        TransferError::Malformed => {
            "the other desk received something other than the file announced, and discarded it"
        }
        TransferError::Cancelled => "cancelled by the other desk",
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferRow {
    pub transfer_id: Uuid,
    pub name: String,
    pub size: u64,
    pub transferred: u64,
    pub outgoing: bool,
    pub phase: TransferPhase,
}

impl TransferRow {
    /// Progress in `0.0..=1.0`, with a zero-byte file counted as complete
    /// rather than dividing by zero.
    pub fn fraction(&self) -> f32 {
        if self.size == 0 {
            return 1.0;
        }
        (self.transferred as f64 / self.size as f64).clamp(0.0, 1.0) as f32
    }

    /// The row's status, worded once here so the view never has to know what
    /// each phase means.
    pub fn status_text(&self) -> String {
        match &self.phase {
            TransferPhase::Queued => "queued".into(),
            TransferPhase::Waiting => "waiting for the other desk to accept".into(),
            TransferPhase::Offered => "wants to send you this file".into(),
            TransferPhase::Accepted if self.outgoing => "accepted, waiting its turn".into(),
            TransferPhase::Accepted => "accepted, waiting for data".into(),
            TransferPhase::Active if self.outgoing => "sending".into(),
            TransferPhase::Active => "receiving".into(),
            TransferPhase::Sent => "sent".into(),
            TransferPhase::Saved(path) => format!("saved as {}", file_name(path)),
            TransferPhase::Declined => "declined".into(),
            TransferPhase::Cancelled { by_peer: true } => "cancelled by the other desk".into(),
            TransferPhase::Cancelled { by_peer: false } => "cancelled".into(),
            TransferPhase::Failed(TransferFailure::Peer(reason)) => {
                peer_refusal_text(*reason).into()
            }
            TransferPhase::Failed(TransferFailure::Local(why)) => why.clone(),
        }
    }
}

fn file_name(path: &std::path::Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

/// The toast a transfer's change of phase deserves, if any.
///
/// `new` is true when the row was not on screen before. Progress never
/// toasts; a finished transfer, an offer and a failure do, because the files
/// panel may well be closed when they happen.
pub fn transfer_toast(row: &TransferRow, new: bool, remote: &str) -> Option<(ToastKind, String)> {
    let name = &row.name;
    match &row.phase {
        TransferPhase::Offered if !row.outgoing => Some((
            ToastKind::Info,
            format!(
                "{remote} wants to send you {name} ({}) — accept it under Files",
                crate::widgets::format_bytes(row.size)
            ),
        )),
        // A row that appears already accepted was taken without asking, in a
        // session this desk accepted without asking either.
        TransferPhase::Accepted if new && !row.outgoing => {
            Some((ToastKind::Info, format!("Receiving {name} from {remote}")))
        }
        TransferPhase::Saved(path) => {
            let folder = path
                .parent()
                .map_or_else(String::new, |p| p.display().to_string());
            Some((
                ToastKind::Ok,
                format!("Saved {} in {folder}", file_name(path)),
            ))
        }
        TransferPhase::Sent => Some((ToastKind::Ok, format!("Sent {name}"))),
        TransferPhase::Failed(_) => {
            Some((ToastKind::Error, format!("{name}: {}", row.status_text())))
        }
        TransferPhase::Cancelled { by_peer: true } => {
            Some((ToastKind::Info, format!("{remote} cancelled {name}")))
        }
        _ => None,
    }
}

/// How long the controller waits for the host to answer a display switch.
/// A host older than switching drops the request without a word, and the
/// picker must not say "Switching…" forever.
pub const SWITCH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Displays from the host's list that are shown; the rest are dropped. The
/// list is peer input, and a picker of thousands is no use to anyone.
const MAX_LISTED_DISPLAYS: usize = 16;
/// Characters of a display's name that are shown.
const MAX_DISPLAY_NAME_CHARS: usize = 64;

/// A display switch the controller asked for and the host has not answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingSwitch {
    pub display_id: String,
    pub since: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SidePanel {
    #[default]
    None,
    Chat,
    Files,
}

/// Everything on screen while a session is up.
pub struct SessionUi {
    pub role_is_controller: bool,
    pub remote: PeerId,
    pub remote_alias: Option<String>,
    pub chat: Vec<ChatLine>,
    pub chat_draft: String,
    pub transfers: Vec<TransferRow>,
    pub displays: Vec<DisplayInfo>,
    pub active_display: String,
    /// Controller side: a switch waiting for the host's answer.
    pub pending_display: Option<PendingSwitch>,
    pub panel: SidePanel,
    pub stats: Option<SessionStats>,
    pub permissions: HostPermissions,
    /// Controller side: the system the host runs, once it has said. A host
    /// that predates saying so never does.
    pub host_os: Option<DeskOs>,
    /// Controller side: this user is only watching, so nothing they press or
    /// type is sent.
    pub view_only: bool,
    /// Controller side: how the remote picture is sized on the stage.
    pub view_mode: ViewMode,
    /// Both data channels are up, so chat and files can be sent. The session
    /// screen opens before this, while the link is still negotiating.
    pub channels_open: bool,
    pub recording: bool,
    /// Latest decoded frame, already uploaded by the runtime. None until the
    /// first frame.
    pub frame: Option<(egui::TextureHandle, [u32; 2])>,
}

impl SessionUi {
    pub fn new(remote: PeerId, role_is_controller: bool) -> Self {
        Self {
            role_is_controller,
            remote,
            remote_alias: None,
            chat: Vec::new(),
            chat_draft: String::new(),
            transfers: Vec::new(),
            displays: Vec::new(),
            active_display: String::new(),
            pending_display: None,
            panel: SidePanel::None,
            stats: None,
            permissions: HostPermissions::default(),
            host_os: None,
            view_only: false,
            view_mode: ViewMode::default(),
            channels_open: false,
            recording: false,
            frame: None,
        }
    }

    /// What to call the peer: their alias if they gave one, else their ID.
    pub fn remote_label(&self) -> String {
        match self.remote_alias.as_deref().map(str::trim) {
            Some(alias) if !alias.is_empty() => alias.to_owned(),
            _ => self.remote.grouped(),
        }
    }

    /// Puts a transfer's latest row on screen, matched by id.
    ///
    /// Returns `Some(true)` for a row not seen before, `Some(false)` when an
    /// existing row changed phase, and `None` when nothing worth telling the
    /// user about happened — progress, or an update the row had moved past.
    pub fn apply_transfer(&mut self, row: TransferRow) -> Option<bool> {
        let Some(existing) = self
            .transfers
            .iter_mut()
            .find(|r| r.transfer_id == row.transfer_id)
        else {
            self.transfers.push(row);
            return Some(true);
        };
        if !existing.phase.may_become(&row.phase) {
            return None;
        }
        let changed = existing.phase != row.phase;
        // Progress never runs backwards, and a finished file is all there.
        let transferred = match row.phase {
            TransferPhase::Sent | TransferPhase::Saved(_) => row.size,
            _ => existing.transferred.max(row.transferred),
        };
        *existing = TransferRow { transferred, ..row };
        changed.then_some(false)
    }

    /// The display being shared, if the host has said which.
    pub fn active_display_info(&self) -> Option<&DisplayInfo> {
        self.displays.iter().find(|d| d.id == self.active_display)
    }

    /// Takes the host's display list, trimmed to what a picker can show.
    ///
    /// Returns whether it answered the pending switch: it names the display
    /// asked for as active, or no longer lists it at all.
    pub fn apply_display_list(&mut self, mut displays: Vec<DisplayInfo>, active: String) -> bool {
        displays.truncate(MAX_LISTED_DISPLAYS);
        for display in &mut displays {
            if let Some((cut, _)) = display.name.char_indices().nth(MAX_DISPLAY_NAME_CHARS) {
                display.name.truncate(cut);
            }
        }
        let answered = self.pending_display.as_ref().is_some_and(|pending| {
            pending.display_id == active || !displays.iter().any(|d| d.id == pending.display_id)
        });
        if answered {
            self.pending_display = None;
        }
        self.displays = displays;
        self.active_display = active;
        answered
    }

    /// The host refused a switch. Only one for the pending display ends it.
    pub fn fail_pending_switch(&mut self, display_id: &str) -> bool {
        let matches = self
            .pending_display
            .as_ref()
            .is_some_and(|p| p.display_id == display_id);
        if matches {
            self.pending_display = None;
        }
        matches
    }

    /// Gives up on a switch the host has not answered within
    /// [`SWITCH_TIMEOUT`], on the same boundary a toast expires on.
    pub fn expire_pending_switch(&mut self, now: Instant) -> Option<PendingSwitch> {
        if self
            .pending_display
            .as_ref()
            .is_some_and(|p| p.since + SWITCH_TIMEOUT <= now)
        {
            return self.pending_display.take();
        }
        None
    }

    /// Whether the controller's input should go to the host now: this user is
    /// not only watching, the host allows it, no switch is under way — a click would land on whichever
    /// screen won the race — and the display shown can take it.
    pub fn input_reaches_host(&self) -> bool {
        !self.view_only
            && self.permissions.input
            && self.pending_display.is_none()
            && self.active_display_info().is_none_or(|d| d.accepts_input)
    }

    /// Why [`input_reaches_host`](Self::input_reaches_host) is false, for the
    /// controls that need it.
    pub fn why_no_input(&self) -> &'static str {
        if self.view_only {
            "View only is on"
        } else if !self.permissions.input {
            "The other desk does not allow keyboard and mouse"
        } else if self.pending_display.is_some() {
            "Waiting for the other desk to switch displays"
        } else {
            "The other desk cannot take input on this display"
        }
    }

    /// Offers waiting on this desk's user.
    pub fn pending_offers(&self) -> usize {
        self.transfers
            .iter()
            .filter(|r| !r.outgoing && r.phase == TransferPhase::Offered)
            .count()
    }
}

// `egui::TextureHandle` is not `Debug`, and a frame buffer would be noise in a
// log anyway, so the handle is summarized by its dimensions.
impl std::fmt::Debug for SessionUi {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionUi")
            .field("role_is_controller", &self.role_is_controller)
            .field("remote", &self.remote)
            .field("remote_alias", &self.remote_alias)
            .field("chat", &self.chat.len())
            .field("transfers", &self.transfers.len())
            .field("displays", &self.displays)
            .field("active_display", &self.active_display)
            .field("pending_display", &self.pending_display)
            .field("panel", &self.panel)
            .field("stats", &self.stats)
            .field("permissions", &self.permissions)
            .field("host_os", &self.host_os)
            .field("view_only", &self.view_only)
            .field("view_mode", &self.view_mode)
            .field("channels_open", &self.channels_open)
            .field("recording", &self.recording)
            .field("frame", &self.frame.as_ref().map(|(_, size)| *size))
            .finish()
    }
}

/// OS permission states, read by the shell and injected here so the views
/// never call the OS and a test can draw any combination.
///
/// They start as unknown: the shell reads the real answer before the first
/// frame, and a test that does not care sees no setup card at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PermissionsUi {
    pub screen_recording: PermissionState,
    pub accessibility: PermissionState,
}

impl Default for PermissionsUi {
    fn default() -> Self {
        Self {
            screen_recording: PermissionState::Unknown,
            accessibility: PermissionState::Unknown,
        }
    }
}

impl PermissionsUi {
    pub fn state(&self, permission: Permission) -> PermissionState {
        match permission {
            Permission::ScreenRecording => self.screen_recording,
            Permission::Accessibility => self.accessibility,
        }
    }
}

/// The screen a lost session leaves behind.
#[derive(Debug, Clone, PartialEq)]
pub struct EndedUi {
    pub remote: PeerId,
    pub alias: Option<String>,
    pub why: String,
    pub reconnect: Reconnect,
    /// How the session was being looked at, for when it is back.
    pub view_only: bool,
    pub view_mode: ViewMode,
}

impl EndedUi {
    pub fn remote_label(&self) -> String {
        match self.alias.as_deref().map(str::trim) {
            Some(alias) if !alias.is_empty() => alias.to_owned(),
            _ => self.remote.grouped(),
        }
    }
}

/// The whole UI state. One of these exists; views borrow it.
#[derive(Debug)]
pub struct AppState {
    pub route: Route,
    pub palette: Palette,
    pub my_id: Option<PeerId>,
    /// Whether that ID is this desk's own.
    pub desk_id: DeskIdUi,
    pub link: LinkStatus,
    /// The live draft the Settings view edits. Persisted only on
    /// [`Action::SaveSettings`].
    pub settings: Settings,
    pub history: Vec<ConnectionRecord>,
    pub toasts: Vec<Toast>,
    pub incoming: Option<IncomingRequest>,
    pub session: Option<SessionUi>,
    /// A session this desk was controlling and lost, while the user can still
    /// get back into it.
    pub ended: Option<EndedUi>,
    /// The window fills the screen, whoever asked for that.
    pub fullscreen: bool,
    pub connect_id: String,
    pub connect_password: String,
    pub new_contact_id: String,
    pub new_contact_alias: String,
    pub permissions: PermissionsUi,
    /// The macOS setup card: where Remu runs from and what was clicked.
    pub mac_setup: MacSetup,
    /// Whether the system starts Remu at sign-in, as last read from it.
    pub autostart: Autostart,
    /// False means secrets fell back to a `0600` file, which the status bar
    /// says out loud rather than downgrading silently.
    pub secret_backend_is_keychain: bool,
    pub version: String,
    pub platform: String,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            route: Route::default(),
            palette: Palette::DARK,
            my_id: None,
            desk_id: DeskIdUi::default(),
            link: LinkStatus::default(),
            settings: Settings::default(),
            history: Vec::new(),
            toasts: Vec::new(),
            incoming: None,
            session: None,
            ended: None,
            fullscreen: false,
            connect_id: String::new(),
            connect_password: String::new(),
            new_contact_id: String::new(),
            new_contact_alias: String::new(),
            permissions: PermissionsUi::default(),
            mac_setup: MacSetup::default(),
            autostart: Autostart::default(),
            secret_backend_is_keychain: false,
            version: env!("CARGO_PKG_VERSION").to_owned(),
            platform: std::env::consts::OS.to_owned(),
        }
    }
}

impl AppState {
    /// A session has started. One that is a lost session coming back looks
    /// the way the lost one did.
    pub fn begin_session(&mut self, mut session: SessionUi) {
        if let Some(ended) = self
            .ended
            .as_ref()
            .filter(|e| session.role_is_controller && e.remote == session.remote)
        {
            session.remote_alias = session.remote_alias.or_else(|| ended.alias.clone());
            session.view_only = ended.view_only;
            session.view_mode = ended.view_mode;
        } else {
            self.ended = None;
        }
        self.session = Some(session);
        self.route = Route::Session;
    }

    /// The session is over. Returns whether there is a way back to show; if
    /// not, the user is taken home.
    pub fn end_session(&mut self, end: &SessionEnd) -> bool {
        let session = self.session.take();
        let Some(reconnect) = end.reconnect.clone() else {
            self.ended = None;
            if self.route == Route::Session {
                self.route = Route::NewConnection;
            }
            return false;
        };
        // An attempt to get back that failed: why the session was lost in
        // the first place is still what the screen is about.
        let why = self
            .ended
            .take()
            .map_or_else(|| end.why.clone(), |earlier| earlier.why);
        self.ended = Some(EndedUi {
            remote: end.remote,
            alias: session.as_ref().and_then(|s| s.remote_alias.clone()),
            why,
            reconnect,
            view_only: session.as_ref().is_some_and(|s| s.view_only),
            view_mode: session.map(|s| s.view_mode).unwrap_or_default(),
        });
        self.route = Route::Session;
        true
    }

    /// Whether the remote picture gets the whole window, without the sidebar
    /// and the bars. Only for a controller: the host's side has no picture.
    pub fn immersive(&self) -> bool {
        self.fullscreen
            && self.route == Route::Session
            && self.session.as_ref().is_some_and(|s| s.role_is_controller)
    }

    /// Toasts that have not yet timed out, oldest first.
    pub fn live_toasts(&self, now: Instant) -> impl Iterator<Item = &Toast> {
        self.toasts.iter().filter(move |t| !t.is_expired(now))
    }

    /// Drops timed-out toasts. The runtime calls this once a frame; the view
    /// filters as well, so a missed call delays cleanup rather than showing a
    /// stale toast.
    pub fn prune_toasts(&mut self, now: Instant) {
        self.toasts.retain(|t| !t.is_expired(now));
    }

    pub fn favorites(&self) -> impl Iterator<Item = &ConnectionRecord> {
        self.history.iter().filter(|r| r.favorite)
    }

    /// Applies a field edit a view reported.
    pub fn apply_edit(&mut self, edit: Edit) {
        match edit {
            Edit::ConnectId(value) => self.connect_id = value,
            Edit::ConnectPassword(value) => self.connect_password = value,
            Edit::NewContactId(value) => self.new_contact_id = value,
            Edit::NewContactAlias(value) => self.new_contact_alias = value,
            Edit::ChatDraft(value) => {
                if let Some(session) = self.session.as_mut() {
                    session.chat_draft = value;
                }
            }
            Edit::Settings(settings) => self.settings = *settings,
        }
    }
}

/// A field the user typed into.
///
/// Boxed settings because the struct dwarfs every other variant and clippy is
/// right to object to a one-variant-shaped enum.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Edit {
    ConnectId(String),
    ConnectPassword(String),
    NewContactId(String),
    NewContactAlias(String),
    ChatDraft(String),
    Settings(Box<Settings>),
}

/// Something a view is asking the runtime to do.
///
/// Views never act; they only ask. The runtime drains this list once per frame
/// and is the only code that touches the network, the disk or the OS.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Navigate(Route),
    Connect {
        peer: String,
        password: String,
    },
    AcceptIncoming,
    DeclineIncoming,
    EndSession,
    SendChat(String),
    /// The text a paste into the remote screen is about to paste, for the host
    /// to take onto its clipboard first. Pushed ahead of the keystroke.
    ShareClipboard(String),
    PickFiles,
    /// Files dropped onto the session window.
    SendFiles(Vec<PathBuf>),
    AcceptFile(Uuid),
    DeclineFile(Uuid),
    CancelTransfer(Uuid),
    /// Choose the folder received files are saved to.
    ChooseDownloadDir,
    SwitchDisplay(String),
    ToggleRecording,
    ToggleFullscreen,
    SetPanel(SidePanel),
    SaveSettings,
    /// Start Remu at sign-in or stop doing so. Applied at once and kept by
    /// the system rather than in the settings.
    SetAutostart(bool),
    ReconnectRelay,
    AddContact,
    RemoveContact(PeerId),
    SetFavorite(PeerId, bool),
    ConnectTo(PeerId),
    CopyMyId,
    /// Ask macOS for a permission, which adds Remu to its list, and open the
    /// System Settings pane where it is switched on: one click, not two.
    Allow(Permission),
    /// Relaunch Remu so macOS applies screen recording.
    ReopenRemu,
    /// Copy the transient bundle into Applications and open that copy.
    MoveToApplications,
    /// "Not now": hide the setup card until the next launch.
    HideMacSetup,
    /// Bring the setup card back from the status bar.
    ShowMacSetup,
    RemoteInput(InputEvent),
    /// Get back into the session that was lost.
    Reconnect,
    StopReconnecting,
    /// Only watch, or control again. The view pushes a release of everything
    /// held ahead of it.
    SetViewOnly(bool),
    SetViewMode(ViewMode),
    /// Something from the Keys menu. See [`crate::special_keys`].
    SendSpecialKey(special_keys::Send),
    /// A text field changed. See the module docs for why this is an action.
    Edit(Edit),
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn peer(n: u32) -> PeerId {
        PeerId::new(n).unwrap()
    }

    fn lost(reconnect: Option<Reconnect>, why: &str) -> SessionEnd {
        SessionEnd {
            remote: PeerId::new(222_222_222).unwrap(),
            controller: true,
            why: why.into(),
            never_opened: false,
            reconnect,
        }
    }

    #[test]
    fn a_refused_call_is_not_reported_as_a_session_that_ended() {
        let mut end = lost(None, "The person there declined.");
        end.never_opened = true;
        assert_eq!(
            end.toast(),
            (
                ToastKind::Error,
                "Could not connect. The person there declined.".to_owned()
            )
        );
        assert_eq!(
            lost(None, "you ended it").toast(),
            (ToastKind::Info, "Session ended: you ended it".to_owned())
        );
    }

    #[test]
    fn a_session_that_comes_back_is_shown_the_way_the_lost_one_was() {
        let remote = PeerId::new(222_222_222).unwrap();
        let mut state = AppState::default();
        state.begin_session(SessionUi::new(remote, true));
        if let Some(session) = state.session.as_mut() {
            session.view_only = true;
            session.view_mode = ViewMode::Original;
        }
        assert!(state.end_session(&lost(Some(Reconnect::Calling), "It vanished.")));
        assert_eq!(state.route, Route::Session);

        // The first attempt fails half way: the screen still says why the
        // session was lost, not why the attempt failed.
        state.begin_session(SessionUi::new(remote, true));
        assert!(state.end_session(&lost(Some(Reconnect::Calling), "No answer.")));
        assert_eq!(state.ended.as_ref().unwrap().why, "It vanished.");

        state.begin_session(SessionUi::new(remote, true));
        let session = state.session.as_ref().unwrap();
        assert!(session.view_only);
        assert_eq!(session.view_mode, ViewMode::Original);
    }

    #[test]
    fn view_only_does_not_carry_over_to_another_desk() {
        let mut state = AppState::default();
        let mut session = SessionUi::new(PeerId::new(222_222_222).unwrap(), true);
        session.view_only = true;
        state.begin_session(session);
        state.end_session(&lost(Some(Reconnect::Calling), "It vanished."));
        state.begin_session(SessionUi::new(PeerId::new(333_333_333).unwrap(), true));
        assert!(!state.session.as_ref().unwrap().view_only);
        assert_eq!(state.ended, None);
    }

    #[test]
    fn a_session_someone_ended_leaves_no_way_back_on_the_screen() {
        let mut state = AppState::default();
        state.begin_session(SessionUi::new(PeerId::new(222_222_222).unwrap(), true));
        assert!(!state.end_session(&lost(None, "you ended it")));
        assert_eq!(state.route, Route::NewConnection);
        assert_eq!(state.ended, None);
    }

    #[test]
    fn every_link_status_has_a_label_and_a_tone() {
        let cases = [
            (LinkStatus::Offline, "Disconnected", StatusTone::Idle),
            (LinkStatus::Connecting, "Connecting…", StatusTone::Working),
            (LinkStatus::Ready, "Ready", StatusTone::Good),
            (LinkStatus::Calling, "Calling…", StatusTone::Working),
            (LinkStatus::Incoming, "Incoming…", StatusTone::Warn),
            (LinkStatus::Negotiating, "Negotiating…", StatusTone::Working),
            (LinkStatus::Connected, "Connected", StatusTone::Good),
            (
                LinkStatus::Failed("relay refused the token".into()),
                "relay refused the token",
                StatusTone::Bad,
            ),
        ];
        for (status, label, tone) in cases {
            assert_eq!(status.label(), label, "label for {status:?}");
            assert_eq!(status.tone(), tone, "tone for {status:?}");
        }
    }

    #[test]
    fn a_failure_with_no_message_still_reads_as_an_error() {
        assert_eq!(LinkStatus::Failed(String::new()).label(), "Error");
        assert_eq!(LinkStatus::Failed("   ".into()).label(), "Error");
    }

    #[test]
    fn live_toasts_drops_the_ones_that_have_timed_out() {
        let now = Instant::now();
        let mut state = AppState {
            toasts: vec![
                Toast {
                    id: 1,
                    kind: ToastKind::Ok,
                    text: "gone".into(),
                    expires_at: now - Duration::from_millis(1),
                },
                Toast {
                    id: 2,
                    kind: ToastKind::Error,
                    text: "still here".into(),
                    expires_at: now + Duration::from_secs(3),
                },
            ],
            ..AppState::default()
        };

        let live: Vec<_> = state.live_toasts(now).map(|t| t.id).collect();
        assert_eq!(live, vec![2], "an expired toast must not be drawn");

        state.prune_toasts(now);
        assert_eq!(state.toasts.len(), 1);
        assert_eq!(state.toasts[0].id, 2);
    }

    #[test]
    fn a_toast_expiring_exactly_now_is_already_gone() {
        // The boundary matters: a toast whose deadline is this instant must not
        // survive to the next frame and flicker.
        let now = Instant::now();
        let toast = Toast {
            id: 1,
            kind: ToastKind::Info,
            text: "x".into(),
            expires_at: now,
        };
        assert!(toast.is_expired(now));
    }

    #[test]
    fn applying_an_edit_writes_the_field_the_view_reported() {
        let mut state = AppState::default();
        state.apply_edit(Edit::ConnectId("123 456 789".into()));
        state.apply_edit(Edit::ConnectPassword("hunter2".into()));
        assert_eq!(state.connect_id, "123 456 789");
        assert_eq!(state.connect_password, "hunter2");

        let settings = remu_proto::Settings {
            alias: "Reception PC".into(),
            ..remu_proto::Settings::default()
        };
        state.apply_edit(Edit::Settings(Box::new(settings)));
        assert_eq!(state.settings.alias, "Reception PC");
    }

    #[test]
    fn a_chat_edit_with_no_session_is_dropped_rather_than_panicking() {
        let mut state = AppState::default();
        state.apply_edit(Edit::ChatDraft("typed after the session ended".into()));
        assert!(state.session.is_none());

        state.session = Some(SessionUi::new(peer(123_456_789), true));
        state.apply_edit(Edit::ChatDraft("hello".into()));
        assert_eq!(state.session.as_ref().unwrap().chat_draft, "hello");
    }

    #[test]
    fn a_zero_byte_transfer_reports_complete_instead_of_dividing_by_zero() {
        let row = TransferRow {
            transfer_id: Uuid::nil(),
            name: "empty.txt".into(),
            size: 0,
            transferred: 0,
            outgoing: true,
            phase: TransferPhase::Sent,
        };
        assert_eq!(row.fraction(), 1.0);
    }

    #[test]
    fn transfer_progress_is_clamped_even_if_the_peer_overruns_the_size() {
        let row = TransferRow {
            transfer_id: Uuid::nil(),
            name: "lying.bin".into(),
            size: 100,
            transferred: 10_000,
            outgoing: false,
            phase: TransferPhase::Active,
        };
        assert_eq!(row.fraction(), 1.0);
    }

    fn transfer(id: u128, name: &str, outgoing: bool, phase: TransferPhase) -> TransferRow {
        TransferRow {
            transfer_id: Uuid::from_u128(id),
            name: name.into(),
            size: 1_000,
            transferred: 0,
            outgoing,
            phase,
        }
    }

    #[test]
    fn a_late_progress_update_never_reopens_a_finished_transfer() {
        let mut session = SessionUi::new(peer(123_456_789), true);
        let saved = TransferPhase::Saved(PathBuf::from("/tmp/photo.jpg"));
        session.apply_transfer(transfer(1, "photo.jpg", false, TransferPhase::Active));
        assert_eq!(
            session.apply_transfer(transfer(1, "photo.jpg", false, saved.clone())),
            Some(false)
        );
        assert_eq!(
            session.apply_transfer(transfer(1, "photo.jpg", false, TransferPhase::Active)),
            None
        );
        assert_eq!(session.transfers[0].phase, saved);
        assert_eq!(
            session.transfers[0].transferred, 1_000,
            "a saved file is all there"
        );
    }

    #[test]
    fn progress_cannot_move_a_transfer_back_to_waiting() {
        let mut session = SessionUi::new(peer(123_456_789), true);
        session.apply_transfer(transfer(1, "a.bin", true, TransferPhase::Waiting));
        assert_eq!(
            session.apply_transfer(transfer(1, "a.bin", true, TransferPhase::Active)),
            Some(false)
        );
        assert_eq!(
            session.apply_transfer(transfer(1, "a.bin", true, TransferPhase::Waiting)),
            None
        );
        assert_eq!(session.transfers[0].phase, TransferPhase::Active);
    }

    #[test]
    fn progress_never_runs_backwards_on_screen() {
        let mut session = SessionUi::new(peer(123_456_789), true);
        let mut row = transfer(1, "a.bin", true, TransferPhase::Active);
        row.transferred = 600;
        session.apply_transfer(row);
        // A cancel is reported without a byte count.
        let cancelled = transfer(
            1,
            "a.bin",
            true,
            TransferPhase::Cancelled { by_peer: false },
        );
        session.apply_transfer(cancelled);
        assert_eq!(session.transfers[0].transferred, 600);
    }

    #[test]
    fn a_sent_file_can_still_be_failed_by_the_receiver_but_nothing_else_reopens_it() {
        let mut session = SessionUi::new(peer(123_456_789), true);
        session.apply_transfer(transfer(1, "a.bin", true, TransferPhase::Sent));
        let damaged = TransferPhase::Failed(TransferFailure::Peer(TransferError::ChecksumMismatch));
        assert_eq!(
            session.apply_transfer(transfer(1, "a.bin", true, damaged.clone())),
            Some(false)
        );
        assert_eq!(session.transfers[0].phase, damaged);
        assert_eq!(
            session.apply_transfer(transfer(1, "a.bin", true, TransferPhase::Sent)),
            None,
            "a failure is final"
        );

        session.apply_transfer(transfer(2, "b.bin", true, TransferPhase::Sent));
        assert_eq!(
            session.apply_transfer(transfer(2, "b.bin", true, TransferPhase::Active)),
            None
        );
    }

    #[test]
    fn rows_are_matched_by_transfer_id_not_by_name() {
        let mut session = SessionUi::new(peer(123_456_789), true);
        session.apply_transfer(transfer(1, "report.pdf", true, TransferPhase::Waiting));
        assert_eq!(
            session.apply_transfer(transfer(2, "report.pdf", true, TransferPhase::Waiting)),
            Some(true)
        );
        session.apply_transfer(transfer(2, "report.pdf", true, TransferPhase::Active));
        assert_eq!(session.transfers.len(), 2);
        assert_eq!(session.transfers[0].phase, TransferPhase::Waiting);
        assert_eq!(session.transfers[1].phase, TransferPhase::Active);
    }

    #[test]
    fn only_offers_from_the_other_desk_count_as_waiting_on_this_user() {
        let mut session = SessionUi::new(peer(123_456_789), true);
        session.apply_transfer(transfer(1, "in.txt", false, TransferPhase::Offered));
        session.apply_transfer(transfer(2, "out.txt", true, TransferPhase::Waiting));
        session.apply_transfer(transfer(3, "done.txt", false, TransferPhase::Declined));
        assert_eq!(session.pending_offers(), 1);
    }

    #[test]
    fn an_incoming_offer_toasts_who_is_sending_what_and_its_progress_does_not() {
        let offer = transfer(1, "budget.xlsx", false, TransferPhase::Offered);
        let (kind, text) = transfer_toast(&offer, true, "Reception PC").expect("an offer toasts");
        assert_eq!(kind, ToastKind::Info);
        assert!(text.contains("Reception PC"), "{text}");
        assert!(text.contains("budget.xlsx"), "{text}");
        assert!(
            text.contains(&crate::widgets::format_bytes(1_000)),
            "{text}"
        );

        let moving = transfer(1, "budget.xlsx", false, TransferPhase::Active);
        assert_eq!(transfer_toast(&moving, false, "Reception PC"), None);

        let failed = transfer(
            1,
            "budget.xlsx",
            true,
            TransferPhase::Failed(TransferFailure::Local("No space left on device".into())),
        );
        let (kind, text) =
            transfer_toast(&failed, false, "Reception PC").expect("a failure toasts");
        assert_eq!(kind, ToastKind::Error);
        assert!(text.contains("No space left on device"), "{text}");
    }

    #[test]
    fn a_refusal_from_the_peer_is_worded_by_its_reason_not_its_debug_name() {
        let row = transfer(
            1,
            "a.bin",
            true,
            TransferPhase::Failed(TransferFailure::Peer(TransferError::NotPermitted)),
        );
        assert_eq!(row.status_text(), "the other desk does not accept files");

        let all = [
            TransferError::NotPermitted,
            TransferError::Declined,
            TransferError::TooLarge,
            TransferError::WriteFailed,
            TransferError::ChecksumMismatch,
            TransferError::Malformed,
            TransferError::Cancelled,
        ];
        let texts: std::collections::HashSet<_> =
            all.iter().map(|r| peer_refusal_text(*r)).collect();
        assert_eq!(texts.len(), all.len(), "two reasons read the same");
        for reason in all {
            let text = peer_refusal_text(reason);
            assert!(!text.is_empty());
            assert!(!text.contains(&format!("{reason:?}")), "{text}");
        }
    }

    fn screen(n: u32, accepts_input: bool) -> DisplayInfo {
        DisplayInfo {
            id: format!("display:{n}"),
            name: format!("Display {n}"),
            width: 1920,
            height: 1080,
            primary: n == 1,
            accepts_input,
        }
    }

    fn switching_to(n: u32, since: Instant) -> SessionUi {
        let mut session = SessionUi::new(peer(123_456_789), true);
        session.apply_display_list(
            vec![screen(1, true), screen(2, true), screen(3, true)],
            "display:1".into(),
        );
        session.pending_display = Some(PendingSwitch {
            display_id: format!("display:{n}"),
            since,
        });
        session
    }

    #[test]
    fn a_display_list_naming_the_pending_display_completes_the_switch() {
        let mut session = switching_to(2, Instant::now());
        let answered =
            session.apply_display_list(vec![screen(1, true), screen(2, true)], "display:2".into());
        assert!(answered);
        assert_eq!(session.pending_display, None);
        assert_eq!(session.active_display, "display:2");
    }

    #[test]
    fn a_display_list_for_another_display_leaves_the_switch_pending() {
        let mut session = switching_to(2, Instant::now());
        let answered =
            session.apply_display_list(vec![screen(1, true), screen(2, true)], "display:1".into());
        assert!(!answered);
        assert!(session.pending_display.is_some());
    }

    #[test]
    fn a_pending_switch_to_a_display_that_vanished_is_dropped() {
        let mut session = switching_to(2, Instant::now());
        assert!(session.apply_display_list(vec![screen(1, true)], "display:1".into()));
        assert_eq!(session.pending_display, None);
    }

    #[test]
    fn a_failure_for_another_display_does_not_cancel_the_pending_switch() {
        let mut session = switching_to(2, Instant::now());
        assert!(!session.fail_pending_switch("display:3"));
        assert!(session.pending_display.is_some());
        assert!(session.fail_pending_switch("display:2"));
        assert_eq!(session.pending_display, None);
    }

    #[test]
    fn an_unanswered_switch_expires_at_the_timeout_and_not_before() {
        let since = Instant::now();
        let mut session = switching_to(2, since);
        assert_eq!(
            session.expire_pending_switch(since + SWITCH_TIMEOUT - Duration::from_millis(1)),
            None
        );
        let expired = session.expire_pending_switch(since + SWITCH_TIMEOUT);
        assert_eq!(expired.map(|p| p.display_id), Some("display:2".into()));
        assert_eq!(session.pending_display, None);
    }

    #[test]
    fn a_hostile_display_list_is_trimmed_before_it_reaches_the_picker() {
        let mut session = SessionUi::new(peer(123_456_789), true);
        let flood: Vec<DisplayInfo> = (0..1000)
            .map(|n| DisplayInfo {
                name: "\u{1F600}".repeat(10_000),
                ..screen(n, true)
            })
            .collect();
        session.apply_display_list(flood, "display:0".into());
        assert_eq!(session.displays.len(), 16);
        assert!(session
            .displays
            .iter()
            .all(|d| d.name.chars().count() <= 64));
    }

    #[test]
    fn input_does_not_reach_the_host_while_a_switch_is_pending_or_on_a_view_only_display() {
        let mut session = SessionUi::new(peer(123_456_789), true);
        assert!(
            session.input_reaches_host(),
            "nothing known yet: the old default"
        );

        session.apply_display_list(vec![screen(1, true), screen(2, false)], "display:1".into());
        assert!(session.input_reaches_host());

        session.pending_display = Some(PendingSwitch {
            display_id: "display:2".into(),
            since: Instant::now(),
        });
        assert!(!session.input_reaches_host(), "mid-switch");

        session.apply_display_list(vec![screen(1, true), screen(2, false)], "display:2".into());
        assert!(!session.input_reaches_host(), "a view-only display");

        session.apply_display_list(vec![screen(1, true), screen(2, false)], "display:1".into());
        session.permissions.input = false;
        assert!(!session.input_reaches_host(), "the host turned input off");
    }

    #[test]
    fn a_saved_row_names_the_file_it_was_saved_as_not_the_one_offered() {
        let row = transfer(
            1,
            "photo.jpg",
            false,
            TransferPhase::Saved(PathBuf::from("/home/ana/Downloads/photo (2).jpg")),
        );
        assert_eq!(row.status_text(), "saved as photo (2).jpg");
    }

    #[test]
    fn a_peer_without_an_alias_is_labelled_by_its_grouped_id() {
        let mut session = SessionUi::new(peer(123_456_789), true);
        assert_eq!(session.remote_label(), "123 456 789");
        session.remote_alias = Some("   ".into());
        assert_eq!(
            session.remote_label(),
            "123 456 789",
            "a blank alias must not leave the label empty"
        );
        session.remote_alias = Some("Reception".into());
        assert_eq!(session.remote_label(), "Reception");
    }

    #[test]
    fn the_sidebar_never_offers_to_navigate_into_a_session() {
        assert!(!Route::NAV.contains(&Route::Session));
        for route in Route::NAV {
            assert!(!route.label().is_empty());
        }
    }

    #[test]
    fn an_id_that_is_the_desks_own_needs_no_notice_and_every_other_fault_has_one() {
        let ui = |key, standing| DeskIdUi {
            key,
            standing,
            ..DeskIdUi::default()
        };
        let from = PeerId::new(123_456_789).unwrap();
        for standing in [
            IdStanding::Own,
            IdStanding::Moved { from },
            IdStanding::Borrowed,
        ] {
            assert_eq!(ui(KeyStatus::Kept, standing).notice(), None);
        }
        assert!(ui(KeyStatus::Kept, IdStanding::Temporary)
            .notice()
            .is_some());
        assert!(ui(KeyStatus::Kept, IdStanding::InUseElsewhere)
            .notice()
            .is_some());
        let unread = ui(KeyStatus::Unreadable("denied".into()), IdStanding::Borrowed)
            .notice()
            .unwrap();
        assert!(unread.detail.contains("denied"), "{}", unread.detail);
    }
}
