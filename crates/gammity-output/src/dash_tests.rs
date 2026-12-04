//! Tests of the DASH output: the fixtures fed into a stream bus, the output task, and
//! requests on its endpoint.

use std::time::{Duration, Instant};

use gammity_core::mock::wait_until;
use gammity_core::stats::OutputStats;
use gammity_core::{SessionProtocol, StreamBusTx, TsChunk};
use gammity_segment::mp4check::{check_fragment, check_init};
use gammity_segment::testing::chunks;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use super::*;
use crate::testing::read_fixture;

#[allow(clippy::needless_pass_by_value)]
fn cfg(v: serde_json::Value) -> DashOutput {
    let mut base = serde_json::json!({ "id": "dash" });
    for (k, val) in v.as_object().into_iter().flatten() {
        base[k] = val.clone();
    }
    serde_json::from_value(base).unwrap()
}

#[test]
fn resources_parse() {
    assert_eq!(
        DashResource::parse("manifest.mpd"),
        Some(DashResource::Manifest)
    );
    assert_eq!(
        DashResource::parse("video_17/init.mp4"),
        Some(DashResource::Init("video_17".into()))
    );
    assert_eq!(
        DashResource::parse("audio0_17/1764300000.m4s"),
        Some(DashResource::Segment("audio0_17".into(), 1_764_300_000))
    );
    for bad in [
        "",
        "x.mpd",
        "video/x.m4s",
        "../init.mp4",
        "Video/init.mp4",
        "a/b/1.m4s",
    ] {
        assert_eq!(DashResource::parse(bad), None, "{bad}");
    }
}

#[test]
fn base_path_defaults_and_validation() {
    let reg = PlayRegistry::default();
    let f = DashFactory::new("tv1", &cfg(serde_json::json!({})), reg.clone()).unwrap();
    assert_eq!(f.base(), "/dash/tv1");
    let f = DashFactory::new(
        "tv1",
        &cfg(serde_json::json!({"path": "/live/{id}/"})),
        reg.clone(),
    )
    .unwrap();
    assert_eq!(f.base(), "/live/tv1");
    for bad in ["dash", "/a?b", "/", "/api/x", "/a//b"] {
        assert!(
            DashFactory::new("tv1", &cfg(serde_json::json!({"path": bad})), reg.clone()).is_err(),
            "{bad}"
        );
    }
}

struct Running {
    bus: StreamBusTx,
    play: PlayRegistry,
    cancel: CancellationToken,
    task: JoinHandle<Result<(), OutputError>>,
    status: watch::Receiver<OutputStatus>,
}

impl Running {
    async fn start(output: serde_json::Value) -> Self {
        let play = PlayRegistry::default();
        let factory = DashFactory::new("s1", &cfg(output), play.clone()).unwrap();
        let bus = StreamBusTx::new(1 << 16);
        let cancel = CancellationToken::new();
        let (status_tx, status) = watch::channel(OutputStatus::Idle);
        let ctx = OutputCtx {
            stream_id: StreamId::new("s1"),
            output_id: OutputId::new("dash"),
            bus: bus.subscribe(),
            status: status_tx,
            cancel: cancel.clone(),
            stats: Arc::new(OutputStats::default()),
            gate: gammity_core::gate::SendGate::open(),
        };
        let task = tokio::spawn(factory.create().unwrap().run(ctx));
        assert!(
            wait_until(Duration::from_secs(5), || play
                .dash()
                .endpoint("/dash/s1")
                .is_some())
            .await
        );
        Self {
            bus,
            play,
            cancel,
            task,
            status,
        }
    }

    fn endpoint(&self) -> Arc<DashEndpoint> {
        self.play.dash().endpoint("/dash/s1").unwrap()
    }

    /// Sends the fixture `times` times in bus-sized chunks.
    async fn send(&self, data: &[u8], times: usize) {
        for _ in 0..times {
            for (i, c) in chunks(data).into_iter().enumerate() {
                self.bus.send(TsChunk::new_unchecked(c, Instant::now()));
                if i % 64 == 63 {
                    tokio::task::yield_now().await;
                }
            }
        }
    }

    async fn stop(self) {
        self.cancel.cancel();
        self.task.await.unwrap().unwrap();
    }
}

fn client(ip: &str, ua: &str) -> DashClient {
    DashClient {
        remote: Some(format!("{ip}:5000").parse().unwrap()),
        user_agent: Some(ua.to_owned()),
        ..DashClient::default()
    }
}

#[tokio::test]
async fn serves_manifest_init_and_segments_of_h264_aac() {
    let out = Running::start(serde_json::json!({ "segment_s": 1, "window": 3 })).await;
    let ep = out.endpoint();
    assert_eq!(
        ep.serve(DashResource::Manifest, client("10.0.0.1", "a"), false),
        DashReply::NotReady { retry_after_s: 1 }
    );
    out.send(&read_fixture("h264_aac_spts.ts"), 4).await;
    assert!(wait_until(Duration::from_secs(5), || ep.store().len() >= 4).await);

    let (found, resource) = out.play.dash().lookup("/dash/s1/manifest.mpd").unwrap();
    assert!(Arc::ptr_eq(&found, &ep));
    let DashReply::Manifest(mpd) = ep.serve(
        resource,
        DashClient {
            raw_query: Some("token=a&b=1".into()),
            token: Some("a".into()),
            ..client("10.0.0.1", "dash.js")
        },
        false,
    ) else {
        panic!("no manifest");
    };
    assert!(mpd.contains("type=\"dynamic\""), "{mpd}");
    assert!(mpd.contains("timeShiftBufferDepth=\"PT3S\""), "{mpd}");
    assert!(mpd.contains("codecs=\"mp4a.40.2\""), "{mpd}");
    assert!(mpd.contains("codecs=\"avc1.42"), "{mpd}");
    assert!(mpd.contains("$Number$.m4s?token=a&amp;b=1\""), "{mpd}");
    assert!(mpd.contains("<SegmentTimeline>"), "{mpd}");
    assert!(mpd.contains("urn:mpeg:dash:utc:direct:2014"), "{mpd}");

    // Notice files of a switched session are below `notice/`; another client gets nothing
    // there.
    let (_, r) = out
        .play
        .dash()
        .lookup("/dash/s1/notice/video_1/7.m4s")
        .unwrap();
    assert_eq!(
        r,
        DashResource::Notice(Box::new(DashResource::Segment("video_1".into(), 7)))
    );
    assert_eq!(r.track(), Some("video_1"));
    assert_eq!(
        ep.serve(r, client("10.0.0.9", "other"), false),
        DashReply::NotFound
    );
    assert!(
        out.play
            .dash()
            .lookup("/dash/s1/notice/manifest.mpd")
            .is_none()
    );

    let latest = ep.store().latest().unwrap();
    for track in &latest.period.tracks {
        let path = format!("/dash/s1/{}/init.mp4", track.key);
        let (_, r) = out.play.dash().lookup(&path).unwrap();
        let DashReply::Init(init) = ep.serve(r, client("10.0.0.1", "dash.js"), false) else {
            panic!("no init for {}", track.key);
        };
        check_init(&init).unwrap();
        let path = format!("/dash/s1/{}/{}.m4s", track.key, latest.sequence);
        let (_, r) = out.play.dash().lookup(&path).unwrap();
        let DashReply::Segment(seg) = ep.serve(r, client("10.0.0.1", "dash.js"), false) else {
            panic!("no segment for {}", track.key);
        };
        check_fragment(&seg).unwrap();
    }
    assert_eq!(
        ep.serve(
            DashResource::Segment("video_1".into(), 1),
            client("10.0.0.1", "dash.js"),
            false
        ),
        DashReply::NotFound
    );
    // One session per client key (address + user agent, or token), protocol dash, bytes
    // counted.
    let snapshots = out.play.sessions().snapshots();
    assert_eq!(snapshots.len(), 3, "{snapshots:?}");
    assert!(
        snapshots
            .iter()
            .all(|s| s.protocol == SessionProtocol::Dash)
    );
    assert!(snapshots.iter().any(|s| s.bytes_sent > 0));
    out.stop().await;
    assert!(out_closed(&ep));
}

fn out_closed(ep: &DashEndpoint) -> bool {
    ep.client_count() == 0
}

#[tokio::test]
async fn mpeg2_video_gives_unsupported_codec() {
    let out = Running::start(serde_json::json!({ "segment_s": 1 })).await;
    let ep = out.endpoint();
    out.send(&read_fixture("mpeg2_mp2_spts.ts"), 3).await;
    let mut status = out.status.clone();
    assert!(
        wait_until(Duration::from_secs(5), || matches!(
            *status.borrow_and_update(),
            OutputStatus::UnsupportedCodec { .. }
        ))
        .await,
        "status {:?}",
        *out.status.borrow()
    );
    let DashReply::Unsupported(reason) =
        ep.serve(DashResource::Manifest, client("10.0.0.1", "a"), false)
    else {
        panic!("expected unsupported");
    };
    assert!(reason.contains("MPEG-2"), "{reason}");
    // An input switch to H.264 makes the output work again.
    out.send(&read_fixture("h264_aac_spts.ts"), 4).await;
    assert!(
        wait_until(Duration::from_secs(5), || *out.status.borrow()
            == OutputStatus::Running)
        .await
    );
    assert!(wait_until(Duration::from_secs(5), || ep.store().len() >= 2).await);
    assert!(matches!(
        ep.serve(DashResource::Manifest, client("10.0.0.1", "a"), false),
        DashReply::Manifest(_)
    ));
    out.stop().await;
}

#[tokio::test]
async fn explicit_caption_track_is_a_text_adaptation_set() {
    use gammity_segment::mp4check::check_fragment;
    let out = Running::start(serde_json::json!({
        "segment_s": 1,
        "window": 4,
        "subtitles": [{ "source": "cea608", "channel": 1, "language": "eng" }]
    }))
    .await;
    let ep = out.endpoint();
    out.send(&read_fixture("h264_aac_spts.ts"), 4).await;
    let subs = ep.subtitles().unwrap().clone();
    assert!(wait_until(Duration::from_secs(5), || subs.segments().len() >= 2).await);
    let DashReply::Manifest(mpd) = ep.serve(DashResource::Manifest, client("10.0.0.1", "a"), false)
    else {
        panic!("no manifest");
    };
    assert!(
        mpd.contains("contentType=\"text\" mimeType=\"application/mp4\""),
        "{mpd}"
    );
    assert!(mpd.contains("lang=\"en\""), "{mpd}");
    assert!(mpd.contains("<Label>English</Label>"), "{mpd}");
    assert!(mpd.contains("codecs=\"wvtt\""), "{mpd}");
    let key = mpd
        .split("Representation id=\"")
        .filter_map(|s| s.split('"').next())
        .find(|k| k.starts_with("sub0_"))
        .unwrap()
        .to_owned();
    let (_, r) = out
        .play
        .dash()
        .lookup(&format!("/dash/s1/{key}/init.mp4"))
        .unwrap();
    let DashReply::Init(init) = ep.serve(r, client("10.0.0.1", "a"), false) else {
        panic!("no init");
    };
    assert!(init.windows(4).any(|w| w == b"wvtt"));
    let seq = subs.segments()[0].sequence;
    let (_, r) = out
        .play
        .dash()
        .lookup(&format!("/dash/s1/{key}/{seq}.m4s"))
        .unwrap();
    let DashReply::Segment(frag) = ep.serve(r, client("10.0.0.1", "a"), false) else {
        panic!("no segment");
    };
    check_fragment(&frag).unwrap();
    assert!(
        frag.windows(4).any(|w| w == b"vtte"),
        "no cues: one empty sample"
    );
    out.stop().await;
}

#[tokio::test]
async fn scte35_cues_become_an_event_stream() {
    let out = Running::start(serde_json::json!({
        "segment_s": 2, "window": 8, "ad_markers": "event_stream", "split_at_cues": true
    }))
    .await;
    let ep = out.endpoint();
    out.send(&read_fixture("scte35_spts.ts"), 1).await;
    assert!(wait_until(Duration::from_secs(5), || ep.store().len() >= 5).await);
    let DashReply::Manifest(mpd) = ep.serve(DashResource::Manifest, client("10.0.0.1", "a"), false)
    else {
        panic!("no manifest");
    };
    assert!(
        mpd.contains(
            "<EventStream schemeIdUri=\"urn:scte:scte35:2014:xml+bin\" timescale=\"90000\""
        ),
        "{mpd}"
    );
    assert_eq!(mpd.matches("<Event presentationTime=").count(), 3, "{mpd}");
    assert!(mpd.contains("duration=\"360000\""), "{mpd}");
    assert!(
        mpd.find("<EventStream").unwrap() < mpd.find("<AdaptationSet").unwrap(),
        "EventStream comes first in the Period"
    );
    out.stop().await;

    // Without ad_markers the manifest is unchanged.
    let out = Running::start(serde_json::json!({ "segment_s": 2, "window": 8 })).await;
    let ep = out.endpoint();
    out.send(&read_fixture("scte35_spts.ts"), 1).await;
    assert!(wait_until(Duration::from_secs(5), || ep.store().len() >= 2).await);
    let DashReply::Manifest(mpd) = ep.serve(DashResource::Manifest, client("10.0.0.1", "a"), false)
    else {
        panic!("no manifest");
    };
    assert!(!mpd.contains("EventStream"), "{mpd}");
}

/// The output with a caption track, the fixture sent and some subtitle segments stored.
async fn running_with_captions(formats: serde_json::Value) -> (Running, Arc<SubtitleStore>) {
    let out = Running::start(serde_json::json!({
        "segment_s": 1,
        "window": 4,
        "subtitles": {
            "tracks": [{ "source": "cea608", "channel": 1, "language": "eng" }],
            "formats": formats
        }
    }))
    .await;
    out.send(&read_fixture("h264_aac_spts.ts"), 4).await;
    let subs = out.endpoint().subtitles().unwrap().clone();
    assert!(wait_until(Duration::from_secs(5), || subs.segments().len() >= 2).await);
    (out, subs)
}

fn manifest(ep: &DashEndpoint) -> String {
    let DashReply::Manifest(mpd) = ep.serve(DashResource::Manifest, client("10.0.0.1", "a"), false)
    else {
        panic!("no manifest");
    };
    mpd
}

/// The representation id in `mpd` that starts with `prefix`.
fn representation(mpd: &str, prefix: &str) -> Option<String> {
    mpd.split("Representation id=\"")
        .filter_map(|s| s.split('"').next())
        .find(|k| k.starts_with(prefix))
        .map(str::to_owned)
}

#[tokio::test]
async fn ttml_next_to_webvtt_gives_a_text_set_per_format() {
    let (out, subs) = running_with_captions(serde_json::json!(["webvtt", "ttml"])).await;
    let ep = out.endpoint();
    let mpd = manifest(&ep);
    assert_eq!(mpd.matches("contentType=\"text\"").count(), 2, "{mpd}");
    assert!(mpd.contains("codecs=\"wvtt\""), "{mpd}");
    assert!(mpd.contains("codecs=\"stpp.ttml.im1t\""), "{mpd}");
    assert_eq!(mpd.matches("<Label>English</Label>").count(), 2, "{mpd}");
    assert_eq!(mpd.matches("lang=\"en\"").count(), 2, "{mpd}");
    assert_eq!(
        mpd.matches("<Role schemeIdUri=\"urn:mpeg:dash:role:2011\" value=\"caption\"/>")
            .count(),
        2,
        "{mpd}"
    );
    // Own adaptation set ids and representation ids (URL namespaces) per format.
    let wvtt_key = representation(&mpd, "sub0_").unwrap();
    let stpp_key = representation(&mpd, "sub0t_").unwrap();
    assert_eq!(
        stpp_key.strip_prefix("sub0t_"),
        wvtt_key.strip_prefix("sub0_")
    );
    assert!(
        mpd.contains("AdaptationSet id=\"3\" contentType=\"text\""),
        "{mpd}"
    );
    assert!(
        mpd.contains("AdaptationSet id=\"4\" contentType=\"text\""),
        "{mpd}"
    );

    // The TTML representation: init with the `stpp` entry, media segments with a TTML
    // document that has no cues (the fixture carries no captions).
    let (_, r) = out
        .play
        .dash()
        .lookup(&format!("/dash/s1/{stpp_key}/init.mp4"))
        .unwrap();
    let DashReply::Init(init) = ep.serve(r, client("10.0.0.1", "a"), false) else {
        panic!("no init");
    };
    let info = check_init(&init).unwrap();
    assert_eq!(
        (info.handler.as_str(), info.sample_entry.as_str()),
        ("subt", "stpp")
    );
    let seq = subs.segments()[0].sequence;
    let (_, r) = out
        .play
        .dash()
        .lookup(&format!("/dash/s1/{stpp_key}/{seq}.m4s"))
        .unwrap();
    let DashReply::Segment(frag) = ep.serve(r, client("10.0.0.1", "a"), false) else {
        panic!("no segment");
    };
    let fi = check_fragment(&frag).unwrap();
    assert_eq!(fi.durations.len(), 1);
    let text = String::from_utf8_lossy(&frag);
    assert!(text.contains("<tt xml:lang=\"en\" "), "{text}");
    assert!(text.contains("<div/>"), "{text}");
    // WebVTT still works next to it.
    let (_, r) = out
        .play
        .dash()
        .lookup(&format!("/dash/s1/{wvtt_key}/init.mp4"))
        .unwrap();
    let DashReply::Init(init) = ep.serve(r, client("10.0.0.1", "a"), false) else {
        panic!("no init");
    };
    assert!(init.windows(4).any(|w| w == b"wvtt"));
    out.stop().await;
}

#[tokio::test]
async fn ttml_only_offers_no_webvtt() {
    let (out, subs) = running_with_captions(serde_json::json!(["ttml"])).await;
    let ep = out.endpoint();
    let mpd = manifest(&ep);
    assert_eq!(mpd.matches("contentType=\"text\"").count(), 1, "{mpd}");
    assert!(mpd.contains("codecs=\"stpp.ttml.im1t\""), "{mpd}");
    assert!(!mpd.contains("wvtt"), "{mpd}");
    let stpp_key = representation(&mpd, "sub0t_").unwrap();
    assert!(representation(&mpd, "sub0_").is_none(), "{mpd}");
    // The WebVTT URLs of the same track and period are not there.
    let wvtt_key = stpp_key.replacen("sub0t_", "sub0_", 1);
    let seq = subs.segments()[0].sequence;
    for path in [
        format!("/dash/s1/{wvtt_key}/init.mp4"),
        format!("/dash/s1/{wvtt_key}/{seq}.m4s"),
    ] {
        let (_, r) = out.play.dash().lookup(&path).unwrap();
        assert_eq!(
            ep.serve(r, client("10.0.0.1", "a"), false),
            DashReply::NotFound,
            "{path}"
        );
    }
    out.stop().await;
}

#[tokio::test]
async fn default_formats_offer_neither_ttml_nor_srt() {
    let out = Running::start(serde_json::json!({
        "segment_s": 1,
        "window": 4,
        "subtitles": [{ "source": "cea608", "channel": 1 }]
    }))
    .await;
    let ep = out.endpoint();
    out.send(&read_fixture("h264_aac_spts.ts"), 4).await;
    let subs = ep.subtitles().unwrap().clone();
    assert!(wait_until(Duration::from_secs(5), || subs.segments().len() >= 2).await);
    let mpd = manifest(&ep);
    assert!(mpd.contains("codecs=\"wvtt\""), "{mpd}");
    assert!(!mpd.contains("stpp"), "{mpd}");
    let key = representation(&mpd, "sub0_")
        .unwrap()
        .replacen("sub0_", "sub0t_", 1);
    let (_, r) = out
        .play
        .dash()
        .lookup(&format!("/dash/s1/{key}/init.mp4"))
        .unwrap();
    assert_eq!(
        ep.serve(r, client("10.0.0.1", "a"), false),
        DashReply::NotFound
    );
    let (_, r) = out.play.dash().lookup("/dash/s1/sub0.srt").unwrap();
    assert_eq!(r, DashResource::Srt("sub0".into()));
    assert_eq!(
        ep.serve(r, client("10.0.0.1", "a"), false),
        DashReply::NotFound
    );
    out.stop().await;
}

#[test]
fn srt_resources_parse() {
    assert_eq!(
        DashResource::parse("sub0.srt"),
        Some(DashResource::Srt("sub0".into()))
    );
    for bad in [
        "sub.srt",
        "video.srt",
        "sub123.srt",
        "x/sub0.srt",
        ".srt",
        "sub0.srt/x",
    ] {
        assert_eq!(DashResource::parse(bad), None, "{bad}");
    }
}

#[tokio::test]
async fn srt_download_serves_the_cue_history() {
    use gammity_segment::subtitles::{SubtitleSegment, WindowCue};
    use gammity_ts::subtitle::{Colour, Line, Screen, Span};
    let (out, subs) = running_with_captions(serde_json::json!(["srt"])).await;
    let ep = out.endpoint();
    // Only SRT is offered: no text adaptation sets.
    assert!(!manifest(&ep).contains("contentType=\"text\""));
    // Add a segment with a cue behind the ones the output made (its sequence number is far
    // ahead, so the output's own later segments are not added after it).
    let last = subs.segments().last().cloned().unwrap();
    subs.push(SubtitleSegment {
        sequence: u64::MAX / 2,
        duration_90k: 90_000,
        local_start: last.local_start + last.duration_90k,
        discontinuity: false,
        discontinuities: 0,
        cues: vec![vec![WindowCue {
            start: 45_000,
            end: 90_000,
            screen: Screen {
                lines: vec![Line {
                    row: 22,
                    spans: vec![Span {
                        text: "Hello".into(),
                        colour: Colour::Yellow,
                        italic: false,
                    }],
                }],
                rows: 24,
            },
        }]],
    });
    let (_, r) = out.play.dash().lookup("/dash/s1/sub0.srt").unwrap();
    let DashReply::Srt(text) = ep.serve(r, client("10.0.0.1", "a"), false) else {
        panic!("no srt");
    };
    // One cue, half a second long, ending where the history ends.
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[0], "1", "{text}");
    assert_eq!(lines[2], "<font color=\"yellow\">Hello</font>", "{text}");
    let (from, to) = lines[1].split_once(" --> ").unwrap();
    let ms = |t: &str| {
        let (hms, ms) = t.split_once(',').unwrap();
        let p: Vec<u64> = hms.split(':').map(|x| x.parse().unwrap()).collect();
        (p[0] * 3600 + p[1] * 60 + p[2]) * 1000 + ms.parse::<u64>().unwrap()
    };
    assert_eq!(ms(to) - ms(from), 500);
    assert_eq!(text.matches(" --> ").count(), 1, "{text}");
    out.stop().await;
}

fn availability_start(mpd: &str) -> String {
    mpd.split("availabilityStartTime=\"")
        .nth(1)
        .and_then(|s| s.split('"').next())
        .unwrap()
        .to_owned()
}

#[tokio::test]
async fn on_demand_holds_nothing_until_the_first_request_then_frees_after_idle_s() {
    let out = Running::start(
        serde_json::json!({ "segment_s": 1, "window": 3, "on_demand": true, "idle_s": 1 }),
    )
    .await;
    let ep = out.endpoint();
    assert!(ep.on_demand());
    assert_eq!(*out.status.borrow(), OutputStatus::Idle);
    let data = read_fixture("h264_aac_spts.ts");
    out.send(&data, 4).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(ep.store().is_empty());
    assert!(!ep.is_ready());

    // The first request starts the segmenter and waits for the first segments.
    let feed = async {
        for _ in 0..6 {
            out.send(&data, 1).await;
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    };
    let ((), (), ()) = tokio::join!(
        ep.demand(&DashResource::Manifest),
        ep.demand(&DashResource::Manifest),
        feed
    );
    assert_eq!(*out.status.borrow(), OutputStatus::Running);
    let DashReply::Manifest(first) =
        ep.serve(DashResource::Manifest, client("10.0.0.1", "a"), false)
    else {
        panic!("no manifest after waiting");
    };
    let last_before = ep.store().latest().unwrap().sequence;

    // Nobody asks any more: the segments are freed.
    assert!(wait_until(Duration::from_secs(6), || ep.store().is_empty()).await);
    assert_eq!(ep.store().memory(), 0);
    assert!(!ep.is_ready());
    assert!(
        wait_until(Duration::from_secs(2), || *out.status.borrow()
            == OutputStatus::Idle)
        .await
    );

    // A later request starts it again: the sequence keeps increasing, the availability
    // start time stays and a new period begins.
    let feed = async {
        for _ in 0..6 {
            out.send(&data, 1).await;
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    };
    let ((), ()) = tokio::join!(ep.demand(&DashResource::Manifest), feed);
    let DashReply::Manifest(second) =
        ep.serve(DashResource::Manifest, client("10.0.0.1", "a"), false)
    else {
        panic!("no manifest after the restart");
    };
    let store = ep.store();
    assert!(store.segments().iter().all(|s| s.sequence > last_before));
    assert_eq!(availability_start(&first), availability_start(&second));
    assert!(
        store.latest().unwrap().period.ordinal >= 1,
        "period numbering continues"
    );
    out.stop().await;
}
