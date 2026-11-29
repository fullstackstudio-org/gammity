//! [`SourceRegistry`]: shared sources with refcount, linger and restart backoff (AD-3).
//!
//! Inputs subscribe with a [`SourceFactory`]. All subscriptions with the same [`SourceKey`]
//! share one entry: one source bus, one source task. The entry has a runner task that starts
//! the source, restarts it with exponential backoff when it fails or panics, and removes the
//! entry [`LINGER`] after the last subscription is dropped (so a quick resubscribe, as during
//! a stream restart, keeps the socket open).
//!
//! The registry map is behind a `std::sync::Mutex`, only touched on subscribe/unsubscribe and
//! by runners on linger expiry; never on the packet path.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::bus::{SOURCE_BUS_CAPACITY, SourceBusRx, SourceBusTx};
use crate::restart::{Backoff, Exit, RestartPolicy, STOP_TIMEOUT, classify};
use crate::source::{
    AirState, Demand, SourceCtx, SourceError, SourceFactory, SourceKey, SourceStatus,
};
use crate::stats::SourceStats;

/// Time a source keeps running after its last subscriber left.
pub const LINGER: Duration = Duration::from_secs(5);

/// Tunables of a [`SourceRegistry`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RegistryConfig {
    /// Keep-alive after the last unsubscribe.
    pub linger: Duration,
    /// Restart backoff for failed sources.
    pub restart: RestartPolicy,
    /// Capacity of each source bus, in chunks.
    pub bus_capacity: usize,
    /// Time a source task gets to stop after cancellation.
    pub stop_timeout: Duration,
}

impl Default for RegistryConfig {
    fn default() -> Self {
        Self {
            linger: LINGER,
            restart: RestartPolicy::default(),
            bus_capacity: SOURCE_BUS_CAPACITY,
            stop_timeout: STOP_TIMEOUT,
        }
    }
}

/// Errors from [`SourceRegistry::subscribe`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RegistryError {
    /// The registry was shut down.
    #[error("source registry is shut down")]
    ShutDown,
}

/// Shared, cloneable handle to the registry of running sources.
#[derive(Debug, Clone)]
pub struct SourceRegistry {
    inner: Arc<Inner>,
}

#[derive(Debug)]
struct Inner {
    config: RegistryConfig,
    tracker: TaskTracker,
    cancel: CancellationToken,
    entries: Mutex<HashMap<SourceKey, Entry>>,
    next_id: AtomicU64,
}

#[derive(Debug)]
struct Entry {
    id: u64,
    bus: SourceBusTx,
    status: watch::Receiver<SourceStatus>,
    stats: Arc<SourceStats>,
    air: AirState,
    subscribers: HashMap<u64, Demand>,
    refs: watch::Sender<usize>,
    demand: watch::Sender<Demand>,
    runner: Option<JoinHandle<()>>,
}

impl Entry {
    fn publish_refs(&self) {
        let n = self.subscribers.len();
        self.stats.subscribers.set(n as u64);
        self.refs.send_replace(n);
        let union = self
            .subscribers
            .values()
            .fold(None::<Demand>, |acc, d| match acc {
                None => Some(d.clone()),
                Some(a) => Some(a.union(d)),
            })
            .unwrap_or_default();
        self.demand.send_if_modified(|d| {
            if *d == union {
                false
            } else {
                *d = union;
                true
            }
        });
    }
}

impl Inner {
    fn entries(&self) -> MutexGuard<'_, HashMap<SourceKey, Entry>> {
        // The map stays consistent even if a holder panicked: every mutation is a single
        // insert/remove, so recovering from poisoning is safe.
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn next_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }
}

impl SourceRegistry {
    /// Creates a registry with default settings. All tasks are spawned on `tracker`.
    pub fn new(tracker: TaskTracker) -> Self {
        Self::with_config(tracker, RegistryConfig::default())
    }

    /// Creates a registry with explicit settings.
    pub fn with_config(tracker: TaskTracker, config: RegistryConfig) -> Self {
        Self {
            inner: Arc::new(Inner {
                config,
                tracker,
                cancel: CancellationToken::new(),
                entries: Mutex::new(HashMap::new()),
                next_id: AtomicU64::new(1),
            }),
        }
    }

    /// The task tracker all registry tasks run on.
    pub fn tracker(&self) -> &TaskTracker {
        &self.inner.tracker
    }

    /// Subscribes to the source described by `factory`, starting it if it is not running.
    ///
    /// When a source with the same key already runs, it is shared and `factory` is not used.
    /// Must be called from within a tokio runtime.
    pub fn subscribe(
        &self,
        factory: &Arc<dyn SourceFactory>,
        demand: Demand,
    ) -> Result<SourceSubscription, RegistryError> {
        if self.inner.cancel.is_cancelled() {
            return Err(RegistryError::ShutDown);
        }
        let key = factory.key();
        let sub_id = self.inner.next_id();
        let mut entries = self.inner.entries();
        let entry = entries
            .entry(key.clone())
            .or_insert_with(|| self.spawn_entry(key.clone(), Arc::clone(factory)));
        entry.subscribers.insert(sub_id, demand);
        entry.publish_refs();
        Ok(SourceSubscription {
            inner: Arc::clone(&self.inner),
            key,
            entry_id: entry.id,
            sub_id,
            rx: entry.bus.subscribe(),
            status: entry.status.clone(),
            stats: Arc::clone(&entry.stats),
            air: entry.air.clone(),
            on_air: false,
        })
    }

    /// True when a source with this key is registered (running or lingering).
    pub fn contains(&self, key: &SourceKey) -> bool {
        self.inner.entries().contains_key(key)
    }

    /// Number of registered sources.
    pub fn len(&self) -> usize {
        self.inner.entries().len()
    }

    /// True when no source is registered.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Stats of the source with this key, if registered.
    pub fn source_stats(&self, key: &SourceKey) -> Option<Arc<SourceStats>> {
        self.inner.entries().get(key).map(|e| Arc::clone(&e.stats))
    }

    /// Keys and stats of all registered sources (for the API).
    pub fn sources(&self) -> Vec<(SourceKey, Arc<SourceStats>, SourceStatus)> {
        self.inner
            .entries()
            .iter()
            .map(|(k, e)| (k.clone(), Arc::clone(&e.stats), e.status.borrow().clone()))
            .collect()
    }

    /// Stops every source and waits for their runners. Later subscribes fail.
    pub async fn shutdown(&self) {
        self.inner.cancel.cancel();
        let runners: Vec<JoinHandle<()>> = self
            .inner
            .entries()
            .drain()
            .filter_map(|(_, mut e)| e.runner.take())
            .collect();
        for runner in runners {
            let _ = runner.await;
        }
    }

    fn spawn_entry(&self, key: SourceKey, factory: Arc<dyn SourceFactory>) -> Entry {
        let id = self.inner.next_id();
        let bus = SourceBusTx::new(self.inner.config.bus_capacity);
        let (status_tx, status_rx) = watch::channel(SourceStatus::Idle);
        let (refs_tx, refs_rx) = watch::channel(0usize);
        let (demand_tx, demand_rx) = watch::channel(Demand::all());
        let stats = Arc::new(SourceStats::default());
        let air = AirState::default();
        let runner = Runner {
            inner: Arc::clone(&self.inner),
            key,
            id,
            factory,
            bus: bus.clone(),
            status: status_tx,
            demand: demand_rx,
            stats: Arc::clone(&stats),
            air: air.clone(),
            refs: refs_rx,
            cancel: self.inner.cancel.child_token(),
        };
        let handle = self.inner.tracker.spawn(runner.run());
        Entry {
            id,
            bus,
            status: status_rx,
            stats,
            air,
            subscribers: HashMap::new(),
            refs: refs_tx,
            demand: demand_tx,
            runner: Some(handle),
        }
    }
}

/// A live subscription to a shared source. Dropping it unsubscribes.
#[derive(Debug)]
pub struct SourceSubscription {
    inner: Arc<Inner>,
    key: SourceKey,
    entry_id: u64,
    sub_id: u64,
    rx: SourceBusRx,
    status: watch::Receiver<SourceStatus>,
    stats: Arc<SourceStats>,
    air: AirState,
    on_air: bool,
}

impl SourceSubscription {
    /// Marks this subscription as using the source (the stream has it on air or is switching to
    /// it) or not. While any subscription does, the source logs its connection trouble at
    /// normal levels; otherwise only at debug level. Dropping the subscription clears it.
    pub fn set_on_air(&mut self, on_air: bool) {
        if on_air == self.on_air {
            return;
        }
        self.on_air = on_air;
        if on_air {
            self.air.raise();
        } else {
            self.air.lower();
        }
    }

    /// Key of the subscribed source.
    pub fn key(&self) -> &SourceKey {
        &self.key
    }

    /// Receiver on the source bus.
    pub fn rx(&mut self) -> &mut SourceBusRx {
        &mut self.rx
    }

    /// Status of the source.
    pub fn status(&self) -> watch::Receiver<SourceStatus> {
        self.status.clone()
    }

    /// Stats of the source.
    pub fn stats(&self) -> &Arc<SourceStats> {
        &self.stats
    }

    /// Changes what this subscriber needs from the source.
    pub fn set_demand(&self, demand: Demand) {
        let mut entries = self.inner.entries();
        if let Some(entry) = entries.get_mut(&self.key).filter(|e| e.id == self.entry_id) {
            entry.subscribers.insert(self.sub_id, demand);
            entry.publish_refs();
        }
    }
}

impl Drop for SourceSubscription {
    fn drop(&mut self) {
        self.set_on_air(false);
        let mut entries = self.inner.entries();
        if let Some(entry) = entries.get_mut(&self.key).filter(|e| e.id == self.entry_id) {
            entry.subscribers.remove(&self.sub_id);
            entry.publish_refs();
        }
    }
}

/// One running source attempt.
struct Attempt {
    handle: JoinHandle<Result<(), SourceError>>,
    cancel: CancellationToken,
    started: Instant,
}

/// Background task of one registry entry.
struct Runner {
    inner: Arc<Inner>,
    key: SourceKey,
    id: u64,
    factory: Arc<dyn SourceFactory>,
    bus: SourceBusTx,
    status: watch::Sender<SourceStatus>,
    demand: watch::Receiver<Demand>,
    stats: Arc<SourceStats>,
    air: AirState,
    refs: watch::Receiver<usize>,
    cancel: CancellationToken,
}

impl Runner {
    async fn run(mut self) {
        let cfg = self.inner.config;
        let mut backoff = Backoff::new(cfg.restart);
        let mut attempt: Option<Attempt> = None;
        let mut restart_at: Option<Instant> = Some(Instant::now());
        let mut linger_until: Option<Instant> = None;

        loop {
            tokio::select! {
                biased;
                _ = self.cancel.cancelled() => break,
                result = async {
                    match attempt.as_mut() {
                        Some(a) => (&mut a.handle).await,
                        None => std::future::pending().await,
                    }
                }, if attempt.is_some() => {
                    let ran_for = attempt.take().map(|a| a.started.elapsed()).unwrap_or_default();
                    if self.cancel.is_cancelled() {
                        break;
                    }
                    let reason = match classify(result) {
                        Exit::Ok => "source ended".to_owned(),
                        Exit::Failed(e) => e,
                        Exit::Panicked(p) => format!("source panicked: {p}"),
                    };
                    self.stats.failures.inc();
                    let delay = backoff.next_delay(ran_for);
                    if self.air.is_on_air() {
                        tracing::warn!(source = %self.key, %reason, retry_in = ?delay, "source stopped, restarting");
                    } else {
                        tracing::debug!(source = %self.key, %reason, retry_in = ?delay, "source stopped, restarting");
                    }
                    self.status.send_replace(SourceStatus::Failed { reason });
                    restart_at = Some(Instant::now() + delay);
                }
                _ = sleep_until_opt(restart_at), if attempt.is_none() && restart_at.is_some() => {
                    restart_at = None;
                    attempt = Some(self.start_attempt());
                }
                changed = self.refs.changed() => {
                    if changed.is_err() {
                        // The entry was removed from the map (shutdown); stop.
                        break;
                    }
                    let n = *self.refs.borrow_and_update();
                    if n == 0 {
                        linger_until.get_or_insert_with(|| Instant::now() + cfg.linger);
                    } else {
                        linger_until = None;
                    }
                }
                _ = sleep_until_opt(linger_until), if linger_until.is_some() => {
                    linger_until = None;
                    if self.remove_if_unused() {
                        break;
                    }
                }
            }
        }

        if let Some(mut a) = attempt.take() {
            a.cancel.cancel();
            if tokio::time::timeout(cfg.stop_timeout, &mut a.handle)
                .await
                .is_err()
            {
                tracing::warn!(source = %self.key, "source did not stop in time, aborting");
                a.handle.abort();
                let _ = a.handle.await;
            }
        }
        self.status.send_replace(SourceStatus::Stopped);
        tracing::debug!(source = %self.key, "source stopped");
    }

    fn start_attempt(&self) -> Attempt {
        let cancel = self.cancel.child_token();
        let ctx = SourceCtx {
            key: self.key.clone(),
            bus: self.bus.clone(),
            status: self.status.clone(),
            demand: self.demand.clone(),
            cancel: cancel.clone(),
            stats: Arc::clone(&self.stats),
            air: self.air.clone(),
        };
        self.stats.starts.inc();
        self.status.send_replace(SourceStatus::Connecting);
        let factory = Arc::clone(&self.factory);
        let handle = self.inner.tracker.spawn(async move {
            let source = factory.create()?;
            source.run(ctx).await
        });
        Attempt {
            handle,
            cancel,
            started: Instant::now(),
        }
    }

    /// Removes this entry when it still has no subscribers. Returns true when removed.
    fn remove_if_unused(&self) -> bool {
        let mut entries = self.inner.entries();
        match entries.get(&self.key) {
            Some(e) if e.id == self.id && e.subscribers.is_empty() => {
                entries.remove(&self.key);
                true
            }
            Some(e) if e.id == self.id => false,
            // Not in the map any more (shut down or replaced): stop as well.
            _ => true,
        }
    }
}

async fn sleep_until_opt(deadline: Option<Instant>) {
    match deadline {
        Some(d) => tokio::time::sleep_until(d).await,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock::{self, MockSourceFactory};

    const WAIT: Duration = Duration::from_secs(120);

    #[tokio::test(start_paused = true)]
    async fn shares_by_key_and_lingers_after_last_unsubscribe() {
        let tracker = TaskTracker::new();
        let reg = SourceRegistry::new(tracker.clone());
        let source = MockSourceFactory::new("mock://linger");
        let factory = source.as_factory();

        let mut a = reg
            .subscribe(&factory, Demand::programs([1]))
            .expect("subscribe");
        let mut b = reg
            .subscribe(&factory, Demand::programs([2]))
            .expect("subscribe");
        assert!(mock::wait_until(WAIT, || source.is_running()).await);
        assert_eq!(source.starts(), 1);
        assert_eq!(a.stats().subscribers.get(), 2);

        // Both subscribers see the same chunks.
        source.feed(mock::chunk(0x100, 0, 7));
        assert_eq!(a.rx().recv().await.map(|c| c.packet_count()), Ok(7));
        assert_eq!(b.rx().recv().await.map(|c| c.packet_count()), Ok(7));

        drop(a);
        drop(b);
        // Within the linger time the source keeps running and is reused.
        tokio::time::sleep(Duration::from_secs(4)).await;
        assert!(source.is_running());
        let c = reg.subscribe(&factory, Demand::all()).expect("subscribe");
        tokio::time::sleep(Duration::from_secs(10)).await;
        assert!(source.is_running());
        assert_eq!(
            source.starts(),
            1,
            "resubscribe within linger reuses the source"
        );

        // After the last unsubscribe plus 5 s it stops and the entry is gone.
        let dropped_at = Instant::now();
        drop(c);
        assert!(mock::wait_until(WAIT, || !source.is_running()).await);
        let stopped_after = dropped_at.elapsed();
        assert!(
            stopped_after >= LINGER && stopped_after < LINGER + Duration::from_millis(50),
            "stopped after {stopped_after:?}"
        );
        assert!(reg.is_empty());
        assert!(mock::wait_until(WAIT, || tracker.is_empty()).await);

        // A new subscribe starts a fresh source.
        let _d = reg.subscribe(&factory, Demand::all()).expect("subscribe");
        assert!(mock::wait_until(WAIT, || source.is_running()).await);
        assert_eq!(source.starts(), 2);
        reg.shutdown().await;
        assert!(!source.is_running());
        assert!(tracker.is_empty());
        assert_eq!(
            reg.subscribe(&factory, Demand::all()).err(),
            Some(RegistryError::ShutDown)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn restarts_failed_source_with_exponential_backoff() {
        let tracker = TaskTracker::new();
        let reg = SourceRegistry::new(tracker.clone());
        let source = MockSourceFactory::new("mock://backoff");
        source.set_fail_on_start(true);
        let sub = reg
            .subscribe(&source.as_factory(), Demand::all())
            .expect("subscribe");

        // Starts are expected at 0, 1, 3, 7, 15, 31, 61 and 91 s; skip ahead in one go.
        tokio::time::sleep(Duration::from_secs(91)).await;
        assert!(mock::wait_until(WAIT, || source.starts() >= 8).await);
        let gaps: Vec<u128> = source
            .start_times()
            .windows(2)
            .map(|w| (w[1] - w[0]).as_millis())
            .collect();
        assert_eq!(
            gaps.get(..7),
            Some(&[1000, 2000, 4000, 8000, 16000, 30000, 30000][..])
        );
        assert!(matches!(
            *sub.status().borrow(),
            SourceStatus::Failed { .. } | SourceStatus::Connecting
        ));
        assert!(sub.stats().failures.get() >= 7);

        // Recovery: the next attempt succeeds and runs.
        source.set_fail_on_start(false);
        assert!(mock::wait_until(WAIT, || source.is_running()).await);
        assert_eq!(*sub.status().borrow(), SourceStatus::Running);

        // After a healthy run longer than `reset_after`, a failure restarts after 1 s again.
        tokio::time::sleep(Duration::from_secs(40)).await;
        let before = source.starts();
        let failed_at = Instant::now();
        source.fail();
        assert!(mock::wait_until(WAIT, || source.starts() == before + 1).await);
        let restarted_at = source.start_times().last().copied().expect("started");
        assert_eq!((restarted_at - failed_at).as_millis(), 1000);
        drop(sub);
        reg.shutdown().await;
        assert!(tracker.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn demand_is_the_union_of_subscribers() {
        let reg = SourceRegistry::new(TaskTracker::new());
        let source = MockSourceFactory::new("mock://demand");
        let f = source.as_factory();
        let a = reg.subscribe(&f, Demand::programs([1])).expect("subscribe");
        let b = reg.subscribe(&f, Demand::programs([3])).expect("subscribe");
        let demand = reg
            .inner
            .entries()
            .get(&f.key())
            .map(|e| e.demand.subscribe())
            .expect("entry");
        assert_eq!(*demand.borrow(), Demand::programs([1, 3]));
        b.set_demand(Demand::programs([4]));
        assert_eq!(*demand.borrow(), Demand::programs([1, 4]));
        drop(b);
        assert_eq!(*demand.borrow(), Demand::programs([1]));
        drop(a);
        reg.shutdown().await;
    }
}
