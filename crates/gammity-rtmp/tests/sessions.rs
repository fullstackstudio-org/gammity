//! Session tests against byte sequences recorded from ffmpeg and against each other.
//!
//! The fixtures were recorded on the test VM with a recording TCP proxy between two ffmpeg
//! processes on loopback (generated media: `testsrc` 160x90 at 10 fps, `sine` 440 Hz, 1.5 s,
//! H.264 + AAC):
//!
//! - `publish_*`: `ffmpeg ... -f flv rtmp://127.0.0.1:19350/live/test` publishing to an
//!   `ffmpeg -listen 1` server.
//! - `play_*`: `ffmpeg -i rtmp://127.0.0.1:19350/live/test` playing from an
//!   `ffmpeg -listen 1 ... -f flv` server.
//!
//! `*_client_to_server.bin` holds the client's bytes, `*_server_to_client.bin` the server's.

use bytes::Bytes;
use gammity_rtmp::command::Status;
use gammity_rtmp::control::BandwidthLimit;
use gammity_rtmp::handshake::HANDSHAKE_SIZE;
use gammity_rtmp::session::{CODE_PUBLISH_BAD_NAME, CODE_PUBLISH_UNAUTHORIZED};
use gammity_rtmp::*;
use proptest::prelude::*;

const PUBLISH_C2S: &[u8] = include_bytes!("fixtures/publish_client_to_server.bin");
const PUBLISH_S2C: &[u8] = include_bytes!("fixtures/publish_server_to_client.bin");
const PLAY_S2C: &[u8] = include_bytes!("fixtures/play_server_to_client.bin");

/// Number of audio and video messages in the recorded sessions.
const FIXTURE_AUDIO: usize = 67;
const FIXTURE_VIDEO: usize = 17;

fn messages(bytes: &[u8]) -> Vec<Message> {
    let mut r = ChunkReader::new();
    r.push(bytes);
    let mut out = Vec::new();
    while let Some(m) = r.next_message().expect("valid chunk stream") {
        out.push(m);
    }
    assert_eq!(r.buffered(), 0, "trailing bytes");
    out
}

fn commands(bytes: &[u8]) -> Vec<(u32, Command)> {
    messages(bytes)
        .into_iter()
        .filter(|m| m.type_id == message_type::COMMAND_AMF0)
        .map(|m| {
            (
                m.stream_id,
                Command::decode_message(m.type_id, &m.payload).expect("command"),
            )
        })
        .collect()
}

#[derive(Default)]
struct Collected {
    events: Vec<SessionEvent>,
    audio: Vec<Media>,
    video: Vec<Media>,
}

impl Collected {
    fn take(&mut self, ev: SessionEvent) {
        match ev {
            SessionEvent::Media(m) if m.kind == MediaKind::Audio => self.audio.push(m),
            SessionEvent::Media(m) => self.video.push(m),
            other => self.events.push(other),
        }
    }
}

/// Feeds the recorded ffmpeg publish into a server session in pieces of `piece` bytes,
/// accepting connect and publish as they come.
fn run_server_on_fixture(piece: usize) -> (Collected, Vec<u8>) {
    let mut server = ServerSession::new(ServerConfig::default());
    let mut got = Collected::default();
    let mut out = Vec::new();
    for part in PUBLISH_C2S.chunks(piece) {
        server.push(part).expect("valid publish");
        while let Some(ev) = server.poll_event() {
            match &ev {
                SessionEvent::ConnectRequest { .. } => server.accept_connect().expect("accept"),
                SessionEvent::PublishRequest { stream_id, .. } => {
                    server.accept_publish(*stream_id).expect("accept")
                }
                _ => {}
            }
            got.take(ev);
        }
        out.extend(server.take_output());
    }
    (got, out)
}

#[test]
fn server_parses_recorded_ffmpeg_publish() {
    for piece in [1usize, 7, 1000, 4096, PUBLISH_C2S.len()] {
        let (got, out) = run_server_on_fixture(piece);

        let SessionEvent::ConnectRequest { app, tc_url, .. } = &got.events[0] else {
            panic!("expected connect first, got {:?}", got.events[0]);
        };
        assert_eq!(app, "live");
        assert_eq!(tc_url.as_deref(), Some("rtmp://127.0.0.1:19350/live"));
        assert_eq!(
            got.events[1],
            SessionEvent::PublishRequest {
                stream_id: 1,
                name: "test".into(),
                publish_type: "live".into(),
            }
        );
        let SessionEvent::Metadata { stream_id, value } = &got.events[2] else {
            panic!("expected metadata, got {:?}", got.events[2]);
        };
        assert_eq!(*stream_id, 1);
        assert_eq!(
            value.get("width").and_then(Amf0Value::as_number),
            Some(160.0)
        );
        assert_eq!(
            value.get("height").and_then(Amf0Value::as_number),
            Some(90.0)
        );
        assert_eq!(got.events[3], SessionEvent::StreamEnded { stream_id: 1 });
        assert_eq!(got.events.len(), 4);

        assert_eq!(got.audio.len(), FIXTURE_AUDIO);
        assert_eq!(got.video.len(), FIXTURE_VIDEO);
        assert!(matches!(
            AudioPacket::parse(&got.audio[0].data),
            Ok(AudioPacket::AacSequenceHeader(asc)) if asc.len() >= 2
        ));
        assert!(
            got.audio[1..]
                .iter()
                .all(|m| matches!(AudioPacket::parse(&m.data), Ok(AudioPacket::AacRaw(_))))
        );
        assert!(matches!(
            VideoPacket::parse(&got.video[0].data),
            Ok(VideoPacket::SequenceStart { codec: VideoCodec::Avc, config }) if config[0] == 1
        ));
        let frames: Vec<VideoPacket> = got.video[1..]
            .iter()
            .map(|m| VideoPacket::parse(&m.data).expect("video"))
            .collect();
        assert!(matches!(
            frames[0],
            VideoPacket::CodedFrames {
                frame_type: VideoFrameType::Key,
                ..
            }
        ));
        let coded = frames
            .iter()
            .filter(|f| matches!(f, VideoPacket::CodedFrames { .. }))
            .count();
        assert_eq!(coded, 15, "1.5 s at 10 fps");
        assert!(matches!(
            frames.last(),
            Some(VideoPacket::SequenceEnd {
                codec: VideoCodec::Avc
            })
        ));
        // Video timestamps advance by 100 ms per frame.
        assert_eq!(got.video[2].timestamp_ms - got.video[1].timestamp_ms, 100);

        // Our answers: S0+S1+S2, then the command responses.
        assert_eq!(out[0], 3);
        let answers = commands(&out[1 + 2 * HANDSHAKE_SIZE..]);
        let names: Vec<(&str, f64)> = answers
            .iter()
            .map(|(_, c)| (c.name(), c.transaction_id()))
            .collect();
        assert_eq!(
            names,
            vec![
                ("_result", 1.0),
                ("_result", 2.0),
                ("_result", 3.0),
                ("_result", 4.0),
                ("onStatus", 0.0),
            ]
        );
        assert_eq!(
            answers[0].1.status().map(|s| s.code),
            Some("NetConnection.Connect.Success".to_owned())
        );
        let Command::Result { args, .. } = &answers[3].1 else {
            panic!("createStream result");
        };
        assert_eq!(args, &vec![Amf0Value::Number(1.0)]);
        assert_eq!(answers[4].0, 1);
        assert_eq!(
            answers[4].1.status().map(|s| s.code),
            Some("NetStream.Publish.Start".to_owned())
        );
    }
}

fn client(role: ClientRole) -> ClientSession {
    let url = RtmpUrl::parse("rtmp://127.0.0.1:19350/live/test").expect("url");
    ClientSession::new(ClientConfig::from_url(&url, role).expect("config")).expect("client")
}

#[test]
fn client_publish_against_recorded_ffmpeg_server() {
    let mut c = client(ClientRole::Publish);
    let mut out = c.take_output();
    assert_eq!(out.len(), 1 + HANDSHAKE_SIZE);
    let mut events = Vec::new();
    for part in PUBLISH_S2C.chunks(333) {
        c.push(part).expect("valid server bytes");
        while let Some(ev) = c.poll_event() {
            events.push(ev);
        }
        out.extend(c.take_output());
    }
    assert_eq!(events[0], SessionEvent::Connected);
    assert!(matches!(
        &events[1],
        SessionEvent::Status { stream_id: 1, status } if status.code == "NetStream.Publish.Start"
    ));
    assert_eq!(events[2], SessionEvent::Publishing { stream_id: 1 });
    assert!(c.is_active());

    c.send_metadata(Amf0Value::EcmaArray(vec![(
        "width".into(),
        Amf0Value::Number(160.0),
    )]))
    .expect("metadata");
    let seq = VideoPacket::SequenceStart {
        codec: VideoCodec::Avc,
        config: Bytes::from_static(&[1, 0x42, 0, 0x0b]),
    }
    .to_vec(false)
    .expect("flv");
    c.send_video(0, &seq).expect("video");
    c.send_audio(0, &[0xaf, 0, 0x12, 0x08]).expect("audio");
    out.extend(c.take_output());

    // C0+C1, C2, then our chunk stream.
    let ours = messages(&out[1 + 2 * HANDSHAKE_SIZE..]);
    let cmds: Vec<(u32, String, f64)> = ours
        .iter()
        .filter(|m| m.type_id == message_type::COMMAND_AMF0)
        .map(|m| {
            let c = Command::decode_message(m.type_id, &m.payload).expect("command");
            (m.stream_id, c.name().to_owned(), c.transaction_id())
        })
        .collect();
    assert_eq!(
        cmds,
        vec![
            (0, "connect".into(), 1.0),
            (0, "releaseStream".into(), 2.0),
            (0, "FCPublish".into(), 3.0),
            (0, "createStream".into(), 4.0),
            (1, "publish".into(), 5.0),
        ]
    );
    let connect = ours
        .iter()
        .find(|m| m.type_id == message_type::COMMAND_AMF0)
        .expect("connect");
    let Command::Connect { command_object, .. } =
        Command::decode_message(connect.type_id, &connect.payload).expect("connect")
    else {
        panic!("connect");
    };
    assert_eq!(
        amf0::object_get(&command_object, "tcUrl").and_then(Amf0Value::as_str),
        Some("rtmp://127.0.0.1:19350/live")
    );
    let media: Vec<&Message> = ours
        .iter()
        .filter(|m| m.type_id == message_type::AUDIO || m.type_id == message_type::VIDEO)
        .collect();
    assert_eq!(media.len(), 2);
    assert!(media.iter().all(|m| m.stream_id == 1));
    // The server announced a window and a peer bandwidth: we answered with our window.
    assert!(
        ours.iter()
            .any(|m| m.type_id == message_type::WINDOW_ACK_SIZE)
    );
}

#[test]
fn client_play_against_recorded_ffmpeg_server() {
    let mut c = client(ClientRole::Play);
    let mut out = c.take_output();
    let mut got = Collected::default();
    for part in PLAY_S2C.chunks(1000) {
        c.push(part).expect("valid server bytes");
        while let Some(ev) = c.poll_event() {
            got.take(ev);
        }
        out.extend(c.take_output());
    }
    assert_eq!(got.events[0], SessionEvent::Connected);
    assert!(got.events.contains(&SessionEvent::Playing { stream_id: 1 }));
    assert!(got.events.iter().any(|e| matches!(
        e,
        SessionEvent::Metadata { stream_id: 1, value } if value.get("width").is_some()
    )));
    assert_eq!(got.audio.len(), FIXTURE_AUDIO);
    assert_eq!(got.video.len(), FIXTURE_VIDEO);

    let cmds: Vec<(u32, Command)> = commands(&out[1 + 2 * HANDSHAKE_SIZE..]);
    assert_eq!(cmds[0].1.name(), "connect");
    assert_eq!(
        cmds[1].1,
        Command::CreateStream {
            transaction_id: 2.0
        }
    );
    assert_eq!(
        cmds[2],
        (
            1,
            Command::Play {
                transaction_id: 3.0,
                name: "test".into(),
                start: Some(-2000.0),
                duration: None,
                reset: None,
            }
        )
    );
}

/// Shuttles bytes between a client and a server until neither has output left.
fn pump(
    c: &mut ClientSession,
    s: &mut ServerSession,
    got: &mut Collected,
    client_events: &mut Vec<SessionEvent>,
) {
    for _ in 0..32 {
        let to_server = c.take_output();
        let mut moved = !to_server.is_empty();
        s.push(&to_server).expect("server");
        while let Some(ev) = s.poll_event() {
            match &ev {
                SessionEvent::ConnectRequest { .. } => s.accept_connect().expect("accept"),
                SessionEvent::PublishRequest {
                    stream_id, name, ..
                } => {
                    if name.starts_with("taken") {
                        s.reject_publish(*stream_id, CODE_PUBLISH_BAD_NAME, "taken")
                            .expect("reject");
                    } else {
                        s.accept_publish(*stream_id).expect("accept");
                    }
                }
                _ => {}
            }
            got.take(ev);
        }
        let to_client = s.take_output();
        moved |= !to_client.is_empty();
        c.push(&to_client).expect("client");
        while let Some(ev) = c.poll_event() {
            client_events.push(ev);
        }
        if !moved {
            return;
        }
    }
    panic!("sessions did not settle");
}

#[test]
fn client_publishes_to_server_end_to_end() {
    let url = RtmpUrl::parse("rtmp://example.net/live/cam1?key=s3cret").expect("url");
    let mut c = ClientSession::new(ClientConfig::from_url(&url, ClientRole::Publish).expect("cfg"))
        .expect("client");
    let mut s = ServerSession::new(ServerConfig::default());
    let mut got = Collected::default();
    let mut client_events = Vec::new();
    pump(&mut c, &mut s, &mut got, &mut client_events);

    assert!(matches!(
        &got.events[0],
        SessionEvent::ConnectRequest { app, tc_url: Some(t), .. }
            if app == "live" && t == "rtmp://example.net/live"
    ));
    let SessionEvent::PublishRequest { name, .. } = &got.events[1] else {
        panic!("publish request");
    };
    let (stream, query) = url::split_stream_name(name);
    assert_eq!(stream, "cam1");
    assert_eq!(
        query.and_then(|q| url::query_param(q, "key")).as_deref(),
        Some("s3cret")
    );
    assert!(client_events.contains(&SessionEvent::Publishing { stream_id: 1 }));

    // Send frames with a large payload (several chunks) and an extended timestamp.
    let big = vec![0x5a; 20_000];
    let video = VideoPacket::CodedFrames {
        codec: VideoCodec::Hevc,
        frame_type: VideoFrameType::Key,
        composition_time_ms: 40,
        data: Bytes::from(big),
    }
    .to_vec(true)
    .expect("flv");
    let ts = [0u32, 40, 80, 0x0100_0000, 0x0100_0028];
    for t in ts {
        c.send_video(t, &video).expect("video");
        c.send_audio(t, &[0xaf, 1, 9, 9]).expect("audio");
    }
    c.send_metadata(Amf0Value::EcmaArray(vec![]))
        .expect("metadata");
    c.close().expect("close");
    pump(&mut c, &mut s, &mut got, &mut client_events);

    let vts: Vec<u32> = got.video.iter().map(|m| m.timestamp_ms).collect();
    assert_eq!(vts, ts);
    assert!(got.video.iter().all(|m| m.data[..] == video[..]));
    assert_eq!(got.audio.len(), ts.len());
    assert!(matches!(
        VideoPacket::parse(&got.video[0].data),
        Ok(VideoPacket::CodedFrames {
            codec: VideoCodec::Hevc,
            composition_time_ms: 40,
            ..
        })
    ));
    assert!(
        got.events
            .iter()
            .any(|e| matches!(e, SessionEvent::Metadata { .. }))
    );
    assert_eq!(
        got.events.last(),
        Some(&SessionEvent::StreamEnded { stream_id: 1 })
    );
    assert!(!s.is_publishing(1));
}

#[test]
fn server_rejections_reach_the_client() {
    // Rejected publish.
    let url = RtmpUrl::parse("rtmp://example.net/live/taken").expect("url");
    let mut c = ClientSession::new(ClientConfig::from_url(&url, ClientRole::Publish).expect("cfg"))
        .expect("client");
    let mut s = ServerSession::new(ServerConfig::default());
    let mut got = Collected::default();
    let mut client_events = Vec::new();
    pump(&mut c, &mut s, &mut got, &mut client_events);
    assert!(client_events.iter().any(|e| matches!(
        e,
        SessionEvent::Rejected { status } if status.code == CODE_PUBLISH_BAD_NAME
    )));
    assert!(c.send_audio(0, &[0xaf, 1]).is_err());

    // Rejected connect.
    let url = RtmpUrl::parse("rtmp://example.net/live/cam1").expect("url");
    let mut c = ClientSession::new(ClientConfig::from_url(&url, ClientRole::Publish).expect("cfg"))
        .expect("client");
    let mut s = ServerSession::new(ServerConfig::default());
    let mut client_events = Vec::new();
    for _ in 0..8 {
        s.push(&c.take_output()).expect("server");
        while let Some(ev) = s.poll_event() {
            if let SessionEvent::ConnectRequest { .. } = ev {
                s.reject_connect("unknown application").expect("reject");
            }
        }
        c.push(&s.take_output()).expect("client");
        while let Some(ev) = c.poll_event() {
            client_events.push(ev);
        }
    }
    assert!(client_events.iter().any(|e| matches!(
        e,
        SessionEvent::Rejected { status } if status.code == "NetConnection.Connect.Rejected"
            && status.description == "unknown application"
    )));
    assert!(!client_events.contains(&SessionEvent::Connected));
}

#[test]
fn unauthorized_code_is_sent_verbatim() {
    let url = RtmpUrl::parse("rtmp://example.net/live/cam1").expect("url");
    let mut c = ClientSession::new(ClientConfig::from_url(&url, ClientRole::Publish).expect("cfg"))
        .expect("client");
    let mut s = ServerSession::new(ServerConfig::default());
    let mut status: Option<Status> = None;
    for _ in 0..8 {
        s.push(&c.take_output()).expect("server");
        while let Some(ev) = s.poll_event() {
            match ev {
                SessionEvent::ConnectRequest { .. } => s.accept_connect().expect("accept"),
                SessionEvent::PublishRequest { stream_id, .. } => s
                    .reject_publish(stream_id, CODE_PUBLISH_UNAUTHORIZED, "bad key")
                    .expect("reject"),
                _ => {}
            }
        }
        c.push(&s.take_output()).expect("client");
        while let Some(ev) = c.poll_event() {
            if let SessionEvent::Rejected { status: st } = ev {
                status = Some(st);
            }
        }
    }
    let status = status.expect("rejected");
    assert_eq!(status.code, CODE_PUBLISH_UNAUTHORIZED);
    assert_eq!(status.description, "bad key");
}

/// Completes a handshake with a server session and returns a writer for the client side.
fn connected_server() -> (ServerSession, ChunkWriter) {
    let mut s = ServerSession::new(ServerConfig::default());
    let mut hs = ClientHandshake::new(0, 1);
    let mut c0c1 = Vec::new();
    hs.start(&mut c0c1).expect("start");
    s.push(&c0c1).expect("c0c1");
    let mut c2 = Vec::new();
    hs.push(&s.take_output(), &mut c2).expect("s0s1s2");
    s.push(&c2).expect("c2");
    (s, ChunkWriter::new())
}

#[test]
fn server_acknowledges_every_window_and_answers_pings() {
    let (mut s, mut w) = connected_server();
    let mut bytes = Vec::new();
    let (t, p) = ControlMessage::WindowAckSize(1000).encode();
    w.write_parts(2, 0, t, 0, &p, &mut bytes).expect("write");
    let (t, p) = ControlMessage::UserControl(UserControlEvent::PingRequest(77)).encode();
    w.write_parts(2, 0, t, 0, &p, &mut bytes).expect("write");
    // Unknown commands before connect are ignored but still count towards the window.
    for _ in 0..20 {
        let cmd = Command::Other {
            name: "noop".into(),
            transaction_id: 0.0,
            args: vec![Amf0Value::string("x".repeat(90))],
        };
        w.write_parts(3, 0, 20, 0, &cmd.encode(), &mut bytes)
            .expect("write");
    }
    s.push(&bytes).expect("push");
    let mut reader = ChunkReader::new();
    reader.push(&s.take_output());
    let mut replies = Vec::new();
    while let Some(m) = reader.next_message().expect("valid") {
        replies.extend(ControlMessage::decode(m.type_id, &m.payload).expect("control"));
    }
    assert!(replies.contains(&ControlMessage::UserControl(
        UserControlEvent::PingResponse(77)
    )));
    let acks: Vec<u32> = replies
        .iter()
        .filter_map(|r| match r {
            ControlMessage::Acknowledgement(n) => Some(*n),
            _ => None,
        })
        .collect();
    assert_eq!(acks.len(), 1);
    assert!(acks[0] as usize >= 1000);

    // Another full window produces another acknowledgement.
    s.push(&bytes).expect("push");
    reader.push(&s.take_output());
    let mut acked = false;
    while let Some(m) = reader.next_message().expect("valid") {
        acked |= m.type_id == message_type::ACKNOWLEDGEMENT;
    }
    assert!(acked);
}

#[test]
fn set_peer_bandwidth_is_answered_with_window_ack_size() {
    let mut c = client(ClientRole::Play);
    let mut s_hs = ServerHandshake::new(0, 3);
    let mut s0s1s2 = Vec::new();
    s_hs.push(&c.take_output(), &mut s0s1s2).expect("c0c1");
    let mut w = ChunkWriter::new();
    let (t, p) = ControlMessage::SetPeerBandwidth {
        window: 5_000_000,
        limit: BandwidthLimit::Hard,
    }
    .encode();
    w.write_parts(2, 0, t, 0, &p, &mut s0s1s2).expect("write");
    c.push(&s0s1s2).expect("push");
    let out = c.take_output();
    let msgs = messages(&out[HANDSHAKE_SIZE..]);
    assert!(
        msgs.iter()
            .any(|m| ControlMessage::decode(m.type_id, &m.payload)
                == Ok(Some(ControlMessage::WindowAckSize(5_000_000))))
    );
}

#[test]
fn publish_before_create_stream_is_refused() {
    let (mut s, mut w) = connected_server();
    let mut bytes = Vec::new();
    let connect = Command::Connect {
        transaction_id: 1.0,
        command_object: vec![("app".into(), Amf0Value::string("live"))],
        args: vec![],
    };
    w.write_parts(3, 0, 20, 0, &connect.encode(), &mut bytes)
        .expect("write");
    s.push(&bytes).expect("push");
    assert!(matches!(
        s.poll_event(),
        Some(SessionEvent::ConnectRequest { .. })
    ));
    s.accept_connect().expect("accept");
    assert!(s.accept_connect().is_err());
    s.take_output();
    let mut bytes = Vec::new();
    let publish = Command::Publish {
        transaction_id: 2.0,
        name: "x".into(),
        publish_type: "live".into(),
    };
    w.write_parts(8, 0, 20, 7, &publish.encode(), &mut bytes)
        .expect("write");
    // Media on a stream that is not publishing is dropped.
    w.write_parts(4, 0, 8, 7, &[0xaf, 1, 2], &mut bytes)
        .expect("write");
    s.push(&bytes).expect("push");
    assert_eq!(s.poll_event(), None);
    let replies = commands(&s.take_output());
    assert!(matches!(
        replies.as_slice(),
        [(7, c)] if c.status().is_some_and(|st| st.code == CODE_PUBLISH_BAD_NAME)
    ));
    assert!(s.accept_publish(7).is_err());
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    #[test]
    fn random_bytes_never_panic_sessions(bytes in prop::collection::vec(any::<u8>(), 0..6000)) {
        let mut s = ServerSession::new(ServerConfig::default());
        let _ = s.push(&bytes);
        let mut c = client(ClientRole::Play);
        let _ = c.push(&bytes);
    }

    #[test]
    fn mutated_fixture_never_panics(
        flips in prop::collection::vec((0usize..PUBLISH_C2S.len(), any::<u8>()), 1..16),
    ) {
        let mut data = PUBLISH_C2S.to_vec();
        for (at, v) in flips {
            data[at] = v;
        }
        let mut s = ServerSession::new(ServerConfig::default());
        for part in data.chunks(512) {
            if s.push(part).is_err() {
                break;
            }
            while let Some(ev) = s.poll_event() {
                match ev {
                    SessionEvent::ConnectRequest { .. } => { let _ = s.accept_connect(); }
                    SessionEvent::PublishRequest { stream_id, .. } => {
                        let _ = s.accept_publish(stream_id);
                    }
                    SessionEvent::Media(m) => {
                        match m.kind {
                            MediaKind::Audio => { let _ = AudioPacket::parse(&m.data); }
                            MediaKind::Video => { let _ = VideoPacket::parse(&m.data); }
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

/// Runs a play client against a server session that accepts or refuses the play.
fn play_pump(
    c: &mut ClientSession,
    s: &mut ServerSession,
    refuse: bool,
    server_events: &mut Vec<SessionEvent>,
    client_events: &mut Vec<SessionEvent>,
) {
    for _ in 0..32 {
        let to_server = c.take_output();
        let mut moved = !to_server.is_empty();
        s.push(&to_server).expect("server");
        while let Some(ev) = s.poll_event() {
            match &ev {
                SessionEvent::ConnectRequest { .. } => s.accept_connect().expect("accept"),
                SessionEvent::PlayRequest { stream_id, .. } if refuse => s
                    .reject_play(*stream_id, session::CODE_PLAY_NOT_FOUND, "no such stream")
                    .expect("reject"),
                SessionEvent::PlayRequest { stream_id, .. } => {
                    s.accept_play(*stream_id).expect("accept");
                }
                _ => {}
            }
            server_events.push(ev);
        }
        let to_client = s.take_output();
        moved |= !to_client.is_empty();
        c.push(&to_client).expect("client");
        while let Some(ev) = c.poll_event() {
            client_events.push(ev);
        }
        if !moved {
            return;
        }
    }
    panic!("sessions did not settle");
}

#[test]
fn server_plays_metadata_media_and_cue_points_to_a_client() {
    let url = RtmpUrl::parse("rtmp://example.net/live/cam1?token=abc").expect("url");
    let mut c = ClientSession::new(ClientConfig::from_url(&url, ClientRole::Play).expect("cfg"))
        .expect("client");
    let mut s = ServerSession::new(ServerConfig::default());
    let (mut server_events, mut client_events) = (Vec::new(), Vec::new());
    play_pump(
        &mut c,
        &mut s,
        false,
        &mut server_events,
        &mut client_events,
    );

    let Some(SessionEvent::PlayRequest {
        stream_id, name, ..
    }) = server_events
        .iter()
        .find(|e| matches!(e, SessionEvent::PlayRequest { .. }))
        .cloned()
    else {
        panic!("play request");
    };
    assert_eq!(name, "cam1?token=abc");
    assert!(client_events.contains(&SessionEvent::Playing { stream_id }));
    assert!(s.is_playing(stream_id));
    // The description of the start does not repeat the query (it carries credentials).
    let started = client_events
        .iter()
        .find_map(|e| match e {
            SessionEvent::Status { status, .. } if status.code == "NetStream.Play.Start" => {
                Some(status.description.clone())
            }
            _ => None,
        })
        .expect("start");
    assert!(
        started.contains("cam1") && !started.contains("abc"),
        "{started}"
    );

    let meta = Amf0Value::EcmaArray(vec![("width".into(), Amf0Value::Number(160.0))]);
    s.send_play_data(stream_id, &DataMessage::OnMetaData(meta.clone()))
        .expect("metadata");
    let video = VideoPacket::CodedFrames {
        codec: VideoCodec::Avc,
        frame_type: VideoFrameType::Key,
        composition_time_ms: 0,
        data: Bytes::from(vec![0x11; 9000]),
    }
    .to_vec(false)
    .expect("flv");
    s.send_play_video(stream_id, 0, &video).expect("video");
    s.send_play_audio(stream_id, 20, &[0xaf, 1, 2, 3])
        .expect("audio");
    s.send_play_data(
        stream_id,
        &DataMessage::Other {
            name: "onCuePoint".into(),
            values: vec![Amf0Value::Object(vec![(
                "name".into(),
                Amf0Value::string("scte35"),
            )])],
        },
    )
    .expect("cue");
    s.end_play(stream_id).expect("end");
    play_pump(
        &mut c,
        &mut s,
        false,
        &mut server_events,
        &mut client_events,
    );

    assert!(client_events.contains(&SessionEvent::Metadata {
        stream_id,
        value: meta
    }));
    let media: Vec<&Media> = client_events
        .iter()
        .filter_map(|e| match e {
            SessionEvent::Media(m) => Some(m),
            _ => None,
        })
        .collect();
    assert_eq!(media.len(), 2);
    assert_eq!(media[0].kind, MediaKind::Video);
    assert_eq!(media[0].data[..], video[..]);
    assert_eq!(media[1].timestamp_ms, 20);
    assert!(client_events.iter().any(|e| matches!(
        e,
        SessionEvent::Data { name, .. } if name == "onCuePoint"
    )));
    assert!(client_events.contains(&SessionEvent::StreamEnded { stream_id }));
    assert!(!s.is_playing(stream_id));
}

#[test]
fn refused_play_reaches_the_client_and_media_cannot_be_sent() {
    let url = RtmpUrl::parse("rtmp://example.net/live/cam1").expect("url");
    let mut c = ClientSession::new(ClientConfig::from_url(&url, ClientRole::Play).expect("cfg"))
        .expect("client");
    let mut s = ServerSession::new(ServerConfig::default());
    let (mut server_events, mut client_events) = (Vec::new(), Vec::new());
    play_pump(&mut c, &mut s, true, &mut server_events, &mut client_events);
    assert!(client_events.iter().any(|e| matches!(
        e,
        SessionEvent::Rejected { status } if status.code == session::CODE_PLAY_NOT_FOUND
    )));
    assert!(s.send_play_audio(1, 0, &[0xaf, 1]).is_err());
}

#[test]
fn play_client_is_held_to_the_small_limits() {
    // A play client has no business sending large messages: the limits of an
    // unauthenticated peer stay in force after the play was accepted.
    let url = RtmpUrl::parse("rtmp://example.net/live/cam1").expect("url");
    let mut c = ClientSession::new(ClientConfig::from_url(&url, ClientRole::Play).expect("cfg"))
        .expect("client");
    let mut s = ServerSession::new(ServerConfig::default());
    let (mut server_events, mut client_events) = (Vec::new(), Vec::new());
    play_pump(
        &mut c,
        &mut s,
        false,
        &mut server_events,
        &mut client_events,
    );
    assert!(s.is_playing(1));
    let mut w = ChunkWriter::new();
    let mut bytes = Vec::new();
    let big = vec![0u8; session::PRE_PUBLISH_MAX_MESSAGE as usize + 1];
    w.write_parts(6, 0, message_type::VIDEO, 1, &big, &mut bytes)
        .expect("write");
    assert!(s.push(&bytes).is_err());
}

/// A publisher that announces an enhanced RTMP codec, against servers that list various
/// codecs (or none).
fn negotiate(
    client_fourccs: &[&str],
    server_fourccs: &[&str],
) -> (Amf0Object, Option<ServerVideoCodecs>) {
    let url = RtmpUrl::parse("rtmp://example.net/live/cam1").expect("url");
    let mut config = ClientConfig::from_url(&url, ClientRole::Publish).expect("cfg");
    config.video_fourccs = client_fourccs.iter().map(|s| (*s).to_owned()).collect();
    let mut c = ClientSession::new(config).expect("client");
    let mut s = ServerSession::new(ServerConfig {
        video_fourccs: server_fourccs.iter().map(|s| (*s).to_owned()).collect(),
        ..ServerConfig::default()
    });
    let mut got = Collected::default();
    let mut client_events = Vec::new();
    pump(&mut c, &mut s, &mut got, &mut client_events);
    let SessionEvent::ConnectRequest { command_object, .. } = &got.events[0] else {
        panic!("connect request");
    };
    assert!(client_events.contains(&SessionEvent::Publishing { stream_id: 1 }));
    (command_object.clone(), c.server_video_codecs().cloned())
}

#[test]
fn enhanced_rtmp_codecs_are_negotiated_in_connect() {
    let (object, server) = negotiate(&["av01"], &["av01", "hvc1", "avc1"]);
    assert_eq!(
        amf0::object_get(&object, "fourCcList"),
        Some(&Amf0Value::StrictArray(vec![Amf0Value::string("av01")]))
    );
    let map = amf0::object_get(&object, "videoFourCcInfoMap")
        .and_then(Amf0Value::as_object)
        .expect("info map");
    assert_eq!(
        amf0::object_get(map, "av01").and_then(Amf0Value::as_number),
        Some(2.0)
    );
    let server = server.expect("the server named its codecs");
    assert!(server.accepts("av01") && server.accepts("hvc1"));
    assert!(!server.accepts("vp09"));
    assert_eq!(server.names(), vec!["av01", "hvc1", "avc1"]);

    // A server without AV1 says so.
    let (_, server) = negotiate(&["av01"], &["hvc1", "avc1"]);
    assert!(!server.expect("named").accepts("av01"));

    // A classic publisher sends no enhanced properties and the server names none.
    let (object, server) = negotiate(&[], &["av01", "hvc1", "avc1"]);
    assert!(amf0::object_get(&object, "fourCcList").is_none());
    assert!(server.is_none());

    // The `*` wildcard accepts every codec.
    let wildcard = ServerVideoCodecs {
        list: vec!["*".into()],
        map: Vec::new(),
    };
    assert!(wildcard.accepts("hvc1"));
    let flags = ServerVideoCodecs {
        list: Vec::new(),
        map: vec![("av01".into(), 0.0), ("hvc1".into(), 4.0)],
    };
    assert!(!flags.accepts("av01") && flags.accepts("hvc1"));
}

#[test]
fn recorded_ffmpeg_server_names_no_enhanced_codecs() {
    let mut c = client(ClientRole::Publish);
    for part in PUBLISH_S2C.chunks(333) {
        c.push(part).expect("valid server bytes");
        while c.poll_event().is_some() {}
    }
    assert!(c.is_active());
    assert!(c.server_video_codecs().is_none());
}
