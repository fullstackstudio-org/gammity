//! Tests of RTSP play (task 16.5): an `rtsp` output behind the RTSP server, played by test
//! clients built on `gammity-rtsp` (requests with `proto::Request`, answers and interleaved
//! frames with `proto::Reader`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::needless_pass_by_value
)]

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use bytes::Bytes;
use gammity_config::model::RtspOutput;
use gammity_core::access::{AccessDecider, AccessGate, AccessProtocol, AccessRequest, Decision};
use gammity_core::mock::wait_until;
use gammity_core::session::{REASON_SLOW_CONSUMER, SessionProtocol};
use gammity_core::stats::OutputStats;
use gammity_core::{
    OutputCtx, OutputError, OutputFactory, OutputId, OutputStatus, SessionRegistry, StreamBusTx,
    StreamId, TsChunk,
};
use gammity_output::testing::read_fixture;
use gammity_output::{
    RtspOutputFactory, RtspOutputStats, RtspRegistry, RtspServer, RtspServerConfig,
    RtspServerListener,
};
use gammity_rtsp::auth::base64_encode;
use gammity_rtsp::proto::{Item, Reader, Request, Response};
use gammity_ts::packet::TS_PACKET_SIZE;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpSocket, TcpStream, UdpSocket};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

const WAIT: Duration = Duration::from_secs(20);

/// Admits `?token=good`, or Basic `ann:secret` (which arrives as `user` and `password`),
/// and records what it was asked.
#[derive(Debug, Default)]
struct Gate {
    seen: Mutex<Vec<AccessRequest>>,
}

#[async_trait]
impl AccessDecider for Gate {
    async fn decide(&self, request: &AccessRequest) -> Decision {
        self.seen.lock().unwrap().push(request.clone());
        let basic = request.query_param("user") == Some("ann")
            && request.query_param("password") == Some("se%3Acret");
        if request.token.as_deref() == Some("good") || basic {
            Decision::allow(Some("ann".into()))
        } else {
            Decision::unauthorized("credentials required")
        }
    }
}

struct Env {
    port: u16,
    server: RtspServer,
    sessions: SessionRegistry,
    registry: RtspRegistry,
    bus: StreamBusTx,
    cancel: CancellationToken,
    task: tokio::task::JoinHandle<Result<(), OutputError>>,
    status: watch::Receiver<OutputStatus>,
    stats: Arc<RtspOutputStats>,
}

async fn setup(gate: Option<Arc<dyn AccessDecider>>, udp_ports: (u16, u16)) -> Env {
    setup_with(
        gate,
        udp_ports,
        "news",
        serde_json::json!({ "id": "r", "name": "tv" }),
    )
    .await
}

async fn setup_with(
    gate: Option<Arc<dyn AccessDecider>>,
    udp_ports: (u16, u16),
    stream: &str,
    output: serde_json::Value,
) -> Env {
    let sessions = SessionRegistry::new();
    if let Some(decider) = gate {
        sessions.access().set(decider);
    }
    let registry = RtspRegistry::new();
    let server = RtspServer::start(
        RtspServerConfig {
            listeners: vec![RtspServerListener {
                bind: "127.0.0.1:0".parse().unwrap(),
                tls: None,
            }],
            max_connections: 64,
            max_connections_per_ip: 64,
            udp_ports,
            session_timeout: Duration::from_secs(60),
        },
        registry.clone(),
        AccessGate::clone(sessions.access()),
    )
    .await;
    let port = server.listeners()[0].local.unwrap().port();
    let cfg: RtspOutput = serde_json::from_value(output).unwrap();
    let factory = RtspOutputFactory::new(stream, &cfg, registry.clone(), sessions.clone()).unwrap();
    let stats = factory.stats();
    let bus = StreamBusTx::new(1 << 12);
    let cancel = CancellationToken::new();
    let (status_tx, status) = watch::channel(OutputStatus::Idle);
    let ctx = OutputCtx {
        stream_id: StreamId::new(stream),
        output_id: OutputId::new("r"),
        bus: bus.subscribe(),
        status: status_tx,
        cancel: cancel.clone(),
        stats: Arc::new(OutputStats::default()),
        gate: gammity_core::gate::SendGate::open(),
    };
    let task = tokio::spawn(factory.create().unwrap().run(ctx));
    assert!(wait_until(WAIT, || !registry.list().is_empty()).await);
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

/// A test client on one RTSP connection.
struct Client {
    socket: TcpStream,
    reader: Reader,
    cseq: u32,
    base: String,
    session: Option<String>,
    /// Interleaved frames received so far: (channel, data).
    frames: Vec<(u8, Bytes)>,
}

impl Client {
    async fn connect(port: u16) -> Self {
        Self::connect_with(port, None).await
    }

    async fn connect_with(port: u16, recv_buffer: Option<u32>) -> Self {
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
            reader: Reader::default(),
            cseq: 0,
            base: format!("rtsp://127.0.0.1:{port}"),
            session: None,
            frames: Vec::new(),
        }
    }

    /// Sends a request and waits for its answer (interleaved frames before it are kept).
    async fn request(&mut self, method: &str, path: &str, headers: &[(&str, &str)]) -> Response {
        self.cseq += 1;
        let uri = if path == "*" {
            "*".to_owned()
        } else {
            format!("{}/{path}", self.base)
        };
        let mut req = Request::new(method, &uri, self.cseq);
        for (name, value) in headers {
            req = req.header(name, value);
        }
        if let Some(s) = &self.session {
            req = req.header("Session", s);
        }
        self.socket.write_all(&req.finish()).await.unwrap();
        let response = self.next_response().await.expect("an answer");
        assert_eq!(response.cseq(), Some(self.cseq));
        if let Some(s) = response.header("Session") {
            self.session = Some(s.split(';').next().unwrap().to_owned());
        }
        response
    }

    async fn next_response(&mut self) -> Option<Response> {
        let deadline = tokio::time::Instant::now() + WAIT;
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            match self.reader.next_item().unwrap() {
                Some(Item::Response(r)) => return Some(r),
                Some(Item::Frame(ch, data)) => self.frames.push((ch, data)),
                Some(Item::Request(_)) => {}
                None => {
                    let n = tokio::time::timeout_at(deadline, self.socket.read(&mut buf))
                        .await
                        .ok()?
                        .ok()?;
                    if n == 0 {
                        return None;
                    }
                    self.reader.extend(&buf[..n]);
                }
            }
        }
    }

    /// Reads interleaved frames until `done` holds or `timeout`; false when the connection
    /// ended (or the time ran out) first.
    async fn read_until(
        &mut self,
        timeout: Duration,
        done: impl Fn(&[(u8, Bytes)]) -> bool,
    ) -> bool {
        let deadline = tokio::time::Instant::now() + timeout;
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            while let Ok(Some(item)) = self.reader.next_item() {
                if let Item::Frame(ch, data) = item {
                    self.frames.push((ch, data));
                }
            }
            if done(&self.frames) {
                return true;
            }
            match tokio::time::timeout_at(deadline, self.socket.read(&mut buf)).await {
                Ok(Ok(n)) if n > 0 => self.reader.extend(&buf[..n]),
                _ => return done(&self.frames),
            }
        }
    }
}

/// The RTP header fields: (marker, payload type, sequence number, time stamp, SSRC).
fn rtp(packet: &[u8]) -> (bool, u8, u16, u32, u32) {
    assert!(packet.len() >= 12);
    assert_eq!(packet[0] >> 6, 2, "RTP version 2");
    (
        packet[1] & 0x80 != 0,
        packet[1] & 0x7F,
        u16::from_be_bytes([packet[2], packet[3]]),
        u32::from_be_bytes([packet[4], packet[5], packet[6], packet[7]]),
        u32::from_be_bytes([packet[8], packet[9], packet[10], packet[11]]),
    )
}

fn sdp_of(r: &Response) -> String {
    assert_eq!(r.header("Content-Type"), Some("application/sdp"));
    String::from_utf8(r.body.to_vec()).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tcp_interleaved_play_of_h264_and_aac() {
    let env = setup(None, (40_100, 40_199)).await;
    let feed = env.feed("h264_aac_spts.ts", 2_000);
    let mut c = Client::connect(env.port).await;

    let r = c.request("OPTIONS", "*", &[]).await;
    assert_eq!(r.status, 200);
    assert!(r.header("Public").unwrap().contains("DESCRIBE"));

    let r = c
        .request("DESCRIBE", "tv", &[("Accept", "application/sdp")])
        .await;
    assert_eq!(r.status, 200, "{r:?}");
    assert_eq!(
        r.header("Content-Base"),
        Some(format!("{}/tv/", c.base).as_str())
    );
    let sdp = sdp_of(&r);
    assert!(sdp.contains("a=rtpmap:96 H264/90000"), "{sdp}");
    assert!(
        sdp.contains("packetization-mode=1;profile-level-id="),
        "{sdp}"
    );
    assert!(sdp.contains("sprop-parameter-sets="), "{sdp}");
    assert!(sdp.contains("a=rtpmap:97 mpeg4-generic/"), "{sdp}");
    assert!(
        sdp.contains("mode=AAC-hbr") && sdp.contains(";config="),
        "{sdp}"
    );
    assert!(sdp.contains("a=control:trackID=0") && sdp.contains("a=control:trackID=1"));

    let r = c
        .request(
            "SETUP",
            "tv/trackID=0",
            &[("Transport", "RTP/AVP/TCP;unicast;interleaved=0-1")],
        )
        .await;
    assert_eq!(r.status, 200, "{r:?}");
    let t = r.header("Transport").unwrap();
    assert!(
        t.starts_with("RTP/AVP/TCP;unicast;interleaved=0-1;ssrc="),
        "{t}"
    );
    let session = c.session.clone().unwrap();
    assert!(r.header("Session").unwrap().ends_with(";timeout=60"));
    let r = c
        .request(
            "SETUP",
            "tv/trackID=1",
            &[("Transport", "RTP/AVP/TCP;unicast;interleaved=2-3")],
        )
        .await;
    assert_eq!(r.status, 200);
    assert_eq!(c.session.as_deref(), Some(session.as_str()));

    let r = c.request("PLAY", "tv/", &[("Range", "npt=0.000-")]).await;
    assert_eq!(r.status, 200, "{r:?}");
    let info = r.header("RTP-Info").unwrap();
    assert!(
        info.contains("trackID=0;seq=") && info.contains("trackID=1;seq="),
        "{info}"
    );

    // Video and audio arrive; the first video packet starts a keyframe (SPS first).
    assert!(
        c.read_until(WAIT, |f| {
            f.iter().filter(|(ch, _)| *ch == 0).count() > 50
                && f.iter().filter(|(ch, _)| *ch == 2).count() > 20
        })
        .await
    );
    let video: Vec<&Bytes> = c
        .frames
        .iter()
        .filter(|(ch, _)| *ch == 0)
        .map(|(_, d)| d)
        .collect();
    let (_, pt, _, _, ssrc) = rtp(video[0]);
    assert_eq!(pt, 96);
    assert_eq!(video[0][12] & 0x1F, 7, "the first NAL unit is the SPS");
    assert!(video.iter().all(|p| rtp(p).4 == ssrc));
    // Sequence numbers count up by one.
    for pair in video.windows(2) {
        assert_eq!(rtp(pair[1]).2, rtp(pair[0]).2.wrapping_add(1));
    }
    let audio: Vec<&Bytes> = c
        .frames
        .iter()
        .filter(|(ch, _)| *ch == 2)
        .map(|(_, d)| d)
        .collect();
    let (marker, pt, ..) = rtp(audio[0]);
    assert_eq!((marker, pt), (true, 97));
    // AU-headers-length of one 16-bit header.
    assert_eq!(&audio[0][12..14], &[0x00, 0x10]);

    // The session is recorded with protocol rtsp.
    let list = env.sessions.list();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].protocol(), SessionProtocol::Rtsp);
    assert_eq!(list[0].peer_info(), Some("rtsp/tcp"));
    assert!(list[0].bytes_sent.get() > 0);
    assert_eq!(env.stats.players.get(), 1);

    // A sender report arrives on the RTCP channel of a track.
    assert!(
        c.read_until(Duration::from_secs(8), |f| f
            .iter()
            .any(|(ch, d)| (*ch == 1 || *ch == 3) && d.get(1) == Some(&200)))
            .await
    );

    // Keepalive, then TEARDOWN ends the session.
    let r = c.request("GET_PARAMETER", "tv/", &[]).await;
    assert_eq!(r.status, 200);
    let r = c.request("TEARDOWN", "tv/", &[]).await;
    assert_eq!(r.status, 200);
    assert!(wait_until(WAIT, || env.sessions.list().is_empty()).await);
    feed.abort();
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn udp_play_goes_to_the_client_ports() {
    let env = setup(None, (40_200, 40_299)).await;
    let feed = env.feed("h264_aac_spts.ts", 2_000);
    let rtp_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let port = rtp_sock.local_addr().unwrap().port();
    let mut c = Client::connect(env.port).await;
    assert_eq!(c.request("DESCRIBE", "tv?tracks=v1", &[]).await.status, 200);
    let transport = format!("RTP/AVP;unicast;client_port={port}-{}", port + 1);
    let r = c
        .request("SETUP", "tv/trackID=0", &[("Transport", &transport)])
        .await;
    assert_eq!(r.status, 200, "{r:?}");
    let t = r.header("Transport").unwrap();
    assert!(
        t.contains(&format!("client_port={port}-{}", port + 1)),
        "{t}"
    );
    let server_port: u16 = t
        .split(';')
        .find_map(|p| p.strip_prefix("server_port="))
        .and_then(|p| p.split('-').next())
        .unwrap()
        .parse()
        .unwrap();
    assert!((40_200..40_300).contains(&server_port) && server_port.is_multiple_of(2));
    // `tracks=v1` offers only the video.
    assert_eq!(
        c.request("SETUP", "tv/trackID=1", &[("Transport", &transport)])
            .await
            .status,
        404
    );
    assert_eq!(c.request("PLAY", "tv/", &[]).await.status, 200);
    let mut buf = vec![0u8; 2048];
    let mut got = 0;
    while got < 30 {
        let (n, from) = tokio::time::timeout(WAIT, rtp_sock.recv_from(&mut buf))
            .await
            .expect("RTP over UDP")
            .unwrap();
        assert_eq!(from.port(), server_port);
        assert_eq!(rtp(&buf[..n]).1, 96);
        got += 1;
    }
    assert_eq!(env.sessions.list()[0].peer_info(), Some("rtsp/udp"));
    drop(c);
    assert!(wait_until(WAIT, || env.sessions.list().is_empty()).await);
    feed.abort();
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn credentials_from_the_query_and_basic_authentication() {
    let gate = Arc::new(Gate::default());
    let env = setup(
        Some(Arc::clone(&gate) as Arc<dyn AccessDecider>),
        (40_300, 40_399),
    )
    .await;
    let feed = env.feed("h264_aac_spts.ts", 2_000);

    // Without credentials: 401 with a Basic challenge.
    let mut c = Client::connect(env.port).await;
    let r = c.request("DESCRIBE", "tv", &[]).await;
    assert_eq!(r.status, 401);
    assert_eq!(
        r.header("WWW-Authenticate"),
        Some("Basic realm=\"gammity\"")
    );
    // With Basic: the gate gets them as `user` and `password` (percent-encoded).
    let auth = format!("Basic {}", base64_encode(b"ann:se:cret"));
    let r = c
        .request("DESCRIBE", "tv", &[("Authorization", &auth)])
        .await;
    assert_eq!(r.status, 200, "{r:?}");
    {
        let seen = gate.seen.lock().unwrap();
        let last = seen.last().unwrap();
        assert_eq!(last.protocol, AccessProtocol::Rtsp);
        assert_eq!(last.stream.as_str(), "news");
        assert_eq!(last.output.as_str(), "r");
        assert_eq!(last.path.as_deref(), Some("/tv"));
        assert_eq!(last.ip, Some("127.0.0.1".parse().unwrap()));
    }
    // The admission holds for the connection: SETUP and PLAY need nothing more.
    let r = c
        .request(
            "SETUP",
            "tv/trackID=0",
            &[("Transport", "RTP/AVP/TCP;interleaved=0-1")],
        )
        .await;
    assert_eq!(r.status, 200);
    assert_eq!(c.request("PLAY", "tv/", &[]).await.status, 200);
    assert!(wait_until(WAIT, || env.sessions.list().len() == 1).await);
    assert_eq!(env.sessions.list()[0].user(), Some("ann"));

    // A token in the URL (redacted in the session record).
    let mut t = Client::connect(env.port).await;
    let r = t.request("DESCRIBE", "tv?token=good", &[]).await;
    assert_eq!(r.status, 200);
    assert_eq!(
        gate.seen.lock().unwrap().last().unwrap().token.as_deref(),
        Some("good")
    );
    let r = t
        .request(
            "SETUP",
            "tv/trackID=0",
            &[("Transport", "RTP/AVP/TCP;interleaved=0-1")],
        )
        .await;
    assert_eq!(r.status, 200);
    assert_eq!(t.request("PLAY", "tv/", &[]).await.status, 200);
    assert!(wait_until(WAIT, || env.sessions.list().len() == 2).await);
    let tokens: Vec<_> = env
        .sessions
        .list()
        .iter()
        .flat_map(|s| s.query().to_vec())
        .filter(|(k, _)| k == "token")
        .collect();
    assert_eq!(tokens.len(), 1);
    assert_ne!(tokens[0].1, "good");

    // A wrong token and an unknown path.
    let mut w = Client::connect(env.port).await;
    assert_eq!(w.request("DESCRIBE", "tv?token=bad", &[]).await.status, 401);
    let mut u = Client::connect(env.port).await;
    assert_eq!(u.request("DESCRIBE", "nothing", &[]).await.status, 404);
    // Recording is not offered.
    assert_eq!(u.request("ANNOUNCE", "tv", &[]).await.status, 405);
    drop((c, t));
    assert!(wait_until(WAIT, || env.sessions.list().is_empty()).await);
    feed.abort();
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn opus_and_hevc_streams_are_described() {
    let env = setup(None, (40_400, 40_499)).await;
    let feed = env.feed("h264_opus_spts.ts", 2_000);
    let mut c = Client::connect(env.port).await;
    let r = c.request("DESCRIBE", "tv", &[]).await;
    assert_eq!(r.status, 200);
    let sdp = sdp_of(&r);
    assert!(
        sdp.contains("a=rtpmap:97 opus/48000/2\r\na=fmtp:97 sprop-stereo=1"),
        "{sdp}"
    );
    feed.abort();
    env.stop().await;

    // HEVC with AC-3 and E-AC-3: the video only (no AC-3 over RTSP).
    let env = setup(None, (40_500, 40_599)).await;
    let feed = env.feed("hevc_ac3_spts.ts", 2_000);
    let mut c = Client::connect(env.port).await;
    let r = c.request("DESCRIBE", "tv", &[]).await;
    assert_eq!(r.status, 200);
    let sdp = sdp_of(&r);
    assert!(sdp.contains("a=rtpmap:96 H265/90000"), "{sdp}");
    assert!(
        sdp.contains("sprop-vps=") && sdp.contains("sprop-sps="),
        "{sdp}"
    );
    assert!(!sdp.contains("m=audio"), "{sdp}");
    let r = c
        .request(
            "SETUP",
            "tv/trackID=0",
            &[("Transport", "RTP/AVP/TCP;interleaved=0-1")],
        )
        .await;
    assert_eq!(r.status, 200);
    assert_eq!(c.request("PLAY", "tv/", &[]).await.status, 200);
    assert!(c.read_until(WAIT, |f| f.len() > 20).await);
    // The first packet starts with the VPS (type 32), as a single NAL unit packet.
    let first = c.frames.iter().find(|(ch, _)| *ch == 0).unwrap();
    assert_eq!((first.1[12] >> 1) & 0x3F, 32);
    // The sender report of the track came before it, on the RTCP channel.
    assert_eq!((c.frames[0].0, c.frames[0].1[1]), (1, 200));
    feed.abort();
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stream_rtsp_cannot_carry_is_refused() {
    let env = setup(None, (40_600, 40_699)).await;
    let feed = env.feed("mpeg2_mp2_spts.ts", 2_000);
    let mut status = env.status.clone();
    tokio::time::timeout(
        WAIT,
        status.wait_for(|s| matches!(s, OutputStatus::UnsupportedCodec { .. })),
    )
    .await
    .unwrap()
    .unwrap();
    let mut c = Client::connect(env.port).await;
    assert_eq!(c.request("DESCRIBE", "tv", &[]).await.status, 503);
    assert_eq!(env.stats.unsupported.get(), 1);
    feed.abort();
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tcp_player_that_reads_nothing_is_a_slow_consumer() {
    let env = setup(None, (40_700, 40_799)).await;
    // Fast: the fixture many times faster than real time.
    let feed = env.feed("h264_aac_spts.ts", 80_000);
    let mut c = Client::connect_with(env.port, Some(16 * 1024)).await;
    assert_eq!(c.request("DESCRIBE", "tv", &[]).await.status, 200);
    let r = c
        .request(
            "SETUP",
            "tv/trackID=0",
            &[("Transport", "RTP/AVP/TCP;interleaved=0-1")],
        )
        .await;
    assert_eq!(r.status, 200);
    assert_eq!(c.request("PLAY", "tv/", &[]).await.status, 200);
    // The client stops reading; the server gives up on it.
    assert!(wait_until(WAIT, || env.sessions.list().len() == 1).await);
    let session = Arc::clone(&env.sessions.list()[0]);
    assert!(wait_until(Duration::from_secs(30), || session.is_closed()).await);
    assert_eq!(session.close_reason(), Some(REASON_SLOW_CONSUMER));
    drop(c);
    feed.abort();
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_registry_lists_the_path_and_the_server_stops_its_players() {
    let env = setup(None, (40_800, 40_899)).await;
    let feed = env.feed("h264_aac_spts.ts", 2_000);
    let list = env.registry.list();
    assert_eq!(list.len(), 1);
    assert_eq!(
        (list[0].name.as_str(), list[0].stream.as_str()),
        ("tv", "news")
    );
    let mut c = Client::connect(env.port).await;
    assert_eq!(c.request("DESCRIBE", "tv", &[]).await.status, 200);
    let r = c
        .request(
            "SETUP",
            "tv/trackID=0",
            &[("Transport", "RTP/AVP/TCP;interleaved=0-1")],
        )
        .await;
    assert_eq!(r.status, 200);
    // A wrong session id.
    let saved = c.session.replace("0000".into());
    assert_eq!(c.request("PLAY", "tv/", &[]).await.status, 454);
    c.session = saved;
    assert_eq!(c.request("PLAY", "tv/", &[]).await.status, 200);
    assert!(wait_until(WAIT, || env.sessions.list().len() == 1).await);
    env.server.stop().await;
    assert!(wait_until(WAIT, || env.sessions.list().is_empty()).await);
    feed.abort();
    env.cancel.cancel();
    let _ = tokio::time::timeout(WAIT, env.task).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tracks_and_alang_pick_the_described_tracks() {
    let env = setup(None, (40_800, 40_899)).await;
    let feed = env.feed("h264_aac_spts.ts", 2_000);
    let describe = |query: &'static str| {
        let port = env.port;
        async move {
            let mut c = Client::connect(port).await;
            c.request("DESCRIBE", &format!("tv{query}"), &[]).await
        }
    };
    let all = sdp_of(&describe("").await);
    assert!(all.contains("m=video") && all.contains("m=audio"), "{all}");
    let audio = sdp_of(&describe("?tracks=a1").await);
    assert!(
        !audio.contains("m=video") && audio.contains("m=audio"),
        "{audio}"
    );
    assert!(audio.contains("a=control:trackID=1"), "{audio}");
    let video = sdp_of(&describe("?token=x&tracks=v1").await);
    assert!(
        video.contains("m=video") && !video.contains("m=audio"),
        "{video}"
    );
    // A malformed selection is refused, never answered with every track.
    assert_eq!(describe("?tracks=zz").await.status, 400);
    assert_eq!(describe("?alang=english").await.status, 400);
    // A selection of nothing RTSP can send (a text stream, a second video).
    assert_eq!(describe("?tracks=t1").await.status, 404);
    assert_eq!(describe("?tracks=v2").await.status, 404);
    // A track outside the selection cannot be set up.
    let mut c = Client::connect(env.port).await;
    assert_eq!(c.request("DESCRIBE", "tv?tracks=v1", &[]).await.status, 200);
    let r = c
        .request(
            "SETUP",
            "tv/trackID=1?tracks=v1",
            &[("Transport", "RTP/AVP/TCP;interleaved=2-3")],
        )
        .await;
    assert_eq!(r.status, 404);
    feed.abort();
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_output_on_a_rendition_is_played_under_the_stream_id() {
    // An output bound to rendition `sd` of the inline stream `tv` runs on the part `tv~sd`:
    // its default path is `tv`, and the internal id never shows in a URL or the SDP.
    let gate = Arc::new(Gate::default());
    let env = setup_with(
        Some(gate.clone()),
        (40_900, 40_999),
        "tv~sd",
        serde_json::json!({ "id": "r" }),
    )
    .await;
    assert_eq!(env.registry.list()[0].name, "tv");
    let feed = env.feed("h264_aac_spts.ts", 2_000);
    let mut c = Client::connect(env.port).await;
    let r = c.request("DESCRIBE", "tv?token=good", &[]).await;
    assert_eq!(r.status, 200, "{r:?}");
    let sdp = sdp_of(&r);
    assert!(!sdp.contains('~'), "{sdp}");
    assert!(!r.header("Content-Base").unwrap().contains('~'));
    // The access request names the part; the decider of the API maps it to the stream.
    assert_eq!(gate.seen.lock().unwrap()[0].stream.as_str(), "tv~sd");
    assert_eq!(gate.seen.lock().unwrap()[0].path.as_deref(), Some("/tv"));
    let mut d = Client::connect(env.port).await;
    assert_eq!(
        d.request("DESCRIBE", "tv~sd?token=good", &[]).await.status,
        404
    );
    feed.abort();
    env.stop().await;
}
