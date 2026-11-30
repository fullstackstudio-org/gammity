//! The feeder folds jumps of the source timeline before ffmpeg's stdin: a looping file fed for
//! more than five passes gives a continuous timeline (fake worker) and keeps the real ffmpeg
//! delivering without a stall or a restart (skipped without ffmpeg).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::print_stderr)]

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use bytes::Bytes;
use gammity_config::{model::Config, parse_value};
use gammity_core::{BusTx, RecvError, RestartPolicy, TsChunk};
use gammity_transcode::testing::{self, FakeLauncher, FakeMode, TestSources};
use gammity_transcode::{
    FieldOrder, ManagerOptions, ProbeOptions, SourceCodec, Timing, TranscoderManager,
    TranscoderState,
};
use gammity_ts::{PesHeader, TsPacket};
use serde_json::json;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

/// 2.03 s of H.264 160x90 at 25 fps (PID 256, PCR) and AAC (PID 257).
fn fixture() -> Vec<u8> {
    std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/h264_aac_spts.ts"
    ))
    .unwrap()
}

const FIXTURE_SECONDS: f64 = 2.026_667;

/// Publishes the fixture `passes` times in chunks of 7 packets, spread over `pass_time` per
/// pass. Like the `file` input, the continuity counters count on across passes and the first
/// PCR of every pass after the first is flagged with `discontinuity_indicator`.
fn publish(bus: BusTx, passes: usize, pass_time: Duration, cancel: CancellationToken) {
    let chunks: Vec<Vec<u8>> = fixture().chunks(7 * 188).map(<[u8]>::to_vec).collect();
    let per_chunk = pass_time / u32::try_from(chunks.len()).unwrap();
    tokio::spawn(async move {
        let start = tokio::time::Instant::now();
        let mut n = 0u32;
        let mut next_cc = [0u8; 0x2000];
        for pass in 0..passes {
            let mut flagged = pass == 0;
            for chunk in &chunks {
                let mut c = chunk.clone();
                for p in c.as_chunks_mut::<188>().0.iter_mut() {
                    let view = TsPacket::from_slice(p).unwrap();
                    let pid = usize::from(view.pid());
                    if view.has_payload() {
                        gammity_ts::packet::set_cc(p, next_cc[pid]).unwrap();
                        next_cc[pid] = (next_cc[pid] + 1) & 0x0F;
                    }
                }
                if !flagged {
                    for p in c.as_chunks_mut::<188>().0.iter_mut() {
                        if TsPacket::from_slice(p).unwrap().pcr().is_some() {
                            gammity_ts::packet::set_discontinuity(p, true).unwrap();
                            flagged = true;
                            break;
                        }
                    }
                }
                n += 1;
                tokio::select! {
                    () = cancel.cancelled() => return,
                    () = tokio::time::sleep_until(start + per_chunk * n) => {}
                }
                bus.send(TsChunk::new(Bytes::from(c), Instant::now()).unwrap());
            }
        }
    });
}

/// DTS (else PTS) of every video PES (stream id 0xE0..0xEF) in `data`, in order.
fn video_dts(data: &[u8]) -> Vec<u64> {
    data.as_chunks::<188>()
        .0
        .iter()
        .filter_map(|p| {
            let p = TsPacket::from_slice(p)?;
            if !p.pusi() {
                return None;
            }
            let h = PesHeader::parse(p.payload()?).ok()?;
            (h.stream_id & 0xF0 == 0xE0).then_some(h.dts.or(h.pts)?)
        })
        .collect()
}

fn config() -> Config {
    parse_value(&json!({
        "version": 1,
        "streams": [{
            "id": "src",
            "inputs": [{ "id": "i", "type": "udp", "address": "239.255.1.1", "port": 5000 }],
            "outputs": [{ "id": "o", "type": "http_ts" }]
        }],
        "transcoders": [{
            "id": "t1",
            "source": "src",
            "renditions": [
                { "id": "hd", "video": { "codec": "h264", "width": 160, "height": 90, "bitrate_kbps": 300 } }
            ]
        }]
    }))
    .unwrap()
}

static DIRS: AtomicUsize = AtomicUsize::new(0);

fn data_dir() -> PathBuf {
    let n = DIRS.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("gmtl-{}-{n}", std::process::id()))
}

fn manager(
    sources: Arc<TestSources>,
    launcher: Option<FakeLauncher>,
    timing: Timing,
) -> TranscoderManager {
    let mut opts = ManagerOptions::new(sources, TaskTracker::new());
    if let Some(l) = launcher {
        opts.launcher = Arc::new(l);
        opts.capabilities = Some(Arc::new(testing::capabilities()));
    }
    opts.timing = timing;
    opts.gpu_poll = None;
    TranscoderManager::new(opts)
}

/// Reads the rendition until `stop`, ignoring lag; returns everything received.
async fn collect(
    mut lease: gammity_transcode::RenditionLease,
    stop: tokio::time::Instant,
) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        match tokio::time::timeout_at(stop, lease.recv()).await {
            Ok(Ok(chunk)) => out.extend_from_slice(chunk.data()),
            Ok(Err(RecvError::Lagged(_))) => {}
            Ok(Err(RecvError::Closed)) | Err(_) => return out,
        }
    }
}

fn assert_monotonic(dts: &[u64]) {
    for w in dts.windows(2) {
        let d = (w[1] + (1 << 33) - w[0]) % (1 << 33);
        assert!(d > 0 && d < 90_000, "DTS jumps from {} to {}", w[0], w[1]);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_looping_source_reaches_the_worker_on_a_continuous_timeline() {
    let sources = TestSources::new();
    let bus = sources.add("src", Some(testing::facts()));
    let mgr = manager(
        sources.clone(),
        Some(FakeLauncher::new(FakeMode::Echo)),
        Timing {
            tick: Duration::from_millis(40),
            ..Timing::default()
        },
    );
    let dir = data_dir();
    mgr.apply(&config(), &dir);
    let lease = mgr.subscribe("t1", "hd").unwrap();
    let cancel = CancellationToken::new();
    publish(bus, 10, Duration::from_millis(300), cancel.clone());
    let out = collect(lease, tokio::time::Instant::now() + Duration::from_secs(4)).await;
    cancel.cancel();

    let dts = video_dts(&out);
    assert!(dts.len() > 6 * 50, "{} video frames", dts.len());
    assert_monotonic(&dts);
    let status = mgr.status("t1").unwrap();
    assert!(
        status.stats.timeline_jumps >= 6,
        "{} jumps",
        status.stats.timeline_jumps
    );
    assert_eq!(status.restarts, 0);
    assert_eq!(status.stats.failures, 0);
    mgr.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_real_ffmpeg_keeps_delivering_through_the_loops() {
    if ProbeOptions::detect(None).ffmpeg.is_none() {
        eprintln!("skipped: no ffmpeg in PATH");
        return;
    }
    let sources = TestSources::new();
    let mut facts = testing::facts();
    facts.width = Some(160);
    facts.height = Some(90);
    facts.fps = Some(gammity_config::model::Fps { num: 25, den: 1 });
    facts.sar = Some((1, 1));
    facts.field_order = FieldOrder::Progressive;
    facts.video_codec = Some(SourceCodec::H264);
    let bus = sources.add("src", Some(facts));
    // A short watchdog: a stall on a loop shows up as a restart within the test.
    let mgr = manager(
        sources.clone(),
        None,
        Timing {
            output_watchdog: Duration::from_secs(4),
            backoff: RestartPolicy {
                initial: Duration::from_millis(200),
                max: Duration::from_secs(1),
                reset_after: Duration::from_secs(60),
            },
            tick: Duration::from_millis(100),
            ..Timing::default()
        },
    );
    let dir = data_dir();
    mgr.apply(&config(), &dir);
    let lease = mgr.subscribe("t1", "hd").unwrap();
    let cancel = CancellationToken::new();
    let pass_time = Duration::from_secs_f64(FIXTURE_SECONDS);
    // The source loops until the end of the test; ffmpeg starts only after the capabilities
    // are probed (seconds on a slow machine), so the measurement begins once it delivers.
    publish(bus, 1000, pass_time, cancel.clone());
    let deadline = tokio::time::Instant::now() + Duration::from_secs(90);
    while mgr.status("t1").unwrap().state != TranscoderState::Running {
        assert!(
            tokio::time::Instant::now() < deadline,
            "never running: {:#?}",
            mgr.status("t1")
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let before = mgr.status("t1").unwrap();
    let passes = 6;
    let stop = tokio::time::Instant::now() + pass_time * passes;
    let out = collect(lease, stop).await;
    let status = mgr.status("t1").unwrap();
    cancel.cancel();
    mgr.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);

    let dts = video_dts(&out);
    let jumps = status.stats.timeline_jumps - before.stats.timeline_jumps;
    eprintln!(
        "{} frames during {:.1} s of input; {jumps} jumps folded; restarts {}; state {:?}; log {:?}",
        dts.len(),
        FIXTURE_SECONDS * f64::from(passes),
        status.restarts,
        status.state,
        status.log.iter().map(|l| &l.text).collect::<Vec<_>>()
    );
    assert_eq!(status.state, TranscoderState::Running);
    assert_eq!(status.restarts, 0, "the worker was restarted");
    assert_eq!(status.stats.output_stalls, 0);
    assert_eq!(status.stats.failures, 0);
    assert!(jumps >= 5, "{jumps} jumps folded");
    // Six passes are 300 frames; ffmpeg lags by its buffers, but it must keep encoding through
    // every loop instead of stalling on the first one.
    assert!(dts.len() >= 225, "only {} frames delivered", dts.len());
    assert_monotonic(&dts);
}
