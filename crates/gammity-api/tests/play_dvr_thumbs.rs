//! Thumbnails from the archive (task 16.9) with a real server on a loopback port: a synthetic
//! archive made of real H.264 transport stream segments -> the play router -> raw HTTP
//! requests. Pictures are made by a counting fake decoder; one test uses the real `ffmpeg`
//! and `ffprobe` when they are installed.

#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use axum::body::Bytes;
use gammity_api::auth::PolicyDecider;
use gammity_api::{PlayState, router_with_play, serve_router};
use gammity_config::ConfigStore;
use gammity_core::{
    OutputCtx, OutputId, SessionRegistry, SourceRegistry, StreamBusTx, StreamId, Supervisor,
    SupervisorConfig, TaskTracker,
};
use gammity_dvr::testing::TempDir;
use gammity_dvr::{DvrConfig, DvrHandle, DvrManager, PushOutcome, RetentionConfig, SegmentData};
use gammity_output::{
    PlayRegistry, PreviewDecoder, PreviewError, PreviewFactory, PreviewImage, PreviewParams,
    PreviewRegistry, PreviewRelay, PreviewRuntime, RelayAnswer,
};
use gammity_segment::mp4check::{check_fragment, check_init};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;

const WAIT: Duration = Duration::from_secs(20);
/// What the fake decoder answers.
const FAKE_JPEG: &[u8] = &[0xFF, 0xD8, 0xFF, 0xDB, 0, 4, 1, 2, 0xFF, 0xD9];

struct Reply {
    status: u16,
    head: String,
    body: Vec<u8>,
}

impl Reply {
    fn header(&self, name: &str) -> Option<&str> {
        self.head.lines().find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.trim().eq_ignore_ascii_case(name).then(|| v.trim())
        })
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

async fn get(addr: SocketAddr, path: &str) -> Reply {
    request(addr, path, &[], "thumb-test/1.0").await
}

async fn get_with(addr: SocketAddr, path: &str, extra: &[(&str, &str)]) -> Reply {
    request(addr, path, extra, "thumb-test/1.0").await
}

async fn request(addr: SocketAddr, path: &str, extra: &[(&str, &str)], agent: &str) -> Reply {
    let mut s = TcpStream::connect(addr).await.unwrap();
    let mut req = format!(
        "GET {path} HTTP/1.1\r\nHost: test\r\nUser-Agent: {agent}\r\nConnection: close\r\n"
    );
    for (k, v) in extra {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    s.write_all(req.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    tokio::time::timeout(WAIT, s.read_to_end(&mut raw))
        .await
        .expect("response")
        .unwrap();
    let end = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let head = String::from_utf8_lossy(&raw[..end]).into_owned();
    let status = head.split_whitespace().nth(1).unwrap().parse().unwrap();
    Reply {
        status,
        head,
        body: raw[end + 4..].to_vec(),
    }
}

fn now_ms() -> i64 {
    i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap()
}

fn ts_fixture(name: &str) -> Bytes {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name);
    Bytes::from(std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display())))
}

/// Counts decodes, optionally slowly.
#[derive(Debug)]
struct FakeDecoder {
    calls: AtomicUsize,
    delay: Duration,
    /// Length of the first fragment part (the PAT/PMT) of every call.
    first_parts: std::sync::Mutex<Vec<usize>>,
}

#[async_trait]
impl PreviewDecoder for FakeDecoder {
    async fn decode(
        &self,
        fragment: &[Bytes],
        _params: PreviewParams,
    ) -> Result<Bytes, PreviewError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.first_parts
            .lock()
            .unwrap()
            .push(fragment.first().map_or(0, Bytes::len));
        // PAT and PMT first, whole packets, a video part after it.
        assert!(fragment.len() >= 2);
        assert_eq!(fragment[0][0], 0x47);
        assert!(fragment.iter().all(|p| p.len() % 188 == 0));
        tokio::time::sleep(self.delay).await;
        Ok(Bytes::from_static(FAKE_JPEG))
    }
}

const CONFIG: &str = r#"{
  "version": 1,
  "auth": { "backends": [{ "type": "static", "id": "list", "tokens": [
      { "token": "tok-locked", "streams": ["locked"] },
      { "token": "tok-news", "streams": ["news"] },
      { "token": "tok-closed", "streams": ["closed"] } ] }] },
  "streams": [
    { "id": "news", "dvr": { "retention_h": 1, "max_clip_h": 1, "max_event_h": 1 },
      "inputs": [{ "id": "i", "type": "udp", "address": "239.0.0.1", "port": 5000 }],
      "outputs": [{ "id": "pv", "type": "preview" }] },
    { "id": "locked", "dvr": { "retention_h": 1,
        "play": { "backend": "list" } },
      "inputs": [{ "id": "i", "type": "udp", "address": "239.0.0.1", "port": 5001 }] },
    { "id": "plain",
      "inputs": [{ "id": "i", "type": "udp", "address": "239.0.0.1", "port": 5005 }],
      "outputs": [{ "id": "pv", "type": "preview" }] },
    { "id": "closed", "play": { "backend": "list" },
      "inputs": [{ "id": "i", "type": "udp", "address": "239.0.0.1", "port": 5006 }],
      "outputs": [{ "id": "pv", "type": "preview" }] },
    { "id": "bare",
      "inputs": [{ "id": "i", "type": "udp", "address": "239.0.0.1", "port": 5007 }] }
  ]
}"#;

struct Fixture {
    _tmp: TempDir,
    addr: SocketAddr,
    manager: Arc<DvrManager>,
    decoder: Arc<FakeDecoder>,
    /// Stops the preview outputs.
    previews: CancellationToken,
    /// Start of segment 0, Unix ms (a whole second).
    t0: i64,
    cancel: CancellationToken,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.cancel.cancel();
        self.previews.cancel();
        self.manager.shutdown();
    }
}

/// 14 segments of 6 s starting at `t0`: segment 3 does not start with a keyframe, a 60 s hole
/// follows segment 7 and the last segment ends about 5 s ago.
fn record(manager: &DvrManager, name: &str, t0: i64, data: &Bytes) {
    let h = manager
        .open_archive(name, RetentionConfig::default())
        .unwrap();
    let mut t = t0;
    for i in 0..14u64 {
        if i == 8 {
            t += 60_000;
        }
        let parts = (0..data.len())
            .step_by(1316)
            .map(|o| data.slice(o..(o + 1316).min(data.len())))
            .collect();
        let mut s = SegmentData::new(parts, 6000 * 90);
        s.keyframe = i != 3;
        s.start_pts = Some(i * 6000 * 90);
        assert_eq!(h.push(s, t), PushOutcome::Queued);
        t += 6000;
    }
    h.flush().unwrap();
}

/// The picture of every live preview of the fixture.
const LIVE_JPEG: &[u8] = &[0xFF, 0xD8, 0xFF, 0xDB, 0, 4, 9, 9, 0xFF, 0xD9];

#[derive(Debug)]
struct LiveRelay;

#[async_trait]
impl PreviewRelay for LiveRelay {
    async fn fetch(&self, _stream: &StreamId) -> RelayAnswer {
        RelayAnswer::Image {
            image: Arc::new(PreviewImage::from_jpeg(Bytes::from_static(LIVE_JPEG))),
            stale: false,
        }
    }
}

/// Runs the preview output `pv` of `stream` until `cancel`: it registers its endpoint as in a
/// running server, but with `source: "link"` so the picture comes from [`LiveRelay`] (the
/// configuration declares the same output without it, for the access gate).
async fn start_preview(registry: &PreviewRegistry, stream: &str, cancel: &CancellationToken) {
    let cfg: gammity_config::model::PreviewOutput =
        serde_json::from_str(r#"{ "id": "pv", "source": "link" }"#).unwrap();
    let factory = PreviewFactory::new(stream, &cfg, registry.clone()).unwrap();
    let bus = StreamBusTx::new(1 << 12);
    let (status, _rx) = tokio::sync::watch::channel(gammity_core::OutputStatus::Idle);
    let ctx = OutputCtx {
        stream_id: StreamId::new(stream),
        output_id: OutputId::new("pv"),
        bus: bus.subscribe(),
        status,
        cancel: cancel.clone(),
        stats: Arc::new(gammity_core::stats::OutputStats::default()),
        gate: gammity_core::gate::SendGate::open(),
    };
    let output = gammity_core::OutputFactory::create(&factory).unwrap();
    tokio::spawn(async move {
        let _bus = bus;
        let _ = output.run(ctx).await;
    });
    let path = factory.path().to_owned();
    for _ in 0..200 {
        if registry.lookup(&path).is_some() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("the preview of {stream} did not register");
}

async fn fixture(tag: &str, delay: Duration, runtime: Option<PreviewRuntime>) -> Fixture {
    let tmp = TempDir::new(tag);
    let config_path = tmp.path().join("gammity.json");
    std::fs::write(&config_path, CONFIG).unwrap();
    let store = ConfigStore::open(&config_path).unwrap();

    let mut cfg = DvrConfig::new(tmp.path().join("dvr"));
    cfg.background = false;
    let manager = Arc::new(DvrManager::new(cfg).unwrap());
    // 14 segments and the hole end about 5 s before now.
    let t0 = (now_ms() - (14 * 6000 + 60_000 + 5000)) / 1000 * 1000;
    let data = ts_fixture("h264_aac_spts.ts");
    for name in ["news", "locked"] {
        record(&manager, name, t0, &data);
    }
    let handle = DvrHandle::new();
    handle.set(Some(Arc::clone(&manager)));

    let decoder = Arc::new(FakeDecoder {
        calls: AtomicUsize::new(0),
        delay,
        first_parts: std::sync::Mutex::default(),
    });
    let runtime = runtime.unwrap_or_else(|| {
        PreviewRuntime::with_decoder(Arc::clone(&decoder) as Arc<dyn PreviewDecoder>, 2)
    });
    let sessions = SessionRegistry::new();
    sessions
        .access()
        .set(Arc::new(PolicyDecider::new(store.clone())));
    let previews = PreviewRegistry::with_runtime(runtime);
    // The live pictures come from a relay, so no decoder is involved.
    previews.set_relay(Arc::new(LiveRelay));
    let previews_cancel = CancellationToken::new();
    for stream in ["news", "plain", "closed"] {
        start_preview(&previews, stream, &previews_cancel).await;
    }
    let play = PlayRegistry::new(sessions.clone()).with_previews(previews);
    let sup = Supervisor::new(
        SourceRegistry::new(TaskTracker::new()),
        SupervisorConfig::default(),
    );
    let state = PlayState::new(play, sup.view()).with_dvr(handle, store);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let cancel = CancellationToken::new();
    {
        let cancel = cancel.clone();
        let app = router_with_play(Some(state));
        tokio::spawn(async move {
            let _ = serve_router(listener, cancel, app).await;
        });
    }
    Fixture {
        _tmp: tmp,
        addr,
        manager,
        decoder,
        previews: previews_cancel,
        t0,
        cancel,
    }
}

impl Fixture {
    /// Unix second `secs` after the start of segment 0.
    fn at(&self, secs: i64) -> i64 {
        self.t0 / 1000 + secs
    }

    fn decodes(&self) -> usize {
        self.decoder.calls.load(Ordering::SeqCst)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_jpeg_of_a_time_comes_from_the_nearest_keyframe_and_is_cached() {
    let f = fixture("jpg", Duration::ZERO, None).await;
    let r = get(f.addr, &format!("/dvr/news/{}-preview.jpg", f.at(8))).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.header("content-type"), Some("image/jpeg"));
    assert_eq!(r.body, FAKE_JPEG);
    let etag = r.header("etag").unwrap().to_owned();
    assert_eq!(f.decodes(), 1);

    // Another second of the same segment: the same picture, no second decode.
    let again = get(f.addr, &format!("/dvr/news/{}-preview.jpg", f.at(11))).await;
    assert_eq!(again.status, 200);
    assert_eq!(again.header("etag"), Some(etag.as_str()));
    assert_eq!(f.decodes(), 1);

    // A conditional request needs no body (and no decoder).
    let c = get_with(
        f.addr,
        &format!("/dvr/news/{}-preview.jpg", f.at(9)),
        &[("If-None-Match", &etag)],
    )
    .await;
    assert_eq!(c.status, 304);
    assert!(c.body.is_empty());

    // Segment 3 starts without a keyframe: its time shows the keyframe of segment 2.
    let in_three = get(f.addr, &format!("/dvr/news/{}-preview.jpg", f.at(20))).await;
    let in_two = get(f.addr, &format!("/dvr/news/{}-preview.jpg", f.at(13))).await;
    assert_eq!(in_three.status, 200);
    assert_eq!(in_three.header("etag"), in_two.header("etag"));
    assert_eq!(f.decodes(), 2);

    // The Flussonic alias answers the same picture.
    let alias = get(f.addr, &format!("/news/{}-preview.jpg", f.at(8))).await;
    assert_eq!(alias.status, 200);
    assert_eq!(alias.header("etag"), Some(etag.as_str()));
    assert_eq!(f.decodes(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn times_without_a_recording_are_not_found() {
    let f = fixture("none", Duration::ZERO, None).await;
    // Before the archive, inside the hole (segment 7 ends at 48 s, the next starts at 108 s),
    // far in the future.
    for t in [f.at(-120), f.at(70), f.at(100_000)] {
        let r = get(f.addr, &format!("/dvr/news/{t}-preview.jpg")).await;
        assert_eq!(r.status, 404, "{t}: {}", r.text());
        let r = get(f.addr, &format!("/dvr/news/{t}-preview.mp4")).await;
        assert_eq!(r.status, 404, "{t}: {}", r.text());
    }
    assert_eq!(f.decodes(), 0);
    // A stream without an archive has no pictures, and near-misses are plain 404s.
    assert_eq!(
        get(f.addr, &format!("/dvr/plain/{}-preview.jpg", f.at(8)))
            .await
            .status,
        404
    );
    assert_eq!(get(f.addr, "/dvr/news/preview.jpg").await.status, 404);
    assert_eq!(
        get(f.addr, &format!("/dvr/news/{}-preview.gif", f.at(8)))
            .await
            .status,
        404
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_requests_for_one_picture_decode_once() {
    let f = fixture("flight", Duration::from_millis(300), None).await;
    let mut tasks = Vec::new();
    for i in 0..6 {
        let (addr, path) = (f.addr, format!("/dvr/news/{}-preview.jpg", f.at(8 + i % 3)));
        tasks.push(tokio::spawn(async move { get(addr, &path).await }));
    }
    for t in tasks {
        let r = t.await.unwrap();
        assert_eq!(r.status, 200, "{}", r.text());
        assert_eq!(r.body, FAKE_JPEG);
    }
    assert_eq!(f.decodes(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_client_has_a_limit_on_pictures_in_progress() {
    let f = fixture("limit", Duration::from_millis(1500), None).await;
    // Ten different pictures (segments 0, 1, 2, 4, 5, 6, 7 and the ones after the hole), one
    // client: eight run, the rest are refused at once.
    let times = [0, 6, 12, 24, 30, 36, 42, 108, 114, 120];
    let mut tasks = Vec::new();
    for t in times {
        let (addr, path) = (f.addr, format!("/dvr/news/{}-preview.jpg", f.at(t) + 1));
        tasks.push(tokio::spawn(async move { get(addr, &path).await }));
    }
    let mut statuses = Vec::new();
    for t in tasks {
        let r = t.await.unwrap();
        if r.status == 503 {
            assert_eq!(r.header("retry-after"), Some("1"));
        }
        statuses.push(r.status);
    }
    let ok = statuses.iter().filter(|s| **s == 200).count();
    let busy = statuses.iter().filter(|s| **s == 503).count();
    assert_eq!(ok + busy, times.len(), "{statuses:?}");
    assert!(busy >= 2, "{statuses:?}");
    assert!(ok >= 1, "{statuses:?}");
    // The decoder limit of the runtime (two at a time) held.
    assert!(f.decodes() <= ok);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_mp4_is_one_valid_keyframe_and_other_times_are_redirected() {
    let f = fixture("mp4", Duration::ZERO, None).await;
    // Segment 2 starts at 12 s: that second is its name.
    let direct = get(f.addr, &format!("/dvr/news/{}-preview.mp4", f.at(12))).await;
    assert_eq!(direct.status, 200, "{}", direct.text());
    assert_eq!(direct.header("content-type"), Some("video/mp4"));
    check_init(&direct.body).unwrap();
    let frag = check_fragment(&direct.body).unwrap();
    assert_eq!(frag.sizes.len(), 1);
    assert_eq!(f.decodes(), 0, "an MP4 needs no decoder");

    // Any other second of the segment goes to that address, keeping the query.
    let r = get(f.addr, &format!("/dvr/news/{}-preview.mp4?x=1", f.at(15))).await;
    assert_eq!(r.status, 302);
    assert_eq!(
        r.header("location"),
        Some(format!("/dvr/news/{}-preview.mp4?x=1", f.at(12)).as_str())
    );
    // The alias redirects within the alias.
    let r = get(f.addr, &format!("/news/{}-preview.mp4", f.at(15))).await;
    assert_eq!(
        r.header("location"),
        Some(format!("/news/{}-preview.mp4", f.at(12)).as_str())
    );
    // The redirect target is stable: following it gives the file, not another redirect.
    let followed = get(f.addr, &format!("/dvr/news/{}-preview.mp4", f.at(12))).await;
    assert_eq!(followed.body, direct.body);

    // Segment 3 has no keyframe: its times redirect to the one of segment 2.
    let r = get(f.addr, &format!("/dvr/news/{}-preview.mp4", f.at(20))).await;
    assert_eq!(r.status, 302);
    assert_eq!(
        r.header("location"),
        Some(format!("/dvr/news/{}-preview.mp4", f.at(12)).as_str())
    );

    // `preview.mp4` is the newest keyframe: the last segment starts at 144 s + 6 s * 5.
    let r = get(f.addr, "/dvr/news/preview.mp4").await;
    assert_eq!(r.status, 302, "{}", r.text());
    let location = r.header("location").unwrap().to_owned();
    assert!(location.starts_with("/dvr/news/"), "{location}");
    let target = get(f.addr, &location).await;
    assert_eq!(target.status, 200);
    check_fragment(&target.body).unwrap();
    // Cached, so a second request of the same keyframe is the same bytes.
    assert_eq!(get(f.addr, &location).await.body, target.body);
}

/// Flussonic's dated name of Unix second `s`: `YYYY/MM/DD/HH/MM/SS` in UTC.
fn dated(s: i64) -> String {
    // Days since the epoch to a civil date (Howard Hinnant's algorithm).
    let z = s.div_euclid(86_400) + 719_468;
    let rem = s.rem_euclid(86_400);
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}/{month:02}/{day:02}/{:02}/{:02}/{:02}",
        rem / 3600,
        rem / 60 % 60,
        rem % 60
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_dated_jpeg_is_the_same_picture_under_dvr_and_the_alias() {
    let f = fixture("dated-jpg", Duration::ZERO, None).await;
    let plain = get(f.addr, &format!("/dvr/news/{}-preview.jpg", f.at(8))).await;
    assert_eq!(plain.status, 200, "{}", plain.text());
    let etag = plain.header("etag").unwrap().to_owned();
    assert_eq!(f.decodes(), 1);

    for path in [
        format!("/dvr/news/{}-preview.jpg", dated(f.at(8))),
        format!("/news/{}-preview.jpg", dated(f.at(8))),
        // Another second of the same segment.
        format!("/news/{}-preview.jpg", dated(f.at(10))),
    ] {
        let r = get(f.addr, &path).await;
        assert_eq!(r.status, 200, "{path}: {}", r.text());
        assert_eq!(r.header("content-type"), Some("image/jpeg"));
        assert_eq!(r.header("etag"), Some(etag.as_str()), "{path}");
        assert_eq!(r.body, FAKE_JPEG);
    }
    assert_eq!(f.decodes(), 1, "one keyframe, one decode");

    // Impossible dates, wrong digit counts and stray parts are no thumbnail file.
    for bad in [
        "2026/13/01/00/00/00",
        "2026/02/30/00/00/00",
        "2026/11/30/24/00/00",
        "2026/11/30/12/00/60",
        "26/11/30/12/00/12",
        "2026/11/30/12/00/1",
        "2026/11/30/12/00/12/00",
        "2026/11/30/12/00/+1",
    ] {
        let r = get(f.addr, &format!("/dvr/news/{bad}-preview.jpg")).await;
        assert_eq!(r.status, 404, "{bad}");
        let r = get(f.addr, &format!("/news/{bad}-preview.jpg")).await;
        // Not an archive path: the rest of the router answers, never a picture.
        assert_ne!(r.header("content-type"), Some("image/jpeg"), "{bad}");
    }
    // A time before the recording is not found.
    let r = get(f.addr, "/news/2026/01/01/00/00/00-preview.jpg").await;
    assert_eq!(r.status, 404);
    assert_eq!(f.decodes(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_dated_mp4_redirects_to_the_dated_address_of_its_keyframe() {
    let f = fixture("dated-mp4", Duration::ZERO, None).await;
    // Segment 2 starts at 12 s: that second is its name, dated or not.
    let direct = get(
        f.addr,
        &format!("/dvr/news/{}-preview.mp4", dated(f.at(12))),
    )
    .await;
    assert_eq!(direct.status, 200, "{}", direct.text());
    assert_eq!(direct.header("content-type"), Some("video/mp4"));
    check_init(&direct.body).unwrap();
    assert_eq!(check_fragment(&direct.body).unwrap().sizes.len(), 1);
    let plain = get(f.addr, &format!("/dvr/news/{}-preview.mp4", f.at(12))).await;
    assert_eq!(plain.body, direct.body);

    // Any other second goes to the keyframe's address in the form the client used.
    let r = get(
        f.addr,
        &format!("/dvr/news/{}-preview.mp4?x=1", dated(f.at(15))),
    )
    .await;
    assert_eq!(r.status, 302);
    assert_eq!(
        r.header("location"),
        Some(format!("/dvr/news/{}-preview.mp4?x=1", dated(f.at(12))).as_str())
    );
    let r = get(f.addr, &format!("/news/{}-preview.mp4", dated(f.at(20)))).await;
    assert_eq!(r.status, 302);
    assert_eq!(
        r.header("location"),
        Some(format!("/news/{}-preview.mp4", dated(f.at(12))).as_str())
    );
    // The plain form still redirects to the plain form.
    let r = get(f.addr, &format!("/news/{}-preview.mp4", f.at(15))).await;
    assert_eq!(
        r.header("location"),
        Some(format!("/news/{}-preview.mp4", f.at(12)).as_str())
    );
    // The target is stable.
    let followed = get(f.addr, &format!("/news/{}-preview.mp4", dated(f.at(12)))).await;
    assert_eq!(followed.status, 200);
    assert_eq!(followed.body, direct.body);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_flussonic_live_picture_answers_like_the_preview_route() {
    let f = fixture("live", Duration::ZERO, None).await;
    // A stream with a recording and one without both get the live picture.
    for stream in ["news", "plain"] {
        let live = get(f.addr, &format!("/{stream}/preview.jpg")).await;
        assert_eq!(live.status, 200, "{stream}: {}", live.text());
        assert_eq!(live.header("content-type"), Some("image/jpeg"));
        assert_eq!(live.body, LIVE_JPEG);
        let route = get(f.addr, &format!("/preview/{stream}.jpg")).await;
        assert_eq!(route.status, 200);
        assert_eq!(route.body, live.body);
        assert_eq!(route.header("etag"), live.header("etag"));
        assert_eq!(route.header("cache-control"), live.header("cache-control"));
        // A conditional request needs no body.
        let etag = live.header("etag").unwrap();
        let c = get_with(
            f.addr,
            &format!("/{stream}/preview.jpg"),
            &[("If-None-Match", etag)],
        )
        .await;
        assert_eq!(c.status, 304, "{stream}");
    }
    assert_eq!(
        f.decodes(),
        0,
        "the live picture is not an archive thumbnail"
    );

    // The archive routes are not the live picture.
    let r = get(f.addr, "/dvr/news/preview.jpg").await;
    assert_eq!(r.status, 404);
    // A stream without a preview output and an unknown stream have no picture.
    let r = get(f.addr, "/bare/preview.jpg").await;
    assert_eq!(r.status, 404);
    assert!(r.text().starts_with("preview_disabled"), "{}", r.text());
    let r = get(f.addr, "/nosuch/preview.jpg").await;
    assert_ne!(r.header("content-type"), Some("image/jpeg"));
    assert!(!r.body.starts_with(&[0xFF, 0xD8]));
    // The picture of a time is still the archive's.
    let r = get(f.addr, &format!("/news/{}-preview.jpg", f.at(8))).await;
    assert_eq!(r.body, FAKE_JPEG);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_flussonic_live_picture_goes_through_the_access_gate_of_the_stream() {
    let f = fixture("live-access", Duration::ZERO, None).await;
    let denied = get(f.addr, "/closed/preview.jpg").await;
    assert_eq!(denied.status, 401, "{}", denied.text());
    assert_eq!(get(f.addr, "/preview/closed.jpg").await.status, 401);
    let token = "tok-closed";
    let r = get(f.addr, &format!("/closed/preview.jpg?token={token}")).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.body, LIVE_JPEG);
    // The token of another stream does not open it, as for the preview route.
    let other = "tok-news";
    let r = get(f.addr, &format!("/closed/preview.jpg?token={other}")).await;
    assert_eq!(r.status, 403);
    let route = get(f.addr, &format!("/preview/closed.jpg?token={other}")).await;
    assert_eq!(route.status, 403);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_thumbnail_track_lists_the_recorded_times() {
    let f = fixture("vtt", Duration::ZERO, None).await;
    let from = f.at(0);
    let r = get(f.addr, &format!("/dvr/news/thumbnails-{from}-120.vtt")).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.header("content-type"), Some("text/vtt; charset=utf-8"));
    let text = r.text();
    assert!(text.starts_with("WEBVTT\n\n"));
    assert!(text.contains(&format!(
        "00:00:00.000 --> 00:00:05.000\n{from}-preview.jpg\n"
    )));
    // 0..48 s recorded, 48..108 s a hole, 108..120 s recorded again: 10 + 2 cues.
    assert_eq!(text.matches("-preview.jpg").count(), 10 + 2);
    assert!(!text.contains(&format!("{}-preview.jpg", from + 50)));
    assert!(text.contains(&format!("{}-preview.jpg", from + 110)));

    // The query (a token) travels along to the picture addresses.
    let r = get(f.addr, &format!("/news/thumbnails-{from}-30.vtt?a=b")).await;
    assert!(r.text().contains(&format!("{from}-preview.jpg?a=b\n")));
    // Nothing recorded, and a range longer than max_clip_h.
    assert_eq!(
        get(
            f.addr,
            &format!("/dvr/news/thumbnails-{}-50.vtt", from + 50)
        )
        .await
        .status,
        404
    );
    assert_eq!(
        get(f.addr, &format!("/dvr/news/thumbnails-{from}-3601.vtt"))
            .await
            .status,
        400
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn access_is_decided_as_for_the_archive() {
    let f = fixture("access", Duration::ZERO, None).await;
    for file in [
        format!("{}-preview.jpg", f.at(8)),
        format!("{}-preview.mp4", f.at(12)),
        format!("thumbnails-{}-60.vtt", f.at(0)),
    ] {
        let denied = get(f.addr, &format!("/dvr/locked/{file}")).await;
        assert_eq!(denied.status, 401, "{file}");
        let token = "tok-locked";
        let r = get(f.addr, &format!("/dvr/locked/{file}?token={token}")).await;
        assert_eq!(r.status, 200, "{file}: {}", r.text());
        // The token of another stream does not open it.
        let other = "tok-news";
        let r = get(f.addr, &format!("/dvr/locked/{file}?token={other}")).await;
        assert_eq!(r.status, 403, "{file}");
    }
    // A refused client costs no decode.
    assert_eq!(f.decodes(), 1);
    // The redirect carries the token along.
    let token = "tok-locked";
    let q = format!("token={token}");
    let r = get(f.addr, &format!("/dvr/locked/{}-preview.mp4?{q}", f.at(15))).await;
    assert_eq!(r.status, 302);
    assert_eq!(
        r.header("location"),
        Some(format!("/dvr/locked/{}-preview.mp4?{q}", f.at(12)).as_str())
    );
}

/// With the real `ffmpeg` and `ffprobe` (skipped when they are not installed): the JPEG decodes
/// at the thumbnail width and the MP4 opens as one frame.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn real_ffmpeg_decodes_the_jpeg_and_ffprobe_opens_the_mp4() {
    let runtime = PreviewRuntime::default();
    if !runtime.available() {
        eprintln!("ffmpeg not installed, skipping");
        return;
    }
    let f = fixture("real", Duration::ZERO, Some(runtime)).await;
    let r = get(f.addr, &format!("/dvr/news/{}-preview.jpg", f.at(8))).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert!(gammity_output::preview::is_jpeg(&r.body));
    let (w, h) = gammity_output::preview::jpeg_dimensions(&r.body).unwrap();
    assert_eq!(w, 320);
    assert!(h > 0);

    let r = get(f.addr, &format!("/dvr/news/{}-preview.mp4", f.at(12))).await;
    assert_eq!(r.status, 200);
    let file = f._tmp.path().join("thumb.mp4");
    std::fs::write(&file, &r.body).unwrap();
    let out = std::process::Command::new("ffprobe")
        .args(["-v", "error", "-count_frames", "-select_streams", "v:0"])
        .args([
            "-show_entries",
            "stream=codec_name,nb_read_frames",
            "-of",
            "csv=p=0",
        ])
        .arg(&file)
        .output();
    match out {
        Ok(out) => {
            assert!(out.status.success());
            assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "h264,1");
        }
        Err(_) => eprintln!("ffprobe not installed, skipping the MP4 check"),
    }
}
