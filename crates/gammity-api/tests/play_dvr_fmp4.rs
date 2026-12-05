//! The archive as fMP4 (AD-68, task 16.2) with a real server on a loopback port: a synthetic
//! archive of remuxable segments (the ffmpeg fixture, looped) with a gap and a decoder
//! configuration change -> the play router -> raw HTTP requests.
//!
//! The manifests and playlists of the closed range are compared with golden files in
//! `tests/golden/` (regenerate with `UPDATE_GOLDEN=1 cargo test -p gammity-api --test
//! play_dvr_fmp4` and review the diff). The MP4 export is checked with ffprobe when it is
//! installed (`E2E_REQUIRE=all` or `ffprobe` makes a missing ffprobe a failure).

#![allow(clippy::unwrap_used, clippy::needless_pass_by_value, clippy::panic)]

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::body::Bytes;
use gammity_api::auth::PolicyDecider;
use gammity_api::{PlayState, router_with_play, serve_router};
use gammity_config::ConfigStore;
use gammity_core::{
    SessionProtocol, SessionRegistry, SourceRegistry, Supervisor, SupervisorConfig, TaskTracker,
};
use gammity_dvr::testing::TempDir;
use gammity_dvr::{
    ArchiveRemuxer, DvrConfig, DvrHandle, DvrManager, PushOutcome, RetentionConfig, SegmentData,
};
use gammity_output::PlayRegistry;
use gammity_output::testing::{ffprobe_available, run_ffprobe};
use gammity_segment::mp4check::{
    check_file, check_fragment, check_fragment_protection, check_init, check_init_protection,
};
use gammity_segment::testing::looped;
use gammity_segment::{Cutter, CutterConfig, Segment};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;

const WAIT: Duration = Duration::from_secs(30);
/// 2026-11-30T12:00:00Z: the closed range of the goldens.
const T0: i64 = 1_796_040_000_000;
const PASS_90K: u64 = 50 * 3600;
const KID: &str = "0123456789abcdef0123456789abcdef";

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

async fn request(addr: SocketAddr, method: &str, path: &str) -> Reply {
    let mut s = TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: test\r\nUser-Agent: fmp4-test/1.0\r\nConnection: close\r\n\r\n"
    );
    s.write_all(req.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    tokio::time::timeout(WAIT, s.read_to_end(&mut raw))
        .await
        .expect("response")
        .unwrap();
    let end = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let head = String::from_utf8_lossy(&raw[..end]).into_owned();
    let status = head.split_whitespace().nth(1).unwrap().parse().unwrap();
    let mut body = raw[end + 4..].to_vec();
    if head
        .to_ascii_lowercase()
        .contains("transfer-encoding: chunked")
    {
        body = dechunk(&body);
    }
    Reply { status, head, body }
}

fn dechunk(mut raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(i) = raw.windows(2).position(|w| w == b"\r\n") {
        let n = usize::from_str_radix(std::str::from_utf8(&raw[..i]).unwrap().trim(), 16).unwrap();
        if n == 0 {
            break;
        }
        out.extend_from_slice(&raw[i + 2..i + 2 + n]);
        raw = &raw[i + 2 + n + 2..];
    }
    out
}

async fn get(addr: SocketAddr, path: &str) -> Reply {
    request(addr, "GET", path).await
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

fn config() -> String {
    format!(
        r#"{{
  "version": 1,
  "drm": {{ "providers": [{{ "id": "test", "type": "static",
      "keys": [{{ "key_id": "{KID}", "key": "00112233445566778899aabbccddeeff" }}] }}] }},
  "streams": [
    {{ "id": "news", "dvr": {{ "retention_h": 1, "segment_s": 1, "max_clip_h": 1, "max_event_h": 1 }},
      "inputs": [{{ "id": "i", "type": "udp", "address": "239.0.0.1", "port": 5000 }}] }},
    {{ "id": "live", "dvr": {{ "retention_h": 1, "segment_s": 1 }},
      "inputs": [{{ "id": "i", "type": "udp", "address": "239.0.0.1", "port": 5001 }}] }},
    {{ "id": "enc", "dvr": {{ "retention_h": 1, "segment_s": 1,
        "encryption": {{ "method": "aes-128", "rotate_s": 600 }} }},
      "inputs": [{{ "id": "i", "type": "udp", "address": "239.0.0.1", "port": 5002 }}] }},
    {{ "id": "drm", "dvr": {{ "retention_h": 1, "segment_s": 1 }},
      "inputs": [{{ "id": "i", "type": "udp", "address": "239.0.0.1", "port": 5003 }}],
      "outputs": [{{ "id": "dash", "type": "dash", "drm": {{ "provider": "test" }} }},
        {{ "id": "hls", "type": "hls", "container": "fmp4",
           "drm": {{ "provider": "test", "scheme": "cbcs" }} }}] }},
    {{ "id": "dashonly", "dvr": {{ "retention_h": 1, "segment_s": 1 }},
      "inputs": [{{ "id": "i", "type": "udp", "address": "239.0.0.1", "port": 5005 }}],
      "outputs": [{{ "id": "dash", "type": "dash", "drm": {{ "provider": "test" }} }}] }},
    {{ "id": "opened", "dvr": {{ "retention_h": 1, "segment_s": 1, "allow_clear": true }},
      "inputs": [{{ "id": "i", "type": "udp", "address": "239.0.0.1", "port": 5006 }}],
      "outputs": [{{ "id": "dash", "type": "dash", "drm": {{ "provider": "test" }} }}] }},
    {{ "id": "big", "dvr": {{ "retention_h": 1, "segment_s": 1 }},
      "inputs": [{{ "id": "i", "type": "udp", "address": "239.0.0.1", "port": 5007 }}] }},
    {{ "id": "mpeg2", "dvr": {{ "retention_h": 1, "segment_s": 1 }},
      "inputs": [{{ "id": "i", "type": "udp", "address": "239.0.0.1", "port": 5004 }}] }}
  ]
}}"#
    )
}

fn fixture_file(name: &str) -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name);
    std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// The fixture looped `passes` times, cut in segments of about one second.
fn cut(name: &str, passes: u64) -> Vec<Segment> {
    let data = looped(&fixture_file(name), passes, PASS_90K, 0);
    let mut cutter = Cutter::new(CutterConfig::new(Duration::from_secs(1)));
    let start = Instant::now();
    let mut out = Vec::new();
    for (i, chunk) in data.chunks(1316).enumerate() {
        cutter.push(
            &Bytes::copy_from_slice(chunk),
            start + Duration::from_millis(i as u64),
            &mut out,
        );
    }
    out
}

/// Another SPS `level_idc` from here on: another decoder configuration, the same timeline.
fn change_level(seg: &Segment) -> Vec<Bytes> {
    let mut data = seg.to_vec();
    let mut at = 0;
    while let Some(i) = data[at..].windows(4).position(|w| w == [0, 0, 1, 0x67]) {
        let level = at + i + 6;
        data[level] = 0x1F;
        at = level;
    }
    vec![Bytes::from(data)]
}

/// Records `segments` from wall-clock time `t0`: a 30 s hole before segment `hole` (the
/// timestamps go on), another decoder configuration from segment `change` on. Returns the
/// start of every segment.
fn record(
    manager: &DvrManager,
    name: &str,
    segments: &[Segment],
    t0: i64,
    hole: usize,
    change: usize,
) -> Vec<i64> {
    let h = manager
        .open_archive(name, RetentionConfig::default())
        .unwrap();
    let mut t = t0;
    let mut starts = Vec::new();
    for (i, s) in segments.iter().enumerate() {
        if i == hole {
            t += 30_000;
        }
        let parts = if i >= change {
            change_level(s)
        } else {
            s.parts.clone()
        };
        let mut data = SegmentData::new(parts, s.duration_90k);
        data.start_pts = s.start_pts;
        data.keyframe = s.keyframe;
        data.discontinuity = s.discontinuity;
        assert_eq!(h.push(data, t), PushOutcome::Queued);
        starts.push(t);
        t += i64::try_from(s.duration_90k / 90).unwrap();
    }
    h.flush().unwrap();
    starts
}

struct Fixture {
    _tmp: TempDir,
    addr: SocketAddr,
    manager: Arc<DvrManager>,
    sessions: SessionRegistry,
    /// Segment starts of the archive `news` (the goldens).
    news: Vec<i64>,
    /// Segment starts of the archive `live` (recent).
    live: Vec<i64>,
    cancel: CancellationToken,
    play: PlayState,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.cancel.cancel();
        self.manager.shutdown();
    }
}

async fn fixture(tag: &str) -> Fixture {
    fixture_with(tag, None).await
}

async fn fixture_with(
    tag: &str,
    decider: Option<Arc<dyn gammity_core::access::AccessDecider>>,
) -> Fixture {
    let tmp = TempDir::new(tag);
    let config_path = tmp.path().join("gammity.json");
    std::fs::write(&config_path, config()).unwrap();
    let store = ConfigStore::open(&config_path).unwrap();
    let mut cfg = DvrConfig::new(tmp.path().join("dvr"));
    cfg.background = false;
    let manager = Arc::new(DvrManager::new(cfg).unwrap());
    let segs = cut("h264_aac_spts.ts", 12);
    assert!(segs.len() >= 21, "{} segments", segs.len());
    let segs = &segs[..21];
    // The closed range: 8 segments, a hole, 6 segments, then 7 with another SPS.
    let news = record(&manager, "news", segs, T0, 8, 14);
    record(&manager, "drm", segs, T0, 8, 14);
    record(&manager, "dashonly", segs, T0, 8, 14);
    record(&manager, "opened", segs, T0, 8, 14);
    record(&manager, "enc", segs, T0, 8, 14);
    record(
        &manager,
        "mpeg2",
        &cut("mpeg2_mp2_spts.ts", 3),
        T0,
        usize::MAX,
        usize::MAX,
    );
    // A recent archive that ended a minute ago, for the growing forms.
    let live_t0 = (now_ms() - 21_000 - 30_000 - 60_000) / 1000 * 1000;
    let live = record(&manager, "live", segs, live_t0, 8, 14);
    let handle = DvrHandle::new();
    handle.set(Some(Arc::clone(&manager)));
    let sessions = SessionRegistry::new();
    sessions
        .access()
        .set(decider.unwrap_or_else(|| Arc::new(PolicyDecider::new(store.clone()))));
    let play = PlayRegistry::new(sessions.clone());
    play.drm().configure(&store.effective());
    play.hls_keys()
        .set_deriver(Arc::new(gammity_segment::KeyDeriver::from_secret([7; 32])));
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
        let app = router_with_play(Some(state.clone()));
        tokio::spawn(async move {
            let _ = serve_router(listener, cancel, app).await;
        });
    }
    Fixture {
        _tmp: tmp,
        addr,
        manager,
        sessions,
        news,
        live,
        cancel,
        play: state,
    }
}

fn golden(name: &str, actual: &str) {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden")
        .join(name);
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, actual).unwrap();
    }
    let want = std::fs::read_to_string(&path).unwrap_or_else(|_| {
        panic!(
            "{} is missing; run UPDATE_GOLDEN=1 cargo test -p gammity-api --test play_dvr_fmp4",
            path.display()
        )
    });
    assert_eq!(actual, want, "{name} differs from its golden file");
}

/// The values of `attr="..."` in `text`, in order.
fn attrs(text: &str, attr: &str) -> Vec<String> {
    let key = format!("{attr}=\"");
    text.match_indices(&key)
        .map(|(i, _)| {
            let rest = &text[i + key.len()..];
            rest[..rest.find('"').unwrap()].to_owned()
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn closed_range_manifests_match_their_goldens() {
    let f = fixture("fmp4-golden").await;
    let from = T0 / 1000;
    let mpd = get(f.addr, &format!("/dvr/news/index-{from}-60.mpd")).await;
    assert_eq!(mpd.status, 200, "{}", mpd.text());
    assert_eq!(mpd.header("content-type"), Some("application/dash+xml"));
    let text = mpd.text();
    // Three periods: the start, after the gap, from the new decoder configuration.
    assert_eq!(text.matches("<Period ").count(), 3, "{text}");
    assert!(text.contains("type=\"static\""));
    golden("dvr_fmp4_vod.mpd", &text);
    // The alias spelling and the Flussonic directory answer the same.
    assert_eq!(
        get(f.addr, &format!("/dvr/news/archive-{from}-60.mpd"))
            .await
            .body,
        mpd.body
    );
    assert_eq!(
        get(f.addr, &format!("/news/index-{from}-60.mpd"))
            .await
            .body,
        mpd.body
    );

    let master = get(f.addr, &format!("/dvr/news/index-{from}-60.fmp4.m3u8")).await;
    assert_eq!(master.status, 200, "{}", master.text());
    golden("dvr_fmp4_vod_master.m3u8", &master.text());
    let query = get(
        f.addr,
        &format!("/dvr/news/index-{from}-60.m3u8?container=fmp4"),
    )
    .await;
    assert_eq!(
        query.text(),
        master
            .text()
            .replace(".fmp4.m3u8\n", ".fmp4.m3u8?container=fmp4\n")
            .replace(".fmp4.m3u8\"", ".fmp4.m3u8?container=fmp4\"")
    );
    let video = get(
        f.addr,
        &format!("/dvr/news/video.hls/index-{from}-60.fmp4.m3u8"),
    )
    .await;
    assert_eq!(video.status, 200, "{}", video.text());
    let vt = video.text();
    assert_eq!(vt.matches("#EXT-X-DISCONTINUITY\n").count(), 2, "{vt}");
    assert_eq!(vt.matches("#EXT-X-MAP:").count(), 3, "{vt}");
    golden("dvr_fmp4_vod_video.m3u8", &vt);
    let audio = get(
        f.addr,
        &format!("/dvr/news/audio0.hls/index-{from}-60.fmp4.m3u8"),
    )
    .await;
    assert_eq!(audio.status, 200);
    assert_eq!(
        get(
            f.addr,
            &format!("/dvr/news/audio1.hls/index-{from}-60.fmp4.m3u8")
        )
        .await
        .status,
        404
    );
    // The TS playlist of the range is unchanged by all this.
    let ts = get(f.addr, &format!("/dvr/news/index-{from}-60.m3u8")).await;
    assert!(ts.text().contains(&format!("{}.ts", f.news[0])));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fragments_are_valid_continuous_and_the_same_on_every_node() {
    let f = fixture("fmp4-frags").await;
    let from = T0 / 1000;
    let mpd = get(f.addr, &format!("/dvr/news/index-{from}-60.mpd"))
        .await
        .text();
    let media = attrs(&mpd, "media");
    let inits = attrs(&mpd, "sourceURL");
    assert_eq!(inits.len(), 6, "two tracks in three periods");
    assert_eq!(media.len(), 2 * f.news.len());
    for init in &inits {
        let r = get(f.addr, &format!("/dvr/news/{init}")).await;
        assert_eq!(r.status, 200, "{init}");
        let info = check_init(&r.body).unwrap();
        assert_eq!(
            r.header("content-type"),
            Some(if info.handler == "vide" {
                "video/mp4"
            } else {
                "audio/mp4"
            })
        );
    }
    let reader = f.manager.reader("news").unwrap();
    let other = ArchiveRemuxer::default();
    let mut ends: Option<u64> = None;
    for (n, uri) in media.iter().filter(|u| u.starts_with("video/")).enumerate() {
        let r = get(f.addr, &format!("/dvr/news/{uri}")).await;
        assert_eq!(r.status, 200, "{uri}");
        assert_eq!(r.header("cache-control"), Some("max-age=86400, immutable"));
        let info = check_fragment(&r.body).unwrap();
        // Back to back within a period (the gap and the configuration change start new ones).
        if n != 8
            && n != 14
            && let Some(end) = ends
        {
            assert_eq!(info.base_time, end, "{uri}");
        }
        ends = Some(info.base_time + info.duration());
        // Again, and from a remuxer of its own (another node): the same bytes.
        assert_eq!(get(f.addr, &format!("/dvr/news/{uri}")).await.body, r.body);
        let meta = reader.segment_at(f.news[n]).unwrap().unwrap();
        let seg = other.segment(&reader, meta, None).await.unwrap();
        assert_eq!(seg.fragment("video").unwrap().data.to_vec(), r.body);
    }
    // Unknown segments and tracks.
    assert_eq!(
        get(f.addr, &format!("/dvr/news/video/{}.m4s", f.news[0] + 1))
            .await
            .status,
        404
    );
    assert_eq!(
        get(f.addr, &format!("/dvr/news/audio3/{}.m4s", f.news[0]))
            .await
            .status,
        404
    );
    assert_eq!(
        get(f.addr, &format!("/dvr/news/subs/{}.m4s", f.news[0]))
            .await
            .status,
        404
    );
    // HEAD: the headers only.
    let r = request(
        f.addr,
        "HEAD",
        &format!("/dvr/news/video/{}.m4s", f.news[1]),
    )
    .await;
    assert_eq!(r.status, 200);
    assert!(r.body.is_empty());
    // The viewer counts as one DASH session of the output `dvr`.
    let dash: Vec<_> = f
        .sessions
        .list()
        .into_iter()
        .filter(|s| s.protocol() == SessionProtocol::Dash)
        .collect();
    assert_eq!(dash.len(), 1);
    assert_eq!(dash[0].output().as_str(), "dvr");
}

/// Whether ffprobe runs; `E2E_REQUIRE` makes a missing one a failure.
fn ffprobe_or_skip() -> bool {
    if ffprobe_available() {
        return true;
    }
    let required = std::env::var("E2E_REQUIRE").unwrap_or_default();
    assert!(
        !(required == "all" || required.split(',').any(|t| t == "ffprobe")),
        "required tool ffprobe is not available (E2E_REQUIRE={required})"
    );
    eprintln!("SKIPPED: ffprobe is not available");
    false
}

fn ffprobe_duration(tmp: &TempDir, name: &str, data: &[u8]) -> f64 {
    let path = tmp.path().join(name);
    std::fs::write(&path, data).unwrap();
    let out = run_ffprobe(
        &[
            "-v",
            "error",
            "-show_entries",
            "format=duration",
            "-of",
            "csv=p=0",
            path.to_str().unwrap(),
        ],
        Duration::from_secs(20),
    )
    .expect("ffprobe runs");
    out.trim()
        .parse()
        .unwrap_or_else(|_| panic!("ffprobe said {out:?}"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mp4_exports_are_whole_files() {
    let f = fixture("fmp4-mp4").await;
    let from = T0 / 1000;
    let reader = f.manager.reader("news").unwrap();
    let metas = reader.segments(T0, T0 + 8_000).unwrap();
    let want_s: f64 = metas.iter().map(|m| m.duration_secs()).sum();
    let path = format!("/dvr/news/archive-{from}-8.mp4");

    let head = request(f.addr, "HEAD", &path).await;
    assert_eq!(head.status, 200);
    assert_eq!(head.header("content-type"), Some("video/mp4"));
    assert_eq!(
        head.header("content-disposition"),
        Some(format!("attachment; filename=\"news-{from}-8.mp4\"").as_str())
    );

    let frag = get(f.addr, &path).await;
    assert_eq!(frag.status, 200);
    let info = check_file(&frag.body).unwrap();
    assert!(info.fragmented);
    assert_eq!(info.tracks.len(), 2);
    let video = &info.tracks[0];
    assert_eq!(video.handler, "vide");
    let got_s = video.duration as f64 / f64::from(video.timescale);
    assert!((got_s - want_s).abs() < 0.05, "{got_s} vs {want_s}");
    // Determinism: the same file again.
    assert_eq!(get(f.addr, &path).await.body, frag.body);

    for p in [
        format!("{path}?faststart=1"),
        format!("/dvr/news/archive-{from}-8.faststart.mp4"),
    ] {
        let prog = get(f.addr, &p).await;
        assert_eq!(prog.status, 200);
        let info = check_file(&prog.body).unwrap();
        assert!(!info.fragmented);
        assert!(info.moov_first);
        let video = &info.tracks[0];
        let got_s = video.duration as f64 / f64::from(video.timescale);
        assert!((got_s - want_s).abs() < 0.05, "{got_s} vs {want_s}");
        assert_eq!(info.tracks[1].handler, "soun");
    }
    let prog = get(f.addr, &format!("{path}?faststart=1")).await.body;

    // Over the gap: the hole takes no time; the export ends where the configuration changes.
    let all = get(f.addr, &format!("/dvr/news/archive-{from}-60.mp4")).await;
    let info = check_file(&all.body).unwrap();
    let first_two_runs: f64 = reader
        .segments(T0, T0 + 60_000)
        .unwrap()
        .iter()
        .take(14)
        .map(|m| m.duration_secs())
        .sum();
    let got_s = info.tracks[0].duration as f64 / f64::from(info.tracks[0].timescale);
    assert!(
        (got_s - first_two_runs).abs() < 0.05,
        "{got_s} vs {first_two_runs}"
    );

    if ffprobe_or_skip() {
        let tmp = TempDir::new("fmp4-ffprobe");
        let d = ffprobe_duration(&tmp, "frag.mp4", &frag.body);
        assert!(
            (d - want_s).abs() < 0.15,
            "fragmented: ffprobe {d} vs {want_s}"
        );
        let d = ffprobe_duration(&tmp, "prog.mp4", &prog);
        assert!(
            (d - want_s).abs() < 0.15,
            "progressive: ffprobe {d} vs {want_s}"
        );
    }
    // Over the limits: the TS export's rules.
    assert_eq!(
        get(f.addr, &format!("/dvr/news/archive-{from}-3601.mp4"))
            .await
            .status,
        400
    );
    assert_eq!(
        get(f.addr, &format!("/dvr/mpeg2/archive-{from}-8.mp4"))
            .await
            .status,
        503
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn growing_manifests_are_dynamic_and_keep_their_periods() {
    let f = fixture("fmp4-live").await;
    let from = f.live[0] / 1000;
    let r = get(f.addr, &format!("/dvr/live/index-{from}-now.mpd")).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let text = r.text();
    assert!(text.contains("type=\"dynamic\""));
    assert!(text.contains("availabilityStartTime=\"1970-01-01T00:00:00.000Z\""));
    assert_eq!(text.matches("<Period ").count(), 3);
    assert_eq!(
        attrs(&text, "media").len(),
        2 * f.live.len(),
        "every segment is listed"
    );
    // The first period starts at its wall-clock time.
    let starts = attrs(&text, "start");
    assert_eq!(starts[0], format!("PT{}S", f.live[0] / 1000));
    assert_eq!(
        get(f.addr, &format!("/dvr/live/timeshift_abs-{from}.mpd"))
            .await
            .status,
        200
    );

    // A sliding window: five segments, the first period named by the start of its run.
    // The window follows the clock, so it moves on between the requests below (by seconds on
    // a loaded machine). It ends in segment 13 at first: segments 9 to 13, one period of the
    // run that starts at segment 8 (after the hole). Until it reaches segment 18 (segments
    // 14 to 20 have another decoder configuration, a period of their own), its first period
    // is still that run's, named by segment 8: about four seconds of slack.
    let delay = (now_ms() - f.live[13]) / 1000;
    let path = format!("/dvr/live/timeshift_rel-{delay}.mpd");
    let a = get(f.addr, &path).await.text();
    let media = attrs(&a, "media");
    assert_eq!(media.len(), 2 * 5, "{a}");
    let ids = attrs(&a, "id");
    assert!(ids.contains(&format!("p{}", f.live[8])), "{ids:?}");
    assert!(a.contains(&format!(
        "availabilityStartTime=\"{}",
        start_of_epoch_plus(delay)
    )));
    // HLS-fMP4 of the same window.
    let m = get(
        f.addr,
        &format!("/dvr/live/timeshift_rel-{delay}.fmp4.m3u8"),
    )
    .await;
    assert_eq!(m.status, 200);
    let v = get(
        f.addr,
        &format!("/dvr/live/video.hls/timeshift_rel-{delay}.fmp4.m3u8"),
    )
    .await;
    let vt = v.text();
    assert!(!vt.contains("ENDLIST"));
    assert!(
        vt.contains(&format!("#EXT-X-MAP:URI=\"init-{}.mp4\"", f.live[8])),
        "{vt}"
    );
}

/// A sliding window that moves across a change of the decoder configuration inside one run
/// (segments 8..14 one SPS, 14..21 another) keeps the names of its periods: the period of the
/// new configuration stays `p<live[14]>` (and `init-<live[14]>`) after segment 14 has left
/// the window.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sliding_windows_keep_their_periods_across_a_configuration_change() {
    let f = fixture("fmp4-slide").await;
    let names = [f.live[8], f.live[14]];
    let newest = (now_ms() - f.live[20]) / 1000;
    let oldest = (now_ms() - f.live[12]) / 1000;
    for delay in newest..=oldest {
        let mpd = get(f.addr, &format!("/dvr/live/timeshift_rel-{delay}.mpd")).await;
        assert_eq!(mpd.status, 200, "{}", mpd.text());
        let mpd = mpd.text();
        let ids = attrs(&mpd, "id");
        let periods: Vec<&String> = ids.iter().filter(|i| i.starts_with('p')).collect();
        assert!(!periods.is_empty(), "{mpd}");
        for id in periods {
            assert!(
                names.iter().any(|n| *id == format!("p{n}")),
                "delay {delay}: period {id} is not named after the start of its configuration\n{mpd}"
            );
        }
        let hls = get(
            f.addr,
            &format!("/dvr/live/video.hls/timeshift_rel-{delay}.fmp4.m3u8"),
        )
        .await;
        assert_eq!(hls.status, 200, "{}", hls.text());
        let hls = hls.text();
        let maps: Vec<&str> = hls
            .lines()
            .filter(|l| l.starts_with("#EXT-X-MAP:"))
            .collect();
        assert!(!maps.is_empty(), "{hls}");
        for map in maps {
            assert!(
                names
                    .iter()
                    .any(|n| *map == format!("#EXT-X-MAP:URI=\"init-{n}.mp4\"")),
                "delay {delay}: {map} is not named after the start of its configuration\n{hls}"
            );
        }
    }
}

fn start_of_epoch_plus(secs: i64) -> String {
    let t = UNIX_EPOCH + Duration::from_secs(u64::try_from(secs).unwrap());
    gammity_segment::mpd::xs_datetime(t)[..19].to_owned()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn protected_archives_are_never_served_clear() {
    let f = fixture("fmp4-drm").await;
    let from = T0 / 1000;
    // AES-128 for the TS forms, no DRM: the fMP4 forms are refused, the TS forms work.
    for p in [
        format!("/dvr/enc/index-{from}-60.mpd"),
        format!("/dvr/enc/index-{from}-60.fmp4.m3u8"),
        format!("/dvr/enc/video/{}.m4s", f.news[1]),
    ] {
        assert_eq!(get(f.addr, &p).await.status, 403, "{p}");
    }
    assert_eq!(
        get(f.addr, &format!("/dvr/enc/index-{from}-60.m3u8"))
            .await
            .status,
        200
    );

    // DRM on a DASH output: the same keys, ContentProtection, encrypted fragments.
    let mpd = get(f.addr, &format!("/dvr/drm/index-{from}-60.mpd"))
        .await
        .text();
    assert!(
        mpd.contains("cenc:default_KID=\"01234567-89ab-cdef-0123-456789abcdef\""),
        "{mpd}"
    );
    let init = get(f.addr, &format!("/dvr/drm/video/init-{}.mp4", f.news[0])).await;
    let p = check_init_protection(&init.body)
        .unwrap()
        .expect("protected");
    assert_eq!(p.scheme, "cenc");
    let frag = get(f.addr, &format!("/dvr/drm/video/{}.m4s", f.news[1])).await;
    // 16-byte per-sample IVs.
    check_fragment_protection(&frag.body, 16).unwrap();
    let clear = get(f.addr, &format!("/dvr/news/video/{}.m4s", f.news[1])).await;
    assert_ne!(frag.body, clear.body);
    assert_eq!(
        get(f.addr, &format!("/dvr/drm/video/{}.m4s", f.news[1]))
            .await
            .body,
        frag.body
    );
    // HLS-fMP4 with the DRM of the HLS output: `cbcs`, its own files.
    let hls = get(
        f.addr,
        &format!("/dvr/drm/video.hls/index-{from}-60.fmp4.m3u8"),
    )
    .await
    .text();
    assert!(hls.contains("#EXT-X-KEY:METHOD=SAMPLE-AES,"), "{hls}");
    let init = get(
        f.addr,
        &format!("/dvr/drm/video.hls/init-{}.mp4", f.news[0]),
    )
    .await;
    let p = check_init_protection(&init.body)
        .unwrap()
        .expect("protected");
    assert_eq!(p.scheme, "cbcs");
    let hfrag = get(f.addr, &format!("/dvr/drm/video.hls/{}.m4s", f.news[1])).await;
    check_fragment_protection(&hfrag.body, 0).unwrap();
    assert_ne!(hfrag.body, frag.body);

    // A stream with a DRM output: no clear form of its archive, unless allow_clear.
    for p in [
        format!("/dvr/drm/index-{from}-60.m3u8"),
        format!("/dvr/drm/{}.ts", f.news[1]),
        format!("/dvr/drm/archive-{from}-8.ts"),
        format!("/dvr/drm/archive-{from}-8.mp4"),
        "/dvr/drm/timeshift_rel-30.ts".to_owned(),
        // DRM on DASH only: the HLS-fMP4 forms would be clear.
        format!("/dvr/dashonly/index-{from}-60.fmp4.m3u8"),
        format!("/dvr/dashonly/video.hls/{}.m4s", f.news[1]),
    ] {
        let r = get(f.addr, &p).await;
        assert_eq!(r.status, 403, "{p}");
        assert!(r.text().starts_with("drm_protected"), "{p}: {}", r.text());
    }
    assert_eq!(
        get(f.addr, &format!("/dvr/dashonly/index-{from}-60.mpd"))
            .await
            .status,
        200
    );
    for p in [
        format!("/dvr/opened/index-{from}-60.m3u8"),
        format!("/dvr/opened/archive-{from}-8.mp4"),
        format!("/dvr/opened/index-{from}-60.fmp4.m3u8"),
    ] {
        assert_eq!(get(f.addr, &p).await.status, 200, "{p}");
    }

    // A link peer gets the clear forms (it protects them itself).
    let r = f
        .play
        .serve_dvr_peer(
            "drm",
            &format!("index-{from}-60.mpd"),
            "peer-a",
            0,
            4,
            &axum::http::Method::GET,
            &axum::http::HeaderMap::new(),
        )
        .await;
    assert_eq!(r.status(), 200);
    let body = axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap();
    assert!(!String::from_utf8_lossy(&body).contains("ContentProtection"));

    // MPEG-2 video has no fMP4 form.
    let r = get(f.addr, &format!("/dvr/mpeg2/index-{from}-60.mpd")).await;
    assert_eq!(r.status, 503);
    assert!(r.text().contains("unsupported codec"), "{}", r.text());
}

/// Admits only `protocol`.
#[derive(Debug)]
struct OnlyProtocol(gammity_core::access::AccessProtocol);

#[async_trait::async_trait]
impl gammity_core::access::AccessDecider for OnlyProtocol {
    async fn decide(
        &self,
        request: &gammity_core::access::AccessRequest,
    ) -> gammity_core::access::Decision {
        if request.protocol == self.0 {
            gammity_core::access::Decision::allow(None)
        } else {
            gammity_core::access::Decision::forbidden("not this protocol")
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn each_form_is_admitted_with_its_own_protocol() {
    use gammity_core::access::AccessProtocol;
    let from = T0 / 1000;
    // HLS only: the whole HLS-fMP4 form plays (playlists and the `.hls` track files), DASH
    // does not.
    let f = fixture_with(
        "fmp4-hls-only",
        Some(Arc::new(OnlyProtocol(AccessProtocol::Hls))),
    )
    .await;
    let master = get(f.addr, &format!("/dvr/news/index-{from}-60.fmp4.m3u8")).await;
    assert_eq!(master.status, 200);
    let media = get(
        f.addr,
        &format!("/dvr/news/video.hls/index-{from}-60.fmp4.m3u8"),
    )
    .await;
    assert_eq!(media.status, 200);
    let uri = media
        .text()
        .lines()
        .find(|l| l.ends_with(".m4s"))
        .unwrap()
        .to_owned();
    assert_eq!(
        get(f.addr, &format!("/dvr/news/video.hls/{uri}"))
            .await
            .status,
        200
    );
    assert_eq!(
        get(f.addr, &format!("/dvr/news/index-{from}-60.mpd"))
            .await
            .status,
        403
    );
    assert_eq!(
        get(f.addr, &format!("/dvr/news/video/{uri}")).await.status,
        403
    );
    // The viewer is one HLS session.
    assert!(
        f.sessions
            .list()
            .iter()
            .all(|s| s.protocol() == SessionProtocol::Hls)
    );
    drop(f);
    // DASH only: the manifest and its track files, not the HLS playlists.
    let f = fixture_with(
        "fmp4-dash-only",
        Some(Arc::new(OnlyProtocol(AccessProtocol::Dash))),
    )
    .await;
    assert_eq!(
        get(f.addr, &format!("/dvr/news/index-{from}-60.mpd"))
            .await
            .status,
        200
    );
    assert_eq!(
        get(f.addr, &format!("/dvr/news/video/{}.m4s", f.news[0]))
            .await
            .status,
        200
    );
    assert_eq!(
        get(f.addr, &format!("/dvr/news/index-{from}-60.fmp4.m3u8"))
            .await
            .status,
        403
    );
    assert_eq!(
        get(f.addr, &format!("/dvr/news/video.hls/{}.m4s", f.news[0]))
            .await
            .status,
        403
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_manifest_over_many_periods_is_bounded() {
    let f = fixture("fmp4-periods").await;
    // 70 one-second segments, each after a hole: 70 periods.
    let segs = cut("h264_aac_spts.ts", 40);
    let t0 = T0 + 3_600_000;
    let h = f
        .manager
        .open_archive("big", RetentionConfig::default())
        .unwrap();
    let mut t = t0;
    for (i, s) in segs.iter().take(70).enumerate() {
        if i % 32 == 31 {
            // The queue of an archive holds 64 segments.
            h.flush().unwrap();
        }
        let mut data = SegmentData::new(s.parts.clone(), s.duration_90k);
        data.start_pts = s.start_pts;
        data.keyframe = s.keyframe;
        assert_eq!(h.push(data, t), PushOutcome::Queued);
        t += 10_000;
    }
    h.flush().unwrap();
    drop(h);
    let from = t0 / 1000;
    // A closed range of more than 64 periods: refused, cheaply.
    let r = get(f.addr, &format!("/dvr/big/index-{from}-800.mpd")).await;
    assert_eq!(r.status, 413, "{}", r.text());
    // 60 periods: listed, each described once (a second request remuxes nothing new).
    let path = format!("/dvr/big/index-{from}-600.mpd");
    let a = get(f.addr, &path).await;
    assert_eq!(a.status, 200);
    assert_eq!(a.text().matches("<Period ").count(), 60);
    let b = get(f.addr, &path).await;
    assert_eq!(a.body, b.body);
}

/// The demuxers of the installed ffmpeg among `dash` and `hls` (with ffprobe); empty when
/// there is none. `E2E_REQUIRE` (`all`, `ffmpeg`) makes a missing DASH demuxer a failure.
fn ffmpeg_demuxers() -> Vec<&'static str> {
    let listed = std::process::Command::new("ffmpeg")
        .args(["-hide_banner", "-demuxers"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .filter(|_| ffprobe_available())
        .unwrap_or_default();
    let found: Vec<&'static str> = ["dash", "hls"]
        .into_iter()
        .filter(|name| {
            listed
                .lines()
                .any(|l| l.split_whitespace().nth(1) == Some(*name))
        })
        .collect();
    if !found.contains(&"dash") {
        let required = std::env::var("E2E_REQUIRE").unwrap_or_default();
        assert!(
            !(required == "all" || required.split(',').any(|t| t == "ffmpeg")),
            "required tool ffmpeg (with the DASH demuxer) is not available (E2E_REQUIRE={required})"
        );
        eprintln!("SKIPPED: the DASH part (ffmpeg without the DASH demuxer)");
    }
    found
}

/// `ffmpeg -i {url} -c copy {out}`: whether it succeeded.
async fn ffmpeg_copy(url: String, out: PathBuf) -> bool {
    tokio::task::spawn_blocking(move || {
        std::process::Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-v",
                "error",
                "-y",
                "-i",
                &url,
                "-c",
                "copy",
            ])
            .arg(&out)
            .status()
            .is_ok_and(|s| s.success())
    })
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ffmpeg_copies_a_range_from_the_manifest_and_the_fmp4_playlist() {
    let demuxers = ffmpeg_demuxers();
    if demuxers.is_empty() {
        return;
    }
    let f = fixture("fmp4-ffmpeg").await;
    let from = T0 / 1000;
    let reader = f.manager.reader("news").unwrap();
    let first_run: f64 = reader
        .segments(T0, T0 + 8_000)
        .unwrap()
        .iter()
        .map(|m| m.duration_secs())
        .sum();
    let tmp = TempDir::new("fmp4-ffmpeg-out");
    for (demuxer, name, url) in [
        (
            "dash",
            "dash.mp4",
            format!("http://{}/dvr/news/index-{from}-8.mpd", f.addr),
        ),
        (
            "hls",
            "hls.mp4",
            format!("http://{}/dvr/news/index-{from}-8.fmp4.m3u8", f.addr),
        ),
    ] {
        if !demuxers.contains(&demuxer) {
            continue;
        }
        let out = tmp.path().join(name);
        assert!(
            ffmpeg_copy(url.clone(), out.clone()).await,
            "ffmpeg -i {url}"
        );
        let data = std::fs::read(&out).unwrap();
        let d = ffprobe_duration(&tmp, &format!("probe-{name}"), &data);
        assert!((d - first_run).abs() < 0.2, "{url}: {d} vs {first_run}");
    }
}
