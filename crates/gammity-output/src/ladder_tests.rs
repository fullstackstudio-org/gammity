//! ABR ladders (AD-36, task 13.9): the outputs of several renditions of one transcoder,
//! cut on one grid and numbered by one `SegmentSync`, behind one multivariant playlist or
//! one manifest of the output that lists them as `variants`.

#![allow(clippy::needless_pass_by_value)]

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gammity_config::model::{DashOutput, HlsOutput};
use gammity_core::mock::wait_until;
use gammity_core::stats::OutputStats;
use gammity_core::{
    OutputCtx, OutputError, OutputFactory, OutputId, OutputStatus, StreamBusTx, StreamId, TsChunk,
};
use gammity_segment::KeyDeriver;
use gammity_segment::testing::{Synth, chunks, looped};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::{
    DashClient, DashFactory, DashReply, DashResource, HlsClient, HlsFactory, HlsReply, HlsResource,
    PlayRegistry,
};

const SECRET: [u8; 32] = [7; 32];

/// One running output of a ladder member.
struct Member {
    bus: StreamBusTx,
    cancel: CancellationToken,
    task: JoinHandle<Result<(), OutputError>>,
}

impl Member {
    fn start(play: &PlayRegistry, stream: &str, factory: &dyn OutputFactory) -> Self {
        let bus = StreamBusTx::new(1 << 16);
        let cancel = CancellationToken::new();
        let (status, _) = watch::channel(OutputStatus::Idle);
        let ctx = OutputCtx {
            stream_id: StreamId::new(stream),
            output_id: OutputId::new("o"),
            bus: bus.subscribe(),
            status,
            cancel: cancel.clone(),
            stats: Arc::new(OutputStats::default()),
            gate: gammity_core::gate::SendGate::open(),
        };
        let task = tokio::spawn(factory.create().unwrap().run(ctx));
        let _ = play;
        Self { bus, cancel, task }
    }

    fn hls(play: &PlayRegistry, stream: &str, cfg: serde_json::Value) -> Self {
        let mut v = serde_json::json!({ "id": "o", "segment_s": 1, "window": 4 });
        for (k, val) in cfg.as_object().into_iter().flatten() {
            v[k] = val.clone();
        }
        let cfg: HlsOutput = serde_json::from_value(v).unwrap();
        let factory = HlsFactory::new(stream, &cfg, play.clone())
            .unwrap()
            .with_ladder(Some(play.segment_sync(
                "t1",
                cfg.segment_s,
                cfg.split_at_cues,
            )));
        Self::start(play, stream, &factory)
    }

    fn dash(play: &PlayRegistry, stream: &str, cfg: serde_json::Value) -> Self {
        let mut v = serde_json::json!({ "id": "o", "segment_s": 2, "window": 4 });
        for (k, val) in cfg.as_object().into_iter().flatten() {
            v[k] = val.clone();
        }
        let cfg: DashOutput = serde_json::from_value(v).unwrap();
        let factory = DashFactory::new(stream, &cfg, play.clone())
            .unwrap()
            .with_ladder(Some(play.segment_sync(
                "t1",
                cfg.segment_s,
                cfg.split_at_cues,
            )));
        Self::start(play, stream, &factory)
    }

    /// Sends `data` in bus-sized chunks, giving the output task time to keep up.
    async fn send(&self, data: &[u8]) {
        for (i, c) in chunks(data).into_iter().enumerate() {
            self.bus.send(TsChunk::new_unchecked(c, Instant::now()));
            if i % 32 == 31 {
                tokio::task::yield_now().await;
            }
        }
        tokio::task::yield_now().await;
    }

    async fn stop(self) {
        self.cancel.cancel();
        self.task.await.unwrap().unwrap();
    }
}

fn play() -> PlayRegistry {
    let play = PlayRegistry::default();
    play.hls_keys()
        .set_deriver(Arc::new(KeyDeriver::from_secret(SECRET)));
    play
}

fn client() -> HlsClient {
    HlsClient {
        remote: Some("10.0.0.9:5000".parse().unwrap()),
        user_agent: Some("player".to_owned()),
        token: Some("tok".to_owned()),
        raw_query: Some("token=tok".to_owned()),
        ..HlsClient::default()
    }
}

fn hls_get(play: &PlayRegistry, path: &str) -> HlsReply {
    let (ep, resource) = play
        .hls()
        .lookup(path)
        .unwrap_or_else(|| panic!("no route for {path}"));
    ep.serve(resource, client(), false)
}

fn playlist(play: &PlayRegistry, path: &str) -> String {
    match hls_get(play, path) {
        HlsReply::Playlist(text) => text,
        other => panic!("{path}: {other:?}"),
    }
}

/// `(sequence, EXTINF)` of the segments of a media playlist.
fn listed(text: &str) -> Vec<(u64, String)> {
    let first: u64 = text
        .lines()
        .find_map(|l| l.strip_prefix("#EXT-X-MEDIA-SEQUENCE:"))
        .unwrap()
        .parse()
        .unwrap();
    text.lines()
        .filter(|l| l.starts_with("#EXTINF:"))
        .enumerate()
        .map(|(i, l)| (first + i as u64, l.to_owned()))
        .collect()
}

/// A synthetic rendition: keyframes every second on the shared timeline, `packets` TS
/// packets per picture (the bit rate).
fn rendition(packets: usize) -> Synth {
    let mut s = Synth::video(25, 25);
    s.video_packets = packets;
    s
}

#[tokio::test]
async fn ts_ladder_lists_aligned_variants_behind_one_playlist_and_session() {
    let play = play();
    let hd = Member::hls(&play, "hd", serde_json::json!({ "variants": ["sd", "ld"] }));
    let sd = Member::hls(&play, "sd", serde_json::json!({}));
    let ld = Member::hls(&play, "ld", serde_json::json!({}));
    let (mut a, mut b, mut c) = (rendition(12), rendition(6), rendition(3));
    // `sd` joins 1.4 s later (mid-segment) than the others.
    let _ = b.frames(35);
    hd.send(&a.frames(35)).await;
    ld.send(&c.frames(35)).await;
    for _ in 0..8 {
        hd.send(&a.frames(25)).await;
        sd.send(&b.frames(25)).await;
        ld.send(&c.frames(25)).await;
    }
    assert!(
        wait_until(Duration::from_secs(5), || {
            ["/hls/hd", "/hls/sd", "/hls/ld"]
                .iter()
                .all(|b| play.hls().endpoint(b).is_some_and(|e| e.store().len() >= 4))
        })
        .await
    );

    // The multivariant playlist: high to low, measured, the variants below `v/`.
    let master = playlist(&play, "/hls/hd/index.m3u8");
    let uris: Vec<&str> = master.lines().filter(|l| !l.starts_with('#')).collect();
    assert_eq!(
        uris,
        [
            "media.m3u8?token=tok",
            "v/sd/media.m3u8?token=tok",
            "v/ld/media.m3u8?token=tok"
        ],
        "{master}"
    );
    let bandwidth = |line: &str| -> u64 {
        line.split("BANDWIDTH=")
            .nth(1)
            .unwrap()
            .split(',')
            .next()
            .unwrap()
            .parse()
            .unwrap()
    };
    let infs: Vec<&str> = master
        .lines()
        .filter(|l| l.starts_with("#EXT-X-STREAM-INF"))
        .collect();
    assert!(bandwidth(infs[0]) > bandwidth(infs[1]) && bandwidth(infs[1]) > bandwidth(infs[2]));
    assert!(infs.iter().all(|l| l.contains("AVERAGE-BANDWIDTH=")));

    // Equal sequence numbers and durations in every media playlist.
    let own = listed(&playlist(&play, "/hls/hd/media.m3u8"));
    for path in ["/hls/hd/v/sd/media.m3u8", "/hls/hd/v/ld/media.m3u8"] {
        let theirs = listed(&playlist(&play, path));
        let common: Vec<_> = theirs
            .iter()
            .filter(|x| own.iter().any(|o| o.0 == x.0))
            .collect();
        assert!(common.len() >= 3, "{path}: {theirs:?} vs {own:?}");
        for (seq, inf) in common {
            assert_eq!(
                own.iter().find(|o| o.0 == *seq).unwrap().1,
                *inf,
                "{path} {seq}"
            );
        }
    }
    // The same segment starts at the same PTS in every rendition.
    let store = |b: &str| play.hls().endpoint(b).unwrap().store().clone();
    let (s_hd, s_sd) = (store("/hls/hd"), store("/hls/sd"));
    for seg in s_sd.segments().iter().skip(1) {
        let other = s_hd.get(seg.sequence).unwrap();
        assert_eq!(other.segment.start_pts, seg.segment.start_pts);
        assert_eq!(
            other.program_time, seg.program_time,
            "same date in every rendition"
        );
    }

    // A variant's segment through the ladder: the ladder output's session counts it, the
    // variant's own output opens none.
    let seq = s_sd.latest().unwrap().sequence;
    let HlsReply::Segment { len, .. } = hls_get(&play, &format!("/hls/hd/v/sd/{seq}.ts")) else {
        panic!("no segment");
    };
    let sessions = play.sessions().snapshots();
    assert_eq!(sessions.len(), 1, "{sessions:?}");
    assert_eq!(sessions[0].stream.as_str(), "hd");
    assert!(sessions[0].bytes_sent >= len as u64);
    assert_eq!(play.hls().endpoint("/hls/sd").unwrap().client_count(), 0);
    // Only an output with variants has `v/` paths, and only for the listed ones.
    assert!(play.hls().lookup("/hls/sd/v/hd/media.m3u8").is_none());
    assert_eq!(
        hls_get(&play, "/hls/hd/v/zz/media.m3u8"),
        HlsReply::NotFound
    );

    // A variant that stops is left out, and comes back.
    ld.stop().await;
    assert!(
        wait_until(Duration::from_secs(5), || {
            !playlist(&play, "/hls/hd/index.m3u8").contains("v/ld/")
        })
        .await
    );
    assert_eq!(
        hls_get(&play, "/hls/hd/v/ld/media.m3u8"),
        HlsReply::NotFound
    );
    let ld = Member::hls(&play, "ld", serde_json::json!({}));
    for _ in 0..4 {
        ld.send(&c.frames(25)).await;
        hd.send(&a.frames(25)).await;
        sd.send(&b.frames(25)).await;
    }
    assert!(
        wait_until(Duration::from_secs(5), || {
            playlist(&play, "/hls/hd/index.m3u8").contains("v/ld/media.m3u8")
        })
        .await
    );
    // It took up the shared numbering again.
    let back = listed(&playlist(&play, "/hls/hd/v/ld/media.m3u8"));
    let own = listed(&playlist(&play, "/hls/hd/media.m3u8"));
    let last = back.last().unwrap();
    assert!(own.iter().any(|o| o == last), "{back:?} vs {own:?}");
    for m in [hd, sd, ld] {
        m.stop().await;
    }
}

#[tokio::test]
async fn ll_ts_ladder_reports_the_other_renditions_and_encryption_works_per_variant() {
    let play = play();
    let ll = serde_json::json!({ "low_latency": { "part_ms": 500 } });
    let mut hd_cfg = ll.clone();
    hd_cfg["variants"] = serde_json::json!(["sd"]);
    let hd = Member::hls(&play, "hd", hd_cfg);
    let sd = Member::hls(&play, "sd", ll);
    let (mut a, mut b) = (rendition(8), rendition(4));
    for _ in 0..6 {
        hd.send(&a.frames(25)).await;
        sd.send(&b.frames(25)).await;
    }
    assert!(
        wait_until(Duration::from_secs(5), || {
            ["/hls/hd", "/hls/sd"]
                .iter()
                .all(|p| play.hls().endpoint(p).is_some_and(|e| e.store().len() >= 3))
        })
        .await
    );
    let own = playlist(&play, "/hls/hd/media.m3u8");
    assert!(own.contains("#EXT-X-PART:"), "{own}");
    assert!(
        own.contains("#EXT-X-RENDITION-REPORT:URI=\"v/sd/media.m3u8?token=tok\",LAST-MSN="),
        "{own}"
    );
    let theirs = playlist(&play, "/hls/hd/v/sd/media.m3u8");
    assert!(
        theirs.contains("#EXT-X-RENDITION-REPORT:URI=\"../../media.m3u8?token=tok\""),
        "{theirs}"
    );
    // Parts of a variant through the ladder.
    let edge = play
        .hls()
        .endpoint("/hls/sd")
        .unwrap()
        .store()
        .latest()
        .unwrap()
        .sequence;
    assert!(matches!(
        hls_get(&play, &format!("/hls/hd/v/sd/{edge}.0.ts")),
        HlsReply::Segment { .. }
    ));
    hd.stop().await;
    sd.stop().await;

    // Encryption: each variant's key below its own path, after the ladder's access.
    let play = self::play();
    let enc = serde_json::json!({ "encryption": { "method": "aes-128" } });
    let mut hd_cfg = enc.clone();
    hd_cfg["variants"] = serde_json::json!(["sd"]);
    let hd = Member::hls(&play, "hd", hd_cfg);
    let sd = Member::hls(&play, "sd", enc);
    for _ in 0..5 {
        hd.send(&a.frames(25)).await;
        sd.send(&b.frames(25)).await;
    }
    assert!(
        wait_until(Duration::from_secs(5), || {
            play.hls()
                .endpoint("/hls/sd")
                .is_some_and(|e| e.store().len() >= 3)
                && play
                    .hls()
                    .endpoint("/hls/hd")
                    .is_some_and(|e| e.store().len() >= 3)
        })
        .await
    );
    let media = playlist(&play, "/hls/hd/v/sd/media.m3u8");
    let key_uri = media
        .lines()
        .find_map(|l| l.split("URI=\"").nth(1))
        .unwrap()
        .split('?')
        .next()
        .unwrap()
        .to_owned();
    // A segment request opens the session first; the key then counts towards it.
    let seq = listed(&media)[0].0;
    assert!(matches!(
        hls_get(&play, &format!("/hls/hd/v/sd/{seq}.ts")),
        HlsReply::Segment { .. }
    ));
    match hls_get(&play, &format!("/hls/hd/v/sd/{key_uri}")) {
        HlsReply::Key(key) => assert_eq!(key.as_bytes().len(), 16),
        other => panic!("{key_uri}: {other:?}"),
    }
    hd.stop().await;
    sd.stop().await;
}

fn fixture() -> Vec<u8> {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/h264_aac_spts.ts");
    std::fs::read(path).unwrap()
}

#[tokio::test]
async fn fmp4_ladder_shares_the_audio_group_and_the_timeline() {
    let play = play();
    let fmp4 = serde_json::json!({ "container": "fmp4", "segment_s": 2 });
    let mut hd_cfg = fmp4.clone();
    hd_cfg["variants"] = serde_json::json!(["sd"]);
    let hd = Member::hls(&play, "hd", hd_cfg);
    let sd = Member::hls(&play, "sd", fmp4);
    let data = looped(&fixture(), 10, 180_000, 500 * 180_000);
    let half = data.len() / 10 * 2 / 188 * 188;
    hd.send(&data[..half]).await;
    hd.send(&data[half..]).await;
    sd.send(&data[half..]).await; // joins two seconds later
    assert!(
        wait_until(Duration::from_secs(5), || {
            ["/hls/hd", "/hls/sd"].iter().all(|p| {
                play.hls()
                    .endpoint(p)
                    .and_then(|e| e.cmaf_store().map(|s| s.len() >= 6))
                    .unwrap_or(false)
            })
        })
        .await
    );
    let master = playlist(&play, "/hls/hd/index.m3u8");
    assert_eq!(
        master,
        "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-INDEPENDENT-SEGMENTS\n\
         #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aud\",NAME=\"audio0\",DEFAULT=YES,AUTOSELECT=YES,\
         CHANNELS=\"1\",URI=\"audio0.m3u8?token=tok\"\n\
         #EXT-X-STREAM-INF:BANDWIDTH=103257,AVERAGE-BANDWIDTH=103185,\
         CODECS=\"avc1.42c00b,mp4a.40.2\",RESOLUTION=160x90,FRAME-RATE=25.000,AUDIO=\"aud\"\n\
         video.m3u8?token=tok\n\
         #EXT-X-STREAM-INF:BANDWIDTH=103257,AVERAGE-BANDWIDTH=103185,\
         CODECS=\"avc1.42c00b,mp4a.40.2\",RESOLUTION=160x90,FRAME-RATE=25.000,AUDIO=\"aud\"\n\
         v/sd/video.m3u8?token=tok\n",
        "golden"
    );
    assert!(
        master.contains("#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aud\""),
        "{master}"
    );
    assert!(
        !master.contains("v/sd/audio"),
        "the audio of the first member only"
    );
    let infs: Vec<&str> = master
        .lines()
        .filter(|l| l.starts_with("#EXT-X-STREAM-INF"))
        .collect();
    assert_eq!(infs.len(), 2, "{master}");
    for l in &infs {
        assert!(
            l.contains("CODECS=\"avc1.") && l.contains(",mp4a.40.2\""),
            "{l}"
        );
        assert!(
            l.contains("RESOLUTION=") && l.contains("FRAME-RATE=25.000"),
            "{l}"
        );
        assert!(l.contains("AUDIO=\"aud\""), "{l}");
    }
    assert!(master.contains("\nv/sd/video.m3u8?token=tok\n"), "{master}");
    // Same numbers and decode times for the same segments.
    let store = |p: &str| {
        play.hls()
            .endpoint(p)
            .unwrap()
            .cmaf_store()
            .unwrap()
            .clone()
    };
    let (h, s) = (store("/hls/hd"), store("/hls/sd"));
    let mut compared = 0;
    for seg in s.segments() {
        if let Some(other) = h.get(seg.sequence) {
            assert_eq!(other.start_90k, seg.start_90k, "{}", seg.sequence);
            assert_eq!(other.availability_start, seg.availability_start);
            compared += 1;
        }
    }
    assert!(compared >= 2);
    let video = playlist(&play, "/hls/hd/v/sd/video.m3u8");
    let init = video
        .lines()
        .find_map(|l| l.strip_prefix("#EXT-X-MAP:URI=\""))
        .unwrap()
        .split('?')
        .next()
        .unwrap()
        .to_owned();
    assert!(matches!(
        hls_get(&play, &format!("/hls/hd/v/sd/{init}")),
        HlsReply::Mp4(_)
    ));
    hd.stop().await;
    sd.stop().await;
}

/// The manifest with its wall-clock times as `DATE` and the sequence numbers (period ids,
/// track keys, start numbers) as `S+n`, `S` being the id of the first period.
fn normalize(text: &str) -> String {
    let base: u64 = text
        .split("<Period id=\"p")
        .nth(1)
        .and_then(|r| r.split('"').next())
        .and_then(|n| n.parse().ok())
        .unwrap_or(0);
    let mut out = String::new();
    let mut rest = text;
    // Dates: `="2026-...Z"`.
    while let Some(at) = rest.find("=\"20") {
        let end = rest[at + 2..].find('"').map_or(rest.len(), |e| at + 2 + e);
        if rest[at + 2..end].ends_with('Z') {
            out.push_str(&rest[..at + 2]);
            out.push_str("DATE");
            rest = &rest[end..];
        } else {
            out.push_str(&rest[..at + 2]);
            rest = &rest[at + 2..];
        }
    }
    out.push_str(rest);
    let mut numbered = String::new();
    let mut digits = String::new();
    for ch in out.chars().chain(std::iter::once('\0')) {
        if ch.is_ascii_digit() {
            digits.push(ch);
            continue;
        }
        if !digits.is_empty() {
            match digits.parse::<u64>() {
                Ok(n) if base > 0 && (base..base + 1000).contains(&n) => {
                    numbered.push_str(&format!("S+{}", n - base));
                }
                _ => numbered.push_str(&digits),
            }
            digits.clear();
        }
        if ch != '\0' {
            numbered.push(ch);
        }
    }
    numbered
}

/// The manifest of a three-rendition ladder (one member joined two seconds later).
const MPD_GOLDEN: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<MPD xmlns="urn:mpeg:dash:schema:mpd:2011" profiles="urn:mpeg:dash:profile:isoff-live:2011" type="dynamic" availabilityStartTime="DATE" publishTime="DATE" minimumUpdatePeriod="PT2S" minBufferTime="PT2S" timeShiftBufferDepth="PT8S" suggestedPresentationDelay="PT6S">
  <Period id="pS+0" start="PT10S">
    <AdaptationSet id="1" contentType="video" mimeType="video/mp4" segmentAlignment="true">
      <Representation id="video_S+0" codecs="avc1.42c00b" bandwidth="66148" width="160" height="90" sar="1:1" frameRate="25">
        <SegmentTemplate timescale="90000" presentationTimeOffset="900000" startNumber="S+5" initialization="video_S+0/init.mp4" media="video_S+0/$Number$.m4s">
          <SegmentTimeline>
            <S t="1800000" d="180000" r="3"/>
          </SegmentTimeline>
        </SegmentTemplate>
      </Representation>
      <Representation id="sd.video_S+1" codecs="avc1.42c00b" bandwidth="66148" width="160" height="90" sar="1:1" frameRate="25">
        <SegmentTemplate timescale="90000" presentationTimeOffset="900000" startNumber="S+5" initialization="v/sd/video_S+1/init.mp4" media="v/sd/video_S+1/$Number$.m4s">
          <SegmentTimeline>
            <S t="1800000" d="180000" r="3"/>
          </SegmentTimeline>
        </SegmentTemplate>
      </Representation>
      <Representation id="ld.video_S+0" codecs="avc1.42c00b" bandwidth="66148" width="160" height="90" sar="1:1" frameRate="25">
        <SegmentTemplate timescale="90000" presentationTimeOffset="900000" startNumber="S+5" initialization="v/ld/video_S+0/init.mp4" media="v/ld/video_S+0/$Number$.m4s">
          <SegmentTimeline>
            <S t="1800000" d="180000" r="3"/>
          </SegmentTimeline>
        </SegmentTemplate>
      </Representation>
    </AdaptationSet>
    <AdaptationSet id="2" contentType="audio" mimeType="audio/mp4" segmentAlignment="true">
      <Representation id="audio0_S+0" codecs="mp4a.40.2" bandwidth="37109" audioSamplingRate="48000">
        <AudioChannelConfiguration schemeIdUri="urn:mpeg:dash:23003:3:audio_channel_configuration:2011" value="1"/>
        <SegmentTemplate timescale="48000" presentationTimeOffset="480000" startNumber="S+5" initialization="$RepresentationID$/init.mp4" media="$RepresentationID$/$Number$.m4s">
          <SegmentTimeline>
            <S t="960256" d="96256" r="1"/>
            <S t="1152768" d="95232"/>
            <S t="1248000" d="96256"/>
          </SegmentTimeline>
        </SegmentTemplate>
      </Representation>
    </AdaptationSet>
  </Period>
  <UTCTiming schemeIdUri="urn:mpeg:dash:utc:direct:2014" value="DATE"/>
</MPD>
"#;

fn dash_get(play: &PlayRegistry, path: &str) -> DashReply {
    let (ep, resource) = play
        .dash()
        .lookup(path)
        .unwrap_or_else(|| panic!("no route for {path}"));
    ep.serve(resource, DashClient::default(), false)
}

#[tokio::test]
async fn dash_ladder_has_one_aligned_video_adaptation_set() {
    let play = play();
    let hd = Member::dash(&play, "hd", serde_json::json!({ "variants": ["sd", "ld"] }));
    let sd = Member::dash(&play, "sd", serde_json::json!({}));
    let ld = Member::dash(&play, "ld", serde_json::json!({}));
    let data = looped(&fixture(), 10, 180_000, 900 * 180_000);
    let skip = data.len() / 10 / 188 * 188;
    hd.send(&data).await;
    sd.send(&data[skip..]).await;
    ld.send(&data).await;
    assert!(
        wait_until(Duration::from_secs(5), || {
            ["/dash/hd", "/dash/sd", "/dash/ld"].iter().all(|p| {
                play.dash()
                    .endpoint(p)
                    .is_some_and(|e| e.store().len() >= 6)
            })
        })
        .await
    );
    let DashReply::Manifest(mpd) = dash_get(&play, "/dash/hd/manifest.mpd") else {
        panic!("no manifest");
    };
    assert_eq!(normalize(&mpd), MPD_GOLDEN, "{mpd}");
    assert_eq!(mpd.matches("contentType=\"video\"").count(), 1, "{mpd}");
    let video = mpd
        .split("<AdaptationSet")
        .find(|a| a.contains("contentType=\"video\""))
        .unwrap();
    assert!(video.contains("segmentAlignment=\"true\""));
    assert_eq!(video.matches("<Representation ").count(), 3, "{mpd}");
    assert!(video.contains("media=\"v/sd/video_"), "{video}");
    assert!(video.contains("id=\"ld.video_"), "{video}");
    // The members' timelines are the owner's.
    let timelines: Vec<&str> = video
        .split("<Representation ")
        .skip(1)
        .map(|r| r.split("<SegmentTimeline>").nth(1).unwrap())
        .collect();
    let last = |t: &str| {
        t.lines()
            .rev()
            .find(|l| l.contains("<S "))
            .unwrap()
            .trim()
            .to_owned()
    };
    assert_eq!(last(timelines[0]), last(timelines[1]));
    assert_eq!(last(timelines[0]), last(timelines[2]));
    // A member's files through the ladder.
    let seg = play
        .dash()
        .endpoint("/dash/sd")
        .unwrap()
        .store()
        .latest()
        .unwrap();
    let key = &seg.period.tracks[0].key;
    assert!(matches!(
        dash_get(&play, &format!("/dash/hd/v/sd/{key}/init.mp4")),
        DashReply::Init(_)
    ));
    assert!(matches!(
        dash_get(&play, &format!("/dash/hd/v/sd/{key}/{}.m4s", seg.sequence)),
        DashReply::Segment(_)
    ));
    assert!(play.dash().lookup("/dash/hd/v/sd/manifest.mpd").is_none());
    assert_eq!(
        DashResource::parse_variant("sd/video_1/init.mp4"),
        Some(DashResource::Variant(
            "sd".into(),
            Box::new(DashResource::Init("video_1".into()))
        ))
    );
    for m in [hd, sd, ld] {
        m.stop().await;
    }
}

#[test]
fn variant_resources_parse() {
    assert_eq!(
        HlsResource::parse_variant("sd/media.m3u8"),
        Some(HlsResource::Variant(
            "sd".into(),
            Box::new(HlsResource::TsMedia)
        ))
    );
    assert_eq!(
        HlsResource::parse_variant("sd/key/7.key"),
        Some(HlsResource::Variant(
            "sd".into(),
            Box::new(HlsResource::Key(7))
        ))
    );
    // A rendition address of a stream transcoded inline (AD-75).
    assert_eq!(
        HlsResource::parse_variant("npo1~sd/media.m3u8"),
        Some(HlsResource::Variant(
            "npo1~sd".into(),
            Box::new(HlsResource::TsMedia)
        ))
    );
    assert_eq!(
        DashResource::parse_variant("npo1~sd/video_1/init.mp4"),
        Some(DashResource::Variant(
            "npo1~sd".into(),
            Box::new(DashResource::Init("video_1".into()))
        ))
    );
    for bad in [
        "",
        "sd",
        "sd/",
        "s d/media.m3u8",
        "sd/a/b/c.m4s",
        "sd/x.m3u8",
        "~sd/media.m3u8",
        "npo1~/media.m3u8",
        "a~b~c/media.m3u8",
    ] {
        assert_eq!(HlsResource::parse_variant(bad), None, "{bad}");
    }
}

#[tokio::test]
async fn splits_at_cues_are_kept_and_numbered_alike_in_grid_mode() {
    let play = play();
    let cfg = serde_json::json!({
        "segment_s": 6, "window": 8, "ad_markers": "both", "split_at_cues": true
    });
    let mut hd_cfg = cfg.clone();
    hd_cfg["variants"] = serde_json::json!(["sd"]);
    let hd = Member::hls(&play, "hd", hd_cfg);
    let sd = Member::hls(&play, "sd", cfg);
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/scte35_spts.ts");
    let data = std::fs::read(path).unwrap();
    hd.send(&data).await;
    sd.send(&data).await;
    let store = |p: &str| play.hls().endpoint(p).map(|e| e.store().clone());
    assert!(
        wait_until(Duration::from_secs(5), || {
            store("/hls/hd").is_some_and(|s| s.len() >= 4)
                && store("/hls/sd").is_some_and(|s| s.len() >= 4)
        })
        .await
    );
    let (h, s) = (store("/hls/hd").unwrap(), store("/hls/sd").unwrap());
    let segs = h.segments();
    // A split inside a grid cell: segments shorter than the cell, and no media left out
    // (every segment ends where the next one starts).
    assert!(
        segs.iter()
            .any(|x| x.segment.duration_90k < 540_000 - 3_600),
        "no split"
    );
    for w in segs.windows(2) {
        let end = w[0].segment.start_pts.unwrap() + w[0].segment.duration_90k;
        assert_eq!(
            Some(end),
            w[1].segment.start_pts,
            "hole after {}",
            w[0].sequence
        );
        assert_eq!(w[0].sequence + 1, w[1].sequence);
    }
    // The other member has the same segments under the same numbers.
    let own = listed(&playlist(&play, "/hls/hd/media.m3u8"));
    let theirs = listed(&playlist(&play, "/hls/hd/v/sd/media.m3u8"));
    assert_eq!(own, theirs);
    for x in s.segments() {
        assert_eq!(
            h.get(x.sequence).unwrap().segment.start_pts,
            x.segment.start_pts
        );
    }
    hd.stop().await;
    sd.stop().await;
}

/// A rendition stream that fails over on its own (the fallback of an inline transcoder,
/// AD-75a, or a rendition backup) keeps its timestamps continuous (`processing.timestamps:
/// continuous`): its outputs see no discontinuity, but the keyframes of the new input sit
/// somewhere else in the grid cells than those of the other members. Each member still has
/// one segment per cell, so it keeps its own segments and takes the numbers of the cells;
/// it must not push the shared numbering forward for the others (which made every member
/// clear its store at every segment, so no playlist had two segments to list).
#[tokio::test]
async fn a_member_whose_keyframes_moved_in_the_cell_keeps_its_segments_and_the_numbers() {
    let play = play();
    let hd = Member::hls(&play, "hd", serde_json::json!({ "variants": ["sd"] }));
    let sd = Member::hls(&play, "sd", serde_json::json!({}));
    let (mut a, mut b) = (rendition(8), rendition(4));
    let settle = || tokio::time::sleep(Duration::from_millis(20));
    for _ in 0..3 {
        hd.send(&a.frames(25)).await;
        settle().await;
        sd.send(&b.frames(25)).await;
        settle().await;
    }
    // `sd` switches over: the timeline runs on, the keyframes now come 240 ms after the
    // grid lines (six frames), as the fallback of the inline test on the VM did.
    b.frame += 19;
    let store = |p: &str| play.hls().endpoint(p).unwrap().store().clone();
    let mut fewest = usize::MAX;
    for second in 0..10 {
        // Who reports a cell first alternates, as it does between two output tasks.
        if second % 2 == 0 {
            hd.send(&a.frames(25)).await;
            settle().await;
            sd.send(&b.frames(25)).await;
        } else {
            sd.send(&b.frames(25)).await;
            settle().await;
            hd.send(&a.frames(25)).await;
        }
        settle().await;
        if second >= 2 {
            fewest = fewest
                .min(store("/hls/hd").len())
                .min(store("/hls/sd").len());
        }
    }
    assert!(
        fewest >= 2,
        "a store was cleared while the other member is unaligned: hd {:?}, sd {:?}",
        hls_get(&play, "/hls/hd/media.m3u8"),
        hls_get(&play, "/hls/sd/media.m3u8")
    );
    // The ladder plays both, and the member that did not switch never broke.
    let master = playlist(&play, "/hls/hd/index.m3u8");
    assert!(master.contains("v/sd/media.m3u8"), "{master}");
    let own = playlist(&play, "/hls/hd/media.m3u8");
    assert!(!own.lines().any(|l| l == "#EXT-X-DISCONTINUITY"), "{own}");
    // Equal cells under equal numbers.
    let (h, s) = (store("/hls/hd"), store("/hls/sd"));
    let cell = |pts: Option<u64>| pts.unwrap() / 90_000;
    for x in s.segments() {
        if let Some(other) = h.get(x.sequence) {
            assert_eq!(
                cell(other.segment.start_pts),
                cell(x.segment.start_pts),
                "segment {}",
                x.sequence
            );
        }
    }
    hd.stop().await;
    sd.stop().await;
}

#[tokio::test]
async fn a_member_started_minutes_later_takes_the_shared_numbers() {
    let play = play();
    let hd = Member::hls(&play, "hd", serde_json::json!({ "variants": ["sd"] }));
    let mut a = rendition(8);
    for _ in 0..5 {
        hd.send(&a.frames(25)).await;
    }
    assert!(
        wait_until(Duration::from_secs(5), || play
            .hls()
            .endpoint("/hls/hd")
            .is_some_and(|e| e.store().len() >= 3))
        .await
    );
    // Later in wall-clock time than the shared numbers advanced, the variant starts: its own
    // numbering begins at the Unix time then, above the shared numbers (minutes later in
    // production: on-demand, a restart after a config change, a variant back up).
    tokio::time::sleep(Duration::from_secs(7)).await;
    let sd = Member::hls(&play, "sd", serde_json::json!({}));
    let mut b = rendition(4);
    let _ = b.frames(25 * 5);
    for _ in 0..4 {
        hd.send(&a.frames(25)).await;
        sd.send(&b.frames(25)).await;
    }
    assert!(
        wait_until(Duration::from_secs(5), || play
            .hls()
            .endpoint("/hls/sd")
            .is_some_and(|e| e.store().len() >= 2))
        .await
    );
    let (h, s) = (
        play.hls().endpoint("/hls/hd").unwrap().store().clone(),
        play.hls().endpoint("/hls/sd").unwrap().store().clone(),
    );
    for x in s.segments() {
        let other = h
            .get(x.sequence)
            .expect("the same number in the ladder output");
        assert_eq!(other.segment.start_pts, x.segment.start_pts);
        assert_eq!(other.program_time, x.program_time);
    }
    assert!(playlist(&play, "/hls/hd/index.m3u8").contains("v/sd/media.m3u8"));
    hd.stop().await;
    sd.stop().await;
}

#[tokio::test]
async fn outputs_that_do_not_split_at_cues_number_apart_from_those_that_do() {
    // One transcoder, segments of 6 s: an output that splits at cues and one that does not.
    let play = play();
    let split = play.segment_sync("t1", 6, true);
    let plain = play.segment_sync("t1", 6, false);
    let (mut a, mut b) = (
        crate::sync::SyncCursor::default(),
        crate::sync::SyncCursor::default(),
    );
    let at = |pts| crate::sync::Start {
        pts,
        restart: false,
        continuous: true,
        started: std::time::SystemTime::UNIX_EPOCH,
    };
    // The member without splits reaches the next cell first...
    let p0 = plain.number(
        &mut b,
        crate::sync::Start {
            continuous: false,
            ..at(540_000)
        },
    );
    let p1 = plain.number(&mut b, at(1_080_000));
    // ...the member that splits keeps the cue segment and the cell after it, numbered on.
    let s0 = split.number(
        &mut a,
        crate::sync::Start {
            continuous: false,
            ..at(540_000)
        },
    );
    let cue = split.number(&mut a, at(810_000));
    let s1 = split.number(&mut a, at(1_080_000));
    assert_eq!(p1.sequence, p0.sequence + 1);
    assert_eq!(
        (cue.sequence, s1.sequence),
        (s0.sequence + 1, s0.sequence + 2)
    );
    assert!(!cue.partial && !s1.partial);

    // The same with two running outputs on the SCTE-35 fixture: the plain one is through
    // first, the splitting one still keeps every segment.
    let nosplit = Member::hls(
        &play,
        "x",
        serde_json::json!({ "segment_s": 6, "window": 8 }),
    );
    let splitting = Member::hls(
        &play,
        "y",
        serde_json::json!({ "segment_s": 6, "window": 8, "split_at_cues": true }),
    );
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/scte35_spts.ts");
    let data = std::fs::read(path).unwrap();
    nosplit.send(&data).await;
    assert!(
        wait_until(Duration::from_secs(5), || play
            .hls()
            .endpoint("/hls/x")
            .is_some_and(|e| !e.store().is_empty()))
        .await
    );
    splitting.send(&data).await;
    let store = |p: &str| play.hls().endpoint(p).map(|e| e.store().clone());
    assert!(
        wait_until(Duration::from_secs(5), || store("/hls/y")
            .is_some_and(|s| s.len() >= 4))
        .await
    );
    let segs = store("/hls/y").unwrap().segments();
    for w in segs.windows(2) {
        let end = w[0].segment.start_pts.unwrap() + w[0].segment.duration_90k;
        assert_eq!(
            Some(end),
            w[1].segment.start_pts,
            "hole after {}",
            w[0].sequence
        );
        assert_eq!(w[0].sequence + 1, w[1].sequence);
    }
    nosplit.stop().await;
    splitting.stop().await;
}

#[test]
fn an_fmp4_member_that_leaves_media_out_starts_a_new_period() {
    use gammity_segment::{CmafStore, CmafStoreConfig};
    // Segments of 4 s, keyframes every 2 s (the fixture is one 2 s GOP per pass).
    let data = looped(&fixture(), 10, 180_000, 500 * 360_000);
    let pass = data.len() / 10;
    let store = Arc::new(CmafStore::new(CmafStoreConfig::new(8)));
    let sync = crate::sync::SegmentSync::new(4);
    let mut p = crate::segmented::CmafPipeline::resume(
        4,
        None,
        Arc::clone(&store),
        Arc::new(std::sync::RwLock::new(None)),
        crate::segmented::CmafResume::default(),
    )
    .with_ladder(Some(sync));
    let (status, _) = watch::channel(OutputStatus::Running);
    let feed = |p: &mut crate::segmented::CmafPipeline, bytes: &[u8]| {
        for c in chunks(bytes) {
            p.push(&c, Instant::now());
            p.drain(&status);
        }
    };
    // Two whole cells, then the first half of the next cell's first GOP...
    feed(&mut p, &data[..4 * pass + pass / 2 / 188 * 188]);
    // ...the bus drops the rest of it; the output resumes at the GOP 2 s into that cell,
    // the end of a segment it already numbered: left out.
    p.lagged();
    p.drain(&status);
    feed(&mut p, &data[5 * pass..]);
    let segs = store.segments();
    let starts: Vec<u64> = segs.iter().map(|s| s.sequence).collect();
    assert!(segs.len() >= 4, "{starts:?}");
    for w in segs.windows(2) {
        assert_eq!(w[0].sequence + 1, w[1].sequence, "{starts:?}");
    }
    // The segment after the hole is in a new period (a discontinuity in HLS, a Period in
    // DASH).
    let first = segs[0].period.id;
    let after = segs
        .iter()
        .position(|s| s.period.id != first)
        .expect("a new period");
    assert!(after >= 2, "{starts:?}");
    assert!(
        segs[after..]
            .iter()
            .all(|s| s.period.id == segs[after].period.id)
    );
}
