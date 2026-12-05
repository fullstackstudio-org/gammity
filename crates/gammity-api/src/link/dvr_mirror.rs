//! The subscriber's side of archive replication over the link (AD-53): for every stream with
//! `dvr.sync.mode: "mirror"` (task 15L.9), a [`MirrorWorker`] keeps a byte-identical copy of
//! the upstream's archive in the local DVR, from which catch-up is then served like from a
//! recorded archive (encryption, thumbnails and the programme list included); for every
//! stream with `dvr.sync.mode: "repair"` (task 15L.10), a [`RepairWorker`] fills the holes of
//! the archive the stream records itself from the upstream's archive.
//!
//! - [`LinkExtentSource`]: the [`ExtentSource`] of one upstream, over the signed
//!   `/link/v1/streams/{id}/dvr/extents...` routes of [`super::serve_extents`].
//! - [`LinkProviders`]: the upstreams of a stream as the catch-up relay ranks them
//!   ([`super::dvr_proxy::DvrProxy`]): `sync.from: "input"` takes the stream's `gammity`
//!   inputs (the provider each pulls from now first), a list names upstreams. One whose
//!   descriptor offers catch-up but not the raw archive (`dvr.mirror: false`) makes the state
//!   `not_shared`; the mirror never relays instead.
//! - [`DvrMirrors`]: starts and stops the workers (mirrors and repairs) as the effective
//!   config changes (every second), applies `settings.dvr.sync_mbps` to the shared
//!   [`Throttle`] (mirrors and repairs share the cap and the two transfers per upstream),
//!   keeps their status for `GET /streams/{id}/dvr` and the metrics, and sends the event
//!   `dvr_sync_lag` when a copy falls more than 60 s behind (at most once a minute per
//!   stream). A repair opens the archive beside the recorder ([`DvrManager::open_importer`]).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use axum::body::Bytes;
use gammity_config::ConfigStore;
use gammity_config::model::{Config, StreamDvr};
use gammity_core::{RuntimeRegistry, StreamEvent, StreamEventKind, StreamId};
use gammity_dvr::sync::protocol::{ExtentList, MAX_READ, extent_path};
use gammity_dvr::sync::{
    ExtentFile, ExtentSource, Importer, MirrorOptions, MirrorState, MirrorStatus, MirrorWorker,
    MirrorWriter, ProviderSource, Providers, RemoteExtent, RepairOptions, RepairState,
    RepairStatus, RepairWorker, SourceError, Throttle,
};
use gammity_dvr::{DvrError, DvrHandle, DvrManager, RetentionConfig, SystemClock};
use tokio_util::sync::CancellationToken;

use super::client::UpstreamApi;
use super::dvr_proxy::DvrProxy;
use super::state::{LinkState, classify};
use crate::peer::auth::now_ms;
use crate::peer::client::FetchError;

/// A copy further behind than this sends `dvr_sync_lag`.
pub const LAG_EVENT_MS: i64 = 60_000;

/// The extents of one upstream's archive of one stream, over the link.
pub struct LinkExtentSource {
    upstream: String,
    /// The stream's id at the upstream.
    at: String,
    api: Arc<dyn UpstreamApi>,
}

impl std::fmt::Debug for LinkExtentSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LinkExtentSource")
            .field("upstream", &self.upstream)
            .field("at", &self.at)
            .finish_non_exhaustive()
    }
}

impl LinkExtentSource {
    /// The archive of stream `at` at `upstream`, through `api`.
    #[must_use]
    pub fn new(upstream: &str, at: &str, api: Arc<dyn UpstreamApi>) -> Self {
        Self {
            upstream: upstream.to_owned(),
            at: at.to_owned(),
            api,
        }
    }
}

/// The source error of a failed request (never a key: [`classify`] is for people).
fn source_error(e: &FetchError) -> SourceError {
    match (e, e.signed_status()) {
        (FetchError::Busy, _) => SourceError::Busy,
        (_, Some(403)) => SourceError::NotShared,
        (_, Some(404)) => SourceError::NotFound,
        (_, Some(code)) => SourceError::Unavailable(format!("answered HTTP {code}")),
        _ => SourceError::Unavailable(classify(e).1),
    }
}

/// The source error of a signed status that is not a success.
fn status_error(status: u16) -> SourceError {
    match status {
        403 => SourceError::NotShared,
        404 => SourceError::NotFound,
        429 | 503 => SourceError::Busy,
        s => SourceError::Unavailable(format!("answered HTTP {s}")),
    }
}

#[async_trait]
impl ExtentSource for LinkExtentSource {
    fn id(&self) -> &str {
        &self.upstream
    }

    async fn list(
        &self,
        from_ms: Option<i64>,
        to_ms: Option<i64>,
    ) -> Result<Vec<RemoteExtent>, SourceError> {
        // A truncated answer holds the newest extents of the window: older ones are asked
        // for page by page (`to` = the start of the oldest one so far), at most
        // `MAX_PAGES` pages.
        const MAX_PAGES: usize = 16;
        let mut out: Vec<RemoteExtent> = Vec::new();
        let mut to = to_ms;
        for _ in 0..MAX_PAGES {
            let (status, body) = self
                .api
                .dvr_extents(
                    &self.at,
                    from_ms.map(|m| m.div_euclid(1000)),
                    to.map(|m| (m + 999).div_euclid(1000)),
                )
                .await
                .map_err(|e| source_error(&e))?;
            if status != 200 {
                return Err(status_error(status));
            }
            let page = serde_json::from_slice::<ExtentList>(&body)
                .map_err(|e| SourceError::Unavailable(format!("invalid extent list: {e}")))?;
            let oldest = out.first().map(|e| e.start_ms);
            let mut older: Vec<RemoteExtent> = page
                .extents
                .into_iter()
                .filter(|e| oldest.is_none_or(|o| e.start_ms < o))
                .collect();
            let next_to = older.first().map(|e| e.start_ms);
            let more = page.truncated && !older.is_empty();
            older.append(&mut out);
            out = older;
            if !more {
                break;
            }
            to = next_to;
        }
        Ok(out)
    }

    async fn read(
        &self,
        name: i64,
        file: ExtentFile,
        offset: u64,
        len: u64,
    ) -> Result<Bytes, SourceError> {
        self.ranged(name, file, offset, len, false).await
    }

    async fn wait_index(&self, name: i64, offset: u64) -> Result<Bytes, SourceError> {
        self.ranged(name, ExtentFile::Index, offset, MAX_READ, true)
            .await
    }
}

impl LinkExtentSource {
    async fn ranged(
        &self,
        name: i64,
        file: ExtentFile,
        offset: u64,
        len: u64,
        wait: bool,
    ) -> Result<Bytes, SourceError> {
        if len == 0 {
            return Ok(Bytes::new());
        }
        let end = offset.saturating_add(len.min(MAX_READ)) - 1;
        let (status, body) = self
            .api
            .dvr_extent_range(&self.at, &extent_path(name, file), offset, end, wait)
            .await
            .map_err(|e| source_error(&e))?;
        match status {
            200 | 206 => {
                if (body.len() as u64) > end - offset + 1 {
                    return Err(SourceError::Unavailable(
                        "the upstream answered more than asked".to_owned(),
                    ));
                }
                Ok(body)
            }
            416 => Ok(Bytes::new()),
            s => Err(status_error(s)),
        }
    }
}

/// The upstreams one mirrored stream copies from, ranked like the catch-up relay ranks them.
#[derive(Debug)]
pub struct LinkProviders {
    stream: String,
    state: LinkState,
    store: ConfigStore,
    proxy: Arc<DvrProxy>,
}

impl ProviderSource for LinkProviders {
    fn providers(&self) -> Providers {
        let config = self.store.effective();
        let mut out = Providers::default();
        let mut candidates = self.proxy.candidates(&config, &self.stream);
        if let Some(cluster) = self.state.cluster() {
            // Nodes of the cluster first, the one whose archive holds most of the retention
            // window leading (task 15.10); a node that does not answer is not asked.
            let to = now_ms();
            let from = config
                .stream(&self.stream)
                .and_then(|s| s.dvr.as_ref())
                .and_then(|d| d.retention_h)
                .map_or(0, |h| to.saturating_sub(u64::from(h) * 3_600_000));
            // The ranking leaves out nodes with `storage_sync: false`: say so in the status
            // (`not_shared`) instead of "no upstream offers this archive".
            let asked = candidates.clone();
            candidates = cluster.order_dvr_sources(&self.stream, candidates, from, to);
            if asked.iter().any(|(id, _)| {
                !candidates.iter().any(|(c, _)| c == id)
                    && config.cluster.as_ref().is_some_and(|c| {
                        c.id != *id && c.node(id).is_some() && !c.syncs_storage(id)
                    })
            }) {
                out.not_shared = true;
            }
        }
        for (upstream, at) in candidates {
            let Some(up) = self.state.upstream(&upstream) else {
                continue;
            };
            if let Some(d) = up.descriptor(&at) {
                match d.dvr.as_ref() {
                    // No archive there (or not visible to us).
                    None => continue,
                    Some(block) if !block.mirror => {
                        out.not_shared = true;
                        continue;
                    }
                    Some(_) => {}
                }
            }
            let Some(api) = up.api() else { continue };
            out.sources
                .push(Arc::new(LinkExtentSource::new(&upstream, &at, api)) as Arc<dyn ExtentSource>);
        }
        out
    }
}

/// The retention of a stream's archive.
fn retention_of(dvr: &StreamDvr) -> RetentionConfig {
    RetentionConfig {
        retention_ms: dvr.retention_h.map(|h| i64::from(h) * 3_600_000),
        max_size_bytes: dvr.max_size_gb.map(|gb| u64::from(gb) << 30),
    }
}

/// The status of a running worker.
#[derive(Clone)]
enum Status {
    Mirror(Arc<Mutex<MirrorStatus>>),
    Repair(Arc<Mutex<RepairStatus>>),
}

impl Status {
    fn mirror(&self) -> Option<MirrorStatus> {
        match self {
            Self::Mirror(s) => Some(s.lock().unwrap_or_else(PoisonError::into_inner).clone()),
            Self::Repair(_) => None,
        }
    }

    fn repair(&self) -> Option<RepairStatus> {
        match self {
            Self::Repair(s) => Some(s.lock().unwrap_or_else(PoisonError::into_inner).clone()),
            Self::Mirror(_) => None,
        }
    }
}

/// One running worker (a mirror or a repair).
struct Running {
    cancel: CancellationToken,
    status: Status,
    /// The worker task is done (its archive is released).
    done: Arc<std::sync::atomic::AtomicBool>,
    /// When `dvr_sync_lag` was sent last, while the copy is behind.
    lag_since: Option<Instant>,
}

#[derive(Default)]
struct Inner {
    running: Mutex<HashMap<String, Running>>,
}

/// The mirrors of this server; see the module docs. Cheap to clone.
#[derive(Clone)]
pub struct DvrMirrors {
    state: LinkState,
    store: ConfigStore,
    proxy: Arc<DvrProxy>,
    throttle: Arc<Throttle>,
    inner: Arc<Inner>,
}

impl std::fmt::Debug for DvrMirrors {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DvrMirrors").finish_non_exhaustive()
    }
}

impl DvrMirrors {
    /// The mirrors over the upstreams of `state`, ranked by `proxy`, for the effective config
    /// of `store`.
    #[must_use]
    pub fn new(state: LinkState, store: ConfigStore, proxy: Arc<DvrProxy>) -> Self {
        Self {
            state,
            store,
            proxy,
            throttle: Arc::new(Throttle::default()),
            inner: Arc::new(Inner::default()),
        }
    }

    fn running(&self) -> std::sync::MutexGuard<'_, HashMap<String, Running>> {
        self.inner
            .running
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// The status of the mirror of `stream`, while it runs.
    #[must_use]
    pub fn status(&self, stream: &str) -> Option<MirrorStatus> {
        self.running().get(stream).and_then(|r| r.status.mirror())
    }

    /// The status of the repair of `stream`, while it runs.
    #[must_use]
    pub fn repair_status(&self, stream: &str) -> Option<RepairStatus> {
        self.running().get(stream).and_then(|r| r.status.repair())
    }

    /// The status of every running mirror, by stream.
    #[must_use]
    pub fn all(&self) -> Vec<(String, MirrorStatus)> {
        let mut v: Vec<_> = self
            .running()
            .iter()
            .filter_map(|(id, r)| r.status.mirror().map(|s| (id.clone(), s)))
            .collect();
        v.sort_by(|a, b| a.0.cmp(&b.0));
        v
    }

    /// The status of every running repair, by stream.
    #[must_use]
    pub fn repairs(&self) -> Vec<(String, RepairStatus)> {
        let mut v: Vec<_> = self
            .running()
            .iter()
            .filter_map(|(id, r)| r.status.repair().map(|s| (id.clone(), s)))
            .collect();
        v.sort_by(|a, b| a.0.cmp(&b.0));
        v
    }

    /// Follows the effective config until `cancel`: one worker per mirrored stream, writing
    /// through the manager of `dvr` once it is ready; lag events go to `runtime`.
    pub fn spawn(&self, dvr: DvrHandle, runtime: RuntimeRegistry, cancel: CancellationToken) {
        let this = self.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(1));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    () = cancel.cancelled() => break,
                    _ = tick.tick() => {}
                }
                let config = this.store.effective();
                this.reconcile(&config, &dvr, &cancel);
                this.lag_events(&runtime);
            }
            // Kept in the table so [`DvrMirrors::wait_stopped`] can wait for them.
            for r in this.running().values() {
                r.cancel.cancel();
            }
        });
    }

    /// Waits (at most `timeout`) until every mirror stopped and sealed its tail, after the
    /// cancel token of [`DvrMirrors::spawn`] fired: call it before the DVR manager shuts down.
    pub async fn wait_stopped(&self, timeout: Duration) {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let busy = self
                .running()
                .values()
                .any(|r| !r.done.load(std::sync::atomic::Ordering::Acquire));
            if !busy || tokio::time::Instant::now() >= deadline {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Starts the mirrors and repairs `config` asks for and stops the others.
    fn reconcile(&self, config: &Arc<Config>, dvr: &DvrHandle, cancel: &CancellationToken) {
        self.throttle.set_mbps(config.settings.dvr.sync_mbps);
        let wanted: HashMap<&str, &StreamDvr> = config
            .streams
            .iter()
            .filter(|s| s.enabled)
            .filter_map(|s| {
                s.dvr
                    .as_ref()
                    .filter(|d| d.enabled && (d.mirrors() || d.repairs()))
                    .map(|d| (s.id.as_str(), d))
            })
            .collect();
        let mut running = self.running();
        running.retain(|id, r| {
            // A worker of the other kind (the mode changed) is stopped and started again.
            let same_kind = wanted.get(id.as_str()).is_some_and(|d| {
                matches!(
                    (&r.status, d.mirrors()),
                    (Status::Mirror(_), true) | (Status::Repair(_), false)
                )
            });
            let done = r.done.load(std::sync::atomic::Ordering::Acquire);
            if !same_kind || done {
                r.cancel.cancel();
            }
            // After a switch between mirror and repair the old worker stays in the table until
            // it is done, so the other kind never starts beside it on the same archive.
            let switching = !same_kind && wanted.contains_key(id.as_str());
            if same_kind { !done } else { switching && !done }
        });
        let Some(manager) = dvr.get() else {
            return;
        };
        for (id, d) in wanted {
            if running.contains_key(id) {
                continue;
            }
            let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let token = cancel.child_token();
            let providers = Arc::new(LinkProviders {
                stream: id.to_owned(),
                state: self.state.clone(),
                store: self.store.clone(),
                proxy: Arc::clone(&self.proxy),
            });
            let throttle = Arc::clone(&self.throttle);
            let manager = Arc::clone(&manager);
            let retention = retention_of(d);
            let (task_id, task_done, task_token) =
                (id.to_owned(), Arc::clone(&done), token.clone());
            let status = if d.mirrors() {
                let status = Arc::new(Mutex::new(MirrorStatus::default()));
                let s = Arc::clone(&status);
                tokio::spawn(async move {
                    run_one(
                        &manager, &task_id, retention, providers, throttle, &s, task_token,
                    )
                    .await;
                    task_done.store(true, std::sync::atomic::Ordering::Release);
                });
                Status::Mirror(status)
            } else {
                let status = Arc::new(Mutex::new(RepairStatus::default()));
                let s = Arc::clone(&status);
                tokio::spawn(async move {
                    run_repair(
                        &manager, &task_id, retention, providers, throttle, &s, task_token,
                    )
                    .await;
                    task_done.store(true, std::sync::atomic::Ordering::Release);
                });
                Status::Repair(status)
            };
            running.insert(
                id.to_owned(),
                Running {
                    cancel: token,
                    status,
                    done,
                    lag_since: None,
                },
            );
        }
    }

    /// Sends `dvr_sync_lag` for copies more than [`LAG_EVENT_MS`] behind.
    fn lag_events(&self, runtime: &RuntimeRegistry) {
        let mut running = self.running();
        for (id, r) in running.iter_mut() {
            let Some(s) = r.status.mirror() else {
                continue;
            };
            let behind = matches!(s.state, MirrorState::Syncing | MirrorState::Live)
                && s.lag_ms.is_some_and(|l| l > LAG_EVENT_MS);
            if !behind {
                r.lag_since = None;
                continue;
            }
            if r.lag_since
                .is_some_and(|t| t.elapsed() < Duration::from_secs(60))
            {
                continue;
            }
            r.lag_since = Some(Instant::now());
            let lag_s = s.lag_ms.unwrap_or(0) / 1000;
            tracing::warn!(stream = %id, lag_s, "the DVR mirror is behind its upstream");
            runtime.events().send(StreamEvent {
                stream: StreamId::new(id),
                kind: StreamEventKind::DvrSyncLag,
                input: s.provider,
                from: None,
                reason: format!("{lag_s} s behind the upstream"),
                at_ms: now_ms(),
                switch: None,
            });
        }
    }
}

/// Opens the archive of `id` for the mirror and runs the worker until `cancel`. An archive
/// a recorder (or a mirror that is still closing) holds is retried every second.
async fn run_one(
    manager: &Arc<gammity_dvr::DvrManager>,
    id: &str,
    retention: RetentionConfig,
    providers: Arc<LinkProviders>,
    throttle: Arc<Throttle>,
    status: &Arc<Mutex<MirrorStatus>>,
    cancel: CancellationToken,
) {
    let archive = loop {
        match manager.open_mirror_async(id, retention).await {
            Ok(a) => break a,
            Err(DvrError::AlreadyRecording(_)) => {}
            Err(DvrError::ShuttingDown) => return,
            Err(e) => {
                let mut s = status.lock().unwrap_or_else(PoisonError::into_inner);
                s.state = MirrorState::Error;
                s.last_error = Some(format!("the archive cannot be opened: {e}"));
            }
        }
        tokio::select! {
            () = cancel.cancelled() => return,
            () = tokio::time::sleep(Duration::from_secs(1)) => {}
        }
    };
    let writer = match tokio::task::spawn_blocking(move || MirrorWriter::new(archive)).await {
        Ok(Ok(w)) => w,
        Ok(Err(e)) => {
            let mut s = status.lock().unwrap_or_else(PoisonError::into_inner);
            s.state = MirrorState::Error;
            s.last_error = Some(format!("the archive cannot be written: {e}"));
            return;
        }
        Err(_) => return,
    };
    tracing::info!(stream = id, "DVR mirror started");
    MirrorWorker::new(
        writer,
        providers,
        throttle,
        Arc::clone(status),
        Arc::new(SystemClock),
        MirrorOptions::default(),
    )
    .run(cancel)
    .await;
    tracing::info!(stream = id, "DVR mirror stopped");
}

/// Opens the archive of `id` beside its recorder and runs the repair until `cancel`.
async fn run_repair(
    manager: &Arc<DvrManager>,
    id: &str,
    retention: RetentionConfig,
    providers: Arc<LinkProviders>,
    throttle: Arc<Throttle>,
    status: &Arc<Mutex<RepairStatus>>,
    cancel: CancellationToken,
) {
    let archive = loop {
        match manager.open_importer_async(id, retention).await {
            Ok(a) => break a,
            Err(DvrError::ShuttingDown) => return,
            Err(e) => {
                let mut s = status.lock().unwrap_or_else(PoisonError::into_inner);
                s.state = RepairState::Error;
                s.last_error = Some(format!("the archive cannot be opened: {e}"));
            }
        }
        tokio::select! {
            () = cancel.cancelled() => return,
            () = tokio::time::sleep(Duration::from_secs(5)) => {}
        }
    };
    let importer = match tokio::task::spawn_blocking(move || Importer::new(archive)).await {
        Ok(Ok(i)) => i,
        Ok(Err(e)) => {
            let mut s = status.lock().unwrap_or_else(PoisonError::into_inner);
            s.state = RepairState::Error;
            s.last_error = Some(format!("the archive cannot be written: {e}"));
            return;
        }
        Err(_) => return,
    };
    tracing::info!(stream = id, "DVR repair started");
    RepairWorker::new(
        importer,
        providers,
        throttle,
        Arc::clone(status),
        Arc::new(SystemClock),
        RepairOptions::default(),
    )
    .run(cancel)
    .await;
    tracing::info!(stream = id, "DVR repair stopped");
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn statuses_map_onto_source_errors() {
        assert_eq!(status_error(403), SourceError::NotShared);
        assert_eq!(status_error(404), SourceError::NotFound);
        assert_eq!(status_error(503), SourceError::Busy);
        assert!(matches!(status_error(500), SourceError::Unavailable(_)));
        assert_eq!(source_error(&FetchError::Busy), SourceError::Busy);
        assert_eq!(
            source_error(&FetchError::Unreachable("HTTP 403".into())),
            SourceError::NotShared
        );
        assert_eq!(
            source_error(&FetchError::Unreachable("HTTP 404".into())),
            SourceError::NotFound
        );
    }
}
