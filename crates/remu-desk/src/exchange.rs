//! Sharing the clipboard during a session, both ways: text, pictures, files.
//!
//! **From here to the other desk.** What the controller's user copied has to be
//! on the host's clipboard before they paste there, whether with the shortcut
//! or with a menu of the host's own. So it crosses when the window with the
//! other desk in it gets the keyboard, and again when the clipboard changes
//! while it has it. Files do not: a gigabyte should not move because a window
//! was clicked. They cross when the user presses paste.
//!
//! **From there to here.** The host notices that its clipboard changed right
//! after the controller pressed or clicked something, which is a copy made
//! from here, and sends that. What is copied on the host while nobody is
//! controlling it stays there.
//!
//! Short text is one message. Everything else is offered, asked for and sent
//! on the bulk channel, beside any file transfer and out of the way of the
//! picture and the keyboard.
//!
//! **A paste waits for what it pastes.** The shortcut is held here until the
//! host says it has the contents, and what is typed right after it waits too,
//! for [`HOLD`]: "paste, Enter" has to arrive in that order. Something larger
//! takes longer than that, and then the keyboard is let go: if the user has
//! typed or clicked since, the paste is not pressed for them somewhere they no
//! longer mean, and they are told it is ready instead.
//!
//! This module only decides. It is told what happened and answers with what to
//! [`Do`], so every order things can happen in can be tried without a
//! clipboard, a network or a second computer.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use remu_proto::clipboard::MAX_CLIPBOARD_ITEMS;
use remu_proto::{ClipboardKind, ClipboardOffer, ClipboardRefusal, ControlMessage, InputEvent};
use remu_session::transfer::CancelToken;
use remu_session::{Bundle, BundleError};
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::clipboard::{self, ClipboardError, Content, Found, Look, Mark, Picture};
use crate::state::{Shared, TransferFailure, TransferPhase, TransferRow};
use crate::transfers::{self, Inbound};
use crate::widgets::format_bytes;

/// How often a desk asks whether its clipboard changed. It does not look at it.
pub const WATCH: Duration = Duration::from_millis(400);

/// How long after a key or a click from the controller a change of the host's
/// clipboard is taken for its doing.
const DOING: Duration = Duration::from_secs(3);

/// How long what is typed after a paste waits for it.
pub const HOLD: Duration = Duration::from_secs(1);

/// How long contents may make no progress before a paste gives up on them.
const STALLED: Duration = Duration::from_secs(30);

/// Files copied on the host come over by themselves up to this many bytes. Over
/// it the user is asked, because copying there may well be meant for there.
pub const FETCHED_UNASKED: u64 = 32 * 1024 * 1024;

/// Offers taken from the other desk in a minute. Nobody copies this often.
const OFFERS_A_MINUTE: u32 = 60;

/// Input events held back behind a paste. Past this they go on ahead.
const MAX_HELD: usize = 256;

/// Why the clipboard is being looked at.
#[derive(Debug, Clone, PartialEq)]
pub enum Why {
    /// It may have changed, and the other desk should have it if so.
    MayHaveChanged,
    /// The controller has just pressed the copy shortcut here.
    Copied,
    /// "Send my clipboard".
    Menu,
    /// The paste shortcut, meant for the host.
    Paste,
}

/// What a look found, ready to be sent.
#[derive(Debug)]
pub enum Ready {
    /// Text or a picture.
    Plain(Found),
    /// Files, listed and measured.
    Files(Result<Arc<Bundle>, BundleError>, Mark),
    /// Files, which nobody has asked for yet.
    FilesUnlisted,
    Nothing,
    WouldAsk,
    Failed(ClipboardError),
}

/// Looks at the clipboard and lists the files if there are any. Blocks for as
/// long as the disk takes, on a thread meant for that.
pub async fn look(
    clipboard: &clipboard::ClipboardWorker,
    why: &Why,
    given: Option<String>,
    controller: bool,
) -> Ready {
    let asked = *why != Why::MayHaveChanged;
    match clipboard.look(asked, given).await {
        Err(err) => Ready::Failed(err),
        Ok(Look::Nothing) => Ready::Nothing,
        Ok(Look::WouldAsk) => Ready::WouldAsk,
        Ok(Look::Found(Found {
            content: Content::Files(paths),
            mark,
        })) => {
            if controller && *why == Why::MayHaveChanged {
                return Ready::FilesUnlisted;
            }
            let listed = tokio::task::spawn_blocking(move || Bundle::gather(&paths)).await;
            Ready::Files(
                listed.unwrap_or(Err(BundleError::Empty)).map(Arc::new),
                mark,
            )
        }
        Ok(Look::Found(found)) => Ready::Plain(found),
    }
}

/// What one side of a session lets the clipboard do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Allowed {
    pub clipboard: bool,
    pub files: bool,
}

/// Both sides', as they are now. The host is never told what the controller
/// allows, and assumes it allows everything until it is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rules {
    pub here: Allowed,
    pub there: Allowed,
}

impl Rules {
    fn clipboard(self) -> bool {
        self.here.clipboard && self.there.clipboard
    }

    /// Whether contents of this kind may leave this desk.
    ///
    /// Files switched off here keep a host's files on it. What its own user
    /// sends when controlling another desk is up to them.
    fn sends(self, kind: ClipboardKind, controller: bool) -> bool {
        let files = self.there.files && (controller || self.here.files);
        self.clipboard() && (kind != ClipboardKind::Files || files)
    }

    /// Whether contents of this kind may come onto this desk. What the other
    /// one lets out is its own business: it offered.
    fn takes(self, kind: ClipboardKind) -> bool {
        self.here.clipboard && (kind != ClipboardKind::Files || self.here.files)
    }
}

/// Bytes to send, held or on the disk.
#[derive(Debug, Clone)]
pub enum Payload {
    Bytes(Arc<[u8]>),
    Files(Arc<Bundle>),
}

/// How far a stream has got, shared with the task that moves it.
#[derive(Debug, Clone, Default)]
pub struct Moved(Arc<AtomicU64>);

impl Moved {
    pub fn set(&self, bytes: u64) {
        self.0.store(bytes, Ordering::Relaxed);
    }

    fn get(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }
}

/// Something for the engine to do, in order.
#[derive(Debug)]
pub enum Do {
    Send(ControlMessage),
    /// Input for the host, which was held back.
    Type(Vec<InputEvent>),
    Look(Why, Option<String>),
    /// Send this under the id, and report with [`Exchange::streamed`].
    Stream {
        id: Uuid,
        payload: Payload,
        cancel: CancelToken,
        moved: Moved,
        /// Files show their progress.
        row: Option<TransferRow>,
    },
    /// Get ready to receive it, call [`Exchange::receiving`], and only then
    /// ask for it.
    Receive(ClipboardOffer),
    /// Tell the task that takes the bytes that the last one has been sent.
    End {
        inbox: mpsc::Sender<Inbound>,
        sha256: String,
    },
    /// Put it on the clipboard here, and report with [`Exchange::placed`].
    Put {
        id: Uuid,
        content: Content,
    },
    /// Remove the files that came under this id from the disk.
    Discard(Uuid),
    Tell(Note),
}

/// Something for the user of this desk.
#[derive(Debug, Clone, PartialEq)]
pub enum Note {
    /// This crossed last, and which way.
    Crossed {
        shared: Shared,
        sent: bool,
    },
    /// Files copied on the other desk that nobody has asked for yet, or `None`
    /// once there are none.
    Waiting(Option<Shared>),
    /// Whether macOS would ask before Remu could look at the clipboard here,
    /// so that copies cross only with the paste shortcut.
    Asks(bool),
    Row(TransferRow),
    Toast {
        error: bool,
        text: String,
    },
}

/// What came of receiving something.
#[derive(Debug)]
pub enum Received {
    Text(String),
    Picture(Picture),
    Files(Vec<PathBuf>),
    /// In words for the user.
    Failed(String),
}

/// Contents of the clipboard here that were offered to the other desk.
#[derive(Debug)]
struct Mine {
    id: Uuid,
    mark: Mark,
    shared: Shared,
    payload: Payload,
    cancel: CancelToken,
    moved: Moved,
    streaming: bool,
    /// Bytes moved when last looked at, and when that was another number.
    seen: (u64, Instant),
}

/// Contents of the other desk's clipboard.
#[derive(Debug)]
struct Theirs {
    offer: ClipboardOffer,
    shared: Shared,
    /// Where its bytes go once it has been asked for. Dropping it stops the
    /// task and removes what had arrived.
    inbox: Option<mpsc::Sender<Inbound>>,
}

/// The paste shortcut, not yet pressed on the host.
#[derive(Debug)]
struct Paste {
    keys: Vec<InputEvent>,
    /// The offer it waits for, once it is known to need one.
    offer: Option<Uuid>,
    /// Until when what is typed waits behind it.
    until: Instant,
    /// Input held back, oldest first.
    held: Vec<InputEvent>,
    /// The user has gone on to something else.
    moved_on: bool,
}

/// The clipboard side of one session.
#[derive(Debug)]
pub struct Exchange {
    controller: bool,
    /// The other desk's name, for sentences.
    remote: String,
    /// The other desk understands offers.
    offers: bool,
    /// The window with the other desk in it has the keyboard.
    focused: bool,
    /// What is on the clipboard here that the other desk has as well.
    common: Option<Mark>,
    /// The last count of changes acted on.
    seen: Option<u64>,
    /// The count when the session began. What was copied before that is not
    /// the controller's to have.
    before: Option<u64>,
    /// When the controller last pressed or clicked something here.
    pressed: Option<Instant>,
    /// The person at the host is using it, and the controller waits.
    person: bool,
    /// A question to the clipboard's thread is out.
    watching: bool,
    asks: bool,
    /// Why what is on the clipboard here cannot be shared, once that was said.
    said: Option<ClipboardError>,
    mine: Option<Mine>,
    theirs: Option<Theirs>,
    paste: Option<Paste>,
    /// "Send my clipboard" is waiting for this offer to arrive.
    menu: Option<Uuid>,
    offers_since: (Option<Instant>, u32),
}

impl Exchange {
    pub fn new(controller: bool, remote: String) -> Self {
        Self {
            controller,
            remote,
            offers: false,
            focused: false,
            common: None,
            seen: None,
            before: None,
            pressed: None,
            person: false,
            watching: false,
            asks: false,
            said: None,
            mine: None,
            theirs: None,
            paste: None,
            menu: None,
            offers_since: (None, 0),
        }
    }

    pub fn is_controller(&self) -> bool {
        self.controller
    }

    /// Whether input goes straight through, with no paste to wait behind.
    pub fn is_clear(&self) -> bool {
        self.paste.is_none()
    }

    /// The other desk said whether it understands offers.
    pub fn peer_takes_offers(&mut self, offers: bool) {
        self.offers = offers;
    }

    /// Whether the clipboard's count of changes should be asked for now. True
    /// at most until [`watched`](Self::watched) brings the answer.
    pub fn wants_watching(&mut self, rules: Rules) -> bool {
        let of_interest = self.focused || !self.controller;
        if self.watching || !of_interest || !rules.clipboard() {
            return false;
        }
        self.watching = true;
        true
    }

    /// The count of changes, or `None` where there is none.
    pub fn watched(&mut self, change: Option<u64>, now: Instant) -> Vec<Do> {
        self.watching = false;
        if change.is_none() || change == self.seen {
            return Vec::new();
        }
        self.seen = change;
        if self.before.is_none() {
            self.before = change;
        }
        let ours = self
            .pressed
            .is_some_and(|at| now.saturating_duration_since(at) <= DOING)
            && self.before != change;
        if self.controller || ours {
            vec![Do::Look(Why::MayHaveChanged, None)]
        } else {
            Vec::new()
        }
    }

    /// The other desk's window got the keyboard, or lost it.
    pub fn focus(&mut self, focused: bool, rules: Rules) -> Vec<Do> {
        let gained = focused && !self.focused;
        self.focused = focused;
        if gained {
            self.share(rules)
        } else {
            Vec::new()
        }
    }

    /// Looks whether there is something new for the host, if its window has
    /// the keyboard. Also when what is allowed has changed.
    pub fn share(&mut self, rules: Rules) -> Vec<Do> {
        if self.controller && self.focused && rules.clipboard() {
            vec![Do::Look(Why::MayHaveChanged, None)]
        } else {
            Vec::new()
        }
    }

    /// "Send my clipboard".
    pub fn send_mine(&mut self, rules: Rules) -> Vec<Do> {
        if !rules.clipboard() {
            return Vec::new();
        }
        vec![Do::Look(Why::Menu, None)]
    }

    /// The person at the host is using it, or has stopped, as either desk knows
    /// it.
    ///
    /// On the host, what is copied from here on is theirs and not the
    /// controller's to have. On the controller's side, a paste that is still
    /// waiting for its contents will not be pressed: they may have moved on to
    /// another window by the time it could be.
    pub fn person_there(&mut self, using: bool) {
        self.person = using;
        if !using {
            return;
        }
        self.pressed = None;
        if let Some(paste) = self.paste.as_mut() {
            paste.moved_on = true;
            // Nothing of it would count there, and it was not meant for later.
            paste.held.clear();
        }
    }

    /// The host is about to act on `event`, which came from the controller, or
    /// to drop it because the person there goes first.
    pub fn remote_input(&mut self, event: &InputEvent, now: Instant) {
        if self.person {
            return;
        }
        if presses(event) || matches!(event, InputEvent::MouseUp { .. }) {
            self.pressed = Some(now);
        }
    }

    /// The controller's user pressed the paste shortcut. `text` is what the
    /// window found on the clipboard.
    pub fn paste(
        &mut self,
        text: Option<String>,
        keys: Vec<InputEvent>,
        rules: Rules,
        now: Instant,
    ) -> Vec<Do> {
        if !rules.clipboard() {
            // The host pastes what it has itself.
            let mut out = self.let_go();
            out.push(Do::Type(keys));
            return out;
        }
        let mut out = self.let_go();
        if self.paste.as_ref().is_some_and(|p| p.offer.is_none()) {
            // Twice before the clipboard has answered once.
            return out;
        }
        self.paste = Some(Paste {
            keys,
            offer: None,
            until: now + HOLD,
            held: Vec::new(),
            moved_on: self.person,
        });
        out.push(Do::Look(Why::Paste, text));
        out
    }

    /// Input for the host: passes it on, or keeps it back behind a paste.
    pub fn input(&mut self, event: InputEvent, now: Instant) -> Vec<Do> {
        let Some(paste) = self.paste.as_mut() else {
            return vec![Do::Type(vec![event])];
        };
        let waits = now < paste.until && paste.held.len() < MAX_HELD;
        // The pointer may wander: a click says where it is by itself.
        if waits && !matches!(event, InputEvent::MouseMove { .. }) {
            paste.held.push(event);
            return Vec::new();
        }
        if matches!(event, InputEvent::MouseMove { .. }) {
            return vec![Do::Type(vec![event])];
        }
        let moves_on = presses(&event);
        let mut out = self.let_go();
        if let (Some(paste), true) = (self.paste.as_mut(), moves_on) {
            paste.moved_on = true;
        }
        out.push(Do::Type(vec![event]));
        out
    }

    /// When [`expire`](Self::expire) has something to do.
    pub fn deadline(&self) -> Option<Instant> {
        let held = self
            .paste
            .as_ref()
            .filter(|paste| !paste.held.is_empty())
            .map(|paste| paste.until);
        let stalled = self
            .mine
            .as_ref()
            .filter(|mine| self.waits_for(mine))
            .map(|mine| mine.seen.1 + STALLED);
        held.into_iter().chain(stalled).min()
    }

    pub fn expire(&mut self, now: Instant) -> Vec<Do> {
        let mut out = Vec::new();
        if self.paste.as_ref().is_some_and(|paste| now >= paste.until) {
            out.extend(self.let_go());
        }
        let waits = self.mine.as_ref().is_some_and(|mine| self.waits_for(mine));
        if let Some(mine) = self.mine.as_mut().filter(|_| waits) {
            let moved = mine.moved.get();
            if moved != mine.seen.0 {
                mine.seen = (moved, now);
            } else if now.saturating_duration_since(mine.seen.1) >= STALLED {
                let id = mine.id;
                out.push(Do::Send(ControlMessage::ClipboardDrop {
                    id,
                    reason: ClipboardRefusal::Cancelled,
                }));
                let why = format!("{} did not answer", self.remote);
                out.extend(self.fail_mine(&why));
                tracing::debug!(%id, "clipboard contents made no progress");
            }
        }
        out
    }

    /// Whether an answer about this offer is due. Files copied on the host may
    /// wait as long as the controller's user likes.
    fn waits_for(&self, mine: &Mine) -> bool {
        self.controller || mine.streaming
    }

    /// Sends on what was held behind the paste. If anything was pressed, the
    /// user is no longer waiting for it.
    fn let_go(&mut self) -> Vec<Do> {
        let Some(paste) = self.paste.as_mut() else {
            return Vec::new();
        };
        let held = std::mem::take(&mut paste.held);
        if held.is_empty() {
            return Vec::new();
        }
        paste.moved_on |= held.iter().any(presses);
        vec![Do::Type(held)]
    }

    /// Presses the paste now, and what was typed after it, or says that it is
    /// ready when its moment has passed.
    fn press_paste(&mut self, shared: Option<&Shared>) -> Vec<Do> {
        let Some(paste) = self.paste.take() else {
            return Vec::new();
        };
        let mut keys = paste.keys;
        if paste.moved_on {
            keys = Vec::new();
        }
        keys.extend(paste.held);
        let mut out = Vec::new();
        if !keys.is_empty() {
            out.push(Do::Type(keys));
        }
        if let (true, Some(shared)) = (paste.moved_on, shared) {
            out.push(ok(format!(
                "{} is on the clipboard of {}. Paste it where you want it.",
                shared.sentence(),
                self.remote
            )));
        }
        out
    }

    /// The user only wants to watch from here on. Nothing waiting is pressed,
    /// but what is down there still has to come up.
    pub fn only_watch(&mut self) -> Vec<Do> {
        let Some(paste) = self.paste.take() else {
            return Vec::new();
        };
        let lifts: Vec<InputEvent> = paste
            .held
            .into_iter()
            .filter(|event| {
                matches!(
                    event,
                    InputEvent::KeyUp { .. } | InputEvent::MouseUp { .. } | InputEvent::ReleaseAll
                )
            })
            .collect();
        vec![Do::Type(lifts)]
    }

    /// Gives the paste up, but not what was typed after it.
    fn drop_paste(&mut self) -> Vec<Do> {
        match self.paste.take() {
            Some(paste) if !paste.held.is_empty() => vec![Do::Type(paste.held)],
            _ => Vec::new(),
        }
    }

    /// What a look at the clipboard here came to.
    pub fn looked(&mut self, why: Why, ready: Ready, rules: Rules, now: Instant) -> Vec<Do> {
        let mut out = Vec::new();
        let asks = matches!(ready, Ready::WouldAsk);
        if self.asks != asks && !matches!(why, Why::Paste | Why::Menu) {
            self.asks = asks;
            out.push(Do::Tell(Note::Asks(asks)));
        }
        if !rules.clipboard() {
            if why == Why::Paste {
                out.extend(self.press_paste(None));
            }
            return out;
        }
        if self.person && !self.controller {
            return out;
        }
        let old = |mark: &Mark| mark.change.is_some() && mark.change == self.before;
        if let (Why::Copied, Ready::Plain(Found { mark, .. }) | Ready::Files(_, mark)) =
            (&why, &ready)
        {
            // A Ctrl+C that was a terminal's interrupt: nothing was copied.
            if old(mark) {
                return out;
            }
        }
        let said = match &ready {
            Ready::Failed(err) => self.said.replace(err.clone()).as_ref() == Some(err),
            _ => {
                self.said = None;
                false
            }
        };
        match ready {
            Ready::Plain(found) => out.extend(self.found(&why, found, now)),
            Ready::Files(listed, mark) => out.extend(self.files(&why, listed, mark, rules, now)),
            Ready::Nothing | Ready::WouldAsk | Ready::FilesUnlisted => match why {
                Why::Paste => out.extend(self.press_paste(None)),
                Why::Menu => out.push(error("There is nothing on your clipboard to send")),
                Why::MayHaveChanged | Why::Copied => {}
            },
            Ready::Failed(
                err @ (ClipboardError::PictureTooLarge
                | ClipboardError::TextTooLarge
                | ClipboardError::BadPicture),
            ) => {
                // Looked at again on every click into the window, so only
                // somebody who asks for it hears it twice.
                if !said || matches!(why, Why::Paste | Why::Menu) {
                    out.push(error(format!("What you copied was not shared: {err}")));
                }
                // Pressed anyway, it would paste what was there before.
                if why == Why::Paste {
                    out.extend(self.drop_paste());
                }
            }
            Ready::Failed(err) => match why {
                // The window may still have been right about the text, but what
                // the host has is all that is known to be there.
                Why::Paste => {
                    out.push(error(format!("Your clipboard was not shared: {err}")));
                    out.extend(self.press_paste(None));
                }
                Why::Menu => out.push(error(err.to_string())),
                Why::MayHaveChanged | Why::Copied => {
                    tracing::debug!(%err, "could not look at the clipboard");
                }
            },
        }
        out
    }

    /// Whether the other desk already has this.
    ///
    /// When the user pastes, the same thing copied again counts as new: it may
    /// have been replaced there since. Otherwise it does not, or two desks on
    /// one computer would hand its clipboard back and forth without end.
    fn has(&self, mark: Mark, why: &Why) -> bool {
        self.common.is_some_and(|common| match why {
            Why::Paste => common == mark,
            _ => common.fingerprint == mark.fingerprint,
        })
    }

    fn found(&mut self, why: &Why, found: Found, now: Instant) -> Vec<Do> {
        let Found { content, mark } = found;
        if *why != Why::Menu {
            if let Some(mine) = self.mine.as_ref().filter(|mine| mine.mark == mark) {
                // On its way since the window got the keyboard.
                if let (Why::Paste, Some(paste)) = (why, self.paste.as_mut()) {
                    paste.offer = Some(mine.id);
                }
                return Vec::new();
            }
            if self.has(mark, why) {
                return match why {
                    Why::Paste => self.press_paste(None),
                    _ => Vec::new(),
                };
            }
        }
        if *why == Why::MayHaveChanged && self.is_pasting() {
            // The user is waiting for something else to arrive there; this
            // would take its place on the way.
            return Vec::new();
        }
        let shared = Shared::of(&content);
        let payload: Arc<[u8]> = match content {
            Content::Text(text) if clipboard::fits_control_channel(&text) => {
                let mut out = self.replace_mine();
                self.common = Some(mark);
                out.push(Do::Send(ControlMessage::Clipboard { text }));
                out.push(crossed(shared, true));
                match why {
                    Why::Paste => out.extend(self.press_paste(None)),
                    Why::Menu => out.push(ok("Clipboard sent")),
                    _ => {}
                }
                return out;
            }
            Content::Text(text) => text.into_bytes().into(),
            Content::Picture(picture) => picture.shared_png(),
            Content::Files(_) => return Vec::new(),
        };
        self.offer(why, shared, Payload::Bytes(payload), mark, now)
    }

    fn files(
        &mut self,
        why: &Why,
        listed: Result<Arc<Bundle>, BundleError>,
        mark: Mark,
        rules: Rules,
        now: Instant,
    ) -> Vec<Do> {
        if *why != Why::Menu {
            if let Some(mine) = self.mine.as_ref().filter(|mine| mine.mark == mark) {
                if let (Why::Paste, Some(paste)) = (why, self.paste.as_mut()) {
                    paste.offer = Some(mine.id);
                }
                return Vec::new();
            }
            if self.has(mark, why) {
                return match why {
                    Why::Paste => self.press_paste(None),
                    _ => Vec::new(),
                };
            }
        }
        let asked = matches!(why, Why::Paste | Why::Menu);
        let refuse = |this: &mut Self, words: String| {
            if !asked {
                return Vec::new();
            }
            let mut out = vec![error(words)];
            out.extend(this.drop_paste());
            out
        };
        if !self.controller && !rules.here.files {
            return refuse(
                self,
                "Files are not shared: sending files is switched off in your Settings".into(),
            );
        }
        if !rules.there.files {
            return refuse(self, format!("{} has files switched off", self.remote));
        }
        let bundle = match listed {
            Ok(bundle) => bundle,
            Err(BundleError::TooLarge) => {
                let limit = format_bytes(ClipboardKind::Files.max_bytes());
                return refuse(
                    self,
                    format!(
                        "That is too much to paste (over {limit}, or {MAX_CLIPBOARD_ITEMS} files). \
                         Send it under Files instead."
                    ),
                );
            }
            Err(err) => return refuse(self, format!("Could not read what you copied: {err}")),
        };
        let shared = Shared {
            kind: ClipboardKind::Files,
            size: bundle.size(),
            items: bundle.items(),
            label: bundle.label().to_owned(),
        };
        self.offer(why, shared, Payload::Files(bundle), mark, now)
    }

    fn offer(
        &mut self,
        why: &Why,
        shared: Shared,
        payload: Payload,
        mark: Mark,
        now: Instant,
    ) -> Vec<Do> {
        let asked = matches!(why, Why::Paste | Why::Menu);
        let refusal = if !self.offers {
            Some(match shared.kind {
                ClipboardKind::Files => format!(
                    "The Remu on {} is too old to paste files. Send them under Files.",
                    self.remote
                ),
                _ => format!(
                    "The Remu on {} is too old to take {}",
                    self.remote,
                    shared.words()
                ),
            })
        } else if shared.size > shared.kind.max_bytes() {
            Some(format!(
                "{} is too large to share ({}; up to {} is)",
                shared.sentence(),
                format_bytes(shared.size),
                format_bytes(shared.kind.max_bytes())
            ))
        } else {
            None
        };
        if let Some(why_not) = refusal {
            if !asked {
                return Vec::new();
            }
            let mut out = vec![error(why_not)];
            out.extend(self.drop_paste());
            return out;
        }
        let mut out = self.replace_mine();
        let id = Uuid::new_v4();
        out.push(Do::Send(ControlMessage::ClipboardOffer(ClipboardOffer {
            id,
            content: shared.kind,
            size: shared.size,
            items: shared.items,
            label: shared.label.clone(),
        })));
        if let (Why::Paste, Some(paste)) = (why, self.paste.as_mut()) {
            paste.offer = Some(id);
        }
        if *why == Why::Menu {
            self.menu = Some(id);
        }
        self.mine = Some(Mine {
            id,
            mark,
            shared,
            payload,
            cancel: CancelToken::new(),
            moved: Moved::default(),
            streaming: false,
            seen: (0, now),
        });
        if let (true, Some(mine)) = (asked, self.mine.as_ref().filter(|m| m.shared.is_files())) {
            let then = match (why, mine.shared.items) {
                (Why::Paste, 1) => ". It is pasted as soon as it is there",
                (Why::Paste, _) => ". They are pasted as soon as they are there",
                _ => "",
            };
            out.push(ok(format!(
                "Sending {} to {}{then}",
                mine.shared.words(),
                self.remote
            )));
        }
        out
    }

    fn is_pasting(&self) -> bool {
        self.paste.as_ref().is_some_and(|p| p.offer.is_some())
            && self.mine.as_ref().is_some_and(|m| m.shared.is_files())
    }

    /// Something newer takes the place of what was on its way.
    fn replace_mine(&mut self) -> Vec<Do> {
        let Some(old) = self.mine.take() else {
            return Vec::new();
        };
        old.cancel.cancel();
        if self.menu == Some(old.id) {
            self.menu = None;
        }
        let mut out = vec![Do::Send(ControlMessage::ClipboardDrop {
            id: old.id,
            reason: ClipboardRefusal::Replaced,
        })];
        if self.paste.as_ref().is_some_and(|p| p.offer == Some(old.id)) {
            out.extend(self.drop_paste());
        }
        if old.streaming && old.shared.is_files() {
            let phase = TransferPhase::Cancelled { by_peer: false };
            out.push(Do::Tell(Note::Row(old.shared.row(old.id, true, phase))));
        }
        out
    }

    /// A message about clipboard contents from the other desk.
    pub fn on_message(&mut self, msg: ControlMessage, rules: Rules, now: Instant) -> Vec<Do> {
        match msg {
            ControlMessage::ClipboardOffer(offer) => self.offered(offer.sanitized(), rules, now),
            ControlMessage::ClipboardFetch { id } => {
                // Asked for once, and only while it may still be sent.
                let controller = self.controller;
                let refuse = |reason| vec![Do::Send(ControlMessage::ClipboardDrop { id, reason })];
                match self.mine.as_mut().filter(|m| m.id == id && !m.streaming) {
                    Some(mine) if !rules.sends(mine.shared.kind, controller) => {
                        refuse(ClipboardRefusal::NotPermitted)
                    }
                    Some(mine) => {
                        mine.streaming = true;
                        mine.seen.1 = now;
                        let row = mine
                            .shared
                            .is_files()
                            .then(|| mine.shared.row(id, true, TransferPhase::Active));
                        vec![Do::Stream {
                            id,
                            payload: mine.payload.clone(),
                            cancel: mine.cancel.clone(),
                            moved: mine.moved.clone(),
                            row,
                        }]
                    }
                    None => refuse(ClipboardRefusal::Replaced),
                }
            }
            ControlMessage::ClipboardEnd { id, sha256 } => self
                .inbox(id)
                .map(|inbox| Do::End { inbox, sha256 })
                .into_iter()
                .collect(),
            ControlMessage::ClipboardReady { id } => {
                let Some(mine) = self.mine.take_if(|m| m.id == id && m.streaming) else {
                    return Vec::new();
                };
                self.common = Some(mine.mark);
                let mut out = vec![crossed(mine.shared.clone(), true)];
                if mine.shared.is_files() {
                    let phase = TransferPhase::OnClipboard;
                    out.push(Do::Tell(Note::Row(mine.shared.row(id, true, phase))));
                }
                if self.menu == Some(id) {
                    self.menu = None;
                    out.push(ok("Clipboard sent"));
                }
                if self.paste.as_ref().is_some_and(|p| p.offer == Some(id)) {
                    out.extend(self.press_paste(Some(&mine.shared)));
                }
                out
            }
            ControlMessage::ClipboardDrop { id, reason } => {
                if self.mine.as_ref().is_some_and(|m| m.id == id) {
                    return self.fail_mine(&reason.to_string());
                }
                if self.theirs.as_ref().is_some_and(|t| t.offer.id == id) {
                    return self.theirs_gone(reason);
                }
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    /// Where the bytes of the other desk's contents go, if they were asked
    /// for.
    pub fn inbox(&self, id: Uuid) -> Option<mpsc::Sender<Inbound>> {
        self.theirs
            .as_ref()
            .filter(|theirs| theirs.offer.id == id)
            .and_then(|theirs| theirs.inbox.clone())
    }

    /// What was offered did not get there.
    fn fail_mine(&mut self, why: &str) -> Vec<Do> {
        let Some(mine) = self.mine.take() else {
            return Vec::new();
        };
        mine.cancel.cancel();
        let mut out = Vec::new();
        if mine.shared.is_files() {
            let phase = TransferPhase::Failed(TransferFailure::Local(why.to_owned()));
            out.push(Do::Tell(Note::Row(mine.shared.row(mine.id, true, phase))));
        }
        let waited = self
            .paste
            .as_ref()
            .is_some_and(|p| p.offer == Some(mine.id));
        if waited || self.menu == Some(mine.id) {
            self.menu = None;
            // The row says it for files.
            if !mine.shared.is_files() {
                out.push(error(format!(
                    "{} was not pasted: {why}",
                    mine.shared.sentence()
                )));
            }
        }
        if waited {
            out.extend(self.drop_paste());
        }
        out
    }

    /// The stream of `id` ended here: every byte left, or it failed.
    pub fn streamed(&mut self, id: Uuid, result: Result<String, String>) -> Vec<Do> {
        if self.mine.as_ref().is_none_or(|m| m.id != id) {
            return Vec::new();
        }
        match result {
            Ok(sha256) => vec![Do::Send(ControlMessage::ClipboardEnd { id, sha256 })],
            Err(why) => {
                let mut out = vec![Do::Send(ControlMessage::ClipboardDrop {
                    id,
                    reason: ClipboardRefusal::Failed,
                })];
                out.extend(self.fail_mine(&why));
                out
            }
        }
    }

    fn offered(&mut self, offer: ClipboardOffer, rules: Rules, now: Instant) -> Vec<Do> {
        let id = offer.id;
        let refuse = |reason| vec![Do::Send(ControlMessage::ClipboardDrop { id, reason })];
        let (since, count) = &mut self.offers_since;
        match since {
            Some(at) if now.saturating_duration_since(*at) < Duration::from_secs(60) => {
                *count += 1;
            }
            _ => (*since, *count) = (Some(now), 1),
        }
        if *count > OFFERS_A_MINUTE {
            return refuse(ClipboardRefusal::Cancelled);
        }
        let files = offer.content == ClipboardKind::Files;
        if !rules.takes(offer.content) {
            return refuse(ClipboardRefusal::NotPermitted);
        }
        if offer.content == ClipboardKind::Other {
            return refuse(ClipboardRefusal::Other);
        }
        let items = !files || (1..=MAX_CLIPBOARD_ITEMS).contains(&offer.items);
        if offer.size == 0 || offer.size > offer.content.max_bytes() || !items {
            return refuse(ClipboardRefusal::TooLarge);
        }
        // A newer copy takes the place of an older one, wherever that was.
        let mut out = self.forget_theirs();
        let shared = Shared::offered(&offer);
        self.theirs = Some(Theirs {
            offer: offer.clone(),
            shared: shared.clone(),
            inbox: None,
        });
        if self.controller && files && offer.size > FETCHED_UNASKED {
            out.push(Do::Tell(Note::Waiting(Some(shared))));
        } else {
            out.push(Do::Receive(offer));
        }
        out
    }

    /// The user asked for the files that are waiting.
    pub fn fetch(&mut self) -> Vec<Do> {
        match self.theirs.as_ref() {
            Some(theirs) if theirs.inbox.is_none() => vec![
                Do::Tell(Note::Waiting(None)),
                Do::Receive(theirs.offer.clone()),
            ],
            _ => Vec::new(),
        }
    }

    /// Everything is ready for the contents `id`: their bytes go to `inbox`.
    pub fn receiving(&mut self, id: Uuid, inbox: mpsc::Sender<Inbound>) -> Vec<Do> {
        match self.theirs.as_mut().filter(|t| t.offer.id == id) {
            Some(theirs) => {
                theirs.inbox = Some(inbox);
                let mut out = vec![Do::Send(ControlMessage::ClipboardFetch { id })];
                if theirs.shared.is_files() {
                    let row = theirs.shared.row(id, false, TransferPhase::Active);
                    out.push(Do::Tell(Note::Row(row)));
                }
                out
            }
            None => Vec::new(),
        }
    }

    /// The bytes of `id` are all here, or will not be.
    pub fn received(&mut self, id: Uuid, received: Received, rules: Rules) -> Vec<Do> {
        let Some(theirs) = self.theirs.as_ref().filter(|t| t.offer.id == id) else {
            // Stopped while the last of it was being checked.
            return match received {
                Received::Files(_) => vec![Do::Discard(id)],
                _ => Vec::new(),
            };
        };
        if !rules.takes(theirs.offer.content) {
            return self.refuse_theirs();
        }
        let content = match received {
            Received::Text(text) => Content::Text(text),
            Received::Picture(picture) => Content::Picture(picture),
            Received::Files(paths) => Content::Files(paths),
            Received::Failed(why) => {
                let shared = theirs.shared.clone();
                self.theirs = None;
                return self.not_received(id, &shared, &why);
            }
        };
        vec![Do::Put { id, content }]
    }

    fn not_received(&self, id: Uuid, shared: &Shared, why: &str) -> Vec<Do> {
        let mut out = vec![Do::Send(ControlMessage::ClipboardDrop {
            id,
            reason: ClipboardRefusal::Failed,
        })];
        if shared.is_files() {
            let phase = TransferPhase::Failed(TransferFailure::Local(why.to_owned()));
            out.push(Do::Tell(Note::Row(shared.row(id, false, phase))));
        } else if self.controller {
            out.push(error(format!(
                "{} copied on {} did not arrive: {why}",
                shared.sentence(),
                self.remote
            )));
        }
        out
    }

    /// The contents `id` are on the clipboard here, or it would not take them.
    pub fn placed(
        &mut self,
        id: Uuid,
        result: Result<Mark, ClipboardError>,
        rules: Rules,
    ) -> Vec<Do> {
        let refused = |t: &Theirs| t.offer.id == id && !rules.takes(t.offer.content);
        if self.theirs.as_ref().is_some_and(refused) {
            return self.refuse_theirs();
        }
        let Some(theirs) = self.theirs.take_if(|t| t.offer.id == id) else {
            return Vec::new();
        };
        let mark = match result {
            Ok(mark) => mark,
            Err(err) => return self.not_received(id, &theirs.shared, &err.to_string()),
        };
        self.settled(mark);
        let mut out = vec![
            Do::Send(ControlMessage::ClipboardReady { id }),
            crossed(theirs.shared.clone(), false),
        ];
        if theirs.shared.is_files() {
            let phase = TransferPhase::OnClipboard;
            out.push(Do::Tell(Note::Row(theirs.shared.row(id, false, phase))));
        } else if self.controller {
            out.push(ok(self.copied_there(&theirs.shared)));
        }
        out
    }

    /// Short text from the other desk is on the clipboard here.
    pub fn text_placed(&mut self, text: &str, mark: Mark) -> Vec<Do> {
        self.settled(mark);
        let mut out = self.forget_theirs();
        let shared = Shared {
            kind: ClipboardKind::Text,
            size: text.len() as u64,
            items: 0,
            label: String::new(),
        };
        if self.controller {
            out.push(ok(self.copied_there(&shared)));
        }
        out.push(crossed(shared, false));
        out
    }

    fn copied_there(&self, shared: &Shared) -> String {
        format!(
            "{} copied on {} is on your clipboard",
            shared.sentence(),
            self.remote
        )
    }

    /// Both desks have what is on the clipboard here.
    fn settled(&mut self, mark: Mark) {
        self.common = Some(mark);
        self.seen = mark.change;
    }

    /// Forgets the other desk's older contents, stopping them if they were on
    /// their way.
    fn forget_theirs(&mut self) -> Vec<Do> {
        self.theirs
            .take()
            .map_or_else(Vec::new, |old| self.ended(&old, false))
    }

    /// This desk no longer takes what the other one has offered: it stops
    /// coming in, and nothing of it is kept.
    fn refuse_theirs(&mut self) -> Vec<Do> {
        let Some(old) = self.theirs.take() else {
            return Vec::new();
        };
        let id = old.offer.id;
        let mut out = vec![Do::Send(ControlMessage::ClipboardDrop {
            id,
            reason: ClipboardRefusal::NotPermitted,
        })];
        out.extend(self.ended(&old, false));
        if old.shared.is_files() {
            out.push(Do::Discard(id));
        }
        out
    }

    /// Either desk changed what it lets the clipboard do. What that rules out
    /// stops here and now, however far it has got, and what was only offered
    /// can no longer be asked for.
    pub fn rules_changed(&mut self, rules: Rules) -> Vec<Do> {
        let mut out = Vec::new();
        let controller = self.controller;
        let mine = self
            .mine
            .take_if(|m| !rules.sends(m.shared.kind, controller));
        if let Some(mine) = mine {
            mine.cancel.cancel();
            out.push(Do::Send(ControlMessage::ClipboardDrop {
                id: mine.id,
                reason: ClipboardRefusal::NotPermitted,
            }));
            if mine.streaming && mine.shared.is_files() {
                let phase = TransferPhase::Cancelled { by_peer: false };
                out.push(Do::Tell(Note::Row(mine.shared.row(mine.id, true, phase))));
            }
            let pasting = self
                .paste
                .as_ref()
                .is_some_and(|p| p.offer == Some(mine.id));
            if pasting || self.menu.take_if(|id| *id == mine.id).is_some() {
                out.push(error(format!(
                    "{} did not get there: sharing it was switched off",
                    mine.shared.sentence()
                )));
            }
            if pasting {
                out.extend(self.drop_paste());
            }
        }
        let refused = |t: &Theirs| !rules.takes(t.offer.content);
        if self.theirs.as_ref().is_some_and(refused) {
            out.extend(self.refuse_theirs());
        }
        out
    }

    fn theirs_gone(&mut self, reason: ClipboardRefusal) -> Vec<Do> {
        let Some(old) = self.theirs.take() else {
            return Vec::new();
        };
        let mut out = self.ended(&old, true);
        if reason == ClipboardRefusal::Failed && self.controller && old.inbox.is_some() {
            out.push(error(format!(
                "{} could not send {}",
                self.remote,
                old.shared.words()
            )));
        }
        out
    }

    fn ended(&self, old: &Theirs, by_peer: bool) -> Vec<Do> {
        if !old.shared.is_files() {
            return Vec::new();
        }
        if old.inbox.is_none() {
            return vec![Do::Tell(Note::Waiting(None))];
        }
        let phase = TransferPhase::Cancelled { by_peer };
        vec![Do::Tell(Note::Row(old.shared.row(
            old.offer.id,
            false,
            phase,
        )))]
    }

    /// The user stopped the row `id`. `None` when it is not one of these.
    pub fn cancel(&mut self, id: Uuid) -> Option<Vec<Do>> {
        let outgoing = self.mine.as_ref().is_some_and(|m| m.id == id);
        let shared = if outgoing {
            let mine = self.mine.take()?;
            mine.cancel.cancel();
            mine.shared
        } else {
            self.theirs.take_if(|t| t.offer.id == id)?.shared
        };
        let mut out = vec![
            Do::Send(ControlMessage::ClipboardDrop {
                id,
                reason: ClipboardRefusal::Cancelled,
            }),
            Do::Tell(Note::Row(shared.row(
                id,
                outgoing,
                TransferPhase::Cancelled { by_peer: false },
            ))),
        ];
        if self.paste.as_ref().is_some_and(|p| p.offer == Some(id)) {
            out.extend(self.drop_paste());
        }
        Some(out)
    }
}

impl Drop for Exchange {
    /// The session is over. What was coming in stops with its inbox.
    fn drop(&mut self) {
        if let Some(mine) = &self.mine {
            mine.cancel.cancel();
        }
    }
}

/// Whether `event` is the user doing something, rather than finishing it.
fn presses(event: &InputEvent) -> bool {
    matches!(
        event,
        InputEvent::KeyDown { .. } | InputEvent::Text { .. } | InputEvent::MouseDown { .. }
    )
}

fn crossed(shared: Shared, sent: bool) -> Do {
    Do::Tell(Note::Crossed { shared, sent })
}

fn error(text: impl Into<String>) -> Do {
    Do::Tell(Note::Toast {
        error: true,
        text: text.into(),
    })
}

fn ok(text: impl Into<String>) -> Do {
    Do::Tell(Note::Toast {
        error: false,
        text: text.into(),
    })
}

/// The row of files on their way here.
pub fn incoming_row(offer: &ClipboardOffer) -> TransferRow {
    Shared::offered(offer).row(offer.id, false, TransferPhase::Active)
}

impl Shared {
    fn of(content: &Content) -> Self {
        let (kind, size) = match content {
            Content::Text(text) => (ClipboardKind::Text, text.len()),
            Content::Picture(picture) => (ClipboardKind::Image, picture.png().len()),
            Content::Files(_) => (ClipboardKind::Files, 0),
        };
        Self {
            kind,
            size: size as u64,
            items: 0,
            label: String::new(),
        }
    }

    fn offered(offer: &ClipboardOffer) -> Self {
        Self {
            kind: offer.content,
            size: offer.size,
            items: offer.items,
            label: offer.label.clone(),
        }
    }

    fn is_files(&self) -> bool {
        self.kind == ClipboardKind::Files
    }

    fn row(&self, id: Uuid, outgoing: bool, phase: TransferPhase) -> TransferRow {
        let moved = if phase == TransferPhase::OnClipboard {
            self.size
        } else {
            0
        };
        transfers::row(id, &self.name(), self.size, moved, outgoing, phase)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use remu_proto::{KeyCode, KeyModifiers, MouseButton};

    const ON: Allowed = Allowed {
        clipboard: true,
        files: true,
    };
    const BOTH: Rules = Rules {
        here: ON,
        there: ON,
    };

    fn key(code: KeyCode) -> InputEvent {
        InputEvent::KeyDown {
            code,
            modifiers: KeyModifiers::NONE,
        }
    }

    fn click() -> InputEvent {
        InputEvent::MouseDown {
            button: MouseButton::Left,
            x: 0.5,
            y: 0.5,
        }
    }

    fn mark(content: &Content, change: u64) -> Mark {
        Mark {
            fingerprint: content.fingerprint(),
            change: Some(change),
        }
    }

    fn picture() -> Ready {
        let content = Content::Picture(Picture::from_pixels(1, 1, &[1, 2, 3, 255]).unwrap());
        let mark = mark(&content, 1);
        Ready::Plain(Found { content, mark })
    }

    /// What was typed on the host by `todo`.
    fn typed(todo: &[Do]) -> Vec<InputEvent> {
        todo.iter()
            .filter_map(|d| match d {
                Do::Type(events) => Some(events.clone()),
                _ => None,
            })
            .flatten()
            .collect()
    }

    fn offered(todo: &[Do]) -> Uuid {
        todo.iter()
            .find_map(|d| match d {
                Do::Send(ControlMessage::ClipboardOffer(offer)) => Some(offer.id),
                _ => None,
            })
            .expect("an offer")
    }

    fn said(todo: &[Do], words: &str) -> bool {
        todo.iter()
            .any(|d| matches!(d, Do::Tell(Note::Toast { text, .. }) if text.contains(words)))
    }

    /// A paste of a picture that has been offered and asked for.
    fn pasting(start: Instant) -> (Exchange, Uuid) {
        let mut exchange = Exchange::new(true, "Reception".into());
        exchange.peer_takes_offers(true);
        let todo = exchange.paste(None, vec![key(KeyCode::V)], BOTH, start);
        assert!(matches!(todo.as_slice(), [Do::Look(Why::Paste, None)]));
        let id = offered(&exchange.looked(Why::Paste, picture(), BOTH, start));
        let todo = exchange.on_message(ControlMessage::ClipboardFetch { id }, BOTH, start);
        assert!(matches!(todo.as_slice(), [Do::Stream { .. }]));
        (exchange, id)
    }

    #[test]
    fn what_is_typed_after_a_paste_stays_behind_it() {
        let start = Instant::now();
        let (mut exchange, id) = pasting(start);
        for code in [KeyCode::Enter, KeyCode::A] {
            assert!(typed(&exchange.input(key(code), start)).is_empty());
        }
        let wander = InputEvent::MouseMove { x: 0.1, y: 0.2 };
        assert_eq!(
            typed(&exchange.input(wander.clone(), start)),
            [wander],
            "the pointer does not freeze"
        );
        let todo = exchange.on_message(ControlMessage::ClipboardReady { id }, BOTH, start);
        assert_eq!(
            typed(&todo),
            [key(KeyCode::V), key(KeyCode::Enter), key(KeyCode::A)]
        );
        assert!(exchange.is_clear());
    }

    #[test]
    fn the_keyboard_is_never_held_for_longer_than_a_second() {
        let start = Instant::now();
        let (mut exchange, id) = pasting(start);
        exchange.input(key(KeyCode::A), start);
        assert_eq!(exchange.deadline(), Some(start + HOLD));
        assert_eq!(
            typed(&exchange.expire(start + HOLD)),
            [key(KeyCode::A)],
            "it goes on ahead"
        );
        let later = start + HOLD * 2;
        assert_eq!(
            typed(&exchange.input(key(KeyCode::B), later)),
            [key(KeyCode::B)]
        );
        let todo = exchange.on_message(ControlMessage::ClipboardReady { id }, BOTH, later);
        assert!(
            typed(&todo).is_empty(),
            "the user is writing something else by now"
        );
        assert!(said(&todo, "Paste it where you want it"));
    }

    #[test]
    fn a_paste_that_takes_long_is_still_pressed_for_a_user_who_waits() {
        let start = Instant::now();
        let (mut exchange, id) = pasting(start);
        let later = start + HOLD * 5;
        // Letting go of the shortcut, and moving the pointer, is waiting.
        for event in [
            InputEvent::KeyUp {
                code: KeyCode::V,
                modifiers: KeyModifiers::NONE,
            },
            InputEvent::MouseMove { x: 0.1, y: 0.2 },
        ] {
            assert_eq!(typed(&exchange.input(event.clone(), later)), [event]);
        }
        let todo = exchange.on_message(ControlMessage::ClipboardReady { id }, BOTH, later);
        assert_eq!(typed(&todo), [key(KeyCode::V)]);

        let (mut exchange, id) = pasting(start);
        exchange.input(click(), later);
        let todo = exchange.on_message(ControlMessage::ClipboardReady { id }, BOTH, later);
        assert!(typed(&todo).is_empty(), "a click may be in another window");
    }

    #[test]
    fn going_over_to_watching_presses_nothing_that_was_waiting() {
        let start = Instant::now();
        let (mut exchange, id) = pasting(start);
        exchange.input(key(KeyCode::A), start);
        exchange.input(InputEvent::ReleaseAll, start);
        assert_eq!(typed(&exchange.only_watch()), [InputEvent::ReleaseAll]);
        let todo = exchange.on_message(ControlMessage::ClipboardReady { id }, BOTH, start);
        assert!(typed(&todo).is_empty());
    }

    #[test]
    fn a_paste_is_not_pressed_once_the_person_there_has_taken_over() {
        let start = Instant::now();
        let (mut exchange, id) = pasting(start);
        exchange.input(key(KeyCode::Enter), start);
        exchange.person_there(true);
        exchange.person_there(false);
        let todo = exchange.on_message(ControlMessage::ClipboardReady { id }, BOTH, start);
        assert!(
            typed(&todo).is_empty(),
            "they may have another window in front by now"
        );
        assert!(said(&todo, "Paste it where you want it"));

        // Nor one that was on its way to the engine when the word came.
        let mut exchange = Exchange::new(true, "Reception".into());
        exchange.person_there(true);
        exchange.paste(Some("x".into()), vec![key(KeyCode::V)], BOTH, start);
        let content = Content::Text("x".into());
        let mark = mark(&content, 1);
        let found = Ready::Plain(Found { content, mark });
        assert!(typed(&exchange.looked(Why::Paste, found, BOTH, start)).is_empty());
        // The next one is an ordinary paste again.
        exchange.person_there(false);
        exchange.paste(Some("x".into()), vec![key(KeyCode::V)], BOTH, start);
        let todo = exchange.looked(Why::Paste, Ready::Nothing, BOTH, start);
        assert_eq!(typed(&todo), [key(KeyCode::V)]);
    }

    #[test]
    fn what_the_person_at_the_host_copies_is_not_taken_for_the_controllers() {
        let start = Instant::now();
        let looks = |todo: &[Do]| matches!(todo, [Do::Look(Why::MayHaveChanged, None)]);
        let mut host = Exchange::new(false, "controller".into());
        host.watched(Some(1), start);
        host.remote_input(&click(), start);
        assert!(looks(&host.watched(Some(2), start)), "a copy from here");

        // They take the mouse right after a click of the controller's.
        host.remote_input(&click(), start);
        host.person_there(true);
        assert!(host.watched(Some(3), start).is_empty(), "theirs");
        // What the controller goes on clicking is dropped, and copies nothing.
        host.remote_input(&click(), start);
        assert!(host.watched(Some(4), start).is_empty());
        assert!(host
            .looked(Why::Copied, picture(), BOTH, start)
            .iter()
            .all(|d| matches!(d, Do::Tell(_))));

        host.person_there(false);
        assert!(host.watched(Some(5), start).is_empty(), "still nothing");
        host.remote_input(&click(), start);
        assert!(looks(&host.watched(Some(6), start)));
    }

    #[test]
    fn a_flood_of_keys_behind_a_paste_is_not_kept_without_end() {
        let start = Instant::now();
        let (mut exchange, _) = pasting(start);
        let sent: usize = (0..2 * MAX_HELD)
            .map(|_| typed(&exchange.input(key(KeyCode::A), start)).len())
            .sum();
        assert!(sent >= MAX_HELD, "{sent}");
    }

    #[test]
    fn a_host_that_never_answers_ends_the_paste_and_says_so() {
        let start = Instant::now();
        let (mut exchange, id) = pasting(start);
        assert!(exchange.expire(start + STALLED / 2).is_empty());
        let todo = exchange.expire(start + STALLED);
        assert!(said(&todo, "did not answer"));
        assert!(todo.iter().any(|d| matches!(
            d,
            Do::Send(ControlMessage::ClipboardDrop { id: dropped, .. }) if *dropped == id
        )));
        assert!(exchange.is_clear() && exchange.deadline().is_none());
    }

    #[test]
    fn a_slow_link_that_still_moves_is_not_given_up_on() {
        let start = Instant::now();
        let (mut exchange, _) = pasting(start);
        let moved = exchange.mine.as_ref().unwrap().moved.clone();
        for minute in 1..10 {
            moved.set(minute * 1000);
            let now = start + STALLED * u32::try_from(minute).unwrap();
            assert!(exchange.expire(now).is_empty(), "after {minute}");
        }
    }

    #[test]
    fn something_copied_meanwhile_does_not_push_out_files_on_their_way() {
        let start = Instant::now();
        let mut exchange = Exchange::new(true, "Reception".into());
        exchange.peer_takes_offers(true);
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        std::fs::write(&file, "x").unwrap();
        let content = Content::Files(vec![file.clone()]);
        let bundle = Arc::new(Bundle::gather(&[file]).unwrap());
        exchange.paste(None, vec![key(KeyCode::V)], BOTH, start);
        let ready = Ready::Files(Ok(bundle), mark(&content, 1));
        let id = offered(&exchange.looked(Why::Paste, ready, BOTH, start));

        let copied = Content::Text("a phone number".into());
        let found = Found {
            mark: mark(&copied, 2),
            content: copied,
        };
        let todo = exchange.looked(Why::MayHaveChanged, Ready::Plain(found), BOTH, start);
        assert!(todo.is_empty(), "{todo:?}");
        exchange.on_message(ControlMessage::ClipboardFetch { id }, BOTH, start);
        let todo = exchange.on_message(ControlMessage::ClipboardReady { id }, BOTH, start);
        assert_eq!(typed(&todo), [key(KeyCode::V)]);
    }

    fn refused(todo: &[Do], id: Uuid) -> bool {
        todo.iter().any(|d| {
            matches!(d, Do::Send(ControlMessage::ClipboardDrop {
                id: dropped,
                reason: ClipboardRefusal::NotPermitted,
            }) if *dropped == id)
        })
    }

    /// A host whose controller has just copied a file on it.
    fn copied_a_file_there(start: Instant) -> (Exchange, Uuid) {
        let mut host = Exchange::new(false, "controller".into());
        host.peer_takes_offers(true);
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("plans.pdf");
        std::fs::write(&file, "x").unwrap();
        let content = Content::Files(vec![file.clone()]);
        let ready = Ready::Files(
            Ok(Arc::new(Bundle::gather(&[file]).unwrap())),
            mark(&content, 2),
        );
        let id = offered(&host.looked(Why::MayHaveChanged, ready, BOTH, start));
        (host, id)
    }

    #[test]
    fn files_offered_by_a_host_that_then_switches_files_off_are_not_to_be_had() {
        let start = Instant::now();
        let off = Rules {
            here: Allowed { files: false, ..ON },
            there: ON,
        };
        // The controller asks before anybody has told the exchange.
        let (mut host, id) = copied_a_file_there(start);
        let todo = host.on_message(ControlMessage::ClipboardFetch { id }, off, start);
        assert!(refused(&todo, id), "{todo:?}");
        assert!(!todo.iter().any(|d| matches!(d, Do::Stream { .. })));

        let (mut host, id) = copied_a_file_there(start);
        let todo = host.rules_changed(off);
        assert!(refused(&todo, id), "{todo:?}");
        assert_eq!(todo.len(), 1, "nobody there had seen any of it: {todo:?}");
        let todo = host.on_message(ControlMessage::ClipboardFetch { id }, off, start);
        assert!(!todo.iter().any(|d| matches!(d, Do::Stream { .. })));

        // And with everything as it was, the same is streamed.
        let (mut host, id) = copied_a_file_there(start);
        assert!(host.rules_changed(BOTH).is_empty());
        let todo = host.on_message(ControlMessage::ClipboardFetch { id }, BOTH, start);
        assert!(matches!(todo.as_slice(), [Do::Stream { .. }]));
    }

    #[test]
    fn a_stream_under_way_stops_when_what_it_carries_is_switched_off() {
        let start = Instant::now();
        let no_files = Allowed { files: false, ..ON };
        let no_clipboard = Allowed {
            clipboard: false,
            ..ON
        };
        for here in [no_files, no_clipboard] {
            let (mut host, id) = copied_a_file_there(start);
            let todo = host.on_message(ControlMessage::ClipboardFetch { id }, BOTH, start);
            let [Do::Stream { cancel, .. }] = todo.as_slice() else {
                panic!("{todo:?}");
            };
            let todo = host.rules_changed(Rules { here, there: ON });
            assert!(cancel.is_cancelled());
            assert!(refused(&todo, id), "{todo:?}");
            let phase = todo.iter().find_map(|d| match d {
                Do::Tell(Note::Row(row)) => Some(row.phase.clone()),
                _ => None,
            });
            assert_eq!(phase, Some(TransferPhase::Cancelled { by_peer: false }));
        }

        // A picture is no file, and goes on.
        let (mut exchange, id) = pasting(start);
        let files_off = Rules {
            here: no_files,
            there: no_files,
        };
        assert!(exchange.rules_changed(files_off).is_empty());
        exchange.input(key(KeyCode::A), start);
        let todo = exchange.rules_changed(Rules {
            here: ON,
            there: no_clipboard,
        });
        assert!(refused(&todo, id));
        assert!(said(&todo, "switched off"));
        assert_eq!(typed(&todo), [key(KeyCode::A)], "the paste is not pressed");
        assert!(exchange.is_clear());
    }

    #[test]
    fn files_waiting_to_be_brought_over_go_when_this_desk_stops_taking_files() {
        let start = Instant::now();
        let mut exchange = Exchange::new(true, "Reception".into());
        let id = Uuid::new_v4();
        let offer = ControlMessage::ClipboardOffer(ClipboardOffer {
            id,
            content: ClipboardKind::Files,
            size: FETCHED_UNASKED + 1,
            items: 1,
            label: "video.mov".into(),
        });
        exchange.on_message(offer, BOTH, start);
        let off = Rules {
            here: Allowed { files: false, ..ON },
            there: ON,
        };
        let todo = exchange.rules_changed(off);
        assert!(refused(&todo, id));
        assert!(todo
            .iter()
            .any(|d| matches!(d, Do::Tell(Note::Waiting(None)))));
        assert!(exchange.fetch().is_empty());
    }

    #[test]
    fn a_mac_that_asks_before_a_look_is_said_to_and_said_once() {
        let mut exchange = Exchange::new(true, "Reception".into());
        let now = Instant::now();
        let asks = |todo: &[Do]| {
            todo.iter().find_map(|d| match d {
                Do::Tell(Note::Asks(asks)) => Some(*asks),
                _ => None,
            })
        };
        let first = exchange.looked(Why::MayHaveChanged, Ready::WouldAsk, BOTH, now);
        assert_eq!(asks(&first), Some(true));
        let second = exchange.looked(Why::MayHaveChanged, Ready::WouldAsk, BOTH, now);
        assert_eq!(asks(&second), None);
        let allowed = exchange.looked(Why::MayHaveChanged, Ready::Nothing, BOTH, now);
        assert_eq!(asks(&allowed), Some(false));
    }

    #[test]
    fn a_copy_too_large_to_share_is_said_once_and_again_when_it_is_pasted() {
        let mut exchange = Exchange::new(true, "Reception".into());
        let now = Instant::now();
        let too_large = || Ready::Failed(ClipboardError::TextTooLarge);
        let toasts = |todo: &[Do]| {
            todo.iter()
                .filter(|d| matches!(d, Do::Tell(Note::Toast { error: true, .. })))
                .count()
        };
        let mut look = |ready| toasts(&exchange.looked(Why::MayHaveChanged, ready, BOTH, now));
        assert_eq!(look(too_large()), 1);
        assert_eq!(look(too_large()), 0, "the window was only clicked again");
        assert_eq!(look(Ready::Nothing), 0);
        assert_eq!(look(too_large()), 1, "another copy");

        exchange.paste(None, vec![key(KeyCode::V)], BOTH, now);
        let todo = exchange.looked(Why::Paste, too_large(), BOTH, now);
        assert_eq!(toasts(&todo), 1);
        assert!(
            typed(&todo).is_empty(),
            "it would paste what was there before"
        );
    }

    #[test]
    fn a_paste_with_nothing_to_send_is_just_the_shortcut() {
        for ready in [
            Ready::Nothing,
            Ready::Failed(ClipboardError::Stopped),
            Ready::WouldAsk,
        ] {
            let mut exchange = Exchange::new(true, "Reception".into());
            let now = Instant::now();
            exchange.paste(None, vec![key(KeyCode::V)], BOTH, now);
            exchange.input(key(KeyCode::Enter), now);
            let todo = exchange.looked(Why::Paste, ready, BOTH, now);
            assert_eq!(typed(&todo), [key(KeyCode::V), key(KeyCode::Enter)]);
        }
    }
}
