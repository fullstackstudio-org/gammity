//! The [`TranscoderManager`] (AD-35): one supervisor per transcoder that starts, feeds, reads,
//! watches and restarts its ffmpeg worker.
//!
//! Per transcoder the state machine is `idle -> starting -> running -> backoff -> running`,
//! plus `queued` (waiting for a process slot, `settings.transcoding.max_processes`), `failed`
//! (an error retrying will not fix: retried every 60 s and on a config change), `unavailable`
//! (no ffmpeg) and `disabled`.
//!
//! - **Demand.** Every rendition has a bus that lives as long as the rendition is configured,
//!   across worker restarts. A running `transcode` source holds a [`RenditionLease`]; while
//!   any rendition of a transcoder has a lease the worker runs, and it stops 5 s after the
//!   last lease is gone (transcoding on demand).
//! - **Start.** The source stream must be on air with a PMT; its tracks and service identity
//!   become the [`SourceFacts`] of the command builder. The unix listeners of the renditions
//!   are bound before ffmpeg starts (directory 0700); each accepts one connection within 10 s.
//! - **Feeding.** A pump task reads the source stream's bus and hands chunks to a bounded
//!   queue without ever waiting (lagged reads and a full queue are dropped and counted); a
//!   writer task writes the queue to ffmpeg's stdin. A write that does not finish within 2 s
//!   means ffmpeg stopped reading: it is killed. The pump passes every chunk through a
//!   [`TimelineRewriter`] first (before the overlay planes are added): ffmpeg keeps the source timestamps (`-copyts`) and stalls when
//!   they jump, so jumps (a looping file, an encoder restart) are folded into one continuous
//!   timeline and counted (`timeline_jumps`).
//! - **Reading.** Every rendition's socket is read through a `TsAligner` and published on the
//!   rendition bus without copying.
//! - **Watching.** stderr is read with a bounded line reader: `-progress` blocks give frame,
//!   fps and speed, the last 50 other lines are kept and logged at a limited rate. The worker
//!   is restarted when it exits, when no rendition delivers for 10 s while input flows, when
//!   the source's tracks change, on a config change and on request. A speed below 0.95 for
//!   30 s raises `transcoder_slow`.
//! - **Stopping.** SIGTERM to the process group, SIGKILL after 2 s, and the child is always
//!   awaited. The socket directory is removed after every run and the whole runtime
//!   directory is cleaned when the manager first uses it and at shutdown.
//! - **GPUs.** Before a worker starts, the [`GpuManager`] places the ladder by free sessions
//!   and memory (`device: "auto"`, `on_full`) and reserves its sessions; they are released when
//!   the worker has exited. A worker that dies with a device error marks the GPU `degraded`
//!   (event `gpu_degraded`) and is restarted on another GPU or on the CPU (task 13.6, AD-61).
//! - **Cold starts.** A worker that has not delivered yet is in its start phase: until its first
//!   output, at most `settings.transcoding.start_grace_s` (hardware pipelines; CUDA, VAAPI or
//!   QSV can take seconds to come up when many workers initialise at once) or
//!   [`Timing::start_grace_software`] (the CPU), the stdin stall, the output watchdog, the
//!   source-idle check and the accept timeout do not fire. Starts are paced per device:
//!   at most `settings.transcoding.max_concurrent_starts` workers per GPU are in their start
//!   phase at once (on the CPU at least one per core), [`Timing::start_spacing`] apart.
//!   Restart delays carry jitter (between half and all of the backoff delay), so a herd that
//!   failed together does not come back together.
//! - **Containment.** A panic in a transcoder's supervisor is caught; its worker is killed
//!   with it and the supervisor starts again after a short pause.

use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use arc_swap::ArcSwap;
use bytes::{Bytes, BytesMut};
use gammity_config::model::{Config, Input, Transcoder};
use gammity_core::capture::{CaptureAudio, CaptureReport, CaptureVideo};
use gammity_core::{
    Backoff, BusRx, BusTx, RecvError, RestartPolicy, StreamEvent, StreamEventKind, StreamEvents,
    StreamId, TsChunk,
};
use gammity_ts::aligner::{Aligned, TsAligner};
use gammity_ts::timeline::TimelineRewriter;

use crate::normalize::{Layout, Normalizer, SilenceCodec};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixListener;
use tokio::sync::{Notify, mpsc, watch};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::capture::av::AvTracker;
use crate::capture::locks::{DeviceLock, DeviceLocks};
use crate::capture::stderr::{Line as CaptureLine, StderrParser};
use crate::capture::{self, CaptureSpec};
use crate::command::{
    BuildNote, BuildRequest, FfmpegCommand, MAX_SOCKET_PATH, OutputTarget, SourceFacts,
};
use crate::gpu::{FaultKind, GpuManager, PlaceError, Reservation, UsageSources};
use crate::overlay::{OverlayState, TextError};
use crate::probe::{Capabilities, ProbeCache, ProbeOptions};
use crate::profile::{ResolvedTranscoder, resolve};
use crate::source::{SourceLookup, SourceView};
use crate::stats::{
    Progress, RenditionStats, RenditionStatus, StatusLock, TranscoderState, TranscoderStats,
    TranscoderStatus, now_ms,
};
use crate::worker::{LaunchError, LaunchRequest, Launcher, LineReader, WorkerProcess};

/// Capacity of a rendition bus, in chunks.
pub const RENDITION_BUS_CAPACITY: usize = 1024;
/// Chunks the feeder queues for ffmpeg's stdin before it drops.
const FEED_QUEUE: usize = 1024;
/// Read buffer of a rendition socket.
const READ_BUF: usize = 16 * 1024;
/// Most stderr lines logged per transcoder in a [`LOG_WINDOW`].
const LOG_BURST: u32 = 10;
/// Window of the stderr log rate limit.
const LOG_WINDOW: Duration = Duration::from_secs(10);
/// How long the stderr of an ended worker is read for its last lines.
const STDERR_DRAIN: Duration = Duration::from_millis(500);
/// Pause before a supervisor that panicked starts again.
const PANIC_PAUSE: Duration = Duration::from_secs(1);
/// How long [`TranscoderManager::shutdown`] waits for the supervisors.
const SHUTDOWN_WAIT: Duration = Duration::from_secs(5);
/// Longest suffix the manager adds to the runtime directory: `/<16 hex>/<3 digits>.sock`.
/// Checks in a row (one a second) that the main input must show another track layout before
/// the worker is rebuilt for it (task 13.12): the stream's PSI snapshot lags a failover a little.
const LAYOUT_CHANGE_CHECKS: u32 = 3;
/// Longest the render of AC-3/E-AC-3 silence may take.
const SILENCE_RENDER_TIMEOUT: Duration = Duration::from_secs(10);
const SOCKET_SUFFIX: usize = 1 + 16 + 1 + 3 + 5;

/// The times the supervisors work with. [`Timing::default`] is what AD-35 specifies; tests
/// shorten them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Timing {
    /// A worker without demand stops after this long.
    pub linger: Duration,
    /// Each rendition socket must be connected within this time after the start.
    pub accept_timeout: Duration,
    /// A stdin write that takes longer means ffmpeg stopped reading.
    pub stdin_stall: Duration,
    /// No output on any rendition for this long while input flows restarts the worker.
    pub output_watchdog: Duration,
    /// No input for this long stops the worker until the source is back.
    pub source_idle: Duration,
    /// Restart delays (first, doubling, maximum; reset after a long enough run).
    pub backoff: RestartPolicy,
    /// `failed` and `unavailable` are retried after this long.
    pub retry_failed: Duration,
    /// Time between SIGTERM and SIGKILL.
    pub stop_grace: Duration,
    /// A speed below `slow_speed` for this long raises `transcoder_slow`.
    pub slow_after: Duration,
    /// See `slow_after`.
    pub slow_speed: f64,
    /// How often a supervisor looks at its worker.
    pub tick: Duration,
    /// The start grace of a software worker (a hardware worker gets
    /// `settings.transcoding.start_grace_s`): until its first output, at most this long, the
    /// stdin stall and the other watchdogs do not fire.
    pub start_grace_software: Duration,
    /// Least time between two worker starts on the same device.
    pub start_spacing: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            linger: Duration::from_secs(5),
            accept_timeout: Duration::from_secs(10),
            stdin_stall: Duration::from_secs(2),
            output_watchdog: Duration::from_secs(10),
            source_idle: Duration::from_secs(10),
            backoff: RestartPolicy::default(),
            retry_failed: Duration::from_secs(60),
            stop_grace: Duration::from_secs(2),
            slow_after: Duration::from_secs(30),
            slow_speed: 0.95,
            tick: Duration::from_millis(250),
            start_grace_software: Duration::from_secs(5),
            start_spacing: Duration::from_millis(250),
        }
    }
}

/// What the manager is built with.
#[derive(Debug, Clone)]
pub struct ManagerOptions {
    /// Starts the workers.
    pub launcher: Arc<dyn Launcher>,
    /// Finds the source streams.
    pub sources: Arc<dyn SourceLookup>,
    /// Receives `transcoder_down`, `transcoder_up` and `transcoder_slow`.
    pub events: Option<StreamEvents>,
    /// The supervisors run on this tracker.
    pub tracker: TaskTracker,
    /// The times; see [`Timing`].
    pub timing: Timing,
    /// Fixed capabilities instead of probing ffmpeg (tests).
    pub capabilities: Option<Arc<Capabilities>>,
    /// The GPU table (tests pass one with a short degraded period); `None`: a new one.
    pub gpus: Option<GpuManager>,
    /// How often the GPU usage is read (`None`: never).
    pub gpu_poll: Option<Duration>,
    /// Runs the ffmpeg commands that render the fallbacks of inline streams (AD-75a).
    pub fallback_runner: Arc<dyn crate::fallback::FallbackRunner>,
    /// Fetches fallback pictures given as `url` (AD-75a); without one they cannot be used.
    pub picture_fetcher: Arc<dyn crate::fallback::PictureFetcher>,
}

impl ManagerOptions {
    /// Options with real ffmpeg processes and the default times.
    #[must_use]
    pub fn new(sources: Arc<dyn SourceLookup>, tracker: TaskTracker) -> Self {
        Self {
            launcher: Arc::new(crate::worker::FfmpegLauncher),
            sources,
            events: None,
            tracker,
            timing: Timing::default(),
            capabilities: None,
            gpus: None,
            gpu_poll: Some(crate::gpu::POLL_INTERVAL),
            fallback_runner: Arc::new(crate::fallback::FfmpegRunner),
            picture_fetcher: Arc::new(crate::fallback::NoPictureFetcher),
        }
    }
}

/// Why a rendition cannot be subscribed to.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SubscribeError {
    /// No transcoder with this id.
    #[error("there is no transcoder {0:?}")]
    UnknownTranscoder(String),
    /// The transcoder has no rendition with this id.
    #[error("transcoder {transcoder:?} has no rendition {rendition:?}")]
    UnknownRendition {
        /// The transcoder.
        transcoder: String,
        /// The rendition.
        rendition: String,
    },
}

/// Why [`TranscoderManager::set_burn_text`] failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BurnTextError {
    /// No transcoder has this id.
    #[error("transcoder {0:?} does not exist")]
    NoTranscoder(String),
    /// The burn-in or the text is not usable.
    #[error(transparent)]
    Text(#[from] TextError),
}

/// Node settings every worker uses.
#[derive(Debug, Clone, PartialEq)]
struct Settings {
    probe: ProbeOptions,
    run_dir: PathBuf,
    /// `settings.data_dir`: logos and fonts of the overlays live below it.
    data_dir: PathBuf,
    nice: u32,
}

/// What a transcoder should be, from the config.
#[derive(Debug, Clone, PartialEq)]
struct Desired {
    enabled: bool,
    source: String,
    /// The device a capture input reads (AD-74); `None` for a transcoder of a stream.
    capture: Option<CaptureSpec>,
    resolved: Result<ResolvedTranscoder, String>,
    settings: Arc<Settings>,
}

/// One rendition: its bus and who reads it.
#[derive(Debug)]
struct RenditionSlot {
    id: String,
    bus: BusTx,
    demand: Arc<AtomicUsize>,
    stats: Arc<RenditionStats>,
    /// The continuity counters of the rendition, carried from one worker to the next.
    counters: Arc<Mutex<crate::mark::RenditionCounters>>,
}

/// State of one transcoder shared by its supervisor, the leases and the API.
#[derive(Debug)]
struct Shared {
    id: String,
    renditions: ArcSwap<Vec<Arc<RenditionSlot>>>,
    demand: Notify,
    restart: Notify,
    status: StatusLock,
    stats: TranscoderStats,
    desired: ArcSwap<Desired>,
    /// The texts of the burn-ins the API can change (task 13.7).
    overlay: Arc<OverlayState>,
    /// The track layout of the renditions (task 13.12): the source stream's id and the
    /// program of its main input. Kept across worker runs, so a run that starts while the
    /// source is on a fallback still presents the main's tracks.
    layout: Mutex<Option<(String, Layout)>>,
    /// AC-3/E-AC-3 silence rendered by ffmpeg, by codec and channel count.
    silence: Mutex<HashMap<(SilenceCodec, bool), Vec<u8>>>,
    /// What a capture input knows about its device (AD-74).
    capture: Mutex<CaptureLive>,
}

/// The device facts of a capture input that outlive a worker run.
#[derive(Debug, Default)]
struct CaptureLive {
    /// The node the configured path resolves to.
    resolved: Option<String>,
    /// The kernel's name for the device.
    device_name: Option<String>,
    /// The negotiated video format of the latest run.
    video: Option<CaptureVideo>,
    /// The negotiated audio format of the latest run.
    audio: Option<CaptureAudio>,
}

impl Shared {
    fn demand(&self) -> usize {
        self.renditions
            .load()
            .iter()
            .map(|r| r.demand.load(Ordering::Relaxed))
            .sum()
    }

    fn set_state(&self, state: TranscoderState, reason: Option<String>) {
        let mut cell = self.status.lock();
        if cell.state != state || cell.reason != reason {
            if cell.state != state {
                tracing::debug!(transcoder = %self.id, from = cell.state.as_str(), to = state.as_str(), "transcoder state");
            }
            cell.state = state;
            cell.reason = reason;
            cell.since_ms = now_ms();
        }
        if state != TranscoderState::Backoff
            && state != TranscoderState::Failed
            && state != TranscoderState::Unavailable
            && state != TranscoderState::WaitingForDevice
        {
            cell.retry_at_ms = None;
        }
    }

    fn set_retry(&self, state: TranscoderState, reason: String, delay: Duration) {
        self.set_state(state, Some(reason));
        self.status.lock().retry_at_ms =
            Some(now_ms().saturating_add(u64::try_from(delay.as_millis()).unwrap_or(u64::MAX)));
    }
}

/// A running `transcode` source's hold on a rendition: the receiver of the rendition bus.
/// While it exists the rendition has demand.
#[derive(Debug)]
pub struct RenditionLease {
    rx: BusRx,
    demand: Arc<AtomicUsize>,
    shared: Arc<Shared>,
}

impl RenditionLease {
    /// The next chunk of the rendition. Cancel-safe.
    ///
    /// # Errors
    /// [`RecvError::Lagged`] after missed chunks; [`RecvError::Closed`] when the rendition
    /// was removed from the config.
    pub async fn recv(&mut self) -> Result<TsChunk, RecvError> {
        self.rx.recv().await
    }
}

impl Drop for RenditionLease {
    fn drop(&mut self) {
        self.demand.fetch_sub(1, Ordering::Relaxed);
        self.shared.demand.notify_one();
    }
}

/// The process slots of `settings.transcoding.max_processes`. Live workers and fallback
/// renders (AD-75a) share the limit, but a live worker never waits for a render: a render
/// starts only while `workers + renders` is below the limit, and a worker only looks at the
/// workers (it may run beside a render that took the last slot; the render is short).
#[derive(Debug)]
struct Slots {
    state: Mutex<SlotState>,
}

#[derive(Debug, Clone, Copy)]
struct SlotState {
    workers: usize,
    renders: usize,
    limit: usize,
}

impl Slots {
    fn new(limit: usize) -> Self {
        Self {
            state: Mutex::new(SlotState {
                workers: 0,
                renders: 0,
                limit,
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, SlotState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A slot for a live worker: renders do not count.
    fn try_acquire(self: &Arc<Self>) -> Option<SlotGuard> {
        let mut s = self.lock();
        if s.workers < s.limit {
            s.workers += 1;
            Some(SlotGuard(Arc::clone(self), false))
        } else {
            None
        }
    }

    /// A slot for a fallback render: only a slot that is free of workers and renders.
    fn try_acquire_render(self: &Arc<Self>) -> Option<SlotGuard> {
        let mut s = self.lock();
        if s.workers + s.renders < s.limit {
            s.renders += 1;
            Some(SlotGuard(Arc::clone(self), true))
        } else {
            None
        }
    }

    fn set_limit(&self, limit: usize) {
        self.lock().limit = limit.max(1);
    }

    fn in_use(&self) -> usize {
        self.lock().workers
    }
}

/// The process slots as the fallback renderer takes them.
#[derive(Debug)]
struct RenderSlotsOf(Arc<Slots>);

impl crate::fallback::RenderSlots for RenderSlotsOf {
    fn try_acquire(&self) -> Option<Box<dyn Send>> {
        self.0
            .try_acquire_render()
            .map(|slot| Box::new(slot) as Box<dyn Send>)
    }
}

/// One taken process slot (`true`: of a render); released on drop.
#[derive(Debug)]
struct SlotGuard(Arc<Slots>, bool);

impl Drop for SlotGuard {
    fn drop(&mut self) {
        let mut s = self.0.lock();
        if self.1 {
            s.renders = s.renders.saturating_sub(1);
        } else {
            s.workers = s.workers.saturating_sub(1);
        }
    }
}

/// The device key of the CPU in the [`StartPacer`].
const CPU_DEVICE: &str = "cpu";

/// Start pacing (`settings.transcoding.max_concurrent_starts`): how many workers per device
/// are in their start phase (launched, not delivering yet) and when the last one started.
/// A cold start of many hardware workers would otherwise initialise CUDA (or VAAPI, QSV) many
/// times at once, which takes so long that the workers stall and restart in a loop.
#[derive(Debug)]
struct StartPacer {
    state: Mutex<PacerState>,
}

#[derive(Debug)]
struct PacerState {
    /// Starting workers per GPU.
    gpu_limit: usize,
    /// Starting workers on the CPU.
    cpu_limit: usize,
    /// Per device: `(starting workers, the latest start)`.
    devices: HashMap<String, (usize, Option<Instant>)>,
}

impl StartPacer {
    fn new(limit: usize) -> Self {
        let pacer = Self {
            state: Mutex::new(PacerState {
                gpu_limit: 1,
                cpu_limit: 1,
                devices: HashMap::new(),
            }),
        };
        pacer.set_limit(limit);
        pacer
    }

    fn lock(&self) -> MutexGuard<'_, PacerState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `limit` workers per GPU; on the CPU at least one per core.
    fn set_limit(&self, limit: usize) {
        let cores = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
        let mut s = self.lock();
        s.gpu_limit = limit.max(1);
        s.cpu_limit = limit.max(cores).max(1);
    }

    /// A start on every device of `devices` (none: the CPU), or the device that is busy: it
    /// has its limit of starting workers, or started one less than `spacing` ago.
    fn try_acquire(
        self: &Arc<Self>,
        devices: &[String],
        spacing: Duration,
    ) -> Result<StartPermit, String> {
        let keys: Vec<String> = if devices.is_empty() {
            vec![CPU_DEVICE.to_owned()]
        } else {
            devices.to_vec()
        };
        let mut s = self.lock();
        for key in &keys {
            let limit = if key == CPU_DEVICE {
                s.cpu_limit
            } else {
                s.gpu_limit
            };
            if let Some((starting, last)) = s.devices.get(key)
                && (*starting >= limit || last.is_some_and(|t| t.elapsed() < spacing))
            {
                return Err(key.clone());
            }
        }
        let now = Instant::now();
        for key in &keys {
            let entry = s.devices.entry(key.clone()).or_insert((0, None));
            entry.0 += 1;
            entry.1 = Some(now);
        }
        Ok(StartPermit {
            pacer: Arc::clone(self),
            keys,
        })
    }
}

/// A worker's place in the [`StartPacer`]; given back on drop (when the worker delivers, its
/// start grace is over or the run ends).
#[derive(Debug)]
struct StartPermit {
    pacer: Arc<StartPacer>,
    keys: Vec<String>,
}

impl Drop for StartPermit {
    fn drop(&mut self) {
        let mut s = self.pacer.lock();
        for key in &self.keys {
            if let Some(entry) = s.devices.get_mut(key) {
                entry.0 = entry.0.saturating_sub(1);
            }
        }
    }
}

/// A small pseudo-random source for the restart jitter (splitmix64), seeded per supervisor.
#[derive(Debug)]
struct Jitter(u64);

impl Jitter {
    fn new(id: &str) -> Self {
        use std::hash::{BuildHasher, Hasher};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write(id.as_bytes());
        h.write_u64(SEQ.fetch_add(1, Ordering::Relaxed));
        h.write_u128(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos()),
        );
        Self(h.finish())
    }

    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Between half of `delay` and all of it, evenly spread ("equal jitter"): never longer
    /// than the backoff asks for, and workers that failed together restart apart.
    fn spread(&mut self, delay: Duration) -> Duration {
        let half = delay / 2;
        let span = u64::try_from(delay.saturating_sub(half).as_nanos()).unwrap_or(u64::MAX);
        if span == 0 {
            return delay;
        }
        half + Duration::from_nanos(self.next() % span.saturating_add(1))
    }
}

#[derive(Debug)]
struct Entry {
    shared: Arc<Shared>,
    desired: watch::Sender<Arc<Desired>>,
    cancel: CancellationToken,
    task: Option<tokio::task::JoinHandle<()>>,
}

#[derive(Debug)]
struct Inner {
    launcher: Arc<dyn Launcher>,
    sources: Arc<dyn SourceLookup>,
    events: Option<StreamEvents>,
    tracker: TaskTracker,
    timing: Timing,
    capabilities: Option<Arc<Capabilities>>,
    probe: Mutex<ProbeCache>,
    gpus: GpuManager,
    gpu_poll: Option<Duration>,
    gpu_sources: Arc<Mutex<UsageSources>>,
    poller_started: AtomicBool,
    probe_started: AtomicBool,
    /// The `settings.ffmpeg_path` of the last [`TranscoderManager::apply`], for re-detection.
    ffmpeg_path: Mutex<Option<String>>,
    entries: Mutex<HashMap<String, Entry>>,
    slots: Arc<Slots>,
    /// Start pacing per device (`settings.transcoding.max_concurrent_starts`).
    pacer: Arc<StartPacer>,
    /// `settings.transcoding.start_grace_s` in milliseconds: the start grace of a hardware
    /// worker.
    start_grace_hw_ms: AtomicU64,
    /// Runtime directories already cleaned by this manager.
    cleaned: Mutex<Vec<PathBuf>>,
    seq: AtomicU64,
    /// The capture devices the running workers hold (AD-74).
    locks: DeviceLocks,
    /// The fallbacks of the renditions of inline streams (AD-75a).
    fallback: crate::fallback::FallbackRenderer,
    cancel: CancellationToken,
}

impl Inner {
    fn entries(&self) -> MutexGuard<'_, HashMap<String, Entry>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn probe_cache(&self) -> ProbeCache {
        self.probe
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    async fn capabilities(&self, opts: &ProbeOptions) -> Arc<Capabilities> {
        match &self.capabilities {
            Some(caps) => Arc::clone(caps),
            None => self.probe_cache().get(opts.clone()).await,
        }
    }

    fn emit(&self, kind: StreamEventKind, source: &str, transcoder: &str, reason: String) {
        if let Some(events) = &self.events {
            events.send(StreamEvent {
                stream: StreamId::new(source),
                kind,
                input: Some(transcoder.to_owned()),
                from: None,
                reason,
                at_ms: now_ms(),
                switch: None,
            });
        }
    }
}

/// The transcoders of this node. Cheap to clone; clones share state. Owned by the binary like
/// the adapter manager; see the module docs.
#[derive(Debug, Clone)]
pub struct TranscoderManager {
    inner: Arc<Inner>,
}

impl TranscoderManager {
    /// A manager with no transcoders.
    #[must_use]
    pub fn new(options: ManagerOptions) -> Self {
        let cancel = CancellationToken::new();
        let slots = Arc::new(Slots::new(8));
        // A render runs in a process slot like a worker (`max_processes`).
        let fallback = crate::fallback::FallbackRenderer::new(
            options.fallback_runner,
            options.tracker.clone(),
            cancel.child_token(),
        )
        .with_fetcher(options.picture_fetcher)
        .with_slots(Arc::new(RenderSlotsOf(Arc::clone(&slots))));
        Self {
            inner: Arc::new(Inner {
                launcher: options.launcher,
                sources: options.sources,
                events: options.events,
                tracker: options.tracker,
                timing: options.timing,
                capabilities: options.capabilities,
                probe: Mutex::new(ProbeCache::new()),
                gpus: options.gpus.unwrap_or_default(),
                gpu_poll: options.gpu_poll,
                gpu_sources: Arc::new(Mutex::new(UsageSources::from_probe(&ProbeOptions::detect(
                    None,
                )))),
                poller_started: AtomicBool::new(false),
                probe_started: AtomicBool::new(false),
                ffmpeg_path: Mutex::new(None),
                entries: Mutex::new(HashMap::new()),
                slots,
                pacer: Arc::new(StartPacer::new(4)),
                start_grace_hw_ms: AtomicU64::new(30_000),
                cleaned: Mutex::new(Vec::new()),
                seq: AtomicU64::new(0),
                locks: DeviceLocks::default(),
                fallback,
                cancel,
            }),
        }
    }

    /// The rendered fallback loop of `rendition` of `transcoder` (AD-75a), when it is ready.
    #[must_use]
    pub fn fallback_file(&self, transcoder: &str, rendition: &str) -> Option<PathBuf> {
        self.inner.fallback.file(transcoder, rendition)
    }

    /// The GPU table: devices, limits, sessions, usage and degraded marks.
    #[must_use]
    pub fn gpus(&self) -> &GpuManager {
        &self.inner.gpus
    }

    /// The capabilities the workers of this node use: the fixed ones of the options, else the
    /// cached probe. Never waits (`None` while the probe runs or before it was started).
    #[must_use]
    pub fn capabilities_now(&self) -> Option<Arc<Capabilities>> {
        match &self.inner.capabilities {
            Some(caps) => Some(Arc::clone(caps)),
            None => self.inner.probe_cache().try_cached(),
        }
    }

    /// Starts the capability probe in the background when none has run (a node of a cluster
    /// reports what it can do before any transcoder asks for it). Returns at once.
    pub fn start_probe(&self, ffmpeg_path: Option<&str>) {
        if self.inner.capabilities.is_some()
            || self.inner.probe_started.swap(true, Ordering::Relaxed)
        {
            return;
        }
        let cache = self.inner.probe_cache();
        let opts = ProbeOptions::detect(ffmpeg_path);
        self.inner.tracker.spawn(async move {
            cache.get(opts).await;
        });
    }

    /// What this node tells its cluster about transcoding (task 15.8), `None` until the
    /// capability probe has run. Syncs the GPU table with the probe first, so a node that has
    /// not started a transcoder yet reports its GPUs too.
    #[must_use]
    pub fn node_report(&self) -> Option<crate::report::NodeReport> {
        let caps = self.capabilities_now()?;
        self.inner.gpus.sync(&caps);
        let shared: Vec<Arc<Shared>> = self
            .inner
            .entries()
            .values()
            .map(|e| Arc::clone(&e.shared))
            .collect();
        let jobs: Vec<crate::report::JobInput> = shared
            .iter()
            .filter_map(|s| {
                let desired = s.desired.load_full();
                let resolved = desired.resolved.as_ref().ok()?;
                let cell = s.status.lock();
                let renditions = resolved
                    .renditions
                    .iter()
                    .map(|r| {
                        let encoder = cell
                            .rendition_info
                            .iter()
                            .find(|(id, ..)| *id == r.id)
                            .and_then(|(_, e, _)| e.clone());
                        (r.clone(), encoder)
                    })
                    .collect();
                Some(crate::report::JobInput {
                    id: s.id.clone(),
                    state: cell.state,
                    hw: resolved.hw,
                    renditions,
                    holds: self.inner.gpus.holds_of(&s.id),
                })
            })
            .collect();
        Some(crate::report::build(
            &caps,
            &self.inner.gpus.snapshot(),
            self.inner.gpus.any_degraded(),
            &jobs,
        ))
    }

    /// Shares the capability probe with the API (`GET /transcoding/capabilities`), so a
    /// refresh there is what the workers use.
    pub fn set_probe_cache(&self, cache: ProbeCache) {
        *self
            .inner
            .probe
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = cache;
    }

    /// Looks for `ffmpeg` again for the workers that were set up without one (it can be
    /// installed while gammity runs), with the `settings.ffmpeg_path` of the last
    /// [`TranscoderManager::apply`]. Workers that find it are woken: they probe and start
    /// without waiting for a config change. Returns whether any worker was updated.
    pub fn redetect_ffmpeg(&self) -> bool {
        let setting = self
            .inner
            .ffmpeg_path
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let fresh = ProbeOptions::detect(setting.as_deref());
        if fresh.ffmpeg.is_none() {
            return false;
        }
        let mut changed = false;
        for entry in self.inner.entries().values() {
            let current = entry.shared.desired.load_full();
            if current.settings.probe.ffmpeg.is_some() {
                continue;
            }
            let desired = Arc::new(Desired {
                settings: Arc::new(Settings {
                    probe: fresh.clone(),
                    ..(*current.settings).clone()
                }),
                ..(*current).clone()
            });
            entry.shared.desired.store(Arc::clone(&desired));
            entry.desired.send_replace(desired);
            changed = true;
        }
        if changed {
            tracing::info!("ffmpeg found: the transcoders that waited for it start now");
            *self
                .inner
                .gpu_sources
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = UsageSources::from_probe(&fresh);
        }
        changed
    }

    /// Brings the transcoders in line with `config`. `data_dir` holds the runtime directory
    /// of the sockets. New transcoders start supervising, removed ones stop, changed ones
    /// restart their worker (if it runs); rendition buses of unchanged renditions stay.
    pub fn apply(&self, config: &Config, data_dir: &Path) {
        let t = &config.settings.transcoding;
        self.inner
            .slots
            .set_limit(usize::try_from(t.max_processes).unwrap_or(usize::MAX));
        self.inner
            .pacer
            .set_limit(usize::try_from(t.max_concurrent_starts).unwrap_or(usize::MAX));
        self.inner.start_grace_hw_ms.store(
            u64::from(t.start_grace_s).saturating_mul(1000),
            Ordering::Relaxed,
        );
        *self
            .inner
            .ffmpeg_path
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = config.settings.ffmpeg_path.clone();
        let run_dir = socket_base(data_dir);
        self.clean_once(&run_dir);
        let settings = Arc::new(Settings {
            probe: ProbeOptions::detect(config.settings.ffmpeg_path.as_deref()),
            run_dir,
            data_dir: data_dir.to_path_buf(),
            nice: t.nice.min(19),
        });
        self.inner.gpus.set_limits(&t.gpus);
        *self
            .inner
            .gpu_sources
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = UsageSources::from_probe(&settings.probe);
        if let Some(every) = self.inner.gpu_poll
            && !self.inner.poller_started.swap(true, Ordering::Relaxed)
        {
            self.inner.tracker.spawn(self.inner.gpus.clone().run_poller(
                Arc::clone(&self.inner.gpu_sources),
                every,
                self.inner.cancel.child_token(),
            ));
        }
        // The fallbacks of the renditions of inline streams (AD-75a).
        self.inner.fallback.configure(
            config
                .streams
                .iter()
                .flat_map(|s| s.inputs.iter())
                .filter_map(|i| match i {
                    Input::Fallback(f) if f.enabled => {
                        Some((f.transcoder.clone(), f.rendition.clone(), f.source.clone()))
                    }
                    _ => None,
                })
                .collect(),
        );
        let mut entries = self.inner.entries();
        let mut keep = Vec::new();
        // The transcoders of the config, and one per capture input (AD-74): a capture input is
        // a transcoder whose source is a device.
        let mut items: Vec<(Cow<'_, Transcoder>, Option<CaptureSpec>)> = config
            .transcoders
            .iter()
            .map(|t| (Cow::Borrowed(t), None))
            .collect();
        for stream in &config.streams {
            for input in &stream.inputs {
                if let Input::Capture(c) = input {
                    items.push((
                        Cow::Owned(c.as_transcoder(&stream.id, config)),
                        Some(CaptureSpec::from_input(&stream.id, c)),
                    ));
                }
            }
        }
        for (tc, capture) in &items {
            keep.push(tc.id.clone());
            let resolved = resolve(config, tc).map_err(|e| e.to_string());
            let ids: Option<Vec<String>> = resolved
                .as_ref()
                .ok()
                .map(|r| r.renditions.iter().map(|r| r.id.clone()).collect());
            let text_defaults = resolved
                .as_ref()
                .map(crate::overlay::plan::text_defaults)
                .unwrap_or_default();
            let desired = Arc::new(Desired {
                enabled: tc.enabled,
                source: tc.source.clone(),
                capture: capture.clone(),
                resolved,
                settings: Arc::clone(&settings),
            });
            match entries.get_mut(&tc.id) {
                Some(entry) => {
                    entry.shared.overlay.configure(text_defaults);
                    if let Some(ids) = &ids {
                        update_renditions(&entry.shared, ids);
                    }
                    entry.shared.desired.store(Arc::clone(&desired));
                    entry.desired.send_if_modified(|d| {
                        if **d == *desired {
                            false
                        } else {
                            *d = desired;
                            true
                        }
                    });
                }
                None => {
                    let shared = Arc::new(Shared {
                        id: tc.id.clone(),
                        renditions: ArcSwap::from_pointee(Vec::new()),
                        demand: Notify::new(),
                        restart: Notify::new(),
                        status: StatusLock::default(),
                        stats: TranscoderStats::default(),
                        desired: ArcSwap::new(Arc::clone(&desired)),
                        overlay: OverlayState::new(),
                        layout: Mutex::new(None),
                        silence: Mutex::new(HashMap::new()),
                        capture: Mutex::new(CaptureLive::default()),
                    });
                    shared.overlay.configure(text_defaults);
                    update_renditions(&shared, ids.as_deref().unwrap_or_default());
                    let (tx, rx) = watch::channel(desired);
                    let cancel = self.inner.cancel.child_token();
                    let task = self.inner.tracker.spawn(supervise(
                        Arc::clone(&self.inner),
                        Arc::clone(&shared),
                        rx,
                        cancel.clone(),
                    ));
                    entries.insert(
                        tc.id.clone(),
                        Entry {
                            shared,
                            desired: tx,
                            cancel,
                            task: Some(task),
                        },
                    );
                }
            }
        }
        let removed: Vec<String> = entries
            .keys()
            .filter(|id| !keep.contains(id))
            .cloned()
            .collect();
        for id in removed {
            if let Some(entry) = entries.remove(&id) {
                entry.cancel.cancel();
                // The buses close: the `transcode` sources of the removed renditions end.
                entry.shared.renditions.store(Arc::new(Vec::new()));
                tracing::info!(transcoder = %id, "transcoder removed");
            }
        }
    }

    /// Removes everything in a runtime directory the first time this manager uses it (sockets
    /// a previous process left), and creates it with mode 0700.
    fn clean_once(&self, dir: &Path) {
        let mut cleaned = self
            .inner
            .cleaned
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if cleaned.iter().any(|d| d == dir) {
            return;
        }
        cleaned.push(dir.to_owned());
        let _ = std::fs::remove_dir_all(dir);
        if let Err(e) = create_private_dir(dir) {
            tracing::warn!(dir = %dir.display(), error = %e, "cannot create the transcoder socket directory");
        }
    }

    /// Subscribes to a rendition: the `transcode` source of a stream calls this when it starts.
    ///
    /// # Errors
    /// [`SubscribeError`] when the transcoder or rendition does not exist.
    pub fn subscribe(
        &self,
        transcoder: &str,
        rendition: &str,
    ) -> Result<RenditionLease, SubscribeError> {
        let shared = self
            .inner
            .entries()
            .get(transcoder)
            .map(|e| Arc::clone(&e.shared))
            .ok_or_else(|| SubscribeError::UnknownTranscoder(transcoder.to_owned()))?;
        let slot = shared
            .renditions
            .load()
            .iter()
            .find(|r| r.id == rendition)
            .cloned()
            .ok_or_else(|| SubscribeError::UnknownRendition {
                transcoder: transcoder.to_owned(),
                rendition: rendition.to_owned(),
            })?;
        slot.demand.fetch_add(1, Ordering::Relaxed);
        shared.demand.notify_one();
        Ok(RenditionLease {
            rx: slot.bus.subscribe(),
            demand: Arc::clone(&slot.demand),
            shared,
        })
    }

    /// Changes the text of the burn-in `name` of transcoder `id` while its worker runs; shown
    /// within a tenth of a second and kept while the configured text stays the same (task
    /// 13.7). Writes nothing to the config.
    ///
    /// # Errors
    /// [`BurnTextError`] for an unknown transcoder or burn-in, or an unusable text.
    pub fn set_burn_text(&self, id: &str, name: &str, text: &str) -> Result<(), BurnTextError> {
        let overlay = self
            .inner
            .entries()
            .get(id)
            .map(|e| Arc::clone(&e.shared.overlay))
            .ok_or_else(|| BurnTextError::NoTranscoder(id.to_owned()))?;
        overlay.set_text(name, text).map_err(BurnTextError::Text)
    }

    /// The text burn-ins of transcoder `id` with their current text and whether the API
    /// changed them.
    #[must_use]
    pub fn burn_texts(&self, id: &str) -> Option<Vec<(String, String, bool)>> {
        let overlay = self
            .inner
            .entries()
            .get(id)
            .map(|e| Arc::clone(&e.shared.overlay))?;
        Some(overlay.texts())
    }

    /// Restarts the worker of `id` now (also out of `backoff`, `failed` or `unavailable`).
    /// Returns false when there is no such transcoder.
    pub fn restart(&self, id: &str) -> bool {
        match self.inner.entries().get(id) {
            Some(e) => {
                e.shared.restart.notify_one();
                true
            }
            None => false,
        }
    }

    /// The capture devices the running workers hold, for the discovery listing and for the
    /// lock the workers take before they start.
    #[must_use]
    pub fn device_locks(&self) -> &DeviceLocks {
        &self.inner.locks
    }

    /// The state and figures of capture input `id` (`capture:<stream>:<input>`); `None` for
    /// anything that is not a capture input.
    #[must_use]
    pub fn capture_report(&self, id: &str) -> Option<CaptureReport> {
        let shared = self
            .inner
            .entries()
            .get(id)
            .map(|e| Arc::clone(&e.shared))?;
        Some(report_of(&shared))
    }

    /// The status of one transcoder.
    #[must_use]
    pub fn status(&self, id: &str) -> Option<TranscoderStatus> {
        let shared = self
            .inner
            .entries()
            .get(id)
            .map(|e| Arc::clone(&e.shared))?;
        Some(status_of(&shared, &self.inner.fallback))
    }

    /// The status of every transcoder, by id.
    #[must_use]
    pub fn list(&self) -> Vec<TranscoderStatus> {
        let shared: Vec<Arc<Shared>> = self
            .inner
            .entries()
            .values()
            .map(|e| Arc::clone(&e.shared))
            .collect();
        let mut out: Vec<TranscoderStatus> = shared
            .iter()
            .map(|s| status_of(s, &self.inner.fallback))
            .collect();
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out
    }

    /// Worker processes running (holding a process slot) right now.
    #[must_use]
    pub fn processes(&self) -> usize {
        self.inner.slots.in_use()
    }

    /// Stops every worker (SIGTERM, then SIGKILL) and waits for the supervisors, then removes
    /// the runtime directories.
    pub async fn shutdown(&self) {
        self.inner.cancel.cancel();
        let tasks: Vec<_> = self
            .inner
            .entries()
            .drain()
            // The rendition buses stay open: the streams that read them stop on their own
            // (closing the buses would make their sources report a removed rendition).
            .filter_map(|(_, mut e)| e.task.take())
            .collect();
        for task in tasks {
            if tokio::time::timeout(SHUTDOWN_WAIT, task).await.is_err() {
                tracing::warn!("a transcoder did not stop in time");
            }
        }
        let dirs: Vec<PathBuf> = self
            .inner
            .cleaned
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        for dir in dirs {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

/// Adds slots for new rendition ids, keeps existing ones (their buses and subscribers) and
/// drops removed ones (their buses close).
fn update_renditions(shared: &Shared, ids: &[String]) {
    let current = shared.renditions.load_full();
    if current.len() == ids.len() && current.iter().zip(ids).all(|(r, id)| r.id == *id) {
        return;
    }
    let next: Vec<Arc<RenditionSlot>> = ids
        .iter()
        .map(|id| {
            current
                .iter()
                .find(|r| r.id == *id)
                .cloned()
                .unwrap_or_else(|| {
                    Arc::new(RenditionSlot {
                        id: id.clone(),
                        bus: BusTx::new(RENDITION_BUS_CAPACITY),
                        demand: Arc::new(AtomicUsize::new(0)),
                        stats: Arc::new(RenditionStats::default()),
                        counters: Arc::default(),
                    })
                })
        })
        .collect();
    shared.renditions.store(Arc::new(next));
}

/// The stream transcoder `id` belongs to when it is the transcoder of a stream transcoded
/// inline (`<stream>~transcode`, AD-75).
fn owning_stream(id: &str) -> Option<String> {
    gammity_config::inline::split_part(id)
        .filter(|(_, part)| *part == gammity_config::inline::TRANSCODE)
        .map(|(stream, _)| stream.to_owned())
}

fn status_of(shared: &Shared, fallback: &crate::fallback::FallbackRenderer) -> TranscoderStatus {
    let desired = shared.desired.load_full();
    let cell = shared.status.lock();
    let renditions = shared
        .renditions
        .load()
        .iter()
        .map(|r| {
            let info = cell.rendition_info.iter().find(|(id, ..)| *id == r.id);
            let last = r.stats.last_output_ms.load(Ordering::Relaxed);
            RenditionStatus {
                id: r.id.clone(),
                subscribers: r.demand.load(Ordering::Relaxed),
                chunks: r.stats.chunks.get(),
                bytes: r.stats.bytes.get(),
                dropped_bytes: r.stats.dropped_bytes.get(),
                last_output_ms: (last > 0).then_some(last),
                encoder: info.and_then(|(_, e, _)| e.clone()),
                notes: info.map(|(.., n)| n.clone()).unwrap_or_default(),
                fallback: fallback.status(&shared.id, &r.id),
            }
        })
        .collect();
    TranscoderStatus {
        id: shared.id.clone(),
        source: desired.source.clone(),
        stream: owning_stream(&shared.id),
        enabled: desired.enabled,
        state: cell.state,
        reason: cell.reason.clone(),
        since_ms: cell.since_ms,
        pid: cell.pid,
        started_ms: cell.started_ms,
        restarts: shared.stats.starts.get().saturating_sub(1),
        retry_at_ms: cell.retry_at_ms,
        progress: cell.progress.clone(),
        renditions,
        stats: shared.stats.view(),
        command: cell.command.clone(),
        notes: cell.notes.clone(),
        hw: cell.pipeline.as_ref().map(|p| p.hw.to_owned()),
        device: cell.pipeline.as_ref().and_then(|p| p.device.clone()),
        split_device: cell.pipeline.as_ref().and_then(|p| p.split_device.clone()),
        decoder: cell.pipeline.as_ref().map(|p| p.decoder.clone()),
        sw_hops: cell
            .pipeline
            .as_ref()
            .map(|p| p.sw_hops.iter().map(crate::command::SwHop::text).collect())
            .unwrap_or_default(),
        log: cell.log.iter().cloned().collect(),
    }
}

/// The report of a capture input; `Default` fields when `shared` is not a capture input.
fn report_of(shared: &Shared) -> CaptureReport {
    let desired = shared.desired.load_full();
    let Some(spec) = desired.capture.as_ref() else {
        return CaptureReport::default();
    };
    let cell = shared.status.lock();
    let live = shared
        .capture
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let slot = shared.renditions.load().first().cloned();
    let drift = slot.as_ref().and_then(|r| {
        r.stats
            .av_drift_known
            .load(Ordering::Relaxed)
            .then(|| r.stats.av_drift_ms.load(Ordering::Relaxed))
    });
    let hw = cell
        .pipeline
        .as_ref()
        .map(|p| p.hw.to_owned())
        .filter(|h| h != "none");
    CaptureReport {
        state: if desired.enabled {
            cell.state.as_str().to_owned()
        } else {
            TranscoderState::Disabled.as_str().to_owned()
        },
        reason: cell.reason.clone(),
        video_device: spec.video_device.clone(),
        resolved_device: live.resolved.clone(),
        device_name: live.device_name.clone(),
        audio_device: spec.audio_device.clone(),
        video: live.video.clone(),
        audio: live.audio.clone(),
        dropped_frames: cell
            .progress
            .as_ref()
            .and_then(|p| p.drop_frames)
            .unwrap_or(0),
        duplicated_frames: cell
            .progress
            .as_ref()
            .and_then(|p| p.dup_frames)
            .unwrap_or(0),
        av_drift_ms: drift,
        restarts: shared.stats.starts.get().saturating_sub(1),
        encoder: cell
            .rendition_info
            .first()
            .and_then(|(_, encoder, _)| encoder.clone()),
        hw,
        retry_at_ms: cell.retry_at_ms,
    }
}

/// The directory the sockets go in: `<data_dir>/run/transcode` when the longest socket path
/// below it fits a `sockaddr_un`, else a directory in the system's temp directory named after
/// a hash of `data_dir` (so two instances with different data directories never share it),
/// else one in `/tmp`.
#[must_use]
pub fn socket_base(data_dir: &Path) -> PathBuf {
    let preferred = data_dir.join("run").join("transcode");
    if fits(&preferred) {
        return preferred;
    }
    let name = format!(
        "gammity-transcode-{:016x}",
        fnv1a(data_dir.as_os_str().as_encoded_bytes())
    );
    let temp = std::env::temp_dir().join(&name);
    if fits(&temp) {
        return temp;
    }
    Path::new("/tmp").join(name)
}

fn fits(dir: &Path) -> bool {
    dir.as_os_str().len() + SOCKET_SUFFIX <= MAX_SOCKET_PATH
}

/// FNV-1a, 64 bit: a stable hash (the std hasher may change between Rust versions).
fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// The socket path of rendition `index` of worker run `seq` below `base`.
#[must_use]
pub fn socket_path(base: &Path, seq: u64, index: usize) -> PathBuf {
    base.join(format!("{seq:x}")).join(format!("{index}.sock"))
}

fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    // `recursive` leaves an existing directory as it is.
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
}

/// The supervisor of one transcoder: runs [`run_loop`] and contains its panics.
async fn supervise(
    inner: Arc<Inner>,
    shared: Arc<Shared>,
    desired: watch::Receiver<Arc<Desired>>,
    cancel: CancellationToken,
) {
    loop {
        let task = tokio::spawn(run_loop(
            Arc::clone(&inner),
            Arc::clone(&shared),
            desired.clone(),
            cancel.clone(),
        ));
        match task.await {
            Ok(()) => break,
            Err(e) if e.is_panic() => {
                shared.stats.panics.inc();
                tracing::error!(transcoder = %shared.id, "the transcoder supervisor panicked; restarting it");
                shared.set_state(
                    TranscoderState::Backoff,
                    Some("internal error; restarting".into()),
                );
                shared.status.lock().pid = None;
                tokio::select! {
                    () = cancel.cancelled() => break,
                    () = tokio::time::sleep(PANIC_PAUSE) => {}
                }
            }
            Err(_) => break,
        }
    }
    shared.status.lock().pid = None;
    shared.set_state(TranscoderState::Idle, Some("stopped".into()));
}

/// Something that interrupts a wait.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Wake {
    /// The manager or the transcoder is going away.
    Cancelled,
    /// The config changed (or a restart was requested): act now.
    Now,
    /// The wait ran out.
    Elapsed,
    /// No demand for the linger time.
    NoDemand,
}

/// Waits `delay`, or less when something happens. While waiting the demand is watched: with
/// no demand for the linger time the wait ends with [`Wake::NoDemand`].
async fn wait(
    inner: &Inner,
    shared: &Shared,
    desired: &mut watch::Receiver<Arc<Desired>>,
    cancel: &CancellationToken,
    delay: Duration,
) -> Wake {
    // `Duration::MAX` means "until something happens"; keep the deadline representable.
    let deadline = tokio::time::Instant::now() + delay.min(Duration::from_secs(365 * 86_400));
    let mut no_demand_since: Option<Instant> = None;
    loop {
        if shared.demand() == 0 {
            let since = *no_demand_since.get_or_insert_with(Instant::now);
            if since.elapsed() >= inner.timing.linger {
                return Wake::NoDemand;
            }
        } else {
            no_demand_since = None;
        }
        let tick = tokio::time::Instant::now() + inner.timing.tick;
        tokio::select! {
            () = cancel.cancelled() => return Wake::Cancelled,
            r = desired.changed() => return if r.is_ok() { Wake::Now } else { Wake::Cancelled },
            () = shared.restart.notified() => return Wake::Now,
            () = tokio::time::sleep_until(deadline) => return Wake::Elapsed,
            () = shared.demand.notified() => {}
            () = tokio::time::sleep_until(tick) => {}
        }
    }
}

/// How a worker run ended.
#[derive(Debug)]
enum Outcome {
    /// Shut down.
    Cancelled,
    /// Stopped on purpose (no demand, config change, restart, source change, source gone):
    /// start again at once if still wanted.
    Planned,
    /// The worker failed; restart after the backoff.
    Failed {
        reason: String,
        ran_for: Duration,
        delivered: bool,
    },
    /// The worker cannot run (bad config, device, missing encoder).
    Permanent(String),
    /// The worker died with a device error on a GPU: the devices are marked degraded and the
    /// worker restarts after the backoff on another device or the CPU.
    DeviceFault {
        reason: String,
        kind: FaultKind,
        devices: Vec<String>,
        ran_for: Duration,
        delivered: bool,
    },
    /// ffmpeg is missing.
    Unavailable(String),
}

/// The state machine of one transcoder.
async fn run_loop(
    inner: Arc<Inner>,
    shared: Arc<Shared>,
    mut desired: watch::Receiver<Arc<Desired>>,
    cancel: CancellationToken,
) {
    let mut backoff = Backoff::new(inner.timing.backoff);
    let mut jitter = Jitter::new(&shared.id);
    loop {
        if cancel.is_cancelled() {
            return;
        }
        let want = Arc::clone(&desired.borrow_and_update());
        if !want.enabled {
            shared.set_state(TranscoderState::Disabled, None);
            if wait(&inner, &shared, &mut desired, &cancel, Duration::MAX).await == Wake::Cancelled
            {
                return;
            }
            continue;
        }
        if shared.demand() == 0 {
            shared.set_state(TranscoderState::Idle, None);
            let woke = tokio::select! {
                () = cancel.cancelled() => Wake::Cancelled,
                r = desired.changed() => if r.is_ok() { Wake::Now } else { Wake::Cancelled },
                () = shared.demand.notified() => Wake::Now,
            };
            if woke == Wake::Cancelled {
                return;
            }
            continue;
        }
        let outcome = attempt(&inner, &shared, &want, &mut desired, &cancel).await;
        let (state, reason, delay) = match outcome {
            Outcome::Cancelled => return,
            Outcome::Planned => continue,
            Outcome::Failed {
                reason,
                ran_for,
                delivered,
            } => {
                shared.stats.failures.inc();
                if delivered {
                    inner.emit(
                        StreamEventKind::TranscoderDown,
                        &want.source,
                        &shared.id,
                        reason.clone(),
                    );
                }
                tracing::warn!(transcoder = %shared.id, "transcoder worker failed: {reason}");
                // A capture device that went away (or is held by someone else) is waited for,
                // not backed off from: the next attempt looks for it again within a second.
                match want
                    .capture
                    .as_ref()
                    .and_then(|spec| capture_wait_reason(&shared, spec))
                {
                    Some(why) => {
                        backoff.next_delay(ran_for);
                        (TranscoderState::WaitingForDevice, why, device_poll(&inner))
                    }
                    None => (
                        TranscoderState::Backoff,
                        reason,
                        jitter.spread(backoff.next_delay(ran_for)),
                    ),
                }
            }
            Outcome::DeviceFault {
                reason,
                kind,
                devices,
                ran_for,
                delivered,
            } => {
                shared.stats.failures.inc();
                for device in &devices {
                    let why = format!("{} ({}): {reason}", kind.as_str(), shared.id);
                    if inner.gpus.degrade(device, &why) {
                        tracing::warn!(transcoder = %shared.id, device = %device, "GPU degraded: {reason}");
                        inner.emit(
                            StreamEventKind::GpuDegraded,
                            &want.source,
                            &shared.id,
                            format!("{device}: {}: {reason}", kind.as_str()),
                        );
                    }
                }
                if delivered {
                    inner.emit(
                        StreamEventKind::TranscoderDown,
                        &want.source,
                        &shared.id,
                        reason.clone(),
                    );
                }
                (
                    TranscoderState::Backoff,
                    format!(
                        "device error on {} ({}): {reason}; restarting on another GPU or the CPU",
                        devices.join(", "),
                        kind.as_str()
                    ),
                    jitter.spread(backoff.next_delay(ran_for)),
                )
            }
            Outcome::Permanent(reason) => {
                tracing::error!(transcoder = %shared.id, "transcoder cannot run: {reason}");
                (
                    TranscoderState::Failed,
                    reason,
                    jitter.spread(inner.timing.retry_failed),
                )
            }
            Outcome::Unavailable(reason) => {
                tracing::warn!(transcoder = %shared.id, "transcoder unavailable: {reason}");
                (
                    TranscoderState::Unavailable,
                    reason,
                    jitter.spread(inner.timing.retry_failed),
                )
            }
        };
        shared.set_retry(state, reason, delay);
        match wait(&inner, &shared, &mut desired, &cancel, delay).await {
            Wake::Cancelled => return,
            Wake::Now | Wake::Elapsed | Wake::NoDemand => {}
        }
    }
}

/// One attempt: probe, wait for the source, build, take a slot and run the worker.
async fn attempt(
    inner: &Arc<Inner>,
    shared: &Arc<Shared>,
    want: &Arc<Desired>,
    desired: &mut watch::Receiver<Arc<Desired>>,
    cancel: &CancellationToken,
) -> Outcome {
    let resolved = match &want.resolved {
        Ok(r) => r,
        Err(e) => return Outcome::Permanent(e.clone()),
    };
    // A capture input first waits for its device (AD-74): a missing device is worth saying at
    // once, not after the first, slow, probe of ffmpeg.
    let mut device_lock: Option<DeviceLock> = None;
    if let Some(spec) = &want.capture {
        match wait_for_device(inner, shared, spec, desired, cancel).await {
            Ok(lock) => device_lock = Some(lock),
            Err(outcome) => return outcome,
        }
    }
    shared.set_state(TranscoderState::Starting, Some("probing ffmpeg".into()));
    let caps = tokio::select! {
        () = cancel.cancelled() => return Outcome::Cancelled,
        c = inner.capabilities(&want.settings.probe) => c,
    };
    let program = match (&caps.ffmpeg.path, &caps.ffmpeg.error) {
        (Some(path), None) => PathBuf::from(path),
        (_, error) => {
            return Outcome::Unavailable(
                error
                    .clone()
                    .unwrap_or_else(|| "ffmpeg was not found".into()),
            );
        }
    };

    // The source: a stream on air with a PMT, or (capture input, AD-74) a device that is there
    // and free.
    let (view, facts, layout, rendered) = match &want.capture {
        Some(spec) => (None, spec.facts(), None, HashMap::new()),
        None => {
            let (view, facts, layout, rendered) =
                match wait_for_source(inner, shared, want, &program, desired, cancel).await {
                    Ok(source) => source,
                    Err(outcome) => return outcome,
                };
            (Some(view), facts, layout, rendered)
        }
    };

    // The command, with fresh socket paths.
    let seq = inner.seq.fetch_add(1, Ordering::Relaxed);
    let run_dir = &want.settings.run_dir;
    let renditions = shared.renditions.load_full();
    let paths: Vec<PathBuf> = (0..resolved.renditions.len())
        .map(|i| socket_path(run_dir, seq, i))
        .collect();
    let outputs: Vec<OutputTarget> = resolved
        .renditions
        .iter()
        .zip(&paths)
        .map(|(r, p)| OutputTarget {
            rendition: r.id.clone(),
            path: p.display().to_string(),
            // A capture input's service carries the name of its stream.
            service_name: want.capture.as_ref().map(|c| c.stream.clone()),
            service_provider: None,
        })
        .collect();
    // What the probe allows (task 13.5): GPU candidates, or the CPU.
    inner.gpus.sync(&caps);
    let choice = crate::command::candidates(resolved, &caps, &facts);
    if let crate::command::Choice::Error(e) = &choice {
        return Outcome::Permanent(e.to_string());
    }

    // A process slot, then room on a GPU (task 13.6). Without room (`on_full: "fail"`) the
    // slot is given back and the placement is tried again every tick, so a GPU that frees up
    // (or stops being degraded) is used at once.
    let (slot, placement) = loop {
        let slot = loop {
            if let Some(slot) = inner.slots.try_acquire() {
                break slot;
            }
            shared.set_state(
                TranscoderState::Queued,
                Some("settings.transcoding.max_processes workers run already".into()),
            );
            match wait(inner, shared, desired, cancel, inner.timing.tick).await {
                Wake::Cancelled => return Outcome::Cancelled,
                Wake::Now | Wake::NoDemand => return Outcome::Planned,
                Wake::Elapsed => {}
            }
        };
        match inner.gpus.place(&shared.id, resolved, &choice, &facts) {
            Ok(p) => break (slot, p),
            Err(PlaceError::Select(e)) => return Outcome::Permanent(e.to_string()),
            Err(PlaceError::Full(reason)) => {
                drop(slot);
                shared.set_state(TranscoderState::Queued, Some(reason));
                match wait(inner, shared, desired, cancel, inner.timing.tick).await {
                    Wake::Cancelled => return Outcome::Cancelled,
                    Wake::Now | Wake::NoDemand => return Outcome::Planned,
                    Wake::Elapsed => {}
                }
            }
        }
    };
    // Logos and burn-ins (task 13.7): the plane PIDs avoid the PIDs of the source service.
    let source_pids: Vec<u16> = facts.tracks.iter().flat_map(|t| t.pids()).collect();
    // A capture input has no logos or burn-ins: the extra inputs of the overlays would take
    // the input numbers of its devices. (A transcoder on the stream adds them.)
    let overlay_plan = if want.capture.is_some() {
        crate::overlay::OverlayPlan::default()
    } else {
        match crate::overlay::plan(
            resolved,
            &want.settings.data_dir.join("overlays"),
            &source_pids,
        ) {
            Ok(p) => p,
            Err(e) => return Outcome::Permanent(format!("cannot plan the overlays: {e}")),
        }
    };
    let cmd = match crate::command::build_with(
        &BuildRequest {
            transcoder: resolved,
            capabilities: &caps,
            source: &facts,
            outputs: &outputs,
            pipeline: placement.pipeline,
        },
        Some(&overlay_plan),
    ) {
        Ok(cmd) => cmd,
        Err(e) => return Outcome::Permanent(format!("cannot build the ffmpeg command: {e}")),
    };
    // The layout of the source is known now: the fallbacks follow it (AD-75a, background).
    if inner.fallback.has_fallback(&shared.id) {
        inner
            .fallback
            .worker_built(&crate::fallback::RenderContext {
                transcoder: resolved,
                capabilities: &caps,
                facts: &facts,
                program: &program,
                data_dir: &want.settings.data_dir,
            });
    }

    // Start pacing: wait for a start on the devices of the pipeline (the CPU without one).
    let devices: Vec<String> = cmd
        .pipeline
        .device
        .iter()
        .chain(cmd.pipeline.split_device.iter())
        .cloned()
        .collect();
    let permit = loop {
        match inner
            .pacer
            .try_acquire(&devices, inner.timing.start_spacing)
        {
            Ok(permit) => break permit,
            Err(device) => {
                shared.set_state(
                    TranscoderState::Queued,
                    Some(format!(
                        "waiting to start: other workers are starting on {device} \
                         (settings.transcoding.max_concurrent_starts)"
                    )),
                );
                match wait(inner, shared, desired, cancel, inner.timing.tick).await {
                    Wake::Cancelled => return Outcome::Cancelled,
                    Wake::Now | Wake::NoDemand => return Outcome::Planned,
                    Wake::Elapsed => {}
                }
            }
        }
    };
    let grace = if devices.is_empty() {
        inner.timing.start_grace_software
    } else {
        Duration::from_millis(inner.start_grace_hw_ms.load(Ordering::Relaxed))
    };

    let run = WorkerRun {
        inner,
        shared,
        want,
        program,
        cmd,
        paths,
        dir: run_dir.join(format!("{seq:x}")),
        renditions,
        view,
        facts,
        notes: placement.notes,
        reservation: placement.reservation,
        _device_lock: device_lock,
        overlay_plan,
        normalizer: layout
            .as_ref()
            .map(|(run, _)| Normalizer::new(run.clone(), rendered)),
        layout: layout.map(|(_, canonical)| canonical),
        start_permit: Some(permit),
        grace,
    };
    // The run releases the GPU sessions once the worker has exited.
    let outcome = run.run(desired, cancel).await;
    drop(slot);
    outcome
}

/// Waits until the source stream of a transcoder is on air with a PMT; returns its view, the
/// facts for the command builder, the track layout and the rendered silence.
#[allow(clippy::type_complexity)]
async fn wait_for_source(
    inner: &Arc<Inner>,
    shared: &Arc<Shared>,
    want: &Arc<Desired>,
    program: &Path,
    desired: &mut watch::Receiver<Arc<Desired>>,
    cancel: &CancellationToken,
) -> Result<
    (
        SourceView,
        SourceFacts,
        Option<(Layout, Layout)>,
        HashMap<(SilenceCodec, bool), Vec<u8>>,
    ),
    Outcome,
> {
    shared.set_state(
        TranscoderState::Starting,
        Some(format!("waiting for the source stream {:?}", want.source)),
    );
    let mut last_awake: Option<Instant> = None;
    let (view, facts) = loop {
        if last_awake.is_none_or(|t| t.elapsed() >= Duration::from_secs(1)) {
            inner.sources.keep_awake(&want.source);
            last_awake = Some(Instant::now());
        }
        if let Some(view) = inner.sources.lookup(&want.source)
            && let Some(facts) = view.facts.clone()
        {
            break (view, facts);
        }
        match wait(inner, shared, desired, cancel, inner.timing.tick).await {
            Wake::Cancelled => return Err(Outcome::Cancelled),
            Wake::Now | Wake::NoDemand => return Err(Outcome::Planned),
            Wake::Elapsed => {}
        }
    };
    // The track layout (task 13.12): the renditions are built for the main's tracks, and the
    // feeder maps whatever the source carries onto them.
    let layout = choose_layout(shared, &want.source, &view, &facts);
    let facts = layout
        .as_ref()
        .map_or(facts.clone(), |(run, _)| run.facts(&facts));
    let rendered = match &layout {
        Some((run, _)) => render_silence(shared, program, run).await,
        None => HashMap::new(),
    };
    Ok((view, facts, layout, rendered))
}

/// How often a capture input looks for its device again while it is missing or busy.
fn device_poll(inner: &Inner) -> Duration {
    inner.timing.tick * 4
}

/// Waits until the device of a capture input exists and no other input holds it, then locks it
/// (AD-74). While it does not, the state is `waiting_for_device` and the device is looked for
/// every second: plugging it in resumes the input. The lock is held until the worker has
/// exited.
async fn wait_for_device(
    inner: &Arc<Inner>,
    shared: &Arc<Shared>,
    spec: &CaptureSpec,
    desired: &mut watch::Receiver<Arc<Desired>>,
    cancel: &CancellationToken,
) -> Result<DeviceLock, Outcome> {
    let owner = format!("{}/{}", spec.stream, spec.input);
    let mut keys = vec![DeviceLocks::video_key(&spec.video_device)];
    if let Some(audio) = &spec.audio_device {
        keys.push(DeviceLocks::audio_key(audio));
    }
    loop {
        let problem = if !Path::new(&spec.video_device).exists() {
            format!(
                "{} does not exist; waiting for the device",
                spec.video_device
            )
        } else {
            match inner.locks.acquire(&owner, &keys) {
                Ok(lock) => {
                    let identity = capture::discovery::device_identity(&spec.video_device);
                    let mut live = shared
                        .capture
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    live.resolved = identity.resolved;
                    live.device_name = identity.name;
                    return Ok(lock);
                }
                Err(busy) => format!("busy: {busy}; waiting for it to be released"),
            }
        };
        shared.set_retry(
            TranscoderState::WaitingForDevice,
            problem,
            device_poll(inner),
        );
        match wait(inner, shared, desired, cancel, device_poll(inner)).await {
            Wake::Cancelled => return Err(Outcome::Cancelled),
            Wake::Now | Wake::NoDemand => return Err(Outcome::Planned),
            Wake::Elapsed => {}
        }
    }
}

/// Whether a failed capture worker failed because of its device: the device is gone, or the
/// last log lines say it is busy or went away. The reason says which.
fn capture_wait_reason(shared: &Shared, spec: &CaptureSpec) -> Option<String> {
    if !Path::new(&spec.video_device).exists() {
        return Some(format!(
            "{} is gone; waiting for the device to come back",
            spec.video_device
        ));
    }
    let cell = shared.status.lock();
    cell.log.iter().rev().take(10).find_map(|l| {
        capture::stderr::device_problem(&l.text).map(|why| format!("{why} ({})", l.text))
    })
}

/// The track layout for a run (task 13.12): `(layout of this run, layout of the renditions)`.
///
/// The renditions' layout is the program of the source's main input. It is taken the first
/// time, when the transcoder's source changed, and when the source is on its main input and
/// that input's tracks differ from it. The run's layout is the same with the video declared
/// as the source currently carries it (the decoder follows the source). `None` without the
/// source's PAT/PMT: the run then works as before, by PID.
fn choose_layout(
    shared: &Shared,
    source: &str,
    view: &SourceView,
    facts: &SourceFacts,
) -> Option<(Layout, Layout)> {
    let current = Layout::from_psi(&view.psi, facts.pnr)?;
    let mut slot = shared.layout.lock().unwrap_or_else(PoisonError::into_inner);
    let adopt = match &*slot {
        None => true,
        Some((src, layout)) => src != source || (view.primary && !layout.same_structure(&current)),
    };
    if adopt {
        *slot = Some((source.to_owned(), current.clone()));
    }
    let canonical = slot.as_ref()?.1.clone();
    Some((canonical.with_video_of(&current), canonical))
}

/// The AC-3/E-AC-3 silence `layout` needs, rendered once per transcoder with `program`
/// (ffmpeg). What cannot be rendered is left out: such a track then carries nothing while the
/// source lacks it.
async fn render_silence(
    shared: &Shared,
    program: &Path,
    layout: &Layout,
) -> HashMap<(SilenceCodec, bool), Vec<u8>> {
    for key in layout.rendered_silence() {
        let cached = shared
            .silence
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains_key(&key);
        if cached {
            continue;
        }
        let mut cmd = tokio::process::Command::new(program);
        cmd.args(crate::normalize::silence_render_args(key.0, key.1))
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        let frame = match tokio::time::timeout(SILENCE_RENDER_TIMEOUT, cmd.output()).await {
            Ok(Ok(out)) if out.status.success() => crate::normalize::last_syncframe(&out.stdout),
            _ => None,
        };
        match frame {
            Some(frame) => {
                shared
                    .silence
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(key, frame);
            }
            None => tracing::warn!(
                transcoder = %shared.id,
                codec = key.0.ffmpeg_name(),
                "cannot render silence for this audio codec"
            ),
        }
    }
    shared
        .silence
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// A signal from a worker's helper tasks to its supervisor.
#[derive(Debug)]
enum Signal {
    /// ffmpeg stopped reading its stdin (for this long).
    Stall(Duration),
    /// A rendition socket was not connected in time, or accept failed.
    NoConnection(String),
}

/// Everything one worker run needs.
struct WorkerRun<'a> {
    inner: &'a Arc<Inner>,
    shared: &'a Arc<Shared>,
    want: &'a Arc<Desired>,
    program: PathBuf,
    cmd: FfmpegCommand,
    paths: Vec<PathBuf>,
    dir: PathBuf,
    renditions: Arc<Vec<Arc<RenditionSlot>>>,
    /// The source stream; `None` for a capture input, which reads its device itself.
    view: Option<SourceView>,
    facts: SourceFacts,
    /// Notes of the pipeline selection (fallbacks).
    notes: Vec<String>,
    /// The GPU sessions of this worker; released when the run ends (after the exit).
    reservation: Option<Reservation>,
    /// The capture devices of this worker; released when the run ends (after the exit).
    _device_lock: Option<DeviceLock>,
    /// The logos and burn-ins of this run.
    overlay_plan: crate::overlay::OverlayPlan,
    /// Maps the source onto the layout (task 13.12); `None` when the source's PSI is not
    /// known (the run then restarts when the source's tracks change).
    normalizer: Option<Normalizer>,
    /// The layout of the renditions (the main's program).
    layout: Option<Layout>,
    /// This worker's place in the start pacing; given back once it delivers, its start grace
    /// is over or the run ends.
    start_permit: Option<StartPermit>,
    /// The start grace: until the first output, at most this long, the watchdogs wait.
    grace: Duration,
}

/// Why the watch loop of a running worker ended.
#[derive(Debug)]
enum Stop {
    Cancelled,
    Planned(&'static str),
    Failed(String),
}

impl WorkerRun<'_> {
    async fn run(
        mut self,
        desired: &mut watch::Receiver<Arc<Desired>>,
        cancel: &CancellationToken,
    ) -> Outcome {
        let inner = self.inner;
        let shared = self.shared;
        let timing = inner.timing;

        // Listeners first: ffmpeg connects as soon as it opens its outputs.
        if let Err(e) = create_private_dir(&self.dir) {
            return self.cleanup_failed(format!("cannot create {}: {e}", self.dir.display()));
        }
        let mut listeners = Vec::new();
        for path in &self.paths {
            let _ = std::fs::remove_file(path);
            match UnixListener::bind(path) {
                Ok(l) => listeners.push(l),
                Err(e) => {
                    return self
                        .cleanup_failed(format!("cannot listen on {}: {e}", path.display()));
                }
            }
        }

        let request = LaunchRequest {
            program: self.program.clone(),
            args: self.cmd.args.clone(),
            outputs: self.paths.clone(),
            nice: self.want.settings.nice,
        };
        let rx = self.view.as_ref().map(|v| v.bus.subscribe());
        let mut process = match inner.launcher.launch(&request) {
            Ok(p) => p,
            Err(LaunchError::NotFound(p)) => {
                self.remove_dir();
                return Outcome::Unavailable(format!("{p} not found"));
            }
            Err(e) => return self.cleanup_failed(e.to_string()),
        };
        shared.stats.starts.inc();
        let started = Instant::now();
        let started_ms = now_ms();
        {
            let mut cell = shared.status.lock();
            cell.pid = process.id();
            cell.started_ms = Some(started_ms);
            cell.progress = None;
            cell.command = self.cmd.args.clone();
            cell.notes = self.notes.clone();
            cell.pipeline = Some(self.cmd.pipeline.clone());
            cell.rendition_info = self
                .cmd
                .renditions
                .iter()
                .map(|r| {
                    (
                        r.id.clone(),
                        r.encoder.map(str::to_owned),
                        r.notes.iter().map(note_text).collect(),
                    )
                })
                .collect();
        }
        shared.set_state(
            TranscoderState::Starting,
            Some("waiting for ffmpeg to deliver".into()),
        );
        tracing::info!(transcoder = %shared.id, pid = ?process.id(), "transcoder worker started");

        // Helper tasks; they end with `token` (also when this future is dropped).
        let token = cancel.child_token();
        let _stop_helpers = token.clone().drop_guard();
        let mut tasks = JoinSet::new();
        let (sig_tx, mut sig_rx) = mpsc::channel::<Signal>(8);
        let permanent: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let fault: Arc<Mutex<Option<(FaultKind, String)>>> = Arc::new(Mutex::new(None));
        let last_input = Arc::new(AtomicU64::new(0));
        // Set once the worker delivers: its start phase is over.
        let warm = Arc::new(AtomicBool::new(false));
        // Set by the feeder when the normalizer cannot hide a change from ffmpeg.
        let restart_why: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        // The overlay planes are drawn by their own thread and reach ffmpeg through the feed.
        let overlay = crate::overlay::Runtime::start(
            &self.overlay_plan,
            self.want.settings.data_dir.join("fonts"),
            &shared.overlay,
        );
        // A capture worker reads its devices: nothing is written to its stdin.
        let feed = self.view.as_ref().zip(rx);
        if let Some((view, rx)) = feed
            && let Some(stdin) = process.take_stdin()
        {
            let (queue_tx, queue_rx) = mpsc::channel::<TsChunk>(FEED_QUEUE);
            tasks.spawn(pump(
                rx,
                view.psi.clone(),
                queue_tx,
                Arc::clone(shared),
                token.clone(),
                overlay.as_ref().map(crate::overlay::Runtime::feed),
                self.facts
                    .tracks
                    .as_ref()
                    .map_or_else(Vec::new, |t| t.scte35.clone()),
                self.normalizer.take(),
                Arc::clone(&restart_why),
            ));
            tasks.spawn(write_stdin(
                queue_rx,
                stdin,
                Arc::clone(shared),
                Arc::clone(&last_input),
                StallLimit {
                    stall: timing.stdin_stall,
                    started,
                    grace: self.grace,
                    warm: Arc::clone(&warm),
                },
                sig_tx.clone(),
                token.clone(),
            ));
        }
        // The stderr reader gets its own handle: after the exit it may drain the last lines
        // (usually the reason) before it is stopped.
        let capture_log = self.want.capture.is_some();
        let mut stderr_task = process.take_stderr().map(|stderr| {
            tokio::spawn(read_stderr(
                stderr,
                capture_log,
                Arc::clone(shared),
                Arc::clone(&permanent),
                Arc::clone(&fault),
                token.clone(),
            ))
        });
        for (((slot, listener), path), command) in self
            .renditions
            .iter()
            .zip(listeners)
            .zip(&self.paths)
            .zip(&self.cmd.renditions)
        {
            tasks.spawn(read_rendition(
                listener,
                slot.bus.clone(),
                Arc::clone(&slot.stats),
                Arc::clone(&slot.counters),
                slot.id.clone(),
                path.clone(),
                timing.accept_timeout.max(self.grace),
                sig_tx.clone(),
                token.clone(),
                command.scte35_pids.clone(),
                command.av1,
                capture_log,
            ));
        }
        drop(sig_tx);

        let stop = self
            .watch(
                &mut *process,
                desired,
                cancel,
                &mut sig_rx,
                started,
                started_ms,
                &last_input,
                &restart_why,
                &warm,
            )
            .await;
        drop(self.start_permit.take());

        // Stop: SIGTERM, grace, SIGKILL, always await.
        let exit = stop_process(&mut *process, timing.stop_grace).await;
        // The process has exited: its GPU sessions are free for the next start.
        drop(self.reservation.take());
        if let Some(task) = stderr_task.as_mut()
            && tokio::time::timeout(STDERR_DRAIN, &mut *task).await.is_ok()
        {
            stderr_task = None;
        }
        token.cancel();
        if let Some(task) = stderr_task {
            let _ = task.await;
        }
        tasks.shutdown().await;
        self.remove_dir();
        let delivered = self.delivered_since(started_ms);
        {
            let mut cell = shared.status.lock();
            cell.pid = None;
        }
        let ran_for = started.elapsed();
        match stop {
            Stop::Cancelled => {
                tracing::info!(transcoder = %shared.id, "transcoder worker stopped");
                Outcome::Cancelled
            }
            Stop::Planned(why) => {
                tracing::info!(transcoder = %shared.id, "transcoder worker stopped: {why}");
                if delivered && why != "no demand" {
                    shared.set_state(TranscoderState::Starting, Some(why.into()));
                }
                Outcome::Planned
            }
            Stop::Failed(reason) => {
                let reason = match exit {
                    Some(info) if reason.starts_with("ffmpeg exited") => {
                        format!("ffmpeg exited ({info}){}", last_line_suffix(shared))
                    }
                    _ => reason,
                };
                let permanent = permanent
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .take();
                let fault = fault.lock().unwrap_or_else(PoisonError::into_inner).take();
                // A device error on a GPU pipeline is not permanent: another device or the
                // CPU may run the ladder.
                let devices: Vec<String> = self
                    .cmd
                    .pipeline
                    .device
                    .iter()
                    .chain(self.cmd.pipeline.split_device.iter())
                    .cloned()
                    .collect();
                if let Some((kind, line)) = fault
                    && !devices.is_empty()
                {
                    return Outcome::DeviceFault {
                        reason: line,
                        kind,
                        devices,
                        ran_for,
                        delivered,
                    };
                }
                match permanent {
                    Some(line) if !delivered => Outcome::Permanent(line),
                    _ => Outcome::Failed {
                        reason,
                        ran_for,
                        delivered,
                    },
                }
            }
        }
    }

    /// Watches the running worker until something ends the run.
    #[allow(clippy::too_many_arguments)]
    async fn watch(
        &mut self,
        process: &mut dyn WorkerProcess,
        desired: &mut watch::Receiver<Arc<Desired>>,
        cancel: &CancellationToken,
        signals: &mut mpsc::Receiver<Signal>,
        started: Instant,
        started_ms: u64,
        last_input: &AtomicU64,
        restart_why: &Mutex<Option<String>>,
        warm: &AtomicBool,
    ) -> Stop {
        let inner = self.inner;
        let shared = self.shared;
        let timing = inner.timing;
        let mut ticker = tokio::time::interval(timing.tick);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut running = false;
        let mut no_demand_since: Option<Instant> = None;
        let mut slow_since: Option<Instant> = None;
        let mut slow_raised = false;
        let mut last_check = Instant::now();
        // Seconds in a row the main input showed another track layout.
        let mut layout_mismatch = 0_u32;
        loop {
            tokio::select! {
                () = cancel.cancelled() => return Stop::Cancelled,
                exit = process.wait() => {
                    return match exit {
                        Ok(_) => Stop::Failed("ffmpeg exited".into()),
                        Err(e) => Stop::Failed(format!("cannot wait for ffmpeg: {e}")),
                    };
                }
                signal = signals.recv() => match signal {
                    Some(Signal::Stall(waited)) => {
                        shared.stats.stdin_stalls.inc();
                        return Stop::Failed(format!(
                            "ffmpeg stopped reading its input for {} ms",
                            waited.as_millis()
                        ));
                    }
                    Some(Signal::NoConnection(why)) => return Stop::Failed(why),
                    // Every helper has ended; the exit is about to show.
                    None => tokio::time::sleep(timing.tick).await,
                },
                r = desired.changed() => {
                    if r.is_err() {
                        return Stop::Cancelled;
                    }
                    if **desired.borrow() != **self.want {
                        return Stop::Planned("the configuration changed");
                    }
                }
                () = shared.restart.notified() => return Stop::Planned("restart requested"),
                () = shared.demand.notified() => {}
                _ = ticker.tick() => {}
            }
            let now = now_ms();

            // Running once a rendition delivered.
            if !running && self.delivered_since(started_ms) {
                running = true;
                warm.store(true, Ordering::Relaxed);
                // Delivering: the next worker may start on this device.
                drop(self.start_permit.take());
                shared.set_state(TranscoderState::Running, None);
                tracing::info!(transcoder = %shared.id, "transcoder running");
                inner.emit(
                    StreamEventKind::TranscoderUp,
                    &self.want.source,
                    &shared.id,
                    "the transcoder delivers".into(),
                );
            }

            // Demand and linger.
            if shared.demand() == 0 {
                let since = *no_demand_since.get_or_insert_with(Instant::now);
                if since.elapsed() >= timing.linger {
                    return Stop::Planned("no demand");
                }
            } else {
                no_demand_since = None;
            }

            // A worker that has not delivered within its start grace gives its start back.
            if !running && started.elapsed() >= self.grace {
                drop(self.start_permit.take());
            }
            // Until the first output the watchdogs wait at least the start grace.
            let (output_watchdog, source_idle) = if running {
                (timing.output_watchdog, timing.source_idle)
            } else {
                (
                    timing.output_watchdog.max(self.grace),
                    timing.source_idle.max(self.grace),
                )
            };

            // Watchdogs. Input "flows" when a chunk was written within the last second.
            let capture = self.want.capture.is_some();
            let input = last_input.load(Ordering::Relaxed);
            // A capture worker has no input stream to wait for: it must deliver from the start.
            let input_flows = capture || (input > 0 && now.saturating_sub(input) <= 1000);
            let reference = self.last_output().max(started_ms);
            if input_flows
                && now.saturating_sub(reference) >= millis(output_watchdog)
                && started.elapsed() >= output_watchdog
            {
                shared.stats.output_stalls.inc();
                return Stop::Failed(format!(
                    "no output for {} s while input flows",
                    timing.output_watchdog.as_secs_f32()
                ));
            }
            if !capture && now.saturating_sub(input.max(started_ms)) >= millis(source_idle) {
                return Stop::Planned("the source stream delivers nothing");
            }

            // A change the normalizer cannot hide (the video codec): a short restart with the
            // same layout, so the renditions keep their PMT.
            if let Some(why) = restart_why
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take()
            {
                tracing::info!(transcoder = %shared.id, "restarting the worker: {why}");
                return Stop::Planned("the video codec of the source changed");
            }

            // Once a second: the source and its facts, the keep-awake of on-demand sources.
            if let Some(own_view) = self.view.as_ref()
                && last_check.elapsed() >= Duration::from_secs(1)
            {
                last_check = Instant::now();
                inner.sources.keep_awake(&self.want.source);
                match inner.sources.lookup(&self.want.source) {
                    None => return Stop::Planned("the source stream is gone"),
                    Some(view) => {
                        if !view.bus.same_bus(&own_view.bus) {
                            return Stop::Planned("the source stream was rebuilt");
                        }
                        match &self.layout {
                            // With a layout a fallback is mapped onto it; only the main
                            // input's own tracks changing (for some seconds) rebuilds it.
                            Some(layout) => {
                                let changed = view.primary
                                    && Layout::from_psi(&view.psi, None)
                                        .is_some_and(|current| !layout.same_structure(&current));
                                layout_mismatch = if changed { layout_mismatch + 1 } else { 0 };
                                if layout_mismatch >= LAYOUT_CHANGE_CHECKS {
                                    return Stop::Planned("the tracks of the main input changed");
                                }
                            }
                            None => {
                                if let Some(facts) = view.facts
                                    && facts != self.facts
                                {
                                    return Stop::Planned("the tracks of the source changed");
                                }
                            }
                        }
                    }
                }
            }

            // Speed.
            let speed = shared.status.lock().progress.as_ref().and_then(|p| p.speed);
            match speed {
                Some(s) if running && s < timing.slow_speed => {
                    let since = *slow_since.get_or_insert_with(Instant::now);
                    if !slow_raised && since.elapsed() >= timing.slow_after {
                        slow_raised = true;
                        tracing::warn!(transcoder = %shared.id, speed = s, "transcoder is slower than real time");
                        inner.emit(
                            StreamEventKind::TranscoderSlow,
                            &self.want.source,
                            &shared.id,
                            format!("speed {s:.2}x for {} s", timing.slow_after.as_secs()),
                        );
                    }
                }
                Some(_) => {
                    slow_since = None;
                    slow_raised = false;
                }
                None => {}
            }
        }
    }

    /// The latest output of any rendition, Unix milliseconds.
    fn last_output(&self) -> u64 {
        self.renditions
            .iter()
            .map(|r| r.stats.last_output_ms.load(Ordering::Relaxed))
            .max()
            .unwrap_or(0)
    }

    fn delivered_since(&self, started_ms: u64) -> bool {
        self.last_output() >= started_ms && self.last_output() > 0
    }

    fn remove_dir(&self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }

    fn cleanup_failed(&self, reason: String) -> Outcome {
        self.remove_dir();
        Outcome::Failed {
            reason,
            ran_for: Duration::ZERO,
            delivered: false,
        }
    }
}

fn millis(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

/// `": <last stderr line>"`, or nothing.
fn last_line_suffix(shared: &Shared) -> String {
    shared
        .status
        .lock()
        .log
        .back()
        .map(|l| format!(": {}", l.text))
        .unwrap_or_default()
}

fn note_text(note: &BuildNote) -> String {
    match note {
        BuildNote::SubtitlesDropped { pid, reason } => match pid {
            Some(pid) => format!("subtitle PID {pid} dropped: {reason}"),
            None => format!("subtitles dropped: {reason}"),
        },
        BuildNote::PrivateAudio { codec } => {
            format!("audio {codec:?} has no MPEG-TS stream type: ffmpeg writes it as private data")
        }
        BuildNote::DataAsPrivateStream { pid } => {
            let what = pid.map_or_else(|| "data tracks".to_owned(), |p| format!("data PID {p}"));
            format!(
                "{what} copied as a private PES stream: the bytes arrive, but a SCTE-35 track \
                 would lose its signalling (stream type 0x86, CUEI) and is not re-timed to the \
                 encoded video"
            )
        }
        BuildNote::Scte35Restored { pid } => format!(
            "SCTE-35 PID {pid}: ffmpeg writes it as private PES; gammity restores stream type \
             0x86, the CUEI registration and the sections. The cues follow timeline folds but \
             are not shifted by the encoding delay"
        ),
        BuildNote::Ignored { setting, reason } => format!("{setting} is not applied: {reason}"),
        BuildNote::ExtraArgSkipped { option, encoder } => {
            format!("{option} is not applied: {encoder} has no such option")
        }
        BuildNote::OnCpu { reason } => format!("encoded on the CPU: {reason}"),
    }
}

/// SIGTERM, up to `grace` for the exit, then SIGKILL; always awaits the child. Returns how it
/// ended, if that could be read.
async fn stop_process(
    process: &mut dyn WorkerProcess,
    grace: Duration,
) -> Option<crate::worker::ExitInfo> {
    process.terminate();
    if let Ok(r) = tokio::time::timeout(grace, process.wait()).await {
        return r.ok();
    }
    process.kill();
    process.wait().await.ok()
}

/// Reads the source stream's bus and queues chunks for ffmpeg without ever waiting: the
/// stream bus must never be held up by a slow worker.
#[allow(clippy::too_many_arguments)]
async fn pump(
    mut rx: BusRx,
    psi: Vec<TsChunk>,
    queue: mpsc::Sender<TsChunk>,
    shared: Arc<Shared>,
    token: CancellationToken,
    mut feed: Option<crate::overlay::Feed>,
    scte35_pids: Vec<u16>,
    mut normalizer: Option<Normalizer>,
    restart_why: Arc<Mutex<Option<String>>>,
) {
    // ffmpeg keeps the source timestamps (`-copyts`) and stalls when they jump: jumps are
    // folded into a continuous timeline first (only the chunks that change are copied). This
    // runs before the overlay feed, so the planes are stamped on the continuous timeline too.
    let mut timeline = TimelineRewriter::new();
    // The cues follow the shifted video: their `pts_adjustment` takes the offset too.
    timeline.set_scte35_pids(&scte35_pids);
    // With overlays the chunks pass the feed, which adds the plane streams (task 13.7).
    let mut scratch = Vec::new();
    let mut normalized = Vec::new();
    let mut through = |chunk: TsChunk| -> Option<TsChunk> {
        // The layout first (task 13.12): PIDs by role, silence for missing audio; the
        // timeline rewriter then folds the jump of a failover for every track at once.
        let chunk = match normalizer.as_mut() {
            Some(n) => {
                normalized.clear();
                n.push(chunk.data(), &mut normalized);
                if let Some(why) = n.take_restart() {
                    *restart_why.lock().unwrap_or_else(PoisonError::into_inner) = Some(why);
                }
                if normalized.is_empty() {
                    return None;
                }
                TsChunk::new_unchecked(Bytes::copy_from_slice(&normalized), chunk.recv())
            }
            None => chunk,
        };
        let before = timeline.jumps();
        let chunk = match timeline.rewrite(chunk.data()) {
            Some(data) => TsChunk::new_unchecked(Bytes::from(data), chunk.recv()),
            None => chunk,
        };
        let folded = timeline.jumps() - before;
        if folded > 0 {
            shared.stats.timeline_jumps.add(folded);
            tracing::info!(
                transcoder = %shared.id,
                offset_90khz = timeline.offset_90khz(),
                "source timeline jumped; folded into a continuous timeline for ffmpeg"
            );
        }
        let Some(feed) = feed.as_mut() else {
            return Some(chunk);
        };
        scratch.clear();
        feed.push(chunk.data(), &mut scratch);
        Some(TsChunk::new_unchecked(
            Bytes::copy_from_slice(&scratch),
            chunk.recv(),
        ))
    };
    for chunk in psi {
        let Some(chunk) = through(chunk) else {
            continue;
        };
        if queue.try_send(chunk).is_err() {
            break;
        }
    }
    loop {
        let r = tokio::select! {
            () = token.cancelled() => return,
            r = rx.recv() => r,
        };
        match r {
            Ok(chunk) => match through(chunk).map_or(Ok(()), |c| queue.try_send(c)) {
                Ok(()) => {}
                Err(mpsc::error::TrySendError::Full(_)) => shared.stats.input_dropped.inc(),
                Err(mpsc::error::TrySendError::Closed(_)) => return,
            },
            Err(RecvError::Lagged(n)) => shared.stats.input_lagged.add(n),
            Err(RecvError::Closed) => return,
        }
    }
}

/// How long a stdin write may take before ffmpeg counts as stalled.
struct StallLimit {
    /// The limit of a worker that delivers (`Timing::stdin_stall`).
    stall: Duration,
    /// When the worker was launched.
    started: Instant,
    /// The start grace: before the first output, a write may wait until this long after the
    /// launch (ffmpeg initialising its GPU does not read its input).
    grace: Duration,
    /// Set once the worker delivers.
    warm: Arc<AtomicBool>,
}

impl StallLimit {
    /// The limit of a write that starts now.
    fn now(&self) -> Duration {
        if self.warm.load(Ordering::Relaxed) {
            return self.stall;
        }
        self.stall
            .max(self.grace.saturating_sub(self.started.elapsed()))
    }
}

/// Writes the queue to ffmpeg's stdin. A write that does not finish within the stall limit
/// (longer in the start phase) means ffmpeg stopped reading.
async fn write_stdin(
    mut queue: mpsc::Receiver<TsChunk>,
    mut stdin: crate::worker::WorkerStdin,
    shared: Arc<Shared>,
    last_input: Arc<AtomicU64>,
    limit: StallLimit,
    signals: mpsc::Sender<Signal>,
    token: CancellationToken,
) {
    loop {
        let chunk = tokio::select! {
            () = token.cancelled() => return,
            c = queue.recv() => match c {
                Some(c) => c,
                None => return,
            },
        };
        let stall = limit.now();
        let write = tokio::select! {
            () = token.cancelled() => return,
            w = tokio::time::timeout(stall, stdin.write_all(chunk.data())) => w,
        };
        match write {
            Ok(Ok(())) => {
                let now = now_ms();
                last_input.store(now, Ordering::Relaxed);
                shared.stats.last_input_ms.store(now, Ordering::Relaxed);
                shared.stats.input_chunks.inc();
                shared
                    .stats
                    .input_bytes
                    .add(u64::try_from(chunk.len()).unwrap_or(u64::MAX));
            }
            // The pipe broke: ffmpeg is exiting, which the supervisor sees.
            Ok(Err(_)) => return,
            Err(_) => {
                let _ = signals.try_send(Signal::Stall(stall));
                return;
            }
        }
    }
}

/// Reads ffmpeg's stderr: progress blocks into the status, other lines into the kept log
/// (and the process log, at a limited rate).
async fn read_stderr(
    stderr: crate::worker::WorkerStderr,
    capture: bool,
    shared: Arc<Shared>,
    permanent: Arc<Mutex<Option<String>>>,
    fault: Arc<Mutex<Option<(FaultKind, String)>>>,
    token: CancellationToken,
) {
    let mut lines = LineReader::new(stderr);
    let mut parser = crate::stats::ProgressParser::default();
    let mut capture_parser = StderrParser::default();
    let mut window = Instant::now();
    let mut logged = 0_u32;
    let mut suppressed = 0_u32;
    loop {
        let line = tokio::select! {
            () = token.cancelled() => return,
            l = lines.next_line() => l,
        };
        let Ok(Some(line)) = line else { return };
        match parser.line(&line) {
            Some(Some(progress)) => store_progress(&shared, progress),
            Some(None) => {}
            None => {
                if capture {
                    // The negotiated format and the banner are not log lines.
                    match capture_parser.line(&line) {
                        CaptureLine::Video(video) => {
                            shared
                                .capture
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .video = Some(video);
                            continue;
                        }
                        CaptureLine::Audio(audio) => {
                            shared
                                .capture
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .audio = Some(audio);
                            continue;
                        }
                        CaptureLine::Banner => continue,
                        CaptureLine::Other => {}
                    }
                    // Not allowed to open the device: waiting does not fix it.
                    if capture::stderr::permission_problem(&line) {
                        let mut p = permanent.lock().unwrap_or_else(PoisonError::into_inner);
                        if p.is_none() {
                            *p = Some(line.clone());
                        }
                    }
                }
                if let Some(kind) = crate::gpu::classify_failure(&line) {
                    let mut f = fault.lock().unwrap_or_else(PoisonError::into_inner);
                    if f.is_none() {
                        *f = Some((kind, line.clone()));
                    }
                }
                if crate::worker::is_permanent_error(&line) {
                    let mut p = permanent.lock().unwrap_or_else(PoisonError::into_inner);
                    if p.is_none() {
                        *p = Some(line.clone());
                    }
                }
                if window.elapsed() >= LOG_WINDOW {
                    if suppressed > 0 {
                        tracing::warn!(transcoder = %shared.id, suppressed, "ffmpeg lines not logged (rate limit)");
                    }
                    window = Instant::now();
                    logged = 0;
                    suppressed = 0;
                }
                if logged < LOG_BURST {
                    logged += 1;
                    tracing::warn!(transcoder = %shared.id, "ffmpeg: {line}");
                } else {
                    suppressed += 1;
                }
                shared.status.lock().push_line(line);
            }
        }
    }
}

fn store_progress(shared: &Shared, progress: Progress) {
    shared.status.lock().progress = Some(progress);
}

/// Accepts ffmpeg's connection on one rendition socket and publishes what it writes.
#[allow(clippy::too_many_arguments)]
async fn read_rendition(
    listener: UnixListener,
    bus: BusTx,
    stats: Arc<RenditionStats>,
    counters: Arc<Mutex<crate::mark::RenditionCounters>>,
    id: String,
    path: PathBuf,
    accept_timeout: Duration,
    signals: mpsc::Sender<Signal>,
    token: CancellationToken,
    scte35_pids: Vec<u16>,
    av1: bool,
    capture: bool,
) {
    let accepted = tokio::select! {
        () = token.cancelled() => return,
        a = tokio::time::timeout(accept_timeout, listener.accept()) => a,
    };
    let mut stream = match accepted {
        Ok(Ok((stream, _))) => stream,
        Ok(Err(e)) => {
            let _ = signals.try_send(Signal::NoConnection(format!(
                "accept on {} failed: {e}",
                path.display()
            )));
            return;
        }
        Err(_) => {
            let _ = signals.try_send(Signal::NoConnection(format!(
                "ffmpeg did not connect rendition {id:?} within {} s",
                accept_timeout.as_secs_f32()
            )));
            return;
        }
    };
    drop(listener);
    // A new worker's output starts with a flagged discontinuity (AD-36, see `crate::mark`).
    let mut mark = crate::mark::RestartMark::default();
    // ...and its counters continue those of the worker before it.
    counters
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .new_worker();
    let mut aligner = TsAligner::new();
    // ffmpeg writes SCTE-35 as private PES; the PMT and the cue packets are put right.
    let mut restorer = crate::scte35::Scte35Restorer::new(&scte35_pids);
    let mut restored = Vec::new();
    // ffmpeg writes AV1 as private data in section 5 format: it is put into the AOM format.
    let mut av1 = crate::av1ts::Av1Restorer::new(av1);
    let mut converted = Vec::new();
    // A capture rendition follows the audio/video offset of what it delivers.
    let mut av = capture.then(AvTracker::default);
    stats.av_drift_known.store(false, Ordering::Relaxed);
    let mut buf = BytesMut::with_capacity(READ_BUF);
    let mut dropped = 0_u64;
    loop {
        if buf.capacity() - buf.len() < READ_BUF / 4 {
            buf.reserve(READ_BUF);
        }
        let n = tokio::select! {
            () = token.cancelled() => return,
            n = stream.read_buf(&mut buf) => n,
        };
        match n {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        let data: Bytes = buf.split().freeze();
        let recv = Instant::now();
        aligner.push(&data, |run| {
            let bytes = match run {
                Aligned::Input { offset, packets } => data.slice(offset..offset + packets.len()),
                Aligned::Carried(carried) => Bytes::copy_from_slice(carried),
            };
            let bytes = match av1.as_mut() {
                Some(av1) => {
                    converted.clear();
                    av1.process(&bytes, &mut converted);
                    if converted.is_empty() {
                        return;
                    }
                    Bytes::copy_from_slice(&converted)
                }
                None => bytes,
            };
            let bytes = mark.mark(bytes);
            let bytes = match restorer.as_mut() {
                Some(restorer) => {
                    restored.clear();
                    restorer.process(&bytes, &mut restored);
                    if restored.is_empty() {
                        return;
                    }
                    Bytes::copy_from_slice(&restored)
                }
                None => bytes,
            };
            // Last: the restorers above write counters of their own, which start over too.
            let bytes = counters
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .apply(bytes);
            if let Some(av) = av.as_mut() {
                av.push(&bytes);
            }
            let len = bytes.len();
            stats.chunks.inc();
            stats.bytes.add(u64::try_from(len).unwrap_or(u64::MAX));
            bus.send(TsChunk::new_unchecked(bytes, recv));
        });
        stats.touch(now_ms());
        if let Some(drift) = av.as_ref().and_then(AvTracker::drift_ms) {
            stats.av_drift_ms.store(drift, Ordering::Relaxed);
            stats.av_drift_known.store(true, Ordering::Relaxed);
        }
        let now_dropped = aligner.dropped_bytes();
        if now_dropped > dropped {
            stats.dropped_bytes.add(now_dropped - dropped);
            dropped = now_dropped;
        }
    }
}

impl fmt::Display for TranscoderState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_live_worker_never_waits_for_a_fallback_render() {
        use crate::fallback::RenderSlots;
        let slots = Arc::new(Slots::new(2));
        let renders = RenderSlotsOf(Arc::clone(&slots));
        let one = slots.try_acquire().expect("a worker");
        // One slot is free: a render takes it.
        let render = renders.try_acquire().expect("the free slot");
        // A worker that starts now is not held up by the render...
        let two = slots.try_acquire().expect("a worker beside the render");
        assert_eq!(slots.in_use(), 2);
        // ...and while the workers fill the limit, no render starts.
        drop(render);
        assert!(renders.try_acquire().is_none(), "no slot free of workers");
        drop(one);
        let render = renders.try_acquire().expect("a slot is free again");
        drop(two);
        assert!(slots.try_acquire().is_some());
        drop(render);
    }

    use super::*;

    #[test]
    fn an_inline_transcoder_names_its_stream() {
        assert_eq!(owning_stream("npo1~transcode").as_deref(), Some("npo1"));
        assert_eq!(owning_stream("ladder"), None);
        assert_eq!(owning_stream("npo1~sd"), None);
    }

    #[test]
    fn the_pacer_limits_starts_per_gpu_and_gives_them_back() {
        let pacer = Arc::new(StartPacer::new(2));
        let gpu0 = vec!["nvidia:0".to_owned()];
        let gpu1 = vec!["nvidia:1".to_owned()];
        let a = pacer.try_acquire(&gpu0, Duration::ZERO).unwrap();
        let _b = pacer.try_acquire(&gpu0, Duration::ZERO).unwrap();
        assert_eq!(
            pacer.try_acquire(&gpu0, Duration::ZERO).unwrap_err(),
            "nvidia:0"
        );
        // Another GPU has its own limit.
        let _c = pacer.try_acquire(&gpu1, Duration::ZERO).unwrap();
        // A split pipeline needs a start on both of its devices.
        let both = vec!["nvidia:1".to_owned(), "nvidia:0".to_owned()];
        assert_eq!(
            pacer.try_acquire(&both, Duration::ZERO).unwrap_err(),
            "nvidia:0"
        );
        drop(a);
        let d = pacer.try_acquire(&both, Duration::ZERO).unwrap();
        // The refused attempt took nothing: GPU 1 now has two starting workers.
        assert!(pacer.try_acquire(&gpu1, Duration::ZERO).is_err());
        drop(d);
        assert!(pacer.try_acquire(&gpu1, Duration::ZERO).is_ok());
    }

    #[test]
    fn the_pacer_spaces_starts_on_a_device() {
        let pacer = Arc::new(StartPacer::new(8));
        let gpu = vec!["nvidia:0".to_owned()];
        let spacing = Duration::from_millis(80);
        let _a = pacer.try_acquire(&gpu, spacing).unwrap();
        assert!(pacer.try_acquire(&gpu, spacing).is_err(), "too soon");
        std::thread::sleep(spacing + Duration::from_millis(10));
        assert!(pacer.try_acquire(&gpu, spacing).is_ok());
    }

    #[test]
    fn the_cpu_allows_at_least_one_start_per_core() {
        let cores = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
        let pacer = Arc::new(StartPacer::new(1));
        let permits: Vec<_> = (0..cores)
            .map(|_| pacer.try_acquire(&[], Duration::ZERO).unwrap())
            .collect();
        assert_eq!(
            pacer.try_acquire(&[], Duration::ZERO).unwrap_err(),
            CPU_DEVICE
        );
        drop(permits);
        assert!(pacer.try_acquire(&[], Duration::ZERO).is_ok());
    }

    #[test]
    fn jitter_spreads_a_delay_over_its_second_half() {
        let delay = Duration::from_secs(1);
        let mut a = Jitter::new("t1");
        let mut b = Jitter::new("t1");
        let xs: Vec<Duration> = (0..200).map(|_| a.spread(delay)).collect();
        for x in &xs {
            assert!(*x >= delay / 2 && *x <= delay, "{x:?}");
        }
        let mut distinct = xs.clone();
        distinct.sort();
        distinct.dedup();
        assert!(distinct.len() > 150, "{} distinct delays", distinct.len());
        // Two supervisors (even of the same id, across a restart) draw different delays.
        let ys: Vec<Duration> = (0..20).map(|_| b.spread(delay)).collect();
        assert_ne!(xs[..20], ys[..]);
        // Both halves are reached.
        assert!(xs.iter().any(|x| *x < Duration::from_millis(600)));
        assert!(xs.iter().any(|x| *x > Duration::from_millis(900)));
        assert_eq!(a.spread(Duration::ZERO), Duration::ZERO);
    }

    #[test]
    fn socket_paths_fit_even_for_a_long_data_dir() {
        let short = socket_base(Path::new("/var/lib/gammity"));
        assert_eq!(short, Path::new("/var/lib/gammity/run/transcode"));
        let worst = socket_path(&short, u64::MAX, 999);
        assert!(worst.as_os_str().len() <= MAX_SOCKET_PATH);

        let long = format!("/srv/{}", "d".repeat(120));
        let base = socket_base(Path::new(&long));
        assert!(!base.starts_with(&long));
        let worst = socket_path(&base, u64::MAX, 999);
        assert!(
            worst.as_os_str().len() <= MAX_SOCKET_PATH,
            "{}",
            worst.display()
        );
        // Stable for the same data directory, different for another.
        assert_eq!(base, socket_base(Path::new(&long)));
        assert_ne!(base, socket_base(Path::new(&format!("{long}x"))));
    }
}
