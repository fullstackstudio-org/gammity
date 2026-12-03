//! Helpers for end-to-end tests of the outputs (also used by `gammity-api`): a feeder that
//! plays a fixture into a mock source in a loop, and an `ffprobe` runner.

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use bytes::Bytes;
use gammity_core::mock::MockSourceFactory;
use gammity_core::{
    Demand, InputSlotSpec, OutputSpec, PassthroughPipeline, StreamId, StreamMeta, StreamSettings,
    StreamSpec, TsChunk,
};
use gammity_ts::packet::TS_PACKET_SIZE;
use tokio::task::JoinHandle;

/// Path of a fixture in `tests/fixtures` at the workspace root.
pub fn fixture_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name)
}

/// Reads a fixture file.
///
/// # Panics
/// When the file cannot be read (a test setup error).
pub fn read_fixture(name: &str) -> Vec<u8> {
    std::fs::read(fixture_path(name)).unwrap_or_else(|e| panic!("fixture {name}: {e}"))
}

/// Feeds `data` (whole TS packets) into the mock source in chunks of 7 packets, over and
/// over, at roughly `kbps`. Waits for the source to run first. Abort the handle to stop.
///
/// The pacing follows an absolute schedule: a process that was descheduled catches up
/// afterwards with a burst of everything it missed. See [`spawn_steady_feeder`] for a feeder
/// that never exceeds `kbps`.
pub fn spawn_feeder(source: MockSourceFactory, data: Vec<u8>, kbps: u64) -> JoinHandle<()> {
    spawn_feeder_inner(source, data, kbps, true)
}

/// Like [`spawn_feeder`], but a feeder that fell behind (a starved test process, a loaded CI
/// machine) does not catch up: the time is lost and the rate never goes above `kbps`. Use it
/// where a burst would overrun the stream bus and make a healthy client look like a slow
/// consumer.
pub fn spawn_steady_feeder(source: MockSourceFactory, data: Vec<u8>, kbps: u64) -> JoinHandle<()> {
    spawn_feeder_inner(source, data, kbps, false)
}

fn spawn_feeder_inner(
    source: MockSourceFactory,
    data: Vec<u8>,
    kbps: u64,
    catch_up: bool,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        while !source.is_running() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let packets: Vec<Bytes> = data
            .as_chunks::<TS_PACKET_SIZE>()
            .0
            .chunks(7)
            .map(|c| Bytes::from(c.concat()))
            .collect();
        // Fed in bursts of 8 chunks to keep the timer rate low.
        let burst = 8usize;
        let per_burst = Duration::from_micros(burst as u64 * 7 * 188 * 8 * 1000 / kbps.max(1));
        let mut next = tokio::time::Instant::now();
        loop {
            for group in packets.chunks(burst) {
                for bytes in group {
                    source.feed(TsChunk::new_unchecked(bytes.clone(), Instant::now()));
                }
                next += per_burst;
                if !catch_up {
                    next = next.max(tokio::time::Instant::now());
                }
                tokio::time::sleep_until(next).await;
            }
        }
    })
}

/// True when `ffprobe` can be started.
pub fn ffprobe_available() -> bool {
    Command::new("ffprobe")
        .arg("-version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Runs `ffprobe` with `args` (a URL as the last one) and returns its stdout, or `None` when
/// it fails or does not finish within `timeout`. Blocking; call from `spawn_blocking`.
pub fn run_ffprobe(args: &[&str], timeout: Duration) -> Option<String> {
    let mut child = Command::new("ffprobe")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let mut out = String::new();
    std::io::Read::read_to_string(&mut child.stdout.take()?, &mut out).ok()?;
    Some(out)
}

/// Probes `url` with ffprobe and returns the sorted codec names found, one per stream
/// (`["aac", "h264"]` for the h264/aac fixture). `None` when ffprobe failed.
pub async fn probe_codecs(url: String, timeout: Duration) -> Option<Vec<String>> {
    let out = tokio::task::spawn_blocking(move || {
        run_ffprobe(
            &[
                "-v",
                "error",
                "-analyzeduration",
                "3000000",
                "-probesize",
                "1000000",
                "-show_entries",
                "stream=codec_name",
                "-of",
                "csv=p=0",
                &url,
            ],
            timeout,
        )
    })
    .await
    .ok()??;
    let mut codecs: Vec<String> = out
        .lines()
        // Streams with tags (a language) get a trailing empty csv field.
        .map(|l| l.trim().trim_end_matches(',').to_owned())
        .filter(|l| !l.is_empty())
        .collect();
    codecs.sort();
    // ffprobe lists the streams of the program as well as the top-level ones.
    codecs.dedup();
    Some(codecs)
}

/// A passthrough stream `id` fed by `source` with the given outputs and default settings.
pub fn stream_spec(id: &str, source: &MockSourceFactory, outputs: Vec<OutputSpec>) -> StreamSpec {
    StreamSpec {
        id: StreamId::new(id),
        meta: StreamMeta {
            name: id.to_owned(),
        },
        inputs: vec![InputSlotSpec::new("in", source.as_factory(), Demand::all())],
        backup: Default::default(),
        pipeline: std::sync::Arc::new(PassthroughPipeline),
        outputs,
        settings: StreamSettings::default(),
        align: None,
    }
}
