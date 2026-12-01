//! Tests of the preview output: the three modes with a counting fake decoder (so the number
//! of "ffmpeg starts" and their overlap can be asserted), `ffmpeg` detection, and the real
//! `ffmpeg` on the H.264, HEVC and MPEG-2 fixtures.

use std::sync::atomic::AtomicUsize;
use std::time::Duration;

use gammity_core::ffmpeg::find_in;
use gammity_core::mock::wait_until;
use gammity_core::stats::OutputStats;
use gammity_core::{StreamBusTx, TsChunk};
use gammity_segment::testing::{Synth, chunks};
use tokio::task::JoinHandle;

use super::*;

// ---- fake decoder and helpers -----------------------------------------------------------

/// A valid-looking JPEG of the requested width (3:2), unique per call.
fn tiny_jpeg(width: u32, serial: usize) -> Bytes {
    let height = width * 2 / 3;
    let mut v = vec![0xFF, 0xD8];
    // A comment makes every picture different (and so every ETag).
    v.extend_from_slice(&[0xFF, 0xFE, 0x00, 0x0A]);
    v.extend_from_slice(&(serial as u64).to_be_bytes());
    v.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x11, 0x08]);
    v.extend_from_slice(&(height as u16).to_be_bytes());
    v.extend_from_slice(&(width as u16).to_be_bytes());
    v.extend_from_slice(&[3, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1]);
    v.extend_from_slice(&[0xFF, 0xD9]);
    Bytes::from(v)
}

/// Counts decodes and how many run at the same time.
#[derive(Debug, Default)]
struct FakeDecoder {
    calls: AtomicUsize,
    running: AtomicUsize,
    peak: AtomicUsize,
    delay: Duration,
    fail: AtomicBool,
}

impl FakeDecoder {
    fn with_delay(delay: Duration) -> Arc<Self> {
        Arc::new(Self {
            delay,
            ..Self::default()
        })
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn peak(&self) -> usize {
        self.peak.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl PreviewDecoder for FakeDecoder {
    async fn decode(
        &self,
        fragment: &[Bytes],
        params: PreviewParams,
    ) -> Result<Bytes, PreviewError> {
        // The fragment is PAT/PMT plus video, as the grabber made it.
        assert_eq!(fragment.len(), 2);
        let serial = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        let now = self.running.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(now, Ordering::SeqCst);
        tokio::time::sleep(self.delay).await;
        self.running.fetch_sub(1, Ordering::SeqCst);
        if self.fail.load(Ordering::SeqCst) {
            return Err(PreviewError::Failed("fake failure".into()));
        }
        Ok(tiny_jpeg(params.width, serial))
    }
}

#[allow(clippy::needless_pass_by_value)]
fn cfg(v: serde_json::Value) -> PreviewOutput {
    let mut base = serde_json::json!({ "type": "preview", "id": "pv" });
    for (k, val) in v.as_object().into_iter().flatten() {
        base[k] = val.clone();
    }
    base.as_object_mut().unwrap().remove("type");
    serde_json::from_value(base).unwrap()
}

struct Running {
    bus: StreamBusTx,
    registry: PreviewRegistry,
    cancel: CancellationToken,
    task: JoinHandle<Result<(), OutputError>>,
    status: watch::Receiver<OutputStatus>,
    path: String,
}

impl Running {
    async fn start(stream: &str, output: serde_json::Value, registry: &PreviewRegistry) -> Self {
        let factory = PreviewFactory::new(stream, &cfg(output), registry.clone()).unwrap();
        let bus = StreamBusTx::new(1 << 16);
        let cancel = CancellationToken::new();
        let (status_tx, status) = watch::channel(OutputStatus::Idle);
        let ctx = OutputCtx {
            stream_id: StreamId::new(stream),
            output_id: OutputId::new("pv"),
            bus: bus.subscribe(),
            status: status_tx,
            cancel: cancel.clone(),
            stats: Arc::new(OutputStats::default()),
            gate: gammity_core::gate::SendGate::open(),
        };
        let task = tokio::spawn(factory.create().unwrap().run(ctx));
        let path = factory.path().to_owned();
        assert!(
            wait_until(Duration::from_secs(5), || registry.lookup(&path).is_some()).await,
            "endpoint {path} did not register"
        );
        Self {
            bus,
            registry: registry.clone(),
            cancel,
            task,
            status,
            path,
        }
    }

    fn endpoint(&self) -> Arc<PreviewEndpoint> {
        self.registry.lookup(&self.path).unwrap()
    }

    /// Sends `frames` frames of a synthetic stream (keyframe every 25).
    async fn send_frames(&self, frames: usize) {
        let mut synth = Synth::video(25, 25);
        self.send(&synth.frames(frames)).await;
    }

    async fn send(&self, data: &[u8]) {
        for (i, c) in chunks(data).into_iter().enumerate() {
            self.bus.send(TsChunk::new_unchecked(c, Instant::now()));
            if i % 64 == 63 {
                tokio::task::yield_now().await;
            }
        }
        // Let the task read what was sent.
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    async fn stop(self) {
        self.cancel.cancel();
        self.task.await.unwrap().unwrap();
    }
}

fn fake_registry(decoder: &Arc<FakeDecoder>, concurrency: u32) -> PreviewRegistry {
    PreviewRegistry::with_runtime(PreviewRuntime::with_decoder(
        Arc::clone(decoder) as Arc<dyn PreviewDecoder>,
        concurrency,
    ))
}

fn image_of(reply: &PreviewReply) -> (&Arc<PreviewImage>, bool) {
    match reply {
        PreviewReply::Image { image, stale } => (image, *stale),
        other => panic!("expected a picture, got {other:?}"),
    }
}

// ---- small pieces -----------------------------------------------------------------------

#[test]
fn jpeg_markers_and_dimensions() {
    let j = tiny_jpeg(480, 7);
    assert!(is_jpeg(&j));
    assert_eq!(jpeg_dimensions(&j), Some((480, 320)));
    // Not a JPEG, a cut-off one, and one without a frame header.
    assert!(!is_jpeg(b"GIF89a"));
    assert!(!is_jpeg(&j[..j.len() - 2]));
    assert_eq!(jpeg_dimensions(b"nope"), None);
    assert_eq!(jpeg_dimensions(&[0xFF, 0xD8, 0xFF, 0xD9]), None);
    // A DHT marker (0xC4) is not a frame header.
    let mut v = vec![0xFF, 0xD8, 0xFF, 0xC4, 0x00, 0x04, 0, 0];
    v.extend_from_slice(&j[2 + 12..]);
    assert_eq!(jpeg_dimensions(&v).map(|d| d.0), Some(480));
}

#[test]
fn etag_matching() {
    let image = PreviewImage::new(tiny_jpeg(100, 1));
    assert!(image.matches(&image.etag));
    assert!(image.matches(&format!("W/{}", image.etag)));
    assert!(image.matches("\"other\", *"));
    assert!(image.matches(&format!("\"x\", {}", image.etag)));
    assert!(!image.matches("\"other\""));
    assert!(!image.matches(""));
}

#[test]
fn path_defaults_and_validation() {
    let reg = PreviewRegistry::default();
    let f = PreviewFactory::new("tv1", &cfg(serde_json::json!({})), reg.clone()).unwrap();
    assert_eq!(f.path(), "/preview/tv1.jpg");
    let f = PreviewFactory::new(
        "tv1",
        &cfg(serde_json::json!({"path": "/pic/{id}"})),
        reg.clone(),
    )
    .unwrap();
    assert_eq!(f.path(), "/pic/tv1");
    for bad in ["pic", "/a?b", "/", "/api", "/api/x", "/a//b"] {
        assert!(
            PreviewFactory::new("tv1", &cfg(serde_json::json!({"path": bad})), reg.clone())
                .is_err(),
            "{bad}"
        );
    }
}

#[test]
fn ffmpeg_detection_and_live_reconfiguration() {
    use std::os::unix::fs::PermissionsExt;
    let dir = std::env::temp_dir().join(format!("gammity-preview-detect-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let script = dir.join("fake-ffmpeg");
    std::fs::write(&script, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let not_executable = dir.join("plain");
    std::fs::write(&not_executable, "x").unwrap();

    assert_eq!(
        detect_ffmpeg(Some(script.to_str().unwrap())),
        Some(script.clone())
    );
    assert_eq!(detect_ffmpeg(Some(not_executable.to_str().unwrap())), None);
    assert_eq!(detect_ffmpeg(Some("/nonexistent/ffmpeg")), None);
    // A bare name is looked up in PATH, an empty setting means the default.
    assert_eq!(
        find_in("fake-ffmpeg", dir.as_os_str()),
        Some(script.clone())
    );
    assert_eq!(find_in("nothing", dir.as_os_str()), None);

    let rt = PreviewRuntime::empty();
    let mut watcher = rt.watch();
    assert!(!rt.available());
    rt.configure(Some(script.to_str().unwrap()), 3);
    assert!(rt.available());
    assert_eq!(rt.ffmpeg_path(), Some(script.clone()));
    assert_eq!(rt.concurrency(), 3);
    assert!(*watcher.borrow_and_update());
    // The same settings again change nothing; a path that does not exist makes it unavailable.
    rt.configure(Some(script.to_str().unwrap()), 3);
    rt.configure(Some("/nonexistent/ffmpeg"), 3);
    assert!(!rt.available());
    assert_eq!(rt.ffmpeg_path(), None);
    assert!(watcher.has_changed().unwrap());
    assert!(!*watcher.borrow_and_update());
    // A new concurrency alone keeps the detection result.
    rt.configure(Some("/nonexistent/ffmpeg"), 5);
    assert_eq!(rt.concurrency(), 5);
    assert!(!rt.available());
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn ffmpeg_installed_after_start_is_found_again() {
    use std::os::unix::fs::PermissionsExt;
    let dir = std::env::temp_dir().join(format!("gammity-preview-late-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let late = dir.join("late-ffmpeg");
    let late_path = late.to_str().unwrap();
    let _ = std::fs::remove_file(&late);

    // The configured path does not exist yet: unavailable, and redetecting finds nothing.
    let rt = PreviewRuntime::empty();
    let mut watcher = rt.watch();
    rt.configure(Some(late_path), 2);
    assert!(!rt.available());
    assert!(!rt.redetect());
    assert!(!*watcher.borrow_and_update());

    // A loop that looks every 20 ms while nothing is found.
    let cancel = CancellationToken::new();
    let task = tokio::spawn({
        let rt = rt.clone();
        let cancel = cancel.clone();
        async move {
            rt.redetect_while_missing(Duration::from_millis(20), cancel)
                .await;
        }
    });
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert!(!rt.available());

    // ffmpeg is installed: the loop finds it without a restart or a settings change.
    std::fs::write(&late, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&late, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(wait_until(Duration::from_secs(5), || rt.available()).await);
    assert_eq!(rt.ffmpeg_path(), Some(late.clone()));
    assert_eq!(rt.concurrency(), 2);
    assert!(*watcher.borrow_and_update());
    cancel.cancel();
    task.await.unwrap();

    // A runtime with a decoder is not touched by redetect; one that was removed again can be
    // refreshed by hand (the refresh endpoint).
    assert!(rt.redetect());
    rt.configure(Some("/nonexistent/ffmpeg"), 2);
    assert!(!rt.available());
    rt.configure(Some(late_path), 2);
    assert!(rt.available());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn ffmpeg_on_path_is_found_by_the_default_setting() {
    use std::os::unix::fs::PermissionsExt;
    // The default setting (no path) looks `ffmpeg` up in PATH; this checks the lookup with a
    // PATH-style list instead of changing the process environment.
    let dir = std::env::temp_dir().join(format!("gammity-preview-path-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    assert_eq!(find_in("ffmpeg", dir.as_os_str()), None);
    let script = dir.join("ffmpeg");
    std::fs::write(&script, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(find_in("ffmpeg", dir.as_os_str()), Some(script));
    let _ = std::fs::remove_dir_all(&dir);
}

// ---- modes ------------------------------------------------------------------------------

#[tokio::test]
async fn disabled_answers_disabled_and_buffers_nothing() {
    let decoder = FakeDecoder::with_delay(Duration::ZERO);
    let reg = fake_registry(&decoder, 2);
    let out = Running::start("s1", serde_json::json!({ "mode": "disabled" }), &reg).await;
    out.send_frames(80).await;
    let ep = out.endpoint();
    assert!(matches!(ep.fetch().await, PreviewReply::Disabled));
    assert_eq!(ep.state(), PreviewState::Disabled);
    assert_eq!(ep.buffered_bytes(), 0, "no keyframe buffer");
    assert_eq!(decoder.calls(), 0);
    assert_eq!(*out.status.borrow(), OutputStatus::Running);
    out.stop().await;
    assert!(reg.lookup("/preview/s1.jpg").is_none(), "unregistered");
}

#[tokio::test]
async fn without_ffmpeg_the_output_is_unavailable_and_everything_else_runs() {
    let reg = PreviewRegistry::with_runtime(PreviewRuntime::empty());
    for mode in ["enabled", "on_demand"] {
        let out = Running::start("s1", serde_json::json!({ "mode": mode }), &reg).await;
        assert!(
            wait_until(Duration::from_secs(2), || matches!(
                *out.status.borrow(),
                OutputStatus::Unavailable { .. }
            ))
            .await
        );
        out.send_frames(80).await;
        let ep = out.endpoint();
        assert!(
            matches!(ep.fetch().await, PreviewReply::Unavailable),
            "{mode}"
        );
        assert_eq!(ep.state(), PreviewState::Unavailable);
        assert_eq!(
            ep.buffered_bytes(),
            0,
            "nothing is buffered without a decoder"
        );
        out.stop().await;
    }
}

#[tokio::test]
async fn an_output_follows_ffmpeg_appearing_and_disappearing() {
    use std::os::unix::fs::PermissionsExt;
    let dir = std::env::temp_dir().join(format!("gammity-preview-follow-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let script = dir.join("ffmpeg");
    std::fs::write(&script, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

    let runtime = PreviewRuntime::empty();
    let reg = PreviewRegistry::with_runtime(runtime.clone());
    let out = Running::start("s1", serde_json::json!({ "mode": "on_demand" }), &reg).await;
    assert!(
        wait_until(Duration::from_secs(2), || matches!(
            *out.status.borrow(),
            OutputStatus::Unavailable { .. }
        ))
        .await
    );
    runtime.configure(Some(script.to_str().unwrap()), 2);
    assert!(
        wait_until(Duration::from_secs(2), || *out.status.borrow()
            == OutputStatus::Running)
        .await
    );
    out.send_frames(40).await;
    assert!(out.endpoint().buffered_bytes() > 0, "buffering started");
    runtime.configure(Some("/nonexistent/ffmpeg"), 2);
    assert!(
        wait_until(Duration::from_secs(2), || matches!(
            *out.status.borrow(),
            OutputStatus::Unavailable { .. }
        ))
        .await
    );
    assert_eq!(out.endpoint().buffered_bytes(), 0, "buffer dropped again");
    out.stop().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn enabled_requests_only_read_the_cache() {
    let decoder = FakeDecoder::with_delay(Duration::from_millis(5));
    let reg = fake_registry(&decoder, 2);
    let mut events = reg.subscribe();
    // A long interval: the second picture comes long after this test is done.
    let out = Running::start(
        "s1",
        serde_json::json!({ "mode": "enabled", "interval_s": 60, "width": 200 }),
        &reg,
    )
    .await;
    let ep = out.endpoint();
    out.send_frames(40).await;

    // Before the first picture: 200 requests, none of them decodes.
    for _ in 0..200 {
        assert!(matches!(ep.fetch().await, PreviewReply::Pending));
    }
    assert_eq!(decoder.calls(), 0);
    assert_eq!(ep.state(), PreviewState::Waiting);

    // The staggered first picture arrives within a few seconds.
    let event = tokio::time::timeout(Duration::from_secs(15), events.recv())
        .await
        .expect("a picture within 15 s")
        .unwrap();
    assert_eq!(event.stream.as_str(), "s1");
    assert_eq!(decoder.calls(), 1);

    // 100 requests per second for a second: every one is served from the cache.
    let started = Instant::now();
    let mut served = 0;
    while started.elapsed() < Duration::from_secs(1) {
        for _ in 0..100 {
            let reply = ep.fetch().await;
            let (image, stale) = image_of(&reply);
            assert!(!stale);
            assert_eq!(image.etag, event.etag);
            assert_eq!(jpeg_dimensions(&image.bytes).map(|d| d.0), Some(200));
            served += 1;
        }
        tokio::time::sleep(Duration::from_millis(900)).await;
    }
    assert!(served >= 100);
    assert_eq!(decoder.calls(), 1, "requests never start the decoder");
    assert_eq!(ep.state(), PreviewState::Ready);
    out.stop().await;
}

#[tokio::test]
async fn enabled_makes_a_picture_every_interval() {
    let decoder = FakeDecoder::with_delay(Duration::ZERO);
    let reg = fake_registry(&decoder, 2);
    let mut events = reg.subscribe();
    let out = Running::start(
        "s1",
        serde_json::json!({ "mode": "enabled", "interval_s": 1 }),
        &reg,
    )
    .await;
    out.send_frames(40).await;
    let first = tokio::time::timeout(Duration::from_secs(5), events.recv())
        .await
        .unwrap()
        .unwrap();
    let second = tokio::time::timeout(Duration::from_secs(5), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert_ne!(first.etag, second.etag);
    assert!(second.time_ms >= first.time_ms + 900);
    out.stop().await;
}

#[tokio::test]
async fn on_demand_one_decode_for_many_requests_and_none_within_the_cache_time() {
    let decoder = FakeDecoder::with_delay(Duration::from_millis(300));
    let reg = fake_registry(&decoder, 2);
    let mut events = reg.subscribe();
    let out = Running::start(
        "s1",
        serde_json::json!({ "mode": "on_demand", "cache_s": 1, "width": 240 }),
        &reg,
    )
    .await;
    let ep = out.endpoint();
    out.send_frames(40).await;
    assert_eq!(decoder.calls(), 0, "nothing happens in the background");

    let mut requests = Vec::new();
    for _ in 0..20 {
        let ep = Arc::clone(&ep);
        requests.push(tokio::spawn(async move { ep.fetch().await }));
    }
    let mut etags = Vec::new();
    for r in requests {
        let reply = r.await.unwrap();
        let (image, stale) = image_of(&reply);
        assert!(!stale);
        assert_eq!(jpeg_dimensions(&image.bytes).map(|d| d.0), Some(240));
        etags.push(image.etag.clone());
    }
    etags.dedup();
    assert_eq!(etags.len(), 1, "all requests got the same picture");
    assert_eq!(decoder.calls(), 1, "exactly one decode");
    assert_eq!(events.try_recv().unwrap().etag, etags[0]);

    // Within `cache_s` no new decode.
    for _ in 0..50 {
        let reply = ep.fetch().await;
        assert!(!image_of(&reply).1);
    }
    assert_eq!(decoder.calls(), 1);

    // After it, the next request makes a new picture.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let reply = ep.fetch().await;
    assert_ne!(image_of(&reply).0.etag, etags[0]);
    assert_eq!(decoder.calls(), 2);
    out.stop().await;
}

#[tokio::test]
async fn on_demand_failures_are_shared_and_an_old_picture_is_served_stale() {
    let decoder = FakeDecoder::with_delay(Duration::from_millis(50));
    let reg = fake_registry(&decoder, 2);
    let out = Running::start(
        "s1",
        serde_json::json!({ "mode": "on_demand", "cache_s": 1 }),
        &reg,
    )
    .await;
    let ep = out.endpoint();
    out.send_frames(40).await;
    let first = ep.fetch().await;
    let first_etag = image_of(&first).0.etag.clone();

    decoder.fail.store(true, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let mut burst = Vec::new();
    for _ in 0..10 {
        let ep = Arc::clone(&ep);
        burst.push(tokio::spawn(async move { ep.fetch().await }));
    }
    for r in burst {
        let reply = r.await.unwrap();
        let (image, stale) = image_of(&reply);
        assert!(stale, "the old picture, marked stale");
        assert_eq!(image.etag, first_etag);
    }
    assert_eq!(decoder.calls(), 2, "one failed attempt shared by all");
    // A failure is not retried at once by every new request either.
    for _ in 0..10 {
        let reply = ep.fetch().await;
        assert!(image_of(&reply).1);
    }
    assert_eq!(decoder.calls(), 2);
    out.stop().await;

    // Without any picture the failure itself is the answer.
    let decoder = FakeDecoder::with_delay(Duration::ZERO);
    decoder.fail.store(true, Ordering::SeqCst);
    let reg = fake_registry(&decoder, 2);
    let out = Running::start("s2", serde_json::json!({ "mode": "on_demand" }), &reg).await;
    out.send_frames(40).await;
    let ep = out.endpoint();
    assert!(matches!(ep.fetch().await, PreviewReply::Failed(m) if m.contains("fake failure")));
    assert!(matches!(ep.state(), PreviewState::Error(_)));
    out.stop().await;
}

#[tokio::test]
async fn on_demand_without_a_keyframe_times_out_in_the_generation_not_the_request() {
    let decoder = FakeDecoder::with_delay(Duration::ZERO);
    let reg = fake_registry(&decoder, 2);
    let out = Running::start("s1", serde_json::json!({ "mode": "on_demand" }), &reg).await;
    let ep = out.endpoint();
    // No data at all: the generation gives up after FRAGMENT_WAIT and reports it.
    let reply = ep.fetch().await;
    assert!(
        matches!(&reply, PreviewReply::Failed(m) if m.contains("keyframe")),
        "{reply:?}"
    );
    assert_eq!(decoder.calls(), 0);
    out.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fifty_streams_never_exceed_the_concurrency_limit() {
    let decoder = FakeDecoder::with_delay(Duration::from_millis(40));
    let reg = fake_registry(&decoder, 2);
    let mut outputs = Vec::new();
    for i in 0..50 {
        let out = Running::start(
            &format!("s{i}"),
            serde_json::json!({ "mode": "enabled", "interval_s": 1 }),
            &reg,
        )
        .await;
        out.send_frames(40).await;
        outputs.push(out);
    }
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert!(decoder.calls() >= 50, "{} decodes", decoder.calls());
    assert_eq!(
        decoder.peak(),
        2,
        "contention happened and stayed within the limit"
    );
    for out in outputs {
        out.stop().await;
    }
}

// ---- the real ffmpeg --------------------------------------------------------------------

/// Whether the tests that need `ffmpeg` can run; `E2E_REQUIRE` (`all` or `ffmpeg`) makes a
/// missing `ffmpeg` a failure, like in the e2e tests.
fn ffmpeg_present() -> bool {
    if detect_ffmpeg(None).is_some() {
        return true;
    }
    let required = std::env::var("E2E_REQUIRE").unwrap_or_default();
    assert!(
        !required
            .split(',')
            .map(str::trim)
            .any(|r| r == "all" || r == "ffmpeg"),
        "required tool \"ffmpeg\" is not available (E2E_REQUIRE={required})"
    );
    eprintln!("SKIPPED: ffmpeg is not available on this machine");
    false
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn real_ffmpeg_makes_jpegs_of_h264_hevc_and_mpeg2() {
    if !ffmpeg_present() {
        return;
    }
    let reg = PreviewRegistry::with_runtime(PreviewRuntime::default());
    assert!(reg.runtime().available());
    for (fixture, width) in [
        ("h264_aac_spts.ts", 160u32),
        ("hevc_ac3_spts.ts", 200),
        ("mpeg2_mp2_spts.ts", 320),
        ("h264_aac_spts.ts", 481),
    ] {
        let out = Running::start(
            "s1",
            serde_json::json!({ "mode": "on_demand", "width": width, "quality": 3 }),
            &reg,
        )
        .await;
        out.send(&crate::testing::read_fixture(fixture)).await;
        let ep = out.endpoint();
        let reply = ep.fetch().await;
        let (image, stale) = image_of(&reply);
        assert!(!stale, "{fixture}");
        assert!(is_jpeg(&image.bytes), "{fixture}: SOI/EOI");
        let (w, h) = jpeg_dimensions(&image.bytes).unwrap_or_else(|| panic!("{fixture}: size"));
        assert_eq!(w, width, "{fixture}");
        assert!(h > 0 && h < w, "{fixture}: {w}x{h}");
        out.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn real_ffmpeg_reports_garbage_as_a_failure_and_a_missing_binary_as_a_spawn_error() {
    if !ffmpeg_present() {
        return;
    }
    let decoder = FfmpegDecoder::new(detect_ffmpeg(None).unwrap());
    let params = PreviewParams {
        width: 100,
        quality: 5,
    };
    let err = decoder
        .decode(&[Bytes::from(vec![0u8; 188 * 20])], params)
        .await
        .unwrap_err();
    assert!(matches!(err, PreviewError::Failed(_)), "{err:?}");
    let missing = FfmpegDecoder::new(PathBuf::from("/nonexistent/ffmpeg"));
    // Through `nice` the failure is an exit status, without it a spawn error.
    let err = missing.decode(&[Bytes::new()], params).await.unwrap_err();
    assert!(
        matches!(err, PreviewError::Spawn(_) | PreviewError::Failed(_)),
        "{err:?}"
    );
}

// ---- source: link -----------------------------------------------------------------------

/// A relay that answers from a script and counts its calls.
#[derive(Debug)]
struct ScriptedRelay {
    answers: Mutex<Vec<RelayAnswer>>,
    calls: AtomicUsize,
}

impl ScriptedRelay {
    fn new(answers: Vec<RelayAnswer>) -> Arc<Self> {
        Arc::new(Self {
            answers: Mutex::new(answers),
            calls: AtomicUsize::new(0),
        })
    }
}

#[async_trait]
impl PreviewRelay for ScriptedRelay {
    async fn fetch(&self, stream: &StreamId) -> RelayAnswer {
        assert_eq!(stream.as_str(), "relayed");
        self.calls.fetch_add(1, Ordering::SeqCst);
        let mut answers = self.answers.lock().unwrap();
        if answers.len() > 1 {
            answers.remove(0)
        } else {
            answers[0].clone()
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_relayed_preview_asks_the_relay_and_never_needs_ffmpeg() {
    // No decoder at all: a decoded preview would be unavailable.
    let registry = PreviewRegistry::with_runtime(PreviewRuntime::empty());
    assert!(!registry.runtime().available());
    let first = Arc::new(PreviewImage::from_jpeg(tiny_jpeg(100, 1)));
    let second = Arc::new(PreviewImage::from_jpeg(tiny_jpeg(100, 2)));
    let relay = ScriptedRelay::new(vec![
        RelayAnswer::Image {
            image: Arc::clone(&first),
            stale: false,
        },
        RelayAnswer::Image {
            image: Arc::clone(&first),
            stale: true,
        },
        RelayAnswer::Image {
            image: Arc::clone(&second),
            stale: false,
        },
        RelayAnswer::Unavailable("the upstream is down".into()),
        RelayAnswer::Disabled,
    ]);
    // Not set yet: a clear failure, not a hang.
    let out = Running::start(
        "relayed",
        serde_json::json!({ "source": "link", "mode": "disabled" }),
        &registry,
    )
    .await;
    let endpoint = out.endpoint();
    assert!(matches!(
        endpoint.fetch().await,
        PreviewReply::Unreachable(_)
    ));
    registry.set_relay(Arc::clone(&relay) as Arc<dyn PreviewRelay>);

    assert_eq!(*out.status.borrow(), OutputStatus::Running);
    assert_eq!(endpoint.state(), PreviewState::Waiting);
    // Whatever `mode` says, a request asks the relay; nothing is buffered.
    let mut events = registry.subscribe();
    let reply = endpoint.fetch().await;
    assert!(Arc::ptr_eq(image_of(&reply).0, &first) && !image_of(&reply).1);
    assert_eq!(endpoint.state(), PreviewState::Ready);
    assert_eq!(events.recv().await.unwrap().etag, first.etag);
    // The same picture again (stale) is no new picture: no event.
    let reply = endpoint.fetch().await;
    assert!(image_of(&reply).1);
    assert!(events.try_recv().is_err());
    // A new picture is announced like a decoded one.
    let reply = endpoint.fetch().await;
    assert!(Arc::ptr_eq(image_of(&reply).0, &second));
    assert_eq!(events.recv().await.unwrap().etag, second.etag);
    assert_eq!(endpoint.latest().unwrap().etag, second.etag);
    // The relay cannot get one: the failure is reported; then the upstream says there is
    // none.
    assert!(matches!(
        endpoint.fetch().await,
        PreviewReply::Unreachable(why) if why.contains("down")
    ));
    assert!(matches!(endpoint.fetch().await, PreviewReply::Disabled));
    assert_eq!(endpoint.state(), PreviewState::Disabled);
    assert!(endpoint.latest().is_none());
    assert_eq!(relay.calls.load(Ordering::SeqCst), 5);
    assert_eq!(endpoint.buffered_bytes(), 0, "no stream data is kept");
    out.stop().await;
}
