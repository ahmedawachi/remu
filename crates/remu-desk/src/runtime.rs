//! The engine behind the UI: relay, session lifecycle, and the media loops.
//!
//! The views are pure and the shell only mutates state, so everything that
//! blocks, waits or talks to the world lives here. The boundary is two
//! channels: the shell sends [`Command`]s and drains [`Update`]s once a frame,
//! and neither side ever holds a lock the other needs.
//!
//! Four execution contexts, deliberately separated:
//!
//! - a **tokio runtime** owning the WebSocket and all WebRTC I/O;
//! - a **capture thread** per hosted session, because capture and H.264
//!   encoding are blocking and must never stall the reactor;
//! - an **input thread** per hosted session, so the ledger of keys held down
//!   on the host has one owner, and typing a long text never stalls the
//!   reactor either;
//! - a **decode thread** per controlled session, for the same reason.
//!
//! Frames move by channel and are *moved*, never shared, so no frame is ever
//! behind a mutex on the hot path.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender};
use remu_proto::{
    auth, sanitize_filename, ClientToServer, ControlMessage, DeskOs, DeskSecret, DisplayInfo,
    DisplaySwitchError, HostPermissions, IdStatus, InputBlock, InputDevice, InputEvent, KeyCode,
    PeerId, RejectReason, ServerToClient, SessionDescription, SessionId, SessionStats, Settings,
    TransferError,
};
use remu_session::ice::{self, IceConfig, IceOffer};
use remu_session::peer::{ConnState, PeerSession, Role, SessionEvent};
use remu_session::transfer::{FileReceiver, FileSender};
use remu_session::{DialError, RelayClient, RelayEvent, RelayOptions, SessionError};
use tokio::sync::mpsc;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::clipboard::{self, ClipboardError, ClipboardWorker, Content};
use crate::displays::{self, HostDisplays, SwitchDecision};
use crate::exchange::{Allowed, Do, Exchange, Note, Rules, Why, WATCH};
use crate::exchange_io::{Event, Io};
use crate::guard::{self, Challenges, PasswordGuard};
use crate::host_input::HostInput;
use crate::keyframes::{ForcedKeyframes, KeyframeRequests};
use crate::lock_screen;
use crate::reconnect::{Reconnect, Redial, Step};
use crate::shelf::Shelf;
use crate::sound::{SessionSound, SoundEvent, SoundEvents, SoundUi};
use crate::special_keys;
use crate::state::{LinkStatus, TransferFailure, TransferPhase, TransferRow};
use crate::transfers::{self, EndedStage, Inbound, OfferVerdict, TransferDone, Transfers};

/// Frames the decoder may fall behind before we start dropping.
///
/// Small on purpose: in a remote session a late frame is worthless, and the
/// only thing a deep queue buys is latency the user feels as lag.
const FRAME_QUEUE: usize = 2;

/// How often a controller with no decoded picture yet checks whether to ask
/// the host for a keyframe again. The asking itself is paced by
/// [`crate::keyframes::REQUEST_INTERVAL`]; this only bounds how late a request
/// can be.
const KEYFRAME_TICK: Duration = Duration::from_millis(250);

/// How long the prompt waits for the person at this desk. Until it is answered
/// nobody else can be, so it cannot wait forever for someone who is not there.
const PROMPT_TIMEOUT: Duration = Duration::from_secs(60);

/// How many of each kind of droppable update may wait for the UI at once.
/// See [`Emitter::send`]. Indexed by [`Shed`].
///
/// One frame notice and one stats report are all that is ever worth having:
/// the frame is in the [`FrameSlot`] and a newer notice would point at the
/// same one, and stats are replaced every second.
const SHED_BUDGETS: [usize; 4] = [1, 1, 256, 1024];

/// Something the UI asks the engine to do.
#[derive(Debug)]
pub enum Command {
    /// Re-register with the relay now, even if nothing about it changed — the
    /// "Reconnect relay" button. Deferred while a session is up; see
    /// [`Command::ApplySettings`] for why.
    ConnectRelay(Box<Settings>),
    /// Saved settings. Reconnects the relay only when the relay URL, token or
    /// alias changed, and never under a live session: dropping the relay
    /// connection makes the relay tell the other desk this one has gone, which
    /// ends the session on their side. Saving a toggle mid-call used to do
    /// exactly that.
    ApplySettings(Box<Settings>),
    /// Control the desk with this ID. The password may be empty.
    Connect {
        peer: PeerId,
        password: String,
    },
    AcceptIncoming,
    DeclineIncoming,
    EndSession,
    /// Controller side: get back into the session that was lost, now.
    Reconnect,
    /// Controller side: make no more automatic attempts to get back.
    StopReconnecting,
    /// Controller side: the user moved on; keep nothing about the lost session.
    ForgetSession,
    SendChat(String),
    /// Controller side: the paste shortcut. `keys` is all of it, sent once the
    /// host has what is on this clipboard.
    Paste {
        text: Option<String>,
        keys: Vec<InputEvent>,
    },
    /// Controller side: read this computer's clipboard and share it.
    SendMyClipboard,
    /// Controller side: fetch the files copied on the host.
    FetchClipboard,
    /// Controller side: whether the other desk's window has the keyboard, so
    /// that what was copied elsewhere on this computer should follow it there.
    ClipboardFocus(bool),
    /// Controller side: the user only watches from here on, so a paste still
    /// waiting for its contents is not pressed.
    OnlyWatch,
    /// Files to send, from the picker or dropped on the window.
    SendFiles(Vec<PathBuf>),
    AcceptFile(Uuid),
    DeclineFile(Uuid),
    CancelTransfer(Uuid),
    SwitchDisplay(String),
    RemoteInput(InputEvent),
    /// Controller side: press this chord on the host, then release it.
    SendKeys(&'static [KeyCode]),
    /// Controller side: ask the host to lock its screen.
    LockScreen,
    /// Controller side: how loud the other desk is here, in percent.
    SetSound {
        volume: u8,
        muted: bool,
    },
    Shutdown,
}

/// Something that happened, for the UI to reflect.
///
/// `Debug` is hand-written for one reason: a derived one prints every byte of
/// a decoded frame, which turns a single trace line into megabytes and made
/// the end-to-end test emit 64 MB of pixel values.
pub enum Update {
    Link(LinkStatus),
    MyId(PeerId),
    /// How the ID in the [`Update::MyId`] just before this one stands.
    IdStanding {
        relay: String,
        id: PeerId,
        /// `None` from a relay that keeps no IDs, or for a desk with no key.
        status: Option<IdStatus>,
        /// The ID this relay gave this desk before, when it is a different
        /// one.
        previous: Option<PeerId>,
        /// Whether to ask this relay for this ID from now on.
        remember: bool,
    },
    /// Another copy of this desk took its ID over. The engine leaves it alone
    /// until that copy is gone, or until it is told to reconnect.
    IdInUseElsewhere,
    /// The desks that have signed in here with the password, newest first,
    /// after one more did.
    PasswordDesks(Vec<PeerId>),
    Incoming {
        from: PeerId,
        alias: Option<String>,
        session_id: SessionId,
        authenticated: bool,
        /// Whether its Remu is new enough to play this computer's sound.
        hears_sound: bool,
    },
    IncomingWithdrawn(Withdrawn),
    SessionStarted {
        remote: PeerId,
        alias: Option<String>,
        controller: bool,
    },
    SessionEnded(SessionEnd),
    /// Controller side: where getting back into a lost session stands.
    Reconnect(Reconnect),
    /// A decoded frame is waiting in [`Runtime::take_frame`]. The pixels are
    /// not in the update: see [`FrameSlot`].
    FrameReady {
        width: u32,
        height: u32,
    },
    /// Controller side: the system the host runs.
    HostOs(DeskOs),
    /// What the other desk calls itself: a claim, already cut to one line.
    RemoteName(String),
    /// Controller side: what the host currently allows.
    Permissions(HostPermissions),
    /// Controller side: the person at the host is using this, so what is
    /// pressed here is dropped there. `None` once they have stopped.
    ///
    /// Where to read it and not what it says, so that one waiting in the queue
    /// is never out of date and a host that changes its mind without end fills
    /// nothing.
    InputHeld(PersonThere),
    /// Controller side: whether the host's system keeps input out, and why.
    InputBlocked(Option<InputBlock>),
    /// What became of the clipboard. Never a row or a toast, which have
    /// updates of their own.
    Clipboard(Note),
    /// Whether the host's computer is heard on the controller's.
    Sound(SoundUi),
    /// Controller side: the host did not switch to `source_id`, and why, in
    /// words for the user.
    DisplaySwitchFailed {
        source_id: String,
        reason: String,
    },
    Displays {
        displays: Vec<DisplayInfo>,
        active: String,
    },
    Chat {
        text: String,
        at: u64,
    },
    /// A file transfer's row, replacing any earlier one with the same id.
    Transfer(TransferRow),
    /// Both data channels are up: chat and files can be sent.
    ChannelsOpen,
    /// The folder picker returned; the settings draft should take it.
    DownloadDirPicked(PathBuf),
    Stats(SessionStats),
    Toast {
        error: bool,
        text: String,
    },
    /// Someone asked to control this desk and it could not share its screen,
    /// because macOS has not allowed screen recording. Its own update, not a
    /// toast, because the answer is a button to press rather than words.
    ScreenRecordingRefused,
    /// Someone has started asking to control this desk: the first word of an
    /// attempt, ahead of any prompt or automatic accept, so a Mac missing a
    /// permission can open System Settings while the caller waits.
    ControlAsked,
}

/// Controller side: what the person at the host is using, as last heard.
pub type PersonThere = Arc<Mutex<Option<InputDevice>>>;

/// Why an incoming prompt went away without an answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Withdrawn {
    /// The caller gave up.
    HungUp,
    /// Nobody here answered in time.
    NoAnswer,
    /// Another desk signed in with the password while the prompt was open.
    SignedInOver,
}

/// Who ended a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndedBy {
    You,
    Them,
    /// The connection, or the other computer, went away.
    Nobody,
}

/// How a session ended, or a call for one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionEnd {
    pub remote: PeerId,
    pub controller: bool,
    pub by: EndedBy,
    /// In words, for the user. Empty when `by` says it all.
    pub why: String,
    /// Set when the other desk, or the relay in its name, turned it away.
    pub refused: Option<RejectReason>,
    /// The call was given up, refused or lost before there was a session.
    pub never_opened: bool,
    /// Set when nobody ended it and this desk was controlling: the way back.
    pub reconnect: Option<Reconnect>,
}

impl std::fmt::Debug for Update {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Update::Link(link) => write!(f, "Link({link:?})"),
            Update::MyId(id) => write!(f, "MyId({id})"),
            Update::Incoming {
                from,
                authenticated,
                ..
            } => {
                write!(f, "Incoming(from={from}, authenticated={authenticated})")
            }
            Update::IdStanding {
                id,
                status,
                previous,
                ..
            } => write!(f, "IdStanding({id}, {status:?}, previous={previous:?})"),
            Update::IdInUseElsewhere => write!(f, "IdInUseElsewhere"),
            Update::PasswordDesks(desks) => write!(f, "PasswordDesks({})", desks.len()),
            Update::IncomingWithdrawn(why) => write!(f, "IncomingWithdrawn({why:?})"),
            Update::SessionStarted {
                remote, controller, ..
            } => {
                write!(
                    f,
                    "SessionStarted(remote={remote}, controller={controller})"
                )
            }
            Update::SessionEnded(end) => {
                write!(
                    f,
                    "SessionEnded({:?}, {}, {:?})",
                    end.by, end.why, end.reconnect
                )
            }
            Update::Reconnect(state) => write!(f, "Reconnect({state:?})"),
            Update::FrameReady { width, height } => write!(f, "FrameReady({width}x{height})"),
            Update::HostOs(os) => write!(f, "HostOs({os:?})"),
            Update::RemoteName(name) => write!(f, "RemoteName({name:?})"),
            Update::Permissions(p) => write!(f, "Permissions({p:?})"),
            Update::InputHeld(_) => write!(f, "InputHeld"),
            Update::InputBlocked(why) => write!(f, "InputBlocked({why:?})"),
            Update::Clipboard(note) => write!(f, "Clipboard({note:?})"),
            Update::Sound(sound) => write!(f, "Sound({sound:?})"),
            Update::DisplaySwitchFailed { reason, .. } => {
                write!(f, "DisplaySwitchFailed({reason})")
            }
            Update::Displays { displays, active } => {
                write!(f, "Displays({} available, active={active})", displays.len())
            }
            Update::Chat { text, .. } => write!(f, "Chat({} chars)", text.chars().count()),
            Update::Transfer(row) => write!(
                f,
                "Transfer({}, {:?}, {}/{})",
                row.transfer_id, row.phase, row.transferred, row.size
            ),
            Update::ChannelsOpen => write!(f, "ChannelsOpen"),
            Update::DownloadDirPicked(path) => write!(f, "DownloadDirPicked({})", path.display()),
            Update::Stats(stats) => write!(f, "Stats({:.0} fps)", stats.fps),
            Update::Toast { error, text } => write!(f, "Toast(error={error}, {text:?})"),
            Update::ScreenRecordingRefused => write!(f, "ScreenRecordingRefused"),
            Update::ControlAsked => write!(f, "ControlAsked"),
        }
    }
}

/// The kinds of update that may be dropped when the UI falls behind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shed {
    Frame = 0,
    Stats = 1,
    Progress = 2,
    Other = 3,
}

impl Update {
    /// Which budget this update counts against, or `None` for one that must
    /// arrive: a session starting or ending, an offer, a finished transfer.
    fn shed(&self) -> Option<Shed> {
        match self {
            Update::FrameReady { .. } => Some(Shed::Frame),
            Update::Stats(_) => Some(Shed::Stats),
            Update::Transfer(row) if row.phase == TransferPhase::Active => Some(Shed::Progress),
            Update::Chat { .. }
            | Update::Toast { .. }
            | Update::Displays { .. }
            | Update::Permissions(_)
            | Update::InputHeld(_)
            | Update::Sound(_)
            | Update::RemoteName(_)
            | Update::ScreenRecordingRefused
            | Update::ControlAsked => Some(Shed::Other),
            // The only answer a pending switch will get, so it must arrive.
            Update::DisplaySwitchFailed { .. } => None,
            Update::HostOs(_)
            | Update::InputBlocked(_)
            | Update::Clipboard(_)
            | Update::Link(_)
            | Update::MyId(_)
            | Update::Incoming { .. }
            | Update::IdStanding { .. }
            | Update::IdInUseElsewhere
            | Update::PasswordDesks(_)
            | Update::IncomingWithdrawn(_)
            | Update::SessionStarted { .. }
            | Update::SessionEnded(_)
            | Update::Reconnect(_)
            | Update::Transfer(_)
            | Update::ChannelsOpen
            | Update::DownloadDirPicked(_) => None,
        }
    }
}

/// Droppable updates waiting in the queue, per [`Shed`] kind.
#[derive(Debug, Default)]
struct ShedCounts([AtomicUsize; 4]);

impl ShedCounts {
    /// Counts one more waiting update of this kind, unless its budget is
    /// spent.
    fn admit(&self, kind: Shed, budgets: &[usize; 4]) -> bool {
        let count = &self.0[kind as usize];
        if count.fetch_add(1, Ordering::AcqRel) >= budgets[kind as usize] {
            count.fetch_sub(1, Ordering::AcqRel);
            return false;
        }
        true
    }

    /// The UI took one off the queue.
    fn taken(&self, kind: Shed) {
        let _ = self.0[kind as usize]
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1));
    }
}

/// A decoded frame, RGBA8, tightly packed.
#[derive(Clone, PartialEq, Eq)]
pub struct DecodedFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl std::fmt::Debug for DecodedFrame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "DecodedFrame({}x{}, {} bytes)",
            self.width,
            self.height,
            self.rgba.len()
        )
    }
}

/// The latest decoded frame, and only the latest.
///
/// Frames used to travel through the update queue, which holds 256 entries.
/// Any stall on the UI thread — a modal file picker, a minimised window that
/// stops repainting — let it fill with full-size frames, at 24 MB each for the
/// 3024x1964 screen in the README: six gigabytes of pixels nobody would ever
/// see, because only the newest frame is worth drawing. A slot of one keeps the
/// memory at one frame whatever the UI is doing.
#[derive(Debug, Default)]
pub struct FrameSlot(Mutex<Option<DecodedFrame>>);

impl FrameSlot {
    /// Replaces whatever frame was waiting.
    pub fn put(&self, frame: DecodedFrame) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(frame);
    }

    /// Takes the waiting frame, leaving the slot empty.
    pub fn take(&self) -> Option<DecodedFrame> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).take()
    }
}

/// How long the peer connection stays open after a goodbye, so it is sent
/// rather than thrown away with the connection.
const FAREWELL: Duration = Duration::from_millis(300);

/// How long quitting waits for the engine to say goodbye.
const SHUTDOWN_WAIT: Duration = Duration::from_secs(1);

/// Handle to the engine. Dropping it shuts everything down.
pub struct Runtime {
    commands: mpsc::UnboundedSender<Command>,
    updates: Receiver<Update>,
    shed: Arc<ShedCounts>,
    emitter: Emitter,
    frames: Arc<FrameSlot>,
    /// A file dialog is open, so another is not stacked on top of it.
    dialog_open: Arc<AtomicBool>,
    /// Disconnects once the engine has stopped.
    stopped: Receiver<()>,
    tokio: tokio::runtime::Runtime,
}

impl std::fmt::Debug for Runtime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Runtime").finish_non_exhaustive()
    }
}

impl Runtime {
    /// Starts the engine and immediately connects to the configured relay.
    ///
    /// `identity` is the key this desk's ID belongs to. Without one the relay
    /// lends an ID for as long as the desk stays connected.
    pub fn start(
        settings: Settings,
        identity: Option<Arc<DeskSecret>>,
        repaint: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        // The app's one clipboard owner; see `ClipboardWorker` for why it
        // outlives every session.
        let clipboard = ClipboardWorker::spawn();
        Self::start_with(
            settings,
            identity,
            clipboard,
            Shelf::of_this_user(),
            repaint,
        )
    }

    /// [`start`](Self::start) with another clipboard than this computer's.
    pub fn start_with(
        settings: Settings,
        identity: Option<Arc<DeskSecret>>,
        clipboard: ClipboardWorker,
        shelf: Shelf,
        repaint: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (update_tx, update_rx) = crossbeam_channel::unbounded();

        let tokio = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("the tokio runtime is built once, at startup");

        let shed = Arc::new(ShedCounts::default());
        let emitter = Emitter {
            tx: update_tx,
            shed: Arc::clone(&shed),
            budgets: SHED_BUDGETS,
            repaint: Arc::new(repaint),
        };
        let frames = Arc::new(FrameSlot::default());
        let (stopped_tx, stopped) = crossbeam_channel::bounded::<()>(0);
        let engine = drive(
            settings,
            identity,
            cmd_rx,
            emitter.clone(),
            Arc::clone(&frames),
            (clipboard, shelf),
        );
        tokio.spawn(async move {
            // Dropped when the engine is done, which is what `shutdown` hears.
            let _stopped = stopped_tx;
            engine.await;
        });

        Self {
            commands: cmd_tx,
            updates: update_rx,
            shed,
            emitter,
            frames,
            dialog_open: Arc::new(AtomicBool::new(false)),
            stopped,
            tokio,
        }
    }

    /// Ends whatever session is up and stops the engine, waiting briefly for
    /// the other desk to be told. Without that it would take this desk for
    /// lost, and an unattended one would be called again.
    pub fn shutdown(&self) {
        let _ = self.commands.send(Command::Shutdown);
        let _ = self.stopped.recv_timeout(SHUTDOWN_WAIT);
    }

    pub fn send(&self, command: Command) {
        if self.commands.send(command).is_err() {
            tracing::warn!("engine has stopped; command dropped");
        }
    }

    /// Everything that has happened since the last call. Never blocks.
    pub fn drain(&self) -> impl Iterator<Item = Update> + '_ {
        self.updates.try_iter().inspect(|update| {
            if let Some(kind) = update.shed() {
                self.shed.taken(kind);
            }
        })
    }

    /// Whether a file dialog this runtime is waiting on is still open.
    pub fn dialog_open(&self) -> bool {
        self.dialog_open.load(Ordering::Acquire)
    }

    /// Sends whatever files the user picks in `dialog`.
    ///
    /// The dialog is built by the caller, on the UI thread: on macOS rfd
    /// starts the sheet when it creates the future, and that has to happen
    /// there. It is awaited here instead, so the window keeps drawing — and
    /// the session keeps moving — while it is open.
    pub fn send_picked_files(
        &self,
        dialog: impl Future<Output = Option<Vec<rfd::FileHandle>>> + Send + 'static,
    ) {
        let commands = self.commands.clone();
        self.await_dialog(dialog, move |files| {
            let paths: Vec<PathBuf> = files.into_iter().flatten().map(PathBuf::from).collect();
            if !paths.is_empty() {
                let _ = commands.send(Command::SendFiles(paths));
            }
        });
    }

    /// Hands the folder the user picks in `dialog` back to the UI, as
    /// [`Update::DownloadDirPicked`]. See [`send_picked_files`](Self::send_picked_files).
    pub fn pick_download_dir(
        &self,
        dialog: impl Future<Output = Option<rfd::FileHandle>> + Send + 'static,
    ) {
        let ui = self.emitter.clone();
        self.await_dialog(dialog, move |folder| {
            if let Some(folder) = folder {
                ui.send(Update::DownloadDirPicked(folder.into()));
            }
        });
    }

    fn await_dialog<T: Send + 'static>(
        &self,
        dialog: impl Future<Output = T> + Send + 'static,
        then: impl FnOnce(T) + Send + 'static,
    ) {
        self.dialog_open.store(true, Ordering::Release);
        let open = Arc::clone(&self.dialog_open);
        let repaint = Arc::clone(&self.emitter.repaint);
        self.tokio.spawn(async move {
            let picked = dialog.await;
            open.store(false, Ordering::Release);
            then(picked);
            // A dialog closed with nothing picked changes nothing else, and
            // the window has to hear that it may offer the dialog again.
            repaint();
        });
    }

    /// The newest decoded frame, if one arrived since the last call.
    pub fn take_frame(&self) -> Option<DecodedFrame> {
        self.frames.take()
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Sends updates to the UI and wakes it.
#[derive(Clone)]
struct Emitter {
    tx: Sender<Update>,
    shed: Arc<ShedCounts>,
    budgets: [usize; 4],
    repaint: Arc<dyn Fn() + Send + Sync>,
}

impl Emitter {
    /// Queues an update for the UI and wakes it. Never blocks: blocking here
    /// would stall the WebRTC task, and the peer would see the link die.
    ///
    /// The queue is one FIFO, so updates arrive in the order they happened,
    /// and only the kinds that are safe to lose are bounded — see
    /// [`Update::shed`]. The UI can stop draining at any time; a minimised
    /// window stops repainting. At sixty frame notices a second, the single
    /// bounded queue this replaced filled in four seconds and then dropped
    /// everything after, including the one update saying a file had arrived
    /// or was waiting to be accepted. What is left unbounded is bounded by
    /// what produces it: the offer limits in [`crate::transfers`], and the
    /// session lifecycle.
    fn send(&self, update: Update) {
        if let Some(kind) = update.shed() {
            if !self.shed.admit(kind, &self.budgets) {
                tracing::trace!(?update, "UI is behind; dropping an update");
                return;
            }
        }
        if self.tx.send(update).is_ok() {
            (self.repaint)();
        }
    }

    fn toast(&self, error: bool, text: impl Into<String>) {
        self.send(Update::Toast {
            error,
            text: text.into(),
        });
    }
}

/// What the engine is doing right now.
struct Active {
    peer: Arc<PeerSession>,
    remote: PeerId,
    session_id: SessionId,
    controller: bool,
    /// Host side: the capture and input threads, and the displays on offer.
    host: Option<Hosting>,
    /// Controller side: encoded frames go here to be decoded off-reactor.
    decode_tx: Option<mpsc::Sender<bytes::Bytes>>,
    /// Controller side: set by the decode thread once a picture has decoded.
    decoded_any: Arc<AtomicBool>,
    /// Controller side: when to ask the host for a keyframe.
    keyframes: KeyframeRequests,
    /// Controller side: what the host last said it allows. Starts from the
    /// protocol default until the host's announcement arrives.
    remote_permissions: HostPermissions,
    /// Controller side: what the person at the host is using, as last heard.
    remote_person: PersonThere,
    /// What the other desk said it is, once it has. `None` for good from one
    /// that predates saying so.
    remote_info: Option<RemoteInfo>,
    /// The clipboard, shared both ways.
    exchange: Exchange,
    /// Set once a clipboard failure has been reported, so a machine with no
    /// clipboard says so once per session rather than on every copy.
    clipboard_reported: bool,
    /// Both data channels are up.
    channels_open: bool,
    /// Controller side: the host has let the session in.
    answered: bool,
    /// Host side: this session began without asking this desk's user — an
    /// unattended password, or "accept everything" — so incoming files are
    /// taken without asking either. There may be nobody there to answer.
    auto_accept_files: bool,
    transfers: Transfers,
    sound: SessionSound,
}

impl Active {
    fn new(
        peer: Arc<PeerSession>,
        remote: PeerId,
        session_id: SessionId,
        controller: bool,
    ) -> Self {
        Self {
            peer,
            remote,
            session_id,
            controller,
            host: None,
            decode_tx: None,
            decoded_any: Arc::new(AtomicBool::new(false)),
            keyframes: KeyframeRequests::default(),
            remote_permissions: HostPermissions::default(),
            remote_person: PersonThere::default(),
            remote_info: None,
            exchange: Exchange::new(controller, remote.grouped()),
            clipboard_reported: false,
            channels_open: false,
            answered: false,
            auto_accept_files: false,
            transfers: Transfers::new(),
            sound: SessionSound::new(session_id, controller),
        }
    }

    /// Host side: tells the clipboard whose turn it is, so that a copy the
    /// person here makes is never taken for the controller's.
    fn follow_person(&mut self) {
        if let Some(host) = self.host.as_ref() {
            self.exchange.person_there(host.input.held_back());
        }
    }

    /// What both desks let the clipboard do now.
    fn rules(&self, settings: &Settings) -> Rules {
        Rules {
            here: Allowed {
                clipboard: settings.allow_clipboard,
                files: settings.allow_files,
            },
            there: Allowed {
                clipboard: !self.controller || self.remote_permissions.clipboard,
                files: !self.controller || self.remote_permissions.files,
            },
        }
    }

    /// Reports a clipboard failure the first time one happens this session.
    fn clipboard_failed(&mut self, ui: &Emitter, err: &ClipboardError) {
        tracing::debug!(%err, "clipboard sharing failed");
        if !self.clipboard_reported {
            self.clipboard_reported = true;
            ui.toast(true, format!("Clipboard sharing is not working: {err}"));
        }
    }
}

/// What the other desk said about itself in `desk-info`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RemoteInfo {
    /// Controller side: the host let this session in without asking anyone.
    unattended: bool,
}

/// A hosted session's threads, and the displays it can share.
struct Hosting {
    capture: CaptureHandle,
    input: HostInput,
    displays: HostDisplays,
}

/// How long a switch waits for the new display's first picture before giving
/// up on it and keeping the old one.
const SWITCH_FIRST_FRAME: Duration = Duration::from_secs(5);

/// Why the capture thread says a display is now on the video track.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShowCause {
    Start,
    Switch,
    /// The shared display failed, and the same one was opened again.
    Restarted,
    /// The shared display went away, and another took its place.
    Fallback,
    Resized,
}

/// What the capture thread reports to the engine.
#[derive(Debug)]
enum CaptureEvent {
    Showing {
        target: remu_capture::DisplayTarget,
        /// The host's displays as of the change, when it re-listed them.
        listed: Option<Vec<remu_capture::DisplayTarget>>,
        cause: ShowCause,
    },
    SwitchFailed {
        requested: String,
        failure: SwitchFailure,
    },
    /// Capture has ended for good; the text says why.
    Stopped(String),
}

/// Why this desk could not start hosting a session it agreed to.
#[derive(Debug, thiserror::Error)]
enum HostStartError {
    #[error("Screen capture failed: {0}")]
    Capture(#[from] remu_capture::CaptureError),
    #[error("{0}")]
    Other(String),
}

impl From<String> for HostStartError {
    fn from(text: String) -> Self {
        HostStartError::Other(text)
    }
}

impl HostStartError {
    /// Tells the user why hosting did not start. A missing screen-recording
    /// permission goes to the UI as its own update, which answers it with the
    /// button that fixes it; everything else is a toast in words.
    fn report(&self, ui: &Emitter) {
        if matches!(
            self,
            HostStartError::Capture(remu_capture::CaptureError::PermissionDenied)
        ) {
            ui.send(Update::ScreenRecordingRefused);
        } else {
            ui.toast(true, self.to_string());
        }
    }
}

/// Why a display could not be switched to.
#[derive(Debug, thiserror::Error)]
enum SwitchFailure {
    #[error(transparent)]
    Capture(#[from] remu_capture::CaptureError),
    #[error(transparent)]
    Codec(#[from] remu_codec::CodecError),
    #[error("the display sent no picture within {} seconds", SWITCH_FIRST_FRAME.as_secs())]
    NoPicture,
}

impl SwitchFailure {
    /// What the controller is told.
    fn reason(&self) -> DisplaySwitchError {
        match self {
            SwitchFailure::Capture(
                remu_capture::CaptureError::NoSuchDisplay(_)
                | remu_capture::CaptureError::NoDisplays,
            ) => DisplaySwitchError::NoSuchDisplay,
            SwitchFailure::Codec(remu_codec::CodecError::DimensionsTooLarge { .. }) => {
                DisplaySwitchError::TooLarge
            }
            _ => DisplaySwitchError::CaptureFailed,
        }
    }
}

/// The engine's end of a capture thread.
struct CaptureHandle {
    stop: Arc<AtomicBool>,
    /// Set when the controller asks for a keyframe; the capture thread takes
    /// it. A flag rather than a queue, so however often a peer asks, there is
    /// only ever one request waiting.
    keyframe: Arc<AtomicBool>,
    /// Display ids to switch to, one at a time.
    switch: std::sync::mpsc::Sender<String>,
}

/// An offer waiting on a human.
struct Pending {
    from: PeerId,
    alias: Option<String>,
    session_id: SessionId,
    sdp: SessionDescription,
    /// When the prompt gives up on the person at this desk.
    expires: tokio::time::Instant,
}

async fn drive(
    mut settings: Settings,
    identity: Option<Arc<DeskSecret>>,
    mut commands: mpsc::UnboundedReceiver<Command>,
    ui: Emitter,
    frames: Arc<FrameSlot>,
    (clipboard, shelf): (ClipboardWorker, Shelf),
) {
    // Kept here and not read from the settings later: a saved draft may predate
    // the ID a relay has given since.
    let mut desk_ids = settings.desk_ids.clone();
    let mut guard = PasswordGuard::new(settings.password_desks.clone());
    let (mut relay, mut relay_events, mut relay_name) =
        connect_relay(&settings, identity.clone(), &desk_ids, &ui);
    // A relay reconnect asked for while a session was up, done once it ends.
    let mut relay_reconnect_pending = false;
    // The last dial failure toasted, so a relay that stays down is announced
    // once rather than on every retry. Cleared when the relay welcomes us.
    let mut relay_problem: Option<DialError> = None;
    let (clipboard_tx, mut clipboard_rx) = mpsc::unbounded_channel::<(SessionId, Event)>();
    let io = Io {
        clipboard,
        shelf: shelf.clone(),
        events: clipboard_tx,
    };
    tokio::task::spawn_blocking(move || shelf.sweep());
    let mut clipboard_tick = tokio::time::interval(WATCH);
    clipboard_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    // Controller side: whether the other desk's window has the keyboard.
    let mut focused = false;
    // Transfer tasks report here when their bytes are done moving.
    let (transfer_tx, mut transfer_rx) = mpsc::unbounded_channel::<TransferDone>();
    // Host side: what the capture thread is showing, tagged with its session so
    // a late report from one that has ended changes nothing. Unbounded, but only
    // one switch is ever in flight, so it cannot grow.
    let (capture_tx, mut capture_rx) = mpsc::unbounded_channel::<(SessionId, CaptureEvent)>();

    // What the sound threads report, tagged the same way. Only changes are
    // reported, and those a few seconds apart at most.
    let (sound_tx, mut sound_rx) = mpsc::unbounded_channel::<(SessionId, SoundEvent)>();

    // Per-session channel, recreated for each session.
    let (mut session_tx, mut session_rx) = mpsc::channel::<SessionEvent>(64);
    let mut active: Option<Active> = None;
    let mut pending: Option<Pending> = None;
    // Nonces this host issued for attempts in flight, single use.
    let mut challenges = Challenges::default();
    // Password the controller supplied, held until the challenge arrives.
    let mut outgoing_password: Option<(SessionId, PeerId, Zeroizing<String>)> = None;
    // Controller side: the way back into a session that is lost.
    let mut redial = Redial::default();
    // Whether the relay has welcomed this desk on the connection it has now.
    let mut relay_ready = false;
    // The session the loop last went round with.
    let mut running: Option<SessionId> = None;
    // Controller side: paces the keyframe requests made before the first
    // picture decodes. Polled only while one is wanted.
    let mut keyframe_tick = tokio::time::interval(KEYFRAME_TICK);
    keyframe_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        let session = active.as_ref().map(|a| a.session_id);
        if running.is_some() && session != running {
            // A fresh channel, so a late event from the old session cannot be
            // mistaken for the next one's.
            (session_tx, session_rx) = mpsc::channel(64);
        }
        running = session;
        if active.as_ref().is_some_and(|a| !a.controller) {
            // This desk is being controlled now; it is not going anywhere.
            redial.forget();
        }

        if relay_reconnect_pending && active.is_none() && pending.is_none() {
            relay_reconnect_pending = false;
            relay_ready = false;
            relay.shutdown();
            (relay, relay_events, relay_name) =
                connect_relay(&settings, identity.clone(), &desk_ids, &ui);
        }

        let redial_at = redial.wake();
        let clipboard_at = active.as_ref().and_then(|a| a.exchange.deadline());
        tokio::select! {
            Some(command) = commands.recv() => {
                match command {
                    Command::Shutdown => {
                        redial.forget();
                        if let Some(a) = active.take() {
                            let _ = say_goodbye(a, &relay).await;
                        }
                        relay.shutdown();
                        return;
                    }
                    Command::ConnectRelay(next) => {
                        settings = *next;
                        if active.is_some() || pending.is_some() {
                            relay_reconnect_pending = true;
                            ui.toast(false, "The relay reconnects when this session ends");
                        } else {
                            relay_ready = false;
                            relay.shutdown();
                            (relay, relay_events, relay_name) = connect_relay(&settings, identity.clone(), &desk_ids, &ui);
                        }
                    }
                    Command::ApplySettings(next) => {
                        let relay_changed = relay_identity_changed(&settings, &next);
                        let renamed = settings.alias != next.alias;
                        let renamed_only = renamed
                            && settings.relay_url == next.relay_url
                            && settings.relay_token == next.relay_token;
                        let permissions_changed =
                            settings.host_permissions() != next.host_permissions();
                        let input_went_off = settings.allow_input && !next.allow_input;
                        settings = *next;
                        if let Some(host) = active.as_ref().and_then(|a| a.host.as_ref()) {
                            host.input.person_first(settings.pauses_for_local_input());
                            if input_went_off {
                                // From here on not even a release is taken.
                                host.input.event(InputEvent::ReleaseAll);
                            }
                        }
                        if relay_changed {
                            if active.is_some() || pending.is_some() {
                                relay_reconnect_pending = true;
                                // The other desk hears a new name at once, so
                                // that alone is nothing to warn about.
                                if !renamed_only {
                                    ui.toast(false, "The new relay settings apply when this session ends");
                                }
                            } else {
                                relay_ready = false;
                                relay.shutdown();
                                (relay, relay_events, relay_name) = connect_relay(&settings, identity.clone(), &desk_ids, &ui);
                            }
                        }
                        if let Some(a) = active.as_ref().filter(|a| renamed && a.channels_open) {
                            say_what_this_is(a, &settings).await;
                        }
                        // The protocol promises the controller hears about a
                        // changed toggle, so it can stop offering what will be
                        // refused. The host enforces the new value either way.
                        if permissions_changed {
                            if let Some(a) = active.as_ref().filter(|a| !a.controller) {
                                let _ = a
                                    .peer
                                    .send_control(&ControlMessage::Permissions(settings.host_permissions()))
                                    .await;
                            }
                        }
                        if let Some(a) = active.as_mut() {
                            let todo = a.exchange.rules_changed(a.rules(&settings));
                            exchange(a, todo, &io, &ui).await;
                            a.sound.apply(&a.peer, &settings, &sound_tx);
                            announce_sound(a, &ui).await;
                        }
                    }
                    Command::Connect { peer, password } => {
                        if active.is_some() {
                            ui.toast(true, "Already in a session");
                            continue;
                        }
                        if !relay_ready {
                            let why = "Not connected to the server. Try again in a moment.";
                            ui.send(failed_call(peer, EndedBy::Nobody, why.into(), None));
                            continue;
                        }
                        hang_up(&relay, &ui, &mut outgoing_password);
                        let password = Zeroizing::new(password);
                        redial.first_call(peer, &password);
                        outgoing_password = Some(call(&relay, &ui, peer, password));
                    }
                    Command::Reconnect => {
                        if active.is_none() && pending.is_none() {
                            if let Step::Call(peer, password) = redial.now(Instant::now()) {
                                ui.send(Update::Reconnect(Reconnect::Calling));
                                outgoing_password = Some(call(&relay, &ui, peer, password));
                            }
                        }
                    }
                    Command::StopReconnecting => {
                        if let Some(shown) = redial.stop() {
                            hang_up(&relay, &ui, &mut outgoing_password);
                            // The attempt may already have an offer out.
                            match active.take_if(|a| a.controller && !a.channels_open) {
                                Some(a) => {
                                    let remote = a.remote;
                                    drop(say_goodbye(a, &relay));
                                    report_end(&ui, remote, true, EndedBy::You, String::new(), Some(shown));
                                }
                                None => ui.send(Update::Reconnect(shown)),
                            }
                        }
                    }
                    Command::ForgetSession => {
                        if redial.calling() {
                            hang_up(&relay, &ui, &mut outgoing_password);
                        }
                        // A session that came up meanwhile is not a lost one.
                        if active.is_none() {
                            redial.forget();
                        }
                    }
                    Command::AcceptIncoming => {
                        if let Some(p) = pending.take() {
                            match begin_host(&p, &settings, &session_tx, &capture_tx, &relay, &ui).await {
                                Ok(a) => {
                                    ui.send(Update::SessionStarted {
                                        remote: a.remote,
                                        alias: p.alias.clone(),
                                        controller: false,
                                    });
                                    active = Some(a);
                                }
                                Err(err) => {
                                    relay.send(ClientToServer::Reject {
                                        to: p.from,
                                        session_id: p.session_id,
                                        reason: RejectReason::CaptureFailed,
                                        detail: Some(err.to_string()),
                                    });
                                    err.report(&ui);
                                    ui.send(Update::Link(LinkStatus::Ready));
                                }
                            }
                        }
                    }
                    Command::DeclineIncoming => {
                        if let Some(p) = pending.take() {
                            relay.send(ClientToServer::Reject {
                                to: p.from,
                                session_id: p.session_id,
                                reason: RejectReason::Declined,
                                detail: None,
                            });
                            ui.send(Update::Link(LinkStatus::Ready));
                        }
                    }
                    Command::EndSession => {
                        if let Some(a) = active.take() {
                            let (remote, controller) = (a.remote, a.controller);
                            let opened = a.channels_open || !controller;
                            // Not awaited: the user should not wait on it.
                            drop(say_goodbye(a, &relay));
                            redial.forget();
                            if opened {
                                report_end(&ui, remote, controller, EndedBy::You, String::new(), None);
                            } else {
                                report_failed_call(&ui, remote, EndedBy::You, String::new(), None);
                            }
                        } else if let Some(remote) = outgoing_password.as_ref().map(|(_, to, _)| *to) {
                            hang_up(&relay, &ui, &mut outgoing_password);
                            redial.forget();
                            report_failed_call(&ui, remote, EndedBy::You, String::new(), None);
                        }
                    }
                    Command::RemoteInput(event) => {
                        if let Some(a) = active.as_mut().filter(|a| a.controller) {
                            if a.exchange.is_clear() {
                                let _ = a.peer.send_control(&ControlMessage::Input { event }).await;
                            } else {
                                let todo = a.exchange.input(event, Instant::now());
                                exchange(a, todo, &io, &ui).await;
                            }
                        }
                    }
                    Command::SendKeys(codes) => {
                        if let Some(a) = active.as_ref().filter(|a| a.controller) {
                            tokio::spawn(press_chord(Arc::clone(&a.peer), codes));
                        }
                    }
                    Command::LockScreen => {
                        if let Some(a) = active.as_ref().filter(|a| a.controller) {
                            if let Err(err) = a.peer.send_control(&ControlMessage::LockScreen).await {
                                ui.toast(true, format!("Could not ask the other desk to lock ({err})"));
                            }
                        }
                    }
                    Command::SetSound { volume, muted } => {
                        settings.sound_volume = volume;
                        settings.sound_muted = muted;
                        if let Some(a) = active.as_mut().filter(|a| a.controller) {
                            a.sound.apply(&a.peer, &settings, &sound_tx);
                        }
                    }
                    Command::SendChat(text) => {
                        if let Some(a) = active.as_ref() {
                            let at = now_ms();
                            let _ = a.peer.send_control(&ControlMessage::Chat { text, at }).await;
                        }
                    }
                    Command::Paste { text, keys } => {
                        if let Some(a) = active.as_mut().filter(|a| a.controller) {
                            let rules = a.rules(&settings);
                            let todo = a.exchange.paste(text, keys, rules, Instant::now());
                            exchange(a, todo, &io, &ui).await;
                        }
                    }
                    Command::SendMyClipboard => {
                        if let Some(a) = active.as_mut().filter(|a| a.controller) {
                            let todo = a.exchange.send_mine(a.rules(&settings));
                            exchange(a, todo, &io, &ui).await;
                        }
                    }
                    Command::FetchClipboard => {
                        if let Some(a) = active.as_mut().filter(|a| a.controller) {
                            let todo = a.exchange.fetch();
                            exchange(a, todo, &io, &ui).await;
                        }
                    }
                    Command::OnlyWatch => {
                        if let Some(a) = active.as_mut().filter(|a| a.controller) {
                            let todo = a.exchange.only_watch();
                            exchange(a, todo, &io, &ui).await;
                        }
                    }
                    Command::ClipboardFocus(on) => {
                        focused = on;
                        if let Some(a) = active.as_mut().filter(|a| a.controller && a.channels_open) {
                            let todo = a.exchange.focus(on, a.rules(&settings));
                            exchange(a, todo, &io, &ui).await;
                        }
                    }
                    Command::SwitchDisplay(source_id) => {
                        if let Some(a) = active.as_ref().filter(|a| a.controller) {
                            let request = ControlMessage::SwitchDisplay { source_id: source_id.clone() };
                            if let Err(err) = a.peer.send_control(&request).await {
                                ui.send(Update::DisplaySwitchFailed {
                                    source_id,
                                    reason: format!("the request did not reach the other desk ({err})"),
                                });
                            }
                        }
                    }
                    Command::SendFiles(paths) => send_files(active.as_mut(), paths, &ui).await,
                    Command::AcceptFile(id) => {
                        if let Some(a) = active.as_mut() {
                            accept_file(a, id, &settings, &ui, &transfer_tx).await;
                        }
                    }
                    Command::DeclineFile(id) => {
                        if let Some(a) = active.as_mut() {
                            decline_file(a, id, &ui).await;
                        }
                    }
                    Command::CancelTransfer(id) => {
                        if let Some(a) = active.as_mut() {
                            match a.exchange.cancel(id) {
                                Some(todo) => exchange(a, todo, &io, &ui).await,
                                None => cancel_transfer(a, id, &ui).await,
                            }
                        }
                    }
                }
            }

            Some(event) = async { match relay_events.as_mut() { Some(rx) => rx.recv().await, None => None } } => {
                match event {
                    RelayEvent::Connected => ui.send(Update::Link(LinkStatus::Connecting)),
                    RelayEvent::Welcome { peer_id, status } => {
                        relay_problem = None;
                        relay_ready = true;
                        ui.send(Update::MyId(peer_id));
                        if let Some(relay) = relay_name.clone() {
                            let previous = desk_ids.get(&relay).copied();
                            let remember = worth_remembering(identity.is_some(), status, previous);
                            if remember {
                                desk_ids.insert(relay.clone(), peer_id);
                            }
                            ui.send(Update::IdStanding {
                                relay,
                                id: peer_id,
                                status,
                                previous: previous.filter(|id| *id != peer_id),
                                remember,
                            });
                        }
                        ui.send(Update::Link(LinkStatus::Ready));
                    }
                    RelayEvent::Unreachable(err) => {
                        relay_ready = false;
                        drop_unanswered_call(&ui, &mut outgoing_password, &mut active, &mut redial).await;
                        let sentence = err.to_string();
                        ui.send(Update::Link(LinkStatus::Failed(sentence.clone())));
                        if is_new_relay_problem(&mut relay_problem, err) {
                            ui.toast(true, sentence);
                        }
                    }
                    RelayEvent::Disconnected { reason } => {
                        relay_ready = false;
                        drop_unanswered_call(&ui, &mut outgoing_password, &mut active, &mut redial).await;
                        ui.send(Update::Link(LinkStatus::Failed(reason)));
                    }
                    RelayEvent::Replaced => {
                        relay_ready = false;
                        drop_unanswered_call(&ui, &mut outgoing_password, &mut active, &mut redial).await;
                        ui.send(Update::IdInUseElsewhere);
                        ui.send(Update::Link(LinkStatus::Failed(
                            "This desk is in use by another running copy of Remu".into(),
                        )));
                    }
                    RelayEvent::Error { message } => ui.toast(true, message),
                    RelayEvent::Message(msg) => {
                        handle_relay_message(
                            msg, &settings, &relay, &ui, &frames, &session_tx, &capture_tx,
                            &mut active, &mut pending, &mut challenges, &mut guard,
                            &mut outgoing_password, &mut redial,
                        ).await;
                    }
                }
            }

            Some(event) = session_rx.recv() => {
                match event {
                    SessionEvent::LocalIce(candidate) => {
                        if let Some(a) = active.as_ref() {
                            relay.send(ClientToServer::Ice {
                                to: a.remote,
                                session_id: a.session_id,
                                candidate,
                            });
                        }
                    }
                    SessionEvent::ConnectionState(state) => match state {
                        ConnState::Connected => ui.send(Update::Link(LinkStatus::Connected)),
                        ConnState::Failed => {
                            ui.toast(true, "The desks could not connect directly. A TURN server may be needed: Settings, Network.");
                        }
                        // New, Connecting, Disconnected and Closed are all
                        // normal points in the handshake; `Closed` below is the
                        // terminal event the UI actually reacts to.
                        _ => {}
                    },
                    SessionEvent::ChannelsOpen => {
                        if let Some(a) = active.as_mut() {
                            a.channels_open = true;
                            if a.controller {
                                redial.up(Instant::now());
                            }
                            ui.send(Update::ChannelsOpen);
                            on_channels_open(a, &settings, &ui, &sound_tx).await;
                        }
                    }
                    SessionEvent::KeyframeWanted => {
                        if let Some(a) = active.as_mut().filter(|a| a.controller && a.channels_open) {
                            if a.keyframes.lost(Instant::now()) {
                                request_keyframe(a).await;
                            }
                        }
                    }
                    SessionEvent::Control(ControlMessage::Goodbye) => {
                        if let Some(a) = active.take() {
                            stop_session(&a).await;
                            redial.forget();
                            report_end(&ui, a.remote, a.controller, EndedBy::Them, String::new(), None);
                        }
                    }
                    SessionEvent::Control(msg) => match active.as_mut() {
                        Some(a) if is_file_message(&msg) => {
                            on_file_control(msg, &settings, a, &ui, &transfer_tx).await;
                        }
                        Some(a) if is_clipboard_message(&msg) => {
                            let rules = a.rules(&settings);
                            let todo = a.exchange.on_message(msg, rules, Instant::now());
                            exchange(a, todo, &io, &ui).await;
                        }
                        other => {
                            if let (Some(a), ControlMessage::DeskInfo { unattended, .. }) =
                                (other.as_deref(), &msg)
                            {
                                if a.controller {
                                    redial.host_said(*unattended);
                                }
                            }
                            handle_control(msg, &settings, other, &ui, &io, focused).await;
                        }
                    },
                    SessionEvent::VideoFrame { data, .. } => {
                        if let Some(tx) = active.as_ref().and_then(|a| a.decode_tx.as_ref()) {
                            // try_send, not send: a decoder that has fallen
                            // behind must drop frames rather than back up into
                            // the transport. A late frame is worthless anyway.
                            if tx.try_send(data).is_err() {
                                tracing::trace!("decoder is behind; dropping a frame");
                            }
                        }
                    }
                    SessionEvent::BulkChunk { transfer_id, seq, payload } => {
                        let inbox = active.as_ref().and_then(|a| {
                            a.transfers.inbox(transfer_id).or_else(|| a.exchange.inbox(transfer_id))
                        });
                        match inbox {
                            // Awaited: the writer never waits on this loop, so
                            // a full inbox is back-pressure on the sender, not
                            // a deadlock. See `transfers::INBOX_CHUNKS`.
                            Some(inbox) => {
                                let _ = inbox.send(Inbound::Chunk { seq, payload }).await;
                            }
                            // Unknown, not yet accepted, or already over.
                            None => tracing::trace!(%transfer_id, "dropping a chunk for no accepted transfer"),
                        }
                    }
                    SessionEvent::Closed { reason } => {
                        if let Some(a) = active.take() {
                            // So a desk that is still there, and has not
                            // noticed, is free for the next attempt.
                            relay.send(ClientToServer::Bye {
                                to: a.remote,
                                session_id: a.session_id,
                            });
                            stop_session(&a).await;
                            let why = format!("The connection was lost ({reason}).");
                            let back = a
                                .controller
                                .then(|| redial.lost(Instant::now(), &why))
                                .flatten();
                            if a.controller && !a.channels_open && back.is_none() {
                                report_failed_call(&ui, a.remote, EndedBy::Nobody, why, None);
                            } else {
                                report_end(&ui, a.remote, a.controller, EndedBy::Nobody, why, back);
                            }
                        }
                    }
                }
            }

            _ = prompt_expiry(pending.as_ref()), if pending.is_some() => {
                if let Some(p) = pending.take() {
                    refuse(&relay, p.from, p.session_id, RejectReason::Timeout, None);
                    ui.send(Update::IncomingWithdrawn(Withdrawn::NoAnswer));
                    ui.send(Update::Link(LinkStatus::Ready));
                }
            }

            _ = keyframe_tick.tick(), if active.as_ref().is_some_and(wants_first_keyframe) => {
                if let Some(a) = active.as_mut() {
                    let decoded_any = a.decoded_any.load(Ordering::Relaxed);
                    if a.keyframes.tick(Instant::now(), decoded_any) {
                        request_keyframe(a).await;
                    }
                }
            }

            () = tokio::time::sleep_until(redial_at.unwrap_or_else(Instant::now).into()),
                if redial_at.is_some() =>
            {
                let idle = active.is_none() && pending.is_none() && outgoing_password.is_none();
                match redial.tick(Instant::now(), relay_ready && idle) {
                    Step::Nothing => {}
                    Step::Show(shown) => ui.send(Update::Reconnect(shown)),
                    Step::Call(peer, password) => {
                        ui.send(Update::Reconnect(Reconnect::Calling));
                        outgoing_password = Some(call(&relay, &ui, peer, password));
                    }
                    Step::HangUp(shown) => {
                        hang_up(&relay, &ui, &mut outgoing_password);
                        match active.take() {
                            Some(a) => {
                                relay.send(ClientToServer::Bye {
                                    to: a.remote,
                                    session_id: a.session_id,
                                });
                                stop_session(&a).await;
                                let why = "The other desk did not answer.".to_owned();
                                report_end(&ui, a.remote, a.controller, EndedBy::Nobody, why, Some(shown));
                            }
                            None => ui.send(Update::Reconnect(shown)),
                        }
                    }
                }
            }

            Some((session_id, event)) = capture_rx.recv() => {
                if let Some(a) = active.as_mut().filter(|a| a.session_id == session_id && !a.controller) {
                    on_capture_event(a, event, &ui).await;
                }
            }

            Some((session_id, event)) = sound_rx.recv() => {
                if let Some(a) = active.as_mut().filter(|a| a.session_id == session_id) {
                    a.sound.on_event(event);
                    announce_sound(a, &ui).await;
                }
            }

            Some(done) = transfer_rx.recv() => {
                // A task from a session that has since ended finds its id on
                // no session's books, and changes nothing.
                if let Some(a) = active.as_mut() {
                    finish_transfer(a, done, &ui).await;
                }
            }

            _ = clipboard_tick.tick(), if active.as_ref().is_some_and(|a| a.channels_open) => {
                if let Some(a) = active.as_mut() {
                    a.follow_person();
                    if a.exchange.wants_watching(a.rules(&settings)) {
                        io.watch(a.session_id);
                    }
                }
            }

            () = tokio::time::sleep_until(clipboard_at.unwrap_or_else(Instant::now).into()),
                if clipboard_at.is_some() =>
            {
                if let Some(a) = active.as_mut() {
                    let todo = a.exchange.expire(Instant::now());
                    exchange(a, todo, &io, &ui).await;
                }
            }

            Some((session_id, event)) = clipboard_rx.recv() => {
                if let Some(a) = active.as_mut().filter(|a| a.session_id == session_id) {
                    a.follow_person();
                    let rules = a.rules(&settings);
                    let todo = event.tell(&mut a.exchange, rules, Instant::now());
                    exchange(a, todo, &io, &ui).await;
                }
            }

            else => return,
        }
    }
}

/// Controller side: places a call. The caller keeps what it returns until the
/// host's challenge arrives.
fn call(
    relay: &RelayClient,
    ui: &Emitter,
    peer: PeerId,
    password: Zeroizing<String>,
) -> (SessionId, PeerId, Zeroizing<String>) {
    let session_id = SessionId::random();
    relay.send(ClientToServer::Connect {
        to: peer,
        session_id,
    });
    ui.send(Update::Link(LinkStatus::Calling));
    (session_id, peer, password)
}

/// Controller side: gives up a call the host has not challenged yet.
fn hang_up(
    relay: &RelayClient,
    ui: &Emitter,
    outgoing: &mut Option<(SessionId, PeerId, Zeroizing<String>)>,
) {
    if let Some((session_id, to, _)) = outgoing.take() {
        relay.send(ClientToServer::Bye { to, session_id });
        ui.send(Update::Link(LinkStatus::Ready));
    }
}

/// The relay is gone, and with it any answer to a call still waiting for one.
/// Attempts to get a session back are left alone: they have their own clock.
async fn drop_unanswered_call(
    ui: &Emitter,
    outgoing: &mut Option<(SessionId, PeerId, Zeroizing<String>)>,
    active: &mut Option<Active>,
    redial: &mut Redial,
) {
    if redial.calling() {
        return;
    }
    let called = outgoing.take().map(|(_, peer, _)| peer);
    let offered = active.take_if(|a| a.controller && !a.answered);
    if let Some(a) = offered.as_ref() {
        stop_session(a).await;
    }
    if let Some(peer) = called.or(offered.map(|a| a.remote)) {
        redial.forget();
        let why = "The connection to the server was lost. Try again in a moment.";
        report_failed_call(ui, peer, EndedBy::Nobody, why.into(), None);
    }
}

fn report_end(
    ui: &Emitter,
    remote: PeerId,
    controller: bool,
    by: EndedBy,
    why: String,
    reconnect: Option<Reconnect>,
) {
    ui.send(Update::SessionEnded(SessionEnd {
        remote,
        controller,
        by,
        why,
        refused: None,
        never_opened: false,
        reconnect,
    }));
    ui.send(Update::Link(LinkStatus::Ready));
}

/// The controller's call ended before the session opened, and is not retried.
fn report_failed_call(
    ui: &Emitter,
    remote: PeerId,
    by: EndedBy,
    why: String,
    refused: Option<RejectReason>,
) {
    ui.send(failed_call(remote, by, why, refused));
    ui.send(Update::Link(LinkStatus::Ready));
}

fn failed_call(remote: PeerId, by: EndedBy, why: String, refused: Option<RejectReason>) -> Update {
    Update::SessionEnded(SessionEnd {
        remote,
        controller: true,
        by,
        why,
        refused,
        never_opened: true,
        reconnect: None,
    })
}

/// Ends a session on purpose, and says so.
///
/// A relay `bye` does not say it: the relay sends the same one for a desk that
/// vanished. A desk that sent `desk-info` knows this, and is told with a
/// goodbye on the control channel and, should that be lost with the
/// connection, a `reject` through the relay. An older one takes any `bye` for
/// a hang-up, and gets that.
///
/// Sharing stops before this returns; the task it returns is only the
/// connection staying open long enough for the goodbye to leave.
fn say_goodbye(mut active: Active, relay: &RelayClient) -> tokio::task::JoinHandle<()> {
    let (to, session_id) = (active.remote, active.session_id);
    relay.send(if active.remote_info.is_some() {
        ClientToServer::Reject {
            to,
            session_id,
            reason: RejectReason::Cancelled,
            detail: None,
        }
    } else {
        ClientToServer::Bye { to, session_id }
    });
    stop_sharing(&active);
    // Its input thread ends with it, lifting whatever is held here.
    drop(active.host.take());
    tokio::spawn(async move {
        if active.channels_open {
            release_held(&active).await;
            if let Err(err) = active.peer.send_control(&ControlMessage::Goodbye).await {
                tracing::debug!(%err, "could not say goodbye");
            }
            tokio::time::sleep(FAREWELL).await;
        }
        active.peer.close().await;
    })
}

/// Controller side: presses a chord on the host, holds it long enough to be
/// noticed, and lets it go.
///
/// A task of its own, so nothing the user does meanwhile can stop the release
/// from being sent. If the session ends first, the host lifts what is held.
async fn press_chord(peer: Arc<PeerSession>, codes: &'static [KeyCode]) {
    let (down, up) = special_keys::chord(codes);
    send_input(&peer, down).await;
    tokio::time::sleep(special_keys::HOLD).await;
    send_input(&peer, up).await;
}

async fn send_input(peer: &PeerSession, events: Vec<InputEvent>) {
    for event in events {
        if let Err(err) = peer.send_control(&ControlMessage::Input { event }).await {
            tracing::debug!(%err, "could not send a key event");
        }
    }
}

/// Host side: locks this desk's screen, and says so if it could not.
fn lock_host_screen(peer: &Arc<PeerSession>, host: &Hosting) {
    let peer = Arc::clone(peer);
    let input = host.input.clone();
    tokio::spawn(async move {
        let locked = match lock_screen::method() {
            lock_screen::Method::Run {
                command,
                trust_status,
            } => lock_screen::run(*command, trust_status).await,
            // Injected like any other, and so dropped like any other.
            lock_screen::Method::Keys(_) if input.held_back() => false,
            lock_screen::Method::Keys(codes) => {
                let (down, up) = special_keys::chord(codes);
                down.into_iter().for_each(|event| input.event(event));
                tokio::time::sleep(special_keys::HOLD).await;
                up.into_iter().for_each(|event| input.event(event));
                true
            }
            lock_screen::Method::Unsupported => false,
        };
        if !locked {
            let _ = peer.send_control(&ControlMessage::LockScreenFailed).await;
        }
    });
}

/// Does what sharing the clipboard came to.
async fn exchange(active: &Active, todo: Vec<Do>, io: &Io, ui: &Emitter) {
    if todo.is_empty() {
        return;
    }
    let ui = ui.clone();
    let tell = move |note| match note {
        Note::Row(row) => ui.send(Update::Transfer(row)),
        Note::Toast { error, text } => ui.toast(error, text),
        note => ui.send(Update::Clipboard(note)),
    };
    io.run(
        todo,
        active.controller,
        active.session_id,
        &active.peer,
        &tell,
    )
    .await;
}

/// Whether a failed relay dial deserves a toast: only when it is not the
/// problem already announced. The status line shows every attempt; a toast per
/// retry would bury everything else under one unchanging message.
fn is_new_relay_problem(last: &mut Option<DialError>, err: DialError) -> bool {
    if last.as_ref() == Some(&err) {
        return false;
    }
    *last = Some(err);
    true
}

/// The connection, its events, and the relay's name in [`Settings::desk_ids`].
fn connect_relay(
    settings: &Settings,
    identity: Option<Arc<DeskSecret>>,
    desk_ids: &BTreeMap<String, PeerId>,
    ui: &Emitter,
) -> (
    RelayClient,
    Option<mpsc::UnboundedReceiver<RelayEvent>>,
    Option<String>,
) {
    ui.send(Update::Link(LinkStatus::Connecting));
    let url = settings.effective_relay_url();
    let name = remu_session::audience(url);
    let relay = RelayClient::connect_with(
        url,
        Some(settings.alias.clone()).filter(|a| !a.trim().is_empty()),
        settings.relay_token_to_send().map(str::to_owned),
        RelayOptions {
            identity,
            preferred_id: name.as_ref().and_then(|name| desk_ids.get(name)).copied(),
            ..RelayOptions::default()
        },
    );
    let events = relay.events();
    (relay, events, name)
}

/// Whether the ID a relay just gave this desk is the one to ask it for from
/// now on. `previous` is the one asked for so far.
///
/// An ID that is only borrowed must not push out one that may still be this
/// desk's own: with its key unreadable today, the desk wants its real number
/// back the day the key reads again.
fn worth_remembering(has_key: bool, status: Option<IdStatus>, previous: Option<PeerId>) -> bool {
    match status {
        Some(IdStatus::Temporary | IdStatus::Unknown) => previous.is_none(),
        Some(IdStatus::Kept | IdStatus::New | IdStatus::Reassigned) => true,
        // A relay that keeps no IDs: the latest is the only one it knows.
        None => has_key || previous.is_none(),
    }
}

/// Resolves when the prompt has waited long enough.
async fn prompt_expiry(pending: Option<&Pending>) {
    match pending {
        Some(p) => tokio::time::sleep_until(p.expires).await,
        None => std::future::pending().await,
    }
}

fn refuse(
    relay: &RelayClient,
    to: PeerId,
    session_id: SessionId,
    reason: RejectReason,
    detail: Option<String>,
) {
    relay.send(ClientToServer::Reject {
        to,
        session_id,
        reason,
        detail,
    });
}

/// Characters of another desk's explanation that are shown.
const MAX_DETAIL_CHARS: usize = 200;

/// What a caller who has to wait is told.
fn too_many_passwords(wait: Duration) -> String {
    format!(
        "Too many wrong passwords. Try again in {}.",
        guard::in_words(wait)
    )
}

/// Why the other desk said no, in a sentence for the caller.
///
/// A password refusal is put in this desk's words when the host gave none; the
/// rest keep the host's own `detail`, which is the part only it knows.
fn refusal_text(reason: RejectReason, detail: Option<String>) -> String {
    let own = match reason {
        RejectReason::BadPassword => "That password was not accepted.",
        RejectReason::RateLimited => "Too many attempts. Wait a few minutes and try again.",
        RejectReason::Declined => "They declined.",
        RejectReason::Busy => "That desk is already in a session.",
        RejectReason::PeerOffline => {
            "That desk is not online. Check the number, and that Remu is open there."
        }
        RejectReason::Timeout => "Nobody answered.",
        RejectReason::CaptureFailed => {
            "That computer can't share its screen yet. Someone there has to allow it."
        }
        RejectReason::Cancelled => "The call was cancelled.",
        RejectReason::ProtocolMismatch => {
            "That desk runs a different version of Remu. Update both."
        }
        RejectReason::Other | RejectReason::Unknown => "Could not connect.",
    };
    // The other desk's words, which it can make as long as it likes.
    let detail = detail.map(|d| d.chars().take(MAX_DETAIL_CHARS).collect::<String>());
    match detail {
        None => own.to_owned(),
        Some(detail)
            if matches!(
                reason,
                RejectReason::BadPassword | RejectReason::RateLimited
            ) =>
        {
            detail
        }
        Some(detail) => format!("{own} {detail}"),
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_relay_message(
    msg: ServerToClient,
    settings: &Settings,
    relay: &RelayClient,
    ui: &Emitter,
    frames: &Arc<FrameSlot>,
    session_tx: &mpsc::Sender<SessionEvent>,
    capture_tx: &mpsc::UnboundedSender<(SessionId, CaptureEvent)>,
    active: &mut Option<Active>,
    pending: &mut Option<Pending>,
    challenges: &mut Challenges,
    guard: &mut PasswordGuard,
    outgoing_password: &mut Option<(SessionId, PeerId, Zeroizing<String>)>,
    redial: &mut Redial,
) {
    match msg {
        // --- host side ---
        ServerToClient::Connect {
            from, session_id, ..
        } => {
            // An open prompt turns callers away, except where a password could
            // let one in: a prompt nobody is there to answer must not keep the
            // owner out.
            if active.is_some() || (pending.is_some() && !settings.unattended_enabled()) {
                refuse(relay, from, session_id, RejectReason::Busy, None);
                return;
            }
            // A caller who has to wait before trying the password again is told so
            // when it offers one, not here: it may be about to ask the person
            // instead, and guessers must not be able to close that way in.
            if pending.is_none() {
                ui.send(Update::ControlAsked);
            }
            let nonce = challenges.issue(from, session_id, Instant::now());
            relay.send(ClientToServer::Challenge {
                to: from,
                session_id,
                nonce,
                needs_password: settings.unattended_enabled(),
            });
        }
        ServerToClient::Offer {
            from,
            from_alias,
            session_id,
            sdp,
            auth: proof,
        } => {
            let Some(nonce) = challenges.take(from, session_id, Instant::now()) else {
                let detail = Some("no challenge is outstanding".into());
                refuse(relay, from, session_id, RejectReason::Other, detail);
                return;
            };
            // Somebody else's attempt may have become a session meanwhile.
            if active.is_some() {
                refuse(relay, from, session_id, RejectReason::Busy, None);
                return;
            }

            let checked = check_password(
                guard,
                settings,
                from,
                &nonce,
                proof.as_deref(),
                Instant::now(),
            );
            let authenticated = match checked {
                Password::Right => {
                    ui.send(Update::PasswordDesks(guard.known().to_vec()));
                    true
                }
                Password::NotOffered => false,
                // Not turned into a prompt: that would show the person here a
                // question for every guess, and the guesser that it was wrong.
                Password::Refused { reason, detail } => {
                    tracing::warn!(%from, "refused an unattended password");
                    refuse(relay, from, session_id, reason, Some(detail));
                    return;
                }
            };

            let auto =
                authenticated || matches!(settings.accept_policy, remu_proto::AcceptPolicy::Always);
            if let Some(open) = pending.take() {
                if !auto {
                    *pending = Some(open);
                    refuse(relay, from, session_id, RejectReason::Busy, None);
                    return;
                }
                refuse(relay, open.from, open.session_id, RejectReason::Busy, None);
                ui.send(Update::IncomingWithdrawn(Withdrawn::SignedInOver));
            }

            let waiting = Pending {
                from,
                alias: from_alias.clone(),
                session_id,
                sdp,
                expires: tokio::time::Instant::now() + PROMPT_TIMEOUT,
            };
            if auto {
                match begin_host(&waiting, settings, session_tx, capture_tx, relay, ui).await {
                    Ok(mut a) => {
                        a.auto_accept_files = true;
                        ui.send(Update::SessionStarted {
                            remote: a.remote,
                            alias: from_alias,
                            controller: false,
                        });
                        *active = Some(a);
                    }
                    Err(err) => {
                        relay.send(ClientToServer::Reject {
                            to: from,
                            session_id,
                            reason: RejectReason::CaptureFailed,
                            detail: Some(err.to_string()),
                        });
                        err.report(ui);
                    }
                }
            } else {
                ui.send(Update::Incoming {
                    from,
                    alias: from_alias,
                    session_id,
                    authenticated,
                    hears_sound: remu_session::offers_sound(&waiting.sdp),
                });
                ui.send(Update::Link(LinkStatus::Incoming));
                *pending = Some(waiting);
            }
        }

        // --- controller side ---
        ServerToClient::Challenge {
            from,
            session_id,
            nonce,
            needs_password,
        } => {
            let Some((expected, peer, password)) = outgoing_password.take() else {
                return;
            };
            if expected != session_id || peer != from {
                return;
            }
            // Without a password the offer still goes, with no proof: the desk
            // then asks the person there, which works even while strangers'
            // guesses keep the password shut.
            let proof = (needs_password && !password.is_empty())
                .then(|| auth::challenge_response(&password, &nonce));
            let status = if proof.is_some() {
                LinkStatus::Negotiating
            } else {
                LinkStatus::Asking
            };

            let ice = ice_config(settings, relay.ice_offer().as_ref());
            match start_controller(session_id, from, ice, session_tx).await {
                Ok((peer_session, offer)) => {
                    relay.send(ClientToServer::Offer {
                        to: from,
                        session_id,
                        sdp: offer,
                        auth: proof,
                    });
                    redial.offered();
                    ui.send(Update::Link(status));
                    // The controller needs this too, not just the host: it is
                    // what opens the session screen. Without it frames arrived
                    // with nowhere to be drawn. Sent now rather than on
                    // ChannelsOpen so the user sees the negotiating state
                    // instead of a frozen home screen.
                    ui.send(Update::SessionStarted {
                        remote: from,
                        alias: None,
                        controller: true,
                    });
                    let mut session = Active::new(peer_session, from, session_id, true);
                    session.decode_tx = Some(spawn_decoder(
                        ui.clone(),
                        Arc::clone(frames),
                        Arc::clone(&session.decoded_any),
                        session_tx.clone(),
                    ));
                    *active = Some(session);
                }
                Err(err) => {
                    let why = format!("Could not start the session: {err}");
                    match redial.lost(Instant::now(), &why) {
                        Some(shown) => {
                            ui.send(Update::Reconnect(shown));
                            ui.send(Update::Link(LinkStatus::Ready));
                        }
                        None => report_failed_call(ui, from, EndedBy::Nobody, why, None),
                    }
                }
            }
        }
        ServerToClient::Answer {
            sdp, session_id, ..
        } => {
            if let Some(a) = active.as_mut().filter(|a| a.session_id == session_id) {
                a.answered = true;
                redial.answered();
                if let Err(err) = a.peer.accept_answer(sdp).await {
                    ui.toast(true, format!("Bad answer from the peer: {err}"));
                }
                ui.send(Update::Link(LinkStatus::Negotiating));
            }
        }

        // --- either side ---
        ServerToClient::Ice {
            candidate,
            session_id,
            ..
        } => {
            if let Some(a) = active.as_ref().filter(|a| a.session_id == session_id) {
                let _ = a.peer.add_ice(candidate).await;
            }
        }
        ServerToClient::Reject {
            from,
            session_id,
            reason,
            detail,
        } => {
            let ends = Ends::by(
                from,
                session_id,
                outgoing_password.as_ref().map(|(s, p, _)| (*s, *p)),
                None,
                active.as_ref().map(|a| (a.session_id, a.remote)),
            );
            if ends.is_nothing() {
                // Anyone who knows this desk's ID can make the relay deliver a
                // reject; one that names no attempt of ours is not obeyed.
                tracing::debug!(%from, "ignoring a reject that names no live attempt");
                return;
            }
            if ends.call {
                *outgoing_password = None;
            }
            let ended = if ends.active { active.take() } else { None };
            if let Some(a) = ended.as_ref() {
                stop_session(a).await;
            }
            let was_up = ended.as_ref().is_some_and(|a| a.channels_open);
            if was_up && reason == RejectReason::Cancelled {
                // The other desk's goodbye; see `say_goodbye`.
                redial.forget();
                let controller = ended.as_ref().is_some_and(|a| a.controller);
                report_end(ui, from, controller, EndedBy::Them, String::new(), None);
                return;
            }
            let mut text = refusal_text(reason, detail);
            // The host's own refusal of a password, not the relay's of a call.
            if ends.active
                && matches!(
                    reason,
                    RejectReason::BadPassword | RejectReason::RateLimited
                )
            {
                text.push_str(" Clear the password to ask someone there instead.");
            }
            match redial.refused(Instant::now(), reason, &text) {
                Some(shown) if ended.is_some() => {
                    report_end(ui, from, true, EndedBy::Nobody, text, Some(shown));
                }
                Some(shown) => {
                    ui.send(Update::Reconnect(shown));
                    ui.send(Update::Link(LinkStatus::Ready));
                }
                None => {
                    redial.forget();
                    match ended {
                        Some(a) if was_up || !a.controller => {
                            report_end(ui, from, a.controller, EndedBy::Nobody, text, None);
                        }
                        _ => report_failed_call(ui, from, EndedBy::Them, text, Some(reason)),
                    }
                }
            }
        }
        ServerToClient::Bye { from, session_id } => {
            let ends = Ends::by(
                from,
                session_id,
                outgoing_password.as_ref().map(|(s, p, _)| (*s, *p)),
                pending.as_ref().map(|p| (p.session_id, p.from)),
                active.as_ref().map(|a| (a.session_id, a.remote)),
            );
            if ends.is_nothing() {
                tracing::debug!(%from, "ignoring a bye that names no live attempt");
                return;
            }
            if ends.call {
                *outgoing_password = None;
            }
            if ends.incoming {
                *pending = None;
                ui.send(Update::IncomingWithdrawn(Withdrawn::HungUp));
            }
            if ends.active {
                if let Some(a) = active.take() {
                    stop_session(&a).await;
                    // The relay sends the same `bye` for a desk that hung up
                    // and one that vanished. A desk that says goodbye itself
                    // has not, so it vanished; an older one is taken at its
                    // word, as it always was.
                    if a.remote_info.is_some() || redial.calling() {
                        let why = "The other desk went offline.";
                        let back = a
                            .controller
                            .then(|| redial.lost(Instant::now(), why))
                            .flatten();
                        report_end(
                            ui,
                            from,
                            a.controller,
                            EndedBy::Nobody,
                            why.to_owned(),
                            back,
                        );
                    } else {
                        redial.forget();
                        if a.channels_open || !a.controller {
                            report_end(ui, from, a.controller, EndedBy::Them, String::new(), None);
                        } else {
                            let why = "They hung up.".to_owned();
                            report_failed_call(ui, from, EndedBy::Them, why, None);
                        }
                    }
                }
            }
            ui.send(Update::Link(LinkStatus::Ready));
        }
        ServerToClient::Error { message, .. } => ui.toast(true, message),
        ServerToClient::Welcome { .. }
        | ServerToClient::RegisterChallenge { .. }
        | ServerToClient::LookupResult { .. }
        | ServerToClient::IceServers { .. }
        | ServerToClient::Unknown
        | ServerToClient::Pong => {}
    }
}

/// Whether the unattended password is what lets a caller in without asking.
/// Under `Always` everyone is let in, so there is nothing to guess.
fn password_decides(settings: &Settings) -> bool {
    settings.unattended_enabled()
        && !matches!(settings.accept_policy, remu_proto::AcceptPolicy::Always)
}

/// What became of the password proof in an offer.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Password {
    Right,
    /// There was none, or it decides nothing here.
    NotOffered,
    Refused {
        reason: RejectReason,
        detail: String,
    },
}

/// Checks the proof in an offer against the unattended password, within the
/// limits on wrong ones.
fn check_password(
    guard: &mut PasswordGuard,
    settings: &Settings,
    from: PeerId,
    nonce: &str,
    proof: Option<&str>,
    now: Instant,
) -> Password {
    let Some(proof) = proof.filter(|_| settings.unattended_enabled()) else {
        return Password::NotOffered;
    };
    let limited = password_decides(settings);
    // Before the proof is looked at, so that what comes back during a wait says
    // nothing about whether the guess was right.
    if let Some(wait) = guard.wait(from, now).filter(|_| limited) {
        return Password::Refused {
            reason: RejectReason::RateLimited,
            detail: too_many_passwords(wait),
        };
    }
    if auth::verify(&settings.unattended_password, nonce, proof) {
        guard.right(from);
        return Password::Right;
    }
    if !limited {
        return Password::NotOffered;
    }
    Password::Refused {
        reason: RejectReason::BadPassword,
        detail: match guard.wrong(from, now) {
            Some(wait) => format!("The password is not right. {}", too_many_passwords(wait)),
            None => "The password is not right.".to_owned(),
        },
    }
}

/// Which of this desk's attempts a relay-borne `bye` or `reject` ends.
///
/// The relay delivers these from any registered desk to any ID, so one counts
/// only when it names the attempt's session *and* comes from that attempt's
/// partner. Deciding before anything is taken out of the engine's state is the
/// point: a stray message must leave the live session exactly as it was.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Ends {
    /// The controller's outgoing call, before the host's challenge.
    call: bool,
    /// The host's incoming prompt.
    incoming: bool,
    /// The running session.
    active: bool,
}

impl Ends {
    fn by(
        from: PeerId,
        session_id: SessionId,
        call: Option<(SessionId, PeerId)>,
        incoming: Option<(SessionId, PeerId)>,
        active: Option<(SessionId, PeerId)>,
    ) -> Self {
        let names = |attempt: Option<(SessionId, PeerId)>| attempt == Some((session_id, from));
        Self {
            call: names(call),
            incoming: names(incoming),
            active: names(active),
        }
    }

    fn is_nothing(self) -> bool {
        self == Self::default()
    }
}

/// Builds the controller's peer connection and its offer.
async fn start_controller(
    session_id: SessionId,
    remote: PeerId,
    ice: IceConfig,
    events: &mpsc::Sender<SessionEvent>,
) -> Result<(Arc<PeerSession>, SessionDescription), String> {
    let peer = PeerSession::new(session_id, Role::Controller, remote, ice, events.clone())
        .await
        .map_err(|e| e.to_string())?;
    let peer = Arc::new(peer);
    let offer = peer.create_offer().await.map_err(|e| e.to_string())?;
    Ok((peer, offer))
}

/// Accepts an offer, starts capturing, and answers.
///
/// Capture starts before the answer goes out, so a host that cannot share
/// its screen — no permission, no display it can stream — refuses the
/// session with the reason instead of leaving the controller negotiating
/// with a desk that will never send a picture.
async fn begin_host(
    waiting: &Pending,
    settings: &Settings,
    events: &mpsc::Sender<SessionEvent>,
    capture_events: &mpsc::UnboundedSender<(SessionId, CaptureEvent)>,
    relay: &RelayClient,
    ui: &Emitter,
) -> Result<Active, HostStartError> {
    let targets = remu_capture::list_displays()?;
    let display = displays::initial_display(&targets)
        .cloned()
        .ok_or_else(|| "every display here is too large to stream".to_string())?;
    let options = capture_options(settings.quality);
    let id = display.id.clone();
    // `open` blocks until the stream is running, which on Linux includes the
    // portal's screen picker.
    let capturer = tokio::task::spawn_blocking(move || remu_capture::open(&id, options))
        .await
        .map_err(|e| format!("Screen capture failed: {e}"))??;

    let peer = Arc::new(
        PeerSession::new(
            waiting.session_id,
            Role::Host,
            waiting.from,
            ice_config(settings, relay.ice_offer().as_ref()),
            events.clone(),
        )
        .await
        .map_err(|e| e.to_string())?,
    );

    let answer = peer
        .accept_offer(waiting.sdp.clone())
        .await
        .map_err(|e| e.to_string())?;

    let capture = spawn_capture(
        capturer,
        settings.quality,
        Arc::clone(&peer),
        waiting.session_id,
        capture_events.clone(),
    )?;
    let complain = ui.clone();
    let input = HostInput::start(Arc::clone(&peer), move |why| complain.toast(true, why))?;
    input.target(displays::input_target(&display));
    input.person_first(settings.pauses_for_local_input());

    relay.send(ClientToServer::Answer {
        to: waiting.from,
        session_id: waiting.session_id,
        sdp: answer,
    });

    let mut active = Active::new(peer, waiting.from, waiting.session_id, false);
    active.host = Some(Hosting {
        capture,
        input,
        displays: HostDisplays::new(targets, display.id),
    });
    Ok(active)
}

/// The STUN and TURN servers for a session starting now: what the relay
/// offered, the user's own TURN entry, and the public STUN server when the
/// relay offered no STUN. See `remu_session::ice::plan`.
fn ice_config(settings: &Settings, offered: Option<&IceOffer>) -> IceConfig {
    let (config, dropped) = ice::plan(&ice::IceInputs {
        offered,
        own_turn: &settings.turn,
        now: Instant::now(),
    });
    for (url, why) in dropped {
        tracing::warn!(%url, %why, "ICE server left out of this session");
    }
    config
}

/// Decode → RGBA → UI, on its own thread.
///
/// Decoding a 4K frame costs milliseconds; doing it on the reactor would stall
/// every other socket the runtime owns. Dropping the returned sender ends the
/// thread, which is how a finished session cleans it up.
///
/// It sets `decoded_any` at the first picture, and raises a picture that
/// would not decode on `events` as [`SessionEvent::KeyframeWanted`], the
/// event the session raises for loss: to the engine they mean the same thing.
/// That channel is replaced when a session ends, so a late one from this
/// thread reaches no later session.
fn spawn_decoder(
    ui: Emitter,
    frames: Arc<FrameSlot>,
    decoded_any: Arc<AtomicBool>,
    events: mpsc::Sender<SessionEvent>,
) -> mpsc::Sender<bytes::Bytes> {
    let (tx, mut rx) = mpsc::channel::<bytes::Bytes>(FRAME_QUEUE);
    std::thread::Builder::new()
        .name("remu-decode".into())
        .spawn(move || {
            let mut decoder = match remu_codec::decoder() {
                Ok(d) => d,
                Err(err) => {
                    ui.toast(true, format!("Could not start the decoder: {err}"));
                    return;
                }
            };
            while let Some(sample) = rx.blocking_recv() {
                match decoder.decode(&sample) {
                    // `None` is normal before the first keyframe arrives.
                    Ok(None) => {}
                    Ok(Some(frame)) => {
                        decoded_any.store(true, Ordering::Relaxed);
                        let (width, height) = (frame.width, frame.height);
                        frames.put(DecodedFrame {
                            width,
                            height,
                            rgba: frame.rgba,
                        });
                        ui.send(Update::FrameReady { width, height });
                    }
                    Err(err) => {
                        tracing::debug!(%err, "decode failed; skipping a frame");
                        let _ = events.try_send(SessionEvent::KeyframeWanted);
                    }
                }
            }
        })
        .expect("spawning the decode thread");
    tx
}

fn capture_options(quality: remu_proto::Quality) -> remu_capture::CaptureOptions {
    let (_, fps) = quality.targets();
    remu_capture::CaptureOptions {
        max_fps: fps,
        show_cursor: true,
        fit_within: Some(displays::ENCODER_FIT),
    }
}

/// Capture → encode → send, on its own thread, starting with `capturer`.
fn spawn_capture(
    capturer: Box<dyn remu_capture::ScreenCapturer>,
    quality: remu_proto::Quality,
    peer: Arc<PeerSession>,
    session_id: SessionId,
    events: mpsc::UnboundedSender<(SessionId, CaptureEvent)>,
) -> Result<CaptureHandle, String> {
    let (frames_tx, mut frames_rx) =
        mpsc::channel::<(remu_codec::EncodedFrame, Duration)>(FRAME_QUEUE);

    // The writer half stays on the reactor: write_video is async. There is one
    // writer for the session's whole life, whichever display it is showing.
    tokio::spawn(async move {
        while let Some((encoded, duration)) = frames_rx.recv().await {
            if let Err(err) = peer.write_video(&encoded.data, duration).await {
                tracing::debug!(%err, "video write failed; ending the capture loop");
                break;
            }
        }
    });

    let stop = Arc::new(AtomicBool::new(false));
    let keyframe = Arc::new(AtomicBool::new(false));
    let (switch_tx, switches) = std::sync::mpsc::channel();
    let thread_stop = Arc::clone(&stop);
    let thread_keyframe = Arc::clone(&keyframe);
    std::thread::Builder::new()
        .name("remu-capture".into())
        .spawn(move || {
            let report = |event| {
                let _ = events.send((session_id, event));
            };
            capture_loop(
                capturer,
                quality,
                &frames_tx,
                &thread_stop,
                &thread_keyframe,
                &switches,
                report,
            );
        })
        .map_err(|e| format!("could not start the capture thread: {e}"))?;
    Ok(CaptureHandle {
        stop,
        keyframe,
        switch: switch_tx,
    })
}

/// The body of the capture thread.
///
/// A switch opens the new display beside the live one, and only once its
/// first picture is encoded — as a keyframe, from a fresh encoder, which a
/// switch between two displays of the same size would otherwise never
/// produce — does it go on the track and the old stream stop. A switch that
/// fails therefore never costs the session its video.
///
/// When `keyframe` is set, the next picture goes out as a keyframe, within
/// the limit [`ForcedKeyframes`] keeps; on a still screen, which gives the
/// loop no next picture, the last one is encoded again.
fn capture_loop(
    mut capturer: Box<dyn remu_capture::ScreenCapturer>,
    quality: remu_proto::Quality,
    frames: &mpsc::Sender<(remu_codec::EncodedFrame, Duration)>,
    stop: &AtomicBool,
    keyframe: &AtomicBool,
    switches: &std::sync::mpsc::Receiver<String>,
    report: impl Fn(CaptureEvent),
) {
    let (bitrate, fps) = quality.targets();
    let budget = Duration::from_secs_f64(1.0 / f64::from(fps.max(1)));
    let started = Instant::now();
    let mut encoder: Option<Box<dyn remu_codec::VideoEncoder>> = None;
    // The picture last put on the track, kept so a still screen can still
    // answer a keyframe request. Moved here, not copied: the capturer hands
    // over a buffer of its own with every frame, so keeping one costs a single
    // frame's memory and no copying.
    let mut last: Option<remu_capture::Frame> = None;
    let mut forced = ForcedKeyframes::default();
    let track = Track { frames, budget };
    let sized = capturer.target().width > 0 && capturer.target().height > 0;
    report(CaptureEvent::Showing {
        target: capturer.target().clone(),
        listed: None,
        cause: ShowCause::Start,
    });

    while !stop.load(Ordering::Relaxed) {
        if keyframe.swap(false, Ordering::Relaxed) {
            forced.request();
        }
        match switches.try_recv() {
            Ok(id) => {
                match open_display(&id, quality, budget, started) {
                    Ok((next, next_encoder, first, picture)) => {
                        if !track.send(first, false, &mut forced) {
                            break;
                        }
                        capturer.stop();
                        capturer = next;
                        encoder = Some(next_encoder);
                        last = Some(picture);
                        report(CaptureEvent::Showing {
                            target: capturer.target().clone(),
                            listed: remu_capture::list_displays().ok(),
                            cause: ShowCause::Switch,
                        });
                    }
                    Err(failure) => report(CaptureEvent::SwitchFailed {
                        requested: id,
                        failure,
                    }),
                }
                continue;
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
            Err(std::sync::mpsc::TryRecvError::Disconnected) => break,
        }

        let frame = match capturer.next_frame(budget) {
            Ok(Some(frame)) => frame,
            // An idle screen produces nothing; that is not an error. But the
            // controller may be waiting on a keyframe to show anything at
            // all, and the screen may not change for minutes.
            Ok(None) => {
                if let (true, Some(enc), Some(picture)) =
                    (forced.due(Instant::now()), encoder.as_mut(), last.as_ref())
                {
                    let timestamp_us = started.elapsed().as_micros() as u64;
                    if !track.encode(enc.as_mut(), picture, timestamp_us, &mut forced) {
                        break;
                    }
                }
                continue;
            }
            Err(err) => {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                let lost = capturer.target().id.clone();
                match recover(&lost, quality, budget, started) {
                    Some(((next, next_encoder, first, picture), list, cause)) => {
                        if !track.send(first, false, &mut forced) {
                            break;
                        }
                        capturer.stop();
                        capturer = next;
                        encoder = Some(next_encoder);
                        last = Some(picture);
                        report(CaptureEvent::Showing {
                            target: capturer.target().clone(),
                            listed: Some(list),
                            cause,
                        });
                        continue;
                    }
                    None => {
                        report(CaptureEvent::Stopped(format!(
                            "Screen capture stopped: {err}"
                        )));
                        break;
                    }
                }
            }
        };

        // Odd dimensions are rejected by the encoder, and a display can
        // report one; crop rather than fail the session.
        let width = frame.width & !1;
        let height = frame.height & !1;
        if width == 0 || height == 0 {
            continue;
        }

        let resized = encoder
            .as_ref()
            .is_some_and(|e| e.config().width != width || e.config().height != height);
        // A Linux screen has no size, and so no place, until it is seen.
        let measured = encoder.is_none() && !sized;
        if encoder.is_none() || resized {
            match remu_codec::encoder(remu_codec::EncoderConfig {
                width,
                height,
                bitrate_kbps: bitrate,
                max_fps: fps,
            }) {
                Ok(e) => encoder = Some(e),
                Err(err) => {
                    report(CaptureEvent::Stopped(format!("Encoder failed: {err}")));
                    break;
                }
            }
            if resized || measured {
                report(CaptureEvent::Showing {
                    target: capturer.target().clone(),
                    listed: resized
                        .then(|| remu_capture::list_displays().ok())
                        .flatten(),
                    cause: ShowCause::Resized,
                });
            }
        }

        let Some(enc) = encoder.as_mut() else {
            continue;
        };
        let timestamp_us = started.elapsed().as_micros() as u64;
        if !track.encode(enc.as_mut(), &frame, timestamp_us, &mut forced) {
            break;
        }
        last = Some(frame);
    }
    capturer.stop();
}

/// Where the capture loop's encoded pictures go: the writer on the reactor.
struct Track<'a> {
    frames: &'a mpsc::Sender<(remu_codec::EncodedFrame, Duration)>,
    budget: Duration,
}

impl Track<'_> {
    /// Encodes `picture`, as a keyframe when one is due, and sends it. False
    /// once the writer has gone, which ends the loop.
    fn encode(
        &self,
        encoder: &mut dyn remu_codec::VideoEncoder,
        picture: &remu_capture::Frame,
        timestamp_us: u64,
        forced: &mut ForcedKeyframes,
    ) -> bool {
        // Odd dimensions are rejected by the encoder; the loop already
        // skipped pictures this would leave empty.
        let (width, height) = (picture.width & !1, picture.height & !1);
        let force = forced.due(Instant::now());
        match encoder.encode(
            &picture.data,
            width,
            height,
            picture.stride,
            timestamp_us,
            force,
        ) {
            // `None` is the encoder dropping a frame to hold the bitrate; the
            // previous picture stands, and a keyframe that was due still is.
            Ok(None) => true,
            Ok(Some(encoded)) => self.send(encoded, force, forced),
            Err(err) => {
                tracing::debug!(%err, "encode failed; skipping a frame");
                true
            }
        }
    }

    /// Sends a picture already encoded. False once the writer has gone.
    fn send(
        &self,
        encoded: remu_codec::EncodedFrame,
        force: bool,
        forced: &mut ForcedKeyframes,
    ) -> bool {
        if force && encoded.keyframe {
            tracing::debug!(bytes = encoded.data.len(), "sending a forced keyframe");
        }
        forced.encoded(encoded.keyframe, force, Instant::now());
        self.frames.blocking_send((encoded, self.budget)).is_ok()
    }
}

/// A display just opened: its capturer and encoder, its first picture encoded
/// as a keyframe, and that picture as captured.
type Opened = (
    Box<dyn remu_capture::ScreenCapturer>,
    Box<dyn remu_codec::VideoEncoder>,
    remu_codec::EncodedFrame,
    remu_capture::Frame,
);

/// Opens `id` and encodes its first picture, ready to go on the track.
fn open_display(
    id: &str,
    quality: remu_proto::Quality,
    budget: Duration,
    started: Instant,
) -> Result<Opened, SwitchFailure> {
    let mut capturer = remu_capture::open(id, capture_options(quality))?;
    let deadline = Instant::now() + SWITCH_FIRST_FRAME;
    let frame = loop {
        match capturer.next_frame(budget)? {
            Some(frame) if frame.width >= 2 && frame.height >= 2 => break frame,
            _ if Instant::now() >= deadline => return Err(SwitchFailure::NoPicture),
            _ => {}
        }
    };
    let (encoder, first) =
        encode_first_frame(&frame, quality, started.elapsed().as_micros() as u64)?;
    Ok((capturer, encoder, first, frame))
}

/// Builds a fresh encoder for `frame` and encodes it as a keyframe: the first
/// picture of a display, which the viewer has to be able to start from
/// whatever it was showing before.
fn encode_first_frame(
    frame: &remu_capture::Frame,
    quality: remu_proto::Quality,
    timestamp_us: u64,
) -> Result<(Box<dyn remu_codec::VideoEncoder>, remu_codec::EncodedFrame), SwitchFailure> {
    let (bitrate, fps) = quality.targets();
    let (width, height) = (frame.width & !1, frame.height & !1);
    let mut encoder = remu_codec::encoder(remu_codec::EncoderConfig {
        width,
        height,
        bitrate_kbps: bitrate,
        max_fps: fps,
    })?;
    match encoder.encode(&frame.data, width, height, frame.stride, timestamp_us, true)? {
        Some(first) => Ok((encoder, first)),
        None => Err(SwitchFailure::NoPicture),
    }
}

/// What a recovered capture hands back: the display now shown, opened, the
/// displays as listed at the time, and why it is the one shown.
type Recovered = (Opened, Vec<remu_capture::DisplayTarget>, ShowCause);

/// After the shared display failed: the same display again if it is still
/// there — a hiccup should not move the session — otherwise the fallback.
fn recover(
    lost: &str,
    quality: remu_proto::Quality,
    budget: Duration,
    started: Instant,
) -> Option<Recovered> {
    let list = remu_capture::list_displays().ok()?;
    if list.iter().any(|t| t.id == lost) {
        match open_display(lost, quality, budget, started) {
            Ok(opened) => return Some((opened, list, ShowCause::Restarted)),
            Err(err) => tracing::debug!(%err, "could not reopen the shared display"),
        }
    }
    let fallback = displays::fallback_display(&list, lost)?.id.clone();
    match open_display(&fallback, quality, budget, started) {
        Ok(opened) => Some((opened, list, ShowCause::Fallback)),
        Err(err) => {
            tracing::debug!(%err, "could not fall back to another display");
            None
        }
    }
}

/// The host announces what it allows and which displays it has; the
/// controller asks for a keyframe, unless a picture has already decoded.
async fn on_channels_open(
    active: &mut Active,
    settings: &Settings,
    ui: &Emitter,
    sound: &SoundEvents,
) {
    say_what_this_is(active, settings).await;
    if active.controller {
        let decoded_any = active.decoded_any.load(Ordering::Relaxed);
        if active.keyframes.tick(Instant::now(), decoded_any) {
            request_keyframe(active).await;
        }
        active.sound.open(&active.peer, settings, sound);
        announce_sound(active, ui).await;
        return;
    }
    let _ = active
        .peer
        .send_control(&ControlMessage::Permissions(settings.host_permissions()))
        .await;
    active.sound.open(&active.peer, settings, sound);
    announce_sound(active, ui).await;
    if let Some(host) = active.host.as_ref() {
        // The opening keyframe may have gone out before the media path was
        // keyed, and been dropped. It is keyed by the time the channels open,
        // so a host asks itself once here, for a controller too old to ask.
        host.capture.keyframe.store(true, Ordering::Relaxed);
        announce_displays(&active.peer, &host.displays, ui).await;
        // The person here has most likely just pressed Accept.
        host.input.announce();
    }
}

/// Tells this desk's user, and from a host the controller, what has become of
/// the sound, if anything has.
async fn announce_sound(active: &mut Active, ui: &Emitter) {
    let Some(news) = active.sound.news() else {
        return;
    };
    ui.send(Update::Sound(news.shown));
    if let Some(toast) = news.toast {
        ui.toast(true, toast);
    }
    if let Some(message) = news.message {
        if let Err(err) = active.peer.send_control(&message).await {
            tracing::debug!(%err, "could not say what became of the sound");
        }
    }
}

fn desk_info(unattended: bool, settings: &Settings) -> ControlMessage {
    let name = remu_proto::name::one_line(&settings.alias, remu_proto::name::MAX_NAME_CHARS);
    ControlMessage::DeskInfo {
        os: DeskOs::current(),
        unattended,
        clipboard_offers: true,
        name: (!name.is_empty()).then_some(name),
    }
}

/// Tells the other desk what this one runs and what it is called.
async fn say_what_this_is(active: &Active, settings: &Settings) {
    let info = desk_info(!active.controller && active.auto_accept_files, settings);
    if let Err(err) = active.peer.send_control(&info).await {
        tracing::debug!(%err, "could not say what this desk runs");
    }
}

/// Controller side: whether the session still waits on its first picture,
/// which is when the keyframe timer runs.
fn wants_first_keyframe(active: &Active) -> bool {
    active.controller && active.channels_open && !active.decoded_any.load(Ordering::Relaxed)
}

/// Controller side: asks the host for a keyframe. A host that predates the
/// request drops it as a kind it does not know, as it always has.
async fn request_keyframe(active: &Active) {
    tracing::debug!("asking the host for a keyframe");
    if let Err(err) = active
        .peer
        .send_control(&ControlMessage::RequestKeyframe)
        .await
    {
        tracing::debug!(%err, "could not ask the host for a keyframe");
    }
}

/// Tells both the controller and this host's own screen which displays there
/// are and which one is shared.
async fn announce_displays(peer: &PeerSession, displays: &HostDisplays, ui: &Emitter) {
    let (list, active) = displays.announcement();
    ui.send(Update::Displays {
        displays: list.clone(),
        active: active.clone(),
    });
    if let Err(err) = peer
        .send_control(&ControlMessage::DisplayList {
            displays: list,
            active,
        })
        .await
    {
        // Before the channels open; the announcement on open covers it.
        tracing::debug!(%err, "could not announce the display list");
    }
}

/// Acts on what the capture thread reports.
async fn on_capture_event(active: &mut Active, event: CaptureEvent, ui: &Emitter) {
    let Active {
        peer,
        host,
        channels_open,
        ..
    } = active;
    let Some(host) = host.as_mut() else {
        return;
    };
    match event {
        CaptureEvent::Showing {
            target,
            listed,
            cause,
        } => {
            host.displays.showing(target, listed);
            if let Some(shown) = host.displays.active_target() {
                // In the same order as the video: input for the new display
                // only once its picture is the one on the track.
                host.input.target(displays::input_target(shown));
                let name = shown.name.clone();
                match cause {
                    ShowCause::Switch => {
                        ui.toast(false, format!("The other desk is now viewing {name}"));
                    }
                    ShowCause::Fallback => ui.toast(
                        true,
                        format!("The shared display went away; now sharing {name}"),
                    ),
                    ShowCause::Start | ShowCause::Restarted | ShowCause::Resized => {}
                }
            }
            if *channels_open {
                announce_displays(peer, &host.displays, ui).await;
            } else {
                let (displays, active) = host.displays.announcement();
                ui.send(Update::Displays { displays, active });
            }
        }
        CaptureEvent::SwitchFailed { requested, failure } => {
            host.displays.failed();
            let reason = failure.reason();
            tracing::debug!(%failure, "a display switch failed");
            if reason == DisplaySwitchError::CaptureFailed {
                ui.toast(
                    true,
                    format!("Could not share the display the other desk asked for: {failure}"),
                );
            }
            let _ = peer
                .send_control(&ControlMessage::DisplaySwitchFailed {
                    source_id: requested,
                    reason,
                })
                .await;
        }
        CaptureEvent::Stopped(why) => ui.toast(true, why),
    }
}

/// Applies a control message from the peer.
async fn handle_control(
    msg: ControlMessage,
    settings: &Settings,
    active: Option<&mut Active>,
    ui: &Emitter,
    io: &Io,
    focused: bool,
) {
    let Some(active) = active else { return };
    match msg {
        ControlMessage::Input { event } => {
            // Only a host injects, and only when the user allows it. The event
            // is sanitized inside the injector as well: it is peer-supplied.
            if active.controller || !settings.allow_input {
                return;
            }
            let mut copy = clipboard::is_copy_shortcut(&event);
            active.follow_person();
            active.exchange.remote_input(&event, Instant::now());
            if let Some(host) = active.host.as_ref() {
                // Dropped, so nothing of it will reach the clipboard: what is
                // there is the person's own.
                copy &= !host.input.held_back();
                host.input.event(event);
            }
            // The copy has only just been injected; the application it went to
            // updates the clipboard a moment later.
            if copy && settings.allow_clipboard {
                io.look_after(clipboard::READ_AFTER_COPY, active.session_id, Why::Copied);
            }
        }
        ControlMessage::Clipboard { text } => {
            // Each side enforces its own consent on what it accepts, whatever
            // the peer claims, and text too large to have been sent honestly
            // is refused before it reaches the clipboard.
            if !settings.allow_clipboard || !clipboard::fits_control_channel(&text) {
                return;
            }
            // A host has to have the text in place before the paste keystroke
            // that follows it on this same channel is injected, so it waits —
            // boundedly — for the clipboard to take it. A controller has
            // nothing waiting behind it.
            let put = io
                .clipboard
                .put_within(Content::Text(text.clone()), clipboard::SET_TIMEOUT);
            match put.await {
                Ok(mark) => {
                    let todo = active.exchange.text_placed(&text, mark);
                    exchange(active, todo, io, ui).await;
                }
                Err(err) => active.clipboard_failed(ui, &err),
            }
        }
        ControlMessage::Chat { text, at } => ui.send(Update::Chat { text, at }),
        // Only from the host: a controller telling the host what it is
        // sharing would be rewriting the host's own screen.
        ControlMessage::DisplayList {
            displays,
            active: shown,
        } if active.controller => ui.send(Update::Displays {
            displays,
            active: shown,
        }),
        ControlMessage::DisplayList { .. } => {}
        ControlMessage::SwitchDisplay { source_id } if !active.controller => {
            let Active { peer, host, .. } = active;
            let Some(host) = host.as_mut() else {
                return;
            };
            let refuse = |reason| ControlMessage::DisplaySwitchFailed {
                source_id: displays::echo(&source_id),
                reason,
            };
            match host
                .displays
                .request(&source_id, settings.allow_display_switch, Instant::now())
            {
                Ok(SwitchDecision::AlreadyShowing) => {
                    announce_displays(peer, &host.displays, ui).await;
                }
                Ok(SwitchDecision::Start(id)) => {
                    // The next click lands on another screen: lift whatever is
                    // held on this one first. The host does this itself rather
                    // than trusting the controller to have.
                    host.input.event(InputEvent::ReleaseAll);
                    if host.capture.switch.send(id).is_err() {
                        host.displays.failed();
                        let _ = peer
                            .send_control(&refuse(DisplaySwitchError::CaptureFailed))
                            .await;
                    }
                }
                Err(reason) => {
                    tracing::debug!(len = source_id.len(), ?reason, "refused a display switch");
                    let _ = peer.send_control(&refuse(reason)).await;
                }
            }
        }
        ControlMessage::SwitchDisplay { .. } => {}
        ControlMessage::DisplaySwitchFailed { source_id, reason } if active.controller => {
            ui.send(Update::DisplaySwitchFailed {
                source_id: displays::echo(&source_id),
                reason: reason.to_string(),
            });
        }
        ControlMessage::DisplaySwitchFailed { .. } => {}
        // A flag the capture thread takes, so a peer asking without pause
        // gets no more than `ForcedKeyframes` allows.
        ControlMessage::RequestKeyframe if !active.controller => {
            tracing::debug!("the controller asked for a keyframe");
            if let Some(host) = active.host.as_ref() {
                host.capture.keyframe.store(true, Ordering::Relaxed);
            }
        }
        ControlMessage::RequestKeyframe => {}
        ControlMessage::DeskInfo {
            os,
            unattended,
            clipboard_offers,
            name,
        } => {
            active.exchange.peer_takes_offers(clipboard_offers);
            if let Some(name) = name.as_deref().and_then(remu_proto::claimed_name) {
                ui.send(Update::RemoteName(name));
            }
            // A host has no use for its controller's claim to be unattended.
            active.remote_info = Some(RemoteInfo {
                unattended: active.controller && unattended,
            });
            if active.controller {
                ui.send(Update::HostOs(os));
            }
        }
        ControlMessage::LockScreen if !active.controller && settings.allow_input => {
            if let Some(host) = active.host.as_ref() {
                lock_host_screen(&active.peer, host);
            }
        }
        ControlMessage::LockScreen => {}
        ControlMessage::LockScreenFailed if active.controller => {
            let them = active.remote.grouped();
            ui.toast(true, format!("{them} could not lock its screen"));
        }
        ControlMessage::LockScreenFailed => {}
        ControlMessage::InputHeld { by } if active.controller => {
            active.exchange.person_there(by.is_some());
            let mut heard = active
                .remote_person
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let changed = std::mem::replace(&mut *heard, by) != by;
            drop(heard);
            if changed {
                ui.send(Update::InputHeld(Arc::clone(&active.remote_person)));
            }
        }
        ControlMessage::InputHeld { .. } => {}
        ControlMessage::Goodbye => {}
        ControlMessage::Stats(stats) => ui.send(Update::Stats(stats)),
        // Only a controller is told what the host allows; a host that received
        // one would be taking orders about its own permissions from the peer.
        ControlMessage::Permissions(permissions) if active.controller => {
            active.remote_permissions = permissions;
            ui.send(Update::Permissions(permissions));
            active.sound.permitted(permissions.sound);
            announce_sound(active, ui).await;
            // The first of these comes as the session opens, after the host
            // has said what it understands.
            let rules = active.rules(settings);
            let stopped = active.exchange.rules_changed(rules);
            exchange(active, stopped, io, ui).await;
            let mut todo = active.exchange.focus(focused, rules);
            if todo.is_empty() {
                todo = active.exchange.share(rules);
            }
            exchange(active, todo, io, ui).await;
        }
        ControlMessage::Permissions(_) => {}
        // Only a host has sound to speak of; what a controller says of its own
        // is nothing to this desk.
        ControlMessage::Sound { state, reason } if active.controller => {
            active.sound.host_says(state, reason);
            announce_sound(active, ui).await;
        }
        ControlMessage::Sound { .. } => {}
        ControlMessage::CursorPos { .. } => {}
        // Routed to `on_file_control` before this is reached.
        ControlMessage::FileMeta { .. }
        | ControlMessage::FileAccept { .. }
        | ControlMessage::FileRefuse { .. }
        | ControlMessage::FileEnd { .. }
        | ControlMessage::FileCancel { .. }
        | ControlMessage::FileSaved { .. } => {}
        ControlMessage::InputStatus { blocked } if active.controller => {
            ui.send(Update::InputBlocked(blocked));
        }
        ControlMessage::InputStatus { .. } => {}
        // Routed to the clipboard's side of the session as well.
        ControlMessage::ClipboardOffer(_)
        | ControlMessage::ClipboardFetch { .. }
        | ControlMessage::ClipboardEnd { .. }
        | ControlMessage::ClipboardReady { .. }
        | ControlMessage::ClipboardDrop { .. } => {}
    }
}

fn is_file_message(msg: &ControlMessage) -> bool {
    matches!(
        msg,
        ControlMessage::FileMeta { .. }
            | ControlMessage::FileAccept { .. }
            | ControlMessage::FileRefuse { .. }
            | ControlMessage::FileEnd { .. }
            | ControlMessage::FileCancel { .. }
            | ControlMessage::FileSaved { .. }
    )
}

fn is_clipboard_message(msg: &ControlMessage) -> bool {
    matches!(
        msg,
        ControlMessage::ClipboardOffer(_)
            | ControlMessage::ClipboardFetch { .. }
            | ControlMessage::ClipboardEnd { .. }
            | ControlMessage::ClipboardReady { .. }
            | ControlMessage::ClipboardDrop { .. }
    )
}

/// Where a transfer task's progress rows go.
fn transfer_progress(ui: &Emitter) -> impl FnMut(TransferRow) + Send + 'static {
    let ui = ui.clone();
    move |row| ui.send(Update::Transfer(row))
}

fn failed_here(why: String) -> TransferPhase {
    TransferPhase::Failed(TransferFailure::Local(why))
}

fn display_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

/// Takes files to send and announces as many as the window allows.
async fn send_files(active: Option<&mut Active>, paths: Vec<PathBuf>, ui: &Emitter) {
    let Some(active) = active else {
        ui.toast(true, "Connect to a desk first to send files");
        return;
    };
    if !active.channels_open {
        ui.toast(
            true,
            "The session is still connecting. Try again in a moment.",
        );
        return;
    }
    // Only a controller is told what the other side allows; a host sending to
    // a controller finds out from the answer.
    if active.controller && !active.remote_permissions.files {
        ui.toast(true, "The other desk has file transfer switched off");
        return;
    }
    for path in paths {
        match FileSender::open(&path).await {
            Ok(sender) => ui.send(Update::Transfer(active.transfers.queue(sender))),
            Err(err) => ui.toast(
                true,
                format!(
                    "Could not send {}: {}",
                    display_name(&path),
                    transfers::failure_text(&err)
                ),
            ),
        }
    }
    announce(active, ui).await;
}

/// Announces queued files while the window has room.
async fn announce(active: &mut Active, ui: &Emitter) {
    for (meta, row) in active.transfers.announce_ready() {
        match active.peer.send_control(&meta).await {
            Ok(()) => ui.send(Update::Transfer(row)),
            Err(err) => {
                active.transfers.end(row.transfer_id);
                let phase = failed_here(transfers::failure_text(&err));
                ui.send(Update::Transfer(TransferRow { phase, ..row }));
            }
        }
    }
}

/// Answers the other desk's file messages. Each side enforces its own
/// settings, and a message about a transfer that is not live — or not live in
/// the direction the message implies — changes nothing.
async fn on_file_control(
    msg: ControlMessage,
    settings: &Settings,
    active: &mut Active,
    ui: &Emitter,
    done: &mpsc::UnboundedSender<TransferDone>,
) {
    match msg {
        ControlMessage::FileMeta {
            transfer_id,
            name,
            size,
            ..
        } => match active
            .transfers
            .offer(transfer_id, &name, size, settings.allow_files)
        {
            OfferVerdict::Ignore => {
                tracing::debug!(%transfer_id, "ignoring a file offer that reuses a transfer id");
            }
            OfferVerdict::Refuse(reason) => {
                let _ = active
                    .peer
                    .send_control(&ControlMessage::FileRefuse {
                        transfer_id,
                        reason,
                    })
                    .await;
                if reason == TransferError::NotPermitted && active.transfers.first_refusal() {
                    ui.toast(
                        false,
                        "Refused a file from the other desk: receiving files is switched off in Settings",
                    );
                }
            }
            OfferVerdict::Prompt if active.auto_accept_files => {
                accept_file(active, transfer_id, settings, ui, done).await;
            }
            OfferVerdict::Prompt => {
                if let Some(row) = active.transfers.offered_row(transfer_id) {
                    ui.send(Update::Transfer(row));
                }
            }
        },
        ControlMessage::FileAccept { transfer_id } => {
            let Some((sender, cancel)) = active.transfers.accepted(transfer_id) else {
                return;
            };
            ui.send(Update::Transfer(transfers::row(
                transfer_id,
                sender.name(),
                sender.size(),
                0,
                true,
                TransferPhase::Accepted,
            )));
            tokio::spawn(transfers::send_file(
                sender,
                cancel,
                Arc::clone(&active.peer),
                active.transfers.gate(),
                transfer_progress(ui),
                done.clone(),
            ));
        }
        ControlMessage::FileRefuse {
            transfer_id,
            reason,
        } => {
            if !active.transfers.is_outgoing(transfer_id) {
                return;
            }
            if let Some(ended) = active.transfers.end(transfer_id) {
                let refused = TransferPhase::Failed(TransferFailure::Peer(reason));
                ui.send(ended_row(transfer_id, &ended, refused));
            }
            announce(active, ui).await;
        }
        ControlMessage::FileEnd {
            transfer_id,
            sha256,
        } => {
            if let Some(inbox) = active.transfers.inbox(transfer_id) {
                let _ = inbox.send(Inbound::End { sha256 }).await;
            }
        }
        ControlMessage::FileCancel {
            transfer_id,
            reason,
        } => {
            let phase = if reason == TransferError::Cancelled {
                TransferPhase::Cancelled { by_peer: true }
            } else {
                TransferPhase::Failed(TransferFailure::Peer(reason))
            };
            if let Some(ended) = active.transfers.end(transfer_id) {
                ui.send(ended_row(transfer_id, &ended, phase));
            } else if let Some((name, size)) = active.transfers.take_sent(transfer_id) {
                // Every byte had left: the receiver is saying it could not keep
                // the file, and the row that says "sent" has to say so too.
                ui.send(Update::Transfer(transfers::row(
                    transfer_id,
                    &name,
                    size,
                    size,
                    true,
                    phase,
                )));
            }
            announce(active, ui).await;
        }
        ControlMessage::FileSaved {
            transfer_id,
            name,
            folder,
        } => {
            // Only about a file that was sent, and the names are the other
            // desk's to choose, so they are made safe to show.
            if let Some((sent_as, size)) = active.transfers.take_sent(transfer_id) {
                let landed = TransferPhase::Landed {
                    folder: sanitize_filename(&folder),
                    name: sanitize_filename(&name),
                };
                ui.send(Update::Transfer(transfers::row(
                    transfer_id,
                    &sent_as,
                    size,
                    size,
                    true,
                    landed,
                )));
            }
        }
        _ => {}
    }
}

fn ended_row(transfer_id: Uuid, ended: &transfers::Ended, phase: TransferPhase) -> Update {
    Update::Transfer(transfers::row(
        transfer_id,
        &ended.name,
        ended.size,
        0,
        ended.outgoing,
        phase,
    ))
}

/// Accepts an offer: opens the file it will be written to, starts the task
/// writing it, then tells the sender to go ahead — in that order, so the
/// first chunk has somewhere to land.
async fn accept_file(
    active: &mut Active,
    transfer_id: Uuid,
    settings: &Settings,
    ui: &Emitter,
    done: &mpsc::UnboundedSender<TransferDone>,
) {
    let Some((name, size)) = active.transfers.take_offer(transfer_id) else {
        return;
    };
    let failed = |why: String| {
        Update::Transfer(transfers::row(
            transfer_id,
            &name,
            size,
            0,
            false,
            failed_here(why),
        ))
    };
    let refuse = |reason| ControlMessage::FileRefuse {
        transfer_id,
        reason,
    };

    // Checked again, not only when the offer arrived: the setting may have
    // been switched off since.
    if !settings.allow_files {
        let _ = active
            .peer
            .send_control(&refuse(TransferError::NotPermitted))
            .await;
        ui.send(failed("receiving files is switched off in Settings".into()));
        return;
    }
    let dir = match transfers::download_dir(settings) {
        Ok(dir) => dir,
        Err(err) => {
            let _ = active
                .peer
                .send_control(&refuse(TransferError::WriteFailed))
                .await;
            ui.send(failed(err.to_string()));
            return;
        }
    };
    let file = match FileReceiver::create(&dir, transfer_id, &name, size).await {
        Ok(file) => file,
        Err(err) => {
            let _ = active
                .peer
                .send_control(&refuse(TransferError::WriteFailed))
                .await;
            ui.send(failed(format!(
                "could not save to {}: {}",
                dir.display(),
                transfers::failure_text(&err)
            )));
            return;
        }
    };

    let (inbox, rx) = mpsc::channel(transfers::INBOX_CHUNKS);
    active
        .transfers
        .begin_receiving(transfer_id, name.clone(), size, inbox);
    tokio::spawn(transfers::receive_file(
        file,
        rx,
        transfers::FINISH_GRACE,
        transfer_progress(ui),
        done.clone(),
    ));
    match active
        .peer
        .send_control(&ControlMessage::FileAccept { transfer_id })
        .await
    {
        Ok(()) => ui.send(Update::Transfer(transfers::row(
            transfer_id,
            &name,
            size,
            0,
            false,
            TransferPhase::Accepted,
        ))),
        Err(err) => {
            // Dropping the inbox stops the writer and removes its file.
            active.transfers.end(transfer_id);
            ui.send(failed(transfers::failure_text(&err)));
        }
    }
}

async fn decline_file(active: &mut Active, transfer_id: Uuid, ui: &Emitter) {
    let Some((name, size)) = active.transfers.take_offer(transfer_id) else {
        return;
    };
    let _ = active
        .peer
        .send_control(&ControlMessage::FileRefuse {
            transfer_id,
            reason: TransferError::Declined,
        })
        .await;
    ui.send(Update::Transfer(transfers::row(
        transfer_id,
        &name,
        size,
        0,
        false,
        TransferPhase::Declined,
    )));
}

/// This desk's user stopped a transfer, in either direction.
async fn cancel_transfer(active: &mut Active, transfer_id: Uuid, ui: &Emitter) {
    let Some(ended) = active.transfers.end(transfer_id) else {
        return;
    };
    let cancelled = TransferPhase::Cancelled { by_peer: false };
    let (tell, phase) = match (ended.outgoing, ended.stage) {
        // The other desk never heard of it.
        (true, EndedStage::NotAnnounced) => (None, cancelled),
        // An offer this desk had not answered: cancelling it is declining it.
        (false, EndedStage::AwaitingAnswer) => (
            Some(ControlMessage::FileRefuse {
                transfer_id,
                reason: TransferError::Declined,
            }),
            TransferPhase::Declined,
        ),
        _ => (
            Some(ControlMessage::FileCancel {
                transfer_id,
                reason: TransferError::Cancelled,
            }),
            cancelled,
        ),
    };
    if let Some(message) = tell {
        let _ = active.peer.send_control(&message).await;
    }
    ui.send(ended_row(transfer_id, &ended, phase));
    announce(active, ui).await;
}

/// A transfer task finished moving bytes.
async fn finish_transfer(active: &mut Active, done: TransferDone, ui: &Emitter) {
    match done {
        TransferDone::Streamed {
            transfer_id,
            result,
        } => match result {
            Ok(file_end) => {
                let Some((name, size)) = active.transfers.stream_done(transfer_id) else {
                    return;
                };
                let phase = match active.peer.send_control(&file_end).await {
                    Ok(()) => {
                        active.transfers.mark_sent(transfer_id, name.clone(), size);
                        TransferPhase::Sent
                    }
                    Err(err) => failed_here(transfers::failure_text(&err)),
                };
                ui.send(Update::Transfer(transfers::row(
                    transfer_id,
                    &name,
                    size,
                    size,
                    true,
                    phase,
                )));
            }
            // Whoever cancelled it has already said so.
            Err(SessionError::TransferCancelled { .. }) => {}
            Err(err) => {
                let Some((name, size)) = active.transfers.stream_done(transfer_id) else {
                    return;
                };
                // The receiver holds a partial file it should throw away
                // rather than wait on.
                let _ = active
                    .peer
                    .send_control(&ControlMessage::FileCancel {
                        transfer_id,
                        reason: TransferError::Cancelled,
                    })
                    .await;
                ui.send(Update::Transfer(transfers::row(
                    transfer_id,
                    &name,
                    size,
                    0,
                    true,
                    failed_here(transfers::failure_text(&err)),
                )));
            }
        },
        TransferDone::Received {
            transfer_id,
            result,
        } => {
            let Some(ended) = active.transfers.end(transfer_id) else {
                return;
            };
            let phase = match result {
                Ok(path) => {
                    let _ = active
                        .peer
                        .send_control(&ControlMessage::FileSaved {
                            transfer_id,
                            name: display_name(&path),
                            folder: path.parent().map(display_name).unwrap_or_default(),
                        })
                        .await;
                    TransferPhase::Saved(path)
                }
                Err(err) => {
                    let _ = active
                        .peer
                        .send_control(&ControlMessage::FileCancel {
                            transfer_id,
                            reason: transfers::wire_reason(&err),
                        })
                        .await;
                    failed_here(transfers::failure_text(&err))
                }
            };
            let transferred = if matches!(phase, TransferPhase::Saved(_)) {
                ended.size
            } else {
                0
            };
            ui.send(Update::Transfer(transfers::row(
                transfer_id,
                &ended.name,
                ended.size,
                transferred,
                false,
                phase,
            )));
        }
    }
    announce(active, ui).await;
}

async fn stop_session(active: &Active) {
    // The input thread ends, releasing what it holds, when `Active` is
    // dropped with the session.
    stop_sharing(active);
    release_held(active).await;
    active.peer.close().await;
}

/// Stops the capture threads, the sound and the transfers.
fn stop_sharing(active: &Active) {
    active.sound.stop();
    if let Some(host) = active.host.as_ref() {
        host.capture.stop.store(true, Ordering::Relaxed);
    }
    // Outgoing streams stop on their tokens; incoming writers stop when their
    // inboxes are dropped with the session, and remove their partial files.
    active.transfers.shutdown();
}

/// Controller side: lifts whatever this desk holds down on the host.
async fn release_held(active: &Active) {
    // A controller that walks away mid-keystroke would otherwise leave the
    // modifier held on the host.
    if active.controller {
        let _ = active
            .peer
            .send_control(&ControlMessage::Input {
                event: InputEvent::ReleaseAll,
            })
            .await;
    }
}

/// Whether a settings change touches what this desk registers with the relay.
///
/// Only these three: everything else in [`Settings`] is read live by the
/// engine and needs no reconnect, and a reconnect is not free — under a
/// session, it ends it.
fn relay_identity_changed(before: &Settings, after: &Settings) -> bool {
    before.relay_url != after.relay_url
        || before.relay_token != after.relay_token
        || before.alias != after.alias
}

pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peer_id(n: u32) -> PeerId {
        PeerId::new(n).unwrap()
    }

    #[test]
    fn a_bye_or_reject_for_another_session_or_from_another_desk_ends_nothing() {
        let partner = peer_id(222_222_222);
        let live = SessionId::random();
        let attempt = Some((live, partner));

        // The partner, naming a session that is not the live one.
        let stale = Ends::by(partner, SessionId::random(), attempt, attempt, attempt);
        assert!(stale.is_nothing(), "{stale:?}");

        // A stranger who learned the live session's id.
        let stranger = Ends::by(peer_id(333_333_333), live, attempt, attempt, attempt);
        assert!(stranger.is_nothing(), "{stranger:?}");

        // Nothing in flight at all.
        assert!(Ends::by(partner, live, None, None, None).is_nothing());
    }

    #[test]
    fn a_bye_or_reject_from_the_partner_naming_the_live_session_ends_only_that_attempt() {
        let partner = peer_id(222_222_222);
        let live = SessionId::random();
        let other = (SessionId::random(), peer_id(444_444_444));

        let ends = Ends::by(partner, live, Some(other), None, Some((live, partner)));
        assert_eq!(
            ends,
            Ends {
                call: false,
                incoming: false,
                active: true
            }
        );

        let ends = Ends::by(partner, live, Some((live, partner)), None, None);
        assert_eq!(
            ends,
            Ends {
                call: true,
                incoming: false,
                active: false
            }
        );

        let ends = Ends::by(partner, live, None, Some((live, partner)), Some(other));
        assert_eq!(
            ends,
            Ends {
                call: false,
                incoming: true,
                active: false
            }
        );
    }

    #[test]
    fn a_session_uses_the_relays_turn_and_always_has_stun() {
        let mut settings = Settings::default();
        let alone = ice_config(&settings, None);
        assert_eq!(alone.servers.len(), 1, "STUN only, with nothing offered");
        assert!(
            !alone.servers[0].urls.is_empty(),
            "STUN must always be present or nothing traverses NAT"
        );

        let offer = IceOffer {
            stun: vec!["stun:relay.example.com:3478".into()],
            turn: vec![remu_proto::TurnServer {
                urls: vec!["turn:relay.example.com:3478?transport=udp".into()],
                username: "1798675200:ab".into(),
                credential: "cred".into(),
            }],
            ttl: Duration::from_secs(43_200),
            received: Instant::now(),
        };
        settings.turn = remu_proto::TurnConfig {
            url: "turn:turn.example.org:3478".into(),
            username: "me".into(),
            credential: "pw".into(),
        };
        let config = ice_config(&settings, Some(&offer));
        let urls: Vec<&str> = config
            .servers
            .iter()
            .flat_map(|s| s.urls.iter().map(String::as_str))
            .collect();
        assert_eq!(
            urls,
            [
                "stun:relay.example.com:3478",
                "turn:relay.example.com:3478?transport=udp",
                "turn:turn.example.org:3478"
            ]
        );
        assert_eq!(config.servers[1].credential, "cred");
    }

    fn emitter(budgets: [usize; 4]) -> (Emitter, Receiver<Update>) {
        let (tx, rx) = crossbeam_channel::unbounded();
        let emitter = Emitter {
            tx,
            shed: Arc::new(ShedCounts::default()),
            budgets,
            repaint: Arc::new(|| {}),
        };
        (emitter, rx)
    }

    /// What `Runtime::drain` does with each update it hands out.
    fn drain(emitter: &Emitter, rx: &Receiver<Update>) -> Vec<Update> {
        rx.try_iter()
            .inspect(|u| {
                if let Some(kind) = u.shed() {
                    emitter.shed.taken(kind);
                }
            })
            .collect()
    }

    fn hosting(peer: Arc<PeerSession>, let_in_without_asking: bool) -> Active {
        let (remote, session_id) = (peer_id(222_222_222), SessionId::random());
        let mut active = Active::new(peer, remote, session_id, false);
        active.auto_accept_files = let_in_without_asking;
        active
    }

    async fn a_peer(role: Role) -> (Arc<PeerSession>, mpsc::Receiver<SessionEvent>) {
        let (tx, events) = mpsc::channel(256);
        let session_id = SessionId::random();
        let remote = peer_id(222_222_222);
        let peer = PeerSession::new(session_id, role, remote, IceConfig::default(), tx).await;
        (Arc::new(peer.expect("a peer connection")), events)
    }

    fn saving_to(folder: &std::path::Path) -> Settings {
        Settings {
            download_dir: folder.display().to_string(),
            ..Settings::default()
        }
    }

    fn a_file_of_three_bytes() -> ControlMessage {
        ControlMessage::FileMeta {
            transfer_id: Uuid::from_u128(1),
            name: "notes.txt".into(),
            size: 3,
            mime: "text/plain".into(),
        }
    }

    #[tokio::test]
    async fn only_a_desk_with_somebody_at_it_asks_about_a_file() {
        for nobody_there in [true, false] {
            let folder = tempfile::tempdir().unwrap();
            let mut active = hosting(a_peer(Role::Host).await.0, nobody_there);
            let (ui, rx) = emitter([64; 4]);
            let (done, _done) = mpsc::unbounded_channel();
            on_file_control(
                a_file_of_three_bytes(),
                &saving_to(folder.path()),
                &mut active,
                &ui,
                &done,
            )
            .await;
            let updates = drain(&ui, &rx);
            let asked = updates
                .iter()
                .any(|u| matches!(u, Update::Transfer(row) if row.phase == TransferPhase::Offered));
            assert_eq!(asked, !nobody_there, "{updates:?}");
        }
    }

    #[tokio::test]
    #[ignore = "binds real sockets and runs ICE; needs a usable network interface"]
    async fn a_file_for_a_desk_with_nobody_at_it_lands_and_the_sender_hears_where() {
        let (sender, mut from_host) = a_peer(Role::Controller).await;
        let (host, mut from_sender) = a_peer(Role::Host).await;
        let offer = sender.create_offer().await.unwrap();
        let answer = host.accept_offer(offer).await.unwrap();
        sender.accept_answer(answer).await.unwrap();
        let mut open = 0;
        while open < 2 {
            let (event, other) = tokio::select! {
                Some(event) = from_host.recv() => (event, &host),
                Some(event) = from_sender.recv() => (event, &sender),
                () = tokio::time::sleep(Duration::from_secs(20)) => panic!("never connected"),
            };
            match event {
                SessionEvent::LocalIce(candidate) => {
                    let _ = other.add_ice(candidate).await;
                }
                SessionEvent::ChannelsOpen => open += 1,
                _ => {}
            }
        }

        let folder = tempfile::tempdir().unwrap();
        let settings = saving_to(folder.path());
        let mut active = hosting(host, true);
        let (ui, rx) = emitter([64; 4]);
        let (done_tx, mut done) = mpsc::unbounded_channel();
        on_file_control(
            a_file_of_three_bytes(),
            &settings,
            &mut active,
            &ui,
            &done_tx,
        )
        .await;

        let transfer_id = Uuid::from_u128(1);
        let inbox = active.transfers.inbox(transfer_id).expect("it was taken");
        let payload = bytes::Bytes::from_static(b"abc");
        inbox
            .send(Inbound::Chunk { seq: 0, payload })
            .await
            .unwrap();
        let end = ControlMessage::FileEnd {
            transfer_id,
            sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".into(),
        };
        on_file_control(end, &settings, &mut active, &ui, &done_tx).await;
        let ended = tokio::time::timeout(Duration::from_secs(10), done.recv()).await;
        finish_transfer(&mut active, ended.unwrap().unwrap(), &ui).await;

        let landed = folder.path().join("notes.txt");
        assert_eq!(std::fs::read(&landed).unwrap(), b"abc");
        assert!(drain(&ui, &rx).iter().any(
            |u| matches!(u, Update::Transfer(row) if row.phase == TransferPhase::Saved(landed.clone()))
        ));
        let mut heard = Vec::new();
        while heard.len() < 2 {
            let event = tokio::time::timeout(Duration::from_secs(10), from_host.recv()).await;
            if let SessionEvent::Control(message) = event.unwrap().unwrap() {
                heard.push(message);
            }
        }
        let folder = display_name(folder.path());
        assert_eq!(
            heard,
            [
                ControlMessage::FileAccept { transfer_id },
                ControlMessage::FileSaved {
                    transfer_id,
                    name: "notes.txt".into(),
                    folder,
                },
            ]
        );
    }

    fn saved_row() -> TransferRow {
        transfers::row(
            Uuid::from_u128(7),
            "photo.jpg",
            10,
            10,
            false,
            TransferPhase::Saved(PathBuf::from("/tmp/photo.jpg")),
        )
    }

    #[test]
    fn an_emitter_sheds_droppable_updates_past_their_budget_instead_of_growing() {
        let (emitter, rx) = emitter([2, 2, 2, 2]);
        for _ in 0..50 {
            emitter.send(Update::FrameReady {
                width: 1,
                height: 1,
            });
        }
        assert_eq!(rx.len(), 2);
    }

    #[test]
    fn a_finished_transfer_gets_through_a_queue_full_of_frame_notices() {
        let (emitter, rx) = emitter(SHED_BUDGETS);
        for _ in 0..10_000 {
            emitter.send(Update::FrameReady {
                width: 1,
                height: 1,
            });
            emitter.send(Update::Stats(SessionStats {
                fps: 60.0,
                bitrate_kbps: 4_000,
                rtt_ms: 12,
                dropped_frames: 0,
            }));
        }
        emitter.send(Update::Transfer(saved_row()));
        emitter.send(Update::SessionEnded(SessionEnd {
            by: EndedBy::Nobody,
            refused: None,
            remote: peer_id(222_222_222),
            controller: true,
            why: "the other desk ended it".into(),
            never_opened: false,
            reconnect: None,
        }));

        let got = drain(&emitter, &rx);
        assert_eq!(
            got.len(),
            4,
            "one frame notice, one stats, then the two that matter"
        );
        assert!(matches!(got[0], Update::FrameReady { .. }));
        assert!(matches!(got[1], Update::Stats(_)));
        assert!(matches!(&got[2], Update::Transfer(r) if r == &saved_row()));
        assert!(matches!(got[3], Update::SessionEnded(_)), "and in order");
    }

    #[test]
    fn a_refused_screen_recording_reaches_the_ui_as_something_to_fix() {
        let (emitter, rx) = emitter(SHED_BUDGETS);
        HostStartError::from(remu_capture::CaptureError::PermissionDenied).report(&emitter);
        HostStartError::from("every display here is too large to stream".to_string())
            .report(&emitter);
        let got = drain(&emitter, &rx);
        assert_eq!(got.len(), 2, "{got:?}");
        assert!(matches!(got[0], Update::ScreenRecordingRefused));
        assert!(
            matches!(&got[1], Update::Toast { error: true, text } if text.contains("too large")),
            "any other failure stays a toast in words: {got:?}"
        );
    }

    #[test]
    fn the_controller_is_still_told_why_capture_was_refused() {
        // The reject's detail is this text; typing the error must not have
        // changed what the desk on the other end reads.
        assert_eq!(
            HostStartError::from(remu_capture::CaptureError::PermissionDenied).to_string(),
            "Screen capture failed: screen recording permission has not been granted"
        );
    }

    #[test]
    fn frame_notices_cannot_starve_chat_or_progress() {
        let (emitter, rx) = emitter(SHED_BUDGETS);
        for _ in 0..1_000 {
            emitter.send(Update::FrameReady {
                width: 1,
                height: 1,
            });
        }
        emitter.send(Update::Chat {
            text: "still here".into(),
            at: 0,
        });
        let progress = TransferRow {
            phase: TransferPhase::Active,
            ..saved_row()
        };
        emitter.send(Update::Transfer(progress));
        let got = drain(&emitter, &rx);
        assert!(got.iter().any(|u| matches!(u, Update::Chat { .. })));
        assert!(got.iter().any(|u| matches!(u, Update::Transfer(_))));
    }

    #[test]
    fn draining_droppable_updates_frees_their_budget() {
        let (emitter, rx) = emitter(SHED_BUDGETS);
        let frame = || Update::FrameReady {
            width: 1,
            height: 1,
        };
        emitter.send(frame());
        emitter.send(frame());
        assert_eq!(drain(&emitter, &rx).len(), 1);
        emitter.send(frame());
        assert_eq!(
            drain(&emitter, &rx).len(),
            1,
            "room again once the UI took one"
        );
    }

    #[test]
    fn only_progress_is_droppable_among_transfer_rows() {
        let mut row = saved_row();
        for phase in [
            TransferPhase::Offered,
            TransferPhase::Waiting,
            TransferPhase::Accepted,
            TransferPhase::Sent,
            TransferPhase::Declined,
            TransferPhase::Cancelled { by_peer: true },
            failed_here("disk full".into()),
        ] {
            row.phase = phase;
            assert_eq!(
                Update::Transfer(row.clone()).shed(),
                None,
                "{:?}",
                row.phase
            );
        }
        row.phase = TransferPhase::Active;
        assert_eq!(Update::Transfer(row).shed(), Some(Shed::Progress));
    }

    #[test]
    fn a_relay_that_stays_down_is_announced_once_and_a_new_problem_again() {
        let refused = DialError::Refused {
            host: "relay.example.com".into(),
            port: 443,
        };
        let mut last = None;
        assert!(is_new_relay_problem(&mut last, refused.clone()));
        assert!(!is_new_relay_problem(&mut last, refused.clone()));
        assert!(!is_new_relay_problem(&mut last, refused.clone()));
        let expired = DialError::ExpiredCertificate {
            host: "relay.example.com".into(),
        };
        assert!(is_new_relay_problem(&mut last, expired));
        assert!(
            is_new_relay_problem(&mut last, refused),
            "going back to an earlier problem is news again"
        );
    }

    #[test]
    fn only_the_relay_url_token_and_alias_force_a_relay_reconnect() {
        let before = Settings::default();

        let mut toggles = before.clone();
        toggles.allow_input = !toggles.allow_input;
        toggles.allow_files = !toggles.allow_files;
        toggles.allow_clipboard = !toggles.allow_clipboard;
        toggles.quality = remu_proto::Quality::Sharp;
        toggles.unattended_password = "changed".into();
        assert!(
            !relay_identity_changed(&before, &toggles),
            "saving a toggle must not drop the relay, and with it the session"
        );

        for change in [
            |s: &mut Settings| s.relay_url = "ws://10.0.0.2:8765".into(),
            |s: &mut Settings| s.relay_token = "secret".into(),
            |s: &mut Settings| s.alias = "Reception".into(),
        ] {
            let mut after = before.clone();
            change(&mut after);
            assert!(relay_identity_changed(&before, &after));
        }
    }

    #[test]
    fn a_desk_says_its_name_in_a_line_and_nothing_when_it_has_none() {
        let name = |alias: &str| {
            let settings = Settings {
                alias: alias.into(),
                ..Settings::default()
            };
            match desk_info(false, &settings) {
                ControlMessage::DeskInfo { name, .. } => name,
                other => panic!("unexpected {other:?}"),
            }
        };
        assert_eq!(name(" IT-1.OFFICE\n").as_deref(), Some("IT-1.OFFICE"));
        assert_eq!(name(" \t"), None);
        assert_eq!(name(&"x".repeat(9_000)).map(|n| n.len()), Some(64));
    }

    #[test]
    fn a_frame_slot_keeps_only_the_newest_frame() {
        let slot = FrameSlot::default();
        assert!(slot.take().is_none());
        for n in 1..=100u32 {
            slot.put(DecodedFrame {
                width: n,
                height: n,
                rgba: vec![0; 4],
            });
        }
        // A UI that did not look for a while gets one frame, the latest, and
        // nothing is left queued behind it.
        assert_eq!(slot.take().map(|f| f.width), Some(100));
        assert!(slot.take().is_none());
    }

    fn gradient(width: u32, height: u32, seed: u8) -> remu_capture::Frame {
        let stride = width as usize * 4;
        let data = (0..stride * height as usize)
            .map(|n| (n as u8).wrapping_mul(7).wrapping_add(seed))
            .collect();
        remu_capture::Frame {
            width,
            height,
            stride,
            data,
        }
    }

    #[test]
    fn a_switch_between_same_size_displays_starts_on_a_keyframe() {
        // The old display's encoder, some way into its stream: a keyframe,
        // then a frame that is not one.
        let quality = remu_proto::Quality::Balanced;
        let (mut old, first) = encode_first_frame(&gradient(160, 96, 1), quality, 0)
            .expect("the first display encodes");
        assert!(first.keyframe);
        let frame = gradient(160, 96, 2);
        let later = old
            .encode(&frame.data, 160, 96, frame.stride, 33_000, false)
            .expect("encodes")
            .expect("a packet");
        assert!(!later.keyframe, "the steady stream is not all keyframes");

        // The same size on another display: nothing the old encoder could see
        // would have made this a keyframe.
        let (_, switched) = encode_first_frame(&gradient(160, 96, 99), quality, 66_000)
            .expect("the new display encodes");
        assert!(switched.keyframe, "a switch has to start on a keyframe");
        let decoded = remu_codec::decoder()
            .expect("a decoder")
            .decode(&switched.data)
            .expect("decodes")
            .expect("on its own, with nothing before it");
        assert_eq!((decoded.width, decoded.height), (160, 96));
    }

    #[test]
    fn a_first_frame_too_large_to_encode_is_refused_as_too_large() {
        let huge = remu_capture::Frame {
            width: 5120,
            height: 2880,
            stride: 5120 * 4,
            data: Vec::new(),
        };
        let failure = match encode_first_frame(&huge, remu_proto::Quality::Balanced, 0) {
            Err(failure) => failure,
            Ok(_) => panic!("a 5K frame was encoded"),
        };
        assert!(matches!(
            failure,
            SwitchFailure::Codec(remu_codec::CodecError::DimensionsTooLarge { .. })
        ));
        assert_eq!(failure.reason(), DisplaySwitchError::TooLarge);
    }

    #[test]
    fn an_odd_sized_first_frame_is_cropped_rather_than_refused() {
        let mut frame = gradient(162, 98, 3);
        frame.width = 161;
        frame.height = 97;
        let (encoder, first) =
            encode_first_frame(&frame, remu_proto::Quality::Balanced, 0).expect("encodes");
        assert_eq!((encoder.config().width, encoder.config().height), (160, 96));
        assert!(first.keyframe);
    }

    #[test]
    fn capture_and_codec_failures_map_to_the_reason_the_controller_is_told() {
        use remu_capture::CaptureError;
        let cases = [
            (
                SwitchFailure::Capture(CaptureError::NoSuchDisplay("display:9".into())),
                DisplaySwitchError::NoSuchDisplay,
            ),
            (
                SwitchFailure::Capture(CaptureError::NoDisplays),
                DisplaySwitchError::NoSuchDisplay,
            ),
            (
                SwitchFailure::Codec(remu_codec::CodecError::DimensionsTooLarge {
                    width: 5120,
                    height: 2880,
                }),
                DisplaySwitchError::TooLarge,
            ),
            (
                SwitchFailure::Capture(CaptureError::PermissionDenied),
                DisplaySwitchError::CaptureFailed,
            ),
            (
                SwitchFailure::Capture(CaptureError::Backend("stream refused".into())),
                DisplaySwitchError::CaptureFailed,
            ),
            (SwitchFailure::NoPicture, DisplaySwitchError::CaptureFailed),
        ];
        for (failure, reason) in cases {
            assert_eq!(failure.reason(), reason, "{failure}");
        }
    }

    /// Switches the real capture loop from the primary display to itself: on
    /// a machine with one screen that is the only switch there is to make,
    /// and it runs every step of one — the second stream opened beside the
    /// first, the fresh keyframe, the swap, the report.
    #[test]
    #[ignore = "needs a real display and screen-recording permission; run with --ignored"]
    fn the_capture_loop_switches_streams_without_dropping_the_video() {
        let targets = remu_capture::list_displays().expect("displays");
        let display = displays::initial_display(&targets)
            .expect("one that fits")
            .clone();
        let quality = remu_proto::Quality::Balanced;
        let capturer =
            remu_capture::open(&display.id, capture_options(quality)).expect("capture opens");

        let (frames_tx, mut frames) = mpsc::channel::<(remu_codec::EncodedFrame, Duration)>(4);
        // Drained as they come, as the writer would, or the loop would block
        // on a full channel and never see the switch.
        let keyframes = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&keyframes);
        let drain = std::thread::spawn(move || {
            while let Some((encoded, _)) = frames.blocking_recv() {
                counted.fetch_add(usize::from(encoded.keyframe), Ordering::AcqRel);
            }
        });
        let (switch_tx, switches) = std::sync::mpsc::channel();
        let (events_tx, events) = std::sync::mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let worker = std::thread::spawn(move || {
            capture_loop(
                capturer,
                quality,
                &frames_tx,
                &thread_stop,
                &AtomicBool::new(false),
                &switches,
                |e| {
                    let _ = events_tx.send(e);
                },
            );
        });

        let wait_for = |want: ShowCause| loop {
            match events.recv_timeout(Duration::from_secs(15)) {
                Ok(CaptureEvent::Showing { cause, target, .. }) if cause == want => break target,
                Ok(CaptureEvent::Showing { .. }) => {}
                Ok(other) => panic!("unexpected {other:?}"),
                Err(err) => panic!("no {want:?} report: {err}"),
            }
        };
        assert_eq!(wait_for(ShowCause::Start).id, display.id);
        switch_tx
            .send(display.id.clone())
            .expect("the loop is listening");
        assert_eq!(wait_for(ShowCause::Switch).id, display.id);

        stop.store(true, Ordering::Relaxed);
        worker.join().expect("the capture loop ends cleanly");
        drain.join().expect("the drain ends with the loop");
        // The switch's first picture was on the channel before it was
        // reported, and the stream's own first picture before that.
        assert!(
            keyframes.load(Ordering::Acquire) >= 2,
            "the start and the switch both open on a keyframe"
        );
    }

    /// A screen that changes once and then never again, as a host left at a
    /// desktop does: one picture, then nothing.
    #[derive(Debug)]
    struct StillScreen {
        target: remu_capture::DisplayTarget,
        picture: Option<remu_capture::Frame>,
    }

    impl remu_capture::ScreenCapturer for StillScreen {
        fn target(&self) -> &remu_capture::DisplayTarget {
            &self.target
        }

        fn next_frame(
            &mut self,
            timeout: Duration,
        ) -> Result<Option<remu_capture::Frame>, remu_capture::CaptureError> {
            if let Some(picture) = self.picture.take() {
                return Ok(Some(picture));
            }
            std::thread::sleep(timeout.min(Duration::from_millis(5)));
            Ok(None)
        }

        fn stop(&mut self) {}
    }

    /// Runs the real capture loop over a [`StillScreen`], returning the
    /// keyframe flag, the pictures as they come out with the time each did,
    /// and what stops the loop.
    #[allow(clippy::type_complexity)]
    fn capture_a_still_screen() -> (
        Arc<AtomicBool>,
        std::sync::mpsc::Receiver<(remu_codec::EncodedFrame, Instant)>,
        impl FnOnce(),
    ) {
        let capturer = Box::new(StillScreen {
            target: remu_capture::DisplayTarget {
                id: "display:1".into(),
                name: "Still".into(),
                output: None,
                width: 160,
                height: 96,
                primary: true,
                desktop_rect: None,
            },
            picture: Some(gradient(160, 96, 5)),
        });
        let (frames_tx, mut frames) = mpsc::channel::<(remu_codec::EncodedFrame, Duration)>(4);
        let (out_tx, out) = std::sync::mpsc::channel();
        let drain = std::thread::spawn(move || {
            while let Some((encoded, _)) = frames.blocking_recv() {
                let _ = out_tx.send((encoded, Instant::now()));
            }
        });
        let stop = Arc::new(AtomicBool::new(false));
        let keyframe = Arc::new(AtomicBool::new(false));
        let (thread_stop, thread_keyframe) = (Arc::clone(&stop), Arc::clone(&keyframe));
        let (switch_tx, switches) = std::sync::mpsc::channel::<String>();
        let worker = std::thread::spawn(move || {
            capture_loop(
                capturer,
                remu_proto::Quality::Balanced,
                &frames_tx,
                &thread_stop,
                &thread_keyframe,
                &switches,
                |_| {},
            );
            // Held until here: a closed switch channel ends the loop.
            drop(switch_tx);
        });
        let finish = move || {
            stop.store(true, Ordering::Relaxed);
            worker.join().expect("the capture loop ends cleanly");
            drain.join().expect("the drain ends with the loop");
        };
        (keyframe, out, finish)
    }

    #[test]
    fn a_keyframe_asked_for_on_a_still_screen_is_made_from_the_last_picture() {
        let (keyframe, out, finish) = capture_a_still_screen();
        let wait = Duration::from_secs(5);
        let (first, _) = out.recv_timeout(wait).expect("the opening picture");
        assert!(first.keyframe);
        // Nothing changes on screen, so nothing more is sent unasked.
        assert!(out.recv_timeout(Duration::from_millis(200)).is_err());

        // The opening keyframe never reached the controller, which asks.
        keyframe.store(true, Ordering::Relaxed);
        let asked = Instant::now();
        let (answer, at) = out.recv_timeout(wait).expect("an answer to the request");
        finish();
        assert!(answer.keyframe, "the answer is a keyframe");
        assert!(
            at.duration_since(asked) < Duration::from_millis(200),
            "answered after {:?}",
            at.duration_since(asked)
        );
        // On its own, as a controller that has decoded nothing would get it.
        let decoded = remu_codec::decoder()
            .expect("a decoder")
            .decode(&answer.data)
            .expect("decodes")
            .expect("with nothing before it");
        assert_eq!((decoded.width, decoded.height), (160, 96));
    }

    #[test]
    fn a_host_asked_without_pause_forces_a_keyframe_at_most_every_half_second() {
        let (keyframe, out, finish) = capture_a_still_screen();
        let wait = Duration::from_secs(5);
        out.recv_timeout(wait).expect("the opening picture");

        let mut answered = Vec::new();
        let until = Instant::now() + Duration::from_millis(1600);
        while Instant::now() < until {
            keyframe.store(true, Ordering::Relaxed);
            if let Ok((encoded, at)) = out.recv_timeout(Duration::from_millis(10)) {
                assert!(encoded.keyframe, "only keyframes were asked for");
                answered.push(at);
            }
        }
        finish();
        assert!(
            (3..=4).contains(&answered.len()),
            "{} keyframes in 1.6 s",
            answered.len()
        );
        for pair in answered.windows(2) {
            let gap = pair[1].duration_since(pair[0]);
            // Measured where they come out, a little after they were made.
            assert!(
                gap >= crate::keyframes::MIN_FORCED_INTERVAL - Duration::from_millis(20),
                "two forced keyframes {gap:?} apart"
            );
        }
    }

    #[test]
    fn odd_capture_dimensions_are_cropped_to_even() {
        // OpenH264 refuses odd sizes and a display can report one, so the
        // capture loop rounds down rather than dropping the session.
        for (raw, want) in [(1921u32, 1920u32), (1080, 1080), (1, 0), (0, 0)] {
            assert_eq!(raw & !1, want);
        }
    }

    fn guarded_settings() -> Settings {
        Settings {
            accept_policy: remu_proto::AcceptPolicy::PasswordOrPrompt,
            unattended_password: "correct horse".into(),
            ..Settings::default()
        }
    }

    #[test]
    fn a_right_password_is_refused_unread_while_its_caller_has_to_wait() {
        let settings = guarded_settings();
        let mut guard = PasswordGuard::new(Vec::new());
        let now = Instant::now();
        let from = peer_id(123_456_789);
        let nonce = auth::generate_nonce();
        let right = auth::challenge_response("correct horse", &nonce);
        let wrong = auth::challenge_response("battery staple", &nonce);

        for _ in 0..5 {
            assert!(matches!(
                check_password(&mut guard, &settings, from, &nonce, Some(&wrong), now),
                Password::Refused {
                    reason: RejectReason::BadPassword,
                    ..
                }
            ));
        }
        match check_password(&mut guard, &settings, from, &nonce, Some(&right), now) {
            Password::Refused {
                reason: RejectReason::RateLimited,
                detail,
            } => assert_eq!(detail, "Too many wrong passwords. Try again in 60 seconds."),
            other => panic!("expected a wait, got {other:?}"),
        }
        let later = now + Duration::from_secs(60);
        assert_eq!(
            check_password(&mut guard, &settings, from, &nonce, Some(&right), later),
            Password::Right
        );
        assert_eq!(guard.known(), [from]);
    }

    #[test]
    fn a_proof_decides_nothing_where_the_policy_does_not_ask_for_one() {
        let from = peer_id(123_456_789);
        let mut guard = PasswordGuard::new(Vec::new());
        let mut check = |settings: &Settings, proof: Option<&str>| {
            check_password(&mut guard, settings, from, "00", proof, Instant::now())
        };
        assert_eq!(check(&guarded_settings(), None), Password::NotOffered);
        let prompt = Settings {
            accept_policy: remu_proto::AcceptPolicy::Prompt,
            ..guarded_settings()
        };
        let always = Settings {
            accept_policy: remu_proto::AcceptPolicy::Always,
            ..guarded_settings()
        };
        for _ in 0..10 {
            assert_eq!(check(&prompt, Some("00")), Password::NotOffered);
            assert_eq!(check(&always, Some("00")), Password::NotOffered);
        }
    }

    #[test]
    fn a_borrowed_id_never_pushes_out_the_one_that_may_be_this_desks_own() {
        let own = Some(peer_id(123_456_789));
        assert!(worth_remembering(true, Some(IdStatus::Kept), own));
        assert!(worth_remembering(true, Some(IdStatus::Reassigned), own));
        assert!(!worth_remembering(true, Some(IdStatus::Temporary), own));
        assert!(
            !worth_remembering(false, None, own),
            "the key could not be read today"
        );
        assert!(worth_remembering(true, None, own), "a relay without keys");
        assert!(worth_remembering(false, None, None));
    }

    #[test]
    fn a_refusal_reads_as_a_sentence_and_keeps_what_the_host_said() {
        assert_eq!(
            refusal_text(RejectReason::PeerOffline, None),
            "That desk is not online. Check the number, and that Remu is open there."
        );
        assert_eq!(
            refusal_text(
                RejectReason::RateLimited,
                Some(too_many_passwords(Duration::from_secs(240)))
            ),
            "Too many wrong passwords. Try again in 4 minutes."
        );
        assert_eq!(
            refusal_text(RejectReason::CaptureFailed, Some("No display.".into())),
            "That computer can't share its screen yet. Someone there has to allow it. No display."
        );
        let flood = refusal_text(RejectReason::Other, Some("x".repeat(100_000)));
        assert!(flood.len() < 300, "{} bytes", flood.len());
    }
}
