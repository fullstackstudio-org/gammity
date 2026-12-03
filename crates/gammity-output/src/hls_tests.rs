//! Tests of the HLS output: a stream bus fed with a synthetic stream, the output task, and
//! requests on its endpoint.

use std::time::{Duration, Instant};

use gammity_core::access::{AccessRequest, Decision};
use gammity_core::mock::wait_until;
use gammity_core::session::REASON_ADMIN;
use gammity_core::stats::OutputStats;
use gammity_core::{StreamBusTx, TsChunk};
use gammity_segment::testing::{Synth, chunks};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use super::*;

#[allow(clippy::needless_pass_by_value)]
fn cfg(v: serde_json::Value) -> HlsOutput {
    let mut base = serde_json::json!({ "type": "hls", "id": "hls" });
    for (k, val) in v.as_object().into_iter().flatten() {
        base[k] = val.clone();
    }
    base.as_object_mut().unwrap().remove("type");
    serde_json::from_value(base).unwrap()
}

#[test]
fn resources_parse() {
    assert_eq!(
        HlsResource::parse("index.m3u8"),
        Some(HlsResource::Playlist)
    );
    assert_eq!(
        HlsResource::parse("1764300000.ts"),
        Some(HlsResource::Segment(1_764_300_000))
    );
    for bad in [
        "",
        ".ts",
        "x.ts",
        "1.ts.ts",
        "-1.ts",
        "1.m3u8",
        "99999999999999999999999.ts",
    ] {
        assert_eq!(HlsResource::parse(bad), None, "{bad}");
    }
}

#[test]
fn base_path_defaults_and_validation() {
    let reg = PlayRegistry::default();
    let f = HlsFactory::new("tv1", &cfg(serde_json::json!({})), reg.clone()).unwrap();
    assert_eq!(f.base(), "/hls/tv1");
    let f = HlsFactory::new(
        "tv1",
        &cfg(serde_json::json!({"path": "/play/{id}/"})),
        reg.clone(),
    )
    .unwrap();
    assert_eq!(f.base(), "/play/tv1");
    for bad in ["hls", "/a?b", "/", "/api/x", "/a//b"] {
        assert!(
            HlsFactory::new("tv1", &cfg(serde_json::json!({"path": bad})), reg.clone()).is_err(),
            "{bad}"
        );
    }
    assert!(HlsFactory::new("tv1", &cfg(serde_json::json!({"container": "fmp4"})), reg).is_ok());
}

struct Running {
    bus: StreamBusTx,
    play: PlayRegistry,
    cancel: CancellationToken,
    task: JoinHandle<Result<(), OutputError>>,
    stats: Arc<OutputStats>,
    status: watch::Receiver<OutputStatus>,
}

impl Running {
    async fn start(output: serde_json::Value) -> Self {
        Self::start_with(PlayRegistry::default(), output).await
    }

    async fn start_with(play: PlayRegistry, output: serde_json::Value) -> Self {
        play.hls_keys()
            .set_deriver(Arc::new(KeyDeriver::from_secret(TEST_SECRET)));
        let factory = HlsFactory::new("s1", &cfg(output), play.clone()).unwrap();
        let bus = StreamBusTx::new(1 << 16);
        let cancel = CancellationToken::new();
        let stats = Arc::new(OutputStats::default());
        let (status_tx, status) = watch::channel(OutputStatus::Idle);
        let ctx = OutputCtx {
            stream_id: StreamId::new("s1"),
            output_id: OutputId::new("hls"),
            bus: bus.subscribe(),
            status: status_tx,
            cancel: cancel.clone(),
            stats: Arc::clone(&stats),
            gate: gammity_core::gate::SendGate::open(),
        };
        let task = tokio::spawn(factory.create().unwrap().run(ctx));
        assert!(
            wait_until(Duration::from_secs(5), || play
                .hls()
                .endpoint("/hls/s1")
                .is_some())
            .await
        );
        Self {
            bus,
            play,
            cancel,
            task,
            stats,
            status,
        }
    }

    fn endpoint(&self) -> Arc<HlsEndpoint> {
        self.play.hls().endpoint("/hls/s1").unwrap()
    }

    /// Sends `data` in bus-sized chunks, giving the output task time to keep up.
    async fn send(&self, data: &[u8]) {
        for (i, c) in chunks(data).into_iter().enumerate() {
            self.bus.send(TsChunk::new_unchecked(c, Instant::now()));
            if i % 64 == 63 {
                tokio::task::yield_now().await;
            }
        }
    }

    async fn wait_segments(&self, n: usize) {
        let ep = self.endpoint();
        assert!(
            wait_until(Duration::from_secs(5), || ep.store().len() >= n).await,
            "only {} segments",
            ep.store().len()
        );
    }

    async fn stop(self) {
        self.cancel.cancel();
        self.task.await.unwrap().unwrap();
    }
}

fn client(ip: &str, ua: &str) -> HlsClient {
    HlsClient {
        remote: Some(format!("{ip}:5000").parse().unwrap()),
        user_agent: Some(ua.to_owned()),
        ..HlsClient::default()
    }
}

#[tokio::test]
async fn playlist_waits_for_two_segments_then_lists_the_window() {
    let out = Running::start(serde_json::json!({ "segment_s": 1, "window": 3 })).await;
    let ep = out.endpoint();
    let lookup = out.play.hls().lookup("/hls/s1/index.m3u8").unwrap();
    assert_eq!(lookup.1, HlsResource::Playlist);
    assert!(out.play.hls().lookup("/hls/s1/x.m3u8").is_none());
    assert!(out.play.hls().lookup("/hls/other/index.m3u8").is_none());
    // The notice files of a switched session (see `crate::notice_splice`).
    let notice = |path: &str| out.play.hls().lookup(path).map(|(_, r)| r);
    assert_eq!(
        notice("/hls/s1/notice/12.ts"),
        Some(HlsResource::Notice(Box::new(HlsResource::Segment(12))))
    );
    assert_eq!(
        notice("/hls/s1/notice/video_1/init.mp4"),
        Some(HlsResource::Notice(Box::new(HlsResource::Init(
            "video_1".into()
        ))))
    );
    assert_eq!(
        notice("/hls/s1/notice/video_1/3.m4s"),
        Some(HlsResource::Notice(Box::new(HlsResource::Fragment(
            "video_1".into(),
            3
        ))))
    );
    assert_eq!(notice("/hls/s1/notice/index.m3u8"), None);
    assert_eq!(
        ep.serve(
            HlsResource::Notice(Box::new(HlsResource::Segment(12))),
            HlsClient::default(),
            false
        ),
        HlsReply::NotFound,
        "a client that was not switched gets nothing there"
    );

    let mut synth = Synth::video(25, 25);
    out.send(&synth.frames(25 + 5)).await; // one segment finished at most
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        ep.serve(HlsResource::Playlist, client("10.0.0.1", "a"), false),
        HlsReply::NotReady { retry_after_s: 1 }
    );

    out.send(&synth.frames(25 * 8)).await;
    out.wait_segments(5).await;
    let HlsReply::Playlist(text) = ep.serve(
        HlsResource::Playlist,
        HlsClient {
            raw_query: Some("token=abc".into()),
            token: Some("abc".into()),
            ..client("10.0.0.1", "a")
        },
        false,
    ) else {
        panic!("no playlist");
    };
    assert!(text.starts_with("#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:1\n"));
    let uris: Vec<&str> = text.lines().filter(|l| !l.starts_with('#')).collect();
    assert_eq!(uris.len(), 3, "{text}");
    assert!(uris.iter().all(|u| u.ends_with(".ts?token=abc")));
    assert_eq!(text.matches("#EXTINF:1.000,").count(), 3);
    let first: u64 = uris[0].split('.').next().unwrap().parse().unwrap();
    assert!(text.contains(&format!("#EXT-X-MEDIA-SEQUENCE:{first}\n")));

    // Listed segments and the margin are served, older ones are gone.
    let latest = ep.store().latest().unwrap().sequence;
    for seq in latest - 4..=latest {
        let r = ep.serve(HlsResource::Segment(seq), client("10.0.0.1", "a"), false);
        assert!(matches!(r, HlsReply::Segment { .. }), "{seq}");
    }
    out.send(&synth.frames(25 * 2)).await;
    out.wait_segments(5).await;
    assert!(
        wait_until(Duration::from_secs(5), || {
            ep.serve(
                HlsResource::Segment(latest - 4),
                client("10.0.0.1", "a"),
                false,
            ) == HlsReply::NotFound
        })
        .await
    );
    out.stop().await;
}

#[tokio::test]
async fn sessions_per_client_count_bytes_and_expire() {
    let out = Running::start(serde_json::json!({ "segment_s": 1, "window": 3 })).await;
    let ep = out.endpoint();
    let mut synth = Synth::video(25, 25);
    out.send(&synth.frames(25 * 5)).await;
    out.wait_segments(3).await;
    let sessions = out.play.sessions().clone();
    let seq = ep.store().latest().unwrap().sequence;
    let len = ep.store().get(seq).unwrap().len();

    ep.serve(HlsResource::Playlist, client("10.0.0.1", "VLC/3.0"), false);
    ep.serve(
        HlsResource::Segment(seq),
        client("10.0.0.1", "VLC/3.0"),
        false,
    );
    ep.serve(
        HlsResource::Segment(seq),
        client("10.0.0.1", "hls.js"),
        false,
    );
    let token = HlsClient {
        token: Some("t1".into()),
        ..client("10.0.0.2", "x")
    };
    ep.serve(HlsResource::Segment(seq), token.clone(), false);
    // Same token from another address and agent: same session.
    let moved = HlsClient {
        token: Some("t1".into()),
        ..client("10.0.0.3", "y")
    };
    ep.serve(HlsResource::Segment(seq), moved, false);
    // HEAD counts no bytes.
    ep.serve(HlsResource::Segment(seq), token, true);

    let snaps = sessions.snapshots();
    assert_eq!(snaps.len(), 3);
    assert!(snaps.iter().all(|s| s.protocol == SessionProtocol::Hls));
    let vlc = snaps
        .iter()
        .find(|s| s.user_agent.as_deref() == Some("VLC/3.0"))
        .unwrap();
    assert_eq!(vlc.bytes_sent, len as u64);
    assert_eq!(vlc.output.as_str(), "hls");
    let tok = snaps
        .iter()
        .find(|s| s.user_agent.as_deref() == Some("x"))
        .unwrap();
    assert_eq!(tok.bytes_sent, 2 * len as u64);
    assert_eq!(out.stats.bytes.get(), 4 * len as u64);

    // No request for 3 segment durations: the sessions end.
    ep.expire_sessions(Instant::now() + Duration::from_millis(2900));
    assert_eq!(sessions.len(), 3);
    ep.expire_sessions(Instant::now() + Duration::from_secs(3));
    assert_eq!(sessions.len(), 0);
    out.stop().await;
}

#[tokio::test]
async fn closed_session_is_refused_until_the_client_stays_away() {
    let out = Running::start(serde_json::json!({ "segment_s": 1, "window": 3 })).await;
    let ep = out.endpoint();
    let mut synth = Synth::video(25, 25);
    out.send(&synth.frames(25 * 4)).await;
    out.wait_segments(2).await;
    let sessions = out.play.sessions().clone();
    assert!(matches!(
        ep.serve(HlsResource::Playlist, client("10.0.0.1", "a"), false),
        HlsReply::Playlist(_)
    ));
    let id = sessions.snapshots()[0].id;
    assert!(sessions.close(id, REASON_ADMIN));
    assert_eq!(
        ep.serve(HlsResource::Playlist, client("10.0.0.1", "a"), false),
        HlsReply::SessionClosed
    );
    assert!(
        wait_until(Duration::from_secs(2), || sessions.is_empty()).await,
        "closed session leaves the list"
    );
    // Another client is not affected.
    assert!(matches!(
        ep.serve(HlsResource::Playlist, client("10.0.0.9", "a"), false),
        HlsReply::Playlist(_)
    ));
    ep.expire_sessions(Instant::now() + CLOSED_LINGER);
    assert!(matches!(
        ep.serve(HlsResource::Playlist, client("10.0.0.1", "a"), false),
        HlsReply::Playlist(_)
    ));
    out.stop().await;
}

#[tokio::test]
async fn stopping_the_output_ends_sessions_and_unregisters() {
    let out = Running::start(serde_json::json!({ "segment_s": 1 })).await;
    let ep = out.endpoint();
    let mut synth = Synth::video(25, 25);
    out.send(&synth.frames(25 * 4)).await;
    out.wait_segments(2).await;
    ep.serve(HlsResource::Playlist, client("10.0.0.1", "a"), false);
    let sessions = out.play.sessions().clone();
    let play = out.play.clone();
    assert_eq!(sessions.len(), 1);
    out.stop().await;
    assert!(play.hls().endpoint("/hls/s1").is_none());
    drop(ep);
    assert!(wait_until(Duration::from_secs(2), || sessions.is_empty()).await);
}

/// Memory of the output: the store holds `window` + 2 segments and costs no more than their
/// share of the stream (window x bitrate, with the margin) plus 20 %.
#[tokio::test]
async fn memory_stays_within_window_times_bitrate_plus_20_percent() {
    let window = 5;
    let out = Running::start(serde_json::json!({ "segment_s": 1, "window": window })).await;
    let ep = out.endpoint();
    let mut synth = Synth::video(25, 25);
    synth.video_packets = 60; // about 2.3 Mbit/s
    let seconds = 30;
    let data = synth.frames(25 * seconds);
    let bitrate_bytes_per_s = data.len() as f64 / seconds as f64;
    out.send(&data).await;
    let kept = window as usize + gammity_segment::DEFAULT_MARGIN;
    out.wait_segments(kept).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let store = ep.store();
    assert_eq!(store.len(), kept, "window + margin");
    let held_seconds: f64 = store
        .segments()
        .iter()
        .map(|s| s.segment.duration_secs())
        .sum();
    let budget = 1.2 * bitrate_bytes_per_s * held_seconds;
    let memory = store.memory() as f64;
    assert!(
        memory <= budget,
        "store memory {memory} > budget {budget} ({held_seconds} s at {bitrate_bytes_per_s} B/s)"
    );
    // And the data itself is the stream share (PAT/PMT headers aside), so the bound is tight.
    assert!(memory >= 0.9 * bitrate_bytes_per_s * held_seconds);
    out.stop().await;
}

/// Allows the connecting request, refuses every re-check.
#[derive(Debug)]
struct RevokeOnRecheck;

#[async_trait::async_trait]
impl gammity_core::access::AccessDecider for RevokeOnRecheck {
    async fn decide(&self, request: &AccessRequest) -> Decision {
        if request.recheck {
            Decision::forbidden("revoked")
        } else {
            Decision::allow(None)
        }
    }
}

#[tokio::test]
async fn recheck_refusal_closes_the_session_as_access_revoked() {
    let out = Running::start(serde_json::json!({ "segment_s": 1, "window": 3 })).await;
    let ep = out.endpoint();
    let mut synth = Synth::video(25, 25);
    out.send(&synth.frames(25 * 4)).await;
    out.wait_segments(2).await;
    let sessions = out.play.sessions().clone();
    sessions.access().set(Arc::new(RevokeOnRecheck));

    let request = AccessRequest::new(
        StreamId::new("s1"),
        OutputId::new("hls"),
        gammity_core::access::AccessProtocol::Hls,
    );
    let mut decision = Decision::allow(None);
    decision.recheck = Some(Duration::from_millis(100));
    let admitted = HlsClient {
        admission: Some(HlsAdmission { request, decision }),
        ..client("10.0.0.1", "a")
    };
    assert!(matches!(
        ep.serve(HlsResource::Playlist, admitted.clone(), false),
        HlsReply::Playlist(_)
    ));
    let session = sessions.get(sessions.snapshots()[0].id).unwrap();
    assert!(
        wait_until(Duration::from_secs(5), || session.is_closed()).await,
        "the re-check refusal must close the HLS session"
    );
    assert_eq!(
        session.close_reason(),
        Some(gammity_core::access::REASON_ACCESS_REVOKED)
    );
    // The client is refused from now on.
    assert_eq!(
        ep.serve(HlsResource::Playlist, admitted, false),
        HlsReply::SessionClosed
    );
    out.stop().await;
}

#[test]
fn fmp4_resources_parse() {
    assert_eq!(
        HlsResource::parse("video.m3u8"),
        Some(HlsResource::MediaPlaylist("video".into()))
    );
    assert_eq!(
        HlsResource::parse_nested("audio0_5", "init.mp4"),
        Some(HlsResource::Init("audio0_5".into()))
    );
    assert_eq!(
        HlsResource::parse_nested("video_5", "12.m4s"),
        Some(HlsResource::Fragment("video_5".into(), 12))
    );
    assert_eq!(HlsResource::parse_nested("..", "init.mp4"), None);
    assert_eq!(HlsResource::parse("../x.m3u8"), None);
}

#[tokio::test]
async fn fmp4_container_serves_multivariant_and_media_playlists() {
    use gammity_segment::mp4check::{check_fragment, check_init};
    let out =
        Running::start(serde_json::json!({ "segment_s": 1, "window": 3, "container": "fmp4" }))
            .await;
    let ep = out.endpoint();
    let data = crate::testing::read_fixture("hevc_ac3_spts.ts");
    for _ in 0..4 {
        out.send(&data).await;
    }
    let store = ep.cmaf_store().unwrap().clone();
    assert!(wait_until(Duration::from_secs(5), || store.len() >= 4).await);
    assert!(ep.store().is_empty(), "no TS segments in fMP4 mode");

    let HlsReply::Playlist(master) =
        ep.serve(HlsResource::Playlist, client("10.0.0.1", "a"), false)
    else {
        panic!("no playlist");
    };
    assert!(master.contains("#EXT-X-VERSION:7"), "{master}");
    assert!(
        master.contains("TYPE=AUDIO,GROUP-ID=\"aud\",NAME=\"eng\",LANGUAGE=\"eng\",DEFAULT=YES"),
        "{master}"
    );
    assert!(master.contains("LANGUAGE=\"deu\",DEFAULT=NO"), "{master}");
    assert!(master.contains("URI=\"audio1.m3u8\""), "{master}");
    assert!(master.contains(",AUDIO=\"aud\"\nvideo.m3u8\n"), "{master}");
    assert!(master.contains("CODECS=\"hvc1.1."), "{master}");

    let (_, r) = out.play.hls().lookup("/hls/s1/video.m3u8").unwrap();
    let HlsReply::Playlist(media) = ep.serve(r, client("10.0.0.1", "a"), false) else {
        panic!("no media playlist");
    };
    assert!(media.contains("#EXT-X-VERSION:7\n"), "{media}");
    let map = media
        .lines()
        .find_map(|l| l.strip_prefix("#EXT-X-MAP:URI=\""))
        .and_then(|l| l.strip_suffix('"'))
        .unwrap();
    let (_, r) = out.play.hls().lookup(&format!("/hls/s1/{map}")).unwrap();
    let HlsReply::Mp4(init) = ep.serve(r, client("10.0.0.1", "a"), false) else {
        panic!("no init");
    };
    assert_eq!(check_init(&init).unwrap().sample_entry, "hvc1");
    let uri = media.lines().rfind(|l| l.ends_with(".m4s")).unwrap();
    let (_, r) = out.play.hls().lookup(&format!("/hls/s1/{uri}")).unwrap();
    let HlsReply::Mp4(seg) = ep.serve(r, client("10.0.0.1", "a"), false) else {
        panic!("no segment");
    };
    check_fragment(&seg).unwrap();
    assert_eq!(
        ep.serve(HlsResource::Segment(1), client("10.0.0.1", "a"), false),
        HlsReply::NotFound
    );
    out.stop().await;
}

#[test]
fn subtitle_resources_parse() {
    assert_eq!(HlsResource::parse("media.m3u8"), Some(HlsResource::TsMedia));
    assert_eq!(
        HlsResource::parse("sub0.m3u8"),
        Some(HlsResource::MediaPlaylist("sub0".into()))
    );
    assert_eq!(
        HlsResource::parse_nested("sub1", "17.vtt"),
        Some(HlsResource::WebVtt("sub1".into(), 17))
    );
    assert_eq!(HlsResource::parse("subx.m3u8"), None);
}

#[tokio::test]
async fn ts_with_teletext_serves_subtitle_renditions_and_keeps_dvb_subtitles() {
    use gammity_ts::teletext::encode::{HeaderFlags, boxed_row, header, pes};
    let out = Running::start(serde_json::json!({ "segment_s": 1, "window": 5 })).await;
    let ep = out.endpoint();
    let mut synth = Synth::video(25, 25);
    synth.subtitles = true;
    let flags = HeaderFlags {
        erase: true,
        subtitle: true,
        ..HeaderFlags::default()
    };
    let at = |frame: u64| 900_000 + frame * 3600;
    synth.teletext = vec![
        (
            12,
            pes(
                at(10),
                &[header(8, 0x88, flags), boxed_row(8, 23, 7, b"Goedenavond")],
            ),
        ),
        (40, pes(at(35), &[header(8, 0x88, flags)])),
    ];
    out.send(&synth.frames(25 * 8)).await;
    out.wait_segments(6).await;
    let subs = ep.subtitles().unwrap().clone();
    assert!(wait_until(Duration::from_secs(5), || subs.segments().len() >= 4).await);

    let HlsReply::Playlist(master) =
        ep.serve(HlsResource::Playlist, client("10.0.0.1", "a"), false)
    else {
        panic!("no playlist");
    };
    assert!(
        master.contains(
            "#EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID=\"subs\",LANGUAGE=\"nl\",NAME=\"Nederlands\",\
             DEFAULT=NO,AUTOSELECT=YES,URI=\"sub0.m3u8\""
        ),
        "{master}"
    );
    assert!(
        master.contains(",SUBTITLES=\"subs\"\nmedia.m3u8\n"),
        "{master}"
    );
    let HlsReply::Playlist(media) = ep.serve(HlsResource::TsMedia, client("10.0.0.1", "a"), false)
    else {
        panic!("no media playlist");
    };
    assert!(media.contains(".ts\n"), "{media}");

    let (_, r) = out.play.hls().lookup("/hls/s1/sub0.m3u8").unwrap();
    let HlsReply::Playlist(sub) = ep.serve(r, client("10.0.0.1", "a"), false) else {
        panic!("no subtitle playlist");
    };
    let first = ep.store().segments()[0].sequence;
    let uri = format!("sub0/{first}.vtt");
    assert!(sub.contains(&format!("{uri}\n")), "{sub}");
    let (_, r) = out.play.hls().lookup(&format!("/hls/s1/{uri}")).unwrap();
    let HlsReply::WebVtt(vtt) = ep.serve(r, client("10.0.0.1", "a"), false) else {
        panic!("no vtt");
    };
    let start = ep.store().segments()[0].segment.start_pts.unwrap();
    assert_eq!(
        vtt,
        format!(
            "WEBVTT\nX-TIMESTAMP-MAP=MPEGTS:{start},LOCAL:00:00:00.000\n\n\
             00:00:00.400 --> 00:00:01.000\nGoedenavond\n"
        )
    );

    // The DVB subtitle PID is in the TS segments, and the PMT still lists it with its
    // subtitling descriptor.
    let seg = ep.store().segments()[1].segment.to_vec();
    let pids: Vec<u16> = seg
        .chunks(188)
        .map(|p| u16::from(p[1] & 0x1F) << 8 | u16::from(p[2]))
        .collect();
    assert!(pids.contains(&gammity_segment::testing::DVBSUB_PID));
    assert!(pids.contains(&gammity_segment::testing::TELETEXT_PID));
    out.stop().await;
}

#[tokio::test]
async fn subtitles_off_keeps_the_media_playlist() {
    let out =
        Running::start(serde_json::json!({ "segment_s": 1, "window": 3, "subtitles": "off" }))
            .await;
    let ep = out.endpoint();
    assert!(ep.subtitles().is_none());
    let mut synth = Synth::video(25, 25);
    synth.subtitles = true;
    out.send(&synth.frames(25 * 5)).await;
    out.wait_segments(3).await;
    let HlsReply::Playlist(text) = ep.serve(HlsResource::Playlist, client("10.0.0.1", "a"), false)
    else {
        panic!("no playlist");
    };
    assert!(!text.contains("SUBTITLES"), "{text}");
    assert!(text.contains("#EXTINF"), "{text}");
    out.stop().await;
}

fn scte35_fixture() -> Vec<u8> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/scte35_spts.ts");
    std::fs::read(path).unwrap()
}

#[tokio::test]
async fn scte35_markers_in_ts_and_fmp4_playlists() {
    let out = Running::start(serde_json::json!({
        "segment_s": 6, "window": 8, "ad_markers": "both", "split_at_cues": true
    }))
    .await;
    let ep = out.endpoint();
    out.send(&scte35_fixture()).await;
    out.wait_segments(4).await;
    let HlsReply::Playlist(text) = ep.serve(HlsResource::Playlist, client("10.0.0.1", "a"), false)
    else {
        panic!("no playlist");
    };
    // Segments start at the splice points: 2 s, 4 s, 2 s, 2 s.
    let infs: Vec<&str> = text.lines().filter(|l| l.starts_with("#EXTINF")).collect();
    assert_eq!(
        infs,
        vec![
            "#EXTINF:2.000,",
            "#EXTINF:4.000,",
            "#EXTINF:2.000,",
            "#EXTINF:2.000,"
        ],
        "{text}"
    );
    let blocks: Vec<&str> = text.split("#EXTINF").collect();
    assert!(blocks[1].contains("#EXT-X-CUE-OUT:4.000\n"), "{text}");
    assert!(blocks[1].contains("SCTE35-OUT=0xFC30"), "{text}");
    assert!(blocks[2].contains("#EXT-X-CUE-IN\n"), "{text}");
    assert!(
        blocks[2].contains("DURATION=4.000,SCTE35-IN=0xFC30"),
        "{text}"
    );
    assert!(blocks[3].contains("#EXT-X-CUE-OUT:2.000\n"), "{text}");
    assert_eq!(
        text.matches("#EXT-X-PROGRAM-DATE-TIME:").count(),
        4,
        "{text}"
    );
    out.stop().await;

    let out = Running::start(serde_json::json!({
        "segment_s": 2, "window": 8, "ad_markers": "cue", "container": "fmp4"
    }))
    .await;
    let ep = out.endpoint();
    out.send(&scte35_fixture()).await;
    assert!(
        wait_until(Duration::from_secs(5), || ep
            .cmaf_store()
            .is_some_and(|s| s.len() >= 5))
        .await
    );
    let HlsReply::Playlist(text) = ep.serve(
        HlsResource::MediaPlaylist("video".into()),
        client("10.0.0.1", "a"),
        false,
    ) else {
        panic!("no playlist");
    };
    assert!(text.contains("#EXT-X-CUE-OUT:4.000\n"), "{text}");
    assert!(text.contains("#EXT-X-CUE-OUT-CONT:2.000/4.000\n"), "{text}");
    assert!(text.contains("#EXT-X-CUE-IN\n"), "{text}");
    assert!(!text.contains("DATERANGE"), "{text}");
    out.stop().await;

    // Default: no markers.
    let out = Running::start(serde_json::json!({ "segment_s": 2, "window": 8 })).await;
    let ep = out.endpoint();
    out.send(&scte35_fixture()).await;
    out.wait_segments(3).await;
    let HlsReply::Playlist(text) = ep.serve(HlsResource::Playlist, client("10.0.0.1", "a"), false)
    else {
        panic!("no playlist");
    };
    assert!(
        !text.contains("CUE") && !text.contains("DATERANGE"),
        "{text}"
    );
    out.stop().await;
}

/// A synthetic stream with a teletext subtitle on page 888: "Goedenavond", shown at frame 10
/// and erased at frame 35 (25 fps), so on screen from 0.4 s to 1.4 s of the stream.
fn teletext_stream() -> Synth {
    use gammity_ts::teletext::encode::{HeaderFlags, boxed_row, header, pes};
    let mut synth = Synth::video(25, 25);
    synth.subtitles = true;
    let flags = HeaderFlags {
        erase: true,
        subtitle: true,
        ..HeaderFlags::default()
    };
    let at = |frame: u64| 900_000 + frame * 3600;
    synth.teletext = vec![
        (
            12,
            pes(
                at(10),
                &[header(8, 0x88, flags), boxed_row(8, 23, 7, b"Goedenavond")],
            ),
        ),
        (40, pes(at(35), &[header(8, 0x88, flags)])),
    ];
    synth
}

#[test]
fn srt_resources_parse() {
    assert_eq!(
        HlsResource::parse("sub0.srt"),
        Some(HlsResource::Srt("sub0".into()))
    );
    assert_eq!(
        HlsResource::parse("sub12.srt"),
        Some(HlsResource::Srt("sub12".into()))
    );
    for bad in [
        "sub.srt",
        "x.srt",
        "sub123.srt",
        ".srt",
        "audio0.srt",
        "sub0.srt.srt",
    ] {
        assert_eq!(HlsResource::parse(bad), None, "{bad}");
    }
}

#[tokio::test]
async fn srt_download_serves_the_last_minutes_of_a_track() {
    let out = Running::start(serde_json::json!({
        "segment_s": 1,
        "window": 5,
        "subtitles": {
            "tracks": [{ "source": "teletext", "page": 888, "language": "nld" }],
            "formats": ["webvtt", "srt"]
        }
    }))
    .await;
    let ep = out.endpoint();
    let mut synth = teletext_stream();
    out.send(&synth.frames(25 * 8)).await;
    out.wait_segments(6).await;
    let subs = ep.subtitles().unwrap().clone();
    assert!(wait_until(Duration::from_secs(5), || subs.segments().len() >= 4).await);

    let (_, r) = out.play.hls().lookup("/hls/s1/sub0.srt").unwrap();
    assert_eq!(r, HlsResource::Srt("sub0".into()));
    let HlsReply::Srt(text) = ep.serve(r.clone(), client("10.0.0.1", "a"), false) else {
        panic!("no srt");
    };
    // Times are relative to the start of the window (the first stored segment); the cue,
    // which runs over two segments, is one SRT cue.
    assert_eq!(text, "1\n00:00:00,400 --> 00:00:01,400\nGoedenavond\n\n");
    // `minutes` and a token (which the router keeps in the raw query) are accepted.
    let with_query = |q: &str| HlsClient {
        raw_query: Some(q.into()),
        ..client("10.0.0.1", "a")
    };
    for q in [
        "token=abc&minutes=30",
        "minutes=1",
        "minutes=0",
        "minutes=x",
    ] {
        assert_eq!(
            ep.serve(r.clone(), with_query(q), false),
            HlsReply::Srt(text.clone()),
            "{q}"
        );
    }
    // WebVTT is offered next to it; other tracks do not exist.
    assert!(matches!(
        ep.serve(
            HlsResource::MediaPlaylist("sub0".into()),
            client("10.0.0.1", "a"),
            false
        ),
        HlsReply::Playlist(_)
    ));
    assert_eq!(
        ep.serve(
            HlsResource::Srt("sub1".into()),
            client("10.0.0.1", "a"),
            false
        ),
        HlsReply::NotFound
    );
    out.stop().await;
}

#[tokio::test]
async fn srt_is_not_found_without_the_format() {
    // The default format is WebVTT only.
    let out = Running::start(serde_json::json!({
        "segment_s": 1,
        "window": 5,
        "subtitles": [{ "source": "teletext", "page": 888 }]
    }))
    .await;
    let ep = out.endpoint();
    assert!(ep.subtitles().is_some());
    assert_eq!(
        ep.serve(
            HlsResource::Srt("sub0".into()),
            client("10.0.0.1", "a"),
            false
        ),
        HlsReply::NotFound
    );
    out.stop().await;
}

#[tokio::test]
async fn srt_only_lists_no_webvtt_renditions() {
    let out = Running::start(serde_json::json!({
        "segment_s": 1,
        "window": 5,
        "subtitles": { "tracks": "auto", "formats": ["srt"] }
    }))
    .await;
    let ep = out.endpoint();
    let mut synth = teletext_stream();
    out.send(&synth.frames(25 * 8)).await;
    out.wait_segments(6).await;
    let subs = ep.subtitles().unwrap().clone();
    assert!(wait_until(Duration::from_secs(5), || subs.segments().len() >= 4).await);
    // The index stays the media playlist; the WebVTT playlist and segments are not there.
    let HlsReply::Playlist(index) = ep.serve(HlsResource::Playlist, client("10.0.0.1", "a"), false)
    else {
        panic!("no playlist");
    };
    assert!(
        !index.contains("SUBTITLES") && index.contains("#EXTINF"),
        "{index}"
    );
    for r in [
        HlsResource::MediaPlaylist("sub0".into()),
        HlsResource::WebVtt("sub0".into(), subs.segments()[0].sequence),
    ] {
        assert_eq!(
            ep.serve(r, client("10.0.0.1", "a"), false),
            HlsReply::NotFound
        );
    }
    let HlsReply::Srt(text) = ep.serve(
        HlsResource::Srt("sub0".into()),
        client("10.0.0.1", "a"),
        false,
    ) else {
        panic!("no srt");
    };
    assert!(text.contains("Goedenavond"), "{text}");
    out.stop().await;
}

#[tokio::test]
async fn ttml_alone_is_ignored_by_hls() {
    let out = Running::start(serde_json::json!({
        "segment_s": 1,
        "window": 3,
        "subtitles": { "tracks": "auto", "formats": ["ttml"] }
    }))
    .await;
    // Nothing HLS offers is asked for: no subtitle pipeline at all.
    assert!(out.endpoint().subtitles().is_none());
    out.stop().await;
}

/// Feeds `seconds` of 25 fps video in bursts of one second, with a pause between them.
async fn feed_video(out: &Running, synth: &mut Synth, seconds: usize) {
    for _ in 0..seconds {
        out.send(&synth.frames(25)).await;
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

fn media_sequence(playlist: &str) -> u64 {
    playlist
        .lines()
        .find_map(|l| l.strip_prefix("#EXT-X-MEDIA-SEQUENCE:"))
        .unwrap()
        .parse()
        .unwrap()
}

fn discontinuity_sequence(playlist: &str) -> u64 {
    playlist
        .lines()
        .find_map(|l| l.strip_prefix("#EXT-X-DISCONTINUITY-SEQUENCE:"))
        .unwrap()
        .parse()
        .unwrap()
}

#[tokio::test]
async fn on_demand_holds_nothing_until_the_first_request() {
    let out = Running::start(
        serde_json::json!({ "segment_s": 1, "window": 3, "on_demand": true, "idle_s": 60 }),
    )
    .await;
    let ep = out.endpoint();
    assert!(ep.on_demand());
    assert_eq!(*out.status.borrow(), OutputStatus::Idle);
    // The stream runs but nobody watches: no segments are cut or kept.
    let mut synth = Synth::video(25, 25);
    feed_video(&out, &mut synth, 8).await;
    assert!(ep.store().is_empty());
    assert_eq!(ep.store().memory(), 0);
    assert!(!ep.is_ready());
    assert_eq!(*out.status.borrow(), OutputStatus::Idle);

    // The first request starts the segmenter and waits for the first segments; concurrent
    // first requests share that wait.
    let feed = feed_video(&out, &mut synth, 12);
    let ((), (), (), ()) = tokio::join!(
        ep.demand(&HlsResource::Playlist),
        ep.demand(&HlsResource::Playlist),
        ep.demand(&HlsResource::TsMedia),
        feed,
    );
    assert_eq!(*out.status.borrow(), OutputStatus::Running);
    let HlsReply::Playlist(text) = ep.serve(HlsResource::Playlist, client("10.0.0.1", "a"), false)
    else {
        panic!("no playlist after waiting");
    };
    assert!(
        text.lines().filter(|l| l.ends_with(".ts")).count() >= 2,
        "{text}"
    );
    out.stop().await;
}

#[tokio::test]
async fn on_demand_stops_after_idle_s_and_frees_the_segments() {
    let out = Running::start(
        serde_json::json!({ "segment_s": 1, "window": 3, "on_demand": true, "idle_s": 1 }),
    )
    .await;
    let ep = out.endpoint();
    let mut synth = Synth::video(25, 25);
    let feed = feed_video(&out, &mut synth, 8);
    let ((), ()) = tokio::join!(ep.demand(&HlsResource::Playlist), feed);
    assert!(ep.store().len() >= 2);
    assert!(ep.store().memory() > 0);

    // No more requests: the segmenter stops within a couple of seconds and holds nothing.
    assert!(
        wait_until(Duration::from_secs(6), || ep.store().is_empty()).await,
        "{} segments left",
        ep.store().len()
    );
    assert_eq!(ep.store().memory(), 0);
    assert!(!ep.is_ready());
    assert!(
        wait_until(Duration::from_secs(2), || *out.status.borrow()
            == OutputStatus::Idle)
        .await
    );
    // Requests keep it running: a request every half second holds it open past idle_s.
    let feed = feed_video(&out, &mut synth, 6);
    let ((), ()) = tokio::join!(ep.demand(&HlsResource::Playlist), feed);
    for _ in 0..5 {
        tokio::time::sleep(Duration::from_millis(500)).await;
        ep.serve(HlsResource::Playlist, client("10.0.0.1", "a"), false);
    }
    assert!(
        !ep.store().is_empty(),
        "requests keep the segmenter running"
    );
    assert_eq!(*out.status.borrow(), OutputStatus::Running);
    out.stop().await;
}

#[tokio::test]
async fn on_demand_restart_keeps_the_media_sequence_increasing_with_a_discontinuity() {
    let out = Running::start(
        serde_json::json!({ "segment_s": 1, "window": 3, "on_demand": true, "idle_s": 1 }),
    )
    .await;
    let ep = out.endpoint();
    let mut synth = Synth::video(25, 25);
    let feed = feed_video(&out, &mut synth, 8);
    let ((), ()) = tokio::join!(ep.demand(&HlsResource::Playlist), feed);
    let HlsReply::Playlist(first) = ep.serve(HlsResource::Playlist, client("10.0.0.1", "a"), false)
    else {
        panic!("no playlist");
    };
    let last_before = ep.store().latest().unwrap().sequence;
    assert_eq!(discontinuity_sequence(&first), 0);
    assert!(!first.contains("#EXT-X-DISCONTINUITY\n"), "{first}");

    assert!(wait_until(Duration::from_secs(6), || ep.store().is_empty()).await);

    let feed = feed_video(&out, &mut synth, 8);
    let ((), ()) = tokio::join!(ep.demand(&HlsResource::Playlist), feed);
    let HlsReply::Playlist(second) =
        ep.serve(HlsResource::Playlist, client("10.0.0.1", "a"), false)
    else {
        panic!("no playlist after the restart");
    };
    assert!(
        media_sequence(&second) > last_before,
        "media sequence {} must pass {last_before}\n{second}",
        media_sequence(&second)
    );
    assert!(
        second.contains("#EXT-X-DISCONTINUITY\n") || discontinuity_sequence(&second) >= 1,
        "{second}"
    );
    out.stop().await;
}

#[tokio::test]
async fn on_demand_fmp4_restart_starts_a_new_period() {
    let out = Running::start(serde_json::json!({
        "segment_s": 1, "window": 3, "container": "fmp4", "on_demand": true, "idle_s": 1
    }))
    .await;
    let ep = out.endpoint();
    let data = crate::testing::read_fixture("hevc_ac3_spts.ts");
    let feed = async {
        for _ in 0..6 {
            out.send(&data).await;
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    };
    let video = HlsResource::MediaPlaylist("video".into());
    let ((), ()) = tokio::join!(ep.demand(&video), feed);
    let store = ep.cmaf_store().unwrap().clone();
    let last_before = store.latest().unwrap().sequence;
    let first_ordinal = store.latest().unwrap().period.ordinal;
    assert!(wait_until(Duration::from_secs(6), || store.is_empty()).await);
    assert_eq!(store.memory(), 0);

    let feed = async {
        for _ in 0..6 {
            out.send(&data).await;
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    };
    let video = HlsResource::MediaPlaylist("video".into());
    let ((), ()) = tokio::join!(ep.demand(&video), feed);
    let HlsReply::Playlist(media) = ep.serve(
        HlsResource::MediaPlaylist("video".into()),
        client("10.0.0.1", "a"),
        false,
    ) else {
        panic!("no media playlist after the restart");
    };
    assert!(media_sequence(&media) > last_before, "{media}");
    assert!(
        discontinuity_sequence(&media) > first_ordinal || media.contains("#EXT-X-DISCONTINUITY\n"),
        "period numbering continues: {media}"
    );
    out.stop().await;
}

#[tokio::test]
async fn on_demand_request_that_times_out_waiting_gets_not_ready() {
    // No data at all: the wait ends at 2 * segment_s + 5 seconds and the reply is a 503.
    let out = Running::start(serde_json::json!({ "segment_s": 1, "on_demand": true })).await;
    let ep = out.endpoint();
    let waited = Instant::now();
    ep.demand(&HlsResource::Playlist).await;
    let waited = waited.elapsed();
    assert!(
        (Duration::from_millis(6900)..Duration::from_secs(9)).contains(&waited),
        "{waited:?}"
    );
    assert_eq!(
        ep.serve(HlsResource::Playlist, client("10.0.0.1", "a"), false),
        HlsReply::NotReady { retry_after_s: 1 }
    );
    out.stop().await;
}

/// The secret of the test outputs' key deriver.
const TEST_SECRET: [u8; 32] = [5; 32];

fn test_key(period: u64) -> gammity_segment::HlsKey {
    KeyDeriver::from_secret(TEST_SECRET).key("s1", "hls", period)
}

#[test]
fn key_resources_parse() {
    assert_eq!(
        HlsResource::parse_nested("key", "176430000.key"),
        Some(HlsResource::Key(176_430_000))
    );
    assert_eq!(HlsResource::parse_nested("key", "x.key"), None);
    assert_eq!(HlsResource::parse_nested("key", "1.ts"), None);
    let reg = PlayRegistry::default();
    reg.hls_keys()
        .set_deriver(Arc::new(KeyDeriver::from_secret(TEST_SECRET)));
    let f = HlsFactory::new("tv1", &cfg(serde_json::json!({})), reg).unwrap();
    assert_eq!(f.base(), "/hls/tv1");
}

#[test]
fn encryption_needs_a_key_source() {
    let enc = serde_json::json!({ "encryption": { "method": "aes-128" } });
    let err = HlsFactory::new("tv1", &cfg(enc.clone()), PlayRegistry::default()).unwrap_err();
    assert!(err.to_string().contains("HLS encryption"), "{err}");
    let reg = PlayRegistry::default();
    reg.hls_keys()
        .set_deriver(Arc::new(KeyDeriver::from_secret(TEST_SECRET)));
    assert!(HlsFactory::new("tv1", &cfg(enc), reg).is_ok());
}

/// The key URI and period of the first `#EXT-X-KEY` tag of a playlist.
fn first_key(playlist: &str) -> (String, u64) {
    let uri = playlist
        .lines()
        .find_map(|l| l.strip_prefix("#EXT-X-KEY:METHOD=AES-128,URI=\""))
        .and_then(|l| l.split('"').next())
        .unwrap_or_else(|| panic!("no key tag: {playlist}"))
        .to_owned();
    let period = uri
        .strip_prefix("key/")
        .and_then(|u| u.split('.').next())
        .unwrap()
        .parse()
        .unwrap();
    (uri, period)
}

#[tokio::test]
async fn encrypted_ts_segments_decrypt_with_the_served_key() {
    use gammity_segment::crypto::{decrypt_segment, sequence_iv};
    let out = Running::start(serde_json::json!({
        "segment_s": 1, "window": 3, "encryption": { "method": "aes-128", "rotate_s": 0 }
    }))
    .await;
    let ep = out.endpoint();
    assert_eq!(ep.cipher().unwrap().rotate_s(), 0);
    let mut synth = Synth::video(25, 25);
    out.send(&synth.frames(25 * 6)).await;
    out.wait_segments(4).await;
    let a = || client("10.0.0.1", "a");
    let HlsReply::Playlist(text) = ep.serve(HlsResource::Playlist, a(), false) else {
        panic!("no playlist");
    };
    let (uri, period) = first_key(&text);
    assert_eq!(uri, "key/0.key");
    assert_eq!(period, 0, "rotate_s 0: one key");
    // The key resource goes through the registry like every other file.
    let (_, resource) = out.play.hls().lookup("/hls/s1/key/0.key").unwrap();
    let HlsReply::Key(key) = ep.serve(resource, a(), false) else {
        panic!("no key");
    };
    assert_eq!(key, test_key(0));
    assert_eq!(
        format!("{:?}", HlsReply::Key(key.clone())),
        "Key(HlsKey(..))"
    );
    assert_eq!(
        ep.serve(HlsResource::Key(1), a(), false),
        HlsReply::NotFound,
        "no kept segment uses period 1"
    );
    let latest = ep.store().latest().unwrap().sequence;
    let HlsReply::Segment { parts, len } = ep.serve(HlsResource::Segment(latest), a(), false)
    else {
        panic!("no segment");
    };
    let data: Vec<u8> = parts.concat();
    assert_eq!(data.len(), len);
    let clear = decrypt_segment(key.as_bytes(), &sequence_iv(latest), &data).unwrap();
    assert_eq!(clear.len() % 188, 0);
    assert!(clear.chunks(188).all(|p| p[0] == 0x47));
    out.stop().await;
}

#[tokio::test]
async fn unencrypted_output_has_no_keys() {
    let out = Running::start(serde_json::json!({ "segment_s": 1, "window": 3 })).await;
    let ep = out.endpoint();
    let mut synth = Synth::video(25, 25);
    out.send(&synth.frames(25 * 6)).await;
    out.wait_segments(4).await;
    let HlsReply::Playlist(text) = ep.serve(HlsResource::Playlist, client("10.0.0.1", "a"), false)
    else {
        panic!("no playlist");
    };
    assert!(!text.contains("#EXT-X-KEY"), "{text}");
    assert_eq!(
        ep.serve(HlsResource::Key(0), client("10.0.0.1", "a"), false),
        HlsReply::NotFound
    );
    assert!(ep.store().segments().iter().all(|s| s.key_period.is_none()));
    out.stop().await;
}

#[tokio::test]
async fn encrypted_fmp4_keeps_init_clear_and_encrypts_media_segments() {
    use gammity_segment::crypto::{decrypt_segment, sequence_iv};
    use gammity_segment::mp4check::{check_fragment, check_init};
    let out = Running::start(serde_json::json!({
        "segment_s": 1, "window": 3, "container": "fmp4",
        "encryption": { "method": "aes-128", "rotate_s": 3600 }
    }))
    .await;
    let ep = out.endpoint();
    let data = crate::testing::read_fixture("hevc_ac3_spts.ts");
    for _ in 0..4 {
        out.send(&data).await;
    }
    let store = ep.cmaf_store().unwrap().clone();
    assert!(wait_until(Duration::from_secs(5), || store.len() >= 4).await);
    let a = || client("10.0.0.1", "a");
    let HlsReply::Playlist(media) =
        ep.serve(HlsResource::MediaPlaylist("video".into()), a(), false)
    else {
        panic!("no media playlist");
    };
    let map_at = media.find("#EXT-X-MAP:").unwrap();
    let key_at = media.find("#EXT-X-KEY:METHOD=AES-128").unwrap();
    assert!(map_at < key_at, "the first init segment is clear: {media}");
    let (_, period) = first_key(&media);
    let HlsReply::Key(key) = ep.serve(HlsResource::Key(period), a(), false) else {
        panic!("no key for period {period}");
    };
    let map = media
        .lines()
        .find_map(|l| l.strip_prefix("#EXT-X-MAP:URI=\""))
        .and_then(|l| l.strip_suffix('"'))
        .unwrap();
    let (_, r) = out.play.hls().lookup(&format!("/hls/s1/{map}")).unwrap();
    let HlsReply::Mp4(init) = ep.serve(r, a(), false) else {
        panic!("no init");
    };
    assert_eq!(check_init(&init).unwrap().sample_entry, "hvc1", "clear");
    // A media segment of the last key period in the playlist.
    let uri = media.lines().rfind(|l| l.ends_with(".m4s")).unwrap();
    let last_key = media
        .lines()
        .filter_map(|l| l.strip_prefix("#EXT-X-KEY:METHOD=AES-128,URI=\"key/"))
        .next_back()
        .and_then(|l| l.split('.').next())
        .unwrap()
        .parse::<u64>()
        .unwrap();
    let key = if last_key == period {
        key
    } else {
        test_key(last_key)
    };
    let sequence: u64 = uri
        .rsplit('/')
        .next()
        .and_then(|n| n.strip_suffix(".m4s"))
        .unwrap()
        .parse()
        .unwrap();
    let (_, r) = out.play.hls().lookup(&format!("/hls/s1/{uri}")).unwrap();
    let HlsReply::Mp4(seg) = ep.serve(r, a(), false) else {
        panic!("no segment");
    };
    assert!(
        check_fragment(&seg).is_err(),
        "ciphertext is not an MP4 fragment"
    );
    let clear = decrypt_segment(key.as_bytes(), &sequence_iv(sequence), &seg).unwrap();
    check_fragment(&clear).unwrap();
    out.stop().await;
}

#[tokio::test]
async fn encrypted_on_demand_output_restarts_with_keys() {
    let out = Running::start(serde_json::json!({
        "segment_s": 1, "window": 3, "on_demand": true, "idle_s": 1,
        "encryption": { "method": "aes-128", "rotate_s": 10 }
    }))
    .await;
    let ep = out.endpoint();
    let mut synth = Synth::video(25, 25);
    for _ in 0..2 {
        let feed = feed_video(&out, &mut synth, 8);
        let ((), ()) = tokio::join!(ep.demand(&HlsResource::Playlist), feed);
        let HlsReply::Playlist(text) =
            ep.serve(HlsResource::Playlist, client("10.0.0.1", "a"), false)
        else {
            panic!("no playlist");
        };
        let (_, period) = first_key(&text);
        assert!(matches!(
            ep.serve(HlsResource::Key(period), client("10.0.0.1", "a"), false),
            HlsReply::Key(_)
        ));
        // Idle: the segments, and with them the periods in use, are gone.
        assert!(wait_until(Duration::from_secs(6), || ep.store().is_empty()).await);
        assert_eq!(
            ep.serve(HlsResource::Key(period), client("10.0.0.1", "a"), false),
            HlsReply::NotFound
        );
    }
    out.stop().await;
}

// --- Low-latency HLS (AD-28) ---

#[test]
fn part_resources_parse() {
    assert_eq!(
        HlsResource::parse("1764300000.3.ts"),
        Some(HlsResource::Part(1_764_300_000, 3))
    );
    assert_eq!(HlsResource::parse("1.0.ts"), Some(HlsResource::Part(1, 0)));
    for bad in [
        "1..ts",
        ".1.ts",
        "1.x.ts",
        "1.2.3.ts",
        "1.-2.ts",
        "1.123456.ts",
        "1.2.m4s",
    ] {
        assert_eq!(HlsResource::parse(bad), None, "{bad}");
    }
    assert!(
        HlsResource::parse("1.2.3.ts").is_none(),
        "only one part number"
    );
}

#[test]
fn low_latency_needs_no_encryption() {
    let reg = PlayRegistry::default();
    reg.hls_keys()
        .set_deriver(Arc::new(KeyDeriver::from_secret(TEST_SECRET)));
    let ok = HlsFactory::new(
        "tv1",
        &cfg(serde_json::json!({ "low_latency": { "part_ms": 300 } })),
        reg.clone(),
    )
    .unwrap();
    assert_eq!(ok.part, Some(Duration::from_millis(300)));
    // fMP4 segments have parts too.
    let fmp4 = HlsFactory::new(
        "tv1",
        &cfg(serde_json::json!({ "low_latency": {}, "container": "fmp4" })),
        reg.clone(),
    )
    .unwrap();
    assert_eq!(fmp4.part, Some(Duration::from_millis(500)));
    let bad = serde_json::json!({ "low_latency": {}, "encryption": { "method": "aes-128" } });
    assert!(HlsFactory::new("tv1", &cfg(bad), reg).is_err());
}

/// The `URI` attributes of the `EXT-X-PART` lines.
fn part_uris(playlist: &str) -> Vec<String> {
    playlist
        .lines()
        .filter(|l| l.starts_with("#EXT-X-PART:"))
        .filter_map(|l| l.split("URI=\"").nth(1))
        .map(|u| u.split('"').next().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn low_latency_output_lists_and_serves_parts() {
    let out = Running::start(serde_json::json!({
        "segment_s": 1, "window": 4, "low_latency": { "part_ms": 200 }
    }))
    .await;
    let ep = out.endpoint();
    assert_eq!(ep.part_target(), Some(Duration::from_millis(200)));
    let mut synth = Synth::video(25, 25);
    // Six segments, and two frames short of the second part of the open one.
    out.send(&synth.frames(25 * 6 + 8)).await;
    out.wait_segments(6).await;
    assert!(
        wait_until(Duration::from_secs(5), || ep
            .store()
            .open_segment()
            .parts
            .len()
            == 1)
        .await
    );
    let c = || HlsClient {
        raw_query: Some("token=abc".into()),
        token: Some("abc".into()),
        ..client("10.0.0.1", "a")
    };
    let HlsReply::Playlist(text) = ep.serve(HlsResource::Playlist, c(), false) else {
        panic!("no playlist");
    };
    assert!(
        text.starts_with(
            "#EXTM3U\n#EXT-X-VERSION:9\n#EXT-X-TARGETDURATION:1\n\
             #EXT-X-SERVER-CONTROL:CAN-BLOCK-RELOAD=YES,CAN-SKIP-UNTIL=6.000,\
             PART-HOLD-BACK=0.600\n#EXT-X-PART-INF:PART-TARGET=0.200\n"
        ),
        "{text}"
    );
    assert!(text.contains("#EXT-X-PROGRAM-DATE-TIME:"), "{text}");
    assert!(
        text.contains("#EXT-X-PRELOAD-HINT:TYPE=PART,URI=\""),
        "{text}"
    );
    // 1 s segments of 25 frames in parts of 5 frames: 5 parts per segment, listed for the
    // newest three complete segments plus the parts of the open one.
    let uris = part_uris(&text);
    let open = ep.store().open_segment();
    assert_eq!(uris.len(), 3 * 5 + open.parts.len(), "{text}");
    assert!(uris.iter().all(|u| u.ends_with(".ts?token=abc")));
    assert_eq!(
        text.matches("INDEPENDENT=YES").count(),
        3 + usize::from(!open.parts.is_empty()),
        "one keyframe per segment: {text}"
    );
    // Every listed part is served; the parts of a segment add up to the segment.
    let latest = ep.store().latest().unwrap();
    let mut joined = Vec::new();
    for i in 0..5 {
        let reply = ep.serve(HlsResource::Part(latest.sequence, i), c(), false);
        let HlsReply::Segment { parts, len } = reply else {
            panic!("part {i}: {reply:?}");
        };
        assert_eq!(len, parts.iter().map(Bytes::len).sum::<usize>());
        for p in parts {
            joined.extend_from_slice(&p);
        }
    }
    assert_eq!(joined.len(), latest.len());
    let whole: Vec<u8> = latest.parts().iter().flat_map(|b| b.to_vec()).collect();
    assert_eq!(joined, whole);
    // A part that does not exist (yet) is a 404.
    assert_eq!(
        ep.serve(HlsResource::Part(latest.sequence, 5), c(), false),
        HlsReply::NotFound
    );
    assert_eq!(
        ep.serve(HlsResource::Part(latest.sequence + 5, 0), c(), false),
        HlsReply::NotFound
    );
    // Parts count towards the client's session like segments.
    let sessions = out.play.sessions().snapshots();
    assert_eq!(sessions.len(), 1);
    assert!(sessions[0].bytes_sent >= joined.len() as u64);
    out.stop().await;
}

#[tokio::test]
async fn output_without_low_latency_keeps_its_playlist_and_has_no_parts() {
    let out = Running::start(serde_json::json!({ "segment_s": 1, "window": 3 })).await;
    let ep = out.endpoint();
    assert_eq!(ep.part_target(), None);
    let mut synth = Synth::video(25, 25);
    out.send(&synth.frames(25 * 6)).await;
    out.wait_segments(4).await;
    let HlsReply::Playlist(text) = ep.serve(HlsResource::Playlist, client("10.0.0.1", "a"), false)
    else {
        panic!("no playlist");
    };
    assert!(text.starts_with("#EXTM3U\n#EXT-X-VERSION:3\n"), "{text}");
    assert!(!text.contains("PART"), "{text}");
    assert!(!text.contains("PROGRAM-DATE-TIME"), "{text}");
    let latest = ep.store().latest().unwrap().sequence;
    assert_eq!(
        ep.serve(HlsResource::Part(latest, 0), client("10.0.0.1", "a"), false),
        HlsReply::NotFound
    );
    assert!(ep.store().open_segment().parts.is_empty());
    out.stop().await;
}

// --- Low latency with fMP4 segments: CMAF chunks (AD-28) ---

/// An fMP4 low-latency output fed with the H.264/AAC fixture (2 s, a discontinuity per
/// pass) until `segments` segments are complete.
async fn fmp4_ll_output(segments: usize) -> Running {
    let out = Running::start(serde_json::json!({
        "segment_s": 1, "window": 4, "container": "fmp4", "low_latency": { "part_ms": 200 }
    }))
    .await;
    let data = crate::testing::read_fixture("h264_aac_spts.ts");
    let ep = out.endpoint();
    let store = ep.cmaf_store().unwrap().clone();
    let mut pass = 0;
    while store.len() < segments && pass < 40 {
        out.send(&data).await;
        pass += 1;
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        wait_until(Duration::from_secs(5), || store.len() >= segments).await,
        "only {} segments",
        store.len()
    );
    out
}

#[tokio::test]
async fn fmp4_low_latency_lists_and_serves_chunks_per_track() {
    use gammity_segment::mp4check::{check_chunked, check_fragment};
    let out = fmp4_ll_output(5).await;
    let ep = out.endpoint();
    assert_eq!(ep.part_target(), Some(Duration::from_millis(200)));
    let store = ep.cmaf_store().unwrap().clone();
    let c = || HlsClient {
        raw_query: Some("token=abc".into()),
        token: Some("abc".into()),
        ..client("10.0.0.1", "a")
    };
    for (name, other) in [("video", "audio0"), ("audio0", "video")] {
        let (_, r) = out
            .play
            .hls()
            .lookup(&format!("/hls/s1/{name}.m3u8"))
            .unwrap();
        let HlsReply::Playlist(text) = ep.serve(r, c(), false) else {
            panic!("no playlist for {name}");
        };
        assert!(text.starts_with("#EXTM3U\n#EXT-X-VERSION:9\n"), "{text}");
        assert!(text.contains("#EXT-X-SERVER-CONTROL:CAN-BLOCK-RELOAD=YES,CAN-SKIP-UNTIL="));
        assert!(text.contains("#EXT-X-PROGRAM-DATE-TIME:"), "{text}");
        assert!(
            text.contains("#EXT-X-PRELOAD-HINT:TYPE=PART,URI=\""),
            "{text}"
        );
        assert!(
            text.contains(&format!(
                "#EXT-X-RENDITION-REPORT:URI=\"{other}.m3u8?token=abc\",LAST-MSN="
            )),
            "{text}"
        );
        // Every listed part is served, as a valid chunk; the parts of the newest complete
        // segment add up to its media segment.
        let uris = part_uris(&text);
        assert!(uris.len() >= 3, "{text}");
        assert!(uris.iter().all(|u| u.ends_with(".m4s?token=abc")), "{text}");
        let latest = store.latest().unwrap();
        let key = &latest.period.track_named(name).unwrap().1.key;
        let mut joined = Vec::new();
        for uri in uris
            .iter()
            .filter(|u| u.starts_with(&format!("{key}/{}.", latest.sequence)))
        {
            let path = format!("/hls/s1/{}", uri.split('?').next().unwrap());
            let (_, r) = out.play.hls().lookup(&path).unwrap();
            assert!(matches!(r, HlsResource::FragmentPart(..)), "{path}");
            let HlsReply::Mp4(chunk) = ep.serve(r, c(), false) else {
                panic!("no part {path}");
            };
            check_fragment(&chunk).unwrap();
            joined.extend_from_slice(&chunk);
        }
        let (_, r) = out
            .play
            .hls()
            .lookup(&format!("/hls/s1/{key}/{}.m4s", latest.sequence))
            .unwrap();
        let HlsReply::Mp4(segment) = ep.serve(r, c(), false) else {
            panic!("no segment");
        };
        assert_eq!(
            joined,
            segment.as_ref(),
            "{name}: the parts are the segment"
        );
        assert!(check_chunked(&segment).unwrap().len() >= 2);
        // A part that does not exist is a 404.
        let (_, r) = out
            .play
            .hls()
            .lookup(&format!("/hls/s1/{key}/{}.99.m4s", latest.sequence))
            .unwrap();
        assert_eq!(ep.serve(r, c(), false), HlsReply::NotFound);
    }
    // The multivariant playlist is unchanged; the status reports the part target.
    let HlsReply::Playlist(master) = ep.serve(HlsResource::Playlist, c(), false) else {
        panic!("no multivariant playlist");
    };
    assert!(
        master.contains(",AUDIO=\"aud\"\nvideo.m3u8?token=abc\n"),
        "{master}"
    );
    let (target, _) = ep.low_latency_status().unwrap();
    assert!(target >= Duration::from_millis(200));
    out.stop().await;
}

#[tokio::test]
async fn fmp4_low_latency_blocks_per_track() {
    let out = fmp4_ll_output(3).await;
    let ep = out.endpoint();
    let store = ep.cmaf_store().unwrap().clone();
    let edge = store.live_edge("video");
    // A request for the next part of the video track waits until it exists.
    let (seq, part) = if edge.open_parts > 0 {
        (edge.open_sequence, edge.open_parts)
    } else {
        (edge.open_sequence, 0)
    };
    let waiting = {
        let ep = Arc::clone(&ep);
        tokio::spawn(async move {
            let c = HlsClient {
                raw_query: Some(format!("_HLS_msn={seq}&_HLS_part={part}")),
                ..client("10.0.0.2", "b")
            };
            ep.serve_async(HlsResource::MediaPlaylist("video".into()), c, false)
                .await
        })
    };
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!waiting.is_finished(), "the part is not there yet");
    // More stream: the part closes and the playlist comes back with it.
    let data = crate::testing::read_fixture("h264_aac_spts.ts");
    out.send(&data).await;
    let reply = tokio::time::timeout(Duration::from_secs(5), waiting)
        .await
        .expect("answered")
        .unwrap();
    let HlsReply::Playlist(text) = reply else {
        panic!("{reply:?}");
    };
    let latest = store.latest().unwrap();
    let key = &latest.period.track_named("video").unwrap().1.key;
    assert!(
        text.contains(&format!("URI=\"{key}/{seq}.{part}.m4s\""))
            || text.contains(&format!("URI=\"{key}/{}.0.m4s\"", seq + 1)),
        "{seq}.{part} missing:\n{text}"
    );
    assert!(!text.contains("_HLS_"), "directives are not copied: {text}");
    // `_HLS_msn` far ahead is refused.
    let c = HlsClient {
        raw_query: Some(format!("_HLS_msn={}", seq + 10)),
        ..client("10.0.0.2", "b")
    };
    assert!(matches!(
        ep.serve_async(HlsResource::MediaPlaylist("audio0".into()), c, false)
            .await,
        HlsReply::BadRequest(_)
    ));
    out.stop().await;
}

// --- Blocking requests (LL-HLS, AD-28), on an endpoint whose store the test fills ---

#[test]
fn delivery_directives_parse_and_strip() {
    let p = |q: &str| BlockingRequest::parse(Some(q));
    assert_eq!(p("token=a"), Ok(None));
    assert_eq!(BlockingRequest::parse(None), Ok(None));
    assert_eq!(
        p("token=a&_HLS_msn=12&_HLS_part=3"),
        Ok(Some(BlockingRequest {
            msn: 12,
            part: Some(3)
        }))
    );
    assert_eq!(
        p("_HLS_msn=12"),
        Ok(Some(BlockingRequest {
            msn: 12,
            part: None
        }))
    );
    assert_eq!(
        p("_HLS_msn=12&_HLS_msn=99"),
        Ok(Some(BlockingRequest {
            msn: 12,
            part: None
        })),
        "the first one counts"
    );
    for bad in [
        "_HLS_part=1",
        "_HLS_msn=",
        "_HLS_msn=-1",
        "_HLS_msn=1x",
        "_HLS_msn",
        "_HLS_msn=1&_HLS_part=a",
        "_HLS_msn=1&_HLS_part=99999999999",
        "_HLS_msn=999999999999999999999",
    ] {
        assert!(p(bad).is_err(), "{bad}");
    }
    assert_eq!(
        strip_directives("token=a&_HLS_msn=1&_HLS_part=2&x=y"),
        Some("token=a&x=y".to_owned())
    );
    assert_eq!(strip_directives("_HLS_msn=1&_HLS_skip=YES"), None);
    assert_eq!(strip_directives(""), None);
}

/// An LL endpoint (`segment_s` 1, parts of 0.5 s) on a store the test fills by hand, so the
/// tests run on tokio's paused clock.
struct LlEndpoint {
    ep: Arc<HlsEndpoint>,
    cancel: CancellationToken,
    play: PlayRegistry,
}

impl LlEndpoint {
    fn new(window: usize) -> Self {
        let play = PlayRegistry::default();
        let cancel = CancellationToken::new();
        let ep = Arc::new(HlsEndpoint {
            base: "/hls/tv1".into(),
            stream: StreamId::new("tv1"),
            output: OutputId::new("hls"),
            store: Arc::new(SegmentStore::new(StoreConfig::new(window, 100))),
            fmp4: None,
            subtitles: None,
            offer: SubtitleOffer::default(),
            segment_s: 1,
            cancel: cancel.clone(),
            clients: ClientSessions::new(
                StreamId::new("tv1"),
                OutputId::new("hls"),
                SessionProtocol::Hls,
                1,
                cancel.clone(),
                Arc::new(OutputStats::default()),
                play.sessions().clone(),
            ),
            ads: None,
            gate: None,
            cipher: None,
            drm: None,
            drm_registry: crate::drm::DrmRegistry::default(),
            part_target_90k: Some(45_000),
            registry: play.hls().clone(),
            variants: Vec::new(),
            container: HlsContainer::Ts,
            ts_info: Arc::default(),
        });
        Self { ep, cancel, play }
    }

    fn part(&self, index: u32) {
        self.ep.store.push_part(gammity_segment::Part {
            index,
            parts: vec![Bytes::from(vec![0x47u8; 188])],
            len: 188,
            duration_90k: 45_000,
            independent: index == 0,
            discontinuity: false,
            segment_start_pts: None,
        });
    }

    /// Closes the open segment, which has `parts` parts of one packet each.
    fn close(&self, parts: u32) -> u64 {
        let n = parts as usize;
        self.ep.store.push(Segment {
            parts: vec![Bytes::from(vec![0x47u8; 188 * n])],
            len: 188 * n,
            duration_90k: 45_000 * u64::from(parts),
            start_pts: None,
            discontinuity: false,
            keyframe: true,
        })
    }

    /// A whole segment of two parts.
    fn segment(&self) -> u64 {
        self.part(0);
        self.part(1);
        self.close(2)
    }

    /// Spawns a request of client `who` with this query.
    fn spawn(
        &self,
        resource: HlsResource,
        who: &str,
        query: &str,
    ) -> JoinHandle<(HlsReply, tokio::time::Instant)> {
        let ep = Arc::clone(&self.ep);
        let c = HlsClient {
            raw_query: Some(query.to_owned()),
            token: Some(who.to_owned()),
            ..client("10.0.0.1", "ll")
        };
        tokio::spawn(async move {
            let reply = ep.serve_async(resource, c, false).await;
            (reply, tokio::time::Instant::now())
        })
    }

    fn ask(&self, who: &str) -> HlsClient {
        HlsClient {
            token: Some(who.to_owned()),
            ..client("10.0.0.1", "ll")
        }
    }
}

/// Lets spawned requests run up to their wait (the clock is paused, so this takes no time).
async fn settle() {
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
}

fn playlist(reply: HlsReply) -> String {
    match reply {
        HlsReply::Playlist(text) => text,
        other => panic!("not a playlist: {other:?}"),
    }
}

#[tokio::test(start_paused = true)]
async fn blocking_playlist_returns_as_soon_as_the_part_exists() {
    let ll = LlEndpoint::new(3);
    ll.segment(); // 100
    ll.segment(); // 101; the open segment is 102
    let start = tokio::time::Instant::now();
    let part = ll.spawn(
        HlsResource::Playlist,
        "a",
        "token=a&_HLS_msn=102&_HLS_part=0",
    );
    let whole = ll.spawn(HlsResource::Playlist, "b", "token=b&_HLS_msn=102");
    settle().await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(!part.is_finished() && !whole.is_finished());
    ll.part(0);
    let (reply, at) = part.await.unwrap();
    assert_eq!(at - start, Duration::from_millis(400), "answered at once");
    let text = playlist(reply);
    assert!(
        text.contains("#EXT-X-PART:DURATION=0.500,URI=\"102.0.ts?token=a\",INDEPENDENT=YES"),
        "{text}"
    );
    assert!(
        text.ends_with("#EXT-X-PRELOAD-HINT:TYPE=PART,URI=\"102.1.ts?token=a\"\n"),
        "{text}"
    );
    assert!(
        !text.contains("_HLS_"),
        "directives stay out of the URIs: {text}"
    );
    assert!(
        !text.contains("RENDITION-REPORT"),
        "a TS output has one rendition"
    );
    // `_HLS_msn` alone waits for the complete segment.
    tokio::time::sleep(Duration::from_millis(500)).await;
    ll.part(1);
    settle().await;
    assert!(!whole.is_finished(), "segment 102 is not complete yet");
    ll.close(2);
    let (reply, at) = whole.await.unwrap();
    assert_eq!(at - start, Duration::from_millis(900));
    let text = playlist(reply);
    assert!(text.contains("\n102.ts?token=b\n"), "{text}");
    // Reached already: answered without waiting.
    let (reply, at) = ll
        .spawn(HlsResource::Playlist, "a", "_HLS_msn=101&_HLS_part=5")
        .await
        .unwrap();
    assert_eq!(at - start, Duration::from_millis(900));
    assert!(playlist(reply).contains("102.ts"));
    // A part beyond the last part of a complete segment means the first part of the next.
    let next = ll.spawn(HlsResource::Playlist, "a", "_HLS_msn=102&_HLS_part=2");
    settle().await;
    assert!(!next.is_finished());
    ll.part(0);
    assert!(playlist(next.await.unwrap().0).contains("103.0.ts"));
}

#[tokio::test(start_paused = true)]
async fn blocking_playlist_times_out_with_503() {
    let ll = LlEndpoint::new(3);
    ll.segment();
    ll.segment();
    let start = tokio::time::Instant::now();
    let (reply, at) = ll
        .spawn(HlsResource::Playlist, "a", "_HLS_msn=102&_HLS_part=0")
        .await
        .unwrap();
    assert_eq!(reply, HlsReply::BlockTimeout);
    assert_eq!(
        at - start,
        Duration::from_secs(3),
        "three segment durations"
    );
    assert_eq!(ll.ep.clients.waiting(&ll.ask("a")), 0);
}

#[tokio::test(start_paused = true)]
async fn blocking_playlist_rejects_bad_directives() {
    let ll = LlEndpoint::new(3);
    ll.segment();
    ll.segment(); // live edge: 101
    let bad = |q: &'static str| {
        let h = ll.spawn(HlsResource::Playlist, "a", q);
        async move { h.await.unwrap().0 }
    };
    assert!(matches!(bad("_HLS_part=0").await, HlsReply::BadRequest(_)));
    assert!(matches!(bad("_HLS_msn=x").await, HlsReply::BadRequest(_)));
    assert!(
        matches!(bad("_HLS_msn=104").await, HlsReply::BadRequest(_)),
        "live + 3"
    );
    assert!(matches!(
        bad("_HLS_msn=104&_HLS_part=0").await,
        HlsReply::BadRequest(_)
    ));
    // Live edge + 2 is allowed (and times out here, nothing arrives).
    assert_eq!(bad("_HLS_msn=103").await, HlsReply::BlockTimeout);
    // The media playlist alias is blocking too; segments ignore the directives.
    assert!(matches!(
        ll.spawn(HlsResource::TsMedia, "a", "_HLS_part=0")
            .await
            .unwrap()
            .0,
        HlsReply::BadRequest(_)
    ));
    assert!(matches!(
        ll.spawn(HlsResource::Segment(100), "a", "_HLS_part=0")
            .await
            .unwrap()
            .0,
        HlsReply::Segment { .. }
    ));
}

#[tokio::test]
async fn output_without_low_latency_ignores_directives() {
    let out = Running::start(serde_json::json!({ "segment_s": 1, "window": 3 })).await;
    let ep = out.endpoint();
    let mut synth = Synth::video(25, 25);
    out.send(&synth.frames(25 * 3 + 2)).await;
    out.wait_segments(3).await;
    let c = HlsClient {
        raw_query: Some("_HLS_part=1".into()),
        ..client("10.0.0.1", "a")
    };
    let text = playlist(ep.serve_async(HlsResource::Playlist, c, false).await);
    assert!(text.starts_with("#EXTM3U\n#EXT-X-VERSION:3\n"), "{text}");
    out.stop().await;
}

#[tokio::test(start_paused = true)]
async fn one_part_wakes_every_waiter_once() {
    let ll = LlEndpoint::new(3);
    ll.segment();
    ll.segment();
    let first: Vec<_> = ["a", "b", "c"]
        .iter()
        .map(|who| ll.spawn(HlsResource::Playlist, who, "_HLS_msn=102&_HLS_part=0"))
        .collect();
    let second = ll.spawn(HlsResource::Playlist, "d", "_HLS_msn=102&_HLS_part=1");
    settle().await;
    assert!(first.iter().all(|h| !h.is_finished()));
    ll.part(0);
    let start = tokio::time::Instant::now();
    for h in first {
        let (reply, at) = h.await.unwrap();
        assert_eq!(at, start, "woken by the same part");
        assert!(playlist(reply).contains("102.0.ts"));
    }
    settle().await;
    assert!(!second.is_finished(), "part 1 is not there yet");
    ll.part(1);
    assert!(playlist(second.await.unwrap().0).contains("102.1.ts"));
}

#[tokio::test(start_paused = true)]
async fn hinted_part_waits_until_it_is_complete() {
    let ll = LlEndpoint::new(3);
    ll.segment();
    ll.segment();
    let start = tokio::time::Instant::now();
    let hinted = ll.spawn(HlsResource::Part(102, 0), "a", "token=a");
    settle().await;
    // A part further ahead than the hint does not wait.
    let (reply, _) = ll.spawn(HlsResource::Part(102, 1), "a", "").await.unwrap();
    assert_eq!(reply, HlsReply::NotFound);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!hinted.is_finished());
    ll.part(0);
    let (reply, at) = hinted.await.unwrap();
    assert_eq!(at - start, Duration::from_millis(500));
    assert_eq!(
        reply,
        HlsReply::Segment {
            parts: vec![Bytes::from(vec![0x47u8; 188])],
            len: 188
        }
    );
    // The hinted part of a segment that then closes without it: a 404 once it closed.
    let never = ll.spawn(HlsResource::Part(102, 1), "a", "");
    settle().await;
    assert!(!never.is_finished());
    ll.close(1);
    assert_eq!(never.await.unwrap().0, HlsReply::NotFound);
    // The hinted part times out like a playlist.
    let start = tokio::time::Instant::now();
    let (reply, at) = ll.spawn(HlsResource::Part(103, 0), "a", "").await.unwrap();
    assert_eq!(reply, HlsReply::BlockTimeout);
    assert_eq!(at - start, Duration::from_secs(3));
}

#[tokio::test(start_paused = true)]
async fn waiters_per_client_are_capped_at_the_window() {
    let ll = LlEndpoint::new(3);
    ll.segment();
    ll.segment();
    let waiting: Vec<_> = (0..3)
        .map(|_| ll.spawn(HlsResource::Playlist, "a", "_HLS_msn=102&_HLS_part=0"))
        .collect();
    settle().await;
    assert_eq!(ll.ep.clients.waiting(&ll.ask("a")), 3);
    let (reply, _) = ll.spawn(HlsResource::Part(102, 0), "a", "").await.unwrap();
    assert_eq!(reply, HlsReply::TooManyWaiters);
    // Another client is not affected.
    let other = ll.spawn(HlsResource::Playlist, "b", "_HLS_msn=102&_HLS_part=0");
    settle().await;
    assert!(!other.is_finished());
    // A client that goes away frees its waiter at once.
    waiting[0].abort();
    settle().await;
    assert_eq!(ll.ep.clients.waiting(&ll.ask("a")), 2);
    let again = ll.spawn(HlsResource::Playlist, "a", "_HLS_msn=102&_HLS_part=0");
    settle().await;
    assert_eq!(ll.ep.clients.waiting(&ll.ask("a")), 3);
    ll.part(0);
    for h in waiting.into_iter().skip(1).chain([again, other]) {
        assert!(matches!(h.await.unwrap().0, HlsReply::Playlist(_)));
    }
    assert_eq!(ll.ep.clients.waiting(&ll.ask("a")), 0);
}

#[tokio::test(start_paused = true)]
async fn output_stop_wakes_waiters_with_not_found() {
    let ll = LlEndpoint::new(3);
    ll.segment();
    ll.segment();
    let start = tokio::time::Instant::now();
    let playlist_wait = ll.spawn(HlsResource::Playlist, "a", "_HLS_msn=102&_HLS_part=0");
    let part_wait = ll.spawn(HlsResource::Part(102, 0), "b", "");
    settle().await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    ll.cancel.cancel();
    for h in [playlist_wait, part_wait] {
        let (reply, at) = h.await.unwrap();
        assert_eq!(reply, HlsReply::NotFound);
        assert_eq!(at - start, Duration::from_millis(200));
    }
}

#[tokio::test(start_paused = true)]
async fn a_waiting_client_keeps_its_session() {
    let ll = LlEndpoint::new(3);
    ll.segment();
    ll.segment();
    assert!(matches!(
        ll.ep.serve(HlsResource::Playlist, ll.ask("a"), false),
        HlsReply::Playlist(_)
    ));
    assert_eq!(ll.play.sessions().snapshots().len(), 1);
    let wait = ll.spawn(HlsResource::Playlist, "a", "_HLS_msn=102&_HLS_part=0");
    settle().await;
    // Long after the last answer the client is still waiting: the session stays.
    ll.ep
        .expire_sessions(Instant::now() + Duration::from_secs(60));
    assert_eq!(ll.play.sessions().snapshots().len(), 1);
    ll.part(0);
    assert!(matches!(wait.await.unwrap().0, HlsReply::Playlist(_)));
    // Without a waiting request it expires as before.
    ll.ep
        .expire_sessions(Instant::now() + Duration::from_secs(120));
    assert!(ll.play.sessions().snapshots().is_empty());
}

#[tokio::test(start_paused = true)]
async fn low_latency_status_follows_the_longest_part() {
    let ll = LlEndpoint::new(3);
    assert_eq!(
        ll.ep.low_latency_status(),
        Some((Duration::from_millis(500), Duration::from_millis(2000)))
    );
    ll.ep.store.push_part(gammity_segment::Part {
        index: 0,
        parts: vec![Bytes::from(vec![0x47u8; 188])],
        len: 188,
        duration_90k: 48_600, // 540 ms: a frame over
        independent: true,
        discontinuity: false,
        segment_start_pts: None,
    });
    assert_eq!(
        ll.ep.low_latency_status(),
        Some((Duration::from_millis(540), Duration::from_millis(2160)))
    );
}

/// A key provider for tests: answers keys while `ok` is set, fails otherwise.
#[derive(Debug)]
struct SwitchFetcher {
    ok: std::sync::atomic::AtomicBool,
}

#[async_trait::async_trait]
impl crate::drm::source::KeyFetcher for SwitchFetcher {
    async fn fetch(
        &self,
        req: &crate::drm::source::KeyRequest,
    ) -> Result<Vec<(u64, gammity_segment::cmaf::encrypt::PeriodKey)>, crate::drm::http::FetchError>
    {
        use gammity_segment::cmaf::encrypt::{
            ContentKey, DrmSystem, PeriodKey, WIDEVINE_SYSTEM_ID,
        };
        if !self.ok.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(crate::drm::http::FetchError::transient(
                "key server down (test)",
            ));
        }
        Ok(req
            .periods
            .iter()
            .map(|(p, kid)| {
                let pssh = gammity_segment::cmaf::boxes::pssh_box(&WIDEVINE_SYSTEM_ID, &[], b"t");
                (
                    *p,
                    PeriodKey::new(
                        ContentKey::new(*kid, [0x5c; 16]),
                        vec![(DrmSystem::Widevine, pssh)],
                        Vec::new(),
                        None,
                    ),
                )
            })
            .collect())
    }
}

/// Fail closed at the output (AD-67): while the key provider fails the output publishes
/// nothing, its status is `failed` and its playlists answer the reason; when the provider
/// answers, segments come and the output is running again.
#[tokio::test]
async fn an_output_without_drm_keys_fails_closed_and_recovers() {
    let fetcher = Arc::new(SwitchFetcher {
        ok: std::sync::atomic::AtomicBool::new(false),
    });
    let play = PlayRegistry::default();
    play.drm().set_specs(
        vec![(
            "kms".into(),
            crate::drm::ProviderSpec::Remote(Ok(crate::drm::RemoteProvider {
                type_name: "cpix",
                fetcher: Arc::clone(&fetcher) as Arc<dyn crate::drm::source::KeyFetcher>,
                content_id: "{stream}".into(),
                max_stale: Duration::from_secs(600),
                systems: vec![gammity_config::model::DrmSystem::Widevine],
                fingerprint: 1,
            })),
        )],
        None,
    );
    let out = Running::start_with(
        play,
        serde_json::json!({ "segment_s": 1, "window": 3, "container": "fmp4",
            "drm": { "provider": "kms", "scheme": "cbcs", "systems": ["widevine"] } }),
    )
    .await;
    let ep = out.endpoint();
    let store = ep.cmaf_store().unwrap().clone();
    let data = crate::testing::read_fixture("h264_aac_spts.ts");
    let mut status = out.status.clone();
    // The provider fails: no segment, status failed with the reason.
    for _ in 0..3 {
        out.send(&data).await;
    }
    assert!(
        wait_until(Duration::from_secs(5), || matches!(
            &*status.borrow_and_update(),
            OutputStatus::Failed { reason } if reason.contains("key server down")
        ))
        .await,
        "{:?}",
        *out.status.borrow()
    );
    assert!(store.is_empty(), "nothing published without a key");
    match ep.serve(HlsResource::Playlist, client("10.0.0.1", "a"), false) {
        HlsReply::Unsupported(reason) => assert!(reason.contains("key server down"), "{reason}"),
        other => panic!("{other:?}"),
    }
    // The provider answers again: segments, running.
    fetcher.ok.store(true, std::sync::atomic::Ordering::Relaxed);
    for _ in 0..40 {
        out.send(&data).await;
        if store.len() >= 2 && matches!(*out.status.borrow(), OutputStatus::Running) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(store.len() >= 2, "segments after recovery");
    assert_eq!(*out.status.borrow(), OutputStatus::Running);
    let HlsReply::Playlist(master) =
        ep.serve(HlsResource::Playlist, client("10.0.0.1", "a"), false)
    else {
        panic!("no playlist after recovery");
    };
    assert!(
        master.contains("EXT-X-SESSION-KEY:METHOD=SAMPLE-AES"),
        "{master}"
    );
    out.stop().await;
}

/// `encryption.keyserver` (task 16.4): the keys of every key period come from an external key
/// server (a fake on loopback, HTTPS with a test CA), the playlists name its publish URI
/// (without the client's token), gammity never serves those keys; while the key server fails
/// the output publishes nothing and is failed, and it recovers when the server answers.
#[tokio::test]
async fn an_external_key_server_supplies_the_aes_keys_and_fails_closed() {
    use crate::drm::fake_kms::{FakeKms, Response};
    use gammity_segment::crypto::{decrypt_segment, sequence_iv};
    use sha2::{Digest, Sha256};
    let up = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let up2 = Arc::clone(&up);
    let key_of = |target: &str| -> [u8; 16] {
        let d = Sha256::digest(target.as_bytes());
        d[..16].try_into().unwrap()
    };
    let kms = FakeKms::start(false, move |r| {
        if up2.load(std::sync::atomic::Ordering::Relaxed) {
            Response::ok(key_of(&r.target).to_vec())
        } else {
            Response::status(500)
        }
    })
    .await;
    let out = Running::start(serde_json::json!({
        "segment_s": 1, "window": 3,
        "encryption": { "method": "aes-128", "rotate_s": 60, "keyserver": {
            "url": format!("{}/keys/{{stream}}/{{output}}/{{period}}", kms.base),
            "publish": "https://keys.example/{stream}/{period}.key",
            "token": "ks-token",
            "tls": { "ca": kms.ca },
            "timeout_s": 2, "retries": 0
        } }
    }))
    .await;
    let ep = out.endpoint();
    let mut synth = Synth::video(25, 25);
    // The key server fails: no segment, failed.
    for _ in 0..30 {
        out.send(&synth.frames(25)).await;
        if matches!(*out.status.borrow(), OutputStatus::Failed { .. }) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        matches!(&*out.status.borrow(), OutputStatus::Failed { reason } if reason.contains("500")),
        "{:?}",
        *out.status.borrow()
    );
    assert!(ep.store().is_empty(), "nothing published without a key");
    // It answers: segments, running.
    up.store(true, std::sync::atomic::Ordering::Relaxed);
    for _ in 0..60 {
        out.send(&synth.frames(25)).await;
        if ep.store().len() >= 3 && matches!(*out.status.borrow(), OutputStatus::Running) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(*out.status.borrow(), OutputStatus::Running);
    let a = || HlsClient {
        raw_query: Some("token=viewer".into()),
        ..client("10.0.0.1", "a")
    };
    let HlsReply::Playlist(text) = ep.serve(HlsResource::Playlist, a(), false) else {
        panic!("no playlist");
    };
    let latest = ep.store().latest().unwrap();
    let period = latest.key_period.unwrap();
    assert!(
        text.contains(&format!(
            "#EXT-X-KEY:METHOD=AES-128,URI=\"https://keys.example/s1/{period}.key\"\n"
        )),
        "{text}"
    );
    assert_eq!(
        ep.serve(HlsResource::Key(period), a(), false),
        HlsReply::NotFound
    );
    let HlsReply::Segment { parts, .. } =
        ep.serve(HlsResource::Segment(latest.sequence), a(), false)
    else {
        panic!("no segment");
    };
    let key = key_of(&format!("/keys/s1/hls/{period}"));
    let clear = decrypt_segment(&key, &sequence_iv(latest.sequence), &parts.concat()).unwrap();
    assert!(clear.chunks(188).all(|p| p[0] == 0x47));
    let seen = kms.seen();
    assert!(seen.iter().all(|r| r.method == "GET"));
    assert_eq!(
        seen.last().unwrap().headers["authorization"],
        "Bearer ks-token"
    );
    out.stop().await;
}
