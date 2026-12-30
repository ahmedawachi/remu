//! File transfer, between the engine in `remu-session` and the UI.
//!
//! The engine moves bytes and checks them. What it leaves to the application
//! is everything a peer can get wrong on purpose — duplicate ids, answers for
//! files never offered, floods of offers, chunks before an accept, an
//! end-of-file before its bytes — and the bookkeeping of which transfer is
//! where. That lives here, in [`Transfers`], as plain data with no network
//! and no disk, so each hostile case can be tested on its own. The two tasks
//! that do touch the disk, [`send_file`] and [`receive_file`], take a
//! [`BulkSink`] and a channel rather than a peer connection, for the same
//! reason.
//!
//! The runtime owns one [`Transfers`] per session, answers the peer's file
//! messages through it, and spawns the tasks it hands out.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use remu_proto::{sanitize_filename, ControlMessage, Settings, TransferError};
use remu_session::transfer::{
    BulkSink, CancelToken, FileReceiver, FileSender, TransferProgress, TransferState,
};
use remu_session::SessionError;
use tokio::sync::{mpsc, Semaphore};
use uuid::Uuid;

use crate::state::{TransferPhase, TransferRow};

/// Outgoing files announced to the other desk and not yet finished.
///
/// Picking a folder's worth of files must not put fifty prompts in front of
/// the other desk's user at once, nor trip its limit below. The rest wait as
/// "queued" and are announced as earlier ones finish.
pub const MAX_ANNOUNCED: usize = 8;

/// Incoming offers and transfers one desk holds open at once.
///
/// Twice the sender's window, so a well-behaved sender's file that has just
/// finished — and is still being verified here — never tips an honest peer
/// over. Past it, offers are declined rather than stacked up for a user to
/// wade through, each one a row and, once accepted, an open file.
pub const MAX_OPEN_INCOMING: usize = 16;

/// Offers one session will consider at all. Past this every offer is
/// declined, however many earlier ones finished: a peer that sends and
/// cancels in a loop would otherwise never run out.
pub const MAX_OFFERS_PER_SESSION: usize = 256;

/// How long a receiver waits for the last chunks once the sender has said it
/// is finished.
///
/// The end-of-file message travels on the control channel and the chunks on
/// the bulk channel, and the two are ordered separately, so the end routinely
/// overtakes the final chunks. Waiting a while for them is normal; waiting
/// forever would keep a partial file open for a sender that has gone.
pub const FINISH_GRACE: Duration = Duration::from_secs(30);

/// The fastest a single transfer's progress reaches the UI.
///
/// The engine reports every 16 KiB chunk. Passed straight through, a fast
/// transfer repaints the window per chunk and crowds the update queue.
pub const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

/// Chunks queued between the engine and the task writing a file to disk.
///
/// A mebibyte, the same as the sender's high-water mark. When it is full the
/// engine waits, the bulk channel stops being read, and the transport's flow
/// control slows the sender, so a slow disk costs throughput, not memory.
pub const INBOX_CHUNKS: usize = 64;

/// Why received files could not be given a place to go.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DestinationError {
    /// No folder is configured and the system reports no Downloads folder.
    #[error(
        "no download folder is set and this system does not report one; choose one in Settings"
    )]
    NoDownloadFolder,
    /// A folder relative to the home folder was configured, and there is no
    /// home folder to resolve it against.
    #[error("the download folder {0:?} is relative, and this system reports no home folder")]
    NoHome(String),
}

/// Where received files are saved.
///
/// The configured folder when there is one, with a leading `~` and any
/// relative path read from the home folder — a free-text field gets typed
/// into, and a path relative to wherever the app happened to start would put
/// files somewhere nobody would look. Otherwise the system's Downloads folder,
/// as the setting promises. The folder is created if it is missing.
pub fn download_dir(settings: &Settings) -> Result<PathBuf, DestinationError> {
    let dirs = directories::UserDirs::new();
    let home = dirs.as_ref().map(|d| d.home_dir().to_path_buf());
    let downloads = dirs
        .as_ref()
        .and_then(|d| d.download_dir().map(Path::to_path_buf));
    resolve(
        settings.download_dir.trim(),
        home.as_deref(),
        downloads.as_deref(),
    )
}

/// [`download_dir`] with the system folders passed in, so it can be tested
/// without the machine's own.
fn resolve(
    configured: &str,
    home: Option<&Path>,
    downloads: Option<&Path>,
) -> Result<PathBuf, DestinationError> {
    if configured.is_empty() {
        return downloads
            .map(Path::to_path_buf)
            .ok_or(DestinationError::NoDownloadFolder);
    }
    let from_home = |rest: &str| {
        home.map(|h| h.join(rest))
            .ok_or_else(|| DestinationError::NoHome(configured.to_owned()))
    };
    if configured == "~" {
        return from_home("");
    }
    if let Some(rest) = configured
        .strip_prefix("~/")
        .or_else(|| configured.strip_prefix("~\\"))
    {
        return from_home(rest);
    }
    let path = PathBuf::from(configured);
    if path.is_absolute() {
        Ok(path)
    } else {
        from_home(configured)
    }
}

/// Lets a transfer's progress through at most every [`PROGRESS_INTERVAL`].
///
/// Only progress goes through it. A change of phase is reported directly, so
/// a row can never be left showing a state it has moved past.
#[derive(Debug, Default)]
pub struct ProgressGate {
    last: Option<Instant>,
}

impl ProgressGate {
    pub fn admit(&mut self, now: Instant) -> bool {
        let pass = self
            .last
            .is_none_or(|at| now.saturating_duration_since(at) >= PROGRESS_INTERVAL);
        if pass {
            self.last = Some(now);
        }
        pass
    }
}

/// What to tell the other desk when receiving a file failed.
pub fn wire_reason(err: &SessionError) -> TransferError {
    match err {
        SessionError::ChecksumMismatch { .. } => TransferError::ChecksumMismatch,
        SessionError::ChunkOutOfOrder { .. }
        | SessionError::TransferOversized { .. }
        | SessionError::TransferTruncated { .. } => TransferError::Malformed,
        SessionError::Io { .. } | SessionError::NoFreeFilename { .. } => TransferError::WriteFailed,
        _ => TransferError::Cancelled,
    }
}

/// A transfer failure in words for this desk's user. The one place they are
/// written.
pub fn failure_text(err: &SessionError) -> String {
    match err {
        // The OS message, not the path: the row already names the file, and
        // the path of a hidden temporary would only confuse.
        SessionError::Io { source, .. } => source.to_string(),
        SessionError::ChecksumMismatch { .. } => {
            "the bytes that arrived do not match the sender's checksum".into()
        }
        SessionError::TransferTruncated {
            received, declared, ..
        } => format!(
            "the sender stopped at {} of {}",
            crate::widgets::format_bytes(*received),
            crate::widgets::format_bytes(*declared)
        ),
        SessionError::TransferOversized { .. } => "the sender sent more than it announced".into(),
        SessionError::ChunkOutOfOrder { .. } => "the sender's data arrived out of sequence".into(),
        SessionError::NoFreeFilename { .. } => {
            "no unused file name is left for it in the download folder".into()
        }
        SessionError::ChannelNotOpen { .. } | SessionError::Closed => "the session closed".into(),
        other => other.to_string(),
    }
}

/// A row for the UI.
pub fn row(
    transfer_id: Uuid,
    name: &str,
    size: u64,
    transferred: u64,
    outgoing: bool,
    phase: TransferPhase,
) -> TransferRow {
    TransferRow {
        transfer_id,
        name: name.to_owned(),
        size,
        transferred,
        outgoing,
        phase,
    }
}

fn row_from_progress(progress: &TransferProgress) -> TransferRow {
    row(
        progress.transfer_id,
        &progress.name,
        progress.size,
        progress.transferred,
        progress.outgoing,
        TransferPhase::Active,
    )
}

/// What the engine hands the task writing an incoming file. There is no
/// "cancel": dropping the sender is the cancel, so a session that ends
/// cancels every write without being told to.
#[derive(Debug)]
pub enum Inbound {
    Chunk { seq: u64, payload: Bytes },
    End { sha256: String },
}

/// A transfer task's result, for the engine to act on.
#[derive(Debug)]
pub enum TransferDone {
    /// Every byte of an outgoing file is on the bulk channel; the message is
    /// the `file-end` to send after them.
    Streamed {
        transfer_id: Uuid,
        result: Result<ControlMessage, SessionError>,
    },
    /// An incoming file was verified and saved, or failed.
    Received {
        transfer_id: Uuid,
        result: Result<PathBuf, SessionError>,
    },
}

/// What to do about a file the other desk offered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OfferVerdict {
    /// Ask this desk's user, or accept it straight away where that applies.
    Prompt,
    /// Answer with this refusal.
    Refuse(TransferError),
    /// Say nothing: the id is already in use, so the offer is either a
    /// duplicate or an attempt to write into another transfer's file.
    Ignore,
}

/// How far a transfer had got when it was ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndedStage {
    /// Outgoing and still queued: the other desk has never heard of it.
    NotAnnounced,
    /// Announced, with no answer yet.
    AwaitingAnswer,
    /// Accepted; bytes may be moving.
    Moving,
}

/// A transfer that was just taken off the books.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ended {
    pub name: String,
    pub size: u64,
    pub outgoing: bool,
    pub stage: EndedStage,
}

#[derive(Debug)]
struct Outgoing {
    name: String,
    size: u64,
    cancel: CancelToken,
    stage: OutStage,
}

#[derive(Debug)]
enum OutStage {
    Queued(FileSender),
    Announced(FileSender),
    Accepted,
}

#[derive(Debug)]
struct Incoming {
    name: String,
    size: u64,
    stage: InStage,
}

#[derive(Debug)]
enum InStage {
    Offered,
    Receiving(mpsc::Sender<Inbound>),
}

/// One session's transfers, in both directions.
///
/// A finished transfer is removed, so however long a session runs and
/// whatever a peer sends, the maps hold only what is live — plus the names of
/// files already sent, which the receiver can still report as damaged.
#[derive(Debug)]
pub struct Transfers {
    outgoing: HashMap<Uuid, Outgoing>,
    /// Outgoing ids not yet announced, in the order they were picked.
    queued: VecDeque<Uuid>,
    sent: HashMap<Uuid, (String, u64)>,
    incoming: HashMap<Uuid, Incoming>,
    offers_seen: usize,
    refusal_reported: bool,
    /// One permit: files stream one at a time, in the order they were
    /// accepted, so the first file picked is the first to land rather than
    /// every file crawling in together.
    stream_gate: Arc<Semaphore>,
}

impl Default for Transfers {
    fn default() -> Self {
        Self {
            outgoing: HashMap::new(),
            queued: VecDeque::new(),
            sent: HashMap::new(),
            incoming: HashMap::new(),
            offers_seen: 0,
            refusal_reported: false,
            stream_gate: Arc::new(Semaphore::new(1)),
        }
    }
}

impl Transfers {
    pub fn new() -> Self {
        Self::default()
    }

    /// Takes a file to send. It is announced by [`announce_ready`](Self::announce_ready).
    pub fn queue(&mut self, sender: FileSender) -> TransferRow {
        let id = sender.transfer_id();
        let (name, size) = (sender.name().to_owned(), sender.size());
        let queued = row(id, &name, size, 0, true, TransferPhase::Queued);
        self.outgoing.insert(
            id,
            Outgoing {
                name,
                size,
                cancel: sender.cancel_token(),
                stage: OutStage::Queued(sender),
            },
        );
        self.queued.push_back(id);
        queued
    }

    /// Announces queued files while the window has room, oldest first.
    /// Returns each `file-meta` to send and the row to show once it is sent.
    pub fn announce_ready(&mut self) -> Vec<(ControlMessage, TransferRow)> {
        let mut announced = Vec::new();
        while self.in_window() < MAX_ANNOUNCED {
            let Some(id) = self.queued.pop_front() else {
                break;
            };
            let Some(entry) = self.outgoing.get_mut(&id) else {
                continue;
            };
            let stage = std::mem::replace(&mut entry.stage, OutStage::Accepted);
            entry.stage = match stage {
                OutStage::Queued(sender) => {
                    announced.push((
                        sender.file_meta(),
                        row(id, &entry.name, entry.size, 0, true, TransferPhase::Waiting),
                    ));
                    OutStage::Announced(sender)
                }
                other => other,
            };
        }
        announced
    }

    fn in_window(&self) -> usize {
        self.outgoing
            .values()
            .filter(|o| !matches!(o.stage, OutStage::Queued(_)))
            .count()
    }

    /// The other desk accepted an announced file: the sender to stream it
    /// with, once. An id that was never announced, or was already accepted,
    /// starts nothing.
    pub fn accepted(&mut self, id: Uuid) -> Option<(FileSender, CancelToken)> {
        let entry = self.outgoing.get_mut(&id)?;
        if !matches!(entry.stage, OutStage::Announced(_)) {
            return None;
        }
        match std::mem::replace(&mut entry.stage, OutStage::Accepted) {
            OutStage::Announced(sender) => Some((sender, entry.cancel.clone())),
            other => {
                entry.stage = other;
                None
            }
        }
    }

    /// The name and size of an outgoing file, for its row.
    pub fn outgoing_row(&self, id: Uuid, phase: TransferPhase) -> Option<TransferRow> {
        self.outgoing
            .get(&id)
            .map(|o| row(id, &o.name, o.size, 0, true, phase))
    }

    /// Decides what to do about an offer from the other desk. `allow_files`
    /// is this desk's own setting: what the peer claims is never consulted.
    pub fn offer(&mut self, id: Uuid, name: &str, size: u64, allow_files: bool) -> OfferVerdict {
        if self.knows(id) {
            return OfferVerdict::Ignore;
        }
        self.offers_seen += 1;
        if !allow_files {
            return OfferVerdict::Refuse(TransferError::NotPermitted);
        }
        if self.offers_seen > MAX_OFFERS_PER_SESSION || self.incoming.len() >= MAX_OPEN_INCOMING {
            return OfferVerdict::Refuse(TransferError::Declined);
        }
        self.incoming.insert(
            id,
            Incoming {
                name: sanitize_filename(name),
                size,
                stage: InStage::Offered,
            },
        );
        OfferVerdict::Prompt
    }

    fn knows(&self, id: Uuid) -> bool {
        self.outgoing.contains_key(&id)
            || self.incoming.contains_key(&id)
            || self.sent.contains_key(&id)
    }

    /// The row for an offer [`offer`](Self::offer) just took.
    pub fn offered_row(&self, id: Uuid) -> Option<TransferRow> {
        match self.incoming.get(&id) {
            Some(
                i @ Incoming {
                    stage: InStage::Offered,
                    ..
                },
            ) => Some(row(id, &i.name, i.size, 0, false, TransferPhase::Offered)),
            _ => None,
        }
    }

    /// Takes an offer off the books to answer it: its sanitized name and
    /// declared size. Only an offer still waiting for an answer.
    pub fn take_offer(&mut self, id: Uuid) -> Option<(String, u64)> {
        if !matches!(
            self.incoming.get(&id),
            Some(Incoming {
                stage: InStage::Offered,
                ..
            })
        ) {
            return None;
        }
        self.incoming.remove(&id).map(|i| (i.name, i.size))
    }

    /// Records an accepted offer, with the inbox of the task writing it.
    pub fn begin_receiving(
        &mut self,
        id: Uuid,
        name: String,
        size: u64,
        inbox: mpsc::Sender<Inbound>,
    ) {
        self.incoming.insert(
            id,
            Incoming {
                name,
                size,
                stage: InStage::Receiving(inbox),
            },
        );
    }

    /// Where an incoming chunk or end-of-file goes. Nothing for an id that is
    /// unknown, outgoing, or not yet accepted: bytes for a file this desk
    /// never agreed to take are not written anywhere.
    pub fn inbox(&self, id: Uuid) -> Option<mpsc::Sender<Inbound>> {
        match self.incoming.get(&id) {
            Some(Incoming {
                stage: InStage::Receiving(inbox),
                ..
            }) => Some(inbox.clone()),
            _ => None,
        }
    }

    pub fn is_outgoing(&self, id: Uuid) -> bool {
        self.outgoing.contains_key(&id)
    }

    pub fn is_incoming(&self, id: Uuid) -> bool {
        self.incoming.contains_key(&id)
    }

    /// Takes a live transfer off the books, stopping it: an outgoing stream's
    /// token is tripped, and an incoming file's inbox is dropped, which makes
    /// its writer remove the partial file.
    pub fn end(&mut self, id: Uuid) -> Option<Ended> {
        if let Some(out) = self.outgoing.remove(&id) {
            out.cancel.cancel();
            self.queued.retain(|queued| *queued != id);
            let stage = match out.stage {
                OutStage::Queued(_) => EndedStage::NotAnnounced,
                OutStage::Announced(_) => EndedStage::AwaitingAnswer,
                OutStage::Accepted => EndedStage::Moving,
            };
            return Some(Ended {
                name: out.name,
                size: out.size,
                outgoing: true,
                stage,
            });
        }
        let inc = self.incoming.remove(&id)?;
        let stage = match inc.stage {
            InStage::Offered => EndedStage::AwaitingAnswer,
            InStage::Receiving(_) => EndedStage::Moving,
        };
        Some(Ended {
            name: inc.name,
            size: inc.size,
            outgoing: false,
            stage,
        })
    }

    /// An outgoing stream finished: takes it off the books, if it is still
    /// on them and was really streaming.
    pub fn stream_done(&mut self, id: Uuid) -> Option<(String, u64)> {
        if !matches!(
            self.outgoing.get(&id),
            Some(Outgoing {
                stage: OutStage::Accepted,
                ..
            })
        ) {
            return None;
        }
        self.outgoing.remove(&id).map(|o| (o.name, o.size))
    }

    /// Remembers a file whose every byte has left, for a late failure report.
    pub fn mark_sent(&mut self, id: Uuid, name: String, size: u64) {
        self.sent.insert(id, (name, size));
    }

    /// A file already sent, once.
    pub fn take_sent(&mut self, id: Uuid) -> Option<(String, u64)> {
        self.sent.remove(&id)
    }

    pub fn gate(&self) -> Arc<Semaphore> {
        Arc::clone(&self.stream_gate)
    }

    /// True the first time it is asked in a session, so a refusal the user
    /// did nothing to cause is mentioned once rather than per file.
    pub fn first_refusal(&mut self) -> bool {
        !std::mem::replace(&mut self.refusal_reported, true)
    }

    /// Stops everything at the end of the session: every outgoing stream,
    /// including those still waiting for their turn, which find the gate
    /// closed.
    pub fn shutdown(&self) {
        for out in self.outgoing.values() {
            out.cancel.cancel();
        }
        self.stream_gate.close();
    }
}

/// Streams one accepted file, waiting its turn at `gate` first.
///
/// Reports only progress; the finished transfer goes back through `done`, and
/// the engine decides what the row says once `file-end` is actually on the
/// wire. A transfer cancelled while it waited its turn sends nothing and
/// reports nothing, since whoever cancelled it already said so.
pub async fn send_file<S>(
    sender: FileSender,
    cancel: CancelToken,
    sink: Arc<S>,
    gate: Arc<Semaphore>,
    mut progress: impl FnMut(TransferRow) + Send,
    done: mpsc::UnboundedSender<TransferDone>,
) where
    S: BulkSink + ?Sized,
{
    let Ok(_turn) = gate.acquire_owned().await else {
        return;
    };
    if cancel.is_cancelled() {
        return;
    }
    let mut thinned = ProgressGate::default();
    let mut report = |p: TransferProgress| {
        if p.state == TransferState::Active && thinned.admit(Instant::now()) {
            progress(row_from_progress(&p));
        }
    };
    let result = sender.stream(&*sink, &mut report).await;
    let _ = done.send(TransferDone::Streamed {
        transfer_id: sender.transfer_id(),
        result: result.map(|sha256| sender.file_end(sha256)),
    });
}

/// Writes one incoming file from its inbox, on a task of its own so a slow
/// disk never holds up the engine for longer than a full inbox.
///
/// The end-of-file can arrive before the last chunks; the digest is held
/// until the declared size is in, for up to `grace` after the last thing
/// that arrived. A closed inbox means the transfer was cancelled or the
/// session ended: the partial file is removed and nothing is reported, since
/// whoever closed it already said so.
pub async fn receive_file(
    mut file: FileReceiver,
    mut inbox: mpsc::Receiver<Inbound>,
    grace: Duration,
    mut progress: impl FnMut(TransferRow) + Send,
    done: mpsc::UnboundedSender<TransferDone>,
) {
    let transfer_id = file.transfer_id();
    let mut thinned = ProgressGate::default();
    let mut digest: Option<String> = None;
    loop {
        if let Some(sha256) = digest.as_deref() {
            if file.received() == file.size() {
                let result = file.finish(sha256).await;
                let _ = done.send(TransferDone::Received {
                    transfer_id,
                    result,
                });
                return;
            }
        }

        let next = if digest.is_some() {
            match tokio::time::timeout(grace, inbox.recv()).await {
                Ok(next) => next,
                Err(_) => {
                    // The bytes the sender announced never came. `finish`
                    // says so as a truncation and removes the partial file.
                    let result = file.finish(digest.as_deref().unwrap_or_default()).await;
                    let _ = done.send(TransferDone::Received {
                        transfer_id,
                        result,
                    });
                    return;
                }
            }
        } else {
            inbox.recv().await
        };

        match next {
            None => {
                file.discard().await;
                return;
            }
            Some(Inbound::Chunk { seq, payload }) => {
                if let Err(err) = file.write_chunk(seq, &payload).await {
                    file.discard().await;
                    let _ = done.send(TransferDone::Received {
                        transfer_id,
                        result: Err(err),
                    });
                    return;
                }
                if thinned.admit(Instant::now()) {
                    progress(row(
                        transfer_id,
                        file.name(),
                        file.size(),
                        file.received(),
                        false,
                        TransferPhase::Active,
                    ));
                }
            }
            // The first digest is the promise; a second one changes nothing.
            Some(Inbound::End { sha256 }) => {
                if digest.is_none() {
                    digest = Some(sha256);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use parking_lot::Mutex;
    use sha2::Digest;

    fn home() -> PathBuf {
        PathBuf::from(if cfg!(windows) {
            r"C:\Users\ana"
        } else {
            "/home/ana"
        })
    }

    fn downloads() -> PathBuf {
        home().join("Downloads")
    }

    #[test]
    fn an_empty_setting_means_the_system_downloads_folder() {
        assert_eq!(
            resolve("", Some(&home()), Some(&downloads())),
            Ok(downloads())
        );
    }

    #[test]
    fn with_no_downloads_folder_and_nothing_set_it_says_so_instead_of_guessing() {
        assert_eq!(
            resolve("", Some(&home()), None),
            Err(DestinationError::NoDownloadFolder)
        );
    }

    #[test]
    fn a_tilde_path_is_read_from_the_home_folder() {
        assert_eq!(
            resolve("~/Remu inbox", Some(&home()), None),
            Ok(home().join("Remu inbox"))
        );
        assert_eq!(resolve("~", Some(&home()), None), Ok(home().join("")));
    }

    #[test]
    fn a_relative_path_is_read_from_the_home_folder_not_the_working_directory() {
        assert_eq!(
            resolve("Received", Some(&home()), None),
            Ok(home().join("Received"))
        );
    }

    #[test]
    fn a_relative_path_with_no_home_folder_is_refused() {
        assert_eq!(
            resolve("Received", None, None),
            Err(DestinationError::NoHome("Received".into()))
        );
    }

    #[test]
    fn an_absolute_path_is_used_as_it_is() {
        let absolute = downloads().join("From Remu");
        let text = absolute.to_string_lossy().into_owned();
        assert_eq!(resolve(&text, None, None), Ok(absolute));
    }

    #[test]
    fn the_first_progress_update_always_goes_through_and_later_ones_at_most_ten_times_a_second() {
        let start = Instant::now();
        let mut gate = ProgressGate::default();
        assert!(gate.admit(start));
        assert!(!gate.admit(start + Duration::from_millis(50)));
        assert!(!gate.admit(start + Duration::from_millis(99)));
        assert!(gate.admit(start + Duration::from_millis(100)));
        assert!(!gate.admit(start + Duration::from_millis(150)));
    }

    #[test]
    fn every_receive_failure_maps_to_a_wire_reason_the_protocol_has() {
        let id = Uuid::nil();
        assert_eq!(
            wire_reason(&SessionError::ChecksumMismatch {
                transfer_id: id,
                expected: "a".into(),
                computed: "b".into(),
            }),
            TransferError::ChecksumMismatch
        );
        for err in [
            SessionError::ChunkOutOfOrder {
                transfer_id: id,
                expected: 1,
                got: 5,
            },
            SessionError::TransferOversized {
                transfer_id: id,
                received: 10,
                declared: 5,
            },
            SessionError::TransferTruncated {
                transfer_id: id,
                received: 1,
                declared: 5,
            },
        ] {
            assert_eq!(wire_reason(&err), TransferError::Malformed, "{err}");
        }
        let disk_full = SessionError::Io {
            path: "/home/ana/Downloads/.remu-x.part".into(),
            source: std::io::Error::other("No space left on device"),
        };
        assert_eq!(wire_reason(&disk_full), TransferError::WriteFailed);
        assert_eq!(
            wire_reason(&SessionError::NoFreeFilename {
                name: "a".into(),
                dir: "b".into(),
            }),
            TransferError::WriteFailed
        );

        let text = failure_text(&disk_full);
        assert!(text.contains("No space left on device"), "{text}");
        assert!(
            !text.contains(".part"),
            "the temporary's path leaked: {text}"
        );
    }

    fn sender_for(dir: &Path, name: &str, bytes: &[u8]) -> FileSender {
        let path = dir.join(name);
        std::fs::write(&path, bytes).expect("write a file to send");
        tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("a runtime")
            .block_on(FileSender::open(&path))
            .expect("open it")
    }

    fn queued(transfers: &mut Transfers, dir: &Path, n: usize) -> Vec<Uuid> {
        (0..n)
            .map(|i| {
                let sender = sender_for(dir, &format!("file-{i}.txt"), b"x");
                let id = sender.transfer_id();
                transfers.queue(sender);
                id
            })
            .collect()
    }

    fn meta_id(message: &ControlMessage) -> Uuid {
        match message {
            ControlMessage::FileMeta { transfer_id, .. } => *transfer_id,
            other => panic!("expected a file-meta, got {other:?}"),
        }
    }

    #[test]
    fn an_offer_is_refused_as_not_permitted_when_file_transfer_is_off() {
        let mut transfers = Transfers::new();
        let id = Uuid::new_v4();
        assert_eq!(
            transfers.offer(id, "a.txt", 1, false),
            OfferVerdict::Refuse(TransferError::NotPermitted)
        );
        assert!(!transfers.is_incoming(id));
        assert!(transfers.first_refusal());
        assert!(!transfers.first_refusal(), "said once per session");
    }

    #[test]
    fn a_second_offer_with_an_id_already_in_use_is_ignored_without_disturbing_the_first() {
        let mut transfers = Transfers::new();
        let id = Uuid::new_v4();
        assert_eq!(
            transfers.offer(id, "real.pdf", 10, true),
            OfferVerdict::Prompt
        );
        assert_eq!(
            transfers.offer(id, "evil.exe", 99, true),
            OfferVerdict::Ignore
        );
        assert_eq!(transfers.take_offer(id), Some(("real.pdf".into(), 10)));
    }

    #[test]
    fn an_offer_reusing_one_of_our_own_outgoing_ids_is_ignored() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut transfers = Transfers::new();
        let id = queued(&mut transfers, dir.path(), 1)[0];
        assert_eq!(transfers.announce_ready().len(), 1);
        assert_eq!(transfers.offer(id, "x", 1, true), OfferVerdict::Ignore);
        assert!(transfers.is_outgoing(id));
        assert!(
            transfers.accepted(id).is_some(),
            "the outgoing entry is untouched"
        );
    }

    #[test]
    fn an_offered_name_is_sanitized_before_anyone_sees_it() {
        let mut transfers = Transfers::new();
        let id = Uuid::new_v4();
        transfers.offer(id, "../../invoice\u{202E}fdp.exe", 1, true);
        let row = transfers.offered_row(id).expect("an offered row");
        assert_eq!(row.name, "invoicefdp.exe");
        assert_eq!(row.phase, TransferPhase::Offered);
        assert!(!row.outgoing);
    }

    #[test]
    fn offers_beyond_the_open_limit_are_declined() {
        let mut transfers = Transfers::new();
        for _ in 0..MAX_OPEN_INCOMING {
            assert_eq!(
                transfers.offer(Uuid::new_v4(), "a", 1, true),
                OfferVerdict::Prompt
            );
        }
        assert_eq!(
            transfers.offer(Uuid::new_v4(), "a", 1, true),
            OfferVerdict::Refuse(TransferError::Declined)
        );
    }

    #[test]
    fn offers_past_the_per_session_limit_are_declined_even_after_earlier_ones_finish() {
        let mut transfers = Transfers::new();
        for _ in 0..MAX_OFFERS_PER_SESSION {
            let id = Uuid::new_v4();
            assert_eq!(transfers.offer(id, "a", 1, true), OfferVerdict::Prompt);
            assert!(transfers.end(id).is_some());
        }
        assert!(transfers.incoming.is_empty() && transfers.outgoing.is_empty());
        assert_eq!(
            transfers.offer(Uuid::new_v4(), "a", 1, true),
            OfferVerdict::Refuse(TransferError::Declined)
        );
    }

    #[test]
    fn a_chunk_for_an_unknown_or_not_yet_accepted_transfer_has_nowhere_to_go() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut transfers = Transfers::new();
        assert!(transfers.inbox(Uuid::new_v4()).is_none());

        let offered = Uuid::new_v4();
        transfers.offer(offered, "a", 1, true);
        assert!(transfers.inbox(offered).is_none(), "offered, not accepted");

        let outgoing = queued(&mut transfers, dir.path(), 1)[0];
        transfers.announce_ready();
        assert!(transfers.inbox(outgoing).is_none(), "our own file");

        let (name, size) = transfers.take_offer(offered).expect("the offer");
        let (tx, _rx) = mpsc::channel(1);
        transfers.begin_receiving(offered, name, size, tx);
        assert!(transfers.inbox(offered).is_some());
    }

    #[test]
    fn an_accept_for_an_incoming_or_unknown_id_starts_no_stream() {
        let mut transfers = Transfers::new();
        let offered = Uuid::new_v4();
        transfers.offer(offered, "a", 1, true);
        assert!(transfers.accepted(offered).is_none());
        assert!(transfers.accepted(Uuid::new_v4()).is_none());
    }

    #[test]
    fn a_second_accept_for_the_same_transfer_starts_no_second_stream() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut transfers = Transfers::new();
        let id = queued(&mut transfers, dir.path(), 1)[0];
        transfers.announce_ready();
        assert!(transfers.accepted(id).is_some());
        assert!(transfers.accepted(id).is_none());
    }

    #[test]
    fn an_accept_for_a_file_not_yet_announced_starts_nothing() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut transfers = Transfers::new();
        let id = queued(&mut transfers, dir.path(), 1)[0];
        assert!(transfers.accepted(id).is_none(), "still queued");
    }

    #[test]
    fn picking_more_files_than_the_window_announces_only_the_first_eight() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut transfers = Transfers::new();
        let ids = queued(&mut transfers, dir.path(), 12);
        let announced = transfers.announce_ready();
        let announced_ids: Vec<Uuid> = announced.iter().map(|(m, _)| meta_id(m)).collect();
        assert_eq!(
            announced_ids,
            ids[..MAX_ANNOUNCED].to_vec(),
            "in pick order"
        );
        assert!(announced
            .iter()
            .all(|(_, r)| r.phase == TransferPhase::Waiting && r.outgoing));
        assert!(transfers.announce_ready().is_empty(), "the window is full");
    }

    #[test]
    fn a_finished_outgoing_transfer_lets_the_next_queued_file_be_announced() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut transfers = Transfers::new();
        let ids = queued(&mut transfers, dir.path(), MAX_ANNOUNCED + 2);
        transfers.announce_ready();

        assert!(transfers.end(ids[0]).is_some());
        let next = transfers.announce_ready();
        assert_eq!(next.len(), 1);
        assert_eq!(meta_id(&next[0].0), ids[MAX_ANNOUNCED]);

        assert!(transfers.accepted(ids[1]).is_some());
        assert_eq!(
            transfers.stream_done(ids[1]),
            Some(("file-1.txt".into(), 1))
        );
        let next = transfers.announce_ready();
        assert_eq!(meta_id(&next[0].0), ids[MAX_ANNOUNCED + 1]);
    }

    #[test]
    fn a_queued_file_cancelled_before_its_turn_is_never_announced() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut transfers = Transfers::new();
        let ids = queued(&mut transfers, dir.path(), MAX_ANNOUNCED + 1);
        transfers.announce_ready();
        let ended = transfers.end(ids[MAX_ANNOUNCED]).expect("queued");
        assert_eq!(ended.stage, EndedStage::NotAnnounced);
        transfers.end(ids[0]);
        assert!(transfers.announce_ready().is_empty());
    }

    #[test]
    fn ending_a_transfer_says_how_far_it_had_got() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut transfers = Transfers::new();
        let ids = queued(&mut transfers, dir.path(), 2);
        transfers.announce_ready();
        transfers.accepted(ids[1]);
        assert_eq!(
            transfers.end(ids[0]).map(|e| e.stage),
            Some(EndedStage::AwaitingAnswer)
        );
        assert_eq!(
            transfers.end(ids[1]).map(|e| e.stage),
            Some(EndedStage::Moving)
        );
        assert_eq!(transfers.end(ids[1]), None, "already off the books");

        let offered = Uuid::new_v4();
        transfers.offer(offered, "in.txt", 3, true);
        let ended = transfers.end(offered).expect("offered");
        assert_eq!(
            (ended.stage, ended.outgoing),
            (EndedStage::AwaitingAnswer, false)
        );
    }

    #[test]
    fn a_stream_that_was_cancelled_does_not_finish_as_sent() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut transfers = Transfers::new();
        let id = queued(&mut transfers, dir.path(), 1)[0];
        transfers.announce_ready();
        let (_, cancel) = transfers.accepted(id).expect("accepted");
        transfers.end(id);
        assert!(cancel.is_cancelled(), "ending it trips the stream's token");
        assert_eq!(transfers.stream_done(id), None);
    }

    #[test]
    fn a_cancel_that_arrives_after_the_file_was_sent_can_still_fail_it() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut transfers = Transfers::new();
        let id = queued(&mut transfers, dir.path(), 1)[0];
        transfers.announce_ready();
        transfers.accepted(id);
        let (name, size) = transfers.stream_done(id).expect("streamed");
        transfers.mark_sent(id, name, size);
        assert_eq!(transfers.take_sent(id), Some(("file-0.txt".into(), 1)));
        assert_eq!(transfers.take_sent(id), None);
    }

    #[test]
    fn shutting_down_trips_every_outgoing_cancel_token_and_closes_the_stream_gate() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut transfers = Transfers::new();
        let ids = queued(&mut transfers, dir.path(), 3);
        transfers.announce_ready();
        let (_, streaming) = transfers.accepted(ids[0]).expect("accepted");
        transfers.shutdown();
        assert!(streaming.is_cancelled());
        assert!(transfers.outgoing.values().all(|o| o.cancel.is_cancelled()));
        assert!(matches!(
            transfers.gate().try_acquire_owned(),
            Err(tokio::sync::TryAcquireError::Closed)
        ));
    }

    // --- the tasks ---

    fn done_channel() -> (
        mpsc::UnboundedSender<TransferDone>,
        mpsc::UnboundedReceiver<TransferDone>,
    ) {
        mpsc::unbounded_channel()
    }

    fn sha256_hex(bytes: &[u8]) -> String {
        hex_string(&sha2::Sha256::digest(bytes))
    }

    fn hex_string(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    fn entries(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .expect("read the dir")
            .map(|e| {
                e.expect("an entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        names.sort();
        names
    }

    async fn received(
        done: &mut mpsc::UnboundedReceiver<TransferDone>,
    ) -> Result<PathBuf, SessionError> {
        match tokio::time::timeout(Duration::from_secs(5), done.recv()).await {
            Ok(Some(TransferDone::Received { result, .. })) => result,
            other => panic!("expected a receive result, got {other:?}"),
        }
    }

    fn chunks(bytes: &[u8], size: usize) -> Vec<Inbound> {
        bytes
            .chunks(size)
            .enumerate()
            .map(|(seq, c)| Inbound::Chunk {
                seq: seq as u64,
                payload: Bytes::copy_from_slice(c),
            })
            .collect()
    }

    #[tokio::test]
    async fn file_end_arriving_before_the_last_chunk_still_lands_the_file() {
        let dir = tempfile::tempdir().expect("temp dir");
        let bytes: Vec<u8> = (0..3_000u32).map(|n| n as u8).collect();
        let id = Uuid::new_v4();
        let file = FileReceiver::create(dir.path(), id, "late.bin", bytes.len() as u64)
            .await
            .expect("create");
        let (inbox, rx) = mpsc::channel(INBOX_CHUNKS);
        let (done_tx, mut done) = done_channel();
        tokio::spawn(receive_file(file, rx, FINISH_GRACE, |_| {}, done_tx));

        let mut parts = chunks(&bytes, 1_000).into_iter();
        inbox.send(parts.next().unwrap()).await.unwrap();
        inbox
            .send(Inbound::End {
                sha256: sha256_hex(&bytes),
            })
            .await
            .unwrap();
        for part in parts {
            inbox.send(part).await.unwrap();
        }

        let path = received(&mut done).await.expect("saved");
        assert_eq!(std::fs::read(&path).expect("read back"), bytes);
        assert_eq!(
            entries(dir.path()),
            vec!["late.bin".to_string()],
            "no .part left"
        );
    }

    #[tokio::test]
    async fn file_end_with_the_bytes_never_following_fails_as_truncated_after_the_grace_period() {
        let dir = tempfile::tempdir().expect("temp dir");
        let bytes = vec![7u8; 3_000];
        let file = FileReceiver::create(dir.path(), Uuid::new_v4(), "stalled.bin", 3_000)
            .await
            .expect("create");
        let (inbox, rx) = mpsc::channel(INBOX_CHUNKS);
        let (done_tx, mut done) = done_channel();
        tokio::spawn(receive_file(
            file,
            rx,
            Duration::from_millis(50),
            |_| {},
            done_tx,
        ));

        inbox.send(chunks(&bytes, 1_000).remove(0)).await.unwrap();
        inbox
            .send(Inbound::End {
                sha256: sha256_hex(&bytes),
            })
            .await
            .unwrap();

        let err = received(&mut done).await.expect_err("never completed");
        assert!(
            matches!(err, SessionError::TransferTruncated { .. }),
            "{err}"
        );
        assert!(
            entries(dir.path()).is_empty(),
            "the partial file is removed"
        );
        drop(inbox);
    }

    #[tokio::test]
    async fn a_declared_size_larger_than_what_is_sent_fails_and_leaves_no_partial_file() {
        let dir = tempfile::tempdir().expect("temp dir");
        let sent = vec![1u8; 4_000];
        let file = FileReceiver::create(dir.path(), Uuid::new_v4(), "short.bin", 10_000)
            .await
            .expect("create");
        let (inbox, rx) = mpsc::channel(INBOX_CHUNKS);
        let (done_tx, mut done) = done_channel();
        tokio::spawn(receive_file(
            file,
            rx,
            Duration::from_millis(50),
            |_| {},
            done_tx,
        ));
        for part in chunks(&sent, 1_000) {
            inbox.send(part).await.unwrap();
        }
        inbox
            .send(Inbound::End {
                sha256: sha256_hex(&sent),
            })
            .await
            .unwrap();

        let err = received(&mut done).await.expect_err("short");
        assert!(
            matches!(err, SessionError::TransferTruncated { .. }),
            "{err}"
        );
        assert!(entries(dir.path()).is_empty());
    }

    #[tokio::test]
    async fn an_out_of_order_chunk_fails_the_transfer_and_removes_the_partial_file() {
        let dir = tempfile::tempdir().expect("temp dir");
        let file = FileReceiver::create(dir.path(), Uuid::new_v4(), "x.bin", 2_000)
            .await
            .expect("create");
        let (inbox, rx) = mpsc::channel(INBOX_CHUNKS);
        let (done_tx, mut done) = done_channel();
        tokio::spawn(receive_file(file, rx, FINISH_GRACE, |_| {}, done_tx));
        let mut parts = chunks(&[0u8; 2_000], 1_000);
        inbox.send(parts.remove(1)).await.unwrap();

        let err = received(&mut done).await.expect_err("out of order");
        assert!(matches!(err, SessionError::ChunkOutOfOrder { .. }), "{err}");
        assert!(entries(dir.path()).is_empty());
    }

    #[tokio::test]
    async fn bytes_past_the_declared_size_fail_the_transfer() {
        let dir = tempfile::tempdir().expect("temp dir");
        let file = FileReceiver::create(dir.path(), Uuid::new_v4(), "x.bin", 10)
            .await
            .expect("create");
        let (inbox, rx) = mpsc::channel(INBOX_CHUNKS);
        let (done_tx, mut done) = done_channel();
        tokio::spawn(receive_file(file, rx, FINISH_GRACE, |_| {}, done_tx));
        inbox
            .send(Inbound::Chunk {
                seq: 0,
                payload: Bytes::from(vec![0u8; 16]),
            })
            .await
            .unwrap();

        let err = received(&mut done).await.expect_err("oversized");
        assert!(
            matches!(err, SessionError::TransferOversized { .. }),
            "{err}"
        );
        assert!(entries(dir.path()).is_empty(), "nothing is published");
    }

    #[tokio::test]
    async fn a_second_end_of_file_does_not_replace_the_first_digest() {
        let dir = tempfile::tempdir().expect("temp dir");
        let bytes = b"hello, remu".to_vec();
        let file = FileReceiver::create(dir.path(), Uuid::new_v4(), "x.txt", bytes.len() as u64)
            .await
            .expect("create");
        let (inbox, rx) = mpsc::channel(INBOX_CHUNKS);
        let (done_tx, mut done) = done_channel();
        tokio::spawn(receive_file(file, rx, FINISH_GRACE, |_| {}, done_tx));
        inbox
            .send(Inbound::End {
                sha256: sha256_hex(&bytes),
            })
            .await
            .unwrap();
        inbox
            .send(Inbound::End {
                sha256: sha256_hex(b"something else"),
            })
            .await
            .unwrap();
        for part in chunks(&bytes, 4) {
            inbox.send(part).await.unwrap();
        }
        let path = received(&mut done).await.expect("the first digest held");
        assert_eq!(std::fs::read(path).unwrap(), bytes);
    }

    #[tokio::test]
    async fn closing_the_inbox_mid_transfer_removes_the_partial_file_and_reports_nothing() {
        let dir = tempfile::tempdir().expect("temp dir");
        let file = FileReceiver::create(dir.path(), Uuid::new_v4(), "x.bin", 2_000)
            .await
            .expect("create");
        let (inbox, rx) = mpsc::channel(INBOX_CHUNKS);
        let (done_tx, mut done) = done_channel();
        let writer = tokio::spawn(receive_file(file, rx, FINISH_GRACE, |_| {}, done_tx));
        inbox
            .send(chunks(&[0u8; 2_000], 1_000).remove(0))
            .await
            .unwrap();
        drop(inbox);

        tokio::time::timeout(Duration::from_secs(5), writer)
            .await
            .expect("the writer stops")
            .expect("and does not panic");
        assert!(done.try_recv().is_err(), "nothing reported");
        assert!(entries(dir.path()).is_empty(), "the .part file is gone");
    }

    #[tokio::test]
    async fn receiving_reports_progress_as_it_goes() {
        let dir = tempfile::tempdir().expect("temp dir");
        let bytes = vec![3u8; 2_000];
        let file = FileReceiver::create(dir.path(), Uuid::new_v4(), "x.bin", 2_000)
            .await
            .expect("create");
        let (inbox, rx) = mpsc::channel(INBOX_CHUNKS);
        let (done_tx, mut done) = done_channel();
        let rows = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&rows);
        tokio::spawn(receive_file(
            file,
            rx,
            FINISH_GRACE,
            move |r| seen.lock().push(r),
            done_tx,
        ));
        for part in chunks(&bytes, 1_000) {
            inbox.send(part).await.unwrap();
        }
        inbox
            .send(Inbound::End {
                sha256: sha256_hex(&bytes),
            })
            .await
            .unwrap();
        received(&mut done).await.expect("saved");
        let rows = rows.lock();
        let first = rows.first().expect("at least one progress row");
        assert_eq!(first.phase, TransferPhase::Active);
        assert!(!first.outgoing);
        assert_eq!(first.transferred, 1_000);
    }

    /// Records what was sent, as the bulk channel would carry it.
    #[derive(Default)]
    struct RecordingSink {
        chunks: Mutex<Vec<(Uuid, u64, Vec<u8>)>>,
    }

    #[async_trait::async_trait]
    impl BulkSink for RecordingSink {
        async fn send_bulk(
            &self,
            transfer_id: Uuid,
            seq: u64,
            payload: &[u8],
        ) -> Result<(), SessionError> {
            self.chunks
                .lock()
                .push((transfer_id, seq, payload.to_vec()));
            // Give the other stream a chance to interleave, if it could.
            tokio::task::yield_now().await;
            Ok(())
        }

        fn buffered_bulk_bytes(&self) -> usize {
            0
        }
    }

    async fn open_sender(dir: &Path, name: &str, bytes: &[u8]) -> FileSender {
        let path = dir.join(name);
        tokio::fs::write(&path, bytes).await.expect("write");
        FileSender::open(&path).await.expect("open")
    }

    #[tokio::test]
    async fn a_send_cancelled_while_queued_behind_another_sends_no_bytes() {
        let dir = tempfile::tempdir().expect("temp dir");
        let sender = open_sender(dir.path(), "waiting.bin", &[1u8; 5_000]).await;
        let cancel = sender.cancel_token();
        let sink = Arc::new(RecordingSink::default());
        let gate = Arc::new(Semaphore::new(1));
        let held = Arc::clone(&gate)
            .acquire_owned()
            .await
            .expect("hold the gate");
        let (done_tx, mut done) = done_channel();
        let task = tokio::spawn(send_file(
            sender,
            cancel.clone(),
            Arc::clone(&sink),
            gate,
            |_| {},
            done_tx,
        ));

        cancel.cancel();
        drop(held);
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("the task ends")
            .expect("without panicking");
        assert!(sink.chunks.lock().is_empty(), "no bytes left");
        assert!(done.try_recv().is_err(), "nothing reported");
    }

    #[tokio::test]
    async fn a_send_whose_gate_closes_before_its_turn_sends_nothing() {
        let dir = tempfile::tempdir().expect("temp dir");
        let sender = open_sender(dir.path(), "never.bin", &[1u8; 10]).await;
        let cancel = sender.cancel_token();
        let sink = Arc::new(RecordingSink::default());
        let gate = Arc::new(Semaphore::new(1));
        gate.close();
        let (done_tx, mut done) = done_channel();
        send_file(sender, cancel, Arc::clone(&sink), gate, |_| {}, done_tx).await;
        assert!(sink.chunks.lock().is_empty());
        assert!(done.try_recv().is_err());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn outgoing_streams_run_one_at_a_time() {
        let dir = tempfile::tempdir().expect("temp dir");
        let first = open_sender(dir.path(), "a.bin", &[0xAA; 200_000]).await;
        let second = open_sender(dir.path(), "b.bin", &[0xBB; 200_000]).await;
        let (first_id, second_id) = (first.transfer_id(), second.transfer_id());
        let sink = Arc::new(RecordingSink::default());
        let gate = Arc::new(Semaphore::new(1));
        let (done_tx, mut done) = done_channel();

        let tasks = [first, second].map(|sender| {
            let cancel = sender.cancel_token();
            tokio::spawn(send_file(
                sender,
                cancel,
                Arc::clone(&sink),
                Arc::clone(&gate),
                |_| {},
                done_tx.clone(),
            ))
        });
        for task in tasks {
            task.await.expect("a stream finished");
        }

        for _ in 0..2 {
            match done.recv().await {
                Some(TransferDone::Streamed { result, .. }) => {
                    assert!(matches!(result, Ok(ControlMessage::FileEnd { .. })));
                }
                other => panic!("unexpected {other:?}"),
            }
        }
        let order: Vec<Uuid> = sink.chunks.lock().iter().map(|(id, ..)| *id).collect();
        let switches = order.windows(2).filter(|w| w[0] != w[1]).count();
        assert_eq!(switches, 1, "the two files' chunks were interleaved");
        assert!(order.contains(&first_id) && order.contains(&second_id));
    }

    #[tokio::test]
    async fn a_streamed_file_ends_with_the_digest_of_what_was_sent() {
        let dir = tempfile::tempdir().expect("temp dir");
        let bytes: Vec<u8> = (0..50_000u32).map(|n| (n % 251) as u8).collect();
        let sender = open_sender(dir.path(), "c.bin", &bytes).await;
        let id = sender.transfer_id();
        let cancel = sender.cancel_token();
        let sink = Arc::new(RecordingSink::default());
        let (done_tx, mut done) = done_channel();
        let rows = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&rows);
        send_file(
            sender,
            cancel,
            Arc::clone(&sink),
            Arc::new(Semaphore::new(1)),
            move |r| seen.lock().push(r),
            done_tx,
        )
        .await;

        match done.recv().await {
            Some(TransferDone::Streamed {
                transfer_id,
                result: Ok(ControlMessage::FileEnd { sha256, .. }),
            }) => {
                assert_eq!(transfer_id, id);
                assert_eq!(sha256, sha256_hex(&bytes));
            }
            other => panic!("unexpected {other:?}"),
        }
        let sent: Vec<u8> = sink
            .chunks
            .lock()
            .iter()
            .flat_map(|(.., c)| c.clone())
            .collect();
        assert_eq!(sent, bytes);
        assert!(
            rows.lock()
                .iter()
                .all(|r| r.phase == TransferPhase::Active && r.outgoing),
            "only progress is reported; the engine words the ending"
        );
    }
}
