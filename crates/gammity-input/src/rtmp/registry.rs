//! [`RtmpRegistry`]: publish names of the running RTMP listener inputs and their publishers.
//!
//! A listener source registers its publish name while it runs ([`RtmpRegistry::register`])
//! and waits for publishers on the channel it gets back. The RTMP server looks a name up
//! when a client asks to publish, checks the stream key and the publish policy, claims the
//! name for the publisher ([`RtmpRegistry::claim`]; one publisher per name) and hands the
//! connection to the source. The API lists names and publishers ([`RtmpRegistry::snapshot`])
//! and disconnects a publisher ([`RtmpRegistry::disconnect`]).
//!
//! Listener outputs register their play name the same way ([`RtmpRegistry::register_play`]):
//! the server admits a player (name, access policy), then hands the connection, with its
//! `play` still pending, to the output on the channel it got back. Any number of players may
//! play one name, so nothing is claimed.
//!
//! The lock is only taken on registration, lookup, claim, release and for the API; never on
//! the media path.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use gammity_config::Secret;
use gammity_core::{StreamEvent, StreamEventKind, StreamEvents, StreamId};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::{PlayClient, Publisher, PublisherStats};

/// Publishers that may wait for their source at the same time (one is being served).
const HANDOFF_QUEUE: usize = 1;
/// Players that may wait for their output at the same time.
const PLAY_HANDOFF_QUEUE: usize = 16;

/// One RTMP listener of the server and whether it is bound.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RtmpListenerStatus {
    /// Configured address.
    pub bind: SocketAddr,
    /// Whether it speaks RTMPS.
    pub tls: bool,
    /// The address it is bound to, when it is.
    pub local: Option<SocketAddr>,
    /// Why it is not bound.
    pub error: Option<String>,
}

/// A registered publish name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RtmpNameInfo {
    /// Publish name.
    pub name: String,
    /// Stream of the input.
    pub stream: String,
    /// Input id.
    pub input: String,
    /// Whether the input requires a stream key.
    pub key_required: bool,
    /// The id of its publisher, when one is connected.
    pub publisher: Option<u64>,
}

/// A registered play name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RtmpPlayInfo {
    /// Play name.
    pub name: String,
    /// Stream of the output.
    pub stream: String,
    /// Output id.
    pub output: String,
}

/// A connected publisher.
#[derive(Debug, Clone)]
pub struct RtmpPublisherInfo {
    /// Publisher id (for `DELETE /rtmp/publishers/{id}`).
    pub id: u64,
    /// Publish name.
    pub name: String,
    /// Stream of the input.
    pub stream: String,
    /// Input id.
    pub input: String,
    /// Client address.
    pub remote: SocketAddr,
    /// Whether it came in over RTMPS.
    pub tls: bool,
    /// The user the publish policy knows it as.
    pub user: Option<String>,
    /// When it started publishing, Unix milliseconds.
    pub started_ms: u64,
    /// Its counters.
    pub stats: Arc<PublisherStats>,
}

/// Everything [`RtmpRegistry::snapshot`] returns.
#[derive(Debug, Clone, Default)]
pub struct RtmpSnapshot {
    /// Listeners of the running server (empty when it is not running).
    pub listeners: Vec<RtmpListenerStatus>,
    /// Application name publishers connect to.
    pub app: Option<String>,
    /// Registered publish names, sorted.
    pub names: Vec<RtmpNameInfo>,
    /// Registered play names (listener outputs), sorted.
    pub plays: Vec<RtmpPlayInfo>,
    /// Connected publishers, oldest first.
    pub publishers: Vec<RtmpPublisherInfo>,
}

/// What a source registers for its publish name.
#[derive(Debug, Clone)]
pub(crate) struct Registration {
    pub(crate) stream: StreamId,
    pub(crate) input: String,
    pub(crate) key: Option<Secret>,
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
pub(crate) struct PlayTarget {
    pub(crate) stream: StreamId,
    pub(crate) output: String,
    pub(crate) ready: bool,
    pub(crate) handoff: mpsc::Sender<PlayClient>,
}

/// What the server needs about a registered name.
#[derive(Debug, Clone)]
pub(crate) struct Target {
    pub(crate) stream: StreamId,
    pub(crate) input: String,
    pub(crate) key: Option<Secret>,
    generation: u64,
}

/// Why a name cannot be claimed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClaimError {
    /// The name is not registered (any more).
    Unknown,
    /// Another publisher is connected.
    Busy,
}

/// Details of a publisher that is being admitted.
#[derive(Debug, Clone)]
pub(crate) struct NewPublisher {
    pub(crate) remote: SocketAddr,
    pub(crate) tls: bool,
    pub(crate) user: Option<String>,
}

struct Record {
    info: RtmpPublisherInfo,
    cancel: CancellationToken,
    reason: OnceLock<String>,
}

struct Entry {
    generation: u64,
    registration: Registration,
    handoff: mpsc::Sender<Publisher>,
    publisher: Option<Arc<Record>>,
}

struct PlayEntry {
    generation: u64,
    registration: PlayRegistration,
    handoff: mpsc::Sender<PlayClient>,
}

#[derive(Default)]
struct State {
    names: HashMap<String, Entry>,
    plays: HashMap<String, PlayEntry>,
    listeners: Vec<RtmpListenerStatus>,
    app: Option<String>,
}

struct Inner {
    state: Mutex<State>,
    next: AtomicU64,
    events: StreamEvents,
}

/// The publish names of the running RTMP listener inputs; see the module docs. Cheap to
/// clone; clones share the state.
#[derive(Clone)]
pub struct RtmpRegistry {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for RtmpRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RtmpRegistry").finish_non_exhaustive()
    }
}

impl Default for RtmpRegistry {
    fn default() -> Self {
        Self::new(StreamEvents::new())
    }
}

impl RtmpRegistry {
    /// An empty registry that reports publishers starting and ending on `events`
    /// (`rtmp_publish_start`, `rtmp_publish_end`).
    #[must_use]
    pub fn new(events: StreamEvents) -> Self {
        Self {
            inner: Arc::new(Inner {
                state: Mutex::new(State::default()),
                next: AtomicU64::new(0),
                events,
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn next_id(&self) -> u64 {
        self.inner.next.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// Registers `name`; publishers for it arrive on the returned channel until the guard is
    /// dropped. A later registration of the same name replaces this one (a restarting
    /// source); the old guard then leaves the name alone.
    pub(crate) fn register(
        &self,
        name: &str,
        registration: Registration,
    ) -> (RegistrationGuard, mpsc::Receiver<Publisher>) {
        let (tx, rx) = mpsc::channel(HANDOFF_QUEUE);
        let generation = self.next_id();
        let previous = self.lock().names.insert(
            name.to_owned(),
            Entry {
                generation,
                registration,
                handoff: tx,
                publisher: None,
            },
        );
        if let Some(previous) = previous
            && let Some(record) = previous.publisher
        {
            // The publisher of the replaced registration belongs to its old source.
            record.close("input restarted");
        }
        (
            RegistrationGuard {
                registry: self.clone(),
                name: name.to_owned(),
                generation,
            },
            rx,
        )
    }

    /// Registers the play name `name` of a listener output; players for it arrive on the
    /// returned channel (their `play` still pending) until the guard is dropped. A later
    /// registration of the same name replaces this one (a restarting output); the old guard
    /// then leaves the name alone.
    pub fn register_play(
        &self,
        name: &str,
        registration: PlayRegistration,
    ) -> (PlayGuard, mpsc::Receiver<PlayClient>) {
        let (tx, rx) = mpsc::channel(PLAY_HANDOFF_QUEUE);
        let generation = self.next_id();
        self.lock().plays.insert(
            name.to_owned(),
            PlayEntry {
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
    pub(crate) fn lookup_play(&self, name: &str) -> Option<PlayTarget> {
        self.lock().plays.get(name).map(|e| PlayTarget {
            stream: e.registration.stream.clone(),
            output: e.registration.output.clone(),
            ready: e.registration.ready.load(Ordering::Relaxed),
            handoff: e.handoff.clone(),
        })
    }

    /// The registration of `name`, if any.
    pub(crate) fn lookup(&self, name: &str) -> Option<Target> {
        self.lock().names.get(name).map(|e| Target {
            stream: e.registration.stream.clone(),
            input: e.registration.input.clone(),
            key: e.registration.key.clone(),
            generation: e.generation,
        })
    }

    /// Makes the publisher of `new` the one of `target`'s name and returns its slot and the
    /// channel to its source. `cancel` ends the publisher (the server's token).
    pub(crate) fn claim(
        &self,
        name: &str,
        target: &Target,
        new: NewPublisher,
        cancel: &CancellationToken,
    ) -> Result<(PublisherSlot, mpsc::Sender<Publisher>), ClaimError> {
        let id = self.next_id();
        let (record, handoff) = {
            let mut state = self.lock();
            let entry = state
                .names
                .get_mut(name)
                .filter(|e| e.generation == target.generation)
                .ok_or(ClaimError::Unknown)?;
            if entry.publisher.is_some() {
                return Err(ClaimError::Busy);
            }
            let record = Arc::new(Record {
                info: RtmpPublisherInfo {
                    id,
                    name: name.to_owned(),
                    stream: target.stream.as_str().to_owned(),
                    input: target.input.clone(),
                    remote: new.remote,
                    tls: new.tls,
                    user: new.user,
                    started_ms: now_ms(),
                    stats: Arc::new(PublisherStats::default()),
                },
                cancel: cancel.child_token(),
                reason: OnceLock::new(),
            });
            entry.publisher = Some(Arc::clone(&record));
            (record, entry.handoff.clone())
        };
        self.event(&record.info, StreamEventKind::RtmpPublishStart, || {
            format!("publisher {} connected", record.info.remote)
        });
        Ok((
            PublisherSlot {
                registry: self.clone(),
                record,
                generation: target.generation,
            },
            handoff,
        ))
    }

    /// Disconnects publisher `id`. `false` when there is no such publisher.
    pub fn disconnect(&self, id: u64, reason: &str) -> bool {
        let record = self.lock().names.values().find_map(|e| {
            e.publisher
                .as_ref()
                .filter(|p| p.info.id == id)
                .map(Arc::clone)
        });
        match record {
            Some(record) => {
                record.close(reason);
                true
            }
            None => false,
        }
    }

    /// Number of connected publishers.
    #[must_use]
    pub fn publisher_count(&self) -> usize {
        self.lock()
            .names
            .values()
            .filter(|e| e.publisher.is_some())
            .count()
    }

    /// The listeners of the running server (set by the server).
    pub(crate) fn set_listeners(&self, app: Option<String>, listeners: Vec<RtmpListenerStatus>) {
        let mut state = self.lock();
        state.app = app;
        state.listeners = listeners;
    }

    /// Listeners, names and publishers, for the API.
    #[must_use]
    pub fn snapshot(&self) -> RtmpSnapshot {
        let state = self.lock();
        let mut names: Vec<RtmpNameInfo> = state
            .names
            .iter()
            .map(|(name, e)| RtmpNameInfo {
                name: name.clone(),
                stream: e.registration.stream.as_str().to_owned(),
                input: e.registration.input.clone(),
                key_required: e.registration.key.is_some(),
                publisher: e.publisher.as_ref().map(|p| p.info.id),
            })
            .collect();
        names.sort_by(|a, b| a.name.cmp(&b.name));
        let mut plays: Vec<RtmpPlayInfo> = state
            .plays
            .iter()
            .map(|(name, e)| RtmpPlayInfo {
                name: name.clone(),
                stream: e.registration.stream.as_str().to_owned(),
                output: e.registration.output.clone(),
            })
            .collect();
        plays.sort_by(|a, b| a.name.cmp(&b.name));
        let mut publishers: Vec<RtmpPublisherInfo> = state
            .names
            .values()
            .filter_map(|e| e.publisher.as_ref().map(|p| p.info.clone()))
            .collect();
        publishers.sort_by_key(|p| p.id);
        RtmpSnapshot {
            listeners: state.listeners.clone(),
            app: state.app.clone(),
            names,
            plays,
            publishers,
        }
    }

    fn event(
        &self,
        info: &RtmpPublisherInfo,
        kind: StreamEventKind,
        reason: impl FnOnce() -> String,
    ) {
        self.inner.events.send(StreamEvent {
            stream: StreamId::new(&info.stream),
            kind,
            input: Some(info.input.clone()),
            from: None,
            reason: reason(),
            at_ms: now_ms(),
            switch: None,
        });
    }
}

impl Record {
    fn close(&self, reason: &str) {
        let _ = self.reason.set(reason.to_owned());
        self.cancel.cancel();
    }
}

/// Keeps a publish name registered; dropping it removes the registration (unless a newer
/// one replaced it).
#[derive(Debug)]
pub(crate) struct RegistrationGuard {
    registry: RtmpRegistry,
    name: String,
    generation: u64,
}

impl Drop for RegistrationGuard {
    fn drop(&mut self) {
        let mut state = self.registry.lock();
        if state
            .names
            .get(&self.name)
            .is_some_and(|e| e.generation == self.generation)
        {
            state.names.remove(&self.name);
        }
    }
}

/// Keeps a play name registered; dropping it removes the registration (unless a newer one
/// replaced it).
#[derive(Debug)]
pub struct PlayGuard {
    registry: RtmpRegistry,
    name: String,
    generation: u64,
}

impl Drop for PlayGuard {
    fn drop(&mut self) {
        let mut state = self.registry.lock();
        if state
            .plays
            .get(&self.name)
            .is_some_and(|e| e.generation == self.generation)
        {
            state.plays.remove(&self.name);
        }
    }
}

/// The claim of a publisher on its name; dropping it frees the name and reports the end.
pub(crate) struct PublisherSlot {
    registry: RtmpRegistry,
    record: Arc<Record>,
    generation: u64,
}

impl std::fmt::Debug for PublisherSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PublisherSlot")
            .field("id", &self.record.info.id)
            .finish_non_exhaustive()
    }
}

impl PublisherSlot {
    pub(crate) fn info(&self) -> &RtmpPublisherInfo {
        &self.record.info
    }

    pub(crate) fn stats(&self) -> &Arc<PublisherStats> {
        &self.record.info.stats
    }

    /// Cancelled when the publisher must go (disconnected by the API, refused by a re-check,
    /// its input restarted, the server stopped).
    pub(crate) fn cancelled(&self) -> &CancellationToken {
        &self.record.cancel
    }

    /// Ends the publisher with `reason` (a re-check refused it).
    pub(crate) fn close(&self, reason: &str) {
        self.record.close(reason);
    }

    /// Why the publisher was told to go, if it was.
    pub(crate) fn reason(&self) -> Option<&str> {
        self.record.reason.get().map(String::as_str)
    }

    /// A closure that ends the publisher, for re-check supervision.
    pub(crate) fn closer(&self) -> impl Fn(&'static str) + Send + 'static {
        let record = Arc::clone(&self.record);
        move |reason| record.close(reason)
    }
}

impl Drop for PublisherSlot {
    fn drop(&mut self) {
        {
            let mut state = self.registry.lock();
            if let Some(entry) = state
                .names
                .get_mut(&self.record.info.name)
                .filter(|e| e.generation == self.generation)
                && entry
                    .publisher
                    .as_ref()
                    .is_some_and(|p| p.info.id == self.record.info.id)
            {
                entry.publisher = None;
            }
        }
        // Ends the re-check task of the publisher, if any.
        self.record.cancel.cancel();
        let reason = self.record.reason.get().cloned();
        self.registry.event(
            &self.record.info,
            StreamEventKind::RtmpPublishEnd,
            || match reason {
                Some(r) => format!("publisher {} disconnected: {r}", self.record.info.remote),
                None => format!("publisher {} disconnected", self.record.info.remote),
            },
        );
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}
