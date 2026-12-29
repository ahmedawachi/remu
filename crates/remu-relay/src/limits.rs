//! How many sockets the relay holds open, per client and in total.
//!
//! Counted at the HTTP upgrade, before a WebSocket exists, so a refused
//! client costs the relay one short HTTP answer. The per-address cap is loose
//! on purpose: an office or a carrier NAT puts many honest desks behind one
//! address, and the cap exists to stop one host holding thousands of sockets,
//! not to count desks. The total cap is what protects the process.

use std::collections::HashMap;
use std::sync::Arc;

use parking_lot::Mutex;

use crate::client_addr::LimitKey;

/// Why an upgrade was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// This client already holds its share; answered with HTTP 429.
    PerAddress,
    /// The relay is full; answered with HTTP 503.
    Total,
}

#[derive(Debug, Default)]
struct Counts {
    total: usize,
    per_key: HashMap<LimitKey, usize>,
}

/// Open connections, by client. Zero for either cap means no cap.
#[derive(Debug)]
pub struct Connections {
    max_total: usize,
    max_per_key: usize,
    counts: Mutex<Counts>,
}

impl Connections {
    pub fn new(max_total: usize, max_per_key: usize) -> Arc<Self> {
        Arc::new(Self {
            max_total,
            max_per_key,
            counts: Mutex::new(Counts::default()),
        })
    }

    /// Takes a slot for `key`, released when the guard drops.
    pub fn try_acquire(self: &Arc<Self>, key: LimitKey) -> Result<ConnectionGuard, Refused> {
        let mut counts = self.counts.lock();
        if self.max_total > 0 && counts.total >= self.max_total {
            return Err(Refused::Total);
        }
        let held = counts.per_key.get(&key).copied().unwrap_or_default();
        if self.max_per_key > 0 && held >= self.max_per_key {
            return Err(Refused::PerAddress);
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
    }

    #[cfg(test)]
    fn tracked_keys(&self) -> usize {
        self.counts.lock().per_key.len()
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

    #[test]
    fn refuses_a_client_past_its_share_while_others_still_connect() {
        let connections = Connections::new(100, 2);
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
        let connections = Connections::new(2, 10);
        let _a = connections.try_acquire(key(1)).unwrap();
        let _b = connections.try_acquire(key(2)).unwrap();
        assert_eq!(connections.try_acquire(key(3)).unwrap_err(), Refused::Total);
    }

    #[test]
    fn a_closed_connection_gives_its_slot_back_and_forgets_an_idle_client() {
        let connections = Connections::new(1, 1);
        let held = connections.try_acquire(key(1)).unwrap();
        assert!(connections.try_acquire(key(2)).is_err());
        drop(held);
        assert_eq!(connections.total(), 0);
        assert_eq!(connections.tracked_keys(), 0);
        assert!(connections.try_acquire(key(2)).is_ok());
    }

    #[test]
    fn a_refused_attempt_takes_no_slot() {
        let connections = Connections::new(10, 1);
        let _held = connections.try_acquire(key(1)).unwrap();
        for _ in 0..5 {
            assert!(connections.try_acquire(key(1)).is_err());
        }
        assert_eq!(connections.total(), 1);
    }

    #[test]
    fn zero_caps_mean_no_cap() {
        let connections = Connections::new(0, 0);
        let held: Vec<_> = (0..1_000)
            .map(|_| connections.try_acquire(key(1)).unwrap())
            .collect();
        assert_eq!(connections.total(), held.len());
    }
}
