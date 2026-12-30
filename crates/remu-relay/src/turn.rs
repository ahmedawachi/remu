//! The ICE servers a registered desk is offered, and the TURN credentials the
//! relay mints for them.
//!
//! The credential is coturn's REST credential (`use-auth-secret`): the relay
//! and coturn share a secret, the username is `"<unix expiry>:<label>"` and the
//! password is `base64(HMAC-SHA1(secret, username))`, which coturn recomputes
//! for itself. Nothing is stored and nothing is shared at run time, so minting
//! costs one HMAC. The desk never sees the secret.

use std::fmt;
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use hmac::{Hmac, Mac};
use remu_proto::{PeerId, ServerToClient, TurnServer};
use sha1::Sha1;

/// How long a minted credential stays good for creating a new allocation.
/// An allocation made in time lives as long as its session, so this bounds how
/// stale a cached credential may be, not how long a session may last.
pub const DEFAULT_TURN_TTL_SECS: u32 = 43_200;

/// Lifetimes an operator may choose. Under ten minutes a desk that cached its
/// offer would keep finding it expired; over a day a leaked credential is
/// worth too much.
pub const TURN_TTL_RANGE: RangeInclusive<u32> = 600..=86_400;

/// A shorter shared secret is guessable from one observed credential.
pub const MIN_TURN_SECRET_BYTES: usize = 16;

/// Why the TURN and STUN settings cannot be served. Each is one sentence for
/// the operator; none of them carries the secret.
#[derive(Debug, thiserror::Error)]
pub enum IceConfigError {
    #[error("a TURN URL is set but no TURN secret file is; coturn would refuse every credential")]
    TurnWithoutSecret,
    #[error("a TURN secret file is set but no TURN URL is; nothing would use it")]
    SecretWithoutTurn,
    #[error("could not read the TURN secret file {path}: {source}")]
    UnreadableSecret {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("the TURN secret file {path} is empty")]
    EmptySecret { path: PathBuf },
    #[error(
        "the TURN secret in {path} is shorter than {MIN_TURN_SECRET_BYTES} bytes; \
         a short secret can be guessed from one credential"
    )]
    ShortSecret { path: PathBuf },
    #[error("{url:?} is not a {scheme} URL (expected {scheme}:host[:port])")]
    BadUrl { url: String, scheme: &'static str },
    #[error(
        "{url:?} is TURN over TCP or TLS; Remu desks only speak TURN over UDP, \
         so it would be advertised and never used"
    )]
    TurnNotUdp { url: String },
    #[error(
        "a TURN credential lifetime of {0} seconds is outside {min}..={max} seconds",
        min = TURN_TTL_RANGE.start(),
        max = TURN_TTL_RANGE.end()
    )]
    TtlOutOfRange(u32),
}

/// The secret shared with coturn, already keyed into an HMAC.
///
/// Keying once at start-up means minting cannot fail later, and the secret's
/// bytes are not kept anywhere they could be printed. `Debug` says only that
/// there is one.
#[derive(Clone)]
pub struct TurnSecret {
    mac: Hmac<Sha1>,
}

impl fmt::Debug for TurnSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TurnSecret(..)")
    }
}

impl TurnSecret {
    /// Reads the secret from the first line of `path`, trimmed: the same
    /// bytes coturn's `static-auth-secret` holds.
    pub fn from_file(path: &Path) -> Result<Self, IceConfigError> {
        let raw =
            std::fs::read_to_string(path).map_err(|source| IceConfigError::UnreadableSecret {
                path: path.to_owned(),
                source,
            })?;
        let line = raw.lines().next().unwrap_or_default().trim();
        if line.is_empty() {
            return Err(IceConfigError::EmptySecret {
                path: path.to_owned(),
            });
        }
        if line.len() < MIN_TURN_SECRET_BYTES {
            return Err(IceConfigError::ShortSecret {
                path: path.to_owned(),
            });
        }
        Ok(Self::from_bytes(line.as_bytes()))
    }

    fn from_bytes(secret: &[u8]) -> Self {
        // Reached only at start-up, from the operator's file, never from a
        // peer: HMAC accepts keys of any length, so this cannot fail.
        let mac =
            <Hmac<Sha1> as Mac>::new_from_slice(secret).expect("HMAC accepts keys of any length");
        Self { mac }
    }

    fn hmac(&self, message: &[u8]) -> Vec<u8> {
        let mut mac = self.mac.clone();
        mac.update(message);
        mac.finalize().into_bytes().to_vec()
    }

    /// A stable name for a desk in TURN usernames that is not its ID.
    ///
    /// The username travels in clear in every STUN message and lands in
    /// coturn's log, so the ID itself there would hand the dialling address of
    /// every relayed desk to anyone on the path. This is stable per ID, so
    /// coturn's per-user quota still counts per desk, and meaningless without
    /// the secret.
    pub fn label(&self, id: PeerId) -> String {
        let digest = self.hmac(format!("remu-label:{id}").as_bytes());
        hex::encode(&digest[..8])
    }

    /// Mints a credential good for new allocations until `now_unix + ttl`.
    /// Returns `(username, credential)`.
    pub fn mint(&self, label: &str, now_unix: u64, ttl: u32) -> (String, String) {
        let username = format!("{}:{label}", now_unix.saturating_add(u64::from(ttl)));
        let credential =
            base64::engine::general_purpose::STANDARD.encode(self.hmac(username.as_bytes()));
        (username, credential)
    }
}

/// A TURN server this relay hands credentials for.
#[derive(Debug, Clone)]
pub struct Turn {
    pub urls: Vec<String>,
    pub secret: TurnSecret,
    pub ttl_seconds: u32,
}

/// What a registered desk is told about ICE servers.
#[derive(Debug, Clone, Default)]
pub struct IceConfig {
    /// Advertised as given.
    pub stun_urls: Vec<String>,
    pub turn: Option<Turn>,
}

impl IceConfig {
    /// Checks the operator's settings and reads the secret, once, at start-up.
    pub fn build(
        stun_urls: Vec<String>,
        turn_urls: Vec<String>,
        secret_file: Option<&Path>,
        ttl_seconds: u32,
    ) -> Result<Self, IceConfigError> {
        let stun_urls = clean(stun_urls);
        let turn_urls = clean(turn_urls);
        for url in &stun_urls {
            check_url(url, "stun")?;
        }
        for url in &turn_urls {
            check_url(url, "turn")?;
        }

        let turn = match (turn_urls.is_empty(), secret_file) {
            (true, None) => None,
            (true, Some(_)) => return Err(IceConfigError::SecretWithoutTurn),
            (false, None) => return Err(IceConfigError::TurnWithoutSecret),
            (false, Some(path)) => {
                if !TURN_TTL_RANGE.contains(&ttl_seconds) {
                    return Err(IceConfigError::TtlOutOfRange(ttl_seconds));
                }
                Some(Turn {
                    urls: turn_urls,
                    secret: TurnSecret::from_file(path)?,
                    ttl_seconds,
                })
            }
        };
        Ok(Self { stun_urls, turn })
    }

    pub fn has_turn(&self) -> bool {
        self.turn.is_some()
    }

    /// The `ice-servers` message for `id`, minted at `now_unix`.
    ///
    /// With nothing configured it is still sent, with nothing in it, so the
    /// desk can tell "this relay has none" from "not answered yet".
    pub fn offer(&self, id: PeerId, now_unix: u64) -> ServerToClient {
        let (turn, ttl_seconds) = match &self.turn {
            Some(turn) => {
                let (username, credential) =
                    turn.secret
                        .mint(&turn.secret.label(id), now_unix, turn.ttl_seconds);
                (
                    vec![TurnServer {
                        urls: turn.urls.clone(),
                        username,
                        credential,
                    }],
                    turn.ttl_seconds,
                )
            }
            None => (Vec::new(), 0),
        };
        ServerToClient::IceServers {
            stun: self.stun_urls.clone(),
            turn,
            ttl_seconds,
        }
    }
}

/// Seconds since the Unix epoch. A clock set before 1970 mints credentials
/// that are already expired, which coturn then refuses: wrong, but safe.
pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default()
}

/// Drops the empty entries a trailing comma in an environment list leaves.
fn clean(urls: Vec<String>) -> Vec<String> {
    urls.into_iter()
        .map(|u| u.trim().to_owned())
        .filter(|u| !u.is_empty())
        .collect()
}

/// `scheme:host[:port][?transport=udp]`, the RFC 7064/7065 shapes a desk can
/// use. Only the parts a desk relies on are checked; the host is not resolved.
fn check_url(url: &str, scheme: &'static str) -> Result<(), IceConfigError> {
    let bad = || IceConfigError::BadUrl {
        url: url.to_owned(),
        scheme,
    };
    if scheme == "turn" && (url.starts_with("turns:") || url.contains("transport=tcp")) {
        return Err(IceConfigError::TurnNotUdp {
            url: url.to_owned(),
        });
    }
    let rest = url
        .strip_prefix(scheme)
        .and_then(|r| r.strip_prefix(':'))
        .ok_or_else(bad)?;
    let (authority, query) = match rest.split_once('?') {
        Some((authority, query)) => (authority, Some(query)),
        None => (rest, None),
    };
    if let Some(query) = query {
        if scheme != "turn" || query != "transport=udp" {
            return Err(bad());
        }
    }
    let (host_ok, port) = match authority.strip_prefix('[') {
        Some(v6) => {
            let (host, after) = v6.split_once(']').ok_or_else(bad)?;
            let port = match after {
                "" => None,
                after => Some(after.strip_prefix(':').ok_or_else(bad)?),
            };
            (host.parse::<std::net::Ipv6Addr>().is_ok(), port)
        }
        None => {
            let (host, port) = match authority.split_once(':') {
                Some((host, port)) => (host, Some(port)),
                None => (authority, None),
            };
            let named = !host.is_empty()
                && host
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'));
            (named, port)
        }
    };
    let port_ok = port.is_none_or(|p| p.parse::<u16>().is_ok_and(|p| p != 0));
    if host_ok && port_ok {
        Ok(())
    } else {
        Err(bad())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    /// coturn's own secret on the public server is 43 base64url characters.
    const SECRET: &str = "pS3kQ0r7m2Vb1xYc9dLzT4wN8hJf6aGe5uKiOlRqWsE";

    fn secret() -> TurnSecret {
        TurnSecret::from_bytes(SECRET.as_bytes())
    }

    fn peer(n: u32) -> PeerId {
        PeerId::new(n).unwrap()
    }

    /// A secret file in a fresh directory, removed when the guard drops.
    struct SecretFile {
        dir: PathBuf,
        path: PathBuf,
    }

    impl SecretFile {
        fn new(name: &str, contents: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "remu-relay-turn-{name}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("turn.secret");
            std::fs::File::create(&path)
                .unwrap()
                .write_all(contents.as_bytes())
                .unwrap();
            Self { dir, path }
        }
    }

    impl Drop for SecretFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn mints_exactly_what_coturn_recomputes() {
        // The expected credential was computed outside Rust, with
        // `printf %s "$user" | openssl dgst -sha1 -hmac "$SECRET" -binary | base64`.
        let (username, credential) = secret().mint("5f0c9a1e7b3d2a48", 1_798_632_000, 43_200);
        assert_eq!(username, "1798675200:5f0c9a1e7b3d2a48");
        assert_eq!(credential, "5e6kb1CZ5AzX3p51CTulkTXOgvI=");
        assert_eq!(credential, reference_credential(SECRET, &username));
    }

    /// HMAC-SHA1 written out from RFC 2104 over `sha1` alone, so the test does
    /// not merely compare the `hmac` crate against itself.
    fn reference_credential(key: &str, message: &str) -> String {
        use sha1::Digest;
        let mut block = [0u8; 64];
        block[..key.len()].copy_from_slice(key.as_bytes());
        let ipad: Vec<u8> = block.iter().map(|b| b ^ 0x36).collect();
        let opad: Vec<u8> = block.iter().map(|b| b ^ 0x5c).collect();
        let inner = Sha1::new()
            .chain_update(&ipad)
            .chain_update(message.as_bytes())
            .finalize();
        let outer = Sha1::new()
            .chain_update(&opad)
            .chain_update(inner)
            .finalize();
        base64::engine::general_purpose::STANDARD.encode(outer)
    }

    #[test]
    fn the_username_expires_ttl_seconds_from_now() {
        let (username, _) = secret().mint("abc", 1_000, 600);
        assert_eq!(username, "1600:abc");
    }

    #[test]
    fn an_expiry_past_the_end_of_time_saturates_instead_of_wrapping() {
        let (username, _) = secret().mint("abc", u64::MAX - 1, 600);
        assert_eq!(username, format!("{}:abc", u64::MAX));
    }

    #[test]
    fn the_label_is_stable_per_desk_and_does_not_contain_its_id() {
        let s = secret();
        let a = s.label(peer(123_456_789));
        assert_eq!(a, s.label(peer(123_456_789)));
        assert_ne!(a, s.label(peer(123_456_780)));
        assert_eq!(a.len(), 16);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
        assert!(!a.contains("123456789"));
    }

    #[test]
    fn a_different_secret_gives_a_different_label_and_credential() {
        let other = TurnSecret::from_bytes(b"another-secret-of-enough-length");
        assert_ne!(
            secret().label(peer(123_456_789)),
            other.label(peer(123_456_789))
        );
        assert_ne!(secret().mint("x", 1, 600).1, other.mint("x", 1, 600).1);
    }

    #[test]
    fn debug_output_never_contains_the_secret() {
        let config = IceConfig {
            stun_urls: Vec::new(),
            turn: Some(Turn {
                urls: vec!["turn:relay.example:3478".into()],
                secret: secret(),
                ttl_seconds: 600,
            }),
        };
        let printed = format!("{config:?}");
        assert!(!printed.contains(SECRET), "{printed}");
        assert!(printed.contains("TurnSecret(..)"));
    }

    #[test]
    fn the_offer_carries_stun_turn_a_fresh_credential_and_the_lifetime() {
        let file = SecretFile::new("offer", &format!("{SECRET}\n"));
        let config = IceConfig::build(
            vec!["stun:remu.guardyn.dev:3478".into()],
            vec!["turn:remu.guardyn.dev:3478".into()],
            Some(&file.path),
            DEFAULT_TURN_TTL_SECS,
        )
        .unwrap();
        let id = peer(123_456_789);
        match config.offer(id, 1_000_000) {
            ServerToClient::IceServers {
                stun,
                turn,
                ttl_seconds,
            } => {
                assert_eq!(stun, vec!["stun:remu.guardyn.dev:3478"]);
                assert_eq!(ttl_seconds, DEFAULT_TURN_TTL_SECS);
                assert_eq!(turn.len(), 1);
                assert_eq!(turn[0].urls, vec!["turn:remu.guardyn.dev:3478"]);
                let label = secret().label(id);
                assert_eq!(turn[0].username, format!("1043200:{label}"));
                assert_eq!(
                    turn[0].credential,
                    reference_credential(SECRET, &turn[0].username)
                );
            }
            other => panic!("expected ice-servers, got {other:?}"),
        }
    }

    #[test]
    fn with_nothing_configured_the_offer_is_sent_empty() {
        let config = IceConfig::build(Vec::new(), Vec::new(), None, DEFAULT_TURN_TTL_SECS).unwrap();
        assert!(!config.has_turn());
        assert_eq!(
            config.offer(peer(123_456_789), 1),
            ServerToClient::IceServers {
                stun: Vec::new(),
                turn: Vec::new(),
                ttl_seconds: 0
            }
        );
    }

    #[test]
    fn stun_alone_is_offered_without_a_secret() {
        let config = IceConfig::build(
            vec!["stun:stun.example:3478".into(), String::new()],
            Vec::new(),
            None,
            DEFAULT_TURN_TTL_SECS,
        )
        .unwrap();
        assert_eq!(config.stun_urls, vec!["stun:stun.example:3478"]);
        assert!(!config.has_turn());
    }

    #[test]
    fn refuses_turn_without_a_secret_and_a_secret_without_turn() {
        let file = SecretFile::new("pairing", SECRET);
        assert!(matches!(
            IceConfig::build(Vec::new(), vec!["turn:a.example".into()], None, 600),
            Err(IceConfigError::TurnWithoutSecret)
        ));
        assert!(matches!(
            IceConfig::build(Vec::new(), Vec::new(), Some(&file.path), 600),
            Err(IceConfigError::SecretWithoutTurn)
        ));
    }

    #[test]
    fn refuses_to_start_on_a_missing_empty_or_short_secret_file() {
        let turn = || vec!["turn:a.example:3478".to_owned()];
        let missing = std::env::temp_dir().join("remu-relay-turn-no-such-file/turn.secret");
        assert!(matches!(
            IceConfig::build(Vec::new(), turn(), Some(&missing), 600),
            Err(IceConfigError::UnreadableSecret { .. })
        ));

        let empty = SecretFile::new("empty", "\n  \n");
        assert!(matches!(
            IceConfig::build(Vec::new(), turn(), Some(&empty.path), 600),
            Err(IceConfigError::EmptySecret { .. })
        ));

        let short = SecretFile::new("short", "abc123\n");
        let err = IceConfig::build(Vec::new(), turn(), Some(&short.path), 600).unwrap_err();
        assert!(matches!(err, IceConfigError::ShortSecret { .. }));
        assert!(
            !err.to_string().contains("abc123"),
            "an error must never print the secret: {err}"
        );
    }

    #[test]
    fn reads_only_the_first_line_of_the_secret_file_trimmed() {
        let file = SecretFile::new("lines", &format!("  {SECRET}  \nsomething else\n"));
        let config = IceConfig::build(
            Vec::new(),
            vec!["turn:a.example".into()],
            Some(&file.path),
            600,
        )
        .unwrap();
        let minted = config.turn.unwrap().secret.mint("x", 1, 600);
        assert_eq!(minted, secret().mint("x", 1, 600));
    }

    #[test]
    fn refuses_a_lifetime_outside_ten_minutes_to_a_day() {
        let file = SecretFile::new("ttl", SECRET);
        for ttl in [0, 599, 86_401] {
            assert!(matches!(
                IceConfig::build(Vec::new(), vec!["turn:a.example".into()], Some(&file.path), ttl),
                Err(IceConfigError::TtlOutOfRange(t)) if t == ttl
            ));
        }
    }

    #[test]
    fn refuses_turn_over_tcp_or_tls() {
        for url in ["turns:a.example:5349", "turn:a.example:3478?transport=tcp"] {
            assert!(matches!(
                check_url(url, "turn"),
                Err(IceConfigError::TurnNotUdp { .. })
            ));
        }
    }

    #[test]
    fn accepts_the_url_shapes_a_desk_can_use() {
        for url in [
            "turn:remu.guardyn.dev:3478",
            "turn:remu.guardyn.dev",
            "turn:203.0.113.7:3478?transport=udp",
            "turn:[2001:db8::1]:3478",
        ] {
            check_url(url, "turn").unwrap_or_else(|e| panic!("{url}: {e}"));
        }
        check_url("stun:remu.guardyn.dev:3478", "stun").unwrap();
    }

    #[test]
    fn refuses_urls_that_do_not_parse() {
        for (url, scheme) in [
            ("remu.guardyn.dev:3478", "turn"),
            ("turn:", "turn"),
            ("turn::3478", "turn"),
            ("turn:a.example:99999", "turn"),
            ("turn:a.example:0", "turn"),
            ("turn:a b.example", "turn"),
            ("turn:a.example?transport=sctp", "turn"),
            ("stun:a.example?transport=udp", "stun"),
            ("turn:a.example:3478", "stun"),
            ("stun:[2001:db8::1:3478", "stun"),
            ("stun:[not-v6]:3478", "stun"),
            ("turn:a:b:3478", "turn"),
            ("http://a.example", "stun"),
        ] {
            assert!(
                matches!(check_url(url, scheme), Err(IceConfigError::BadUrl { .. })),
                "{url} should be refused as {scheme}"
            );
        }
    }
}
