//! On-demand streams: a stream with `on_demand` only runs (and so only uses its source) while
//! somebody watches.
//!
//! The stream's *slot* in the supervisor (stream bus, outputs and their play paths) always
//! exists; what is started and stopped on demand is the stream task, which subscribes to the
//! inputs. [`OnDemand`] is the shared state between the three parties:
//!
//! - the access gate ([`crate::AccessGate`]): every admission of a play client (HTTP-TS, HLS,
//!   DASH, preview, SRT listener) calls [`OnDemand::ensure`] after the client was allowed.
//!   `ensure` records the demand, asks the engine to start the stream and waits (at most
//!   [`WAKE_WAIT`]) until the stream is on air;
//! - the engine ([`Wake`] messages, [`OnDemand::sweep`] once per second), which owns the
//!   supervisor and does the actual start and stop;
//! - readers (the API) that show a stopped stream as idle ([`OnDemand::is_idle`]).
//!
//! A stream counts as watched while it has client sessions or a [`DemandHold`] (a reader that
//! is no viewer session, such as a peer of the gammity link); a request that opens no session
//! (a preview picture, a playlist fetch of an HLS client between two requests) refreshes the
//! demand timestamp as well, so `idle_timeout_s` also covers those.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use arc_swap::ArcSwap;
use async_trait::async_trait;
use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::access::{AccessRequest, DemandHook};
use crate::runtime::StreamRuntime;
use crate::session::SessionRegistry;
use crate::stream::StreamId;
use crate::supervisor::SupervisorView;

/// How long a play request waits for an idle stream to come on air.
pub const WAKE_WAIT: Duration = Duration::from_secs(10);

/// How often a waiting request looks whether the stream is on air.
const POLL: Duration = Duration::from_millis(25);

/// Capacity of the wake channel (requests beyond it are retried by the waiting request).
const WAKE_QUEUE: usize = 64;

/// A request to the engine to start a stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wake(pub StreamId);

#[derive(Debug)]
struct Entry {
    idle_timeout: Duration,
    /// The stream task runs (or was asked to run).
    active: bool,
    /// Last moment somebody asked for the stream or had a session on it.
    last_demand: Instant,
    /// A wake was requested and the stream was not on air yet: the number of packets the
    /// active input had delivered at that moment.
    waking: Option<u64>,
}

#[derive(Debug)]
struct Inner {
    streams: Arc<ArcSwap<BTreeMap<StreamId, Arc<StreamRuntime>>>>,
    view: SupervisorView,
    sessions: SessionRegistry,
    state: Mutex<HashMap<StreamId, Entry>>,
    wake: mpsc::Sender<Wake>,
    wake_rx: Mutex<Option<mpsc::Receiver<Wake>>>,
    wait: Mutex<Duration>,
    /// Readers that are not viewer sessions, per stream (see [`OnDemand::hold`]).
    holds: Mutex<HashMap<StreamId, usize>>,
}

/// Keeps an on-demand stream watched while it lives, without a viewer session (see
/// [`OnDemand::hold`]).
#[derive(Debug)]
pub struct DemandHold {
    on_demand: OnDemand,
    id: StreamId,
}

impl Drop for DemandHold {
    fn drop(&mut self) {
        let mut holds = self
            .on_demand
            .inner
            .holds
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(n) = holds.get_mut(&self.id) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                holds.remove(&self.id);
            }
        }
        drop(holds);
        // The idle timeout counts from the moment the last reader left.
        if let Some(e) = self.on_demand.lock().get_mut(&self.id) {
            e.last_demand = Instant::now();
        }
    }
}

/// Shared state of the on-demand streams. Cheap to clone; clones share state.
#[derive(Debug, Clone)]
pub struct OnDemand {
    inner: Arc<Inner>,
}

impl OnDemand {
    pub(crate) fn new(
        streams: Arc<ArcSwap<BTreeMap<StreamId, Arc<StreamRuntime>>>>,
        view: SupervisorView,
        sessions: SessionRegistry,
    ) -> Self {
        let (wake, rx) = mpsc::channel(WAKE_QUEUE);
        Self {
            inner: Arc::new(Inner {
                streams,
                view,
                sessions,
                state: Mutex::new(HashMap::new()),
                wake,
                wake_rx: Mutex::new(Some(rx)),
                wait: Mutex::new(WAKE_WAIT),
                holds: Mutex::new(HashMap::new()),
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<StreamId, Entry>> {
        self.inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes the receiving end of the wake channel; only the engine does this, once.
    pub fn take_wake_receiver(&self) -> Option<mpsc::Receiver<Wake>> {
        self.inner
            .wake_rx
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }

    /// Sets how long [`OnDemand::ensure`] waits for the stream to come on air (tests).
    pub fn set_wake_wait(&self, wait: Duration) {
        *self
            .inner
            .wait
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = wait;
    }

    /// Replaces the set of on-demand streams: `(id, idle timeout, running now)`. Streams that
    /// stay keep their state (only the timeout follows); new ones start with `running`.
    pub fn configure(&self, wanted: impl IntoIterator<Item = (StreamId, Duration, bool)>) {
        let mut state = self.lock();
        let wanted: Vec<_> = wanted.into_iter().collect();
        let keep: HashSet<&StreamId> = wanted.iter().map(|(id, _, _)| id).collect();
        state.retain(|id, _| keep.contains(id));
        for (id, idle_timeout, running) in &wanted {
            match state.get_mut(id) {
                Some(e) => e.idle_timeout = *idle_timeout,
                None => {
                    state.insert(
                        id.clone(),
                        Entry {
                            idle_timeout: *idle_timeout,
                            active: *running,
                            last_demand: Instant::now(),
                            waking: None,
                        },
                    );
                }
            }
        }
    }

    /// Records that the engine started (`true`) or stopped (`false`) the stream task.
    pub fn set_running(&self, id: &StreamId, running: bool) {
        if let Some(e) = self.lock().get_mut(id) {
            e.active = running;
            if running {
                e.last_demand = Instant::now();
            } else {
                e.waking = None;
            }
        }
    }

    /// Whether `id` is an on-demand stream.
    pub fn is_on_demand(&self, id: &StreamId) -> bool {
        self.lock().contains_key(id)
    }

    /// Whether `id` is an on-demand stream that is stopped now.
    pub fn is_idle(&self, id: &StreamId) -> bool {
        self.lock().get(id).is_some_and(|e| !e.active)
    }

    /// Counts a reader of `id` that is not a viewer session (a peer of the gammity link):
    /// the stream counts as watched until the returned hold is dropped. Call
    /// [`OnDemand::ensure`] first to start an idle stream.
    pub fn hold(&self, id: &StreamId) -> DemandHold {
        *self
            .inner
            .holds
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(id.clone())
            .or_insert(0) += 1;
        DemandHold {
            on_demand: self.clone(),
            id: id.clone(),
        }
    }

    /// The streams that count as watched: those with sessions or holds.
    fn watched(&self) -> HashSet<StreamId> {
        let mut watched: HashSet<StreamId> = self
            .inner
            .sessions
            .list()
            .iter()
            .map(|s| s.stream().clone())
            .collect();
        watched.extend(
            self.inner
                .holds
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .keys()
                .cloned(),
        );
        watched
    }

    /// Streams that were idle for their whole timeout: marks them stopped and returns them,
    /// for the engine to stop. Call about once per second.
    pub fn sweep(&self) -> Vec<StreamId> {
        let watched = self.watched();
        let now = Instant::now();
        let mut stop = Vec::new();
        for (id, e) in self.lock().iter_mut() {
            if !e.active || e.waking.is_some() {
                continue;
            }
            if watched.contains(id) {
                e.last_demand = now;
            } else if now.saturating_duration_since(e.last_demand) >= e.idle_timeout {
                e.active = false;
                stop.push(id.clone());
            }
        }
        stop
    }

    /// Whether the stream is delivering (analyzer on air) and its active input has delivered
    /// more than `baseline` packets, so what the analyzer shows is not left from before.
    fn on_air_since(&self, id: &StreamId, baseline: u64) -> bool {
        let Some(rt) = self.inner.streams.load().get(id).cloned() else {
            return false;
        };
        let Some(info) = self.inner.view.stream(id) else {
            return false;
        };
        info.stats.input_packets.get() > baseline && rt.output_analyzer.snapshot().onair
    }

    /// Registers demand for `id` and, when it is stopped, starts it and waits until it is on
    /// air. Returns whether the stream is on air (or not on demand at all); the caller lets
    /// the client in either way, a client of a stream that does not come up in time simply
    /// waits for data like a client of any stream without signal.
    pub async fn ensure(&self, id: &StreamId) -> bool {
        let baseline = {
            let mut state = self.lock();
            let Some(e) = state.get_mut(id) else {
                return true;
            };
            e.last_demand = Instant::now();
            match (e.active, e.waking) {
                (true, None) => return true,
                (true, Some(baseline)) => baseline,
                (false, _) => {
                    let baseline = self
                        .inner
                        .view
                        .stream(id)
                        .map_or(0, |i| i.stats.input_packets.get());
                    e.waking = Some(baseline);
                    e.active = true;
                    drop(state);
                    // A full queue means the engine is busy; the entry is `active` already,
                    // so the sweep keeps it and the next request asks again after a stop.
                    if self.inner.wake.try_send(Wake(id.clone())).is_err() {
                        tracing::warn!(stream = %id, "wake queue full or engine gone");
                    }
                    baseline
                }
            }
        };
        let wait = *self
            .inner
            .wait
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let deadline = Instant::now() + wait;
        loop {
            if self.on_air_since(id, baseline) {
                if let Some(e) = self.lock().get_mut(id) {
                    e.waking = None;
                }
                return true;
            }
            if Instant::now() >= deadline {
                // The stream runs but is not on air yet; the sweep may judge it from now on.
                if let Some(e) = self.lock().get_mut(id) {
                    e.waking = None;
                    e.last_demand = Instant::now();
                }
                tracing::warn!(stream = %id, "on-demand stream did not come on air in time");
                return false;
            }
            tokio::time::sleep(POLL).await;
        }
    }
}

#[async_trait]
impl DemandHook for OnDemand {
    async fn admitted(&self, request: &AccessRequest) {
        self.ensure(&request.stream).await;
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::registry::SourceRegistry;
    use crate::session::{NewSession, SessionProtocol};
    use crate::supervisor::{Supervisor, SupervisorConfig};
    use crate::{OutputId, TaskTracker};
    use tokio_util::sync::CancellationToken;

    fn on_demand() -> (OnDemand, SessionRegistry, Supervisor) {
        let registry = SourceRegistry::new(TaskTracker::new());
        let sup = Supervisor::new(registry, SupervisorConfig::default());
        let sessions = SessionRegistry::new();
        let od = OnDemand::new(
            Arc::new(ArcSwap::from_pointee(BTreeMap::new())),
            sup.view(),
            sessions.clone(),
        );
        (od, sessions, sup)
    }

    fn open(sessions: &SessionRegistry, stream: &str) -> crate::session::SessionGuard {
        sessions
            .open(
                NewSession {
                    stream: StreamId::new(stream),
                    output: OutputId::new("o"),
                    remote: None,
                    user_agent: None,
                    protocol: SessionProtocol::HttpTs,
                    peer_info: None,
                    user: None,
                    query: Vec::new(),
                    parent_cancel: CancellationToken::new(),
                },
                None,
            )
            .unwrap()
    }

    #[tokio::test(start_paused = true)]
    async fn a_stream_that_is_not_on_demand_is_never_waited_for() {
        let (od, _, _sup) = on_demand();
        assert!(od.ensure(&StreamId::new("plain")).await);
        assert!(!od.is_on_demand(&StreamId::new("plain")));
        assert!(!od.is_idle(&StreamId::new("plain")));
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_for_an_idle_stream_asks_the_engine_and_gives_up_after_the_wait() {
        let (od, _, _sup) = on_demand();
        let mut wakes = od.take_wake_receiver().unwrap();
        let id = StreamId::new("tv");
        od.configure([(id.clone(), Duration::from_secs(30), false)]);
        assert!(od.is_idle(&id));
        od.set_wake_wait(Duration::from_millis(200));
        // Nobody starts the stream: the request waits its time and reports not on air.
        assert!(!od.ensure(&id).await);
        assert_eq!(wakes.recv().await, Some(Wake(id.clone())));
        // The entry counts as started now (the engine was asked), so a second request does
        // not ask again and does not wait.
        assert!(!od.is_idle(&id));
        assert!(od.ensure(&id).await);
        assert!(wakes.try_recv().is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn a_stream_stops_after_its_idle_timeout_unless_it_has_sessions() {
        let (od, sessions, _sup) = on_demand();
        let id = StreamId::new("tv");
        od.configure([(id.clone(), Duration::from_secs(30), true)]);
        assert!(od.sweep().is_empty());
        tokio::time::advance(Duration::from_secs(20)).await;
        assert!(od.sweep().is_empty(), "within the timeout");

        // A session keeps it up, and restarts the timer.
        let guard = open(&sessions, "tv");
        tokio::time::advance(Duration::from_secs(60)).await;
        assert!(od.sweep().is_empty(), "watched");
        drop(guard);
        tokio::time::advance(Duration::from_secs(29)).await;
        assert!(
            od.sweep().is_empty(),
            "the timer restarted when the viewer left"
        );
        tokio::time::advance(Duration::from_secs(2)).await;
        assert_eq!(od.sweep(), vec![id.clone()]);
        assert!(od.is_idle(&id));
        assert!(od.sweep().is_empty(), "reported once");

        // Sessions of other streams do not count.
        od.set_running(&id, true);
        let _other = open(&sessions, "other");
        tokio::time::advance(Duration::from_secs(31)).await;
        assert_eq!(od.sweep(), vec![id]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_hold_keeps_a_stream_watched_without_a_session() {
        let (od, sessions, _sup) = on_demand();
        let id = StreamId::new("tv");
        od.configure([(id.clone(), Duration::from_secs(30), true)]);
        let first = od.hold(&id);
        let second = od.hold(&id);
        tokio::time::advance(Duration::from_secs(60)).await;
        assert!(od.sweep().is_empty(), "held");
        assert!(sessions.list().is_empty(), "a hold is no viewer session");
        drop(first);
        tokio::time::advance(Duration::from_secs(60)).await;
        assert!(od.sweep().is_empty(), "still held once");
        drop(second);
        tokio::time::advance(Duration::from_secs(29)).await;
        assert!(
            od.sweep().is_empty(),
            "the timer starts when the last hold ends"
        );
        tokio::time::advance(Duration::from_secs(2)).await;
        assert_eq!(od.sweep(), vec![id]);
    }

    #[tokio::test(start_paused = true)]
    async fn configure_keeps_state_and_drops_removed_streams() {
        let (od, _, _sup) = on_demand();
        let a = StreamId::new("a");
        let b = StreamId::new("b");
        od.configure([
            (a.clone(), Duration::from_secs(5), false),
            (b.clone(), Duration::from_secs(5), true),
        ]);
        // A reload does not wake or stop anything.
        od.configure([
            (a.clone(), Duration::from_secs(9), true),
            (b.clone(), Duration::from_secs(9), false),
        ]);
        assert!(od.is_idle(&a), "state is kept");
        assert!(!od.is_idle(&b), "state is kept");
        od.configure([(a, Duration::from_secs(9), false)]);
        assert!(!od.is_on_demand(&b));
    }
}
