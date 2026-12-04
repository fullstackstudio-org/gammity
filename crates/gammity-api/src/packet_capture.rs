//! Packet captures of a stream: a recording of what one input receives or one output sends,
//! as a pcap file (real UDP datagrams for UDP, the TS in synthetic UDP/IP for every other
//! protocol) or as a plain `.ts` file. See `docs/packet-capture.md`.
//!
//! # How it works
//!
//! A capture attaches a [`TapSink`] to the [`TapPoint`] of the input's source or the output's
//! counters (`gammity_core::tap`). The sink is a bounded queue: when the writer behind it falls
//! behind, records are dropped and counted, never waited for, so the stream is not held back.
//! One blocking task per capture writes the queue to `<data_dir>/captures/<id>.pcap|.ts`; a
//! second file, `<id>.json`, holds the [`PacketCapture`] record and is rewritten at the start
//! and the end.
//!
//! # Limits (per server)
//!
//! - [`MAX_RUNNING`] captures at the same time;
//! - [`MAX_SECONDS`] per capture and [`MAX_MB`] MiB per file (defaults [`DEFAULT_SECONDS`] and
//!   [`DEFAULT_MB`]);
//! - [`MAX_TOTAL_BYTES`] for all files together, running captures counted with the size they
//!   may still grow to;
//! - finished captures are removed after [`RETENTION`].

use std::collections::HashMap;
use std::fs;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use gammity_core::SourceSubscription;
use gammity_core::stats::OutputStats;
use gammity_core::tap::{TapKind, TapMode, TapPoint, TapRecord, TapSink};
use gammity_ts::pcap::{Endpoints, PcapWriter};
use tokio_util::sync::CancellationToken;

use crate::dto::{
    PacketCapture, PacketCaptureContent, PacketCaptureEnd, PacketCaptureFormat, PacketCaptureList,
    PacketCaptureSide, PacketCaptureState,
};
use crate::pairing::store::write_private;

/// The directory below `data_dir` that holds the captures.
pub const SUBDIR: &str = "captures";
/// Captures that may run at the same time.
pub const MAX_RUNNING: usize = 3;
/// Longest capture, in seconds.
pub const MAX_SECONDS: u32 = 600;
/// Default length, in seconds.
pub const DEFAULT_SECONDS: u32 = 30;
/// Largest file a capture may be given, in MiB.
pub const MAX_MB: u32 = 1024;
/// Default size limit, in MiB.
pub const DEFAULT_MB: u32 = 128;
/// The disk all captures together may use.
pub const MAX_TOTAL_BYTES: u64 = 4 << 30;
/// How long a finished capture is kept.
pub const RETENTION: Duration = Duration::from_secs(24 * 3600);
/// Records the queue of one capture holds before it starts dropping.
const QUEUE: usize = 16_384;
/// Longest id.
const MAX_ID: usize = 160;
/// How often the janitor looks.
const SWEEP_EVERY: Duration = Duration::from_secs(600);

/// Why a capture could not start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartError {
    /// [`MAX_RUNNING`] captures run already.
    TooManyRunning,
    /// The captures would use more than [`MAX_TOTAL_BYTES`].
    DiskFull {
        /// Bytes used (and reserved for running captures).
        used: u64,
    },
    /// The file could not be created.
    Io(String),
}

/// Where a capture takes its data from.
pub enum TapTarget {
    /// An input: the shared source, held (with an empty demand) while the capture runs.
    Source(Box<SourceSubscription>),
    /// An output: its counters.
    Output(Arc<OutputStats>),
}

impl std::fmt::Debug for TapTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Source(_) => "TapTarget::Source",
            Self::Output(_) => "TapTarget::Output",
        })
    }
}

impl TapTarget {
    fn point(&self) -> &TapPoint {
        match self {
            Self::Source(sub) => &sub.stats().tap,
            Self::Output(stats) => &stats.tap,
        }
    }
}

/// What to capture.
#[derive(Debug, Clone)]
pub struct Spec {
    /// The stream.
    pub stream: String,
    /// Input or output.
    pub side: PacketCaptureSide,
    /// The id of the input or output.
    pub target: String,
    /// The file format.
    pub format: PacketCaptureFormat,
    /// Length, in seconds.
    pub seconds: u32,
    /// Size limit, in bytes.
    pub max_bytes: u64,
    /// Who started it.
    pub by: Option<String>,
}

/// The figures of a running capture, written by its writer.
#[derive(Debug, Default)]
struct Live {
    size: AtomicU64,
    records: AtomicU64,
    /// Records that were real datagrams.
    datagrams: AtomicU64,
}

struct Job {
    meta: Mutex<PacketCapture>,
    live: Live,
    sink: Arc<TapSink>,
    cancel: CancellationToken,
}

/// The captures of this server. Cheap to share; the running ones are kept here, the finished
/// ones are files.
#[derive(Default)]
pub struct PacketCaptures {
    running: Mutex<HashMap<String, Arc<Job>>>,
}

impl std::fmt::Debug for PacketCaptures {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PacketCaptures").finish_non_exhaustive()
    }
}

/// The directory of the captures for `data_dir`.
#[must_use]
pub fn dir_of(data_dir: &Path) -> PathBuf {
    data_dir.join(SUBDIR)
}

/// Whether `id` can be the stem of one of our files (and cannot leave the directory).
#[must_use]
pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_ID
        && !id.starts_with('.')
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn clean(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl PacketCaptures {
    /// Starts a capture of `target`. The writer and the timer run on the tokio runtime that
    /// calls this.
    ///
    /// # Errors
    ///
    /// A limit is reached, or the file cannot be created.
    pub fn start(
        self: &Arc<Self>,
        data_dir: &Path,
        spec: &Spec,
        target: TapTarget,
        parent: &CancellationToken,
    ) -> Result<PacketCapture, StartError> {
        let dir = dir_of(data_dir);
        fs::create_dir_all(&dir).map_err(|e| StartError::Io(e.to_string()))?;
        let mut running = lock(&self.running);
        if running.len() >= MAX_RUNNING {
            return Err(StartError::TooManyRunning);
        }
        let reserved: u64 = running
            .values()
            .map(|j| {
                lock(&j.meta)
                    .max_bytes
                    .saturating_sub(j.live.size.load(Ordering::Relaxed))
            })
            .sum();
        let used = disk_used(&dir) + reserved;
        if used + spec.max_bytes > MAX_TOTAL_BYTES {
            return Err(StartError::DiskFull { used });
        }
        let started_ms = now_ms();
        let id = unique_id(&dir, spec, started_ms);
        let file_name = format!("{id}.{}", spec.format.extension());
        let mut meta = PacketCapture {
            id: id.clone(),
            stream: spec.stream.clone(),
            side: spec.side,
            target: spec.target.clone(),
            format: spec.format,
            state: PacketCaptureState::Running,
            content: None,
            file_name: file_name.clone(),
            started_ms,
            finished_ms: None,
            seconds: spec.seconds,
            max_bytes: spec.max_bytes,
            size_bytes: 0,
            records: 0,
            dropped: 0,
            ended_by: None,
            error: None,
            by: spec.by.clone(),
        };
        let path = dir.join(&file_name);
        let file = fs::File::create(&path).map_err(|e| StartError::Io(e.to_string()))?;
        write_meta(&dir, &meta);
        let mode = match spec.format {
            PacketCaptureFormat::Pcap => TapMode::Packets,
            PacketCaptureFormat::Ts => TapMode::Ts,
        };
        let (sink, rx) = TapSink::new(mode, QUEUE);
        let job = Arc::new(Job {
            meta: Mutex::new(meta.clone()),
            live: Live::default(),
            sink: Arc::clone(&sink),
            cancel: parent.child_token(),
        });
        running.insert(id.clone(), Arc::clone(&job));
        drop(running);
        target.point().attach(&sink);
        meta.content = None;

        let manager = Arc::clone(self);
        let writer = {
            let (job, sink, format, max) = (
                Arc::clone(&job),
                Arc::clone(&sink),
                spec.format,
                spec.max_bytes,
            );
            // A backstop for the writer: it ends by itself soon after the time is up, even
            // when the task that stops it is gone (the server shuts down).
            let deadline =
                std::time::Instant::now() + Duration::from_secs(u64::from(spec.seconds) + 2);
            tokio::task::spawn_blocking(move || {
                write_loop(&rx, file, format, max, &sink, &job.live, deadline)
            })
        };
        let seconds = Duration::from_secs(u64::from(spec.seconds));
        let job2 = Arc::clone(&job);
        tokio::spawn(async move {
            let mut writer = writer;
            let mut end = PacketCaptureEnd::Time;
            let result = tokio::select! {
                r = &mut writer => {
                    // The writer ended by itself: the size limit, or an error.
                    end = PacketCaptureEnd::Size;
                    r
                }
                () = tokio::time::sleep(seconds) => {
                    job2.sink.close();
                    writer.await
                }
                () = job2.cancel.cancelled() => {
                    end = PacketCaptureEnd::Stopped;
                    job2.sink.close();
                    writer.await
                }
            };
            target.point().detach(&job2.sink);
            drop(target);
            let outcome = match result {
                Ok(r) => r,
                Err(e) => Err(io::Error::other(e.to_string())),
            };
            manager.finish(&dir, &id, &job2, end, outcome);
        });
        Ok(snapshot(&job, &meta))
    }

    fn finish(
        &self,
        dir: &Path,
        id: &str,
        job: &Arc<Job>,
        end: PacketCaptureEnd,
        outcome: io::Result<()>,
    ) {
        let mut meta = lock(&job.meta).clone();
        meta = snapshot(job, &meta);
        meta.finished_ms = Some(now_ms());
        match outcome {
            Ok(()) => {
                meta.state = if end == PacketCaptureEnd::Stopped {
                    PacketCaptureState::Stopped
                } else {
                    PacketCaptureState::Done
                };
                meta.ended_by = Some(end);
            }
            Err(e) => {
                meta.state = PacketCaptureState::Failed;
                meta.ended_by = Some(PacketCaptureEnd::Error);
                meta.error = Some(e.to_string());
            }
        }
        write_meta(dir, &meta);
        *lock(&job.meta) = meta;
        lock(&self.running).remove(id);
    }

    /// Asks a running capture to stop; the file keeps what was recorded. False when no such
    /// capture runs.
    pub fn stop(&self, id: &str) -> bool {
        let job = lock(&self.running).get(id).cloned();
        match job {
            Some(job) => {
                job.cancel.cancel();
                true
            }
            None => false,
        }
    }

    /// The capture `id`, running or finished.
    #[must_use]
    pub fn get(&self, data_dir: &Path, id: &str) -> Option<PacketCapture> {
        if !valid_id(id) {
            return None;
        }
        if let Some(job) = lock(&self.running).get(id).cloned() {
            let meta = lock(&job.meta).clone();
            return Some(snapshot(&job, &meta));
        }
        read_meta(&dir_of(data_dir), id)
    }

    /// Every capture, newest first.
    #[must_use]
    pub fn list(&self, data_dir: &Path) -> PacketCaptureList {
        let dir = dir_of(data_dir);
        let mut captures: Vec<PacketCapture> = Vec::new();
        if let Ok(entries) = fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                let Some(id) = name.strip_suffix(".json") else {
                    continue;
                };
                if let Some(meta) = self.get(data_dir, id) {
                    captures.push(meta);
                }
            }
        }
        captures.sort_by(|a, b| b.started_ms.cmp(&a.started_ms).then(b.id.cmp(&a.id)));
        PacketCaptureList {
            captures,
            dir: std::path::absolute(&dir)
                .unwrap_or_else(|_| dir.clone())
                .display()
                .to_string(),
            max_running: u32::try_from(MAX_RUNNING).unwrap_or(u32::MAX),
            max_seconds: MAX_SECONDS,
            max_total_bytes: MAX_TOTAL_BYTES,
            used_bytes: disk_used(&dir),
            retention_hours: u32::try_from(RETENTION.as_secs() / 3600).unwrap_or(u32::MAX),
        }
    }

    /// The file of a finished capture (or the part written so far of a running one).
    #[must_use]
    pub fn file_of(&self, data_dir: &Path, id: &str) -> Option<(PathBuf, PacketCapture)> {
        let meta = self.get(data_dir, id)?;
        let path = dir_of(data_dir).join(&meta.file_name);
        path.is_file().then_some((path, meta))
    }

    /// Stops the capture if it runs and removes its files. False when there was none.
    #[must_use]
    pub fn delete(&self, data_dir: &Path, id: &str) -> bool {
        if !valid_id(id) {
            return false;
        }
        let existed = self.stop(id) || read_meta(&dir_of(data_dir), id).is_some();
        let dir = dir_of(data_dir);
        for ext in ["json", "pcap", "ts"] {
            let _ = fs::remove_file(dir.join(format!("{id}.{ext}")));
        }
        existed
    }

    /// Removes finished captures older than [`RETENTION`], and records of captures that were
    /// running when the server stopped. Returns how many were removed.
    pub fn sweep(&self, data_dir: &Path, now_ms: u64) -> usize {
        let dir = dir_of(data_dir);
        let Ok(entries) = fs::read_dir(&dir) else {
            return 0;
        };
        let keep_ms = u64::try_from(RETENTION.as_millis()).unwrap_or(u64::MAX);
        let mut removed = 0;
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(id) = name.strip_suffix(".json") else {
                continue;
            };
            if lock(&self.running).contains_key(id) {
                continue;
            }
            let Some(mut meta) = read_meta(&dir, id) else {
                continue;
            };
            if meta.state == PacketCaptureState::Running {
                // The server stopped while it recorded.
                meta.state = PacketCaptureState::Failed;
                meta.ended_by = Some(PacketCaptureEnd::Error);
                meta.error = Some("the server stopped while this capture ran".to_owned());
                meta.finished_ms = Some(now_ms);
                meta.size_bytes = fs::metadata(dir.join(&meta.file_name)).map_or(0, |m| m.len());
                write_meta(&dir, &meta);
            }
            let finished = meta.finished_ms.unwrap_or(meta.started_ms);
            if now_ms.saturating_sub(finished) > keep_ms {
                for ext in ["json", "pcap", "ts"] {
                    let _ = fs::remove_file(dir.join(format!("{id}.{ext}")));
                }
                removed += 1;
            }
        }
        removed
    }
}

/// `meta` with the live figures of `job` filled in.
fn snapshot(job: &Job, meta: &PacketCapture) -> PacketCapture {
    let mut m = meta.clone();
    if m.state == PacketCaptureState::Running {
        m.size_bytes = job.live.size.load(Ordering::Relaxed);
        m.records = job.live.records.load(Ordering::Relaxed);
        m.dropped = job.sink.dropped();
        m.content = content_of(m.format, &job.live);
    } else {
        m.dropped = job.sink.dropped();
        m.size_bytes = job.live.size.load(Ordering::Relaxed);
        m.records = job.live.records.load(Ordering::Relaxed);
        m.content = content_of(m.format, &job.live);
    }
    m
}

fn content_of(format: PacketCaptureFormat, live: &Live) -> Option<PacketCaptureContent> {
    if live.records.load(Ordering::Relaxed) == 0 {
        return None;
    }
    Some(match format {
        PacketCaptureFormat::Ts => PacketCaptureContent::Ts,
        PacketCaptureFormat::Pcap if live.datagrams.load(Ordering::Relaxed) > 0 => {
            PacketCaptureContent::Udp
        }
        PacketCaptureFormat::Pcap => PacketCaptureContent::TsInUdp,
    })
}

/// An id that names the stream, the side and the time, and is free in `dir`.
fn unique_id(dir: &Path, spec: &Spec, started_ms: u64) -> String {
    let stamp = i64::try_from(started_ms)
        .ok()
        .and_then(|ms| jiff::Timestamp::from_millisecond(ms).ok())
        .map_or_else(
            || "unknown".to_owned(),
            |t| t.strftime("%Y%m%dT%H%M%SZ").to_string(),
        );
    let mut base = format!(
        "{}-{}-{}-{stamp}",
        clean(&spec.stream),
        spec.side.as_str(),
        clean(&spec.target)
    );
    base.truncate(MAX_ID - 6);
    let mut id = base.clone();
    let mut n = 1_u32;
    while dir.join(format!("{id}.json")).exists() {
        n += 1;
        id = format!("{base}-{n}");
    }
    id
}

fn disk_used(dir: &Path) -> u64 {
    fs::read_dir(dir).map_or(0, |entries| {
        entries
            .flatten()
            .filter_map(|e| e.metadata().ok())
            .filter(std::fs::Metadata::is_file)
            .map(|m| m.len())
            .sum()
    })
}

fn write_meta(dir: &Path, meta: &PacketCapture) {
    if let Ok(body) = serde_json::to_vec(meta) {
        let _ = write_private(&dir.join(format!("{}.json", meta.id)), &body);
    }
}

fn read_meta(dir: &Path, id: &str) -> Option<PacketCapture> {
    let body = fs::read(dir.join(format!("{id}.json"))).ok()?;
    serde_json::from_slice(&body).ok()
}

/// The writer: takes the records of the queue and writes them until the sink is closed, the
/// queue is gone or the size limit is reached.
fn write_loop(
    rx: &Receiver<TapRecord>,
    file: fs::File,
    format: PacketCaptureFormat,
    max_bytes: u64,
    sink: &Arc<TapSink>,
    live: &Live,
    deadline: std::time::Instant,
) -> io::Result<()> {
    let mut out = BufWriter::with_capacity(256 * 1024, file);
    let mut writer = PcapWriter::new();
    let synthetic = Endpoints::synthetic();
    let mut buf: Vec<u8> = Vec::with_capacity(2048);
    if format == PacketCaptureFormat::Pcap {
        out.write_all(&PcapWriter::file_header())?;
        live.size.store(24, Ordering::Relaxed);
    }
    let mut size = live.size.load(Ordering::Relaxed);
    let mut closing = false;
    loop {
        let record = match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(r) => r,
            Err(RecvTimeoutError::Timeout) => {
                if std::time::Instant::now() >= deadline {
                    sink.close();
                }
                if closing || sink.is_closed() {
                    // Take what is still queued, then stop.
                    match rx.try_recv() {
                        Ok(r) => {
                            closing = true;
                            r
                        }
                        Err(_) => break,
                    }
                } else {
                    continue;
                }
            }
            Err(RecvTimeoutError::Disconnected) => break,
        };
        buf.clear();
        let (records, datagrams) = match (format, record.kind) {
            (PacketCaptureFormat::Ts, TapKind::Ts(bytes)) => {
                buf.extend_from_slice(&bytes);
                (u64::try_from(bytes.len() / 188).unwrap_or(0), 0)
            }
            (PacketCaptureFormat::Pcap, TapKind::Datagram { src, dst, data }) => {
                let ends = Endpoints {
                    src: src.unwrap_or(synthetic.src),
                    dst: dst.unwrap_or(synthetic.dst),
                };
                writer.datagram(&mut buf, record.at_ns, ends, &data);
                (1, 1)
            }
            (PacketCaptureFormat::Pcap, TapKind::Ts(bytes)) => {
                let n = writer.ts(&mut buf, record.at_ns, synthetic, &bytes);
                let _ = n;
                (u64::try_from(bytes.len().div_ceil(7 * 188)).unwrap_or(1), 0)
            }
            _ => continue,
        };
        if size + buf.len() as u64 > max_bytes {
            // The limit is a promise: nothing beyond it is written.
            sink.close();
            break;
        }
        out.write_all(&buf)?;
        size += buf.len() as u64;
        live.size.store(size, Ordering::Relaxed);
        live.records.fetch_add(records, Ordering::Relaxed);
        live.datagrams.fetch_add(datagrams, Ordering::Relaxed);
    }
    out.flush()?;
    Ok(())
}

/// Starts the task that removes old captures (every ten minutes, and once at the start).
pub fn spawn_janitor(api: crate::ApiState, cancel: CancellationToken) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(SWEEP_EVERY);
        loop {
            tokio::select! {
                () = cancel.cancelled() => return,
                _ = tick.tick() => {}
            }
            let data_dir = data_dir_of(&api);
            let captures = Arc::clone(api.captures().jobs());
            let _ = tokio::task::spawn_blocking(move || captures.sweep(&data_dir, now_ms())).await;
        }
    });
}

/// The data directory of a server.
#[must_use]
pub fn data_dir_of(api: &crate::ApiState) -> PathBuf {
    let config = api.config();
    gammity_config::history::data_dir(&config.config(), config.path())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("gammity-pcapcap-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn spec(format: PacketCaptureFormat, seconds: u32, max_bytes: u64) -> Spec {
        Spec {
            stream: "news".into(),
            side: PacketCaptureSide::Output,
            target: "udp".into(),
            format,
            seconds,
            max_bytes,
            by: Some("tester".into()),
        }
    }

    fn ts(n: usize) -> Vec<u8> {
        let mut v = vec![0u8; n * 188];
        for p in v.chunks_mut(188) {
            p[0] = 0x47;
            p[1] = 0x1F;
            p[2] = 0xFF;
            p[3] = 0x10;
        }
        v
    }

    #[test]
    fn ids_are_safe_file_stems() {
        assert!(valid_id("news-output-udp-20261203T101500Z"));
        assert!(!valid_id("../etc/passwd"));
        assert!(!valid_id(".hidden"));
        assert!(!valid_id(""));
        let dir = scratch("id");
        let id = unique_id(
            &dir,
            &spec(PacketCaptureFormat::Pcap, 1, 1),
            1_700_000_000_000,
        );
        assert!(valid_id(&id), "{id}");
        assert!(id.starts_with("news-output-udp-2023"), "{id}");
    }

    #[tokio::test]
    async fn a_pcap_capture_of_ts_is_wrapped_and_a_ts_capture_is_plain() {
        let dir = scratch("run");
        let caps = Arc::new(PacketCaptures::default());
        let stats = Arc::new(OutputStats::default());
        let started = caps
            .start(
                &dir,
                &spec(PacketCaptureFormat::Pcap, 1, 1 << 20),
                TapTarget::Output(Arc::clone(&stats)),
                &CancellationToken::new(),
            )
            .unwrap();
        let plain = caps
            .start(
                &dir,
                &spec(PacketCaptureFormat::Ts, 1, 1 << 20),
                TapTarget::Output(Arc::clone(&stats)),
                &CancellationToken::new(),
            )
            .unwrap();
        assert_eq!(started.state, PacketCaptureState::Running);
        for _ in 0..20 {
            stats.tap.ts(&ts(7));
        }
        // The capture ends by itself after its second.
        tokio::time::timeout(Duration::from_secs(5), async {
            while caps.get(&dir, &started.id).unwrap().state == PacketCaptureState::Running {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        let pcap = caps.get(&dir, &started.id).unwrap();
        assert_eq!(pcap.state, PacketCaptureState::Done);
        assert_eq!(pcap.ended_by, Some(PacketCaptureEnd::Time));
        assert_eq!(pcap.content, Some(PacketCaptureContent::TsInUdp));
        assert_eq!(pcap.records, 20);
        assert!(!stats.tap.is_active(), "the tap is detached at the end");
        // The file is a pcap that the reader of the input reads back.
        let (path, _) = caps.file_of(&dir, &started.id).unwrap();
        let bytes = fs::read(path).unwrap();
        let mut reader = gammity_ts::pcap::PcapReader::new();
        reader.push(&bytes);
        let mut total = 0;
        while let Some(rec) = reader.next_record().unwrap() {
            let d = gammity_ts::pcap::decode_udp(rec.linktype, &rec.data).unwrap();
            assert!(gammity_ts::pcap::is_plain_ts(d.payload));
            total += d.payload.len();
        }
        assert_eq!(total, 20 * 7 * 188);
        let ts_meta = caps.get(&dir, &plain.id).unwrap();
        assert_eq!(ts_meta.content, Some(PacketCaptureContent::Ts));
        let (path, _) = caps.file_of(&dir, &plain.id).unwrap();
        assert_eq!(fs::read(path).unwrap(), ts(7).repeat(20));
        let list = caps.list(&dir);
        assert_eq!(list.captures.len(), 2);
        assert!(list.used_bytes > 0);
        assert!(caps.delete(&dir, &started.id));
        assert!(caps.get(&dir, &started.id).is_none());
        fs::remove_dir_all(dir).ok();
    }

    async fn wait_until_over(caps: &PacketCaptures, dir: &Path, id: &str) -> PacketCapture {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let c = caps.get(dir, id).unwrap();
                if c.state != PacketCaptureState::Running {
                    return c;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn the_size_limit_ends_a_capture_and_the_file_never_exceeds_it() {
        let dir = scratch("size");
        let caps = Arc::new(PacketCaptures::default());
        let stats = Arc::new(OutputStats::default());
        // Room for two chunks of 7 packets and a bit more.
        let limit = 2 * 7 * 188 + 100;
        let c = caps
            .start(
                &dir,
                &spec(PacketCaptureFormat::Ts, 30, limit),
                TapTarget::Output(Arc::clone(&stats)),
                &CancellationToken::new(),
            )
            .unwrap();
        for _ in 0..10 {
            stats.tap.ts(&ts(7));
        }
        let done = wait_until_over(&caps, &dir, &c.id).await;
        assert_eq!(done.state, PacketCaptureState::Done);
        assert_eq!(done.ended_by, Some(PacketCaptureEnd::Size));
        assert_eq!(done.size_bytes, 2 * 7 * 188);
        let (path, _) = caps.file_of(&dir, &c.id).unwrap();
        assert_eq!(fs::metadata(path).unwrap().len(), 2 * 7 * 188);
        fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn a_stop_keeps_what_was_recorded_and_a_slow_writer_never_blocks_the_producer() {
        let dir = scratch("stop");
        let caps = Arc::new(PacketCaptures::default());
        let target = Arc::new(OutputStats::default());
        let c = caps
            .start(
                &dir,
                &spec(PacketCaptureFormat::Ts, 30, 1 << 20),
                TapTarget::Output(Arc::clone(&target)),
                &CancellationToken::new(),
            )
            .unwrap();
        target.tap.ts(&ts(1));
        tokio::time::sleep(Duration::from_millis(250)).await;
        assert!(caps.stop(&c.id));
        let done = wait_until_over(&caps, &dir, &c.id).await;
        assert_eq!(done.state, PacketCaptureState::Stopped);
        assert_eq!(done.ended_by, Some(PacketCaptureEnd::Stopped));
        assert_eq!(done.records, 1);
        // A capture whose queue is full drops and never waits.
        let busy = Arc::new(OutputStats::default());
        let (sink, _rx) = TapSink::new(TapMode::Ts, 4);
        busy.tap.attach(&sink);
        let began = std::time::Instant::now();
        for _ in 0..100_000 {
            busy.tap.ts(&ts(7));
        }
        assert!(began.elapsed() < Duration::from_secs(5));
        assert!(sink.dropped() > 0);
        fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn limits_refuse_a_capture_and_a_shutdown_ends_the_rest() {
        let dir = scratch("refuse");
        let caps = Arc::new(PacketCaptures::default());
        let shutdown = CancellationToken::new();
        let huge = spec(PacketCaptureFormat::Ts, 1, MAX_TOTAL_BYTES + 1);
        let err = caps
            .start(
                &dir,
                &huge,
                TapTarget::Output(Arc::new(OutputStats::default())),
                &shutdown,
            )
            .unwrap_err();
        assert!(matches!(err, StartError::DiskFull { .. }));
        let mut ids = Vec::new();
        for _ in 0..MAX_RUNNING {
            let c = caps
                .start(
                    &dir,
                    &spec(PacketCaptureFormat::Ts, 30, 1 << 20),
                    TapTarget::Output(Arc::new(OutputStats::default())),
                    &shutdown,
                )
                .unwrap();
            ids.push(c.id);
        }
        let err = caps
            .start(
                &dir,
                &spec(PacketCaptureFormat::Ts, 30, 1 << 20),
                TapTarget::Output(Arc::new(OutputStats::default())),
                &shutdown,
            )
            .unwrap_err();
        assert_eq!(err, StartError::TooManyRunning);
        // The server shuts down: every capture ends, with what it has.
        shutdown.cancel();
        for id in &ids {
            let c = wait_until_over(&caps, &dir, id).await;
            assert_eq!(c.state, PacketCaptureState::Stopped);
        }
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn old_captures_are_swept_and_interrupted_ones_are_failed() {
        let dir = scratch("sweep");
        let caps = PacketCaptures::default();
        let cdir = dir_of(&dir);
        fs::create_dir_all(&cdir).unwrap();
        let mk = |id: &str, state: PacketCaptureState, finished: Option<u64>, started: u64| {
            let meta = PacketCapture {
                id: id.into(),
                stream: "s".into(),
                side: PacketCaptureSide::Input,
                target: "i".into(),
                format: PacketCaptureFormat::Ts,
                state,
                content: None,
                file_name: format!("{id}.ts"),
                started_ms: started,
                finished_ms: finished,
                seconds: 1,
                max_bytes: 1,
                size_bytes: 0,
                records: 0,
                dropped: 0,
                ended_by: None,
                error: None,
                by: None,
            };
            write_meta(&cdir, &meta);
            fs::write(cdir.join(format!("{id}.ts")), b"x").unwrap();
        };
        let day = 24 * 3600 * 1000;
        mk("old", PacketCaptureState::Done, Some(1_000), 900);
        mk(
            "fresh",
            PacketCaptureState::Done,
            Some(2 * day),
            2 * day - 10,
        );
        mk("crashed", PacketCaptureState::Running, None, 2 * day);
        assert_eq!(caps.sweep(&dir, 2 * day + 5_000), 1);
        assert!(caps.get(&dir, "old").is_none());
        assert!(!cdir.join("old.ts").exists());
        assert!(caps.get(&dir, "fresh").is_some());
        let crashed = caps.get(&dir, "crashed").unwrap();
        assert_eq!(crashed.state, PacketCaptureState::Failed);
        assert!(crashed.error.unwrap().contains("stopped"));
        fs::remove_dir_all(dir).ok();
    }
}
