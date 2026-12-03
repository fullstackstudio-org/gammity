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
use gammity_output::webrtc::client::{Viewed, WhepClient};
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
    // What was already on the way may still arrive; after that, the first picture is a
    // keyframe, within about a GOP.
    let after: Vec<_> = viewed
        .frames
        .iter()
        .filter(|f| f.video && f.arrived > pli + Duration::from_millis(30))
        .collect();
    assert!(!after.is_empty());
    assert!(after[0].keyframe, "the video resumed at a keyframe");
    assert!(after[0].arrived - pli < Duration::from_millis(1300));
    assert!(wait_until(WAIT, || env.stats.keyframe_requests.get() >= 1).await);
    // Audio went on meanwhile.
    assert!(
        viewed
            .frames
            .iter()
            .any(|f| !f.video && f.arrived > pli && f.arrived < after[0].arrived)
            || after[0].arrived - pli < Duration::from_millis(60)
    );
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
async fn video_other_than_h264_is_an_unsupported_codec() {
    let env = setup(serde_json::json!({ "id": "w" }), |_| {}).await;
    let feed = env.feed("hevc_ac3_spts.ts", 2_000);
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
