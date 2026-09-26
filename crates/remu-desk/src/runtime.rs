//! The engine behind the UI: relay, session lifecycle, and the media loops.
//!
//! The views are pure and the shell only mutates state, so everything that
//! blocks, waits or talks to the world lives here. The boundary is two
//! channels: the shell sends [`Command`]s and drains [`Update`]s once a frame,
//! and neither side ever holds a lock the other needs.
//!
//! Three execution contexts, deliberately separated:
//!
//! - a **tokio runtime** owning the WebSocket and all WebRTC I/O;
//! - a **capture thread** per hosted session, because capture and H.264
//!   encoding are blocking and must never stall the reactor;
//! - a **decode thread** per controlled session, for the same reason.
//!
//! Frames move by channel and are *moved*, never shared, so no frame is ever
//! behind a mutex on the hot path.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender};
use remu_proto::{
    auth, ClientToServer, ControlMessage, DisplayInfo, HostPermissions, InputEvent, PeerId,
    RejectReason, ServerToClient, SessionDescription, SessionId, SessionStats, Settings,
    TransferError,
};
use remu_session::peer::{ConnState, IceConfig, PeerSession, Role, SessionEvent};
use remu_session::transfer::{FileReceiver, FileSender};
use remu_session::{RelayClient, RelayEvent, SessionError};
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::clipboard::{self, ClipboardError, ClipboardWorker, EchoGuard};
use crate::state::{LinkStatus, TransferFailure, TransferPhase, TransferRow};
use crate::transfers::{self, EndedStage, Inbound, OfferVerdict, TransferDone, Transfers};

/// Frames the decoder may fall behind before we start dropping.
///
/// Small on purpose: in a remote session a late frame is worthless, and the
/// only thing a deep queue buys is latency the user feels as lag.
const FRAME_QUEUE: usize = 2;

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
    SendChat(String),
    /// Controller side: text to put on the host's clipboard ahead of the paste
    /// keystroke that follows it.
    ShareClipboard(String),
    /// Files to send, from the picker or dropped on the window.
    SendFiles(Vec<PathBuf>),
    AcceptFile(Uuid),
    DeclineFile(Uuid),
    CancelTransfer(Uuid),
    SwitchDisplay(String),
    RemoteInput(InputEvent),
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
    Incoming {
        from: PeerId,
        alias: Option<String>,
        session_id: SessionId,
        authenticated: bool,
    },
    IncomingWithdrawn,
    SessionStarted {
        remote: PeerId,
        alias: Option<String>,
        controller: bool,
    },
    SessionEnded(String),
    /// A decoded frame is waiting in [`Runtime::take_frame`]. The pixels are
    /// not in the update: see [`FrameSlot`].
    FrameReady {
        width: u32,
        height: u32,
    },
    /// Controller side: what the host currently allows.
    Permissions(HostPermissions),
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
            Update::IncomingWithdrawn => write!(f, "IncomingWithdrawn"),
            Update::SessionStarted {
                remote, controller, ..
            } => {
                write!(
                    f,
                    "SessionStarted(remote={remote}, controller={controller})"
                )
            }
            Update::SessionEnded(reason) => write!(f, "SessionEnded({reason})"),
            Update::FrameReady { width, height } => write!(f, "FrameReady({width}x{height})"),
            Update::Permissions(p) => write!(f, "Permissions({p:?})"),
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
            | Update::Permissions(_) => Some(Shed::Other),
            Update::Link(_)
            | Update::MyId(_)
            | Update::Incoming { .. }
            | Update::IncomingWithdrawn
            | Update::SessionStarted { .. }
            | Update::SessionEnded(_)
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

/// Handle to the engine. Dropping it shuts everything down.
pub struct Runtime {
    commands: mpsc::UnboundedSender<Command>,
    updates: Receiver<Update>,
    shed: Arc<ShedCounts>,
    emitter: Emitter,
    frames: Arc<FrameSlot>,
    /// A file dialog is open, so another is not stacked on top of it.
    dialog_open: Arc<AtomicBool>,
    tokio: tokio::runtime::Runtime,
}

impl std::fmt::Debug for Runtime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Runtime").finish_non_exhaustive()
    }
}

impl Runtime {
    /// Starts the engine and immediately connects to the configured relay.
    pub fn start(settings: Settings, repaint: impl Fn() + Send + Sync + 'static) -> Self {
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
        tokio.spawn(drive(
            settings,
            cmd_rx,
            emitter.clone(),
            Arc::clone(&frames),
        ));

        Self {
            commands: cmd_tx,
            updates: update_rx,
            shed,
            emitter,
            frames,
            dialog_open: Arc::new(AtomicBool::new(false)),
            tokio,
        }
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
        let _ = self.commands.send(Command::Shutdown);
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
    /// Host side: told to stop when the session ends.
    capture_stop: Option<Arc<std::sync::atomic::AtomicBool>>,
    /// Controller side: encoded frames go here to be decoded off-reactor.
    decode_tx: Option<mpsc::Sender<bytes::Bytes>>,
    /// Controller side: what the host last said it allows. Starts from the
    /// protocol default until the host's announcement arrives.
    remote_permissions: HostPermissions,
    /// The last clipboard text that crossed, so it is not sent straight back.
    clipboard_guard: EchoGuard,
    /// Set once a clipboard failure has been reported, so a machine with no
    /// clipboard says so once per session rather than on every copy.
    clipboard_reported: bool,
    /// Both data channels are up.
    channels_open: bool,
    /// Host side: this session began without asking this desk's user — an
    /// unattended password, or "accept everything" — so incoming files are
    /// taken without asking either. There may be nobody there to answer.
    auto_accept_files: bool,
    transfers: Transfers,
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
            capture_stop: None,
            decode_tx: None,
            remote_permissions: HostPermissions::default(),
            clipboard_guard: EchoGuard::default(),
            clipboard_reported: false,
            channels_open: false,
            auto_accept_files: false,
            transfers: Transfers::new(),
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

/// An offer waiting on a human.
struct Pending {
    from: PeerId,
    alias: Option<String>,
    session_id: SessionId,
    sdp: SessionDescription,
}

async fn drive(
    mut settings: Settings,
    mut commands: mpsc::UnboundedReceiver<Command>,
    ui: Emitter,
    frames: Arc<FrameSlot>,
) {
    let mut relay = connect_relay(&settings, &ui);
    let mut relay_events = relay.events();
    // A relay reconnect asked for while a session was up, done once it ends.
    let mut relay_reconnect_pending = false;
    // The app's one clipboard owner; see `ClipboardWorker` for why it outlives
    // every session.
    let clipboard = ClipboardWorker::spawn();
    // Host side: clipboard reads made after an injected copy, tagged with the
    // session they belong to, so one that finishes after its session ended is
    // never sent to the next one.
    let (copied_tx, mut copied_rx) =
        mpsc::unbounded_channel::<(SessionId, Result<Option<String>, ClipboardError>)>();
    // Transfer tasks report here when their bytes are done moving.
    let (transfer_tx, mut transfer_rx) = mpsc::unbounded_channel::<TransferDone>();

    // Per-session channel, recreated for each session.
    let (mut session_tx, mut session_rx) = mpsc::channel::<SessionEvent>(64);
    let mut active: Option<Active> = None;
    let mut pending: Option<Pending> = None;
    // Nonce this host issued for an attempt in flight, single use.
    let mut issued_nonce: Option<(SessionId, String)> = None;
    // Password the controller supplied, held until the challenge arrives.
    let mut outgoing_password: Option<(SessionId, PeerId, String)> = None;

    loop {
        if relay_reconnect_pending && active.is_none() && pending.is_none() {
            relay_reconnect_pending = false;
            relay.shutdown();
            relay = connect_relay(&settings, &ui);
            relay_events = relay.events();
        }

        tokio::select! {
            Some(command) = commands.recv() => {
                match command {
                    Command::Shutdown => {
                        if let Some(a) = active.take() {
                            stop_session(&a).await;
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
                            relay.shutdown();
                            relay = connect_relay(&settings, &ui);
                            relay_events = relay.events();
                        }
                    }
                    Command::ApplySettings(next) => {
                        let relay_changed = relay_identity_changed(&settings, &next);
                        let permissions_changed =
                            settings.host_permissions() != next.host_permissions();
                        settings = *next;
                        if relay_changed {
                            if active.is_some() || pending.is_some() {
                                relay_reconnect_pending = true;
                                ui.toast(false, "The new relay settings apply when this session ends");
                            } else {
                                relay.shutdown();
                                relay = connect_relay(&settings, &ui);
                                relay_events = relay.events();
                            }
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
                    }
                    Command::Connect { peer, password } => {
                        if active.is_some() {
                            ui.toast(true, "Already in a session");
                            continue;
                        }
                        let session_id = SessionId::random();
                        outgoing_password = Some((session_id, peer, password));
                        relay.send(ClientToServer::Connect { to: peer, session_id });
                        ui.send(Update::Link(LinkStatus::Calling));
                    }
                    Command::AcceptIncoming => {
                        if let Some(p) = pending.take() {
                            match begin_host(&p, &settings, &session_tx, &relay, &ui).await {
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
                                        detail: Some(err.clone()),
                                    });
                                    ui.toast(true, err);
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
                            relay.send(ClientToServer::Bye { to: a.remote, session_id: a.session_id });
                            stop_session(&a).await;
                            ui.send(Update::SessionEnded("ended".into()));
                            ui.send(Update::Link(LinkStatus::Ready));
                        }
                    }
                    Command::RemoteInput(event) => {
                        if let Some(a) = active.as_ref().filter(|a| a.controller) {
                            let _ = a.peer.send_control(&ControlMessage::Input { event }).await;
                        }
                    }
                    Command::SendChat(text) => {
                        if let Some(a) = active.as_ref() {
                            let at = now_ms();
                            let _ = a.peer.send_control(&ControlMessage::Chat { text, at }).await;
                        }
                    }
                    Command::ShareClipboard(text) => {
                        if let Some(a) = active.as_mut().filter(|a| a.controller) {
                            share_clipboard(a, &settings, text, &ui).await;
                        }
                    }
                    Command::SwitchDisplay(source_id) => {
                        if let Some(a) = active.as_ref().filter(|a| a.controller) {
                            let _ = a.peer
                                .send_control(&ControlMessage::SwitchDisplay { source_id })
                                .await;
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
                            cancel_transfer(a, id, &ui).await;
                        }
                    }
                }
            }

            Some(event) = async { match relay_events.as_mut() { Some(rx) => rx.recv().await, None => None } } => {
                match event {
                    RelayEvent::Connected => ui.send(Update::Link(LinkStatus::Connecting)),
                    RelayEvent::Welcome { peer_id } => {
                        ui.send(Update::MyId(peer_id));
                        ui.send(Update::Link(LinkStatus::Ready));
                    }
                    RelayEvent::Disconnected { reason } => {
                        ui.send(Update::Link(LinkStatus::Failed(reason)));
                    }
                    RelayEvent::Error { message } => ui.toast(true, message),
                    RelayEvent::Message(msg) => {
                        handle_relay_message(
                            msg, &settings, &relay, &ui, &frames, &session_tx,
                            &mut active, &mut pending, &mut issued_nonce, &mut outgoing_password,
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
                            ui.toast(true, "The peer connection failed — a TURN relay may be needed");
                        }
                        // New, Connecting, Disconnected and Closed are all
                        // normal points in the handshake; `Closed` below is the
                        // terminal event the UI actually reacts to.
                        _ => {}
                    },
                    SessionEvent::ChannelsOpen => {
                        if let Some(a) = active.as_mut() {
                            a.channels_open = true;
                            ui.send(Update::ChannelsOpen);
                            on_channels_open(a, &settings, &ui).await;
                        }
                    }
                    SessionEvent::Control(msg) => match active.as_mut() {
                        Some(a) if is_file_message(&msg) => {
                            on_file_control(msg, &settings, a, &ui, &transfer_tx).await;
                        }
                        other => {
                            handle_control(msg, &settings, other, &ui, &clipboard, &copied_tx).await;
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
                        match active.as_ref().and_then(|a| a.transfers.inbox(transfer_id)) {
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
                            stop_session(&a).await;
                        }
                        ui.send(Update::SessionEnded(reason));
                        ui.send(Update::Link(LinkStatus::Ready));
                        // A fresh channel, so a late event from the old session
                        // cannot be mistaken for the next one's.
                        (session_tx, session_rx) = mpsc::channel(64);
                    }
                }
            }

            Some(done) = transfer_rx.recv() => {
                // A task from a session that has since ended finds its id on
                // no session's books, and changes nothing.
                if let Some(a) = active.as_mut() {
                    finish_transfer(a, done, &ui).await;
                }
            }

            Some((session_id, read)) = copied_rx.recv() => {
                if let Some(a) = active.as_mut().filter(|a| a.session_id == session_id && !a.controller) {
                    send_copied_text(a, &settings, read, &ui).await;
                }
            }

            else => return,
        }
    }
}

/// Controller side: sends the text about to be pasted on the host.
async fn share_clipboard(active: &mut Active, settings: &Settings, text: String, ui: &Emitter) {
    // Both ends have to agree: this desk's own setting, and what the host said
    // it allows. The host enforces its side regardless.
    if !settings.allow_clipboard || !active.remote_permissions.clipboard {
        return;
    }
    if !active.clipboard_guard.worth_sending(&text) {
        return;
    }
    if !clipboard::fits_control_channel(&text) {
        ui.toast(
            true,
            format!(
                "That clipboard text is too large to paste remotely ({}); up to about {} is shared",
                crate::widgets::format_bytes(text.len() as u64),
                crate::widgets::format_bytes(remu_proto::MAX_CONTROL_MESSAGE_BYTES as u64),
            ),
        );
        return;
    }
    match active
        .peer
        .send_control(&ControlMessage::Clipboard { text: text.clone() })
        .await
    {
        Ok(()) => active.clipboard_guard.synced(&text),
        Err(err) => tracing::debug!(%err, "could not send clipboard text"),
    }
}

/// Host side: sends what an injected copy put on this machine's clipboard.
async fn send_copied_text(
    active: &mut Active,
    settings: &Settings,
    read: Result<Option<String>, ClipboardError>,
    ui: &Emitter,
) {
    if !settings.allow_clipboard {
        return;
    }
    let text = match read {
        Ok(Some(text)) => text,
        // Nothing textual was copied — an image, a file, or a Ctrl+C that was
        // a terminal's interrupt rather than a copy.
        Ok(None) => return,
        Err(err) => {
            active.clipboard_failed(ui, &err);
            return;
        }
    };
    if !active.clipboard_guard.worth_sending(&text) {
        return;
    }
    if !clipboard::fits_control_channel(&text) {
        ui.toast(
            true,
            format!(
                "The text just copied is too large to share with the other desk ({})",
                crate::widgets::format_bytes(text.len() as u64)
            ),
        );
        return;
    }
    match active
        .peer
        .send_control(&ControlMessage::Clipboard { text: text.clone() })
        .await
    {
        Ok(()) => active.clipboard_guard.synced(&text),
        Err(err) => tracing::debug!(%err, "could not send clipboard text"),
    }
}

fn connect_relay(settings: &Settings, ui: &Emitter) -> RelayClient {
    ui.send(Update::Link(LinkStatus::Connecting));
    RelayClient::connect(
        &settings.relay_url,
        Some(settings.alias.clone()).filter(|a| !a.trim().is_empty()),
        Some(settings.relay_token.clone()).filter(|t| !t.is_empty()),
    )
}

#[allow(clippy::too_many_arguments)]
async fn handle_relay_message(
    msg: ServerToClient,
    settings: &Settings,
    relay: &RelayClient,
    ui: &Emitter,
    frames: &Arc<FrameSlot>,
    session_tx: &mpsc::Sender<SessionEvent>,
    active: &mut Option<Active>,
    pending: &mut Option<Pending>,
    issued_nonce: &mut Option<(SessionId, String)>,
    outgoing_password: &mut Option<(SessionId, PeerId, String)>,
) {
    match msg {
        // --- host side ---
        ServerToClient::Connect {
            from, session_id, ..
        } => {
            if active.is_some() || pending.is_some() {
                relay.send(ClientToServer::Reject {
                    to: from,
                    session_id,
                    reason: RejectReason::Busy,
                    detail: None,
                });
                return;
            }
            let nonce = auth::generate_nonce();
            *issued_nonce = Some((session_id, nonce.clone()));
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
            // The nonce is single use: taking it here means a replayed offer
            // carrying the same proof finds nothing to check against.
            let nonce = match issued_nonce.take() {
                Some((id, nonce)) if id == session_id => nonce,
                _ => {
                    relay.send(ClientToServer::Reject {
                        to: from,
                        session_id,
                        reason: RejectReason::Other,
                        detail: Some("no challenge is outstanding".into()),
                    });
                    return;
                }
            };

            let authenticated = settings.unattended_enabled()
                && proof
                    .as_deref()
                    .is_some_and(|p| auth::verify(&settings.unattended_password, &nonce, p));

            let auto =
                authenticated || matches!(settings.accept_policy, remu_proto::AcceptPolicy::Always);

            let waiting = Pending {
                from,
                alias: from_alias.clone(),
                session_id,
                sdp,
            };
            if auto {
                match begin_host(&waiting, settings, session_tx, relay, ui).await {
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
                            detail: Some(err.clone()),
                        });
                        ui.toast(true, err);
                    }
                }
            } else {
                ui.send(Update::Incoming {
                    from,
                    alias: from_alias,
                    session_id,
                    authenticated,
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
            if needs_password && password.is_empty() {
                ui.toast(true, "That desk requires an unattended access password");
                ui.send(Update::Link(LinkStatus::Ready));
                return;
            }
            let proof = needs_password.then(|| auth::challenge_response(&password, &nonce));

            match start_controller(session_id, from, settings, session_tx).await {
                Ok((peer_session, offer)) => {
                    relay.send(ClientToServer::Offer {
                        to: from,
                        session_id,
                        sdp: offer,
                        auth: proof,
                    });
                    ui.send(Update::Link(LinkStatus::Negotiating));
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
                    session.decode_tx = Some(spawn_decoder(ui.clone(), Arc::clone(frames)));
                    *active = Some(session);
                }
                Err(err) => {
                    ui.toast(true, format!("Could not start the session: {err}"));
                    ui.send(Update::Link(LinkStatus::Ready));
                }
            }
        }
        ServerToClient::Answer {
            sdp, session_id, ..
        } => {
            if let Some(a) = active.as_ref().filter(|a| a.session_id == session_id) {
                if let Err(err) = a.peer.accept_answer(sdp).await {
                    ui.toast(true, format!("Bad answer from the peer: {err}"));
                }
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
        ServerToClient::Reject { reason, detail, .. } => {
            *outgoing_password = None;
            if let Some(a) = active.take() {
                stop_session(&a).await;
            }
            let text = match detail {
                Some(d) => format!("{reason:?}: {d}"),
                None => format!("{reason:?}"),
            };
            ui.toast(true, format!("Connection refused — {text}"));
            ui.send(Update::SessionEnded(text));
            ui.send(Update::Link(LinkStatus::Ready));
        }
        ServerToClient::Bye { session_id, .. } => {
            if pending.as_ref().is_some_and(|p| p.session_id == session_id) {
                *pending = None;
                ui.send(Update::IncomingWithdrawn);
            }
            if let Some(a) = active.take().filter(|a| a.session_id == session_id) {
                stop_session(&a).await;
                ui.send(Update::SessionEnded("the peer hung up".into()));
            }
            ui.send(Update::Link(LinkStatus::Ready));
        }
        ServerToClient::Error { message, .. } => ui.toast(true, message),
        ServerToClient::Welcome { .. }
        | ServerToClient::LookupResult { .. }
        | ServerToClient::Pong => {}
    }
}

/// Builds the controller's peer connection and its offer.
async fn start_controller(
    session_id: SessionId,
    remote: PeerId,
    settings: &Settings,
    events: &mpsc::Sender<SessionEvent>,
) -> Result<(Arc<PeerSession>, SessionDescription), String> {
    let peer = PeerSession::new(
        session_id,
        Role::Controller,
        remote,
        ice_config(settings),
        events.clone(),
    )
    .await
    .map_err(|e| e.to_string())?;
    let peer = Arc::new(peer);
    let offer = peer.create_offer().await.map_err(|e| e.to_string())?;
    Ok((peer, offer))
}

/// Accepts an offer, starts capturing, and answers.
async fn begin_host(
    waiting: &Pending,
    settings: &Settings,
    events: &mpsc::Sender<SessionEvent>,
    relay: &RelayClient,
    ui: &Emitter,
) -> Result<Active, String> {
    let display = remu_capture::list_displays()
        .map_err(|e| e.to_string())?
        .into_iter()
        .find(|d| d.primary)
        .or_else(|| remu_capture::list_displays().ok()?.into_iter().next())
        .ok_or_else(|| "no capturable display".to_string())?;

    let peer = Arc::new(
        PeerSession::new(
            waiting.session_id,
            Role::Host,
            waiting.from,
            ice_config(settings),
            events.clone(),
        )
        .await
        .map_err(|e| e.to_string())?,
    );

    let answer = peer
        .accept_offer(waiting.sdp.clone())
        .await
        .map_err(|e| e.to_string())?;
    relay.send(ClientToServer::Answer {
        to: waiting.from,
        session_id: waiting.session_id,
        sdp: answer,
    });

    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    spawn_capture(
        display.id.clone(),
        settings.quality,
        Arc::clone(&peer),
        Arc::clone(&stop),
        ui.clone(),
    );

    let mut active = Active::new(peer, waiting.from, waiting.session_id, false);
    active.capture_stop = Some(stop);
    Ok(active)
}

fn ice_config(settings: &Settings) -> IceConfig {
    IceConfig {
        turn: settings.turn.is_configured().then(|| settings.turn.clone()),
        ..IceConfig::default()
    }
}

/// Decode → RGBA → UI, on its own thread.
///
/// Decoding a 4K frame costs milliseconds; doing it on the reactor would stall
/// every other socket the runtime owns. Dropping the returned sender ends the
/// thread, which is how a finished session cleans it up.
fn spawn_decoder(ui: Emitter, frames: Arc<FrameSlot>) -> mpsc::Sender<bytes::Bytes> {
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
                        let (width, height) = (frame.width, frame.height);
                        frames.put(DecodedFrame {
                            width,
                            height,
                            rgba: frame.rgba,
                        });
                        ui.send(Update::FrameReady { width, height });
                    }
                    Err(err) => tracing::debug!(%err, "decode failed; skipping a frame"),
                }
            }
        })
        .expect("spawning the decode thread");
    tx
}

/// Capture → encode → send, on its own thread.
fn spawn_capture(
    display_id: String,
    quality: remu_proto::Quality,
    peer: Arc<PeerSession>,
    stop: Arc<std::sync::atomic::AtomicBool>,
    ui: Emitter,
) {
    use std::sync::atomic::Ordering;

    let (frames_tx, mut frames_rx) = mpsc::channel::<(Vec<u8>, Duration)>(FRAME_QUEUE);

    // The writer half stays on the reactor: write_video is async.
    tokio::spawn(async move {
        while let Some((sample, duration)) = frames_rx.recv().await {
            if let Err(err) = peer.write_video(&sample, duration).await {
                tracing::debug!(%err, "video write failed; ending the capture loop");
                break;
            }
        }
    });

    std::thread::Builder::new()
        .name("remu-capture".into())
        .spawn(move || {
            let (bitrate, fps) = quality.targets();
            let opts = remu_capture::CaptureOptions {
                max_fps: fps,
                show_cursor: true,
            };
            let mut capturer = match remu_capture::open(&display_id, opts) {
                Ok(c) => c,
                Err(err) => {
                    ui.toast(true, format!("Screen capture failed: {err}"));
                    return;
                }
            };

            let mut encoder: Option<Box<dyn remu_codec::VideoEncoder>> = None;
            let frame_budget = Duration::from_secs_f64(1.0 / f64::from(fps.max(1)));
            let started = Instant::now();

            while !stop.load(Ordering::Relaxed) {
                let frame = match capturer.next_frame(frame_budget) {
                    Ok(Some(frame)) => frame,
                    // An idle screen produces nothing; that is not an error.
                    Ok(None) => continue,
                    Err(err) => {
                        tracing::debug!(%err, "capture ended");
                        break;
                    }
                };

                // Odd dimensions are rejected by the encoder, and a display can
                // report one; crop rather than fail the session.
                let width = frame.width & !1;
                let height = frame.height & !1;
                if width == 0 || height == 0 {
                    continue;
                }

                let needs_new = encoder
                    .as_ref()
                    .is_none_or(|e| e.config().width != width || e.config().height != height);
                if needs_new {
                    match remu_codec::encoder(remu_codec::EncoderConfig {
                        width,
                        height,
                        bitrate_kbps: bitrate,
                        max_fps: fps,
                    }) {
                        Ok(e) => encoder = Some(e),
                        Err(err) => {
                            ui.toast(true, format!("Encoder failed: {err}"));
                            return;
                        }
                    }
                }

                let Some(enc) = encoder.as_mut() else {
                    continue;
                };
                let timestamp_us = started.elapsed().as_micros() as u64;
                match enc.encode(
                    &frame.data,
                    width,
                    height,
                    frame.stride,
                    timestamp_us,
                    false,
                ) {
                    // `None` is the encoder dropping a frame to hold the
                    // bitrate; the previous picture stands.
                    Ok(None) => {}
                    Ok(Some(encoded)) => {
                        if frames_tx
                            .blocking_send((encoded.data, frame_budget))
                            .is_err()
                        {
                            break;
                        }
                    }
                    Err(err) => tracing::debug!(%err, "encode failed; skipping a frame"),
                }
            }
            capturer.stop();
        })
        .expect("spawning the capture thread");
}

/// Announces what this host allows and which displays it has.
async fn on_channels_open(active: &Active, settings: &Settings, ui: &Emitter) {
    if active.controller {
        return;
    }
    let _ = active
        .peer
        .send_control(&ControlMessage::Permissions(settings.host_permissions()))
        .await;

    if let Ok(displays) = remu_capture::list_displays() {
        let infos: Vec<DisplayInfo> = displays.iter().map(remu_capture::to_display_info).collect();
        let active_id = infos
            .iter()
            .find(|d| d.primary)
            .or_else(|| infos.first())
            .map(|d| d.id.clone())
            .unwrap_or_default();
        let _ = active
            .peer
            .send_control(&ControlMessage::DisplayList {
                displays: infos,
                active: active_id,
            })
            .await;
    }
    ui.toast(false, "Session connected");
}

/// Applies a control message from the peer.
async fn handle_control(
    msg: ControlMessage,
    settings: &Settings,
    active: Option<&mut Active>,
    ui: &Emitter,
    clipboard: &ClipboardWorker,
    copied: &mpsc::UnboundedSender<(SessionId, Result<Option<String>, ClipboardError>)>,
) {
    let Some(active) = active else { return };
    match msg {
        ControlMessage::Input { event } => {
            // Only a host injects, and only when the user allows it. The event
            // is sanitized inside the injector as well: it is peer-supplied.
            if active.controller || !settings.allow_input {
                return;
            }
            let copy = clipboard::is_copy_shortcut(&event);
            inject(event);
            // The copy has only just been injected; the application it went to
            // updates the clipboard a moment later, so the read waits for it
            // off the event loop and comes back through `copied`.
            if copy && settings.allow_clipboard {
                let (clipboard, copied, session_id) =
                    (clipboard.clone(), copied.clone(), active.session_id);
                tokio::spawn(async move {
                    tokio::time::sleep(clipboard::READ_AFTER_COPY).await;
                    let _ = copied.send((session_id, clipboard.read().await));
                });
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
            match clipboard.set(text.clone(), clipboard::SET_TIMEOUT).await {
                Ok(()) => {
                    active.clipboard_guard.synced(&text);
                    if active.controller {
                        ui.toast(false, "Copied from the other desk");
                    }
                }
                Err(err) => active.clipboard_failed(ui, &err),
            }
        }
        ControlMessage::Chat { text, at } => ui.send(Update::Chat { text, at }),
        ControlMessage::DisplayList { displays, active } => {
            ui.send(Update::Displays { displays, active })
        }
        ControlMessage::Stats(stats) => ui.send(Update::Stats(stats)),
        // Only a controller is told what the host allows; a host that received
        // one would be taking orders about its own permissions from the peer.
        ControlMessage::Permissions(permissions) if active.controller => {
            active.remote_permissions = permissions;
            ui.send(Update::Permissions(permissions))
        }
        ControlMessage::Permissions(_) => {}
        ControlMessage::CursorPos { .. } | ControlMessage::SwitchDisplay { .. } => {}
        // Routed to `on_file_control` before this is reached.
        ControlMessage::FileMeta { .. }
        | ControlMessage::FileAccept { .. }
        | ControlMessage::FileRefuse { .. }
        | ControlMessage::FileEnd { .. }
        | ControlMessage::FileCancel { .. } => {}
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
            "The session is still connecting — try again in a moment",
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
                Ok(path) => TransferPhase::Saved(path),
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

/// Injects one event on the shared injector.
///
/// Held in a thread-local rather than rebuilt per event: constructing an
/// `Enigo` opens a connection to the window server, which at input rates would
/// dominate the cost of the injection itself.
fn inject(event: InputEvent) {
    use std::cell::RefCell;
    thread_local! {
        static INJECTOR: RefCell<Option<remu_input::InputInjector>> = const { RefCell::new(None) };
    }
    INJECTOR.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.is_none() {
            match remu_input::InputInjector::new() {
                Ok(i) => *slot = Some(i),
                Err(err) => {
                    tracing::warn!(%err, "cannot inject input");
                    return;
                }
            }
        }
        let Some(injector) = slot.as_mut() else {
            return;
        };
        let geometry = match remu_input::primary_geometry() {
            Ok(g) => g,
            Err(err) => {
                tracing::debug!(%err, "no screen geometry; dropping input");
                return;
            }
        };
        if let Err(err) = injector.inject(&event, geometry) {
            tracing::debug!(%err, "input injection failed");
        }
    });
}

async fn stop_session(active: &Active) {
    if let Some(stop) = active.capture_stop.as_ref() {
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    // Outgoing streams stop on their tokens; incoming writers stop when their
    // inboxes are dropped with the session, and remove their partial files.
    active.transfers.shutdown();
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
    active.peer.close().await;
}

/// Whether a settings change touches what this desk registers with the relay.
///
/// Only these three: everything else in [`Settings`] is read live by the
/// engine and needs no reconnect, and a reconnect is not free — it hands out a
/// fresh desk ID and, under a session, ends it.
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

    #[test]
    fn ice_config_carries_turn_only_when_one_is_configured() {
        let mut settings = Settings::default();
        assert!(ice_config(&settings).turn.is_none());
        assert!(
            !ice_config(&settings).stun.is_empty(),
            "STUN must always be present or nothing traverses NAT"
        );

        settings.turn.url = "turn:turn.example.com:3478".into();
        assert!(ice_config(&settings).turn.is_some());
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
        emitter.send(Update::SessionEnded("the peer hung up".into()));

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

    #[test]
    fn odd_capture_dimensions_are_cropped_to_even() {
        // OpenH264 refuses odd sizes and a display can report one, so the
        // capture loop rounds down rather than dropping the session.
        for (raw, want) in [(1921u32, 1920u32), (1080, 1080), (1, 0), (0, 0)] {
            assert_eq!(raw & !1, want);
        }
    }
}
