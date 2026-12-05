//! Tests of WebRTC play (AD-66): a `webrtc` output behind the WebRTC server, watched by the
//! str0m-based WHEP viewer of the crate (`gammity_output::webrtc::client`). Everything runs
//! on loopback: offer and answer, ICE-lite, DTLS-SRTP, RTP and RTCP.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::needless_pass_by_value
)]

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use gammity_config::model::WebRtcOutput;
use gammity_core::mock::wait_until;
use gammity_core::session::SessionProtocol;
use gammity_core::stats::OutputStats;
use gammity_core::{
    OutputCtx, OutputError, OutputFactory, OutputId, OutputStatus, SessionRegistry, StreamBusTx,
    StreamId, TsChunk,
};
use gammity_output::testing::read_fixture;
use gammity_output::webrtc::client::{ClientOptions, Viewed, WhepClient};
use gammity_output::{
    WebRtcOutputFactory, WebRtcOutputStats, WebRtcRegistry, WebRtcServer, WebRtcServerConfig,
    WhepError, WhepOffer, WhepResource,
};
use gammity_ts::packet::TS_PACKET_SIZE;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

const WAIT: Duration = Duration::from_secs(20);
/// The fixture: 2 s, 52828 bytes.
const FIXTURE: &str = "h264cb_opus_spts.ts";
const FIXTURE_KBPS: u64 = 211;

struct Env {
    server: WebRtcServer,
    sessions: SessionRegistry,
    registry: WebRtcRegistry,
    bus: StreamBusTx,
    cancel: CancellationToken,
    task: tokio::task::JoinHandle<Result<(), OutputError>>,
    status: watch::Receiver<OutputStatus>,
    stats: Arc<WebRtcOutputStats>,
}

async fn setup(output: serde_json::Value, tweak: impl FnOnce(&mut WebRtcServerConfig)) -> Env {
    let sessions = SessionRegistry::new();
    let registry = WebRtcRegistry::new();
    let mut config = WebRtcServerConfig {
        listen: "127.0.0.1:0".parse().unwrap(),
        public_ips: Vec::new(),
        stun_server: None,
        max_sessions: 64,
        max_sessions_per_ip: 64,
        tcp_listen: None,
        ice_servers: Vec::new(),
    };
    tweak(&mut config);
    let server = WebRtcServer::start(config, registry.clone()).await.unwrap();
    let cfg: WebRtcOutput = serde_json::from_value(output).unwrap();
    let factory =
        WebRtcOutputFactory::new("news", &cfg, registry.clone(), sessions.clone()).unwrap();
    let stats = factory.stats();
    let bus = StreamBusTx::new(1 << 12);
    let cancel = CancellationToken::new();
    let (status_tx, status) = watch::channel(OutputStatus::Idle);
    let ctx = OutputCtx {
        stream_id: StreamId::new("news"),
        output_id: OutputId::new("w"),
        bus: bus.subscribe(),
        status: status_tx,
        cancel: cancel.clone(),
        stats: Arc::new(OutputStats::default()),
        gate: gammity_core::gate::SendGate::open(),
    };
    let task = tokio::spawn(factory.create().unwrap().run(ctx));
    assert!(wait_until(WAIT, || !registry.list().is_empty()).await);
    Env {
        server,
        sessions,
        registry,
        bus,
        cancel,
        task,
        status,
        stats,
    }
}

impl Env {
    /// Feeds the fixture over and over at its own rate until the handle is aborted.
    fn feed(&self, name: &str, kbps: u64) -> tokio::task::JoinHandle<()> {
        let bus = self.bus.clone();
        let data = read_fixture(name);
        tokio::spawn(async move {
            let chunks: Vec<Bytes> = data
                .as_chunks::<TS_PACKET_SIZE>()
                .0
                .chunks(7)
                .map(|c| Bytes::from(c.concat()))
                .collect();
            let per_chunk = Duration::from_micros(7 * 188 * 8 * 1000 / kbps.max(1));
            let mut next = tokio::time::Instant::now();
            loop {
                for chunk in &chunks {
                    bus.send(TsChunk::new_unchecked(chunk.clone(), Instant::now()));
                    next += per_chunk;
                    tokio::time::sleep_until(next).await;
                }
            }
        })
    }

    async fn running(&self) {
        let mut status = self.status.clone();
        tokio::time::timeout(WAIT, status.wait_for(|s| *s == OutputStatus::Running))
            .await
            .expect("output running")
            .unwrap();
    }

    fn offer(sdp: String) -> WhepOffer {
        WhepOffer {
            sdp,
            remote: "127.0.0.1:50000".parse::<SocketAddr>().unwrap(),
            user_agent: Some("test viewer".into()),
            user: None,
            query: Vec::new(),
        }
    }

    async fn stop(self) {
        self.cancel.cancel();
        tokio::time::timeout(WAIT, self.task)
            .await
            .expect("output ended")
            .unwrap()
            .unwrap();
        self.server.stop().await;
    }
}

/// The median of `values` (sorted copy).
fn median(mut values: Vec<i64>) -> i64 {
    values.sort_unstable();
    values[values.len() / 2]
}

fn check_media(viewed: &Viewed) {
    let video: Vec<_> = viewed.frames.iter().filter(|f| f.video).collect();
    let audio: Vec<_> = viewed.frames.iter().filter(|f| !f.video).collect();
    assert!(viewed.connected.is_some(), "connected");
    assert!(video.len() >= 40, "{} video frames", video.len());
    assert!(audio.len() >= 80, "{} audio frames", audio.len());
    // The first picture is a keyframe that starts with its parameter sets (Annex B).
    let first = video[0];
    assert!(first.keyframe, "the viewer starts at a keyframe");
    let nal_types: Vec<u8> = first
        .data
        .windows(5)
        .filter(|w| w[..4] == [0, 0, 0, 1])
        .map(|w| w[4] & 0x1F)
        .collect();
    assert!(
        nal_types.contains(&7) && nal_types.contains(&8) && nal_types.contains(&5),
        "{nal_types:?}"
    );
    // No audio before the first picture: both start together.
    assert!(
        audio[0].arrived + Duration::from_millis(5) >= first.arrived,
        "audio started before the video"
    );
    // 25 pictures a second on the 90 kHz clock, 20 ms Opus packets on the 48 kHz clock.
    let step = |frames: &[&gammity_output::webrtc::client::Received]| {
        median(
            frames
                .windows(2)
                .map(|w| w[1].rtp_time as i64 - w[0].rtp_time as i64)
                .collect(),
        )
    };
    assert_eq!(step(&video), 3600);
    assert_eq!(step(&audio), 960);
    // Real time: after the start, frames arrive at the pace of their time stamps.
    let live: Vec<_> = video
        .iter()
        .filter(|f| f.arrived >= first.arrived + Duration::from_millis(600))
        .collect();
    let (a, b) = (live[0], live[live.len() - 1]);
    let media = (b.rtp_time - a.rtp_time) as f64 / 90_000.0;
    let wall = (b.arrived - a.arrived).as_secs_f64();
    assert!(
        (wall - media).abs() < 0.25 * media,
        "{wall:.2} s of arrival for {media:.2} s of video"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_viewer_starts_at_a_keyframe_and_receives_in_real_time() {
    let env = setup(serde_json::json!({ "id": "w" }), |_| {}).await;
    let feed = env.feed(FIXTURE, FIXTURE_KBPS);
    env.running().await;

    let (target, resource) = env.registry.lookup("/webrtc/news/whep").unwrap();
    assert_eq!(resource, WhepResource::Endpoint);
    assert_eq!(target.stream.as_str(), "news");
    // The short form names the same output.
    assert_eq!(
        env.registry.lookup("/whep/news").unwrap().0.base,
        "/webrtc/news"
    );
    assert_eq!(
        env.registry.endpoint_of("news").as_deref(),
        Some("/webrtc/news/whep")
    );

    let (mut client, offer) = WhepClient::new(true, true).await.unwrap();
    let asked = Instant::now();
    let answer = env
        .registry
        .offer(&target, Env::offer(offer))
        .await
        .unwrap();
    assert!(answer.sdp.contains("a=ice-lite"), "{}", answer.sdp);
    assert!(answer.sdp.contains("a=candidate:"), "{}", answer.sdp);
    assert!(answer.location.starts_with("/webrtc/news/whep/"));
    client.accept(&answer.sdp).unwrap();

    // The session is recorded while the viewer watches.
    let listed = env.sessions.snapshots();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].protocol, SessionProtocol::WebRtc);
    assert_eq!(listed[0].user_agent.as_deref(), Some("test viewer"));

    let viewed = client.watch(Duration::from_secs(5), None).await;
    check_media(&viewed);
    let first = viewed.frames.iter().find(|f| f.video).unwrap();
    // Sub-second start: at most one GOP (1 s) plus the handshake.
    assert!(
        first.arrived - asked < Duration::from_millis(1600),
        "{:?}",
        first.arrived - asked
    );
    assert!(env.sessions.snapshots()[0].bytes_sent > 10_000);
    assert_eq!(env.stats.viewers.get(), 1);

    // WHEP DELETE ends the session.
    let token = answer.location.rsplit('/').next().unwrap().to_owned();
    assert!(matches!(
        env.registry.lookup(&answer.location),
        Some((_, WhepResource::Session(t))) if t == token
    ));
    assert!(!env.registry.close("/webrtc/other", &token));
    assert!(env.registry.close("/webrtc/news", &token));
    assert!(wait_until(WAIT, || env.sessions.list().is_empty()).await);
    assert!(wait_until(WAIT, || env.server.sessions() == 0).await);
    assert!(!env.registry.close("/webrtc/news", &token));

    feed.abort();
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_keyframe_request_pauses_the_video_until_the_next_idr_picture() {
    let env = setup(serde_json::json!({ "id": "w" }), |_| {}).await;
    let feed = env.feed(FIXTURE, FIXTURE_KBPS);
    env.running().await;
    let (target, _) = env.registry.lookup("/webrtc/news/whep").unwrap();
    // When the server handles the PLI is not when the viewer sent it: on a loaded machine
    // pictures written before the request was handled arrive well after it. So the check
    // reads what the server sent, on the RTP timeline: up to the request every picture
    // follows the one before (3600 ticks a picture); from it on, pictures are dropped until
    // the next IDR picture, so the first picture after the PLI that does not follow its
    // predecessor is that keyframe. A request handled just as an IDR picture went out leaves
    // no gap to see; the viewer then asks again (a new session), a few times at most.
    let mut paused = false;
    for attempt in 1..=4 {
        let (mut client, offer) = WhepClient::new(true, true).await.unwrap();
        let answer = env
            .registry
            .offer(&target, Env::offer(offer))
            .await
            .unwrap();
        client.accept(&answer.sdp).unwrap();
        let viewed = client
            .watch(Duration::from_secs(4), Some(Duration::from_millis(300)))
            .await;
        let pli = viewed.pli_at.expect("a PLI was sent");
        assert!(wait_until(WAIT, || env.stats.keyframe_requests.get() >= attempt).await);
        let video: Vec<_> = viewed.frames.iter().filter(|f| f.video).collect();
        let first_after = video
            .iter()
            .position(|f| f.arrived > pli)
            .expect("video after the PLI")
            .max(1);
        // The first picture after the PLI that does not continue the run: the video resumed
        // there.
        let resumed = (first_after..video.len())
            .find(|&i| video[i].keyframe || video[i].rtp_time != video[i - 1].rtp_time + 3600)
            .expect("the video resumed after the PLI");
        let (before, at) = (video[resumed - 1], video[resumed]);
        let step = at.rtp_time as i64 - before.rtp_time as i64;
        assert!(
            at.keyframe,
            "the video resumed at a keyframe (attempt {attempt}: {step} ticks after the last picture)"
        );
        // No gap (the request met an IDR picture), or the feed looped back to the start of
        // the fixture right there: nothing to see, ask again.
        if step <= 3600 {
            continue;
        }
        let skipped = step / 3600 - 1;
        // At the next IDR picture: at most a GOP (25 pictures) left out.
        assert!(skipped < 25, "{skipped} pictures left out");
        // Audio went on meanwhile (written between the two pictures, so it arrived between
        // them).
        if skipped >= 3 {
            assert!(
                viewed
                    .frames
                    .iter()
                    .any(|f| !f.video && f.arrived >= before.arrived && f.arrived <= at.arrived),
                "no audio while the video waited for a keyframe"
            );
        }
        paused = true;
        break;
    }
    assert!(paused, "a keyframe request never paused the video");
    feed.abort();
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn limits_offers_and_codecs() {
    let env = setup(serde_json::json!({ "id": "w", "max_clients": 1 }), |c| {
        c.max_sessions_per_ip = 2;
    })
    .await;
    let feed = env.feed(FIXTURE, FIXTURE_KBPS);
    env.running().await;
    let (target, _) = env.registry.lookup("/webrtc/news/whep").unwrap();

    // A broken offer and one without audio or video.
    assert!(matches!(
        env.registry
            .offer(&target, Env::offer("hello".into()))
            .await,
        Err(WhepError::BadOffer(_))
    ));
    assert!(matches!(
        env.registry
            .offer(
                &target,
                Env::offer("v=0\r\nm=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\n".into())
            )
            .await,
        Err(WhepError::BadOffer(_))
    ));
    assert!(env.sessions.list().is_empty());

    // max_clients: 1.
    let (_c1, o1) = WhepClient::new(true, true).await.unwrap();
    let _a1 = env.registry.offer(&target, Env::offer(o1)).await.unwrap();
    let (_c2, o2) = WhepClient::new(true, true).await.unwrap();
    assert_eq!(
        env.registry
            .offer(&target, Env::offer(o2))
            .await
            .unwrap_err(),
        WhepError::Full("max_clients")
    );
    assert_eq!(
        env.server.sessions(),
        1,
        "the refused viewer gave its slot back"
    );
    feed.abort();
    env.stop().await;

    // The limit per viewer address.
    let env = setup(serde_json::json!({ "id": "w" }), |c| {
        c.max_sessions_per_ip = 1
    })
    .await;
    let feed = env.feed(FIXTURE, FIXTURE_KBPS);
    env.running().await;
    let (target, _) = env.registry.lookup("/webrtc/news/whep").unwrap();
    let (_c1, o1) = WhepClient::new(true, true).await.unwrap();
    let _a1 = env.registry.offer(&target, Env::offer(o1)).await.unwrap();
    let (_c2, o2) = WhepClient::new(true, true).await.unwrap();
    assert_eq!(
        env.registry
            .offer(&target, Env::offer(o2))
            .await
            .unwrap_err(),
        WhepError::Full("webrtc.max_sessions_per_ip")
    );
    feed.abort();
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn video_other_than_h264_h265_and_av1_is_an_unsupported_codec() {
    let env = setup(serde_json::json!({ "id": "w" }), |_| {}).await;
    let feed = env.feed("mpeg2_mp2_spts.ts", 600);
    let mut status = env.status.clone();
    let got = tokio::time::timeout(
        WAIT,
        status.wait_for(|s| matches!(s, OutputStatus::UnsupportedCodec { .. })),
    )
    .await
    .expect("unsupported_codec")
    .unwrap()
    .clone();
    let OutputStatus::UnsupportedCodec { reason } = got else {
        unreachable!()
    };
    assert!(
        reason.contains("H.264") && reason.contains("rendition"),
        "{reason}"
    );
    let (target, _) = env.registry.lookup("/webrtc/news/whep").unwrap();
    let (_c, offer) = WhepClient::new(true, true).await.unwrap();
    assert!(matches!(
        env.registry.offer(&target, Env::offer(offer)).await,
        Err(WhepError::Unavailable(_))
    ));
    assert_eq!(env.stats.unsupported.get(), 1);
    feed.abort();
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn audio_that_is_not_opus_plays_video_only_with_a_note() {
    let env = setup(serde_json::json!({ "id": "w" }), |_| {}).await;
    let feed = env.feed("h264_aac_spts.ts", 300);
    env.running().await;
    assert!(
        wait_until(WAIT, || env.registry.list()[0]
            .notes
            .contains(&"audio_unavailable"))
        .await
    );
    let (target, _) = env.registry.lookup("/webrtc/news/whep").unwrap();
    let (mut client, offer) = WhepClient::new(true, true).await.unwrap();
    let answer = env
        .registry
        .offer(&target, Env::offer(offer))
        .await
        .unwrap();
    client.accept(&answer.sdp).unwrap();
    let viewed = client.watch(Duration::from_secs(3), None).await;
    assert!(viewed.frames.iter().any(|f| f.video && f.keyframe));
    assert!(viewed.frames.iter().all(|f| f.video), "no audio is sent");
    feed.abort();
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn without_a_server_offers_are_refused() {
    let env = setup(serde_json::json!({ "id": "w" }), |_| {}).await;
    let (target, _) = env.registry.lookup("/webrtc/news/whep").unwrap();
    env.server.stop().await;
    assert!(env.registry.endpoint_of("news").is_none());
    let (_c, offer) = WhepClient::new(true, true).await.unwrap();
    assert_eq!(
        env.registry
            .offer(&target, Env::offer(offer))
            .await
            .unwrap_err(),
        WhepError::NotRunning
    );
    env.cancel.cancel();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn high_profile_with_b_frames_plays_and_is_noted() {
    let env = setup(serde_json::json!({ "id": "w" }), |_| {}).await;
    // 2 s of High profile with B-frames, 385 kbit/s.
    let feed = env.feed("h264_opus_spts.ts", 390);
    env.running().await;
    let (target, _) = env.registry.lookup("/webrtc/news/whep").unwrap();
    let (mut client, offer) = WhepClient::new(true, true).await.unwrap();
    let answer = env
        .registry
        .offer(&target, Env::offer(offer))
        .await
        .unwrap();
    client.accept(&answer.sdp).unwrap();
    let viewed = client.watch(Duration::from_secs(3), None).await;
    let video: Vec<_> = viewed.frames.iter().filter(|f| f.video).collect();
    assert!(video.len() > 30, "{} video frames", video.len());
    assert!(video[0].keyframe);
    // Pictures leave in decode order with their presentation times: B-frames go back in time.
    assert!(video.windows(2).any(|w| w[1].rtp_time < w[0].rtp_time));
    assert!(env.registry.list()[0].notes.contains(&"b_frames"));
    assert_eq!(env.stats.b_frames.get(), 1);
    feed.abort();
    env.stop().await;
}

/// Offers with `codecs` and watches for `secs` seconds.
async fn watch_with(env: &Env, options: ClientOptions, secs: u64) -> Result<Viewed, WhepError> {
    let (target, _) = env.registry.lookup("/webrtc/news/whep").unwrap();
    let (mut client, offer) = WhepClient::with_options(options).await.unwrap();
    let answer = env.registry.offer(&target, Env::offer(offer)).await?;
    client.accept(&answer.sdp).unwrap();
    Ok(client.watch(Duration::from_secs(secs), None).await)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h265_goes_to_a_browser_that_offers_it_and_is_refused_to_one_that_does_not() {
    use str0m::format::Codec;
    let env = setup(serde_json::json!({ "id": "w" }), |_| {}).await;
    // HEVC Main, 25 pictures a second, an IRAP picture every second; AC-3 audio (no Opus).
    let feed = env.feed("hevc_ac3_spts.ts", 400);
    env.running().await;
    // A browser without H.265 (Chrome without hardware decoding): refused, with the reason.
    let refused = watch_with(
        &env,
        ClientOptions {
            video_codecs: Some(vec![Codec::H264, Codec::Vp8]),
            ..ClientOptions::default()
        },
        1,
    )
    .await
    .unwrap_err();
    let WhepError::CodecNotOffered(why) = refused else {
        panic!("{refused:?}")
    };
    assert!(why.contains("H.265") && why.contains("Safari"), "{why}");
    assert_eq!(
        env.server.sessions(),
        0,
        "the refused viewer gave its slot back"
    );
    assert!(env.sessions.list().is_empty());
    // Safari: H.264 and H.265.
    let viewed = watch_with(
        &env,
        ClientOptions {
            video_codecs: Some(vec![Codec::H264, Codec::H265]),
            ..ClientOptions::default()
        },
        3,
    )
    .await
    .unwrap();
    assert!(viewed.connected.is_some());
    // str0m's depacketiser hands out what ends a fragmentation unit as a frame of its own:
    // the pieces of one access unit share its RTP time.
    let mut video: Vec<gammity_output::webrtc::client::Received> = Vec::new();
    for f in viewed.frames.iter().filter(|f| f.video) {
        match video.last_mut() {
            Some(last) if last.rtp_time == f.rtp_time => {
                last.data.extend_from_slice(&f.data);
                last.keyframe |= f.keyframe;
            }
            _ => video.push(f.clone()),
        }
    }
    assert!(video.len() >= 30, "{} video frames", video.len());
    assert!(video[0].keyframe);
    // RFC 7798 depacketised back to Annex B: the first picture is an IRAP picture with its
    // VPS, SPS and PPS in front.
    let types: Vec<u8> = video[0]
        .data
        .windows(5)
        .filter(|w| w[..4] == [0, 0, 0, 1] || w[1..4] == [0, 0, 1])
        .map(|w| (w[4] >> 1) & 0x3F)
        .collect();
    assert!(
        types.contains(&32) && types.contains(&33) && types.contains(&34),
        "{types:?}"
    );
    assert!(
        types.iter().any(|t| (16..=23).contains(t)),
        "an IRAP picture first: {types:?}"
    );
    // 25 pictures a second (the stream has B-frames: in presentation order).
    let mut times: Vec<i64> = video.iter().map(|f| f.rtp_time as i64).collect();
    times.sort_unstable();
    assert_eq!(
        median(times.windows(2).map(|w| w[1] - w[0]).collect()),
        3600
    );
    feed.abort();
    env.stop().await;
}

/// An AV1 + Opus program as gammity muxes it (AOM "Carriage of AV1 in MPEG-2 TS"): 2 s of
/// SVT-AV1 at 25 Hz, low delay, a key frame every second; see `make_av1_opus_fixture`.
const AV1_FIXTURE: &str = "av1_opus_spts.ts";

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn av1_goes_to_a_browser_that_offers_it_with_the_sequence_header_first() {
    use str0m::format::Codec;
    let env = setup(serde_json::json!({ "id": "w" }), |_| {}).await;
    let feed = env.feed(AV1_FIXTURE, 230);
    env.running().await;
    // Safari without AV1.
    assert!(matches!(
        watch_with(
            &env,
            ClientOptions {
                video_codecs: Some(vec![Codec::H264, Codec::H265]),
                ..ClientOptions::default()
            },
            1,
        )
        .await,
        Err(WhepError::CodecNotOffered(_))
    ));
    let viewed = watch_with(&env, ClientOptions::default(), 4).await.unwrap();
    let video: Vec<_> = viewed.frames.iter().filter(|f| f.video).collect();
    let audio: Vec<_> = viewed.frames.iter().filter(|f| !f.video).collect();
    assert!(video.len() >= 40, "{} video frames", video.len());
    assert!(audio.len() >= 80, "{} audio frames", audio.len());
    // The first temporal unit is a key frame that starts with the sequence header (str0m
    // sets the aggregation header's N bit for it and reports a keyframe).
    assert!(video[0].keyframe, "starts at a key frame");
    let obus = gammity_ts::av1::parse_obus(&video[0].data).expect("section 5 OBUs");
    assert_eq!(obus[0].obu_type, gammity_ts::av1::OBU_SEQUENCE_HEADER);
    assert!(gammity_ts::av1::is_key_frame(&obus, false));
    // Every unit depacketises to whole OBUs.
    for f in &video {
        assert!(gammity_ts::av1::parse_obus(&f.data).is_some());
    }
    assert_eq!(
        median(
            video
                .windows(2)
                .map(|w| w[1].rtp_time as i64 - w[0].rtp_time as i64)
                .collect()
        ),
        3600
    );
    feed.abort();
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ice_over_tcp_carries_the_stream_when_udp_is_blocked() {
    let env = setup(serde_json::json!({ "id": "w" }), |c| {
        c.tcp_listen = Some("127.0.0.1:0".parse().unwrap());
    })
    .await;
    let tcp = env.server.tcp_addr().expect("the TCP port runs");
    let feed = env.feed(FIXTURE, FIXTURE_KBPS);
    env.running().await;
    let (target, _) = env.registry.lookup("/webrtc/news/whep").unwrap();
    let (mut client, offer) = WhepClient::with_options(ClientOptions {
        tcp: true,
        ..ClientOptions::default()
    })
    .await
    .unwrap();
    let answer = env
        .registry
        .offer(&target, Env::offer(offer))
        .await
        .unwrap();
    // A passive TCP candidate on the TCP port next to the UDP one.
    let line = format!("{} typ host tcptype passive", tcp.port());
    assert!(answer.sdp.contains(&line), "{}", answer.sdp);
    client.accept(&answer.sdp).unwrap();
    let viewed = client.watch(Duration::from_secs(5), None).await;
    check_media(&viewed);

    // A connection that says nothing, or something other than a binding request, is closed.
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut junk = tokio::net::TcpStream::connect(tcp).await.unwrap();
    junk.write_all(&[0, 4, 0x80, 0x60, 0, 1]).await.unwrap();
    let mut buf = [0u8; 16];
    let n = tokio::time::timeout(WAIT, junk.read(&mut buf))
        .await
        .expect("closed")
        .unwrap_or(0);
    assert_eq!(n, 0, "the connection was closed without an answer");
    feed.abort();
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_server_hands_out_turn_credentials() {
    use gammity_output::IceServerConfig;
    let env = setup(serde_json::json!({ "id": "w" }), |c| {
        c.ice_servers = vec![IceServerConfig {
            urls: vec![
                "stun:stun.example.net".into(),
                "turn:turn.example.net:3478?transport=udp".into(),
            ],
            fixed: None,
            secret: Some("north".into()),
            ttl: Duration::from_secs(600),
        }];
    })
    .await;
    let links = env.server.ice_links(Some("alice"));
    assert_eq!(links.len(), 2);
    assert!(links[0].credentials.is_none());
    let (user, pass) = links[1].credentials.clone().unwrap();
    let (expiry, name) = user.split_once(':').unwrap();
    assert_eq!(name, "alice");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let expiry: u64 = expiry.parse().unwrap();
    assert!(
        (now + 590..=now + 610).contains(&expiry),
        "{expiry} vs {now}"
    );
    assert_eq!(
        pass,
        gammity_output::webrtc::ice::rest_credentials("north", expiry, Some("alice")).1
    );
    assert_eq!(env.registry.ice_links(None).len(), 2);
    env.cancel.cancel();
    env.server.stop().await;
    assert!(env.registry.ice_links(None).is_empty());
}

/// Makes `tests/fixtures/av1_opus_spts.ts` from what ffmpeg writes (AV1 as OBUs without the
/// AOM descriptors, which gammity does not recognise as AV1, and Opus): the AV1 in the
/// start-code format with the `AV01` registration and AV1 video descriptors, the Opus access
/// units as they are. `scripts/gen-fixtures.sh` runs it.
#[test]
#[ignore = "fixture generator: GAMMITY_AV1_SOURCE=<ffmpeg ts> GAMMITY_AV1_OUT=<file>"]
fn make_av1_opus_fixture() {
    use gammity_segment::demux::{Pes, PesDemux};
    use gammity_ts::av1;
    use gammity_ts::es_mux::{EsCodec, EsFrame, EsMuxer};
    let source = std::fs::read(std::env::var("GAMMITY_AV1_SOURCE").unwrap()).unwrap();
    let out_path = std::env::var("GAMMITY_AV1_OUT").unwrap();
    let mut demux = PesDemux::new();
    demux.set_pids(&[(0x100, 1 << 20), (0x101, 1 << 20)]);
    let mut pes: Vec<Pes> = Vec::new();
    for raw in source.as_chunks::<TS_PACKET_SIZE>().0 {
        demux.push(raw, &mut pes);
    }
    demux.flush(0x100, &mut pes);
    demux.flush(0x101, &mut pes);
    let descriptor = pes
        .iter()
        .filter(|p| p.pid == 0x100)
        .find_map(|p| av1::find_sequence_header(&av1::parse_obus(&p.data)?))
        .map(|(_, seq)| seq.ts_descriptor())
        .expect("a sequence header");
    let mut mux = EsMuxer::new(&[
        EsCodec::Av1 { descriptor },
        EsCodec::Opus {
            channel_config_code: 2,
        },
    ])
    .unwrap();
    let mut out = Vec::new();
    let mut keys = 0;
    for p in &pes {
        let pts = p.pts.unwrap();
        let dts = p.dts.unwrap_or(pts);
        if p.pid == 0x100 {
            let obus = av1::parse_obus(&p.data).expect("section 5 OBUs");
            let key = av1::is_key_frame(&obus, false);
            keys += usize::from(key);
            let mut payload = Vec::new();
            av1::to_start_code(&obus, &mut payload);
            assert!(mux.write(
                &EsFrame {
                    track: 0,
                    pts,
                    dts,
                    keyframe: key,
                    data: &payload,
                },
                dts,
                &mut out,
            ));
        } else {
            assert!(mux.write(
                &EsFrame {
                    track: 1,
                    pts,
                    dts,
                    keyframe: true,
                    data: &p.data,
                },
                dts,
                &mut out,
            ));
        }
    }
    assert!(keys >= 2, "{keys} key frames");
    std::fs::write(&out_path, &out).unwrap();
    println!("{out_path}: {} bytes, {keys} key frames", out.len());
}
