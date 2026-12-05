//! [`MirrorWorker`]: the copy loop of one mirrored archive (AD-53 `mirror`, task 15L.9).
//!
//! - **Providers**: the [`ProviderSource`] ranks the upstreams that may serve the archive
//!   (the resolver's order). Every one is asked for its extent list; the one with the most
//!   complete range within the local retention is used (the newest data first, then the
//!   longest coverage), one that failed recently last. When it fails the worker starts over
//!   with the next. When no upstream shares the raw archive the state is `not_shared` and
//!   nothing else happens (the mirror never falls back to relaying).
//! - **Two transfers per upstream at most**, run side by side: the *live tail* follows the
//!   upstream's open extent (long-polling its index, then copying the data of every new
//!   record, data before record) and takes over the next extent when the upstream rolls; the
//!   *backfill* downloads the sealed extents that are missing within the local retention,
//!   oldest first ([`super::plan`]), into resumable part files, verifies and places them.
//! - **Bandwidth**: every data read pays the shared [`Throttle`] first.
//! - **Status**: state, provider, lag (the upstream's newest data against ours), bytes behind
//!   and bytes copied ([`MirrorStatus`]).

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use bytes::Bytes;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use super::mirror::{
    Expected, MirrorWriter, PartPaths, TailPosition, checksum, is_paused, part_paths,
};
use super::protocol::{ExtentFile, ExtentSource, RemoteExtent, SourceError};
use super::throttle::Throttle;
use super::{Job, MirrorState, MirrorStatus, TailStart, keep_from, plan, tail_start};
use crate::Clock;
use crate::format::{HEADER_LEN, MAX_INDEX_LEN, RECORD_LEN, Record};
use crate::index::ExtentInfo;
use crate::index::read;
use crate::reader::ArchiveReader;

/// The upstreams a mirror may copy from, best first.
#[derive(Debug, Clone, Default)]
pub struct Providers {
    /// The sources, in the resolver's order.
    pub sources: Vec<Arc<dyn ExtentSource>>,
    /// Some upstream offers the stream's catch-up but not its raw archive.
    pub not_shared: bool,
}

/// Ranks the upstreams of one mirrored stream (asked again at every start of a session).
pub trait ProviderSource: Send + Sync {
    /// The providers now.
    fn providers(&self) -> Providers;
}

/// Timing of a [`MirrorWorker`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MirrorOptions {
    /// Largest data read (default 4 MiB).
    pub chunk: u64,
    /// The tail lists the upstream again after this long without new records (default 5 s).
    pub relist: Duration,
    /// The backfill looks for missing extents again after this long (default 30 s).
    pub backfill_every: Duration,
    /// Pause after a failed session (default 5 s).
    pub retry: Duration,
    /// Pause while no upstream shares the archive (default 30 s).
    pub not_shared_retry: Duration,
    /// Longest an extent list may take (default 30 s).
    pub list_timeout: Duration,
    /// First pause before an extent whose download was refused (or vanished) is tried
    /// again; it doubles up to [`MirrorOptions::max_backoff`] (default 1 min).
    pub refused_backoff: Duration,
    /// Longest such pause (default 1 h).
    pub max_backoff: Duration,
    /// Pause after a busy answer (`429`/`503`) before the same request is repeated
    /// (default 1 s); after 10 in a row the session ends.
    pub busy_retry: Duration,
}

impl Default for MirrorOptions {
    fn default() -> Self {
        Self {
            chunk: 4 << 20,
            relist: Duration::from_secs(5),
            backfill_every: Duration::from_secs(30),
            retry: Duration::from_secs(5),
            not_shared_retry: Duration::from_secs(30),
            list_timeout: Duration::from_secs(30),
            refused_backoff: Duration::from_secs(60),
            max_backoff: Duration::from_secs(3600),
            busy_retry: Duration::from_secs(1),
        }
    }
}

/// Why a session ended.
#[derive(Debug)]
enum Fail {
    Source(SourceError),
    Io(io::Error),
}

impl From<SourceError> for Fail {
    fn from(e: SourceError) -> Self {
        Self::Source(e)
    }
}

impl From<io::Error> for Fail {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

impl std::fmt::Display for Fail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Source(e) => write!(f, "{e}"),
            Self::Io(e) => write!(f, "writing the copy: {e}"),
        }
    }
}

/// "No tail" in [`MirrorWorker::tail_from`].
const NO_TAIL: i64 = i64::MAX;

/// The live counters behind the status.
#[derive(Debug, Default)]
struct Live {
    tail_caught_up: AtomicBool,
    tail_behind: AtomicU64,
    backfill_behind: AtomicU64,
    upstream_end_ms: AtomicI64,
    bytes_total: AtomicU64,
}

/// The copy loop of one mirrored archive; see the module docs.
pub struct MirrorWorker {
    writer: Arc<Mutex<MirrorWriter>>,
    reader: ArchiveReader,
    providers: Arc<dyn ProviderSource>,
    throttle: Arc<Throttle>,
    status: Arc<Mutex<MirrorStatus>>,
    clock: Arc<dyn Clock>,
    opts: MirrorOptions,
    /// The upstream extent the tail copies ([`NO_TAIL`]: none); the backfill leaves it and
    /// everything newer alone.
    tail_from: AtomicI64,
    live: Live,
    /// Upstream extents whose download was refused: when they may be tried again, and the
    /// pause after the next refusal.
    backoff: Mutex<HashMap<i64, (Instant, Duration)>>,
    /// The provider copied from last (kept while it stays usable).
    last_provider: Mutex<Option<String>>,
}

impl std::fmt::Debug for MirrorWorker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MirrorWorker")
            .field("archive", &self.reader.name())
            .finish_non_exhaustive()
    }
}

/// Runs `f` on the writer, on the blocking pool.
async fn on_writer<T: Send + 'static>(
    writer: &Arc<Mutex<MirrorWriter>>,
    f: impl FnOnce(&mut MirrorWriter) -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    let w = Arc::clone(writer);
    tokio::task::spawn_blocking(move || {
        let mut guard = w.lock().unwrap_or_else(PoisonError::into_inner);
        f(&mut guard)
    })
    .await
    .map_err(|e| io::Error::other(e.to_string()))?
}

/// Runs `f` on the blocking pool.
pub(super) async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| io::Error::other(e.to_string()))?
}

/// Decodes the records of an index body (after the header): all of them, CRC checked.
/// Trailing bytes of an incomplete record are ignored.
fn decode_records(body: &[u8]) -> Result<Vec<Record>, SourceError> {
    body.as_chunks::<RECORD_LEN>()
        .0
        .iter()
        .map(|c| {
            Record::decode(c).map_err(|e| {
                SourceError::Unavailable(format!("the upstream sent a bad index record: {e}"))
            })
        })
        .collect()
}

impl MirrorWorker {
    /// A worker writing through `writer`, copying from what `providers` names, paced by
    /// `throttle`, reporting into `status`.
    pub fn new(
        writer: MirrorWriter,
        providers: Arc<dyn ProviderSource>,
        throttle: Arc<Throttle>,
        status: Arc<Mutex<MirrorStatus>>,
        clock: Arc<dyn Clock>,
        opts: MirrorOptions,
    ) -> Self {
        let reader = writer.reader();
        Self {
            writer: Arc::new(Mutex::new(writer)),
            reader,
            providers,
            throttle,
            status,
            clock,
            opts,
            tail_from: AtomicI64::new(NO_TAIL),
            live: Live::default(),
            backoff: Mutex::new(HashMap::new()),
            last_provider: Mutex::new(None),
        }
    }

    fn set_status(&self, f: impl FnOnce(&mut MirrorStatus)) {
        let mut s = self.status.lock().unwrap_or_else(PoisonError::into_inner);
        f(&mut s);
    }

    /// Recomputes lag, bytes behind and the syncing/live state from the live counters.
    fn refresh_status(&self) {
        let local_end = self.reader.extents().last().map(|e| e.end_ms);
        let up_end = self.live.upstream_end_ms.load(Ordering::Relaxed);
        let lag = match local_end {
            Some(l) if up_end > i64::MIN => Some((up_end - l).max(0)),
            None if up_end > i64::MIN => Some(self.clock.now_ms().saturating_sub(up_end).max(0)),
            _ => None,
        };
        let behind = self.live.tail_behind.load(Ordering::Relaxed)
            + self.live.backfill_behind.load(Ordering::Relaxed);
        let caught_up = self.live.tail_caught_up.load(Ordering::Relaxed);
        let total = self.live.bytes_total.load(Ordering::Relaxed);
        self.set_status(|s| {
            s.lag_ms = lag;
            s.bytes_behind = behind;
            s.bytes_total = total;
            if matches!(s.state, MirrorState::Syncing | MirrorState::Live) {
                s.state = if caught_up && behind == 0 {
                    MirrorState::Live
                } else {
                    MirrorState::Syncing
                };
            }
        });
    }

    fn note_upstream_end(&self, end_ms: i64) {
        self.live
            .upstream_end_ms
            .fetch_max(end_ms, Ordering::Relaxed);
    }

    /// Runs until `cancel`, then seals the tail.
    pub async fn run(self, cancel: CancellationToken) {
        let mut failed: HashMap<String, Instant> = HashMap::new();
        while !cancel.is_cancelled() {
            let (writable, resumable) = {
                let w = self.writer.lock().unwrap_or_else(PoisonError::into_inner);
                (w.writable().is_ok(), w.may_resume())
            };
            if !resumable {
                break;
            }
            if !writable {
                self.pause_copy().await;
                tokio::select! {
                    () = cancel.cancelled() => break,
                    () = tokio::time::sleep(self.opts.retry) => {}
                }
                continue;
            }
            let pause = match self.round(&cancel, &mut failed).await {
                None => break,
                Some(p) => p,
            };
            tokio::select! {
                () = cancel.cancelled() => break,
                () = tokio::time::sleep(pause) => {}
            }
        }
        let name = self.reader.name();
        if let Err(e) = on_writer(&self.writer, MirrorWriter::close).await {
            warn!(archive = %name, error = %e, "sealing the mirrored extent failed");
        }
    }

    /// One provider choice and session. `None` when cancelled, else the pause before the
    /// next round.
    async fn round(
        &self,
        cancel: &CancellationToken,
        failed: &mut HashMap<String, Instant>,
    ) -> Option<Duration> {
        let p = self.providers.providers();
        if p.sources.is_empty() {
            return Some(self.idle_without_provider(p.not_shared, None));
        }
        let mut lists = Vec::new();
        let mut not_shared = p.not_shared;
        let mut last = None;
        for s in p.sources {
            match tokio::time::timeout(self.opts.list_timeout, s.list(None, None)).await {
                Ok(Ok(l)) => lists.push((s, l)),
                Ok(Err(SourceError::NotShared)) => not_shared = true,
                Ok(Err(e)) => last = Some(format!("upstream \"{}\": {e}", s.id())),
                Err(_) => last = Some(format!("upstream \"{}\": timed out", s.id())),
            }
        }
        if lists.is_empty() {
            return Some(self.idle_without_provider(not_shared, last));
        }
        // Only providers of the same archive (or one that continues it with higher
        // sequences): a copy cannot go back in sequence.
        let newest = self.reader.extents().last().copied();
        let (usable, refused): (Vec<_>, Vec<_>) = lists
            .into_iter()
            .partition(|(_, l)| compatible(newest.as_ref(), l));
        let mut lists = usable;
        if lists.is_empty() {
            let names: Vec<String> = refused.iter().map(|(s, _)| s.id().to_owned()).collect();
            let text = format!(
                "the archive of upstream(s) {} does not continue this copy (lower sequence \
                 numbers: another recording of the stream); not copied",
                names.join(", ")
            );
            warn!(archive = %self.reader.name(), "DVR mirror: {text}");
            self.set_status(|s| {
                s.provider = None;
                s.state = MirrorState::ProviderIncompatible;
                s.last_error = Some(text);
            });
            return Some(self.opts.not_shared_retry);
        }
        let sticky = self
            .last_provider
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let retention = *read(self.reader_shared_retention());
        let now = self.clock.now_ms();
        let recent = |id: &str| {
            failed
                .get(id)
                .is_some_and(|t| t.elapsed() < Duration::from_secs(60))
        };
        // Recently failed ones last; then the one copied from so far (when it holds the newest
        // local data); then the newest data; then the longest coverage.
        lists.sort_by_key(|(s, l)| {
            let same_lineage = sticky.as_deref() == Some(s.id())
                && newest.is_none_or(|n| {
                    l.iter()
                        .any(|e| e.first_seq <= n.last_seq && n.last_seq <= e.last_seq)
                });
            let keep = keep_from(l, &retention, now).unwrap_or(i64::MIN);
            let covered: i64 = l
                .iter()
                .filter(|e| e.end_ms > keep)
                .map(|e| e.end_ms - e.start_ms.max(keep))
                .sum();
            let latest = l.iter().map(|e| e.end_ms).max().unwrap_or(i64::MIN);
            (
                recent(s.id()),
                !same_lineage,
                std::cmp::Reverse(latest / 10_000),
                std::cmp::Reverse(covered),
            )
        });
        let (source, list) = lists.swap_remove(0);
        let id = source.id().to_owned();
        *self
            .last_provider
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(id.clone());
        self.set_status(|s| {
            if s.provider.as_deref() != Some(id.as_str()) {
                info!(archive = %self.reader.name(), upstream = %id, "DVR mirror copies from this upstream");
            }
            s.provider = Some(id.clone());
            s.state = MirrorState::Syncing;
            s.last_error = None;
        });
        let result = tokio::select! {
            () = cancel.cancelled() => return None,
            r = self.session(&source, list) => r,
        };
        // A tail left open stays the tail's: the backfill must not copy that extent beside it.
        let open = self
            .writer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .tail()
            .map_or(NO_TAIL, |t| t.upstream_name);
        self.tail_from.store(open, Ordering::Relaxed);
        self.live.tail_caught_up.store(false, Ordering::Relaxed);
        let e = match result {
            Ok(()) => return None,
            Err(e) => e,
        };
        if let Fail::Io(io) = &e
            && is_paused(io)
        {
            self.pause_copy().await;
            return Some(self.opts.retry);
        }
        if matches!(e, Fail::Io(_)) {
            // A write problem: whatever the tail holds is sealed; the next session starts a
            // new one. (After a source error the tail stays open and is resumed.)
            if let Err(err) = on_writer(&self.writer, MirrorWriter::close).await {
                warn!(archive = %self.reader.name(), error = %err, "sealing the mirrored extent failed");
            }
        }
        let renamed = matches!(&e, Fail::Io(io) if io.kind() == io::ErrorKind::Interrupted);
        if !renamed {
            failed.insert(id.clone(), Instant::now());
        }
        let text = format!("upstream \"{id}\": {e}");
        warn!(archive = %self.reader.name(), "DVR mirror: {text}");
        let state = match &e {
            Fail::Source(SourceError::NotShared) => MirrorState::NotShared,
            Fail::Source(_) => MirrorState::Unavailable,
            Fail::Io(_) if renamed => MirrorState::Syncing,
            Fail::Io(_) => MirrorState::Error,
        };
        if matches!(e, Fail::Io(_))
            && let Ok(w) = self.writer.lock()
        {
            w.set_error(Some(text.clone()));
        }
        self.set_status(|s| {
            s.state = state;
            s.last_error = Some(text);
        });
        Some(self.opts.retry)
    }

    /// The archive takes no writes now: seal the tail, say so.
    async fn pause_copy(&self) {
        if let Err(e) = on_writer(&self.writer, MirrorWriter::close).await {
            warn!(archive = %self.reader.name(), error = %e, "sealing the mirrored extent failed");
        }
        self.tail_from.store(NO_TAIL, Ordering::Relaxed);
        self.set_status(|s| {
            s.state = MirrorState::Paused;
            s.last_error = Some(
                "the archive takes no writes now (paused, disk pressure or disabled)".to_owned(),
            );
        });
    }

    /// Ends the session when the archive takes no writes now (paused, disk pressure).
    fn check_writable(&self) -> Result<(), Fail> {
        self.writer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .writable()
            .map_err(Fail::Io)
    }

    /// The directory of the partial downloads (follows a rename of the archive).
    fn part_dir(&self) -> PathBuf {
        self.reader.shared().dir().join(super::mirror::PART_DIR)
    }

    fn reader_shared_retention(&self) -> &std::sync::RwLock<crate::RetentionConfig> {
        &self.reader.shared().retention
    }

    fn idle_without_provider(&self, not_shared: bool, last: Option<String>) -> Duration {
        self.set_status(|s| {
            s.provider = None;
            if not_shared {
                s.state = MirrorState::NotShared;
                s.last_error = Some(
                    "the upstream does not give the raw archive to this server (share dvr_mirror missing, or storage_sync is off there)"
                        .to_owned(),
                );
            } else {
                s.state = MirrorState::Unavailable;
                s.last_error =
                    Some(last.unwrap_or_else(|| "no upstream offers this archive".to_owned()));
            }
        });
        if not_shared {
            self.opts.not_shared_retry
        } else {
            self.opts.retry
        }
    }

    /// The tail and the backfill against one provider until one of them fails.
    async fn session(
        &self,
        source: &Arc<dyn ExtentSource>,
        list: Vec<RemoteExtent>,
    ) -> Result<(), Fail> {
        if let Some(e) = list.iter().map(|e| e.end_ms).max() {
            self.note_upstream_end(e);
        }
        tokio::select! {
            r = self.tail_loop(source, list.clone()) => r,
            r = self.backfill_loop(source, list) => r,
        }
    }

    // ---- the live tail ---------------------------------------------------------------------

    async fn tail_loop(
        &self,
        s: &Arc<dyn ExtentSource>,
        mut list: Vec<RemoteExtent>,
    ) -> Result<(), Fail> {
        let mut listed_at = Instant::now();
        let mut carry: Vec<u8> = Vec::new();
        // A tail left open by a session that failed (the upstream was busy, restarted, a read
        // timed out): resumed when this provider still has that extent and more of it (or
        // its seal), else sealed here.
        let mut cur: Option<TailPosition> = on_writer(&self.writer, |w| Ok(w.tail())).await?;
        if let Some(t) = cur {
            let resumable = list.iter().any(|e| {
                e.name_secs() == Some(t.upstream_name)
                    && (!e.sealed || e.index_len > t.next_index_offset)
            });
            if resumable {
                self.tail_from.store(t.upstream_name, Ordering::Relaxed);
            } else {
                self.seal_tail(None).await?;
                cur = None;
            }
        }
        // The extent list of the tail only needs the newest extents.
        let tail_list = |from: Option<i64>| async move { s.list(from, None).await };
        let mut tail_start_ms: Option<i64> = None;
        // While waiting for the first record to copy: the upstream extent and the index
        // length seen.
        let mut pending: Option<(i64, u64)> = None;
        loop {
            self.check_writable()?;
            let Some(pos) = cur else {
                let open = list
                    .iter()
                    .filter(|e| !e.sealed)
                    .filter_map(|e| e.name_secs().map(|n| (n, e)))
                    .max_by_key(|(n, _)| *n);
                let Some((name, open)) = open else {
                    // Nothing open upstream (it does not record now): the backfill has it all.
                    self.tail_from.store(NO_TAIL, Ordering::Relaxed);
                    tail_start_ms = None;
                    self.live.tail_behind.store(0, Ordering::Relaxed);
                    self.live.tail_caught_up.store(true, Ordering::Relaxed);
                    self.refresh_status();
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    list = tail_list(tail_start_ms).await?;
                    listed_at = Instant::now();
                    pending = None;
                    continue;
                };
                self.tail_from.store(name, Ordering::Relaxed);
                tail_start_ms = Some(open.start_ms);
                self.note_upstream_end(open.end_ms);
                if let Some((p, seen)) = pending
                    && p == name
                {
                    // Wait for the index to grow before looking again.
                    let grown = self.wait_index(s, name, seen).await;
                    match grown {
                        Ok(b) if b.is_empty() => {
                            if listed_at.elapsed() >= self.opts.relist {
                                list = tail_list(tail_start_ms).await?;
                                listed_at = Instant::now();
                            }
                            self.live.tail_caught_up.store(true, Ordering::Relaxed);
                            self.refresh_status();
                            continue;
                        }
                        Ok(_) => {}
                        Err(SourceError::NotFound) => {
                            list = tail_list(tail_start_ms).await?;
                            listed_at = Instant::now();
                            pending = None;
                            continue;
                        }
                        Err(e) => return Err(e.into()),
                    }
                }
                match self.start_tail(s, name, open).await? {
                    Started::Copying(p) => {
                        cur = Some(p);
                        pending = None;
                        carry.clear();
                    }
                    Started::Waiting(seen) => pending = Some((name, seen)),
                    Started::Gone => {
                        list = tail_list(tail_start_ms).await?;
                        listed_at = Instant::now();
                        pending = None;
                    }
                }
                continue;
            };
            let offset = pos.next_index_offset + carry.len() as u64;
            self.check_writable()?;
            let bytes = match self.wait_index(s, pos.upstream_name, offset).await {
                Ok(b) => b,
                Err(SourceError::NotFound) => {
                    // Deleted upstream (retention), or removed by its recovery: keep what we
                    // have.
                    self.seal_tail(None).await?;
                    cur = None;
                    list = tail_list(tail_start_ms).await?;
                    listed_at = Instant::now();
                    continue;
                }
                Err(e) => return Err(e.into()),
            };
            if bytes.is_empty() {
                on_writer(&self.writer, MirrorWriter::maybe_sync).await?;
                self.live.tail_caught_up.store(true, Ordering::Relaxed);
                self.live.tail_behind.store(0, Ordering::Relaxed);
                self.refresh_status();
                if listed_at.elapsed() >= self.opts.relist {
                    list = tail_list(tail_start_ms).await?;
                    listed_at = Instant::now();
                    if let Some(e) = list.iter().map(|e| e.end_ms).max() {
                        self.note_upstream_end(e);
                    }
                    let mine = list
                        .iter()
                        .find(|e| e.name_secs() == Some(pos.upstream_name));
                    let stuck = match mine {
                        None => true,
                        // Sealed with an index no longer than what we read: its seal is
                        // behind us (the upstream cut the extent after a crash there).
                        Some(e) => e.sealed && e.index_len <= offset,
                    };
                    if stuck {
                        self.seal_tail(None).await?;
                        cur = None;
                    }
                }
                continue;
            }
            self.live.tail_caught_up.store(false, Ordering::Relaxed);
            carry.extend_from_slice(&bytes);
            let whole = carry.len() / RECORD_LEN * RECORD_LEN;
            let records = decode_records(&carry[..whole])?;
            carry.drain(..whole);
            for rec in records {
                if rec.is_seal() {
                    let identical = cur.is_some_and(|c| c.identical);
                    let sealed = self.seal_tail(Some(rec)).await?;
                    cur = None;
                    carry.clear();
                    list = tail_list(tail_start_ms).await?;
                    listed_at = Instant::now();
                    if identical && let Some(info) = sealed {
                        self.check_copy(pos.upstream_name, info.name_secs, &list)
                            .await;
                    }
                    break;
                }
                self.note_upstream_end(rec.end_unix_ms());
                cur = Some(self.copy_record(s, pos.upstream_name, rec).await?);
            }
            // A poll answers everything committed beyond the offset: once it is copied, the
            // tail is level with the upstream as of that answer.
            if cur.is_some() && carry.is_empty() {
                self.live.tail_caught_up.store(true, Ordering::Relaxed);
                self.refresh_status();
            }
        }
    }

    /// Starts the tail of the open upstream extent `open` (`name`).
    async fn start_tail(
        &self,
        s: &Arc<dyn ExtentSource>,
        name: i64,
        open: &RemoteExtent,
    ) -> Result<Started, Fail> {
        let Some(index) = self
            .read_whole(s, name, ExtentFile::Index, MAX_INDEX_LEN)
            .await?
        else {
            return Ok(Started::Gone);
        };
        if index.len() < HEADER_LEN {
            return Ok(Started::Waiting(index.len() as u64));
        }
        let header = index.slice(..HEADER_LEN);
        let records = decode_records(&index[HEADER_LEN..])?;
        let seen = (HEADER_LEN + records.len() * RECORD_LEN) as u64;
        let local = self.reader.extents();
        let start = tail_start(&local, open);
        let first = records.iter().enumerate().find(|(_, r)| {
            !r.is_seal()
                && match start {
                    TailStart::First => true,
                    TailStart::After { seq, ms } => {
                        seq.is_none_or(|q| r.sequence > q) && r.start_unix_ms >= ms
                    }
                }
        });
        let Some((k, first)) = first.map(|(k, r)| (k, *r)) else {
            if records.last().is_some_and(Record::is_seal) {
                // Sealed meanwhile and nothing new in it: the next extent.
                return Ok(Started::Gone);
            }
            return Ok(Started::Waiting(seen));
        };
        let k32 =
            u32::try_from(k).map_err(|_| SourceError::Unavailable("index too long".into()))?;
        let hdr = header.clone();
        let pos = on_writer(&self.writer, move |w| w.begin_tail(name, &hdr, k32, &first)).await?;
        let mut pos = pos;
        for rec in &records[k..] {
            if rec.is_seal() {
                self.seal_tail(Some(*rec)).await?;
                return Ok(Started::Gone);
            }
            self.note_upstream_end(rec.end_unix_ms());
            pos = self.copy_record(s, name, *rec).await?;
        }
        Ok(Started::Copying(pos))
    }

    /// Copies the data of upstream record `rec` of extent `name` and appends it.
    async fn copy_record(
        &self,
        s: &Arc<dyn ExtentSource>,
        name: i64,
        rec: Record,
    ) -> Result<TailPosition, Fail> {
        let end = rec.data_end();
        self.live
            .tail_behind
            .store(u64::from(rec.len), Ordering::Relaxed);
        let mut parts = Vec::new();
        let mut off = rec.offset;
        while off < end {
            let want = (end - off).min(self.opts.chunk);
            let bytes = self
                .read_paced(s, name, ExtentFile::Data, off, want)
                .await?;
            if bytes.is_empty() {
                return Err(SourceError::Unavailable(
                    "the upstream's data are shorter than its index".to_owned(),
                )
                .into());
            }
            off += bytes.len() as u64;
            parts.push(bytes);
        }
        let pos = on_writer(&self.writer, move |w| {
            w.append(&rec, &parts)?;
            w.tail()
                .ok_or_else(|| io::Error::other("the tail vanished"))
        })
        .await?;
        self.live.tail_behind.store(0, Ordering::Relaxed);
        self.refresh_status();
        Ok(pos)
    }

    async fn seal_tail(&self, upstream_seal: Option<Record>) -> Result<Option<ExtentInfo>, Fail> {
        Ok(on_writer(&self.writer, move |w| w.seal_tail(upstream_seal.as_ref())).await?)
    }

    /// After a byte-identical copy of upstream extent `upstream` was sealed as `local`: its
    /// checksum must be the upstream's. A difference is counted (`diverged`) and logged; the
    /// copy is kept (it is never rewritten).
    async fn check_copy(&self, upstream: i64, local: i64, list: &[RemoteExtent]) {
        let Some(want) = list
            .iter()
            .find(|e| e.name_secs() == Some(upstream))
            .and_then(|e| e.sha256.clone())
        else {
            return;
        };
        let reader = self.reader.clone();
        let got = blocking(move || {
            let dir = reader.shared().dir();
            crate::reader::read_sum(&crate::extent::extent_paths(&dir, local).sum)
        })
        .await;
        if let Ok(got) = got
            && !got.eq_ignore_ascii_case(&want)
        {
            warn!(archive = %self.reader.name(), extent = local, "the sealed copy differs from the upstream's extent (checksum)");
            self.set_status(|s| s.diverged += 1);
        }
    }

    /// The long poll of the tail, repeated after a busy answer. Long polls carry index bytes
    /// only: they take no transfer slot and do not pay the bandwidth cap.
    async fn wait_index(
        &self,
        s: &Arc<dyn ExtentSource>,
        name: i64,
        offset: u64,
    ) -> Result<Bytes, SourceError> {
        let mut busy = 0;
        loop {
            match s.wait_index(name, offset).await {
                Err(SourceError::Busy) if busy < 10 => {
                    busy += 1;
                    tokio::time::sleep(self.opts.busy_retry).await;
                }
                r => return r,
            }
        }
    }

    /// A data read that waits for a transfer slot and pays the bandwidth cap.
    async fn read_paced(
        &self,
        s: &Arc<dyn ExtentSource>,
        name: i64,
        file: ExtentFile,
        offset: u64,
        len: u64,
    ) -> Result<Bytes, SourceError> {
        let mut busy = 0;
        let b = loop {
            let r = {
                let _slot = self.throttle.transfer(s.id()).await;
                s.read(name, file, offset, len).await
            };
            match r {
                Err(SourceError::Busy) if busy < 10 => {
                    busy += 1;
                    tokio::time::sleep(self.opts.busy_retry).await;
                }
                r => break r?,
            }
        };
        // Paid afterwards, for what came: an open-ended read asks for more than it gets.
        self.throttle.consume(b.len() as u64).await;
        self.live
            .bytes_total
            .fetch_add(b.len() as u64, Ordering::Relaxed);
        Ok(b)
    }

    /// All of `file` of extent `name` up to `len` bytes, in memory (an index). `None` when
    /// the extent is gone.
    async fn read_whole(
        &self,
        s: &Arc<dyn ExtentSource>,
        name: i64,
        file: ExtentFile,
        len: u64,
    ) -> Result<Option<Bytes>, SourceError> {
        let len = len.min(MAX_INDEX_LEN);
        let mut out = Vec::with_capacity(usize::try_from(len).unwrap_or(0));
        while (out.len() as u64) < len {
            let want = (len - out.len() as u64).min(self.opts.chunk);
            let b = match self.read_paced(s, name, file, out.len() as u64, want).await {
                Ok(b) => b,
                Err(SourceError::NotFound) => return Ok(None),
                Err(e) => return Err(e),
            };
            if b.is_empty() {
                break;
            }
            out.extend_from_slice(&b);
        }
        Ok(Some(Bytes::from(out)))
    }

    // ---- the backfill ----------------------------------------------------------------------

    async fn backfill_loop(
        &self,
        s: &Arc<dyn ExtentSource>,
        mut list: Vec<RemoteExtent>,
    ) -> Result<(), Fail> {
        let mut first = true;
        loop {
            self.check_writable()?;
            if !first {
                list = s.list(None, None).await?;
            }
            first = false;
            let retention = *read(self.reader_shared_retention());
            let floor = self
                .writer
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .floor();
            let keep = match (keep_from(&list, &retention, self.clock.now_ms()), floor) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (a, b) => a.or(b),
            };
            let tail = match self.tail_from.load(Ordering::Relaxed) {
                NO_TAIL => None,
                t => Some(t),
            };
            // An extent that starts below the floor would bring part of the deleted range
            // back: the placement refuses it, so it is not planned.
            let listed: Vec<RemoteExtent> = list
                .iter()
                .filter(|e| floor.is_none_or(|f| e.start_ms >= f))
                .cloned()
                .collect();
            let all_jobs = plan(&self.reader.extents(), &listed, keep, tail);
            let behind: u64 = all_jobs.iter().map(Job::bytes).sum();
            self.remove_stale_parts(&all_jobs).await;
            let jobs: Vec<Job> = {
                let mut b = self.backoff.lock().unwrap_or_else(PoisonError::into_inner);
                let now = Instant::now();
                let planned: Vec<i64> = all_jobs.iter().map(job_name).collect();
                b.retain(|n, _| planned.contains(n));
                all_jobs
                    .into_iter()
                    .filter(|j| b.get(&job_name(j)).is_none_or(|(until, _)| *until <= now))
                    .collect()
            };
            self.live.backfill_behind.store(behind, Ordering::Relaxed);
            self.refresh_status();
            if jobs.is_empty() {
                tokio::time::sleep(self.opts.backfill_every).await;
                continue;
            }
            for job in jobs {
                let name = job.remote().name.clone();
                match self.run_job(s, &job).await {
                    Ok(()) => {
                        let left = self
                            .live
                            .backfill_behind
                            .load(Ordering::Relaxed)
                            .saturating_sub(job.bytes());
                        self.live.backfill_behind.store(left, Ordering::Relaxed);
                        self.refresh_status();
                    }
                    Err(Fail::Source(SourceError::NotFound)) => {
                        // Deleted upstream meanwhile (its retention): plan again; should the
                        // list still name it, not before a pause.
                        self.drop_parts(&job).await;
                        self.back_off(&job, "it vanished upstream during its download");
                        break;
                    }
                    Err(Fail::Io(e))
                        if matches!(
                            e.kind(),
                            io::ErrorKind::InvalidData | io::ErrorKind::AlreadyExists
                        ) =>
                    {
                        warn!(archive = %self.reader.name(), extent = %name, error = %e, "DVR mirror: a download was refused");
                        self.drop_parts(&job).await;
                        self.back_off(&job, &e.to_string());
                        break;
                    }
                    Err(e) => return Err(e),
                }
            }
        }
    }

    /// Pauses the downloads of `job`'s extent after a refusal: 1 min (by default), doubling
    /// with every further refusal up to 1 h. The reason shows as the last error.
    fn back_off(&self, job: &Job, why: &str) {
        let name = job_name(job);
        let pause = {
            let mut b = self.backoff.lock().unwrap_or_else(PoisonError::into_inner);
            let next = b.get(&name).map_or(self.opts.refused_backoff, |(_, d)| {
                (*d * 2).min(self.opts.max_backoff)
            });
            let pause = b.get(&name).map_or(self.opts.refused_backoff, |(_, d)| *d);
            b.insert(name, (Instant::now() + pause, next));
            pause
        };
        let text = format!(
            "extent {} was not copied ({why}); tried again in {} s",
            job.remote().name,
            pause.as_secs()
        );
        self.set_status(|s| s.last_error = Some(text));
    }

    /// Removes the part files of upstream extents no job needs any more.
    async fn remove_stale_parts(&self, jobs: &[Job]) {
        let wanted: Vec<String> = jobs.iter().map(|j| format!("{}-", job_name(j))).collect();
        let dir = self.part_dir();
        let _ = blocking(move || {
            remove_parts(&dir, |n| !wanted.iter().any(|p| n.starts_with(p.as_str())));
            Ok(())
        })
        .await;
    }

    /// Removes the part files of `job`.
    async fn drop_parts(&self, job: &Job) {
        let prefix = format!("{}-", job_name(job));
        let dir = self.part_dir();
        let _ = blocking(move || {
            remove_parts(&dir, |n| n.starts_with(&prefix));
            Ok(())
        })
        .await;
    }

    async fn run_job(&self, s: &Arc<dyn ExtentSource>, job: &Job) -> Result<(), Fail> {
        match job {
            Job::Whole { remote, name } => {
                let parts = part_paths(&self.part_dir(), *name, 0);
                self.download(s, *name, ExtentFile::Index, &parts.idx, 0, remote.index_len)
                    .await?;
                self.download(s, *name, ExtentFile::Data, &parts.ts, 0, remote.data_len)
                    .await?;
                let expected = Expected {
                    name: *name,
                    data_len: remote.data_len,
                    records: remote.records,
                    sha256: remote.sha256.clone(),
                };
                self.place(parts, expected, None).await
            }
            Job::Suffix {
                remote,
                name,
                after_seq,
                after_ms,
                prefix,
                ..
            } => {
                let Some(index) = self
                    .read_whole(s, *name, ExtentFile::Index, remote.index_len)
                    .await?
                else {
                    return Err(SourceError::NotFound.into());
                };
                if (index.len() as u64) != remote.index_len || index.len() < HEADER_LEN {
                    return Err(SourceError::Unavailable(
                        "the upstream's index does not match its list entry".to_owned(),
                    )
                    .into());
                }
                let header = index.slice(..HEADER_LEN);
                let all = decode_records(&index[HEADER_LEN..])?;
                let segs: Vec<Record> = all.iter().copied().filter(|r| !r.is_seal()).collect();
                let Some(k) = segs.iter().position(|r| {
                    after_seq.is_none_or(|q| r.sequence > q) && r.start_unix_ms >= *after_ms
                }) else {
                    return Ok(());
                };
                let records = segs[k..].to_vec();
                let base = records[0].offset;
                let count = u32::try_from(records.len())
                    .map_err(|_| SourceError::Unavailable("index too long".into()))?;
                // The checksum can only be checked over the local prefix when the suffix
                // starts right after it.
                let prefix = (*prefix).filter(|p| {
                    k > 0 && {
                        let have = read(&self.reader.shared().index)
                            .sealed
                            .iter()
                            .find(|e| e.name_secs == *p)
                            .map(|e| (e.data_len, e.records));
                        have == Some((base, u32::try_from(k).unwrap_or(u32::MAX)))
                    }
                });
                let parts = part_paths(&self.part_dir(), *name, base);
                let idx_part = parts.idx.clone();
                let recs = records.clone();
                blocking(move || MirrorWriter::write_suffix_index(&idx_part, &header, &recs))
                    .await?;
                self.download(s, *name, ExtentFile::Data, &parts.ts, base, remote.data_len)
                    .await?;
                let first_start = records[0].start_unix_ms;
                let expected = Expected {
                    // Named when placed (the name is chosen against the local table).
                    name: first_start.div_euclid(1000),
                    data_len: remote.data_len - base,
                    records: count,
                    sha256: if prefix.is_some() {
                        remote.sha256.clone()
                    } else {
                        None
                    },
                };
                self.place(parts, expected, prefix.map(|p| (p, first_start)))
                    .await
            }
        }
    }

    /// Checks the checksum of a download (without the writer: it reads everything), then
    /// places it. With `suffix` (the local prefix extent and the first start), the download
    /// is a suffix whose local name is chosen now.
    async fn place(
        &self,
        parts: PartPaths,
        mut expected: Expected,
        suffix: Option<(i64, i64)>,
    ) -> Result<(), Fail> {
        let shared = Arc::clone(self.reader.shared());
        let (p, e) = (parts.clone(), expected.clone());
        let digest =
            blocking(move || checksum(&shared, &p, &e, suffix.map(|(prefix, _)| prefix))).await?;
        let first_start = expected.name.saturating_mul(1000);
        on_writer(&self.writer, move |w| {
            if suffix.is_some()
                || w.reader()
                    .extents()
                    .iter()
                    .any(|x| x.name_secs == expected.name)
            {
                expected.name = w.free_name(first_start);
            }
            w.place_checked(&parts, &expected, &digest)
        })
        .await?;
        Ok(())
    }

    /// Downloads `file` of upstream extent `name` from `from` to `to` into `part` (the part
    /// holds the bytes from `from`; an existing part is continued).
    async fn download(
        &self,
        s: &Arc<dyn ExtentSource>,
        name: i64,
        file: ExtentFile,
        part: &Path,
        from: u64,
        to: u64,
    ) -> Result<(), Fail> {
        let want = to.saturating_sub(from);
        let path: PathBuf = part.to_path_buf();
        let f = blocking(move || open_part(&path, want)).await?;
        let f = Arc::new(f);
        let mut have = {
            let f = Arc::clone(&f);
            blocking(move || Ok(f.metadata()?.len())).await?
        };
        while have < want {
            let n = (want - have).min(self.opts.chunk);
            let bytes = self.read_paced(s, name, file, from + have, n).await?;
            if bytes.is_empty() {
                return Err(SourceError::Unavailable(format!(
                    "the upstream's extent {name} is shorter than its list entry"
                ))
                .into());
            }
            let len = bytes.len() as u64;
            let f2 = Arc::clone(&f);
            let at = have;
            // Synced chunk by chunk: a resumed download (a suffix has no checksum to catch a
            // hole) only continues after bytes that are on disk.
            blocking(move || {
                f2.write_all_at(&bytes, at)?;
                f2.sync_data()
            })
            .await?;
            have += len;
        }
        Ok(())
    }
}

/// What starting the tail did.
enum Started {
    Copying(TailPosition),
    /// Nothing to copy yet; the index length seen.
    Waiting(u64),
    /// The extent is gone or sealed without anything new: list again.
    Gone,
}

/// Removes the files in `dir` whose name `remove` picks.
pub(super) fn remove_parts(dir: &Path, remove: impl Fn(&str) -> bool) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let n = e.file_name().to_string_lossy().into_owned();
        // Only part files: the directory also holds the copy floor.
        if n.ends_with(".part") && remove(&n) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

fn job_name(job: &Job) -> i64 {
    match job {
        Job::Whole { name, .. } | Job::Suffix { name, .. } => *name,
    }
}

/// Opens (or creates) a part file of `want` bytes; one that is longer is started over.
pub(super) fn open_part(path: &Path, want: u64) -> io::Result<File> {
    let f = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)?;
    if f.metadata()?.len() > want {
        f.set_len(0)?;
    }
    Ok(f)
}

/// Whether the archive of a provider (`list`) can continue a copy whose newest extent is
/// `newest`: nothing copied yet, the provider holds the newest local sequence (the same
/// archive), or all its data after the copy's end have higher sequences (it continues it).
/// A provider with lower sequence numbers for newer data is another recording: never mixed
/// in.
fn compatible(newest: Option<&ExtentInfo>, list: &[RemoteExtent]) -> bool {
    let Some(n) = newest else { return true };
    if list.is_empty() {
        return true;
    }
    if list
        .iter()
        .any(|e| e.first_seq <= n.last_seq && n.last_seq <= e.last_seq)
    {
        return true;
    }
    list.iter()
        .filter(|e| e.end_ms > n.end_ms)
        .all(|e| e.first_seq > n.last_seq)
}
