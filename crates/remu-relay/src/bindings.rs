//! Which desk key owns which ID.
//!
//! The rules, over a [`Store`]. A key owns at most one ID and an ID has at most
//! one key. Whoever proves a key gets that key's ID, whatever it asked for; an
//! ID that has a key is never given to anyone else, online or not, until it
//! has gone unused long enough to expire.
//!
//! Desks from before keys existed borrow an ID that has no owner. They are why
//! [`Bindings::with_owned`] exists: choosing them an ID and putting them online
//! has to happen while no key can claim the same one.
//!
//! Time is unix seconds, passed in, so every rule is a unit test.

use std::collections::HashMap;

use parking_lot::Mutex;
use rand::Rng;
use remu_proto::{DeskKey, IdStatus, PeerId, PEER_ID_MAX, PEER_ID_MIN};
use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::config::ID_ALLOCATION_ATTEMPTS;
use crate::store::{Commit, Namespace, Store, StoreError};

const HOUR: u64 = 3600;
const DAY: u64 = 24 * HOUR;

/// How long an ID outlives its last use while its key has only been seen once.
/// Keys cost nothing to make, so one that never comes back gives its number up
/// quickly.
const UNCONFIRMED_TTL: u64 = 7 * DAY;

/// A key seen this long after it first registered is a desk somebody uses.
const CONFIRM_AFTER: u64 = 20 * HOUR;

/// How stale the stored last use may get. Writing every registration would
/// turn a flapping network into a stream of disk syncs.
const WRITE_EVERY: u64 = DAY;

const NAME: &str = "id";

/// The namespace bindings live in, with the operator's cap.
fn namespace(max_ids: usize) -> Namespace {
    Namespace {
        name: NAME,
        max_records: max_ids,
    }
}

/// What the store has to know at open. The cap is enforced per call.
pub const NAMESPACES: &[Namespace] = &[Namespace {
    name: NAME,
    max_records: usize::MAX,
}];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Binding {
    #[serde(rename = "k")]
    key: DeskKey,
    #[serde(rename = "c")]
    created: u64,
    /// Last use, as of the last write.
    #[serde(rename = "s")]
    seen: u64,
    #[serde(rename = "f")]
    confirmed: bool,
}

/// A binding and the use since it was last written.
#[derive(Debug, Clone, Copy)]
struct Held {
    stored: Binding,
    seen: u64,
}

#[derive(Debug, Default)]
struct Index {
    by_id: HashMap<PeerId, Held>,
    by_key: HashMap<DeskKey, PeerId>,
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

#[derive(Debug)]
pub struct Bindings {
    store: Store,
    namespace: Namespace,
    /// Seconds a confirmed ID outlives its last use.
    ttl: u64,
    index: Mutex<Index>,
}

impl Bindings {
    pub fn load(store: Store, max_ids: usize, ttl: u64, now: u64) -> Result<Self, StoreError> {
        let namespace = namespace(max_ids);
        let mut index = Index::default();
        let mut stale = Vec::new();
        for entry in store.scan(namespace, now) {
            // Not skipped: an ID whose owner cannot be read must not look
            // free.
            let (Some(id), Ok(stored)) = (
                id_from_key(&entry.key),
                serde_json::from_slice::<Binding>(&entry.value),
            ) else {
                return Err(StoreError::BadRecord { namespace: NAME });
            };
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
                index.by_id.remove(&other);
            }
            index.by_key.insert(stored.key, id);
            index.by_id.insert(
                id,
                Held {
                    stored,
                    seen: stored.seen,
                },
            );
        }
        for id in stale {
            store.delete(namespace, &id.get().to_be_bytes());
        }
        let bindings = Self {
            store,
            namespace,
            ttl,
            index: Mutex::new(index),
        };
        bindings.maintain(now, &[]);
        Ok(bindings)
    }

    pub fn count(&self) -> usize {
        self.index.lock().by_id.len()
    }

    pub fn is_persistent(&self) -> bool {
        self.store.is_persistent()
    }

    pub fn is_healthy(&self) -> bool {
        self.store.is_healthy()
    }

    /// The ID of a key that has proved itself.
    ///
    /// `None` when a new binding cannot be made: `may_bind` said no, the store
    /// is full or failing, or no number was free. The caller then lends an ID
    /// like to any desk without a key. `online` says whether somebody is
    /// connected under an ID.
    pub fn claim(
        &self,
        key: DeskKey,
        preferred: Option<PeerId>,
        now: u64,
        may_bind: impl FnOnce() -> bool,
        online: impl Fn(PeerId) -> bool,
    ) -> Option<Claim> {
        let mut index = self.index.lock();
        if let Some(id) = index.by_key.get(&key).copied() {
            // Even past its expiry, if nobody has taken it: it is still theirs.
            self.refresh(&mut index, id, now);
            return Some(Claim {
                id,
                status: IdStatus::Kept,
                commit: None,
            });
        }
        // Asked before the budget is spent: with the disk failing nothing is
        // bound, and that must not use up a network's allowance.
        if !self.store.is_healthy() || !may_bind() {
            return None;
        }

        let mut free = |id: PeerId| {
            if index
                .by_id
                .get(&id)
                .is_some_and(|held| self.expires(held) <= now)
            {
                self.forget(&mut index, id);
            }
            !index.by_id.contains_key(&id) && !online(id)
        };
        let id = match preferred {
            Some(wanted) if free(wanted) => wanted,
            _ => random_id(free)?,
        };

        let stored = Binding {
            key,
            created: now,
            seen: now,
            confirmed: false,
        };
        let held = Held { stored, seen: now };
        let commit = match self.write(id, &held) {
            Ok(commit) => commit,
            Err(err) => {
                warn!(%err, "could not bind a new desk ID");
                return None;
            }
        };
        index.by_key.insert(key, id);
        index.by_id.insert(id, held);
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

    /// Takes back a binding whose commit failed.
    pub fn withdraw(&self, key: DeskKey, id: PeerId) {
        let mut index = self.index.lock();
        if index.by_key.get(&key) == Some(&id) {
            self.forget(&mut index, id);
        }
    }

    /// Runs `f` with a test for "this ID has an owner", and keeps every ID's
    /// owner as it is until `f` returns.
    pub fn with_owned<T>(&self, now: u64, f: impl FnOnce(&dyn Fn(PeerId) -> bool) -> T) -> T {
        let index = self.index.lock();
        f(&|id| {
            index
                .by_id
                .get(&id)
                .is_some_and(|held| self.expires(held) > now)
        })
    }

    /// Marks the IDs that are connected as in use, and lets the expired go.
    /// `online` may name IDs that have no owner; they are skipped.
    pub fn maintain(&self, now: u64, online: &[PeerId]) {
        let mut index = self.index.lock();
        for id in online {
            self.refresh(&mut index, *id, now);
        }
        let expired: Vec<PeerId> = index
            .by_id
            .iter()
            .filter(|(_, held)| self.expires(held) <= now)
            .map(|(id, _)| *id)
            .collect();
        for id in expired {
            self.forget(&mut index, id);
        }
        self.store.sweep(now);
    }

    fn refresh(&self, index: &mut Index, id: PeerId, now: u64) {
        let Some(held) = index.by_id.get_mut(&id) else {
            return;
        };
        // `max`: a clock set back must not age a binding.
        held.seen = held.seen.max(now);
        let confirms =
            !held.stored.confirmed && now.saturating_sub(held.stored.created) >= CONFIRM_AFTER;
        if !confirms && held.seen.saturating_sub(held.stored.seen) < WRITE_EVERY {
            return;
        }
        held.stored.seen = held.seen;
        held.stored.confirmed |= confirms;
        // Not waited for: losing it costs the binding a day of its life, and
        // the store writes everything again once the disk recovers.
        if let Err(err) = self.write(id, held) {
            warn!(%err, "could not record that a desk ID is in use");
        }
    }

    fn write(&self, id: PeerId, held: &Held) -> Result<Commit, StoreError> {
        // Plain numbers, a bool and a hex string: this cannot fail, and an
        // empty value would be refused at the next start, not misread.
        let value = serde_json::to_vec(&held.stored).unwrap_or_default();
        self.store.put(
            self.namespace,
            &id.get().to_be_bytes(),
            &value,
            // The stored last use can be a day behind the real one.
            self.expires(held) + WRITE_EVERY,
        )
    }

    fn forget(&self, index: &mut Index, id: PeerId) {
        if let Some(held) = index.by_id.remove(&id) {
            index.by_key.remove(&held.stored.key);
            self.store.delete(self.namespace, &id.get().to_be_bytes());
        }
    }

    fn expires(&self, held: &Held) -> u64 {
        let ttl = if held.stored.confirmed {
            self.ttl
        } else {
            self.ttl.min(UNCONFIRMED_TTL)
        };
        held.seen.saturating_add(ttl)
    }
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

    fn fresh() -> Bindings {
        Bindings::load(Store::in_memory(NAMESPACES), 100, 180 * DAY, T0).unwrap()
    }

    fn at(dir: &std::path::Path, now: u64) -> Bindings {
        let store = Store::open(dir, NAMESPACES, false).unwrap();
        Bindings::load(store, 100, 180 * DAY, now).unwrap()
    }

    fn claim(b: &Bindings, key: DeskKey, preferred: Option<PeerId>, now: u64) -> Claim {
        b.claim(key, preferred, now, || true, |_| false).unwrap()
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
        assert_eq!(b.count(), 1);
    }

    #[test]
    fn an_owned_id_is_given_to_nobody_else() {
        let b = fresh();
        let owned = claim(&b, key(1), Some(peer(123_456_789)), T0).id;
        let thief = claim(&b, key(2), Some(owned), T0);
        assert_ne!(thief.id, owned);
        assert_eq!(thief.status, IdStatus::Reassigned);
        b.with_owned(T0, |is_owned| {
            assert!(is_owned(owned));
            assert!(!is_owned(peer(555_555_555)));
        });
    }

    #[test]
    fn an_id_somebody_is_online_under_is_not_bound_to_a_newcomer() {
        let b = fresh();
        let busy = peer(123_456_789);
        let got = b
            .claim(key(1), Some(busy), T0, || true, |id| id == busy)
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
    fn an_id_used_once_is_free_after_a_week_and_one_used_twice_after_the_ttl() {
        let b = fresh();
        let once = claim(&b, key(1), None, T0).id;
        let twice = claim(&b, key(2), None, T0).id;
        claim(&b, key(2), None, T0 + CONFIRM_AFTER);

        let week = T0 + UNCONFIRMED_TTL;
        assert_ne!(claim(&b, key(3), Some(once), week - 1).id, once);
        assert_eq!(claim(&b, key(4), Some(once), week).id, once);
        assert_ne!(
            claim(&b, key(1), None, week).id,
            once,
            "the first owner is too late"
        );

        let last = T0 + CONFIRM_AFTER + 180 * DAY;
        assert_ne!(claim(&b, key(5), Some(twice), last - 1).id, twice);
        assert_eq!(claim(&b, key(6), Some(twice), last).id, twice);
    }

    #[test]
    fn a_desk_that_stays_connected_never_expires() {
        let b = fresh();
        let id = claim(&b, key(1), None, T0).id;
        for day in 1..=400 {
            b.maintain(T0 + day * DAY, &[id, peer(999_999_999)]);
        }
        assert_eq!(b.count(), 1);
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
    fn at_the_cap_a_new_key_gets_nothing_and_a_known_one_keeps_its_id() {
        let b = Bindings::load(Store::in_memory(NAMESPACES), 1, 180 * DAY, T0).unwrap();
        let id = claim(&b, key(1), None, T0).id;
        assert!(b.claim(key(2), None, T0, || true, |_| false).is_none());
        assert_eq!(claim(&b, key(1), None, T0).id, id);
    }

    #[test]
    fn a_spent_budget_stops_new_bindings_only() {
        let b = fresh();
        let id = claim(&b, key(1), None, T0).id;
        assert!(b.claim(key(2), None, T0, || false, |_| false).is_none());
        let known = b
            .claim(key(1), None, T0, || panic!("not asked"), |_| false)
            .unwrap();
        assert_eq!(known.id, id);
    }

    #[tokio::test]
    async fn a_withdrawn_binding_leaves_no_trace_after_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let b = at(dir.path(), T0);
        let id = claim(&b, key(1), None, T0).id;
        b.withdraw(key(1), id);
        assert_eq!(claim(&b, key(2), Some(id), T0).id, id);
        // Too late to withdraw what someone else now owns.
        b.withdraw(key(1), id);
        drop(b);
        let b = at(dir.path(), T0);
        assert_eq!(claim(&b, key(2), None, T0).id, id);
        assert_eq!(b.count(), 1);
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
            Bindings::load(store, 100, 180 * DAY, T0),
            Err(StoreError::BadRecord { .. })
        ));
    }

    #[test]
    fn a_key_found_with_two_ids_keeps_the_one_last_used() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), NAMESPACES, false).unwrap();
        for (id, seen) in [(111_111_111u32, T0), (222_222_222, T0 + 5)] {
            let value = serde_json::to_vec(&Binding {
                key: key(1),
                created: T0,
                seen,
                confirmed: false,
            })
            .unwrap();
            store
                .put(NAMESPACES[0], &id.to_be_bytes(), &value, T0 + DAY)
                .unwrap();
        }
        let b = Bindings::load(store, 100, 180 * DAY, T0 + 5).unwrap();
        assert_eq!(b.count(), 1);
        assert_eq!(claim(&b, key(1), None, T0 + 5).id, peer(222_222_222));
        assert_eq!(
            claim(&b, key(2), Some(peer(111_111_111)), T0 + 5).id,
            peer(111_111_111)
        );
    }
}
