//! A worker whose ffmpeg takes seconds to initialise (as NVENC does when many workers bring up
//! CUDA at once) is not taken for a stalled one: the real ffmpeg behind a wrapper that sleeps
//! before it starts, so nothing reads its stdin for longer than the stall limit, comes up
//! without a kill or a restart. Skipped without ffmpeg.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::print_stderr)]

use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use gammity_config::parse_value;
use gammity_core::{BusTx, TsChunk};
use gammity_transcode::testing::{self, TestSources};
use gammity_transcode::{
    FieldOrder, ManagerOptions, ProbeOptions, SourceCodec, Timing, TranscoderManager,
    TranscoderState, probe,
};
use gammity_ts::TsPacket;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

/// How long the wrapper keeps ffmpeg from starting: twice the default stdin stall limit.
const INIT: Duration = Duration::from_secs(4);

/// Publishes the 2 s fixture in a loop, four times faster than real time (so ffmpeg's stdin
/// pipe is full long before the wrapper lets ffmpeg read), with the continuity counters
/// counting on across passes.
fn publish(bus: BusTx, cancel: CancellationToken) {
    let fixture = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/h264_aac_spts.ts"
    ))
    .unwrap();
    let chunks: Vec<Vec<u8>> = fixture.chunks(7 * 188).map(<[u8]>::to_vec).collect();
    let per_chunk = Duration::from_millis(500) / u32::try_from(chunks.len()).unwrap();
    tokio::spawn(async move {
        let start = tokio::time::Instant::now();
        let mut n = 0_u32;
        let mut next_cc = [0_u8; 0x2000];
        loop {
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

fn transcoder(id: &str) -> Value {
    json!({
        "id": id,
        "source": "src",
        "renditions": [
            { "id": "hd", "video": { "codec": "h264", "width": 160, "height": 90, "bitrate_kbps": 300 } }
        ]
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_slow_initialising_ffmpeg_is_not_killed_as_stalled() {
    let detected = ProbeOptions::detect(None);
    let Some(ffmpeg) = detected.ffmpeg.clone() else {
        eprintln!("skipped: no ffmpeg in PATH");
        return;
    };
    let dir = std::env::temp_dir().join(format!("gmts-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let wrapper = dir.join("slow-ffmpeg");
    std::fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\nsleep {}\nexec '{}' \"$@\"\n",
            INIT.as_secs(),
            ffmpeg.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
    // The real capabilities, but the workers run the wrapper.
    let mut caps = tokio::task::spawn_blocking(move || probe(&detected))
        .await
        .unwrap();
    caps.ffmpeg.path = Some(wrapper.display().to_string());

    let sources = TestSources::new();
    let mut facts = testing::facts();
    facts.width = Some(160);
    facts.height = Some(90);
    facts.fps = Some(gammity_config::model::Fps { num: 25, den: 1 });
    facts.sar = Some((1, 1));
    facts.field_order = FieldOrder::Progressive;
    facts.video_codec = Some(SourceCodec::H264);
    let bus = sources.add("src", Some(facts));
    let mut opts = ManagerOptions::new(sources.clone(), TaskTracker::new());
    opts.capabilities = Some(Arc::new(caps));
    opts.gpu_poll = None;
    // The default limits (stdin stall 2 s, software start grace 5 s).
    opts.timing = Timing {
        tick: Duration::from_millis(100),
        ..Timing::default()
    };
    let mgr = TranscoderManager::new(opts);
    // Three at once: a small herd.
    let ids = ["t1", "t2", "t3"];
    let config = parse_value(&json!({
        "version": 1,
        "streams": [{
            "id": "src",
            "inputs": [{ "id": "i", "type": "udp", "address": "239.255.1.1", "port": 5000 }],
            "outputs": [{ "id": "o", "type": "http_ts" }]
        }],
        "transcoders": ids.iter().map(|id| transcoder(id)).collect::<Vec<_>>()
    }))
    .unwrap();
    mgr.apply(&config, &dir);
    let cancel = CancellationToken::new();
    publish(bus, cancel.clone());
    let _leases: Vec<_> = ids
        .iter()
        .map(|id| mgr.subscribe(id, "hd").unwrap())
        .collect();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    while !ids
        .iter()
        .all(|id| mgr.status(id).unwrap().state == TranscoderState::Running)
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "not every worker running: {:#?}",
            ids.iter().map(|id| mgr.status(id)).collect::<Vec<_>>()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let statuses: Vec<_> = ids.iter().map(|id| mgr.status(id).unwrap()).collect();
    cancel.cancel();
    mgr.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);

    for s in statuses {
        eprintln!(
            "{}: running {} ms after its start; stalls {}; restarts {}",
            s.id,
            s.since_ms.saturating_sub(s.started_ms.unwrap_or(0)),
            s.stats.stdin_stalls,
            s.restarts
        );
        assert_eq!(s.stats.stdin_stalls, 0, "{} was killed as stalled", s.id);
        assert_eq!(s.stats.failures, 0, "{} failed: {:?}", s.id, s.log);
        assert_eq!(s.restarts, 0, "{} restarted", s.id);
    }
}
