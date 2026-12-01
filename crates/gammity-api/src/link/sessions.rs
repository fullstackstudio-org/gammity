//! The peer sessions of the link publisher: one entry per running pull (peer, stream,
//! transport, address, bytes, since). Kept apart from the viewer sessions of the core
//! `SessionRegistry`: a peer is never a viewer, never counted in the session statistics and
//! never subject to a play policy.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::IpAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use tokio_util::sync::CancellationToken;

use crate::peer::auth::now_ms;

/// One running pull of a peer.
#[derive(Debug)]
pub struct PeerSession {
    id: u64,
    peer: String,
    stream: String,
    transport: &'static str,
    address: Option<IpAddr>,
    since_ms: u64,
    /// Bytes handed to the connection.
    pub bytes: AtomicU64,
    /// Chunks dropped because the peer was behind.
    pub dropped: AtomicU64,
    /// Round-trip time in microseconds (SRT; 0 until measured).
    rtt_us: AtomicU64,
    /// Packets lost on the way to the peer (SRT).
    lost: AtomicU64,
    /// Packets sent again (SRT).
    retransmitted: AtomicU64,
    cancel: CancellationToken,
    reason: OnceLock<&'static str>,
    filter: u64,
}

impl PeerSession {
    /// Fingerprint of the component filter the pull runs with (0: none).
    #[must_use]
    pub fn filter(&self) -> u64 {
        self.filter
    }

    /// Session id (not a viewer session id).
    #[must_use]
    pub fn id(&self) -> u64 {
        self.id
    }

    /// Peer id.
    #[must_use]
    pub fn peer(&self) -> &str {
        &self.peer
    }

    /// Stream id.
    #[must_use]
    pub fn stream(&self) -> &str {
        &self.stream
    }

    /// `http` or `srt`.
    #[must_use]
    pub fn transport(&self) -> &'static str {
        self.transport
    }

    /// The peer's address.
    #[must_use]
    pub fn address(&self) -> Option<IpAddr> {
        self.address
    }

    /// When the pull started, Unix milliseconds.
    #[must_use]
    pub fn since_ms(&self) -> u64 {
        self.since_ms
    }

    /// Records the link statistics of an SRT connection.
    pub fn set_net(&self, rtt_us: u64, lost: u64, retransmitted: u64) {
        self.rtt_us.store(rtt_us, Ordering::Relaxed);
        self.lost.store(lost, Ordering::Relaxed);
        self.retransmitted.store(retransmitted, Ordering::Relaxed);
    }

    /// Round-trip time (microseconds), packets lost and packets retransmitted: only for
    /// SRT sessions.
    #[must_use]
    pub fn net(&self) -> Option<(u64, u64, u64)> {
        (self.transport == "srt").then(|| {
            (
                self.rtt_us.load(Ordering::Relaxed),
                self.lost.load(Ordering::Relaxed),
                self.retransmitted.load(Ordering::Relaxed),
            )
        })
    }

    /// Cancelled when the session is closed from this side.
    #[must_use]
    pub fn cancel_token(&self) -> &CancellationToken {
        &self.cancel
    }

    /// Ends the session for `reason` (the first reason wins).
    pub fn close(&self, reason: &'static str) {
        let _ = self.reason.set(reason);
        self.cancel.cancel();
    }

    /// Records why the feed ended, without cancelling (the feed is gone already).
    pub fn ended(&self, reason: &'static str) {
        let _ = self.reason.set(reason);
    }

    /// Why the session ended, if it did.
    #[must_use]
    pub fn reason(&self) -> Option<&'static str> {
        self.reason.get().copied()
    }
}

#[derive(Debug, Default)]
struct State {
    live: BTreeMap<u64, Arc<PeerSession>>,
    /// Bytes of the ended sessions, per peer.
    ended_bytes: HashMap<String, u64>,
}

/// The registry. Cheap to clone; clones share state.
#[derive(Debug, Clone, Default)]
pub struct PeerSessions {
    state: Arc<Mutex<State>>,
    next: Arc<AtomicU64>,
}

/// What a new session is about.
#[derive(Debug, Clone)]
pub struct NewPeerSession<'a> {
    /// Peer id.
    pub peer: &'a str,
    /// Stream id.
    pub stream: &'a str,
    /// `http` or `srt`.
    pub transport: &'static str,
    /// The peer's address.
    pub address: Option<IpAddr>,
    /// Fingerprint of the component filter the pull runs with (0: none).
    pub filter: u64,
}

/// A registered session; dropping it removes the session and books its bytes.
#[derive(Debug)]
pub struct SessionTicket {
    registry: PeerSessions,
    session: Arc<PeerSession>,
}

impl SessionTicket {
    /// The session.
    #[must_use]
    pub fn session(&self) -> &Arc<PeerSession> {
        &self.session
    }
}

impl Drop for SessionTicket {
    fn drop(&mut self) {
        let mut state = self.registry.lock();
        state.live.remove(&self.session.id);
        *state
            .ended_bytes
            .entry(self.session.peer.clone())
            .or_insert(0) += self.session.bytes.load(Ordering::Relaxed);
    }
}

impl PeerSessions {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Opens a session, unless the peer already has `max` running ones (`None`).
    #[must_use]
    pub fn open(&self, new: &NewPeerSession<'_>, max: usize) -> Option<SessionTicket> {
        let mut state = self.lock();
        let running = state.live.values().filter(|s| s.peer == new.peer).count();
        if running >= max {
            return None;
        }
        let id = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let session = Arc::new(PeerSession {
            id,
            peer: new.peer.to_owned(),
            stream: new.stream.to_owned(),
            transport: new.transport,
            address: new.address,
            since_ms: now_ms(),
            bytes: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
            rtt_us: AtomicU64::new(0),
            lost: AtomicU64::new(0),
            retransmitted: AtomicU64::new(0),
            cancel: CancellationToken::new(),
            reason: OnceLock::new(),
            filter: new.filter,
        });
        state.live.insert(id, Arc::clone(&session));
        Some(SessionTicket {
            registry: self.clone(),
            session,
        })
    }

    /// The running sessions, oldest first.
    #[must_use]
    pub fn list(&self) -> Vec<Arc<PeerSession>> {
        self.lock().live.values().cloned().collect()
    }

    /// Running sessions of `peer`.
    #[must_use]
    pub fn count(&self, peer: &str) -> usize {
        self.lock().live.values().filter(|s| s.peer == peer).count()
    }

    /// Closes session `id`; false when there is none.
    pub fn close(&self, id: u64, reason: &'static str) -> bool {
        let session = self.lock().live.get(&id).cloned();
        session.is_some_and(|s| {
            s.close(reason);
            true
        })
    }

    /// Closes every session for which `doomed` is true; returns how many.
    pub fn close_where(
        &self,
        doomed: impl Fn(&PeerSession) -> bool,
        reason: &'static str,
    ) -> usize {
        let sessions: Vec<_> = self
            .lock()
            .live
            .values()
            .filter(|s| doomed(s))
            .cloned()
            .collect();
        for s in &sessions {
            s.close(reason);
        }
        sessions.len()
    }

    /// Bytes sent per peer: ended sessions plus the running ones.
    #[must_use]
    pub fn bytes_by_peer(&self) -> HashMap<String, u64> {
        let state = self.lock();
        let mut out = state.ended_bytes.clone();
        for s in state.live.values() {
            *out.entry(s.peer.clone()).or_insert(0) += s.bytes.load(Ordering::Relaxed);
        }
        out
    }

    /// Forgets the byte totals of peers that are no longer configured (keeps the totals
    /// bounded by the config).
    pub fn retain_totals(&self, peers: &HashSet<&str>) {
        self.lock()
            .ended_bytes
            .retain(|peer, _| peers.contains(peer.as_str()));
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn new<'a>(peer: &'a str, stream: &'a str) -> NewPeerSession<'a> {
        NewPeerSession {
            peer,
            stream,
            transport: "http",
            address: None,
            filter: 0,
        }
    }

    #[test]
    fn sessions_are_capped_per_peer_and_book_their_bytes() {
        let reg = PeerSessions::default();
        let a = reg.open(&new("edge", "ch1"), 2).unwrap();
        let b = reg.open(&new("edge", "ch2"), 2).unwrap();
        assert!(reg.open(&new("edge", "ch3"), 2).is_none(), "capped");
        let other = reg.open(&new("other", "ch1"), 2).unwrap();
        assert_eq!(reg.count("edge"), 2);
        a.session().bytes.store(100, Ordering::Relaxed);
        b.session().bytes.store(10, Ordering::Relaxed);
        drop(a);
        assert_eq!(reg.count("edge"), 1);
        assert_eq!(reg.bytes_by_peer()["edge"], 110);
        assert!(reg.open(&new("edge", "ch3"), 2).is_some(), "a slot is free");
        assert!(reg.close(other.session().id(), "closed"));
        assert!(other.session().cancel_token().is_cancelled());
        assert_eq!(other.session().reason(), Some("closed"));
        assert!(!reg.close(999, "closed"));
        assert_eq!(reg.close_where(|s| s.peer() == "edge", "peer_removed"), 1);
        reg.retain_totals(&HashSet::from(["other"]));
        drop(b);
        drop(other);
        let totals = reg.bytes_by_peer();
        assert_eq!(totals.get("edge"), Some(&10), "booked after the retain");
    }
}
