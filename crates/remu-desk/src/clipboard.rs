//! Clipboard sharing during a session, text only.
//!
//! Driven by the controller's own keystrokes, never by polling:
//!
//! - **Paste into the host.** When ⌘/Ctrl+V is forwarded to the host, the
//!   controller sends its clipboard text just ahead of the keystroke, and the
//!   host puts it on its own clipboard before injecting the key. Both travel
//!   on the one ordered control channel, so the paste finds the text there.
//! - **Copy from the host.** When the host injects ⌘/Ctrl+C or X, it reads
//!   its clipboard once, shortly after, and sends back whatever landed there.
//!
//! Polling was the obvious design and the wrong one. macOS 26 raises a
//! "paste from other apps" alert whenever an app reads the general pasteboard
//! without the user asking it to, so a poller would have nagged every few
//! hundred milliseconds. Reading only in answer to a copy or paste the user
//! actually made keeps that to the moments sharing was wanted — and it means
//! nothing the host's own user copies leaks to the controller mid-session.
//!
//! Each side enforces its own "Sync clipboard during sessions" setting on
//! what it sends and what it accepts. A peer's claim about what it allows is
//! advisory; the receiver never trusts it.

use std::sync::mpsc as std_mpsc;
use std::time::Duration;

use remu_proto::{ControlMessage, InputEvent, KeyCode, MAX_CONTROL_MESSAGE_BYTES};
use tokio::sync::oneshot;

/// How long after an injected copy the host reads its clipboard.
///
/// Applications update the clipboard synchronously on ⌘/Ctrl+C, well inside
/// this; the margin covers a busy machine. One read, not a retry loop: on
/// macOS every read of another app's copy can raise the privacy alert.
pub const READ_AFTER_COPY: Duration = Duration::from_millis(400);

/// How long the engine waits for the clipboard to take a pasted text before
/// injecting the paste keystroke anyway.
///
/// Bounded because the wait holds the engine's event loop: a clipboard owner
/// that never answers must not freeze remote input behind it.
pub const SET_TIMEOUT: Duration = Duration::from_millis(500);

/// Why the clipboard could not be used.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ClipboardError {
    /// This machine has no clipboard Remu can reach — a Wayland session with
    /// no X11 fallback, or an app started outside the desktop session.
    #[error("no clipboard is available on this system: {0}")]
    Unavailable(String),
    /// The clipboard exists but refused this operation, typically because
    /// another app held it at that moment.
    #[error("the clipboard refused the operation: {0}")]
    Refused(String),
    /// The clipboard worker is gone, which only happens at shutdown.
    #[error("the clipboard worker has stopped")]
    Stopped,
}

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
/// host to send its clipboard back.
///
/// Both modifiers count because the host's OS is not known to the forwarder:
/// ⌘ copies on macOS and Ctrl on Windows and Linux, and a controller may send
/// either. A Ctrl+C that was not a copy — a terminal's interrupt — reads a
/// clipboard that did not change, and [`EchoGuard`] sends nothing for it.
pub fn is_copy_shortcut(event: &InputEvent) -> bool {
    match event {
        InputEvent::KeyDown { code, modifiers } => {
            matches!(code, KeyCode::C | KeyCode::X) && (modifiers.ctrl || modifiers.meta)
        }
        _ => false,
    }
}

/// Remembers the last text that crossed in either direction, so it is not
/// sent back to where it came from.
///
/// A plain value, not tied to a clipboard, so the rules can be tested without
/// touching the one the developer running the tests is using.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct EchoGuard {
    last: Option<String>,
}

impl EchoGuard {
    /// Records text that is now on both clipboards.
    pub fn synced(&mut self, text: &str) {
        self.last = Some(text.to_owned());
    }

    /// Whether `text` is worth sending: not empty, and not what the other side
    /// already has.
    pub fn worth_sending(&self, text: &str) -> bool {
        !text.is_empty() && self.last.as_deref() != Some(text)
    }
}

enum Request {
    Set {
        text: String,
        done: oneshot::Sender<Result<(), ClipboardError>>,
    },
    Read {
        reply: oneshot::Sender<Result<Option<String>, ClipboardError>>,
    },
}

/// Owns this machine's clipboard on a thread of its own.
///
/// A thread, not the engine's async tasks: an X11 clipboard read can block for
/// seconds while another app answers, and on Windows two threads opening the
/// clipboard at once collide. It also lives as long as the app, not the
/// session, because on Linux the process that set the clipboard is the one
/// that serves it — text copied from the host would vanish from the
/// controller's clipboard the moment a per-session owner exited.
#[derive(Debug, Clone)]
pub struct ClipboardWorker {
    tx: std_mpsc::Sender<Request>,
}

impl ClipboardWorker {
    /// Starts the worker. The OS clipboard is opened on first use, so a
    /// machine that never shares one never touches it.
    pub fn spawn() -> Self {
        let (tx, rx) = std_mpsc::channel::<Request>();
        let spawned = std::thread::Builder::new()
            .name("remu-clipboard".into())
            .spawn(move || serve(rx));
        if let Err(err) = spawned {
            // Every request then answers `Stopped`, which is the truth.
            tracing::error!(%err, "could not start the clipboard thread");
        }
        Self { tx }
    }

    /// Puts `text` on the clipboard, waiting at most `timeout` for it to land.
    pub async fn set(&self, text: String, timeout: Duration) -> Result<(), ClipboardError> {
        let (done, answer) = oneshot::channel();
        self.tx
            .send(Request::Set { text, done })
            .map_err(|_| ClipboardError::Stopped)?;
        match tokio::time::timeout(timeout, answer).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(ClipboardError::Stopped),
            Err(_) => Err(ClipboardError::Refused(format!(
                "no answer within {} ms",
                timeout.as_millis()
            ))),
        }
    }

    /// Reads the clipboard's text. `None` when it holds none — empty, or an
    /// image or file list, which are not shared.
    pub async fn read(&self) -> Result<Option<String>, ClipboardError> {
        let (reply, answer) = oneshot::channel();
        self.tx
            .send(Request::Read { reply })
            .map_err(|_| ClipboardError::Stopped)?;
        answer.await.unwrap_or(Err(ClipboardError::Stopped))
    }
}

/// The worker's loop. Ends when every [`ClipboardWorker`] handle is dropped.
fn serve(rx: std_mpsc::Receiver<Request>) {
    let mut clipboard: Option<arboard::Clipboard> = None;
    while let Ok(request) = rx.recv() {
        match request {
            Request::Set { text, done } => {
                let result = open(&mut clipboard).and_then(|c| {
                    c.set_text(text)
                        .map_err(|err| ClipboardError::Refused(err.to_string()))
                });
                let _ = done.send(result);
            }
            Request::Read { reply } => {
                let result = open(&mut clipboard).and_then(|c| match c.get_text() {
                    Ok(text) => Ok(Some(text)),
                    // Empty, or not text: nothing to share, and not a failure.
                    Err(arboard::Error::ContentNotAvailable) => Ok(None),
                    Err(err) => Err(ClipboardError::Refused(err.to_string())),
                });
                let _ = reply.send(result);
            }
        }
    }
}

/// Opens the clipboard on first use, keeping it open after that.
fn open(slot: &mut Option<arboard::Clipboard>) -> Result<&mut arboard::Clipboard, ClipboardError> {
    if slot.is_none() {
        let clipboard = arboard::Clipboard::new()
            .map_err(|err| ClipboardError::Unavailable(err.to_string()))?;
        *slot = Some(clipboard);
    }
    slot.as_mut()
        .ok_or_else(|| ClipboardError::Unavailable("the clipboard did not open".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use remu_proto::KeyModifiers;

    fn key_down(code: KeyCode, modifiers: KeyModifiers) -> InputEvent {
        InputEvent::KeyDown { code, modifiers }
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

    #[test]
    fn text_is_not_sent_back_to_the_side_it_came_from() {
        let mut guard = EchoGuard::default();
        assert!(guard.worth_sending("from the host"));
        guard.synced("from the host");
        assert!(!guard.worth_sending("from the host"));
        assert!(guard.worth_sending("something new"));
    }

    #[test]
    fn an_empty_clipboard_is_never_worth_sending() {
        assert!(!EchoGuard::default().worth_sending(""));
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
    #[test]
    #[ignore = "overwrites the system clipboard; run with --ignored"]
    fn the_worker_round_trips_text_through_the_system_clipboard() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("a test runtime");
        runtime.block_on(async {
            let worker = ClipboardWorker::spawn();
            let probe = format!("remu clipboard round trip {}", std::process::id());
            worker
                .set(probe.clone(), SET_TIMEOUT)
                .await
                .expect("the clipboard takes text");
            assert_eq!(worker.read().await.expect("reads back"), Some(probe));
        });
    }
}
