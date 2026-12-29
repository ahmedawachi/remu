//! The relay client through TLS, the way the public server is reached.
//!
//! In front of a real relay sits a TLS terminator that is what nginx is to the
//! public relay, minus HTTP awareness: it decrypts and copies bytes to the
//! relay's plain port. Certificates come from a throwaway authority made per
//! test, which the client under test trusts through `extra_roots` and nothing
//! else does, so the failure cases see exactly what a stranger's desk would.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use rcgen::{
    BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair,
};
use remu_proto::{ClientToServer, PeerId, ServerToClient, SessionId};
use remu_relay::{Relay, RelayConfig};
use remu_session::{dial, DialError, DialOptions, RelayClient, RelayEvent, RelayOptions};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::task::JoinHandle;
use tokio_rustls::TlsAcceptor;

const DEADLINE: Duration = Duration::from_secs(10);

/// A throwaway certificate authority.
struct Authority {
    cert: CertificateDer<'static>,
    issuer: Issuer<'static, KeyPair>,
}

impl Authority {
    fn new() -> Self {
        let mut params = CertificateParams::new(Vec::<String>::new()).expect("ca params");
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params
            .distinguished_name
            .push(DnType::CommonName, "Remu test authority");
        let key = KeyPair::generate().expect("ca key");
        let cert = params.self_signed(&key).expect("self-signed ca");
        Self {
            cert: cert.der().clone(),
            issuer: Issuer::new(params, key),
        }
    }

    /// A server certificate for `name`.
    fn leaf(&self, name: &str, validity: Validity) -> Leaf {
        let mut params = CertificateParams::new(vec![name.to_string()]).expect("leaf params");
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        if validity == Validity::ExpiredIn2020 {
            params.not_before = rcgen::date_time_ymd(2019, 1, 1);
            params.not_after = rcgen::date_time_ymd(2020, 1, 1);
        }
        let key = KeyPair::generate().expect("leaf key");
        let cert = params.signed_by(&key, &self.issuer).expect("signed leaf");
        Leaf {
            chain: vec![cert.der().clone()],
            key: PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der())),
        }
    }
}

/// How long a test certificate is valid for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Validity {
    /// rcgen's default, decades either side of now.
    Current,
    /// Valid only during 2019.
    ExpiredIn2020,
}

struct Leaf {
    chain: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
}

/// A relay on a loopback ephemeral port. Stops when dropped.
struct TestRelay {
    addr: SocketAddr,
    task: JoinHandle<()>,
}

impl TestRelay {
    async fn start() -> Self {
        let relay = Relay::bind(RelayConfig {
            host: IpAddr::V4(Ipv4Addr::LOCALHOST),
            port: 0,
            ..RelayConfig::default()
        })
        .await
        .expect("bind the relay");
        let addr = relay.local_addr();
        let task = tokio::spawn(async move {
            let _ = relay.serve_with_shutdown(std::future::pending()).await;
        });
        Self { addr, task }
    }
}

impl Drop for TestRelay {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Terminates TLS with `leaf` and copies the plaintext to `upstream`.
struct Terminator {
    port: u16,
    task: JoinHandle<()>,
}

impl Terminator {
    async fn start(leaf: Leaf, upstream: SocketAddr) -> Self {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("ring supports the default versions")
            .with_no_client_auth()
            .with_single_cert(leaf.chain, leaf.key)
            .expect("a usable test certificate");
        let acceptor = TlsAcceptor::from(Arc::new(config));
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let task = tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    // A refused handshake is what several tests are about; it
                    // simply ends this connection.
                    let Ok(mut tls) = acceptor.accept(tcp).await else {
                        return;
                    };
                    let Ok(mut plain) = TcpStream::connect(upstream).await else {
                        return;
                    };
                    let _ = tokio::io::copy_bidirectional(&mut tls, &mut plain).await;
                });
            }
        });
        Self { port, task }
    }
}

impl Drop for Terminator {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn trusting(authority: &Authority) -> DialOptions {
    DialOptions {
        extra_roots: vec![authority.cert.clone()],
        ..DialOptions::default()
    }
}

/// Waits for the first event `pick` accepts, skipping the rest.
async fn wait_for<T>(
    events: &mut UnboundedReceiver<RelayEvent>,
    mut pick: impl FnMut(RelayEvent) -> Option<T>,
) -> T {
    tokio::time::timeout(DEADLINE, async {
        loop {
            let event = events.recv().await.expect("the relay client stopped");
            if let RelayEvent::Unreachable(err) = &event {
                panic!("the relay was unreachable: {err}");
            }
            if let Some(found) = pick(event) {
                return found;
            }
        }
    })
    .await
    .expect("the expected relay event did not arrive in time")
}

async fn welcomed(events: &mut UnboundedReceiver<RelayEvent>) -> PeerId {
    wait_for(events, |event| match event {
        RelayEvent::Welcome { peer_id, .. } => Some(peer_id),
        _ => None,
    })
    .await
}

#[tokio::test]
async fn a_desk_registers_through_tls_and_two_desks_signal_each_other() {
    let authority = Authority::new();
    let relay = TestRelay::start().await;
    let tls = Terminator::start(authority.leaf("localhost", Validity::Current), relay.addr).await;
    let url = format!("wss://localhost:{}", tls.port);
    let options = RelayOptions {
        dial: trusting(&authority),
        ..RelayOptions::default()
    };

    let alice = RelayClient::connect_with(&url, Some("Alice".into()), None, options.clone());
    let bob = RelayClient::connect_with(&url, Some("Bob".into()), None, options);
    let mut alice_events = alice.events().expect("first take");
    let mut bob_events = bob.events().expect("first take");
    let alice_id = welcomed(&mut alice_events).await;
    let bob_id = welcomed(&mut bob_events).await;
    assert_ne!(alice_id, bob_id);

    let session_id = SessionId::random();
    alice.send(ClientToServer::Connect {
        to: bob_id,
        session_id,
    });
    let (from, from_alias) = wait_for(&mut bob_events, |event| match event {
        RelayEvent::Message(ServerToClient::Connect {
            from,
            from_alias,
            session_id: sid,
        }) if sid == session_id => Some((from, from_alias)),
        _ => None,
    })
    .await;
    assert_eq!(from, alice_id);
    assert_eq!(from_alias.as_deref(), Some("Alice"));

    bob.send(ClientToServer::Challenge {
        to: alice_id,
        session_id,
        nonce: "a-nonce".into(),
        needs_password: false,
    });
    let (from, nonce) = wait_for(&mut alice_events, |event| match event {
        RelayEvent::Message(ServerToClient::Challenge {
            from,
            nonce,
            session_id: sid,
            ..
        }) if sid == session_id => Some((from, nonce)),
        _ => None,
    })
    .await;
    assert_eq!(from, bob_id);
    assert_eq!(nonce, "a-nonce");

    alice.shutdown();
    bob.shutdown();
}

#[tokio::test]
async fn without_the_test_root_the_certificate_is_not_trusted() {
    let authority = Authority::new();
    let relay = TestRelay::start().await;
    let tls = Terminator::start(authority.leaf("localhost", Validity::Current), relay.addr).await;

    let err = dial(
        &format!("wss://localhost:{}", tls.port),
        &DialOptions::default(),
    )
    .await
    .expect_err("a stranger's certificate must be refused");
    assert_eq!(
        err,
        DialError::UntrustedCertificate {
            host: "localhost".into()
        }
    );
    assert!(err
        .to_string()
        .contains("not signed by an authority this computer trusts"));
}

#[tokio::test]
async fn the_relay_client_reports_an_untrusted_certificate_and_keeps_trying() {
    let authority = Authority::new();
    let relay = TestRelay::start().await;
    let tls = Terminator::start(authority.leaf("localhost", Validity::Current), relay.addr).await;

    let client = RelayClient::connect(&format!("wss://localhost:{}", tls.port), None, None);
    let mut events = client.events().expect("first take");
    for _ in 0..2 {
        let event = tokio::time::timeout(DEADLINE, events.recv())
            .await
            .expect("an event in time")
            .expect("the client keeps running");
        assert!(
            matches!(
                event,
                RelayEvent::Unreachable(DialError::UntrustedCertificate { .. })
            ),
            "got {event:?}"
        );
    }
    client.shutdown();
}

#[tokio::test]
async fn a_certificate_for_another_name_is_issued_for_a_different_name() {
    let authority = Authority::new();
    let relay = TestRelay::start().await;
    let tls = Terminator::start(
        authority.leaf("relay.example.com", Validity::Current),
        relay.addr,
    )
    .await;

    let err = dial(
        &format!("wss://localhost:{}", tls.port),
        &trusting(&authority),
    )
    .await
    .expect_err("a certificate for another name must be refused");
    assert!(
        matches!(err, DialError::WrongHostName { .. }),
        "got {err:?}"
    );
    assert!(err.to_string().contains("issued for a different name"));
}

#[tokio::test]
async fn a_certificate_that_expired_in_2020_has_expired() {
    let authority = Authority::new();
    let relay = TestRelay::start().await;
    let leaf = authority.leaf("localhost", Validity::ExpiredIn2020);
    let tls = Terminator::start(leaf, relay.addr).await;

    let err = dial(
        &format!("wss://localhost:{}", tls.port),
        &trusting(&authority),
    )
    .await
    .expect_err("an expired certificate must be refused");
    assert!(
        matches!(err, DialError::ExpiredCertificate { .. }),
        "got {err:?}"
    );
    assert!(err.to_string().contains("has expired"));
}

#[tokio::test]
async fn a_wss_address_pointed_at_the_plain_port_answered_without_encryption() {
    let relay = TestRelay::start().await;

    let err = dial(
        &format!("wss://localhost:{}", relay.addr.port()),
        &DialOptions::default(),
    )
    .await
    .expect_err("plaintext must not pass for TLS");
    assert!(matches!(err, DialError::NotTls { .. }), "got {err:?}");
    assert!(err.to_string().contains("answered without encryption"));
}

#[tokio::test]
async fn a_ws_address_pointed_at_the_tls_port_did_not_answer_as_a_plain_relay() {
    let authority = Authority::new();
    let relay = TestRelay::start().await;
    let tls = Terminator::start(authority.leaf("localhost", Validity::Current), relay.addr).await;

    let err = dial(
        &format!("ws://localhost:{}", tls.port),
        &DialOptions::default(),
    )
    .await
    .expect_err("a TLS port must not pass for a plain relay");
    assert!(matches!(err, DialError::NeedsTls { .. }), "got {err:?}");
    assert!(err.to_string().contains("wss://"));
}

/// The real thing: the public server's certificate chain, its proxy and the
/// WebSocket upgrade, with only the roots a fresh install has. Needs the
/// internet, so it runs with the other ignored tests.
#[tokio::test]
#[ignore = "needs the internet"]
async fn the_public_relay_answers_through_tls() {
    let socket = dial(
        remu_proto::settings::DEFAULT_RELAY_URL,
        &DialOptions::default(),
    )
    .await;
    if let Err(err) = &socket {
        panic!("{err}");
    }
}
