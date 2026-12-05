//! State machine tests of the transcoder manager with the fake worker (no ffmpeg needed).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::needless_pass_by_value
)]

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use gammity_config::{model::Config, parse_value};
use gammity_core::{BusTx, RecvError, RestartPolicy, StreamEventKind, StreamEvents};
use gammity_transcode::testing::{self, FakeLauncher, FakeMode, TestSources};
use gammity_transcode::{GpuManager, ManagerOptions, Timing, TranscoderManager, TranscoderState};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

fn timing() -> Timing {
    Timing {
        linger: Duration::from_millis(300),
        accept_timeout: Duration::from_millis(700),
        stdin_stall: Duration::from_millis(400),
        output_watchdog: Duration::from_millis(900),
        source_idle: Duration::from_millis(900),
        backoff: RestartPolicy {
            initial: Duration::from_millis(100),
            max: Duration::from_millis(400),
            reset_after: Duration::from_secs(30),
        },
        retry_failed: Duration::from_millis(600),
        stop_grace: Duration::from_millis(300),
        slow_after: Duration::from_millis(600),
        slow_speed: 0.95,
        tick: Duration::from_millis(40),
        start_grace_software: Duration::from_millis(600),
        start_spacing: Duration::from_millis(10),
    }
}

fn transcoder(id: &str, bitrate: u32) -> Value {
    json!({
        "id": id,
        "source": "src",
        "renditions": [
            { "id": "hd", "video": { "codec": "h264", "height": 720, "bitrate_kbps": bitrate } },
            { "id": "sd", "video": { "codec": "h264", "height": 360, "bitrate_kbps": 800 } }
        ]
    })
}

fn config(transcoders: &[Value], max_processes: u32) -> Config {
    parse_value(&json!({
        "version": 1,
        "settings": { "transcoding": { "max_processes": max_processes } },
        "streams": [{
            "id": "src",
            "inputs": [{ "id": "i", "type": "udp", "address": "239.255.1.1", "port": 5000 }],
            "outputs": [{ "id": "o", "type": "http_ts" }]
        }],
        "transcoders": transcoders
    }))
    .unwrap()
}

static RIGS: AtomicUsize = AtomicUsize::new(0);

struct Rig {
    mgr: TranscoderManager,
    launcher: FakeLauncher,
    sources: Arc<TestSources>,
    bus: BusTx,
    pump: CancellationToken,
    events: tokio::sync::broadcast::Receiver<gammity_core::StreamEvent>,
    data_dir: PathBuf,
}

impl Rig {
    fn new(mode: FakeMode, timing: Timing) -> Self {
        Self::with_caps(mode, timing, testing::capabilities())
    }

    fn with_caps(mode: FakeMode, timing: Timing, caps: gammity_transcode::Capabilities) -> Self {
        Self::with_opts(mode, timing, caps, None)
    }

    fn with_opts(
        mode: FakeMode,
        timing: Timing,
        caps: gammity_transcode::Capabilities,
        gpus: Option<GpuManager>,
    ) -> Self {
        Self::build(mode, timing, Some(caps), gpus)
    }

    /// `caps: None` makes the workers probe the ffmpeg of the config for real.
    fn build(
        mode: FakeMode,
        timing: Timing,
        caps: Option<gammity_transcode::Capabilities>,
        gpus: Option<GpuManager>,
    ) -> Self {
        let launcher = FakeLauncher::new(mode);
        let sources = TestSources::new();
        let bus = sources.add("src", Some(testing::facts()));
        let events = StreamEvents::new();
        let rx = events.subscribe();
        let mut opts = ManagerOptions::new(sources.clone(), TaskTracker::new());
        opts.launcher = Arc::new(launcher.clone());
        opts.events = Some(events);
        opts.timing = timing;
        opts.capabilities = caps.map(Arc::new);
        opts.gpus = gpus;
        opts.gpu_poll = None;
        let mgr = TranscoderManager::new(opts);
        let n = RIGS.fetch_add(1, Ordering::Relaxed);
        let data_dir = std::env::temp_dir().join(format!("gmt-{}-{n}", std::process::id()));
        let pump = CancellationToken::new();
        testing::pump(bus.clone(), Duration::from_millis(5), pump.clone());
        Self {
            mgr,
            launcher,
            sources,
            bus,
            pump,
            events: rx,
            data_dir,
        }
    }

    fn apply(&self, config: &Config) {
        self.mgr.apply(config, &self.data_dir);
    }

    fn state(&self, id: &str) -> TranscoderState {
        self.mgr.status(id).unwrap().state
    }

    async fn until(&self, what: &str, mut f: impl FnMut(&Self) -> bool) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        while !f(self) {
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for {what}: {:#?}",
                self.mgr.list()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    fn kinds(&mut self) -> Vec<StreamEventKind> {
        let mut out = Vec::new();
        while let Ok(e) = self.events.try_recv() {
            out.push(e.kind);
        }
        out
    }

    async fn finish(self) {
        self.pump.cancel();
        self.mgr.shutdown().await;
        self.until_live_zero().await;
        let _ = std::fs::remove_dir_all(&self.data_dir);
    }

    async fn until_live_zero(&self) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while self.launcher.live() > 0 {
            assert!(tokio::time::Instant::now() < deadline, "fake workers left");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn demand_starts_the_worker_and_the_linger_stops_it() {
    let rig = Rig::new(FakeMode::Echo, timing());
    rig.apply(&config(&[transcoder("t1", 3000)], 8));
    rig.until("idle", |r| r.state("t1") == TranscoderState::Idle)
        .await;
    assert!(rig.launcher.launches().is_empty(), "no demand, no worker");

    let mut lease = rig.mgr.subscribe("t1", "sd").unwrap();
    rig.until("running", |r| r.state("t1") == TranscoderState::Running)
        .await;
    // The echo worker copies the source to every rendition.
    let chunk = tokio::time::timeout(Duration::from_secs(5), lease.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(chunk.data()[0], 0x47);
    let launch = rig.launcher.launches().pop().unwrap();
    assert_eq!(launch.outputs.len(), 2);
    assert!(launch.args.iter().any(|a| a == "pipe:0"));
    for p in &launch.outputs {
        assert!(p.as_os_str().len() <= gammity_transcode::command::MAX_SOCKET_PATH);
    }
    let status = rig.mgr.status("t1").unwrap();
    assert_eq!(status.renditions[1].subscribers, 1);
    assert!(status.pid.is_some());
    assert!(status.stats.input_chunks > 0);

    drop(lease);
    rig.until("idle after the linger", |r| {
        r.state("t1") == TranscoderState::Idle && r.launcher.live() == 0
    })
    .await;
    // The socket directory of the run is gone.
    for p in &launch.outputs {
        assert!(!p.parent().unwrap().exists(), "{}", p.display());
    }
    assert_eq!(rig.mgr.processes(), 0);
    rig.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_crash_restarts_after_a_backoff_and_a_kill_recovers() {
    let mut rig = Rig::new(FakeMode::Echo, timing());
    rig.launcher.push(FakeMode::Exit(1));
    rig.apply(&config(&[transcoder("t1", 3000)], 8));
    let _lease = rig.mgr.subscribe("t1", "hd").unwrap();
    rig.until("running after the crash", |r| {
        r.state("t1") == TranscoderState::Running
    })
    .await;
    let status = rig.mgr.status("t1").unwrap();
    assert_eq!(status.stats.failures, 1);
    assert_eq!(status.restarts, 1);
    assert!(status.log.iter().any(|l| l.text.contains("fake: exiting")));

    // `kill -9` of the running worker.
    rig.kinds();
    rig.launcher.kill_all();
    rig.until("a second failure", |r| {
        r.mgr.status("t1").unwrap().stats.failures == 2
    })
    .await;
    rig.until("running again", |r| {
        r.state("t1") == TranscoderState::Running
    })
    .await;
    let kinds = rig.kinds();
    assert!(
        kinds.contains(&StreamEventKind::TranscoderDown),
        "{kinds:?}"
    );
    assert!(kinds.contains(&StreamEventKind::TranscoderUp), "{kinds:?}");
    assert_eq!(rig.launcher.live(), 1);
    rig.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hanging_worker_is_restarted_by_the_output_watchdog() {
    let rig = Rig::new(FakeMode::Hang, timing());
    rig.apply(&config(&[transcoder("t1", 3000)], 8));
    let _lease = rig.mgr.subscribe("t1", "hd").unwrap();
    // The stall is counted when it is detected, the failure once the worker is stopped.
    rig.until("an output stall and the failure", |r| {
        let stats = r.mgr.status("t1").unwrap().stats;
        stats.output_stalls >= 1 && stats.failures >= 1
    })
    .await;
    rig.launcher.set_default(FakeMode::Echo);
    rig.until("running", |r| r.state("t1") == TranscoderState::Running)
        .await;
    rig.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_worker_that_stops_reading_its_input_is_killed() {
    let rig = Rig::new(FakeMode::Slow, timing());
    rig.apply(&config(&[transcoder("t1", 3000)], 8));
    let _lease = rig.mgr.subscribe("t1", "hd").unwrap();
    rig.until("a stdin stall", |r| {
        r.mgr.status("t1").unwrap().stats.stdin_stalls >= 1
    })
    .await;
    // The source bus was never held up: the feeder dropped what ffmpeg could not take.
    assert_eq!(rig.bus.stats().lagged_chunks.get(), 0);
    rig.until("backoff or a new start", |r| {
        matches!(
            r.state("t1"),
            TranscoderState::Backoff | TranscoderState::Starting
        )
    })
    .await;
    rig.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_missing_binary_makes_the_transcoder_unavailable() {
    let rig = Rig::new(FakeMode::Echo, timing());
    rig.launcher.set_missing(true);
    rig.apply(&config(&[transcoder("t1", 3000)], 8));
    let _lease = rig.mgr.subscribe("t1", "hd").unwrap();
    rig.until("unavailable", |r| {
        r.state("t1") == TranscoderState::Unavailable
    })
    .await;
    assert!(
        rig.mgr
            .status("t1")
            .unwrap()
            .reason
            .unwrap()
            .contains("not found")
    );
    rig.launcher.set_missing(false);
    // Retried after `retry_failed`.
    rig.until("running", |r| r.state("t1") == TranscoderState::Running)
        .await;
    rig.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ffmpeg_installed_later_wakes_the_transcoders_that_waited_for_it() {
    use std::os::unix::fs::PermissionsExt;
    let rig = Rig::build(FakeMode::Echo, timing(), None, None);
    let ffmpeg = std::env::temp_dir().join(format!("gmt-late-ffmpeg-{}", std::process::id()));
    let _ = std::fs::remove_file(&ffmpeg);
    let mut cfg = serde_json::to_value(config(&[transcoder("t1", 3000)], 8)).unwrap();
    cfg["settings"]["ffmpeg_path"] = json!(ffmpeg.to_str().unwrap());
    rig.apply(&parse_value(&cfg).unwrap());
    let _lease = rig.mgr.subscribe("t1", "hd").unwrap();
    rig.until("unavailable", |r| {
        r.state("t1") == TranscoderState::Unavailable
    })
    .await;
    assert!(
        rig.mgr
            .status("t1")
            .unwrap()
            .reason
            .unwrap()
            .contains("ffmpeg was not found")
    );
    // Nothing to find yet.
    assert!(!rig.mgr.redetect_ffmpeg());

    // ffmpeg is installed at the configured path: re-detection wakes the worker, which probes
    // the new binary (it knows nothing about encoders, so the transcoder fails differently).
    std::fs::write(&ffmpeg, "#!/bin/sh\necho 'ffmpeg version 7.0 fake'\n").unwrap();
    std::fs::set_permissions(&ffmpeg, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(rig.mgr.redetect_ffmpeg());
    rig.until("no longer waiting for ffmpeg", |r| {
        r.mgr
            .status("t1")
            .unwrap()
            .reason
            .is_none_or(|reason| !reason.contains("ffmpeg was not found"))
    })
    .await;
    // Once found, nothing changes again.
    assert!(!rig.mgr.redetect_ffmpeg());
    let _ = std::fs::remove_file(&ffmpeg);
    rig.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_device_error_is_a_permanent_failure_retried_later() {
    let rig = Rig::new(FakeMode::DeviceError, timing());
    rig.apply(&config(&[transcoder("t1", 3000)], 8));
    let _lease = rig.mgr.subscribe("t1", "hd").unwrap();
    rig.until("failed", |r| r.state("t1") == TranscoderState::Failed)
        .await;
    let status = rig.mgr.status("t1").unwrap();
    assert!(status.reason.unwrap().contains("libcuda"));
    assert!(status.retry_at_ms.is_some());
    let before = rig.launcher.launches().len();
    rig.launcher.set_default(FakeMode::Echo);
    // A restart request does not wait for the retry time.
    assert!(rig.mgr.restart("t1"));
    rig.until("running", |r| r.state("t1") == TranscoderState::Running)
        .await;
    assert!(rig.launcher.launches().len() > before);
    assert!(!rig.mgr.restart("nope"));
    rig.finish().await;
}

/// The fake capabilities plus an NVIDIA card whose probe tests passed (no decode tests: the
/// source codec of the test source is not known anyway).
fn nvidia_caps() -> gammity_transcode::Capabilities {
    use gammity_transcode::probe::{CodecEntry, CodecKind, EncodeTest, EncoderFamily, GpuDevice};
    let mut caps = testing::capabilities();
    for name in ["h264_nvenc", "hevc_nvenc"] {
        caps.encoders.push(CodecEntry {
            name: name.into(),
            kind: CodecKind::Video,
            description: String::new(),
        });
        caps.tests.push(EncodeTest {
            device: "nvidia:0".into(),
            family: EncoderFamily::Nvenc,
            codec: name[..4].into(),
            encoder: name.into(),
            ok: true,
            error: None,
            took_ms: 1,
        });
    }
    caps.filters
        .extend(["scale_cuda", "bwdif_cuda", "pad_cuda", "hwupload"].map(String::from));
    caps.devices.push(GpuDevice {
        id: "nvidia:0".into(),
        vendor: gammity_transcode::GpuVendor::Nvidia,
        name: Some("NVIDIA T4".into()),
        index: Some(0),
        render_node: None,
        memory_mb: Some(15360),
        driver: None,
        source: "nvidia-smi".into(),
        note: None,
    });
    caps
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_explicit_gpu_family_without_a_device_fails_with_the_reason() {
    let rig = Rig::new(FakeMode::Echo, timing());
    let mut t = transcoder("t1", 3000);
    t["hw"] = json!("vaapi");
    rig.apply(&config(&[t], 8));
    let _lease = rig.mgr.subscribe("t1", "hd").unwrap();
    rig.until("failed", |r| r.state("t1") == TranscoderState::Failed)
        .await;
    let status = rig.mgr.status("t1").unwrap();
    let reason = status.reason.unwrap();
    assert!(reason.contains("hw \"vaapi\" cannot run"), "{reason}");
    assert!(
        rig.launcher.launches().is_empty(),
        "no worker without a device"
    );
    rig.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_gpu_transcoder_runs_the_hardware_command_and_reports_the_pipeline() {
    let rig = Rig::with_caps(FakeMode::Echo, timing(), nvidia_caps());
    let mut t = transcoder("t1", 3000);
    t["hw"] = json!("nvenc");
    t["device"] = json!("0");
    rig.apply(&config(&[t], 8));
    let _lease = rig.mgr.subscribe("t1", "hd").unwrap();
    rig.until("running", |r| r.state("t1") == TranscoderState::Running)
        .await;
    let launch = rig.launcher.launches().pop().unwrap();
    assert!(
        launch.args.iter().any(|a| a == "h264_nvenc"),
        "{:?}",
        launch.args
    );
    assert!(launch.args.iter().any(|a| a == "cuda=hw:0"));
    let status = rig.mgr.status("t1").unwrap();
    assert_eq!(status.hw.as_deref(), Some("nvenc"));
    assert_eq!(status.device.as_deref(), Some("nvidia:0"));
    // The test source's codec is not known: decoded in software, uploaded once.
    assert_eq!(status.decoder.as_deref(), Some("software"));
    assert_eq!(status.sw_hops.len(), 1, "{:?}", status.sw_hops);
    assert!(status.sw_hops[0].starts_with("decode"));
    assert!(
        status
            .notes
            .iter()
            .any(|n| n.contains("decoded in software")),
        "{:?}",
        status.notes
    );
    assert_eq!(status.renditions[0].encoder.as_deref(), Some("h264_nvenc"));
    rig.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hw_auto_without_a_gpu_runs_on_the_cpu() {
    let rig = Rig::new(FakeMode::Echo, timing());
    rig.apply(&config(&[transcoder("t1", 3000)], 8));
    let _lease = rig.mgr.subscribe("t1", "hd").unwrap();
    rig.until("running", |r| r.state("t1") == TranscoderState::Running)
        .await;
    let status = rig.mgr.status("t1").unwrap();
    assert_eq!(status.hw.as_deref(), Some("none"));
    assert_eq!(status.decoder.as_deref(), Some("software"));
    assert!(status.sw_hops.is_empty());
    assert_eq!(status.renditions[0].encoder.as_deref(), Some("libx264"));
    rig.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn workers_beyond_max_processes_are_queued() {
    let rig = Rig::new(FakeMode::Echo, timing());
    rig.apply(&config(
        &[transcoder("t1", 3000), transcoder("t2", 3000)],
        1,
    ));
    let first = rig.mgr.subscribe("t1", "hd").unwrap();
    rig.until("t1 running", |r| r.state("t1") == TranscoderState::Running)
        .await;
    let _second = rig.mgr.subscribe("t2", "hd").unwrap();
    rig.until("t2 queued", |r| r.state("t2") == TranscoderState::Queued)
        .await;
    assert_eq!(rig.mgr.processes(), 1);
    drop(first);
    rig.until("t2 running", |r| r.state("t2") == TranscoderState::Running)
        .await;
    assert_eq!(rig.state("t1"), TranscoderState::Idle);
    assert_eq!(rig.mgr.processes(), 1);
    rig.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_config_change_restarts_the_worker_and_the_rendition_bus_stays() {
    let rig = Rig::new(FakeMode::Echo, timing());
    rig.apply(&config(&[transcoder("t1", 3000)], 8));
    let mut lease = rig.mgr.subscribe("t1", "hd").unwrap();
    rig.until("running", |r| r.state("t1") == TranscoderState::Running)
        .await;
    assert_eq!(rig.launcher.launches().len(), 1);
    rig.apply(&config(&[transcoder("t1", 2500)], 8));
    rig.until("a second launch", |r| r.launcher.launches().len() == 2)
        .await;
    let launches = rig.launcher.launches();
    assert!(launches[1].args.iter().any(|a| a.contains("2500")));
    assert!(!launches[1].args.iter().any(|a| a.contains("3000")));
    // The same lease keeps receiving.
    rig.until("running", |r| r.state("t1") == TranscoderState::Running)
        .await;
    let next = tokio::time::timeout(Duration::from_secs(5), lease.recv()).await;
    assert!(
        matches!(next, Ok(Ok(_) | Err(RecvError::Lagged(_)))),
        "{next:?}"
    );
    // An unchanged config does not restart anything.
    rig.apply(&config(&[transcoder("t1", 2500)], 8));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(rig.launcher.launches().len(), 2);

    // Removing the transcoder closes the lease.
    rig.apply(&config(&[], 8));
    let end = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match lease.recv().await {
                Err(RecvError::Closed) => break,
                _ => continue,
            }
        }
    })
    .await;
    assert!(end.is_ok(), "the lease saw the removal");
    assert!(rig.mgr.status("t1").is_none());
    rig.until_live_zero().await;
    rig.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_source_going_off_air_stops_the_worker_until_it_is_back() {
    let rig = Rig::new(FakeMode::Echo, timing());
    rig.apply(&config(&[transcoder("t1", 3000)], 8));
    let _lease = rig.mgr.subscribe("t1", "hd").unwrap();
    rig.until("running", |r| r.state("t1") == TranscoderState::Running)
        .await;
    // Off air: no data and no facts.
    rig.pump.cancel();
    rig.sources.set_facts("src", None);
    rig.until("waiting for the source", |r| {
        let s = r.mgr.status("t1").unwrap();
        s.state == TranscoderState::Starting
            && s.reason
                .as_deref()
                .unwrap_or("")
                .contains("waiting for the source")
            && r.launcher.live() == 0
    })
    .await;
    assert!(rig.sources.awake_calls("src") > 0);
    let launches = rig.launcher.launches().len();
    // Back on air.
    rig.sources.set_facts("src", Some(testing::facts()));
    let pump = CancellationToken::new();
    testing::pump(rig.bus.clone(), Duration::from_millis(5), pump.clone());
    rig.until("running again", |r| {
        r.state("t1") == TranscoderState::Running
    })
    .await;
    assert_eq!(rig.launcher.launches().len(), launches + 1);
    pump.cancel();
    rig.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn changed_source_tracks_rebuild_the_command() {
    let rig = Rig::new(FakeMode::Echo, timing());
    rig.apply(&config(&[transcoder("t1", 3000)], 8));
    let _lease = rig.mgr.subscribe("t1", "hd").unwrap();
    rig.until("running", |r| r.state("t1") == TranscoderState::Running)
        .await;
    let mut facts = testing::facts();
    if let Some(t) = facts.tracks.as_mut() {
        t.audio.push(gammity_transcode::SourceAudio {
            pid: 300,
            language: Some("deu".into()),
            channels: Some(2),
        });
    }
    rig.sources.set_facts("src", Some(facts));
    rig.until("a second launch", |r| r.launcher.launches().len() == 2)
        .await;
    let args = &rig.launcher.launches()[1].args;
    assert!(args.iter().any(|a| a == "0:i:300"), "{args:?}");
    rig.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_slow_worker_raises_transcoder_slow() {
    let mut rig = Rig::new(FakeMode::EchoAtSpeed(50), timing());
    rig.apply(&config(&[transcoder("t1", 3000)], 8));
    let _lease = rig.mgr.subscribe("t1", "hd").unwrap();
    rig.until("running", |r| r.state("t1") == TranscoderState::Running)
        .await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if rig.kinds().contains(&StreamEventKind::TranscoderSlow) {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "no transcoder_slow");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let progress = rig.mgr.status("t1").unwrap().progress.unwrap();
    assert_eq!(progress.speed, Some(0.5));
    rig.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_worker_that_ignores_sigterm_is_killed() {
    let rig = Rig::new(FakeMode::Stubborn, timing());
    rig.apply(&config(&[transcoder("t1", 3000)], 8));
    let lease = rig.mgr.subscribe("t1", "hd").unwrap();
    rig.until("running", |r| r.state("t1") == TranscoderState::Running)
        .await;
    drop(lease);
    rig.until("stopped", |r| {
        r.state("t1") == TranscoderState::Idle && r.launcher.live() == 0
    })
    .await;
    rig.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rendition_that_is_never_connected_fails_the_run() {
    let rig = Rig::new(FakeMode::NoConnect, timing());
    rig.apply(&config(&[transcoder("t1", 3000)], 8));
    let _lease = rig.mgr.subscribe("t1", "hd").unwrap();
    rig.until("a failure", |r| {
        r.mgr.status("t1").unwrap().stats.failures >= 1
    })
    .await;
    let reason = rig.mgr.status("t1").unwrap().reason.unwrap_or_default();
    assert!(reason.contains("did not connect"), "{reason}");
    rig.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_disabled_transcoder_never_starts() {
    let rig = Rig::new(FakeMode::Echo, timing());
    let mut t = transcoder("t1", 3000);
    t["enabled"] = json!(false);
    rig.apply(&config(&[t], 8));
    let _lease = rig.mgr.subscribe("t1", "hd").unwrap();
    rig.until("disabled", |r| r.state("t1") == TranscoderState::Disabled)
        .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(rig.launcher.launches().is_empty());
    assert!(rig.mgr.subscribe("t1", "nope").is_err());
    assert!(rig.mgr.subscribe("nope", "hd").is_err());
    rig.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hundred_cycles_leave_no_worker_and_no_socket() {
    let mut t = timing();
    t.linger = Duration::from_millis(10);
    let rig = Rig::new(FakeMode::Echo, t);
    rig.apply(&config(&[transcoder("t1", 3000)], 8));
    for i in 0..100 {
        let lease = rig.mgr.subscribe("t1", "hd").unwrap();
        rig.until("running", |r| r.state("t1") == TranscoderState::Running)
            .await;
        drop(lease);
        rig.until("idle", |r| {
            r.state("t1") == TranscoderState::Idle && r.launcher.live() == 0
        })
        .await;
        assert_eq!(rig.mgr.processes(), 0, "cycle {i}");
    }
    assert_eq!(rig.launcher.launches().len(), 100);
    // Nothing is left in the runtime directory.
    let base = gammity_transcode::socket_base(&rig.data_dir);
    let left: Vec<_> = std::fs::read_dir(&base).unwrap().collect();
    assert!(left.is_empty(), "{left:?}");
    rig.finish().await;
    assert!(!base.exists());
}

/// A source lookup that panics on its first lookup.
#[derive(Debug)]
struct Panicky {
    inner: Arc<TestSources>,
    calls: AtomicUsize,
}

impl gammity_transcode::SourceLookup for Panicky {
    fn lookup(&self, id: &str) -> Option<gammity_transcode::SourceView> {
        assert!(
            self.calls.fetch_add(1, Ordering::SeqCst) > 0,
            "first lookup panics"
        );
        self.inner.lookup(id)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_panic_in_a_supervisor_is_contained() {
    let launcher = FakeLauncher::new(FakeMode::Echo);
    let sources = TestSources::new();
    let bus = sources.add("src", Some(testing::facts()));
    let pump = CancellationToken::new();
    testing::pump(bus, Duration::from_millis(5), pump.clone());
    let panicky = Arc::new(Panicky {
        inner: sources,
        calls: AtomicUsize::new(0),
    });
    let mut opts = ManagerOptions::new(panicky, TaskTracker::new());
    opts.launcher = Arc::new(launcher.clone());
    opts.timing = timing();
    opts.capabilities = Some(Arc::new(testing::capabilities()));
    let mgr = TranscoderManager::new(opts);
    let dir = std::env::temp_dir().join(format!("gmt-panic-{}", std::process::id()));
    mgr.apply(&config(&[transcoder("t1", 3000)], 8), &dir);
    let _lease = mgr.subscribe("t1", "hd").unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    while mgr.status("t1").unwrap().state != TranscoderState::Running {
        assert!(tokio::time::Instant::now() < deadline, "{:#?}", mgr.list());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(mgr.status("t1").unwrap().stats.panics, 1);
    pump.cancel();
    mgr.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}

// ---- GPU manager (task 13.6) ----

fn config_gpus(transcoders: &[Value], gpus: Value) -> Config {
    parse_value(&json!({
        "version": 1,
        "settings": { "transcoding": { "max_processes": 8, "gpus": gpus } },
        "streams": [{
            "id": "src",
            "inputs": [{ "id": "i", "type": "udp", "address": "239.255.1.1", "port": 5000 }],
            "outputs": [{ "id": "o", "type": "http_ts" }]
        }],
        "transcoders": transcoders
    }))
    .unwrap()
}

fn gpu_rig(mode: FakeMode, gpus: u32) -> Rig {
    Rig::with_opts(
        mode,
        timing(),
        testing::nvidia_capabilities(gpus, 16_000),
        Some(GpuManager::with_degrade_for(Duration::from_secs(60))),
    )
}

fn gpu_sessions(rig: &Rig, id: &str) -> u32 {
    rig.mgr
        .gpus()
        .snapshot()
        .iter()
        .find(|g| g.id == id)
        .map_or(0, |g| g.sessions)
}

const OOM: &str = "[AVHWDeviceContext @ 0x55] cu->cuMemAlloc(&data, size) failed -> \
                   CUDA_ERROR_OUT_OF_MEMORY: out of memory";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_device_error_mid_run_degrades_the_gpu_and_restarts_on_another() {
    let mut rig = gpu_rig(FakeMode::Echo, 2);
    rig.launcher.push(FakeMode::EchoThenFail {
        after_ms: 500,
        line: OOM,
    });
    rig.apply(&config_gpus(&[transcoder("t1", 3000)], json!([])));
    let _lease = rig.mgr.subscribe("t1", "hd").unwrap();
    rig.until("running on nvidia:0", |r| {
        let s = r.mgr.status("t1").unwrap();
        s.state == TranscoderState::Running && s.device.as_deref() == Some("nvidia:0")
    })
    .await;
    assert_eq!(gpu_sessions(&rig, "nvidia:0"), 2);
    rig.until("running on nvidia:1", |r| {
        let s = r.mgr.status("t1").unwrap();
        s.state == TranscoderState::Running && s.device.as_deref() == Some("nvidia:1")
    })
    .await;
    let launches = rig.launcher.launches();
    assert!(launches[0].args.iter().any(|a| a == "cuda=hw:0"));
    assert!(
        launches
            .last()
            .unwrap()
            .args
            .iter()
            .any(|a| a == "cuda=hw:1")
    );
    let gpus = rig.mgr.gpus();
    assert!(gpus.is_degraded("nvidia:0"));
    let snap = gpus.snapshot();
    assert!(
        snap[0]
            .degraded_reason
            .as_deref()
            .unwrap()
            .contains("out of memory")
    );
    assert_eq!(snap[0].faults, 1);
    // The sessions moved with the worker.
    assert_eq!((snap[0].sessions, snap[1].sessions), (0, 2));
    assert_eq!(rig.mgr.status("t1").unwrap().stats.failures, 1);
    let kinds = rig.kinds();
    assert!(kinds.contains(&StreamEventKind::GpuDegraded), "{kinds:?}");
    assert!(
        kinds.contains(&StreamEventKind::TranscoderDown),
        "{kinds:?}"
    );
    rig.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_device_error_on_the_only_gpu_restarts_on_the_cpu() {
    let mut rig = gpu_rig(FakeMode::Echo, 1);
    // Fails at once, before it delivers: still a device error, not a permanent failure.
    rig.launcher.push(FakeMode::EchoThenFail {
        after_ms: 0,
        line: "[h264_nvenc @ 0x1] OpenEncodeSessionEx failed: out of memory (10): (no details)",
    });
    rig.apply(&config_gpus(&[transcoder("t1", 3000)], json!([])));
    let _lease = rig.mgr.subscribe("t1", "hd").unwrap();
    rig.until("running on the CPU", |r| {
        let s = r.mgr.status("t1").unwrap();
        s.state == TranscoderState::Running && s.hw.as_deref() == Some("none")
    })
    .await;
    let status = rig.mgr.status("t1").unwrap();
    assert!(
        status.notes.iter().any(|n| n.contains("degraded")),
        "{:?}",
        status.notes
    );
    assert_eq!(status.renditions[0].encoder.as_deref(), Some("libx264"));
    assert_eq!(gpu_sessions(&rig, "nvidia:0"), 0);
    assert!(rig.kinds().contains(&StreamEventKind::GpuDegraded));
    rig.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_device_error_of_a_cpu_worker_marks_no_gpu() {
    // The CPU pipeline (no GPU in the capabilities) keeps the permanent failure of task 13.4.
    let rig = Rig::new(FakeMode::DeviceError, timing());
    rig.apply(&config(&[transcoder("t1", 3000)], 8));
    let _lease = rig.mgr.subscribe("t1", "hd").unwrap();
    rig.until("failed", |r| r.state("t1") == TranscoderState::Failed)
        .await;
    assert!(rig.mgr.gpus().snapshot().is_empty());
    rig.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gpu_sessions_are_held_while_the_worker_runs_and_released_after_it_exits() {
    let rig = gpu_rig(FakeMode::Echo, 1);
    rig.apply(&config_gpus(
        &[transcoder("t1", 3000)],
        json!([{ "device": "0", "max_sessions": 5 }]),
    ));
    let lease = rig.mgr.subscribe("t1", "hd").unwrap();
    rig.until("running", |r| r.state("t1") == TranscoderState::Running)
        .await;
    let g = &rig.mgr.gpus().snapshot()[0];
    assert_eq!((g.sessions, g.max_sessions), (2, 5));
    assert!(g.max_sessions_configured);
    assert_eq!(g.transcoders, ["t1"]);
    drop(lease);
    rig.until("idle and released", |r| {
        r.state("t1") == TranscoderState::Idle && gpu_sessions(r, "nvidia:0") == 0
    })
    .await;
    assert_eq!(rig.mgr.gpus().snapshot()[0].memory_reserved_mb, 0);
    rig.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_full_gpu_moves_renditions_to_the_cpu() {
    let rig = gpu_rig(FakeMode::Echo, 1);
    rig.apply(&config_gpus(
        &[transcoder("t1", 3000)],
        json!([{ "device": "0", "max_sessions": 1 }]),
    ));
    let _lease = rig.mgr.subscribe("t1", "hd").unwrap();
    rig.until("running", |r| r.state("t1") == TranscoderState::Running)
        .await;
    let status = rig.mgr.status("t1").unwrap();
    assert_eq!(status.renditions[0].encoder.as_deref(), Some("h264_nvenc"));
    assert_eq!(status.renditions[1].encoder.as_deref(), Some("libx264"));
    assert!(
        status
            .notes
            .iter()
            .any(|n| n.contains("no room on nvidia:0")),
        "{:?}",
        status.notes
    );
    rig.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn on_full_fail_queues_until_a_gpu_frees_up() {
    let rig = gpu_rig(FakeMode::Echo, 1);
    let mut t1 = transcoder("t1", 3000);
    let mut t2 = transcoder("t2", 3000);
    t1["on_full"] = json!("fail");
    t2["on_full"] = json!("fail");
    rig.apply(&config_gpus(
        &[t1, t2],
        json!([{ "device": "0", "max_sessions": 3 }]),
    ));
    let first = rig.mgr.subscribe("t1", "hd").unwrap();
    rig.until("t1 running", |r| r.state("t1") == TranscoderState::Running)
        .await;
    let _second = rig.mgr.subscribe("t2", "hd").unwrap();
    rig.until("t2 queued for the GPU", |r| {
        let s = r.mgr.status("t2").unwrap();
        s.state == TranscoderState::Queued
            && s.reason
                .as_deref()
                .is_some_and(|x| x.contains("on_full: fail"))
    })
    .await;
    assert_eq!(rig.launcher.launches().len(), 1, "no worker without room");
    // t1 stops (no demand): its sessions free up and t2 starts on the GPU.
    drop(first);
    rig.until("t2 running on nvidia:0", |r| {
        let s = r.mgr.status("t2").unwrap();
        s.state == TranscoderState::Running && s.device.as_deref() == Some("nvidia:0")
    })
    .await;
    assert_eq!(gpu_sessions(&rig, "nvidia:0"), 2);
    rig.finish().await;
}

// ---------------------------------------------------------------------------------------------
// Fallback inputs (task 13.12): the track layout of the renditions
// ---------------------------------------------------------------------------------------------

/// PAT and PMT packets of a program with H.264 video on `video` and AAC audio on `audio`.
fn program_psi(
    program: u16,
    pmt_pid: u16,
    video: u16,
    audio: &[u16],
) -> Vec<gammity_core::TsChunk> {
    use gammity_ts::psi::pat::{Pat, PatEntry};
    use gammity_ts::psi::pmt::{Pmt, PmtStream};
    use gammity_ts::section::SectionPacketizer;
    let mut streams = vec![PmtStream {
        stream_type: 0x1B,
        pid: video,
        descriptors: Vec::new(),
    }];
    streams.extend(audio.iter().map(|&pid| PmtStream {
        stream_type: 0x0F,
        pid,
        descriptors: Vec::new(),
    }));
    let pmt = Pmt {
        program_number: program,
        version: 0,
        current_next: true,
        section_number: 0,
        last_section_number: 0,
        pcr_pid: video,
        program_descriptors: Vec::new(),
        streams,
    };
    let pat = Pat::new(
        1,
        0,
        vec![PatEntry {
            program_number: program,
            pid: pmt_pid,
        }],
    );
    let mut data = Vec::new();
    SectionPacketizer::new(0)
        .unwrap()
        .packetize(&pat.to_section().unwrap(), 0, &mut data);
    SectionPacketizer::new(pmt_pid)
        .unwrap()
        .packetize(&pmt.to_section().unwrap(), 0, &mut data);
    vec![gammity_core::TsChunk::new_unchecked(
        bytes::Bytes::from(data),
        std::time::Instant::now(),
    )]
}

type Program = Arc<std::sync::Mutex<(Vec<gammity_core::TsChunk>, u16)>>;

/// Publishes the PSI of the current program and packets on its video PID every 5 ms.
fn program_pump(bus: BusTx, program: Program, cancel: CancellationToken) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_millis(5));
        let mut n = 0_u32;
        loop {
            tokio::select! {
                () = cancel.cancelled() => return,
                _ = tick.tick() => {}
            }
            let (chunks, video) = program.lock().unwrap().clone();
            if n.is_multiple_of(20) {
                for c in chunks {
                    bus.send(c);
                }
            }
            let mut data = Vec::new();
            for i in 0..7_u8 {
                let mut p = [0xFF_u8; 188];
                p[0] = 0x47;
                p[1] = (video >> 8) as u8;
                p[2] = video as u8;
                p[3] = 0x10 | ((n as u8).wrapping_mul(7).wrapping_add(i) & 0x0F);
                data.extend_from_slice(&p);
            }
            bus.send(gammity_core::TsChunk::new_unchecked(
                bytes::Bytes::from(data),
                std::time::Instant::now(),
            ));
            n += 1;
        }
    });
}

fn program_facts(video: u16, audio: &[u16]) -> gammity_transcode::SourceFacts {
    let mut facts = testing::facts();
    if let Some(t) = facts.tracks.as_mut() {
        t.video_pid = Some(video);
        t.audio = audio
            .iter()
            .map(|&pid| gammity_transcode::SourceAudio {
                pid,
                language: None,
                channels: None,
            })
            .collect();
    }
    facts
}

/// Switches the test source to a program.
fn switch_to(rig: &Rig, program: &Program, video: u16, audio: &[u16], pnr: u16, main: bool) {
    let pmt_pid = if main { 0x40 } else { 0x1000 };
    let psi = program_psi(pnr, pmt_pid, video, audio);
    *program.lock().unwrap() = (psi.clone(), video);
    rig.sources.set_psi("src", psi, main);
    rig.sources
        .set_facts("src", Some(program_facts(video, audio)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fallback_with_other_tracks_keeps_the_worker_and_its_command() {
    let rig = Rig::new(FakeMode::Echo, timing());
    rig.pump.cancel();
    let program: Program = Arc::new(std::sync::Mutex::new((Vec::new(), 0x1E1)));
    let pump = CancellationToken::new();
    program_pump(rig.bus.clone(), Arc::clone(&program), pump.clone());
    switch_to(&rig, &program, 0x1E1, &[0x1E2, 0x1E3], 7, true);
    rig.apply(&config(&[transcoder("t1", 3000)], 8));
    let _lease = rig.mgr.subscribe("t1", "hd").unwrap();
    rig.until("running", |r| r.state("t1") == TranscoderState::Running)
        .await;
    let args = rig.launcher.launches()[0].args.clone();
    assert!(args.iter().any(|a| a == "0:i:483"), "{args:?}"); // 0x1E3

    // The fallback: other PIDs and program, one audio track, not the main input.
    switch_to(&rig, &program, 0x100, &[0x101], 1, false);
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert_eq!(rig.launcher.launches().len(), 1, "{:#?}", rig.mgr.list());
    assert_eq!(rig.state("t1"), TranscoderState::Running);

    // Back on the main.
    switch_to(&rig, &program, 0x1E1, &[0x1E2, 0x1E3], 7, true);
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert_eq!(rig.launcher.launches().len(), 1, "{:#?}", rig.mgr.list());
    pump.cancel();
    rig.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_started_on_the_fallback_takes_the_main_layout_when_the_main_is_back() {
    let rig = Rig::new(FakeMode::Echo, timing());
    rig.pump.cancel();
    let program: Program = Arc::new(std::sync::Mutex::new((Vec::new(), 0x100)));
    let pump = CancellationToken::new();
    program_pump(rig.bus.clone(), Arc::clone(&program), pump.clone());
    switch_to(&rig, &program, 0x100, &[0x101], 1, false);
    rig.apply(&config(&[transcoder("t1", 3000)], 8));
    let _lease = rig.mgr.subscribe("t1", "hd").unwrap();
    rig.until("running", |r| r.state("t1") == TranscoderState::Running)
        .await;

    // The main arrives with two audio tracks: after a few seconds on it the worker is
    // rebuilt for the main's tracks, once.
    switch_to(&rig, &program, 0x1E1, &[0x1E2, 0x1E3], 7, true);
    rig.until("a second launch", |r| r.launcher.launches().len() == 2)
        .await;
    let args = &rig.launcher.launches()[1].args;
    assert!(args.iter().any(|a| a == "0:i:483"), "{args:?}");
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert_eq!(rig.launcher.launches().len(), 2);
    pump.cancel();
    rig.finish().await;
}

// ---------------------------------------------------------------------------------------
// Capture inputs (AD-74): a device instead of a source stream, a fake device and a fake ffmpeg.

fn capture_config(inputs: &[Value]) -> Config {
    parse_value(&json!({
        "version": 1,
        "streams": [{
            "id": "cam",
            "inputs": inputs,
            "outputs": [{ "id": "o", "type": "http_ts" }]
        }]
    }))
    .unwrap()
}

fn capture_input(id: &str, video: &std::path::Path) -> Value {
    json!({
        "id": id, "type": "capture",
        "video_device": video.display().to_string(),
        "audio_device": format!("hw:{id},0"),
        "format": "yuyv", "width": 1280, "height": 720, "fps": 30
    })
}

/// A path for a fake device node in the rig's data directory.
fn device_path(rig: &Rig, name: &str) -> PathBuf {
    std::fs::create_dir_all(&rig.data_dir).unwrap();
    rig.data_dir.join(name)
}

fn plug(path: &std::path::Path) {
    std::fs::write(path, b"").unwrap();
}

fn unplug(path: &std::path::Path) {
    let _ = std::fs::remove_file(path);
}

const CAPTURE_ID: &str = "capture:cam:usb";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_capture_input_waits_for_its_device_and_starts_when_it_is_plugged_in() {
    let rig = Rig::new(FakeMode::Capture, timing());
    let device = device_path(&rig, "video0");
    unplug(&device);
    rig.apply(&capture_config(&[capture_input("usb", &device)]));
    let lease = rig.mgr.subscribe(CAPTURE_ID, "main").unwrap();
    rig.until("waiting for the device", |r| {
        r.state(CAPTURE_ID) == TranscoderState::WaitingForDevice
    })
    .await;
    let report = rig.mgr.capture_report(CAPTURE_ID).unwrap();
    assert_eq!(report.state, "waiting_for_device");
    assert!(
        report
            .reason
            .as_deref()
            .unwrap_or_default()
            .contains("does not exist"),
        "{report:?}"
    );
    assert!(report.retry_at_ms.is_some());
    assert!(
        rig.launcher.launches().is_empty(),
        "nothing starts without the device"
    );

    plug(&device);
    rig.until("running", |r| {
        r.state(CAPTURE_ID) == TranscoderState::Running
    })
    .await;
    let launches = rig.launcher.launches();
    assert_eq!(launches.len(), 1);
    let args = launches[0].args.join(" ");
    assert!(
        args.contains(&format!(
            "-f v4l2 -input_format yuyv422 -video_size 1280x720 -framerate 30 -i {}",
            device.display()
        )),
        "{args}"
    );
    assert!(args.contains("-f alsa -i hw:usb,0"), "{args}");
    assert!(args.contains("-map 1:a?"), "{args}");
    assert!(!args.contains("pipe:0"), "{args}");

    // What the device negotiated is read from the log; the banner is not kept as log lines.
    rig.until("the negotiated format", |r| {
        r.mgr.capture_report(CAPTURE_ID).unwrap().video.is_some()
    })
    .await;
    let report = rig.mgr.capture_report(CAPTURE_ID).unwrap();
    let video = report.video.unwrap();
    assert_eq!(
        (video.format.as_str(), video.width, video.height, video.fps),
        ("yuyv", Some(1280), Some(720), Some(30.0))
    );
    let audio = report.audio.unwrap();
    assert_eq!((audio.sample_rate, audio.channels), (Some(48000), Some(2)));
    assert_eq!(report.encoder.as_deref(), Some("libx264"));
    assert!(
        rig.mgr
            .status(CAPTURE_ID)
            .unwrap()
            .log
            .iter()
            .all(|l| !l.text.starts_with("Input #") && !l.text.contains("libx264")),
        "banner lines are not log lines"
    );
    assert_eq!(rig.mgr.processes(), 1);

    // The last subscriber going away stops the worker; the device is free again.
    drop(lease);
    rig.until("idle", |r| {
        r.state(CAPTURE_ID) == TranscoderState::Idle && r.launcher.live() == 0
    })
    .await;
    assert!(rig.mgr.device_locks().held().is_empty());
    rig.finish().await;
}

/// The continuity counters of a rendition run on across worker restarts: every ffmpeg starts
/// its counters at 0, and only the first PCR packet of a new worker carries the
/// `discontinuity_indicator`, so without this a PID without PCR (the audio) jumps unflagged.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn continuity_counters_run_on_across_worker_restarts() {
    let rig = Rig::new(FakeMode::Capture, timing());
    let device = device_path(&rig, "video4");
    plug(&device);
    rig.apply(&capture_config(&[capture_input("usb", &device)]));
    let mut lease = rig.mgr.subscribe(CAPTURE_ID, "main").unwrap();
    rig.until("running", |r| {
        r.state(CAPTURE_ID) == TranscoderState::Running
    })
    .await;
    // The fake capture worker writes PID 0x100 with a counter that starts at 0 per worker.
    let mut last: Option<u8> = None;
    let mut jumps = Vec::new();
    let mut packets = 0_usize;
    let mut read = async |lease: &mut gammity_transcode::RenditionLease, n: usize| {
        let mut seen = 0;
        while seen < n {
            let chunk = tokio::time::timeout(Duration::from_secs(5), lease.recv())
                .await
                .expect("the rendition delivers")
                .expect("no lag, no close");
            for p in chunk.packets() {
                let cc = p[3] & 0x0F;
                if let Some(prev) = last
                    && cc != (prev + 1) & 0x0F
                {
                    jumps.push((packets, prev, cc));
                }
                last = Some(cc);
                packets += 1;
                seen += 1;
            }
        }
    };
    read(&mut lease, 30).await;
    for restart in 2..=3 {
        assert!(rig.mgr.restart(CAPTURE_ID));
        rig.until("a new worker", |r| r.launcher.launches().len() == restart)
            .await;
        rig.until("running", |r| {
            r.state(CAPTURE_ID) == TranscoderState::Running
        })
        .await;
        read(&mut lease, 30).await;
    }
    assert!(
        jumps.is_empty(),
        "counter jumps (packet, before, after): {jumps:?}"
    );
    drop(lease);
    rig.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unplugged_device_waits_and_a_replugged_one_resumes() {
    let rig = Rig::new(
        FakeMode::CaptureThenFail {
            after_ms: 500,
            line: "/dev/video0: No such device",
        },
        timing(),
    );
    let device = device_path(&rig, "video1");
    plug(&device);
    rig.apply(&capture_config(&[capture_input("usb", &device)]));
    let _lease = rig.mgr.subscribe(CAPTURE_ID, "main").unwrap();
    rig.until("running", |r| {
        r.state(CAPTURE_ID) == TranscoderState::Running
    })
    .await;
    // Unplug: the worker dies, and the input waits for the device instead of backing off.
    unplug(&device);
    rig.until("waiting", |r| {
        r.state(CAPTURE_ID) == TranscoderState::WaitingForDevice
    })
    .await;
    assert!(
        rig.mgr.device_locks().held().is_empty(),
        "the lock is released"
    );
    let reason = rig
        .mgr
        .status(CAPTURE_ID)
        .unwrap()
        .reason
        .unwrap_or_default();
    assert!(reason.contains("gone"), "{reason}");
    // Plug it in again (a healthy worker this time): the input resumes without any restart
    // of the manager or a config change.
    rig.launcher.set_default(FakeMode::Capture);
    plug(&device);
    rig.until("running again", |r| {
        r.state(CAPTURE_ID) == TranscoderState::Running
    })
    .await;
    assert!(rig.launcher.launches().len() >= 2);
    rig.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_device_another_program_holds_is_waited_for() {
    let rig = Rig::new(
        FakeMode::Say("[video4linux2,v4l2 @ 0x1] ioctl(VIDIOC_STREAMON): Device or resource busy"),
        timing(),
    );
    let device = device_path(&rig, "video2");
    plug(&device);
    rig.apply(&capture_config(&[capture_input("usb", &device)]));
    let _lease = rig.mgr.subscribe(CAPTURE_ID, "main").unwrap();
    rig.until("waiting", |r| {
        r.state(CAPTURE_ID) == TranscoderState::WaitingForDevice
    })
    .await;
    let reason = rig
        .mgr
        .status(CAPTURE_ID)
        .unwrap()
        .reason
        .unwrap_or_default();
    assert!(reason.contains("busy"), "{reason}");
    // The program lets go: the next attempt succeeds.
    rig.launcher.set_default(FakeMode::Capture);
    rig.until("running", |r| {
        r.state(CAPTURE_ID) == TranscoderState::Running
    })
    .await;
    rig.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_device_feeds_one_input_even_through_a_symlink() {
    let rig = Rig::new(FakeMode::Capture, timing());
    let device = device_path(&rig, "video3");
    plug(&device);
    let alias = device_path(&rig, "by-id-video3");
    let _ = std::fs::remove_file(&alias);
    std::os::unix::fs::symlink(&device, &alias).unwrap();
    let config = parse_value(&json!({
        "version": 1,
        "streams": [
            { "id": "cam", "inputs": [capture_input("usb", &device)],
              "outputs": [{ "id": "o", "type": "http_ts" }] },
            { "id": "cam2", "inputs": [capture_input("usb", &alias)],
              "outputs": [{ "id": "o", "type": "http_ts" }] }
        ]
    }))
    .unwrap();
    rig.apply(&config);
    let _first = rig.mgr.subscribe("capture:cam:usb", "main").unwrap();
    rig.until("the first runs", |r| {
        r.state("capture:cam:usb") == TranscoderState::Running
    })
    .await;
    let _second = rig.mgr.subscribe("capture:cam2:usb", "main").unwrap();
    rig.until("the second waits", |r| {
        r.state("capture:cam2:usb") == TranscoderState::WaitingForDevice
    })
    .await;
    let reason = rig
        .mgr
        .status("capture:cam2:usb")
        .unwrap()
        .reason
        .unwrap_or_default();
    assert!(reason.contains("in use by cam/usb"), "{reason}");
    assert_eq!(rig.launcher.launches().len(), 1);
    // The capture entries are listed with their own ids, the report only for capture inputs.
    assert!(rig.mgr.capture_report("capture:cam:usb").is_some());
    rig.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn removing_a_capture_input_stops_its_worker_and_frees_the_device() {
    let rig = Rig::new(FakeMode::Capture, timing());
    let device = device_path(&rig, "video4");
    plug(&device);
    rig.apply(&capture_config(&[capture_input("usb", &device)]));
    let _lease = rig.mgr.subscribe(CAPTURE_ID, "main").unwrap();
    rig.until("running", |r| {
        r.state(CAPTURE_ID) == TranscoderState::Running
    })
    .await;
    rig.apply(&capture_config(&[]));
    // The device lock is released by the worker task as it ends, a moment after the status
    // entry goes; wait for both instead of racing the release.
    rig.until("gone and the device free", |r| {
        r.mgr.status(CAPTURE_ID).is_none()
            && r.launcher.live() == 0
            && r.mgr.device_locks().held().is_empty()
    })
    .await;
    rig.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_capture_worker_that_delivers_nothing_is_restarted_by_the_watchdog() {
    let rig = Rig::new(FakeMode::Hang, timing());
    let device = device_path(&rig, "video5");
    plug(&device);
    rig.apply(&capture_config(&[capture_input("usb", &device)]));
    let _lease = rig.mgr.subscribe(CAPTURE_ID, "main").unwrap();
    rig.until("a watchdog failure", |r| {
        r.mgr.status(CAPTURE_ID).unwrap().stats.output_stalls >= 1
    })
    .await;
    rig.finish().await;
}

// ---- Cold starts of many workers (start grace, start pacing, jittered restarts) ----

fn herd_config(n: usize, transcoding: Value) -> Config {
    let transcoders: Vec<Value> = (0..n)
        .map(|i| {
            let mut t = transcoder(&format!("t{i}"), 3000);
            t["hw"] = json!("nvenc");
            t
        })
        .collect();
    let mut settings = json!({ "max_processes": 64 });
    for (k, v) in transcoding.as_object().unwrap() {
        settings[k] = v.clone();
    }
    parse_value(&json!({
        "version": 1,
        "settings": { "transcoding": settings },
        "streams": [{
            "id": "src",
            "inputs": [{ "id": "i", "type": "udp", "address": "239.255.1.1", "port": 5000 }],
            "outputs": [{ "id": "o", "type": "http_ts" }]
        }],
        "transcoders": transcoders
    }))
    .unwrap()
}

fn herd_rig(mode: FakeMode) -> Rig {
    Rig::with_opts(
        mode,
        timing(),
        testing::nvidia_capabilities(2, 64_000),
        Some(GpuManager::with_degrade_for(Duration::from_secs(60))),
    )
}

/// The office build server's bug: many NVENC workers initialise CUDA at once, none reads its
/// stdin for longer than the stall limit, the stall watchdog kills them and the herd restarts
/// in a loop. With the start grace they all come up without a single kill.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_herd_of_slow_initialising_gpu_workers_starts_without_stall_kills() {
    let n = 12;
    let rig = herd_rig(FakeMode::SlowInit { ms: 1200 });
    // No pacing: the whole herd initialises at once, as before the fix; the grace alone must
    // carry it.
    rig.apply(&herd_config(
        n,
        json!({ "start_grace_s": 5, "max_concurrent_starts": 64 }),
    ));
    let _leases: Vec<_> = (0..n)
        .map(|i| rig.mgr.subscribe(&format!("t{i}"), "hd").unwrap())
        .collect();
    rig.until("every worker running", |r| {
        (0..n).all(|i| r.state(&format!("t{i}")) == TranscoderState::Running)
    })
    .await;
    for i in 0..n {
        let s = rig.mgr.status(&format!("t{i}")).unwrap();
        assert_eq!(
            s.stats.stdin_stalls, 0,
            "t{i} was killed by the stall watchdog"
        );
        assert_eq!(
            s.stats.output_stalls, 0,
            "t{i} was killed by the output watchdog"
        );
        assert_eq!(s.stats.failures, 0, "t{i} failed: {:?}", s.log);
        assert_eq!(s.restarts, 0, "t{i} restarted");
    }
    assert_eq!(rig.launcher.launches().len(), n);
    rig.finish().await;
}

/// Most `[launched, ready)` intervals of `device` that overlap at one moment.
fn max_overlap(history: &[testing::LaunchRecord], device: &str) -> usize {
    let mut edges: Vec<(std::time::Instant, i32)> = Vec::new();
    for r in history
        .iter()
        .filter(|r| r.cuda_device().as_deref() == Some(device))
    {
        edges.push((r.launched, 1));
        edges.push((r.ready.expect("every worker initialised"), -1));
    }
    // An end before a start at the same instant.
    edges.sort_by_key(|&(t, d)| (t, d));
    let (mut now, mut most) = (0_i32, 0_i32);
    for (_, d) in edges {
        now += d;
        most = most.max(now);
    }
    usize::try_from(most).unwrap()
}

/// A cold start of many hardware workers is paced per GPU: at most
/// `max_concurrent_starts` initialise on a device at once, `start_spacing` apart, and they
/// still all come up.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cold_start_is_paced_per_gpu() {
    let n = 12;
    let spacing = Duration::from_millis(100);
    let rig = Rig::with_opts(
        FakeMode::SlowInit { ms: 500 },
        Timing {
            start_spacing: spacing,
            ..timing()
        },
        testing::nvidia_capabilities(2, 64_000),
        Some(GpuManager::with_degrade_for(Duration::from_secs(60))),
    );
    rig.apply(&herd_config(
        n,
        json!({ "start_grace_s": 5, "max_concurrent_starts": 2 }),
    ));
    let _leases: Vec<_> = (0..n)
        .map(|i| rig.mgr.subscribe(&format!("t{i}"), "hd").unwrap())
        .collect();
    // While the first ones initialise, the rest wait for a start and say why.
    rig.until("a worker waiting to start", |r| {
        (0..n).any(|i| {
            let s = r.mgr.status(&format!("t{i}")).unwrap();
            s.state == TranscoderState::Queued
                && s.reason
                    .as_deref()
                    .is_some_and(|w| w.contains("max_concurrent_starts"))
        })
    })
    .await;
    rig.until("every worker running", |r| {
        (0..n).all(|i| r.state(&format!("t{i}")) == TranscoderState::Running)
    })
    .await;
    let history = rig.launcher.history();
    assert_eq!(history.len(), n, "one launch each, no restarts");
    for device in ["0", "1"] {
        let on_device: Vec<_> = history
            .iter()
            .filter(|r| r.cuda_device().as_deref() == Some(device))
            .collect();
        assert!(!on_device.is_empty(), "nothing started on GPU {device}");
        let most = max_overlap(&history, device);
        assert!(
            most <= 2,
            "{most} workers initialised on GPU {device} at once"
        );
        for w in on_device.windows(2) {
            let gap = w[1].launched.duration_since(w[0].launched);
            assert!(
                gap + Duration::from_millis(5) >= spacing,
                "two starts on GPU {device} only {gap:?} apart"
            );
        }
    }
    for i in 0..n {
        let s = rig.mgr.status(&format!("t{i}")).unwrap();
        assert_eq!(s.stats.failures, 0, "t{i} failed: {:?}", s.log);
    }
    rig.finish().await;
}

/// Workers that fail together do not restart together: the backoff delays are spread.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn workers_that_fail_together_restart_apart() {
    let n = 8;
    let rig = Rig::new(
        FakeMode::Exit(1),
        Timing {
            backoff: RestartPolicy {
                initial: Duration::from_secs(4),
                max: Duration::from_secs(4),
                reset_after: Duration::from_secs(30),
            },
            ..timing()
        },
    );
    let transcoders: Vec<Value> = (0..n).map(|i| transcoder(&format!("t{i}"), 3000)).collect();
    rig.apply(&config(&transcoders, 64));
    let _leases: Vec<_> = (0..n)
        .map(|i| rig.mgr.subscribe(&format!("t{i}"), "hd").unwrap())
        .collect();
    rig.until("every worker in backoff", |r| {
        (0..n).all(|i| r.state(&format!("t{i}")) == TranscoderState::Backoff)
    })
    .await;
    // Each delay is between 2 s and 4 s after its failure; the failures lie within a
    // fraction of a second, the restarts must not.
    let mut retry: Vec<(u64, u64)> = (0..n)
        .map(|i| {
            let s = rig.mgr.status(&format!("t{i}")).unwrap();
            (s.since_ms, s.retry_at_ms.unwrap())
        })
        .collect();
    for &(since, at) in &retry {
        let delay = at - since;
        assert!((1_900..=4_100).contains(&delay), "delay {delay} ms");
    }
    retry.sort_by_key(|&(_, at)| at);
    let spread = retry.last().unwrap().1 - retry.first().unwrap().1;
    assert!(spread >= 300, "the restarts lie within {spread} ms");
    rig.finish().await;
}
