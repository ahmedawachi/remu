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
//!
//! The same way in lets Remu's installer ask a running copy to quit, so that it
//! ends its session and saves what it has to instead of being killed.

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

/// Said before the token to ask for something else than the window. A token is
/// hex and never starts with it, so a copy from before this existed takes the
/// caller for a stranger and does nothing.
const QUIT: u8 = b'Q';
const QUITTING: u8 = b'q';

/// How long a copy that said yes, or that was sent away by its window, gets to
/// end its session and go.
const QUIT_WAIT: Duration = Duration::from_secs(20);

type Callback = Box<dyn Fn() + Send>;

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
pub struct Instance {
    _lock: File,
    /// Missing if the loopback port could not be had. A second start is then
    /// still refused, only it cannot bring this window forward.
    door: Option<Door>,
    quit: Option<Callback>,
}

impl std::fmt::Debug for Instance {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Instance")
            .field("door", &self.door)
            .finish_non_exhaustive()
    }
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
                return Start::First(Some(Instance {
                    _lock: lock,
                    door,
                    quit: None,
                }));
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
    say(address, |token| token.as_bytes().to_vec(), SHOWN)
}

fn ask_to_quit(address: &Path) -> io::Result<()> {
    let words = |token: &str| [&[QUIT], token.as_bytes()].concat();
    say(address, words, QUITTING)
}

/// Says `words` of the token to the running copy and waits for `expected`.
fn say(address: &Path, words: impl Fn(&str) -> Vec<u8>, expected: u8) -> io::Result<()> {
    let text = fs::read_to_string(address)?;
    let (port, token) = text
        .split_once(' ')
        .and_then(|(port, token)| Some((port.parse::<u16>().ok()?, token)))
        .ok_or(io::ErrorKind::InvalidData)?;
    let to = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let mut stream = TcpStream::connect_timeout(&to, PATIENCE)?;
    stream.set_read_timeout(Some(PATIENCE))?;
    stream.set_write_timeout(Some(PATIENCE))?;
    stream.write_all(&words(token))?;
    let mut answer = [0];
    stream.read_exact(&mut answer)?;
    // Anything else on that port is not Remu: the address is from an old run.
    if answer[0] == expected {
        Ok(())
    } else {
        Err(io::ErrorKind::InvalidData.into())
    }
}

/// What came of asking the running copy to quit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Quit {
    NotRunning,
    /// It was running and has ended.
    Done,
    /// It is still running.
    Refused,
}

/// Asks this user's running Remu to quit, and waits for it.
pub fn quit() -> Quit {
    quit_in(&store::config_dir(), close_windows, QUIT_WAIT)
}

/// `close` is for a copy that does not know the question.
fn quit_in(dir: &Path, close: impl Fn(), patience: Duration) -> Quit {
    // Taking the lock is what tells, and it is let go of again at once. A lock
    // that cannot be tried is a folder nobody is using.
    let ended = || !matches!(lock(dir), Ok(None));
    if !dir.is_dir() || ended() {
        return Quit::NotRunning;
    }
    if let Err(err) = ask_to_quit(&dir.join(ADDRESS_FILE)) {
        tracing::info!(%err, "the running copy cannot be asked; closing its window");
        close();
    }
    let since = std::time::Instant::now();
    while since.elapsed() < patience {
        std::thread::sleep(BETWEEN_TRIES);
        if ended() {
            return Quit::Done;
        }
    }
    Quit::Refused
}

/// Closes the running copy's window. Only on Windows, where the installer may
/// come upon a copy from before the question existed.
fn close_windows() {
    if !cfg!(target_os = "windows") {
        return;
    }
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    let closed = remu_update::windows::close_command(Path::new(&root), std::process::id()).status();
    if let Err(err) = closed {
        tracing::warn!(%err, "could not close the running copy's window");
    }
}

impl Instance {
    /// Calls `quit` when Remu is asked to quit from outside. To be said before
    /// [`Instance::on_second_start`], which starts listening.
    pub fn on_quit(&mut self, quit: impl Fn() + Send + 'static) {
        self.quit = Some(Box::new(quit));
    }

    /// Calls `show` whenever Remu is started again, for as long as the process
    /// lives.
    pub fn on_second_start(&mut self, show: impl Fn() + Send + 'static) {
        let Some(Door { listener, token }) = self.door.take() else {
            return;
        };
        let quit = self.quit.take();
        let spawned = std::thread::Builder::new()
            .name("remu-second-start".into())
            .spawn(move || {
                for stream in listener.incoming() {
                    let answered =
                        stream.and_then(|stream| answer(stream, &token, &show, quit.as_deref()));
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

fn answer(
    mut stream: TcpStream,
    token: &str,
    show: &impl Fn(),
    quit: Option<&(dyn Fn() + Send)>,
) -> io::Result<()> {
    stream.set_read_timeout(Some(PATIENCE))?;
    stream.set_write_timeout(Some(PATIENCE))?;
    let mut said = vec![0; token.len()];
    stream.read_exact(&mut said)?;
    let to_quit = said.first() == Some(&QUIT);
    if to_quit {
        // The question took the place of one byte of the token.
        let mut last = [0];
        stream.read_exact(&mut last)?;
        said.remove(0);
        said.push(last[0]);
    }
    if said != token.as_bytes() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    if !to_quit {
        show();
        return stream.write_all(&[SHOWN]);
    }
    let quit = quit.ok_or(io::ErrorKind::Unsupported)?;
    // The answer first: there may be nobody left to give it afterwards.
    let answered = stream.write_all(&[QUITTING]);
    quit();
    answered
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

    /// A copy that quits when it is asked to, as the app does, a moment later.
    fn running(dir: &Path) -> std::thread::JoinHandle<()> {
        let mut instance = first(dir);
        let (tx, asked) = mpsc::channel();
        instance.on_quit(move || tx.send(()).unwrap());
        instance.on_second_start(|| panic!("nobody asked for the window"));
        std::thread::spawn(move || {
            asked.recv().unwrap();
            std::thread::sleep(Duration::from_millis(300));
            drop(instance);
        })
    }

    fn untouched() {
        panic!("a copy that can be asked is not closed by its window");
    }

    #[test]
    fn a_running_copy_is_asked_to_quit_and_waited_for() {
        let dir = tempfile::tempdir().unwrap();
        let app = running(dir.path());
        assert_eq!(quit_in(dir.path(), untouched, QUIT_WAIT), Quit::Done);
        app.join().unwrap();
        assert_eq!(quit_in(dir.path(), untouched, QUIT_WAIT), Quit::NotRunning);
    }

    #[test]
    fn asking_where_remu_never_ran_leaves_no_trace() {
        let dir = tempfile::tempdir().unwrap();
        let never = dir.path().join("never");
        assert_eq!(quit_in(&never, untouched, QUIT_WAIT), Quit::NotRunning);
        assert!(!never.exists());
    }

    #[test]
    fn a_copy_that_does_not_know_the_question_is_closed_by_its_window() {
        let dir = tempfile::tempdir().unwrap();
        // As a version before this one: it listens, and only ever shows itself.
        let mut old = first(dir.path());
        old.on_second_start(|| {});
        let old = std::sync::Mutex::new(Some(old));
        let close = || drop(old.lock().unwrap().take());
        assert_eq!(quit_in(dir.path(), close, QUIT_WAIT), Quit::Done);
    }

    #[test]
    fn a_copy_that_stays_is_reported_as_still_there() {
        let dir = tempfile::tempdir().unwrap();
        let _stuck = first(dir.path());
        let patience = Duration::from_millis(500);
        assert_eq!(quit_in(dir.path(), || {}, patience), Quit::Refused);
    }

    #[test]
    fn a_stranger_cannot_make_it_quit() {
        let dir = tempfile::tempdir().unwrap();
        let mut running = first(dir.path());
        running.on_quit(|| panic!("a stranger was obeyed"));
        running.on_second_start(|| {});
        let address = dir.path().join(ADDRESS_FILE);
        let text = fs::read_to_string(&address).unwrap();
        let (port, token) = text.split_once(' ').unwrap();
        fs::write(&address, format!("{port} {}", "0".repeat(token.len()))).unwrap();
        assert!(ask_to_quit(&address).is_err());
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
