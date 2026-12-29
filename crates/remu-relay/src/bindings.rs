//! Which desk key owns which ID, and which IDs are kept back.
//!
//! The rules, over a [`Store`]. A key owns at most one ID and an ID has at most
//! one key. Whoever proves a key gets that key's ID, whatever it asked for; an
//! ID that has a key is never given to anyone else, online or not.
//!
//! An ID gone unused for long enough stops being owned, and is then kept back
//! for its old key alone: somebody has that number saved, and whoever got it
//! next would get their calls.
//!
//! Desks from before keys existed borrow an ID that has no owner, and may ask
//! for the same one again. Because nothing proves it is them, a number lent out
//! lately is not given to a key for good, or the first to ask while its desk is
//! asleep would have it for ever.
//!
//! Time is unix seconds, passed in, so every rule is a unit test.

use std::collections::HashMap;

use parking_lot::Mutex;
use rand::Rng;
use remu_proto::{DeskKey, IdStatus, PeerId, PEER_ID_MAX, PEER_ID_MIN};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tracing::warn;

use crate::client_addr::LimitKey;
use crate::config::ID_ALLOCATION_ATTEMPTS;
use crate::store::{Commit, Namespace, Store, StoreError};

const HOUR: u64 = 3600;
const DAY: u64 = 24 * HOUR;

/// How long an ID outlives its last use until its key is confirmed. Keys cost
/// nothing to make, so one that never comes back gives its number up sooner.
const UNCONFIRMED_TTL: u64 = 30 * DAY;

/// A key used on this many days is a desk somebody uses. Several, because one
/// more visit is all it would take to hold a number for months otherwise.
const CONFIRM_DAYS: u8 = 5;

/// How long after one counted use the next one counts. Under a day, so a desk
/// switched on at nine every morning counts every morning.
const NEXT_DAY: u64 = 20 * HOUR;

/// How many times the share of one network an IPv6 /40 may hold.
pub const WIDE_SHARE: u32 = 8;

/// Unconfirmed bindings lined up to be let go at once, so a full store is not
/// searched for every new desk.
const EVICTION_BATCH: usize = 1000;

/// How soon a full store with nothing to let go is searched again.
const EVICTION_RETRY: u64 = 60;

/// How long an ID nobody owns any more is kept for the key that did.
const QUARANTINE: u64 = 365 * DAY;

/// How long after its last use a lent ID is still not given to a key.
const LENT_HOLD: u64 = 30 * DAY;

/// How stale the stored last use may get. Writing every registration would
/// turn a flapping network into a stream of disk syncs.
const WRITE_EVERY: u64 = DAY;

/// Lent IDs remembered. Desks from before keys take a new one at every start,
/// so this is thousands of them for a month.
const MAX_LENT: usize = 200_000;

const OWNED: &str = "id";

const LENT: Namespace = Namespace {
    name: "lent",
    max_records: MAX_LENT,
};

const META: Namespace = Namespace {
    name: "meta",
    max_records: 8,
};

/// The record holding [`Index::asked_from`].
const ASKED_FROM: &[u8] = b"asked-from";

/// The record holding [`Bindings::salt`].
const SALT: &[u8] = b"salt";

/// The namespace bindings live in, with the operator's cap.
const fn owned(max_ids: usize) -> Namespace {
    Namespace {
        name: OWNED,
        max_records: max_ids,
    }
}

/// The namespace of IDs kept back for the key that had them.
const fn gone(max_ids: usize) -> Namespace {
    Namespace {
        name: "gone",
        max_records: max_ids,
    }
}

/// What the store has to know at open. The caps are enforced per call.
pub const NAMESPACES: &[Namespace] = &[owned(usize::MAX), gone(usize::MAX), LENT, META];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Binding {
    #[serde(rename = "k")]
    key: DeskKey,
    #[serde(rename = "c")]
    created: u64,
    /// Last use, as of the last write.
    #[serde(rename = "s")]
    seen: u64,
    /// Days it has been used on, up to [`CONFIRM_DAYS`].
    #[serde(rename = "d")]
    days: u8,
    /// The use that last counted as one of those days.
    #[serde(rename = "l")]
    counted: u64,
    #[serde(rename = "n")]
    network: Network,
}

impl Binding {
    fn confirmed(&self) -> bool {
        self.days >= CONFIRM_DAYS
    }
}

/// Where a binding was made, only so that one network cannot make them all.
///
/// Salted hashes cut to 20 bits: enough to count by, and shared by some four
/// thousand IPv4 addresses each, so the data file does not say which address a
/// desk is at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Network(u32, #[serde(default)] Option<u32>);

const NETWORK_BITS: u32 = 20;

/// A binding and the use since it was last written.
#[derive(Debug, Clone, Copy)]
struct Held {
    stored: Binding,
    seen: u64,
}

/// An ID kept back for the key that owned it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Gone {
    #[serde(rename = "k")]
    key: DeskKey,
    #[serde(rename = "u")]
    until: u64,
}

/// An ID that was borrowed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Lent {
    #[serde(rename = "s")]
    seen: u64,
    /// The key it was lent to, if one had it all along. That desk was given it
    /// for want of a binding, and may still have it for good.
    #[serde(rename = "k", default, skip_serializing_if = "Option::is_none")]
    key: Option<DeskKey>,
}

impl Lent {
    fn holds(&self, now: u64) -> bool {
        self.seen.saturating_add(LENT_HOLD) > now
    }
}

#[derive(Debug, Default)]
struct Index {
    by_id: HashMap<PeerId, Held>,
    by_key: HashMap<DeskKey, PeerId>,
    gone: HashMap<PeerId, Gone>,
    gone_by_key: HashMap<DeskKey, PeerId>,
    lent: HashMap<PeerId, Lent>,
    /// Until then no key is given an ID because it asked for it: there may be
    /// numbers in use that this relay has no record of.
    asked_from: u64,
    /// Bindings per network, by the two halves of [`Network`].
    per_site: HashMap<u32, usize>,
    per_region: HashMap<u32, usize>,
    /// The next bindings to let go when the store is full, with their last use
    /// when they were picked; the longest unused is last.
    evictable: Vec<(u64, PeerId)>,
    next_search: u64,
    warned_nearly_full: bool,
}

impl Index {
    fn insert(&mut self, id: PeerId, held: Held) {
        let Network(site, region) = held.stored.network;
        *self.per_site.entry(site).or_default() += 1;
        if let Some(region) = region {
            *self.per_region.entry(region).or_default() += 1;
        }
        self.by_key.insert(held.stored.key, id);
        self.by_id.insert(id, held);
    }

    fn remove(&mut self, id: PeerId) -> Option<Held> {
        let held = self.by_id.remove(&id)?;
        self.by_key.remove(&held.stored.key);
        let Network(site, region) = held.stored.network;
        one_less(&mut self.per_site, site);
        if let Some(region) = region {
            one_less(&mut self.per_region, region);
        }
        Some(held)
    }
}

fn one_less(counts: &mut HashMap<u32, usize>, network: u32) {
    if let Some(count) = counts.get_mut(&network) {
        *count -= 1;
        if *count == 0 {
            counts.remove(&network);
        }
    }
}

/// What the operator allows.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// IDs kept in total.
    pub max_ids: usize,
    /// IDs kept for one IPv4 address or IPv6 /48; an IPv6 /40 may have
    /// [`WIDE_SHARE`] times that. Zero means no cap.
    pub per_network: usize,
    /// Seconds a confirmed ID outlives its last use.
    pub ttl: u64,
}

/// An ID given to a key.
#[derive(Debug)]
pub struct Claim {
    pub id: PeerId,
    pub status: IdStatus,
    /// For a new binding: it may be announced only once this is done, or a
    /// crash would let someone else have an ID its desk was already told.
    pub commit: Option<Commit>,
}

/// How an ID came up when one is lent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pick {
    Asked,
    Random,
}

/// How many IDs are recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Counts {
    pub owned: usize,
    pub kept_back: usize,
    pub lent: usize,
}

#[derive(Debug)]
pub struct Bindings {
    store: Store,
    limits: Limits,
    /// Keeps [`Network`] from being looked up in a table made in advance.
    salt: [u8; 32],
    index: Mutex<Index>,
}

impl Bindings {
    pub fn load(store: Store, limits: Limits, now: u64) -> Result<Self, StoreError> {
        let max_ids = limits.max_ids;
        let mut index = Index::default();
        let mut stale = Vec::new();
        for (id, stored) in read::<Binding>(&store, owned(max_ids), now)? {
            // One key with two IDs can only be the trace of a binding that was
            // withdrawn while the disk was failing. The one in use is kept.
            if let Some(other) = index.by_key.get(&stored.key).copied() {
                let newer = index.by_id.get(&other).is_none_or(|held| {
                    (stored.seen, stored.created) > (held.stored.seen, held.stored.created)
                });
                stale.push(if newer { other } else { id });
                if !newer {
                    continue;
                }
                index.remove(other);
            }
            index.insert(
                id,
                Held {
                    stored,
                    seen: stored.seen,
                },
            );
        }
        for id in stale {
            store.delete(owned(max_ids), &bytes(id));
        }
        for (id, record) in read::<Gone>(&store, gone(max_ids), now)? {
            // Both records can be there after a crash between two writes. The
            // binding is the newer truth, or as good.
            if index.by_id.contains_key(&id) || index.by_key.contains_key(&record.key) {
                store.delete(gone(max_ids), &bytes(id));
            } else {
                index.gone.insert(id, record);
                index.gone_by_key.insert(record.key, id);
            }
        }
        for (id, record) in read::<Lent>(&store, LENT, now)? {
            if index.by_id.contains_key(&id) {
                store.delete(LENT, &bytes(id));
            } else {
                index.lent.insert(id, record);
            }
        }
        let bindings = Self {
            salt: salt(&store, now)?,
            store,
            limits,
            index: Mutex::new(index),
        };
        bindings.load_asked_from(now)?;
        bindings.maintain(now, &[]);
        Ok(bindings)
    }

    /// A store kept on disk that has just been made knows nothing of the
    /// numbers desks already use here, so none is given for the asking until
    /// their desks have had time to show up. One in memory is new at every
    /// start, and waiting would renumber every desk each time.
    fn load_asked_from(&self, now: u64) -> Result<(), StoreError> {
        let mut index = self.index.lock();
        let stored = self.store.scan(META, now);
        match stored.iter().find(|entry| entry.key == ASKED_FROM) {
            Some(entry) => {
                index.asked_from =
                    serde_json::from_slice(&entry.value).map_err(|_| StoreError::BadRecord {
                        namespace: META.name,
                    })?;
            }
            None if self.store.is_persistent() => {
                self.hold_requests(&mut index, now, LENT_HOLD);
            }
            None => {}
        }
        Ok(())
    }

    pub fn counts(&self) -> Counts {
        let index = self.index.lock();
        Counts {
            owned: index.by_id.len(),
            kept_back: index.gone.len(),
            lent: index.lent.len(),
        }
    }

    /// Whether so many IDs are kept that the operator should look into it.
    pub fn is_nearly_full(&self) -> bool {
        self.nearly_full(&self.index.lock())
    }

    fn nearly_full(&self, index: &Index) -> bool {
        // 80%, without a product that could overflow.
        index.by_id.len() >= self.limits.max_ids - self.limits.max_ids / 5
    }

    pub fn is_persistent(&self) -> bool {
        self.store.is_persistent()
    }

    pub fn is_healthy(&self) -> bool {
        self.store.is_healthy()
    }

    /// The ID of a key that has proved itself, connecting `from` there.
    ///
    /// `None` when a new binding cannot be made: `may_bind` said no, the network
    /// has its share, the store is failing or full of desks in use, or no number
    /// was free. The caller then lends an ID like to any desk without a key.
    /// `online` says whether somebody is connected under an ID.
    pub fn claim(
        &self,
        key: DeskKey,
        preferred: Option<PeerId>,
        from: LimitKey,
        now: u64,
        may_bind: impl FnOnce() -> bool,
        online: impl Fn(PeerId) -> bool,
    ) -> Option<Claim> {
        let mut index = self.index.lock();
        if let Some(id) = index.by_key.get(&key).copied() {
            // Even past its expiry: it is still theirs.
            self.refresh(&mut index, id, now);
            return Some(Claim {
                id,
                status: IdStatus::Kept,
                commit: None,
            });
        }
        let network = self.network(from);
        if !self.has_share_left(&index, network) {
            return None;
        }
        if let Some(id) = index.gone_by_key.get(&key).copied() {
            if !self.make_room(&mut index, now, &online) {
                return None;
            }
            self.bind(&mut index, id, key, network, now)?;
            // Nobody waits for this one: until it is on disk, the record that
            // keeps the ID back for this key is.
            return Some(Claim {
                id,
                status: IdStatus::Kept,
                commit: None,
            });
        }
        // Asked before the budget is spent: with the disk failing nothing is
        // bound, and that must not use up a network's allowance.
        if !self.store.is_healthy() || !may_bind() || !self.make_room(&mut index, now, &online) {
            return None;
        }

        let free = |id: PeerId| {
            !index.by_id.contains_key(&id) && !index.gone.contains_key(&id) && !online(id)
        };
        let may_ask = |id: PeerId| {
            now >= index.asked_from
                && index
                    .lent
                    .get(&id)
                    .is_none_or(|lent| !lent.holds(now) || lent.key == Some(key))
        };
        let id = match preferred {
            Some(wanted) if may_ask(wanted) && free(wanted) => wanted,
            _ => random_id(|id| free(id) && !index.lent.contains_key(&id))?,
        };
        let commit = self.bind(&mut index, id, key, network, now)?;
        Some(Claim {
            id,
            status: if preferred.is_some_and(|wanted| wanted != id) {
                IdStatus::Reassigned
            } else {
                IdStatus::New
            },
            commit: Some(commit),
        })
    }

    fn network(&self, from: LimitKey) -> Network {
        let hashed = |key: LimitKey, what: u8| {
            let mut hash = Sha256::new();
            hash.update(self.salt);
            hash.update([what]);
            match key {
                LimitKey::V4(address) => hash.update(address.octets()),
                LimitKey::V6Prefix64(prefix) => hash.update(prefix.to_be_bytes()),
            }
            let hash = hash.finalize();
            u32::from_be_bytes([hash[0], hash[1], hash[2], hash[3]]) >> (32 - NETWORK_BITS)
        };
        Network(
            hashed(from.site(), b's'),
            from.region().map(|region| hashed(region, b'r')),
        )
    }

    fn has_share_left(&self, index: &Index, Network(site, region): Network) -> bool {
        let share = self.limits.per_network;
        let of = |counts: &HashMap<u32, usize>, network| counts.get(&network).copied().unwrap_or(0);
        share == 0
            || (of(&index.per_site, site) < share
                && region.is_none_or(|region| {
                    of(&index.per_region, region) < share.saturating_mul(WIDE_SHARE as usize)
                }))
    }

    /// Whether there is room for one more binding, after letting go of the
    /// longest unused one that is unconfirmed and offline if need be. Its
    /// number stays reserved for its key, so a real desk that lost its place
    /// this way gets the same one when it comes back.
    fn make_room(&self, index: &mut Index, now: u64, online: impl Fn(PeerId) -> bool) -> bool {
        if index.by_id.len() < self.limits.max_ids {
            return true;
        }
        if index.evictable.is_empty() && now >= index.next_search {
            index.evictable = longest_unused(&index.by_id);
        }
        while let Some((seen, id)) = index.evictable.pop() {
            let still = index
                .by_id
                .get(&id)
                .is_some_and(|held| !held.stored.confirmed() && held.seen == seen);
            if still && !online(id) {
                self.keep_back(index, id, now, now);
                return true;
            }
        }
        index.next_search = now.saturating_add(EVICTION_RETRY);
        false
    }

    /// Makes `id` the key's own. Whether it may be is the caller's question.
    fn bind(
        &self,
        index: &mut Index,
        id: PeerId,
        key: DeskKey,
        network: Network,
        now: u64,
    ) -> Option<Commit> {
        let held = Held {
            stored: Binding {
                key,
                created: now,
                seen: now,
                days: 1,
                counted: now,
                network,
            },
            seen: now,
        };
        let commit = match self.write(id, &held) {
            Ok(commit) => commit,
            Err(err) => {
                warn!(%err, "could not bind a desk ID");
                return None;
            }
        };
        index.insert(id, held);
        // After the binding, so a crash in between leaves both, never neither.
        if index.gone.remove(&id).is_some() {
            index.gone_by_key.remove(&key);
            self.store.delete(gone(self.limits.max_ids), &bytes(id));
        }
        if index.lent.remove(&id).is_some() {
            self.store.delete(LENT, &bytes(id));
        }
        Some(commit)
    }

    /// Takes back a new binding whose commit failed. Its desk was never told,
    /// so the number is not kept back.
    pub fn withdraw(&self, key: DeskKey, id: PeerId) {
        let mut index = self.index.lock();
        if index.by_key.get(&key) == Some(&id) {
            index.remove(id);
            self.store.delete(owned(self.limits.max_ids), &bytes(id));
        }
    }

    /// Lends an ID, to `key` if the desk has one and to a desk without
    /// otherwise.
    ///
    /// `register` puts the desk online under an ID that passes the test it is
    /// given. No key can come to own that ID before it returns.
    pub fn lend<E>(
        &self,
        key: Option<DeskKey>,
        now: u64,
        register: impl FnOnce(&dyn Fn(PeerId, Pick) -> bool) -> Result<PeerId, E>,
    ) -> Result<PeerId, E> {
        let mut index = self.index.lock();
        let id = register(&|id, pick| {
            !index.by_id.contains_key(&id)
                && !index.gone.contains_key(&id)
                && (pick == Pick::Asked || !index.lent.contains_key(&id))
        })?;
        // Whoever else has had it lately keeps this key from owning it.
        let key = match index.lent.get(&id).filter(|lent| lent.holds(now)) {
            Some(before) if before.key != key => None,
            _ => key,
        };
        self.note_lent(&mut index, id, key, now);
        Ok(id)
    }

    fn note_lent(&self, index: &mut Index, id: PeerId, key: Option<DeskKey>, now: u64) {
        let record = match index.lent.get(&id) {
            Some(before) => Lent {
                seen: before.seen.max(now),
                key,
            },
            None => Lent { seen: now, key },
        };
        let fresh = index.lent.get(&id).is_some_and(|before| {
            before.key == key && record.seen.saturating_sub(before.seen) < WRITE_EVERY
        });
        if fresh {
            return;
        }
        let expires = record.seen.saturating_add(LENT_HOLD);
        match self.put(LENT, id, &record, expires) {
            Ok(_) => {
                index.lent.insert(id, record);
            }
            // Not knowing which numbers are lent, none is given for the asking.
            Err(_) => self.hold_requests(index, now, LENT_HOLD),
        }
    }

    /// Gives no key an ID because it asked for it, for `hold` seconds.
    fn hold_requests(&self, index: &mut Index, now: u64, hold: u64) {
        if index.asked_from >= now.saturating_add(hold) {
            return;
        }
        // A day over, so that a flood of reasons is one write a day.
        index.asked_from = now.saturating_add(hold).saturating_add(DAY);
        let value = index.asked_from.to_string();
        // Never expires: without it the next start would take the store for a
        // new one.
        if let Err(err) = self.store.put(META, ASKED_FROM, value.as_bytes(), u64::MAX) {
            warn!(%err, "could not record that asked-for desk IDs are held back");
        }
    }

    /// Marks the IDs that are connected as in use, and lets the expired go.
    pub fn maintain(&self, now: u64, online: &[PeerId]) {
        let mut index = self.index.lock();
        for id in online {
            if index.by_id.contains_key(id) {
                self.refresh(&mut index, *id, now);
            } else {
                let key = index.lent.get(id).and_then(|lent| lent.key);
                self.note_lent(&mut index, *id, key, now);
            }
        }
        let expired: Vec<(PeerId, u64)> = index
            .by_id
            .iter()
            .map(|(id, held)| (*id, self.expires(held)))
            .filter(|(_, expires)| *expires <= now)
            .collect();
        for (id, expires) in expired {
            self.keep_back(&mut index, id, expires, now);
        }
        let Index {
            gone,
            gone_by_key,
            lent,
            ..
        } = &mut *index;
        gone.retain(|_, record| {
            let keep = record.until > now;
            if !keep {
                gone_by_key.remove(&record.key);
            }
            keep
        });
        lent.retain(|_, record| record.holds(now));
        self.store.sweep(now);
        let nearly_full = self.nearly_full(&index);
        if nearly_full && !index.warned_nearly_full {
            warn!(
                kept = index.by_id.len(),
                max = self.limits.max_ids,
                "nearly as many desk IDs are kept as allowed; past that, unused new ones are let \
                 go early (--max-ids)"
            );
        }
        index.warned_nearly_full = nearly_full;
    }

    fn refresh(&self, index: &mut Index, id: PeerId, now: u64) {
        let Some(held) = index.by_id.get_mut(&id) else {
            return;
        };
        // `max`: a clock set back must not age a binding.
        held.seen = held.seen.max(now);
        let counts =
            !held.stored.confirmed() && held.seen.saturating_sub(held.stored.counted) >= NEXT_DAY;
        if !counts && held.seen.saturating_sub(held.stored.seen) < WRITE_EVERY {
            return;
        }
        held.stored.seen = held.seen;
        if counts {
            held.stored.days += 1;
            held.stored.counted = held.seen;
        }
        // Not waited for: losing it costs the binding a day of its life, and
        // the store writes everything again once the disk recovers.
        if let Err(err) = self.write(id, held) {
            warn!(%err, "could not record that a desk ID is in use");
        }
    }

    /// Ends the ownership of `id` as of `ended`, and keeps it for its old key.
    fn keep_back(&self, index: &mut Index, id: PeerId, ended: u64, now: u64) {
        let Some(held) = index.remove(id) else {
            return;
        };
        let key = held.stored.key;
        let record = Gone {
            key,
            until: ended.saturating_add(QUARANTINE),
        };
        if record.until > now {
            match self.put(gone(self.limits.max_ids), id, &record, record.until) {
                Ok(_) => {
                    index.gone.insert(id, record);
                    index.gone_by_key.insert(key, id);
                }
                Err(err) => {
                    warn!(%err, "could not keep an unused desk ID back");
                    self.hold_requests(index, now, QUARANTINE);
                }
            }
        }
        // After the record above, so a crash in between leaves both.
        self.store.delete(owned(self.limits.max_ids), &bytes(id));
    }

    fn write(&self, id: PeerId, held: &Held) -> Result<Commit, StoreError> {
        // Outlives the binding: a relay that was off when the ID expired still
        // has to read whom to keep it back for.
        let expires = self.expires(held).saturating_add(QUARANTINE);
        self.put(owned(self.limits.max_ids), id, &held.stored, expires)
    }

    fn put(
        &self,
        namespace: Namespace,
        id: PeerId,
        record: &impl Serialize,
        expires: u64,
    ) -> Result<Commit, StoreError> {
        // Plain numbers and a hex string: this cannot fail, and an
        // empty value would be refused at the next start, not misread.
        let value = serde_json::to_vec(record).unwrap_or_default();
        // The stored last use can be a day behind the real one.
        let expires = expires.saturating_add(WRITE_EVERY);
        self.store.put(namespace, &bytes(id), &value, expires)
    }

    fn expires(&self, held: &Held) -> u64 {
        let ttl = if held.stored.confirmed() {
            self.limits.ttl
        } else {
            self.limits.ttl.min(UNCONFIRMED_TTL)
        };
        held.seen.saturating_add(ttl)
    }
}

/// Every record of a namespace, by ID. One that cannot be read is an error and
/// not skipped: an ID whose owner cannot be read must not look free.
fn read<T: DeserializeOwned>(
    store: &Store,
    namespace: Namespace,
    now: u64,
) -> Result<Vec<(PeerId, T)>, StoreError> {
    store
        .scan(namespace, now)
        .into_iter()
        .map(|entry| {
            let id = id_from_key(&entry.key)?;
            Some((id, serde_json::from_slice(&entry.value).ok()?))
        })
        .collect::<Option<_>>()
        .ok_or(StoreError::BadRecord {
            namespace: namespace.name,
        })
}

/// The store's salt, made the first time.
fn salt(store: &Store, now: u64) -> Result<[u8; 32], StoreError> {
    let stored = store.scan(META, now);
    if let Some(entry) = stored.iter().find(|entry| entry.key == SALT) {
        return entry
            .value
            .as_slice()
            .try_into()
            .map_err(|_| StoreError::BadRecord {
                namespace: META.name,
            });
    }
    let salt: [u8; 32] = rand::random();
    store.put(META, SALT, &salt, u64::MAX)?;
    Ok(salt)
}

/// The unconfirmed bindings that have gone unused longest, that one last.
fn longest_unused(by_id: &HashMap<PeerId, Held>) -> Vec<(u64, PeerId)> {
    let mut all: Vec<_> = by_id
        .iter()
        .filter(|(_, held)| !held.stored.confirmed())
        .map(|(id, held)| (held.seen, *id))
        .collect();
    if all.len() > EVICTION_BATCH {
        all.select_nth_unstable(EVICTION_BATCH);
        all.truncate(EVICTION_BATCH);
    }
    all.sort_unstable_by(|a, b| b.cmp(a));
    all
}

fn bytes(id: PeerId) -> [u8; 4] {
    id.get().to_be_bytes()
}

fn id_from_key(key: &[u8]) -> Option<PeerId> {
    PeerId::new(u32::from_be_bytes(key.try_into().ok()?)).ok()
}

/// Draws a random ID that is `free`. Bounded: with 900 million numbers this
/// only gives up on a relay holding an implausible share of them.
pub fn random_id(mut free: impl FnMut(PeerId) -> bool) -> Option<PeerId> {
    let mut rng = rand::thread_rng();
    (0..ID_ALLOCATION_ATTEMPTS)
        .filter_map(|_| PeerId::new(rng.gen_range(PEER_ID_MIN..=PEER_ID_MAX)).ok())
        .find(|id| free(*id))
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: u64 = 1_800_000_000;

    fn key(byte: u8) -> DeskKey {
        DeskKey::from_bytes([byte; 32])
    }

    fn peer(n: u32) -> PeerId {
        PeerId::new(n).unwrap()
    }

    const LIMITS: Limits = Limits {
        max_ids: 100,
        per_network: 0,
        ttl: 180 * DAY,
    };

    fn v4(last: u8) -> LimitKey {
        LimitKey::of(std::net::Ipv4Addr::new(192, 0, 2, last).into())
    }

    fn holding(max_ids: usize, per_network: usize) -> Bindings {
        let limits = Limits {
            max_ids,
            per_network,
            ..LIMITS
        };
        Bindings::load(Store::in_memory(NAMESPACES), limits, T0).unwrap()
    }

    /// Uses a key's ID on enough days to confirm it. Returns the last one.
    fn confirm(b: &Bindings, key: DeskKey, from: u64) -> u64 {
        let days = u64::from(CONFIRM_DAYS) - 1;
        for day in 1..=days {
            claim(b, key, None, from + day * NEXT_DAY);
        }
        from + days * NEXT_DAY
    }

    fn fresh() -> Bindings {
        Bindings::load(Store::in_memory(NAMESPACES), LIMITS, T0).unwrap()
    }

    fn at(dir: &std::path::Path, now: u64) -> Bindings {
        let store = Store::open(dir, NAMESPACES, false).unwrap();
        Bindings::load(store, LIMITS, now).unwrap()
    }

    /// A relay whose store is old enough to know which numbers are in use.
    fn settled(dir: &std::path::Path) -> Bindings {
        drop(at(dir, T0 - 60 * DAY));
        at(dir, T0)
    }

    /// A desk without a key, asking for `preferred`.
    fn borrow(b: &Bindings, preferred: Option<PeerId>, now: u64) -> PeerId {
        lend(b, None, preferred, now)
    }

    fn lend(b: &Bindings, key: Option<DeskKey>, preferred: Option<PeerId>, now: u64) -> PeerId {
        b.lend(key, now, |lendable| match preferred {
            Some(id) if lendable(id, Pick::Asked) => Ok(id),
            _ => random_id(|id| lendable(id, Pick::Random)).ok_or(()),
        })
        .unwrap()
    }

    fn claim(b: &Bindings, key: DeskKey, preferred: Option<PeerId>, now: u64) -> Claim {
        b.claim(key, preferred, v4(1), now, || true, |_| false)
            .unwrap()
    }

    #[test]
    fn a_key_gets_its_own_id_back_whatever_it_asks_for() {
        let b = fresh();
        let first = claim(&b, key(1), Some(peer(123_456_789)), T0);
        assert_eq!((first.id, first.status), (peer(123_456_789), IdStatus::New));
        for preferred in [None, Some(first.id), Some(peer(200_000_000))] {
            let again = claim(&b, key(1), preferred, T0 + 1);
            assert_eq!((again.id, again.status), (first.id, IdStatus::Kept));
        }
        assert_eq!(b.counts().owned, 1);
    }

    #[test]
    fn an_owned_id_is_given_to_nobody_else() {
        let b = fresh();
        let owned = claim(&b, key(1), Some(peer(123_456_789)), T0).id;
        let thief = claim(&b, key(2), Some(owned), T0);
        assert_ne!(thief.id, owned);
        assert_eq!(thief.status, IdStatus::Reassigned);
        assert_ne!(borrow(&b, Some(owned), T0), owned);
        assert_eq!(borrow(&b, Some(peer(555_555_555)), T0), peer(555_555_555));
    }

    #[test]
    fn an_id_somebody_is_online_under_is_not_bound_to_a_newcomer() {
        let b = fresh();
        let busy = peer(123_456_789);
        let got = b
            .claim(key(1), Some(busy), v4(1), T0, || true, |id| id == busy)
            .unwrap();
        assert_ne!(got.id, busy);
        assert_eq!(got.status, IdStatus::Reassigned);
    }

    #[tokio::test]
    async fn a_binding_survives_a_restart_and_still_refuses_a_thief() {
        let dir = tempfile::tempdir().unwrap();
        let b = at(dir.path(), T0);
        let first = claim(&b, key(1), None, T0);
        assert!(first.commit.unwrap().done().await);
        drop(b);

        let b = at(dir.path(), T0 + HOUR);
        assert_ne!(claim(&b, key(2), Some(first.id), T0 + HOUR).id, first.id);
        let back = claim(&b, key(1), None, T0 + HOUR);
        assert_eq!((back.id, back.status), (first.id, IdStatus::Kept));
    }

    #[test]
    fn an_id_past_its_time_is_kept_back_for_its_own_key_and_nobody_else() {
        let b = fresh();
        let once = claim(&b, key(1), None, T0).id;
        let twice = claim(&b, key(2), None, T0).id;
        let last = confirm(&b, key(2), T0);
        assert!(last < T0 + UNCONFIRMED_TTL);

        let month = T0 + UNCONFIRMED_TTL;
        b.maintain(month - 1, &[]);
        assert_eq!(b.counts().owned, 2);
        b.maintain(month, &[]);
        assert_eq!((b.counts().owned, b.counts().kept_back), (1, 1));
        // Whoever watched for that moment finds nothing changed.
        assert_ne!(borrow(&b, Some(once), month), once);
        assert_ne!(claim(&b, key(3), Some(once), month).id, once);

        let back = claim(&b, key(1), None, month + 200 * DAY);
        assert_eq!((back.id, back.status), (once, IdStatus::Kept));
        b.maintain(month + 200 * DAY, &[]);
        assert_ne!(borrow(&b, Some(twice), month + 200 * DAY), twice);
        assert_eq!(claim(&b, key(2), None, month + 200 * DAY).id, twice);
    }

    #[test]
    fn a_year_after_it_expired_a_number_goes_round_again() {
        let b = fresh();
        let id = claim(&b, key(1), None, T0).id;
        let end = T0 + UNCONFIRMED_TTL + QUARANTINE;
        b.maintain(end - 1, &[]);
        assert_ne!(claim(&b, key(2), Some(id), end - 1).id, id);
        b.maintain(end, &[]);
        assert_eq!(claim(&b, key(3), Some(id), end).id, id);
        assert_ne!(claim(&b, key(1), None, end).id, id, "too late");
    }

    #[test]
    fn an_id_that_expired_while_the_relay_was_off_is_still_kept_back() {
        let dir = tempfile::tempdir().unwrap();
        let id = claim(&settled(dir.path()), key(1), None, T0).id;
        let later = T0 + 100 * DAY;
        let b = at(dir.path(), later);
        assert_eq!((b.counts().owned, b.counts().kept_back), (0, 1));
        assert_ne!(claim(&b, key(2), Some(id), later).id, id);
        drop(b);
        let b = at(dir.path(), later + DAY);
        let back = claim(&b, key(1), None, later + DAY);
        assert_eq!((back.id, back.status), (id, IdStatus::Kept));
        drop(b);
        assert_eq!(at(dir.path(), later + DAY).counts().kept_back, 0);
    }

    #[test]
    fn a_number_lent_lately_goes_to_no_key_for_good_and_back_to_its_desk() {
        let dir = tempfile::tempdir().unwrap();
        let b = settled(dir.path());
        let number = peer(234_567_891);
        assert_eq!(borrow(&b, Some(number), T0), number);
        // Its desk sleeps, and the relay is restarted for good measure.
        drop(b);
        let b = at(dir.path(), T0 + DAY);
        let got = claim(&b, key(1), Some(number), T0 + DAY);
        assert_ne!(got.id, number);
        assert_eq!(got.status, IdStatus::Reassigned);
        assert_eq!(borrow(&b, Some(number), T0 + DAY), number);

        let last = T0 + DAY + LENT_HOLD;
        assert_ne!(claim(&b, key(2), Some(number), last - 1).id, number);
        assert_eq!(claim(&b, key(3), Some(number), last).id, number);
    }

    #[test]
    fn a_number_in_use_all_along_counts_from_the_last_time_it_was_seen() {
        let b = fresh();
        let number = borrow(&b, None, T0);
        for day in 1..=40 {
            b.maintain(T0 + day * DAY, &[number]);
        }
        let later = T0 + 60 * DAY;
        assert_ne!(claim(&b, key(1), Some(number), later).id, number);
    }

    #[test]
    fn a_desk_with_a_key_may_keep_the_number_it_was_lent_unless_another_had_it() {
        let b = fresh();
        let mine = lend(&b, Some(key(1)), None, T0);
        assert_ne!(claim(&b, key(2), Some(mine), T0).id, mine);
        assert_eq!(claim(&b, key(1), Some(mine), T0).id, mine);

        let old = borrow(&b, None, T0);
        assert_eq!(lend(&b, Some(key(3)), Some(old), T0), old);
        assert_ne!(claim(&b, key(3), Some(old), T0).id, old);
    }

    #[test]
    fn a_new_store_gives_no_number_for_the_asking_until_it_knows_which_are_used() {
        let dir = tempfile::tempdir().unwrap();
        let wanted = peer(234_567_891);
        let b = at(dir.path(), T0);
        let got = claim(&b, key(1), Some(wanted), T0);
        assert_ne!(got.id, wanted);
        assert_eq!(got.status, IdStatus::Reassigned);
        assert_eq!(borrow(&b, Some(wanted), T0), wanted, "lending goes on");
        drop(b);
        // Restarting does not end the wait, nor start it over.
        let other = peer(345_678_912);
        let b = at(dir.path(), T0 + LENT_HOLD - 1);
        assert_ne!(claim(&b, key(2), Some(other), T0 + LENT_HOLD - 1).id, other);
        drop(b);
        let after = T0 + LENT_HOLD + DAY;
        drop(at(dir.path(), after));
        let b = at(dir.path(), after);
        assert_eq!(claim(&b, key(3), Some(other), after).id, other);
    }

    #[test]
    fn with_no_room_to_note_lent_numbers_none_is_given_for_the_asking() {
        let b = fresh();
        {
            let mut index = b.index.lock();
            for n in 0..MAX_LENT as u32 {
                b.note_lent(&mut index, peer(PEER_ID_MIN + n), None, T0);
            }
        }
        let number = borrow(&b, Some(peer(999_999_999)), T0);
        assert_eq!(b.counts().lent, MAX_LENT);
        assert_ne!(claim(&b, key(1), Some(number), T0).id, number);
        assert_ne!(
            claim(&b, key(2), Some(number), T0 + LENT_HOLD - 1).id,
            number
        );
    }

    #[test]
    fn a_desk_that_stays_connected_never_expires() {
        let b = fresh();
        let id = claim(&b, key(1), None, T0).id;
        for day in 1..=400 {
            b.maintain(T0 + day * DAY, &[id, peer(999_999_999)]);
        }
        assert_eq!(b.counts().owned, 1);
        // Off for a month after that: confirmed by the time it was up.
        b.maintain(T0 + 430 * DAY, &[]);
        assert_eq!(claim(&b, key(1), None, T0 + 430 * DAY).id, id);
    }

    #[test]
    fn a_clock_that_goes_back_frees_nothing() {
        let b = fresh();
        let id = claim(&b, key(1), None, T0).id;
        claim(&b, key(1), None, 1000);
        b.maintain(1000, &[id]);
        assert_eq!(claim(&b, key(1), None, T0 + DAY).id, id);
        assert_ne!(claim(&b, key(2), Some(id), 1000).id, id);
    }

    #[test]
    fn a_full_store_lets_the_longest_unused_newcomer_go_and_never_a_desk_in_use() {
        let b = holding(3, 0);
        let regular = claim(&b, key(1), None, T0).id;
        let day = confirm(&b, key(1), T0);
        let online = claim(&b, key(2), None, day).id;
        let once = claim(&b, key(3), None, day + 1).id;
        let connected = |id: PeerId| id == online;

        let newcomer = b.claim(key(4), None, v4(1), day + 2, || true, connected);
        assert!(newcomer.is_some());
        assert_eq!((b.counts().owned, b.counts().kept_back), (3, 1));
        // Nobody else can have the number it lost, and it can have it back.
        assert_ne!(borrow(&b, Some(once), day + 2), once);
        let back = b.claim(key(3), None, v4(1), day + 3, || true, connected);
        let back = back.unwrap();
        assert_eq!((back.id, back.status), (once, IdStatus::Kept));
        for (n, id) in [(1, regular), (2, online)] {
            assert_eq!(claim(&b, key(n), None, day + 3).id, id);
        }
    }

    #[test]
    fn a_store_full_of_desks_in_use_gives_a_new_key_nothing_and_a_known_one_its_id() {
        let b = holding(1, 0);
        let id = claim(&b, key(1), None, T0).id;
        let day = confirm(&b, key(1), T0);
        let new = |now| b.claim(key(2), None, v4(1), now, || true, |_| false);
        assert!(new(day).is_none());
        assert!(new(day + EVICTION_RETRY).is_none());
        assert_eq!(claim(&b, key(1), None, day).id, id);
    }

    #[test]
    fn coming_back_once_does_not_hold_a_number_for_months() {
        let b = fresh();
        claim(&b, key(1), None, T0);
        let back = T0 + NEXT_DAY;
        // Over and over on the same day is still one day.
        for minute in 0..10 {
            claim(&b, key(1), None, back + minute * 60);
        }
        b.maintain(back + UNCONFIRMED_TTL + HOUR, &[]);
        assert_eq!(b.counts().owned, 0);
    }

    #[test]
    fn one_network_gets_its_share_of_ids_and_no_more_until_some_expire() {
        let b = holding(100, 2);
        let from = |key, from, now| b.claim(key, None, from, now, || true, |_| false);
        assert!(from(key(1), v4(1), T0).is_some());
        assert!(from(key(2), v4(1), T0).is_some());
        let refused = b.claim(key(3), None, v4(1), T0, || panic!("not asked"), |_| false);
        assert!(refused.is_none());
        assert!(from(key(1), v4(1), T0).is_some(), "it has one already");
        assert!(from(key(3), v4(2), T0).is_some(), "someone else's share");
        b.maintain(T0 + UNCONFIRMED_TTL, &[]);
        assert!(from(key(4), v4(1), T0 + UNCONFIRMED_TTL).is_some());
    }

    #[test]
    fn a_network_keeps_its_share_through_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let limits = Limits {
            per_network: 1,
            ..LIMITS
        };
        let open = || {
            let store = Store::open(dir.path(), NAMESPACES, false).unwrap();
            Bindings::load(store, limits, T0).unwrap()
        };
        claim(&open(), key(1), None, T0);
        let again = open().claim(key(2), None, v4(1), T0, || true, |_| false);
        assert!(again.is_none());
    }

    #[test]
    fn an_ipv6_40_cannot_get_round_its_share_by_using_its_48s() {
        let b = holding(1000, 1);
        let site = |n: u16| {
            let address = std::net::Ipv6Addr::new(0x2001, 0xdb8, n, 0, 0, 0, 0, 1);
            LimitKey::of(address.into())
        };
        let from = |n: u16, from| {
            b.claim(key(n as u8), None, from, T0, || true, |_| false)
                .is_some()
        };
        for n in 0..WIDE_SHARE as u16 {
            assert!(from(n, site(n)));
        }
        assert!(!from(100, site(100)), "another /48 of the same /40");
        assert!(from(100, site(0x100)), "the next /40");
    }

    #[test]
    fn says_when_it_is_nearly_full() {
        let b = holding(10, 0);
        for n in 0..8 {
            assert!(!b.is_nearly_full(), "{n}");
            claim(&b, key(n), None, T0);
        }
        assert!(b.is_nearly_full());
    }

    #[test]
    fn a_spent_budget_stops_new_bindings_only() {
        let b = fresh();
        let id = claim(&b, key(1), None, T0).id;
        assert!(b
            .claim(key(2), None, v4(1), T0, || false, |_| false)
            .is_none());
        let known = b
            .claim(key(1), None, v4(1), T0, || panic!("not asked"), |_| false)
            .unwrap();
        assert_eq!(known.id, id);
    }

    #[tokio::test]
    async fn a_withdrawn_binding_leaves_no_trace_after_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let b = settled(dir.path());
        let id = claim(&b, key(1), None, T0).id;
        b.withdraw(key(1), id);
        assert_eq!(claim(&b, key(2), Some(id), T0).id, id);
        // Too late to withdraw what someone else now owns.
        b.withdraw(key(1), id);
        drop(b);
        let b = at(dir.path(), T0);
        assert_eq!(claim(&b, key(2), None, T0).id, id);
        assert_eq!(b.counts().owned, 1);
    }

    #[test]
    fn a_binding_that_cannot_be_read_stops_the_start_instead_of_freeing_its_id() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), NAMESPACES, false).unwrap();
        store
            .put(
                NAMESPACES[0],
                &123_456_789u32.to_be_bytes(),
                br#"{"k":"later format"}"#,
                u64::MAX,
            )
            .unwrap();
        drop(store);
        let store = Store::open(dir.path(), NAMESPACES, false).unwrap();
        assert!(matches!(
            Bindings::load(store, LIMITS, T0),
            Err(StoreError::BadRecord { .. })
        ));
    }

    #[test]
    fn a_key_found_with_two_ids_keeps_the_one_last_used() {
        let dir = tempfile::tempdir().unwrap();
        drop(settled(dir.path()));
        let store = Store::open(dir.path(), NAMESPACES, false).unwrap();
        for (id, seen) in [(111_111_111u32, T0), (222_222_222, T0 + 5)] {
            let value = serde_json::to_vec(&Binding {
                key: key(1),
                created: T0,
                seen,
                days: 1,
                counted: T0,
                network: Network(0, None),
            })
            .unwrap();
            store
                .put(NAMESPACES[0], &id.to_be_bytes(), &value, T0 + DAY)
                .unwrap();
        }
        let b = Bindings::load(store, LIMITS, T0 + 5).unwrap();
        assert_eq!(b.counts().owned, 1);
        assert_eq!(claim(&b, key(1), None, T0 + 5).id, peer(222_222_222));
        assert_eq!(
            claim(&b, key(2), Some(peer(111_111_111)), T0 + 5).id,
            peer(111_111_111)
        );
    }
}
