//! The notify class of hooks (AD-H17, AD-H20 of the hooks plan, rounds 2 and 3): events that
//! happened, handed off without blocking, kept in the endpoint's spool ([`super::spool`]),
//! delivered in ordered batches with [`super::CallOpts::notify`] and retried until
//! acknowledged.
//!
//! Per notify endpoint there is one delivery: a bounded hand-off queue (filled by
//! [`NotifySender::try_send`], which never waits), a writer that appends the queue to the spool
//! (assigning `seq`, syncing once a second, applying the bounds) and a sender that sends one
//! batch at a time (`batch_max` events or `batch_ms`, at most 1 MiB) and advances the position
//! after a `2xx`. Every batch carries the spool's `epoch` next to its events: `seq` counts
//! within it, so a receiver dedupes by (`epoch`, `seq`). The deliveries follow the config: an
//! endpoint that leaves the config or changes type stops and its spool is removed; one that is
//! disabled stops and keeps its spool (delivery goes on, with the same `seq`, once it is
//! enabled again); one that stays keeps its delivery, position and counters (changed limits
//! apply to the next batch).
//!
//! Nothing here knows what the events are; the producers (`session.events`, and in round 3
//! `record.done` and `config.changed`) build them.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};
use std::time::Duration;

use gammity_config::ConfigStore;
use gammity_config::model::{Config, HookEndpoint, WebhookEvent};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::{Notify, mpsc, watch};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::spool::{Bounds, Drops, Spool};
use super::{CallOpts, HookAnswer, HookSet, now_ms};
use crate::ApiState;
use crate::monitoring::AlertEvent;

/// Events the hand-off queue of one endpoint holds before [`NotifySender::try_send`] drops.
pub const QUEUE_CAPACITY: usize = 8192;
/// Most bytes of events in one batch (a single larger event travels alone).
pub const MAX_BATCH_BYTES: usize = 1024 * 1024;
/// Most events the writer appends in one go.
const APPEND_CHUNK: usize = 1024;

/// The pauses of a delivery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Timing {
    /// First pause after a failed batch; doubles per failure.
    pub retry_base: Duration,
    /// Longest pause.
    pub retry_max: Duration,
    /// How often the spool is synced and the age bound applied.
    pub tick: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            retry_base: Duration::from_secs(1),
            retry_max: Duration::from_secs(60),
            tick: Duration::from_secs(1),
        }
    }
}

/// The delivery settings of a notify endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Params {
    batch_max: usize,
    batch_wait: Duration,
    bounds: Bounds,
}

impl Params {
    /// The settings of a notify endpoint with these keys.
    fn new(batch_max: u32, batch_ms: u32, spool_mb: u32, max_age_s: u32) -> Self {
        Self {
            batch_max: usize::try_from(batch_max.max(1)).unwrap_or(1),
            batch_wait: Duration::from_millis(u64::from(batch_ms.max(1))),
            bounds: Bounds {
                max_bytes: u64::from(spool_mb.max(1)) * 1024 * 1024,
                max_age_ms: u64::from(max_age_s.max(1)) * 1000,
            },
        }
    }

    /// The settings of `def`, if it is a notify endpoint.
    fn of(def: &HookEndpoint) -> Option<Self> {
        match def {
            HookEndpoint::SessionEvents(e) => {
                Some(Self::new(e.batch_max, e.batch_ms, e.spool_mb, e.max_age_s))
            }
            HookEndpoint::RecordDone(e) => {
                Some(Self::new(e.batch_max, e.batch_ms, e.spool_mb, e.max_age_s))
            }
            HookEndpoint::ConfigChanged(e) => {
                Some(Self::new(e.batch_max, e.batch_ms, e.spool_mb, e.max_age_s))
            }
            HookEndpoint::InputResolve(_)
            | HookEndpoint::ConfigValidate(_)
            | HookEndpoint::EpgFetch(_)
            | HookEndpoint::OutputResolve(_)
            | HookEndpoint::SourceDiscover(_)
            | HookEndpoint::InputSelect(_)
            | HookEndpoint::PlayRedirect(_)
            | HookEndpoint::StreamMetadata(_)
            | HookEndpoint::Scte35Decide(_)
            | HookEndpoint::AlertEnrich(_) => None,
        }
    }
}

/// Whether `def` is an endpoint of the notify class.
#[must_use]
pub fn is_notify(def: &HookEndpoint) -> bool {
    Params::of(def).is_some()
}

/// The spool directory of notify endpoint `id`.
#[must_use]
pub fn spool_dir(data_dir: &Path, id: &str) -> PathBuf {
    data_dir.join("hooks").join(id)
}

/// Events dropped, by reason.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Dropped {
    /// The hand-off queue was full (the producer outran the disk).
    pub queue_full: u64,
    /// The oldest events, to stay within `spool_mb`.
    pub spool_full: u64,
    /// Older than `max_age_s`.
    pub expired: u64,
    /// The receiver refused the batch (a `4xx` other than `408` and `429`).
    pub refused: u64,
    /// Lost to a failing disk.
    pub disk_error: u64,
}

/// The queue of a notify endpoint for `GET /hooks`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct QueueSnapshot {
    /// Events not delivered yet (hand-off queue and spool).
    pub queued: u64,
    /// Bytes in the spool.
    pub spooled_bytes: u64,
    /// Age of the oldest event not delivered, in seconds.
    pub oldest_s: Option<u64>,
    /// Events the receiver acknowledged.
    pub delivered: u64,
    pub dropped: Dropped,
    /// The last `seq` assigned.
    pub last_seq: u64,
    /// Why the spool is not on disk or the disk failed (the hook then queues in memory only,
    /// or drops), if so.
    pub degraded: Option<String>,
}

/// The counters of a delivery, readable without touching the spool.
#[derive(Debug, Default)]
struct Counters {
    delivered: AtomicU64,
    queue_full: AtomicU64,
    spool_full: AtomicU64,
    expired: AtomicU64,
    refused: AtomicU64,
    disk_error: AtomicU64,
    last_seq: AtomicU64,
    pending: AtomicU64,
    spooled_bytes: AtomicU64,
    /// Unix ms of the oldest event not done; 0: none.
    oldest_t: AtomicU64,
    degraded: Mutex<Option<String>>,
    /// Reads of the spool by the sender (tests).
    #[cfg(test)]
    reads: AtomicU64,
}

impl Counters {
    fn add_drops(&self, drops: Drops) {
        self.spool_full
            .fetch_add(drops.spool_full, Ordering::Relaxed);
        self.expired.fetch_add(drops.expired, Ordering::Relaxed);
        self.disk_error
            .fetch_add(drops.disk_error, Ordering::Relaxed);
    }

    /// Copies the state of the spool.
    fn mirror(&self, spool: &Spool) {
        // Release: whoever sees this `last_seq` also sees the drops counted before it.
        self.last_seq.store(spool.last_seq(), Ordering::Release);
        self.pending.store(spool.pending(), Ordering::Relaxed);
        self.spooled_bytes.store(spool.bytes(), Ordering::Relaxed);
        self.oldest_t
            .store(spool.oldest_t().unwrap_or(0), Ordering::Relaxed);
        let degraded = spool.degraded().map(str::to_owned);
        let mut slot = self.degraded.lock().unwrap_or_else(PoisonError::into_inner);
        if *slot != degraded {
            *slot = degraded;
        }
    }

    fn dropped(&self) -> Dropped {
        Dropped {
            queue_full: self.queue_full.load(Ordering::Relaxed),
            spool_full: self.spool_full.load(Ordering::Relaxed),
            expired: self.expired.load(Ordering::Relaxed),
            refused: self.refused.load(Ordering::Relaxed),
            disk_error: self.disk_error.load(Ordering::Relaxed),
        }
    }
}

/// The delivery of one notify endpoint.
struct Delivery {
    id: String,
    kind: &'static str,
    tx: mpsc::Sender<Value>,
    params: Mutex<Params>,
    counters: Counters,
    /// Ends the delivery's task.
    cancel: CancellationToken,
    /// Remove the spool when the task ends (the endpoint left the config).
    remove: AtomicBool,
    /// `true` once the task ended (and removed the spool if it had to).
    finished: watch::Receiver<bool>,
}

impl std::fmt::Debug for Delivery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Delivery")
            .field("id", &self.id)
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

impl Delivery {
    fn params(&self) -> Params {
        *self.params.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Stops the delivery; `remove`: its spool goes too.
    fn retire(&self, remove: bool) {
        if remove {
            self.remove.store(true, Ordering::Relaxed);
        }
        self.cancel.cancel();
    }

    fn snapshot(&self) -> QueueSnapshot {
        let c = &self.counters;
        let in_queue = (self.tx.max_capacity() - self.tx.capacity()) as u64;
        let oldest = c.oldest_t.load(Ordering::Relaxed);
        QueueSnapshot {
            queued: c.pending.load(Ordering::Relaxed) + in_queue,
            spooled_bytes: c.spooled_bytes.load(Ordering::Relaxed),
            oldest_s: (oldest > 0).then(|| now_ms().saturating_sub(oldest) / 1000),
            delivered: c.delivered.load(Ordering::Relaxed),
            dropped: c.dropped(),
            last_seq: c.last_seq.load(Ordering::Acquire),
            degraded: c
                .degraded
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone(),
        }
    }
}

/// Hands events to one notify endpoint. Cheap to clone. A sender stays valid while its
/// endpoint stays in the config (also across config changes that leave it a notify endpoint
/// of the same type); once the endpoint leaves, it drops everything: ask
/// [`NotifyRegistry::sender`] again after a config change.
#[derive(Debug, Clone, Default)]
pub struct NotifySender {
    delivery: Option<Arc<Delivery>>,
}

impl NotifySender {
    /// Queues `event` (a JSON object; the engine adds `seq`). Never waits: when the hand-off
    /// queue is full the event is dropped and counted (`dropped.queue_full`). Returns whether
    /// the event was queued.
    pub fn try_send(&self, event: Value) -> bool {
        let Some(delivery) = &self.delivery else {
            return false;
        };
        match delivery.tx.try_send(event) {
            Ok(()) => true,
            Err(TrySendError::Full(_)) => {
                delivery.counters.queue_full.fetch_add(1, Ordering::Relaxed);
                false
            }
            Err(TrySendError::Closed(_)) => false,
        }
    }

    /// Resolves once the delivery has ended (tests).
    #[cfg(test)]
    pub(crate) async fn finished(&self) {
        if let Some(delivery) = &self.delivery {
            let mut rx = delivery.finished.clone();
            let _ = rx.wait_for(|done| *done).await;
        }
    }

    /// Whether the endpoint has a running delivery.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.delivery
            .as_ref()
            .is_some_and(|d| !d.cancel.is_cancelled())
    }
}

/// What the registry needs once started.
struct Ctx {
    store: ConfigStore,
    hooks: Arc<HookSet>,
    cancel: CancellationToken,
    timing: Timing,
    runtime: tokio::runtime::Handle,
}

#[derive(Default)]
struct RegState {
    /// The config the deliveries were last checked against.
    config: Weak<Config>,
    /// Set once the start-up sweep of old spools is done.
    ready: bool,
    /// The notify endpoints of the config at start, whose spools the sweep keeps: their
    /// deliveries start at once, so the status shows their queues from the start. Any other
    /// endpoint waits for the sweep, which could remove a spool it creates meanwhile.
    startup: Vec<String>,
    deliveries: HashMap<String, Arc<Delivery>>,
    /// Deliveries that are stopping: a new delivery of the same id waits for them.
    retiring: HashMap<String, watch::Receiver<bool>>,
}

/// The notify deliveries of the running config, one per enabled notify endpoint.
#[derive(Default)]
pub struct NotifyRegistry {
    ctx: OnceLock<Ctx>,
    state: Mutex<RegState>,
}

impl std::fmt::Debug for NotifyRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        f.debug_struct("NotifyRegistry")
            .field("deliveries", &state.deliveries.keys().collect::<Vec<_>>())
            .finish()
    }
}

impl NotifyRegistry {
    /// Starts the deliveries of the running config and follows its changes until `cancel`.
    /// Called once by [`super::start_background`]; a second call does nothing.
    pub fn start(self: &Arc<Self>, state: &ApiState, cancel: CancellationToken) {
        self.start_with(
            state.config().clone(),
            Arc::clone(&state.inner.hooks),
            cancel,
            Timing::default(),
        );
    }

    pub(crate) fn start_with(
        self: &Arc<Self>,
        store: ConfigStore,
        hooks: Arc<HookSet>,
        cancel: CancellationToken,
        timing: Timing,
    ) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            tracing::warn!(target: "gammity_api::hooks", "notify hooks not started: no runtime");
            return;
        };
        let ctx = Ctx {
            store,
            hooks,
            cancel,
            timing,
            runtime: runtime.clone(),
        };
        let startup = notify_ids(&ctx.store.config());
        if self.ctx.set(ctx).is_err() {
            return;
        }
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .startup = startup;
        let registry = Arc::clone(self);
        runtime.spawn(async move { registry.follow().await });
    }

    /// Sweeps spools of endpoints that left while gammity was stopped (a disabled endpoint
    /// keeps its spool), then keeps the deliveries in line with the config.
    async fn follow(self: Arc<Self>) {
        let Some(ctx) = self.ctx.get() else {
            return;
        };
        let mut events = ctx.store.subscribe();
        let config = ctx.store.config();
        let base = gammity_config::history::data_dir(&config, ctx.store.path()).join("hooks");
        let keep = self
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .startup
            .clone();
        // The deliveries of those endpoints start now, before the sweep.
        self.sync(&config);
        let _ = tokio::task::spawn_blocking(move || sweep(&base, &keep)).await;
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .ready = true;
        loop {
            self.sync(&ctx.store.config());
            tokio::select! {
                () = ctx.cancel.cancelled() => break,
                event = events.recv() => {
                    if let Err(tokio::sync::broadcast::error::RecvError::Closed) = event {
                        break;
                    }
                }
            }
        }
        // The deliveries end with the same token, keeping their spools.
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        for (_, delivery) in state.deliveries.drain() {
            delivery.retire(false);
        }
    }

    /// Brings the deliveries in line with `config`.
    pub(crate) fn sync(&self, config: &Arc<Config>) {
        let Some(ctx) = self.ctx.get() else {
            return;
        };
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let current = Arc::downgrade(config);
        if (state.ready && Weak::ptr_eq(&state.config, &current)) || ctx.cancel.is_cancelled() {
            return;
        }
        // Before the sweep only the endpoints it keeps get a delivery, and the config is not
        // marked as done: the first sync after the sweep brings in the rest.
        let ready = state.ready;
        if ready {
            state.config = current;
        }
        let startup = std::mem::take(&mut state.startup);
        state.retiring.retain(|_, done| !*done.borrow());
        let data_dir = gammity_config::history::data_dir(config, ctx.store.path());
        let mut next = HashMap::new();
        for def in config
            .hooks
            .endpoints
            .iter()
            .filter(|d| d.enabled() && (ready || startup.iter().any(|k| k == d.id())))
        {
            let Some(params) = Params::of(def) else {
                continue;
            };
            let id = def.id();
            match state.deliveries.remove(id) {
                Some(delivery) if delivery.kind == def.kind() => {
                    *delivery
                        .params
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner) = params;
                    next.insert(id.to_owned(), delivery);
                }
                old => {
                    if let Some(old) = old {
                        old.retire(true);
                        state.retiring.insert(id.to_owned(), old.finished.clone());
                    }
                    let before = state.retiring.remove(id);
                    let delivery =
                        spawn_delivery(ctx, def, params, Some(spool_dir(&data_dir, id)), before);
                    next.insert(id.to_owned(), delivery);
                }
            }
        }
        state.startup = startup;
        let gone = std::mem::replace(&mut state.deliveries, next);
        for (id, delivery) in gone {
            // A disabled endpoint keeps its spool: undelivered events and `seq` survive until
            // it is enabled again. Only an endpoint that left the config loses it.
            let kept = config
                .hooks
                .endpoints
                .iter()
                .any(|d| d.id() == id && d.kind() == delivery.kind && is_notify(d));
            delivery.retire(!kept);
            state.retiring.insert(id, delivery.finished.clone());
        }
    }

    /// The sender of notify endpoint `id`; an inert one (it drops everything) when `id` is not
    /// an enabled notify endpoint of the running config.
    #[must_use]
    pub fn sender(&self, id: &str) -> NotifySender {
        if let Some(ctx) = self.ctx.get() {
            self.sync(&ctx.store.config());
        }
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        NotifySender {
            delivery: state.deliveries.get(id).cloned(),
        }
    }

    /// The queue of notify endpoint `id`, if it has a delivery.
    #[must_use]
    pub fn snapshot(&self, id: &str) -> Option<QueueSnapshot> {
        if let Some(ctx) = self.ctx.get() {
            self.sync(&ctx.store.config());
        }
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.deliveries.get(id).map(|d| d.snapshot())
    }

    /// Resolves once the delivery that was retired for `id` has ended (tests).
    #[cfg(test)]
    pub(crate) async fn retired(&self, id: &str) {
        let rx = self
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retiring
            .get(id)
            .cloned();
        if let Some(mut rx) = rx {
            let _ = rx.wait_for(|done| *done).await;
        }
    }

    /// Whether the start-up sweep is done (tests).
    #[cfg(test)]
    pub(crate) fn is_ready(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .ready
    }
}

/// Removes the spool directories below `base` that belong to no notify endpoint of the config.
/// The ids of the notify endpoints of `config`, enabled or not.
fn notify_ids(config: &Config) -> Vec<String> {
    config
        .hooks
        .endpoints
        .iter()
        .filter(|d| is_notify(d))
        .map(|d| d.id().to_owned())
        .collect()
}

fn sweep(base: &Path, keep: &[String]) {
    let Ok(entries) = std::fs::read_dir(base) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if keep.iter().any(|k| k == name) || !path.is_dir() || !Spool::is_spool_dir(&path) {
            continue;
        }
        match Spool::remove(&path) {
            Ok(()) => {
                tracing::info!(target: "gammity_api::hooks", hook = name, "removed the spool of a hook that is no longer in the config");
            }
            Err(e) => {
                tracing::warn!(target: "gammity_api::hooks", hook = name, "could not remove an old hook spool: {e}");
            }
        }
    }
}

fn spawn_delivery(
    ctx: &Ctx,
    def: &HookEndpoint,
    params: Params,
    dir: Option<PathBuf>,
    before: Option<watch::Receiver<bool>>,
) -> Arc<Delivery> {
    let (tx, rx) = mpsc::channel(QUEUE_CAPACITY);
    let (finished_tx, finished) = watch::channel(false);
    let delivery = Arc::new(Delivery {
        id: def.id().to_owned(),
        kind: def.kind(),
        tx,
        params: Mutex::new(params),
        counters: Counters::default(),
        cancel: ctx.cancel.child_token(),
        remove: AtomicBool::new(false),
        finished,
    });
    let task = Task {
        delivery: Arc::clone(&delivery),
        store: ctx.store.clone(),
        hooks: Arc::clone(&ctx.hooks),
        timing: ctx.timing,
        new_data: Notify::new(),
    };
    ctx.runtime.spawn(async move {
        task.run(rx, dir, before).await;
        let _ = finished_tx.send(true);
    });
    delivery
}

/// The spool of a delivery, used on the blocking pool.
type Shared = Arc<Mutex<Spool>>;

/// Runs `f` on the spool on the blocking pool, then mirrors the spool into the counters.
async fn on_spool<R: Send + 'static>(
    spool: &Shared,
    delivery: &Arc<Delivery>,
    f: impl FnOnce(&mut Spool) -> R + Send + 'static,
) -> Option<R> {
    let spool = Arc::clone(spool);
    let delivery = Arc::clone(delivery);
    tokio::task::spawn_blocking(move || {
        let mut spool = spool.lock().unwrap_or_else(PoisonError::into_inner);
        let out = f(&mut spool);
        delivery.counters.mirror(&spool);
        out
    })
    .await
    .ok()
}

/// The task of one delivery.
struct Task {
    delivery: Arc<Delivery>,
    store: ConfigStore,
    hooks: Arc<HookSet>,
    timing: Timing,
    /// The writer appended something.
    new_data: Notify,
}

impl Task {
    async fn run(
        self,
        rx: mpsc::Receiver<Value>,
        dir: Option<PathBuf>,
        before: Option<watch::Receiver<bool>>,
    ) {
        let cancel = self.delivery.cancel.clone();
        // A delivery of the same id that is stopping removes its spool first.
        if let Some(mut before) = before {
            tokio::select! {
                () = cancel.cancelled() => {}
                _ = before.wait_for(|done| *done) => {}
            }
        }
        if !cancel.is_cancelled() {
            let open_dir = dir.clone();
            let opened = tokio::task::spawn_blocking(move || Spool::open(open_dir.as_deref()))
                .await
                .unwrap_or_else(|_| Spool::memory(Some("the spool could not be opened".into())));
            if let Some(why) = opened.degraded() {
                tracing::warn!(target: "gammity_api::hooks", hook = self.delivery.id, "hook spool degraded: {why}");
            }
            self.delivery.counters.mirror(&opened);
            let spool: Shared = Arc::new(Mutex::new(opened));
            tokio::join!(self.writer(rx, &spool), self.sender(&spool));
        }
        if self.delivery.remove.load(Ordering::Relaxed)
            && let Some(dir) = dir
        {
            let id = self.delivery.id.clone();
            let _ = tokio::task::spawn_blocking(move || {
                if let Err(e) = Spool::remove(&dir) {
                    tracing::warn!(target: "gammity_api::hooks", hook = id, "could not remove the hook spool: {e}");
                }
            })
            .await;
        }
    }

    /// Appends the hand-off queue to the spool; once a second syncs it, applies the age bound
    /// and raises `hook_queue_dropping` once per episode. At the end (not when the spool is
    /// removed) the queue is appended one last time and synced.
    async fn writer(&self, mut rx: mpsc::Receiver<Value>, spool: &Shared) {
        let d = &self.delivery;
        let mut buf: Vec<Value> = Vec::with_capacity(APPEND_CHUNK);
        let mut tick = tokio::time::interval(self.timing.tick);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut episode = DropEpisode::default();
        loop {
            tokio::select! {
                biased;
                () = d.cancel.cancelled() => break,
                n = rx.recv_many(&mut buf, APPEND_CHUNK) => {
                    if n == 0 {
                        break;
                    }
                    self.append(spool, std::mem::replace(&mut buf, Vec::with_capacity(APPEND_CHUNK))).await;
                }
                _ = tick.tick() => {
                    let bounds = d.params().bounds;
                    let counted = Arc::clone(d);
                    let _ = on_spool(spool, d, move |s| {
                        if let Err(e) = s.sync() {
                            tracing::debug!(target: "gammity_api::hooks", "spool sync failed: {e}");
                        }
                        counted.counters.add_drops(s.expire(now_ms(), bounds.max_age_ms));
                    }).await;
                    episode.check(d, &self.hooks, rx.is_empty());
                }
            }
        }
        rx.close();
        if d.remove.load(Ordering::Relaxed) {
            return;
        }
        while let Ok(event) = rx.try_recv() {
            buf.push(event);
        }
        if !buf.is_empty() {
            self.append(spool, buf).await;
        }
        let _ = on_spool(spool, d, |s| s.sync()).await;
    }

    async fn append(&self, spool: &Shared, events: Vec<Value>) {
        let d = &self.delivery;
        let bounds = d.params().bounds;
        // The drops are counted under the spool lock, before the spool is mirrored: a snapshot
        // that shows the new `last_seq` also shows what the append dropped.
        let counted = Arc::clone(d);
        let _ = on_spool(spool, d, move |s| {
            counted
                .counters
                .add_drops(s.append(events, now_ms(), bounds));
        })
        .await;
        self.new_data.notify_one();
    }

    /// Sends batches, one at a time, in `seq` order.
    async fn sender(&self, spool: &Shared) {
        let d = &self.delivery;
        let Some(epoch) = on_spool(spool, d, |s| s.epoch().to_owned()).await else {
            return;
        };
        let mut pause = self.timing.retry_base;
        let mut retry = false;
        let mut refused_logged = false;
        loop {
            if !retry && !self.wait_for_batch().await {
                return;
            }
            let params = d.params();
            let Some(read) = on_spool(spool, d, move |s| {
                s.read(
                    params.batch_max,
                    MAX_BATCH_BYTES,
                    now_ms(),
                    params.bounds.max_age_ms,
                )
            })
            .await
            else {
                return;
            };
            d.counters.add_drops(read.drops);
            #[cfg(test)]
            d.counters.reads.fetch_add(1, Ordering::Relaxed);
            if read.stalled {
                // Events wait but cannot be handed out (the disk does not sync): pause like
                // after a failed batch instead of reading again at once.
                tokio::select! {
                    () = d.cancel.cancelled() => return,
                    () = tokio::time::sleep(pause) => {}
                }
                pause = (pause * 2).min(self.timing.retry_max);
                retry = true;
                continue;
            }
            let Some(batch) = read.batch else {
                retry = false;
                continue;
            };
            let count = batch.events.len() as u64;
            let last = batch.last;
            let body = json!({ "epoch": epoch, "events": batch.events });
            let caller = self.hooks.get(&self.store.config(), &d.id);
            let result = match caller {
                Some(caller) => tokio::select! {
                    biased;
                    // The batch in flight is sent again after a restart.
                    () = d.cancel.cancelled() => return,
                    r = caller.call(&body, CallOpts::notify()) => Some(r),
                },
                None => None,
            };
            drop(body);
            match result {
                Some(Ok(HookAnswer::Refused { status, .. })) => {
                    if !refused_logged {
                        refused_logged = true;
                        tracing::warn!(target: "gammity_api::hooks", hook = d.id, status, events = count, "the receiver refused a batch; its events are dropped");
                    }
                    let done = self.ack(spool, last).await;
                    d.counters.refused.fetch_add(done, Ordering::Relaxed);
                    pause = self.timing.retry_base;
                    retry = false;
                }
                Some(Ok(_)) => {
                    refused_logged = false;
                    // Counted once the position moved, so `queued` and `delivered` agree. Events
                    // of the batch that a bound dropped while it was in flight are counted as
                    // dropped already, not again as delivered.
                    let done = self.ack(spool, last).await;
                    d.counters.delivered.fetch_add(done, Ordering::Relaxed);
                    pause = self.timing.retry_base;
                    retry = false;
                }
                // The caller logs and counts the failure; the batch is read again (the
                // bounds may have dropped part of it meanwhile).
                Some(Err(_)) | None => {
                    tokio::select! {
                        () = d.cancel.cancelled() => return,
                        () = tokio::time::sleep(pause) => {}
                    }
                    pause = (pause * 2).min(self.timing.retry_max);
                    retry = true;
                }
            }
        }
    }

    /// Marks everything up to `last` done; returns how many events that moved the position
    /// by (fewer than the batch when a bound dropped part of it meanwhile).
    async fn ack(&self, spool: &Shared, last: u64) -> u64 {
        let id = self.delivery.id.clone();
        on_spool(spool, &self.delivery, move |s| {
            let before = s.done();
            if let Err(e) = s.ack(last) {
                tracing::warn!(target: "gammity_api::hooks", hook = id, "writing the hook spool position failed: {e}");
            }
            s.done().saturating_sub(before)
        })
        .await
        .unwrap_or(0)
    }

    /// Waits until a batch is due: `batch_max` events are waiting, or the first waiting event
    /// has waited `batch_ms`. `false`: the delivery ends.
    async fn wait_for_batch(&self) -> bool {
        let d = &self.delivery;
        let mut since: Option<Instant> = None;
        loop {
            let notified = self.new_data.notified();
            let pending = d.counters.pending.load(Ordering::Relaxed);
            let params = d.params();
            if pending == 0 {
                since = None;
                tokio::select! {
                    () = d.cancel.cancelled() => return false,
                    () = notified => {}
                }
                continue;
            }
            let start = *since.get_or_insert_with(Instant::now);
            if pending >= params.batch_max as u64 || start.elapsed() >= params.batch_wait {
                return true;
            }
            tokio::select! {
                () = d.cancel.cancelled() => return false,
                () = notified => {}
                () = tokio::time::sleep_until(start + params.batch_wait) => {}
            }
        }
    }
}

/// The "dropping" episode of a delivery: `hook_queue_dropping` and a warning when drops start,
/// a note when the queue is empty again without new drops.
#[derive(Debug, Default)]
struct DropEpisode {
    seen: Dropped,
    active: bool,
}

impl DropEpisode {
    fn check(&mut self, d: &Delivery, hooks: &HookSet, queue_empty: bool) {
        let now = d.counters.dropped();
        let new = Dropped {
            queue_full: now.queue_full - self.seen.queue_full,
            spool_full: now.spool_full - self.seen.spool_full,
            expired: now.expired - self.seen.expired,
            refused: 0,
            disk_error: now.disk_error - self.seen.disk_error,
        };
        self.seen = now;
        let any = new.queue_full + new.spool_full + new.expired + new.disk_error > 0;
        if any && !self.active {
            self.active = true;
            let mut why = Vec::new();
            for (n, what) in [
                (new.spool_full, "the spool is full"),
                (new.expired, "older than max_age_s"),
                (new.queue_full, "the hand-off queue is full"),
                (new.disk_error, "the disk failed"),
            ] {
                if n > 0 {
                    why.push(format!("{n} dropped: {what}"));
                }
            }
            let reason = why.join("; ");
            tracing::warn!(target: "gammity_api::hooks", hook = d.id, "hook queue is dropping events: {reason}");
            let mut event = AlertEvent::new(WebhookEvent::HookQueueDropping, "");
            event.input = Some(d.id.clone());
            event.reason = Some(reason);
            hooks.alerts.publish(event);
        } else if !any
            && self.active
            && queue_empty
            && d.counters.pending.load(Ordering::Relaxed) == 0
        {
            self.active = false;
            tracing::info!(target: "gammity_api::hooks", hook = d.id, "hook queue caught up, no more drops");
        }
    }
}

#[cfg(test)]
#[path = "notify_tests.rs"]
mod notify_tests;
