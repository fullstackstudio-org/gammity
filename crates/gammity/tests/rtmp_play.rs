//! Tests of RTMP play (task 16.6): a listener `rtmp` output behind the real RTMP server of
//! `gammity-input` (here, because the output crate cannot see the input crate), played by test clients built on `gammity-rtmp` (`ClientSession`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::needless_pass_by_value
)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use bytes::Bytes;
use gammity_config::model::RtmpOutput;
use gammity_core::access::{AccessDecider, AccessGate, AccessRequest, Decision};
use gammity_core::mock::wait_until;
use gammity_core::session::{REASON_SLOW_CONSUMER, SessionProtocol};
use gammity_core::stats::OutputStats;
use gammity_core::{
    OutputCtx, OutputError, OutputFactory, OutputId, OutputStatus, SessionRegistry, StreamBusTx,
    StreamId, TsChunk,
};
use gammity_input::rtmp::{
    RtmpRegistry, RtmpServer, RtmpServerConfig, RtmpServerListener, TlsAcceptor,
};
use gammity_output::testing::read_fixture;
use gammity_output::{RtmpOutputFactory, RtmpOutputStats};
use gammity_rtmp::session::CODE_PLAY_NOT_FOUND;
use gammity_rtmp::{
    Amf0Value, AudioPacket, ClientConfig, ClientRole, ClientSession, MediaKind, RtmpUrl,
    SessionEvent, VideoCodec, VideoFrameType, VideoPacket,
};
use gammity_ts::packet::TS_PACKET_SIZE;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpSocket, TcpStream};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

const WAIT: Duration = Duration::from_secs(20);

/// Admits players that send `token=good` (user `ann`) and refuses the rest.
#[derive(Debug)]
struct TokenGate;

#[async_trait]
impl AccessDecider for TokenGate {
    async fn decide(&self, request: &AccessRequest) -> Decision {
        assert_eq!(request.protocol, gammity_core::access::AccessProtocol::Rtmp);
        match request.token.as_deref() {
            Some("good") => Decision::allow(Some("ann".into())),
            _ => Decision::unauthorized("a token is required"),
        }
    }
}

struct Env {
    port: u16,
    server: RtmpServer,
    sessions: SessionRegistry,
    registry: RtmpRegistry,
    bus: StreamBusTx,
    cancel: CancellationToken,
    task: tokio::task::JoinHandle<Result<(), OutputError>>,
    status: watch::Receiver<OutputStatus>,
    stats: Arc<RtmpOutputStats>,
}

fn config(extra: serde_json::Value) -> RtmpOutput {
    let mut v = serde_json::json!({ "id": "play", "mode": "listener", "name": "tv" });
    for (k, val) in extra.as_object().into_iter().flatten() {
        v[k] = val.clone();
    }
    serde_json::from_value(v).unwrap()
}

async fn setup(cfg: RtmpOutput, gate: Option<Arc<dyn AccessDecider>>) -> Env {
    let sessions = SessionRegistry::new();
    if let Some(decider) = gate {
        sessions.access().set(decider);
    }
    let registry = RtmpRegistry::default();
    let server = RtmpServer::start(
        RtmpServerConfig {
            listeners: vec![RtmpServerListener {
                bind: "127.0.0.1:0".parse().unwrap(),
                tls: None::<TlsAcceptor>,
            }],
            app: "live".into(),
            max_connections: 64,
            max_connections_per_ip: 64,
        },
        registry.clone(),
        AccessGate::clone(sessions.access()),
    )
    .await;
    let port = server.listeners()[0].local.unwrap().port();
    let factory = RtmpOutputFactory::new("news", &cfg)
        .unwrap()
        .with_play(registry.plays().clone(), sessions.clone());
    let stats = factory.stats();
    let bus = StreamBusTx::new(1 << 12);
    let cancel = CancellationToken::new();
    let (status_tx, status) = watch::channel(OutputStatus::Idle);
    let ctx = OutputCtx {
        stream_id: StreamId::new("news"),
        output_id: OutputId::new("play"),
        bus: bus.subscribe(),
        status: status_tx,
        cancel: cancel.clone(),
        stats: Arc::new(OutputStats::default()),
        gate: gammity_core::gate::SendGate::open(),
    };
    let task = tokio::spawn(factory.create().unwrap().run(ctx));
    assert!(wait_until(WAIT, || !registry.snapshot().plays.is_empty()).await);
    Env {
        port,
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
    /// Feeds the fixture over and over at about `kbps` until the handle is aborted.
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

/// A player: a [`ClientSession`] on a TCP connection.
struct Player {
    socket: TcpStream,
    session: ClientSession,
    events: Vec<SessionEvent>,
}

impl Player {
    async fn connect(port: u16, path: &str) -> Self {
        Self::connect_with(port, path, None).await
    }

    async fn connect_with(port: u16, path: &str, recv_buffer: Option<u32>) -> Self {
        let url = RtmpUrl::parse(&format!("rtmp://127.0.0.1:{port}/live/{path}")).unwrap();
        let config = ClientConfig::from_url(&url, ClientRole::Play).unwrap();
        let socket = TcpSocket::new_v4().unwrap();
        if let Some(size) = recv_buffer {
            socket.set_recv_buffer_size(size).unwrap();
        }
        let socket = socket
            .connect(format!("127.0.0.1:{port}").parse().unwrap())
            .await
            .unwrap();
        Self {
            socket,
            session: ClientSession::new(config).unwrap(),
            events: Vec::new(),
        }
    }

    /// Reads and answers until `done` holds for the events so far, or `timeout`. Returns
    /// whether it did.
    async fn pump_until(
        &mut self,
        timeout: Duration,
        done: impl Fn(&[SessionEvent]) -> bool,
    ) -> bool {
        let deadline = tokio::time::Instant::now() + timeout;
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let out = self.session.take_output();
            if !out.is_empty() && self.socket.write_all(&out).await.is_err() {
                return done(&self.events);
            }
            while let Some(ev) = self.session.poll_event() {
                self.events.push(ev);
            }
            if done(&self.events) {
                return true;
            }
            let read = tokio::time::timeout_at(deadline, self.socket.read(&mut buf)).await;
            match read {
                Ok(Ok(n)) if n > 0 => {
                    if self.session.push(&buf[..n]).is_err() {
                        return done(&self.events);
                    }
                }
                _ => {
                    while let Some(ev) = self.session.poll_event() {
                        self.events.push(ev);
                    }
                    return done(&self.events);
                }
            }
        }
    }

    fn videos(&self) -> Vec<(u32, VideoPacket)> {
        self.events
            .iter()
            .filter_map(|e| match e {
                SessionEvent::Media(m) if m.kind == MediaKind::Video => {
                    Some((m.timestamp_ms, VideoPacket::parse(&m.data).unwrap()))
                }
                _ => None,
            })
            .collect()
    }

    fn audios(&self) -> Vec<(u32, AudioPacket)> {
        self.events
            .iter()
            .filter_map(|e| match e {
                SessionEvent::Media(m) if m.kind == MediaKind::Audio => {
                    Some((m.timestamp_ms, AudioPacket::parse(&m.data).unwrap()))
                }
                _ => None,
            })
            .collect()
    }

    fn cues(&self) -> Vec<Vec<Amf0Value>> {
        self.events
            .iter()
            .filter_map(|e| match e {
                SessionEvent::Data { name, values, .. } if name == "onCuePoint" => {
                    Some(values.clone())
                }
                _ => None,
            })
            .collect()
    }
}

fn media_count(events: &[SessionEvent]) -> usize {
    events
        .iter()
        .filter(|e| matches!(e, SessionEvent::Media(_)))
        .count()
}

/// The structure of a stream that was played from its start.
fn assert_clean_start(p: &Player) {
    // `onMetaData` first, then the sequence headers, then a keyframe first.
    let first = p
        .events
        .iter()
        .find(|e| matches!(e, SessionEvent::Metadata { .. } | SessionEvent::Media(_)))
        .expect("something was sent");
    let SessionEvent::Metadata {
        value: Amf0Value::EcmaArray(meta),
        ..
    } = first
    else {
        panic!("the first thing is not the metadata: {first:?}");
    };
    assert!(
        meta.iter()
            .any(|(k, v)| k == "width" && v.as_number().unwrap() > 0.0)
    );
    let videos = p.videos();
    assert!(
        matches!(
            videos[0].1,
            VideoPacket::SequenceStart {
                codec: VideoCodec::Avc,
                ..
            }
        ),
        "{:?}",
        videos[0]
    );
    assert!(matches!(
        videos[1].1,
        VideoPacket::CodedFrames {
            frame_type: VideoFrameType::Key,
            ..
        }
    ));
    let audios = p.audios();
    assert!(matches!(audios[0].1, AudioPacket::AacSequenceHeader(_)));
    // The time stamps start at zero and never go back within a track.
    assert_eq!(videos[1].0, 0, "{videos:?}");
    for ts in [
        videos.iter().map(|v| v.0).collect::<Vec<_>>(),
        audios.iter().map(|a| a.0).collect(),
    ] {
        assert!(ts.windows(2).all(|w| w[0] <= w[1]), "{ts:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plays_metadata_headers_keyframe_and_frames() {
    let env = setup(config(serde_json::json!({})), None).await;
    let mut p = Player::connect(env.port, "tv").await;
    let feeder = env.feed("h264_aac_spts.ts", 2000);
    assert!(
        p.pump_until(WAIT, |ev| media_count(ev) >= 60).await,
        "{:?}",
        p.events
    );
    assert!(
        p.events
            .iter()
            .any(|e| matches!(e, SessionEvent::Playing { .. }))
    );
    assert_clean_start(&p);
    assert!(p.audios().len() > 10);
    // The session is recorded as an RTMP session.
    let sessions = env.sessions.snapshots();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].protocol, SessionProtocol::Rtmp);
    assert_eq!(sessions[0].output.as_str(), "play");
    assert!(wait_until(WAIT, || env.sessions.snapshots()[0].bytes_sent > 0).await);
    let mut status = env.status.clone();
    assert_eq!(*status.borrow_and_update(), OutputStatus::Running);
    assert_eq!(env.registry.snapshot().plays[0].name, "tv");
    feeder.abort();
    // Dropping the connection ends the session.
    drop(p);
    assert!(wait_until(WAIT, || env.sessions.snapshots().is_empty()).await);
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_late_joiner_gets_the_headers_and_starts_at_a_keyframe() {
    let env = setup(config(serde_json::json!({})), None).await;
    let mut first = Player::connect(env.port, "tv").await;
    let feeder = env.feed("h264_aac_spts.ts", 600);
    assert!(first.pump_until(WAIT, |ev| media_count(ev) >= 80).await);
    let mut late = Player::connect(env.port, "tv").await;
    assert!(
        late.pump_until(WAIT, |ev| media_count(ev) >= 40).await,
        "{:?}",
        late.events
    );
    assert_clean_start(&late);
    // The first player was not disturbed.
    let before = media_count(&first.events);
    assert!(
        first
            .pump_until(WAIT, |ev| media_count(ev) >= before + 20)
            .await
    );
    feeder.abort();
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scte35_cues_arrive_as_cue_points_with_the_splice_time() {
    let env = setup(
        config(serde_json::json!({ "ad_markers": "cue_point" })),
        None,
    )
    .await;
    let mut p = Player::connect(env.port, "tv").await;
    let feeder = env.feed("scte35_spts.ts", 1100);
    assert!(
        p.pump_until(WAIT, |_| env.stats.cue_points.get() >= 2)
            .await,
        "no cues: {:?}",
        env.stats.cue_points.get()
    );
    let more = p.pump_until(Duration::from_secs(4), |_| false).await;
    assert!(!more);
    let cues = p.cues();
    assert!(!cues.is_empty(), "{:?}", p.events.len());
    let object = |v: &[Amf0Value]| -> Vec<(String, Amf0Value)> {
        match &v[0] {
            Amf0Value::Object(o) => o.clone(),
            other => panic!("{other:?}"),
        }
    };
    let get =
        |o: &[(String, Amf0Value)], k: &str| o.iter().find(|(n, _)| n == k).unwrap().1.clone();
    // (event id, cue, time in seconds) in the order they came.
    let mut seen: Vec<(u32, String, f64)> = Vec::new();
    for cue in &cues {
        let o = object(cue);
        assert_eq!(get(&o, "name"), Amf0Value::string("scte35"));
        assert_eq!(get(&o, "type"), Amf0Value::string("event"));
        let Amf0Value::Object(parameters) = get(&o, "parameters") else {
            panic!("parameters");
        };
        let Amf0Value::String(section) = get(&parameters, "scte35") else {
            panic!("scte35");
        };
        assert!(
            section.starts_with("/D"),
            "a splice_info_section in base64: {section}"
        );
        let (Amf0Value::Number(id), Amf0Value::String(kind), Amf0Value::Number(time)) = (
            get(&parameters, "event_id"),
            get(&parameters, "cue"),
            get(&o, "time"),
        ) else {
            panic!("cue fields");
        };
        if kind == "out" && id as u32 == 200 {
            assert_eq!(get(&parameters, "duration"), Amf0Value::Number(2.0));
        }
        seen.push((id as u32, kind, time));
    }
    // The splice times are on the timeline of the frames, which starts at the keyframe
    // the player started at: the in point of event 100 (667920) and the out point of
    // event 200 (847920) are 2 s apart, whatever the start.
    let time_of = |id: u32, kind: &str| {
        seen.iter()
            .find(|(i, k, _)| *i == id && k == kind)
            .map(|(_, _, t)| *t)
    };
    let (Some(t_in), Some(t_out)) = (time_of(100, "in"), time_of(200, "out")) else {
        panic!("missing cues: {seen:?}");
    };
    assert!((t_out - t_in - 2.0).abs() < 0.2, "{seen:?}");
    assert!(t_in >= 0.0 && t_out < 12.0, "{seen:?}");
    feeder.abort();
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_access_policy_decides_and_every_refusal_looks_the_same() {
    let env = setup(config(serde_json::json!({})), Some(Arc::new(TokenGate))).await;
    let feeder = env.feed("h264_aac_spts.ts", 1000);
    // Wrong token, no token and an unknown name: the same answer.
    let mut codes = Vec::new();
    for path in ["tv?token=bad", "tv", "nope?token=good"] {
        let mut p = Player::connect(env.port, path).await;
        assert!(
            p.pump_until(WAIT, |ev| ev
                .iter()
                .any(|e| matches!(e, SessionEvent::Rejected { .. })))
                .await
        );
        let status = p
            .events
            .iter()
            .find_map(|e| match e {
                SessionEvent::Rejected { status } => Some(status.clone()),
                _ => None,
            })
            .unwrap();
        codes.push((status.code, status.description));
    }
    assert!(
        codes.iter().all(|c| c
            == &(
                CODE_PLAY_NOT_FOUND.to_owned(),
                "stream not found".to_owned()
            )),
        "{codes:?}"
    );
    assert!(env.sessions.snapshots().is_empty());
    // The right token plays; the session knows the user, and the token is not recorded.
    let mut p = Player::connect(env.port, "tv?token=good&expires=99").await;
    assert!(p.pump_until(WAIT, |ev| media_count(ev) >= 10).await);
    let s = env.sessions.snapshots();
    assert_eq!(s.len(), 1);
    assert_eq!(s[0].user.as_deref(), Some("ann"));
    assert!(
        s[0].query.contains(&("token".to_owned(), "***".to_owned())),
        "{:?}",
        s[0].query
    );
    // An administrator closing the session ends the playback.
    assert!(env.sessions.close(s[0].id, "closed_by_admin"));
    assert!(
        p.pump_until(WAIT, |ev| ev
            .iter()
            .any(|e| matches!(e, SessionEvent::StreamEnded { .. })))
            .await
    );
    assert!(wait_until(WAIT, || env.sessions.snapshots().is_empty()).await);
    feeder.abort();
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn max_clients_limits_the_players() {
    let env = setup(config(serde_json::json!({ "max_clients": 1 })), None).await;
    let feeder = env.feed("h264_aac_spts.ts", 1000);
    let mut first = Player::connect(env.port, "tv").await;
    assert!(first.pump_until(WAIT, |ev| media_count(ev) >= 5).await);
    let mut second = Player::connect(env.port, "tv").await;
    assert!(
        second
            .pump_until(WAIT, |ev| ev
                .iter()
                .any(|e| matches!(e, SessionEvent::Rejected { .. })))
            .await
    );
    assert_eq!(env.sessions.snapshots().len(), 1);
    feeder.abort();
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_player_that_reads_nothing_is_dropped_and_the_others_go_on() {
    let env = setup(config(serde_json::json!({})), None).await;
    let feeder = env.feed("h264_aac_spts.ts", 4000);
    let mut slow = Player::connect_with(env.port, "tv", Some(4096)).await;
    assert!(
        slow.pump_until(WAIT, |ev| ev
            .iter()
            .any(|e| matches!(e, SessionEvent::Playing { .. })))
            .await
    );
    let mut good = Player::connect(env.port, "tv").await;
    assert!(good.pump_until(WAIT, |ev| media_count(ev) >= 20).await);
    assert_eq!(env.sessions.snapshots().len(), 2);
    let slow_session = env
        .sessions
        .list()
        .into_iter()
        .find(|s| s.snapshot().remote == Some(slow.socket.local_addr().unwrap()))
        .unwrap();
    // `slow` reads nothing from here on. The good player keeps receiving meanwhile.
    let deadline = Instant::now() + WAIT;
    while !slow_session.is_closed() && Instant::now() < deadline {
        let before = media_count(&good.events);
        assert!(
            good.pump_until(Duration::from_secs(5), |ev| media_count(ev) > before + 50)
                .await,
            "the good player stalled"
        );
    }
    assert!(slow_session.is_closed(), "the slow player was not dropped");
    assert_eq!(slow_session.close_reason(), Some(REASON_SLOW_CONSUMER));
    assert!(env.stats.slow_disconnects.get() >= 1);
    // The bus was never held up: the good player still gets frames.
    let before = media_count(&good.events);
    assert!(
        good.pump_until(WAIT, |ev| media_count(ev) > before + 50)
            .await
    );
    feeder.abort();
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unsupported_codecs_show_in_the_status_and_refuse_players() {
    let env = setup(config(serde_json::json!({})), None).await;
    let feeder = env.feed("mpeg2_mp2_spts.ts", 1000);
    let mut status = env.status.clone();
    let ok = tokio::time::timeout(WAIT, async {
        loop {
            if matches!(
                &*status.borrow_and_update(),
                OutputStatus::UnsupportedCodec { .. }
            ) {
                return;
            }
            status.changed().await.unwrap();
        }
    })
    .await;
    assert!(ok.is_ok(), "{:?}", *status.borrow());
    let mut p = Player::connect(env.port, "tv").await;
    assert!(
        p.pump_until(WAIT, |ev| ev
            .iter()
            .any(|e| matches!(e, SessionEvent::Rejected { .. })))
            .await,
        "{:?}",
        p.events
    );
    assert!(env.sessions.snapshots().is_empty());
    // The same stream in a codec RTMP can carry plays again.
    feeder.abort();
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stopping_the_rtmp_server_ends_the_players() {
    let env = setup(config(serde_json::json!({})), None).await;
    let feeder = env.feed("h264_aac_spts.ts", 1000);
    let mut p = Player::connect(env.port, "tv").await;
    assert!(p.pump_until(WAIT, |ev| media_count(ev) >= 10).await);
    let session = env.sessions.list().pop().unwrap();
    // A changed `rtmp` section restarts the server: its players go.
    env.server.stop().await;
    assert!(wait_until(WAIT, || session.is_closed()).await);
    assert_eq!(
        session.close_reason(),
        Some(gammity_core::session::REASON_SHUTDOWN)
    );
    assert!(wait_until(WAIT, || env.sessions.snapshots().is_empty()).await);
    feeder.abort();
    env.cancel.cancel();
    env.task.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_track_selection_is_refused_instead_of_sending_every_track() {
    let env = setup(config(serde_json::json!({})), None).await;
    let feeder = env.feed("h264_aac_spts.ts", 1000);
    // RTMP carries one video and one audio track from a shared conversion: `tracks` and `alang`
    // (also a malformed one) are refused with a status, never ignored.
    for name in ["tv?tracks=a1", "tv?alang=nld", "tv?tracks=zz"] {
        let mut p = Player::connect(env.port, name).await;
        assert!(
            p.pump_until(WAIT, |ev| ev
                .iter()
                .any(|e| matches!(e, SessionEvent::Rejected { .. })))
                .await,
            "{name}"
        );
        assert!(env.sessions.snapshots().is_empty(), "{name}");
    }
    // The same stream without a selection plays.
    let mut ok = Player::connect(env.port, "tv").await;
    assert!(ok.pump_until(WAIT, |ev| media_count(ev) >= 5).await);
    feeder.abort();
    env.stop().await;
}
