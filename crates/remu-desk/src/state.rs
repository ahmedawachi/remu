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
use std::time::{Duration, Instant};

use remu_input::permissions::PermissionState;
use remu_notify::Access;
use remu_proto::{
    ClipboardKind, ConnectionRecord, DeskOs, DisplayInfo, HostPermissions, IdStatus, InputBlock,
    InputDevice, InputEvent, PeerId, RejectReason, SessionId, SessionStats, Settings,
    TransferError,
};
use uuid::Uuid;

use crate::attention::{Banner, Topic, Who};
use crate::autostart::Autostart;
use crate::exchange::Note;
use crate::hold::Hold;
use crate::mac_setup::{MacSetup, Permission};
use crate::notices::Popup;
use crate::reconnect::Reconnect;
use crate::runtime::{EndedBy, SessionEnd};
use crate::sound::SoundUi;
use crate::special_keys;
use crate::stage_view::ViewMode;
use crate::theme::Palette;
use crate::updates::{Ask, UpdateUi};
use crate::vault::KeyStatus;

/// Which screen is showing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Route {
    #[default]
    Home,
    Desks,
    Settings,
    About,
    Session,
}

impl Route {
    /// The rail's entries, in order. [`Route::Session`] is absent because a
    /// session is entered by connecting, not by navigating.
    pub const NAV: &'static [Route] = &[Route::Home, Route::Desks, Route::Settings, Route::About];

    pub fn label(self) -> &'static str {
        match self {
            Route::Home => "Home",
            Route::Desks => "Desks",
            Route::Settings => "Settings",
            Route::About => "About",
            Route::Session => "Session",
        }
    }
}

/// The part of Settings that is showing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Section {
    #[default]
    General,
    Access,
    Picture,
    Files,
    Network,
    /// macOS only.
    Permissions,
}

impl Section {
    pub fn label(self) -> &'static str {
        match self {
            Section::General => "General",
            Section::Access => "Who can connect",
            Section::Picture => "Picture",
            Section::Files => "Files",
            Section::Network => "Network",
            Section::Permissions => "Mac permissions",
        }
    }

    pub fn on(platform: &str) -> &'static [Section] {
        const ALL: &[Section] = &[
            Section::General,
            Section::Access,
            Section::Picture,
            Section::Files,
            Section::Network,
            Section::Permissions,
        ];
        if platform == "macos" {
            ALL
        } else {
            &ALL[..ALL.len() - 1]
        }
    }
}

/// A call this user placed that is not a session yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CallingUi {
    pub peer: PeerId,
    pub with_password: bool,
}

/// Why the last call came to nothing, said where it was placed until the user
/// changes what they typed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefusedUi {
    pub text: String,
    pub field: RefusedField,
}

/// Which field the answer is about, if it is about one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefusedField {
    Id,
    Password,
    Neither,
}

impl RefusedField {
    fn about(reason: Option<RejectReason>) -> Self {
        match reason {
            Some(RejectReason::BadPassword) => Self::Password,
            Some(RejectReason::PeerOffline) => Self::Id,
            _ => Self::Neither,
        }
    }
}

/// The row that adds a desk by hand, or renames one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DeskForm {
    Add,
    Rename(PeerId),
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
                         take it back now, use Reconnect in Settings, under Network."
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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastKind {
    Ok,
    Info,
    Error,
}

#[derive(Debug, Clone)]
pub struct Toast {
    pub id: u64,
    pub kind: ToastKind,
    pub text: String,
    pub expires_at: Instant,
    /// What the toast offers to do about it, and what that is called.
    pub action: Option<(&'static str, Box<Action>)>,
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
    /// Whether the peer's Remu can play this computer's sound.
    pub hears_sound: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatLine {
    pub mine: bool,
    pub text: String,
    /// When it was sent, or when it arrived here, in Unix milliseconds. Not
    /// what the other desk's clock says, which may be wrong.
    pub at: u64,
}

/// Lines of chat kept. A desk that never stops writing must not be able to
/// fill this one's memory.
const MAX_CHAT_LINES: usize = 1_000;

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
    /// Outgoing: the other desk says it has the file, and where: the name of
    /// the folder, and the file's name there.
    Landed {
        folder: String,
        name: String,
    },
    /// Incoming: verified, and saved at this path.
    Saved(PathBuf),
    /// Through the clipboard, either way: whoever pastes there now gets it.
    OnClipboard,
    /// Incoming: this desk's user declined it.
    Declined,
    Cancelled {
        by_peer: bool,
    },
    Failed(TransferFailure),
}

/// Something that crossed, or can cross, through the clipboard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shared {
    pub kind: ClipboardKind,
    pub size: u64,
    /// Files: how many things were copied, a folder being one.
    pub items: u32,
    /// Files: the name of the first.
    pub label: String,
}

impl Shared {
    /// What to call it in the middle of a sentence.
    pub fn words(&self) -> String {
        match (self.kind, self.items) {
            (ClipboardKind::Image, _) => "a picture".into(),
            (ClipboardKind::Files, 1) if !self.label.is_empty() => self.label.clone(),
            (ClipboardKind::Files, 1) => "a file".into(),
            (ClipboardKind::Files, n) => format!("{n} files"),
            (ClipboardKind::Text | ClipboardKind::Other, _) => "text".into(),
        }
    }

    /// The same at the start of one.
    pub fn sentence(&self) -> String {
        match (self.kind, self.items) {
            (ClipboardKind::Image, _) => "The picture".into(),
            (ClipboardKind::Files, 1) => self.name(),
            (ClipboardKind::Files, n) => format!("What you copied ({n} files)"),
            (ClipboardKind::Text | ClipboardKind::Other, _) => "The text".into(),
        }
    }

    /// What its row under Files is called.
    pub fn name(&self) -> String {
        match (self.items, self.label.as_str()) {
            (0 | 1, "") => "a file".into(),
            (0 | 1, label) => label.to_owned(),
            (n, "") => format!("{n} files"),
            (n, label) => format!("{label} and {} more", n - 1),
        }
    }
}

/// The clipboard, as far as the session's screen shows it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ClipboardUi {
    /// What crossed last, and whether it was sent from here.
    pub last: Option<(Shared, bool)>,
    /// Files copied on the other desk, too many bytes to fetch unasked.
    pub waiting: Option<Shared>,
    /// macOS asks before Remu can look at the clipboard here.
    pub asks: bool,
}

impl ClipboardUi {
    /// Takes the engine's word, and returns files that have just come up for
    /// fetching: the one thing here somebody has to be told about.
    pub fn apply(&mut self, note: Note) -> Option<Shared> {
        match note {
            Note::Crossed { shared, sent } => self.last = Some((shared, sent)),
            Note::Waiting(waiting) => {
                self.waiting.clone_from(&waiting);
                return waiting;
            }
            Note::Asks(asks) => self.asks = asks,
            // Both have updates of their own.
            Note::Row(_) | Note::Toast { .. } => {}
        }
        None
    }
}

/// Why nothing pressed here does anything there, for the controller's user.
pub fn input_blocked_text(why: InputBlock, remote: &str) -> String {
    match why {
        InputBlock::NotAllowed => format!(
            "{remote} does not let Remu use its mouse and keyboard yet. On that Mac, open System \
             Settings, Privacy & Security, Accessibility, and switch Remu on. It works at once."
        ),
        InputBlock::Elevated => format!(
            "The window in front on {remote} runs as administrator, so Windows ignores what Remu \
             types and clicks in it. Run Remu as administrator there, or use another window."
        ),
        InputBlock::Unavailable | InputBlock::Other => {
            format!("{remote} cannot take the mouse and keyboard from here. You can still watch.")
        }
    }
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
            | Self::Landed { .. }
            | Self::Saved(_)
            | Self::OnClipboard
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
            Self::Sent => matches!(
                next,
                Self::Landed { .. } | Self::Failed(_) | Self::Cancelled { by_peer: true }
            ),
            finished if finished.is_terminal() => false,
            _ => next.rank() >= self.rank(),
        }
    }
}

/// A refusal from the desk called `remote`, in words. None starts with the
/// name: the first letter of a row's line is made a capital, and a name is
/// written the way its owner wrote it.
pub fn peer_refusal_text(reason: TransferError, remote: &str) -> String {
    match reason {
        TransferError::NotPermitted => format!("refused, {remote} does not accept files"),
        TransferError::Declined => format!("declined by {remote}"),
        TransferError::TooLarge => format!("too large for {remote}"),
        TransferError::WriteFailed => format!("could not be saved on {remote}"),
        TransferError::ChecksumMismatch => format!("arrived damaged; {remote} discarded it"),
        TransferError::Malformed => {
            format!("arrived as something other than the file announced; {remote} discarded it")
        }
        TransferError::Cancelled => format!("cancelled by {remote}"),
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
    pub fn status_text(&self, remote: &str) -> String {
        match &self.phase {
            TransferPhase::Queued => "queued".into(),
            TransferPhase::Waiting => format!("waiting for {remote} to accept"),
            TransferPhase::Offered => "wants to send you this file".into(),
            TransferPhase::Accepted if self.outgoing => "accepted, waiting its turn".into(),
            TransferPhase::Accepted => "accepted, waiting for data".into(),
            TransferPhase::Active if self.outgoing => "sending".into(),
            TransferPhase::Active => "receiving".into(),
            TransferPhase::Sent => "sent".into(),
            TransferPhase::Landed { folder, .. } => format!("saved in {folder} there"),
            TransferPhase::OnClipboard if self.outgoing => format!("on the clipboard of {remote}"),
            TransferPhase::OnClipboard => "on your clipboard, ready to paste".into(),
            TransferPhase::Saved(path) => format!("saved as {}", file_name(path)),
            TransferPhase::Declined => "declined".into(),
            TransferPhase::Cancelled { by_peer: true } => format!("cancelled by {remote}"),
            TransferPhase::Cancelled { by_peer: false } => "cancelled".into(),
            TransferPhase::Failed(TransferFailure::Peer(reason)) => {
                peer_refusal_text(*reason, remote)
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
/// toasts. An offer, an arrival and a failure do not either: they are news, and
/// [`crate::attention`] says those where they will be seen.
pub fn transfer_toast(row: &TransferRow, new: bool, remote: &str) -> Option<(ToastKind, String)> {
    let name = &row.name;
    match &row.phase {
        // A row that appears already accepted was taken without asking, in a
        // session this desk accepted without asking either.
        TransferPhase::Accepted if new && !row.outgoing => {
            Some((ToastKind::Info, format!("Receiving {name} from {remote}")))
        }
        TransferPhase::Sent => Some((ToastKind::Ok, format!("Sent {name}"))),
        TransferPhase::Landed { folder, .. } => {
            Some((ToastKind::Ok, format!("{name} is on {remote}, in {folder}")))
        }
        TransferPhase::OnClipboard if !row.outgoing => Some((
            ToastKind::Ok,
            format!("{name} from {remote} is on your clipboard, ready to paste"),
        )),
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

/// How long the picture of a display just switched to is waited for. The host
/// answers after it has sent it, so it is here already or about to be.
pub const PICTURE_LATE: Duration = Duration::from_millis(400);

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
    /// What this user saved the desk as.
    pub remote_alias: Option<String>,
    /// What the desk calls itself. A claim: wherever who it is matters, the ID
    /// is beside it.
    pub claims: Option<String>,
    pub chat: Vec<ChatLine>,
    /// Messages that came in while the chat was closed.
    pub unread: usize,
    /// Files that arrived or failed while the list of them was closed.
    pub unseen_files: usize,
    pub chat_draft: String,
    pub transfers: Vec<TransferRow>,
    pub displays: Vec<DisplayInfo>,
    pub active_display: String,
    /// Controller side: a switch waiting for the host's answer.
    pub pending_display: Option<PendingSwitch>,
    /// Controller side: when the host said it had switched, until the first
    /// picture after that.
    pub awaiting_picture: Option<Instant>,
    pub panel: SidePanel,
    pub stats: Option<SessionStats>,
    pub permissions: HostPermissions,
    pub clipboard: ClipboardUi,
    /// Controller side: nothing sent takes effect there, and why.
    pub input_blocked: Option<InputBlock>,
    /// Whether the host's computer is heard on the controller's.
    pub sound: SoundUi,
    /// Controller side: the system the host runs, once it has said. A host
    /// that predates saying so never does.
    pub host_os: Option<DeskOs>,
    /// Controller side: what the person at the host is using. They go first,
    /// so nothing pressed here counts there until they stop.
    pub held_by_person: Option<InputDevice>,
    /// Controller side: this user is only watching, so nothing they press or
    /// type is sent.
    pub view_only: bool,
    /// Controller side: how the remote picture is sized on the stage.
    pub view_mode: ViewMode,
    /// Both data channels are up, so chat and files can be sent. The session
    /// screen opens before this, while the link is still negotiating.
    pub channels_open: bool,
    /// When that was, for how long the session lasted.
    pub opened_at: Option<Instant>,
    /// Controller side: the call was placed with a password, so nobody may be
    /// there to accept another one without it.
    pub with_password: bool,
    /// Controller side: the toolbar stays down.
    pub pinned: bool,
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
            claims: None,
            chat: Vec::new(),
            unread: 0,
            unseen_files: 0,
            chat_draft: String::new(),
            transfers: Vec::new(),
            displays: Vec::new(),
            active_display: String::new(),
            pending_display: None,
            awaiting_picture: None,
            panel: SidePanel::None,
            stats: None,
            permissions: HostPermissions::default(),
            clipboard: ClipboardUi::default(),
            input_blocked: None,
            sound: SoundUi::default(),
            host_os: None,
            held_by_person: None,
            view_only: false,
            view_mode: ViewMode::default(),
            channels_open: false,
            opened_at: None,
            with_password: false,
            pinned: false,
            recording: false,
            frame: None,
        }
    }

    /// Puts a message on the end of the chat.
    pub fn say(&mut self, line: ChatLine) {
        if self.chat.len() >= MAX_CHAT_LINES {
            self.chat.drain(..self.chat.len() + 1 - MAX_CHAT_LINES);
        }
        self.chat.push(line);
    }

    /// What to call the peer: the name this user saved, else the one it gives
    /// itself, else the ID.
    pub fn remote_label(&self) -> String {
        self.remote_name()
            .map_or_else(|| self.remote.grouped(), str::to_owned)
    }

    /// The same, or nothing where there is only the ID.
    pub fn remote_name(&self) -> Option<&str> {
        present(&self.remote_alias).or_else(|| present(&self.claims))
    }

    /// The same for a notice, which has to tell the two names apart.
    pub fn who(&self) -> Who {
        Who {
            id: self.remote,
            saved: present(&self.remote_alias).map(str::to_owned),
            claims: present(&self.claims).map(str::to_owned),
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
            TransferPhase::Sent
            | TransferPhase::Landed { .. }
            | TransferPhase::Saved(_)
            | TransferPhase::OnClipboard => row.size,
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
        let asked = self.pending_display.as_ref().map(|p| p.display_id.as_str());
        if asked == Some(active.as_str()) {
            self.awaiting_picture = Some(Instant::now());
        }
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

    /// A picture came: if a switch was waiting for one, this is it.
    pub fn picture_arrived(&mut self) {
        self.awaiting_picture = None;
    }

    /// Stops waiting for a picture that must have come before the answer did,
    /// which on a still screen is the only one for a while.
    pub fn expire_awaited_picture(&mut self, now: Instant) {
        if self
            .awaiting_picture
            .is_some_and(|since| since + PICTURE_LATE <= now)
        {
            self.awaiting_picture = None;
        }
    }

    /// Whether what is on the screen is on its way to being another display.
    pub fn switching(&self) -> bool {
        self.pending_display.is_some() || self.awaiting_picture.is_some()
    }

    /// Whether the controller's input should go to the host now.
    pub fn input_reaches_host(&self) -> bool {
        Hold::of(self).is_none()
    }

    /// Whether `event` is to be sent now.
    ///
    /// Everything while input reaches the host, and a release of everything
    /// whatever happens: it clears a key that was already held when that
    /// changed. While the person there has the mouse a single release goes too.
    /// The host does nothing with it, but it follows what is down over here, to
    /// know which half of a shortcut to ignore once they stop.
    pub fn sends(&self, event: &InputEvent) -> bool {
        let lifts_one = matches!(event, InputEvent::KeyUp { .. } | InputEvent::MouseUp { .. });
        match Hold::of(self) {
            None => true,
            Some(Hold::PersonThere(_)) if lifts_one => true,
            Some(_) => matches!(event, InputEvent::ReleaseAll),
        }
    }

    /// Why [`input_reaches_host`](Self::input_reaches_host) is false, for the
    /// controls that need it.
    pub fn why_no_input(&self) -> &'static str {
        Hold::of(self).map_or("", Hold::sentence)
    }

    /// Files this user has something to do about, or has not seen the end of.
    pub fn files_to_see(&self) -> usize {
        self.pending_offers() + self.unseen_files
    }

    /// Offers waiting on this desk's user.
    pub fn pending_offers(&self) -> usize {
        self.transfers
            .iter()
            .filter(|r| !r.outgoing && r.phase == TransferPhase::Offered)
            .count()
    }
}

/// A name that has something in it.
fn present(name: &Option<String>) -> Option<&str> {
    name.as_deref().map(str::trim).filter(|n| !n.is_empty())
}

// `egui::TextureHandle` is not `Debug`, and a frame buffer would be noise in a
// log anyway, so the handle is summarized by its dimensions.
impl std::fmt::Debug for SessionUi {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionUi")
            .field("role_is_controller", &self.role_is_controller)
            .field("remote", &self.remote)
            .field("remote_alias", &self.remote_alias)
            .field("claims", &self.claims)
            .field("chat", &self.chat.len())
            .field("transfers", &self.transfers.len())
            .field("displays", &self.displays)
            .field("active_display", &self.active_display)
            .field("pending_display", &self.pending_display)
            .field("panel", &self.panel)
            .field("stats", &self.stats)
            .field("permissions", &self.permissions)
            .field("sound", &self.sound)
            .field("host_os", &self.host_os)
            .field("held_by_person", &self.held_by_person)
            .field("view_only", &self.view_only)
            .field("view_mode", &self.view_mode)
            .field("channels_open", &self.channels_open)
            .field("pinned", &self.pinned)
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

/// The screen a session leaves behind.
#[derive(Clone)]
pub struct EndedUi {
    pub remote: PeerId,
    /// What the desk was called while the session was up.
    pub alias: Option<String>,
    pub controller: bool,
    pub by: EndedBy,
    /// In words, when nobody ended it.
    pub why: String,
    /// How long it was up.
    pub lasted: Duration,
    /// The way back the engine still holds, for a session nobody ended.
    pub reconnect: Option<Reconnect>,
    /// The call for it was placed with a password.
    pub with_password: bool,
    /// How the session was being looked at, for when it is back.
    pub view_only: bool,
    pub view_mode: ViewMode,
    pub pinned: bool,
    /// The last picture, to come back over.
    pub frame: Option<(egui::TextureHandle, [u32; 2])>,
}

// As for [`SessionUi`]: a texture has nothing to print.
impl std::fmt::Debug for EndedUi {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EndedUi")
            .field("remote", &self.remote)
            .field("by", &self.by)
            .field("why", &self.why)
            .field("reconnect", &self.reconnect)
            .finish_non_exhaustive()
    }
}

impl EndedUi {
    /// Whether Remu is getting back into it by itself.
    pub fn returning(&self) -> bool {
        matches!(
            self.reconnect,
            Some(Reconnect::Waiting { .. } | Reconnect::Calling)
        )
    }

    /// Whether calling again takes the password, and it is no longer kept:
    /// without it the call would ask a person who may not be there.
    pub fn needs_password(&self) -> bool {
        match self.reconnect {
            Some(Reconnect::Offered { password_gone, .. }) => password_gone,
            Some(_) => false,
            None => self.with_password,
        }
    }

    pub fn remote_label(&self) -> String {
        present(&self.alias).map_or_else(|| self.remote.grouped(), str::to_owned)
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
    /// What is on disk and in force, which is what every screen but Settings
    /// goes by.
    pub saved: Settings,
    pub section: Section,
    pub history: Vec<ConnectionRecord>,
    pub toasts: Vec<Toast>,
    /// What came in and is not on the screen, one for each panel at most.
    pub banners: Vec<Banner>,
    /// The same in a small window, where the system shows no notifications.
    pub popup: Option<Popup>,
    /// Whether the system shows notifications.
    pub notifications: Access,
    pub incoming: Option<IncomingRequest>,
    pub session: Option<SessionUi>,
    /// The session that ended last, until the user leaves its screen.
    pub ended: Option<EndedUi>,
    pub calling: Option<CallingUi>,
    pub refused: Option<RefusedUi>,
    /// The user has copied the ID since it changed, so they know it.
    pub id_seen: bool,
    /// The computer's own name, which this desk goes by until its user picks
    /// another.
    pub computer_name: Option<String>,
    /// How far this computer's clock is ahead of UTC, in seconds.
    pub utc_offset: i32,
    /// The name being typed on Home, while it is.
    pub name_draft: Option<String>,
    /// The window fills the screen, whoever asked for that.
    pub fullscreen: bool,
    pub connect_id: String,
    pub connect_password: String,
    pub new_contact_id: String,
    pub new_contact_alias: String,
    pub desk_form: Option<DeskForm>,
    pub desk_filter: String,
    pub permissions: PermissionsUi,
    /// The macOS setup card: where Remu runs from and what was clicked.
    pub mac_setup: MacSetup,
    /// Whether the system starts Remu at sign-in, as last read from it.
    pub autostart: Autostart,
    /// Why this computer cannot tell when its own mouse and keyboard are being
    /// used, in words, on a system that never says. `None` where it can.
    pub local_input_unseen: Option<&'static str>,
    /// Whether there is a newer Remu, and how far it is.
    pub update: UpdateUi,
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
            saved: Settings::default(),
            section: Section::default(),
            history: Vec::new(),
            toasts: Vec::new(),
            banners: Vec::new(),
            popup: None,
            notifications: Access::Unknown,
            incoming: None,
            session: None,
            ended: None,
            calling: None,
            refused: None,
            id_seen: false,
            computer_name: None,
            utc_offset: 0,
            name_draft: None,
            fullscreen: false,
            connect_id: String::new(),
            connect_password: String::new(),
            new_contact_id: String::new(),
            new_contact_alias: String::new(),
            desk_form: None,
            desk_filter: String::new(),
            permissions: PermissionsUi::default(),
            mac_setup: MacSetup::default(),
            autostart: Autostart::default(),
            local_input_unseen: None,
            update: UpdateUi::default(),
            secret_backend_is_keychain: false,
            version: env!("CARGO_PKG_VERSION").to_owned(),
            platform: std::env::consts::OS.to_owned(),
        }
    }
}

impl AppState {
    /// The request has its answer, either way. The engine takes an answer only
    /// once, and hosting can still fail after a yes, so the question does not
    /// wait for what comes of it.
    pub fn answer_incoming(&mut self) {
        self.incoming = None;
    }

    /// Puts the button that fixes a missing permission on the screen, whatever
    /// "Not now" did, unless the screen is one not to be taken away.
    pub fn bring_back_mac_setup(&mut self) {
        self.mac_setup.hidden = false;
        let stays = match self.route {
            Route::Home | Route::Session => true,
            Route::Settings => self.section == Section::Permissions,
            Route::Desks | Route::About => false,
        };
        if !stays {
            self.route = Route::Home;
        }
    }

    /// A session is being set up. One that is a lost session coming back
    /// looks the way the lost one did.
    ///
    /// Its screen opens at once for the desk being controlled, and for the
    /// one controlling only when it is connected: until then somebody may
    /// still be deciding, and the screen the call was placed on says so.
    pub fn begin_session(&mut self, mut session: SessionUi) {
        self.incoming = None;
        session.remote_alias = self.name_of(session.remote).map(str::to_owned);
        if session.claims.is_none() {
            // Until it says so itself, what it said last time.
            session.claims = self.called(session.remote).map(str::to_owned);
        }
        session.with_password = session.role_is_controller
            && self
                .calling
                .is_some_and(|c| c.peer == session.remote && c.with_password);
        match self
            .ended
            .as_ref()
            .filter(|e| session.role_is_controller && e.remote == session.remote && e.returning())
        {
            Some(ended) => {
                session.with_password = ended.with_password;
                session.view_only = ended.view_only;
                session.view_mode = ended.view_mode;
                session.pinned = ended.pinned;
            }
            None => self.ended = None,
        }
        if !session.role_is_controller {
            self.calling = None;
            self.route = Route::Session;
        }
        self.session = Some(session);
    }

    /// The session can be used.
    pub fn open_session(&mut self, now: Instant) {
        let Some(session) = self.session.as_mut() else {
            return;
        };
        session.channels_open = true;
        session.opened_at = Some(now);
        self.ended = None;
        self.calling = None;
        self.refused = None;
        self.route = Route::Session;
    }

    /// The session, or the call for one, is over.
    pub fn end_session(&mut self, end: &SessionEnd, now: Instant) {
        self.calling = None;
        let session = self.session.take();
        if end.never_opened {
            self.ended = None;
            if self.route == Route::Session {
                self.route = Route::Home;
            }
            self.refused = (end.by != EndedBy::You).then(|| RefusedUi {
                text: end.why.clone(),
                field: RefusedField::about(end.refused),
            });
            return;
        }
        if let Some(ended) = self.ended.as_mut().filter(|e| e.remote == end.remote) {
            // An attempt to get back that failed: what the screen is about is
            // still the session, and why that was lost.
            ended.reconnect = end.reconnect.clone();
        } else {
            let session = session.unwrap_or_else(|| SessionUi::new(end.remote, end.controller));
            let alias = session.remote_name().map(str::to_owned);
            self.ended = Some(EndedUi {
                remote: end.remote,
                alias,
                controller: end.controller,
                by: end.by,
                why: end.why.clone(),
                lasted: session
                    .opened_at
                    .map_or(Duration::ZERO, |at| now.saturating_duration_since(at)),
                reconnect: end.reconnect.clone(),
                with_password: session.with_password,
                view_only: session.view_only,
                view_mode: session.view_mode,
                pinned: session.pinned,
                frame: session.frame,
            });
        }
        self.route = Route::Session;
    }

    /// What this user calls a desk, if they named it.
    pub fn name_of(&self, id: PeerId) -> Option<&str> {
        self.known(id).and_then(|r| present(&r.alias))
    }

    /// What a desk goes by here: the name this user gave it, else the one it
    /// gave itself when last connected to.
    pub fn called(&self, id: PeerId) -> Option<&str> {
        self.name_of(id)
            .or_else(|| self.known(id).and_then(|r| present(&r.announced_name)))
    }

    /// The same for a notice, which has to tell the two names apart.
    pub fn who(&self, id: PeerId) -> Who {
        let announced = self.known(id).and_then(|r| present(&r.announced_name));
        Who {
            id,
            saved: self.name_of(id).map(str::to_owned),
            claims: announced.map(str::to_owned),
        }
    }

    fn known(&self, id: PeerId) -> Option<&ConnectionRecord> {
        self.history.iter().find(|r| r.peer_id == id)
    }

    /// What this desk is called: what its user chose, else what the computer
    /// is.
    pub fn my_name(&self) -> Option<&str> {
        match self.saved.alias.trim() {
            "" => self.computer_name.as_deref(),
            chosen => Some(chosen),
        }
    }

    /// Whether Settings holds something that has not been saved.
    pub fn unsaved(&self) -> bool {
        self.settings != self.saved
    }

    /// Whether what is on the screen is a live remote desk.
    pub fn controlling(&self) -> bool {
        self.route == Route::Session
            && self
                .session
                .as_ref()
                .is_some_and(|s| s.role_is_controller && s.channels_open)
    }

    /// Nobody is connected, calling, being called, or on their way back, so
    /// Remu can close without taking anything from anybody.
    pub fn between_sessions(&self) -> bool {
        self.session.is_none()
            && self.calling.is_none()
            && self.incoming.is_none()
            && !self.ended.as_ref().is_some_and(EndedUi::returning)
    }

    /// The session gets the whole window, without the rail.
    pub fn in_session(&self) -> bool {
        self.route == Route::Session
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

    /// Applies a field edit a view reported.
    pub fn apply_edit(&mut self, edit: Edit) {
        match edit {
            Edit::ConnectId(value) => {
                self.connect_id = value;
                self.refused = None;
            }
            Edit::ConnectPassword(value) => {
                self.connect_password = value;
                self.refused = None;
            }
            Edit::NewContactId(value) => self.new_contact_id = value,
            Edit::NewContactAlias(value) => self.new_contact_alias = value,
            Edit::DeskFilter(value) => self.desk_filter = value,
            Edit::MyName(value) => self.name_draft = Some(value),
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
    DeskFilter(String),
    MyName(String),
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
    /// The user left the ID field with something in it that is not an ID.
    BadDeskId,
    /// Bring up the connect field, ready to type in.
    FocusConnect,
    /// The same for the password beside it, once the ID is filled in.
    FocusPassword,
    AcceptIncoming,
    DeclineIncoming,
    EndSession,
    SendChat(String),
    /// The paste shortcut, meant for the other desk: `keys` is all of it, for
    /// the engine to send once what is on the clipboard here is there. `text`
    /// is what the window found on it, if it found any.
    Paste {
        text: Option<String>,
        keys: Vec<InputEvent>,
    },
    /// Read this computer's clipboard and share what it holds.
    SendMyClipboard,
    /// Bring the files copied on the other desk over to this clipboard.
    FetchClipboard,
    /// Show a received file in this system's file manager.
    ShowInFolder(PathBuf),
    PickFiles,
    /// Files dropped onto the session window.
    SendFiles(Vec<PathBuf>),
    AcceptFile(Uuid),
    DeclineFile(Uuid),
    CancelTransfer(Uuid),
    /// Choose the folder received files are saved to.
    ChooseDownloadDir,
    SwitchDisplay(String),
    /// Whether the pointer at the edge of the picture moves to the display
    /// past it. Kept at once, not with the Settings page.
    FollowDisplays(bool),
    ToggleRecording,
    ToggleFullscreen,
    SetPanel(SidePanel),
    SaveSettings,
    DiscardSettings,
    ShowSection(Section),
    /// Start Remu at sign-in or stop doing so. Applied at once and kept by
    /// the system rather than in the settings.
    SetAutostart(bool),
    ReconnectRelay,
    /// See [`crate::updates`].
    Update(Ask),
    /// Save the desk in the form: a new one, or a new name for one.
    AddContact,
    OpenDeskForm(DeskForm),
    CloseDeskForm,
    /// Put a removed desk back as it was.
    RestoreContact(ConnectionRecord),
    RemoveContact(PeerId),
    SetFavorite(PeerId, bool),
    ConnectTo(PeerId),
    CopyMyId,
    /// Name this desk, on Home.
    EditMyName,
    SaveMyName,
    KeepMyName,
    CopyId(PeerId),
    DismissToast(u64),
    /// Take the notice about this panel off the picture.
    DismissBanner(SidePanel),
    /// Bring Remu forward, at what a notice is about.
    OpenNotice(Topic),
    DismissPopup,
    /// Let the system show notifications: its question, or its settings.
    AllowNotifications,
    /// The pointer is on a toast: somebody is reading it.
    HoldToast(u64),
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
    /// How loud the other desk is here. `keep` once the user is done, which is
    /// when it is written down.
    SetSound {
        volume: u8,
        muted: bool,
        keep: bool,
    },
    /// The desk being controlled: share this computer's sound, or stop.
    ShareSound(bool),
    PinToolbar(bool),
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

    const DESK: u32 = 222_222_222;

    fn lost(reconnect: Option<Reconnect>, why: &str) -> SessionEnd {
        SessionEnd {
            remote: peer(DESK),
            controller: true,
            by: EndedBy::Nobody,
            why: why.into(),
            refused: None,
            never_opened: false,
            reconnect,
        }
    }

    fn waiting() -> Option<Reconnect> {
        Some(Reconnect::Calling)
    }

    /// A state with a session this desk is controlling.
    fn up() -> AppState {
        let mut state = AppState::default();
        state.begin_session(SessionUi::new(peer(DESK), true));
        state.open_session(Instant::now());
        state
    }

    #[test]
    fn a_refused_call_is_answered_where_it_was_placed_and_not_as_a_session() {
        let mut state = AppState {
            calling: Some(CallingUi {
                peer: peer(DESK),
                with_password: true,
            }),
            ..AppState::default()
        };
        state.begin_session(SessionUi::new(peer(DESK), true));
        assert_eq!(state.route, Route::Home, "nobody has let it in yet");

        let end = SessionEnd {
            never_opened: true,
            by: EndedBy::Them,
            refused: Some(RejectReason::BadPassword),
            ..lost(None, "The password is not right.")
        };
        state.end_session(&end, Instant::now());
        assert_eq!(state.route, Route::Home);
        assert!(state.ended.is_none() && state.calling.is_none() && state.session.is_none());
        let refused = state.refused.expect("it says why");
        assert_eq!(refused.text, "The password is not right.");
        assert_eq!(refused.field, RefusedField::Password);
    }

    #[test]
    fn a_call_the_user_gave_up_needs_no_explaining() {
        let mut state = AppState::default();
        state.begin_session(SessionUi::new(peer(DESK), true));
        let end = SessionEnd {
            never_opened: true,
            by: EndedBy::You,
            ..lost(None, "")
        };
        state.end_session(&end, Instant::now());
        assert_eq!(state.refused, None);
        assert_eq!(state.route, Route::Home);
    }

    #[test]
    fn a_session_that_comes_back_is_shown_the_way_the_lost_one_was() {
        let mut state = up();
        if let Some(session) = state.session.as_mut() {
            session.view_only = true;
            session.view_mode = ViewMode::Original;
        }
        state.end_session(&lost(waiting(), "It vanished."), Instant::now());
        assert_eq!(state.route, Route::Session);

        // The first attempt fails half way: the screen still says why the
        // session was lost, not why the attempt failed.
        state.begin_session(SessionUi::new(peer(DESK), true));
        assert_eq!(state.route, Route::Session);
        state.end_session(&lost(waiting(), "No answer."), Instant::now());
        assert_eq!(state.ended.as_ref().unwrap().why, "It vanished.");

        state.begin_session(SessionUi::new(peer(DESK), true));
        state.open_session(Instant::now());
        let session = state.session.as_ref().unwrap();
        assert!(session.view_only);
        assert_eq!(session.view_mode, ViewMode::Original);
        assert!(state.ended.is_none());
    }

    #[test]
    fn a_session_remembers_that_it_took_a_password_even_after_coming_back() {
        for with_password in [true, false] {
            let mut state = AppState {
                calling: Some(CallingUi {
                    peer: peer(DESK),
                    with_password,
                }),
                ..AppState::default()
            };
            state.begin_session(SessionUi::new(peer(DESK), true));
            state.open_session(Instant::now());
            state.end_session(&lost(waiting(), "It vanished."), Instant::now());
            assert!(
                !state.ended.as_ref().unwrap().needs_password(),
                "the engine still has it"
            );
            state.begin_session(SessionUi::new(peer(DESK), true));
            state.open_session(Instant::now());
            let end = SessionEnd {
                by: EndedBy::You,
                ..lost(None, "")
            };
            state.end_session(&end, Instant::now());
            assert_eq!(state.ended.unwrap().needs_password(), with_password);
        }
    }

    #[test]
    fn remu_is_only_free_to_close_when_nobody_would_notice() {
        assert!(AppState::default().between_sessions());
        let mut state = up();
        assert!(!state.between_sessions());
        state.end_session(&lost(waiting(), "It vanished."), Instant::now());
        assert!(!state.between_sessions(), "it is getting back into it");
        state.end_session(&lost(None, ""), Instant::now());
        assert!(state.between_sessions());
        state.calling = Some(CallingUi {
            peer: peer(DESK),
            with_password: false,
        });
        assert!(!state.between_sessions());
    }

    #[test]
    fn view_only_does_not_carry_over_to_another_desk() {
        let mut state = up();
        state.session.as_mut().unwrap().view_only = true;
        state.end_session(&lost(waiting(), "It vanished."), Instant::now());
        state.begin_session(SessionUi::new(peer(333_333_333), true));
        assert!(!state.session.as_ref().unwrap().view_only);
        assert!(state.ended.is_none());
    }

    #[test]
    fn a_session_someone_ended_says_who_and_how_long_it_was() {
        for by in [EndedBy::You, EndedBy::Them] {
            let mut state = AppState::default();
            let start = Instant::now();
            state.begin_session(SessionUi::new(peer(DESK), true));
            state.open_session(start);
            let end = SessionEnd {
                by,
                ..lost(None, "")
            };
            state.end_session(&end, start + Duration::from_secs(720));
            assert_eq!(state.route, Route::Session);
            let ended = state.ended.expect("a screen, not a toast");
            assert_eq!(ended.by, by);
            assert_eq!(ended.lasted, Duration::from_secs(720));
            assert!(!ended.returning());
        }
    }

    #[test]
    fn a_name_the_other_desk_gives_itself_is_never_taken_for_a_saved_one() {
        let mut state = AppState::default();
        let mut session = SessionUi::new(peer(DESK), false);
        session.claims = Some("Your bank".into());
        state.begin_session(session);
        let session = state.session.as_ref().unwrap();
        assert_eq!(session.remote_label(), "Your bank");
        assert_eq!(
            session.remote_alias, None,
            "so the screen can say whose it is"
        );
        assert_eq!(state.name_of(peer(DESK)), None);

        state.history = vec![ConnectionRecord {
            peer_id: peer(DESK),
            alias: Some("Site office".into()),
            last_connected_at: 0,
            favorite: false,
            announced_name: None,
        }];
        let mut session = SessionUi::new(peer(DESK), false);
        session.claims = Some("Your bank".into());
        state.begin_session(session);
        assert_eq!(state.session.unwrap().remote_label(), "Site office");
    }

    #[test]
    fn a_draft_counts_as_unsaved_until_it_matches_what_is_saved() {
        let mut state = AppState::default();
        assert!(!state.unsaved());
        let mut draft = state.settings.clone();
        draft.alias = "Reception PC".into();
        state.apply_edit(Edit::Settings(Box::new(draft.clone())));
        assert!(state.unsaved());
        state.saved = draft;
        assert!(!state.unsaved());
    }

    #[test]
    fn every_link_status_has_a_label() {
        let cases = [
            (LinkStatus::Offline, "Disconnected"),
            (LinkStatus::Connecting, "Connecting…"),
            (LinkStatus::Ready, "Ready"),
            (LinkStatus::Calling, "Calling…"),
            (LinkStatus::Incoming, "Incoming…"),
            (LinkStatus::Negotiating, "Negotiating…"),
            (LinkStatus::Connected, "Connected"),
            (
                LinkStatus::Failed("relay refused the token".into()),
                "relay refused the token",
            ),
        ];
        for (status, label) in cases {
            assert_eq!(status.label(), label, "label for {status:?}");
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
                    action: None,
                    expires_at: now - Duration::from_millis(1),
                },
                Toast {
                    id: 2,
                    kind: ToastKind::Error,
                    text: "still here".into(),
                    action: None,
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
            action: None,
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
    fn a_file_toasts_when_it_is_sent_or_stopped_and_what_is_news_is_not_said_twice() {
        let session = SessionUi::new(peer(123_456_789), true);
        let toast = |phase, outgoing| {
            transfer_toast(
                &transfer(1, "budget.xlsx", outgoing, phase),
                false,
                "Reception PC",
            )
        };
        let (kind, text) = toast(TransferPhase::Sent, true).expect("the end of our own doing");
        assert_eq!((kind, text.as_str()), (ToastKind::Ok, "Sent budget.xlsx"));
        let stopped = toast(TransferPhase::Cancelled { by_peer: true }, false);
        assert!(stopped.unwrap().1.contains("Reception PC"));
        for phase in [
            TransferPhase::Offered,
            TransferPhase::Saved(PathBuf::from("/tmp/budget.xlsx")),
            TransferPhase::Failed(TransferFailure::Local("No space left".into())),
        ] {
            let row = transfer(1, "budget.xlsx", false, phase.clone());
            assert_eq!(toast(phase, false), None);
            assert!(crate::attention::News::of_transfer(&row, &session.who()).is_some());
        }
        assert_eq!(toast(TransferPhase::Active, false), None);
    }

    #[test]
    fn a_refusal_from_the_peer_is_worded_by_its_reason_not_its_debug_name() {
        let row = transfer(
            1,
            "a.bin",
            true,
            TransferPhase::Failed(TransferFailure::Peer(TransferError::NotPermitted)),
        );
        assert_eq!(
            row.status_text("Reception PC"),
            "refused, Reception PC does not accept files"
        );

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
            all.iter().map(|r| peer_refusal_text(*r, "it-1")).collect();
        assert_eq!(texts.len(), all.len(), "two reasons read the same");
        for reason in all {
            let text = peer_refusal_text(reason, "it-1");
            assert!(text.contains("it-1"), "{text}");
            assert!(!text.starts_with("it-1"), "{text}");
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
            input_block: None,
            bounds: None,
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

        session.apply_display_list(vec![screen(1, true), screen(2, true)], "display:2".into());
        assert!(!session.input_reaches_host(), "the old picture is still up");
        session.picture_arrived();
        assert!(session.input_reaches_host());

        session.apply_display_list(vec![screen(1, true), screen(2, false)], "display:2".into());
        assert!(!session.input_reaches_host(), "a view-only display");

        session.apply_display_list(vec![screen(1, true), screen(2, false)], "display:1".into());
        session.permissions.input = false;
        assert!(!session.input_reaches_host(), "the host turned input off");
    }

    #[test]
    fn while_the_person_there_has_the_mouse_only_releases_are_sent() {
        let mut session = SessionUi::new(peer(123_456_789), true);
        let moved = InputEvent::MouseMove { x: 0.5, y: 0.5 };
        let press = InputEvent::MouseDown {
            button: remu_proto::MouseButton::Left,
            x: 0.5,
            y: 0.5,
        };
        let lift = InputEvent::MouseUp {
            button: remu_proto::MouseButton::Left,
            x: 0.5,
            y: 0.5,
        };
        let sent = |session: &SessionUi| {
            [&moved, &press, &lift, &InputEvent::ReleaseAll].map(|event| session.sends(event))
        };
        assert_eq!(sent(&session), [true; 4]);

        session.held_by_person = Some(InputDevice::Mouse);
        assert!(!session.input_reaches_host());
        assert_eq!(
            session.why_no_input(),
            "The person there is using the mouse"
        );
        assert_eq!(sent(&session), [false, false, true, true]);

        // Anything else that stops input stops a single release as well: it
        // says where the pointer is, which may be on another screen by now.
        session.view_only = true;
        assert_eq!(sent(&session), [false, false, false, true]);
    }

    #[test]
    fn a_picture_that_came_before_the_answer_is_not_waited_for_long() {
        let mut session = SessionUi::new(peer(123_456_789), true);
        session.pending_display = Some(PendingSwitch {
            display_id: "display:2".into(),
            since: Instant::now(),
        });
        session.apply_display_list(vec![screen(1, true), screen(2, true)], "display:2".into());
        assert!(session.switching());
        session.expire_awaited_picture(Instant::now());
        assert!(session.switching());
        session.expire_awaited_picture(Instant::now() + PICTURE_LATE);
        assert!(session.input_reaches_host());
    }

    #[test]
    fn a_list_nobody_asked_for_waits_for_nothing() {
        let mut session = SessionUi::new(peer(123_456_789), true);
        session.apply_display_list(vec![screen(1, true)], "display:1".into());
        assert!(!session.switching());
    }

    #[test]
    fn a_saved_row_names_the_file_it_was_saved_as_not_the_one_offered() {
        let row = transfer(
            1,
            "photo.jpg",
            false,
            TransferPhase::Saved(PathBuf::from("/home/ana/Downloads/photo (2).jpg")),
        );
        assert_eq!(row.status_text("Reception PC"), "saved as photo (2).jpg");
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
        session.claims = Some("RECEPTION-7".into());
        assert_eq!(session.remote_label(), "RECEPTION-7");
        session.remote_alias = Some("Reception".into());
        assert_eq!(
            session.remote_label(),
            "Reception",
            "saved here, so it wins"
        );
    }

    #[test]
    fn a_chat_that_never_stops_keeps_its_newest_lines() {
        let mut session = SessionUi::new(peer(DESK), true);
        for n in 0..2_500u64 {
            session.say(ChatLine {
                mine: false,
                text: n.to_string(),
                at: n,
            });
        }
        assert_eq!(session.chat.len(), MAX_CHAT_LINES);
        assert_eq!(session.chat.last().unwrap().text, "2499");
        assert_eq!(session.chat[0].text, "1500");
    }

    #[test]
    fn a_desk_goes_by_the_computers_name_until_its_user_picks_one() {
        let mut state = AppState::default();
        assert_eq!(state.my_name(), None);
        state.computer_name = Some("WIN-7F3K".into());
        assert_eq!(state.my_name(), Some("WIN-7F3K"));
        state.saved.alias = " IT-1.OFFICE ".into();
        assert_eq!(state.my_name(), Some("IT-1.OFFICE"));
    }

    #[test]
    fn a_session_starts_with_the_name_the_desk_had_last_time() {
        let mut state = AppState {
            history: vec![ConnectionRecord {
                peer_id: peer(DESK),
                alias: None,
                last_connected_at: 1,
                favorite: false,
                announced_name: Some("IT-1.OFFICE".into()),
            }],
            ..AppState::default()
        };
        state.begin_session(SessionUi::new(peer(DESK), true));
        let session = state.session.as_ref().unwrap();
        assert_eq!(session.remote_label(), "IT-1.OFFICE");
        assert_eq!(session.remote_alias, None, "it was never saved");
    }

    #[test]
    fn the_rail_never_offers_to_navigate_into_a_session() {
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
