//! The DASH routes of the play router with a real server on a loopback port: mock source ->
//! passthrough stream -> DASH output -> HTTP client (raw TCP, and `ffprobe` on the MPD when
//! installed; `E2E_REQUIRE=all` or `ffprobe` makes a missing ffprobe a failure).

#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use gammity_api::{PlayState, router_with_play, serve_router};
use gammity_config::model::{DashOutput, HlsOutput};
use gammity_core::mock::{MockSourceFactory, wait_until};
use gammity_core::{
    ApplyPlan, OutputId, OutputSpec, SessionProtocol, SessionRegistry, SourceRegistry, Supervisor,
    SupervisorConfig, TaskTracker,
};
use gammity_output::testing::{
    ffprobe_available, probe_codecs, read_fixture, run_ffprobe, spawn_feeder, stream_spec,
};
use gammity_output::{DashFactory, HlsFactory, PlayRegistry};
use gammity_segment::mp4check::{check_fragment, check_init};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;

const WAIT: Duration = Duration::from_secs(20);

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

async fn request(addr: SocketAddr, path: &str) -> Reply {
    let mut s = TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: test\r\nUser-Agent: dash-test/1.0\r\nConnection: close\r\n\r\n"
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
    Reply {
        status,
        head,
        body: raw[end + 4..].to_vec(),
    }
}

/// Whether ffprobe tests run: ffprobe with the DASH demuxer (it needs libxml2, which not
/// every build has). `E2E_REQUIRE` makes a missing one a failure.
fn ffprobe_or_skip() -> bool {
    let dash = ffprobe_available()
        && run_ffprobe(&["-hide_banner", "-demuxers"], Duration::from_secs(10)).is_some_and(
            |out| {
                out.lines()
                    .any(|l| l.split_whitespace().nth(1) == Some("dash"))
            },
        );
    if dash {
        return true;
    }
    let required = std::env::var("E2E_REQUIRE").unwrap_or_default();
    assert!(
        !(required == "all" || required.split(',').any(|t| t == "ffprobe")),
        "required tool ffprobe (with the DASH demuxer) is not available (E2E_REQUIRE={required})"
    );
    eprintln!("SKIPPED: ffprobe with the DASH demuxer is not available");
    false
}

struct Server {
    addr: SocketAddr,
    play: PlayRegistry,
    sessions: SessionRegistry,
    cancel: CancellationToken,
    _sup: Supervisor,
    source: MockSourceFactory,
}

/// A stream `s1` with a DASH output (and an HLS-fMP4 output) behind a real server.
async fn server() -> Server {
    server_with(None).await
}

/// Like [`server`], with this `subtitles` setting on both outputs.
async fn server_with(subtitles: Option<serde_json::Value>) -> Server {
    let sessions = SessionRegistry::new();
    let play = PlayRegistry::new(sessions.clone());
    let mut dash = serde_json::json!({ "id": "dash", "segment_s": 1, "window": 4 });
    let mut hls =
        serde_json::json!({ "id": "hls", "segment_s": 1, "window": 4, "container": "fmp4" });
    if let Some(subtitles) = subtitles {
        dash["subtitles"] = subtitles.clone();
        hls["subtitles"] = subtitles;
    }
    let dash: DashOutput = serde_json::from_value(dash).unwrap();
    let hls: HlsOutput = serde_json::from_value(hls).unwrap();
    let specs = vec![
        OutputSpec {
            id: OutputId::new("dash"),
            fingerprint: 1,
            factory: Arc::new(DashFactory::new("s1", &dash, play.clone()).unwrap()),
            gate: gammity_core::gate::SendGate::open(),
        },
        OutputSpec {
            id: OutputId::new("hls"),
            fingerprint: 2,
            factory: Arc::new(HlsFactory::new("s1", &hls, play.clone()).unwrap()),
            gate: gammity_core::gate::SendGate::open(),
        },
    ];
    let source = MockSourceFactory::new("mock://dash");
    let mut sup = Supervisor::new(
        SourceRegistry::new(TaskTracker::new()),
        SupervisorConfig::default(),
    );
    let state = PlayState::new(play.clone(), sup.view());
    sup.apply(ApplyPlan::Add(stream_spec("s1", &source, specs)))
        .await;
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
    assert!(wait_until(WAIT, || play.dash().endpoint("/dash/s1").is_some()).await);
    Server {
        addr,
        play,
        sessions,
        cancel,
        _sup: sup,
        source,
    }
}

/// `(stream_index, pts seconds, codec type)` of the packets ffprobe reads from `url`.
fn probe_packets(url: &str) -> Option<Vec<(usize, f64, String)>> {
    let streams = run_ffprobe(
        &[
            "-v",
            "error",
            "-show_entries",
            "stream=index,codec_type",
            "-of",
            "csv=p=0",
            url,
        ],
        Duration::from_secs(30),
    )?;
    let kinds: HashMap<usize, String> = streams
        .lines()
        .filter_map(|l| {
            let (i, k) = l.split_once(',')?;
            Some((i.trim().parse().ok()?, k.trim().to_owned()))
        })
        .collect();
    let out = run_ffprobe(
        &[
            "-v",
            "error",
            "-read_intervals",
            "%+#60",
            "-show_entries",
            "packet=stream_index,pts_time",
            "-of",
            "csv=p=0",
            url,
        ],
        Duration::from_secs(30),
    )?;
    Some(
        out.lines()
            .filter_map(|l| {
                let (i, t) = l.split_once(',')?;
                let i: usize = i.trim().parse().ok()?;
                Some((i, t.trim().parse().ok()?, kinds.get(&i)?.clone()))
            })
            .collect(),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dash_manifest_and_segments_over_http() {
    let srv = server().await;
    let addr = srv.addr;

    // Before any data: not ready, with Retry-After and CORS.
    let r = request(addr, "/dash/s1/manifest.mpd").await;
    assert_eq!(r.status, 503);
    assert_eq!(r.header("retry-after"), Some("1"));
    assert_eq!(r.header("access-control-allow-origin"), Some("*"));
    assert_eq!(request(addr, "/dash/nope/manifest.mpd").await.status, 404);
    assert_eq!(request(addr, "/dash/s1/what.txt").await.status, 404);
    // A track selection filters TS packets: DASH refuses it instead of delivering everything.
    let r = request(addr, "/dash/s1/manifest.mpd?tracks=a1").await;
    assert_eq!(r.status, 400, "{}", r.text());
    assert_eq!(
        request(addr, "/dash/s1/manifest.mpd?alang=xx").await.status,
        400
    );

    // The fixture (2 s, a keyframe every second) at its own bit rate, so the media timeline
    // follows the wall clock as with a live source.
    let feeder = spawn_feeder(srv.source.clone(), read_fixture("h264_aac_spts.ts"), 192);
    let endpoint = srv.play.dash().endpoint("/dash/s1").unwrap();
    assert!(wait_until(WAIT, || endpoint.store().len() >= 4).await);

    let r = request(addr, "/dash/s1/manifest.mpd?token=t0k").await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.header("content-type"), Some("application/dash+xml"));
    assert_eq!(r.header("cache-control"), Some("no-cache"));
    let mpd = r.text();
    assert!(mpd.contains("type=\"dynamic\""), "{mpd}");
    assert!(mpd.contains("$Number$.m4s?token=t0k"), "{mpd}");

    let latest = endpoint.store().latest().unwrap();
    for track in &latest.period.tracks {
        let r = request(addr, &format!("/dash/s1/{}/init.mp4?token=t0k", track.key)).await;
        assert_eq!(r.status, 200);
        assert_eq!(r.header("cache-control"), Some("max-age=86400, immutable"));
        let expected = if track.name == "video" {
            "video/mp4"
        } else {
            "audio/mp4"
        };
        assert_eq!(r.header("content-type"), Some(expected));
        check_init(&r.body).unwrap();
        let r = request(
            addr,
            &format!("/dash/s1/{}/{}.m4s?token=t0k", track.key, latest.sequence),
        )
        .await;
        assert_eq!(r.status, 200);
        check_fragment(&r.body).unwrap();
    }
    let dash_sessions: Vec<_> = srv
        .sessions
        .snapshots()
        .into_iter()
        .filter(|s| s.protocol == SessionProtocol::Dash)
        .collect();
    assert_eq!(dash_sessions.len(), 1, "{dash_sessions:?}");
    assert!(dash_sessions[0].bytes_sent > 0);

    // HLS-fMP4 on the same stream.
    let r = request(addr, "/hls/s1/index.m3u8").await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert!(r.text().contains("#EXT-X-STREAM-INF:"), "{}", r.text());
    let r = request(addr, "/hls/s1/video.m3u8").await;
    assert!(r.text().contains("#EXT-X-MAP:URI="), "{}", r.text());

    if ffprobe_or_skip() {
        let url = format!("http://{addr}/dash/s1/manifest.mpd");
        let codecs = probe_codecs(url.clone(), Duration::from_secs(30)).await;
        assert_eq!(
            codecs,
            Some(vec!["aac".to_owned(), "h264".to_owned()]),
            "ffprobe on the MPD"
        );
        let packets = tokio::task::spawn_blocking(move || probe_packets(&url))
            .await
            .unwrap()
            .expect("ffprobe -show_packets on the MPD");
        let first = |kind: &str| {
            packets
                .iter()
                .find(|p| p.2 == kind)
                .map(|p| p.1)
                .unwrap_or_else(|| panic!("no {kind} packets"))
        };
        // Both tracks start at the same segment: the first audio and video timestamps lie
        // as close together as in the source (well within one audio frame plus a picture).
        let (v, a) = (first("video"), first("audio"));
        assert!((v - a).abs() < 0.07, "first video {v}, first audio {a}");
    }
    if ffprobe_available() {
        let hls = format!("http://{addr}/hls/s1/index.m3u8");
        assert_eq!(
            probe_codecs(hls, Duration::from_secs(30)).await,
            Some(vec!["aac".to_owned(), "h264".to_owned()]),
            "ffprobe on the HLS-fMP4 playlist"
        );
    }
    feeder.abort();
    srv.cancel.cancel();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dash_hevc_ac3_plays_with_ffprobe() {
    let srv = server().await;
    let feeder = spawn_feeder(srv.source.clone(), read_fixture("hevc_ac3_spts.ts"), 300);
    let endpoint = srv.play.dash().endpoint("/dash/s1").unwrap();
    assert!(wait_until(WAIT, || endpoint.store().len() >= 4).await);
    let r = request(srv.addr, "/dash/s1/manifest.mpd").await;
    let mpd = r.text();
    assert!(
        mpd.contains("codecs=\"ac-3\"") && mpd.contains("lang=\"eng\""),
        "{mpd}"
    );
    assert!(
        mpd.contains("codecs=\"ec-3\"") && mpd.contains("lang=\"deu\""),
        "{mpd}"
    );
    if ffprobe_or_skip() {
        let url = format!("http://{}/dash/s1/manifest.mpd", srv.addr);
        assert_eq!(
            probe_codecs(url, Duration::from_secs(30)).await,
            Some(vec!["ac3".to_owned(), "eac3".to_owned(), "hevc".to_owned()]),
            "ffprobe on the MPD"
        );
    }
    feeder.abort();
    srv.cancel.cancel();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dash_mpeg2_is_unsupported_without_hurting_the_stream() {
    let srv = server().await;
    let feeder = spawn_feeder(srv.source.clone(), read_fixture("mpeg2_mp2_spts.ts"), 500);
    let endpoint = srv.play.dash().endpoint("/dash/s1").unwrap();
    assert!(wait_until(WAIT, || endpoint.unsupported().is_some()).await);
    let r = request(srv.addr, "/dash/s1/manifest.mpd").await;
    assert_eq!(r.status, 503);
    assert!(r.text().contains("MPEG-2 video"), "{}", r.text());
    assert_eq!(r.header("cache-control"), Some("no-store"));
    feeder.abort();
    srv.cancel.cancel();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dash_ttml_and_srt_over_http() {
    use gammity_segment::subtitles::{SubtitleSegment, WindowCue};
    use gammity_ts::subtitle::{Colour, Line, Screen, Span};
    let srv = server_with(Some(serde_json::json!({
        "tracks": [{ "source": "cea608", "channel": 1, "language": "eng" }],
        "formats": ["webvtt", "ttml", "srt"]
    })))
    .await;
    let addr = srv.addr;
    let feeder = spawn_feeder(srv.source.clone(), read_fixture("h264_aac_spts.ts"), 192);
    let endpoint = srv.play.dash().endpoint("/dash/s1").unwrap();
    let subs = endpoint.subtitles().unwrap().clone();
    assert!(
        wait_until(WAIT, || endpoint.store().len() >= 4
            && subs.segments().len() >= 2)
        .await
    );

    // TTML as `stpp` next to WebVTT.
    let mpd = request(addr, "/dash/s1/manifest.mpd?token=t0k")
        .await
        .text();
    assert!(mpd.contains("codecs=\"stpp.ttml.im1t\""), "{mpd}");
    assert!(mpd.contains("codecs=\"wvtt\""), "{mpd}");
    let key = mpd
        .split("Representation id=\"")
        .filter_map(|s| s.split('"').next())
        .find(|k| k.starts_with("sub0t_"))
        .unwrap()
        .to_owned();
    let r = request(addr, &format!("/dash/s1/{key}/init.mp4?token=t0k")).await;
    assert_eq!(r.status, 200);
    assert_eq!(r.header("content-type"), Some("application/mp4"));
    assert_eq!(check_init(&r.body).unwrap().sample_entry, "stpp");
    let seq = subs.segments()[0].sequence;
    let r = request(addr, &format!("/dash/s1/{key}/{seq}.m4s?token=t0k")).await;
    assert_eq!(r.status, 200);
    check_fragment(&r.body).unwrap();

    // A cue in the history, downloaded as SRT.
    let last = subs.segments().last().cloned().unwrap();
    subs.push(SubtitleSegment {
        sequence: u64::MAX / 2,
        duration_90k: 90_000,
        local_start: last.local_start + last.duration_90k,
        discontinuity: false,
        discontinuities: 0,
        cues: vec![vec![WindowCue {
            start: 0,
            end: 90_000,
            screen: Screen {
                lines: vec![Line {
                    row: 22,
                    spans: vec![Span {
                        text: "Hello".into(),
                        colour: Colour::White,
                        italic: true,
                    }],
                }],
                rows: 24,
            },
        }]],
    });
    for path in [
        "/dash/s1/sub0.srt",
        "/dash/s1/sub0.srt?minutes=30&token=t0k",
    ] {
        let r = request(addr, path).await;
        assert_eq!(r.status, 200, "{path}");
        assert_eq!(r.header("content-type"), Some("text/plain; charset=utf-8"));
        assert_eq!(r.header("cache-control"), Some("no-cache"));
        assert_eq!(r.header("access-control-allow-origin"), Some("*"));
        assert!(r.text().ends_with("\n<i>Hello</i>\n\n"), "{}", r.text());
    }
    assert_eq!(request(addr, "/dash/s1/sub1.srt").await.status, 404);

    // HLS-fMP4 on the same stream: SRT and WebVTT (TTML has no HLS rendition).
    let hls = srv.play.hls().endpoint("/hls/s1").unwrap();
    assert!(
        wait_until(WAIT, || hls
            .subtitles()
            .is_some_and(|s| !s.segments().is_empty()))
        .await
    );
    let r = request(addr, "/hls/s1/sub0.srt?minutes=2").await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.header("content-type"), Some("text/plain; charset=utf-8"));
    assert_eq!(request(addr, "/hls/s1/sub0.m3u8").await.status, 200);
    assert!(
        !request(addr, "/hls/s1/index.m3u8")
            .await
            .text()
            .contains("stpp")
    );
    feeder.abort();
    srv.cancel.cancel();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn srt_is_not_found_unless_asked_for() {
    // The default format is WebVTT only.
    let srv = server_with(Some(serde_json::json!([
        { "source": "cea608", "channel": 1 }
    ])))
    .await;
    let feeder = spawn_feeder(srv.source.clone(), read_fixture("h264_aac_spts.ts"), 192);
    let endpoint = srv.play.dash().endpoint("/dash/s1").unwrap();
    assert!(wait_until(WAIT, || endpoint.store().len() >= 3).await);
    for path in ["/dash/s1/sub0.srt", "/hls/s1/sub0.srt"] {
        assert_eq!(request(srv.addr, path).await.status, 404, "{path}");
    }
    feeder.abort();
    srv.cancel.cancel();
}
