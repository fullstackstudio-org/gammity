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
use gammity_core::session::{
    REASON_SLOW_CONSUMER, REASON_STREAM_STOPPED, REASON_TIMEOUT, SessionProtocol,
};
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
    setup_server(gate, stream, output, |c| c.udp_ports = udp_ports).await
}

/// `setup` with the server configuration changed by `tweak`.
async fn setup_tweaked(
    gate: Option<Arc<dyn AccessDecider>>,
    tweak: impl FnOnce(&mut RtspServerConfig),
) -> Env {
    setup_server(
        gate,
        "news",
        serde_json::json!({ "id": "r", "name": "tv" }),
        tweak,
    )
    .await
}

async fn setup_server(
    gate: Option<Arc<dyn AccessDecider>>,
    stream: &str,
    output: serde_json::Value,
    tweak: impl FnOnce(&mut RtspServerConfig),
) -> Env {
    let sessions = SessionRegistry::new();
    if let Some(decider) = gate {
        sessions.access().set(decider);
    }
    let registry = RtspRegistry::new();
    let mut config = RtspServerConfig {
        listeners: vec![RtspServerListener {
            bind: "127.0.0.1:0".parse().unwrap(),
            tls: None,
        }],
        max_connections: 64,
        max_connections_per_ip: 64,
        udp_ports: (41_900, 41_999),
        session_timeout: Duration::from_secs(60),
    };
    tweak(&mut config);
    let server = RtspServer::start(
        config,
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

/// Most bytes the abuse tests try to push into one connection.
const FLOOD_LIMIT: usize = 16 << 20;

/// Writes `chunk` over and over without reading anything, until `limit` bytes went out or a
/// write stalls for a second; returns the bytes written.
async fn write_until_stalled(socket: &mut TcpStream, chunk: &[u8], limit: usize) -> usize {
    let mut sent = 0;
    while sent < limit {
        match tokio::time::timeout(Duration::from_secs(1), socket.write_all(chunk)).await {
            Ok(Ok(())) => sent += chunk.len(),
            _ => break,
        }
    }
    sent
}

/// Reads (and drops) until the server ends the connection; false when it is still open
/// after `within`.
async fn ends_within(socket: &mut TcpStream, within: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + within;
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        match tokio::time::timeout_at(deadline, socket.read(&mut buf)).await {
            Ok(Ok(0) | Err(_)) => return true,
            Ok(Ok(_)) => {}
            Err(_) => return false,
        }
    }
}

/// Every answer until the server ends the connection.
async fn answers_until_closed(c: &mut Client) -> Vec<Response> {
    let mut all = Vec::new();
    while let Some(r) = c.next_response().await {
        all.push(r);
    }
    all
}

/// Longer than the slow-reader rule needs to fire (5 s without progress, checked twice a
/// second).
const STALL_CLOSE: Duration = Duration::from_secs(7);

/// Keeps writing (nothing is read, so the server cannot make progress) until the server
/// resets the connection; false when it is still open after `within`. A server that closes
/// with unread requests in its buffer resets the connection.
async fn reset_within(socket: &mut TcpStream, within: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + within;
    loop {
        match tokio::time::timeout_at(deadline, socket.write_all(b"X")).await {
            Ok(Err(_)) => return true,
            Ok(Ok(())) => {}
            Err(_) => return false,
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_that_pipelines_requests_and_reads_nothing_holds_a_bounded_buffer() {
    let env = setup(None, (41_300, 41_309)).await;
    let feed = env.feed("h264_aac_spts.ts", 2_000);
    let mut c = Client::connect_with(env.port, Some(4096)).await;
    // Admitted, so the request cap before the admission does not apply.
    assert_eq!(c.request("DESCRIBE", "tv", &[]).await.status, 200);
    let one = Request::new("DESCRIBE", "rtsp://127.0.0.1/tv", 1).finish();
    let chunk = one.repeat(64 * 1024 / one.len());
    let sent = write_until_stalled(&mut c.socket, &chunk, FLOOD_LIMIT).await;
    // The server stops reading once the answers back up: the socket buffers fill.
    assert!(
        sent < FLOOD_LIMIT,
        "the server read {sent} bytes of requests"
    );
    // And it closes the connection as a slow reader.
    assert!(reset_within(&mut c.socket, STALL_CLOSE * 2).await);
    feed.abort();
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn garbage_after_a_parse_error_is_not_read() {
    let env = setup(None, (41_310, 41_319)).await;
    let feed = env.feed("h264_aac_spts.ts", 2_000);
    let mut c = Client::connect_with(env.port, Some(4096)).await;
    assert_eq!(c.request("DESCRIBE", "tv", &[]).await.status, 200);
    // Fill the way back first, then an oversized head and garbage behind it.
    let one = Request::new("OPTIONS", "*", 1).finish();
    let chunk = one.repeat(64 * 1024 / one.len());
    write_until_stalled(&mut c.socket, &chunk, 1 << 20).await;
    let mut bad = b"OPTIONS ".to_vec();
    bad.resize(20 * 1024, b'A');
    let _ = tokio::time::timeout(Duration::from_secs(1), c.socket.write_all(&bad)).await;
    let garbage = vec![b'A'; 64 * 1024];
    let sent = write_until_stalled(&mut c.socket, &garbage, FLOOD_LIMIT).await;
    assert!(
        sent < FLOOD_LIMIT,
        "the server read {sent} bytes of garbage"
    );
    assert!(reset_within(&mut c.socket, STALL_CLOSE * 2).await);
    feed.abort();
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_oversized_request_gets_400_and_the_connection_ends() {
    let env = setup(None, (41_320, 41_329)).await;
    let mut c = Client::connect(env.port).await;
    // A head over 16 KiB, then a valid request in the same write: only the 400 comes back.
    let mut bad = b"OPTIONS * RTSP/1.0\r\nCSeq: 1\r\nX-Pad: ".to_vec();
    bad.resize(20 * 1024, b'A');
    bad.extend_from_slice(b"\r\n\r\n");
    bad.extend_from_slice(&Request::new("OPTIONS", "*", 2).finish());
    c.socket.write_all(&bad).await.unwrap();
    let answers = answers_until_closed(&mut c).await;
    assert_eq!(answers.len(), 1, "{answers:?}");
    assert_eq!(answers[0].status, 400);
    // Garbage that is not RTSP at all, then a start line that is not a request.
    let mut c = Client::connect(env.port).await;
    c.socket
        .write_all(b"\x01\x02\x03 HELLO WORLD\r\n\r\n")
        .await
        .unwrap();
    let answers = answers_until_closed(&mut c).await;
    assert_eq!(
        answers.iter().map(|r| r.status).collect::<Vec<_>>(),
        vec![400]
    );
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nothing_is_answered_after_teardown() {
    let env = setup(None, (41_330, 41_339)).await;
    let mut c = Client::connect(env.port).await;
    let mut both = Request::new("TEARDOWN", "rtsp://127.0.0.1/tv", 1).finish();
    both.extend_from_slice(&Request::new("OPTIONS", "*", 2).finish());
    c.socket.write_all(&both).await.unwrap();
    let answers = answers_until_closed(&mut c).await;
    assert_eq!(
        answers.iter().map(Response::cseq).collect::<Vec<_>>(),
        vec![Some(1)]
    );
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn keepalives_do_not_hold_a_connection_that_is_never_admitted() {
    let env = setup_tweaked(None, |c| c.session_timeout = Duration::from_secs(2)).await;
    // OPTIONS every 300 ms: the connection still ends at the admission deadline.
    let mut c = Client::connect(env.port).await;
    let started = Instant::now();
    let mut answered = 0;
    while started.elapsed() < Duration::from_secs(6) {
        c.cseq += 1;
        let req = Request::new("OPTIONS", "*", c.cseq).finish();
        if c.socket.write_all(&req).await.is_err() {
            break;
        }
        match tokio::time::timeout(Duration::from_secs(2), c.next_response()).await {
            Ok(Some(r)) => {
                assert_eq!(r.status, 200);
                answered += 1;
            }
            _ => break,
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    let lived = started.elapsed();
    assert!(answered > 0);
    assert!(lived < Duration::from_secs(5), "lived {lived:?}");
    // At most 32 requests before the admission.
    let mut c = Client::connect(env.port).await;
    let mut all = Vec::new();
    for cseq in 1..=40 {
        all.extend(Request::new("OPTIONS", "*", cseq).finish());
    }
    c.socket.write_all(&all).await.unwrap();
    let answers = answers_until_closed(&mut c).await;
    assert_eq!(answers.len(), 32);
    env.stop().await;
}

/// A minimal RTCP receiver report (no report blocks).
const RTCP_RR: [u8; 8] = [0x80, 201, 0, 1, 0, 0, 0, 7];

/// DESCRIBE, SETUP of the video over TCP and PLAY.
async fn play_tcp(c: &mut Client) {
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
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sessions_time_out_without_keepalive_and_stay_with_rtcp() {
    let env = setup_tweaked(None, |c| {
        c.session_timeout = Duration::from_secs(2);
        c.udp_ports = (41_340, 41_349);
    })
    .await;
    let feed = env.feed("h264_aac_spts.ts", 2_000);
    let session_of = |n: usize| {
        let sessions = env.sessions.clone();
        async move {
            assert!(wait_until(WAIT, || sessions.list().len() == n).await);
            sessions.list().into_iter().last().unwrap()
        }
    };

    // UDP without any RTCP from the player: the session times out.
    let rtp_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let port = rtp_sock.local_addr().unwrap().port();
    let mut quiet = Client::connect(env.port).await;
    assert_eq!(quiet.request("DESCRIBE", "tv", &[]).await.status, 200);
    let transport = format!("RTP/AVP;unicast;client_port={port}-{}", port + 1);
    let r = quiet
        .request("SETUP", "tv/trackID=0", &[("Transport", &transport)])
        .await;
    assert_eq!(r.status, 200);
    assert_eq!(quiet.request("PLAY", "tv/", &[]).await.status, 200);
    let session = session_of(1).await;
    assert!(wait_until(Duration::from_secs(6), || session.is_closed()).await);
    assert_eq!(session.close_reason(), Some(REASON_TIMEOUT));

    // UDP with receiver reports to the server's RTCP port: it stays.
    let (rtp_sock, rtcp_sock) = loop {
        let a = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let p = a.local_addr().unwrap().port();
        if p % 2 == 0
            && let Ok(b) = UdpSocket::bind(("127.0.0.1", p + 1)).await
        {
            break (a, b);
        }
    };
    drop(rtp_sock);
    let port = rtcp_sock.local_addr().unwrap().port() - 1;
    let mut alive = Client::connect(env.port).await;
    assert_eq!(alive.request("DESCRIBE", "tv", &[]).await.status, 200);
    let transport = format!("RTP/AVP;unicast;client_port={port}-{}", port + 1);
    let r = alive
        .request("SETUP", "tv/trackID=0", &[("Transport", &transport)])
        .await;
    assert_eq!(r.status, 200);
    let server_rtcp: u16 = r
        .header("Transport")
        .unwrap()
        .split(';')
        .find_map(|p| p.strip_prefix("server_port="))
        .and_then(|p| p.split('-').nth(1))
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(alive.request("PLAY", "tv/", &[]).await.status, 200);
    let session = session_of(1).await;
    let until = Instant::now() + Duration::from_secs(5);
    while Instant::now() < until {
        rtcp_sock
            .send_to(&RTCP_RR, ("127.0.0.1", server_rtcp))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(400)).await;
    }
    assert!(!session.is_closed(), "{:?}", session.close_reason());
    drop(alive);
    assert!(wait_until(WAIT, || env.sessions.list().is_empty()).await);

    // TCP: a player that reads its interleaved media stays without RTCP or requests.
    let mut reader = Client::connect(env.port).await;
    play_tcp(&mut reader).await;
    let session = session_of(1).await;
    assert!(!reader.read_until(Duration::from_secs(5), |_| false).await);
    assert!(!session.is_closed(), "{:?}", session.close_reason());
    assert!(reader.frames.len() > 50);
    // Paused it sends nothing: RTCP on the interleaved channel keeps it.
    assert_eq!(reader.request("PAUSE", "tv/", &[]).await.status, 200);
    let until = Instant::now() + Duration::from_secs(5);
    let mut frame = vec![b'$', 1, 0, 8];
    frame.extend_from_slice(&RTCP_RR);
    while Instant::now() < until {
        reader.socket.write_all(&frame).await.unwrap();
        reader
            .read_until(Duration::from_millis(400), |_| false)
            .await;
    }
    assert!(!session.is_closed(), "{:?}", session.close_reason());
    // Without it, it times out.
    reader.read_until(Duration::from_secs(5), |_| false).await;
    assert!(session.is_closed());
    assert_eq!(session.close_reason(), Some(REASON_TIMEOUT));
    feed.abort();
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn connection_limits_refuse_the_next_connection() {
    let env = setup_tweaked(None, |c| c.max_connections_per_ip = 2).await;
    let mut held = Vec::new();
    for _ in 0..2 {
        let mut c = Client::connect(env.port).await;
        assert_eq!(c.request("OPTIONS", "*", &[]).await.status, 200);
        held.push(c);
    }
    let mut third = Client::connect(env.port).await;
    assert!(ends_within(&mut third.socket, Duration::from_secs(3)).await);
    held.pop();
    // The slot comes back when a connection ends.
    let mut ok = false;
    for _ in 0..20 {
        let mut c = Client::connect(env.port).await;
        c.cseq += 1;
        c.socket
            .write_all(&Request::new("OPTIONS", "*", c.cseq).finish())
            .await
            .unwrap();
        if let Ok(Some(r)) = tokio::time::timeout(Duration::from_secs(1), c.next_response()).await {
            ok = r.status == 200;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(ok);
    env.stop().await;

    let env = setup_tweaked(None, |c| c.max_connections = 1).await;
    let mut first = Client::connect(env.port).await;
    assert_eq!(first.request("OPTIONS", "*", &[]).await.status, 200);
    let mut second = Client::connect(env.port).await;
    assert!(ends_within(&mut second.socket, Duration::from_secs(3)).await);
    drop(first);
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn five_failures_block_the_client_network() {
    let env = setup(None, (41_350, 41_359)).await;
    let feed = env.feed("h264_aac_spts.ts", 2_000);
    let mut c = Client::connect(env.port).await;
    assert_eq!(c.request("DESCRIBE", "tv", &[]).await.status, 200);
    for _ in 0..5 {
        let mut u = Client::connect(env.port).await;
        assert_eq!(u.request("DESCRIBE", "nothing", &[]).await.status, 404);
    }
    // Now even the existing path is refused for this network.
    let mut d = Client::connect(env.port).await;
    assert_eq!(d.request("DESCRIBE", "tv", &[]).await.status, 404);
    feed.abort();
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pause_then_play_resumes_at_a_keyframe() {
    let env = setup(None, (41_360, 41_369)).await;
    let feed = env.feed("h264_aac_spts.ts", 2_000);
    let mut c = Client::connect(env.port).await;
    play_tcp(&mut c).await;
    assert!(
        c.read_until(WAIT, |f| f.iter().filter(|(ch, _)| *ch == 0).count() > 30)
            .await
    );
    assert_eq!(c.request("PAUSE", "tv/", &[]).await.status, 200);
    // Drain what was under way, then nothing more comes.
    c.read_until(Duration::from_millis(500), |_| false).await;
    let last_seq = rtp(&c.frames.iter().rev().find(|(ch, _)| *ch == 0).unwrap().1).2;
    c.frames.clear();
    c.read_until(Duration::from_secs(2), |_| false).await;
    assert!(
        c.frames.iter().all(|(ch, _)| *ch != 0),
        "media while paused"
    );
    assert_eq!(c.request("PLAY", "tv/", &[]).await.status, 200);
    assert!(
        c.read_until(WAIT, |f| f.iter().any(|(ch, _)| *ch == 0))
            .await
    );
    let first = &c.frames.iter().find(|(ch, _)| *ch == 0).unwrap().1;
    assert_eq!(
        first[12] & 0x1F,
        7,
        "the first NAL unit after PLAY is the SPS"
    );
    assert_eq!(
        rtp(first).2,
        last_seq.wrapping_add(1),
        "sequence numbers go on"
    );
    feed.abort();
    env.stop().await;
}

/// SETUP of the video over UDP to a fixed (unused) client port pair.
async fn setup_udp(c: &mut Client) -> u16 {
    if c.session.is_none() {
        let r = c.request("DESCRIBE", "tv", &[]).await;
        assert_eq!(r.status, 200);
    }
    c.request(
        "SETUP",
        "tv/trackID=0",
        &[("Transport", "RTP/AVP;unicast;client_port=9-10")],
    )
    .await
    .status
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn udp_port_pairs_return_to_the_pool() {
    // One pair in the pool.
    let env = setup(None, (41_370, 41_371)).await;
    let feed = env.feed("h264_aac_spts.ts", 2_000);
    let mut a = Client::connect(env.port).await;
    assert_eq!(setup_udp(&mut a).await, 200);
    let mut b = Client::connect(env.port).await;
    assert_eq!(setup_udp(&mut b).await, 461, "the pool is used up");
    assert_eq!(a.request("TEARDOWN", "tv/", &[]).await.status, 200);
    // After TEARDOWN the pair is free again.
    let mut status = 0;
    for _ in 0..50 {
        status = setup_udp(&mut b).await;
        if status == 200 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(status, 200);
    // And after a disconnect.
    drop(b);
    let mut c = Client::connect(env.port).await;
    let mut status = 0;
    for _ in 0..50 {
        status = setup_udp(&mut c).await;
        if status == 200 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(status, 200);
    feed.abort();
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_path_per_connection_and_free_interleaved_channels() {
    let env = setup(None, (41_380, 41_389)).await;
    let feed = env.feed("h264_aac_spts.ts", 2_000);
    let mut c = Client::connect(env.port).await;
    assert_eq!(c.request("DESCRIBE", "tv", &[]).await.status, 200);
    let r = c
        .request(
            "SETUP",
            "other/trackID=0",
            &[("Transport", "RTP/AVP/TCP;interleaved=0-1")],
        )
        .await;
    assert_eq!(r.status, 459);
    let r = c
        .request(
            "SETUP",
            "tv/trackID=0",
            &[("Transport", "RTP/AVP/TCP;interleaved=0-1")],
        )
        .await;
    assert_eq!(r.status, 200);
    // The audio asks for the video's RTCP channel: it gets a free pair instead.
    let r = c
        .request(
            "SETUP",
            "tv/trackID=1",
            &[("Transport", "RTP/AVP/TCP;interleaved=1-2")],
        )
        .await;
    assert_eq!(r.status, 200);
    assert!(
        r.header("Transport")
            .unwrap()
            .starts_with("RTP/AVP/TCP;unicast;interleaved=2-3;"),
        "{r:?}"
    );
    feed.abort();
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn secrets_in_the_query_are_redacted_in_the_session_record() {
    let gate = Arc::new(Gate::default());
    let env = setup(Some(gate.clone()), (41_390, 41_399)).await;
    let feed = env.feed("h264_aac_spts.ts", 2_000);
    let mut c = Client::connect(env.port).await;
    let r = c
        .request("DESCRIBE", "tv?token=good&password=hunter2&tracks=v1", &[])
        .await;
    assert_eq!(r.status, 200);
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
    let query = env.sessions.list()[0].query().to_vec();
    let value = |k: &str| query.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    assert_ne!(value("token").as_deref(), Some("good"));
    assert_ne!(value("password").as_deref(), Some("hunter2"));
    assert_eq!(value("tracks").as_deref(), Some("v1"));
    let shown = format!("{query:?}");
    assert!(
        !shown.contains("good") && !shown.contains("hunter2"),
        "{shown}"
    );
    feed.abort();
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_changed_audio_track_ends_the_session() {
    let env = setup(None, (41_400, 41_409)).await;
    let feed = env.feed("h264_aac_spts.ts", 2_000);
    let mut c = Client::connect(env.port).await;
    assert_eq!(c.request("DESCRIBE", "tv", &[]).await.status, 200);
    for (track, ch) in [(0, "0-1"), (1, "2-3")] {
        let r = c
            .request(
                "SETUP",
                &format!("tv/trackID={track}"),
                &[("Transport", &format!("RTP/AVP/TCP;interleaved={ch}"))],
            )
            .await;
        assert_eq!(r.status, 200);
    }
    assert_eq!(c.request("PLAY", "tv/", &[]).await.status, 200);
    assert!(
        c.read_until(WAIT, |f| f.iter().any(|(ch, _)| *ch == 2))
            .await
    );
    assert!(wait_until(WAIT, || env.sessions.list().len() == 1).await);
    let session = Arc::clone(&env.sessions.list()[0]);
    // The source fails over to one whose audio is Opus: the SDP the player has is wrong.
    feed.abort();
    let feed = env.feed("h264_opus_spts.ts", 2_000);
    assert!(wait_until(WAIT, || session.is_closed()).await);
    assert_eq!(session.close_reason(), Some(REASON_STREAM_STOPPED));
    // No Opus packet went out on the AAC track.
    c.read_until(WAIT, |_| false).await;
    assert!(
        c.frames
            .iter()
            .filter(|(ch, _)| *ch == 2)
            .all(|(_, d)| rtp(d).1 == 97 && d.len() > 14 && d[12..14] == [0x00, 0x10])
    );
    // A new player gets the new description.
    let mut d = Client::connect(env.port).await;
    let sdp = sdp_of(&d.request("DESCRIBE", "tv", &[]).await);
    assert!(sdp.contains("opus/48000"), "{sdp}");
    feed.abort();
    env.stop().await;
}

/// A backend that never answers.
#[derive(Debug)]
struct Stuck;

#[async_trait]
impl AccessDecider for Stuck {
    async fn decide(&self, _request: &AccessRequest) -> Decision {
        std::future::pending().await
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stopping_the_server_ends_a_connection_waiting_for_the_backend() {
    let env = setup(Some(Arc::new(Stuck)), (41_410, 41_419)).await;
    let mut c = Client::connect(env.port).await;
    c.socket
        .write_all(&Request::new("DESCRIBE", "rtsp://127.0.0.1/tv", 1).finish())
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let stopped = Instant::now();
    env.server.stop().await;
    assert!(ends_within(&mut c.socket, Duration::from_secs(3)).await);
    assert!(stopped.elapsed() < Duration::from_secs(4));
    env.cancel.cancel();
    let _ = tokio::time::timeout(WAIT, env.task).await;
}
