//! [`DvrManager`]: the archives, the I/O thread pool and the retention janitor (AD-18).
//!
//! - Disk writes never touch the async runtime or the stream: every archive has a bounded
//!   queue (default 64 segments) drained by a small pool of I/O threads (default 2), one
//!   thread per archive at a time so the order is kept. [`ArchiveHandle::push`] never blocks:
//!   when the queue is full the segment is dropped, counted in `dropped_segments`, and the next
//!   record gets the gap flag.
//! - Explicit states ([`ArchiveState`]): `recording`, `disk_full` (`ENOSPC`, or the janitor
//!   found nothing left to delete; writing stops and is retried every 10 s), `error` (any other
//!   write error, retried every 10 s), `paused` (by the operator, or under disk pressure with
//!   [`OnFull::Pause`]) and `disabled`.
//! - A maintenance thread schedules the periodic `fdatasync` (every 2 s) and runs the
//!   retention janitor (every 60 s).

use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use tracing::{info, warn};

use crate::extent::create_private_dir;
use crate::index::{ArchiveIndex, ArchiveShared, SegmentData, lock, read, write};
use crate::reader::ArchiveReader;
use crate::recover::recover_archive;
use crate::retention::{FreeSpace, RetentionConfig, StatvfsFreeSpace, run_janitor};
pub use crate::retention::{GlobalRetention, JanitorReport, OnFull};
use crate::sealed::SealedHub;
use crate::writer::{ArchiveWriter, WriterConfig};
use crate::{Clock, DvrError, SystemClock, is_disk_full};

/// Segments handled per archive before the I/O thread moves on to another archive.
const BATCH: usize = 16;

/// Settings of the [`DvrManager`].
#[derive(Debug, Clone)]
pub struct DvrConfig {
    /// Directory holding one directory per archive.
    pub root: PathBuf,
    /// I/O threads (default 2).
    pub io_threads: usize,
    /// Queue length per archive, in segments (default 64).
    pub queue_capacity: usize,
    /// Writer settings (roll rule, sync interval, gap tolerance).
    pub writer: WriterConfig,
    /// Global limits of the janitor (default: keep 5 GiB free, no size limit, delete oldest).
    pub global: GlobalRetention,
    /// Janitor interval (default 60 s).
    pub janitor_interval: Duration,
    /// Retry interval of an archive in `disk_full` or `error` (default 10 s).
    pub retry_interval_ms: i64,
    /// Decoded extent indexes cached per archive (default 8).
    pub cache_extents: usize,
    /// Run the maintenance thread (periodic syncs, janitor). Tests switch it off and call
    /// [`DvrManager::run_maintenance`] and [`DvrManager::run_janitor`] themselves.
    pub background: bool,
}

impl DvrConfig {
    /// Defaults with archives under `root`.
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            io_threads: 2,
            queue_capacity: 64,
            writer: WriterConfig::default(),
            global: GlobalRetention {
                min_free_bytes: 5 << 30,
                max_size_bytes: None,
                on_full: OnFull::DeleteOldest,
            },
            janitor_interval: Duration::from_secs(60),
            retry_interval_ms: 10_000,
            cache_extents: 8,
            background: true,
        }
    }
}

/// State of an archive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveState {
    /// Writing (or ready to write).
    Recording,
    /// The disk is full and nothing is left to delete: not writing, retried every 10 s.
    DiskFull,
    /// A write failed: not writing, retried every 10 s.
    Error,
    /// Paused by the operator, or under disk pressure with [`OnFull::Pause`].
    Paused,
    /// Disabled (or removed).
    Disabled,
}

impl ArchiveState {
    /// The state as shown in the API.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Recording => "recording",
            Self::DiskFull => "disk_full",
            Self::Error => "error",
            Self::Paused => "paused",
            Self::Disabled => "disabled",
        }
    }
}

/// Outcome of [`ArchiveHandle::push`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushOutcome {
    /// Queued for writing.
    Queued,
    /// The queue was full: dropped (counted, the next record gets the gap flag).
    Dropped,
    /// The archive was removed or the manager is shutting down.
    Ignored,
}

/// Statistics of an archive.
#[derive(Debug, Clone, PartialEq)]
pub struct ArchiveStats {
    /// Archive name.
    pub name: String,
    /// State.
    pub state: ArchiveState,
    /// Bytes on disk.
    pub bytes: u64,
    /// Recorded seconds.
    pub seconds: f64,
    /// Number of extents.
    pub extents: usize,
    /// Start of the oldest extent, Unix ms.
    pub first_ms: Option<i64>,
    /// End of the newest extent, Unix ms.
    pub last_ms: Option<i64>,
    /// Segments written since the archive was loaded.
    pub segments_written: u64,
    /// Segments lost since the archive was loaded (queue full, disk full, write errors).
    pub dropped_segments: u64,
    /// The last write error.
    pub last_error: Option<String>,
    /// Segments waiting in the queue.
    pub queue_depth: usize,
    /// A recorder is attached.
    pub recorder_attached: bool,
}

enum Item {
    Segment(SegmentData, i64),
    /// Segments dropped (queue full) after the items before this one.
    Gap(u64),
    Flush(SyncSender<io::Result<()>>),
    Close(Option<SyncSender<()>>),
    CloseExtent,
    Tick,
}

#[derive(Default)]
struct QueueState {
    items: VecDeque<Item>,
    segments: usize,
    scheduled: bool,
    tick_pending: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FaultKind {
    DiskFull,
    Error,
}

#[derive(Debug, Clone, Copy)]
struct Fault {
    kind: FaultKind,
    retry_at_ms: i64,
}

#[derive(Debug)]
struct Status {
    enabled: bool,
    user_paused: bool,
    /// Paused by the recorder because the stream is off air ([`DvrManager::set_idle`]).
    idle: bool,
    pressure: bool,
    fault: Option<Fault>,
    last_error: Option<String>,
    removed: bool,
    attached: bool,
}

#[derive(Default)]
struct WriterSlot {
    writer: Option<ArchiveWriter>,
    /// Segments lost while no writer was open.
    pending_skip: u64,
    pending_gap: bool,
}

impl WriterSlot {
    fn note_gap(&mut self, skipped: u64) {
        match self.writer.as_mut() {
            Some(w) => w.note_gap(skipped),
            None => {
                self.pending_gap = true;
                self.pending_skip += skipped;
            }
        }
    }
}

struct Archive {
    shared: Arc<ArchiveShared>,
    queue: Mutex<QueueState>,
    slot: Mutex<WriterSlot>,
    status: Mutex<Status>,
    written: AtomicU64,
    dropped: AtomicU64,
}

impl Archive {
    fn new(shared: ArchiveShared) -> Self {
        Self {
            shared: Arc::new(shared),
            queue: Mutex::new(QueueState::default()),
            slot: Mutex::new(WriterSlot::default()),
            status: Mutex::new(Status {
                enabled: true,
                user_paused: false,
                idle: false,
                pressure: false,
                fault: None,
                last_error: None,
                removed: false,
                attached: false,
            }),
            written: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
        }
    }

    fn state(&self, on_full: OnFull) -> ArchiveState {
        let st = lock(&self.status);
        if st.removed || !st.enabled {
            ArchiveState::Disabled
        } else if st.user_paused || st.idle || (st.pressure && on_full == OnFull::Pause) {
            ArchiveState::Paused
        } else if st.pressure {
            ArchiveState::DiskFull
        } else {
            match st.fault.map(|f| f.kind) {
                Some(FaultKind::DiskFull) => ArchiveState::DiskFull,
                Some(FaultKind::Error) => ArchiveState::Error,
                None => ArchiveState::Recording,
            }
        }
    }
}

struct Inner {
    cfg: DvrConfig,
    clock: Arc<dyn Clock>,
    free: Arc<dyn FreeSpace>,
    archives: RwLock<BTreeMap<String, Arc<Archive>>>,
    load_lock: Mutex<()>,
    work: Mutex<VecDeque<Arc<Archive>>>,
    work_cv: Condvar,
    /// No new segments or recorders (set first on shutdown).
    closing: AtomicBool,
    /// The I/O threads exit once their queue is empty (set after the final closes).
    shutdown: AtomicBool,
    /// Free space seen by the last janitor run (`u64::MAX`: not known).
    disk_free: AtomicU64,
    /// Announces the extents the writers seal.
    sealed: Arc<SealedHub>,
    maint_stop: Mutex<bool>,
    maint_cv: Condvar,
    /// Called by an I/O thread right before it parks on `work_cv`, still holding `work`
    /// (tests: widens the window between the shutdown check and the wait).
    #[cfg(test)]
    park_hook: Option<Arc<dyn Fn() + Send + Sync>>,
}

/// The DVR engine: archives, I/O threads, janitor. Shut down on drop.
pub struct DvrManager {
    inner: Arc<Inner>,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

impl std::fmt::Debug for DvrManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DvrManager")
            .field("root", &self.inner.cfg.root)
            .field("archives", &read(&self.inner.archives).len())
            .finish_non_exhaustive()
    }
}

impl DvrManager {
    /// Starts the engine with the system clock and `statvfs`. Creates the root directory.
    pub fn new(cfg: DvrConfig) -> io::Result<Self> {
        Self::with_providers(cfg, Arc::new(SystemClock), Arc::new(StatvfsFreeSpace))
    }

    /// Starts the engine with the given clock and free-space provider.
    pub fn with_providers(
        cfg: DvrConfig,
        clock: Arc<dyn Clock>,
        free: Arc<dyn FreeSpace>,
    ) -> io::Result<Self> {
        Self::start(
            cfg,
            clock,
            free,
            #[cfg(test)]
            None,
        )
    }

    /// [`DvrManager::with_providers`] whose I/O threads call `hook` right before they park
    /// (tests).
    #[cfg(test)]
    fn with_park_hook(
        cfg: DvrConfig,
        clock: Arc<dyn Clock>,
        free: Arc<dyn FreeSpace>,
        hook: Arc<dyn Fn() + Send + Sync>,
    ) -> io::Result<Self> {
        Self::start(cfg, clock, free, Some(hook))
    }

    fn start(
        cfg: DvrConfig,
        clock: Arc<dyn Clock>,
        free: Arc<dyn FreeSpace>,
        #[cfg(test)] park_hook: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> io::Result<Self> {
        create_private_dir(&cfg.root)?;
        let inner = Arc::new(Inner {
            cfg,
            clock,
            free,
            archives: RwLock::new(BTreeMap::new()),
            load_lock: Mutex::new(()),
            work: Mutex::new(VecDeque::new()),
            work_cv: Condvar::new(),
            closing: AtomicBool::new(false),
            shutdown: AtomicBool::new(false),
            disk_free: AtomicU64::new(u64::MAX),
            sealed: Arc::new(SealedHub::default()),
            maint_stop: Mutex::new(false),
            maint_cv: Condvar::new(),
            #[cfg(test)]
            park_hook,
        });
        let mut threads = Vec::new();
        for i in 0..inner.cfg.io_threads.max(1) {
            let inner = Arc::clone(&inner);
            threads.push(
                std::thread::Builder::new()
                    .name(format!("gammity-dvr-io-{i}"))
                    .spawn(move || io_thread(&inner))?,
            );
        }
        if inner.cfg.background {
            let inner = Arc::clone(&inner);
            threads.push(
                std::thread::Builder::new()
                    .name("gammity-dvr-maint".into())
                    .spawn(move || maintenance_thread(&inner))?,
            );
        }
        Ok(Self {
            inner,
            threads: Mutex::new(threads),
        })
    }

    /// Where the extents sealed by the recorders are announced (`record.done`).
    #[must_use]
    pub fn sealed(&self) -> &Arc<SealedHub> {
        &self.inner.sealed
    }

    /// The root directory.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.inner.cfg.root
    }

    /// The global limits (free space to keep, total size, behaviour when the disk is full).
    #[must_use]
    pub fn global(&self) -> GlobalRetention {
        self.inner.cfg.global
    }

    /// Free space of the archive disk as the last janitor run saw it (`None` before the first
    /// run, or when the disk cannot be read).
    #[must_use]
    pub fn disk_free_bytes(&self) -> Option<u64> {
        match self.inner.disk_free.load(Ordering::Relaxed) {
            u64::MAX => None,
            n => Some(n),
        }
    }

    /// Loads (and recovers) every archive directory under the root, so retention and readers
    /// cover archives of streams that are no longer configured. Blocking.
    pub fn scan(&self) -> Result<Vec<String>, DvrError> {
        let mut names = Vec::new();
        for e in fs::read_dir(&self.inner.cfg.root)? {
            let e = e?;
            let Some(name) = e.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if !e.file_type()?.is_dir() || validate_name(&name).is_err() {
                continue;
            }
            self.load(&name, None)?;
            names.push(name);
        }
        Ok(names)
    }

    /// Attaches the recorder of archive `name`, loading (and recovering) the archive first.
    /// Blocking: call from a blocking context or use [`DvrManager::open_archive_async`].
    pub fn open_archive(
        &self,
        name: &str,
        retention: RetentionConfig,
    ) -> Result<ArchiveHandle, DvrError> {
        if self.inner.closing.load(Ordering::Acquire) {
            return Err(DvrError::ShuttingDown);
        }
        let a = self.load(name, Some(retention))?;
        {
            let mut st = lock(&a.status);
            if st.attached {
                return Err(DvrError::AlreadyRecording(name.to_owned()));
            }
            st.attached = true;
        }
        Ok(ArchiveHandle {
            archive: a,
            inner: Arc::clone(&self.inner),
        })
    }

    /// Attaches the mirror of archive `name` instead of a recorder (`dvr.sync.mode: "mirror"`,
    /// task 15L.9), loading (and recovering) the archive first. While the returned handle
    /// lives no recorder can attach, and the archive counts as recording. Blocking.
    pub fn open_mirror(
        &self,
        name: &str,
        retention: RetentionConfig,
    ) -> Result<MirrorArchive, DvrError> {
        if self.inner.closing.load(Ordering::Acquire) {
            return Err(DvrError::ShuttingDown);
        }
        let a = self.load(name, Some(retention))?;
        {
            let mut st = lock(&a.status);
            if st.attached {
                return Err(DvrError::AlreadyRecording(name.to_owned()));
            }
            st.attached = true;
        }
        Ok(MirrorArchive {
            archive: a,
            inner: Arc::clone(&self.inner),
            exclusive: true,
        })
    }

    /// A hold on archive `name` for the gap repair (`dvr.sync.mode: "repair"`, task 15L.10),
    /// loading (and recovering) the archive first. Unlike [`DvrManager::open_mirror`] it is not
    /// exclusive: the recorder keeps writing the archive, and the repair only places whole
    /// sealed extents into holes of the past ([`crate::sync::repair`]). Blocking.
    pub fn open_importer(
        &self,
        name: &str,
        retention: RetentionConfig,
    ) -> Result<MirrorArchive, DvrError> {
        if self.inner.closing.load(Ordering::Acquire) {
            return Err(DvrError::ShuttingDown);
        }
        let a = self.load(name, Some(retention))?;
        Ok(MirrorArchive {
            archive: a,
            inner: Arc::clone(&self.inner),
            exclusive: false,
        })
    }

    /// [`DvrManager::open_importer`] on the blocking pool.
    pub async fn open_importer_async(
        self: &Arc<Self>,
        name: &str,
        retention: RetentionConfig,
    ) -> Result<MirrorArchive, DvrError> {
        let m = Arc::clone(self);
        let name = name.to_owned();
        tokio::task::spawn_blocking(move || m.open_importer(&name, retention))
            .await
            .map_err(|e| DvrError::Io(io::Error::other(e.to_string())))?
    }

    /// [`DvrManager::open_mirror`] on the blocking pool.
    pub async fn open_mirror_async(
        self: &Arc<Self>,
        name: &str,
        retention: RetentionConfig,
    ) -> Result<MirrorArchive, DvrError> {
        let m = Arc::clone(self);
        let name = name.to_owned();
        tokio::task::spawn_blocking(move || m.open_mirror(&name, retention))
            .await
            .map_err(|e| DvrError::Io(io::Error::other(e.to_string())))?
    }

    /// [`DvrManager::open_archive`] on the blocking pool.
    pub async fn open_archive_async(
        self: &Arc<Self>,
        name: &str,
        retention: RetentionConfig,
    ) -> Result<ArchiveHandle, DvrError> {
        let m = Arc::clone(self);
        let name = name.to_owned();
        tokio::task::spawn_blocking(move || m.open_archive(&name, retention))
            .await
            .map_err(|e| DvrError::Io(io::Error::other(e.to_string())))?
    }

    /// Changes the retention of a loaded archive.
    pub fn set_retention(&self, name: &str, retention: RetentionConfig) -> Result<(), DvrError> {
        let a = self.get(name)?;
        *write(&a.shared.retention) = retention;
        Ok(())
    }

    /// Enables or disables recording of an archive (a disabled archive keeps its data).
    pub fn set_enabled(&self, name: &str, enabled: bool) -> Result<(), DvrError> {
        let a = self.get(name)?;
        lock(&a.status).enabled = enabled;
        if !enabled {
            enqueue(&self.inner, &a, Item::CloseExtent);
        }
        Ok(())
    }

    /// Pauses or resumes recording of an archive.
    pub fn set_paused(&self, name: &str, paused: bool) -> Result<(), DvrError> {
        let a = self.get(name)?;
        lock(&a.status).user_paused = paused;
        if paused {
            enqueue(&self.inner, &a, Item::CloseExtent);
        }
        Ok(())
    }

    /// Pauses or resumes an archive whose stream is off air (the recorder's own pause; shown as
    /// `paused` like the operator's, but a gap repair keeps working meanwhile: the archive
    /// can still take imports into its past).
    pub fn set_idle(&self, name: &str, idle: bool) -> Result<(), DvrError> {
        let a = self.get(name)?;
        lock(&a.status).idle = idle;
        if idle {
            enqueue(&self.inner, &a, Item::CloseExtent);
        }
        Ok(())
    }

    /// A reader of archive `name`.
    #[must_use]
    pub fn reader(&self, name: &str) -> Option<ArchiveReader> {
        let a = read(&self.inner.archives).get(name).cloned()?;
        Some(ArchiveReader::new(
            Arc::clone(&a.shared),
            self.inner.cfg.writer.gap_tolerance_ms,
        ))
    }

    /// Names of the loaded archives.
    #[must_use]
    pub fn archives(&self) -> Vec<String> {
        read(&self.inner.archives).keys().cloned().collect()
    }

    /// The state of an archive.
    #[must_use]
    pub fn state(&self, name: &str) -> Option<ArchiveState> {
        let a = read(&self.inner.archives).get(name).cloned()?;
        Some(a.state(self.inner.cfg.global.on_full))
    }

    /// Statistics of an archive.
    #[must_use]
    pub fn stats(&self, name: &str) -> Option<ArchiveStats> {
        let a = read(&self.inner.archives).get(name).cloned()?;
        Some(stats_of(&self.inner, &a))
    }

    /// Statistics of all archives.
    #[must_use]
    pub fn all_stats(&self) -> Vec<ArchiveStats> {
        let list: Vec<_> = read(&self.inner.archives).values().cloned().collect();
        list.iter().map(|a| stats_of(&self.inner, a)).collect()
    }

    /// Deletes the closed extents of `name` that ended at or before `before_ms`. Returns
    /// (extents, bytes). Blocking.
    pub fn delete_before(&self, name: &str, before_ms: i64) -> Result<(usize, u64), DvrError> {
        let a = self.get(name)?;
        // A mirrored archive must not copy the deleted range back in: the mirror keeps the
        // time as a floor it never copies below (so does a repair). Under the write lock of
        // the directory: a placement holds the read lock from its floor check to its end, so
        // none slips in between the floor and the deletion.
        let dir = write(&a.shared.dir);
        if dir.join(crate::sync::mirror::PART_DIR).is_dir() {
            crate::sync::mirror::store_floor(&dir, before_ms)?;
        }
        drop(dir);
        Ok(crate::retention::delete_before(&a.shared, before_ms))
    }

    /// Renames an archive (moves its directory). The extent being written is sealed first; the
    /// recorder continues in a new extent. Blocking.
    pub fn rename_archive(&self, from: &str, to: &str) -> Result<(), DvrError> {
        validate_name(to)?;
        let _load = lock(&self.inner.load_lock);
        let mut map = write(&self.inner.archives);
        let target = self.inner.cfg.root.join(to);
        if map.contains_key(to) || target.exists() {
            return Err(DvrError::AlreadyExists(to.to_owned()));
        }
        let a = map
            .get(from)
            .cloned()
            .ok_or_else(|| DvrError::NotFound(from.to_owned()))?;
        let mut slot = lock(&a.slot);
        if let Some(w) = slot.writer.take()
            && let Err(e) = w.close()
        {
            warn!(archive = from, error = %e, "closing the DVR writer before a rename failed");
        }
        {
            let mut dir = write(&a.shared.dir);
            fs::rename(&*dir, &target)?;
            *dir = target;
        }
        *write(&a.shared.name) = to.to_owned();
        drop(slot);
        map.remove(from);
        map.insert(to.to_owned(), a);
        info!(from, to, "DVR archive renamed");
        Ok(())
    }

    /// Removes an archive and all its data. A recorder still attached is ignored from now on.
    /// Blocking.
    pub fn remove_archive(&self, name: &str) -> Result<(), DvrError> {
        let _load = lock(&self.inner.load_lock);
        let a = write(&self.inner.archives)
            .remove(name)
            .ok_or_else(|| DvrError::NotFound(name.to_owned()))?;
        lock(&a.status).removed = true;
        {
            let mut q = lock(&a.queue);
            q.items.clear();
            q.segments = 0;
        }
        let mut slot = lock(&a.slot);
        slot.writer = None;
        let dir = write(&a.shared.dir);
        match fs::remove_dir_all(&*dir) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        *write(&a.shared.index) = ArchiveIndex::default();
        lock(&a.shared.cache).clear();
        lock(&a.shared.digests).clear();
        info!(archive = name, "DVR archive removed");
        Ok(())
    }

    /// [`DvrManager::rename_archive`] on the blocking pool.
    pub async fn rename_archive_async(
        self: &Arc<Self>,
        from: &str,
        to: &str,
    ) -> Result<(), DvrError> {
        let (m, from, to) = (Arc::clone(self), from.to_owned(), to.to_owned());
        tokio::task::spawn_blocking(move || m.rename_archive(&from, &to))
            .await
            .map_err(|e| DvrError::Io(io::Error::other(e.to_string())))?
    }

    /// [`DvrManager::remove_archive`] on the blocking pool.
    pub async fn remove_archive_async(self: &Arc<Self>, name: &str) -> Result<(), DvrError> {
        let (m, name) = (Arc::clone(self), name.to_owned());
        tokio::task::spawn_blocking(move || m.remove_archive(&name))
            .await
            .map_err(|e| DvrError::Io(io::Error::other(e.to_string())))?
    }

    /// [`DvrManager::delete_before`] on the blocking pool.
    pub async fn delete_before_async(
        self: &Arc<Self>,
        name: &str,
        before_ms: i64,
    ) -> Result<(usize, u64), DvrError> {
        let (m, name) = (Arc::clone(self), name.to_owned());
        tokio::task::spawn_blocking(move || m.delete_before(&name, before_ms))
            .await
            .map_err(|e| DvrError::Io(io::Error::other(e.to_string())))?
    }

    /// One janitor run (normally every 60 s on the maintenance thread). Blocking.
    pub fn run_janitor(&self) -> JanitorReport {
        janitor(&self.inner)
    }

    /// Schedules the periodic sync of every archive (normally every 500 ms on the maintenance
    /// thread).
    pub fn run_maintenance(&self) {
        maintenance(&self.inner);
    }

    /// Seals every open extent and stops the threads. Called on drop.
    pub fn shutdown(&self) {
        if self.inner.closing.swap(true, Ordering::AcqRel) {
            return;
        }
        let list: Vec<_> = read(&self.inner.archives).values().cloned().collect();
        let mut acks = Vec::new();
        for a in &list {
            let (tx, rx) = sync_channel(1);
            enqueue(&self.inner, a, Item::Close(Some(tx)));
            acks.push(rx);
        }
        for rx in acks {
            let _ = rx.recv_timeout(Duration::from_secs(30));
        }
        // The flag is set under the `work` lock: an I/O thread checks it under that lock and
        // parks atomically with releasing it, so it either sees the flag or is already parked
        // and gets the notification. Set without the lock, the store and the notification
        // could both land between its check and its wait, and it would sleep forever (and
        // the join below with it).
        {
            let _work = lock(&self.inner.work);
            self.inner.shutdown.store(true, Ordering::Release);
        }
        *lock(&self.inner.maint_stop) = true;
        self.inner.maint_cv.notify_all();
        self.inner.work_cv.notify_all();
        let threads = std::mem::take(&mut *lock(&self.threads));
        for t in threads {
            let _ = t.join();
        }
    }

    fn get(&self, name: &str) -> Result<Arc<Archive>, DvrError> {
        read(&self.inner.archives)
            .get(name)
            .cloned()
            .ok_or_else(|| DvrError::NotFound(name.to_owned()))
    }

    fn load(
        &self,
        name: &str,
        retention: Option<RetentionConfig>,
    ) -> Result<Arc<Archive>, DvrError> {
        validate_name(name)?;
        let _load = lock(&self.inner.load_lock);
        if let Some(a) = read(&self.inner.archives).get(name).cloned() {
            if let Some(r) = retention {
                *write(&a.shared.retention) = r;
            }
            return Ok(a);
        }
        let dir = self.inner.cfg.root.join(name);
        create_private_dir(&dir)?;
        let report = recover_archive(&dir)?;
        let shared = ArchiveShared::new(
            name,
            dir,
            ArchiveIndex::from_sealed(report.extents),
            retention.unwrap_or_default(),
            self.inner.cfg.cache_extents,
        );
        let _ = shared.sealed.set(Arc::clone(&self.inner.sealed));
        let a = Arc::new(Archive::new(shared));
        write(&self.inner.archives).insert(name.to_owned(), Arc::clone(&a));
        Ok(a)
    }

    #[cfg(test)]
    fn archive(&self, name: &str) -> Arc<Archive> {
        self.get(name).expect("archive")
    }
}

impl Drop for DvrManager {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// The recorder's handle on an archive. Dropping it seals the extent being written; the next
/// recorder starts a new one.
pub struct ArchiveHandle {
    archive: Arc<Archive>,
    inner: Arc<Inner>,
}

impl std::fmt::Debug for ArchiveHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ArchiveHandle")
            .field("archive", &self.archive.shared.name())
            .finish_non_exhaustive()
    }
}

impl ArchiveHandle {
    /// Queues a segment whose first packet arrived at `wall_ms` (Unix ms). Never blocks: a full
    /// queue drops the segment.
    pub fn push(&self, segment: SegmentData, wall_ms: i64) -> PushOutcome {
        if self.inner.closing.load(Ordering::Acquire) {
            return PushOutcome::Ignored;
        }
        let a = &self.archive;
        if lock(&a.status).removed {
            return PushOutcome::Ignored;
        }
        let schedule = {
            let mut q = lock(&a.queue);
            if q.segments >= self.inner.cfg.queue_capacity {
                // The gap goes after the segments already queued (merged with a gap at the
                // back, so the queue stays bounded).
                match q.items.back_mut() {
                    Some(Item::Gap(n)) => *n += 1,
                    _ => q.items.push_back(Item::Gap(1)),
                }
                a.dropped.fetch_add(1, Ordering::Relaxed);
                return PushOutcome::Dropped;
            }
            q.items.push_back(Item::Segment(segment, wall_ms));
            q.segments += 1;
            !std::mem::replace(&mut q.scheduled, true)
        };
        if schedule {
            schedule_archive(&self.inner, a);
        }
        PushOutcome::Queued
    }

    /// Waits until everything queued so far is written and synced. Blocking.
    pub fn flush(&self) -> io::Result<()> {
        let (tx, rx) = sync_channel(1);
        enqueue(&self.inner, &self.archive, Item::Flush(tx));
        rx.recv()
            .map_err(|_| io::Error::other("DVR manager stopped"))?
    }

    /// The archive name.
    #[must_use]
    pub fn name(&self) -> String {
        self.archive.shared.name()
    }

    /// The archive state.
    #[must_use]
    pub fn state(&self) -> ArchiveState {
        self.archive.state(self.inner.cfg.global.on_full)
    }

    /// The archive statistics.
    #[must_use]
    pub fn stats(&self) -> ArchiveStats {
        stats_of(&self.inner, &self.archive)
    }

    /// A reader of the archive.
    #[must_use]
    pub fn reader(&self) -> ArchiveReader {
        ArchiveReader::new(
            Arc::clone(&self.archive.shared),
            self.inner.cfg.writer.gap_tolerance_ms,
        )
    }
}

impl Drop for ArchiveHandle {
    fn drop(&mut self) {
        lock(&self.archive.status).attached = false;
        enqueue(&self.inner, &self.archive, Item::Close(None));
    }
}

/// The mirror's hold on an archive ([`DvrManager::open_mirror`]): the mirror writes the
/// archive itself (see [`crate::sync::mirror`]). Dropping it lets a recorder attach again.
/// The gap repair's hold ([`DvrManager::open_importer`]) is the same type without the
/// exclusive claim: it only places sealed extents beside a running recorder.
pub struct MirrorArchive {
    archive: Arc<Archive>,
    inner: Arc<Inner>,
    /// Holds the archive instead of a recorder (a mirror), not beside one (the repair).
    exclusive: bool,
}

impl std::fmt::Debug for MirrorArchive {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MirrorArchive")
            .field("archive", &self.archive.shared.name())
            .finish_non_exhaustive()
    }
}

impl MirrorArchive {
    /// The archive name.
    #[must_use]
    pub fn name(&self) -> String {
        self.archive.shared.name()
    }

    /// A reader of the archive.
    #[must_use]
    pub fn reader(&self) -> ArchiveReader {
        ArchiveReader::new(
            Arc::clone(&self.archive.shared),
            self.inner.cfg.writer.gap_tolerance_ms,
        )
    }

    /// The writer settings of the manager (sync interval, roll rule).
    pub(crate) fn writer_config(&self) -> WriterConfig {
        self.inner.cfg.writer
    }

    pub(crate) fn shared(&self) -> &Arc<ArchiveShared> {
        &self.archive.shared
    }

    /// Whether this hold is exclusive (a mirror) rather than beside a recorder (the repair).
    #[must_use]
    pub fn exclusive(&self) -> bool {
        self.exclusive
    }

    /// The archive was removed, or the manager is shutting down: stop writing.
    #[must_use]
    pub fn closed(&self) -> bool {
        self.inner.closing.load(Ordering::Acquire) || lock(&self.archive.status).removed
    }

    /// Whether the mirror (or the repair) may write now: what stops a recorder stops it too
    /// (removed, shutting down, disabled, paused by the operator, disk pressure, also with
    /// `on_full: pause`). The recorder's own pause while its stream is off air does not.
    #[must_use]
    pub fn may_write(&self) -> bool {
        if self.inner.closing.load(Ordering::Acquire) {
            return false;
        }
        let st = lock(&self.archive.status);
        !st.removed && st.enabled && !st.user_paused && !st.pressure
    }

    /// Counts `n` segments written.
    pub(crate) fn count_written(&self, n: u64) {
        self.archive.written.fetch_add(n, Ordering::Relaxed);
    }

    /// Records a write error (shown as the archive's last error) or clears it.
    pub(crate) fn set_error(&self, error: Option<String>) {
        lock(&self.archive.status).last_error = error;
    }
}

impl Drop for MirrorArchive {
    fn drop(&mut self) {
        if self.exclusive {
            lock(&self.archive.status).attached = false;
        }
    }
}

/// Queues a control item (never dropped, not counted against the capacity).
fn enqueue(inner: &Arc<Inner>, a: &Arc<Archive>, item: Item) {
    let schedule = {
        let mut q = lock(&a.queue);
        if matches!(item, Item::Tick) {
            if q.tick_pending {
                return;
            }
            q.tick_pending = true;
        }
        q.items.push_back(item);
        !std::mem::replace(&mut q.scheduled, true)
    };
    if schedule {
        schedule_archive(inner, a);
    }
}

fn schedule_archive(inner: &Inner, a: &Arc<Archive>) {
    lock(&inner.work).push_back(Arc::clone(a));
    inner.work_cv.notify_one();
}

fn io_thread(inner: &Arc<Inner>) {
    loop {
        let a = {
            let mut w = lock(&inner.work);
            loop {
                if let Some(a) = w.pop_front() {
                    break a;
                }
                if inner.shutdown.load(Ordering::Acquire) {
                    return;
                }
                #[cfg(test)]
                if let Some(hook) = &inner.park_hook {
                    hook();
                }
                w = inner
                    .work_cv
                    .wait(w)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
        };
        process(inner, &a);
    }
}

fn process(inner: &Arc<Inner>, a: &Arc<Archive>) {
    for _ in 0..BATCH {
        let item = {
            let mut q = lock(&a.queue);
            let Some(item) = q.items.pop_front() else {
                q.scheduled = false;
                return;
            };
            match item {
                Item::Segment(..) => q.segments -= 1,
                Item::Tick => q.tick_pending = false,
                _ => {}
            }
            item
        };
        handle(inner, a, item);
    }
    {
        let mut q = lock(&a.queue);
        if q.items.is_empty() {
            q.scheduled = false;
            return;
        }
    }
    // More work: back of the line, so other archives get their turn.
    schedule_archive(inner, a);
}

enum Mode {
    Write,
    /// Discard the segment; `true` counts it as dropped.
    Skip(bool),
}

fn handle(inner: &Inner, a: &Archive, item: Item) {
    let now = inner.clock.now_ms();
    let mut slot = lock(&a.slot);
    match item {
        Item::Gap(n) => slot.note_gap(n),
        Item::Segment(seg, wall_ms) => {
            match mode(inner, a, now) {
                Mode::Skip(count) => {
                    if count {
                        a.dropped.fetch_add(1, Ordering::Relaxed);
                    }
                    slot.note_gap(u64::from(count));
                    return;
                }
                Mode::Write => {}
            }
            if slot.writer.is_none() {
                // The recorder (re)started with this segment: the downtime is measured to its
                // first packet.
                match ArchiveWriter::open(Arc::clone(&a.shared), inner.cfg.writer, wall_ms) {
                    Ok(mut w) => {
                        if slot.pending_gap {
                            w.note_gap(std::mem::take(&mut slot.pending_skip));
                            slot.pending_gap = false;
                        }
                        slot.writer = Some(w);
                    }
                    Err(e) => {
                        a.dropped.fetch_add(1, Ordering::Relaxed);
                        slot.note_gap(1);
                        set_fault(inner, a, &e, now);
                        return;
                    }
                }
            }
            let Some(w) = slot.writer.as_mut() else {
                return;
            };
            match w.write(&seg, wall_ms, now) {
                Ok(_) => {
                    a.written.fetch_add(1, Ordering::Relaxed);
                    let mut st = lock(&a.status);
                    if st.fault.take().is_some() {
                        info!(archive = %a.shared.name(), "DVR recording resumed");
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::InvalidInput => {
                    a.dropped.fetch_add(1, Ordering::Relaxed);
                    w.note_gap(1);
                    warn!(archive = %a.shared.name(), error = %e, "DVR segment rejected");
                }
                Err(e) => {
                    a.dropped.fetch_add(1, Ordering::Relaxed);
                    w.note_gap(1);
                    set_fault(inner, a, &e, now);
                }
            }
        }
        Item::Flush(tx) => {
            let r = slot.writer.as_mut().map_or(Ok(()), ArchiveWriter::sync);
            let _ = tx.send(r);
        }
        Item::Close(ack) => {
            if let Some(w) = slot.writer.take()
                && let Err(e) = w.close()
            {
                warn!(archive = %a.shared.name(), error = %e, "closing the DVR writer failed");
            }
            if let Some(ack) = ack {
                let _ = ack.send(());
            }
        }
        Item::CloseExtent => {
            if let Some(w) = slot.writer.as_mut()
                && let Err(e) = w.close_extent()
            {
                warn!(archive = %a.shared.name(), error = %e, "sealing the DVR extent failed");
            }
        }
        Item::Tick => {
            if let Some(w) = slot.writer.as_mut()
                && let Err(e) = w.maybe_sync(now)
            {
                set_fault(inner, a, &e, now);
            }
        }
    }
}

fn mode(inner: &Inner, a: &Archive, now: i64) -> Mode {
    let st = lock(&a.status);
    if st.removed || !st.enabled || st.user_paused || st.idle {
        return Mode::Skip(false);
    }
    if st.pressure {
        return Mode::Skip(inner.cfg.global.on_full == OnFull::DeleteOldest);
    }
    match st.fault {
        Some(f) if now < f.retry_at_ms => Mode::Skip(true),
        _ => Mode::Write,
    }
}

fn set_fault(inner: &Inner, a: &Archive, e: &io::Error, now: i64) {
    let kind = if is_disk_full(e) {
        FaultKind::DiskFull
    } else {
        FaultKind::Error
    };
    let mut st = lock(&a.status);
    let was = st.fault.map(|f| f.kind);
    st.fault = Some(Fault {
        kind,
        retry_at_ms: now.saturating_add(inner.cfg.retry_interval_ms),
    });
    st.last_error = Some(e.to_string());
    if was != Some(kind) {
        warn!(archive = %a.shared.name(), error = %e, disk_full = kind == FaultKind::DiskFull, "DVR writing stopped, retrying every {} s", inner.cfg.retry_interval_ms / 1000);
    }
}

fn stats_of(inner: &Inner, a: &Archive) -> ArchiveStats {
    let (bytes, ms, extents, first, last) = {
        let idx = read(&a.shared.index);
        let mut ms = 0i64;
        let mut n = 0usize;
        for e in idx.all() {
            ms += e.duration_ms();
            n += 1;
        }
        (
            idx.total_bytes(),
            ms,
            n,
            idx.all().next().map(|e| e.start_ms),
            idx.last().map(|e| e.end_ms),
        )
    };
    let (last_error, attached) = {
        let st = lock(&a.status);
        (st.last_error.clone(), st.attached)
    };
    ArchiveStats {
        name: a.shared.name(),
        state: a.state(inner.cfg.global.on_full),
        bytes,
        seconds: ms as f64 / 1000.0,
        extents,
        first_ms: first,
        last_ms: last,
        segments_written: a.written.load(Ordering::Relaxed),
        dropped_segments: a.dropped.load(Ordering::Relaxed),
        last_error,
        queue_depth: lock(&a.queue).segments,
        recorder_attached: attached,
    }
}

fn janitor(inner: &Arc<Inner>) -> JanitorReport {
    let list: Vec<_> = read(&inner.archives).values().cloned().collect();
    let shared: Vec<_> = list.iter().map(|a| Arc::clone(&a.shared)).collect();
    let report = run_janitor(
        &shared,
        inner.clock.now_ms(),
        &inner.cfg.global,
        inner.free.as_ref(),
        &inner.cfg.root,
    );
    inner
        .disk_free
        .store(report.free_bytes.unwrap_or(u64::MAX), Ordering::Relaxed);
    for a in &list {
        let newly = {
            let mut st = lock(&a.status);
            let newly = report.pressure && !st.pressure;
            st.pressure = report.pressure;
            newly
        };
        if newly {
            warn!(archive = %a.shared.name(), on_full = ?inner.cfg.global.on_full, "DVR disk pressure: recording stopped");
            if inner.cfg.global.on_full == OnFull::DeleteOldest {
                // Seal the open extents so the next run can delete them if it must.
                enqueue(inner, a, Item::CloseExtent);
            }
        }
    }
    report
}

fn maintenance(inner: &Arc<Inner>) {
    let list: Vec<_> = read(&inner.archives).values().cloned().collect();
    for a in &list {
        if lock(&a.status).attached {
            enqueue(inner, a, Item::Tick);
        }
    }
}

fn maintenance_thread(inner: &Arc<Inner>) {
    let mut last_janitor: Option<Instant> = None;
    loop {
        {
            let stop = lock(&inner.maint_stop);
            let (stop, _) = inner
                .maint_cv
                .wait_timeout(stop, Duration::from_millis(500))
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if *stop {
                return;
            }
        }
        maintenance(inner);
        if last_janitor.is_none_or(|t| t.elapsed() >= inner.cfg.janitor_interval) {
            janitor(inner);
            last_janitor = Some(Instant::now());
        }
    }
}

/// Archive names become directory names: 1-128 characters of `[A-Za-z0-9._-]`, not starting
/// with a dot.
pub fn validate_name(name: &str) -> Result<(), DvrError> {
    let ok = !name.is_empty()
        && name.len() <= 128
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
    if ok {
        Ok(())
    } else {
        Err(DvrError::InvalidName(name.to_owned()))
    }
}

#[cfg(test)]
#[path = "manager_tests.rs"]
mod tests;
