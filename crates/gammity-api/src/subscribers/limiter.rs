//! [`ConnectionLimiter`]: the distinct active client sessions per subscriber (AD-32).
//!
//! Admission reserves a slot for a client key (one per client session: the HLS/DASH client
//! key, or the connection of an HTTP-TS/SRT reader), the registered session confirms it, and
//! the end of the session releases it. A reservation that is never confirmed (the request
//! failed before a session started) lapses after the TTL, 30 s by default. The same client
//! key holds one slot however many requests it makes. Not on a packet path: one short mutex
//! per admission or session event.

use std::{
    collections::HashMap,
    sync::{Mutex, PoisonError},
    time::{Duration, Instant},
};

use gammity_config::model::OnLimit;

/// How long an unconfirmed reservation holds a slot.
pub const RESERVATION_TTL: Duration = Duration::from_secs(30);

/// The answer to [`ConnectionLimiter::reserve`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Admission {
    /// A new slot was reserved.
    Admitted,
    /// The client key already holds a slot (another request of the same client).
    AlreadyHeld,
    /// The subscriber was at its limit; the oldest slot (this client key) was taken from it
    /// so the caller closes that session.
    Kicked(String),
    /// The subscriber is at its limit.
    Refused,
}

impl Admission {
    /// Whether the client may go on.
    #[must_use]
    pub fn is_admitted(&self) -> bool {
        !matches!(self, Self::Refused)
    }
}

#[derive(Debug, Clone)]
struct Slot {
    client: String,
    confirmed: bool,
    since: Instant,
}

/// Slots per subscriber id.
#[derive(Debug)]
pub struct ConnectionLimiter {
    slots: Mutex<HashMap<u64, Vec<Slot>>>,
    ttl: Duration,
}

impl Default for ConnectionLimiter {
    fn default() -> Self {
        Self::new(RESERVATION_TTL)
    }
}

impl ConnectionLimiter {
    /// A limiter whose unconfirmed reservations lapse after `ttl`.
    #[must_use]
    pub fn new(ttl: Duration) -> Self {
        Self {
            slots: Mutex::new(HashMap::new()),
            ttl,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<u64, Vec<Slot>>> {
        self.slots.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn lapse(&self, slots: &mut Vec<Slot>, now: Instant) {
        slots.retain(|s| s.confirmed || now.saturating_duration_since(s.since) < self.ttl);
    }

    /// Reserves a slot of `subscriber` for `client` with at most `limit` slots (0 =
    /// unlimited). At the limit, `on_limit` decides: refuse, or take the oldest slot.
    pub fn reserve(
        &self,
        subscriber: u64,
        client: &str,
        limit: u32,
        on_limit: OnLimit,
        now: Instant,
    ) -> Admission {
        let mut map = self.lock();
        let slots = map.entry(subscriber).or_default();
        self.lapse(slots, now);
        if slots.iter().any(|s| s.client == client) {
            return Admission::AlreadyHeld;
        }
        let new = Slot {
            client: client.to_owned(),
            confirmed: false,
            since: now,
        };
        let limit = usize::try_from(limit).unwrap_or(usize::MAX);
        if limit == 0 || slots.len() < limit {
            slots.push(new);
            return Admission::Admitted;
        }
        match on_limit {
            OnLimit::Deny => {
                if slots.is_empty() {
                    map.remove(&subscriber);
                }
                Admission::Refused
            }
            OnLimit::KickOldest => match oldest_index(slots) {
                Some(i) => {
                    let kicked = slots.remove(i).client;
                    slots.push(new);
                    Admission::Kicked(kicked)
                }
                None => Admission::Refused,
            },
        }
    }

    /// Confirms the reservation of `client` (its session registered). Returns false when
    /// it holds no slot (it lapsed or was kicked).
    pub fn confirm(&self, subscriber: u64, client: &str) -> bool {
        let mut map = self.lock();
        match map
            .get_mut(&subscriber)
            .and_then(|slots| slots.iter_mut().find(|s| s.client == client))
        {
            Some(slot) => {
                slot.confirmed = true;
                true
            }
            None => false,
        }
    }

    /// Frees the slot of `client` (its session ended). Returns whether it held one.
    pub fn release(&self, subscriber: u64, client: &str) -> bool {
        let mut map = self.lock();
        let Some(slots) = map.get_mut(&subscriber) else {
            return false;
        };
        let before = slots.len();
        slots.retain(|s| s.client != client);
        let released = slots.len() != before;
        if slots.is_empty() {
            map.remove(&subscriber);
        }
        released
    }

    /// Frees every slot of `subscriber` (it was deleted); returns their client keys.
    pub fn release_all(&self, subscriber: u64) -> Vec<String> {
        self.lock()
            .remove(&subscriber)
            .map(|slots| slots.into_iter().map(|s| s.client).collect())
            .unwrap_or_default()
    }

    /// Drops the unconfirmed reservations older than the TTL; returns how many. Call about
    /// once per second or less; [`ConnectionLimiter::reserve`] also drops them for its
    /// subscriber.
    pub fn sweep(&self, now: Instant) -> usize {
        let mut map = self.lock();
        let mut dropped = 0;
        map.retain(|_, slots| {
            let before = slots.len();
            self.lapse(slots, now);
            dropped += before - slots.len();
            !slots.is_empty()
        });
        dropped
    }

    /// The client key [`OnLimit::KickOldest`] would take from `subscriber` now.
    #[must_use]
    pub fn oldest(&self, subscriber: u64) -> Option<String> {
        let map = self.lock();
        let slots = map.get(&subscriber)?;
        oldest_index(slots).map(|i| slots[i].client.clone())
    }

    /// The slots (reserved or confirmed) of `subscriber`.
    #[must_use]
    pub fn count(&self, subscriber: u64) -> usize {
        self.lock().get(&subscriber).map_or(0, Vec::len)
    }

    /// The slots of every subscriber that holds one.
    #[must_use]
    pub fn counts(&self) -> HashMap<u64, usize> {
        self.lock()
            .iter()
            .map(|(id, slots)| (*id, slots.len()))
            .collect()
    }

    /// The client keys of `subscriber`, oldest first.
    #[must_use]
    pub fn clients(&self, subscriber: u64) -> Vec<String> {
        let map = self.lock();
        let mut slots: Vec<&Slot> = map.get(&subscriber).into_iter().flatten().collect();
        slots.sort_by_key(|s| s.since);
        slots.into_iter().map(|s| s.client.clone()).collect()
    }
}

/// The slot to kick: the oldest confirmed session, else the oldest reservation.
fn oldest_index(slots: &[Slot]) -> Option<usize> {
    slots
        .iter()
        .enumerate()
        .min_by_key(|(_, s)| (!s.confirmed, s.since))
        .map(|(i, _)| i)
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Barrier};

    use super::*;

    #[test]
    fn the_limit_counts_distinct_clients() {
        let l = ConnectionLimiter::default();
        let t = Instant::now();
        assert_eq!(l.reserve(1, "a", 2, OnLimit::Deny, t), Admission::Admitted);
        assert_eq!(
            l.reserve(1, "a", 2, OnLimit::Deny, t),
            Admission::AlreadyHeld
        );
        assert_eq!(l.reserve(1, "b", 2, OnLimit::Deny, t), Admission::Admitted);
        assert_eq!(l.reserve(1, "c", 2, OnLimit::Deny, t), Admission::Refused);
        assert_eq!(l.reserve(2, "c", 2, OnLimit::Deny, t), Admission::Admitted);
        assert_eq!(l.count(1), 2);
        assert!(l.release(1, "a"));
        assert!(!l.release(1, "a"));
        assert_eq!(l.reserve(1, "c", 2, OnLimit::Deny, t), Admission::Admitted);
        assert_eq!(l.counts(), HashMap::from([(1, 2), (2, 1)]));
    }

    #[test]
    fn zero_means_unlimited() {
        let l = ConnectionLimiter::default();
        let t = Instant::now();
        for i in 0..100 {
            assert_eq!(
                l.reserve(1, &i.to_string(), 0, OnLimit::Deny, t),
                Admission::Admitted
            );
        }
        assert_eq!(l.count(1), 100);
    }

    #[test]
    fn unconfirmed_reservations_lapse_after_the_ttl() {
        let l = ConnectionLimiter::new(Duration::from_secs(30));
        let t = Instant::now();
        l.reserve(1, "a", 1, OnLimit::Deny, t);
        l.reserve(1, "b", 0, OnLimit::Deny, t);
        assert!(l.confirm(1, "b"));
        let later = t + Duration::from_secs(29);
        assert_eq!(
            l.reserve(1, "c", 2, OnLimit::Deny, later),
            Admission::Refused
        );
        let lapsed = t + Duration::from_secs(30);
        assert_eq!(
            l.reserve(1, "c", 2, OnLimit::Deny, lapsed),
            Admission::Admitted
        );
        assert!(!l.confirm(1, "a"), "a lapsed");
        assert_eq!(l.sweep(lapsed + Duration::from_secs(30)), 1, "c lapses too");
        assert_eq!(l.clients(1), ["b"]);
        assert_eq!(
            l.sweep(lapsed + Duration::from_secs(3600)),
            0,
            "b is confirmed"
        );
    }

    #[test]
    fn kick_oldest_takes_the_oldest_confirmed_session() {
        let l = ConnectionLimiter::default();
        let t = Instant::now();
        let s = Duration::from_secs(1);
        l.reserve(1, "first", 2, OnLimit::KickOldest, t);
        l.reserve(1, "second", 2, OnLimit::KickOldest, t + s);
        // The older one is still unconfirmed: the oldest confirmed goes first.
        l.confirm(1, "second");
        assert_eq!(l.oldest(1).as_deref(), Some("second"));
        assert_eq!(
            l.reserve(1, "third", 2, OnLimit::KickOldest, t + 2 * s),
            Admission::Kicked("second".into())
        );
        assert_eq!(l.clients(1), ["first", "third"]);
        l.confirm(1, "first");
        l.confirm(1, "third");
        assert_eq!(
            l.reserve(1, "fourth", 2, OnLimit::KickOldest, t + 3 * s),
            Admission::Kicked("first".into())
        );
        assert_eq!(l.count(1), 2);
        assert_eq!(l.release_all(1).len(), 2);
        assert_eq!(l.count(1), 0);
    }

    #[test]
    fn concurrent_reservations_admit_exactly_the_limit() {
        let l = Arc::new(ConnectionLimiter::default());
        let barrier = Arc::new(Barrier::new(50));
        let t = Instant::now();
        let threads: Vec<_> = (0..50)
            .map(|i| {
                let l = Arc::clone(&l);
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    l.reserve(7, &format!("client-{i}"), 2, OnLimit::Deny, t)
                })
            })
            .collect();
        let admitted = threads
            .into_iter()
            .map(|h| h.join().unwrap())
            .filter(Admission::is_admitted)
            .count();
        assert_eq!(admitted, 2);
        assert_eq!(l.count(7), 2);
    }
}
