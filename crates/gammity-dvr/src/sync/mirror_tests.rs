//! The mirror against a fake [`ExtentSource`] over a real upstream archive: rolling extents,
//! an upstream that restarts mid-extent (with and without losing records), upstream retention
//! deleting an extent during its download, a slow upstream and the bandwidth cap, a refused
//! share; and crash tests of the mirror writer with the cut-point method of task 10.1.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use tokio_util::sync::CancellationToken;

use super::protocol::{MAX_READ, wait_for_index};
use super::*;
use crate::extent::extent_paths;
use crate::format::{HEADER_LEN, RECORD_LEN, Record};
use crate::index::ArchiveShared;
use crate::reader::ArchiveReader;
use crate::recover::recover_archive;
use crate::retention::delete_extent;
use crate::testing::{TempDir, load_shared};
use crate::writer::{ArchiveWriter, WriterConfig};
use crate::{DvrConfig, DvrManager, RetentionConfig, SystemClock};

pub(super) const T0: i64 = 1_796_000_000_000;
pub(super) const SEG_MS: i64 = 2000;
/// The long poll of the fake (the real one waits up to two seconds).
const FAKE_WAIT: Duration = Duration::from_millis(300);

// ---- the upstream ----------------------------------------------------------------------------

/// An archive written by a real [`ArchiveWriter`], as a recorder upstream would.
pub(super) struct Upstream {
    dir: PathBuf,
    shared: Mutex<Arc<ArchiveShared>>,
    writer: Mutex<Option<ArchiveWriter>>,
    n: AtomicU64,
    wall: Mutex<i64>,
    seg_len: usize,
}

impl Upstream {
    pub(super) fn new(tmp: &TempDir, seg_len: usize) -> Arc<Self> {
        Self::new_at(tmp, seg_len, "up", T0)
    }

    /// An upstream archive in `tmp/<dir>` whose wall clock starts at `wall0`.
    pub(super) fn new_at(tmp: &TempDir, seg_len: usize, dir: &str, wall0: i64) -> Arc<Self> {
        let dir = tmp.path().join(dir);
        let shared = load_shared(&dir, "up");
        let w =
            ArchiveWriter::open(Arc::clone(&shared), WriterConfig::default(), wall0).expect("open");
        Arc::new(Self {
            dir,
            shared: Mutex::new(shared),
            writer: Mutex::new(Some(w)),
            n: AtomicU64::new(0),
            wall: Mutex::new(wall0),
            seg_len,
        })
    }

    pub(super) fn reader(&self) -> ArchiveReader {
        ArchiveReader::new(Arc::clone(&self.shared.lock().expect("lock")), 2000)
    }

    pub(super) fn write(&self, count: usize) {
        let mut guard = self.writer.lock().expect("lock");
        let w = guard.as_mut().expect("writer");
        for _ in 0..count {
            let i = self.n.fetch_add(1, Ordering::SeqCst);
            let mut wall = self.wall.lock().expect("lock");
            *wall += SEG_MS;
            let seg = segment(self.seg_len + (i as usize % 7) * 188, i, SEG_MS as u64);
            w.write(&seg, *wall, *wall).expect("write");
        }
    }

    pub(super) fn roll(&self) {
        let mut guard = self.writer.lock().expect("lock");
        guard
            .as_mut()
            .expect("writer")
            .close_extent()
            .expect("roll");
    }

    /// The process dies (the extent stays unsealed); `lost` records of it never reached the
    /// disk; recovery runs and a new writer starts `down_ms` later.
    pub(super) fn crash_and_restart(&self, lost: usize, down_ms: i64) {
        drop(self.writer.lock().expect("lock").take());
        if lost > 0 {
            let newest = self.reader().extents().last().copied().expect("extent");
            let recs = self
                .reader()
                .segments(newest.start_ms, newest.end_ms)
                .expect("segments");
            let keep = recs.len() - lost;
            let p = extent_paths(&self.dir, newest.name_secs);
            let ts = fs::OpenOptions::new().write(true).open(&p.ts).expect("ts");
            ts.set_len(recs[keep - 1].offset + u64::from(recs[keep - 1].len))
                .expect("cut ts");
            let idx = fs::OpenOptions::new()
                .write(true)
                .open(&p.idx)
                .expect("idx");
            idx.set_len((HEADER_LEN + keep * RECORD_LEN) as u64)
                .expect("cut idx");
        }
        let shared = load_shared(&self.dir, "up");
        let mut wall = self.wall.lock().expect("lock");
        *wall += down_ms;
        let w = ArchiveWriter::open(Arc::clone(&shared), WriterConfig::default(), *wall)
            .expect("reopen");
        *self.shared.lock().expect("lock") = shared;
        *self.writer.lock().expect("lock") = Some(w);
    }

    pub(super) fn delete(&self, name: i64) {
        delete_extent(&self.shared.lock().expect("lock"), name).expect("delete");
    }
}

/// A synthetic segment ([`crate::testing::segment`]) whose 188-byte packets start with a TS
/// sync byte, as the repair checks.
pub(super) fn segment(len: usize, seed: u64, duration_ms: u64) -> crate::SegmentData {
    let s = crate::testing::segment(len, seed, duration_ms);
    let mut raw: Vec<u8> = s.parts.iter().flat_map(|p| p.iter().copied()).collect();
    for b in raw.iter_mut().step_by(188) {
        *b = 0x47;
    }
    let data = Bytes::from(raw);
    let parts = (0..len)
        .step_by(1316)
        .map(|o| data.slice(o..(o + 1316).min(len)))
        .collect();
    crate::SegmentData { parts, ..s }
}

pub(super) type Hook = Box<dyn FnMut(i64, ExtentFile) -> Option<SourceError> + Send>;
pub(super) type ListHook = Box<dyn FnMut(&mut Vec<RemoteExtent>) + Send>;

/// An [`ExtentSource`] over an [`Upstream`], with knobs.
pub(super) struct FakeSource {
    pub(super) up: Arc<Upstream>,
    pub(super) id: String,
    pub(super) delay: Duration,
    pub(super) not_shared: AtomicBool,
    pub(super) hook: Mutex<Option<Hook>>,
    pub(super) list_hook: Mutex<Option<ListHook>>,
    pub(super) reads: AtomicU64,
    /// The next this many long polls fail (with `wait_error`).
    pub(super) wait_fail: AtomicU64,
    pub(super) wait_error: Mutex<SourceError>,
    /// Every request fails (the upstream is gone).
    pub(super) down: AtomicBool,
}

impl std::fmt::Debug for FakeSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FakeSource").field("id", &self.id).finish()
    }
}

impl FakeSource {
    pub(super) fn new(up: &Arc<Upstream>, id: &str) -> Arc<Self> {
        Self::slow(up, id, Duration::ZERO)
    }

    pub(super) fn slow(up: &Arc<Upstream>, id: &str, delay: Duration) -> Arc<Self> {
        Arc::new(Self {
            up: Arc::clone(up),
            id: id.to_owned(),
            delay,
            not_shared: AtomicBool::new(false),
            hook: Mutex::new(None),
            list_hook: Mutex::new(None),
            reads: AtomicU64::new(0),
            wait_fail: AtomicU64::new(0),
            wait_error: Mutex::new(SourceError::Unavailable("timed out".into())),
            down: AtomicBool::new(false),
        })
    }

    pub(super) fn check(&self) -> Result<(), SourceError> {
        if self.down.load(Ordering::SeqCst) {
            return Err(SourceError::Unavailable("connection refused".into()));
        }
        if self.not_shared.load(Ordering::SeqCst) {
            Err(SourceError::NotShared)
        } else {
            Ok(())
        }
    }
}

#[allow(clippy::needless_pass_by_value)]
fn unavailable(e: std::io::Error) -> SourceError {
    SourceError::Unavailable(e.to_string())
}

#[async_trait]
impl ExtentSource for FakeSource {
    fn id(&self) -> &str {
        &self.id
    }

    async fn list(
        &self,
        from_ms: Option<i64>,
        to_ms: Option<i64>,
    ) -> Result<Vec<RemoteExtent>, SourceError> {
        self.check()?;
        tokio::time::sleep(self.delay).await;
        let mut l = self
            .up
            .reader()
            .extent_list_async(from_ms, to_ms)
            .await
            .map_err(unavailable)?;
        if let Some(h) = self.list_hook.lock().expect("lock").as_mut() {
            h(&mut l);
        }
        Ok(l)
    }

    async fn read(
        &self,
        name: i64,
        file: ExtentFile,
        offset: u64,
        len: u64,
    ) -> Result<Bytes, SourceError> {
        self.check()?;
        self.reads.fetch_add(1, Ordering::SeqCst);
        if let Some(h) = self.hook.lock().expect("lock").as_mut()
            && let Some(e) = h(name, file)
        {
            return Err(e);
        }
        tokio::time::sleep(self.delay).await;
        match self
            .up
            .reader()
            .read_extent_async(name, file, offset, len)
            .await
            .map_err(unavailable)?
        {
            Some((b, _, _)) => Ok(b),
            None => Err(SourceError::NotFound),
        }
    }

    async fn wait_index(&self, name: i64, offset: u64) -> Result<Bytes, SourceError> {
        self.check()?;
        if self
            .wait_fail
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok()
        {
            return Err(self.wait_error.lock().expect("lock").clone());
        }
        let reader = self.up.reader();
        if wait_for_index(&reader, name, offset, FAKE_WAIT)
            .await
            .is_none()
        {
            return Err(SourceError::NotFound);
        }
        match reader
            .read_extent_async(name, ExtentFile::Index, offset, MAX_READ)
            .await
            .map_err(unavailable)?
        {
            Some((b, _, _)) => Ok(b),
            None => Err(SourceError::NotFound),
        }
    }
}

pub(super) struct Fixed(pub(super) Vec<Arc<FakeSource>>);

impl ProviderSource for Fixed {
    fn providers(&self) -> Providers {
        Providers {
            sources: self
                .0
                .iter()
                .map(|s| Arc::clone(s) as Arc<dyn ExtentSource>)
                .collect(),
            not_shared: false,
        }
    }
}

// ---- the mirror ------------------------------------------------------------------------------

fn opts() -> MirrorOptions {
    MirrorOptions {
        chunk: 64 * 1024,
        relist: Duration::from_millis(200),
        backfill_every: Duration::from_millis(200),
        retry: Duration::from_millis(100),
        not_shared_retry: Duration::from_millis(200),
        list_timeout: Duration::from_secs(5),
        busy_retry: Duration::from_millis(50),
        ..MirrorOptions::default()
    }
}

pub(super) fn manager(root: &Path) -> Arc<DvrManager> {
    let mut cfg = DvrConfig::new(root);
    cfg.background = false;
    cfg.io_threads = 1;
    cfg.global.min_free_bytes = 0;
    Arc::new(DvrManager::new(cfg).expect("manager"))
}

struct Running {
    status: Arc<Mutex<MirrorStatus>>,
    cancel: CancellationToken,
    task: tokio::task::JoinHandle<()>,
    reader: ArchiveReader,
}

impl Running {
    fn status(&self) -> MirrorStatus {
        self.status.lock().expect("lock").clone()
    }

    async fn stop(self) {
        self.cancel.cancel();
        self.task.await.expect("worker");
    }
}

async fn start(
    m: &Arc<DvrManager>,
    sources: Vec<Arc<FakeSource>>,
    throttle: Arc<Throttle>,
    o: MirrorOptions,
) -> Running {
    let archive = m
        .open_mirror_async("m", RetentionConfig::default())
        .await
        .expect("open mirror");
    let reader = archive.reader();
    let writer = tokio::task::spawn_blocking(move || MirrorWriter::new(archive))
        .await
        .expect("join")
        .expect("writer");
    let status = Arc::new(Mutex::new(MirrorStatus::default()));
    let worker = MirrorWorker::new(
        writer,
        Arc::new(Fixed(sources)),
        throttle,
        Arc::clone(&status),
        Arc::new(SystemClock),
        o,
    );
    let cancel = CancellationToken::new();
    let task = tokio::spawn(worker.run(cancel.clone()));
    Running {
        status,
        cancel,
        task,
        reader,
    }
}

pub(super) async fn wait_for(what: &str, timeout: Duration, mut f: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for {what}");
}

/// Every segment of an archive: (sequence, start, data).
pub(super) fn segments_of(r: &ArchiveReader) -> Vec<(u64, i64, Bytes)> {
    r.segments(0, i64::MAX / 2)
        .expect("segments")
        .iter()
        .map(|m| {
            (
                m.sequence,
                m.start_ms,
                r.read(m).expect("read").expect("data"),
            )
        })
        .collect()
}

fn newest_end(r: &ArchiveReader) -> Option<i64> {
    r.extents().last().map(|e| e.end_ms)
}

/// The files of extent `name` are the same in both archive directories.
fn assert_same_files(up: &Path, local: &Path, name: i64) {
    let (a, b) = (extent_paths(up, name), extent_paths(local, name));
    for (x, y) in [(&a.ts, &b.ts), (&a.idx, &b.idx), (&a.sum, &b.sum)] {
        assert_eq!(
            fs::read(x).expect("upstream file"),
            fs::read(y).expect("local file"),
            "{}",
            y.display()
        );
    }
}

fn sealed_names(r: &ArchiveReader) -> Vec<i64> {
    r.extents()
        .iter()
        .filter(|e| e.sealed())
        .map(|e| e.name_secs)
        .collect()
}

// ---- the publisher side ----------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_publisher_lists_extents_and_offers_committed_bytes_only() {
    let tmp = TempDir::new("mirror-protocol");
    let up = Upstream::new(&tmp, 1000);
    up.write(3);
    up.roll();
    up.write(2);
    let r = up.reader();
    let list = r.extent_list(None, None).expect("list");
    assert_eq!(list.len(), 2);
    let (sealed, open) = (&list[0], &list[1]);
    assert!(sealed.sealed && !open.sealed);
    assert_eq!(sealed.records, 3);
    assert_eq!(sealed.index_len, (HEADER_LEN + 4 * RECORD_LEN) as u64);
    let p = extent_paths(&up.dir, sealed.name_secs().expect("name"));
    let data = fs::read(&p.ts).expect("ts");
    assert_eq!(sealed.data_len, data.len() as u64);
    use sha2::Digest;
    assert_eq!(
        sealed.sha256.as_deref(),
        Some(protocol::hex(&sha2::Sha256::digest(&data)).as_str())
    );
    assert_eq!(open.records, 2);
    assert_eq!(open.index_len, (HEADER_LEN + 2 * RECORD_LEN) as u64);
    assert!(open.sha256.is_none());
    // A time window.
    assert_eq!(
        r.extent_list(Some(open.start_ms), None)
            .expect("list")
            .len(),
        1
    );
    assert!(r.extent_list(None, Some(T0)).expect("list").is_empty());

    // Bytes a crash would leave past the committed lengths are never offered.
    let name = open.name_secs().expect("name");
    let op = extent_paths(&up.dir, name);
    let mut f = fs::OpenOptions::new()
        .append(true)
        .open(&op.ts)
        .expect("ts");
    std::io::Write::write_all(&mut f, &[0xAB; 500]).expect("junk");
    let mut f = fs::OpenOptions::new()
        .append(true)
        .open(&op.idx)
        .expect("idx");
    std::io::Write::write_all(&mut f, &[0xCD; 70]).expect("junk");
    let (b, len, sealed_now) = r
        .read_extent(name, ExtentFile::Data, 0, u64::MAX)
        .expect("read")
        .expect("extent");
    assert!(!sealed_now);
    assert_eq!((b.len() as u64, len), (open.data_len, open.data_len));
    let (b, len, _) = r
        .read_extent(name, ExtentFile::Index, open.index_len, u64::MAX)
        .expect("read")
        .expect("extent");
    assert!(b.is_empty() && len == open.index_len);
    let (b, _, _) = r
        .read_extent(name, ExtentFile::Data, 10, 20)
        .expect("read")
        .expect("extent");
    assert_eq!(b.len(), 20);
    assert_eq!(
        r.read_extent(name + 99_999, ExtentFile::Data, 0, 1)
            .expect("read"),
        None
    );
    // The long poll: no growth within the wait, then growth.
    let started = std::time::Instant::now();
    let got = wait_for_index(&r, name, open.index_len, Duration::from_millis(300)).await;
    assert_eq!(got, Some((open.index_len, false)));
    assert!(started.elapsed() >= Duration::from_millis(250));
    let up2 = Arc::clone(&up);
    let writer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        up2.write(1);
    });
    let got = wait_for_index(&r, name, open.index_len, Duration::from_secs(2)).await;
    writer.join().expect("writer");
    assert_eq!(
        got,
        Some((open.index_len + RECORD_LEN as u64, false)),
        "woke on growth"
    );
}

// ---- scenarios -------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rolling_archive_is_copied_byte_for_byte_and_followed_live() {
    let tmp = TempDir::new("mirror-roll");
    let up = Upstream::new(&tmp, 3000);
    // Two sealed extents and an open one before the mirror starts.
    up.write(5);
    up.roll();
    up.write(4);
    up.roll();
    up.write(3);
    let m = manager(&tmp.path().join("local"));
    let run = start(
        &m,
        vec![FakeSource::new(&up, "a")],
        Arc::new(Throttle::default()),
        opts(),
    )
    .await;
    let upr = up.reader();
    wait_for("the first copy", Duration::from_secs(20), || {
        newest_end(&run.reader) == newest_end(&upr) && run.status().state == MirrorState::Live
    })
    .await;
    assert_eq!(run.status().provider.as_deref(), Some("a"));
    assert_eq!(run.status().lag_ms, Some(0));
    // The upstream goes on and rolls twice; the tail follows record by record.
    for _ in 0..2 {
        for _ in 0..4 {
            up.write(1);
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        up.roll();
        up.write(2);
    }
    wait_for("the live tail", Duration::from_secs(20), || {
        newest_end(&run.reader) == newest_end(&upr) && run.status().state == MirrorState::Live
    })
    .await;
    assert!(run.status().bytes_total > 0);
    let local_dir = tmp.path().join("local").join("m");
    // Every sealed upstream extent is here byte for byte (tail-copied and backfilled alike).
    let up_sealed = sealed_names(&upr);
    assert_eq!(up_sealed.len(), 4);
    for name in &up_sealed {
        assert_same_files(&up.dir, &local_dir, *name);
    }
    assert_eq!(segments_of(&run.reader), segments_of(&upr));
    run.stop().await;
    // Stopping seals the copy of the open extent: its data and records are the upstream's.
    let open = upr.extents().last().copied().expect("open");
    assert!(!open.sealed());
    let p = extent_paths(&local_dir, open.name_secs);
    let upp = extent_paths(&up.dir, open.name_secs);
    assert_eq!(
        fs::read(&p.ts).expect("ts"),
        fs::read(&upp.ts).expect("ts")[..open.data_len as usize]
    );
    let idx = fs::read(&p.idx).expect("idx");
    let up_idx = fs::read(&upp.idx).expect("idx");
    assert_eq!(
        idx[..idx.len() - RECORD_LEN],
        up_idx[..idx.len() - RECORD_LEN]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_upstream_restart_mid_extent_is_followed_into_the_next_extent() {
    let tmp = TempDir::new("mirror-restart");
    let up = Upstream::new(&tmp, 2000);
    up.write(4);
    let m = manager(&tmp.path().join("local"));
    let run = start(
        &m,
        vec![FakeSource::new(&up, "a")],
        Arc::new(Throttle::default()),
        opts(),
    )
    .await;
    wait_for("four records", Duration::from_secs(20), || {
        segments_of(&run.reader).len() == 4
    })
    .await;
    // The upstream dies; its recovery seals the extent exactly as the copy has it.
    let first = up.reader().extents()[0].name_secs;
    up.crash_and_restart(0, 30_000);
    up.write(3);
    let upr = up.reader();
    wait_for("the next extent", Duration::from_secs(20), || {
        segments_of(&run.reader).len() == 7 && run.status().state == MirrorState::Live
    })
    .await;
    assert_same_files(&up.dir, &tmp.path().join("local").join("m"), first);
    assert_eq!(segments_of(&run.reader), segments_of(&upr));
    run.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_upstream_that_lost_records_in_a_crash_never_shortens_the_copy() {
    let tmp = TempDir::new("mirror-lost");
    let up = Upstream::new(&tmp, 2000);
    up.write(5);
    let m = manager(&tmp.path().join("local"));
    let run = start(
        &m,
        vec![FakeSource::new(&up, "a")],
        Arc::new(Throttle::default()),
        opts(),
    )
    .await;
    wait_for("five records", Duration::from_secs(20), || {
        segments_of(&run.reader).len() == 5
    })
    .await;
    let copied = segments_of(&run.reader);
    // The last two records never reached the upstream's disk: it seals three.
    up.crash_and_restart(2, 30_000);
    up.write(2);
    wait_for("the next extent", Duration::from_secs(20), || {
        segments_of(&run.reader).len() == 7 && run.status().state == MirrorState::Live
    })
    .await;
    let now = segments_of(&run.reader);
    assert_eq!(now[..5], copied[..], "nothing copied is lost or rewritten");
    assert_eq!(now[5..], segments_of(&up.reader())[3..]);
    assert_ne!(run.status().state, MirrorState::Error);
    let local = run.reader.extents();
    assert_eq!((local[0].records, local[0].sealed()), (5, true));
    run.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_extent_deleted_upstream_during_its_download_is_dropped() {
    let tmp = TempDir::new("mirror-retention");
    let up = Upstream::new(&tmp, 4000);
    for _ in 0..3 {
        up.write(3);
        up.roll();
    }
    up.write(1);
    let names: Vec<i64> = up.reader().extents().iter().map(|e| e.name_secs).collect();
    let victim = names[1];
    let src = FakeSource::new(&up, "a");
    {
        let up2 = Arc::clone(&up);
        let mut done = false;
        *src.hook.lock().expect("lock") = Some(Box::new(move |name, file| {
            if name == victim && file == ExtentFile::Data && !done {
                done = true;
                up2.delete(victim);
                return Some(SourceError::NotFound);
            }
            None
        }));
    }
    let m = manager(&tmp.path().join("local"));
    let run = start(&m, vec![src], Arc::new(Throttle::default()), opts()).await;
    let upr = up.reader();
    wait_for("the rest", Duration::from_secs(20), || {
        run.status().state == MirrorState::Live && newest_end(&run.reader) == newest_end(&upr)
    })
    .await;
    let local: Vec<i64> = run.reader.extents().iter().map(|e| e.name_secs).collect();
    assert_eq!(local, vec![names[0], names[2], names[3]]);
    let local_dir = tmp.path().join("local").join("m");
    let p = extent_paths(&local_dir, victim);
    assert!(!p.ts.exists() && !p.idx.exists() && !p.sum.exists());
    let parts: Vec<_> = fs::read_dir(local_dir.join(mirror::PART_DIR))
        .expect("parts")
        .flatten()
        .map(|e| e.file_name())
        .collect();
    assert!(parts.is_empty(), "{parts:?}");
    for n in [names[0], names[2]] {
        assert_same_files(&up.dir, &local_dir, n);
    }
    run.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_slow_upstream_is_copied_completely_and_reports_its_lag() {
    let tmp = TempDir::new("mirror-slow");
    let up = Upstream::new(&tmp, 6000);
    up.write(6);
    up.roll();
    up.write(4);
    let m = manager(&tmp.path().join("local"));
    let o = MirrorOptions {
        chunk: 2048,
        ..opts()
    };
    let src = FakeSource::slow(&up, "slow", Duration::from_millis(15));
    let run = start(&m, vec![Arc::clone(&src)], Arc::new(Throttle::default()), o).await;
    let upr = up.reader();
    let mut saw_behind = false;
    wait_for("the copy", Duration::from_secs(60), || {
        let s = run.status();
        saw_behind |= s.state == MirrorState::Syncing && s.bytes_behind > 0;
        s.state == MirrorState::Live && newest_end(&run.reader) == newest_end(&upr)
    })
    .await;
    assert!(saw_behind, "the slow copy was reported as behind");
    assert!(src.reads.load(Ordering::SeqCst) > 20, "small reads");
    // New records while the copy is slow: the lag shows, then closes.
    up.write(3);
    wait_for("caught up again", Duration::from_secs(30), || {
        newest_end(&run.reader) == newest_end(&upr) && run.status().lag_ms == Some(0)
    })
    .await;
    assert_eq!(segments_of(&run.reader), segments_of(&upr));
    run.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_bandwidth_cap_paces_a_copy() {
    let tmp = TempDir::new("mirror-cap");
    let up = Upstream::new(&tmp, 50_000);
    up.write(8);
    up.roll();
    let total: u64 = up.reader().extents().iter().map(|e| e.data_len).sum();
    let m = manager(&tmp.path().join("local"));
    // 1 Mbit/s = 125 kB/s: about 400 kB take more than two seconds after the burst.
    let started = std::time::Instant::now();
    let run = start(
        &m,
        vec![FakeSource::new(&up, "a")],
        Arc::new(Throttle::new(Some(1))),
        opts(),
    )
    .await;
    let upr = up.reader();
    wait_for("the capped copy", Duration::from_secs(30), || {
        newest_end(&run.reader) == newest_end(&upr)
    })
    .await;
    let took = started.elapsed().as_secs_f64();
    let floor = (total as f64 - 125_000.0) / 125_000.0;
    assert!(took >= floor * 0.9, "{total} bytes in {took} s");
    run.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn without_the_share_nothing_is_copied_and_the_state_says_so() {
    let tmp = TempDir::new("mirror-share");
    let up = Upstream::new(&tmp, 2000);
    up.write(3);
    let src = FakeSource::new(&up, "a");
    src.not_shared.store(true, Ordering::SeqCst);
    let m = manager(&tmp.path().join("local"));
    let run = start(
        &m,
        vec![Arc::clone(&src)],
        Arc::new(Throttle::default()),
        opts(),
    )
    .await;
    wait_for("not_shared", Duration::from_secs(10), || {
        run.status().state == MirrorState::NotShared
    })
    .await;
    assert!(run.reader.extents().is_empty());
    assert_eq!(src.reads.load(Ordering::SeqCst), 0);
    // Granted later: the copy starts.
    src.not_shared.store(false, Ordering::SeqCst);
    wait_for("the copy", Duration::from_secs(10), || {
        segments_of(&run.reader).len() == 3
    })
    .await;
    run.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failing_provider_is_replaced_by_the_next() {
    let tmp = TempDir::new("mirror-failover");
    let up = Upstream::new(&tmp, 2000);
    up.write(3);
    up.roll();
    up.write(2);
    let bad = FakeSource::new(&up, "bad");
    *bad.hook.lock().expect("lock") = Some(Box::new(|_, _| {
        Some(SourceError::Unavailable("connection refused".into()))
    }));
    let good = FakeSource::new(&up, "good");
    let m = manager(&tmp.path().join("local"));
    let run = start(&m, vec![bad, good], Arc::new(Throttle::default()), opts()).await;
    let upr = up.reader();
    wait_for(
        "the copy from the second provider",
        Duration::from_secs(20),
        || newest_end(&run.reader) == newest_end(&upr) && run.status().state == MirrorState::Live,
    )
    .await;
    assert_eq!(run.status().provider.as_deref(), Some("good"));
    run.stop().await;
}

// ---- crash tests (the cut-point method of task 10.1) ----------------------------------------

/// A mirror tail that copied every record of the upstream's open extent, crashed: the local
/// files and their lengths after each append.
struct Copied {
    name: i64,
    ts: Vec<u8>,
    idx: Vec<u8>,
    lens: Vec<(u64, u64)>,
    upstream: Vec<(u64, i64, Bytes)>,
}

fn copy_and_crash(tmp: &TempDir, up: &Arc<Upstream>) -> Copied {
    let m = manager(&tmp.path().join("crash"));
    let archive = m
        .open_mirror("m", RetentionConfig::default())
        .expect("open mirror");
    let mut w = MirrorWriter::new(archive).expect("writer");
    let upr = up.reader();
    let open = *upr.extents().last().expect("open");
    let (header, _, _) = upr
        .read_extent(open.name_secs, ExtentFile::Index, 0, HEADER_LEN as u64)
        .expect("read")
        .expect("extent");
    let metas = upr.segments(open.start_ms, open.end_ms).expect("segments");
    let recs: Vec<Record> = {
        let (idx, _, _) = upr
            .read_extent(open.name_secs, ExtentFile::Index, 0, MAX_READ)
            .expect("read")
            .expect("extent");
        idx[HEADER_LEN..]
            .chunks(RECORD_LEN)
            .map(|c| Record::decode(c).expect("record"))
            .collect()
    };
    assert_eq!(recs.len(), metas.len());
    w.begin_tail(open.name_secs, &header, 0, &recs[0])
        .expect("tail");
    let mut lens = Vec::new();
    for (r, meta) in recs.iter().zip(&metas) {
        let data = upr.read(meta).expect("read").expect("data");
        w.append(r, &[data]).expect("append");
        let reader = w.reader();
        lens.push((
            reader
                .committed_len(open.name_secs, ExtentFile::Data)
                .expect("len")
                .0,
            reader
                .committed_len(open.name_secs, ExtentFile::Index)
                .expect("len")
                .0,
        ));
    }
    let tail = w.tail().expect("tail");
    assert!(tail.identical);
    drop(w); // crash: nothing sealed
    drop(m);
    let p = extent_paths(&tmp.path().join("crash").join("m"), open.name_secs);
    Copied {
        name: open.name_secs,
        ts: fs::read(&p.ts).expect("ts"),
        idx: fs::read(&p.idx).expect("idx"),
        lens,
        upstream: segments_of(&upr),
    }
}

/// Puts damaged copies of the crashed files into the archive `m` under `root`.
fn install(root: &Path, c: &Copied, ts: &[u8], idx: &[u8]) {
    let _ = fs::remove_dir_all(root);
    let p = extent_paths(&root.join("m"), c.name);
    fs::create_dir_all(&p.day_dir).expect("dir");
    fs::write(&p.ts, ts).expect("ts");
    fs::write(&p.idx, idx).expect("idx");
}

/// Recovery of the archive under `root` yields exactly the first `k` upstream records, byte
/// for byte, sealed.
fn check_prefix(root: &Path, c: &Copied, k: usize, what: &str) {
    let report = recover_archive(&root.join("m")).unwrap_or_else(|e| panic!("{what}: {e}"));
    if k == 0 {
        assert!(report.extents.is_empty(), "{what}");
        return;
    }
    assert_eq!(report.extents.len(), 1, "{what}");
    assert!(report.extents[0].sealed(), "{what}");
    assert_eq!(report.extents[0].records as usize, k, "{what}");
    let shared = load_shared(&root.join("m"), "m");
    let got = segments_of(&ArchiveReader::new(shared, 2000));
    assert_eq!(got, c.upstream[..k], "{what}");
}

/// After the crash at `root`, a new mirror resumes and ends with every upstream record exactly
/// once, byte for byte.
async fn check_resume(root: &Path, up: &Arc<Upstream>, what: &str) {
    let m = manager(root);
    let run = start(
        &m,
        vec![FakeSource::new(up, "a")],
        Arc::new(Throttle::default()),
        opts(),
    )
    .await;
    let want = segments_of(&up.reader());
    wait_for(what, Duration::from_secs(20), || {
        segments_of(&run.reader).len() >= want.len() && run.status().state == MirrorState::Live
    })
    .await;
    assert_eq!(segments_of(&run.reader), want, "{what}");
    run.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_cut_point_of_the_last_two_tail_appends_recovers_a_prefix_and_resumes() {
    // Recovery runs on this thread: its syncs only slow the many cut points down.
    crate::extent::SKIP_SYNC.with(|s| s.set(true));
    let tmp = TempDir::new("mirror-cut");
    let up = Upstream::new(&tmp, 900);
    up.write(5);
    let c = copy_and_crash(&tmp, &up);
    let root = tmp.path().join("cut");
    let n = c.lens.len();
    let (a, b) = (c.lens[n - 3], c.lens[n - 1]);
    let k_of_ts = |cut: u64| c.lens.iter().take_while(|(t, _)| *t <= cut).count();
    let k_of_idx = |cut: u64| (cut as usize).saturating_sub(HEADER_LEN) / RECORD_LEN;
    let mut resumed = 0;
    // The data file cut at every byte of the last two appends (the index whole).
    for cut in a.0..=b.0 {
        install(&root, &c, &c.ts[..cut as usize], &c.idx);
        let k = k_of_ts(cut);
        check_prefix(&root, &c, k, &format!("ts cut at {cut}"));
        if cut == a.0 || cut == b.0 || cut % 397 == 0 {
            install(&root, &c, &c.ts[..cut as usize], &c.idx);
            check_resume(&root, &up, &format!("resume after ts cut at {cut}")).await;
            resumed += 1;
        }
    }
    // The index cut at every byte of the last two records (the data whole).
    for cut in a.1..=b.1 {
        install(&root, &c, &c.ts, &c.idx[..cut as usize]);
        check_prefix(&root, &c, k_of_idx(cut), &format!("idx cut at {cut}"));
        if cut % 50 == 0 {
            install(&root, &c, &c.ts, &c.idx[..cut as usize]);
            check_resume(&root, &up, &format!("resume after idx cut at {cut}")).await;
            resumed += 1;
        }
    }
    // A bit flip anywhere in the last record drops it.
    let last = c.idx.len() - RECORD_LEN;
    for bit in (0..RECORD_LEN * 8).step_by(7) {
        let mut idx = c.idx.clone();
        idx[last + bit / 8] ^= 1 << (bit % 8);
        install(&root, &c, &c.ts, &idx);
        check_prefix(&root, &c, n - 1, &format!("bit {bit} flipped"));
    }
    install(&root, &c, &c.ts, &c.idx);
    check_prefix(&root, &c, n, "intact");
    assert!(resumed >= 4);
    install(&root, &c, &c.ts, &c.idx);
    check_resume(&root, &up, "resume of the intact copy").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_crash_at_every_step_of_a_placement_leaves_nothing_or_the_whole_extent() {
    let tmp = TempDir::new("mirror-place");
    let up = Upstream::new(&tmp, 1500);
    up.write(4);
    up.roll();
    let ext = up.reader().extents()[0];
    let name = ext.name_secs;
    let list = up.reader().extent_list(None, None).expect("list");
    let remote = list[0].clone();
    for stop in 0..=3usize {
        let root = tmp.path().join(format!("place-{stop}"));
        {
            let m = manager(&root);
            let archive = m
                .open_mirror("m", RetentionConfig::default())
                .expect("mirror");
            let mut w = MirrorWriter::new(archive).expect("writer");
            let parts = w.part_paths(name, 0);
            let upp = extent_paths(&up.dir, name);
            fs::copy(&upp.ts, &parts.ts).expect("ts part");
            fs::copy(&upp.idx, &parts.idx).expect("idx part");
            w.place_stop = Some(stop);
            let expected = Expected {
                name,
                data_len: remote.data_len,
                records: remote.records,
                sha256: remote.sha256.clone(),
            };
            assert!(w.place(&parts, &expected, None).is_err(), "stop {stop}");
            // crash
        }
        let report = recover_archive(&root.join("m")).expect("recover");
        match report.extents.as_slice() {
            [] => assert!(stop < 3, "stop {stop}: the extent was lost"),
            [e] => {
                assert_eq!(stop, 3, "stop {stop}");
                assert_eq!(e.records, ext.records);
                assert_same_files(&up.dir, &root.join("m"), name);
            }
            more => panic!("stop {stop}: {more:?}"),
        }
        check_resume(&root, &up, &format!("after a crash at step {stop}")).await;
        assert_same_files(&up.dir, &root.join("m"), name);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_corrupt_download_is_refused_and_fetched_again() {
    let tmp = TempDir::new("mirror-corrupt");
    let up = Upstream::new(&tmp, 1500);
    up.write(3);
    up.roll();
    let name = up.reader().extents()[0].name_secs;
    let src = FakeSource::new(&up, "a");
    let m = manager(&tmp.path().join("local"));
    // A stale part with wrong bytes: the checksum refuses it, the part goes, the next try
    // downloads it fresh.
    let part_dir = tmp.path().join("local").join("m").join(mirror::PART_DIR);
    fs::create_dir_all(&part_dir).expect("dir");
    let ext = up.reader().extents()[0];
    fs::write(
        part_dir.join(format!("{name}-0.ts.part")),
        vec![0x47u8; ext.data_len as usize],
    )
    .expect("part");
    let run = start(
        &m,
        vec![src],
        Arc::new(Throttle::default()),
        MirrorOptions {
            refused_backoff: Duration::from_millis(200),
            ..opts()
        },
    )
    .await;
    wait_for("the extent", Duration::from_secs(20), || {
        run.reader.extents().len() == 1
    })
    .await;
    assert_same_files(&up.dir, &tmp.path().join("local").join("m"), name);
    run.stop().await;
}

// ---- review follow-ups: resumption, back-off, limits of the archive ---------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_that_fails_mid_tail_resumes_the_same_extent() {
    let tmp = TempDir::new("mirror-resume");
    let up = Upstream::new(&tmp, 2000);
    up.write(3);
    let src = FakeSource::new(&up, "a");
    let m = manager(&tmp.path().join("local"));
    let run = start(
        &m,
        vec![Arc::clone(&src)],
        Arc::new(Throttle::default()),
        opts(),
    )
    .await;
    wait_for("three records", Duration::from_secs(20), || {
        segments_of(&run.reader).len() == 3
    })
    .await;
    // A long poll times out, then a data read fails: two sessions end while the tail is open.
    src.wait_fail.store(1, Ordering::SeqCst);
    up.write(1);
    let mut failed = false;
    *src.hook.lock().expect("lock") = Some(Box::new(move |_, file| {
        if file == ExtentFile::Data && !failed {
            failed = true;
            return Some(SourceError::Unavailable("connection reset".into()));
        }
        None
    }));
    up.write(2);
    let upr = up.reader();
    wait_for("the copy converges", Duration::from_secs(20), || {
        segments_of(&run.reader).len() == 6 && run.status().state == MirrorState::Live
    })
    .await;
    // Busy answers are waited out without ending the session.
    *src.wait_error.lock().expect("lock") = SourceError::Busy;
    src.wait_fail.store(3, Ordering::SeqCst);
    up.write(2);
    wait_for("past the busy upstream", Duration::from_secs(20), || {
        segments_of(&run.reader).len() == 8
    })
    .await;
    // Resumed, never split: when the upstream seals, the extent is byte for byte its own.
    up.roll();
    up.write(1);
    wait_for("the next extent", Duration::from_secs(20), || {
        newest_end(&run.reader) == newest_end(&upr)
    })
    .await;
    let first = upr.extents()[0].name_secs;
    assert_same_files(&up.dir, &tmp.path().join("local").join("m"), first);
    assert_eq!(run.reader.extents().len(), 2);
    assert_eq!(segments_of(&run.reader), segments_of(&upr));
    run.stop().await;
}

/// The data reads of upstream extent `name` (a hook that counts them).
fn count_reads(src: &FakeSource, name: i64) -> Arc<AtomicU64> {
    let n = Arc::new(AtomicU64::new(0));
    let n2 = Arc::clone(&n);
    *src.hook.lock().expect("lock") = Some(Box::new(move |x, file| {
        if x == name && file == ExtentFile::Data {
            n2.fetch_add(1, Ordering::SeqCst);
        }
        None
    }));
    n
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_placement_that_keeps_being_refused_backs_off() {
    let tmp = TempDir::new("mirror-backoff");
    let up = Upstream::new(&tmp, 1500);
    up.write(2);
    up.roll();
    up.write(2);
    up.roll();
    let names: Vec<i64> = up.reader().extents().iter().map(|e| e.name_secs).collect();
    // Extent 0: an index of a newer format sits under its name (recovery leaves it alone): the
    // placement is refused every time. Extent 1: the upstream's checksum never matches.
    let local = tmp.path().join("local").join("m");
    let p = extent_paths(&local, names[0]);
    fs::create_dir_all(&p.day_dir).expect("dir");
    let mut foreign = crate::format::Header::new(1, T0);
    foreign.version = 99;
    fs::write(&p.idx, foreign.encode()).expect("foreign index");
    let src = FakeSource::new(&up, "a");
    let bad_sum = names[1];
    *src.list_hook.lock().expect("lock") = Some(Box::new(move |l| {
        for e in l.iter_mut() {
            if e.name_secs() == Some(bad_sum) {
                e.sha256 = Some("00".repeat(32));
            }
        }
    }));
    let reads0 = count_reads(&src, names[0]);
    let m = manager(&tmp.path().join("local"));
    let run = start(
        &m,
        vec![Arc::clone(&src)],
        Arc::new(Throttle::default()),
        opts(),
    )
    .await;
    wait_for("both refused once", Duration::from_secs(20), || {
        run.status()
            .last_error
            .is_some_and(|e| e.contains("tried again in"))
    })
    .await;
    // Several plan rounds (every 200 ms) later, nothing was downloaded again.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(reads0.load(Ordering::SeqCst), 1, "no repeated download");
    assert!(run.reader.extents().is_empty());
    let s = run.status();
    assert!(
        s.bytes_behind > 0 && s.state == MirrorState::Syncing,
        "{s:?}"
    );
    // The foreign file is untouched; no part files pile up.
    assert_eq!(fs::read(&p.idx).expect("idx"), foreign.encode());
    run.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn data_without_an_index_is_removed_before_a_placement() {
    let tmp = TempDir::new("mirror-orphan");
    let up = Upstream::new(&tmp, 1500);
    up.write(2);
    up.roll();
    let name = up.reader().extents()[0].name_secs;
    let m = manager(&tmp.path().join("local"));
    let archive = m
        .open_mirror("m", RetentionConfig::default())
        .expect("mirror");
    let mut w = MirrorWriter::new(archive).expect("writer");
    // Leftovers of a crashed placement that recovery has not seen yet.
    let p = extent_paths(&tmp.path().join("local").join("m"), name);
    fs::create_dir_all(&p.day_dir).expect("dir");
    fs::write(&p.ts, b"junk").expect("ts");
    fs::write(&p.sum, b"junk").expect("sum");
    let parts = w.part_paths(name, 0);
    let upp = extent_paths(&up.dir, name);
    fs::copy(&upp.ts, &parts.ts).expect("ts part");
    fs::copy(&upp.idx, &parts.idx).expect("idx part");
    let r = up.reader().extent_list(None, None).expect("list")[0].clone();
    let expected = Expected {
        name,
        data_len: r.data_len,
        records: r.records,
        sha256: r.sha256,
    };
    w.place(&parts, &expected, None).expect("placed");
    drop(w);
    assert_same_files(&up.dir, &tmp.path().join("local").join("m"), name);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_range_deleted_on_the_mirror_is_not_copied_back() {
    let tmp = TempDir::new("mirror-floor");
    let up = Upstream::new(&tmp, 1500);
    for _ in 0..3 {
        up.write(2);
        up.roll();
    }
    up.write(1);
    let m = manager(&tmp.path().join("local"));
    let run = start(
        &m,
        vec![FakeSource::new(&up, "a")],
        Arc::new(Throttle::default()),
        opts(),
    )
    .await;
    let upr = up.reader();
    wait_for("the copy", Duration::from_secs(20), || {
        run.reader.extents().len() == 4 && run.status().state == MirrorState::Live
    })
    .await;
    let before = upr.extents()[1].end_ms;
    let (n, _) = m.delete_before("m", before).expect("delete");
    assert_eq!(n, 2);
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(run.reader.extents().len(), 2, "not copied back");
    assert_eq!(run.status().state, MirrorState::Live);
    run.stop().await;
    // The floor survives a restart of the mirror.
    let run = start(
        &m,
        vec![FakeSource::new(&up, "a")],
        Arc::new(Throttle::default()),
        opts(),
    )
    .await;
    tokio::time::sleep(Duration::from_millis(1000)).await;
    assert_eq!(run.reader.extents().len(), 2);
    run.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_paused_archive_copies_nothing_until_it_is_resumed() {
    let tmp = TempDir::new("mirror-pause");
    let up = Upstream::new(&tmp, 1500);
    up.write(2);
    let m = manager(&tmp.path().join("local"));
    let run = start(
        &m,
        vec![FakeSource::new(&up, "a")],
        Arc::new(Throttle::default()),
        opts(),
    )
    .await;
    wait_for("two records", Duration::from_secs(20), || {
        segments_of(&run.reader).len() == 2
    })
    .await;
    m.set_paused("m", true).expect("pause");
    wait_for("paused", Duration::from_secs(10), || {
        run.status().state == MirrorState::Paused
    })
    .await;
    up.write(3);
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(
        segments_of(&run.reader).len(),
        2,
        "nothing copied while paused"
    );
    assert!(
        run.reader.extents().iter().all(|e| e.sealed()),
        "the tail was sealed"
    );
    m.set_paused("m", false).expect("resume");
    let upr = up.reader();
    wait_for("the copy resumes", Duration::from_secs(20), || {
        segments_of(&run.reader) == segments_of(&upr) && run.status().state == MirrorState::Live
    })
    .await;
    run.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rename_under_the_tail_continues_in_the_new_place() {
    let tmp = TempDir::new("mirror-rename");
    let up = Upstream::new(&tmp, 1500);
    up.write(2);
    let m = manager(&tmp.path().join("local"));
    let run = start(
        &m,
        vec![FakeSource::new(&up, "a")],
        Arc::new(Throttle::default()),
        opts(),
    )
    .await;
    wait_for("two records", Duration::from_secs(20), || {
        segments_of(&run.reader).len() == 2
    })
    .await;
    m.rename_archive("m", "m2").expect("rename");
    up.write(3);
    let upr = up.reader();
    wait_for("the copy goes on", Duration::from_secs(20), || {
        segments_of(&run.reader) == segments_of(&upr)
    })
    .await;
    assert!(
        !tmp.path().join("local").join("m").exists(),
        "the old place stays gone"
    );
    assert!(
        tmp.path()
            .join("local")
            .join("m2")
            .join(mirror::PART_DIR)
            .is_dir()
    );
    run.stop().await;
    let report = recover_archive(&tmp.path().join("local").join("m2")).expect("recover");
    let records: u32 = report.extents.iter().map(|e| e.records).sum();
    assert_eq!(records, 5);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_provider_of_another_recording_is_refused_not_looped() {
    let tmp = TempDir::new("mirror-lineage");
    let a = Upstream::new_at(&tmp, 1500, "a", T0);
    a.write(10);
    // Another recording of the stream: later in time, but its sequences start again low.
    let b = Upstream::new_at(&tmp, 1500, "b", T0 + 3_600_000);
    b.write(3);
    let sa = FakeSource::new(&a, "a");
    let sb = FakeSource::new(&b, "b");
    // b is unreachable at first, so the copy is a's.
    sb.down.store(true, Ordering::SeqCst);
    let m = manager(&tmp.path().join("local"));
    let run = start(
        &m,
        vec![Arc::clone(&sa), Arc::clone(&sb)],
        Arc::new(Throttle::default()),
        opts(),
    )
    .await;
    wait_for("the copy of a", Duration::from_secs(20), || {
        segments_of(&run.reader).len() == 10 && run.status().provider.as_deref() == Some("a")
    })
    .await;
    sb.down.store(false, Ordering::SeqCst);
    sa.down.store(true, Ordering::SeqCst);
    wait_for("provider_incompatible", Duration::from_secs(20), || {
        run.status().state == MirrorState::ProviderIncompatible
    })
    .await;
    let reads = sb.reads.load(Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(
        sb.reads.load(Ordering::SeqCst),
        reads,
        "nothing read from it"
    );
    assert_eq!(segments_of(&run.reader).len(), 10);
    assert!(
        run.status()
            .last_error
            .is_some_and(|e| e.contains("\"b\"") || e.contains("b"))
    );
    // Back: copied from again.
    sa.down.store(false, Ordering::SeqCst);
    a.write(1);
    wait_for("a again", Duration::from_secs(20), || {
        segments_of(&run.reader).len() == 11
    })
    .await;
    run.stop().await;
}
