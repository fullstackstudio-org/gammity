//! Tests of the recorder: the wall-clock chain, 60 s of generated TS recorded through a real
//! bus and archive, a full disk with its events, off-air pausing and a manager that is not
//! ready yet.

#![allow(clippy::unwrap_used)]

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use gammity_core::stats::OutputStats;
use gammity_core::{
    OutputCtx, OutputError, OutputId, OutputStatus, StreamBusTx, StreamEventKind, StreamId, TsChunk,
};
use gammity_segment::testing::{Synth, chunks};
use tokio::sync::{broadcast, watch};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::*;
use crate::manager::DvrConfig;
use crate::retention::FreeSpace;
use crate::testing::{FakeClock, FakeDisk, TempDir};

const T0: i64 = 1_796_000_000_000;

/// Wall clock of the tests: the chunk's offset from `base` added to `T0`, so a stream can be
/// fed much faster than real time and still gets an exact timeline.
#[derive(Debug)]
struct TestWall {
    base: Instant,
    shift_ms: AtomicU64,
}

impl WallClock for TestWall {
    fn wall_ms(&self, recv: Instant) -> i64 {
        let off = recv.saturating_duration_since(self.base).as_millis();
        T0 + i64::try_from(off).unwrap()
            + i64::try_from(self.shift_ms.load(Ordering::Relaxed)).unwrap()
    }
}

fn segment(duration_ms: u64, discontinuity: bool) -> Segment {
    Segment {
        parts: Vec::new(),
        len: 0,
        duration_90k: duration_ms * 90,
        start_pts: None,
        discontinuity,
        keyframe: true,
    }
}

#[test]
fn consecutive_segments_are_chained_despite_delivery_jitter() {
    let mut t = Timeline::default();
    // First segment: 6 s ending at T0 + 6000 (a little late).
    assert_eq!(t.starts(&[segment(6000, false)], T0 + 6020), [T0 + 20]);
    // The next ends 15 ms early, the one after 40 ms late: both start where the previous ended.
    assert_eq!(t.starts(&[segment(6000, false)], T0 + 12_005), [T0 + 6020]);
    assert_eq!(
        t.starts(&[segment(6000, false)], T0 + 18_040),
        [T0 + 12_020]
    );
}

#[test]
fn a_big_drift_a_break_and_a_discontinuity_follow_the_wall_clock() {
    let mut t = Timeline::default();
    t.starts(&[segment(2000, false)], T0 + 2000);
    // The wall clock jumped 10 s ahead: the chain is dropped.
    assert_eq!(
        t.starts(&[segment(2000, false)], T0 + 14_000),
        [T0 + 12_000]
    );
    // A flagged discontinuity re-anchors even without drift.
    assert_eq!(t.starts(&[segment(2000, true)], T0 + 16_050), [T0 + 14_050]);
    // Lost chunks break the chain.
    t.broken();
    assert_eq!(
        t.starts(&[segment(2000, false)], T0 + 18_500),
        [T0 + 16_500]
    );
}

#[test]
fn several_segments_in_one_batch_are_laid_out_back_to_back() {
    let mut t = Timeline::default();
    let batch = [segment(2000, false), segment(3000, false)];
    assert_eq!(t.starts(&batch, T0 + 10_000), [T0 + 5000, T0 + 7000]);
}

struct Rig {
    tmp: TempDir,
    clock: Arc<FakeClock>,
    disk: Arc<FakeDisk>,
    handle: DvrHandle,
    manager: Arc<DvrManager>,
    bus: StreamBusTx,
    wall: Arc<TestWall>,
    events: StreamEvents,
    cancel: CancellationToken,
    task: Option<JoinHandle<Result<(), OutputError>>>,
    status: watch::Receiver<OutputStatus>,
    event_rx: broadcast::Receiver<gammity_core::StreamEvent>,
    base: Instant,
    out_stats: Arc<OutputStats>,
}

impl Rig {
    fn new(tag: &str, ready: bool, tweak: impl FnOnce(&mut DvrConfig)) -> Self {
        let tmp = TempDir::new(tag);
        let clock = FakeClock::new(T0);
        let disk = FakeDisk::new(u64::MAX / 2);
        let mut cfg = DvrConfig::new(tmp.path().join("dvr"));
        cfg.background = false;
        tweak(&mut cfg);
        let c: Arc<dyn Clock> = clock.clone();
        let d: Arc<dyn FreeSpace> = disk.clone();
        let manager = Arc::new(DvrManager::with_providers(cfg, c, d).unwrap());
        let handle = DvrHandle::new();
        if ready {
            handle.set(Some(Arc::clone(&manager)));
        }
        let events = StreamEvents::new();
        let event_rx = events.subscribe();
        let base = Instant::now();
        Self {
            tmp,
            clock,
            disk,
            handle,
            manager,
            bus: StreamBusTx::new(1 << 16),
            wall: Arc::new(TestWall {
                base,
                shift_ms: AtomicU64::new(0),
            }),
            events,
            cancel: CancellationToken::new(),
            task: None,
            status: watch::channel(OutputStatus::Idle).1,
            event_rx,
            base,
            out_stats: Arc::new(OutputStats::default()),
        }
    }

    fn start(&mut self, segment_s: u32) {
        let factory = DvrRecorderFactory::new(
            self.handle.clone(),
            RecorderConfig {
                archive: "ch1".into(),
                segment_s,
                retention: RetentionConfig::default(),
            },
            self.events.clone(),
        )
        .with_wall(self.wall.clone());
        let (status_tx, status) = watch::channel(OutputStatus::Idle);
        self.status = status;
        let ctx = OutputCtx {
            stream_id: StreamId::new("ch1"),
            output_id: OutputId::new("dvr"),
            bus: self.bus.subscribe(),
            status: status_tx,
            cancel: self.cancel.clone(),
            stats: Arc::clone(&self.out_stats),
            gate: gammity_core::gate::SendGate::open(),
        };
        self.task = Some(tokio::spawn(factory.create().unwrap().run(ctx)));
    }

    /// Sends `seconds` of 25 fps video whose chunks carry the arrival time `from_s` + stream
    /// time, so the recorder sees a real-time timeline however fast this runs.
    ///
    /// Returns the number of chunks sent.
    async fn feed(&self, synth: &mut Synth, from_s: f64, seconds: usize) -> u64 {
        let mut sent = 0;
        for s in 0..seconds {
            let data = synth.frames(25);
            for (i, c) in chunks(&data).into_iter().enumerate() {
                let at = self.base + Duration::from_secs_f64(from_s + s as f64 + i as f64 * 1e-6);
                self.bus.send(TsChunk::new_unchecked(c, at));
                sent += 1;
            }
            if s % 4 == 3 {
                tokio::task::yield_now().await;
            }
        }
        sent
    }

    async fn stop(&mut self) {
        self.cancel.cancel();
        self.task.take().unwrap().await.unwrap().unwrap();
    }

    fn kinds(&mut self) -> Vec<StreamEventKind> {
        let mut out = Vec::new();
        while let Ok(e) = self.event_rx.try_recv() {
            out.push(e.kind);
        }
        out
    }
}

async fn wait(what: &str, mut f: impl FnMut() -> bool) {
    let t = Instant::now();
    while !f() {
        assert!(t.elapsed() < Duration::from_secs(20), "timed out: {what}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sixty_seconds_of_generated_ts_are_recorded() {
    let mut rig = Rig::new("rec-60", true, |_| {});
    rig.start(2);
    let mut synth = Synth::video(25, 25);
    let sent = rig.feed(&mut synth, 0.0, 60).await;
    // Stopping cancels ahead of any chunk still queued on the bus, so a stop issued while the
    // recorder lags behind the feed (a loaded machine) would cut the tail off the recording.
    // Wait until the recorder has taken every chunk.
    wait("the recorder to take every chunk", || {
        rig.out_stats.chunks.get() >= sent
    })
    .await;
    rig.stop().await;
    wait("the queue to drain", || {
        rig.manager
            .stats("ch1")
            .is_some_and(|s| s.queue_depth == 0 && !s.recorder_attached)
    })
    .await;
    let stats = rig.manager.stats("ch1").unwrap();
    assert_eq!(stats.dropped_segments, 0);
    // The last, partial segment is closed when the recorder stops: 29 or 30 segments of ~2 s.
    assert!((29..=31).contains(&stats.segments_written), "{stats:?}");
    assert!(stats.bytes > 60 * 25 * 4 * 188, "{} bytes", stats.bytes);
    let reader = rig.manager.reader("ch1").unwrap();
    let ranges = reader.ranges().unwrap();
    assert_eq!(ranges.len(), 1, "one continuous range: {ranges:?}");
    let r = ranges[0];
    assert!((r.start_ms - T0).abs() <= 150, "{r:?}");
    let span = r.end_ms - r.start_ms;
    assert!((58_000..=61_000).contains(&span), "{span} ms in {r:?}");
    // Every segment reads back with PAT+PMT first and whole packets.
    let metas = reader.segments(r.start_ms, r.end_ms).unwrap();
    assert!(metas.len() >= 29);
    let data = reader.read(&metas[3]).unwrap().unwrap();
    assert_eq!(data.len() % 188, 0);
    assert_eq!(data[0], 0x47);
    assert!(rig.tmp.path().join("dvr").join("ch1").is_dir());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_full_disk_stops_recording_with_events_and_recovers() {
    let mut rig = Rig::new("rec-full", true, |c| c.global.min_free_bytes = 1 << 20);
    rig.start(1);
    let mut synth = Synth::video(25, 25);
    rig.feed(&mut synth, 0.0, 6).await;
    wait("recording", || {
        rig.manager
            .stats("ch1")
            .is_some_and(|s| s.segments_written >= 3)
    })
    .await;
    // The recorder looks at its archive once a second: wait for the first report.
    wait("the first recording event", || !rig.event_rx.is_empty()).await;
    // The disk fills up: the janitor flags pressure and the recorder reports it.
    rig.disk
        .set_capacity(crate::testing::du(rig.manager.root()).unwrap() + 1000);
    assert!(rig.manager.run_janitor().pressure);
    wait("disk_full", || {
        rig.manager.state("ch1") == Some(ArchiveState::DiskFull)
    })
    .await;
    // The recorder looks at its archive once a second.
    wait("the disk full event", || rig.event_rx.len() >= 2).await;
    let kinds = rig.kinds();
    assert_eq!(
        kinds,
        [StreamEventKind::DvrRecording, StreamEventKind::DvrDiskFull],
        "{kinds:?}"
    );
    // Space is back: recording resumes and says so.
    rig.disk.set_capacity(u64::MAX / 2);
    assert!(!rig.manager.run_janitor().pressure);
    wait("recording again", || {
        rig.manager.state("ch1") == Some(ArchiveState::Recording)
    })
    .await;
    wait("the recording event", || !rig.event_rx.is_empty()).await;
    assert_eq!(rig.kinds(), [StreamEventKind::DvrRecording]);
    rig.stop().await;
    assert_eq!(rig.clock.now_ms(), T0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lagged_bus_is_a_gap_in_the_archive_not_backpressure() {
    let mut rig = Rig::new("rec-lag", true, |_| {});
    // A bus of 64 chunks that the recorder cannot keep up with while we flood it.
    rig.bus = StreamBusTx::new(64);
    rig.start(1);
    let mut synth = Synth::video(25, 25);
    rig.feed(&mut synth, 0.0, 3).await;
    wait("first segments", || {
        rig.manager
            .stats("ch1")
            .is_some_and(|s| s.segments_written >= 1)
    })
    .await;
    // Flood: far more chunks than the bus holds, with no yield in between.
    let data = synth.frames(25 * 20);
    for (i, c) in chunks(&data).into_iter().enumerate() {
        let at = rig.base + Duration::from_secs_f64(10.0 + i as f64 * 1e-4);
        rig.bus.send(TsChunk::new_unchecked(c, at));
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    rig.feed(&mut synth, 40.0, 4).await;
    wait("segments after the flood", || {
        rig.manager
            .stats("ch1")
            .is_some_and(|s| s.segments_written >= 4)
    })
    .await;
    rig.stop().await;
    let reader = rig.manager.reader("ch1").unwrap();
    let ranges = reader.ranges().unwrap();
    assert!(!ranges.is_empty());
    // Something was lost: either the archive has more than one range or a flagged segment.
    let all = reader.segments(T0 - 10_000, T0 + 120_000).unwrap();
    assert!(
        ranges.len() > 1 || all.iter().any(|m| m.discontinuity || m.gap_before),
        "{ranges:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn segments_wait_for_a_manager_that_is_not_ready_and_the_stream_carries_on() {
    let mut rig = Rig::new("rec-late", false, |_| {});
    rig.start(1);
    let mut synth = Synth::video(25, 25);
    rig.feed(&mut synth, 0.0, 3).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(rig.manager.stats("ch1").is_none(), "nothing opened yet");
    assert_eq!(*rig.status.borrow(), OutputStatus::Starting);
    rig.handle.set(Some(Arc::clone(&rig.manager)));
    rig.feed(&mut synth, 3.0, 4).await;
    wait("recording after the manager came up", || {
        rig.manager
            .stats("ch1")
            .is_some_and(|s| s.segments_written >= 2)
    })
    .await;
    assert_eq!(*rig.status.borrow(), OutputStatus::Running);
    rig.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stream_that_goes_off_air_pauses_the_archive_and_resumes() {
    let mut rig = Rig::new("rec-idle", true, |_| {});
    rig.start(1);
    let mut synth = Synth::video(25, 25);
    rig.feed(&mut synth, 0.0, 3).await;
    wait("recording", || {
        rig.manager
            .stats("ch1")
            .is_some_and(|s| s.segments_written >= 2)
    })
    .await;
    // No data for more than the idle limit: paused.
    wait("paused", || {
        rig.manager.state("ch1") == Some(ArchiveState::Paused)
    })
    .await;
    rig.feed(&mut synth, 60.0, 3).await;
    wait("recording again", || {
        rig.manager.state("ch1") == Some(ArchiveState::Recording)
            && rig.manager.stats("ch1").unwrap().segments_written >= 3
    })
    .await;
    rig.stop().await;
}
