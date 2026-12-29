//! How many sockets the relay holds open, per client and in total.
//!
//! Counted at the HTTP upgrade, before a WebSocket exists, so a refused
//! client costs the relay one short HTTP answer. The per-address cap is loose
//! on purpose: an office or a carrier NAT puts many honest desks behind one
//! address, and the cap exists to stop one host holding thousands of sockets,
//! not to count desks. The total cap is what protects the process. An IPv6
//! client is a /64, and its /48 has a cap of its own, so one site cannot
//! reach the total by spreading over its 65536 /64s.

use std::collections::HashMap;
use std::sync::Arc;

use parking_lot::Mutex;

use crate::client_addr::LimitKey;

/// Why an upgrade was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// This client already holds its share; answered with HTTP 429.
    PerAddress,
    /// This client's IPv6 /48 already holds its share; also HTTP 429.
    PerSite,
    /// The relay is full; answered with HTTP 503.
    Total,
}

#[derive(Debug, Default)]
struct Counts {
    total: usize,
    per_key: HashMap<LimitKey, usize>,
    per_site: HashMap<u64, usize>,
}

/// The caps, each zero for no cap.
#[derive(Debug, Clone, Copy)]
pub struct Caps {
    pub total: usize,
    /// Per IPv4 address or IPv6 /64.
    pub per_key: usize,
    /// Per IPv6 /48.
    pub per_site: usize,
}

/// Open connections, by client.
#[derive(Debug)]
pub struct Connections {
    caps: Caps,
    counts: Mutex<Counts>,
}

impl Connections {
    pub fn new(caps: Caps) -> Arc<Self> {
        Arc::new(Self {
            caps,
            counts: Mutex::new(Counts::default()),
        })
    }

    /// Takes a slot for `key`, released when the guard drops.
    pub fn try_acquire(self: &Arc<Self>, key: LimitKey) -> Result<ConnectionGuard, Refused> {
        let mut counts = self.counts.lock();
        if self.caps.total > 0 && counts.total >= self.caps.total {
            return Err(Refused::Total);
        }
        let held = counts.per_key.get(&key).copied().unwrap_or_default();
        if self.caps.per_key > 0 && held >= self.caps.per_key {
            return Err(Refused::PerAddress);
        }
        let site = key.v6_site();
        if let Some(site) = site {
            let site_held = counts.per_site.get(&site).copied().unwrap_or_default();
            if self.caps.per_site > 0 && site_held >= self.caps.per_site {
                return Err(Refused::PerSite);
            }
            counts.per_site.insert(site, site_held + 1);
        }
        counts.total += 1;
        counts.per_key.insert(key, held + 1);
        Ok(ConnectionGuard {
            owner: Arc::clone(self),
            key,
        })
    }

    pub fn total(&self) -> usize {
        self.counts.lock().total
    }

    fn release(&self, key: LimitKey) {
        let mut counts = self.counts.lock();
        counts.total = counts.total.saturating_sub(1);
        // Removing a key at zero keeps the table the size of the clients
        // connected now, not of every client ever seen.
        if let Some(held) = counts.per_key.get_mut(&key) {
            *held = held.saturating_sub(1);
            if *held == 0 {
                counts.per_key.remove(&key);
            }
        }
        if let Some(site) = key.v6_site() {
            if let Some(held) = counts.per_site.get_mut(&site) {
                *held = held.saturating_sub(1);
                if *held == 0 {
                    counts.per_site.remove(&site);
                }
            }
        }
    }

    #[cfg(test)]
    fn tracked_keys(&self) -> usize {
        let counts = self.counts.lock();
        counts.per_key.len() + counts.per_site.len()
    }
}

/// One open connection's slot.
#[derive(Debug)]
pub struct ConnectionGuard {
    owner: Arc<Connections>,
    key: LimitKey,
}

impl Drop for ConnectionGuard {
    fn drop(&mut self) {
        self.owner.release(self.key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    fn key(n: u8) -> LimitKey {
        LimitKey::V4(Ipv4Addr::new(198, 51, 100, n))
    }

    /// The /64 `n` inside the /48 `site`.
    fn v6(site: u16, n: u16) -> LimitKey {
        LimitKey::of(format!("2001:db8:{site:x}:{n:x}::1").parse().unwrap())
    }

    fn caps(total: usize, per_key: usize) -> Caps {
        Caps {
            total,
            per_key,
            per_site: 0,
        }
    }

    #[test]
    fn refuses_a_client_past_its_share_while_others_still_connect() {
        let connections = Connections::new(caps(100, 2));
        let _a = connections.try_acquire(key(1)).unwrap();
        let _b = connections.try_acquire(key(1)).unwrap();
        assert_eq!(
            connections.try_acquire(key(1)).unwrap_err(),
            Refused::PerAddress
        );
        assert!(connections.try_acquire(key(2)).is_ok());
    }

    #[test]
    fn refuses_everyone_once_the_relay_is_full() {
        let connections = Connections::new(caps(2, 10));
        let _a = connections.try_acquire(key(1)).unwrap();
        let _b = connections.try_acquire(key(2)).unwrap();
        assert_eq!(connections.try_acquire(key(3)).unwrap_err(), Refused::Total);
    }

    #[test]
    fn a_closed_connection_gives_its_slot_back_and_forgets_an_idle_client() {
        let connections = Connections::new(caps(1, 1));
        let held = connections.try_acquire(key(1)).unwrap();
        assert!(connections.try_acquire(key(2)).is_err());
        drop(held);
        assert_eq!(connections.total(), 0);
        assert_eq!(connections.tracked_keys(), 0);
        assert!(connections.try_acquire(key(2)).is_ok());
    }

    #[test]
    fn a_refused_attempt_takes_no_slot() {
        let connections = Connections::new(caps(10, 1));
        let _held = connections.try_acquire(key(1)).unwrap();
        for _ in 0..5 {
            assert!(connections.try_acquire(key(1)).is_err());
        }
        assert_eq!(connections.total(), 1);
    }

    #[test]
    fn refuses_an_ipv6_site_spread_over_many_64s_once_it_holds_its_share() {
        let connections = Connections::new(Caps {
            total: 100,
            per_key: 10,
            per_site: 3,
        });
        let held: Vec<_> = (0..3)
            .map(|n| connections.try_acquire(v6(1, n)).unwrap())
            .collect();
        assert_eq!(
            connections.try_acquire(v6(1, 99)).unwrap_err(),
            Refused::PerSite
        );
        assert!(connections.try_acquire(v6(2, 0)).is_ok(), "another site");
        assert!(connections.try_acquire(key(1)).is_ok(), "IPv4 has no site");
        drop(held);
        assert!(connections.try_acquire(v6(1, 99)).is_ok());
    }

    #[test]
    fn a_refused_ipv6_attempt_takes_nothing_and_a_closed_one_forgets_its_site() {
        let connections = Connections::new(Caps {
            total: 100,
            per_key: 1,
            per_site: 5,
        });
        let held = connections.try_acquire(v6(1, 0)).unwrap();
        for _ in 0..5 {
            assert_eq!(
                connections.try_acquire(v6(1, 0)).unwrap_err(),
                Refused::PerAddress
            );
        }
        // The refusals above must not have counted against the site.
        let others: Vec<_> = (1..5)
            .map(|n| connections.try_acquire(v6(1, n)).unwrap())
            .collect();
        drop(held);
        drop(others);
        assert_eq!(connections.total(), 0);
        assert_eq!(connections.tracked_keys(), 0);
    }

    #[test]
    fn zero_caps_mean_no_cap() {
        let connections = Connections::new(caps(0, 0));
        let held: Vec<_> = (0..1_000)
            .map(|_| connections.try_acquire(key(1)).unwrap())
            .collect();
        assert_eq!(connections.total(), held.len());
    }
}
