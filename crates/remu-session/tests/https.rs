//! Fetching over HTTPS from servers that behave and servers that do not.
//!
//! The server is a TLS listener that answers with whatever bytes the test
//! gives it, so it can break off, dawdle and lie in ways a real one would not.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
use remu_session::https::{get, HttpsError, HttpsOptions};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;

/// What the server says after the request, a piece at a time.
#[derive(Clone)]
enum Say {
    Bytes(Vec<u8>),
    Wait(Duration),
}

struct Server {
    port: u16,
    root: CertificateDer<'static>,
    /// The request as it came in.
    asked: Arc<Mutex<String>>,
}

impl Server {
    async fn new(says: Vec<Say>) -> Self {
        let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let key = KeyPair::generate().unwrap();
        let root = params.self_signed(&key).unwrap().der().clone();
        let issuer = Issuer::new(params, key);
        let key = KeyPair::generate().unwrap();
        let leaf = CertificateParams::new(vec!["localhost".to_owned()])
            .unwrap()
            .signed_by(&key, &issuer)
            .unwrap();
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![leaf.der().clone()],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der())),
            )
            .unwrap();
        let acceptor = TlsAcceptor::from(Arc::new(config));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let asked = Arc::new(Mutex::new(String::new()));
        let heard = Arc::clone(&asked);
        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                let Ok(mut tls) = acceptor.accept(tcp).await else {
                    continue;
                };
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    match tls.read_u8().await {
                        Ok(byte) => request.push(byte),
                        Err(_) => break,
                    }
                }
                *heard.lock().unwrap() = String::from_utf8(request).unwrap();
                for say in says.clone() {
                    match say {
                        Say::Bytes(bytes) => {
                            let _ = tls.write_all(&bytes).await;
                            let _ = tls.flush().await;
                        }
                        Say::Wait(time) => tokio::time::sleep(time).await,
                    }
                }
                let _ = tls.shutdown().await;
            }
        });
        Self { port, root, asked }
    }

    fn url(&self, path: &str) -> String {
        format!("https://localhost:{}{path}", self.port)
    }

    fn options(&self, limit: u64) -> HttpsOptions {
        HttpsOptions {
            connect: Duration::from_secs(5),
            idle: Duration::from_millis(400),
            extra_roots: vec![self.root.clone()],
            ..HttpsOptions::up_to(limit)
        }
    }

    async fn fetch(&self, limit: u64) -> Result<Vec<u8>, HttpsError> {
        let mut body = Vec::new();
        let got = get(
            &self.url("/download/update.json"),
            &self.options(limit),
            |piece| {
                body.extend_from_slice(piece);
                Ok(())
            },
        )
        .await?;
        assert_eq!(got, body.len() as u64);
        Ok(body)
    }
}

fn say(text: &str) -> Vec<Say> {
    vec![Say::Bytes(text.as_bytes().to_vec())]
}

#[tokio::test]
async fn a_file_arrives_whole_with_or_without_its_length_announced() {
    for answer in [
        "HTTP/1.1 200 OK\r\nContent-Length: 11\r\n\r\nhello there",
        "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nhello there",
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n6\r\nhello \r\n5\r\nthere\r\n0\r\n\r\n",
    ] {
        let server = Server::new(say(answer)).await;
        assert_eq!(server.fetch(100).await.unwrap(), b"hello there");
    }
}

#[tokio::test]
async fn the_request_says_nothing_about_this_computer() {
    let server = Server::new(say("HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")).await;
    server.fetch(100).await.unwrap();
    let asked = server.asked.lock().unwrap().to_lowercase();
    let mut lines: Vec<&str> = asked.trim_end().split("\r\n").collect();
    lines.sort_unstable();
    assert_eq!(
        lines,
        [
            "accept: */*",
            "get /download/update.json http/1.1",
            &format!("host: localhost:{}", server.port),
            "user-agent: remu",
        ]
    );
}

#[tokio::test]
async fn more_than_the_limit_is_refused_whether_announced_or_not() {
    for answer in [
        "HTTP/1.1 200 OK\r\nContent-Length: 11\r\n\r\nhello there",
        "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nhello there",
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nb\r\nhello there\r\n0\r\n\r\n",
    ] {
        let server = Server::new(say(answer)).await;
        let refused = server.fetch(10).await;
        assert!(
            matches!(refused, Err(HttpsError::TooLarge { .. })),
            "{refused:?}"
        );
    }
}

#[tokio::test]
async fn an_answer_that_is_not_the_file_is_an_error() {
    for (answer, expected) in [
        ("HTTP/1.1 404 Not Found\r\nContent-Length: 2\r\n\r\nno", 404),
        // Not followed: what is fetched is at the address or nowhere.
        (
            "HTTP/1.1 302 Found\r\nLocation: https://example.com/\r\nContent-Length: 0\r\n\r\n",
            302,
        ),
    ] {
        let server = Server::new(say(answer)).await;
        assert!(matches!(
            server.fetch(100).await,
            Err(HttpsError::Status { status, .. }) if status == expected
        ));
    }
}

#[tokio::test]
async fn a_connection_that_breaks_off_or_makes_no_sense_is_an_error() {
    for answer in [
        "HTTP/1.1 200 OK\r\nContent-Length: 50\r\n\r\nhello",
        "",
        "SSH-2.0-OpenSSH_9.6\r\n",
    ] {
        let server = Server::new(say(answer)).await;
        let broken = server.fetch(100).await;
        assert!(
            matches!(broken, Err(HttpsError::Broken { .. })),
            "{answer:?}: {broken:?}"
        );
    }
}

#[tokio::test]
async fn a_server_that_falls_silent_half_way_is_not_waited_for_forever() {
    let mut says = say("HTTP/1.1 200 OK\r\nContent-Length: 11\r\n\r\nhello ");
    says.push(Say::Wait(Duration::from_secs(20)));
    let server = Server::new(says).await;
    let gave_up = tokio::time::timeout(Duration::from_secs(5), server.fetch(100)).await;
    assert!(matches!(gave_up, Ok(Err(HttpsError::TimedOut { .. }))));
}

#[tokio::test]
async fn a_server_nobody_vouches_for_is_not_talked_to() {
    let server = Server::new(say("HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")).await;
    let options = HttpsOptions {
        extra_roots: Vec::new(),
        ..server.options(100)
    };
    let refused = get(&server.url("/"), &options, |_| Ok(())).await;
    assert!(matches!(refused, Err(HttpsError::Insecure { .. })));
    // The certificate is for the name, not for the address behind it.
    let by_address = format!("https://127.0.0.1:{}/", server.port);
    let refused = get(&by_address, &server.options(100), |_| Ok(())).await;
    assert!(matches!(refused, Err(HttpsError::Insecure { .. })));
}

#[tokio::test]
async fn only_https_addresses_are_fetched() {
    for bad in [
        "http://localhost/",
        "wss://localhost/",
        "localhost",
        "file:///etc/hosts",
        "https://",
        "",
    ] {
        let refused = get(bad, &HttpsOptions::up_to(1), |_| Ok(())).await;
        assert!(matches!(refused, Err(HttpsError::BadUrl)), "{bad}");
    }
}

#[tokio::test]
async fn nobody_listening_is_said_as_that() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let url = format!("https://127.0.0.1:{port}/");
    let refused = get(&url, &HttpsOptions::up_to(1), |_| Ok(())).await;
    assert!(matches!(refused, Err(HttpsError::Unreachable { .. })));
}
