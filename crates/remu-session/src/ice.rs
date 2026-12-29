//! Which STUN and TURN servers a session gathers candidates from.
//!
//! One place decides, from three sources: what the connected relay offered in
//! `ice-servers` (its STUN servers and a TURN server with a short-lived
//! credential), the user's own TURN entry, and, only when the relay offered no
//! STUN at all, Remu's public STUN server. Every URL is checked here, before
//! webrtc sees it, so an entry it would refuse is dropped with a reason rather
//! than failing the whole peer connection, and an entry it would accept but
//! never use is not silently carried along.

use std::time::{Duration, Instant};

use remu_proto::{TurnConfig, TurnServer};
use rtc::ice::url::{ProtoType, SchemeType, Url};
use webrtc::peer_connection::RTCIceServer;

/// STUN used when the relay offers none: Remu's public server, on the same
/// host as the public relay. Never a third party's.
pub const DEFAULT_STUN_URLS: &[&str] = &["stun:remu.guardyn.dev:3478"];

/// A relay credential with less life than this left is not used. It only has
/// to be valid when the allocation is made, but gathering, a TURN round trip
/// and a slow link all come first.
pub const MIN_CREDENTIAL_LIFE: Duration = Duration::from_secs(60);

/// One STUN or TURN server, with the credential TURN needs.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct IceServer {
    pub urls: Vec<String>,
    pub username: String,
    pub credential: String,
}

/// The servers one session gathers from. Empty means local candidates only.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct IceConfig {
    pub servers: Vec<IceServer>,
}

impl IceConfig {
    /// The servers in the form webrtc configures.
    pub(crate) fn to_servers(&self) -> Vec<RTCIceServer> {
        self.servers
            .iter()
            .map(|server| RTCIceServer {
                urls: server.urls.clone(),
                username: server.username.clone(),
                credential: server.credential.clone(),
            })
            .collect()
    }
}

/// The latest `ice-servers` a relay sent, and when it arrived.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IceOffer {
    pub stun: Vec<String>,
    pub turn: Vec<TurnServer>,
    /// How long the TURN credentials stay good for new allocations, from
    /// `received`. Zero when the relay sent no TURN.
    pub ttl: Duration,
    pub received: Instant,
}

impl IceOffer {
    /// Whether the TURN credentials can still be relied on at `now`.
    ///
    /// A relay that sends TURN with no lifetime has not said when it expires;
    /// it is used and left to the TURN server to refuse.
    fn turn_fresh(&self, now: Instant) -> bool {
        if self.ttl.is_zero() {
            return true;
        }
        let expires = self.received + self.ttl;
        expires.saturating_duration_since(now) >= MIN_CREDENTIAL_LIFE
    }
}

/// Why an ICE server entry was left out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum IceWarning {
    #[error("a TURN server needs a username and a credential; this entry is ignored")]
    TurnNeedsCredentials,
    #[error(
        "TURN over TCP is not supported yet, only turn: addresses over UDP; this entry is ignored"
    )]
    TurnOverTcpUnsupported,
    #[error("turns: and stuns: addresses are not supported yet; this entry is ignored")]
    TlsUnsupported,
    #[error("not a stun: or turn: address; this entry is ignored")]
    UnparseableUrl,
    #[error("the relay's TURN credential has expired; ask the relay for a new one")]
    CredentialExpired,
}

/// Everything [`plan`] decides from.
#[derive(Debug, Clone, Copy)]
pub struct IceInputs<'a> {
    /// What the connected relay offered, if it has said anything yet.
    pub offered: Option<&'a IceOffer>,
    /// The user's own TURN entry from Settings.
    pub own_turn: &'a TurnConfig,
    pub now: Instant,
}

/// The servers a new session uses, and every entry dropped on the way with why.
pub fn plan(inputs: &IceInputs<'_>) -> (IceConfig, Vec<(String, IceWarning)>) {
    let mut servers = Vec::new();
    let mut warnings = Vec::new();

    let offered_stun: Vec<String> = inputs
        .offered
        .map(|offer| offer.stun.as_slice())
        .unwrap_or_default()
        .iter()
        // Without credentials `classify` accepts only STUN, so a TURN URL in
        // the STUN list is dropped as needing them.
        .filter_map(|url| match classify(url, false) {
            Ok(_) => Some(url.trim().to_string()),
            Err(warning) => {
                warnings.push((url.clone(), warning));
                None
            }
        })
        .collect();
    let stun = if offered_stun.is_empty() {
        DEFAULT_STUN_URLS
            .iter()
            .map(|url| url.to_string())
            .collect()
    } else {
        offered_stun
    };
    servers.push(IceServer {
        urls: stun,
        ..IceServer::default()
    });

    if let Some(offer) = inputs.offered {
        let fresh = offer.turn_fresh(inputs.now);
        for turn in &offer.turn {
            if !fresh {
                warnings.extend(
                    turn.urls
                        .iter()
                        .map(|url| (url.clone(), IceWarning::CredentialExpired)),
                );
                continue;
            }
            if let Some(server) =
                turn_server(&turn.urls, &turn.username, &turn.credential, &mut warnings)
            {
                servers.push(server);
            }
        }
    }

    if inputs.own_turn.is_configured() {
        let own = inputs.own_turn;
        if let Some(server) = turn_server(
            std::slice::from_ref(&own.url),
            &own.username,
            &own.credential,
            &mut warnings,
        ) {
            servers.push(server);
        }
    }

    (IceConfig { servers }, warnings)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Stun,
    Turn,
}

/// What a URL is, judged by the parser webrtc itself will run on it.
fn classify(url: &str, has_credentials: bool) -> Result<Kind, IceWarning> {
    let parsed = Url::parse_url(url.trim()).map_err(|_| IceWarning::UnparseableUrl)?;
    match parsed.scheme {
        SchemeType::Stun => Ok(Kind::Stun),
        SchemeType::Turn if parsed.proto != ProtoType::Udp => {
            Err(IceWarning::TurnOverTcpUnsupported)
        }
        SchemeType::Turn if !has_credentials => Err(IceWarning::TurnNeedsCredentials),
        SchemeType::Turn => Ok(Kind::Turn),
        SchemeType::Stuns | SchemeType::Turns => Err(IceWarning::TlsUnsupported),
        _ => Err(IceWarning::UnparseableUrl),
    }
}

/// One TURN server from its URLs, keeping only those that will work.
fn turn_server(
    urls: &[String],
    username: &str,
    credential: &str,
    warnings: &mut Vec<(String, IceWarning)>,
) -> Option<IceServer> {
    let has_credentials = !username.is_empty() && !credential.is_empty();
    let kept: Vec<String> = urls
        .iter()
        .filter_map(|url| match classify(url, has_credentials) {
            Ok(_) => Some(url.trim().to_string()),
            Err(warning) => {
                warnings.push((url.clone(), warning));
                None
            }
        })
        .collect();
    (!kept.is_empty()).then(|| IceServer {
        urls: kept,
        username: username.to_string(),
        credential: credential.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offer(stun: &[&str], turn: &[(&[&str], &str, &str)], ttl_secs: u64) -> IceOffer {
        IceOffer {
            stun: stun.iter().map(|s| s.to_string()).collect(),
            turn: turn
                .iter()
                .map(|(urls, username, credential)| TurnServer {
                    urls: urls.iter().map(|s| s.to_string()).collect(),
                    username: username.to_string(),
                    credential: credential.to_string(),
                })
                .collect(),
            ttl: Duration::from_secs(ttl_secs),
            received: Instant::now(),
        }
    }

    fn plan_with(
        offered: Option<&IceOffer>,
        own_turn: &TurnConfig,
        now: Instant,
    ) -> (IceConfig, Vec<(String, IceWarning)>) {
        plan(&IceInputs {
            offered,
            own_turn,
            now,
        })
    }

    #[test]
    fn the_relays_stun_and_turn_are_used_with_the_turn_credential() {
        let offered = offer(
            &["stun:remu.guardyn.dev:3478"],
            &[(
                &["turn:remu.guardyn.dev:3478?transport=udp"],
                "1798675200:5f0c9a1e",
                "q0Zt5nXc=",
            )],
            43_200,
        );
        let (config, warnings) =
            plan_with(Some(&offered), &TurnConfig::default(), offered.received);

        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(
            config.servers,
            vec![
                IceServer {
                    urls: vec!["stun:remu.guardyn.dev:3478".into()],
                    ..IceServer::default()
                },
                IceServer {
                    urls: vec!["turn:remu.guardyn.dev:3478?transport=udp".into()],
                    username: "1798675200:5f0c9a1e".into(),
                    credential: "q0Zt5nXc=".into(),
                },
            ]
        );
    }

    #[test]
    fn with_no_offer_yet_the_public_stun_server_is_used_and_no_third_party() {
        let (config, warnings) = plan_with(None, &TurnConfig::default(), Instant::now());
        assert!(warnings.is_empty());
        assert_eq!(config.servers.len(), 1);
        assert_eq!(config.servers[0].urls, DEFAULT_STUN_URLS);
        assert!(config
            .servers
            .iter()
            .flat_map(|s| &s.urls)
            .all(|url| !url.contains("google")));
    }

    #[test]
    fn a_relay_offering_nothing_falls_back_to_the_public_stun_server() {
        let offered = offer(&[], &[], 0);
        let (config, _) = plan_with(Some(&offered), &TurnConfig::default(), offered.received);
        assert_eq!(config.servers.len(), 1, "no TURN to add");
        assert_eq!(config.servers[0].urls, DEFAULT_STUN_URLS);
    }

    #[test]
    fn the_users_own_turn_is_added_to_what_the_relay_offers() {
        let offered = offer(
            &["stun:relay.example.com"],
            &[(&["turn:relay.example.com"], "u", "c")],
            600,
        );
        let own = TurnConfig {
            url: "turn:turn.example.org:3478".into(),
            username: "me".into(),
            credential: "pw".into(),
        };
        let (config, warnings) = plan_with(Some(&offered), &own, offered.received);
        assert!(warnings.is_empty());
        assert_eq!(config.servers.len(), 3);
        assert_eq!(config.servers[2].urls, vec!["turn:turn.example.org:3478"]);
        assert_eq!(config.servers[2].username, "me");
    }

    #[test]
    fn a_credential_about_to_expire_is_not_used_but_stun_still_is() {
        let offered = offer(
            &["stun:relay.example.com"],
            &[(&["turn:relay.example.com"], "u", "c")],
            600,
        );
        let late = offered.received + Duration::from_secs(600 - 30);
        let (config, warnings) = plan_with(Some(&offered), &TurnConfig::default(), late);
        assert_eq!(config.servers.len(), 1);
        assert_eq!(config.servers[0].urls, vec!["stun:relay.example.com"]);
        assert_eq!(
            warnings,
            vec![(
                "turn:relay.example.com".into(),
                IceWarning::CredentialExpired
            )]
        );
    }

    #[test]
    fn turn_without_credentials_is_dropped_instead_of_failing_the_session() {
        let own = TurnConfig {
            url: "turn:turn.example.org".into(),
            username: String::new(),
            credential: String::new(),
        };
        let (config, warnings) = plan_with(None, &own, Instant::now());
        assert_eq!(config.servers.len(), 1, "only the STUN entry survives");
        assert_eq!(
            warnings,
            vec![(
                "turn:turn.example.org".into(),
                IceWarning::TurnNeedsCredentials
            )]
        );
    }

    #[test]
    fn turn_over_tcp_and_tls_are_dropped_with_a_reason() {
        let offered = offer(
            &["stuns:relay.example.com"],
            &[(
                &[
                    "turn:relay.example.com?transport=tcp",
                    "turns:relay.example.com",
                    "turn:relay.example.com?transport=udp",
                ],
                "u",
                "c",
            )],
            600,
        );
        let (config, warnings) =
            plan_with(Some(&offered), &TurnConfig::default(), offered.received);
        assert_eq!(
            warnings,
            vec![
                ("stuns:relay.example.com".into(), IceWarning::TlsUnsupported),
                (
                    "turn:relay.example.com?transport=tcp".into(),
                    IceWarning::TurnOverTcpUnsupported
                ),
                ("turns:relay.example.com".into(), IceWarning::TlsUnsupported),
            ]
        );
        assert_eq!(config.servers[0].urls, DEFAULT_STUN_URLS);
        assert_eq!(
            config.servers[1].urls,
            vec!["turn:relay.example.com?transport=udp"]
        );
    }

    #[test]
    fn garbage_from_a_hostile_relay_never_reaches_webrtc() {
        let offered = offer(
            &[
                "http://evil.example",
                "",
                "stun://double.slash",
                "stun:ok.example",
            ],
            &[(&["turn:"], "u", "c")],
            600,
        );
        let (config, warnings) =
            plan_with(Some(&offered), &TurnConfig::default(), offered.received);
        assert_eq!(config.servers.len(), 1);
        assert_eq!(config.servers[0].urls, vec!["stun:ok.example"]);
        assert_eq!(warnings.len(), 4, "{warnings:?}");
        assert!(warnings
            .iter()
            .all(|(_, w)| *w == IceWarning::UnparseableUrl));
    }

    #[test]
    fn every_planned_server_passes_webrtcs_own_validation() {
        let offered = offer(
            &["stun:relay.example.com", "bogus"],
            &[
                (&["turn:relay.example.com?transport=udp"], "u", "c"),
                (&["turn:other.example.com"], "", ""),
            ],
            600,
        );
        let own = TurnConfig {
            url: "turns:turn.example.org".into(),
            username: "me".into(),
            credential: "pw".into(),
        };
        let (config, _) = plan_with(Some(&offered), &own, offered.received);
        for server in config.to_servers() {
            assert!(
                server.urls().is_ok(),
                "{server:?} would fail the peer connection"
            );
        }
    }

    #[test]
    fn the_default_config_gathers_local_candidates_only() {
        assert!(IceConfig::default().to_servers().is_empty());
    }
}
