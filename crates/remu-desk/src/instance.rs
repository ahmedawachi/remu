//! One running copy per config directory.
//!
//! Two copies would share the desk's key, and so its ID: the second takes it
//! over and the first drops off the relay. Somebody who starts Remu again from
//! its shortcut wants the window, not a second desk, so the second start asks
//! the first to show itself and leaves.
//!
//! A lock file decides who is first. The system lets go of it when the process
//! ends, however that happens, so a crash never keeps Remu from starting. The
//! first copy then listens on a loopback port, written beside the lock with a
//! token that only this user can read.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::time::Duration;

use crate::store;

/// Apart from [`ADDRESS_FILE`], because Windows lets nobody read a locked file.
const LOCK_FILE: &str = "remu.lock";
const ADDRESS_FILE: &str = "remu.running";

/// How long one side waits for the other's few bytes.
const PATIENCE: Duration = Duration::from_secs(1);

/// How often, and how soon again, a second start tries. The first copy may be
/// just starting and have written no address yet, or just quitting and about
/// to let go of the lock.
const TRIES: u32 = 15;
const BETWEEN_TRIES: Duration = Duration::from_millis(200);

const SHOWN: u8 = b'k';

/// What a start of Remu found.
#[derive(Debug)]
pub enum Start {
    /// This is the only copy. Hold on to the [`Instance`] while it runs. `None`
    /// if the lock could not be tried at all, which is no reason not to start.
    First(Option<Instance>),
    /// Another copy is running and has been asked to show its window.
    Shown,
    /// Another copy is running and does not answer.
    Unanswered,
}

/// The right to be the one running copy, until dropped.
#[derive(Debug)]
pub struct Instance {
    _lock: File,
    /// Missing if the loopback port could not be had. A second start is then
    /// still refused, only it cannot bring this window forward.
    door: Option<Door>,
}

#[derive(Debug)]
struct Door {
    listener: TcpListener,
    token: String,
}

/// Claims this user's Remu, or whatever `REMU_CONFIG_DIR` names.
pub fn start() -> Start {
    start_in(&store::config_dir())
}

fn start_in(dir: &Path) -> Start {
    for attempt in 0..TRIES {
        if attempt > 0 {
            std::thread::sleep(BETWEEN_TRIES);
        }
        match lock(dir) {
            Ok(Some(lock)) => {
                let door = open_door(&dir.join(ADDRESS_FILE))
                    .inspect_err(|err| tracing::warn!(%err, "a second start cannot find this one"))
                    .ok();
                return Start::First(Some(Instance { _lock: lock, door }));
            }
            Ok(None) => {}
            Err(err) => {
                tracing::warn!(%err, "could not check for another running copy");
                return Start::First(None);
            }
        }
        match knock(&dir.join(ADDRESS_FILE)) {
            Ok(()) => return Start::Shown,
            Err(err) => tracing::debug!(%err, "the running copy did not answer"),
        }
    }
    Start::Unanswered
}

/// `None` if another copy holds the lock.
fn lock(dir: &Path) -> io::Result<Option<File>> {
    fs::create_dir_all(dir)?;
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join(LOCK_FILE))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(err)) => Err(err),
    }
}

fn open_door(address: &Path) -> io::Result<Door> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let token = remu_proto::auth::generate_nonce();
    let port = listener.local_addr()?.port();
    store::write_private(address, format!("{port} {token}").as_bytes())?;
    Ok(Door { listener, token })
}

fn knock(address: &Path) -> io::Result<()> {
    let text = fs::read_to_string(address)?;
    let (port, token) = text
        .split_once(' ')
        .and_then(|(port, token)| Some((port.parse::<u16>().ok()?, token)))
        .ok_or(io::ErrorKind::InvalidData)?;
    let to = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let mut stream = TcpStream::connect_timeout(&to, PATIENCE)?;
    stream.set_read_timeout(Some(PATIENCE))?;
    stream.set_write_timeout(Some(PATIENCE))?;
    stream.write_all(token.as_bytes())?;
    let mut answer = [0];
    stream.read_exact(&mut answer)?;
    // Anything else on that port is not Remu: the address is from an old run.
    if answer[0] == SHOWN {
        Ok(())
    } else {
        Err(io::ErrorKind::InvalidData.into())
    }
}

impl Instance {
    /// Calls `show` whenever Remu is started again, for as long as the process
    /// lives.
    pub fn on_second_start(&mut self, show: impl Fn() + Send + 'static) {
        let Some(Door { listener, token }) = self.door.take() else {
            return;
        };
        let spawned = std::thread::Builder::new()
            .name("remu-second-start".into())
            .spawn(move || {
                for stream in listener.incoming() {
                    let answered = stream.and_then(|stream| answer(stream, &token, &show));
                    if let Err(err) = answered {
                        tracing::debug!(%err, "ignoring a caller on the second-start port");
                        // An accept that keeps failing must not spin.
                        std::thread::sleep(Duration::from_millis(50));
                    }
                }
            });
        if let Err(err) = spawned {
            tracing::warn!(%err, "a second start will not bring this window forward");
        }
    }
}

fn answer(mut stream: TcpStream, token: &str, show: &impl Fn()) -> io::Result<()> {
    stream.set_read_timeout(Some(PATIENCE))?;
    stream.set_write_timeout(Some(PATIENCE))?;
    let mut said = vec![0; token.len()];
    stream.read_exact(&mut said)?;
    if said != token.as_bytes() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    show();
    stream.write_all(&[SHOWN])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn first(dir: &Path) -> Instance {
        match start_in(dir) {
            Start::First(Some(instance)) => instance,
            other => panic!("expected to be first, got {other:?}"),
        }
    }

    #[test]
    fn a_second_start_shows_the_first_window_and_does_not_run() {
        let dir = tempfile::tempdir().unwrap();
        let mut running = first(dir.path());
        let (tx, shown) = mpsc::channel();
        running.on_second_start(move || tx.send(()).unwrap());
        for _ in 0..2 {
            assert!(matches!(start_in(dir.path()), Start::Shown));
            shown.recv_timeout(PATIENCE).unwrap();
        }
    }

    #[test]
    fn a_copy_that_does_not_answer_still_keeps_a_second_one_from_running() {
        let dir = tempfile::tempdir().unwrap();
        let mut running = first(dir.path());
        running.door = None;
        assert!(matches!(start_in(dir.path()), Start::Unanswered));
    }

    #[test]
    fn a_start_waits_for_a_copy_that_is_just_quitting() {
        let dir = tempfile::tempdir().unwrap();
        let mut running = first(dir.path());
        running.door = None;
        std::thread::scope(|scope| {
            let next = scope.spawn(|| start_in(dir.path()));
            std::thread::sleep(BETWEEN_TRIES);
            drop(running);
            assert!(matches!(next.join().unwrap(), Start::First(Some(_))));
        });
    }

    #[test]
    fn copies_with_config_directories_of_their_own_run_side_by_side() {
        let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let _a = first(a.path());
        let _b = first(b.path());
    }

    #[test]
    fn a_caller_without_the_token_shows_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let mut running = first(dir.path());
        let (tx, shown) = mpsc::channel();
        running.on_second_start(move || tx.send(()).unwrap());
        let address = dir.path().join(ADDRESS_FILE);
        let text = fs::read_to_string(&address).unwrap();
        let (port, token) = text.split_once(' ').unwrap();
        fs::write(&address, format!("{port} {}", "0".repeat(token.len()))).unwrap();
        assert!(knock(&address).is_err());
        assert!(shown.try_recv().is_err());
    }
}
