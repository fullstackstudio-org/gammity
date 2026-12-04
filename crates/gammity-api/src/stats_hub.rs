//! [`StatsHub`]: one task that collects all statistics once per second (AD-14).
//!
//! Every tick the hub reads the atomics of all streams, builds a [`StreamRow`] per stream,
//! compares it with the previous tick and publishes the changes (and the system numbers) on
//! an internal broadcast channel as ready-made JSON. WebSocket connections only forward these
//! messages; they never read the datapath themselves, so a slow browser cannot hold anything
//! up. The hub also keeps the latest rows and a 60 s bitrate history per stream, from which
//! snapshots for new connections and the REST endpoints are built.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::extract::ws::Utf8Bytes;
use gammity_config::ConfigStore;
use gammity_config::model::Stream as StreamConfig;
use gammity_core::{
    RuntimeRegistry, SessionSnapshot, StreamId, StreamInfo, StreamRuntime,
    StreamStatus as CoreStatus,
};
use gammity_output::quality::QualityRegistry;
use gammity_output::{HlsRegistry, PreviewRegistry, PreviewState as EpState};
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

use crate::convert;
use crate::dto::PidKind;
use crate::dto::{
    HistoryResponse, InputHealth, InputInfo, InputRef, MuxesUpdate, OutputInfo, OutputState,
    PreviewInfo, PreviewMode, PreviewState, PsiDetail, ServerMessage, SessionInfo,
    SessionsSnapshot, SessionsUpdate, StreamCounters, StreamRow, StreamState, StreamStatus,
    StreamsSnapshot, StreamsUpdate, SystemInfo, SystemStats, UpdateStatus,
};
use crate::history::{BUCKET_SECONDS, FleetSecond, History, StreamSecond};
use crate::sys;

mod inline;
mod mux;

pub(crate) use inline::attribute_sessions;
use mux::MuxHubState;

/// Interval between two collections.
pub const TICK: Duration = Duration::from_secs(1);
/// Length of the bitrate history kept per stream, in samples (one per tick).
pub const HISTORY: usize = 60;
/// A new stream without data counts as `starting` for this long before it becomes an error.
const GRACE: Duration = Duration::from_secs(5);
/// Capacity of the broadcast channel; a receiver that falls further behind is resynced.
const CHANNEL: usize = 8;

/// What one tick publishes. The JSON is built once and shared by all connections.
#[derive(Debug)]
pub struct HubFrame {
    /// Sequence number of this tick.
    pub seq: u64,
    /// `streams.update` message.
    pub streams: Utf8Bytes,
    /// `system.stats` message.
    pub system: Utf8Bytes,
    /// `history.tick` message, only in the frame that closed a minute.
    pub history: Option<Utf8Bytes>,
    /// `sessions.update` message, only in a frame where a session was added, changed or
    /// removed.
    pub sessions: Option<Utf8Bytes>,
    /// `multiplexes.update` message (every tick, like `streams.update`).
    pub muxes: Utf8Bytes,
}

#[derive(Debug, Default)]
struct HubState {
    /// The multiplex rows and rates.
    mux: MuxHubState,
    seq: u64,
    /// The streams as the operator sees them, in config order: without the hidden parts of
    /// streams that are transcoded inline.
    order: Vec<String>,
    /// Every stream of the effective config (with the parts), in config order.
    all_order: Vec<String>,
    /// The row of every stream of the effective config; the row of a stream that is
    /// transcoded inline is composed from its parts.
    rows: HashMap<String, StreamRow>,
    history: HashMap<String, VecDeque<u32>>,
    /// Total continuity errors per tick, the last `HISTORY + 1` samples.
    cc_history: HashMap<String, VecDeque<u64>>,
    first_seen: HashMap<String, Instant>,
    system: Option<SystemStats>,
    minutes: History,
    /// Bytes taken from the bus per (stream, output) at the previous tick.
    prev_output_bytes: HashMap<(String, String), u64>,
    /// Wall-clock start (Unix ms) of the current on-air period per stream.
    onair_since: HashMap<String, u64>,
    /// Bytes delivered per client session at the previous tick.
    prev_session_bytes: HashMap<u64, u64>,
    /// The live client sessions as of the last tick, by session id (oldest first).
    sessions: BTreeMap<u64, SessionInfo>,
    /// The generation of the GeoIP database the countries of `sessions` were looked up in.
    geo_generation: u64,
}

#[derive(Debug)]
struct Inner {
    runtime: RuntimeRegistry,
    config: ConfigStore,
    started: Instant,
    started_at_ms: u64,
    tx: broadcast::Sender<Arc<HubFrame>>,
    state: RwLock<HubState>,
    rates: Mutex<sys::Rates>,
    /// The preview outputs, once the server has set them up.
    previews: OnceLock<PreviewRegistry>,
    /// The HTTP pushes of the outputs, once the server has set them up.
    pushes: OnceLock<gammity_output::PushRegistry>,
    /// The DRM key providers (AD-67), once the server has set them up.
    drm: OnceLock<gammity_output::drm::DrmRegistry>,
    /// The running HLS outputs, once the server has set them up (low-latency figures).
    hls: OnceLock<HlsRegistry>,
    /// The shared SRT port, once the server has set it up.
    srt_shared: OnceLock<gammity_output::SrtSharedPort>,
    /// Conditional access, once the server has set it up.
    cas: OnceLock<crate::CasHub>,
    /// Quality monitoring, once the server has set it up.
    quality: OnceLock<QualityRegistry>,
    /// The DVR archive writer, once the server has set it up.
    dvr: OnceLock<gammity_dvr::DvrHandle>,
    /// The transcoders, once the server has set them up.
    transcoders: OnceLock<gammity_transcode::TranscoderManager>,
    /// The aligned streams of this server (`align` in the stream status).
    align: OnceLock<crate::cluster::align::view::AlignSource>,
    /// Decoded PSI/SI trees of the multiplexes, by id, with the revision they were made from.
    mux_trees: Mutex<HashMap<String, (u64, Arc<PsiDetail>)>>,
    /// The result of the background update check (`settings.update_check`).
    update: Mutex<Option<UpdateStatus>>,
    /// Where updates started from the API are written (AD-73).
    update_api: OnceLock<Arc<crate::routes::update::UpdateApiConfig>>,
    /// The country of client addresses (`settings.geoip`).
    geoip: crate::geoip::GeoIp,
}

/// Collects and publishes statistics. Cheap to clone; clones share state.
#[derive(Debug, Clone)]
pub struct StatsHub {
    inner: Arc<Inner>,
}

impl StatsHub {
    /// A hub reading from `runtime` and `config`. Nothing runs until [`StatsHub::spawn`].
    #[must_use]
    pub fn new(runtime: RuntimeRegistry, config: ConfigStore) -> Self {
        let (tx, _) = broadcast::channel(CHANNEL);
        Self {
            inner: Arc::new(Inner {
                runtime,
                config: config.clone(),
                started: Instant::now(),
                started_at_ms: now_ms(),
                tx,
                state: RwLock::new(HubState::default()),
                rates: Mutex::new(sys::Rates::new()),
                previews: OnceLock::new(),
                pushes: OnceLock::new(),
                drm: OnceLock::new(),
                hls: OnceLock::new(),
                srt_shared: OnceLock::new(),
                cas: OnceLock::new(),
                quality: OnceLock::new(),
                dvr: OnceLock::new(),
                transcoders: OnceLock::new(),
                align: OnceLock::new(),
                mux_trees: Mutex::new(HashMap::new()),
                update: Mutex::new(None),
                update_api: OnceLock::new(),
                geoip: crate::geoip::GeoIp::new(config),
            }),
        }
    }

    /// The GeoIP service: the country of client addresses, for the session statistics.
    #[must_use]
    pub fn geoip(&self) -> &crate::geoip::GeoIp {
        &self.inner.geoip
    }

    /// Lets the rows show the state of the preview outputs and `GET /system` report the
    /// `ffmpeg` in use. Only the first registry set counts.
    pub fn set_previews(&self, previews: PreviewRegistry) {
        let _ = self.inner.previews.set(previews);
    }

    /// Lets the stream detail show the state of the HTTP pushes. Only the first registry set
    /// counts.
    pub fn set_pushes(&self, pushes: gammity_output::PushRegistry) {
        let _ = self.inner.pushes.set(pushes);
    }

    /// Lets `GET /drm/providers` and the provider test reach the DRM key providers. Only
    /// the first registry set counts.
    pub fn set_drm(&self, drm: gammity_output::drm::DrmRegistry) {
        let _ = self.inner.drm.set(drm);
    }

    /// The DRM key providers, once set.
    #[must_use]
    pub fn drm(&self) -> Option<&gammity_output::drm::DrmRegistry> {
        self.inner.drm.get()
    }

    /// Lets the stream status show the low-latency figures of running HLS outputs. Only the
    /// first registry set counts.
    pub fn set_hls(&self, hls: HlsRegistry) {
        let _ = self.inner.hls.set(hls);
    }

    /// Serves `GET /srt` from the shared SRT port of the engine. Only the first one counts.
    pub fn set_srt_shared(&self, port: gammity_output::SrtSharedPort) {
        let _ = self.inner.srt_shared.set(port);
    }

    /// The shared SRT port, when the server has set it up.
    pub fn srt_shared(&self) -> Option<&gammity_output::SrtSharedPort> {
        self.inner.srt_shared.get()
    }

    /// Lets the rows show the `ca` badge and the stream status the `descramble` blocks. Only
    /// the first hub set counts.
    pub fn set_cas(&self, cas: crate::CasHub) {
        let _ = self.inner.cas.set(cas);
    }

    /// Lets the rows and the stream status show the quality monitoring state. Only the first
    /// registry set counts.
    pub fn set_quality(&self, quality: QualityRegistry) {
        let _ = self.inner.quality.set(quality);
    }

    /// Lets the rows and the stream status show the DVR archive of a stream. Only the first
    /// handle set counts.
    pub fn set_dvr(&self, dvr: gammity_dvr::DvrHandle) {
        let _ = self.inner.dvr.set(dvr);
    }

    /// Lets the stream status show how the aligned streams hold their plan. Only the first
    /// source set counts.
    pub fn set_align(&self, source: crate::cluster::align::view::AlignSource) {
        let _ = self.inner.align.set(source);
    }

    /// The aligned streams of this server, once the wiring has set them.
    #[must_use]
    pub fn align(&self) -> Option<&crate::cluster::align::view::AlignSource> {
        self.inner.align.get()
    }

    /// Lets the API show and restart the transcoders. Only the first manager set counts.
    pub fn set_transcoders(&self, transcoders: gammity_transcode::TranscoderManager) {
        let _ = self.inner.transcoders.set(transcoders);
    }

    /// The manager set with [`StatsHub::set_transcoders`].
    #[must_use]
    pub fn transcoders(&self) -> Option<&gammity_transcode::TranscoderManager> {
        self.inner.transcoders.get()
    }

    /// The registry set with [`StatsHub::set_quality`].
    #[must_use]
    pub fn quality(&self) -> Option<&QualityRegistry> {
        self.inner.quality.get()
    }

    /// Records the result of the background update check; the `system.stats` frames carry its
    /// notice from the next tick on.
    pub fn set_update_status(&self, status: UpdateStatus) {
        *self
            .inner
            .update
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(status);
    }

    /// Sets where updates started from the API go (tests; the server uses the default). Only
    /// the first call has an effect, and only before the first update request.
    pub fn set_update_api(&self, config: crate::routes::update::UpdateApiConfig) {
        let _ = self.inner.update_api.set(Arc::new(config));
    }

    /// Where updates started from the API go.
    #[must_use]
    pub fn update_api(&self) -> Arc<crate::routes::update::UpdateApiConfig> {
        Arc::clone(self.inner.update_api.get_or_init(Default::default))
    }

    /// `GET /system/update`. Before the first check it says whether checking is on.
    #[must_use]
    pub fn update_status(&self) -> UpdateStatus {
        let enabled = self.inner.config.config().settings.update_check;
        let stored = self
            .inner
            .update
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let mut status = stored.unwrap_or_else(|| UpdateStatus::initial(enabled));
        // Switching the check off hides the notice at once.
        status.enabled = enabled;
        status
    }

    /// The registry set with [`StatsHub::set_previews`].
    #[must_use]
    pub fn previews(&self) -> Option<&PreviewRegistry> {
        self.inner.previews.get()
    }

    /// Starts the collection task; it ends when `cancel` fires.
    pub fn spawn(&self, cancel: CancellationToken) -> tokio::task::JoinHandle<()> {
        let hub = self.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(TICK);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut stable = crate::stable_events::StableEvents::default();
            loop {
                tokio::select! {
                    () = cancel.cancelled() => break,
                    _ = tick.tick() => {
                        hub.collect_now();
                        stable.tick(&hub.inner.runtime, now_ms());
                    }
                }
            }
        })
    }

    /// Subscribes to the per-tick messages.
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<Arc<HubFrame>> {
        self.inner.tx.subscribe()
    }

    /// Sequence number of the last tick (0 before the first).
    #[must_use]
    pub fn seq(&self) -> u64 {
        self.read().seq
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, HubState> {
        self.inner
            .state
            .read()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// The runtime registry the hub reads.
    #[must_use]
    pub fn runtime(&self) -> &RuntimeRegistry {
        &self.inner.runtime
    }

    /// All streams in config order, with their bitrate history.
    #[must_use]
    pub fn snapshot(&self) -> StreamsSnapshot {
        let state = self.read();
        let streams = state
            .order
            .iter()
            .filter_map(|id| {
                let mut row = state.rows.get(id)?.clone();
                row.spark = Some(
                    state
                        .history
                        .get(id)
                        .map(|h| h.iter().copied().collect())
                        .unwrap_or_default(),
                );
                Some(row)
            })
            .collect();
        StreamsSnapshot {
            seq: state.seq,
            streams,
        }
    }

    /// All multiplexes in config order.
    #[must_use]
    pub fn mux_snapshot(&self) -> crate::dto::MuxesSnapshot {
        let multiplexes = self.mux_rows();
        crate::dto::MuxesSnapshot {
            seq: self.seq(),
            multiplexes,
        }
    }

    /// All client sessions as of the last tick, oldest first (collects once when nothing ran
    /// yet).
    #[must_use]
    pub fn sessions_snapshot(&self) -> SessionsSnapshot {
        if self.seq() == 0 {
            self.collect_now();
        }
        let state = self.read();
        SessionsSnapshot {
            seq: state.seq,
            sessions: state.sessions.values().cloned().collect(),
        }
    }

    /// API objects for `snapshots`, with the bitrate of the last tick (0 for a session that
    /// opened after it).
    #[must_use]
    pub fn session_infos(&self, snapshots: &[SessionSnapshot]) -> Vec<SessionInfo> {
        let state = self.read();
        snapshots
            .iter()
            .map(|s| {
                let rate = state.sessions.get(&s.id.get()).map_or(0, |i| i.bitrate_bps);
                let mut info = convert::session_info(s, rate);
                info.country = s.remote.and_then(|r| self.inner.geoip.lookup(r.ip()));
                info
            })
            .collect()
    }

    /// The rows as of the last tick, in config order (collects once when nothing ran yet).
    /// The hidden parts of streams that are transcoded inline are left out; the row of such
    /// a stream is composed from its parts.
    #[must_use]
    pub fn rows(&self) -> Vec<StreamRow> {
        if self.seq() == 0 {
            self.collect_now();
        }
        let state = self.read();
        state
            .order
            .iter()
            .filter_map(|id| state.rows.get(id).cloned())
            .collect()
    }

    /// Like [`StatsHub::rows`] with the hidden parts of streams that are transcoded inline
    /// (marked with `part_of` and `role`), in the order of the effective config.
    #[must_use]
    pub fn rows_with_parts(&self) -> Vec<StreamRow> {
        if self.seq() == 0 {
            self.collect_now();
        }
        let state = self.read();
        state
            .all_order
            .iter()
            .filter_map(|id| state.rows.get(id).cloned())
            .collect()
    }

    /// The row of one stream as of the last tick.
    #[must_use]
    pub fn row(&self, id: &str) -> Option<StreamRow> {
        if self.seq() == 0 {
            self.collect_now();
        }
        self.read().rows.get(id).cloned()
    }

    /// The closed minutes of the last `minutes` minutes (at most an hour), oldest first.
    #[must_use]
    pub fn history(&self, minutes: usize) -> HistoryResponse {
        HistoryResponse {
            interval_s: BUCKET_SECONDS,
            buckets: self.read().minutes.last(minutes),
        }
    }

    /// The system numbers as of the last tick.
    #[must_use]
    pub fn system_stats(&self) -> SystemStats {
        if self.seq() == 0 {
            self.collect_now();
        }
        self.read().system.clone().unwrap_or_else(empty_system)
    }

    /// `GET /system`: static facts plus the live numbers.
    #[must_use]
    pub fn system_info(&self) -> SystemInfo {
        let ffmpeg = match self.inner.previews.get() {
            Some(previews) => previews.runtime().ffmpeg_path(),
            None => sys::find_ffmpeg(),
        };
        let data_dir =
            gammity_config::data_dir(&self.inner.config.config(), self.inner.config.path());
        SystemInfo {
            version: env!("CARGO_PKG_VERSION").to_owned(),
            os: std::env::consts::OS.to_owned(),
            arch: std::env::consts::ARCH.to_owned(),
            hostname: sys::hostname(),
            cpu_cores: std::thread::available_parallelism()
                .map_or(1, |n| u32::try_from(n.get()).unwrap_or(u32::MAX)),
            cpu_model: sys::cpu_model(),
            data_dir_disk: sys::disk_usage(&data_dir).map(|(total_bytes, free_bytes)| {
                crate::dto::DataDirDisk {
                    path: data_dir.display().to_string(),
                    total_bytes,
                    free_bytes,
                }
            }),
            started_at_ms: self.inner.started_at_ms,
            ffmpeg: ffmpeg.is_some(),
            ffmpeg_path: ffmpeg.map(|p| p.display().to_string()),
            stats: self.system_stats(),
        }
    }

    /// Collects the statistics, updates the state and publishes the frame.
    pub fn collect_now(&self) -> Arc<HubFrame> {
        let now = Instant::now();
        // The effective config: derived streams are listed too, marked.
        let effective = self.inner.config.effective_state();
        let config = Arc::clone(&effective.config);
        let markers = Arc::clone(&effective.markers);
        let facade = crate::inline_facade::Facade::new(Arc::clone(&effective));
        let runtime = self.inner.runtime.clone();
        let sessions = runtime.session_registry().snapshots();
        let mut session_counts: HashMap<&str, u32> = HashMap::new();
        for s in &sessions {
            *session_counts.entry(s.stream.as_str()).or_default() += 1;
        }

        // System numbers first: they do not depend on the state lock.
        let sample = sys::read_sample();
        let gauges = sys::read_instant();
        let rates = self
            .inner
            .rates
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .update(now, sample);

        let mut guard = self
            .inner
            .state
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        let state = &mut *guard;
        let all_order: Vec<String> = config.streams.iter().map(|s| s.id.clone()).collect();
        let order: Vec<String> = all_order
            .iter()
            .filter(|id| !facade.is_hidden(id))
            .cloned()
            .collect();
        let now_wall = now_ms();
        let mut new_rows: Vec<StreamRow> = Vec::with_capacity(all_order.len());
        let mut cc_deltas: Vec<u64> = Vec::with_capacity(all_order.len());
        let mut out_bytes_delta: u64 = 0;
        for stream in &config.streams {
            let first_seen = *state.first_seen.entry(stream.id.clone()).or_insert(now);
            let sessions = session_counts.get(stream.id.as_str()).copied().unwrap_or(0);
            let (mut row, cc_total) = build_row(
                stream,
                &runtime,
                sessions,
                now.saturating_duration_since(first_seen),
                RowSources {
                    previews: self.inner.previews.get(),
                    cas: self.inner.cas.get(),
                    quality: self.inner.quality.get(),
                    dvr: self.inner.dvr.get(),
                },
            );
            if row.status == StreamState::Onair {
                row.online_since_ms = Some(
                    *state
                        .onair_since
                        .entry(stream.id.clone())
                        .or_insert(now_wall),
                );
            } else {
                state.onair_since.remove(&stream.id);
            }
            out_bytes_delta += output_bytes_delta(stream, &runtime, &mut state.prev_output_bytes);
            let cc = state.cc_history.entry(stream.id.clone()).or_default();
            cc_deltas.push(cc.back().map_or(0, |prev| cc_total.saturating_sub(*prev)));
            cc.push_back(cc_total);
            while cc.len() > HISTORY + 1 {
                cc.pop_front();
            }
            let cc_1m = cc
                .front()
                .map_or(0, |first| cc_total.saturating_sub(*first));
            let hist = state.history.entry(stream.id.clone()).or_default();
            hist.push_back(u32::try_from(row.bitrate_bps.div_ceil(1000)).unwrap_or(u32::MAX));
            while hist.len() > HISTORY {
                hist.pop_front();
            }
            new_rows.push(StreamRow {
                cc_errors_1m: cc_1m,
                origin: markers.stream(&stream.id).map(Into::into),
                derived: markers
                    .parts_of(&stream.id)
                    .iter()
                    .map(Into::into)
                    .collect(),
                ..row
            });
        }

        inline::compose_rows(
            &mut new_rows,
            &facade,
            &runtime,
            self.inner.transcoders.get(),
            self.inner.dvr.get(),
        );
        // Only what the operator sees is published; the hidden parts are kept for
        // `?parts=true` and the composed status.
        let mut changed = Vec::new();
        for row in &new_rows {
            if row.part_of.is_none() && state.rows.get(&row.id) != Some(row) {
                changed.push(row.clone());
            }
        }
        let removed: Vec<String> = state
            .order
            .iter()
            .filter(|id| !order.contains(id))
            .cloned()
            .collect();
        let gone: Vec<String> = state
            .rows
            .keys()
            .filter(|id| !all_order.contains(id))
            .cloned()
            .collect();
        for id in &gone {
            state.prev_output_bytes.retain(|(s, _), _| s != id);
            state.onair_since.remove(id);
            state.rows.remove(id);
            state.history.remove(id);
            state.cc_history.remove(id);
            state.first_seen.remove(id);
        }
        let order_changed = state.order != order;
        for row in new_rows {
            state.rows.insert(row.id.clone(), row);
        }
        state.order.clone_from(&order);
        state.all_order = all_order;
        let visible = |id: &String| !facade.is_hidden(id);

        // HTTP outputs are counted per client session: the bytes each live session received
        // since the previous tick (a session that ended loses its last partial second, which
        // is negligible).
        let mut live_sessions: HashMap<u64, u64> = HashMap::with_capacity(sessions.len());
        let mut live_infos: BTreeMap<u64, SessionInfo> = BTreeMap::new();
        // The country is looked up once per session, and again for all of them when the
        // GeoIP database was replaced.
        let geo_generation = self.inner.geoip.generation();
        let lookup_again = geo_generation != state.geo_generation;
        state.geo_generation = geo_generation;
        for s in &sessions {
            let id = s.id.get();
            let prev = state.prev_session_bytes.get(&id).copied().unwrap_or(0);
            let delta = s.bytes_sent.saturating_sub(prev);
            out_bytes_delta += delta;
            live_sessions.insert(id, s.bytes_sent);
            let mut info = convert::session_info(s, delta.saturating_mul(8));
            info.country = match state.sessions.get(&id) {
                Some(known) if !lookup_again => known.country.clone(),
                _ => s.remote.and_then(|r| self.inner.geoip.lookup(r.ip())),
            };
            live_infos.insert(id, info);
        }
        // A session on a part of a stream that is transcoded inline is listed under the
        // stream, with the part (AD-75).
        {
            let mut infos: Vec<SessionInfo> = live_infos.values().cloned().collect();
            inline::attribute_sessions(&mut infos, &facade);
            live_infos = infos.into_iter().map(|i| (i.id, i)).collect();
        }
        state.prev_session_bytes = live_sessions;
        let session_update = diff_sessions(&state.sessions, &live_infos);
        state.sessions = live_infos;

        let mux_tick = state.mux.collect(&config, &runtime, &session_counts, now);

        let visible_rows = || state.rows.values().filter(|r| visible(&r.id));
        let in_bps: u64 = visible_rows().map(|r| r.input_bitrate_bps).sum();
        let out_bps = out_bytes_delta.saturating_mul(8);
        let system = SystemStats {
            cpu_percent: rates.cpu_percent,
            host_cpu_percent: rates.host_cpu_percent,
            rss_bytes: gauges.rss_bytes,
            threads: gauges.threads,
            load_1: gauges.load.map(|l| l.0),
            load_5: gauges.load.map(|l| l.1),
            load_15: gauges.load.map(|l| l.2),
            mem_total_bytes: gauges.mem_total,
            mem_available_bytes: gauges.mem_available,
            net: rates.net,
            uptime_s: self.inner.started.elapsed().as_secs(),
            streams_total: count(visible_rows().count()),
            streams_onair: count(
                visible_rows()
                    .filter(|r| r.status == StreamState::Onair)
                    .count(),
            ),
            streams_error: count(
                visible_rows()
                    .filter(|r| r.status == StreamState::Error)
                    .count(),
            ),
            sessions: count(sessions.len()),
            in_bps,
            out_bps,
            update: self.update_status().notice(),
        };
        state.seq += 1;
        let seq = state.seq;
        state.system = Some(system.clone());
        let session_message = session_update.map(|(added, updated, removed)| {
            to_text(&ServerMessage::SessionsUpdate(SessionsUpdate {
                seq,
                added,
                updated,
                removed,
            }))
        });

        let fleet = FleetSecond {
            onair: system.streams_onair,
            errors: system.streams_error,
            clients: system.sessions,
            in_bps,
            out_bps,
        };
        let closed = {
            let seconds = stream_seconds(&state.rows, &state.all_order, &cc_deltas, &visible);
            let now = now_ms();
            // `seconds` borrows `state.rows`; the history is a different field.
            let history = &mut state.minutes;
            history.record(now, fleet, &seconds)
        };
        drop(guard);

        let update = ServerMessage::StreamsUpdate(StreamsUpdate {
            seq,
            changed,
            removed,
            order: order_changed.then_some(order),
        });
        let frame = Arc::new(HubFrame {
            seq,
            streams: to_text(&update),
            system: to_text(&ServerMessage::SystemStats(system)),
            history: closed.map(|b| to_text(&ServerMessage::HistoryTick((*b).clone()))),
            sessions: session_message,
            muxes: to_text(&ServerMessage::MuxesUpdate(MuxesUpdate {
                seq,
                changed: mux_tick.changed,
                removed: mux_tick.removed,
                order: mux_tick.order,
            })),
        });
        // No receivers is the normal case without open dashboards.
        let _ = self.inner.tx.send(Arc::clone(&frame));
        frame
    }

    /// Everything about one stream, or `None` when the config does not have it.
    #[must_use]
    pub fn stream_status(&self, id: &str) -> Option<StreamStatus> {
        self.stream_status_with(id, true)
    }

    /// Like [`StatsHub::stream_status`] without the PAT/PMT models in the analyzers (the
    /// `stream.detail` message; the trees travel separately as `stream.psi`).
    #[must_use]
    pub fn stream_detail_status(&self, id: &str) -> Option<StreamStatus> {
        self.stream_status_with(id, false)
    }

    /// The analyzer of the outgoing stream (`input` is `None`) or of one input of stream
    /// `id`. `Ok(None)` when the stream or the input does not run.
    pub fn analyzer(
        &self,
        id: &str,
        input: Option<&str>,
    ) -> Result<Option<gammity_core::AnalyzerHandle>, AnalyzerLookup> {
        let config = self.inner.config.effective();
        let cfg = config.stream(id).ok_or(AnalyzerLookup::UnknownStream)?;
        if let Some(input) = input
            && !cfg.inputs.iter().any(|i| i.id() == input)
        {
            return Err(AnalyzerLookup::UnknownInput);
        }
        let Some(rt) = self.inner.runtime.get(&StreamId::new(id)) else {
            return Ok(None);
        };
        Ok(match input {
            None => Some(rt.output_analyzer.clone()),
            Some(input) => running_inputs(&rt)
                .into_iter()
                .find(|(i, _)| i == input)
                .map(|(_, h)| h),
        })
    }

    /// The analyzers of stream `id` that run: the outgoing stream (`None`) and every running
    /// input (its id).
    #[must_use]
    pub fn analyzer_sides(&self, id: &str) -> Vec<(Option<String>, gammity_core::AnalyzerHandle)> {
        let Some(rt) = self.inner.runtime.get(&StreamId::new(id)) else {
            return Vec::new();
        };
        let mut sides = vec![(None, rt.output_analyzer.clone())];
        sides.extend(
            running_inputs(&rt)
                .into_iter()
                .map(|(input, h)| (Some(input), h)),
        );
        sides
    }

    /// The status of stream `id`; for a stream that is transcoded inline it is composed from
    /// its parts (inputs and failover of the source part, outputs and sessions of every part,
    /// the transcoder, the list of parts).
    fn stream_status_with(&self, id: &str, include_psi: bool) -> Option<StreamStatus> {
        let facade = crate::inline_facade::Facade::new(self.inner.config.effective_state());
        let Some(s) = facade.inline(id) else {
            return self.raw_status(id, include_psi);
        };
        let primary = self.raw_status(id, include_psi)?;
        let summary = primary.summary.clone();
        let raw: HashMap<String, StreamStatus> = s
            .parts()
            .into_iter()
            .filter(|p| *p != id)
            .filter_map(|p| Some((p.to_owned(), self.raw_status(p, include_psi)?)))
            .collect();
        let transcoder = self.transcoders().and_then(|m| m.status(&s.transcoder));
        let mut status =
            inline::compose_status(s, &facade, summary, primary, &raw, transcoder.as_ref());
        // The archive is named after the stream whichever part records (`transcode.record`).
        let dvr_part = facade.facet(id, crate::inline_facade::Facet::Dvr);
        if dvr_part != id
            && let Some(cfg) = facade.config().stream(&dvr_part)
        {
            let mut cfg = cfg.clone();
            cfg.id = id.to_owned();
            status.dvr = crate::dvr::status(self.inner.dvr.get(), &cfg);
        }
        Some(status)
    }

    /// The status of lowered stream `id` as a stream of its own (`?part=`).
    #[must_use]
    pub fn part_status(&self, id: &str) -> Option<StreamStatus> {
        self.raw_status(id, true)
    }

    /// `GET /streams/{id}/transcode`: `None` when `id` is not transcoded inline.
    #[must_use]
    pub fn transcode_status(&self, id: &str) -> Option<crate::dto::StreamTranscodeStatus> {
        let facade = crate::inline_facade::Facade::new(self.inner.config.effective_state());
        let s = facade.inline(id)?;
        let mut transcoder = self.transcoders().and_then(|m| m.status(&s.transcoder));
        if let Some(t) = transcoder.as_mut() {
            t.stream = Some(id.to_owned());
        }
        let rows: HashMap<String, StreamRow> = {
            if self.seq() == 0 {
                self.collect_now();
            }
            let state = self.read();
            s.parts()
                .into_iter()
                .filter_map(|p| state.rows.get(p).map(|r| (p.to_owned(), r.clone())))
                .collect()
        };
        let mut sessions: HashMap<String, u32> = HashMap::new();
        for x in self.inner.runtime.session_registry().snapshots() {
            *sessions.entry(x.stream.as_str().to_owned()).or_default() += 1;
        }
        Some(crate::dto::StreamTranscodeStatus {
            kind: "inline".to_owned(),
            stream: id.to_owned(),
            renditions: inline::renditions(s, &rows, &sessions, transcoder.as_ref()),
            transcoder: transcoder.map(|status| crate::dto::TranscoderView {
                status,
                kind: "inline",
            }),
        })
    }

    fn raw_status(&self, id: &str, include_psi: bool) -> Option<StreamStatus> {
        let summary = self.row(id)?;
        let config = self.inner.config.effective();
        let cfg = config.stream(id)?;
        let runtime = &self.inner.runtime;
        let sid = StreamId::new(id);
        let rt = runtime.get(&sid);
        let info = runtime.supervised(&sid);
        let active = runtime.active_input(&sid).map(|i| i.id);
        let sessions: Vec<SessionInfo> = self.session_infos(&runtime.sessions(&sid));

        let backup = rt.as_ref().map(|rt| rt.backup.status());
        let cas_inputs = self.inner.cas.get().and_then(|c| c.stream(id));
        let out_scrambled = rt
            .as_ref()
            .is_some_and(|rt| rt.output_analyzer.snapshot().scrambled);
        // The fallback the runtime appends is an input like the others (not in the config).
        let fallback = convert::fallback_info(&config, cfg);
        let appended = gammity_config::fallback::resolve(&config, cfg).input;
        let inputs = cfg
            .inputs
            .iter()
            .chain(appended.as_ref())
            .enumerate()
            .map(|(position, input)| {
                let irt = rt
                    .as_ref()
                    .and_then(|rt| rt.inputs.iter().find(|i| i.id == input.id()));
                let state = backup
                    .as_ref()
                    .and_then(|b| b.inputs.iter().find(|i| i.id == input.id()));
                let running = state.is_some_and(|s| s.running);
                // A stopped input's analyzer only holds counters of an earlier run.
                let analyzer = irt
                    .and_then(|i| i.analyzer.as_ref())
                    .filter(|_| running)
                    .map(|h| convert::analyzer_info(&h.snapshot(), include_psi));
                let (health, health_reason) = state.map_or((InputHealth::Stopped, None), |s| {
                    convert::input_health(s.health)
                });
                InputInfo {
                    id: input.id().to_owned(),
                    kind: input.kind().to_owned(),
                    target: serde_json::to_value(input)
                        .ok()
                        .and_then(|v| convert::target_of(&v)),
                    adapter: match input {
                        gammity_config::model::Input::Dvb(d) => Some(d.adapter.clone()),
                        _ => None,
                    },
                    enabled: input.enabled(),
                    priority: irt.map_or_else(
                        || {
                            input
                                .priority()
                                .unwrap_or_else(|| u32::try_from(position + 1).unwrap_or(u32::MAX))
                        },
                        |i| i.priority,
                    ),
                    active: active.as_deref() == Some(input.id()),
                    running,
                    health,
                    health_reason,
                    health_since_s: state.and_then(|s| s.since_ms).map(|ms| ms / 1000),
                    signal: analyzer.as_ref().is_some_and(|a| a.onair),
                    error: irt.and_then(|i| i.error.clone()),
                    descramble: cas_inputs.as_deref().and_then(|list| {
                        list.iter().find(|c| c.input == input.id()).map(|c| {
                            crate::cas::descramble_info(
                                c,
                                analyzer.as_ref().is_some_and(|a| a.scrambled),
                                active.as_deref() == Some(input.id()) && out_scrambled,
                            )
                        })
                    }),
                    analyzer,
                    t2mi: irt
                        .and_then(|i| i.factory.as_ref())
                        .and_then(|f| f.t2mi_slot())
                        .and_then(|slot| slot.get())
                        .map(|r| convert::t2mi_info(&r)),
                    stable: irt
                        .and_then(|i| i.factory.as_ref())
                        .and_then(|f| f.stable_report())
                        .map(|r| convert::stable_info(&r)),
                    fetch: irt
                        .and_then(|i| i.factory.as_ref())
                        .and_then(|f| f.fetch_report())
                        .map(|r| convert::fetch_info(&r)),
                    resolve: irt
                        .and_then(|i| i.factory.as_ref())
                        .and_then(|f| f.resolve_report())
                        .and_then(|r| r.snapshot())
                        .map(|s| convert::resolve_info(&s)),
                    capture: irt
                        .and_then(|i| i.factory.as_ref())
                        .and_then(|f| f.capture_report())
                        .map(|r| convert::capture_info(&r)),
                    listening: irt
                        .and_then(|i| i.factory.as_ref())
                        .map(|f| f.listening().iter().map(ToString::to_string).collect())
                        .unwrap_or_default(),
                    transport: irt
                        .and_then(|i| i.factory.as_ref())
                        .and_then(|f| f.transport_stats())
                        .map(|t| convert::transport_info(&t)),
                    bonding: irt
                        .and_then(|i| i.factory.as_ref())
                        .and_then(|f| f.bond_report())
                        .and_then(|r| r.get())
                        .map(|b| convert::bonding_info(&b)),
                }
            })
            .collect();
        let mut backup = backup.map_or_else(convert::empty_backup, |b| convert::backup_info(&b));
        backup.fallback = Some(fallback);

        let outputs = cfg
            .outputs
            .iter()
            .map(|output| {
                let oid = output.id();
                let running = info
                    .as_ref()
                    .and_then(|i| i.outputs.iter().find(|o| o.id.as_str() == oid));
                let problem = rt.as_ref().and_then(|rt| {
                    rt.output_problems
                        .iter()
                        .find(|p| p.id.as_str() == oid)
                        .map(|p| p.reason.clone())
                });
                let (state, reason) = if !output.enabled() {
                    (OutputState::Disabled, None)
                } else if let Some(reason) = problem {
                    (OutputState::Failed, Some(reason))
                } else if let Some(o) = running {
                    convert::output_state(&o.status.borrow())
                } else {
                    (OutputState::Idle, None)
                };
                let stats = running.map(|o| o.stats.snapshot());
                OutputInfo {
                    id: oid.to_owned(),
                    rendition: None,
                    kind: output.kind().to_owned(),
                    target: serde_json::to_value(output)
                        .ok()
                        .and_then(|v| convert::target_of(&v).or_else(|| default_play_path(&v, id))),
                    state,
                    reason,
                    bytes: stats.map_or(0, |s| s.bytes),
                    dropped_chunks: stats.map_or(0, |s| s.dropped_chunks),
                    failures: stats.map_or(0, |s| s.failures),
                    sessions: count(sessions.iter().filter(|s| s.output == oid).count()),
                    encryption: output_encryption(output, SystemTime::now()),
                    push: self.inner.pushes.get().and_then(|p| {
                        let status = p.status(id, oid)?;
                        Some(crate::dto::OutputPush {
                            uploaded: status.uploaded,
                            failed: status.failed,
                            dropped: status.dropped,
                            retried: status.retried,
                            deleted: status.deleted,
                            bytes: status.bytes,
                            queued: status.queued,
                            lag_ms: status.lag_ms,
                            last_success_ms: status.last_success_ms,
                            last_failure_ms: status.last_failure_ms,
                            last_error: status.last_error,
                        })
                    }),
                    resolve: self
                        .inner
                        .pushes
                        .get()
                        .and_then(|p| p.resolve_of(id, oid))
                        .map(|s| convert::resolve_info(&s)),
                    low_latency: self.output_low_latency(output, id),
                    gate_open: running
                        .filter(|o| o.gate.is_gated())
                        .map(|o| o.gate.is_open()),
                    listening: running
                        .map(|o| {
                            o.stats
                                .listening
                                .get()
                                .iter()
                                .map(ToString::to_string)
                                .collect()
                        })
                        .unwrap_or_default(),
                    transport: running
                        .and_then(|o| o.stats.transport.get())
                        .map(|t| convert::transport_info(t)),
                    bonding: running
                        .and_then(|o| o.stats.bond.get())
                        .map(|b| convert::bonding_info(&b)),
                }
            })
            .collect();

        let mut output_analyzer = rt
            .as_ref()
            .map(|rt| convert::analyzer_info(&rt.output_analyzer.snapshot(), include_psi))
            .unwrap_or_else(|| {
                convert::analyzer_info(&gammity_core::AnalyzerHandle::new().snapshot(), false)
            });
        convert::attach_ocr(&mut output_analyzer.subtitles, id);
        let counters = info.as_ref().map_or_else(
            || StreamCounters {
                input_packets: 0,
                output_packets: 0,
                input_lagged_chunks: 0,
                starts: 0,
                restarts: 0,
                panics: 0,
            },
            |i| {
                let s = i.stats.snapshot();
                StreamCounters {
                    input_packets: s.input_packets,
                    output_packets: s.output_packets,
                    input_lagged_chunks: s.input_lagged_chunks,
                    starts: s.starts,
                    restarts: s.restarts,
                    panics: s.panics,
                }
            },
        );
        Some(StreamStatus {
            summary,
            warnings: rt
                .as_ref()
                .map(|rt| rt.warnings.clone())
                .unwrap_or_default(),
            inputs,
            backup,
            outputs,
            output_analyzer,
            counters,
            sessions,
            scramble: self.inner.cas.get().and_then(|c| c.stream_scramble(id)),
            quality: self
                .inner
                .quality
                .get()
                .and_then(|q| q.snapshot(&StreamId::new(id)))
                .map(|s| crate::quality::info(&s)),
            dvr: crate::dvr::status(self.inner.dvr.get(), cfg),
            transcode: None,
            parts: Vec::new(),
            align: self.inner.align.get().and_then(|a| a.stream_align(id)),
        })
    }
}

/// Why [`StatsHub::analyzer`] found nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnalyzerLookup {
    /// The config has no such stream.
    UnknownStream,
    /// The stream has no such input.
    UnknownInput,
}

/// The inputs of a stream that run (subscribed and analyzed), with their analyzers. A
/// stopped input's analyzer only holds counters of an earlier run, so it is left out.
fn running_inputs(rt: &StreamRuntime) -> Vec<(String, gammity_core::AnalyzerHandle)> {
    let status = rt.backup.status();
    rt.inputs
        .iter()
        .filter(|i| status.inputs.iter().any(|s| s.id == i.id && s.running))
        .filter_map(|i| i.analyzer.clone().map(|h| (i.id.clone(), h)))
        .collect()
}

/// The default path of an HTTP-TS output without `path`.
fn default_play_path(output: &serde_json::Value, stream: &str) -> Option<String> {
    match output.get("type")?.as_str()? {
        "http_ts" => Some(format!("/play/{stream}")),
        "icecast" => Some(format!("/radio/{stream}")),
        "preview" => Some(format!("/preview/{stream}.jpg")),
        _ => None,
    }
}

/// Per-second view of the streams for the history ring; `deltas` is in `order`.
fn stream_seconds<'a>(
    rows: &'a HashMap<String, StreamRow>,
    order: &'a [String],
    deltas: &[u64],
    visible: &dyn Fn(&String) -> bool,
) -> Vec<StreamSecond<'a>> {
    order
        .iter()
        .zip(deltas)
        .filter(|(id, _)| visible(id))
        .filter_map(|(id, delta)| {
            let row = rows.get(id)?;
            Some(StreamSecond {
                id: row.id.as_str(),
                cc_delta: *delta,
                error: row.status == StreamState::Error,
                bitrate_bps: row.bitrate_bps,
            })
        })
        .collect()
}

/// New bytes taken from the bus since the previous tick by the UDP and SRT outputs of a
/// stream. HTTP outputs are counted per session instead; other outputs are not counted.
fn output_bytes_delta(
    cfg: &StreamConfig,
    runtime: &RuntimeRegistry,
    prev: &mut HashMap<(String, String), u64>,
) -> u64 {
    let Some(info) = runtime.supervised(&StreamId::new(&cfg.id)) else {
        return 0;
    };
    let mut delta = 0;
    for output in &cfg.outputs {
        if !output.enabled() || !matches!(output.kind(), "udp" | "srt") {
            continue;
        }
        let Some(running) = info.outputs.iter().find(|o| o.id.as_str() == output.id()) else {
            continue;
        };
        let total = running.stats.snapshot().bytes;
        let last = prev
            .insert((cfg.id.clone(), output.id().to_owned()), total)
            .unwrap_or(total);
        delta += total.saturating_sub(last);
    }
    delta
}

fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

fn to_text(message: &ServerMessage) -> Utf8Bytes {
    // The messages are plain data; serialization cannot fail.
    Utf8Bytes::from(serde_json::to_string(message).unwrap_or_default())
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn empty_system() -> SystemStats {
    SystemStats {
        cpu_percent: None,
        host_cpu_percent: None,
        rss_bytes: None,
        threads: None,
        load_1: None,
        load_5: None,
        load_15: None,
        mem_total_bytes: None,
        mem_available_bytes: None,
        net: Vec::new(),
        uptime_s: 0,
        streams_total: 0,
        streams_onair: 0,
        streams_error: 0,
        sessions: 0,
        in_bps: 0,
        out_bps: 0,
        update: None,
    }
}

impl StatsHub {
    /// The low-latency figures of a running HLS output of stream `stream` with
    /// `low_latency`.
    fn output_low_latency(
        &self,
        output: &gammity_config::model::Output,
        stream: &str,
    ) -> Option<crate::dto::OutputLowLatency> {
        let gammity_config::model::Output::Hls(o) = output else {
            return None;
        };
        o.low_latency.as_ref()?;
        let endpoint = self.inner.hls.get()?.find(stream, &o.id)?;
        let (part, latency) = endpoint.low_latency_status()?;
        Some(crate::dto::OutputLowLatency {
            part_target_ms: u64::try_from(part.as_millis()).unwrap_or(u64::MAX),
            latency_ms: u64::try_from(latency.as_millis()).unwrap_or(u64::MAX),
        })
    }
}

/// The encryption of an HLS output with `encryption`, with the key period in force at
/// `now`.
fn output_encryption(
    output: &gammity_config::model::Output,
    now: SystemTime,
) -> Option<crate::dto::OutputEncryption> {
    let gammity_config::model::Output::Hls(o) = output else {
        return None;
    };
    let e = o.encryption.as_ref()?;
    let now_s = now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    Some(crate::dto::OutputEncryption {
        method: e.method.as_str().to_owned(),
        rotate_s: e.rotate_s,
        key_period: gammity_segment::crypto::period_of(now_s, e.rotate_s),
    })
}

/// The optional subsystems the table rows read from.
#[derive(Clone, Copy)]
struct RowSources<'a> {
    previews: Option<&'a PreviewRegistry>,
    cas: Option<&'a crate::CasHub>,
    quality: Option<&'a QualityRegistry>,
    dvr: Option<&'a gammity_dvr::DvrHandle>,
}

/// Builds the table row of one configured stream and its total continuity error count.
/// `cc_errors_1m` is filled in by the caller, which owns the history.
fn build_row(
    cfg: &StreamConfig,
    runtime: &RuntimeRegistry,
    sessions: u32,
    age: Duration,
    sources: RowSources<'_>,
) -> (StreamRow, u64) {
    let RowSources {
        previews,
        cas,
        quality,
        dvr,
    } = sources;
    let sid = StreamId::new(&cfg.id);
    let rt = runtime.get(&sid);
    let info = runtime.supervised(&sid);
    let active = runtime.active_input(&sid);

    let out_snap = rt.as_ref().map(|rt| rt.output_analyzer.snapshot());
    let in_snap = active
        .as_ref()
        .and_then(|i| i.analyzer.as_ref())
        .map(gammity_core::AnalyzerHandle::snapshot);
    let inputs_up = rt.as_ref().map_or(0, |rt| {
        rt.inputs
            .iter()
            .filter(|i| i.analyzer.as_ref().is_some_and(|a| a.snapshot().onair))
            .count()
    });
    // A `link` output runs no task, so it never counts as running (nor as missing).
    let outputs_enabled = cfg
        .outputs
        .iter()
        .filter(|o| o.enabled() && !matches!(o, gammity_config::model::Output::Link(_)))
        .count();
    // An on-demand HLS/DASH output waits (`Idle`) while nobody watches: that is its normal
    // state, so it counts as running for the health of the stream.
    let on_demand: std::collections::HashSet<&str> = cfg
        .outputs
        .iter()
        .filter_map(|o| match o {
            gammity_config::model::Output::Hls(h) if h.on_demand => Some(h.id.as_str()),
            gammity_config::model::Output::Dash(d) if d.on_demand => Some(d.id.as_str()),
            _ => None,
        })
        .collect();
    let outputs_running = info.as_ref().map_or(0, |i| {
        i.outputs
            .iter()
            .filter(|o| o.id.as_str() != gammity_dvr::OUTPUT_ID)
            .filter(|o| {
                let status = o.status.borrow();
                *status == gammity_core::OutputStatus::Running
                    || (*status == gammity_core::OutputStatus::Idle
                        && on_demand.contains(o.id.as_str()))
            })
            .count()
    });

    let (status, issue) = if cfg.enabled && runtime.on_demand().is_idle(&sid) {
        (StreamState::Idle, None)
    } else {
        stream_state(
            cfg.enabled,
            rt.as_deref(),
            info.as_ref(),
            out_snap.as_ref().is_some_and(|s| s.onair),
            in_snap.as_ref().is_some_and(|s| s.onair),
            active.is_some(),
            age,
        )
    };

    let cc_total = in_snap
        .as_ref()
        .or(out_snap.as_ref())
        .map_or(0, |s| s.cc_errors);
    let idle = status == StreamState::Idle;
    let ca = active.as_ref().filter(|_| !idle).map(|a| {
        let inputs = cas.and_then(|c| c.stream(&cfg.id));
        let this = inputs
            .as_deref()
            .and_then(|list| list.iter().find(|i| i.input == a.id));
        crate::cas::badge(
            this,
            in_snap.as_ref().is_some_and(|s| s.scrambled),
            out_snap.as_ref().is_some_and(|s| s.scrambled),
        )
    });
    let row = StreamRow {
        id: cfg.id.clone(),
        name: cfg.name.clone().unwrap_or_else(|| cfg.id.clone()),
        description: cfg.description.clone(),
        tags: cfg.tags.clone(),
        category: cfg.category.clone(),
        image: crate::routes::image::display_url(cfg),
        enabled: cfg.enabled,
        status,
        issue,
        active_input: active.as_ref().map(|i| InputRef {
            id: i.id.clone(),
            kind: i.kind.clone(),
        }),
        inputs_total: count(cfg.inputs.iter().filter(|i| i.enabled()).count()),
        inputs_up: count(inputs_up),
        outputs_total: count(outputs_enabled),
        outputs_running: count(outputs_running),
        // The analyzers of a stopped stream still hold the numbers of its last second.
        bitrate_bps: out_snap
            .as_ref()
            .filter(|_| !idle)
            .map_or(0, |s| s.bitrate_bps),
        input_bitrate_bps: in_snap
            .as_ref()
            .filter(|_| !idle)
            .map_or(0, |s| s.bitrate_bps),
        cc_errors: cc_total,
        cc_errors_1m: 0,
        scrambled: in_snap
            .as_ref()
            .or(out_snap.as_ref())
            .is_some_and(|s| s.scrambled),
        subtitles: out_snap
            .as_ref()
            .filter(|_| !idle)
            .is_some_and(|s| !convert::subtitle_tracks(s).is_empty()),
        ca,
        sessions,
        restarts: info.as_ref().map_or(0, |i| i.stats.restarts.get()),
        video_codec: out_snap
            .as_ref()
            .and_then(|s| s.psi.as_deref())
            .and_then(convert::psi_tree)
            .and_then(|tree| {
                tree.programs
                    .into_iter()
                    .flat_map(|p| p.streams)
                    .find(|es| es.kind == PidKind::Video)
                    .map(|es| es.codec)
            }),
        online_since_ms: None,
        spark: None,
        preview: preview_info(cfg, info.as_ref(), previews),
        quality: quality
            .and_then(|q| q.snapshot(&sid))
            .map(|s| crate::quality::badge(&s)),
        dvr: crate::dvr::badge(dvr, cfg),
        origin: None,
        derived: Vec::new(),
        transcode: None,
        part_of: None,
        role: None,
    };
    (row, cc_total)
}

/// The preview of a stream: its first enabled preview output, with the state the endpoint
/// reports (or, while the output is not running, what the output status says).
fn preview_info(
    cfg: &StreamConfig,
    info: Option<&StreamInfo>,
    previews: Option<&PreviewRegistry>,
) -> Option<PreviewInfo> {
    let output = cfg.outputs.iter().find_map(|o| match o {
        gammity_config::model::Output::Preview(p) if p.enabled => Some(p),
        _ => None,
    })?;
    let mode = match output.mode {
        // A relayed picture is fetched when somebody asks, whatever `mode` says.
        _ if output.source == gammity_config::model::PreviewSource::Link => PreviewMode::OnDemand,
        gammity_config::model::PreviewMode::Disabled => PreviewMode::Disabled,
        gammity_config::model::PreviewMode::OnDemand => PreviewMode::OnDemand,
        gammity_config::model::PreviewMode::Enabled => PreviewMode::Enabled,
    };
    let endpoint = previews.and_then(|p| {
        p.endpoint(
            &StreamId::new(&cfg.id),
            &gammity_core::OutputId::new(&output.id),
        )
    });
    let latest = endpoint.as_ref().and_then(|e| e.latest());
    let (state, reason) = match endpoint.as_ref().map(|e| e.state()) {
        Some(EpState::Disabled) => (PreviewState::Disabled, None),
        Some(EpState::Unavailable) => (PreviewState::Unavailable, None),
        Some(EpState::Waiting) => (PreviewState::Waiting, None),
        Some(EpState::Ready) => (PreviewState::Ready, None),
        Some(EpState::Error(e)) => (PreviewState::Error, Some(e)),
        None if mode == PreviewMode::Disabled => (PreviewState::Disabled, None),
        None => {
            let status = info.and_then(|i| {
                i.outputs
                    .iter()
                    .find(|o| o.id.as_str() == output.id)
                    .map(|o| o.status.borrow().clone())
            });
            match status {
                Some(gammity_core::OutputStatus::Unavailable { .. }) => {
                    (PreviewState::Unavailable, None)
                }
                Some(gammity_core::OutputStatus::Failed { reason }) => {
                    (PreviewState::Error, Some(reason))
                }
                _ => (PreviewState::Waiting, None),
            }
        }
    };
    Some(PreviewInfo {
        output: output.id.clone(),
        mode,
        state,
        reason,
        etag: latest.as_ref().map(|i| i.etag.clone()),
        time_ms: latest.as_ref().map(|i| i.time_ms),
    })
}

/// What changed between two ticks: sessions that were added, sessions whose numbers changed,
/// and ids that are gone. `None` when nothing changed. The age is not compared: it grows
/// every second and the dashboard counts it up itself.
fn diff_sessions(
    old: &BTreeMap<u64, SessionInfo>,
    new: &BTreeMap<u64, SessionInfo>,
) -> Option<(Vec<SessionInfo>, Vec<SessionInfo>, Vec<u64>)> {
    let mut added = Vec::new();
    let mut updated = Vec::new();
    for (id, now) in new {
        match old.get(id) {
            None => added.push(now.clone()),
            Some(was)
                if was.bytes_sent != now.bytes_sent
                    || was.bitrate_bps != now.bitrate_bps
                    || was.lag_events != now.lag_events
                    || was.dropped_chunks != now.dropped_chunks
                    // A new list of known clients relabels sessions that are already open.
                    || was.client != now.client
                    || was.client_claimed != now.client_claimed
                    // A GeoIP database that loaded after the session opened names its country.
                    || was.country != now.country =>
            {
                updated.push(now.clone());
            }
            Some(_) => {}
        }
    }
    let removed: Vec<u64> = old
        .keys()
        .filter(|id| !new.contains_key(id))
        .copied()
        .collect();
    (!added.is_empty() || !updated.is_empty() || !removed.is_empty())
        .then_some((added, updated, removed))
}

/// The reason of [`StreamState::NoInput`].
const NO_INPUT: &str = "no input: add one, or set a fallback";

/// Decides the overall state of a stream and the reason when it is an error.
fn stream_state(
    enabled: bool,
    rt: Option<&StreamRuntime>,
    info: Option<&StreamInfo>,
    out_onair: bool,
    in_onair: bool,
    has_active_input: bool,
    age: Duration,
) -> (StreamState, Option<String>) {
    if !enabled {
        return (StreamState::Off, None);
    }
    let Some(rt) = rt else {
        return (StreamState::Starting, None);
    };
    // No input configured and no fallback appended: waiting for its first input.
    if rt.inputs.is_empty() && !has_active_input {
        return (StreamState::NoInput, Some(NO_INPUT.to_owned()));
    }
    if let CoreStatus::Failed { reason } = &rt.status {
        return (StreamState::Error, Some(reason.clone()));
    }
    if out_onair {
        return (StreamState::Onair, None);
    }
    if info.is_none() || age < GRACE {
        return (StreamState::Starting, None);
    }
    let issue = if let Some(p) = rt.output_problems.first() {
        format!("output {} did not start: {}", p.id, p.reason)
    } else if !has_active_input {
        "no usable input".to_owned()
    } else if !in_onair {
        "no signal on the active input".to_owned()
    } else {
        "no valid output (PAT/PMT missing)".to_owned()
    };
    (StreamState::Error, Some(issue))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_and_unapplied_streams() {
        let (s, _) = stream_state(false, None, None, false, false, false, Duration::ZERO);
        assert_eq!(s, StreamState::Off);
        let (s, issue) = stream_state(true, None, None, false, false, false, Duration::ZERO);
        assert_eq!(s, StreamState::Starting);
        assert!(issue.is_none());
    }

    #[test]
    fn a_stream_without_inputs_is_no_input_not_an_error() {
        let rt = StreamRuntime {
            id: StreamId::new("s"),
            status: CoreStatus::Running,
            inputs: Vec::new(),
            output_analyzer: gammity_core::AnalyzerHandle::new(),
            output_problems: Vec::new(),
            warnings: Vec::new(),
            backup: gammity_core::BackupHandle::default(),
            scte35: None,
        };
        let (s, issue) = stream_state(
            true,
            Some(&rt),
            None,
            false,
            false,
            false,
            GRACE + Duration::from_secs(1),
        );
        assert_eq!(s, StreamState::NoInput);
        assert!(issue.unwrap().contains("no input"));
    }

    #[test]
    fn a_stalled_stream_reports_no_signal() {
        // A stalled input: the PSI carousel keeps the output analyzer fed, but the output
        // analyzer counts elementary-stream data only, so neither side is on air.
        let rt = StreamRuntime {
            id: StreamId::new("s"),
            status: CoreStatus::Running,
            inputs: Vec::new(),
            output_analyzer: gammity_core::AnalyzerHandle::new(),
            output_problems: Vec::new(),
            warnings: Vec::new(),
            backup: gammity_core::BackupHandle::default(),
            scte35: None,
        };
        let bus = gammity_core::StreamBusTx::new(16);
        let info = StreamInfo {
            id: StreamId::new("s"),
            meta: gammity_core::StreamMeta::default(),
            stats: Arc::default(),
            bus_stats: Arc::clone(bus.stats()),
            bus,
            psi: Arc::default(),
            outputs: Vec::new(),
        };
        let (s, issue) = stream_state(
            true,
            Some(&rt),
            Some(&info),
            false,
            false,
            true,
            GRACE + Duration::from_secs(1),
        );
        assert_eq!(s, StreamState::Error);
        assert_eq!(issue.as_deref(), Some("no signal on the active input"));
    }

    #[test]
    fn history_constants_are_sane() {
        assert_eq!(HISTORY, 60);
        assert_eq!(TICK, Duration::from_secs(1));
    }
}
