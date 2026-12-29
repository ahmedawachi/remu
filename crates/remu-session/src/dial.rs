//! Opening a WebSocket to a relay, over `ws://` or `wss://`.
//!
//! The work here is less the connecting than the explaining. A relay that
//! cannot be reached fails in one of a dozen ways, most of which a person can
//! fix once told which one it is: a typo in the address, a relay that is not
//! running, a certificate that expired, a plain address pointed at an
//! encrypted port. [`DialError`] keeps those apart, and its `Display` text is
//! the sentence the desk shows.

use std::io;
use std::net::SocketAddr;
use std::time::Duration;

use remu_proto::MAX_SIGNALING_MESSAGE_BYTES;
use rustls::pki_types::CertificateDer;
use rustls::CertificateError;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::error::TlsError;
use tokio_tungstenite::tungstenite::http::Uri;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::Error as WsError;
use tokio_tungstenite::{Connector, MaybeTlsStream, WebSocketStream};

/// An open signalling socket.
pub type RelaySocket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// How long each stage of a dial may take, and what else to trust.
#[derive(Debug, Clone)]
pub struct DialOptions {
    /// Name resolution plus the TCP connect.
    pub connect_timeout: Duration,
    /// The TLS handshake (for `wss://`) plus the WebSocket upgrade.
    pub handshake_timeout: Duration,
    /// Authorities trusted in addition to the built-in and system ones. For
    /// tests; see [`crate::tls::client_config`].
    pub extra_roots: Vec<CertificateDer<'static>>,
}

impl Default for DialOptions {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(10),
            handshake_timeout: Duration::from_secs(10),
            extra_roots: Vec::new(),
        }
    }
}

/// Why a dial failed, in the terms a person can act on.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DialError {
    #[error("That is not a relay address. It should look like wss://relay.example.com.")]
    BadUrl,
    #[error("Cannot find {host}. Check the address and your internet connection.")]
    UnknownHost { host: String },
    #[error("{host} refused the connection on port {port}. Is the relay running?")]
    Refused { host: String, port: u16 },
    #[error("No answer from {host} after {seconds} seconds.")]
    TimedOut { host: String, seconds: u64 },
    #[error("Could not reach {host}: {detail}.")]
    Network { host: String, detail: String },
    #[error(
        "{host}'s certificate is not signed by an authority this computer trusts. If this is \
         your own relay, give it a certificate from a public authority such as Let's Encrypt, \
         or add your authority to this computer's trusted certificates."
    )]
    UntrustedCertificate { host: String },
    #[error(
        "{host} presented a certificate issued for a different name. Check the address for \
         typos. If it is right, the server is misconfigured or something is intercepting the \
         connection."
    )]
    WrongHostName { host: String },
    #[error(
        "{host}'s certificate has expired; its operator has to renew it. If other sites fail \
         too, check this computer's date and time."
    )]
    ExpiredCertificate { host: String },
    #[error("{host}'s certificate is not valid yet. Check this computer's date and time.")]
    CertificateNotYetValid { host: String },
    #[error(
        "{host} answered without encryption. If this relay really is plain, the address must \
         start with ws://, and then the relay token and who you call travel unencrypted."
    )]
    NotTls { host: String },
    #[error(
        "{host} did not answer as a plain relay. If it uses encryption, the address must start \
         with wss://."
    )]
    NeedsTls { host: String },
    #[error("Could not set up an encrypted connection to {host} ({detail}).")]
    TlsFailed { host: String, detail: String },
    #[error("The relay is refusing more connections from this network right now.")]
    Busy { host: String },
    #[error("The relay is full or restarting. Remu keeps trying.")]
    Unavailable { host: String },
    #[error("{host} answered, but not as a Remu relay (HTTP {status}).")]
    NotARelay { host: String, status: u16 },
}

/// A relay address taken apart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Target {
    uri: Uri,
    /// As it is resolved and shown: an IPv6 literal without its brackets.
    host: String,
    port: u16,
    tls: bool,
}

impl Target {
    pub(crate) fn parse(url: &str) -> Result<Self, DialError> {
        let uri: Uri = url.trim().parse().map_err(|_| DialError::BadUrl)?;
        let tls = match uri.scheme_str() {
            Some(s) if s.eq_ignore_ascii_case("wss") => true,
            Some(s) if s.eq_ignore_ascii_case("ws") => false,
            _ => return Err(DialError::BadUrl),
        };
        let host = uri
            .host()
            .map(|h| h.trim_start_matches('[').trim_end_matches(']'))
            .filter(|h| !h.is_empty())
            .ok_or(DialError::BadUrl)?
            .to_string();
        let port = uri.port_u16().unwrap_or(if tls { 443 } else { 80 });
        Ok(Self {
            uri,
            host,
            port,
            tls,
        })
    }
}

/// The relay a URL names, in the spelling desks sign and the relay checks; see
/// [`remu_proto::relay_audience`]. `None` for an address that cannot be dialled.
pub fn audience(url: &str) -> Option<String> {
    let target = Target::parse(url).ok()?;
    Some(remu_proto::relay_audience(
        &target.host,
        target.port,
        target.tls,
    ))
}

/// Connects to the relay at `url` and completes the WebSocket upgrade.
pub async fn dial(url: &str, options: &DialOptions) -> Result<RelaySocket, DialError> {
    let target = Target::parse(url)?;

    let tcp = tokio::time::timeout(options.connect_timeout, connect_tcp(&target))
        .await
        .map_err(|_| timed_out(&target, options.connect_timeout))??;
    // Signalling is small messages answered by a person; Nagle would only add
    // latency to each of them.
    if let Err(err) = tcp.set_nodelay(true) {
        tracing::debug!(%err, "could not disable Nagle on the relay socket");
    }

    let connector = if target.tls {
        let config = crate::tls::client_config(&options.extra_roots)
            .await
            .map_err(|err| DialError::TlsFailed {
                host: target.host.clone(),
                detail: err.to_string(),
            })?;
        Connector::Rustls(config)
    } else {
        Connector::Plain
    };
    // Capped at the signalling limit so a hostile relay cannot make the client
    // buffer tungstenite's 64 MiB default before the length check even runs.
    let ws_config = WebSocketConfig::default()
        .max_message_size(Some(MAX_SIGNALING_MESSAGE_BYTES))
        .max_frame_size(Some(MAX_SIGNALING_MESSAGE_BYTES));

    let handshake = tokio_tungstenite::client_async_tls_with_config(
        target.uri.clone(),
        tcp,
        Some(ws_config),
        Some(connector),
    );
    match tokio::time::timeout(options.handshake_timeout, handshake).await {
        Ok(Ok((socket, _response))) => Ok(socket),
        Ok(Err(err)) => Err(classify(err, &target)),
        Err(_) => Err(timed_out(&target, options.handshake_timeout)),
    }
}

async fn connect_tcp(target: &Target) -> Result<TcpStream, DialError> {
    // Resolved apart from connecting so that "no such name" and "nobody
    // listening" are told apart; tokio folds both into one opaque I/O error.
    let addrs: Vec<SocketAddr> = tokio::net::lookup_host((target.host.as_str(), target.port))
        .await
        .map_err(|_| DialError::UnknownHost {
            host: target.host.clone(),
        })?
        .collect();
    if addrs.is_empty() {
        return Err(DialError::UnknownHost {
            host: target.host.clone(),
        });
    }

    let mut last = None;
    for addr in addrs {
        match TcpStream::connect(addr).await {
            Ok(tcp) => return Ok(tcp),
            Err(err) => last = Some(err),
        }
    }
    Err(match last {
        Some(err) if err.kind() == io::ErrorKind::ConnectionRefused => DialError::Refused {
            host: target.host.clone(),
            port: target.port,
        },
        Some(err) => DialError::Network {
            host: target.host.clone(),
            detail: err.to_string(),
        },
        None => DialError::UnknownHost {
            host: target.host.clone(),
        },
    })
}

fn timed_out(target: &Target, after: Duration) -> DialError {
    DialError::TimedOut {
        host: target.host.clone(),
        seconds: after.as_secs().max(1),
    }
}

/// Turns a failed TLS handshake or WebSocket upgrade into what it means.
fn classify(err: WsError, target: &Target) -> DialError {
    let host = target.host.clone();
    match err {
        WsError::Io(io_err) => {
            // tokio-rustls hands a handshake failure back as an I/O error
            // wrapping the `rustls::Error` itself.
            if let Some(tls_err) = io_err
                .get_ref()
                .and_then(|inner| inner.downcast_ref::<rustls::Error>())
            {
                return classify_tls(tls_err, target);
            }
            if !target.tls && closed_early(&io_err) {
                return DialError::NeedsTls { host };
            }
            DialError::Network {
                host,
                detail: io_err.to_string(),
            }
        }
        WsError::Tls(TlsError::Rustls(tls_err)) => classify_tls(&tls_err, target),
        WsError::Tls(TlsError::InvalidDnsName) | WsError::Url(_) => DialError::BadUrl,
        WsError::Http(response) => {
            let status = response.status().as_u16();
            match status {
                429 => DialError::Busy { host },
                // A reverse proxy answers 502 or 504 while the relay behind it
                // is down or restarting, which every relay deploy does.
                502..=504 => DialError::Unavailable { host },
                // What an HTTPS server's plain port, or a TLS port given plain
                // HTTP, typically answers. None of them proves TLS, hence the
                // hedged sentence.
                400 | 301 | 302 | 307 | 308 | 426 if !target.tls => DialError::NeedsTls { host },
                _ => DialError::NotARelay { host, status },
            }
        }
        WsError::ConnectionClosed | WsError::AlreadyClosed | WsError::Protocol(_)
            if !target.tls =>
        {
            DialError::NeedsTls { host }
        }
        other => DialError::Network {
            host,
            detail: other.to_string(),
        },
    }
}

/// A connection that ended before any HTTP came back.
fn closed_early(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::UnexpectedEof
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::BrokenPipe
    )
}

fn classify_tls(err: &rustls::Error, target: &Target) -> DialError {
    let host = target.host.clone();
    match err {
        rustls::Error::InvalidCertificate(cert) => match cert {
            CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. } => {
                DialError::WrongHostName { host }
            }
            CertificateError::Expired | CertificateError::ExpiredContext { .. } => {
                DialError::ExpiredCertificate { host }
            }
            CertificateError::NotValidYet | CertificateError::NotValidYetContext { .. } => {
                DialError::CertificateNotYetValid { host }
            }
            CertificateError::UnknownIssuer
            | CertificateError::BadSignature
            | CertificateError::InvalidPurpose
            | CertificateError::InvalidPurposeContext { .. }
            | CertificateError::UnhandledCriticalExtension
            | CertificateError::Revoked
            | CertificateError::Other(_) => DialError::UntrustedCertificate { host },
            other => DialError::TlsFailed {
                host,
                detail: rustls::Error::InvalidCertificate(other.clone()).to_string(),
            },
        },
        // Plaintext where a ServerHello was expected does not parse as a TLS
        // record.
        rustls::Error::InvalidMessage(_) if target.tls => DialError::NotTls { host },
        other => DialError::TlsFailed {
            host,
            detail: other.to_string(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::InvalidMessage;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio_tungstenite::tungstenite::error::UrlError;
    use tokio_tungstenite::tungstenite::http::Response;

    #[test]
    fn a_relay_has_one_audience_however_its_address_is_written() {
        for url in [
            "wss://remu.guardyn.dev",
            " wss://Remu.Guardyn.dev:443/ ",
            "WSS://remu.guardyn.dev/path",
        ] {
            assert_eq!(audience(url).as_deref(), Some("remu.guardyn.dev"), "{url}");
        }
        assert_eq!(audience("ws://[::1]:8765").as_deref(), Some("[::1]:8765"));
        assert_eq!(audience("https://remu.guardyn.dev"), None);
    }

    fn target(url: &str) -> Target {
        Target::parse(url).expect("a valid test address")
    }

    fn tls_io(err: rustls::Error) -> WsError {
        WsError::Io(io::Error::new(io::ErrorKind::InvalidData, err))
    }

    fn http(status: u16) -> WsError {
        let response = Response::builder().status(status).body(None).unwrap();
        WsError::Http(Box::new(response))
    }

    #[test]
    fn a_wss_address_defaults_to_port_443_and_ws_to_80() {
        let secure = target("wss://remu.guardyn.dev");
        assert_eq!(
            (secure.host.as_str(), secure.port, secure.tls),
            ("remu.guardyn.dev", 443, true)
        );
        let plain = target("ws://localhost");
        assert_eq!(
            (plain.host.as_str(), plain.port, plain.tls),
            ("localhost", 80, false)
        );
    }

    #[test]
    fn an_explicit_port_and_surrounding_spaces_are_honoured() {
        let t = target("  ws://10.0.0.2:8765/relay ");
        assert_eq!((t.host.as_str(), t.port), ("10.0.0.2", 8765));
    }

    #[test]
    fn an_ipv6_literal_loses_its_brackets_for_resolution() {
        let t = target("ws://[::1]:8765");
        assert_eq!((t.host.as_str(), t.port), ("::1", 8765));
    }

    #[test]
    fn addresses_that_are_not_relays_are_refused_before_dialling() {
        for bad in [
            "",
            "remu.guardyn.dev",
            "https://remu.guardyn.dev",
            "ws://",
            "wss:///path",
            "not a url",
        ] {
            assert_eq!(
                Target::parse(bad),
                Err(DialError::BadUrl),
                "accepted {bad:?}"
            );
        }
    }

    #[test]
    fn an_unknown_issuer_is_an_untrusted_certificate() {
        let err = tls_io(rustls::Error::InvalidCertificate(
            CertificateError::UnknownIssuer,
        ));
        let dial = classify(err, &target("wss://relay.example.com"));
        assert_eq!(
            dial,
            DialError::UntrustedCertificate {
                host: "relay.example.com".into()
            }
        );
        assert!(dial
            .to_string()
            .contains("not signed by an authority this computer trusts"));
    }

    #[test]
    fn a_certificate_for_another_name_says_so() {
        let err = tls_io(rustls::Error::InvalidCertificate(
            CertificateError::NotValidForName,
        ));
        let dial = classify(err, &target("wss://relay.example.com"));
        assert!(matches!(dial, DialError::WrongHostName { .. }));
        assert!(dial.to_string().contains("issued for a different name"));
    }

    #[test]
    fn expired_and_not_yet_valid_certificates_point_at_the_clock() {
        let expired = classify(
            tls_io(rustls::Error::InvalidCertificate(CertificateError::Expired)),
            &target("wss://relay.example.com"),
        );
        assert!(matches!(expired, DialError::ExpiredCertificate { .. }));
        assert!(expired.to_string().contains("has expired"));

        let early = classify(
            tls_io(rustls::Error::InvalidCertificate(
                CertificateError::NotValidYet,
            )),
            &target("wss://relay.example.com"),
        );
        assert!(matches!(early, DialError::CertificateNotYetValid { .. }));
        assert!(early.to_string().contains("date and time"));
    }

    #[test]
    fn plaintext_where_tls_was_expected_is_not_tls() {
        let err = tls_io(rustls::Error::InvalidMessage(
            InvalidMessage::InvalidContentType,
        ));
        let dial = classify(err, &target("wss://relay.example.com"));
        assert!(matches!(dial, DialError::NotTls { .. }));
        assert!(dial.to_string().contains("ws://"));
    }

    #[test]
    fn another_tls_failure_keeps_its_detail() {
        let err = tls_io(rustls::Error::DecryptError);
        match classify(err, &target("wss://relay.example.com")) {
            DialError::TlsFailed { detail, .. } => assert!(!detail.is_empty()),
            other => panic!("expected TlsFailed, got {other:?}"),
        }
    }

    #[test]
    fn a_tls_error_reported_directly_is_classified_the_same_way() {
        let err = WsError::Tls(TlsError::Rustls(Box::new(
            rustls::Error::InvalidCertificate(CertificateError::Expired),
        )));
        assert!(matches!(
            classify(err, &target("wss://relay.example.com")),
            DialError::ExpiredCertificate { .. }
        ));
    }

    #[test]
    fn http_refusals_map_to_busy_unavailable_and_not_a_relay() {
        let t = target("wss://relay.example.com");
        assert!(matches!(classify(http(429), &t), DialError::Busy { .. }));
        for status in [502, 503, 504] {
            assert!(
                matches!(classify(http(status), &t), DialError::Unavailable { .. }),
                "HTTP {status}"
            );
        }
        assert_eq!(
            classify(http(404), &t),
            DialError::NotARelay {
                host: "relay.example.com".into(),
                status: 404
            }
        );
        // Over TLS a 400 is not a hint about TLS; it is just not a relay.
        assert!(matches!(
            classify(http(400), &t),
            DialError::NotARelay { status: 400, .. }
        ));
    }

    #[test]
    fn a_plain_address_answered_like_a_tls_port_suggests_wss() {
        let t = target("ws://relay.example.com");
        for status in [400, 301, 426] {
            assert!(
                matches!(classify(http(status), &t), DialError::NeedsTls { .. }),
                "{status}"
            );
        }
        assert!(matches!(
            classify(WsError::ConnectionClosed, &t),
            DialError::NeedsTls { .. }
        ));
        let reset = WsError::Io(io::Error::from(io::ErrorKind::ConnectionReset));
        assert!(matches!(classify(reset, &t), DialError::NeedsTls { .. }));
    }

    #[test]
    fn a_reset_on_a_tls_address_is_a_network_problem_not_a_scheme_hint() {
        let reset = WsError::Io(io::Error::from(io::ErrorKind::ConnectionReset));
        assert!(matches!(
            classify(reset, &target("wss://relay.example.com")),
            DialError::Network { .. }
        ));
    }

    #[test]
    fn an_invalid_dns_name_is_a_bad_address() {
        let err = WsError::Tls(TlsError::InvalidDnsName);
        assert_eq!(
            classify(err, &target("wss://relay.example.com")),
            DialError::BadUrl
        );
        let err = WsError::Url(UrlError::NoHostName);
        assert_eq!(
            classify(err, &target("wss://relay.example.com")),
            DialError::BadUrl
        );
    }

    #[tokio::test]
    async fn a_port_nobody_listens_on_is_refused() {
        // Bind and drop: the port is then very likely closed for the dial.
        let port = {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            listener.local_addr().unwrap().port()
        };
        let err = dial(&format!("ws://127.0.0.1:{port}"), &DialOptions::default())
            .await
            .unwrap_err();
        assert_eq!(
            err,
            DialError::Refused {
                host: "127.0.0.1".into(),
                port
            }
        );
    }

    #[tokio::test]
    async fn a_name_that_does_not_exist_is_an_unknown_host() {
        // `.invalid` is reserved never to resolve (RFC 2606).
        let err = dial("wss://no-such-relay.invalid", &DialOptions::default())
            .await
            .unwrap_err();
        assert_eq!(
            err,
            DialError::UnknownHost {
                host: "no-such-relay.invalid".into()
            }
        );
    }

    #[tokio::test]
    async fn a_server_that_accepts_and_never_answers_times_out() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let silent = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            tokio::time::sleep(Duration::from_secs(5)).await;
            drop(socket);
        });
        let options = DialOptions {
            handshake_timeout: Duration::from_millis(200),
            ..DialOptions::default()
        };
        let err = dial(&format!("ws://{addr}"), &options).await.unwrap_err();
        assert_eq!(
            err,
            DialError::TimedOut {
                host: "127.0.0.1".into(),
                seconds: 1
            }
        );
        silent.abort();
    }

    #[tokio::test]
    async fn an_http_429_on_upgrade_is_busy() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0u8; 2048];
            let _ = socket.read(&mut request).await;
            let _ = socket
                .write_all(b"HTTP/1.1 429 Too Many Requests\r\ncontent-length: 0\r\n\r\n")
                .await;
        });
        let err = dial(&format!("ws://{addr}"), &DialOptions::default())
            .await
            .unwrap_err();
        assert!(matches!(err, DialError::Busy { .. }), "got {err:?}");
        server.abort();
    }
}
