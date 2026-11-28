//! The OCR service: a bounded pool of worker threads shared by every stream, a cache of
//! recognised lines, and per-track clients that turn display sets into screen updates in
//! order without ever blocking the caller.
//!
//! - [`OcrService`] owns the engine and `threads` worker threads. Jobs go into a bounded
//!   queue; when it is full the job is not queued and the client counts it as skipped
//!   (the subtitle is then cleared rather than left on screen with stale text).
//! - The cache maps the hash of a line image to its text, so a line that was read before
//!   (subtitles are repeated, and several outputs of a stream read the same PID) costs
//!   nothing the second time.
//! - [`OcrClient`] is used by the stream side: [`OcrClient::submit`] hands a display set
//!   over (it returns at once), [`OcrClient::poll`] collects finished results in display
//!   order. A display set identical to the previous one reuses its result without a job.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::{Duration, Instant};

use gammity_ts::dvbsub::DisplaySet;
use gammity_ts::subtitle::{Line, Screen, ScreenUpdate, Span};

use crate::engine::Engine;
use crate::models::{self, ModelError};
use crate::preprocess::{self, OcrLine, SCREEN_ROWS};

/// Lines kept in the cache.
const CACHE_LINES: usize = 4096;
/// A result that has not arrived after this long is given up (the subtitle is cleared).
const RESULT_TIMEOUT: Duration = Duration::from_secs(10);

/// Process-wide OCR counters.
#[derive(Debug, Default)]
pub struct ServiceStats {
    /// Display sets recognised by a worker.
    pub jobs: AtomicU64,
    /// Lines recognised by the engine.
    pub lines: AtomicU64,
    /// Lines answered from the cache.
    pub cache_hits: AtomicU64,
    /// Display sets not recognised because the queue was full.
    pub skipped: AtomicU64,
    /// Engine failures.
    pub errors: AtomicU64,
    /// Total worker time, microseconds.
    pub busy_us: AtomicU64,
}

/// Counters and the latest result of one subtitle track (shared by every output that
/// reads it), for the dashboard.
#[derive(Debug, Default)]
pub struct TrackStats {
    /// Display sets with text recognised.
    pub events: AtomicU64,
    /// Display sets reused from the previous one or from the cache.
    pub reused: AtomicU64,
    /// Display sets skipped (queue full or result timed out).
    pub skipped: AtomicU64,
    /// Time of the last recognition, microseconds.
    pub last_us: AtomicU64,
    /// Sum of recognition times, microseconds (for the average).
    pub total_us: AtomicU64,
    /// The text of the last non-empty result.
    pub last_text: RwLock<String>,
}

impl TrackStats {
    /// Average recognition time in milliseconds.
    #[must_use]
    pub fn average_ms(&self) -> f64 {
        let n = self.events.load(Ordering::Relaxed);
        if n == 0 {
            return 0.0;
        }
        self.total_us.load(Ordering::Relaxed) as f64 / n as f64 / 1000.0
    }

    /// The last recognised text.
    #[must_use]
    pub fn last_text(&self) -> String {
        self.last_text
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// What a worker sends back.
#[derive(Debug)]
struct JobResult {
    seq: u64,
    screen: Option<Screen>,
    micros: u64,
    cached: bool,
}

struct Job {
    seq: u64,
    set: DisplaySet,
    reply: Sender<JobResult>,
}

#[derive(Debug, Default)]
struct Cache {
    map: HashMap<u64, String>,
    order: VecDeque<u64>,
}

impl Cache {
    fn get(&self, key: u64) -> Option<String> {
        self.map.get(&key).cloned()
    }

    fn put(&mut self, key: u64, text: String) {
        if self.map.insert(key, text).is_none() {
            self.order.push_back(key);
            while self.order.len() > CACHE_LINES {
                if let Some(old) = self.order.pop_front() {
                    self.map.remove(&old);
                }
            }
        }
    }
}

/// Recognises the lines of `set`, using and filling the cache. `None` when the engine
/// failed.
fn recognise(
    engine: Option<&Engine>,
    cache: &Mutex<Cache>,
    stats: &ServiceStats,
    set: &DisplaySet,
) -> (Option<Screen>, bool) {
    let lines = preprocess::lines(set);
    let mut texts: Vec<Option<String>> = {
        let cache = cache.lock().unwrap_or_else(PoisonError::into_inner);
        lines.iter().map(|l| cache.get(l.key)).collect()
    };
    let hits = texts.iter().filter(|t| t.is_some()).count();
    stats.cache_hits.fetch_add(hits as u64, Ordering::Relaxed);
    let todo: Vec<&OcrLine> = lines
        .iter()
        .zip(&texts)
        .filter(|(_, t)| t.is_none())
        .map(|(l, _)| l)
        .collect();
    let all_cached = todo.is_empty();
    if !todo.is_empty() {
        let Some(engine) = engine else {
            return (None, false);
        };
        match engine.recognize(&todo) {
            Ok(found) => {
                stats.lines.fetch_add(found.len() as u64, Ordering::Relaxed);
                let mut cache = cache.lock().unwrap_or_else(PoisonError::into_inner);
                let mut found = found.into_iter();
                for (l, t) in lines.iter().zip(texts.iter_mut()) {
                    if t.is_none() {
                        let text = found.next().unwrap_or_default();
                        cache.put(l.key, text.clone());
                        *t = Some(text);
                    }
                }
            }
            Err(e) => {
                stats.errors.fetch_add(1, Ordering::Relaxed);
                tracing::debug!(error = %e, "OCR failed");
                return (None, false);
            }
        }
    }
    (Some(screen(&lines, &texts)), all_cached)
}

/// Builds the screen of recognised lines.
fn screen(lines: &[OcrLine], texts: &[Option<String>]) -> Screen {
    let mut out = Screen {
        lines: Vec::new(),
        rows: SCREEN_ROWS,
    };
    for (l, t) in lines.iter().zip(texts) {
        let Some(text) = t.as_deref().filter(|t| !t.is_empty()) else {
            continue;
        };
        // Two lines on the same row (regions side by side) are joined.
        if let Some(prev) = out.lines.last_mut()
            && prev.row == l.row
        {
            prev.spans.push(Span {
                text: format!(" {text}"),
                colour: l.colour,
                italic: false,
            });
            continue;
        }
        out.lines.push(Line {
            row: l.row,
            spans: vec![Span {
                text: text.to_owned(),
                colour: l.colour,
                italic: false,
            }],
        });
    }
    out
}

struct Shared {
    engine: Option<Engine>,
    cache: Mutex<Cache>,
    stats: Arc<ServiceStats>,
}

/// The OCR worker pool; see the module documentation.
pub struct OcrService {
    queue: SyncSender<Job>,
    threads: usize,
    stats: Arc<ServiceStats>,
    tracks: Mutex<HashMap<String, Arc<TrackStats>>>,
}

impl std::fmt::Debug for OcrService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OcrService")
            .field("threads", &self.threads)
            .finish_non_exhaustive()
    }
}

impl OcrService {
    /// Loads the models from `dir` and starts `threads` workers (at least 1).
    ///
    /// # Errors
    ///
    /// The models are missing or damaged.
    pub fn start(dir: &Path, threads: usize) -> Result<Arc<Self>, ModelError> {
        let engine = Engine::load(dir)?;
        Ok(Self::with_engine(Some(engine), threads))
    }

    /// A service around `engine`; without one only cached lines can be answered.
    #[doc(hidden)]
    pub fn with_engine(engine: Option<Engine>, threads: usize) -> Arc<Self> {
        let threads = threads.max(1);
        let stats = Arc::new(ServiceStats::default());
        let shared = Arc::new(Shared {
            engine,
            cache: Mutex::new(Cache::default()),
            stats: stats.clone(),
        });
        // Room for a short burst per worker; beyond that jobs are skipped.
        let (tx, rx) = mpsc::sync_channel::<Job>(threads * 4);
        let rx = Arc::new(Mutex::new(rx));
        for i in 0..threads {
            let rx = rx.clone();
            let shared = shared.clone();
            let spawned = std::thread::Builder::new()
                .name(format!("ocr-{i}"))
                .spawn(move || worker(&rx, &shared));
            if let Err(e) = spawned {
                tracing::error!(error = %e, "cannot start an OCR worker thread");
            }
        }
        Arc::new(Self {
            queue: tx,
            threads,
            stats,
            tracks: Mutex::new(HashMap::new()),
        })
    }

    /// Process-wide counters.
    #[must_use]
    pub fn stats(&self) -> &Arc<ServiceStats> {
        &self.stats
    }

    /// Number of worker threads.
    #[must_use]
    pub fn threads(&self) -> usize {
        self.threads
    }

    /// The counters of track `key` (created on first use).
    #[must_use]
    pub fn track(&self, key: &str) -> Arc<TrackStats> {
        self.tracks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(key.to_owned())
            .or_default()
            .clone()
    }

    /// The counters of track `key`, if it was ever used.
    #[must_use]
    pub fn track_if_known(&self, key: &str) -> Option<Arc<TrackStats>> {
        self.tracks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(key)
            .cloned()
    }

    /// A client for track `key`.
    #[must_use]
    pub fn client(self: &Arc<Self>, key: &str) -> OcrClient {
        let (tx, rx) = mpsc::channel();
        OcrClient {
            service: self.clone(),
            stats: self.track(key),
            reply_tx: tx,
            reply_rx: rx,
            next_seq: 0,
            queue: VecDeque::new(),
            last_hash: None,
            last_screen: None,
        }
    }
}

fn worker(rx: &Mutex<Receiver<Job>>, shared: &Shared) {
    loop {
        let job = {
            let rx = rx.lock().unwrap_or_else(PoisonError::into_inner);
            rx.recv()
        };
        let Ok(job) = job else { return };
        let started = Instant::now();
        let (screen, cached) = recognise(
            shared.engine.as_ref(),
            &shared.cache,
            &shared.stats,
            &job.set,
        );
        let micros = started.elapsed().as_micros() as u64;
        shared.stats.jobs.fetch_add(1, Ordering::Relaxed);
        shared.stats.busy_us.fetch_add(micros, Ordering::Relaxed);
        let _ = job.reply.send(JobResult {
            seq: job.seq,
            screen,
            micros,
            cached,
        });
    }
}

#[derive(Debug)]
enum Entry {
    /// Waiting for a worker.
    Pending { seq: u64, pts: u64, since: Instant },
    /// Done.
    Ready(ScreenUpdate),
    /// The same as the entry before it.
    Same(u64),
}

/// Per-track OCR on the stream side; see the module documentation.
pub struct OcrClient {
    service: Arc<OcrService>,
    stats: Arc<TrackStats>,
    reply_tx: Sender<JobResult>,
    reply_rx: Receiver<JobResult>,
    next_seq: u64,
    queue: VecDeque<Entry>,
    last_hash: Option<u64>,
    last_screen: Option<Screen>,
}

impl std::fmt::Debug for OcrClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OcrClient")
            .field("queued", &self.queue.len())
            .finish_non_exhaustive()
    }
}

impl OcrClient {
    /// The counters of this track.
    #[must_use]
    pub fn stats(&self) -> &Arc<TrackStats> {
        &self.stats
    }

    /// Hands a display set over; never blocks.
    pub fn submit(&mut self, set: DisplaySet) {
        let pts = set.pts;
        if set.is_empty() {
            self.last_hash = None;
            self.queue.push_back(Entry::Ready(ScreenUpdate {
                pts,
                screen: Screen::default(),
            }));
            return;
        }
        let hash = preprocess::set_hash(&set);
        if self.last_hash == Some(hash) {
            self.stats.reused.fetch_add(1, Ordering::Relaxed);
            self.queue.push_back(Entry::Same(pts));
            return;
        }
        self.last_hash = Some(hash);
        let seq = self.next_seq;
        self.next_seq += 1;
        let job = Job {
            seq,
            set,
            reply: self.reply_tx.clone(),
        };
        match self.service.queue.try_send(job) {
            Ok(()) => self.queue.push_back(Entry::Pending {
                seq,
                pts,
                since: Instant::now(),
            }),
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {
                self.skip(pts);
            }
        }
    }

    fn skip(&mut self, pts: u64) {
        self.service.stats.skipped.fetch_add(1, Ordering::Relaxed);
        self.stats.skipped.fetch_add(1, Ordering::Relaxed);
        self.last_hash = None;
        self.queue.push_back(Entry::Ready(ScreenUpdate {
            pts,
            screen: Screen::default(),
        }));
    }

    /// Whether results are still outstanding.
    #[must_use]
    pub fn busy(&self) -> bool {
        !self.queue.is_empty()
    }

    /// Appends the finished results, in display order, to `out`; never blocks.
    pub fn poll(&mut self, out: &mut Vec<ScreenUpdate>) {
        while let Ok(r) = self.reply_rx.try_recv() {
            self.resolve(r);
        }
        loop {
            match self.queue.front() {
                Some(Entry::Ready(_)) => {
                    if let Some(Entry::Ready(u)) = self.queue.pop_front() {
                        self.last_screen = Some(u.screen.clone());
                        out.push(u);
                    }
                }
                Some(Entry::Same(pts)) => {
                    let pts = *pts;
                    self.queue.pop_front();
                    out.push(ScreenUpdate {
                        pts,
                        screen: self.last_screen.clone().unwrap_or_default(),
                    });
                }
                Some(Entry::Pending { pts, since, .. }) if since.elapsed() > RESULT_TIMEOUT => {
                    let pts = *pts;
                    self.queue.pop_front();
                    self.stats.skipped.fetch_add(1, Ordering::Relaxed);
                    self.last_hash = None;
                    self.last_screen = Some(Screen::default());
                    out.push(ScreenUpdate {
                        pts,
                        screen: Screen::default(),
                    });
                }
                _ => return,
            }
        }
    }

    /// Waits up to `limit` for the outstanding results (tests and tools only; the stream
    /// path uses [`OcrClient::poll`]).
    pub fn drain(&mut self, limit: Duration, out: &mut Vec<ScreenUpdate>) {
        let deadline = Instant::now() + limit;
        while self.busy() && Instant::now() < deadline {
            self.poll(out);
            if !self.busy() {
                break;
            }
            match self.reply_rx.recv_timeout(Duration::from_millis(20)) {
                Ok(r) => self.resolve(r),
                Err(_) => continue,
            }
        }
        self.poll(out);
    }

    fn resolve(&mut self, r: JobResult) {
        let Some(slot) = self
            .queue
            .iter_mut()
            .find(|e| matches!(e, Entry::Pending { seq, .. } if *seq == r.seq))
        else {
            return;
        };
        let Entry::Pending { pts, .. } = *slot else {
            return;
        };
        let screen = match r.screen {
            Some(s) => {
                if r.cached {
                    self.stats.reused.fetch_add(1, Ordering::Relaxed);
                } else {
                    self.stats.events.fetch_add(1, Ordering::Relaxed);
                    self.stats.total_us.fetch_add(r.micros, Ordering::Relaxed);
                    self.stats.last_us.store(r.micros, Ordering::Relaxed);
                }
                if !s.is_empty() {
                    *self
                        .stats
                        .last_text
                        .write()
                        .unwrap_or_else(PoisonError::into_inner) = s.text();
                }
                s
            }
            None => {
                self.stats.skipped.fetch_add(1, Ordering::Relaxed);
                self.last_hash = None;
                Screen::default()
            }
        };
        *slot = Entry::Ready(ScreenUpdate { pts, screen });
    }
}

/// Where the OCR service stands, for status reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Availability {
    /// `settings.subtitles.ocr` is off and no track asks for OCR.
    Disabled,
    /// The models could not be loaded.
    Unavailable(String),
    /// Running.
    Ready,
}

struct Global {
    dir: Option<PathBuf>,
    threads: usize,
    service: Option<Arc<OcrService>>,
    error: Option<String>,
}

static AUTO: AtomicBool = AtomicBool::new(false);

/// Whether `subtitles: "auto"` includes DVB subtitles read with OCR
/// (`settings.subtitles.ocr`).
#[must_use]
pub fn auto_enabled() -> bool {
    AUTO.load(Ordering::Relaxed)
}

/// Sets [`auto_enabled`].
pub fn set_auto(on: bool) {
    AUTO.store(on, Ordering::Relaxed);
}

/// The status line of a track for status reports: `active`, or why OCR is not running.
#[must_use]
pub fn track_status(key: &str) -> (String, Option<Arc<TrackStats>>) {
    if let Some(stats) = running().and_then(|s| s.track_if_known(key)) {
        return ("active".to_owned(), Some(stats));
    }
    let g = GLOBAL.read().unwrap_or_else(PoisonError::into_inner);
    let status = match g.as_ref() {
        Some(g) if g.error.is_some() => g.error.clone().unwrap_or_default(),
        Some(g) if g.dir.as_deref().is_some_and(|d| !models::present(d)) => {
            "unavailable: run gammity models fetch".to_owned()
        }
        Some(_) => "off".to_owned(),
        None => "unavailable: OCR is not configured".to_owned(),
    };
    (status, None)
}

static GLOBAL: RwLock<Option<Global>> = RwLock::new(None);

/// Sets where the models are and how many workers to run; the service starts on first use
/// ([`global`]). Calling it again with other values replaces a service that is not running
/// yet; a running one keeps its threads.
pub fn configure(data_dir: &Path, threads: usize) {
    let dir = models::dir(data_dir);
    let mut g = GLOBAL.write().unwrap_or_else(PoisonError::into_inner);
    match g.as_mut() {
        Some(cur) if cur.dir.as_deref() == Some(dir.as_path()) => cur.threads = threads.max(1),
        _ => {
            *g = Some(Global {
                dir: Some(dir),
                threads: threads.max(1),
                service: None,
                error: None,
            });
        }
    }
}

/// Like [`configure`], with the models directory itself (tests and tools).
pub fn configure_models(dir: &Path, threads: usize) {
    let mut g = GLOBAL.write().unwrap_or_else(PoisonError::into_inner);
    if g.as_ref()
        .is_some_and(|cur| cur.dir.as_deref() == Some(dir))
    {
        return;
    }
    *g = Some(Global {
        dir: Some(dir.to_owned()),
        threads: threads.max(1),
        service: None,
        error: None,
    });
}

/// The process-wide service, started on first use; `Err` with the reason when the models
/// cannot be loaded (`unavailable: run gammity models fetch`).
///
/// # Errors
///
/// Not configured, or the models are missing or damaged.
pub fn global() -> Result<Arc<OcrService>, String> {
    if let Some(g) = GLOBAL
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        && let Some(s) = &g.service
    {
        return Ok(s.clone());
    }
    let mut guard = GLOBAL.write().unwrap_or_else(PoisonError::into_inner);
    let Some(g) = guard.as_mut() else {
        return Err("unavailable: OCR is not configured".to_owned());
    };
    if let Some(s) = &g.service {
        return Ok(s.clone());
    }
    let Some(dir) = g.dir.clone() else {
        return Err("unavailable: OCR is not configured".to_owned());
    };
    if !models::present(&dir) {
        let reason = format!(
            "unavailable: run gammity models fetch (no models in {})",
            dir.display()
        );
        g.error = Some(reason.clone());
        return Err(reason);
    }
    match OcrService::start(&dir, g.threads) {
        Ok(s) => {
            tracing::info!(threads = g.threads, dir = %dir.display(), "OCR models loaded");
            g.service = Some(s.clone());
            g.error = None;
            Ok(s)
        }
        Err(e) => {
            let reason = format!("unavailable: {e}");
            if g.error.as_deref() != Some(reason.as_str()) {
                tracing::warn!(error = %e, "OCR models cannot be loaded");
            }
            g.error = Some(reason.clone());
            Err(reason)
        }
    }
}

/// The running service, if one was started (does not start it).
#[must_use]
pub fn running() -> Option<Arc<OcrService>> {
    GLOBAL
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .and_then(|g| g.service.clone())
}

/// Whether the models are present in the configured directory (cheap; no loading).
#[must_use]
pub fn models_present() -> bool {
    GLOBAL
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .and_then(|g| g.dir.as_deref().map(models::present))
        .unwrap_or(false)
}

/// Installs a service as the process-wide one (tests and tools).
pub fn install(service: Arc<OcrService>) {
    let mut g = GLOBAL.write().unwrap_or_else(PoisonError::into_inner);
    let threads = service.threads();
    *g = Some(Global {
        dir: None,
        threads,
        service: Some(service),
        error: None,
    });
}

#[cfg(test)]
mod tests {
    use gammity_ts::dvbsub::{DisplayDefinition, RegionBitmap, Rgba};

    use super::*;

    fn set(pts: u64, shade: u8) -> DisplaySet {
        let mut palette = vec![Rgba::TRANSPARENT; 4];
        palette[1] = Rgba::new(255, 255, 255, 255);
        let mut pixels = vec![0u8; 100 * 30];
        for y in 5..25 {
            for x in 10..90 {
                if (x + usize::from(shade)) % 5 != 0 {
                    pixels[y * 100 + x] = 1;
                }
            }
        }
        DisplaySet {
            pts,
            timeout_s: 5,
            display: DisplayDefinition::default(),
            regions: vec![RegionBitmap {
                x: 10,
                y: 500,
                width: 100,
                height: 30,
                pixels,
                palette,
            }],
        }
    }

    #[test]
    fn order_reuse_and_clear() {
        // Without an engine every non-cached set fails and becomes a cleared screen; the
        // order of results must still follow the order of submission.
        let svc = OcrService::with_engine(None, 1);
        let mut c = svc.client("s/100");
        c.submit(set(1000, 0));
        c.submit(set(2000, 0)); // identical: reused
        c.submit(DisplaySet {
            regions: vec![],
            ..set(3000, 0)
        });
        let mut out = Vec::new();
        c.drain(Duration::from_secs(5), &mut out);
        let pts: Vec<u64> = out.iter().map(|u| u.pts).collect();
        assert_eq!(pts, vec![1000, 2000, 3000]);
        assert!(out.iter().all(|u| u.screen.is_empty()));
        assert_eq!(c.stats().reused.load(Ordering::Relaxed), 1);
        assert!(!c.busy());
    }

    #[test]
    fn cache_answers_lines() {
        let svc = OcrService::with_engine(None, 2);
        // Pre-fill the cache of the shared state through a recognition of a known set.
        let s = set(0, 1);
        let lines = preprocess::lines(&s);
        assert_eq!(lines.len(), 1);
        let cache = Mutex::new(Cache::default());
        cache
            .lock()
            .unwrap()
            .put(lines[0].key, "Hallo daar".to_owned());
        let stats = ServiceStats::default();
        let (screen, cached) = recognise(None, &cache, &stats, &s);
        let screen = screen.unwrap();
        assert!(cached);
        assert_eq!(screen.text(), "Hallo daar");
        assert_eq!(screen.rows, SCREEN_ROWS);
        assert!(!screen.at_top());
        assert_eq!(stats.cache_hits.load(Ordering::Relaxed), 1);
        drop(svc);
    }

    #[test]
    fn full_queue_skips() {
        // One worker without an engine is fast, so fill the queue from many clients at
        // once and check that nothing blocks and every set yields exactly one update.
        let svc = OcrService::with_engine(None, 1);
        let mut clients: Vec<OcrClient> = (0..8).map(|i| svc.client(&format!("s/{i}"))).collect();
        for (i, c) in clients.iter_mut().enumerate() {
            for k in 0..10u64 {
                c.submit(set(k * 1000, (k as u8 + i as u8) % 4 + 1));
            }
        }
        for c in &mut clients {
            let mut out = Vec::new();
            c.drain(Duration::from_secs(5), &mut out);
            assert_eq!(out.len(), 10);
        }
    }
}
