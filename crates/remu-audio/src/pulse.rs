//! What capturing and playing share on Linux: the connection to the sound
//! server and the sink it was made for.

use std::ffi::CString;
use std::net::Shutdown;
use std::os::unix::net::UnixStream;

use futures_executor::block_on;
use pulseaudio::{Client, ClientError};

use crate::{AudioError, CHANNELS};

/// One sample of each channel.
pub(crate) const FRAME_BYTES: u32 = (CHANNELS * size_of::<f32>()) as u32;

pub(crate) struct Server {
    pub client: Client,
    /// The default sink when this was opened.
    pub sink: Option<CString>,
    _line: Line,
}

/// Hangs up when it is dropped.
///
/// The client has a thread that waits for the server and nothing else, so it
/// does not see that everybody who had the client is gone. With a stream there
/// is always a next message to find out by. Without one, which is every attempt
/// that failed, the thread and the connection stayed, and a server that takes
/// 64 of them was full in minutes, for every program on the computer.
struct Line(UnixStream);

impl Drop for Line {
    fn drop(&mut self) {
        // Fails when the server hung up first, which is as good.
        let _ = self.0.shutdown(Shutdown::Both);
    }
}

impl Server {
    pub fn connect() -> Result<Self, AudioError> {
        let path = pulseaudio::socket_path_from_env().ok_or(AudioError::NoSoundServer)?;
        let socket = UnixStream::connect(path).map_err(|e| because(&e.into()))?;
        let cookie = pulseaudio::cookie_path_from_env().and_then(|path| std::fs::read(path).ok());
        Self::over(socket, cookie)
    }

    fn over(socket: UnixStream, cookie: Option<Vec<u8>>) -> Result<Self, AudioError> {
        let line = Line(socket.try_clone().map_err(|e| because(&e.into()))?);
        let client = Client::new_unix(c"Remu", socket, cookie).map_err(|e| because(&e))?;
        let sink = default_sink(&client)?;
        Ok(Self {
            client,
            sink,
            _line: line,
        })
    }

    /// Fails once the server is gone or another sink has become the default.
    pub fn check(&self) -> Result<(), AudioError> {
        if default_sink(&self.client)? == self.sink {
            Ok(())
        } else {
            Err(AudioError::Backend("another output was chosen".into()))
        }
    }
}

fn default_sink(client: &Client) -> Result<Option<CString>, AudioError> {
    block_on(client.server_info())
        .map(|info| info.default_sink_name)
        .map_err(|e| because(&e))
}

pub(crate) fn because(error: &ClientError) -> AudioError {
    match error {
        ClientError::ServerUnavailable | ClientError::Io(_) | ClientError::Disconnected => {
            AudioError::NoSoundServer
        }
        other => AudioError::Backend(other.to_string()),
    }
}

/// Against a sound server that says as little as one can, which is why these
/// run on a Mac as well.
#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::io::BufReader;
    use std::pin::pin;
    use std::sync::{mpsc, Arc};
    use std::task::{Context, Waker};
    use std::time::{Duration, Instant};

    use pulseaudio::protocol::{
        read_command_message, write_error, write_reply_message, AuthReply, Command, PulseError,
        ServerInfo, SetClientNameReply, MAX_VERSION,
    };

    use super::*;

    /// How long something that happens at once may take on a busy computer.
    const SOON: Duration = Duration::from_secs(10);

    /// Answers one connection until the other end hangs up, and then says so.
    fn serve(socket: UnixStream, info: Option<ServerInfo>, over: mpsc::Sender<()>) {
        std::thread::spawn(move || {
            let mut from = BufReader::new(socket.try_clone().expect("another handle"));
            let mut to = socket;
            while let Ok((seq, command)) = read_command_message(&mut from, MAX_VERSION) {
                let answered = match (command, &info) {
                    (Command::Auth(_), _) => {
                        let version = MAX_VERSION;
                        let reply = AuthReply {
                            version,
                            ..AuthReply::default()
                        };
                        write_reply_message(&mut to, seq, &reply, version)
                    }
                    (Command::SetClientName(_), _) => {
                        let reply = SetClientNameReply { client_id: 1 };
                        write_reply_message(&mut to, seq, &reply, MAX_VERSION)
                    }
                    (Command::GetServerInfo, Some(info)) => {
                        write_reply_message(&mut to, seq, info, MAX_VERSION)
                    }
                    (Command::GetServerInfo, None) => {
                        write_error(&mut to, seq, &PulseError::AccessDenied)
                    }
                    // Everything else it leaves unanswered.
                    _ => Ok(()),
                };
                if answered.is_err() {
                    break;
                }
            }
            let _ = over.send(());
        });
    }

    fn with_sink(name: Option<&std::ffi::CStr>) -> ServerInfo {
        ServerInfo {
            default_sink_name: name.map(Into::into),
            ..ServerInfo::default()
        }
    }

    #[test]
    fn attempts_that_come_to_nothing_leave_no_connection_behind() {
        for info in [Some(with_sink(None)), None] {
            let (over, ends) = mpsc::channel();
            let refuses = info.is_none();
            for _ in 0..10 {
                let (here, there) = UnixStream::pair().expect("a pair of sockets");
                serve(there, info.clone(), over.clone());
                match Server::over(here, None) {
                    Ok(server) => assert_eq!((server.sink.as_ref(), refuses), (None, false)),
                    Err(err) => assert!(refuses, "{err}"),
                }
            }
            let until = Instant::now() + SOON;
            for ended in 0..10 {
                let left = until.saturating_duration_since(Instant::now());
                assert!(
                    ends.recv_timeout(left).is_ok(),
                    "{} of 10 are still connected",
                    10 - ended
                );
            }
        }
    }

    #[test]
    fn a_connection_in_use_stays_and_what_it_was_kept_for_goes_with_it() {
        let (over, ends) = mpsc::channel();
        let (here, there) = UnixStream::pair().expect("a pair of sockets");
        serve(there, Some(with_sink(Some(c"speakers"))), over);
        let server = Server::over(here, None).expect("it answers");
        assert_eq!(server.sink.as_deref(), Some(c"speakers"));
        server.check().expect("the same sink still");

        // A stream the server says nothing about. The client's thread has what
        // the sound was to go into for as long as it runs.
        let kept = Arc::new(());
        let gone = Arc::downgrade(&kept);
        {
            let heard = move |_: &[u8]| {
                let _ = &kept;
            };
            let asked = server
                .client
                .create_record_stream(Default::default(), heard);
            let mut context = Context::from_waker(Waker::noop());
            assert!(pin!(asked).poll(&mut context).is_pending());
        }
        server.check().expect("still there");
        assert!(ends.try_recv().is_err());
        assert!(gone.upgrade().is_some());

        drop(server);
        assert!(ends.recv_timeout(SOON).is_ok());
        let until = Instant::now() + SOON;
        while gone.upgrade().is_some() {
            assert!(Instant::now() < until, "its thread is still running");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}
