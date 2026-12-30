//! Carries out what [`crate::exchange`] decides: the clipboard, the disk and
//! the connection.

use std::sync::Arc;
use std::time::{Duration, Instant};

use remu_proto::{ClipboardKind, ClipboardOffer, ControlMessage, SessionId};
use remu_session::bundle::{stream_bytes, BundleReceiver, BytesReceiver};
use remu_session::transfer::{BulkSink, CancelToken};
use remu_session::{PeerSession, SessionError};
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::clipboard::{ClipboardError, ClipboardWorker, Mark, Picture};
use crate::exchange::{self, Do, Exchange, Moved, Note, Payload, Ready, Received, Rules, Why};
use crate::shelf::Shelf;
use crate::state::{TransferPhase, TransferRow};
use crate::transfers::{failure_text, Inbound, ProgressGate, FINISH_GRACE, INBOX_CHUNKS};

/// The connection to the other desk, as far as sharing the clipboard needs it.
#[async_trait::async_trait]
pub trait Wire: BulkSink + 'static {
    async fn control(&self, message: &ControlMessage) -> Result<(), SessionError>;
}

#[async_trait::async_trait]
impl Wire for PeerSession {
    async fn control(&self, message: &ControlMessage) -> Result<(), SessionError> {
        self.send_control(message).await
    }
}

/// Something a task started here came to.
#[derive(Debug)]
pub enum Event {
    Watched(Option<u64>),
    Looked(Why, Ready),
    /// There is somewhere for these bytes to go.
    Receiving(Uuid, mpsc::Sender<Inbound>),
    Streamed(Uuid, Result<String, String>),
    Received(Uuid, Received),
    Placed(Uuid, Result<Mark, ClipboardError>),
}

impl Event {
    /// Tells the session it belongs to, and returns what that calls for.
    pub fn tell(self, exchange: &mut Exchange, rules: Rules, now: Instant) -> Vec<Do> {
        match self {
            Event::Watched(change) => exchange.watched(change, now),
            Event::Looked(why, ready) => exchange.looked(why, ready, rules, now),
            Event::Streamed(id, sent) => exchange.streamed(id, sent),
            Event::Receiving(id, inbox) => exchange.receiving(id, inbox),
            Event::Received(id, received) => exchange.received(id, received, rules),
            Event::Placed(id, placed) => exchange.placed(id, placed, rules),
        }
    }
}

/// What every session shares.
#[derive(Debug, Clone)]
pub struct Io {
    pub clipboard: ClipboardWorker,
    pub shelf: Shelf,
    /// Where tasks report. Tagged with the session, so that one that has ended
    /// says nothing to the next.
    pub events: mpsc::UnboundedSender<(SessionId, Event)>,
}

impl Io {
    /// Asks whether the clipboard changed.
    pub fn watch(&self, session: SessionId) {
        let io = self.clone();
        tokio::spawn(async move {
            let change = io.clipboard.change().await;
            let _ = io.events.send((session, Event::Watched(change)));
        });
    }

    /// Host side: looks at the clipboard once `delay` has passed.
    pub fn look_after(&self, delay: Duration, session: SessionId, why: Why) {
        let io = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            io.look(session, why, None, false);
        });
    }

    fn look(&self, session: SessionId, why: Why, given: Option<String>, controller: bool) {
        let io = self.clone();
        tokio::spawn(async move {
            let ready = exchange::look(&io.clipboard, &why, given, controller).await;
            let _ = io.events.send((session, Event::Looked(why, ready)));
        });
    }

    /// Does `todo` in order. Only sending is waited for: the clipboard and the
    /// disk take as long as they like, and report back.
    pub async fn run<W: Wire>(
        &self,
        todo: Vec<Do>,
        controller: bool,
        session: SessionId,
        wire: &Arc<W>,
        tell: &(impl Fn(Note) + Clone + Send + Sync + 'static),
    ) {
        for next in todo {
            match next {
                Do::Send(message) => send(&**wire, &message).await,
                Do::Type(events) => {
                    for event in events {
                        send(&**wire, &ControlMessage::Input { event }).await;
                    }
                }
                Do::Look(why, given) => {
                    self.look(session, why, given, controller);
                }
                Do::Put { id, content } => {
                    let io = self.clone();
                    tokio::spawn(async move {
                        let placed = io.clipboard.put(content).await;
                        let _ = io.events.send((session, Event::Placed(id, placed)));
                    });
                }
                Do::Discard(id) => {
                    let shelf = self.shelf.clone();
                    tokio::task::spawn_blocking(move || shelf.discard(id));
                }
                Do::Stream {
                    id,
                    payload,
                    cancel,
                    moved,
                    row,
                } => {
                    let (wire, tell, events) =
                        (Arc::clone(wire), tell.clone(), self.events.clone());
                    tokio::spawn(async move {
                        let sent = stream(id, &payload, &*wire, &cancel, &moved, row, tell).await;
                        let sent = sent.map_err(|err| failure_text(&err));
                        let _ = events.send((session, Event::Streamed(id, sent)));
                    });
                }
                Do::Receive(offer) => {
                    let (io, tell) = (self.clone(), tell.clone());
                    tokio::spawn(async move { io.receive(session, offer, tell).await });
                }
                // Room is a matter of the disk, as for the chunks before it.
                Do::End { inbox, sha256 } => {
                    let _ = inbox.send(Inbound::End { sha256 }).await;
                }
                Do::Tell(note) => tell(note),
            }
        }
    }

    /// Takes the bytes of `offer`, from the first to the last.
    async fn receive(
        &self,
        session: SessionId,
        offer: ClipboardOffer,
        tell: impl Fn(Note) + Send + Sync,
    ) {
        let id = offer.id;
        let report = |event| {
            let _ = self.events.send((session, event));
        };
        let sink = match self.sink(&offer).await {
            Ok(sink) => sink,
            Err(err) => {
                let why = Received::Failed(failure_text(&err));
                return report(Event::Received(id, why));
            }
        };
        let (inbox, chunks) = mpsc::channel(INBOX_CHUNKS);
        report(Event::Receiving(id, inbox));
        let row = exchange::incoming_row(&offer);
        // Nothing when the inbox was dropped: the session ended or something
        // newer was copied, and whoever dropped it knows.
        if let Some(received) = take(sink, chunks, FINISH_GRACE, row, tell).await {
            report(Event::Received(id, received));
        }
    }

    async fn sink(&self, offer: &ClipboardOffer) -> Result<Sink, SessionError> {
        let (id, size) = (offer.id, offer.size);
        if offer.content != ClipboardKind::Files {
            return Ok(Sink::Bytes(offer.content, BytesReceiver::new(id, size)));
        }
        let shelf = self.shelf.clone();
        let place = tokio::task::spawn_blocking(move || shelf.place(id))
            .await
            .unwrap_or_else(|err| Err(std::io::Error::other(err)))
            .map_err(|source| SessionError::Io {
                path: "the clipboard folder".into(),
                source,
            })?;
        let files = BundleReceiver::create(place, id, size, offer.items).await?;
        Ok(Sink::Files(Box::new(files)))
    }
}

async fn send<W: Wire + ?Sized>(wire: &W, message: &ControlMessage) {
    if let Err(err) = wire.control(message).await {
        tracing::debug!(%err, "could not send a clipboard message");
    }
}

async fn stream<W: Wire + ?Sized>(
    id: Uuid,
    payload: &Payload,
    wire: &W,
    cancel: &CancelToken,
    moved: &Moved,
    row: Option<TransferRow>,
    tell: impl Fn(Note) + Send + Sync,
) -> Result<String, SessionError> {
    let mut gate = ProgressGate::default();
    let mut progress = |bytes: u64| {
        moved.set(bytes);
        report(&row, bytes, &mut gate, &tell);
    };
    match payload {
        Payload::Bytes(bytes) => stream_bytes(id, bytes, wire, cancel, &mut progress).await,
        Payload::Files(bundle) => bundle.stream(id, wire, cancel, &mut progress).await,
    }
}

fn report(
    row: &Option<TransferRow>,
    transferred: u64,
    gate: &mut ProgressGate,
    tell: &impl Fn(Note),
) {
    if let Some(row) = row {
        if gate.admit(Instant::now()) {
            tell(Note::Row(TransferRow {
                transferred,
                phase: TransferPhase::Active,
                ..row.clone()
            }));
        }
    }
}

enum Sink {
    Bytes(ClipboardKind, BytesReceiver),
    Files(Box<BundleReceiver>),
}

impl Sink {
    fn declared(&self) -> u64 {
        match self {
            Sink::Bytes(_, bytes) => bytes.declared(),
            Sink::Files(files) => files.declared(),
        }
    }

    async fn write(&mut self, seq: u64, payload: &[u8]) -> Result<u64, SessionError> {
        match self {
            Sink::Bytes(_, bytes) => {
                bytes.write_chunk(seq, payload)?;
                Ok(bytes.received())
            }
            Sink::Files(files) => {
                files.write_chunk(seq, payload).await?;
                Ok(files.received())
            }
        }
    }

    async fn finish(self, sha256: &str) -> Received {
        let done = match self {
            Sink::Files(files) => files.finish(sha256).await.map(Received::Files),
            Sink::Bytes(kind, bytes) => match bytes.finish(sha256) {
                Ok(bytes) if kind == ClipboardKind::Image => {
                    // Unpacking it is work, and what it unpacks to is the
                    // other desk's choice.
                    let picture =
                        tokio::task::spawn_blocking(move || Picture::from_png(bytes)).await;
                    return match picture {
                        Ok(Ok(picture)) => Received::Picture(picture),
                        Ok(Err(err)) => Received::Failed(err.to_string()),
                        Err(err) => Received::Failed(err.to_string()),
                    };
                }
                Ok(bytes) => {
                    return String::from_utf8(bytes).map_or_else(
                        |_| Received::Failed("what arrived is not text".into()),
                        Received::Text,
                    )
                }
                Err(err) => Err(err),
            },
        };
        done.unwrap_or_else(|err| Received::Failed(failure_text(&err)))
    }
}

/// Takes the bytes of one offer from its inbox. `None` when the inbox was
/// dropped, which is how it is cancelled.
///
/// The end is announced on the other channel and routinely overtakes the last
/// chunks, so it waits for them, for `grace` after the last thing that came.
async fn take(
    mut sink: Sink,
    mut chunks: mpsc::Receiver<Inbound>,
    grace: Duration,
    row: TransferRow,
    tell: impl Fn(Note),
) -> Option<Received> {
    let mut gate = ProgressGate::default();
    let row = matches!(sink, Sink::Files(_)).then_some(row);
    let declared = sink.declared();
    let mut received = 0;
    let mut digest: Option<String> = None;
    loop {
        if let Some(sha256) = digest.as_ref().filter(|_| received == declared) {
            return Some(sink.finish(sha256).await);
        }
        let next = if digest.is_some() {
            match tokio::time::timeout(grace, chunks.recv()).await {
                Ok(next) => next?,
                Err(_) => {
                    return Some(Received::Failed("the rest of it never arrived".into()));
                }
            }
        } else {
            chunks.recv().await?
        };
        match next {
            Inbound::Chunk { seq, payload } => match sink.write(seq, &payload).await {
                Ok(so_far) => {
                    received = so_far;
                    report(&row, received, &mut gate, &tell);
                }
                Err(err) => return Some(Received::Failed(failure_text(&err))),
            },
            Inbound::End { sha256 } => digest = Some(sha256),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clipboard::Content;
    use crate::exchange::{Allowed, FETCHED_UNASKED};
    use remu_clipboard::fake::FakeClipboard;
    use remu_proto::{ClipboardRefusal, InputEvent, KeyCode, KeyModifiers};
    use std::path::PathBuf;
    use std::sync::Mutex;
    use tempfile::TempDir;

    enum Packet {
        Control(ControlMessage),
        Bulk(Uuid, u64, Vec<u8>),
    }

    /// One direction of a connection.
    struct Cable(mpsc::UnboundedSender<Packet>);

    #[async_trait::async_trait]
    impl BulkSink for Cable {
        async fn send_bulk(&self, id: Uuid, seq: u64, bytes: &[u8]) -> Result<(), SessionError> {
            self.0
                .send(Packet::Bulk(id, seq, bytes.to_vec()))
                .map_err(|_| SessionError::Closed)
        }

        fn buffered_bulk_bytes(&self) -> usize {
            0
        }
    }

    #[async_trait::async_trait]
    impl Wire for Cable {
        async fn control(&self, message: &ControlMessage) -> Result<(), SessionError> {
            // Through JSON, as it really goes.
            let json = serde_json::to_string(message)?;
            assert!(json.len() <= remu_proto::MAX_CONTROL_MESSAGE_BYTES);
            self.0
                .send(Packet::Control(serde_json::from_str(&json)?))
                .map_err(|_| SessionError::Closed)
        }
    }

    const ON: Allowed = Allowed {
        clipboard: true,
        files: true,
    };

    /// One end of a session: a clipboard, a shelf, and what the engine would
    /// do with what arrives.
    struct Desk {
        clipboard: FakeClipboard,
        exchange: Exchange,
        io: Io,
        events: mpsc::UnboundedReceiver<(SessionId, Event)>,
        wire: Arc<Cable>,
        from_other: mpsc::UnboundedReceiver<Packet>,
        rules: Rules,
        session: SessionId,
        /// Input that arrived, and what was on the clipboard then.
        typed: Vec<(InputEvent, Option<Content>)>,
        notes: Arc<Mutex<Vec<Note>>>,
        folder: TempDir,
    }

    impl Desk {
        fn pair() -> (Desk, Desk) {
            let (to_host, at_host) = mpsc::unbounded_channel();
            let (to_controller, at_controller) = mpsc::unbounded_channel();
            (
                Self::new(true, to_host, at_controller),
                Self::new(false, to_controller, at_host),
            )
        }

        fn new(
            controller: bool,
            out: mpsc::UnboundedSender<Packet>,
            from_other: mpsc::UnboundedReceiver<Packet>,
        ) -> Self {
            let clipboard = FakeClipboard::new();
            let folder = TempDir::new().unwrap();
            let (tx, events) = mpsc::unbounded_channel();
            let mut exchange = Exchange::new(controller, "Reception".into());
            exchange.peer_takes_offers(true);
            Self {
                io: Io {
                    clipboard: ClipboardWorker::with(clipboard.clone()),
                    shelf: Shelf::at(folder.path().join("shelf")),
                    events: tx,
                },
                clipboard,
                exchange,
                events,
                wire: Arc::new(Cable(out)),
                from_other,
                rules: Rules {
                    here: ON,
                    there: ON,
                },
                session: SessionId::random(),
                typed: Vec::new(),
                notes: Arc::default(),
                folder,
            }
        }

        async fn run(&mut self, todo: Vec<Do>) {
            let notes = Arc::clone(&self.notes);
            let tell = move |note| notes.lock().unwrap().push(note);
            let controller = self.exchange.is_controller();
            self.io
                .run(todo, controller, self.session, &self.wire, &tell)
                .await;
        }

        async fn focus(&mut self, on: bool) {
            let todo = self.exchange.focus(on, self.rules);
            self.run(todo).await;
        }

        async fn paste(&mut self, text: Option<&str>) {
            let keys = vec![key(KeyCode::ControlLeft), key(KeyCode::V)];
            let text = text.map(str::to_owned);
            let todo = self.exchange.paste(text, keys, self.rules, Instant::now());
            self.run(todo).await;
        }

        async fn press(&mut self, code: KeyCode) {
            let todo = self.exchange.input(key(code), Instant::now());
            self.run(todo).await;
        }

        async fn watch(&mut self) {
            if self.exchange.wants_watching(self.rules) {
                self.io.watch(self.session);
            }
        }

        async fn packet(&mut self, packet: Packet) {
            match packet {
                Packet::Control(ControlMessage::Clipboard { text }) => {
                    let put = self.io.clipboard.put(Content::Text(text.clone())).await;
                    let todo = self.exchange.text_placed(&text, put.unwrap());
                    self.run(todo).await;
                }
                Packet::Control(ControlMessage::Input { event }) => {
                    self.exchange.remote_input(&event, Instant::now());
                    self.typed.push((event, self.clipboard.content()));
                }
                Packet::Control(message) => {
                    let todo = self
                        .exchange
                        .on_message(message, self.rules, Instant::now());
                    self.run(todo).await;
                }
                Packet::Bulk(id, seq, bytes) => {
                    if let Some(inbox) = self.exchange.inbox(id) {
                        let payload = bytes.into();
                        let _ = inbox.send(Inbound::Chunk { seq, payload }).await;
                    }
                }
            }
        }

        fn pressed(&self) -> Vec<KeyCode> {
            self.typed
                .iter()
                .filter_map(|(event, _)| match event {
                    InputEvent::KeyDown { code, .. } => Some(*code),
                    _ => None,
                })
                .collect()
        }

        /// What a paste pressed there found.
        fn pasted(&self) -> Option<Content> {
            self.typed
                .iter()
                .rev()
                .find(|(event, _)| *event == key(KeyCode::V))
                .and_then(|(_, clipboard)| clipboard.clone())
        }

        fn notes(&self) -> Vec<Note> {
            self.notes.lock().unwrap().clone()
        }

        fn said(&self, words: &str) -> bool {
            self.notes()
                .iter()
                .any(|n| matches!(n, Note::Toast { text, .. } if text.contains(words)))
        }

        fn file(&self, name: &str, contents: &[u8]) -> PathBuf {
            let path = self.folder.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, contents).unwrap();
            path
        }
    }

    fn key(code: KeyCode) -> InputEvent {
        InputEvent::KeyDown {
            code,
            modifiers: KeyModifiers::NONE,
        }
    }

    /// Long enough for a busy computer to write a file and rename it: nothing
    /// tells the test that a desk is still at its disk.
    const QUIET: Duration = Duration::from_millis(700);

    /// Lets both desks deal with everything until neither has had anything to
    /// do for a while.
    async fn settle(a: &mut Desk, b: &mut Desk) {
        loop {
            tokio::select! {
                Some((_, event)) = a.events.recv() => {
                    let todo = event.tell(&mut a.exchange, a.rules, Instant::now());
                    a.run(todo).await;
                }
                Some((_, event)) = b.events.recv() => {
                    let todo = event.tell(&mut b.exchange, b.rules, Instant::now());
                    b.run(todo).await;
                }
                Some(packet) = a.from_other.recv() => a.packet(packet).await,
                Some(packet) = b.from_other.recv() => b.packet(packet).await,
                () = tokio::time::sleep(QUIET) => return,
            }
        }
    }

    fn text(t: &str) -> Content {
        Content::Text(t.into())
    }

    fn picture() -> Content {
        let rgba: Vec<u8> = (0..200 * 100 * 4).map(|i| (i % 253) as u8).collect();
        Content::Picture(Picture::from_pixels(200, 100, &rgba).unwrap())
    }

    fn names(content: Option<Content>) -> Vec<String> {
        match content {
            Some(Content::Files(paths)) => paths
                .iter()
                .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
                .collect(),
            other => panic!("no files: {other:?}"),
        }
    }

    fn first_file(content: Option<Content>) -> PathBuf {
        match content {
            Some(Content::Files(paths)) => paths[0].clone(),
            other => panic!("no files: {other:?}"),
        }
    }

    #[tokio::test]
    async fn text_and_pictures_are_there_before_anybody_pastes() {
        let (mut here, mut there) = Desk::pair();
        for copied in [text("hello \u{645}\u{631}\u{62d}\u{628}\u{627}"), picture()] {
            here.clipboard.copy(copied.clone());
            here.focus(true).await;
            settle(&mut here, &mut there).await;
            assert_eq!(
                there.clipboard.content(),
                Some(copied),
                "for a menu's Paste"
            );
            here.focus(false).await;
        }
        assert!(there.typed.is_empty(), "nothing was pressed for the user");
        // And it does not come back as something new.
        there.watch().await;
        settle(&mut here, &mut there).await;
        assert_eq!(here.clipboard.content(), Some(picture()));
        assert!(!here.said("is on your clipboard"));
    }

    #[tokio::test]
    async fn the_paste_shortcut_finds_what_was_just_copied_and_enter_stays_behind_it() {
        for copied in [text("a line"), text(&"long ".repeat(40_000)), picture()] {
            let (mut here, mut there) = Desk::pair();
            there.clipboard.copy(text("something of its own"));
            here.clipboard.copy(copied.clone());
            here.paste(None).await;
            here.press(KeyCode::Enter).await;
            settle(&mut here, &mut there).await;
            assert_eq!(there.pasted(), Some(copied));
            assert_eq!(
                there.pressed(),
                [KeyCode::ControlLeft, KeyCode::V, KeyCode::Enter]
            );
        }
    }

    #[tokio::test]
    async fn a_second_paste_of_the_same_thing_sends_nothing_again() {
        let (mut here, mut there) = Desk::pair();
        here.clipboard.copy(picture());
        here.paste(None).await;
        settle(&mut here, &mut there).await;
        there.clipboard.copy(text("copied by somebody there"));
        here.paste(None).await;
        settle(&mut here, &mut there).await;
        assert_eq!(there.pasted(), Some(text("copied by somebody there")));
        // Copied here again, it is meant again.
        here.clipboard.copy(picture());
        here.paste(None).await;
        settle(&mut here, &mut there).await;
        assert_eq!(there.pasted(), Some(picture()));
    }

    #[tokio::test]
    async fn copied_files_arrive_and_are_pasted_where_the_user_is() {
        let (mut here, mut there) = Desk::pair();
        let report = here.file("out/report.pdf", b"a report");
        here.file("out/photos/one.jpg", &[7; 100_000]);
        let photos = here.folder.path().join("out/photos");
        here.clipboard.copy(Content::Files(vec![report, photos]));

        here.focus(true).await;
        settle(&mut here, &mut there).await;
        assert_eq!(
            there.clipboard.content(),
            None,
            "files do not move because a window was clicked"
        );

        // Finder puts the names there as text, and that is what egui finds.
        here.paste(Some("report.pdf\nphotos")).await;
        settle(&mut here, &mut there).await;
        assert_eq!(names(there.pasted()), ["report.pdf", "photos"]);
        assert_eq!(there.pressed(), [KeyCode::ControlLeft, KeyCode::V]);
        let saved = first_file(there.clipboard.content());
        assert!(saved.starts_with(there.folder.path().join("shelf")));
        assert_eq!(std::fs::read(&saved).unwrap(), b"a report");
        let photo = saved.parent().unwrap().join("photos/one.jpg");
        assert_eq!(std::fs::read(photo).unwrap(), [7; 100_000]);

        let phases: Vec<TransferPhase> = here
            .notes()
            .into_iter()
            .filter_map(|n| match n {
                Note::Row(row) => Some(row.phase),
                _ => None,
            })
            .collect();
        assert_eq!(phases.last(), Some(&TransferPhase::OnClipboard));
    }

    #[tokio::test]
    async fn what_is_copied_there_from_here_comes_over_and_nothing_else_does() {
        let (mut here, mut there) = Desk::pair();
        there.clipboard.copy(text("from before the session"));
        there.watch().await;
        settle(&mut here, &mut there).await;

        // Somebody sitting there copies something while nobody controls it.
        there.clipboard.copy(text("a password of theirs"));
        there.watch().await;
        settle(&mut here, &mut there).await;
        assert_eq!(here.clipboard.content(), None);

        // A click there on "Copy" in a menu.
        let file = there.file("notes.txt", b"from there");
        for copied in [
            text("chosen from here"),
            picture(),
            Content::Files(vec![file]),
        ] {
            here.press(KeyCode::Menu).await;
            settle(&mut here, &mut there).await;
            there.clipboard.copy(copied.clone());
            there.watch().await;
            settle(&mut here, &mut there).await;
            match copied {
                Content::Files(_) => {
                    let saved = first_file(here.clipboard.content());
                    assert!(saved.starts_with(here.folder.path()));
                    assert_eq!(std::fs::read(saved).unwrap(), b"from there");
                }
                other => assert_eq!(here.clipboard.content(), Some(other)),
            }
        }
        // None of it goes back when the window gets the keyboard again.
        let before = there.clipboard.content();
        here.focus(true).await;
        settle(&mut here, &mut there).await;
        assert_eq!(there.clipboard.content(), before);
    }

    /// Copied on a Mac, put on a Linux desk, and the other way round. However
    /// late that one counts its own change, the Mac's clipboard stays as it
    /// was: what it had there may have been more than the picture.
    #[tokio::test]
    async fn a_picture_does_not_come_back_from_a_desk_that_counts_late() {
        for late in [Duration::from_millis(30), Duration::from_millis(500)] {
            let (mut here, mut there) = Desk::pair();
            let linux = FakeClipboard::that_counts_after(late);
            // Not the bytes Remu would pack the same picture into.
            let copied = match picture() {
                Content::Picture(p) => {
                    let png = [p.png(), b"made by another program"].concat();
                    Content::Picture(Picture::from_png(png).unwrap())
                }
                other => panic!("{other:?}"),
            };

            there.clipboard = linux.clone();
            there.io.clipboard = ClipboardWorker::with(linux.clone());
            there.watch().await;
            settle(&mut here, &mut there).await;
            here.clipboard.copy(copied.clone());
            here.focus(true).await;
            here.press(KeyCode::Menu).await;
            settle(&mut here, &mut there).await;
            assert_eq!(there.clipboard.content(), Some(copied.clone()));
            tokio::time::sleep(late).await;
            there.watch().await;
            settle(&mut here, &mut there).await;
            assert!(!here.said("is on your clipboard"), "late by {late:?}");
            assert_eq!(here.clipboard.content(), Some(copied));
        }
    }

    #[tokio::test]
    async fn an_interrupt_in_a_terminal_there_does_not_send_what_was_on_its_clipboard() {
        let (mut here, mut there) = Desk::pair();
        there.clipboard.copy(text("from before the session"));
        there.watch().await;
        settle(&mut here, &mut there).await;
        there
            .io
            .look_after(Duration::ZERO, there.session, Why::Copied);
        settle(&mut here, &mut there).await;
        assert_eq!(here.clipboard.content(), None);

        there.clipboard.copy(text("this was a copy"));
        there
            .io
            .look_after(Duration::ZERO, there.session, Why::Copied);
        settle(&mut here, &mut there).await;
        assert_eq!(here.clipboard.content(), Some(text("this was a copy")));
    }

    #[tokio::test]
    async fn many_bytes_copied_there_wait_until_they_are_asked_for() {
        let (mut here, mut there) = Desk::pair();
        let big = there.folder.path().join("video.mov");
        std::fs::File::create(&big)
            .and_then(|f| f.set_len(FETCHED_UNASKED + 1))
            .unwrap();
        there.watch().await;
        settle(&mut here, &mut there).await;
        here.press(KeyCode::Menu).await;
        settle(&mut here, &mut there).await;
        there.clipboard.copy(Content::Files(vec![big]));
        there.watch().await;
        settle(&mut here, &mut there).await;
        assert_eq!(here.clipboard.content(), None);
        let waiting = here.notes().into_iter().find_map(|n| match n {
            Note::Waiting(Some(shared)) => Some(shared),
            _ => None,
        });
        assert_eq!(waiting.expect("said").words(), "video.mov");

        let todo = here.exchange.fetch();
        here.run(todo).await;
        settle(&mut here, &mut there).await;
        assert_eq!(names(here.clipboard.content()), ["video.mov"]);
        let size = std::fs::metadata(first_file(here.clipboard.content()))
            .unwrap()
            .len();
        assert_eq!(size, FETCHED_UNASKED + 1);
    }

    #[tokio::test]
    async fn a_desk_with_sharing_off_takes_nothing_and_the_paste_is_still_pressed() {
        let (mut here, mut there) = Desk::pair();
        here.rules.there.clipboard = false;
        here.clipboard.copy(text("not for them"));
        there.clipboard.copy(text("theirs"));
        here.focus(true).await;
        here.paste(Some("not for them")).await;
        settle(&mut here, &mut there).await;
        assert_eq!(there.pasted(), Some(text("theirs")));
        assert_eq!(here.clipboard.reads(), 0, "nor is it looked at");

        // Whatever the controller believes, the host goes by its own setting.
        here.rules.there.clipboard = true;
        there.rules.here.clipboard = false;
        here.clipboard.copy(picture());
        here.focus(false).await;
        here.focus(true).await;
        settle(&mut here, &mut there).await;
        assert_eq!(there.clipboard.content(), Some(text("theirs")));
    }

    #[tokio::test]
    async fn files_stay_where_they_are_while_files_are_switched_off() {
        let (mut here, mut there) = Desk::pair();
        let file = here.file("a.txt", b"x");
        here.clipboard.copy(Content::Files(vec![file.clone()]));
        here.rules.there.files = false;
        here.paste(None).await;
        settle(&mut here, &mut there).await;
        assert!(here.said("has files switched off"));
        assert!(there.typed.is_empty(), "it would paste something else");

        here.rules.there.files = true;
        there.rules.here.files = false;
        here.clipboard.copy(Content::Files(vec![file]));
        here.paste(None).await;
        settle(&mut here, &mut there).await;
        assert_eq!(there.clipboard.content(), None);
        assert!(there.typed.is_empty());
        let last = here.notes().into_iter().rev().find_map(|n| match n {
            Note::Row(row) => Some(row.phase),
            _ => None,
        });
        assert!(last.is_some_and(|phase| phase.is_failure()));
    }

    /// Lets both desks go on until the first bytes of something come in at
    /// `there`, and returns what it is.
    async fn until_bytes_come(here: &mut Desk, there: &mut Desk) -> Uuid {
        loop {
            tokio::select! {
                Some((_, event)) = here.events.recv() => {
                    let todo = event.tell(&mut here.exchange, here.rules, Instant::now());
                    here.run(todo).await;
                }
                Some((_, event)) = there.events.recv() => {
                    let todo = event.tell(&mut there.exchange, there.rules, Instant::now());
                    there.run(todo).await;
                }
                Some(packet) = here.from_other.recv() => here.packet(packet).await,
                Some(packet) = there.from_other.recv() => {
                    let first = match &packet {
                        Packet::Bulk(id, ..) => Some(*id),
                        Packet::Control(_) => None,
                    };
                    there.packet(packet).await;
                    if let Some(id) = first {
                        return id;
                    }
                }
            }
        }
    }

    fn sets(desk: &Desk) -> usize {
        std::fs::read_dir(desk.folder.path().join("shelf")).map_or(0, Iterator::count)
    }

    /// Whether nothing is left there once the disk has caught up.
    async fn clears(desk: &Desk) -> bool {
        for _ in 0..100 {
            if sets(desk) == 0 {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        false
    }

    #[tokio::test]
    async fn switching_files_off_there_stops_the_ones_on_their_way_in_and_keeps_none() {
        let (mut here, mut there) = Desk::pair();
        let file = here.file("a.bin", &[1; 400_000]);
        here.clipboard.copy(Content::Files(vec![file]));
        here.paste(None).await;
        until_bytes_come(&mut here, &mut there).await;
        assert_eq!(sets(&there), 1);

        there.rules.here.files = false;
        let todo = there.exchange.rules_changed(there.rules);
        there.run(todo).await;
        settle(&mut here, &mut there).await;
        assert!(clears(&there).await, "left on the disk");
        assert_eq!(there.clipboard.content(), None);
        assert!(there.typed.is_empty(), "it would paste something else");
        let last = here.notes().into_iter().rev().find_map(|n| match n {
            Note::Row(row) => Some(row.phase),
            _ => None,
        });
        assert!(
            last.is_some_and(|phase| phase.is_failure()),
            "and it is said"
        );
    }

    #[tokio::test]
    async fn files_that_were_all_there_when_files_were_switched_off_are_not_kept_either() {
        let (mut here, mut there) = Desk::pair();
        let file = here.file("a.txt", b"x");
        here.clipboard.copy(Content::Files(vec![file]));
        here.paste(None).await;
        // The last of them has been checked, and nobody has looked since.
        let done = loop {
            tokio::select! {
                Some((_, event)) = here.events.recv() => {
                    let todo = event.tell(&mut here.exchange, here.rules, Instant::now());
                    here.run(todo).await;
                }
                Some((_, event)) = there.events.recv() => {
                    if matches!(event, Event::Received(..)) {
                        break event;
                    }
                    let todo = event.tell(&mut there.exchange, there.rules, Instant::now());
                    there.run(todo).await;
                }
                Some(packet) = here.from_other.recv() => here.packet(packet).await,
                Some(packet) = there.from_other.recv() => there.packet(packet).await,
            }
        };
        assert_eq!(sets(&there), 1);
        there.rules.here.files = false;
        let todo = done.tell(&mut there.exchange, there.rules, Instant::now());
        there.run(todo).await;
        settle(&mut here, &mut there).await;
        assert!(clears(&there).await, "left on the disk");
        assert_eq!(there.clipboard.content(), None);
        assert!(there.typed.is_empty());
    }

    #[tokio::test]
    async fn a_desk_from_before_all_this_still_gets_text_and_is_offered_nothing() {
        let (mut here, mut there) = Desk::pair();
        here.exchange.peer_takes_offers(false);
        here.clipboard.copy(picture());
        here.focus(true).await;
        settle(&mut here, &mut there).await;
        here.paste(None).await;
        settle(&mut here, &mut there).await;
        assert_eq!(there.clipboard.content(), None);
        assert!(here.said("too old"));

        here.clipboard.copy(text("still works"));
        here.paste(Some("still works")).await;
        settle(&mut here, &mut there).await;
        assert_eq!(there.pasted(), Some(text("still works")));
    }

    #[tokio::test]
    async fn a_cancelled_paste_is_not_pressed_and_leaves_nothing_there() {
        let (mut here, mut there) = Desk::pair();
        let file = here.file("a.bin", &[1; 400_000]);
        here.clipboard.copy(Content::Files(vec![file]));
        here.paste(None).await;
        let id = until_bytes_come(&mut here, &mut there).await;
        let todo = here.exchange.cancel(id).expect("it is one of these");
        here.run(todo).await;
        settle(&mut here, &mut there).await;
        assert!(there.typed.is_empty());
        assert_eq!(there.clipboard.content(), None);
        assert!(clears(&there).await, "left on the disk");
        assert!(here.exchange.cancel(id).is_none());
    }

    /// Plays a peer that keeps to no rules.
    async fn hostile(messages: Vec<Packet>) -> (Desk, Vec<ControlMessage>) {
        async fn quiet(desk: &mut Desk, long: Duration) {
            while let Ok(Some((_, event))) = tokio::time::timeout(long, desk.events.recv()).await {
                let todo = event.tell(&mut desk.exchange, desk.rules, Instant::now());
                desk.run(todo).await;
            }
        }
        let (mut here, mut there) = Desk::pair();
        // One at a time, as they would come, and without a pause in a flood.
        let pause = Duration::from_millis(if messages.len() < 10 { 150 } else { 1 });
        for packet in messages {
            there.packet(packet).await;
            quiet(&mut there, pause).await;
        }
        quiet(&mut there, Duration::from_millis(300)).await;
        let mut answers = Vec::new();
        while let Ok(packet) = here.from_other.try_recv() {
            if let Packet::Control(message) = packet {
                answers.push(message);
            }
        }
        (there, answers)
    }

    fn offer(id: Uuid, content: ClipboardKind, size: u64) -> Packet {
        Packet::Control(ControlMessage::ClipboardOffer(ClipboardOffer {
            id,
            content,
            size,
            items: 1,
            label: "x".into(),
        }))
    }

    fn end(id: Uuid, bytes: &[u8]) -> Packet {
        use sha2::Digest;
        Packet::Control(ControlMessage::ClipboardEnd {
            id,
            sha256: format!("{:x}", sha2::Sha256::digest(bytes)),
        })
    }

    #[tokio::test]
    async fn contents_that_are_not_what_was_offered_never_reach_the_clipboard() {
        let id = Uuid::new_v4();
        let junk = b"not a picture at all".to_vec();
        let size = junk.len() as u64;
        let cases = [
            (
                "a picture that is none",
                vec![
                    offer(id, ClipboardKind::Image, size),
                    Packet::Bulk(id, 0, junk.clone()),
                    end(id, &junk),
                ],
            ),
            (
                "text that is none",
                vec![
                    offer(id, ClipboardKind::Text, 2),
                    Packet::Bulk(id, 0, vec![0xff, 0xfe]),
                    end(id, &[0xff, 0xfe]),
                ],
            ),
            (
                "more than was announced",
                vec![
                    offer(id, ClipboardKind::Text, 4),
                    Packet::Bulk(id, 0, junk.clone()),
                ],
            ),
            (
                "another digest",
                vec![
                    offer(id, ClipboardKind::Text, size),
                    Packet::Bulk(id, 0, junk.clone()),
                    end(id, b"something else"),
                ],
            ),
            (
                "files that are no bundle",
                vec![
                    offer(id, ClipboardKind::Files, size),
                    Packet::Bulk(id, 0, junk.clone()),
                    end(id, &junk),
                ],
            ),
        ];
        for (what, messages) in cases {
            let (desk, answers) = hostile(messages).await;
            assert_eq!(desk.clipboard.content(), None, "{what}");
            assert!(
                answers.contains(&ControlMessage::ClipboardDrop {
                    id,
                    reason: ClipboardRefusal::Failed
                }),
                "{what}: {answers:?}"
            );
        }
    }

    #[tokio::test]
    async fn offers_nobody_may_make_are_refused_before_a_byte_is_taken() {
        let id = Uuid::new_v4();
        for (content, size) in [
            (ClipboardKind::Text, u64::MAX),
            (ClipboardKind::Image, 64 * 1024 * 1024),
            (ClipboardKind::Files, 1 << 60),
            (ClipboardKind::Files, 0),
            (ClipboardKind::Other, 10),
        ] {
            let (_, answers) = hostile(vec![offer(id, content, size)]).await;
            assert!(
                matches!(answers.as_slice(), [ControlMessage::ClipboardDrop { .. }]),
                "{content:?} of {size}: {answers:?}"
            );
        }
        // Bytes nobody asked for, under an id nobody knows.
        let (desk, answers) = hostile(vec![
            Packet::Bulk(id, 0, vec![1; 1000]),
            end(id, b"x"),
            Packet::Control(ControlMessage::ClipboardReady { id }),
            Packet::Control(ControlMessage::ClipboardFetch { id }),
        ])
        .await;
        assert_eq!(desk.clipboard.content(), None);
        assert_eq!(answers.len(), 1, "{answers:?}");
    }

    #[tokio::test]
    async fn a_peer_offering_without_end_is_only_listened_to_so_often() {
        let offers = (0..200)
            .map(|_| offer(Uuid::new_v4(), ClipboardKind::Files, 100))
            .collect();
        let (desk, answers) = hostile(offers).await;
        let fetched = answers
            .iter()
            .filter(|a| matches!(a, ControlMessage::ClipboardFetch { .. }))
            .count();
        assert!((1..=60).contains(&fetched), "{fetched}");
        let shelf = desk.folder.path().join("shelf");
        let left = std::fs::read_dir(&shelf).map_or(0, Iterator::count);
        assert!(left <= 3, "{left} sets on the disk");
    }

    #[tokio::test]
    async fn a_receiver_waits_for_bytes_the_end_overtook_but_not_for_ever() {
        let id = Uuid::new_v4();
        let sink = || Sink::Bytes(ClipboardKind::Text, BytesReceiver::new(id, 4));
        let row = exchange::incoming_row(&ClipboardOffer {
            id,
            content: ClipboardKind::Text,
            size: 4,
            items: 0,
            label: String::new(),
        });
        let sha256 = {
            use sha2::Digest;
            format!("{:x}", sha2::Sha256::digest(b"late"))
        };
        let grace = Duration::from_millis(60);

        let (tx, rx) = mpsc::channel(4);
        tx.send(Inbound::End {
            sha256: sha256.clone(),
        })
        .await
        .unwrap();
        tx.send(Inbound::Chunk {
            seq: 0,
            payload: b"late".to_vec().into(),
        })
        .await
        .unwrap();
        let done = take(sink(), rx, grace, row.clone(), |_| {}).await;
        assert!(matches!(done, Some(Received::Text(t)) if t == "late"));

        let (tx, rx) = mpsc::channel(4);
        tx.send(Inbound::End { sha256 }).await.unwrap();
        let done = take(sink(), rx, grace, row.clone(), |_| {}).await;
        assert!(matches!(done, Some(Received::Failed(_))), "{done:?}");

        let (tx, rx) = mpsc::channel::<Inbound>(4);
        drop(tx);
        assert!(take(sink(), rx, grace, row, |_| {}).await.is_none());
    }
}
