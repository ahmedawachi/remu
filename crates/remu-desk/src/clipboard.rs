//! This desk's end of the clipboard: one thread that owns it, and remembers
//! what it saw there.
//!
//! What crosses to the other desk, and when, is decided in
//! [`crate::exchange`]. This is only about looking.
//!
//! **Looking is not free.** Since macOS 15.4 a Mac can ask its user every time
//! a program reads what another one copied. So the clipboard is read once per
//! change and never on a clock: the system says for nothing whether it changed,
//! and an unchanged one is answered from memory. Where macOS has said it will
//! ask, it is not read at all until the user presses the paste shortcut in the
//! other desk's window, which macOS counts as asking for it. Text then is not
//! even read a second time, because the window was already given it.

use std::sync::mpsc as std_mpsc;
use std::time::{Duration, Instant};

use remu_clipboard::{Clipboard, Reading, System};
use remu_proto::{ControlMessage, InputEvent, KeyCode, MAX_CONTROL_MESSAGE_BYTES};
use tokio::sync::oneshot;

pub use remu_clipboard::{ClipboardError, Content, Fingerprint, Picture};

/// How long after an injected copy the host looks at its clipboard.
///
/// Applications update the clipboard synchronously on ⌘/Ctrl+C, well inside
/// this; the margin covers a busy machine. One look, not a retry loop.
pub const READ_AFTER_COPY: Duration = Duration::from_millis(400);

/// How long the engine waits for the clipboard to take a pasted text before
/// injecting the paste keystroke anyway.
///
/// Bounded because the wait holds the engine's event loop: a clipboard owner
/// that never answers must not freeze remote input behind it.
pub const SET_TIMEOUT: Duration = Duration::from_millis(500);

/// How long the count of changes may take to include one made here.
const COUNTED_WITHIN: Duration = Duration::from_millis(200);

/// Whether `text` fits the control channel as a clipboard message.
///
/// Measured on the serialized message, as the channel measures it. The raw
/// length is checked first so a multi-megabyte copy is refused without being
/// serialized: escaping can only make it longer.
pub fn fits_control_channel(text: &str) -> bool {
    if text.len() > MAX_CONTROL_MESSAGE_BYTES {
        return false;
    }
    let message = ControlMessage::Clipboard {
        text: text.to_owned(),
    };
    serde_json::to_vec(&message).is_ok_and(|json| json.len() <= MAX_CONTROL_MESSAGE_BYTES)
}

/// Whether an injected key event is a copy or cut shortcut, the cue for the
/// host to look at its clipboard.
///
/// Both modifiers count: ⌘ copies on macOS and Ctrl on Windows and Linux, and
/// a controller may send either. A Ctrl+C that was not a copy — a terminal's
/// interrupt — finds a clipboard that did not change, and nothing is sent.
pub fn is_copy_shortcut(event: &InputEvent) -> bool {
    match event {
        InputEvent::KeyDown { code, modifiers } => {
            matches!(code, KeyCode::C | KeyCode::X) && (modifiers.ctrl || modifiers.meta)
        }
        _ => false,
    }
}

/// Something found on, or put on, the clipboard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub content: Content,
    pub mark: Mark,
}

/// Which contents, and which time they were copied: copying the same text
/// again is something new. The number is `None` on a system that counts no
/// changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mark {
    pub fingerprint: Fingerprint,
    pub change: Option<u64>,
}

/// What a look at the clipboard came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Look {
    Found(Found),
    /// Nothing there, or nothing Remu shares.
    Nothing,
    /// Not looked at, because macOS would have asked the user about it.
    WouldAsk,
}

enum Request {
    Change(oneshot::Sender<Option<u64>>),
    Look {
        asked: bool,
        given: Option<String>,
        reply: oneshot::Sender<Result<Look, ClipboardError>>,
    },
    Put {
        content: Content,
        done: oneshot::Sender<Result<Mark, ClipboardError>>,
    },
}

/// Owns this machine's clipboard on a thread of its own.
///
/// A thread, not the engine's async tasks: an X11 clipboard read can block for
/// seconds while another app answers, a Mac's for as long as its user takes to
/// answer the question about it, and on Windows two threads opening the
/// clipboard at once collide. It also lives as long as the app, not the
/// session, because on Linux the process that set the clipboard is the one
/// that serves it — text copied from the host would vanish from the
/// controller's clipboard the moment a per-session owner exited.
#[derive(Debug, Clone)]
pub struct ClipboardWorker {
    tx: std_mpsc::Sender<Request>,
}

impl ClipboardWorker {
    /// Starts the worker on this computer's clipboard. It is opened on first
    /// use, so a machine that never shares one never touches it.
    pub fn spawn() -> Self {
        Self::with(System::new())
    }

    /// Starts the worker on `clipboard`.
    pub fn with(clipboard: impl Clipboard + 'static) -> Self {
        let (tx, rx) = std_mpsc::channel::<Request>();
        let spawned = std::thread::Builder::new()
            .name("remu-clipboard".into())
            .spawn(move || serve(clipboard, &rx));
        if let Err(err) = spawned {
            // Every request then answers `Stopped`, which is the truth.
            tracing::error!(%err, "could not start the clipboard thread");
        }
        Self { tx }
    }

    /// The system's count of changes, or `None` where it keeps none.
    pub async fn change(&self) -> Option<u64> {
        let (reply, answer) = oneshot::channel();
        self.tx.send(Request::Change(reply)).ok()?;
        answer.await.ok().flatten()
    }

    /// What is on the clipboard.
    ///
    /// `asked` when the user has just asked for it, by a paste or a menu. Only
    /// then is it read where macOS would ask. `given` is the text the window
    /// was handed with that paste.
    pub async fn look(&self, asked: bool, given: Option<String>) -> Result<Look, ClipboardError> {
        let (reply, answer) = oneshot::channel();
        self.tx
            .send(Request::Look {
                asked,
                given,
                reply,
            })
            .map_err(|_| ClipboardError::Stopped)?;
        answer.await.unwrap_or(Err(ClipboardError::Stopped))
    }

    /// Puts `content` on the clipboard.
    pub async fn put(&self, content: Content) -> Result<Mark, ClipboardError> {
        let (done, answer) = oneshot::channel();
        self.tx
            .send(Request::Put { content, done })
            .map_err(|_| ClipboardError::Stopped)?;
        answer.await.unwrap_or(Err(ClipboardError::Stopped))
    }

    /// [`put`](Self::put), waiting at most `timeout` for it to land.
    pub async fn put_within(
        &self,
        content: Content,
        timeout: Duration,
    ) -> Result<Mark, ClipboardError> {
        tokio::time::timeout(timeout, self.put(content))
            .await
            .unwrap_or_else(|_| {
                Err(ClipboardError::Refused(format!(
                    "no answer within {} ms",
                    timeout.as_millis()
                )))
            })
    }
}

/// The worker's loop. Ends when every [`ClipboardWorker`] handle is dropped.
fn serve(mut clipboard: impl Clipboard, requests: &std_mpsc::Receiver<Request>) {
    let mut known: Option<Known> = None;
    while let Ok(request) = requests.recv() {
        match request {
            Request::Change(reply) => {
                let _ = reply.send(clipboard.change());
            }
            Request::Look {
                asked,
                given,
                reply,
            } => {
                let _ = reply.send(look(&mut clipboard, &mut known, asked, given));
            }
            Request::Put { content, done } => {
                // Asked first also so that somebody is counting by then.
                let before = clipboard.change();
                let result = clipboard.write(&content).map(|()| {
                    let mark = Mark {
                        fingerprint: content.fingerprint(),
                        change: change_after(&mut clipboard, before),
                    };
                    known = Some(Known {
                        change: mark.change,
                        what: Ok(Found { content, mark }),
                    });
                    mark
                });
                let _ = done.send(result);
            }
        }
    }
}

/// The count of changes once it includes the one just made here.
///
/// macOS and Windows count as they write. An X server tells whoever is
/// counting, over another connection, a moment later. The count from before
/// that would make this desk's own doing look like something new was copied,
/// and it would be sent back to where it came from.
fn change_after(clipboard: &mut impl Clipboard, before: Option<u64>) -> Option<u64> {
    let until = Instant::now() + COUNTED_WITHIN;
    loop {
        let change = clipboard.change();
        if change.is_none() || change != before || Instant::now() >= until {
            return change;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// What the clipboard held at this count of changes. A failure too: text too
/// large to share is not read again each time a window is clicked.
struct Known {
    change: Option<u64>,
    what: Result<Found, ClipboardError>,
}

fn look(
    clipboard: &mut impl Clipboard,
    known: &mut Option<Known>,
    asked: bool,
    given: Option<String>,
) -> Result<Look, ClipboardError> {
    // Counted before reading: a change in between is then noticed next time,
    // instead of being taken for what was read.
    let change = clipboard.change();
    if let Some(known) = known
        .as_ref()
        .filter(|k| change.is_some() && k.change == change)
    {
        return known.what.clone().map(Look::Found);
    }
    let asks = clipboard.reading() == Reading::Asks;
    if asks && !asked {
        return Ok(Look::WouldAsk);
    }
    // The names of copied files come along as text, so what the window was
    // given only stands for the whole when there are no files.
    let files = clipboard.kinds().is_none_or(|kinds| kinds.files);
    let read = match given {
        Some(text) if asks && !files => Ok(Some(Content::Text(text))),
        _ => clipboard.read(),
    };
    let what = match read {
        Ok(None) => {
            *known = None;
            return Ok(Look::Nothing);
        }
        Ok(Some(content)) => Ok(Found {
            mark: Mark {
                fingerprint: content.fingerprint(),
                change,
            },
            content,
        }),
        // Another program had it open: worth another try.
        Err(err @ (ClipboardError::Refused(_) | ClipboardError::Unavailable(_))) => {
            *known = None;
            return Err(err);
        }
        Err(err) => Err(err),
    };
    *known = Some(Known {
        change,
        what: what.clone(),
    });
    what.map(Look::Found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use remu_clipboard::fake::FakeClipboard;
    use remu_proto::KeyModifiers;
    use std::path::PathBuf;

    fn key_down(code: KeyCode, modifiers: KeyModifiers) -> InputEvent {
        InputEvent::KeyDown { code, modifiers }
    }

    fn text(t: &str) -> Content {
        Content::Text(t.into())
    }

    fn found(look: Result<Look, ClipboardError>) -> Found {
        match look {
            Ok(Look::Found(found)) => found,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn copy_and_cut_with_either_command_modifier_ask_for_the_hosts_clipboard() {
        let ctrl = KeyModifiers {
            ctrl: true,
            ..KeyModifiers::default()
        };
        let meta = KeyModifiers {
            meta: true,
            ..KeyModifiers::default()
        };
        for code in [KeyCode::C, KeyCode::X] {
            assert!(is_copy_shortcut(&key_down(code, ctrl)));
            assert!(is_copy_shortcut(&key_down(code, meta)));
        }
    }

    #[test]
    fn typing_the_letters_or_releasing_the_shortcut_asks_for_nothing() {
        let ctrl = KeyModifiers {
            ctrl: true,
            ..KeyModifiers::default()
        };
        assert!(!is_copy_shortcut(&key_down(
            KeyCode::C,
            KeyModifiers::default()
        )));
        assert!(!is_copy_shortcut(&InputEvent::KeyUp {
            code: KeyCode::C,
            modifiers: ctrl,
        }));
        // Paste is the controller's cue to send, not the host's to read.
        assert!(!is_copy_shortcut(&key_down(KeyCode::V, ctrl)));
    }

    #[tokio::test]
    async fn an_unchanged_clipboard_is_never_read_twice() {
        let clipboard = FakeClipboard::new();
        let worker = ClipboardWorker::with(clipboard.clone());
        clipboard.copy(text("one"));
        for _ in 0..5 {
            assert_eq!(found(worker.look(false, None).await).content, text("one"));
        }
        assert_eq!(clipboard.reads(), 1);

        let before = found(worker.look(false, None).await).mark;
        clipboard.copy(text("one"));
        let again = found(worker.look(false, None).await).mark;
        assert_eq!(again.fingerprint, before.fingerprint);
        assert_ne!(again, before, "copied again is something new");
        assert_eq!(clipboard.reads(), 2);
    }

    #[tokio::test]
    async fn what_was_put_there_is_known_without_reading_it_back() {
        let clipboard = FakeClipboard::new();
        clipboard.asks(true);
        let worker = ClipboardWorker::with(clipboard.clone());
        let mark = worker.put(text("from the other desk")).await.unwrap();
        assert_eq!(found(worker.look(false, None).await).mark, mark);
        assert_eq!(clipboard.reads(), 0);
        assert_eq!(worker.change().await, mark.change);
    }

    #[tokio::test]
    async fn a_system_that_counts_late_does_not_make_what_was_put_there_look_new() {
        let late = Duration::from_millis(40);
        let clipboard = FakeClipboard::that_counts_after(late);
        let worker = ClipboardWorker::with(clipboard.clone());
        let mark = worker.put(text("from the other desk")).await.unwrap();
        tokio::time::sleep(late * 3).await;
        assert_eq!(worker.change().await, mark.change);
        assert_eq!(found(worker.look(false, None).await).mark, mark);
        assert_eq!(clipboard.reads(), 0);
    }

    #[tokio::test]
    async fn one_that_counts_nothing_in_time_is_waited_for_only_so_long() {
        let clipboard = FakeClipboard::that_counts_after(Duration::from_secs(60));
        let worker = ClipboardWorker::with(clipboard);
        let put = worker.put_within(text("x"), SET_TIMEOUT).await;
        assert!(put.is_ok(), "a paste is waiting behind it: {put:?}");
    }

    #[tokio::test]
    async fn where_macos_would_ask_nothing_is_read_until_the_user_pastes() {
        let clipboard = FakeClipboard::new();
        clipboard.asks(true);
        let worker = ClipboardWorker::with(clipboard.clone());
        clipboard.copy(text("a password"));
        assert_eq!(worker.look(false, None).await, Ok(Look::WouldAsk));
        assert_eq!(clipboard.reads(), 0);

        // The window was given the text with the paste, so nobody is asked.
        let pasted = worker.look(true, Some("a password".into())).await;
        assert_eq!(found(pasted).content, text("a password"));
        assert_eq!(clipboard.reads(), 0);

        // Files come with their names as text, and are not that text.
        let files = Content::Files(vec![PathBuf::from("/tmp/report.pdf")]);
        clipboard.copy(files.clone());
        let pasted = worker.look(true, Some("report.pdf".into())).await;
        assert_eq!(found(pasted).content, files);
        assert_eq!(clipboard.reads(), 1);
    }

    #[tokio::test]
    async fn text_too_large_to_share_is_read_once_and_not_kept() {
        let clipboard = FakeClipboard::new();
        let worker = ClipboardWorker::with(clipboard.clone());
        clipboard.copy(text(&"log ".repeat(5 * 1024 * 1024)));
        for _ in 0..3 {
            assert_eq!(
                worker.look(false, None).await,
                Err(ClipboardError::TextTooLarge)
            );
        }
        assert_eq!(clipboard.reads(), 1);
    }

    #[tokio::test]
    async fn a_system_that_counts_no_changes_is_read_and_compared() {
        let clipboard = FakeClipboard::that_does_not_count();
        let worker = ClipboardWorker::with(clipboard.clone());
        assert_eq!(worker.look(false, None).await, Ok(Look::Nothing));
        clipboard.copy(text("one"));
        let first = found(worker.look(false, None).await).mark;
        assert_eq!(found(worker.look(false, None).await).mark, first);
        clipboard.copy(text("two"));
        assert_ne!(found(worker.look(false, None).await).mark, first);
        assert_eq!(worker.change().await, None);
    }

    #[test]
    fn clipboard_text_fits_until_its_serialized_message_passes_the_limit() {
        assert!(fits_control_channel("a short copy"));
        assert!(fits_control_channel(""));
        // The envelope takes a few dozen bytes, so text of the limit's length
        // itself cannot fit.
        assert!(!fits_control_channel(
            &"a".repeat(MAX_CONTROL_MESSAGE_BYTES)
        ));
        assert!(fits_control_channel(
            &"a".repeat(MAX_CONTROL_MESSAGE_BYTES - 64)
        ));
    }

    #[test]
    fn escaping_counts_against_the_limit() {
        // Raw length a sixth of the limit; escaped, six bytes a character.
        let text = "\u{1}".repeat(MAX_CONTROL_MESSAGE_BYTES / 6 + 1);
        assert!(text.len() < MAX_CONTROL_MESSAGE_BYTES);
        assert!(!fits_control_channel(&text));
    }

    #[test]
    fn a_multi_megabyte_copy_is_refused_without_serializing_it() {
        assert!(!fits_control_channel(&"x".repeat(16 * 1024 * 1024)));
    }

    /// Writes the real clipboard of the machine running it, so it is ignored
    /// by default. It deliberately does not save and restore what was there:
    /// reading another app's copy is the one thing that raises macOS's paste
    /// alert, and this test only ever reads back text it wrote itself.
    #[tokio::test]
    #[ignore = "overwrites the system clipboard; run with --ignored"]
    async fn the_worker_round_trips_text_through_the_system_clipboard() {
        let worker = ClipboardWorker::spawn();
        let probe = text(&format!("remu clipboard round trip {}", std::process::id()));
        worker
            .put_within(probe.clone(), SET_TIMEOUT)
            .await
            .expect("the clipboard takes text");
        // A second worker has nothing in memory, so this one really reads.
        let other = ClipboardWorker::spawn();
        assert_eq!(found(other.look(true, None).await).content, probe);
    }
}
