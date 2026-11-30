//! The meeting point of the RTMP server (in `gammity-input`) and the listener `rtmp` outputs
//! (in `gammity-output`), which are siblings and so cannot see each other.
//!
//! A listener output registers its play name in an [`RtmpPlayRegistry`] and waits for players
//! on the channel it gets back. The server admits a player (name, access policy, limits) and
//! hands the connection to the output as a [`PlayClient`], with its `play` still pending. Any
//! number of players may play one name, so nothing is claimed. The lock is only taken on
//! registration, lookup and for the API; never on the media path.

use std::any::Any;
use std::collections::HashMap;
use std::fmt;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use gammity_rtmp::ServerSession;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::access::{AccessRequest, Decision};
use crate::stream::StreamId;

/// Players that may wait for their output at the same time.
const PLAY_HANDOFF_QUEUE: usize = 16;

/// A byte stream to a client: TCP or TLS over TCP.
pub trait RtmpIo: AsyncRead + AsyncWrite + Unpin + Send + 'static {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send + 'static> RtmpIo for T {}

/// The connection limits a player holds (global and per client network); they are given back
/// when it is dropped. Opaque: the server that made it decides what is in it.
pub struct PlayPermit(#[allow(dead_code)] Box<dyn Any + Send>);

impl PlayPermit {
    /// A permit that releases `limits` when dropped.
    pub fn new<T: Send + 'static>(limits: T) -> Self {
        Self(Box::new(limits))
    }
}

impl fmt::Debug for PlayPermit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PlayPermit")
    }
}

/// A player the server admitted (its play name is registered by a running listener output
/// and the access policy let it in), handed to that output. The `play` is still pending on
/// [`PlayClient::stream_id`]: the output answers it with [`ServerSession::accept_play`] or
/// [`ServerSession::reject_play`], and from then on drives the connection itself.
pub struct PlayClient {
    /// The connection (TCP, or TLS over TCP for RTMPS).
    pub io: Box<dyn RtmpIo>,
    /// The RTMP session, with the `play` pending.
    pub session: ServerSession,
    /// Message stream id of the pending `play`.
    pub stream_id: u32,
    /// The play name, without its query.
    pub name: String,
    /// Client address.
    pub remote: SocketAddr,
    /// Whether it came in over RTMPS.
    pub tls: bool,
    /// What the access policy was asked, for re-checks.
    pub access: AccessRequest,
    /// What the access policy answered (user, `max_duration`, `recheck`).
    pub decision: Decision,
    /// Connection limits; hold it for as long as the player is connected.
    pub permit: PlayPermit,
    /// Cancelled when the RTMP server stops (a changed `rtmp` section restarts it): the
    /// player must go then.
    pub server_cancel: CancellationToken,
}

impl fmt::Debug for PlayClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Neither the query nor the decision (it may carry a user) are shown.
        f.debug_struct("PlayClient")
            .field("name", &self.name)
            .field("remote", &self.remote)
            .finish_non_exhaustive()
    }
}

/// What a listener output registers for its play name.
#[derive(Debug, Clone)]
pub struct PlayRegistration {
    /// Stream of the output.
    pub stream: StreamId,
    /// Output id.
    pub output: String,
    /// Whether the output takes new players now. The output clears it while the stream has
    /// codecs RTMP cannot carry; a player is then refused like an unknown name.
    pub ready: Arc<AtomicBool>,
}

/// What the server needs about a registered play name.
#[derive(Debug, Clone)]
pub struct PlayTarget {
    /// Stream of the output.
    pub stream: StreamId,
    /// Output id.
    pub output: String,
    /// Whether the output takes new players now.
    pub ready: bool,
    /// Where admitted players go.
    pub handoff: mpsc::Sender<PlayClient>,
}

/// A registered play name, for the API.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RtmpPlayInfo {
    /// Play name.
    pub name: String,
    /// Stream of the output.
    pub stream: String,
    /// Output id.
    pub output: String,
}

struct Entry {
    generation: u64,
    registration: PlayRegistration,
    handoff: mpsc::Sender<PlayClient>,
}

#[derive(Default)]
struct Inner {
    names: Mutex<HashMap<String, Entry>>,
    next: AtomicU64,
}

/// The play names of the running listener `rtmp` outputs; see the module docs. Cheap to
/// clone; clones share the state.
#[derive(Clone, Default)]
pub struct RtmpPlayRegistry {
    inner: Arc<Inner>,
}

impl fmt::Debug for RtmpPlayRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RtmpPlayRegistry").finish_non_exhaustive()
    }
}

impl RtmpPlayRegistry {
    /// An empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, Entry>> {
        self.inner
            .names
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Registers the play name `name`; players for it arrive on the returned channel (their
    /// `play` still pending) until the guard is dropped. A later registration of the same
    /// name replaces this one (a restarting output); the old guard then leaves the name alone.
    pub fn register(
        &self,
        name: &str,
        registration: PlayRegistration,
    ) -> (PlayGuard, mpsc::Receiver<PlayClient>) {
        let (tx, rx) = mpsc::channel(PLAY_HANDOFF_QUEUE);
        let generation = self.inner.next.fetch_add(1, Ordering::Relaxed) + 1;
        self.lock().insert(
            name.to_owned(),
            Entry {
                generation,
                registration,
                handoff: tx,
            },
        );
        (
            PlayGuard {
                registry: self.clone(),
                name: name.to_owned(),
                generation,
            },
            rx,
        )
    }

    /// The registration of play name `name`, if any.
    #[must_use]
    pub fn lookup(&self, name: &str) -> Option<PlayTarget> {
        self.lock().get(name).map(|e| PlayTarget {
            stream: e.registration.stream.clone(),
            output: e.registration.output.clone(),
            ready: e.registration.ready.load(Ordering::Relaxed),
            handoff: e.handoff.clone(),
        })
    }

    /// The registered play names, sorted.
    #[must_use]
    pub fn list(&self) -> Vec<RtmpPlayInfo> {
        let mut plays: Vec<RtmpPlayInfo> = self
            .lock()
            .iter()
            .map(|(name, e)| RtmpPlayInfo {
                name: name.clone(),
                stream: e.registration.stream.as_str().to_owned(),
                output: e.registration.output.clone(),
            })
            .collect();
        plays.sort_by(|a, b| a.name.cmp(&b.name));
        plays
    }
}

/// Keeps a play name registered; dropping it removes the registration (unless a newer one
/// replaced it).
#[derive(Debug)]
pub struct PlayGuard {
    registry: RtmpPlayRegistry,
    name: String,
    generation: u64,
}

impl Drop for PlayGuard {
    fn drop(&mut self) {
        let mut names = self.registry.lock();
        if names
            .get(&self.name)
            .is_some_and(|e| e.generation == self.generation)
        {
            names.remove(&self.name);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn registration(output: &str) -> PlayRegistration {
        PlayRegistration {
            stream: StreamId::new("s"),
            output: output.into(),
            ready: Arc::new(AtomicBool::new(true)),
        }
    }

    #[test]
    fn a_name_lives_as_long_as_its_newest_guard() {
        let registry = RtmpPlayRegistry::new();
        let (old, _rx) = registry.register("tv", registration("a"));
        assert_eq!(registry.lookup("tv").unwrap().output, "a");
        // A restarting output replaces the registration; the old guard leaves it alone.
        let (new, _rx2) = registry.register("tv", registration("b"));
        drop(old);
        assert_eq!(registry.lookup("tv").unwrap().output, "b");
        assert_eq!(registry.list().len(), 1);
        drop(new);
        assert!(registry.lookup("tv").is_none());
    }
}
