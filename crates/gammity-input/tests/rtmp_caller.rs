//! Loopback tests for the RTMP caller input (task 9.3): a test server built on `gammity-rtmp`
//! answers `connect`, `createStream` and `play` and sends H.264 and AAC; the caller source
//! must turn it into TS that the analyzer accepts, reconnect when the server goes away and
//! fail when the server stays silent or refuses the play.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use bytes::Bytes;
use common::{collect, registry, subscribe};
use gammity_config::model::RtmpInput;
use gammity_core::{Analyzer, AnalyzerHandle, SourceStatus};
use gammity_input::RtmpCallerFactory;
use gammity_rtmp::control::BandwidthLimit;
use gammity_rtmp::message_type;
use gammity_rtmp::{
    Amf0Value, AudioPacket, ChunkReader, ChunkWriter, Command, ControlMessage, ServerHandshake,
    UserControlEvent, VideoCodec, VideoFrameType, VideoPacket,
};
use gammity_ts::packet::TS_PACKET_SIZE;
use gammity_ts::packet::TsPacket;
use gammity_ts::psi::pmt::Pmt;
use gammity_ts::section::SectionAssembler;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const SECRET: &str = "caller-secret-key";
const TIMEOUT: Duration = Duration::from_secs(10);

/// What the test server does after it accepted a play.
#[derive(Clone)]
struct Script {
    /// Seconds of 25 fps media to send (sent as fast as the socket takes it).
    media_seconds: u32,
    /// Refuse the play with this status code instead.
    refuse: Option<&'static str>,
    /// Close the connection after the media (else stay silent).
    close_after: bool,
    /// Refuse a play whose name does not contain this (a rotated key).
    require: Option<&'static str>,
}

struct TestServer {
    port: u16,
    connections: Arc<AtomicUsize>,
    names: Arc<std::sync::Mutex<Vec<String>>>,
}

impl TestServer {
    async fn start(script: Script) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let connections = Arc::new(AtomicUsize::new(0));
        let names = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (c, n) = (Arc::clone(&connections), Arc::clone(&names));
        tokio::spawn(async move {
            loop {
                let Ok((socket, _)) = listener.accept().await else {
                    return;
                };
                c.fetch_add(1, Ordering::SeqCst);
                let (script, names) = (script.clone(), Arc::clone(&n));
                tokio::spawn(async move {
                    let _ = serve(socket, script, names).await;
                });
            }
        });
        Self {
            port,
            connections,
            names,
        }
    }

    fn connections(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }
}

fn command(writer: &mut ChunkWriter, out: &mut Vec<u8>, stream_id: u32, cmd: &Command) {
    writer
        .write_parts(
            3,
            0,
            message_type::COMMAND_AMF0,
            stream_id,
            &cmd.encode(),
            out,
        )
        .unwrap();
}

fn control(writer: &mut ChunkWriter, out: &mut Vec<u8>, msg: &ControlMessage) {
    let (type_id, payload) = msg.encode();
    writer.write_parts(2, 0, type_id, 0, &payload, out).unwrap();
}

fn on_status(code: &str, level: &str, description: &str) -> Command {
    Command::on_status(level, code, description)
}

async fn serve(
    mut socket: TcpStream,
    script: Script,
    names: Arc<std::sync::Mutex<Vec<String>>>,
) -> Result<(), std::io::Error> {
    let mut handshake = ServerHandshake::new(0, 7);
    let mut reader = ChunkReader::new();
    let mut writer = ChunkWriter::new();
    let mut buf = vec![0u8; 16 * 1024];
    let mut out = Vec::new();
    let mut done = false;
    loop {
        let n = socket.read(&mut buf).await?;
        if n == 0 {
            return Ok(());
        }
        if done {
            reader.push(&buf[..n]);
        } else if let Ok(gammity_rtmp::HandshakeStatus::Done { remaining }) =
            handshake.push(&buf[..n], &mut out)
        {
            done = true;
            reader.push(&remaining);
        }
        while let Some(msg) = reader.next_message().unwrap() {
            if msg.type_id != message_type::COMMAND_AMF0 {
                continue;
            }
            match Command::decode_message(msg.type_id, &msg.payload).unwrap() {
                Command::Connect { transaction_id, .. } => {
                    control(
                        &mut writer,
                        &mut out,
                        &ControlMessage::WindowAckSize(2_500_000),
                    );
                    control(
                        &mut writer,
                        &mut out,
                        &ControlMessage::SetPeerBandwidth {
                            window: 2_500_000,
                            limit: BandwidthLimit::Dynamic,
                        },
                    );
                    writer.set_chunk_size(4096, &mut out).unwrap();
                    command(
                        &mut writer,
                        &mut out,
                        0,
                        &Command::Result {
                            transaction_id,
                            command_object: Amf0Value::Null,
                            args: vec![Amf0Value::Object(vec![(
                                "code".into(),
                                Amf0Value::string("NetConnection.Connect.Success"),
                            )])],
                        },
                    );
                }
                Command::CreateStream { transaction_id } => command(
                    &mut writer,
                    &mut out,
                    0,
                    &Command::Result {
                        transaction_id,
                        command_object: Amf0Value::Null,
                        args: vec![Amf0Value::Number(1.0)],
                    },
                ),
                Command::Play { name, .. } => {
                    names.lock().unwrap().push(name.clone());
                    let refuse = script.refuse.or_else(|| {
                        script
                            .require
                            .filter(|k| !name.contains(k))
                            .map(|_| "NetStream.Play.Forbidden")
                    });
                    if let Some(code) = refuse {
                        // Servers like to repeat the name; the caller must not.
                        let description = format!("no such stream: {name}");
                        command(
                            &mut writer,
                            &mut out,
                            1,
                            &on_status(code, "error", &description),
                        );
                        socket.write_all(&std::mem::take(&mut out)).await?;
                        continue;
                    }
                    control(
                        &mut writer,
                        &mut out,
                        &ControlMessage::UserControl(UserControlEvent::StreamBegin(1)),
                    );
                    command(
                        &mut writer,
                        &mut out,
                        1,
                        &on_status("NetStream.Play.Start", "status", "started"),
                    );
                    socket.write_all(&std::mem::take(&mut out)).await?;
                    send_media(&mut socket, &mut writer, script.media_seconds).await?;
                    if script.close_after {
                        return Ok(());
                    }
                }
                _ => {}
            }
        }
        if !out.is_empty() {
            socket.write_all(&std::mem::take(&mut out)).await?;
        }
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

async fn send_media(
    socket: &mut TcpStream,
    writer: &mut ChunkWriter,
    seconds: u32,
) -> Result<(), std::io::Error> {
    let mut out = Vec::new();
    let video = |writer: &mut ChunkWriter, out: &mut Vec<u8>, ts: u32, p: &VideoPacket| {
        writer
            .write_parts(
                6,
                ts,
                message_type::VIDEO,
                1,
                &p.to_vec(false).unwrap(),
                out,
            )
            .unwrap();
    };
    let audio = |writer: &mut ChunkWriter, out: &mut Vec<u8>, ts: u32, p: &AudioPacket| {
        writer
            .write_parts(4, ts, message_type::AUDIO, 1, &p.to_vec().unwrap(), out)
            .unwrap();
    };
    video(
        writer,
        &mut out,
        0,
        &VideoPacket::SequenceStart {
            codec: VideoCodec::Avc,
            config: avcc(),
        },
    );
    audio(
        writer,
        &mut out,
        0,
        &AudioPacket::AacSequenceHeader(Bytes::from_static(&[0x11, 0x90])),
    );
    let mut audio_ms = 0.0f64;
    for i in 0..seconds * 25 {
        let ts = i * 40;
        let key = i % 25 == 0;
        let nal: Vec<u8> = if key {
            [&[0x65u8][..], &[0xAB; 3000][..]].concat()
        } else {
            [&[0x41u8][..], &[0xCD; 800][..]].concat()
        };
        video(
            writer,
            &mut out,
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
        );
        while audio_ms < f64::from(ts + 40) {
            audio(
                writer,
                &mut out,
                audio_ms as u32,
                &AudioPacket::AacRaw(Bytes::from_static(&[0x21; 180])),
            );
            audio_ms += 1024.0 * 1000.0 / 48_000.0;
        }
        socket.write_all(&std::mem::take(&mut out)).await?;
    }
    socket.write_all(&out).await
}

fn input(port: u16, timeout_s: Option<u32>) -> RtmpInput {
    let mut v = serde_json::json!({
        "id": "pull", "mode": "caller",
        "url": format!("rtmp://127.0.0.1:{port}/live/test?key={SECRET}"),
    });
    if let Some(t) = timeout_s {
        v["timeout_s"] = t.into();
    }
    serde_json::from_value(v).unwrap()
}

async fn wait_for(what: &str, mut cond: impl FnMut() -> bool) {
    tokio::time::timeout(TIMEOUT, async {
        while !cond() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pulled_h264_aac_becomes_clean_ts() {
    let server = TestServer::start(Script {
        media_seconds: 3,
        refuse: None,
        close_after: false,
        require: None,
    })
    .await;
    let factory = RtmpCallerFactory::new(&input(server.port, None)).unwrap();
    // The key is in neither the identity shown to people nor the debug output.
    assert!(!factory_key(&factory).contains(SECRET));
    let sources = registry();
    let mut sub = subscribe(&sources, factory);
    let (ts, first, last) = collect(&mut sub, 4 << 20, Duration::from_millis(3800)).await;
    assert!(last.unwrap().duration_since(first.unwrap()) >= Duration::from_millis(2500));
    assert_eq!(*sub.status().borrow(), SourceStatus::Running);

    let handle = AnalyzerHandle::new();
    let mut analyzer = Analyzer::new(handle.clone());
    analyzer.feed(&ts, tokio::time::Instant::now());
    assert!(handle.packets() > 500, "{} packets", handle.packets());
    assert_eq!(handle.cc_errors(), 0, "continuity errors");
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
    // The server saw the stream name with its query.
    assert_eq!(
        server.names.lock().unwrap().first().map(String::as_str),
        Some(format!("test?key={SECRET}").as_str())
    );
}

fn factory_key(f: &RtmpCallerFactory) -> String {
    use gammity_core::SourceFactory;
    let key = f.key();
    format!("{key} {key:?}")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reconnects_after_the_server_closes_the_connection() {
    let server = TestServer::start(Script {
        media_seconds: 1,
        refuse: None,
        close_after: true,
        require: None,
    })
    .await;
    let factory = RtmpCallerFactory::new(&input(server.port, None)).unwrap();
    let stats = factory.stats();
    let sources = registry();
    let mut sub = subscribe(&sources, factory);
    let (_, _, _) = collect(&mut sub, 100 * 1316, Duration::from_secs(5)).await;
    // The first connection is closed by the server; the source retries after its backoff
    // and gets media again.
    wait_for("a second connection", || server.connections() >= 2).await;
    wait_for("media on the second connection", || {
        stats.sessions.get() >= 2 && stats.bytes.get() > 2 * 20_000
    })
    .await;
    assert!(stats.disconnects.get() >= 1);
    assert!(stats.attempts.get() >= 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_silent_server_fails_the_input_after_the_timeout() {
    let server = TestServer::start(Script {
        media_seconds: 0,
        refuse: None,
        close_after: false,
        require: None,
    })
    .await;
    let factory = RtmpCallerFactory::new(&input(server.port, Some(1))).unwrap();
    let sources = registry();
    let sub = subscribe(&sources, factory);
    let mut status = sub.status();
    let reason = tokio::time::timeout(TIMEOUT, async {
        loop {
            if let SourceStatus::Failed { reason } = status.borrow_and_update().clone() {
                return reason;
            }
            status.changed().await.unwrap();
        }
    })
    .await
    .expect("input failed");
    assert!(reason.contains("no media"), "{reason}");
    assert!(!reason.contains(SECRET));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_play_is_reported_without_the_key() {
    let server = TestServer::start(Script {
        media_seconds: 0,
        refuse: Some("NetStream.Play.StreamNotFound"),
        close_after: false,
        require: None,
    })
    .await;
    let factory = RtmpCallerFactory::new(&input(server.port, None)).unwrap();
    let sources = registry();
    let sub = subscribe(&sources, factory);
    let mut status = sub.status();
    let reason = tokio::time::timeout(TIMEOUT, async {
        loop {
            if let SourceStatus::Failed { reason } = status.borrow_and_update().clone() {
                return reason;
            }
            status.changed().await.unwrap();
        }
    })
    .await
    .expect("input failed");
    assert!(reason.contains("NetStream.Play.StreamNotFound"), "{reason}");
    assert!(!reason.contains(SECRET), "{reason}");
}

#[test]
fn bad_urls_are_refused() {
    for url in [
        "http://h/app/s",
        "rtmp://h/app",
        "rtmp://h",
        "rtmp://:1935/app/s",
    ] {
        let input: RtmpInput =
            serde_json::from_value(serde_json::json!({ "id": "i", "mode": "caller", "url": url }))
                .unwrap();
        assert!(RtmpCallerFactory::new(&input).is_err(), "{url}");
    }
    let listener: RtmpInput =
        serde_json::from_value(serde_json::json!({ "id": "i", "mode": "listener", "key": "k" }))
            .unwrap();
    assert!(RtmpCallerFactory::new(&listener).is_err());
}

fn bound_input() -> gammity_config::model::Input {
    serde_json::from_value(serde_json::json!({
        "type": "rtmp", "id": "pull", "mode": "caller",
        // Never contacted: the hook gives the address.
        "url": "rtmp://192.0.2.1:9/configured/none",
        "resolve": { "hook": "provider" }
    }))
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn resolve_gives_address_name_and_key_and_a_refusal_asks_again() {
    let server = TestServer::start(Script {
        media_seconds: 3,
        refuse: None,
        close_after: false,
        require: Some("key-two"),
    })
    .await;
    let url = format!("rtmp://127.0.0.1:{}/live", server.port);
    let resolver = common::Scripted::new(move |n| {
        common::target(
            &url,
            gammity_core::ResolvedCredentials {
                name: Some("test".into()),
                key: Some(if n == 0 { "key-one" } else { "key-two" }.into()),
                ..Default::default()
            },
            true,
        )
    });
    let factory = common::bound(&bound_input(), Arc::clone(&resolver));
    let sources = registry();
    let mut sub = common::subscribe_arc(&sources, &factory);
    let (data, _, _) = collect(&mut sub, 188 * 100, TIMEOUT).await;
    assert!(
        data.len() >= 188 * 100,
        "no media through the resolved address"
    );
    assert_eq!(
        resolver.reasons(),
        [
            gammity_core::ResolveReason::Start,
            gammity_core::ResolveReason::Rejected
        ]
    );
    assert_eq!(
        *server.names.lock().unwrap(),
        ["test?key-one", "test?key-two"]
    );
    assert!(!factory.key().as_str().contains("key-"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_resolved_address_the_guard_refuses_is_never_connected() {
    let server = TestServer::start(Script {
        media_seconds: 1,
        refuse: None,
        close_after: false,
        require: None,
    })
    .await;
    let url = format!("rtmp://localhost:{}/live/test", server.port);
    let resolver = common::Scripted::new(move |_| {
        common::target(&url, gammity_core::ResolvedCredentials::default(), false)
    });
    let factory = common::bound(&bound_input(), resolver);
    let sources = registry();
    let sub = common::subscribe_arc(&sources, &factory);
    let reason = common::failed_reason(&sub).await;
    assert!(reason.contains("address not allowed"), "{reason}");
    assert_eq!(server.connections(), 0);
}
