//! Clipboard contents on the bulk channel: bytes, or files and folders packed
//! into one stream.
//!
//! A file transfer asks about every file and streams them one at a time, which
//! is right for files somebody chose to send and wrong for a paste: a folder
//! of two thousand small files would take two thousand round trips. So what is
//! copied together crosses as one transfer, under one id, with one digest.
//!
//! The stream is entries back to back, each a header and then the file:
//!
//! ```text
//! kind (1 byte: 1 folder, 2 file) | path length (u16 BE) | path (UTF-8, '/')
//! | size (u64 BE, 0 for a folder) | the file's bytes
//! ```
//!
//! Folders come before what is in them. What is no file and no folder, a link
//! inside a folder included, is left out: following one could reach anywhere,
//! or never end.
//!
//! The receiver treats all of it as hostile. A path is taken apart and each
//! part made safe by itself, everything lands in a folder made for this one
//! transfer, nothing is ever written over, and what does not add up in the end
//! is removed whole.

use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use tokio::fs::{File, OpenOptions};
use tokio::io::{AsyncWriteExt, BufWriter};
use uuid::Uuid;

use remu_proto::clipboard::{MAX_CLIPBOARD_FILES_BYTES, MAX_CLIPBOARD_ITEMS};
use remu_proto::{sanitize_filename, BULK_CHUNK_BYTES};

use crate::error::SessionError;
use crate::transfer::{
    disambiguate, io_error, read_chunk, wait_for_room, BulkSink, CancelToken, MAX_NAME_ATTEMPTS,
};

const FOLDER: u8 = 1;
const FILE: u8 = 2;
/// Kind, path length and size.
const FIXED_HEADER: usize = 1 + 2 + 8;
/// Longest path in an entry, in bytes. Longer ones exist and hardly any
/// system opens them.
const MAX_PATH_BYTES: usize = 4096;
/// Folders inside folders.
const MAX_DEPTH: usize = 64;

/// Why a set of files could not be made ready to send.
#[derive(Debug, thiserror::Error)]
pub enum BundleError {
    #[error("there is nothing in it that can be sent")]
    Empty,
    #[error("it is too large to share through the clipboard")]
    TooLarge,
    #[error("{path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    source: PathBuf,
    /// Relative, with `/` between the parts on every system.
    path: String,
    size: u64,
    folder: bool,
}

impl Entry {
    fn packed(&self) -> u64 {
        (FIXED_HEADER + self.path.len()) as u64 + self.size
    }

    fn header(&self) -> Vec<u8> {
        let mut header = Vec::with_capacity(FIXED_HEADER + self.path.len());
        header.push(if self.folder { FOLDER } else { FILE });
        // Checked against `MAX_PATH_BYTES` when the entry was made.
        header.extend_from_slice(&(self.path.len() as u16).to_be_bytes());
        header.extend_from_slice(self.path.as_bytes());
        header.extend_from_slice(&self.size.to_be_bytes());
        header
    }
}

/// Files and folders, listed and measured, ready to be sent together.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bundle {
    entries: Vec<Entry>,
    size: u64,
    items: u32,
    label: String,
}

impl Bundle {
    /// Lists what is at `paths`, folders with everything in them.
    ///
    /// Reads the disk and blocks while it does. The contents of the files are
    /// not read until [`stream`](Self::stream).
    pub fn gather(paths: &[PathBuf]) -> Result<Self, BundleError> {
        let mut bundle = Self {
            entries: Vec::new(),
            size: 0,
            items: 0,
            label: String::new(),
        };
        let mut taken: Vec<String> = Vec::new();
        for path in paths {
            // Followed here and nowhere below: a link that was itself copied
            // stands for what it leads to.
            let about = std::fs::metadata(path).map_err(|source| gather_error(path, source))?;
            if !about.is_file() && !about.is_dir() {
                continue;
            }
            let plain = path
                .file_name()
                .map_or_else(|| "folder".into(), |name| name.to_string_lossy());
            // Two things copied from two folders can share a name.
            let name = (1..=MAX_NAME_ATTEMPTS)
                .map(|attempt| match attempt {
                    1 => safe_part(&plain),
                    n => disambiguate(&safe_part(&plain), n),
                })
                .find(|name| !taken.iter().any(|t| t.eq_ignore_ascii_case(name)))
                .ok_or(BundleError::TooLarge)?;
            taken.push(name.clone());
            if bundle.label.is_empty() {
                bundle.label.clone_from(&name);
            }
            bundle.items += 1;
            if about.is_file() {
                bundle.add(path.clone(), name, about.len(), false)?;
            } else {
                bundle.folder(path, name)?;
            }
        }
        if bundle.entries.is_empty() {
            return Err(BundleError::Empty);
        }
        Ok(bundle)
    }

    fn folder(&mut self, root: &Path, name: String) -> Result<(), BundleError> {
        self.add(root.to_path_buf(), name.clone(), 0, true)?;
        let mut open = vec![(root.to_path_buf(), name, 1)];
        while let Some((folder, path, depth)) = open.pop() {
            let list =
                std::fs::read_dir(&folder).map_err(|source| gather_error(&folder, source))?;
            for child in list {
                let child = child.map_err(|source| gather_error(&folder, source))?;
                let source = child.path();
                // Not followed: `DirEntry::metadata` describes a link itself.
                let about = child.metadata().map_err(|err| gather_error(&source, err))?;
                let below = format!("{path}/{}", safe_part(&child.file_name().to_string_lossy()));
                if about.is_file() {
                    self.add(source, below, about.len(), false)?;
                } else if about.is_dir() {
                    if depth >= MAX_DEPTH {
                        return Err(BundleError::TooLarge);
                    }
                    self.add(source.clone(), below.clone(), 0, true)?;
                    open.push((source, below, depth + 1));
                }
            }
        }
        Ok(())
    }

    fn add(
        &mut self,
        source: PathBuf,
        path: String,
        size: u64,
        folder: bool,
    ) -> Result<(), BundleError> {
        if path.len() > MAX_PATH_BYTES || self.entries.len() >= MAX_CLIPBOARD_ITEMS as usize {
            return Err(BundleError::TooLarge);
        }
        let entry = Entry {
            source,
            path,
            size,
            folder,
        };
        self.size = self.size.saturating_add(entry.packed());
        if self.size > MAX_CLIPBOARD_FILES_BYTES {
            return Err(BundleError::TooLarge);
        }
        self.entries.push(entry);
        Ok(())
    }

    /// Bytes the stream will take, headers included.
    pub fn size(&self) -> u64 {
        self.size
    }

    /// Things that were copied, a folder being one.
    pub fn items(&self) -> u32 {
        self.items
    }

    /// The name of the first.
    pub fn label(&self) -> &str {
        &self.label
    }

    /// Sends it all under `id`, and returns the digest of the stream.
    ///
    /// Each file is sent at the length it had when it was listed. One that has
    /// grown since stops there, and one that has shrunk ends the transfer.
    pub async fn stream<S: BulkSink + ?Sized>(
        &self,
        id: Uuid,
        sink: &S,
        cancel: &CancelToken,
        progress: &mut (dyn FnMut(u64) + Send),
    ) -> Result<String, SessionError> {
        let mut chunks = Chunks::new(id, sink, cancel, progress);
        let mut buffer = vec![0u8; BULK_CHUNK_BYTES];
        for entry in &self.entries {
            chunks.push(&entry.header()).await?;
            if entry.folder {
                continue;
            }
            let read_error = |source| io_error(&entry.source, source);
            let mut file = File::open(&entry.source).await.map_err(read_error)?;
            let mut left = entry.size;
            while left > 0 {
                let want = buffer
                    .len()
                    .min(usize::try_from(left).unwrap_or(usize::MAX));
                let read = read_chunk(&mut file, &mut buffer[..want])
                    .await
                    .map_err(read_error)?;
                if read == 0 {
                    return Err(read_error(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "the file got shorter while it was being sent",
                    )));
                }
                chunks.push(&buffer[..read]).await?;
                left -= read as u64;
            }
        }
        chunks.finish().await
    }
}

fn gather_error(path: &Path, source: std::io::Error) -> BundleError {
    BundleError::Io {
        path: path.display().to_string(),
        source,
    }
}

/// Sends `bytes` under `id`, and returns their digest.
pub async fn stream_bytes<S: BulkSink + ?Sized>(
    id: Uuid,
    bytes: &[u8],
    sink: &S,
    cancel: &CancelToken,
    progress: &mut (dyn FnMut(u64) + Send),
) -> Result<String, SessionError> {
    let mut chunks = Chunks::new(id, sink, cancel, progress);
    chunks.push(bytes).await?;
    chunks.finish().await
}

/// Cuts a stream into chunks the channel takes, without getting ahead of it.
struct Chunks<'a, S: ?Sized> {
    id: Uuid,
    sink: &'a S,
    cancel: &'a CancelToken,
    progress: &'a mut (dyn FnMut(u64) + Send),
    pending: Vec<u8>,
    seq: u64,
    sent: u64,
    hasher: Sha256,
}

impl<'a, S: BulkSink + ?Sized> Chunks<'a, S> {
    fn new(
        id: Uuid,
        sink: &'a S,
        cancel: &'a CancelToken,
        progress: &'a mut (dyn FnMut(u64) + Send),
    ) -> Self {
        Self {
            id,
            sink,
            cancel,
            progress,
            pending: Vec::with_capacity(BULK_CHUNK_BYTES),
            seq: 0,
            sent: 0,
            hasher: Sha256::new(),
        }
    }

    async fn push(&mut self, mut bytes: &[u8]) -> Result<(), SessionError> {
        while !bytes.is_empty() {
            let room = BULK_CHUNK_BYTES - self.pending.len();
            let (now, later) = bytes.split_at(room.min(bytes.len()));
            self.pending.extend_from_slice(now);
            bytes = later;
            if self.pending.len() == BULK_CHUNK_BYTES {
                self.flush().await?;
            }
        }
        Ok(())
    }

    async fn flush(&mut self) -> Result<(), SessionError> {
        wait_for_room(self.sink, self.cancel, self.id).await?;
        self.hasher.update(&self.pending);
        self.sink
            .send_bulk(self.id, self.seq, &self.pending)
            .await?;
        self.seq += 1;
        self.sent += self.pending.len() as u64;
        self.pending.clear();
        (self.progress)(self.sent);
        Ok(())
    }

    async fn finish(mut self) -> Result<String, SessionError> {
        if !self.pending.is_empty() {
            self.flush().await?;
        }
        Ok(hex::encode(self.hasher.finalize()))
    }
}

/// What checks a stream as it arrives, whatever is in it: chunks in order, no
/// more than was announced, and in the end exactly that and the right digest.
#[derive(Debug)]
struct Tally {
    id: Uuid,
    declared: u64,
    received: u64,
    next_seq: u64,
    hasher: Sha256,
}

impl Tally {
    fn new(id: Uuid, declared: u64) -> Self {
        Self {
            id,
            declared,
            received: 0,
            next_seq: 0,
            hasher: Sha256::new(),
        }
    }

    fn take(&mut self, seq: u64, payload: &[u8]) -> Result<(), SessionError> {
        if seq != self.next_seq {
            return Err(SessionError::ChunkOutOfOrder {
                transfer_id: self.id,
                expected: self.next_seq,
                got: seq,
            });
        }
        let received = self.received.saturating_add(payload.len() as u64);
        if received > self.declared {
            return Err(SessionError::TransferOversized {
                transfer_id: self.id,
                received,
                declared: self.declared,
            });
        }
        self.hasher.update(payload);
        self.received = received;
        self.next_seq += 1;
        Ok(())
    }

    fn check(&mut self, sha256: &str) -> Result<(), SessionError> {
        if self.received != self.declared {
            return Err(self.truncated());
        }
        let computed = hex::encode(self.hasher.finalize_reset());
        if !computed.eq_ignore_ascii_case(sha256.trim()) {
            return Err(SessionError::ChecksumMismatch {
                transfer_id: self.id,
                expected: sha256.chars().take(64).collect(),
                computed,
            });
        }
        Ok(())
    }

    fn truncated(&self) -> SessionError {
        SessionError::TransferTruncated {
            transfer_id: self.id,
            received: self.received,
            declared: self.declared,
        }
    }
}

/// Receives text or a picture, which are small enough to hold.
#[derive(Debug)]
pub struct BytesReceiver {
    tally: Tally,
    bytes: Vec<u8>,
}

impl BytesReceiver {
    /// For `size` bytes, which the caller has held against its limit: that
    /// much is what a peer can make this desk hold.
    pub fn new(id: Uuid, size: u64) -> Self {
        Self {
            tally: Tally::new(id, size),
            bytes: Vec::new(),
        }
    }

    pub fn received(&self) -> u64 {
        self.tally.received
    }

    /// How many bytes were announced.
    pub fn declared(&self) -> u64 {
        self.tally.declared
    }

    pub fn write_chunk(&mut self, seq: u64, payload: &[u8]) -> Result<(), SessionError> {
        self.tally.take(seq, payload)?;
        self.bytes.extend_from_slice(payload);
        Ok(())
    }

    pub fn finish(mut self, sha256: &str) -> Result<Vec<u8>, SessionError> {
        self.tally.check(sha256)?;
        Ok(self.bytes)
    }
}

/// Unpacks files and folders into a folder of their own as they arrive.
#[derive(Debug)]
pub struct BundleReceiver {
    tally: Tally,
    dir: PathBuf,
    items: u32,
    entries: u32,
    /// What was copied: the paths directly in `dir`.
    top: Vec<PathBuf>,
    at: At,
    finished: bool,
}

#[derive(Debug)]
enum At {
    /// In a header, as far as it has arrived.
    Header(Vec<u8>),
    File {
        file: BufWriter<File>,
        path: PathBuf,
        left: u64,
    },
}

impl BundleReceiver {
    /// Makes `dir`, which must not exist yet, and expects `size` bytes holding
    /// `items` things. Both were announced and shown to the user, so a stream
    /// with anything else in it is refused.
    pub async fn create(
        dir: impl Into<PathBuf>,
        id: Uuid,
        size: u64,
        items: u32,
    ) -> Result<Self, SessionError> {
        let dir = dir.into();
        if let Some(parent) = dir.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|source| io_error(parent, source))?;
        }
        let made = tokio::fs::create_dir(&dir).await;
        made.map_err(|source| io_error(&dir, source))?;
        Ok(Self {
            tally: Tally::new(id, size),
            dir,
            items,
            entries: 0,
            top: Vec::new(),
            at: At::Header(Vec::new()),
            finished: false,
        })
    }

    pub fn received(&self) -> u64 {
        self.tally.received
    }

    /// How many bytes were announced.
    pub fn declared(&self) -> u64 {
        self.tally.declared
    }

    pub async fn write_chunk(&mut self, seq: u64, payload: &[u8]) -> Result<(), SessionError> {
        self.tally.take(seq, payload)?;
        let mut rest = payload;
        while !rest.is_empty() {
            rest = match &mut self.at {
                At::Header(_) => self.header(rest).await?,
                At::File { file, path, left } => {
                    let here = rest.len().min(usize::try_from(*left).unwrap_or(usize::MAX));
                    file.write_all(&rest[..here])
                        .await
                        .map_err(|source| io_error(path, source))?;
                    *left -= here as u64;
                    if *left == 0 {
                        self.close().await?;
                    }
                    &rest[here..]
                }
            };
        }
        Ok(())
    }

    /// Takes what `bytes` has of the current header, and returns the rest.
    async fn header<'b>(&mut self, bytes: &'b [u8]) -> Result<&'b [u8], SessionError> {
        let At::Header(header) = &mut self.at else {
            return Ok(bytes);
        };
        // The length is in the first three bytes, and says how many there are.
        let whole = |header: &[u8]| match header {
            [_, high, low, ..] => FIXED_HEADER + usize::from(u16::from_be_bytes([*high, *low])),
            _ => 3,
        };
        let mut rest = bytes;
        while header.len() < whole(header).min(FIXED_HEADER + MAX_PATH_BYTES) && !rest.is_empty() {
            let (now, later) = rest.split_at((whole(header) - header.len()).min(rest.len()));
            header.extend_from_slice(now);
            rest = later;
        }
        let whole = whole(header);
        if whole > FIXED_HEADER + MAX_PATH_BYTES {
            return Err(self.malformed());
        }
        if header.len() < whole || whole == 3 {
            return Ok(rest);
        }
        let header = std::mem::take(header);
        self.entry(&header).await?;
        Ok(rest)
    }

    /// Starts the entry a complete header is for.
    async fn entry(&mut self, header: &[u8]) -> Result<(), SessionError> {
        let (path, size) = header[3..].split_at(header.len() - FIXED_HEADER);
        let size = u64::from_be_bytes(size.try_into().map_err(|_| self.malformed())?);
        let path = std::str::from_utf8(path).map_err(|_| self.malformed())?;
        self.entries += 1;
        if path.is_empty()
            || self.entries > MAX_CLIPBOARD_ITEMS
            || path.split('/').count() > MAX_DEPTH + 1
        {
            return Err(self.malformed());
        }
        let mut parts: Vec<String> = path.split('/').map(safe_part).collect();
        let name = parts.pop().unwrap_or_default();
        let mut folder = self.dir.clone();
        for part in &parts {
            folder.push(part);
        }
        let top = parts.is_empty();
        // Only folders this transfer made can be there: nothing else is ever
        // put in `dir`, and no entry makes a link.
        tokio::fs::create_dir_all(&folder)
            .await
            .map_err(|source| io_error(&folder, source))?;
        let path = match header[0] {
            FOLDER if size == 0 => {
                let path = folder.join(&name);
                tokio::fs::create_dir_all(&path)
                    .await
                    .map_err(|source| io_error(&path, source))?;
                path
            }
            FILE => {
                let (path, file) = create_new(&folder, &name).await?;
                self.at = At::File {
                    file: BufWriter::new(file),
                    path: path.clone(),
                    left: size,
                };
                if size == 0 {
                    self.close().await?;
                }
                path
            }
            _ => return Err(self.malformed()),
        };
        if top {
            self.top.push(path);
            if self.top.len() > self.items as usize {
                return Err(self.malformed());
            }
        }
        Ok(())
    }

    async fn close(&mut self) -> Result<(), SessionError> {
        if let At::File { mut file, path, .. } =
            std::mem::replace(&mut self.at, At::Header(Vec::new()))
        {
            file.flush()
                .await
                .map_err(|source| io_error(&path, source))?;
        }
        Ok(())
    }

    fn malformed(&self) -> SessionError {
        self.tally.truncated()
    }

    /// Checks the whole and returns the paths of what was copied. Dropping the
    /// receiver without this, or this failing, removes everything.
    pub async fn finish(mut self, sha256: &str) -> Result<Vec<PathBuf>, SessionError> {
        self.tally.check(sha256)?;
        let complete = matches!(&self.at, At::Header(header) if header.is_empty())
            && self.top.len() == self.items as usize;
        if !complete {
            return Err(self.malformed());
        }
        self.finished = true;
        Ok(std::mem::take(&mut self.top))
    }
}

impl Drop for BundleReceiver {
    /// See [`FileReceiver`](crate::FileReceiver): a peer that starts transfers
    /// and abandons them must not fill the disk.
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        // The open file first; Windows refuses to remove it otherwise.
        self.at = At::Header(Vec::new());
        if let Err(err) = std::fs::remove_dir_all(&self.dir) {
            tracing::debug!(%err, dir = %self.dir.display(), "could not remove an abandoned paste");
        }
    }
}

/// One part of a path, safe to create.
///
/// [`sanitize_filename`], except that a leading dot stays: a project copied
/// without the dot of `.gitignore` is a broken copy. A part of nothing but
/// dots has no name and gets one.
fn safe_part(raw: &str) -> String {
    let named = raw.strip_prefix('.').is_some_and(|rest| {
        !rest.starts_with('.')
            && rest.chars().any(char::is_alphanumeric)
            && !rest.contains(['/', '\\'])
    });
    let safe = sanitize_filename(raw);
    if named {
        format!(".{safe}")
    } else {
        safe
    }
}

async fn create_new(folder: &Path, name: &str) -> Result<(PathBuf, File), SessionError> {
    for attempt in 1..=MAX_NAME_ATTEMPTS {
        let path = folder.join(match attempt {
            1 => name.to_owned(),
            n => disambiguate(name, n),
        });
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .await
        {
            Ok(file) => return Ok((path, file)),
            Err(source) if source.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(source) => return Err(io_error(&path, source)),
        }
    }
    Err(SessionError::NoFreeFilename {
        name: name.to_owned(),
        dir: folder.display().to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use parking_lot::Mutex;
    use std::fs;
    use tempfile::TempDir;

    /// Keeps what was sent, as the channel would carry it.
    #[derive(Default)]
    struct Kept(Mutex<Vec<(u64, Vec<u8>)>>);

    #[async_trait::async_trait]
    impl BulkSink for Kept {
        async fn send_bulk(&self, _: Uuid, seq: u64, payload: &[u8]) -> Result<(), SessionError> {
            assert!(payload.len() <= BULK_CHUNK_BYTES);
            self.0.lock().push((seq, payload.to_vec()));
            Ok(())
        }

        fn buffered_bulk_bytes(&self) -> usize {
            0
        }
    }

    async fn sent(bundle: &Bundle) -> (Vec<(u64, Vec<u8>)>, String) {
        let sink = Kept::default();
        let mut last = 0;
        let digest = bundle
            .stream(Uuid::nil(), &sink, &CancelToken::new(), &mut |n| last = n)
            .await
            .unwrap();
        assert_eq!(last, bundle.size(), "progress ends at the announced size");
        (sink.0.into_inner(), digest)
    }

    /// Everything below `dir`, as `path = contents`, folders ending in `/`.
    fn listing(dir: &Path) -> Vec<String> {
        fn walk(root: &Path, at: &Path, out: &mut Vec<String>) {
            for child in fs::read_dir(at).unwrap() {
                let path = child.unwrap().path();
                let shown = path.strip_prefix(root).unwrap().display().to_string();
                let shown = shown.replace('\\', "/");
                if path.is_dir() {
                    out.push(format!("{shown}/"));
                    walk(root, &path, out);
                } else {
                    let text = String::from_utf8_lossy(&fs::read(&path).unwrap()).into_owned();
                    out.push(format!(
                        "{shown} = {}",
                        text.chars().take(20).collect::<String>()
                    ));
                }
            }
        }
        let mut out = Vec::new();
        walk(dir, dir, &mut out);
        out.sort();
        out
    }

    fn write(dir: &Path, path: &str, contents: impl AsRef<[u8]>) -> PathBuf {
        let path = dir.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, contents).unwrap();
        path
    }

    /// One packed entry, for streams no sender here would make.
    fn entry(kind: u8, path: &[u8], contents: &[u8]) -> Vec<u8> {
        let mut out = vec![kind];
        out.extend_from_slice(&(path.len() as u16).to_be_bytes());
        out.extend_from_slice(path);
        out.extend_from_slice(&(contents.len() as u64).to_be_bytes());
        out.extend_from_slice(contents);
        out
    }

    /// Feeds `stream` in chunks of `cut` bytes to a receiver told to expect
    /// `items` things.
    async fn unpack(
        dir: &Path,
        stream: &[u8],
        items: u32,
        cut: usize,
    ) -> Result<Vec<PathBuf>, SessionError> {
        let mut receiver =
            BundleReceiver::create(dir, Uuid::nil(), stream.len() as u64, items).await?;
        for (seq, chunk) in stream.chunks(cut).enumerate() {
            receiver.write_chunk(seq as u64, chunk).await?;
        }
        receiver.finish(&hex::encode(Sha256::digest(stream))).await
    }

    #[tokio::test]
    async fn files_and_folders_arrive_as_they_were_copied() {
        let from = TempDir::new().unwrap();
        let to = TempDir::new().unwrap();
        let big = vec![b'x'; BULK_CHUNK_BYTES * 3 + 17];
        let copied = [
            write(from.path(), "report.pdf", "a report"),
            write(from.path(), "project/readme.md", "read me")
                .parent()
                .unwrap()
                .to_path_buf(),
            write(from.path(), "empty.txt", ""),
        ];
        write(from.path(), "project/src/deep/big.bin", &big);
        write(from.path(), "project/.gitignore", "target");
        fs::create_dir_all(from.path().join("project/nothing in it")).unwrap();

        let bundle = Bundle::gather(&copied).unwrap();
        assert_eq!((bundle.items(), bundle.label()), (3, "report.pdf"));
        let (chunks, digest) = sent(&bundle).await;
        let dir = to.path().join("paste");
        let mut receiver = BundleReceiver::create(&dir, Uuid::nil(), bundle.size(), bundle.items())
            .await
            .unwrap();
        for (seq, chunk) in &chunks {
            receiver.write_chunk(*seq, chunk).await.unwrap();
        }
        assert_eq!(receiver.received(), bundle.size());
        let top = receiver.finish(&digest).await.unwrap();
        assert_eq!(
            top,
            ["report.pdf", "project", "empty.txt"].map(|name| dir.join(name))
        );
        assert_eq!(
            listing(&dir),
            [
                "empty.txt = ",
                "project/",
                "project/.gitignore = target",
                "project/nothing in it/",
                "project/readme.md = read me",
                "project/src/",
                "project/src/deep/",
                "project/src/deep/big.bin = xxxxxxxxxxxxxxxxxxxx",
                "report.pdf = a report",
            ]
        );
        assert_eq!(fs::read(dir.join("project/src/deep/big.bin")).unwrap(), big);
    }

    #[tokio::test]
    async fn where_the_chunks_are_cut_changes_nothing() {
        let to = TempDir::new().unwrap();
        let mut stream = entry(FOLDER, b"a", b"");
        stream.extend(entry(FILE, b"a/one.txt", b"first"));
        stream.extend(entry(FILE, b"two.txt", b""));
        stream.extend(entry(FILE, b"a/three.txt", b"third"));
        for cut in [1, 2, 3, 5, 11, 64, 4096] {
            let dir = to.path().join(format!("cut-{cut}"));
            let top = unpack(&dir, &stream, 2, cut).await.unwrap();
            assert_eq!(top, [dir.join("a"), dir.join("two.txt")]);
            assert_eq!(
                listing(&dir),
                [
                    "a/",
                    "a/one.txt = first",
                    "a/three.txt = third",
                    "two.txt = "
                ],
                "cut every {cut} bytes"
            );
        }
    }

    #[tokio::test]
    async fn no_path_leads_out_of_the_folder_made_for_it() {
        let to = TempDir::new().unwrap();
        let hostile: [&[u8]; 8] = [
            b"../../outside.txt",
            b"/etc/passwd",
            b"a/../../../outside.txt",
            b"..",
            b"C:\\Windows\\System32\\evil.dll",
            b"a/./b",
            b"CON",
            "in\u{202e}voice.exe".as_bytes(),
        ];
        for (n, path) in hostile.iter().enumerate() {
            let dir = to.path().join(format!("inner/{n}"));
            let items = 1;
            // Deep ones make a folder on the way, which is no item of its own.
            let _ = unpack(&dir, &entry(FILE, path, b"x"), items, 4096).await;
        }
        assert_eq!(
            fs::read_dir(to.path()).unwrap().count(),
            1,
            "nothing beside the folder everything was to land in: {:?}",
            listing(to.path())
        );
        for line in listing(to.path()) {
            assert!(!line.contains('\u{202e}'), "{line:?}");
            assert!(!line.to_lowercase().contains("/con ="), "{line:?}");
        }
    }

    #[tokio::test]
    async fn the_same_name_twice_never_writes_over_the_first() {
        let to = TempDir::new().unwrap();
        let mut stream = entry(FILE, b"a.txt", b"first");
        stream.extend(entry(FILE, b"a.txt", b"second"));
        let dir = to.path().join("paste");
        let top = unpack(&dir, &stream, 2, 4096).await.unwrap();
        assert_eq!(top, [dir.join("a.txt"), dir.join("a (2).txt")]);
        assert_eq!(listing(&dir), ["a (2).txt = second", "a.txt = first"]);
    }

    #[tokio::test]
    async fn a_stream_that_does_not_add_up_leaves_nothing_behind() {
        let to = TempDir::new().unwrap();
        let good = entry(FILE, b"a.txt", b"contents");
        let cut_short = &good[..good.len() - 3];
        let unknown_kind = entry(7, b"a.txt", b"contents");
        let folder_with_bytes = entry(FOLDER, b"a", b"contents");
        let no_name = entry(FILE, b"", b"x");
        let not_utf8 = entry(FILE, &[0xff, 0xfe], b"x");
        let mut endless = vec![FILE];
        endless.extend_from_slice(&u16::MAX.to_be_bytes());
        endless.extend(vec![b'a'; 70_000]);
        let deep = entry(FOLDER, "a/".repeat(200).as_bytes(), b"");
        let cases: [(&str, &[u8]); 7] = [
            ("cut short", cut_short),
            ("an unknown kind", &unknown_kind),
            ("a folder with bytes", &folder_with_bytes),
            ("no name", &no_name),
            ("a name that is not text", &not_utf8),
            ("a path without end", &endless),
            ("folders without end", &deep),
        ];
        for (what, stream) in cases {
            let dir = to.path().join("paste");
            assert!(unpack(&dir, stream, 1, 4096).await.is_err(), "{what}");
            assert!(!dir.exists(), "{what} left something behind");
        }
        // More things, or fewer, than the user was told.
        let mut two = good.clone();
        two.extend(entry(FILE, b"b.txt", b"unannounced"));
        for (stream, items) in [(&two, 1), (&good, 2)] {
            let dir = to.path().join("paste");
            assert!(unpack(&dir, stream, items, 4096).await.is_err());
            assert!(!dir.exists());
        }
    }

    #[tokio::test]
    async fn chunks_out_of_order_too_many_bytes_and_a_wrong_digest_are_refused() {
        let to = TempDir::new().unwrap();
        let stream = entry(FILE, b"a.txt", b"contents");
        let open = |name: &str| {
            BundleReceiver::create(to.path().join(name), Uuid::nil(), stream.len() as u64, 1)
        };
        let mut skipped = open("skipped").await.unwrap();
        assert!(matches!(
            skipped.write_chunk(1, &stream).await,
            Err(SessionError::ChunkOutOfOrder { .. })
        ));
        let mut long = open("long").await.unwrap();
        long.write_chunk(0, &stream).await.unwrap();
        assert!(matches!(
            long.write_chunk(1, b"more").await,
            Err(SessionError::TransferOversized { .. })
        ));
        let mut wrong = open("wrong").await.unwrap();
        wrong.write_chunk(0, &stream).await.unwrap();
        assert!(matches!(
            wrong.finish(&"00".repeat(32)).await,
            Err(SessionError::ChecksumMismatch { .. })
        ));
        drop((skipped, long));
        assert_eq!(fs::read_dir(to.path()).unwrap().count(), 0);

        // The same for what is held in memory.
        let mut bytes = BytesReceiver::new(Uuid::nil(), 4);
        bytes.write_chunk(0, b"ab").unwrap();
        assert!(bytes.write_chunk(1, b"cde").is_err());
        let mut bytes = BytesReceiver::new(Uuid::nil(), 4);
        bytes.write_chunk(0, b"ab").unwrap();
        assert!(matches!(
            bytes.finish(&hex::encode(Sha256::digest(b"ab"))),
            Err(SessionError::TransferTruncated { .. })
        ));
    }

    #[tokio::test]
    async fn an_existing_folder_is_never_unpacked_into() {
        let to = TempDir::new().unwrap();
        write(to.path(), "paste/mine.txt", "keep me");
        let dir = to.path().join("paste");
        assert!(BundleReceiver::create(&dir, Uuid::nil(), 1, 1)
            .await
            .is_err());
        assert_eq!(listing(&dir), ["mine.txt = keep me"]);
    }

    #[test]
    fn two_things_of_the_same_name_from_two_folders_are_told_apart() {
        let from = TempDir::new().unwrap();
        let one = write(from.path(), "a/notes.txt", "1");
        let two = write(from.path(), "b/Notes.txt", "2");
        let bundle = Bundle::gather(&[one, two]).unwrap();
        let names: Vec<&str> = bundle.entries.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(names, ["notes.txt", "Notes (2).txt"]);
    }

    #[test]
    fn what_cannot_be_sent_is_said_before_anything_is() {
        let from = TempDir::new().unwrap();
        assert!(matches!(
            Bundle::gather(&[from.path().join("gone.txt")]),
            Err(BundleError::Io { .. })
        ));
        assert!(matches!(Bundle::gather(&[]), Err(BundleError::Empty)));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_inside_a_folder_is_left_out_and_a_copied_one_is_followed() {
        let from = TempDir::new().unwrap();
        let secret = write(from.path(), "secret.txt", "s3cret");
        write(from.path(), "folder/plain.txt", "plain");
        let folder = from.path().join("folder");
        std::os::unix::fs::symlink(&secret, folder.join("link.txt")).unwrap();
        // A folder that contains itself.
        std::os::unix::fs::symlink(&folder, folder.join("again")).unwrap();
        let bundle = Bundle::gather(std::slice::from_ref(&folder)).unwrap();
        let names: Vec<&str> = bundle.entries.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(names, ["folder", "folder/plain.txt"]);

        let copied = from.path().join("copied");
        std::os::unix::fs::symlink(&secret, &copied).unwrap();
        let bundle = Bundle::gather(&[copied]).unwrap();
        assert!(!bundle.entries[0].folder);
        assert_eq!(bundle.entries[0].size, 6);
    }

    #[tokio::test]
    async fn a_file_that_shrank_ends_the_transfer_and_a_cancelled_one_stops() {
        let from = TempDir::new().unwrap();
        let path = write(from.path(), "log.txt", vec![b'l'; 50_000]);
        let bundle = Bundle::gather(std::slice::from_ref(&path)).unwrap();
        fs::write(&path, "short").unwrap();
        let sink = Kept::default();
        let shrunk = bundle
            .stream(Uuid::nil(), &sink, &CancelToken::new(), &mut |_| {})
            .await;
        assert!(matches!(shrunk, Err(SessionError::Io { .. })), "{shrunk:?}");

        fs::write(&path, vec![b'l'; 60_000]).unwrap();
        let (chunks, _) = sent(&bundle).await;
        let bytes: usize = chunks.iter().map(|(_, c)| c.len()).sum();
        assert_eq!(bytes as u64, bundle.size(), "no more than was announced");

        let cancel = CancelToken::new();
        cancel.cancel();
        let stopped = stream_bytes(Uuid::nil(), &[0; 99], &sink, &cancel, &mut |_| {}).await;
        assert!(matches!(
            stopped,
            Err(SessionError::TransferCancelled { .. })
        ));
    }

    #[test]
    fn a_part_of_a_path_keeps_the_dot_that_means_something() {
        for (raw, safe) in [
            (".gitignore", ".gitignore"),
            (".env.local", ".env.local"),
            ("report.pdf", "report.pdf"),
            ("..", "download"),
            (".", "download"),
            ("...", "download"),
            ("..hidden", "hidden"),
            ("a/b", "b"),
            ("./b", "b"),
        ] {
            assert_eq!(safe_part(raw), safe, "{raw:?}");
        }
    }
}
