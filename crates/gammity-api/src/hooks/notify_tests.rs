//! Tests of the notify engine: the spool on its own, and deliveries against a scripted
//! receiver on loopback.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gammity_config::ConfigStore;
use gammity_config::model::WebhookEvent;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::super::HookSet;
use super::super::spool::{Bounds, Spool, fail_sync};
use super::super::tests::{Reply, Server};
use super::{NotifyRegistry, NotifySender, QUEUE_CAPACITY, Timing};
use crate::monitoring::AlertBus;

const MIB: u64 = 1024 * 1024;

/// A temporary directory, removed at the end.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "gammity-notify-{tag}-{}-{}",
            std::process::id(),
            super::now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn bounds() -> Bounds {
    Bounds {
        max_bytes: 64 * MIB,
        max_age_ms: 86_400_000,
    }
}

fn events(range: std::ops::Range<u64>) -> Vec<Value> {
    range
        .map(|n| json!({ "event": "test.event", "n": n }))
        .collect()
}

fn seqs(events: &[Value]) -> Vec<u64> {
    events.iter().map(|e| e["seq"].as_u64().unwrap()).collect()
}

fn segment_files(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "jsonl"))
        .collect();
    files.sort();
    files
}

// ---- The spool on its own -------------------------------------------------------------

#[test]
fn seq_is_continuous_and_survives_a_restart() {
    let tmp = TempDir::new("seq");
    let dir = tmp.path().join("hooks").join("billing");
    let mut spool = Spool::open(Some(&dir));
    assert!(spool.on_disk(), "{:?}", spool.degraded());
    assert!(spool.append(events(0..10), 1_000, bounds()).is_empty());
    let read = spool.read(4, usize::MAX, 1_000, bounds().max_age_ms);
    let batch = read.batch.unwrap();
    assert_eq!(seqs(&batch.events), vec![1, 2, 3, 4]);
    assert_eq!(batch.events[0]["event"], "test.event");
    assert_eq!(batch.events[3]["n"], 3);
    spool.ack(batch.last).unwrap();
    drop(spool);

    let mut spool = Spool::open(Some(&dir));
    assert_eq!(spool.done(), 4);
    assert_eq!(spool.last_seq(), 10);
    spool.append(events(10..12), 2_000, bounds());
    let batch = spool
        .read(100, usize::MAX, 2_000, bounds().max_age_ms)
        .batch
        .unwrap();
    assert_eq!(seqs(&batch.events), (5..=12).collect::<Vec<_>>());
    spool.ack(12).unwrap();
    // Everything is done: the segments are gone, the position keeps the seq.
    assert!(segment_files(&dir).is_empty());
    assert_eq!(spool.bytes(), 0);
    drop(spool);

    let mut spool = Spool::open(Some(&dir));
    assert_eq!(spool.pending(), 0);
    spool.append(events(0..1), 3_000, bounds());
    let batch = spool
        .read(100, usize::MAX, 3_000, bounds().max_age_ms)
        .batch
        .unwrap();
    assert_eq!(seqs(&batch.events), vec![13]);
}

#[test]
fn the_epoch_is_stable_with_the_spool_and_new_when_seq_starts_over() {
    let tmp = TempDir::new("epoch");
    let dir = tmp.path().join("h");
    let mut spool = Spool::open(Some(&dir));
    let epoch = spool.epoch().to_owned();
    assert_eq!(epoch.len(), 16, "{epoch}");
    spool.append(events(0..3), 1_000, bounds());
    spool.ack(3).unwrap();
    drop(spool);
    // A restart keeps it (and `seq` goes on).
    let spool = Spool::open(Some(&dir));
    assert_eq!(spool.epoch(), epoch);
    assert_eq!(spool.last_seq(), 3);
    drop(spool);
    // A spool made anew counts `seq` from 1 again, in a new epoch.
    Spool::remove(&dir).unwrap();
    let spool = Spool::open(Some(&dir));
    assert_eq!(spool.last_seq(), 0);
    assert_ne!(spool.epoch(), epoch);
    // So does every in-memory spool (a restart loses its `seq`).
    assert_ne!(Spool::memory(None).epoch(), Spool::memory(None).epoch());
}

#[test]
fn a_spool_that_cannot_sync_stalls_the_read() {
    let tmp = TempDir::new("stall");
    let dir = tmp.path().join("h");
    let mut spool = Spool::open(Some(&dir));
    spool.append(events(0..3), 1_000, bounds());
    fail_sync::set(&dir, true);
    let read = spool.read(100, usize::MAX, 1_000, bounds().max_age_ms);
    assert!(read.batch.is_none());
    assert!(read.stalled);
    assert!(spool.degraded().unwrap().contains("syncing"));
    fail_sync::set(&dir, false);
    let read = spool.read(100, usize::MAX, 1_000, bounds().max_age_ms);
    assert!(!read.stalled);
    assert_eq!(seqs(&read.batch.unwrap().events), vec![1, 2, 3]);
}

#[test]
fn a_batch_read_but_not_acknowledged_is_read_again_after_a_crash() {
    let tmp = TempDir::new("crash");
    let dir = tmp.path().join("h");
    let mut spool = Spool::open(Some(&dir));
    spool.append(events(0..6), 1_000, bounds());
    let first = spool.read(3, usize::MAX, 1_000, bounds().max_age_ms);
    assert_eq!(seqs(&first.batch.unwrap().events), vec![1, 2, 3]);
    // The process dies here: no acknowledgement, no orderly close.
    std::mem::forget(spool);

    let mut spool = Spool::open(Some(&dir));
    let again = spool.read(3, usize::MAX, 1_000, bounds().max_age_ms);
    assert_eq!(seqs(&again.batch.unwrap().events), vec![1, 2, 3]);
}

#[test]
fn a_torn_tail_is_cut_and_seq_goes_on() {
    let tmp = TempDir::new("torn");
    let dir = tmp.path().join("h");
    let mut spool = Spool::open(Some(&dir));
    spool.append(events(0..5), 1_000, bounds());
    spool.sync().unwrap();
    drop(spool);
    let files = segment_files(&dir);
    assert_eq!(files.len(), 1);
    let good_len = std::fs::metadata(&files[0]).unwrap().len();
    {
        use std::io::Write as _;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&files[0])
            .unwrap();
        // Half a line, as a crash in the middle of a write leaves it.
        f.write_all(br#"{"seq":6,"t":1000,"e":{"event":"te"#)
            .unwrap();
    }

    let mut spool = Spool::open(Some(&dir));
    assert_eq!(spool.last_seq(), 5);
    assert_eq!(std::fs::metadata(&files[0]).unwrap().len(), good_len);
    spool.append(events(5..7), 1_000, bounds());
    let batch = spool
        .read(100, usize::MAX, 1_000, bounds().max_age_ms)
        .batch
        .unwrap();
    assert_eq!(seqs(&batch.events), vec![1, 2, 3, 4, 5, 6, 7]);
    assert_eq!(batch.events[5]["n"], 5);

    // A torn line that ends in a newline but is not valid JSON is cut as well.
    drop(spool);
    {
        use std::io::Write as _;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&files[0])
            .unwrap();
        f.write_all(b"{\"seq\":8,\"t\":1000,\"e\":{\"a\":\x00\x00}}\n")
            .unwrap();
    }
    let spool = Spool::open(Some(&dir));
    assert_eq!(spool.last_seq(), 7);
}

#[test]
fn batches_respect_the_event_and_byte_limits() {
    let tmp = TempDir::new("limits");
    let mut spool = Spool::open(Some(&tmp.path().join("h")));
    spool.append(events(0..7), 1_000, bounds());
    let mut sizes = Vec::new();
    while let Some(batch) = spool.read(3, usize::MAX, 1_000, bounds().max_age_ms).batch {
        sizes.push(batch.events.len());
        spool.ack(batch.last).unwrap();
    }
    assert_eq!(sizes, vec![3, 3, 1]);

    // 300 KiB events: at most three fit in 1 MiB.
    let big = "x".repeat(300 * 1024);
    let large: Vec<Value> = (0..7).map(|n| json!({ "n": n, "pad": big })).collect();
    spool.append(large, 1_000, bounds());
    let mut sizes = Vec::new();
    while let Some(batch) = spool
        .read(200, 1024 * 1024, 1_000, bounds().max_age_ms)
        .batch
    {
        sizes.push(batch.events.len());
        spool.ack(batch.last).unwrap();
    }
    assert_eq!(sizes, vec![3, 3, 1]);

    // A single event above the byte limit travels alone.
    spool.append(vec![json!({ "pad": "y".repeat(2048) })], 1_000, bounds());
    let batch = spool.read(200, 100, 1_000, bounds().max_age_ms).batch;
    assert_eq!(batch.unwrap().events.len(), 1);
}

#[test]
fn the_size_bound_drops_the_oldest_events_and_counts_them() {
    let tmp = TempDir::new("size");
    let dir = tmp.path().join("h");
    let mut spool = Spool::open(Some(&dir));
    let small = Bounds {
        max_bytes: MIB,
        max_age_ms: 86_400_000,
    };
    let pad = "p".repeat(10 * 1024);
    let mut dropped = 0;
    for chunk in 0..30u64 {
        let batch: Vec<Value> = (0..10)
            .map(|i| json!({ "n": chunk * 10 + i, "pad": pad }))
            .collect();
        dropped += spool.append(batch, 1_000, small).spool_full;
    }
    assert!(dropped > 0);
    assert!(spool.bytes() <= MIB, "{} bytes", spool.bytes());
    let on_disk: u64 = segment_files(&dir)
        .iter()
        .map(|p| std::fs::metadata(p).unwrap().len())
        .sum();
    assert_eq!(on_disk, spool.bytes());
    // What is left is the newest events, in order, without a gap.
    let mut got = Vec::new();
    while let Some(batch) = spool.read(1000, usize::MAX, 1_000, small.max_age_ms).batch {
        got.extend(seqs(&batch.events));
        spool.ack(batch.last).unwrap();
    }
    assert_eq!(got.first().copied(), Some(dropped + 1));
    assert_eq!(got.last().copied(), Some(300));
    assert!(got.windows(2).all(|w| w[1] == w[0] + 1));
    assert_eq!(dropped + got.len() as u64, 300);
}

#[test]
fn the_age_bound_drops_old_events_and_counts_them() {
    let tmp = TempDir::new("age");
    let mut spool = Spool::open(Some(&tmp.path().join("h")));
    let b = Bounds {
        max_bytes: 64 * MIB,
        max_age_ms: 60_000,
    };
    spool.append(events(0..5), 1_000, b);
    spool.append(events(5..8), 50_000, b);
    // At 70 s the first five are older than 60 s; the other three are not.
    let read = spool.read(100, usize::MAX, 70_000, b.max_age_ms);
    assert_eq!(read.drops.expired, 5);
    assert_eq!(seqs(&read.batch.unwrap().events), vec![6, 7, 8]);
    assert_eq!(spool.done(), 5);
    // Whole segments go on the timer, also the last one.
    let drops = spool.expire(200_000, b.max_age_ms);
    assert_eq!(drops.expired, 3);
    assert_eq!(spool.pending(), 0);
    assert_eq!(spool.bytes(), 0);
    spool.append(events(0..1), 200_000, b);
    let batch = spool.read(100, usize::MAX, 200_000, b.max_age_ms).batch;
    assert_eq!(seqs(&batch.unwrap().events), vec![9]);
}

#[test]
fn an_unusable_directory_queues_in_memory() {
    let tmp = TempDir::new("memory");
    let file = tmp.path().join("not-a-dir");
    std::fs::write(&file, b"x").unwrap();
    let mut spool = Spool::open(Some(&file.join("hooks").join("h")));
    assert!(!spool.on_disk());
    assert!(spool.degraded().unwrap().contains("memory only"));
    spool.append(events(0..3), 1_000, bounds());
    let batch = spool
        .read(100, usize::MAX, 1_000, bounds().max_age_ms)
        .batch
        .unwrap();
    assert_eq!(seqs(&batch.events), vec![1, 2, 3]);
    spool.ack(3).unwrap();
    assert_eq!(spool.pending(), 0);

    // Bounded like the disk.
    let small = Bounds {
        max_bytes: MIB,
        max_age_ms: 86_400_000,
    };
    let pad = "p".repeat(10 * 1024);
    let many: Vec<Value> = (0..300).map(|n| json!({ "n": n, "pad": pad })).collect();
    let drops = spool.append(many, 1_000, small);
    assert!(drops.spool_full > 0);
    assert!(spool.bytes() <= MIB);
}

#[cfg(unix)]
#[test]
fn spool_files_are_owner_only() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = TempDir::new("mode");
    let dir = tmp.path().join("h");
    let mut spool = Spool::open(Some(&dir));
    spool.append(events(0..1), 1_000, bounds());
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&dir), 0o700);
    assert_eq!(mode(&segment_files(&dir)[0]), 0o600);
    assert_eq!(mode(&dir.join("position")), 0o600);
}

// ---- Deliveries against a receiver -----------------------------------------------------

fn fast() -> Timing {
    Timing {
        retry_base: Duration::from_millis(20),
        retry_max: Duration::from_millis(200),
        tick: Duration::from_millis(50),
    }
}

/// A config with notify endpoints, in a temporary file, and a started registry over it.
struct Setup {
    tmp: TempDir,
    store: ConfigStore,
    hooks: Arc<HookSet>,
    registry: Arc<NotifyRegistry>,
    cancel: CancellationToken,
}

impl Setup {
    async fn start(tag: &str, endpoints: Value) -> Self {
        let tmp = TempDir::new(tag);
        let path = tmp.path().join("gammity.json");
        std::fs::write(&path, config(tmp.path(), &endpoints).to_string()).unwrap();
        let store = ConfigStore::open(&path).unwrap();
        let mut setup = Self {
            tmp,
            store,
            hooks: Arc::new(HookSet::default()),
            registry: Arc::new(NotifyRegistry::default()),
            cancel: CancellationToken::new(),
        };
        setup.restart().await;
        setup
    }

    /// A new registry over the same config and data directory (a process restart).
    async fn restart(&mut self) {
        self.registry = Arc::new(NotifyRegistry::default());
        self.cancel = CancellationToken::new();
        self.registry.start_with(
            self.store.clone(),
            Arc::clone(&self.hooks),
            self.cancel.clone(),
            fast(),
        );
        let registry = Arc::clone(&self.registry);
        // The sweep of old spools runs on the blocking pool, which a loaded machine (the full
        // test run) can keep busy for seconds: no tight bound, like the other waits here.
        until(Duration::from_secs(60), move || registry.is_ready()).await;
    }

    fn set_endpoints(&self, endpoints: &Value) {
        std::fs::write(
            self.store.path(),
            config(self.tmp.path(), endpoints).to_string(),
        )
        .unwrap();
        self.store.reload();
        self.registry.sync(&self.store.config());
    }

    fn spool_dir(&self, id: &str) -> PathBuf {
        self.tmp.path().join("data").join("hooks").join(id)
    }

    fn sender(&self) -> NotifySender {
        self.registry.sender("billing")
    }

    fn snapshot(&self) -> super::QueueSnapshot {
        self.registry.snapshot("billing").unwrap()
    }
}

impl Drop for Setup {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

fn config(dir: &Path, endpoints: &Value) -> Value {
    json!({
        "version": 1,
        "settings": { "data_dir": dir.join("data").display().to_string() },
        "hooks": { "endpoints": endpoints },
    })
}

fn endpoint(url: &str, extra: Value) -> Value {
    let mut v = json!({ "type": "session_events", "id": "billing", "url": url, "batch_ms": 100 });
    if let (Some(o), Value::Object(e)) = (v.as_object_mut(), extra) {
        o.extend(e);
    }
    v
}

async fn until(limit: Duration, done: impl Fn() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < limit, "condition not met in {limit:?}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// The events of every request the receiver saw, per request.
fn batches(srv: &Server) -> Vec<Vec<Value>> {
    srv.seen()
        .iter()
        .map(|s| s.json()["events"].as_array().cloned().unwrap_or_default())
        .collect()
}

/// A local port nobody listens on.
fn dead_url() -> String {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    format!("http://{}/hook", l.local_addr().unwrap())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn events_arrive_in_order_with_continuous_seq_in_bounded_batches() {
    let srv = Server::fixed(Reply::new(200, "")).await;
    let s = Setup::start(
        "order",
        json!([endpoint(&srv.url(), json!({ "batch_max": 50 }))]),
    )
    .await;
    let sender = s.sender();
    assert!(sender.is_active());
    for n in 0..500 {
        assert!(sender.try_send(json!({ "event": "session.start", "n": n })));
    }
    until(Duration::from_secs(10), || s.snapshot().delivered == 500).await;
    let batches = batches(&srv);
    assert!(batches.iter().all(|b| !b.is_empty() && b.len() <= 50));
    let all: Vec<Value> = batches.into_iter().flatten().collect();
    assert_eq!(seqs(&all), (1..=500).collect::<Vec<_>>());
    assert!(
        all.iter()
            .enumerate()
            .all(|(i, e)| e["n"] == i && e["event"] == "session.start")
    );
    let body = srv.seen()[0].json();
    assert_eq!(body["hook"], "session.events");
    assert!(body["id"].is_string());
    // Every batch carries the same epoch: `seq` counts within it.
    let epoch = body["epoch"].as_str().unwrap().to_owned();
    assert_eq!(epoch.len(), 16, "{epoch}");
    assert!(
        srv.seen()
            .iter()
            .all(|s| s.json()["epoch"] == epoch.as_str())
    );
    let snap = s.snapshot();
    assert_eq!(snap.last_seq, 500);
    assert_eq!(snap.queued, 0);
    assert_eq!(snap.oldest_s, None);
    assert_eq!(snap.degraded, None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_short_burst_waits_batch_ms_and_travels_as_one_batch() {
    let srv = Server::fixed(Reply::new(200, "")).await;
    let s = Setup::start(
        "batchms",
        json!([endpoint(&srv.url(), json!({ "batch_ms": 300 }))]),
    )
    .await;
    let sender = s.sender();
    let started = Instant::now();
    for n in 0..3 {
        sender.try_send(json!({ "event": "x", "n": n }));
    }
    until(Duration::from_secs(5), || s.snapshot().delivered == 3).await;
    assert!(started.elapsed() >= Duration::from_millis(250));
    assert_eq!(batches(&srv).len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_receiver_that_was_down_gets_everything_afterwards() {
    // Down for the first three attempts (a 503, then a timeout-free 502 and 503).
    let srv = Server::start(|n| match n {
        0 | 2 => Reply::new(503, ""),
        1 => Reply::new(502, ""),
        _ => Reply::new(204, ""),
    })
    .await;
    let s = Setup::start("down", json!([endpoint(&srv.url(), json!({}))])).await;
    let sender = s.sender();
    for n in 0..20 {
        sender.try_send(json!({ "event": "x", "n": n }));
    }
    until(Duration::from_secs(10), || s.snapshot().delivered == 20).await;
    let batches = batches(&srv);
    assert!(batches.len() >= 4);
    // Every failed attempt started at the first event again: at least once, in order.
    for failed in &batches[..3] {
        assert_eq!(failed[0]["seq"], 1);
    }
    let delivered: Vec<u64> = batches[3..].iter().flat_map(|b| seqs(b)).collect();
    assert_eq!(delivered, (1..=20).collect::<Vec<_>>());
    assert_eq!(s.snapshot().dropped, super::Dropped::default());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_batch_is_dropped_and_delivery_goes_on() {
    let srv = Server::start(|n| {
        if n == 0 {
            Reply::new(400, r#"{"reason":"bad batch"}"#)
        } else {
            Reply::new(200, "")
        }
    })
    .await;
    let s = Setup::start("refused", json!([endpoint(&srv.url(), json!({}))])).await;
    let sender = s.sender();
    for n in 0..5 {
        sender.try_send(json!({ "event": "x", "n": n }));
    }
    until(Duration::from_secs(5), || s.snapshot().dropped.refused == 5).await;
    for n in 5..10 {
        sender.try_send(json!({ "event": "x", "n": n }));
    }
    until(Duration::from_secs(5), || s.snapshot().delivered == 5).await;
    let batches = batches(&srv);
    assert_eq!(seqs(&batches[0]), vec![1, 2, 3, 4, 5]);
    let rest: Vec<u64> = batches[1..].iter().flat_map(|b| seqs(b)).collect();
    assert_eq!(rest, vec![6, 7, 8, 9, 10]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_batch_in_flight_at_shutdown_is_sent_again_after_a_restart() {
    // The first request hangs; the process stops while it is in flight.
    let srv = Server::start(|n| {
        if n == 0 {
            Reply::new(200, "").delayed(Duration::from_secs(5))
        } else {
            Reply::new(200, "")
        }
    })
    .await;
    let mut s = Setup::start("restart", json!([endpoint(&srv.url(), json!({}))])).await;
    let sender = s.sender();
    for n in 0..5 {
        sender.try_send(json!({ "event": "x", "n": n }));
    }
    until(Duration::from_secs(5), || !srv.seen().is_empty()).await;
    s.cancel.cancel();
    sender.finished().await;
    assert_eq!(s.store.config().hooks.endpoints.len(), 1);
    assert!(
        s.spool_dir("billing").exists(),
        "a shutdown keeps the spool"
    );

    s.restart().await;
    let sender = s.sender();
    until(Duration::from_secs(5), || s.snapshot().delivered == 5).await;
    sender.try_send(json!({ "event": "x", "n": 5 }));
    until(Duration::from_secs(5), || s.snapshot().delivered == 6).await;
    let batches = batches(&srv);
    assert_eq!(seqs(&batches[0]), vec![1, 2, 3, 4, 5]);
    let after: Vec<u64> = batches[1..].iter().flat_map(|b| seqs(b)).collect();
    assert_eq!(after, vec![1, 2, 3, 4, 5, 6]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn removing_the_endpoint_removes_its_spool_and_disabling_or_a_change_keeps_it() {
    let url = dead_url();
    let s = Setup::start("remove", json!([endpoint(&url, json!({}))])).await;
    let sender = s.sender();
    for n in 0..10 {
        sender.try_send(json!({ "event": "x", "n": n }));
    }
    let dir = s.spool_dir("billing");
    until(Duration::from_secs(5), || s.snapshot().last_seq == 10).await;
    assert!(!segment_files(&dir).is_empty());
    let epoch = std::fs::read_to_string(dir.join("epoch")).unwrap();

    // A change that keeps it a session_events endpoint keeps delivery, position and counters.
    s.set_endpoints(&json!([endpoint(&url, json!({ "timeout_ms": 2000 }))]));
    let same = s.sender();
    assert!(same.is_active());
    assert!(sender.is_active());
    assert_eq!(s.snapshot().last_seq, 10);

    // Disabled: stopped, but the undelivered events and the seq stay on disk.
    s.set_endpoints(&json!([endpoint(&url, json!({ "enabled": false }))]));
    assert!(!s.sender().is_active());
    s.registry.retired("billing").await;
    assert!(dir.exists());
    assert!(!segment_files(&dir).is_empty());
    assert!(!sender.try_send(json!({ "event": "x" })));
    assert!(s.registry.snapshot("billing").is_none());

    // Enabled again: the same spool, epoch and seq; the ten events still wait.
    s.set_endpoints(&json!([endpoint(&url, json!({}))]));
    let sender = s.sender();
    sender.try_send(json!({ "event": "x" }));
    until(Duration::from_secs(5), || s.snapshot().last_seq == 11).await;
    assert_eq!(s.snapshot().queued, 11);
    assert_eq!(std::fs::read_to_string(dir.join("epoch")).unwrap(), epoch);

    // Gone from the config: stopped, spool gone.
    s.set_endpoints(&json!([]));
    assert!(!s.sender().is_active());
    s.registry.retired("billing").await;
    assert!(!dir.exists());

    // Back again: a fresh spool, seq from 1 in a new epoch.
    s.set_endpoints(&json!([endpoint(&url, json!({}))]));
    let sender = s.sender();
    sender.try_send(json!({ "event": "x" }));
    until(Duration::from_secs(5), || s.snapshot().last_seq == 1).await;
    assert_ne!(std::fs::read_to_string(dir.join("epoch")).unwrap(), epoch);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spools_of_endpoints_that_left_while_stopped_are_swept_at_start() {
    let url = dead_url();
    let mut s = Setup::start("sweep", json!([endpoint(&url, json!({}))])).await;
    s.sender().try_send(json!({ "event": "x" }));
    until(Duration::from_secs(5), || s.snapshot().last_seq == 1).await;
    let dir = s.spool_dir("billing");
    assert!(dir.exists());
    let sender = s.sender();
    s.cancel.cancel();
    sender.finished().await;
    // Something else below hooks/ that is not a spool stays.
    let other = s.tmp.path().join("data").join("hooks").join("notes");
    std::fs::create_dir_all(&other).unwrap();

    // Disabled while stopped: the spool stays.
    s.set_endpoints(&json!([endpoint(&url, json!({ "enabled": false }))]));
    s.restart().await;
    assert!(dir.exists());
    assert!(!segment_files(&dir).is_empty());

    // Gone while stopped: swept.
    s.cancel.cancel();
    s.set_endpoints(&json!([]));
    s.restart().await;
    assert!(!dir.exists());
    assert!(other.exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_burst_of_100k_events_never_blocks_the_producer() {
    let s = Setup::start("burst", json!([endpoint(&dead_url(), json!({}))])).await;
    let sender = s.sender();
    let events: Vec<Value> = (0..100_000u64).map(|n| json!({ "n": n })).collect();
    let started = Instant::now();
    let mut accepted = 0u64;
    let mut slowest = Duration::ZERO;
    for event in events {
        let t = Instant::now();
        if sender.try_send(event) {
            accepted += 1;
        }
        slowest = slowest.max(t.elapsed());
    }
    let took = started.elapsed();
    assert!(took < Duration::from_secs(2), "100k try_send took {took:?}");
    assert!(
        slowest < Duration::from_millis(50),
        "one try_send took {slowest:?}"
    );
    let snap = s.snapshot();
    assert_eq!(accepted + snap.dropped.queue_full, 100_000);
    assert!(accepted >= QUEUE_CAPACITY as u64);
    // Memory stays bounded: the hand-off queue never holds more than its capacity.
    assert!(snap.queued <= accepted);
    until(Duration::from_secs(10), || {
        s.snapshot().last_seq == accepted
    })
    .await;
    assert!(s.snapshot().queued <= accepted);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_full_spool_drops_the_oldest_and_alerts_once() {
    // The receiver holds the first batch until the test lets it go; meanwhile the spool
    // overflows. No step depends on how fast the machine is.
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let held = Arc::clone(&gate);
    let srv = Server::start(move |n| {
        if n == 0 {
            Reply::new(200, "").held(Arc::clone(&held))
        } else {
            Reply::new(200, "")
        }
    })
    .await;
    let s = Setup::start(
        "full",
        json!([endpoint(
            &srv.url(),
            json!({ "spool_mb": 1, "batch_max": 1, "timeout_ms": 60000 })
        )]),
    )
    .await;
    let bus = AlertBus::new();
    let mut alerts = bus.subscribe();
    s.hooks.set_alerts(bus);
    let sender = s.sender();
    let pad = "p".repeat(10 * 1024);
    for n in 0..300 {
        while !sender.try_send(json!({ "event": "x", "n": n, "pad": pad })) {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }
    // Everything is spooled while the first batch is held: 3 MiB of events in a 1 MiB spool.
    until(Duration::from_secs(60), || s.snapshot().last_seq == 300).await;
    let dropped = s.snapshot().dropped.spool_full;
    assert!(dropped > 0);
    assert!(s.snapshot().spooled_bytes <= MIB);
    gate.add_permits(1);
    // An event of the held batch that the bound dropped meanwhile counts once (as dropped).
    until(Duration::from_secs(60), || {
        let snap = s.snapshot();
        snap.delivered + snap.dropped.spool_full == 300 && snap.queued == 0
    })
    .await;
    let snap = s.snapshot();
    assert_eq!(snap.dropped.spool_full, dropped);
    assert!(snap.spooled_bytes <= MIB);
    let alert = tokio::time::timeout(Duration::from_secs(30), alerts.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(alert.kind, WebhookEvent::HookQueueDropping);
    assert_eq!(alert.input.as_deref(), Some("billing"));
    assert!(alert.reason.as_deref().unwrap().contains("spool is full"));
    // Once per episode.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(alerts.try_recv().is_err());
    // What arrived after the first batch is the newest events, in order.
    let delivered: Vec<u64> = batches(&srv)[1..].iter().flat_map(|b| seqs(b)).collect();
    assert!(delivered.windows(2).all(|w| w[1] > w[0]));
    assert_eq!(delivered.last().copied(), Some(300));
}

/// The endpoints of the config at start have a queue (and take events) from the moment the
/// registry starts, not only once the sweep of old spools is done; an endpoint that is not in
/// that config waits for the sweep, which may still remove its directory.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_endpoints_of_the_start_config_have_a_queue_at_once() {
    let srv = Server::fixed(Reply::new(200, "")).await;
    let tmp = TempDir::new("at-once");
    let path = tmp.path().join("gammity.json");
    std::fs::write(
        &path,
        config(tmp.path(), &json!([endpoint(&srv.url(), json!({}))])).to_string(),
    )
    .unwrap();
    let store = ConfigStore::open(&path).unwrap();
    let registry = Arc::new(NotifyRegistry::default());
    let cancel = CancellationToken::new();
    registry.start_with(
        store.clone(),
        Arc::new(HookSet::default()),
        cancel.clone(),
        fast(),
    );
    // No await since the start: the sweep cannot be done yet.
    let snap = registry
        .snapshot("billing")
        .expect("a queue from the start");
    assert_eq!(snap.last_seq, 0);
    assert!(registry.sender("billing").try_send(json!({ "event": "x" })));
    until(Duration::from_secs(5), || {
        registry.snapshot("billing").unwrap().delivered == 1
    })
    .await;
    assert!(registry.is_ready());
    cancel.cancel();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_data_dir_that_cannot_be_used_degrades_to_memory() {
    let srv = Server::fixed(Reply::new(200, "")).await;
    let s = Setup::start("degraded", json!([endpoint(&srv.url(), json!({}))])).await;
    // Make `data` a file so `data/hooks/billing` cannot be created, then start over.
    s.set_endpoints(&json!([]));
    s.registry.retired("billing").await;
    let data = s.tmp.path().join("data");
    let _ = std::fs::remove_dir_all(&data);
    std::fs::write(&data, b"not a directory").unwrap();
    s.set_endpoints(&json!([endpoint(&srv.url(), json!({}))]));
    let sender = s.sender();
    for n in 0..3 {
        sender.try_send(json!({ "event": "x", "n": n }));
    }
    until(Duration::from_secs(5), || s.snapshot().delivered == 3).await;
    let degraded = s.snapshot().degraded.unwrap();
    assert!(degraded.contains("memory only"), "{degraded}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_spool_that_cannot_sync_is_read_again_with_backoff_not_in_a_loop() {
    let srv = Server::fixed(Reply::new(200, "")).await;
    // batch_max 1: a waiting event makes a batch due at once, the case that used to spin.
    let s = Setup::start(
        "backoff",
        json!([endpoint(&srv.url(), json!({ "batch_max": 1 }))]),
    )
    .await;
    let sender = s.sender();
    sender.try_send(json!({ "event": "x", "n": 0 }));
    until(Duration::from_secs(10), || s.snapshot().delivered == 1).await;
    let dir = s.spool_dir("billing");
    fail_sync::set(&dir, true);
    for n in 1..4 {
        sender.try_send(json!({ "event": "x", "n": n }));
    }
    until(Duration::from_secs(10), || s.snapshot().last_seq == 4).await;
    let reads = || {
        s.registry.state.lock().unwrap().deliveries["billing"]
            .counters
            .reads
            .load(std::sync::atomic::Ordering::Relaxed)
    };
    let before = reads();
    tokio::time::sleep(Duration::from_millis(600)).await;
    // With pauses of 20, 40, 80, 160 and 200 ms there are a handful of reads; a loop without
    // a pause does thousands.
    let during = reads() - before;
    fail_sync::set(&dir, false);
    assert!(during <= 20, "{during} reads in 600 ms");
    assert_eq!(s.snapshot().delivered, 1);
    until(Duration::from_secs(10), || s.snapshot().delivered == 4).await;
}
