//! Runtime knobs, shared by the binary's CLI and by the integration tests.

use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::time::Duration;

use crate::turn::IceConfig;

/// The longest alias the relay will store and echo back.
///
/// The alias is attacker-controlled and ends up in another peer's UI, so it is
/// bounded here rather than trusted: 64 characters is more than any sensible
/// machine name and small enough that a million of them still cost nothing.
pub const MAX_ALIAS_CHARS: usize = 64;

/// How many random draws the allocator makes before giving up on finding a
/// free ID. With a 900-million-wide space this only ever trips if the relay is
/// holding a truly implausible number of clients, and it is a bounded loop
/// rather than a hang.
pub const ID_ALLOCATION_ATTEMPTS: u32 = 200;

#[derive(Debug, Clone)]
pub struct RelayConfig {
    pub host: IpAddr,
    pub port: u16,
    /// Shared secret required in `register`, if the operator set one.
    pub token: Option<String>,
    /// Reverse proxies whose `X-Forwarded-For` is believed. Empty means the
    /// TCP peer is the client and the header is ignored, whoever sends it.
    pub trusted_proxies: Vec<IpAddr>,
    /// STUN and TURN servers offered to every registered desk.
    pub ice: IceConfig,
    /// Sustained registrations allowed per source IP, per minute. Zero
    /// disables the limiter.
    pub registrations_per_minute: f64,
    /// Registrations a source IP may make back to back before the sustained
    /// rate applies.
    pub registration_burst: u32,
    /// Sustained messages allowed per source IP, per second. Zero disables the
    /// limiter.
    pub messages_per_second: f64,
    pub message_burst: u32,
    /// Sustained `connect` messages allowed per client, per minute. Zero
    /// disables the limiter.
    pub connects_per_minute: f64,
    pub connect_burst: u32,
    /// Where desk IDs and their keys are kept. `None` keeps them in memory, so
    /// a restart forgets who owns which ID.
    pub data_dir: Option<PathBuf>,
    /// Start on a damaged data file, dropping the lines that cannot be read.
    pub store_skip_corrupt: bool,
    /// The names desks reach this relay by, as in the address they dial
    /// (`relay.example.com`, with the port when it is not the usual one). A
    /// desk that signed for another name is refused. Empty accepts any.
    pub public_hosts: Vec<String>,
    /// How long an ID outlives its last use, once its desk has been here on
    /// five days.
    pub id_ttl: Duration,
    /// Desk IDs kept in total. Past it a new desk takes the place of the
    /// longest unused one that never got to five days.
    pub max_ids: usize,
    /// Desk IDs kept for one client (an IPv4 address or an IPv6 /48); an IPv6
    /// /40 may have eight times that. Zero means no cap.
    pub max_ids_per_network: usize,
    /// New IDs one client (an IPv4 address or an IPv6 /48) may have kept for
    /// it, per hour, after a burst; an IPv6 /40 may have eight times that. Past it a new desk still gets a number,
    /// only not one that is kept. Zero disables the limit.
    pub new_ids_per_hour: f64,
    pub new_id_burst: u32,
    /// Open connections the relay holds in total. Zero means no cap.
    pub max_connections: usize,
    /// Open connections one client (an IPv4 address or an IPv6 /64) may hold.
    /// Zero means no cap.
    pub max_connections_per_ip: usize,
    /// Open connections one IPv6 /48 may hold across all its /64s. Zero means
    /// no cap.
    pub max_connections_per_ipv6_48: usize,
    /// How long a new connection may go without registering before it is
    /// closed. Zero means no limit.
    pub register_timeout: Duration,
    /// How long a refused `register` is held open before the relay closes it.
    /// A desk retries soon after a close, so this, not the desk, sets how
    /// often a refused desk comes back. Zero closes at once.
    pub refusal_linger: Duration,
    /// How often the relay pings an idle connection.
    pub heartbeat: Duration,
    /// How long a connection may go without any frame from the client — pong
    /// included — before it is evicted.
    pub pong_timeout: Duration,
    /// Messages that may be queued for one client before it is treated as too
    /// slow to keep. Bounded so one stalled reader cannot grow the relay's
    /// memory without limit.
    pub send_queue_depth: usize,
}

impl Default for RelayConfig {
    fn default() -> Self {
        Self {
            host: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            port: 8765,
            token: None,
            trusted_proxies: Vec::new(),
            ice: IceConfig::default(),
            registrations_per_minute: 30.0,
            registration_burst: 10,
            messages_per_second: 50.0,
            message_burst: 200,
            connects_per_minute: 10.0,
            connect_burst: 20,
            data_dir: None,
            store_skip_corrupt: false,
            public_hosts: Vec::new(),
            id_ttl: Duration::from_secs(180 * 24 * 3600),
            max_ids: 1_000_000,
            max_ids_per_network: 500,
            new_ids_per_hour: 6.0,
            new_id_burst: 64,
            max_connections: 20_000,
            max_connections_per_ip: 64,
            max_connections_per_ipv6_48: 256,
            register_timeout: Duration::from_secs(10),
            refusal_linger: Duration::from_secs(30),
            heartbeat: Duration::from_secs(20),
            pong_timeout: Duration::from_secs(60),
            send_queue_depth: 64,
        }
    }
}

/// Trims an alias to something safe to store and to show in another peer's UI.
///
/// Returns `None` for an alias that is empty once cleaned, so the wire form
/// omits the field entirely instead of carrying an empty string.
pub fn sanitize_alias(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_ALIAS_CHARS)
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drops_an_alias_that_is_only_whitespace_or_control_characters() {
        assert_eq!(sanitize_alias(""), None);
        assert_eq!(sanitize_alias("   "), None);
        assert_eq!(sanitize_alias("\u{0}\u{7}\n"), None);
    }

    #[test]
    fn strips_control_characters_without_mangling_unicode() {
        assert_eq!(
            sanitize_alias("Reception\u{7} PC").as_deref(),
            Some("Reception PC")
        );
        assert_eq!(sanitize_alias("  مكتب أحمد ").as_deref(), Some("مكتب أحمد"));
    }

    #[test]
    fn caps_a_long_alias_by_characters_not_bytes() {
        let long = "é".repeat(200);
        let capped = sanitize_alias(&long).expect("non-empty");
        assert_eq!(capped.chars().count(), MAX_ALIAS_CHARS);
    }
}
