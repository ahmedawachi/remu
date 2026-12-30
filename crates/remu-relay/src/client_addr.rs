//! Whose address a connection is, when a reverse proxy may stand in front.
//!
//! Behind a proxy every TCP peer is the proxy, so without this every desk in
//! the world shares one rate-limit bucket and one log address. The proxy says
//! who the client is in `X-Forwarded-For`, but anyone can send that header, so
//! it is read only from a peer the operator named as a proxy.
//!
//! Pure: no sockets, no clock, so every rule is a unit test.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

/// The client a connection belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientAddr {
    /// The client's own address, for abuse log lines only.
    pub ip: IpAddr,
    /// What every per-address limit is keyed on.
    pub key: LimitKey,
}

/// The unit a per-address limit counts.
///
/// One IPv6 host is routinely given a whole /64 and can pick any address in it
/// for each connection, so keying on the full address would give it 2^64
/// buckets. IPv4 is keyed as is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LimitKey {
    V4(Ipv4Addr),
    V6Prefix64(u64),
}

impl LimitKey {
    pub fn of(ip: IpAddr) -> Self {
        match ip.to_canonical() {
            IpAddr::V4(v4) => LimitKey::V4(v4),
            IpAddr::V6(v6) => {
                // The top 64 bits of a 128-bit value always fit in a u64.
                let prefix = (u128::from(v6) >> 64) as u64;
                LimitKey::V6Prefix64(prefix)
            }
        }
    }

    /// The IPv6 /48 this key belongs to, which shares a looser cap of its
    /// own.
    ///
    /// A /48 is one site's, and tunnel brokers hand them out free; with only
    /// the /64 counted, one holds 65536 keys' worth of connections and can
    /// fill the relay alone. IPv4 has no wider unit worth counting: a /24 is
    /// routinely many unrelated customers.
    pub fn v6_site(self) -> Option<u64> {
        match self {
            LimitKey::V4(_) => None,
            LimitKey::V6Prefix64(prefix) => Some(prefix >> 16),
        }
    }
}

impl LimitKey {
    /// The key a limit on lasting things is counted under: the whole IPv6 /48
    /// rather than the /64, because what is handed out stays handed out and a
    /// /48 has 65536 /64s to ask from.
    pub fn site(self) -> Self {
        match self {
            LimitKey::V4(_) => self,
            LimitKey::V6Prefix64(prefix) => LimitKey::V6Prefix64(prefix & !0xffff),
        }
    }

    /// The IPv6 /40 around this key, for a looser limit of its own: whoever has
    /// one has 256 /48s, each of which would otherwise count as a stranger.
    pub fn region(self) -> Option<Self> {
        match self {
            LimitKey::V4(_) => None,
            LimitKey::V6Prefix64(prefix) => Some(LimitKey::V6Prefix64(prefix & !0xff_ffff)),
        }
    }
}

impl ClientAddr {
    pub fn direct(ip: IpAddr) -> Self {
        let ip = ip.to_canonical();
        Self {
            ip,
            key: LimitKey::of(ip),
        }
    }
}

/// Why a connection from a trusted proxy could not be attributed to a client.
///
/// Neither falls back to the proxy's own address: that would silently put
/// every desk in one bucket, which is the failure this module exists to end.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AddrError {
    #[error("a trusted proxy sent no X-Forwarded-For header")]
    MissingForwardedFor,
    #[error("a trusted proxy sent an X-Forwarded-For that is not an IP address")]
    UnparseableForwardedFor,
}

/// Works out the client from the TCP peer and the last `X-Forwarded-For`
/// header on the request, if any.
///
/// From an untrusted peer the header is not read at all. From a trusted one,
/// the client is the last comma-separated element: the hop that proxy wrote
/// itself. Everything to its left was supplied by the client and is ignored.
/// One proxy hop is supported; chains are not.
pub fn resolve(
    peer: IpAddr,
    forwarded_for: Option<&str>,
    trusted: &[IpAddr],
) -> Result<ClientAddr, AddrError> {
    let peer = peer.to_canonical();
    if !trusted.iter().any(|t| t.to_canonical() == peer) {
        return Ok(ClientAddr::direct(peer));
    }
    let header = forwarded_for.ok_or(AddrError::MissingForwardedFor)?;
    let last = header.rsplit(',').next().unwrap_or_default().trim();
    parse_hop(last)
        .map(ClientAddr::direct)
        .ok_or(AddrError::UnparseableForwardedFor)
}

/// Whether a request came straight from this machine rather than through the
/// proxy: a loopback peer with no forwarded-for header. The proxy also
/// connects from loopback, and always adds the header.
pub fn is_direct_loopback(peer: IpAddr, forwarded_for: Option<&str>) -> bool {
    peer.to_canonical().is_loopback() && forwarded_for.is_none()
}

/// An address as a proxy writes it: bare, or with a port, which some proxies
/// append.
fn parse_hop(hop: &str) -> Option<IpAddr> {
    hop.parse::<IpAddr>()
        .ok()
        .or_else(|| hop.parse::<SocketAddr>().ok().map(|s| s.ip()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv6Addr;

    const PROXY: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

    fn v4(a: u8, b: u8, c: u8, d: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(a, b, c, d))
    }

    #[test]
    fn an_untrusted_peer_is_the_client_whatever_header_it_sends() {
        let peer = v4(203, 0, 113, 7);
        let client = resolve(peer, Some("198.51.100.1"), &[PROXY]).unwrap();
        assert_eq!(client.ip, peer);
        assert_eq!(client.key, LimitKey::V4(Ipv4Addr::new(203, 0, 113, 7)));
    }

    #[test]
    fn with_no_trusted_proxy_configured_the_header_is_ignored_even_from_loopback() {
        let client = resolve(PROXY, Some("198.51.100.1"), &[]).unwrap();
        assert_eq!(client.ip, PROXY);
    }

    #[test]
    fn a_trusted_proxy_is_believed_about_the_client() {
        let client = resolve(PROXY, Some("198.51.100.1"), &[PROXY]).unwrap();
        assert_eq!(client.ip, v4(198, 51, 100, 1));
    }

    #[test]
    fn only_the_hop_the_proxy_wrote_counts_not_what_the_client_prepended() {
        // A client sends its own header; an appending proxy adds the real
        // address on the right.
        let client = resolve(PROXY, Some("10.0.0.1, 1.2.3.4,198.51.100.1"), &[PROXY]).unwrap();
        assert_eq!(client.ip, v4(198, 51, 100, 1));
    }

    #[test]
    fn a_trusted_proxy_with_no_header_is_refused_rather_than_bucketed_as_itself() {
        assert_eq!(
            resolve(PROXY, None, &[PROXY]),
            Err(AddrError::MissingForwardedFor)
        );
    }

    #[test]
    fn a_trusted_proxy_with_a_garbage_header_is_refused() {
        for header in [
            "",
            "unknown",
            "1.2.3.4, ",
            "999.1.1.1",
            "1.2.3.4 5.6.7.8",
            "<script>",
        ] {
            assert_eq!(
                resolve(PROXY, Some(header), &[PROXY]),
                Err(AddrError::UnparseableForwardedFor),
                "{header:?}"
            );
        }
    }

    #[test]
    fn a_hop_written_with_a_port_is_read_as_its_address() {
        let client = resolve(PROXY, Some("198.51.100.1:51234"), &[PROXY]).unwrap();
        assert_eq!(client.ip, v4(198, 51, 100, 1));
        let client = resolve(PROXY, Some("[2001:db8::1]:443"), &[PROXY]).unwrap();
        assert_eq!(client.ip, "2001:db8::1".parse::<IpAddr>().unwrap());
    }

    #[test]
    fn an_ipv4_mapped_peer_matches_a_trusted_ipv4_proxy() {
        // A relay bound to `::` sees an IPv4 proxy as ::ffff:127.0.0.1.
        let mapped = IpAddr::V6(Ipv4Addr::LOCALHOST.to_ipv6_mapped());
        let client = resolve(mapped, Some("198.51.100.1"), &[PROXY]).unwrap();
        assert_eq!(client.ip, v4(198, 51, 100, 1));
    }

    #[test]
    fn an_ipv4_mapped_client_is_keyed_as_ipv4() {
        let mapped = IpAddr::V6(Ipv4Addr::new(198, 51, 100, 1).to_ipv6_mapped());
        let client = ClientAddr::direct(mapped);
        assert_eq!(client.ip, v4(198, 51, 100, 1));
        assert_eq!(client.key, LimitKey::V4(Ipv4Addr::new(198, 51, 100, 1)));
    }

    #[test]
    fn every_address_in_one_ipv6_64_shares_one_key() {
        let a: IpAddr = "2001:db8:1:2::1".parse().unwrap();
        let b: IpAddr = "2001:db8:1:2:ffff:ffff:ffff:ffff".parse().unwrap();
        let other: IpAddr = "2001:db8:1:3::1".parse().unwrap();
        assert_eq!(LimitKey::of(a), LimitKey::of(b));
        assert_ne!(LimitKey::of(a), LimitKey::of(other));
        assert_eq!(LimitKey::of(a), LimitKey::V6Prefix64(0x2001_0db8_0001_0002));
    }

    #[test]
    fn every_64_in_one_ipv6_48_shares_a_site_and_ipv4_has_none() {
        let a = LimitKey::of("2001:db8:1:2::1".parse().unwrap());
        let b = LimitKey::of("2001:db8:1:ffff::1".parse().unwrap());
        let other = LimitKey::of("2001:db8:2:2::1".parse().unwrap());
        assert_ne!(a, b);
        assert_eq!(a.v6_site(), b.v6_site());
        assert_ne!(a.v6_site(), other.v6_site());
        assert_eq!(a.v6_site(), Some(0x2001_0db8_0001));
        assert_eq!(LimitKey::of(v4(198, 51, 100, 1)).v6_site(), None);
    }

    #[test]
    fn a_direct_loopback_request_has_a_loopback_peer_and_no_forwarded_header() {
        assert!(is_direct_loopback(PROXY, None));
        assert!(is_direct_loopback(IpAddr::V6(Ipv6Addr::LOCALHOST), None));
        assert!(is_direct_loopback(
            IpAddr::V6(Ipv4Addr::LOCALHOST.to_ipv6_mapped()),
            None
        ));
    }

    #[test]
    fn a_request_through_the_proxy_or_from_elsewhere_is_not_direct_loopback() {
        assert!(!is_direct_loopback(PROXY, Some("198.51.100.1")));
        // Even an empty header means a proxy was involved.
        assert!(!is_direct_loopback(PROXY, Some("")));
        assert!(!is_direct_loopback(v4(203, 0, 113, 7), None));
    }
}
