//! Small keyed records with an expiry, kept across restarts.
//!
//! Everything lives in memory and every read is answered from there. The disk
//! holds an append-only log that rebuilds the memory at start: one record per
//! line, each line led by a checksum of itself, a later line winning over an
//! earlier one with the same key.
//!
//! What the file must never do is come back with *less* than it was told to
//! keep and say nothing: a forgotten binding is a desk ID anyone can take. So
//! damage anywhere but in an unfinished last write stops the relay from
//! starting, and a write that fails is reported to whoever asked for it.
//!
//! One thread owns the file. It writes whatever is waiting with one write and
//! one sync, then answers every [`Commit`] in the batch, so a rush of
//! registrations costs a few syncs rather than one each.
//!
//! Two relays on one directory are not detected. They would have to run on two
//! addresses, and the second would lose what the first wrote.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::oneshot;
use tracing::{error, info, warn};

const FILE_NAME: &str = "relay-store.log";
const HEADER: &str = "remu-relay-store 1";

pub const MAX_KEY_BYTES: usize = 64;
pub const MAX_VALUE_BYTES: usize = 4096;

/// Lines the log may hold beyond twice the live records before it is rewritten.
const COMPACTION_SLACK: usize = 10_000;

/// The most operations written with one sync.
const MAX_BATCH: usize = 256;

/// How long the writer waits before trying a failed file again.
const RETRY: Duration = Duration::from_secs(30);

/// How long a caller waits for the disk before calling the write lost.
const COMMIT_TIMEOUT: Duration = Duration::from_secs(5);

/// A named set of records and the most it may hold.
#[derive(Debug, Clone, Copy)]
pub struct Namespace {
    pub name: &'static str,
    pub max_records: usize,
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error(
        "{path} is damaged at line {line}. Restore it from a backup, or start once with \
         --store-skip-corrupt to drop the damaged lines and the desk IDs they held"
    )]
    Corrupt { path: PathBuf, line: usize },
    #[error("could not use {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("a stored {namespace} record cannot be read by this version of the relay")]
    BadRecord { namespace: &'static str },
    #[error("no more {0} records fit")]
    Full(&'static str),
    #[error("a key or value is too large to store")]
    TooLarge,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Record {
    value: Vec<u8>,
    expires_at: u64,
}

type Records = HashMap<Vec<u8>, Record>;

/// A record as [`Store::scan`] returns it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub key: Vec<u8>,
    pub value: Vec<u8>,
}

#[derive(Debug)]
struct Shared {
    /// By namespace. One this build does not know is carried along and written
    /// back, so running an older relay for a day destroys nothing.
    records: Mutex<BTreeMap<String, Records>>,
    failing: AtomicBool,
}

/// One queued line and whoever wants to hear that it is on disk.
struct Op {
    line: String,
    done: oneshot::Sender<bool>,
}

/// Resolves once the write it came from is on disk, or is not going to be.
#[derive(Debug)]
pub struct Commit(Option<oneshot::Receiver<bool>>);

impl Commit {
    /// Whether the record is durable. A store that lives in memory says yes at
    /// once: it promised nothing more.
    pub async fn done(self) -> bool {
        match self.0 {
            None => true,
            Some(done) => matches!(
                tokio::time::timeout(COMMIT_TIMEOUT, done).await,
                Ok(Ok(true))
            ),
        }
    }
}

#[derive(Debug)]
pub struct Store {
    shared: Arc<Shared>,
    namespaces: &'static [Namespace],
    queue: Option<Sender<Op>>,
    writer: Option<std::thread::JoinHandle<()>>,
}

impl Store {
    /// A store that forgets everything when the process ends.
    pub fn in_memory(namespaces: &'static [Namespace]) -> Self {
        Self {
            shared: Arc::new(Shared {
                records: Mutex::new(BTreeMap::new()),
                failing: AtomicBool::new(false),
            }),
            namespaces,
            queue: None,
            writer: None,
        }
    }

    /// Opens the store in `dir`, creating both if need be.
    pub fn open(
        dir: &Path,
        namespaces: &'static [Namespace],
        skip_corrupt: bool,
    ) -> Result<Self, StoreError> {
        let path = dir.join(FILE_NAME);
        let fail = |source| StoreError::Io {
            path: path.clone(),
            source,
        };
        create_private_dir(dir).map_err(fail)?;
        let existing = match fs::read(&path) {
            Ok(bytes) => Some(parse(&bytes, &path, skip_corrupt)?),
            Err(err) if err.kind() == io::ErrorKind::NotFound => None,
            Err(err) => return Err(fail(err)),
        };
        let is_new = existing.is_none();
        let shared = Arc::new(Shared {
            records: Mutex::new(existing.unwrap_or_default()),
            failing: AtomicBool::new(false),
        });

        let mut writer = Writer {
            path: path.clone(),
            shared: Arc::clone(&shared),
            log: None,
            compact_at: COMPACTION_SLACK,
            retry_at: Instant::now(),
        };
        // Rewritten at every start: it drops what expired and any unfinished
        // last line, and proves the directory can be written.
        if let Err(err) = writer.rewrite() {
            if is_new {
                return Err(fail(err));
            }
            // What was kept is still known, so desks that have an ID keep it;
            // only new ones go without until the disk recovers.
            writer.failed(&err);
        }

        let (queue, ops) = std::sync::mpsc::channel();
        let writer = std::thread::Builder::new()
            .name("remu-relay-store".into())
            .spawn(move || writer.run(&ops))
            .map_err(fail)?;
        Ok(Self {
            shared,
            namespaces,
            queue: Some(queue),
            writer: Some(writer),
        })
    }

    pub fn is_persistent(&self) -> bool {
        self.queue.is_some()
    }

    /// Whether the last write to disk worked.
    pub fn is_healthy(&self) -> bool {
        !self.shared.failing.load(Ordering::Acquire)
    }

    /// Inserts or replaces a record. It is readable at once and durable when
    /// the returned [`Commit`] says so.
    pub fn put(
        &self,
        namespace: Namespace,
        key: &[u8],
        value: &[u8],
        expires_at: u64,
    ) -> Result<Commit, StoreError> {
        debug_assert!(self.namespaces.iter().any(|n| n.name == namespace.name));
        if key.len() > MAX_KEY_BYTES || value.len() > MAX_VALUE_BYTES {
            return Err(StoreError::TooLarge);
        }
        let mut all = self.shared.records.lock();
        let records = all.entry(namespace.name.to_owned()).or_default();
        if !records.contains_key(key) && records.len() >= namespace.max_records {
            return Err(StoreError::Full(namespace.name));
        }
        let record = Record {
            value: value.to_vec(),
            expires_at,
        };
        let line = put_line(namespace.name, key, &record);
        records.insert(key.to_vec(), record);
        // Queued under the lock, so the log has the operations in the order
        // memory saw them.
        Ok(self.enqueue(line))
    }

    pub fn delete(&self, namespace: Namespace, key: &[u8]) -> Commit {
        let mut all = self.shared.records.lock();
        if let Some(records) = all.get_mut(namespace.name) {
            records.remove(key);
        }
        self.enqueue(line(&Line {
            o: "d".into(),
            n: namespace.name.into(),
            k: hex::encode(key),
            v: None,
            e: None,
        }))
    }

    fn enqueue(&self, line: String) -> Commit {
        let Some(queue) = &self.queue else {
            return Commit(None);
        };
        let (done, wait) = oneshot::channel();
        // A writer that is gone drops `done`, which reads as not durable.
        let _ = queue.send(Op { line, done });
        Commit(Some(wait))
    }

    /// Every record of a namespace that has not expired.
    pub fn scan(&self, namespace: Namespace, now: u64) -> Vec<Entry> {
        let all = self.shared.records.lock();
        all.get(namespace.name)
            .into_iter()
            .flatten()
            .filter(|(_, record)| record.expires_at > now)
            .map(|(key, record)| Entry {
                key: key.clone(),
                value: record.value.clone(),
            })
            .collect()
    }

    /// Forgets expired records. The log forgets them at its next rewrite; until
    /// then they read back as expired.
    pub fn sweep(&self, now: u64) {
        let mut all = self.shared.records.lock();
        for namespace in self.namespaces {
            if let Some(records) = all.get_mut(namespace.name) {
                records.retain(|_, record| record.expires_at > now);
            }
        }
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        // Closing the queue ends the writer once it has written what is left.
        self.queue = None;
        if let Some(writer) = self.writer.take() {
            let _ = writer.join();
        }
    }
}

/// The open log and how many lines it holds.
struct Log {
    file: File,
    lines: usize,
}

struct Writer {
    path: PathBuf,
    shared: Arc<Shared>,
    /// `None` while the disk is failing.
    log: Option<Log>,
    /// Lines beyond twice the live records at which the log is rewritten.
    compact_at: usize,
    retry_at: Instant,
}

impl Writer {
    fn run(mut self, ops: &Receiver<Op>) {
        loop {
            let first = if self.log.is_some() {
                match ops.recv() {
                    Ok(op) => Some(op),
                    Err(_) => return,
                }
            } else {
                match ops.recv_timeout(self.retry_at.saturating_duration_since(Instant::now())) {
                    Ok(op) => Some(op),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            };
            if self.log.is_none() && Instant::now() >= self.retry_at {
                // The whole file again rather than what was missed: memory is
                // the truth, and nobody kept a list of lost writes.
                match self.rewrite() {
                    Ok(()) => info!("the relay's data file can be written again"),
                    Err(err) => self.failed(&err),
                }
            }
            let Some(first) = first else { continue };
            let mut batch = vec![first];
            while batch.len() < MAX_BATCH {
                match ops.try_recv() {
                    Ok(op) => batch.push(op),
                    Err(_) => break,
                }
            }
            let written = self.append(&batch);
            for op in batch {
                let _ = op.done.send(written);
            }
            self.compact_if_due();
        }
    }

    fn append(&mut self, batch: &[Op]) -> bool {
        let Some(log) = self.log.as_mut() else {
            return false;
        };
        let text: String = batch.iter().map(|op| op.line.as_str()).collect();
        let result = log
            .file
            .write_all(text.as_bytes())
            .and_then(|()| log.file.sync_data());
        match result {
            Ok(()) => {
                log.lines += batch.len();
                true
            }
            Err(err) => {
                // Half a batch may be in the file, so it is not appended to
                // again: recovery writes a whole new one.
                self.log = None;
                self.failed(&err);
                false
            }
        }
    }

    fn compact_if_due(&mut self) {
        let Some(log) = &self.log else { return };
        let live: usize = self.shared.records.lock().values().map(HashMap::len).sum();
        if log.lines <= 2 * live + self.compact_at {
            return;
        }
        let lines = log.lines;
        if let Err(err) = self.rewrite() {
            // The old file is whole and still open; come back later.
            warn!(%err, "could not compact the relay's data file");
            self.compact_at = lines + COMPACTION_SLACK;
        }
    }

    /// Writes every record to a new file and puts it in place of the old one.
    /// A crash at any point leaves one of the two complete.
    fn rewrite(&mut self) -> io::Result<()> {
        let mut lines = 0;
        let mut text = checked(HEADER);
        for (namespace, records) in self.shared.records.lock().iter() {
            for (key, record) in records {
                text.push_str(&put_line(namespace, key, record));
                lines += 1;
            }
        }
        let tmp = self.path.with_extension("log.tmp");
        let mut file = BufWriter::new(create_private_file(&tmp)?);
        file.write_all(text.as_bytes())?;
        let file = file.into_inner().map_err(|err| err.into_error())?;
        file.sync_all()?;
        fs::rename(&tmp, &self.path)?;
        sync_dir(&self.path)?;
        self.log = Some(Log { file, lines });
        self.compact_at = COMPACTION_SLACK;
        self.shared.failing.store(false, Ordering::Release);
        Ok(())
    }

    fn failed(&mut self, err: &io::Error) {
        error!(
            path = %self.path.display(),
            %err,
            "the relay's data file cannot be written; desks it knows keep their IDs, new ones \
             get temporary IDs until this is fixed"
        );
        self.shared.failing.store(true, Ordering::Release);
        self.retry_at = Instant::now() + RETRY;
    }
}

/// What one line says. Short names: a busy relay writes these all day.
#[derive(Debug, Serialize, Deserialize)]
struct Line {
    /// `p` puts, `d` deletes.
    o: String,
    n: String,
    k: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    v: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    e: Option<u64>,
}

fn put_line(namespace: &str, key: &[u8], record: &Record) -> String {
    line(&Line {
        o: "p".into(),
        n: namespace.into(),
        k: hex::encode(key),
        v: Some(hex::encode(&record.value)),
        e: Some(record.expires_at),
    })
}

fn line(line: &Line) -> String {
    // Strings and integers cannot fail to serialize; an empty body would still
    // be caught as an unreadable line rather than read as something else.
    checked(&serde_json::to_string(line).unwrap_or_default())
}

fn checked(body: &str) -> String {
    let mut out = checksum(body);
    // Writing to a String cannot fail.
    let _ = writeln!(out, " {body}");
    out
}

fn checksum(body: &str) -> String {
    hex::encode(&Sha256::digest(body.as_bytes())[..8])
}

/// The body of a line whose checksum holds.
fn verified(raw: &[u8]) -> Option<&str> {
    let (sum, body) = std::str::from_utf8(raw).ok()?.split_once(' ')?;
    (checksum(body) == sum).then_some(body)
}

/// Rebuilds the records from the log.
///
/// Damage at the very end, with nothing readable after it, is a write the last
/// run never finished, and so never confirmed to anyone; it is dropped. Damage
/// anywhere else lost something that was confirmed.
fn parse(
    bytes: &[u8],
    path: &Path,
    skip_corrupt: bool,
) -> Result<BTreeMap<String, Records>, StoreError> {
    let corrupt = |line| StoreError::Corrupt {
        path: path.to_owned(),
        line,
    };
    let mut lines: Vec<&[u8]> = bytes.split(|b| *b == b'\n').collect();
    // What follows the last newline: nothing, or an unfinished line.
    let unfinished = lines.pop().is_some_and(|rest| !rest.is_empty());

    // Never skippable: a file that does not open with the header is not a
    // damaged store, it is something else.
    if lines.first().copied().and_then(verified) != Some(HEADER) {
        return Err(corrupt(1));
    }
    let bodies: Vec<Option<&str>> = lines.into_iter().map(verified).collect();
    let last_good = bodies.iter().rposition(Option::is_some).unwrap_or(0);
    if unfinished || last_good + 1 < bodies.len() {
        warn!(path = %path.display(), "dropping the unfinished end of the relay's data file");
    }

    let mut all: BTreeMap<String, Records> = BTreeMap::new();
    for (index, body) in bodies.iter().enumerate().take(last_good + 1).skip(1) {
        let applied = body
            .and_then(|body| serde_json::from_str::<Line>(body).ok())
            .and_then(|line| apply(&mut all, line));
        if applied.is_none() {
            if !skip_corrupt {
                return Err(corrupt(index + 1));
            }
            error!(path = %path.display(), line = index + 1, "skipping a damaged line");
        }
    }
    Ok(all)
}

fn apply(all: &mut BTreeMap<String, Records>, line: Line) -> Option<()> {
    let key = hex::decode(&line.k).ok()?;
    let records = all.entry(line.n).or_default();
    match line.o.as_str() {
        "p" => {
            let record = Record {
                value: hex::decode(line.v?).ok()?,
                expires_at: line.e?,
            };
            records.insert(key, record);
        }
        "d" => {
            records.remove(&key);
        }
        _ => return None,
    }
    Some(())
}

fn create_private_dir(dir: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)
}

fn create_private_file(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

/// Makes the rename itself durable, which on Unix is a property of the
/// directory. Elsewhere the file system offers no such call.
fn sync_dir(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    if let Some(dir) = path.parent() {
        File::open(dir)?.sync_all()?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const IDS: Namespace = Namespace {
        name: "id",
        max_records: 3,
    };
    const ALL: &[Namespace] = &[IDS];

    fn open(dir: &Path) -> Store {
        Store::open(dir, ALL, false).unwrap()
    }

    fn keys(store: &Store, now: u64) -> Vec<Vec<u8>> {
        let mut keys: Vec<_> = store.scan(IDS, now).into_iter().map(|e| e.key).collect();
        keys.sort();
        keys
    }

    fn put(store: &Store, key: &[u8], value: &[u8]) -> Commit {
        store.put(IDS, key, value, 1000).unwrap()
    }

    fn log(dir: &Path) -> PathBuf {
        dir.join(FILE_NAME)
    }

    #[tokio::test]
    async fn what_was_committed_is_there_after_a_restart_and_what_was_deleted_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(dir.path());
        assert!(put(&store, b"a", b"1").done().await);
        assert!(put(&store, b"b", b"2").done().await);
        assert!(put(&store, b"a", b"3").done().await);
        assert!(store.delete(IDS, b"b").done().await);
        drop(store);

        let entries = open(dir.path()).scan(IDS, 0);
        assert_eq!(
            entries,
            vec![Entry {
                key: b"a".to_vec(),
                value: b"3".to_vec()
            }]
        );
    }

    #[tokio::test]
    async fn an_unfinished_last_write_is_dropped_and_the_rest_loads() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(dir.path());
        assert!(put(&store, b"a", b"1").done().await);
        drop(store);
        let whole = fs::read(log(dir.path())).unwrap();

        let torn_line = put_line(
            "id",
            b"b",
            &Record {
                value: b"2".to_vec(),
                expires_at: 1000,
            },
        );
        for cut in [1, 10, torn_line.len() - 1] {
            let mut bytes = whole.clone();
            bytes.extend_from_slice(&torn_line.as_bytes()[..cut]);
            fs::write(log(dir.path()), &bytes).unwrap();
            assert_eq!(keys(&open(dir.path()), 0), vec![b"a".to_vec()], "{cut}");
        }
        // Zeroes where the data had not reached the disk yet, newline included.
        let mut bytes = whole;
        bytes.extend_from_slice(b"\0\0\0\0\n\0\0\n");
        fs::write(log(dir.path()), &bytes).unwrap();
        assert_eq!(keys(&open(dir.path()), 0), vec![b"a".to_vec()]);
    }

    #[tokio::test]
    async fn damage_in_the_middle_stops_the_start_and_names_the_line() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(dir.path());
        assert!(put(&store, b"a", b"1").done().await);
        assert!(put(&store, b"b", b"2").done().await);
        drop(store);
        let text = fs::read_to_string(log(dir.path())).unwrap();
        let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
        lines[1] = lines[1].replace("\"e\":1000", "\"e\":9999");
        fs::write(log(dir.path()), lines.join("\n") + "\n").unwrap();

        match Store::open(dir.path(), ALL, false) {
            Err(StoreError::Corrupt { line, .. }) => assert_eq!(line, 2),
            other => panic!("expected a refusal, got {other:?}"),
        }
        let skipped = Store::open(dir.path(), ALL, true).unwrap();
        assert_eq!(skipped.scan(IDS, 0).len(), 1, "only the damaged line goes");
    }

    #[test]
    fn an_emptied_or_foreign_file_is_never_taken_for_a_new_store() {
        // An empty store would hand every desk's ID to whoever asks first.
        for content in ["", "\n", "hello\n"] {
            let dir = tempfile::tempdir().unwrap();
            fs::write(log(dir.path()), content).unwrap();
            for skip in [false, true] {
                assert!(
                    matches!(
                        Store::open(dir.path(), ALL, skip),
                        Err(StoreError::Corrupt { line: 1, .. })
                    ),
                    "{content:?}"
                );
            }
        }
    }

    #[test]
    fn refuses_a_record_past_the_cap_or_the_size_but_still_replaces() {
        let store = Store::in_memory(ALL);
        for key in [b"a", b"b", b"c"] {
            put(&store, key, b"1");
        }
        assert!(matches!(
            store.put(IDS, b"d", b"1", 1000),
            Err(StoreError::Full("id"))
        ));
        assert!(store.put(IDS, b"a", b"2", 1000).is_ok());
        assert!(matches!(
            store.put(IDS, b"a", &[0; MAX_VALUE_BYTES + 1], 1000),
            Err(StoreError::TooLarge)
        ));
    }

    #[test]
    fn an_expired_record_is_absent_and_a_sweep_makes_room() {
        let store = Store::in_memory(ALL);
        store.put(IDS, b"old", b"1", 100).unwrap();
        store.put(IDS, b"new", b"1", 200).unwrap();
        assert_eq!(keys(&store, 100), vec![b"new".to_vec()]);
        put(&store, b"x", b"1");
        assert!(store.put(IDS, b"y", b"1", 1000).is_err());
        store.sweep(100);
        assert!(store.put(IDS, b"y", b"1", 1000).is_ok());
    }

    #[tokio::test]
    async fn compaction_keeps_exactly_the_live_records() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(dir.path());
        put(&store, b"keep", b"1");
        for n in 0..COMPACTION_SLACK + 50 {
            put(&store, b"busy", n.to_string().as_bytes());
        }
        // Ten thousand lines take a slow disk longer than a caller waits.
        while !store.delete(IDS, b"nothing").done().await {}
        drop(store);
        let lines = fs::read_to_string(log(dir.path())).unwrap().lines().count();
        assert!(lines < 1000, "the log was not rewritten: {lines} lines");
        let mut entries = open(dir.path()).scan(IDS, 0);
        entries.sort_by(|a, b| a.key.cmp(&b.key));
        assert_eq!(entries.len(), 2);
        assert_eq!(
            entries[0].value,
            (COMPACTION_SLACK + 49).to_string().as_bytes()
        );
    }

    #[tokio::test]
    async fn a_crash_before_the_rename_leaves_the_old_file_in_charge() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(dir.path());
        assert!(put(&store, b"a", b"1").done().await);
        drop(store);
        fs::write(log(dir.path()).with_extension("log.tmp"), "half a fi").unwrap();
        assert_eq!(keys(&open(dir.path()), 0), vec![b"a".to_vec()]);
    }

    #[tokio::test]
    async fn records_of_an_unknown_namespace_survive_a_run_that_does_not_know_them() {
        const LATER: Namespace = Namespace {
            name: "wake",
            max_records: 9,
        };
        let dir = tempfile::tempdir().unwrap();
        let newer = Store::open(dir.path(), &[LATER], false).unwrap();
        assert!(newer.put(LATER, b"w", b"1", 1000).unwrap().done().await);
        drop(newer);
        drop(open(dir.path()));
        let newer = Store::open(dir.path(), &[LATER], false).unwrap();
        assert_eq!(newer.scan(LATER, 0).len(), 1);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_disk_that_cannot_be_written_is_reported_and_recovered_from() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let shared = Arc::new(Shared {
            records: Mutex::new(BTreeMap::new()),
            failing: AtomicBool::new(false),
        });
        let mut writer = Writer {
            path: log(dir.path()),
            shared: Arc::clone(&shared),
            log: None,
            compact_at: COMPACTION_SLACK,
            retry_at: Instant::now(),
        };
        writer.rewrite().unwrap();
        // A handle that cannot be written stands in for a full or failed disk.
        writer.log = Some(Log {
            file: File::open(log(dir.path())).unwrap(),
            lines: 0,
        });
        let (done, _wait) = oneshot::channel();
        let op = Op {
            line: checked("{}"),
            done,
        };
        assert!(!writer.append(&[op]));
        assert!(shared.failing.load(Ordering::Acquire));
        assert!(writer.log.is_none(), "a half-written file is not reused");

        writer.rewrite().unwrap();
        assert!(!shared.failing.load(Ordering::Acquire));
        let mode = fs::metadata(log(dir.path())).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn a_new_store_in_a_directory_that_cannot_be_made_refuses_to_start() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        fs::write(&file, "").unwrap();
        assert!(matches!(
            Store::open(&file.join("data"), ALL, false),
            Err(StoreError::Io { .. })
        ));
    }
}
