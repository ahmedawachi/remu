//! Keeping a downloaded file honest: no longer than announced, and the very
//! bytes the release names.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::manifest::ReleaseFile;

#[derive(Debug, thiserror::Error)]
pub enum DownloadError {
    #[error("the update could not be saved: {0}")]
    Disk(#[from] io::Error),
    #[error("the download is larger than it should be")]
    TooLong,
    #[error("the download stopped early")]
    TooShort,
    #[error("the download is not the file that was published, so it was thrown away")]
    WrongContent,
}

/// A download on its way to the disk.
#[derive(Debug)]
pub struct Incoming {
    path: PathBuf,
    file: Option<File>,
    want: ReleaseFile,
    got: u64,
}

impl Incoming {
    /// Starts `want` in `dir`, which only this user should be able to write
    /// to. Whatever an earlier attempt left there under that name is replaced.
    pub fn create(dir: &Path, want: &ReleaseFile) -> Result<Self, DownloadError> {
        fs::create_dir_all(dir)?;
        let path = dir.join(&want.name);
        match fs::remove_file(&path) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err.into()),
            _ => {}
        }
        // New, so that a link somebody put there is not written through.
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        Ok(Self {
            path,
            file: Some(file),
            want: want.clone(),
            got: 0,
        })
    }

    pub fn write(&mut self, bytes: &[u8]) -> Result<(), DownloadError> {
        self.got += bytes.len() as u64;
        if self.got > self.want.size {
            return Err(DownloadError::TooLong);
        }
        if let Some(file) = self.file.as_mut() {
            file.write_all(bytes)?;
        }
        Ok(())
    }

    /// Checks what arrived. The file is read again from the disk: what counts
    /// is what will be run, not what went past.
    pub fn finish(mut self) -> Result<Checked, DownloadError> {
        if self.got != self.want.size {
            return Err(DownloadError::TooShort);
        }
        if let Some(file) = self.file.take() {
            file.sync_all()?;
        }
        let checked = Checked::open(&self.path, &self.want)?;
        // From here on the file belongs to `Checked`.
        self.path = PathBuf::new();
        Ok(checked)
    }
}

impl Drop for Incoming {
    /// Half a file, or the wrong one, is of no use to anybody.
    fn drop(&mut self) {
        self.file = None;
        if !self.path.as_os_str().is_empty() {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// A file that was checked, held open for as long as this lives.
///
/// On Windows nobody can change or replace it in that time. The installer is
/// started from a folder the user's other programs can write to and may then be
/// given an administrator's rights, so between the check and the start nothing
/// must be able to swap it.
#[derive(Debug)]
pub struct Checked {
    path: PathBuf,
    _held: File,
}

impl Checked {
    pub fn open(path: &Path, want: &ReleaseFile) -> Result<Self, DownloadError> {
        let mut file = open_unchanging(path)?;
        if file.metadata()?.len() != want.size {
            return Err(DownloadError::WrongContent);
        }
        file.seek(SeekFrom::Start(0))?;
        let mut hash = Sha256::new();
        let mut buffer = vec![0; 64 * 1024];
        loop {
            match file.read(&mut buffer) {
                Ok(0) => break,
                Ok(n) => hash.update(&buffer[..n]),
                Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                Err(err) => return Err(err.into()),
            }
        }
        if hex::encode(hash.finalize()) != want.sha256 {
            return Err(DownloadError::WrongContent);
        }
        Ok(Self {
            path: path.to_path_buf(),
            _held: file,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

#[cfg(windows)]
fn open_unchanging(path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    // FILE_SHARE_READ and nothing more: others may read it, and Windows may
    // run it, but opening it to write, rename or delete fails.
    const FILE_SHARE_READ: u32 = 1;
    OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(path)
}

#[cfg(not(windows))]
fn open_unchanging(path: &Path) -> io::Result<File> {
    File::open(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    const BODY: &[u8] = b"not really an installer";

    fn wanted(body: &[u8]) -> ReleaseFile {
        ReleaseFile {
            name: "Remu-Setup-0.4.0.exe".to_owned(),
            size: body.len() as u64,
            sha256: hex::encode(Sha256::digest(body)),
        }
    }

    fn files(dir: &Path) -> usize {
        fs::read_dir(dir).unwrap().count()
    }

    #[test]
    fn a_file_that_arrives_whole_is_kept_under_its_name() {
        let dir = tempfile::tempdir().unwrap();
        let mut incoming = Incoming::create(dir.path(), &wanted(BODY)).unwrap();
        for piece in BODY.chunks(5) {
            incoming.write(piece).unwrap();
        }
        let checked = incoming.finish().unwrap();
        assert_eq!(fs::read(checked.path()).unwrap(), BODY);
        assert!(checked.path().ends_with("Remu-Setup-0.4.0.exe"));
    }

    #[test]
    fn one_wrong_byte_and_the_file_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let mut incoming = Incoming::create(dir.path(), &wanted(BODY)).unwrap();
        let mut wrong = BODY.to_vec();
        wrong[3] ^= 1;
        incoming.write(&wrong).unwrap();
        assert!(matches!(
            incoming.finish(),
            Err(DownloadError::WrongContent)
        ));
        assert_eq!(files(dir.path()), 0);
    }

    #[test]
    fn a_file_that_goes_on_past_its_size_is_stopped() {
        let dir = tempfile::tempdir().unwrap();
        let mut incoming = Incoming::create(dir.path(), &wanted(BODY)).unwrap();
        incoming.write(BODY).unwrap();
        assert!(matches!(incoming.write(b"x"), Err(DownloadError::TooLong)));
        drop(incoming);
        assert_eq!(files(dir.path()), 0);
    }

    #[test]
    fn a_download_cut_short_leaves_nothing_behind() {
        let dir = tempfile::tempdir().unwrap();
        let mut incoming = Incoming::create(dir.path(), &wanted(BODY)).unwrap();
        incoming.write(&BODY[..4]).unwrap();
        assert!(matches!(incoming.finish(), Err(DownloadError::TooShort)));
        assert_eq!(files(dir.path()), 0);
    }

    #[test]
    fn what_an_earlier_attempt_left_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("Remu-Setup-0.4.0.exe"),
            "older and longer than this",
        )
        .unwrap();
        let mut incoming = Incoming::create(dir.path(), &wanted(BODY)).unwrap();
        incoming.write(BODY).unwrap();
        incoming.finish().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_link_waiting_in_its_place_is_not_written_through() {
        let dir = tempfile::tempdir().unwrap();
        let elsewhere = dir.path().join("precious");
        fs::write(&elsewhere, "precious").unwrap();
        let place = dir.path().join("Remu-Setup-0.4.0.exe");
        std::os::unix::fs::symlink(&elsewhere, place).unwrap();
        let mut incoming = Incoming::create(dir.path(), &wanted(BODY)).unwrap();
        incoming.write(BODY).unwrap();
        incoming.finish().unwrap();
        assert_eq!(fs::read_to_string(&elsewhere).unwrap(), "precious");
    }

    #[cfg(windows)]
    #[test]
    fn a_checked_file_cannot_be_changed_or_swapped_until_it_is_let_go() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Remu-Setup-0.4.0.exe");
        fs::write(&path, BODY).unwrap();
        let checked = Checked::open(&path, &wanted(BODY)).unwrap();
        assert!(OpenOptions::new().write(true).open(&path).is_err());
        assert!(fs::remove_file(&path).is_err());
        assert!(fs::rename(&path, dir.path().join("other")).is_err());
        assert_eq!(fs::read(&path).unwrap(), BODY, "it can still be read");
        drop(checked);
        fs::remove_file(&path).unwrap();
    }
}
