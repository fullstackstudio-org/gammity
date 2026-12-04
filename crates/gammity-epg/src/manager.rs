//! [`EpgManager`]: keeps the sources of the config loaded and fresh.
//!
//! [`EpgManager::apply`] reconciles the running source tasks with a config. Every XMLTV
//! source gets one task that loads it, waits `refresh_s` (or a manual refresh, or a change in
//! what the streams need) and loads it again. A config reload touches only the sources whose
//! own settings (or the global `id_map`) changed; the others keep their task and their data.
//! A change in which channels streams or exports use is passed to the running task, which
//! then reloads that one source.
//!
//! Sources of type `eit` get an [`crate::eit_source`] task that reads the EIT of a stream's
//! input, when the manager was given the engine's [`EitInputs`]; without them (tests) their
//! status says that EIT extraction is not available.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gammity_config::Config;
use gammity_config::model::{EpgSource, EpgSourceType};
use reqwest::Url;
use tokio::sync::{Notify, watch};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::assemble::CollectSpec;
use crate::demand::{Demand, demands};
use crate::eit_source::{self, EitInputs, EitSourceTask, EitTarget};
use crate::export::ExportManager;
use crate::hook_source::{self, EpgHookAnswer, EpgHooks, HookParseOptions, HookParsed};
use crate::idmap::{IdTable, SourceIdMap};
use crate::remote::RemoteFetchers;
use crate::source::{self, LoadSpec, Loaded, Location, Remote, Validators};
use crate::store::{EpgStore, SourceData, SourceInfo};
use crate::xmltv::Limits;

/// First wait after a failed refresh; doubles per failure up to `refresh_s`.
const RETRY_BASE_S: u64 = 30;

/// The source settings a task runs with; a task restarts when this changes.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SourceSpec {
    source: EpgSource,
    global_id_map: IdTable,
}

#[derive(Debug)]
struct TaskHandle {
    spec: SourceSpec,
    cancel: CancellationToken,
    wake: Arc<Notify>,
    demand: watch::Sender<Arc<Demand>>,
}

#[derive(Debug)]
struct Inner {
    store: EpgStore,
    tracker: TaskTracker,
    cancel: CancellationToken,
    limits: Limits,
    eit: Option<EitInputs>,
    exports: ExportManager,
    tasks: Mutex<HashMap<String, TaskHandle>>,
    /// The hooks that fetch the sources with `link` set.
    fetchers: Mutex<Option<Arc<dyn RemoteFetchers>>>,
    /// The hooks that deliver the guides of sources of type `hook`.
    hooks: Mutex<Option<Arc<dyn EpgHooks>>>,
}

/// Keeps the XMLTV sources of the config loaded. Cheap to clone; clones share the tasks.
#[derive(Debug, Clone)]
pub struct EpgManager {
    inner: Arc<Inner>,
}

impl EpgManager {
    /// Creates a manager that fills `store`. Source tasks run on `tracker` and end when
    /// `cancel` is cancelled.
    #[must_use]
    pub fn new(store: EpgStore, tracker: TaskTracker, cancel: CancellationToken) -> Self {
        Self::with_limits(store, tracker, cancel, Limits::default())
    }

    /// Like [`EpgManager::new`] with other parser limits (tests).
    #[must_use]
    pub fn with_limits(
        store: EpgStore,
        tracker: TaskTracker,
        cancel: CancellationToken,
        limits: Limits,
    ) -> Self {
        let exports = ExportManager::new(store.clone(), tracker.clone(), cancel.child_token());
        Self {
            inner: Arc::new(Inner {
                store,
                tracker,
                cancel,
                limits,
                eit: None,
                exports,
                tasks: Mutex::new(HashMap::new()),
                fetchers: Mutex::new(None),
                hooks: Mutex::new(None),
            }),
        }
    }

    /// Like [`EpgManager::new`], with what sources of type `eit` need to read streams.
    #[must_use]
    pub fn with_eit(
        store: EpgStore,
        tracker: TaskTracker,
        cancel: CancellationToken,
        eit: EitInputs,
    ) -> Self {
        let exports = ExportManager::new(store.clone(), tracker.clone(), cancel.child_token());
        Self {
            inner: Arc::new(Inner {
                store,
                tracker,
                cancel,
                limits: Limits::default(),
                eit: Some(eit),
                exports,
                tasks: Mutex::new(HashMap::new()),
                fetchers: Mutex::new(None),
                hooks: Mutex::new(None),
            }),
        }
    }

    /// Sets the hooks that fetch the sources with `link` set (the guide of a gammity
    /// upstream). Call it before the first [`EpgManager::apply`]; sources already started
    /// keep what they had.
    pub fn set_fetchers(&self, fetchers: Arc<dyn RemoteFetchers>) {
        *self
            .inner
            .fetchers
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(fetchers);
    }

    /// Sets the hooks that deliver the guides of sources of type `hook` (`epg.fetch`). Call
    /// it before the first [`EpgManager::apply`]; sources already started keep what they had.
    pub fn set_hooks(&self, hooks: Arc<dyn EpgHooks>) {
        *self
            .inner
            .hooks
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(hooks);
    }

    /// The store the sources fill.
    #[must_use]
    pub fn store(&self) -> &EpgStore {
        &self.inner.store
    }

    /// The XMLTV exports of the config.
    #[must_use]
    pub fn exports(&self) -> &ExportManager {
        &self.inner.exports
    }

    /// Brings the running source tasks and the exports in line with `config`. Must be called
    /// inside the runtime. Sources that are unchanged are left alone; exports follow their
    /// new settings without restarting.
    pub fn apply(&self, config: &Config) {
        self.apply_excluding(config, &HashSet::new());
    }

    /// Like [`EpgManager::apply`], with the streams in `hidden` left out of the channel lists
    /// of the XMLTV exports: the internal parts of streams that are transcoded inline (AD-75)
    /// share the guide of their stream and are no channels of their own.
    pub fn apply_excluding(&self, config: &Config, hidden: &HashSet<String>) {
        self.apply_sources(config);
        self.inner.exports.apply_excluding(config, hidden);
    }

    fn apply_sources(&self, config: &Config) {
        let inner = &self.inner;
        let demand = demands(config);
        let mut tasks = inner.tasks.lock().unwrap_or_else(PoisonError::into_inner);

        let wanted: Vec<&str> = config.epg.sources.iter().map(|s| s.id.as_str()).collect();
        let gone: Vec<String> = tasks
            .keys()
            .filter(|id| !wanted.contains(&id.as_str()))
            .cloned()
            .collect();
        for id in gone {
            if let Some(task) = tasks.remove(&id) {
                task.cancel.cancel();
            }
        }
        for known in inner.store.sources() {
            if !wanted.contains(&known.info.id.as_str()) {
                inner.store.remove_source(&known.info.id);
            }
        }

        for source in &config.epg.sources {
            let spec = SourceSpec {
                source: source.clone(),
                global_id_map: config.epg.id_map.clone(),
            };
            let demand = Arc::new(demand.get(&source.id).cloned().unwrap_or_default());
            match tasks.get(&source.id) {
                Some(task) if task.spec == spec => {
                    // Only the demand can have changed: the task reloads when it did.
                    task.demand.send_if_modified(|current| {
                        if *current == demand {
                            false
                        } else {
                            *current = demand;
                            true
                        }
                    });
                    continue;
                }
                Some(task) => {
                    tracing::info!(source = %source.id, "EPG source changed in the config, reloading it");
                    task.cancel.cancel();
                }
                None => {}
            }
            tasks.remove(&source.id);
            if let Some(handle) = self.start_source(spec, demand) {
                tasks.insert(source.id.clone(), handle);
            }
        }
    }

    /// Registers the source in the store and starts its task, when it has a loader.
    fn start_source(&self, spec: SourceSpec, demand: Arc<Demand>) -> Option<TaskHandle> {
        match spec.source.kind {
            EpgSourceType::Eit => return self.start_eit_source(spec, demand),
            EpgSourceType::Hook => return self.start_hook_source(spec, demand),
            EpgSourceType::Xmltv => {}
        }
        let inner = &self.inner;
        let source = &spec.source;
        let location = match &source.link {
            Some(upstream) => self.remote_location(source, upstream),
            None => xmltv_location(source),
        };
        inner.store.register(SourceInfo {
            id: source.id.clone(),
            kind: source.kind,
            location: location.as_ref().map(Location::display).unwrap_or_default(),
            refresh_s: source.refresh_s,
        });
        let Some(location) = location else {
            inner.store.fail(
                &source.id,
                if source.link.is_some() {
                    "this process cannot fetch the guide of a gammity upstream".to_owned()
                } else {
                    "the source has neither a usable url nor a path".to_owned()
                },
                unix_now(),
            );
            return None;
        };
        let cancel = inner.cancel.child_token();
        let wake = Arc::new(Notify::new());
        let (demand_tx, demand_rx) = watch::channel(demand);
        let load = LoadSpec {
            location,
            timezone: source.timezone.clone(),
            timeout: Duration::from_secs(u64::from(source.timeout_s)),
            id_map: SourceIdMap {
                source: source.id_map.clone(),
                global: spec.global_id_map.clone(),
            },
            limits: inner.limits,
        };
        let task = SourceTask {
            id: source.id.clone(),
            refresh: Duration::from_secs(u64::from(source.refresh_s)),
            load,
            store: inner.store.clone(),
            cancel: cancel.clone(),
            wake: Arc::clone(&wake),
            demand: demand_rx,
        };
        inner.tracker.spawn(task.run());
        Some(TaskHandle {
            spec,
            cancel,
            wake,
            demand: demand_tx,
        })
    }

    /// The location of a source that the application fetches (`link` set): `None` when no
    /// hook serves it. What is shown is the source's `url` (no credentials, no query).
    fn remote_location(&self, source: &EpgSource, upstream: &str) -> Option<Location> {
        let fetchers = self
            .inner
            .fetchers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()?;
        let fetch = fetchers.fetcher(upstream)?;
        let display = source
            .url
            .as_deref()
            .and_then(|u| Url::parse(u).ok())
            .map_or_else(
                || format!("link:{upstream}"),
                |u| Location::Url(u).display(),
            );
        Some(Location::Remote(Remote { display, fetch }))
    }

    /// Registers a `hook` source and starts its task.
    fn start_hook_source(&self, spec: SourceSpec, demand: Arc<Demand>) -> Option<TaskHandle> {
        let inner = &self.inner;
        let source = &spec.source;
        inner.store.register(SourceInfo {
            id: source.id.clone(),
            kind: source.kind,
            location: source
                .hook
                .as_deref()
                .map(|h| format!("hook:{h}"))
                .unwrap_or_default(),
            refresh_s: source.refresh_s,
        });
        let hooks = inner
            .hooks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let problem = match (&source.hook, &hooks) {
            (None, _) => Some("the source names no hook"),
            (_, None) => Some("this process cannot ask hooks for a guide"),
            _ => None,
        };
        if let Some(problem) = problem {
            inner.store.fail(&source.id, problem.to_owned(), unix_now());
            return None;
        }
        let (Some(hook), Some(hooks)) = (source.hook.clone(), hooks) else {
            return None;
        };
        let cancel = inner.cancel.child_token();
        let wake = Arc::new(Notify::new());
        let (demand_tx, demand_rx) = watch::channel(demand);
        let task = HookSourceTask {
            id: source.id.clone(),
            hook,
            hooks,
            params: source.params.clone(),
            refresh: Duration::from_secs(u64::from(source.refresh_s)),
            id_map: SourceIdMap {
                source: source.id_map.clone(),
                global: spec.global_id_map.clone(),
            },
            limits: inner.limits,
            store: inner.store.clone(),
            cancel: cancel.clone(),
            wake: Arc::clone(&wake),
            demand: demand_rx,
        };
        inner.tracker.spawn(task.run());
        Some(TaskHandle {
            spec,
            cancel,
            wake,
            demand: demand_tx,
        })
    }

    /// Registers an `eit` source and starts its collection task.
    fn start_eit_source(&self, spec: SourceSpec, demand: Arc<Demand>) -> Option<TaskHandle> {
        let inner = &self.inner;
        let source = &spec.source;
        let target = match (&source.stream, &source.adapter) {
            (Some(stream), _) => Some(EitTarget::Stream {
                stream: stream.clone(),
                input: source.input.clone(),
            }),
            (None, Some(adapter)) => Some(EitTarget::Adapter {
                adapter: adapter.clone(),
            }),
            (None, None) => None,
        };
        inner.store.register(SourceInfo {
            id: source.id.clone(),
            kind: source.kind,
            location: target.as_ref().map(EitTarget::display).unwrap_or_default(),
            refresh_s: u32::try_from(eit_source::PUBLISH_INTERVAL.as_secs()).unwrap_or(10),
        });
        let problem = match (&inner.eit, &target) {
            (None, _) => Some("EIT extraction is not available in this process"),
            (_, None) => Some("the source names no stream or adapter"),
            _ => None,
        };
        if let Some(problem) = problem {
            inner.store.fail(&source.id, problem.to_owned(), unix_now());
            return None;
        }
        let (Some(inputs), Some(target)) = (inner.eit.clone(), target) else {
            return None;
        };
        let cancel = inner.cancel.child_token();
        let wake = Arc::new(Notify::new());
        // The demand does not matter to an EIT source: it keeps every service it collects.
        let (demand_tx, _) = watch::channel(demand);
        let task = EitSourceTask {
            id: source.id.clone(),
            target,
            spec: CollectSpec::from_source(source, &spec.global_id_map),
            store: inner.store.clone(),
            inputs,
            cancel: cancel.clone(),
            wake: Arc::clone(&wake),
        };
        inner.tracker.spawn(task.run());
        Some(TaskHandle {
            spec,
            cancel,
            wake,
            demand: demand_tx,
        })
    }

    /// Asks a source to refresh now (an `eit` source publishes what it collected). False when
    /// there is no such source or it has no loader.
    #[must_use]
    pub fn refresh(&self, id: &str) -> bool {
        let tasks = self
            .inner
            .tasks
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match tasks.get(id) {
            Some(task) => {
                task.wake.notify_one();
                true
            }
            None => false,
        }
    }

    /// Stops every source task. In-progress parses abort at their next check.
    pub fn shutdown(&self) {
        self.inner.exports.shutdown();
        self.inner.cancel.cancel();
        self.inner
            .tasks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }
}

/// The location of an XMLTV source, or `None` when its settings are not usable (validation
/// normally catches that first).
/// What reading an XMLTV source once showed (see [`test_source`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceTest {
    /// Size of the document as read (compressed when it was compressed).
    pub bytes: u64,
    /// Channels in it.
    pub channels: usize,
    /// Programmes kept (the next 14 days of every channel).
    pub events: usize,
    /// Start of the earliest kept programme, Unix seconds.
    pub first: Option<i64>,
    /// End of the latest kept programme, Unix seconds.
    pub last: Option<i64>,
    /// Things worth telling the operator.
    pub warnings: Vec<String>,
}

/// Reads the candidate XMLTV `source` once, from its url or file, and tells what it holds.
/// Nothing is stored and no task is started.
///
/// # Errors
///
/// A message for people: not an XMLTV source, no usable location, or the load failed.
pub async fn test_source(source: &EpgSource, limits: Limits) -> Result<SourceTest, String> {
    if source.kind != EpgSourceType::Xmltv {
        return Err("only XMLTV sources fetch a document".to_owned());
    }
    if source.link.is_some() {
        return Err("the guide of a gammity upstream is fetched through the link".to_owned());
    }
    let location = xmltv_location(source)
        .ok_or_else(|| "the source has neither a usable url nor a path".to_owned())?;
    let timeout = Duration::from_secs(u64::from(source.timeout_s.max(1)));
    let spec = LoadSpec {
        location,
        timezone: source.timezone.clone(),
        timeout,
        id_map: SourceIdMap {
            source: source.id_map.clone(),
            global: IdTable::default(),
        },
        limits,
    };
    let client = source::build_client(timeout).map_err(|e| e.to_string())?;
    let demand = Arc::new(Demand {
        all_days: Some(14),
        channels: std::collections::BTreeMap::new(),
        ..Demand::default()
    });
    let loaded = source::load(
        &client,
        &spec,
        None,
        unix_now(),
        demand,
        Arc::new(AtomicBool::new(false)),
    )
    .await
    .map_err(|e| e.to_string())?;
    match loaded {
        Loaded::NotModified => {
            Err("the source answered 304 to an unconditional request".to_owned())
        }
        Loaded::Data {
            data,
            warnings,
            bytes,
            ..
        } => {
            let mut first: Option<i64> = None;
            let mut last: Option<i64> = None;
            for channel in data.channels() {
                for p in channel.programmes.iter() {
                    first = Some(first.map_or(p.start, |f| f.min(p.start)));
                    last = Some(last.map_or(p.stop, |l| l.max(p.stop)));
                }
            }
            Ok(SourceTest {
                bytes,
                channels: data.channel_count(),
                events: data.event_count(),
                first,
                last,
                warnings,
            })
        }
    }
}

fn xmltv_location(source: &EpgSource) -> Option<Location> {
    match (&source.url, &source.path) {
        (Some(url), None) => Url::parse(url).ok().map(Location::Url),
        (None, Some(path)) => Some(Location::Path(PathBuf::from(path))),
        _ => None,
    }
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_secs()).ok())
        .unwrap_or(0)
}

/// The loop of one XMLTV source.
struct SourceTask {
    id: String,
    refresh: Duration,
    load: LoadSpec,
    store: EpgStore,
    cancel: CancellationToken,
    wake: Arc<Notify>,
    demand: watch::Receiver<Arc<Demand>>,
}

impl SourceTask {
    async fn run(mut self) {
        let client = match source::build_client(self.load.timeout) {
            Ok(client) => client,
            Err(e) => {
                self.store.fail(&self.id, e.to_string(), unix_now());
                return;
            }
        };
        let mut validators: Option<Validators> = None;
        // The demand the data on hand was built for; a different demand forces a full reload.
        let mut loaded_for: Option<Arc<Demand>> = None;
        let mut failures: u32 = 0;
        loop {
            let demand = Arc::clone(&self.demand.borrow_and_update());
            let force = loaded_for.as_ref() != Some(&demand);
            let started = unix_now();
            self.store.set_refreshing(&self.id, true, started);
            let abort = Arc::new(AtomicBool::new(false));
            let outcome = tokio::select! {
                () = self.cancel.cancelled() => {
                    abort.store(true, Ordering::Relaxed);
                    return;
                }
                outcome = source::load(
                    &client,
                    &self.load,
                    if force { None } else { validators.as_ref() },
                    started,
                    Arc::clone(&demand),
                    Arc::clone(&abort),
                ) => outcome,
            };
            let now = unix_now();
            let delay = match outcome {
                Ok(Loaded::NotModified) => {
                    failures = 0;
                    self.store.mark_checked(&self.id, now);
                    tracing::debug!(source = %self.id, "EPG source unchanged");
                    self.refresh
                }
                Ok(Loaded::Data {
                    data,
                    warnings,
                    validators: new,
                    ..
                }) => {
                    failures = 0;
                    tracing::info!(
                        source = %self.id,
                        channels = data.channel_count(),
                        events = data.event_count(),
                        "EPG source loaded"
                    );
                    for w in &warnings {
                        tracing::warn!(source = %self.id, "{w}");
                    }
                    // Programmes that ended since the last load may be gone from the file:
                    // keep them for as long as an archive can still be replayed.
                    let mut data = data;
                    if let Some(old) = self.store.data(&self.id) {
                        data.carry_over_past(&old, |c| demand.past_days_for(c), now);
                    }
                    self.store.publish(&self.id, data, warnings, now);
                    validators = Some(new);
                    loaded_for = Some(demand);
                    self.refresh
                }
                Err(e) => {
                    failures = failures.saturating_add(1);
                    tracing::warn!(source = %self.id, "EPG refresh failed, keeping the previous data: {e}");
                    self.store.fail(&self.id, e.to_string(), now);
                    retry_delay(failures, self.refresh)
                }
            };
            let next = now.saturating_add(i64::try_from(delay.as_secs()).unwrap_or(i64::MAX));
            self.store.set_next_refresh(&self.id, Some(next));
            tokio::select! {
                () = self.cancel.cancelled() => return,
                () = self.wake.notified() => {}
                changed = self.demand.changed() => {
                    if changed.is_err() {
                        return;
                    }
                }
                () = tokio::time::sleep(delay) => {}
            }
        }
    }
}

/// The loop of one `hook` source: ask the hook on the refresh interval (or a manual refresh,
/// or a change in what the streams need), parse the answer on the blocking pool, publish it.
/// A failure keeps the data in use and retries like a failed XMLTV download.
struct HookSourceTask {
    id: String,
    hook: String,
    hooks: Arc<dyn EpgHooks>,
    params: std::collections::BTreeMap<String, String>,
    refresh: Duration,
    id_map: SourceIdMap,
    limits: Limits,
    store: EpgStore,
    cancel: CancellationToken,
    wake: Arc<Notify>,
    demand: watch::Receiver<Arc<Demand>>,
}

impl HookSourceTask {
    async fn run(mut self) {
        // The etag of the data in use, and the demand it was built for (another demand asks
        // without the etag, so the hook sends the whole guide).
        let mut etag: Option<String> = None;
        let mut loaded_for: Option<Arc<Demand>> = None;
        let mut failures: u32 = 0;
        loop {
            let demand = Arc::clone(&self.demand.borrow_and_update());
            let force = loaded_for.as_ref() != Some(&demand);
            let started = unix_now();
            self.store.set_refreshing(&self.id, true, started);
            let abort = Arc::new(AtomicBool::new(false));
            let outcome = tokio::select! {
                () = self.cancel.cancelled() => {
                    abort.store(true, Ordering::Relaxed);
                    return;
                }
                outcome = self.load(
                    if force { None } else { etag.clone() },
                    started,
                    Arc::clone(&demand),
                    Arc::clone(&abort),
                ) => outcome,
            };
            let now = unix_now();
            let delay = match outcome {
                Ok(None) => {
                    failures = 0;
                    self.store.mark_checked(&self.id, now);
                    tracing::debug!(source = %self.id, "EPG source unchanged");
                    self.refresh
                }
                Ok(Some((data, warnings, new_etag))) => {
                    failures = 0;
                    tracing::info!(
                        source = %self.id,
                        channels = data.channel_count(),
                        events = data.event_count(),
                        "EPG source loaded"
                    );
                    for w in &warnings {
                        tracing::warn!(source = %self.id, "{w}");
                    }
                    let mut data = data;
                    if let Some(old) = self.store.data(&self.id) {
                        data.carry_over_past(&old, |c| demand.past_days_for(c), now);
                    }
                    self.store.publish(&self.id, data, warnings, now);
                    etag = new_etag;
                    loaded_for = Some(demand);
                    self.refresh
                }
                Err(e) => {
                    failures = failures.saturating_add(1);
                    tracing::warn!(source = %self.id, "EPG refresh failed, keeping the previous data: {e}");
                    self.store.fail(&self.id, e, now);
                    retry_delay(failures, self.refresh)
                }
            };
            let next = now.saturating_add(i64::try_from(delay.as_secs()).unwrap_or(i64::MAX));
            self.store.set_next_refresh(&self.id, Some(next));
            tokio::select! {
                () = self.cancel.cancelled() => return,
                () = self.wake.notified() => {}
                changed = self.demand.changed() => {
                    if changed.is_err() {
                        return;
                    }
                }
                () = tokio::time::sleep(delay) => {}
            }
        }
    }

    /// Asks the hook once. `Ok(None)`: keep the data in use.
    async fn load(
        &self,
        etag: Option<String>,
        now: i64,
        demand: Arc<Demand>,
        abort: Arc<AtomicBool>,
    ) -> Result<Option<(SourceData, Vec<String>, Option<String>)>, String> {
        let hook = self.hooks.hook(&self.hook)?;
        let request =
            hook_source::request(&self.id, &self.params, &self.id_map, &demand, etag, now);
        let bytes = match hook.fetch(request).await? {
            EpgHookAnswer::Unchanged => return Ok(None),
            EpgHookAnswer::Document(bytes) => bytes,
        };
        let id_map = self.id_map.clone();
        let limits = self.limits;
        let parsed = tokio::task::spawn_blocking(move || {
            let opts = HookParseOptions {
                now,
                id_map: &id_map,
                demand: &demand,
                limits: &limits,
                cancel: &abort,
            };
            hook_source::parse(&bytes, &opts)
        })
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
        match parsed {
            HookParsed::Unchanged => Ok(None),
            HookParsed::Data { parsed, etag } => {
                let mut parsed = parsed;
                let warnings = std::mem::take(&mut parsed.warnings);
                Ok(Some((SourceData::from_parsed(parsed), warnings, etag)))
            }
        }
    }
}

/// Wait before retrying after `failures` failures in a row: 30 s, 60 s, 120 s, ... but never
/// longer than the normal refresh interval.
fn retry_delay(failures: u32, refresh: Duration) -> Duration {
    let shift = failures.saturating_sub(1).min(16);
    Duration::from_secs(RETRY_BASE_S.saturating_mul(1u64 << shift)).min(refresh)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_delay_backs_off_up_to_the_refresh_interval() {
        let refresh = Duration::from_secs(600);
        assert_eq!(retry_delay(1, refresh), Duration::from_secs(30));
        assert_eq!(retry_delay(2, refresh), Duration::from_secs(60));
        assert_eq!(retry_delay(4, refresh), Duration::from_secs(240));
        assert_eq!(retry_delay(5, refresh), Duration::from_secs(480));
        assert_eq!(retry_delay(6, refresh), refresh);
        assert_eq!(retry_delay(1000, refresh), refresh);
    }
}
