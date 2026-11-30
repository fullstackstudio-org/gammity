//! Load benchmark: many archives recording in real time.
//!
//! ```sh
//! GAMMITY_DVR_BENCH_DIR=/data/bench GAMMITY_DVR_BENCH_SECS=90 \
//!   cargo test -p gammity-dvr --release -- --ignored bench_archives --nocapture
//! ```
//!
//! Environment: `GAMMITY_DVR_BENCH_DIR` (default: the temp dir), `GAMMITY_DVR_BENCH_SECS`
//! (default 60), `GAMMITY_DVR_BENCH_ARCHIVES` (200), `GAMMITY_DVR_BENCH_MBIT` (8 Mbit/s per
//! archive), `GAMMITY_DVR_BENCH_THREADS` (2 I/O threads), `GAMMITY_DVR_BENCH_SEGMENT_S` (6).
//! The data directory is removed afterwards.

use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;

use crate::manager::{DvrConfig, DvrManager, PushOutcome};
use crate::retention::RetentionConfig;
use crate::testing::{TempDir, du, pattern};
use crate::{Clock, SegmentData, SystemClock};

fn env<T: std::str::FromStr>(name: &str, default: T) -> T {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

/// CPU time (user + system) of this process in seconds, from `/proc/self/stat` (Linux).
fn cpu_secs() -> Option<f64> {
    let s = std::fs::read_to_string("/proc/self/stat").ok()?;
    let rest = s.rsplit_once(')')?.1;
    let f: Vec<&str> = rest.split_whitespace().collect();
    // Fields after the command: state is index 0, utime 11, stime 12 (clock ticks, 100 Hz).
    let utime: f64 = f.get(11)?.parse().ok()?;
    let stime: f64 = f.get(12)?.parse().ok()?;
    Some((utime + stime) / 100.0)
}

#[test]
#[ignore = "load benchmark, run in release on Linux"]
fn bench_archives() {
    let secs: u64 = env("GAMMITY_DVR_BENCH_SECS", 60);
    let archives: usize = env("GAMMITY_DVR_BENCH_ARCHIVES", 200);
    let mbit: f64 = env("GAMMITY_DVR_BENCH_MBIT", 8.0);
    let threads: usize = env("GAMMITY_DVR_BENCH_THREADS", 2);
    let seg_s: u64 = env("GAMMITY_DVR_BENCH_SEGMENT_S", 6);
    let tmp = match std::env::var("GAMMITY_DVR_BENCH_DIR") {
        Ok(d) => TempDir::at(d.into()),
        Err(_) => TempDir::new("bench"),
    };

    // One segment's worth of data, shared by all archives (zero-copy parts of 7 TS packets,
    // like the cutter hands out).
    let seg_len = ((mbit * 1e6 / 8.0) * seg_s as f64) as usize / 188 * 188;
    let data = Bytes::from(pattern(seg_len, 7));
    let parts: Vec<Bytes> = (0..seg_len)
        .step_by(1316)
        .map(|o| data.slice(o..(o + 1316).min(seg_len)))
        .collect();
    let mut template = SegmentData::new(parts, seg_s * 90_000);
    template.keyframe = true;

    let mut cfg = DvrConfig::new(tmp.path().join("dvr"));
    cfg.io_threads = threads;
    let m = Arc::new(DvrManager::new(cfg).expect("manager"));
    let handles: Vec<_> = (0..archives)
        .map(|i| {
            m.open_archive(&format!("s{i:03}"), RetentionConfig::default())
                .expect("open")
        })
        .collect();

    let clock = SystemClock;
    let period = Duration::from_secs(seg_s);
    let stagger = period / archives as u32;
    let start = Instant::now();
    let cpu0 = cpu_secs();
    let mut pushed = 0u64;
    let mut dropped_at_push = 0u64;
    let mut max_queue = 0usize;
    let mut next_sample = Duration::from_secs(1);
    let mut k = 0u64;
    let end = Duration::from_secs(secs);
    loop {
        let due = period * (k / archives as u64) as u32 + stagger * (k % archives as u64) as u32;
        if due >= end {
            break;
        }
        let el = start.elapsed();
        if due > el {
            std::thread::sleep(due - el);
        }
        let h = &handles[(k % archives as u64) as usize];
        match h.push(template.clone(), clock.now_ms()) {
            PushOutcome::Queued => {}
            PushOutcome::Dropped => dropped_at_push += 1,
            PushOutcome::Ignored => panic!("ignored"),
        }
        pushed += 1;
        k += 1;
        if start.elapsed() >= next_sample {
            next_sample += Duration::from_secs(1);
            max_queue = max_queue.max(
                m.all_stats()
                    .iter()
                    .map(|s| s.queue_depth)
                    .max()
                    .unwrap_or(0),
            );
        }
    }
    let produce = start.elapsed();
    for h in &handles {
        h.flush().expect("flush");
    }
    let elapsed = start.elapsed();
    let cpu1 = cpu_secs();
    let stats = m.all_stats();
    let written: u64 = stats.iter().map(|s| s.segments_written).sum();
    let dropped: u64 = stats.iter().map(|s| s.dropped_segments).sum();
    let errors = stats.iter().filter(|s| s.last_error.is_some()).count();
    drop(handles);
    m.shutdown();
    let on_disk = du(tmp.path()).expect("du");
    let bytes = written * seg_len as u64;
    println!(
        "DVR bench: {archives} archives x {mbit} Mbit/s, {seg_s} s segments, {threads} I/O threads"
    );
    println!(
        "  produced {pushed} segments in {:.1} s, drained after {:.1} s",
        produce.as_secs_f64(),
        elapsed.as_secs_f64()
    );
    println!(
        "  written {written}, dropped {dropped} (at push {dropped_at_push}), archives with errors {errors}"
    );
    println!("  peak queue depth (1 s samples) {max_queue}");
    println!(
        "  data {:.2} GB, {:.1} MB/s; on disk {:.2} GB",
        bytes as f64 / 1e9,
        bytes as f64 / 1e6 / elapsed.as_secs_f64(),
        on_disk as f64 / 1e9
    );
    match (cpu0, cpu1) {
        (Some(a), Some(b)) => println!(
            "  CPU {:.1} s = {:.0}% of one core (process total, includes the producer)",
            b - a,
            (b - a) / elapsed.as_secs_f64() * 100.0
        ),
        _ => println!("  CPU n/a (no /proc)"),
    }
    assert_eq!(written + dropped, pushed);
}

#[test]
#[ignore = "micro benchmark of the per-byte costs of the write path"]
fn bench_write_path_costs() {
    use sha2::{Digest, Sha256};
    let data = pattern(64 << 20, 3);
    let t = Instant::now();
    let mut h = Sha256::new();
    for _ in 0..4 {
        h.update(&data);
    }
    let _ = h.finalize();
    let sha = 256.0 / t.elapsed().as_secs_f64();
    let t = Instant::now();
    let mut crc = 0u32;
    for _ in 0..4 {
        crc ^= crc32fast::hash(&data);
    }
    let crc_mbs = 256.0 / t.elapsed().as_secs_f64();
    let t = Instant::now();
    let mut scratch: Vec<u8> = Vec::with_capacity(1 << 20);
    let mut n = 0usize;
    for _ in 0..4 {
        for c in data.chunks(1316) {
            if scratch.len() + c.len() > 1 << 20 {
                n += scratch.len();
                scratch.clear();
            }
            scratch.extend_from_slice(c);
        }
    }
    let copy = 256.0 / t.elapsed().as_secs_f64();
    println!(
        "SHA-256 {sha:.0} MiB/s, CRC-32 {crc_mbs:.0} MiB/s, coalescing copy {copy:.0} MiB/s ({crc} {n})"
    );
}
