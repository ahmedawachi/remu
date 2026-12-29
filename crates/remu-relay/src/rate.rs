//! Per-address token buckets for registrations and for messages.
//!
//! Keyed on [`LimitKey`], the client as [`crate::client_addr`] resolved it, so
//! behind a trusted proxy each desk has its own budget instead of all of them
//! sharing the proxy's.
//!
//! Time is passed in rather than read from the clock so the buckets can be
//! tested exactly instead of with sleeps.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use parking_lot::Mutex;

use crate::client_addr::LimitKey;
use crate::config::RelayConfig;

/// Once the table is this large, a prune runs before a new IP is inserted.
/// Chosen well above any plausible number of concurrent source addresses so a
/// busy relay never pays for it, and low enough that a spray of one-packet
/// connections from random addresses cannot grow the table unboundedly.
const PRUNE_THRESHOLD: usize = 4096;

/// An IP whose buckets are full and that has been silent this long carries no
/// information, so it is forgotten.
const IDLE_BEFORE_PRUNE: Duration = Duration::from_secs(300);

/// The most clients the limiter keeps buckets for. Past it, a client with no
/// buckets yet is treated as limited rather than given some: the table stays
/// bounded under a spray of fresh addresses, and clients already tracked are
/// unaffected. About 120 bytes a client, so this is a few tens of megabytes.
const MAX_TRACKED_KEYS: usize = 200_000;

/// The least time between two prunes. A prune walks the whole table under the
/// lock every message takes; when every client in it is busy and none can be
/// dropped, pruning for each new client would be a full scan per connection.
const PRUNE_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy)]
pub struct Quota {
    /// Tokens the bucket holds when full; the size of an allowed burst.
    pub burst: f64,
    /// Tokens added per second. Zero means the quota is not enforced.
    pub per_second: f64,
}

impl Quota {
    pub fn unlimited() -> Self {
        Self {
            burst: 0.0,
            per_second: 0.0,
        }
    }

    pub fn is_enforced(&self) -> bool {
        self.per_second > 0.0 && self.burst > 0.0
    }
}

#[derive(Debug)]
struct TokenBucket {
    tokens: f64,
    last: Instant,
}

impl TokenBucket {
    fn new(quota: &Quota, now: Instant) -> Self {
        Self {
            tokens: quota.burst,
            last: now,
        }
    }

    fn refill(&mut self, quota: &Quota, now: Instant) {
        // `saturating_duration_since` because `now` is supplied by the caller
        // and a clock that goes backwards must not mint tokens.
        let elapsed = now.saturating_duration_since(self.last).as_secs_f64();
        if elapsed > 0.0 {
            self.tokens = (self.tokens + elapsed * quota.per_second).min(quota.burst);
            self.last = now;
        }
    }

    fn try_take(&mut self, quota: &Quota, now: Instant) -> bool {
        self.refill(quota, now);
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }

    /// Token level this bucket would have at `now`, without mutating it.
    fn tokens_at(&self, quota: &Quota, now: Instant) -> f64 {
        let elapsed = now.saturating_duration_since(self.last).as_secs_f64();
        (self.tokens + elapsed * quota.per_second).min(quota.burst)
    }

    /// Whether the bucket has recovered to full as of `now`.
    ///
    /// This has to project the refill forward rather than read the stored
    /// level: tokens are only written back by `try_take`, so an address that
    /// sent one message and then went silent keeps `burst - 1` on record
    /// forever. Reading that stored value made the prune predicate
    /// unsatisfiable for every address that had ever sent anything, which is
    /// all of them -- so the table grew without bound and the rate limiter
    /// became the memory-exhaustion vector it exists to prevent.
    fn is_full(&self, quota: &Quota, now: Instant) -> bool {
        self.tokens_at(quota, now) >= quota.burst
    }
}

#[derive(Debug)]
struct IpState {
    registrations: TokenBucket,
    messages: TokenBucket,
    connects: TokenBucket,
}

/// Which budget an action is charged to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Registration,
    Message,
    /// A `connect`: each one makes a desk somewhere show a prompt or answer a
    /// password challenge, so it is worth far more than an ordinary message.
    Connect,
}

#[derive(Debug, Default)]
struct Table {
    clients: HashMap<LimitKey, IpState>,
    /// When the next prune may run; `None` until the first.
    next_prune: Option<Instant>,
}

#[derive(Debug)]
pub struct RateLimiter {
    registrations: Quota,
    messages: Quota,
    connects: Quota,
    max_clients: usize,
    state: Mutex<Table>,
}

impl RateLimiter {
    pub fn new(registrations: Quota, messages: Quota) -> Self {
        Self {
            registrations,
            messages,
            connects: Quota::unlimited(),
            max_clients: MAX_TRACKED_KEYS,
            state: Mutex::new(Table::default()),
        }
    }

    /// Adds a budget for `connect` messages.
    pub fn with_connects(mut self, connects: Quota) -> Self {
        self.connects = connects;
        self
    }

    pub fn from_config(config: &RelayConfig) -> Self {
        Self::new(
            Self::quota(
                config.registrations_per_minute / 60.0,
                config.registration_burst,
            ),
            Self::quota(config.messages_per_second, config.message_burst),
        )
        .with_connects(Self::quota(
            config.connects_per_minute / 60.0,
            config.connect_burst,
        ))
    }

    /// A non-positive rate or burst is how an operator turns a limiter off.
    pub fn quota(per_second: f64, burst: u32) -> Quota {
        if per_second > 0.0 && burst > 0 {
            Quota {
                burst: f64::from(burst),
                per_second,
            }
        } else {
            Quota::unlimited()
        }
    }

    pub fn allow_registration(&self, key: LimitKey, now: Instant) -> bool {
        self.take(key, now, Kind::Registration)
    }

    pub fn allow_message(&self, key: LimitKey, now: Instant) -> bool {
        self.take(key, now, Kind::Message)
    }

    pub fn allow_connect(&self, key: LimitKey, now: Instant) -> bool {
        self.take(key, now, Kind::Connect)
    }

    fn quota_for(&self, kind: Kind) -> &Quota {
        match kind {
            Kind::Registration => &self.registrations,
            Kind::Message => &self.messages,
            Kind::Connect => &self.connects,
        }
    }

    fn take(&self, key: LimitKey, now: Instant, kind: Kind) -> bool {
        let quota = self.quota_for(kind);
        if !quota.is_enforced() {
            return true;
        }

        let mut table = self.state.lock();
        if !table.clients.contains_key(&key) {
            let due = table.next_prune.is_none_or(|at| now >= at);
            if table.clients.len() >= PRUNE_THRESHOLD && due {
                self.prune(&mut table.clients, now);
                table.next_prune = Some(now + PRUNE_INTERVAL);
            }
            if table.clients.len() >= self.max_clients {
                return false;
            }
        }

        let entry = table.clients.entry(key).or_insert_with(|| IpState {
            registrations: TokenBucket::new(&self.registrations, now),
            messages: TokenBucket::new(&self.messages, now),
            connects: TokenBucket::new(&self.connects, now),
        });
        let bucket = match kind {
            Kind::Registration => &mut entry.registrations,
            Kind::Message => &mut entry.messages,
            Kind::Connect => &mut entry.connects,
        };
        bucket.try_take(quota, now)
    }

    /// Forgets every client whose buckets have refilled and that has been
    /// silent for [`IDLE_BEFORE_PRUNE`].
    fn prune(&self, clients: &mut HashMap<LimitKey, IpState>, now: Instant) {
        let (regs, msgs, conns) = (&self.registrations, &self.messages, &self.connects);
        clients.retain(|_, s| {
            let last = s
                .registrations
                .last
                .max(s.messages.last)
                .max(s.connects.last);
            let idle = now.saturating_duration_since(last);
            let rested = s.registrations.is_full(regs, now)
                && s.messages.is_full(msgs, now)
                && s.connects.is_full(conns, now);
            !(rested && idle >= IDLE_BEFORE_PRUNE)
        });
    }

    /// Addresses the limiter currently holds buckets for.
    pub fn tracked_addresses(&self) -> usize {
        self.state.lock().clients.len()
    }

    #[cfg(test)]
    fn with_max_clients(mut self, max_clients: usize) -> Self {
        self.max_clients = max_clients;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    fn ip(last_octet: u8) -> LimitKey {
        LimitKey::V4(Ipv4Addr::new(10, 0, 0, last_octet))
    }

    fn limiter() -> RateLimiter {
        RateLimiter::new(
            Quota {
                burst: 2.0,
                per_second: 1.0,
            },
            Quota {
                burst: 3.0,
                per_second: 1.0,
            },
        )
    }

    #[test]
    fn allows_a_burst_then_refuses_until_tokens_refill() {
        let limiter = limiter();
        let t0 = Instant::now();
        assert!(limiter.allow_registration(ip(1), t0));
        assert!(limiter.allow_registration(ip(1), t0));
        assert!(!limiter.allow_registration(ip(1), t0));

        // Half a token is not a token.
        assert!(!limiter.allow_registration(ip(1), t0 + Duration::from_millis(500)));
        assert!(limiter.allow_registration(ip(1), t0 + Duration::from_millis(1100)));
    }

    #[test]
    fn never_refills_past_the_burst_size() {
        let limiter = limiter();
        let t0 = Instant::now();
        assert!(limiter.allow_registration(ip(1), t0));
        // An hour of idling must not bank an hour of registrations.
        let later = t0 + Duration::from_secs(3600);
        assert!(limiter.allow_registration(ip(1), later));
        assert!(limiter.allow_registration(ip(1), later));
        assert!(!limiter.allow_registration(ip(1), later));
    }

    #[test]
    fn keeps_one_addresss_budget_separate_from_anothers() {
        let limiter = limiter();
        let t0 = Instant::now();
        assert!(limiter.allow_registration(ip(1), t0));
        assert!(limiter.allow_registration(ip(1), t0));
        assert!(!limiter.allow_registration(ip(1), t0));
        assert!(limiter.allow_registration(ip(2), t0));
    }

    #[test]
    fn counts_registrations_and_messages_against_separate_budgets() {
        let limiter = limiter();
        let t0 = Instant::now();
        assert!(limiter.allow_registration(ip(1), t0));
        assert!(limiter.allow_registration(ip(1), t0));
        assert!(!limiter.allow_registration(ip(1), t0));
        // Registrations being exhausted says nothing about ordinary traffic.
        assert!(limiter.allow_message(ip(1), t0));
        assert!(limiter.allow_message(ip(1), t0));
        assert!(limiter.allow_message(ip(1), t0));
        assert!(!limiter.allow_message(ip(1), t0));
    }

    #[test]
    fn a_zero_rate_or_zero_burst_setting_turns_the_limiter_off() {
        let off = RateLimiter::from_config(&RelayConfig {
            registrations_per_minute: 0.0,
            message_burst: 0,
            ..RelayConfig::default()
        });
        let t0 = Instant::now();
        for _ in 0..1_000 {
            assert!(off.allow_registration(ip(1), t0));
            assert!(off.allow_message(ip(1), t0));
        }
    }

    #[test]
    fn a_zero_rate_quota_is_not_enforced_at_all() {
        let limiter = RateLimiter::new(Quota::unlimited(), Quota::unlimited());
        let t0 = Instant::now();
        for _ in 0..10_000 {
            assert!(limiter.allow_registration(ip(1), t0));
            assert!(limiter.allow_message(ip(1), t0));
        }
        // An unenforced quota should not even allocate per-IP state.
        assert_eq!(limiter.tracked_addresses(), 0);
    }

    #[test]
    fn forgets_idle_addresses_once_the_table_grows() {
        let limiter = RateLimiter::new(
            Quota {
                burst: 1.0,
                per_second: 1_000.0,
            },
            Quota {
                burst: 1.0,
                per_second: 1_000.0,
            },
        );
        let t0 = Instant::now();
        for n in 0..PRUNE_THRESHOLD {
            let addr = LimitKey::V4(Ipv4Addr::from((n as u32) + 1));
            assert!(limiter.allow_message(addr, t0));
        }
        assert_eq!(limiter.tracked_addresses(), PRUNE_THRESHOLD);

        // Everything above has refilled by now, so inserting one more address
        // should sweep the idle ones away instead of growing the table.
        let much_later = t0 + IDLE_BEFORE_PRUNE + Duration::from_secs(1);
        assert!(limiter.allow_message(ip(200), much_later));
        assert_eq!(limiter.tracked_addresses(), 1);
    }

    fn quick() -> Quota {
        Quota {
            burst: 1.0,
            per_second: 1_000.0,
        }
    }

    #[test]
    fn treats_a_new_client_as_limited_once_the_table_is_full_but_not_one_it_tracks() {
        let limiter = RateLimiter::new(quick(), quick()).with_max_clients(2);
        let t0 = Instant::now();
        assert!(limiter.allow_message(ip(1), t0));
        assert!(limiter.allow_message(ip(2), t0));

        let later = t0 + Duration::from_secs(1);
        assert!(!limiter.allow_message(ip(3), later));
        assert!(!limiter.allow_registration(ip(3), later));
        assert!(
            limiter.allow_message(ip(1), later),
            "a tracked client is unaffected"
        );
        assert_eq!(limiter.tracked_addresses(), 2);
    }

    #[test]
    fn a_full_table_makes_room_once_its_clients_go_idle() {
        let limiter = RateLimiter::new(quick(), quick()).with_max_clients(PRUNE_THRESHOLD);
        let t0 = Instant::now();
        for n in 0..PRUNE_THRESHOLD {
            assert!(limiter.allow_message(LimitKey::V4(Ipv4Addr::from((n as u32) + 1)), t0));
        }
        assert!(!limiter.allow_message(ip(200), t0 + Duration::from_secs(2)));

        let much_later = t0 + IDLE_BEFORE_PRUNE + Duration::from_secs(1);
        assert!(limiter.allow_message(ip(200), much_later));
    }

    #[test]
    fn prunes_at_most_once_a_second_while_new_clients_keep_arriving() {
        let limiter = RateLimiter::new(quick(), quick());
        let t0 = Instant::now();
        for n in 0..PRUNE_THRESHOLD {
            assert!(limiter.allow_message(LimitKey::V4(Ipv4Addr::from((n as u32) + 1)), t0));
        }

        // Nothing is idle long enough yet, so this prune drops nothing.
        let first = t0 + IDLE_BEFORE_PRUNE - Duration::from_millis(500);
        assert!(limiter.allow_message(ip(201), first));
        assert_eq!(limiter.tracked_addresses(), PRUNE_THRESHOLD + 1);

        // Everything from t0 could go now, but a prune ran under a second ago.
        let soon = first + Duration::from_millis(700);
        assert!(limiter.allow_message(ip(202), soon));
        assert_eq!(limiter.tracked_addresses(), PRUNE_THRESHOLD + 2);

        let after = first + PRUNE_INTERVAL + Duration::from_millis(1);
        assert!(limiter.allow_message(ip(203), after));
        assert_eq!(limiter.tracked_addresses(), 3);
    }

    #[test]
    fn connects_have_a_budget_of_their_own_that_ordinary_messages_do_not_spend() {
        let limiter = limiter().with_connects(Quota {
            burst: 2.0,
            per_second: 10.0 / 60.0,
        });
        let t0 = Instant::now();
        for _ in 0..3 {
            assert!(limiter.allow_message(ip(1), t0));
        }
        assert!(limiter.allow_connect(ip(1), t0));
        assert!(limiter.allow_connect(ip(1), t0));
        assert!(!limiter.allow_connect(ip(1), t0));
        assert!(
            limiter.allow_connect(ip(2), t0),
            "another client is unaffected"
        );
        // Ten a minute: one more after six seconds.
        assert!(limiter.allow_connect(ip(1), t0 + Duration::from_secs(6)));
    }

    #[test]
    fn the_connect_budget_follows_the_relay_configuration() {
        let limiter = RateLimiter::from_config(&RelayConfig {
            connects_per_minute: 10.0,
            connect_burst: 20,
            ..RelayConfig::default()
        });
        let t0 = Instant::now();
        for _ in 0..20 {
            assert!(limiter.allow_connect(ip(1), t0));
        }
        assert!(!limiter.allow_connect(ip(1), t0));
    }

    #[test]
    fn a_clock_that_jumps_backwards_does_not_mint_tokens() {
        let limiter = limiter();
        let t0 = Instant::now() + Duration::from_secs(10);
        assert!(limiter.allow_registration(ip(1), t0));
        assert!(limiter.allow_registration(ip(1), t0));
        let earlier = t0 - Duration::from_secs(5);
        assert!(!limiter.allow_registration(ip(1), earlier));
    }
}
