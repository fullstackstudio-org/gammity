//! Loopback tests for RTMP ingest: a test publisher built on `gammity-rtmp` publishes
//! generated H.264 and AAC to a real [`RtmpServer`]; the listener source must deliver TS that
//! the analyzer accepts without continuity errors.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use bytes::Bytes;
use common::{collect, registry, subscribe};
use gammity_config::model::RtmpInput;
use gammity_core::{AccessGate, Analyzer, AnalyzerHandle, SourceStatus};
use gammity_input::RtmpFactory;
use gammity_input::rtmp::{RtmpRegistry, RtmpServer, RtmpServerConfig, RtmpServerListener};
use gammity_rtmp::{
    AudioPacket, ClientRole, ClientSession, RtmpUrl, SessionEvent, VideoCodec, VideoFrameType,
    VideoPacket, session::ClientConfig,
};
use gammity_ts::packet::{TS_PACKET_SIZE, TsPacket};
use gammity_ts::psi::pmt::Pmt;
use gammity_ts::section::SectionAssembler;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const KEY: &str = "loopback-key-1";
const TIMEOUT: Duration = Duration::from_secs(10);

fn input() -> RtmpInput {
    serde_json::from_value(serde_json::json!({
        "id": "obs", "mode": "listener", "name": "test", "key": KEY
    }))
    .unwrap()
}

async fn server(registry: &RtmpRegistry) -> (RtmpServer, SocketAddr) {
    server_with(registry, 16, 8).await
}

async fn server_with(
    registry: &RtmpRegistry,
    max_connections: usize,
    max_connections_per_ip: usize,
) -> (RtmpServer, SocketAddr) {
    let server = RtmpServer::start(
        RtmpServerConfig {
            listeners: vec![RtmpServerListener {
                bind: "127.0.0.1:0".parse().unwrap(),
                tls: None,
            }],
            app: "live".into(),
            max_connections,
            max_connections_per_ip,
        },
        registry.clone(),
        AccessGate::default(),
    )
    .await;
    let addr = server.listeners()[0].local.expect("bound");
    (server, addr)
}

async fn wait_registered(registry: &RtmpRegistry, name: &str) {
    tokio::time::timeout(TIMEOUT, async {
        while !registry.snapshot().names.iter().any(|n| n.name == name) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("name registered");
}

/// A connected test publisher.
struct TestPublisher {
    socket: TcpStream,
    session: ClientSession,
}

enum Outcome {
    Publishing(Box<TestPublisher>),
    Rejected(String),
}

async fn connect(addr: SocketAddr, path: &str) -> Outcome {
    let url = RtmpUrl::parse(&format!("rtmp://{addr}/{path}")).unwrap();
    let mut session =
        ClientSession::new(ClientConfig::from_url(&url, ClientRole::Publish).unwrap()).unwrap();
    let mut socket = TcpStream::connect(addr).await.unwrap();
    let result = tokio::time::timeout(TIMEOUT, handshake(&mut socket, &mut session))
        .await
        .expect("handshake finished");
    match result {
        Ok(()) => Outcome::Publishing(Box::new(TestPublisher { socket, session })),
        Err(code) => Outcome::Rejected(code),
    }
}

/// Runs the client side until publishing starts (`Ok`) or the server refuses (the code).
async fn handshake(socket: &mut TcpStream, session: &mut ClientSession) -> Result<(), String> {
    let mut buf = vec![0u8; 16 * 1024];
    loop {
        let out = session.take_output();
        if !out.is_empty() {
            socket.write_all(&out).await.unwrap();
        }
        while let Some(event) = session.poll_event() {
            match event {
                SessionEvent::Publishing { .. } => return Ok(()),
                SessionEvent::Rejected { status } => return Err(status.code),
                _ => {}
            }
        }
        let n = socket.read(&mut buf).await.unwrap_or(0);
        if n == 0 {
            return Err("closed".into());
        }
        session.push(&buf[..n]).map_err(|e| e.to_string())?;
    }
}

impl TestPublisher {
    async fn flush(&mut self) {
        let out = self.session.take_output();
        if !out.is_empty() {
            self.socket.write_all(&out).await.unwrap();
        }
    }

    async fn video(&mut self, ts: u32, packet: &VideoPacket, enhanced: bool) {
        self.session
            .send_video(ts, &packet.to_vec(enhanced).unwrap())
            .unwrap();
        self.flush().await;
    }

    async fn audio(&mut self, ts: u32, packet: &AudioPacket) {
        self.session
            .send_audio(ts, &packet.to_vec().unwrap())
            .unwrap();
        self.flush().await;
    }
}

fn avcc() -> Bytes {
    Bytes::from_static(&[
        1, 66, 0, 30, 0xFF, 0xE1, 0, 4, 0x67, 66, 0, 30, 1, 0, 2, 0x68, 0xCE,
    ])
}

fn length_prefixed(nal: &[u8]) -> Bytes {
    let mut data = (nal.len() as u32).to_be_bytes().to_vec();
    data.extend_from_slice(nal);
    Bytes::from(data)
}

/// Publishes `seconds` of 25 fps video (a keyframe every second, B-frame-like composition
/// offsets) and 48 kHz AAC as fast as the socket takes it.
async fn publish_media(p: &mut TestPublisher, seconds: u32) {
    p.video(
        0,
        &VideoPacket::SequenceStart {
            codec: VideoCodec::Avc,
            config: avcc(),
        },
        false,
    )
    .await;
    p.audio(
        0,
        &AudioPacket::AacSequenceHeader(Bytes::from_static(&[0x11, 0x90])),
    )
    .await;
    let mut audio_ms = 0.0f64;
    for i in 0..seconds * 25 {
        let ts = i * 40;
        let key = i % 25 == 0;
        let nal: Vec<u8> = if key {
            [&[0x65u8][..], &[0xAB; 3000][..]].concat()
        } else {
            [&[0x41u8][..], &[0xCD; 800][..]].concat()
        };
        p.video(
            ts,
            &VideoPacket::CodedFrames {
                codec: VideoCodec::Avc,
                frame_type: if key {
                    VideoFrameType::Key
                } else {
                    VideoFrameType::Inter
                },
                composition_time_ms: 80,
                data: length_prefixed(&nal),
            },
            false,
        )
        .await;
        while audio_ms < f64::from(ts + 40) {
            p.audio(
                audio_ms as u32,
                &AudioPacket::AacRaw(Bytes::from_static(&[0x21; 180])),
            )
            .await;
            audio_ms += 1024.0 * 1000.0 / 48_000.0;
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn published_h264_aac_becomes_clean_ts() {
    let rtmp = RtmpRegistry::default();
    let sources = registry();
    let factory = RtmpFactory::new("s1", &input(), &rtmp).unwrap();
    let mut sub = subscribe(&sources, factory);
    wait_registered(&rtmp, "test").await;
    assert!(matches!(
        &*sub.status().borrow(),
        SourceStatus::Failed { reason } if reason == "waiting for publisher"
    ));
    let (server, addr) = server(&rtmp).await;

    let Outcome::Publishing(mut publisher) = connect(addr, &format!("live/test?key={KEY}")).await
    else {
        panic!("publish refused");
    };
    let snapshot = rtmp.snapshot();
    assert_eq!(snapshot.publishers.len(), 1);
    assert_eq!(snapshot.publishers[0].input, "obs");
    let started = Instant::now();
    publish_media(&mut publisher, 3).await;
    // The source paces the media: three seconds of it take about three seconds.
    let (ts, first, last) = collect(&mut sub, 4 << 20, Duration::from_millis(3600)).await;
    let (first, last) = (first.unwrap(), last.unwrap());
    assert!(
        last.duration_since(first) >= Duration::from_millis(2500),
        "paced over {:?}",
        last.duration_since(first)
    );
    assert!(started.elapsed() < Duration::from_secs(8));
    assert_eq!(*sub.status().borrow(), SourceStatus::Running);

    let handle = AnalyzerHandle::new();
    let mut analyzer = Analyzer::new(handle.clone());
    analyzer.feed(&ts, tokio::time::Instant::now());
    assert!(handle.packets() > 500, "{} packets", handle.packets());
    assert_eq!(handle.cc_errors(), 0, "continuity errors");

    // One program with H.264 and AAC.
    let mut pmt = None;
    let mut asm = SectionAssembler::new();
    for raw in ts.as_chunks::<TS_PACKET_SIZE>().0 {
        let p = TsPacket::new(raw);
        if p.pid() == 0x1000 {
            asm.push(&p, |s| pmt = Pmt::parse(s).ok());
        }
    }
    let types: Vec<u8> = pmt
        .expect("PMT")
        .streams
        .iter()
        .map(|s| s.stream_type)
        .collect();
    assert_eq!(types, [0x1B, 0x0F]);
    let stats = rtmp.snapshot().publishers[0].stats.clone();
    assert_eq!(stats.video_codec(), Some("h264"));
    assert_eq!(stats.audio_codec(), Some("aac"));
    assert_eq!(stats.video_frames.get(), 75);
    assert_eq!(stats.dropped_frames.get(), 0);

    // A second publisher is refused while the first is connected.
    match connect(addr, &format!("live/test?key={KEY}")).await {
        Outcome::Rejected(code) => assert_eq!(code, "NetStream.Publish.BadName"),
        Outcome::Publishing(_) => panic!("second publisher admitted"),
    }

    // The publisher leaves: the input waits for the next one.
    drop(publisher);
    tokio::time::timeout(TIMEOUT, async {
        while rtmp.publisher_count() > 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("publisher gone");
    server.stop().await;
}

#[tokio::test]
async fn wrong_key_unknown_name_and_application_are_refused() {
    let rtmp = RtmpRegistry::default();
    let sources = registry();
    let _sub = subscribe(&sources, RtmpFactory::new("s1", &input(), &rtmp).unwrap());
    wait_registered(&rtmp, "test").await;
    let (server, addr) = server(&rtmp).await;
    for (path, code) in [
        ("live/test?key=nope", "NetStream.Publish.Unauthorized"),
        ("live/test", "NetStream.Publish.Unauthorized"),
        // An unknown name is refused like a wrong key, so names cannot be probed.
        ("live/other?key=x", "NetStream.Publish.Unauthorized"),
        ("other/test?key=x", "NetConnection.Connect.Rejected"),
    ] {
        match connect(addr, path).await {
            Outcome::Rejected(got) => assert_eq!(got, code, "{path}"),
            Outcome::Publishing(_) => panic!("{path} admitted"),
        }
    }
    assert_eq!(rtmp.publisher_count(), 0);
    server.stop().await;
    // A stopped server does not accept any more.
    assert!(TcpStream::connect(addr).await.is_err());
}

#[tokio::test]
async fn a_silent_connection_is_dropped_after_the_admission_timeout() {
    let rtmp = RtmpRegistry::default();
    let (server, addr) = server(&rtmp).await;
    let mut socket = TcpStream::connect(addr).await.unwrap();
    // Say nothing: the server closes the connection within the admission timeout.
    let mut buf = [0u8; 16];
    let read = tokio::time::timeout(Duration::from_secs(12), socket.read(&mut buf))
        .await
        .expect("closed by the server");
    assert!(matches!(read, Ok(0) | Err(_)));
    server.stop().await;
}

#[tokio::test]
async fn repeated_failed_publishes_back_off() {
    let rtmp = RtmpRegistry::default();
    let sources = registry();
    let _sub = subscribe(&sources, RtmpFactory::new("s1", &input(), &rtmp).unwrap());
    wait_registered(&rtmp, "test").await;
    let (server, addr) = server(&rtmp).await;
    for i in 0..gammity_input::rtmp::MAX_FAILED_PUBLISHES {
        let path = if i % 2 == 0 {
            "live/test?key=guess".to_owned()
        } else {
            format!("live/nope{i}?key=x")
        };
        match connect(addr, &path).await {
            Outcome::Rejected(code) => assert_eq!(code, "NetStream.Publish.Unauthorized"),
            Outcome::Publishing(_) => panic!("{path} admitted"),
        }
    }
    // The right key is refused too while the address backs off, the same way.
    match connect(addr, &format!("live/test?key={KEY}")).await {
        Outcome::Rejected(code) => assert_eq!(code, "NetStream.Publish.Unauthorized"),
        Outcome::Publishing(_) => panic!("admitted during the backoff"),
    }
    assert_eq!(rtmp.publisher_count(), 0);
    server.stop().await;
}

/// Whether the server closes `socket` (refused) rather than keeping it open (taken into
/// admission).
async fn closed_by_server(socket: &mut TcpStream) -> bool {
    let mut buf = [0u8; 64];
    matches!(
        tokio::time::timeout(Duration::from_millis(500), socket.read(&mut buf)).await,
        Ok(Ok(0) | Err(_))
    )
}

/// Opens `want` connections that stay open; panics if one is refused.
async fn hold(addr: SocketAddr, want: usize) -> Vec<TcpStream> {
    let mut held = Vec::new();
    for _ in 0..want {
        let mut s = TcpStream::connect(addr).await.unwrap();
        assert!(!closed_by_server(&mut s).await, "refused too early");
        held.push(s);
    }
    held
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn connections_in_admission_do_not_lock_out_admitted_publishers() {
    let rtmp = RtmpRegistry::default();
    let sources = registry();
    let _sub = subscribe(&sources, RtmpFactory::new("s1", &input(), &rtmp).unwrap());
    wait_registered(&rtmp, "test").await;
    // 4 connections, 2 of them in admission at most.
    let (server, addr) = server_with(&rtmp, 4, 8).await;
    let idle = hold(addr, 2).await;
    let mut third = TcpStream::connect(addr).await.unwrap();
    assert!(
        closed_by_server(&mut third).await,
        "a third connection in admission"
    );
    drop(idle);
    // A publisher gets in once the idle connections are gone ...
    let deadline = Instant::now() + TIMEOUT;
    let publisher = loop {
        match connect(addr, &format!("live/test?key={KEY}")).await {
            Outcome::Publishing(p) => break p,
            Outcome::Rejected(code) => {
                assert!(Instant::now() < deadline, "never admitted: {code}");
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    };
    // ... and gives its admission slot back: two connections fit in admission next to it,
    // a third does not.
    let idle = hold(addr, 2).await;
    let mut extra = TcpStream::connect(addr).await.unwrap();
    assert!(closed_by_server(&mut extra).await, "admission is full");
    assert_eq!(rtmp.publisher_count(), 1);
    drop((idle, publisher));
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn connections_per_address_are_limited() {
    let rtmp = RtmpRegistry::default();
    let (server, addr) = server_with(&rtmp, 16, 2).await;
    let held = hold(addr, 2).await;
    let mut third = TcpStream::connect(addr).await.unwrap();
    assert!(closed_by_server(&mut third).await, "per address");
    drop(held);
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let mut s = TcpStream::connect(addr).await.unwrap();
        if !closed_by_server(&mut s).await {
            break;
        }
        assert!(Instant::now() < deadline, "slots never released");
    }
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_publish_on_the_same_connection_is_refused() {
    use gammity_rtmp::{ChunkWriter, Command, message_type};
    let rtmp = RtmpRegistry::default();
    let sources = registry();
    let mut sub = subscribe(&sources, RtmpFactory::new("s1", &input(), &rtmp).unwrap());
    wait_registered(&rtmp, "test").await;
    let (server, addr) = server(&rtmp).await;
    let Outcome::Publishing(publisher) = connect(addr, &format!("live/test?key={KEY}")).await
    else {
        panic!("publish refused");
    };
    let TestPublisher {
        mut socket,
        mut session,
    } = *publisher;
    // createStream and a publish on the new stream, written on chunk streams the session
    // does not use (fresh headers) and small enough for one chunk.
    let mut w = ChunkWriter::new();
    let mut raw = Vec::new();
    let create = Command::CreateStream {
        transaction_id: 90.0,
    };
    w.write_parts(
        10,
        0,
        message_type::COMMAND_AMF0,
        0,
        &create.encode(),
        &mut raw,
    )
    .unwrap();
    let publish = Command::Publish {
        transaction_id: 91.0,
        name: format!("test?key={KEY}"),
        publish_type: "live".into(),
    };
    w.write_parts(
        11,
        0,
        message_type::COMMAND_AMF0,
        2,
        &publish.encode(),
        &mut raw,
    )
    .unwrap();
    socket.write_all(&raw).await.unwrap();
    // The server answers BadName on stream 2 ...
    let mut buf = vec![0u8; 16 * 1024];
    let code = tokio::time::timeout(TIMEOUT, async {
        loop {
            let n = socket.read(&mut buf).await.unwrap();
            assert!(n > 0, "closed");
            session.push(&buf[..n]).unwrap();
            while let Some(ev) = session.poll_event() {
                if let SessionEvent::Status {
                    stream_id: 2,
                    status,
                } = ev
                {
                    return status.code;
                }
            }
        }
    })
    .await
    .expect("an answer to the second publish");
    assert_eq!(code, "NetStream.Publish.BadName");
    // ... and keeps serving the first publish (the client session counts itself failed
    // after the error, so the media goes out through the plain writer, in small messages).
    let mut raw = Vec::new();
    let header = VideoPacket::SequenceStart {
        codec: VideoCodec::Avc,
        config: avcc(),
    }
    .to_vec(false)
    .unwrap();
    w.write_parts(12, 0, message_type::VIDEO, 1, &header, &mut raw)
        .unwrap();
    for i in 0..50u32 {
        let key = i % 25 == 0;
        let nal: Vec<u8> = if key {
            vec![0x65, 1, 2, 3]
        } else {
            vec![0x41, 4, 5]
        };
        let frame = VideoPacket::CodedFrames {
            codec: VideoCodec::Avc,
            frame_type: if key {
                VideoFrameType::Key
            } else {
                VideoFrameType::Inter
            },
            composition_time_ms: 0,
            data: length_prefixed(&nal),
        }
        .to_vec(false)
        .unwrap();
        w.write_parts(12, i * 40, message_type::VIDEO, 1, &frame, &mut raw)
            .unwrap();
    }
    socket.write_all(&raw).await.unwrap();
    let (ts, _, _) = collect(&mut sub, 1 << 20, Duration::from_secs(4)).await;
    assert!(!ts.is_empty(), "media after the refused second publish");
    assert_eq!(rtmp.publisher_count(), 1);
    drop(socket);
    server.stop().await;
}
