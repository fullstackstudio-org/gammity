//! Tests of the RTMP push output (task 9.3): the output task reads a bus fed with the TS
//! fixtures and publishes to a test server built on `gammity-rtmp` (`ServerSession`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::needless_pass_by_value
)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use gammity_config::model::RtmpOutput;
use gammity_core::mock::wait_until;
use gammity_core::stats::OutputStats;
use gammity_core::{
    OutputCtx, OutputError, OutputFactory, OutputId, OutputStatus, StreamBusTx, StreamId, TsChunk,
};
use gammity_output::testing::read_fixture;
use gammity_output::{RtmpOutputFactory, RtmpOutputStats};
use gammity_rtmp::session::ServerConfig;
use gammity_rtmp::{
    Amf0Value, AudioPacket, MediaKind, ServerSession, SessionEvent, VideoCodec, VideoFrameType,
    VideoPacket,
};
use gammity_ts::packet::TS_PACKET_SIZE;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpSocket, TcpStream};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

const WAIT: Duration = Duration::from_secs(20);
const KEY: &str = "push-key-4711?key=hunter2";

/// One thing the server received.
#[derive(Debug, Clone)]
enum Rec {
    Meta(Amf0Value),
    Video(u32, Bytes),
    Audio(u32, Bytes),
    /// A data message other than the metadata: its name and values.
    Data(String, Vec<Amf0Value>),
}

#[derive(Debug, Default)]
struct Conn {
    name: String,
    recs: Vec<Rec>,
    /// The command object of `connect`.
    connect: Vec<(String, Amf0Value)>,
}

#[derive(Clone, Default)]
struct Behaviour {
    /// Close the connection after this many video frames.
    close_after_video: Option<usize>,
    /// Do not read anything after the publish started.
    never_read: bool,
    /// Refuse the publish with this description.
    refuse: Option<&'static str>,
    /// The enhanced RTMP video FourCCs the server names (`None`: the default list).
    video_fourccs: Option<Vec<&'static str>>,
}

struct Sink {
    port: u16,
    accepted: Arc<AtomicUsize>,
    conns: Arc<Mutex<Vec<Conn>>>,
}

impl Sink {
    async fn start(behaviour: Behaviour) -> Self {
        let socket = TcpSocket::new_v4().unwrap();
        if behaviour.never_read {
            // A small window: the sender notices quickly that nothing is taken.
            socket.set_recv_buffer_size(4096).unwrap();
        }
        socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let listener = socket.listen(8).unwrap();
        let port = listener.local_addr().unwrap().port();
        let accepted = Arc::new(AtomicUsize::new(0));
        let conns = Arc::new(Mutex::new(Vec::new()));
        let (a, c) = (Arc::clone(&accepted), Arc::clone(&conns));
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                a.fetch_add(1, Ordering::SeqCst);
                let index = {
                    let mut conns = c.lock().unwrap();
                    conns.push(Conn::default());
                    conns.len() - 1
                };
                let (b, c) = (behaviour.clone(), Arc::clone(&c));
                tokio::spawn(async move {
                    let _ = serve(socket, b, c, index).await;
                });
            }
        });
        Self {
            port,
            accepted,
            conns,
        }
    }

    fn accepted(&self) -> usize {
        self.accepted.load(Ordering::SeqCst)
    }

    fn conn(&self, i: usize) -> Conn {
        let conns = self.conns.lock().unwrap();
        Conn {
            name: conns[i].name.clone(),
            recs: conns[i].recs.clone(),
            connect: conns[i].connect.clone(),
        }
    }

    fn videos(&self, i: usize) -> usize {
        self.conns.lock().unwrap()[i]
            .recs
            .iter()
            .filter(|r| matches!(r, Rec::Video(..)))
            .count()
    }
}

async fn serve(
    mut socket: TcpStream,
    behaviour: Behaviour,
    conns: Arc<Mutex<Vec<Conn>>>,
    index: usize,
) -> Result<(), std::io::Error> {
    let mut config = ServerConfig::default();
    if let Some(list) = &behaviour.video_fourccs {
        config.video_fourccs = list.iter().map(|s| (*s).to_owned()).collect();
    }
    let mut session = ServerSession::new(config);
    let mut buf = vec![0u8; 16 * 1024];
    let mut videos = 0usize;
    loop {
        let n = socket.read(&mut buf).await?;
        if n == 0 {
            return Ok(());
        }
        if session.push(&buf[..n]).is_err() {
            return Ok(());
        }
        loop {
            while let Some(event) = session.poll_event() {
                match event {
                    SessionEvent::ConnectRequest { command_object, .. } => {
                        conns.lock().unwrap()[index].connect = command_object;
                        session.accept_connect().unwrap();
                    }
                    SessionEvent::PublishRequest {
                        stream_id, name, ..
                    } => {
                        conns.lock().unwrap()[index].name = name.clone();
                        if let Some(description) = behaviour.refuse {
                            session
                                .reject_publish(
                                    stream_id,
                                    "NetStream.Publish.BadName",
                                    &format!("{description}: {name}"),
                                )
                                .unwrap();
                        } else {
                            session.accept_publish(stream_id).unwrap();
                        }
                    }
                    SessionEvent::Metadata { value, .. } => {
                        conns.lock().unwrap()[index].recs.push(Rec::Meta(value));
                    }
                    SessionEvent::Data { name, values, .. } => {
                        conns.lock().unwrap()[index]
                            .recs
                            .push(Rec::Data(name, values));
                    }
                    SessionEvent::Media(m) => {
                        let rec = match m.kind {
                            MediaKind::Video => {
                                videos += 1;
                                Rec::Video(m.timestamp_ms, m.data)
                            }
                            MediaKind::Audio => Rec::Audio(m.timestamp_ms, m.data),
                        };
                        conns.lock().unwrap()[index].recs.push(rec);
                    }
                    _ => {}
                }
            }
            if !session.awaiting_decision() {
                break;
            }
        }
        let out = session.take_output();
        if !out.is_empty() {
            socket.write_all(&out).await?;
        }
        if behaviour.close_after_video.is_some_and(|n| videos >= n) {
            return Ok(());
        }
        if behaviour.never_read && !conns.lock().unwrap()[index].name.is_empty() {
            // Keep the connection open and read nothing more.
            std::future::pending::<()>().await;
        }
    }
}

fn config(port: u16, extra: serde_json::Value) -> RtmpOutput {
    let mut v = serde_json::json!({
        "id": "push", "url": format!("rtmp://127.0.0.1:{port}/live"), "key": KEY,
        "reconnect_s": 1
    });
    for (k, val) in extra.as_object().into_iter().flatten() {
        v[k] = val.clone();
    }
    serde_json::from_value(v).unwrap()
}

struct Running {
    bus: StreamBusTx,
    cancel: CancellationToken,
    task: tokio::task::JoinHandle<Result<(), OutputError>>,
    status: watch::Receiver<OutputStatus>,
    stats: Arc<RtmpOutputStats>,
}

fn start(cfg: &RtmpOutput) -> Running {
    start_gated(cfg, gammity_core::gate::SendGate::open())
}

fn start_gated(cfg: &RtmpOutput, gate: gammity_core::gate::SendGate) -> Running {
    let factory = RtmpOutputFactory::new("news", cfg).unwrap();
    let stats = factory.stats();
    let bus = StreamBusTx::new(1 << 12);
    let cancel = CancellationToken::new();
    let (status_tx, status) = watch::channel(OutputStatus::Idle);
    let ctx = OutputCtx {
        stream_id: StreamId::new("news"),
        output_id: OutputId::new("push"),
        bus: bus.subscribe(),
        status: status_tx,
        cancel: cancel.clone(),
        stats: Arc::new(OutputStats::default()),
        gate,
    };
    let task = tokio::spawn(factory.create().unwrap().run(ctx));
    Running {
        bus,
        cancel,
        task,
        status,
        stats,
    }
}

impl Running {
    /// Feeds the fixture over and over at about `kbps` until the handle is aborted.
    fn feed(&self, name: &str, kbps: u64) -> tokio::task::JoinHandle<()> {
        self.feed_bytes(read_fixture(name), kbps)
    }

    /// Feeds `data` over and over at about `kbps` until the handle is aborted.
    fn feed_bytes(&self, data: Vec<u8>, kbps: u64) -> tokio::task::JoinHandle<()> {
        let bus = self.bus.clone();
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
    }
}

fn video_packet(body: &Bytes) -> VideoPacket {
    VideoPacket::parse(body).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pushes_metadata_headers_and_frames_under_the_stream_key() {
    let sink = Sink::start(Behaviour::default()).await;
    let run = start(&config(sink.port, serde_json::json!({})));
    let feeder = run.feed("h264_aac_spts.ts", 2000);
    assert!(wait_until(WAIT, || sink.accepted() > 0 && sink.videos(0) >= 40).await);
    let mut status = run.status.clone();
    assert_eq!(*status.borrow_and_update(), OutputStatus::Running);
    let conn = sink.conn(0);
    // The key is the stream name (and its query).
    assert_eq!(conn.name, KEY);
    // First `onMetaData`, then the sequence headers, then a keyframe first.
    let Some(Rec::Meta(Amf0Value::EcmaArray(meta))) = conn.recs.first() else {
        panic!("first message is not metadata: {:?}", conn.recs.first());
    };
    assert!(
        meta.iter()
            .any(|(k, v)| k == "width" && v.as_number().unwrap() > 0.0)
    );
    let videos: Vec<(u32, VideoPacket)> = conn
        .recs
        .iter()
        .filter_map(|r| match r {
            Rec::Video(ts, b) => Some((*ts, video_packet(b))),
            _ => None,
        })
        .collect();
    assert!(matches!(
        videos[0].1,
        VideoPacket::SequenceStart {
            codec: VideoCodec::Avc,
            ..
        }
    ));
    assert!(matches!(
        videos[1].1,
        VideoPacket::CodedFrames {
            frame_type: VideoFrameType::Key,
            ..
        }
    ));
    let audio: Vec<(u32, AudioPacket)> = conn
        .recs
        .iter()
        .filter_map(|r| match r {
            Rec::Audio(ts, b) => Some((*ts, AudioPacket::parse(b).unwrap())),
            _ => None,
        })
        .collect();
    assert!(matches!(audio[0].1, AudioPacket::AacSequenceHeader(_)));
    assert!(audio.len() > 20);
    // Time stamps start near zero and never go back within a track.
    for ts in [
        videos.iter().map(|v| v.0).collect::<Vec<_>>(),
        audio.iter().map(|a| a.0).collect(),
    ] {
        assert!(ts[0] < 1000, "{ts:?}");
        assert!(ts.windows(2).all(|w| w[0] <= w[1]), "{ts:?}");
    }
    // The 40 fps... of the fixture: the time stamps span what was sent.
    assert!(run.stats.bytes.get() > 10_000);
    assert!(run.stats.video_frames.get() >= 30);
    assert!(run.stats.sequence_headers.get() >= 2);
    assert_eq!(run.stats.last_error(), None);
    feeder.abort();
    run.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reconnects_after_the_server_closes_and_starts_with_headers() {
    let sink = Sink::start(Behaviour {
        close_after_video: Some(15),
        ..Behaviour::default()
    })
    .await;
    let run = start(&config(sink.port, serde_json::json!({})));
    let feeder = run.feed("h264_aac_spts.ts", 2000);
    assert!(wait_until(WAIT, || sink.accepted() >= 2 && sink.videos(1) >= 5).await);
    let second = sink.conn(1);
    let first_video = second
        .recs
        .iter()
        .find_map(|r| match r {
            Rec::Video(_, b) => Some(video_packet(b)),
            _ => None,
        })
        .unwrap();
    assert!(matches!(first_video, VideoPacket::SequenceStart { .. }));
    assert!(matches!(second.recs.first(), Some(Rec::Meta(_))));
    assert!(run.stats.reconnects.get() >= 1);
    assert!(run.stats.disconnects.get() >= 1);
    assert!(run.stats.connections.get() >= 2);
    feeder.abort();
    run.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unsupported_codecs_give_the_status_and_no_connection() {
    let sink = Sink::start(Behaviour::default()).await;
    let run = start(&config(sink.port, serde_json::json!({})));
    let feeder = run.feed("mpeg2_mp2_spts.ts", 2000);
    let status = run.status.clone();
    assert!(
        wait_until(WAIT, || matches!(
            &*status.borrow(),
            OutputStatus::UnsupportedCodec { reason } if reason.contains("MPEG-2")
        ))
        .await,
        "status {:?}",
        *status.borrow()
    );
    assert_eq!(run.stats.unsupported.get(), 1);
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(sink.accepted(), 0, "connected with an unsupported stream");
    feeder.abort();
    // A stream with fitting codecs recovers the output.
    let feeder = run.feed("h264_aac_spts.ts", 2000);
    assert!(wait_until(WAIT, || sink.accepted() == 1 && sink.videos(0) >= 5).await);
    assert_eq!(run.stats.unsupported.get(), 0);
    assert_eq!(*run.status.borrow(), OutputStatus::Running);
    feeder.abort();
    run.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_peer_that_does_not_read_is_closed_without_blocking_the_bus() {
    let sink = Sink::start(Behaviour {
        never_read: true,
        ..Behaviour::default()
    })
    .await;
    let run = start(&config(sink.port, serde_json::json!({})));
    // Much faster than the peer reads (it reads nothing).
    let feeder = run.feed("h264_aac_spts.ts", 80_000);
    assert!(
        wait_until(Duration::from_secs(40), || run.stats.slow_disconnects.get()
            >= 1)
        .await,
        "no slow-consumer disconnect: {:?} {:?}",
        run.stats.last_error(),
        *run.status.borrow()
    );
    // The bus is not held up: the feeder keeps sending (the task above returned in time)
    // and the output opens a new connection.
    assert!(wait_until(WAIT, || sink.accepted() >= 2).await);
    feeder.abort();
    run.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_publish_is_reported_without_the_key() {
    let sink = Sink::start(Behaviour {
        refuse: Some("no such stream"),
        ..Behaviour::default()
    })
    .await;
    let run = start(&config(sink.port, serde_json::json!({})));
    let feeder = run.feed("h264_aac_spts.ts", 2000);
    let status = run.status.clone();
    assert!(
        wait_until(WAIT, || matches!(
            &*status.borrow(),
            OutputStatus::Failed { .. }
        ))
        .await
    );
    let OutputStatus::Failed { reason } = status.borrow().clone() else {
        panic!()
    };
    assert!(reason.contains("NetStream.Publish.BadName"), "{reason}");
    assert!(
        !reason.contains("hunter2") && !reason.contains("push-key"),
        "{reason}"
    );
    let last = run.stats.last_error().unwrap();
    assert!(
        !last.contains("hunter2") && !last.contains("push-key"),
        "{last}"
    );
    // It tries again.
    assert!(wait_until(WAIT, || sink.accepted() >= 2).await);
    feeder.abort();
    run.stop().await;
}

#[test]
fn the_url_and_key_are_checked() {
    let build = |v: serde_json::Value| {
        RtmpOutputFactory::new("s", &serde_json::from_value(v).unwrap()).map(|_| ())
    };
    assert!(build(serde_json::json!({ "id": "o", "url": "rtmp://h/app", "key": "k" })).is_ok());
    assert!(build(serde_json::json!({ "id": "o", "url": "rtmp://h/app/name" })).is_ok());
    // A key and a stream name in the url are two stream names.
    assert!(
        build(serde_json::json!({ "id": "o", "url": "rtmp://h/app/name", "key": "k" })).is_err()
    );
    // Neither is no stream name.
    assert!(build(serde_json::json!({ "id": "o", "url": "rtmp://h/app" })).is_err());
    assert!(build(serde_json::json!({ "id": "o", "url": "http://h/app", "key": "k" })).is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scte35_cues_are_pushed_as_cue_points_when_ad_markers_is_set() {
    let sink = Sink::start(Behaviour::default()).await;
    let run = start(&config(
        sink.port,
        serde_json::json!({ "ad_markers": "cue_point" }),
    ));
    let feeder = run.feed("scte35_spts.ts", 1100);
    let cue_points = |i: usize| {
        sink.conn(i)
            .recs
            .iter()
            .filter(|r| matches!(r, Rec::Data(name, _) if name == "onCuePoint"))
            .count()
    };
    assert!(wait_until(WAIT, || sink.accepted() > 0 && cue_points(0) >= 1).await);
    let conn = sink.conn(0);
    let Some(Rec::Data(_, values)) = conn
        .recs
        .iter()
        .find(|r| matches!(r, Rec::Data(name, _) if name == "onCuePoint"))
    else {
        panic!("no cue point");
    };
    let Amf0Value::Object(object) = &values[0] else {
        panic!("{values:?}");
    };
    assert!(
        object
            .iter()
            .any(|(k, v)| k == "name" && *v == Amf0Value::string("scte35"))
    );
    assert!(run.stats.cue_points.get() >= 1);
    // Without `ad_markers` there are none.
    feeder.abort();
    run.stop().await;
    let sink = Sink::start(Behaviour::default()).await;
    let run = start(&config(sink.port, serde_json::json!({})));
    let feeder = run.feed("scte35_spts.ts", 1100);
    assert!(wait_until(WAIT, || sink.accepted() > 0 && sink.videos(0) >= 100).await);
    assert_eq!(
        sink.conn(0)
            .recs
            .iter()
            .filter(|r| matches!(r, Rec::Data(..)))
            .count(),
        0
    );
    feeder.abort();
    run.stop().await;
}

static GATE_NOW: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1_000);

fn gate_now() -> u64 {
    GATE_NOW.load(std::sync::atomic::Ordering::SeqCst)
}

/// Task 15.7: no publish while the gate is closed, a publish once it opens, and no frame
/// (and no new publish) after the gate's deadline passed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_gated_push_publishes_only_while_its_gate_is_open() {
    let sink = Sink::start(Behaviour::default()).await;
    let gates = gammity_core::gate::Gates::new(gate_now);
    let cell = gates.cell("news/push");
    let run = start_gated(
        &config(sink.port, serde_json::json!({})),
        gates.gate("news/push"),
    );
    let feeder = run.feed("h264_aac_spts.ts", 2000);
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(sink.accepted(), 0, "no publish while closed");
    cell.set_until(gate_now() + 60_000);
    assert!(wait_until(WAIT, || sink.accepted() == 1 && sink.videos(0) >= 5).await);
    GATE_NOW.fetch_add(120_000, std::sync::atomic::Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(600)).await;
    let frames = sink.videos(0);
    tokio::time::sleep(Duration::from_millis(1000)).await;
    assert_eq!(sink.videos(0), frames, "nothing after the deadline");
    assert_eq!(sink.accepted(), 1, "no new publish");
    assert_eq!(*run.status.borrow(), OutputStatus::Idle);
    feeder.abort();
    run.stop().await;
}

/// The sequence header OBU ffmpeg's libsvtav1 writes for 160x90.
const AV1_SEQ: [u8; 13] = [
    0x0a, 0x0b, 0x02, 0x00, 0x00, 0x05, 0x1d, 0xa7, 0xec, 0x80, 0x5f, 0x00, 0x08,
];

/// Ten seconds of AV1 (AOM start-code format, a key frame every second) and AAC, as
/// gammity's RTMP input muxes an AV1 publisher.
fn av1_aac_ts() -> Vec<u8> {
    use gammity_ts::av1;
    use gammity_ts::es_mux::{AacConfig, EsCodec, EsFrame, EsMuxer, adts};
    let aac = AacConfig::lc(48_000, 2).unwrap();
    let mut mux = EsMuxer::new(&[
        EsCodec::Av1 {
            descriptor: [0x81, 0x00, 0x0c, 0xC0],
        },
        EsCodec::Aac(aac),
    ])
    .unwrap();
    let mut out = Vec::new();
    for i in 0..250u64 {
        let key = i % 25 == 0;
        let mut tu = Vec::new();
        if key {
            tu.extend_from_slice(&AV1_SEQ);
        }
        let first = if key { 0x10 } else { 0x30 };
        av1::write_obu(&[av1::OBU_FRAME << 3], &[first, 1, 2, 3, 0], &mut tu);
        let mut payload = Vec::new();
        av1::to_start_code(&av1::parse_obus(&tu).unwrap(), &mut payload);
        let ts = 900_000 + i * 3600;
        mux.write(
            &EsFrame {
                track: 0,
                pts: ts,
                dts: ts,
                keyframe: key,
                data: &payload,
            },
            i * 3600,
            &mut out,
        );
        let mut a = Vec::new();
        adts(&aac, &[0x21; 40], &mut a);
        mux.write(
            &EsFrame {
                track: 1,
                pts: ts,
                dts: ts,
                keyframe: true,
                data: &a,
            },
            i * 3600,
            &mut out,
        );
    }
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn av1_is_pushed_as_enhanced_rtmp_after_announcing_it_in_connect() {
    let sink = Sink::start(Behaviour::default()).await;
    let run = start(&config(sink.port, serde_json::json!({})));
    let feeder = run.feed_bytes(av1_aac_ts(), 400);
    assert!(wait_until(WAIT, || sink.accepted() > 0 && sink.videos(0) >= 10).await);
    assert_eq!(*run.status.borrow(), OutputStatus::Running);
    let conn = sink.conn(0);
    assert_eq!(
        gammity_rtmp::amf0::object_get(&conn.connect, "fourCcList"),
        Some(&Amf0Value::StrictArray(vec![Amf0Value::string("av01")]))
    );
    let videos: Vec<VideoPacket> = conn
        .recs
        .iter()
        .filter_map(|r| match r {
            Rec::Video(_, body) => Some(video_packet(body)),
            _ => None,
        })
        .collect();
    let VideoPacket::SequenceStart {
        codec: VideoCodec::Av1,
        config,
    } = &videos[0]
    else {
        panic!("AV1 sequence start first: {:?}", videos[0]);
    };
    assert_eq!(&config[..4], &[0x81, 0x00, 0x0c, 0x00]);
    assert_eq!(&config[4..], &AV1_SEQ);
    assert!(matches!(
        &videos[1],
        VideoPacket::CodedFrames {
            codec: VideoCodec::Av1,
            frame_type: VideoFrameType::Key,
            composition_time_ms: 0,
            ..
        }
    ));
    feeder.abort();
    run.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_server_that_does_not_list_the_codec_is_refused_with_a_clear_error() {
    let sink = Sink::start(Behaviour {
        video_fourccs: Some(vec!["hvc1", "avc1"]),
        ..Behaviour::default()
    })
    .await;
    let run = start(&config(sink.port, serde_json::json!({})));
    let feeder = run.feed_bytes(av1_aac_ts(), 400);
    let status = run.status.clone();
    assert!(
        wait_until(WAIT, || matches!(
            &*status.borrow(),
            OutputStatus::Failed { .. }
        ))
        .await,
        "{:?}",
        *status.borrow()
    );
    let OutputStatus::Failed { reason } = status.borrow().clone() else {
        panic!()
    };
    assert!(
        reason.contains("the RTMP server does not accept AV1 (av01) video")
            && reason.contains("hvc1, avc1"),
        "{reason}"
    );
    assert_eq!(sink.videos(0), 0, "no media was sent");
    feeder.abort();
    run.stop().await;
}
