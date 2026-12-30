//! Fetching a file over HTTPS.
//!
//! For the update notice and the file it names, and nothing more than they
//! need: one GET, no redirects, no cookies, nothing kept between requests, and
//! nothing said about this computer. The same roots and the same `ring` as the
//! relay connection; see [`crate::tls`].
//!
//! Everything has a limit. The other end decides neither how much is read nor
//! how long a silence is waited out.

use std::io;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, Empty};
use hyper::header::{ACCEPT, CONTENT_LENGTH, HOST, USER_AGENT};
use hyper::{Request, StatusCode, Uri};
use hyper_util::rt::TokioIo;
use rustls::pki_types::{CertificateDer, ServerName};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;

/// Every Remu sends the same, whatever its version or system.
const AGENT: &str = "Remu";

/// How much to take and how long to wait.
#[derive(Debug, Clone)]
pub struct HttpsOptions {
    /// A longer answer than this is an error, not a shorter file.
    pub limit: u64,
    /// Finding the server, connecting, and its first answer, each.
    pub connect: Duration,
    /// The longest silence in the middle of a file.
    pub idle: Duration,
    /// Authorities trusted beside the usual ones. For tests; see
    /// [`crate::tls::client_config`].
    pub extra_roots: Vec<CertificateDer<'static>>,
}

impl HttpsOptions {
    pub fn up_to(limit: u64) -> Self {
        Self {
            limit,
            connect: Duration::from_secs(15),
            idle: Duration::from_secs(30),
            extra_roots: Vec::new(),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum HttpsError {
    #[error("that is not an https:// address")]
    BadUrl,
    #[error("{host} cannot be reached: {detail}")]
    Unreachable { host: String, detail: String },
    #[error("{host} does not answer")]
    TimedOut { host: String },
    #[error("there is no secure connection to {host}: {detail}")]
    Insecure { host: String, detail: String },
    #[error("{host} does not have it (HTTP {status})")]
    Status { host: String, status: u16 },
    #[error("{host} sent more than it should")]
    TooLarge { host: String },
    #[error("the connection to {host} broke off: {detail}")]
    Broken { host: String, detail: String },
    /// Whatever the caller does with the bytes went wrong.
    #[error(transparent)]
    Sink(io::Error),
}

/// Fetches `url`, handing each piece to `sink` as it comes. Returns how many
/// bytes there were.
pub async fn get(
    url: &str,
    options: &HttpsOptions,
    mut sink: impl FnMut(&[u8]) -> io::Result<()>,
) -> Result<u64, HttpsError> {
    let uri: Uri = url.parse().map_err(|_| HttpsError::BadUrl)?;
    if uri.scheme_str() != Some("https") {
        return Err(HttpsError::BadUrl);
    }
    let authority = uri.authority().ok_or(HttpsError::BadUrl)?;
    let host = authority.host().to_owned();
    let port = authority.port_u16().unwrap_or(443);
    let broken = |detail: String| HttpsError::Broken {
        host: host.clone(),
        detail,
    };
    let timed_out = |_| HttpsError::TimedOut { host: host.clone() };

    // Every address the name has, in turn: a network without IPv6 still
    // resolves IPv6 addresses.
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    let tcp = tokio::time::timeout(options.connect, TcpStream::connect((bare, port)))
        .await
        .map_err(timed_out)?
        .map_err(|err| HttpsError::Unreachable {
            host: host.clone(),
            detail: err.to_string(),
        })?;

    let insecure = |detail: String| HttpsError::Insecure {
        host: host.clone(),
        detail,
    };
    let config = crate::tls::client_config(&options.extra_roots)
        .await
        .map_err(|err| insecure(err.to_string()))?;
    let name = ServerName::try_from(bare.to_owned()).map_err(|_| HttpsError::BadUrl)?;
    let handshake = TlsConnector::from(Arc::clone(&config)).connect(name, tcp);
    let tls = tokio::time::timeout(options.connect, handshake)
        .await
        .map_err(timed_out)?
        .map_err(|err| insecure(err.to_string()))?;

    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(tls))
        .await
        .map_err(|err| broken(err.to_string()))?;
    // It ends with the request: `sender` is dropped when this returns.
    let connection = tokio::spawn(connection);
    let _ends = AbortOnDrop(connection.abort_handle());

    let path = uri.path_and_query().map_or("/", |path| path.as_str());
    let request = Request::get(path)
        .header(HOST, authority.as_str())
        .header(USER_AGENT, AGENT)
        .header(ACCEPT, "*/*")
        .body(Empty::<Bytes>::new())
        .map_err(|_| HttpsError::BadUrl)?;
    let response = tokio::time::timeout(options.connect, sender.send_request(request))
        .await
        .map_err(timed_out)?
        .map_err(|err| broken(err.to_string()))?;

    if response.status() != StatusCode::OK {
        return Err(HttpsError::Status {
            host: host.clone(),
            status: response.status().as_u16(),
        });
    }
    let too_large = || HttpsError::TooLarge { host: host.clone() };
    let announced = response
        .headers()
        .get(CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok()?.parse::<u64>().ok());
    if announced.is_some_and(|length| length > options.limit) {
        return Err(too_large());
    }

    let mut body = response.into_body();
    let mut got: u64 = 0;
    loop {
        let frame = tokio::time::timeout(options.idle, body.frame())
            .await
            .map_err(timed_out)?;
        let Some(frame) = frame else { return Ok(got) };
        let frame = frame.map_err(|err| broken(err.to_string()))?;
        if let Some(data) = frame.data_ref() {
            got += data.len() as u64;
            if got > options.limit {
                return Err(too_large());
            }
            sink(data).map_err(HttpsError::Sink)?;
        }
    }
}

/// Stops the task that drives the connection, also when the request is given
/// up half way.
struct AbortOnDrop(tokio::task::AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}
