//! End-to-end tests of the play router with a real server on a loopback port: mock source ->
//! passthrough stream -> HTTP-TS output -> HTTP client (raw TCP, and `ffprobe` when it is
//! installed).

#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gammity_api::{PlayState, router_with_play, serve_router};
use gammity_config::model::HttpTsOutput;
use gammity_core::mock::{MockSourceFactory, wait_until};
use gammity_core::{
    ApplyPlan, OutputId, OutputSpec, SessionRegistry, SourceRegistry, StreamId, Supervisor,
    SupervisorConfig, TaskTracker,
};
use gammity_output::testing::{
    ffprobe_available, probe_codecs, read_fixture, spawn_steady_feeder, stream_spec,
};
use gammity_output::{HttpTsFactory, PlayRegistry};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

const WAIT: Duration = Duration::from_secs(10);
const TS_PACKET_SIZE: usize = 188;

struct Env {
    sup: Supervisor,
    source: MockSourceFactory,
    play: PlayRegistry,
    addr: SocketAddr,
    cancel: CancellationToken,
    server: JoinHandle<()>,
    feeder: JoinHandle<()>,
}

impl Env {
    /// A stream `s1` with one HTTP-TS output, a server, and the fixture looping in.
    async fn start(output: serde_json::Value, kbps: u64) -> Self {
        let play = PlayRegistry::new(SessionRegistry::new());
        let mut cfg = serde_json::json!({ "id": "web" });
        for (k, v) in output.as_object().into_iter().flatten() {
            cfg[k] = v.clone();
        }
        let cfg: HttpTsOutput = serde_json::from_value(cfg).unwrap();
        let spec = OutputSpec {
            id: OutputId::new("web"),
            fingerprint: 1,
            factory: Arc::new(HttpTsFactory::new("s1", &cfg, play.clone()).unwrap()),
            gate: gammity_core::gate::SendGate::open(),
        };
        let source = MockSourceFactory::new("mock://play");
        let mut sup = Supervisor::new(
            SourceRegistry::new(TaskTracker::new()),
            SupervisorConfig::default(),
        );
        let state = PlayState::new(play.clone(), sup.view());
        sup.apply(ApplyPlan::Add(stream_spec("s1", &source, vec![spec])))
            .await;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let cancel = CancellationToken::new();
        let server = {
            let cancel = cancel.clone();
            let app = router_with_play(Some(state));
            tokio::spawn(async move {
                let _ = serve_router(listener, cancel, app).await;
            })
        };
        let feeder = spawn_steady_feeder(source.clone(), read_fixture("h264_aac_spts.ts"), kbps);
        let env = Self {
            sup,
            source,
            play,
            addr,
            cancel,
            server,
            feeder,
        };
        // Clients may only connect once the stream has published its PAT/PMT.
        let view = env.sup.view();
        assert!(
            wait_until(WAIT, || {
                view.stream(&StreamId::new("s1"))
                    .is_some_and(|i| !i.psi.packets().is_empty())
                    && !env.play.paths().is_empty()
            })
            .await,
            "stream did not publish PSI / output did not register"
        );
        env
    }

    async fn stop(mut self) {
        self.feeder.abort();
        self.cancel.cancel();
        let _ = self.server.await;
        self.sup.shutdown().await;
    }

    fn sessions(&self) -> &SessionRegistry {
        self.play.sessions()
    }
}

/// A minimal HTTP/1.1 client over a raw socket.
struct Client {
    stream: TcpStream,
    /// Bytes read past the end of the headers.
    pending: Vec<u8>,
    status: u16,
    headers: String,
}

impl Client {
    async fn request(addr: SocketAddr, method: &str, path: &str) -> Self {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        let req = format!(
            "{method} {path} HTTP/1.1\r\nHost: test\r\nUser-Agent: gammity-test/1.0\r\n\r\n"
        );
        stream.write_all(req.as_bytes()).await.unwrap();
        let mut buf = Vec::new();
        let mut tmp = [0u8; 4096];
        let end = loop {
            if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break i;
            }
            let n = tokio::time::timeout(WAIT, stream.read(&mut tmp))
                .await
                .expect("no response")
                .unwrap();
            assert!(n > 0, "connection closed before the headers ended");
            buf.extend_from_slice(&tmp[..n]);
        };
        let head = String::from_utf8_lossy(&buf[..end]).into_owned();
        let status = head
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .unwrap();
        Self {
            stream,
            pending: buf[end + 4..].to_vec(),
            status,
            headers: head.to_lowercase(),
        }
    }

    async fn get(addr: SocketAddr, path: &str) -> Self {
        Self::request(addr, "GET", path).await
    }

    async fn fill(&mut self) -> std::io::Result<usize> {
        let mut tmp = [0u8; 65536];
        let n = self.stream.read(&mut tmp).await?;
        self.pending.extend_from_slice(&tmp[..n]);
        Ok(n)
    }

    /// Reads chunked body bytes until at least `n` payload bytes are decoded.
    async fn read_body(&mut self, n: usize) -> Vec<u8> {
        let mut body = Vec::new();
        while body.len() < n {
            // One chunk: "<hex>\r\n<data>\r\n".
            let (size, header_len) = loop {
                if let Some(i) = self.pending.windows(2).position(|w| w == b"\r\n") {
                    let size = usize::from_str_radix(
                        std::str::from_utf8(&self.pending[..i]).unwrap().trim(),
                        16,
                    )
                    .expect("chunk size");
                    break (size, i + 2);
                }
                let got = tokio::time::timeout(WAIT, self.fill())
                    .await
                    .expect("body read timed out")
                    .expect("read failed");
                assert!(got > 0, "stream ended after {} bytes", body.len());
            };
            while self.pending.len() < header_len + size + 2 {
                let got = tokio::time::timeout(WAIT, self.fill())
                    .await
                    .expect("body read timed out")
                    .expect("read failed");
                assert!(got > 0, "stream ended inside a chunk");
            }
            body.extend_from_slice(&self.pending[header_len..header_len + size]);
            self.pending.drain(..header_len + size + 2);
        }
        body
    }

    /// Reads and discards until the response ends: the closing chunk of a clean end, or EOF
    /// or a reset when the server drops the connection.
    async fn drain_until_closed(&mut self, within: Duration) -> bool {
        let deadline = Instant::now() + within;
        let mut tmp = [0u8; 65536];
        let mut tail: Vec<u8> = std::mem::take(&mut self.pending);
        while Instant::now() < deadline {
            if tail.ends_with(b"0\r\n\r\n") {
                return true;
            }
            match tokio::time::timeout(Duration::from_millis(500), self.stream.read(&mut tmp)).await
            {
                Ok(Ok(0) | Err(_)) => return true,
                Ok(Ok(n)) => {
                    tail.extend_from_slice(&tmp[..n]);
                    let keep = tail.len().saturating_sub(16);
                    tail.drain(..keep);
                }
                Err(_) => {}
            }
        }
        false
    }
}

fn pid_of(packet: &[u8]) -> u16 {
    (u16::from(packet[1] & 0x1F) << 8) | u16::from(packet[2])
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn serves_mpegts_that_starts_with_pat_and_pmt() {
    let env = Env::start(serde_json::json!({}), 4000).await;
    let mut c = Client::get(env.addr, "/play/s1").await;
    assert_eq!(c.status, 200);
    assert!(
        c.headers.contains("content-type: video/mp2t"),
        "{}",
        c.headers
    );
    assert!(c.headers.contains("transfer-encoding: chunked"));

    let body = c.read_body(60 * TS_PACKET_SIZE).await;
    assert!(body.len() >= 60 * TS_PACKET_SIZE);
    let packets: Vec<&[u8]> = body
        .as_chunks::<TS_PACKET_SIZE>()
        .0
        .iter()
        .map(|p| p.as_slice())
        .collect();
    assert!(packets.iter().all(|p| p[0] == 0x47), "TS must stay aligned");
    // The fixture has its PMT on 0x1000: the response starts with PAT then PMT.
    assert_eq!(pid_of(packets[0]), 0, "first packet is the PAT");
    assert_eq!(pid_of(packets[1]), 0x1000, "second packet is the PMT");

    // `.ts` alias, HEAD, other methods, unknown stream and the API still behave.
    let alias = Client::get(env.addr, "/play/s1.ts").await;
    assert_eq!(alias.status, 200);
    let head = Client::request(env.addr, "HEAD", "/play/s1").await;
    assert_eq!(head.status, 200);
    assert!(head.headers.contains("video/mp2t"));
    assert_eq!(
        Client::request(env.addr, "POST", "/play/s1").await.status,
        405
    );
    assert_eq!(Client::get(env.addr, "/play/nope").await.status, 404);
    assert_eq!(Client::get(env.addr, "/api/v1/health").await.status, 200);
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn session_appears_with_details_and_disappears() {
    let env = Env::start(serde_json::json!({}), 4000).await;
    assert!(env.sessions().is_empty());
    let mut c = Client::get(env.addr, "/play/s1").await;
    c.read_body(10 * TS_PACKET_SIZE).await;

    let snaps = env.sessions().snapshots();
    assert_eq!(snaps.len(), 1);
    let s = &snaps[0];
    assert_eq!(s.stream.as_str(), "s1");
    assert_eq!(s.output.as_str(), "web");
    assert_eq!(s.user_agent.as_deref(), Some("gammity-test/1.0"));
    assert!(s.remote.is_some_and(|a| a.ip().is_loopback()));
    assert!(s.bytes_sent > 0);

    drop(c);
    assert!(
        wait_until(WAIT, || env.sessions().is_empty()).await,
        "session must be removed after the client leaves"
    );
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn max_clients_answers_503_until_a_slot_frees_up() {
    let env = Env::start(serde_json::json!({ "max_clients": 1 }), 4000).await;
    let mut first = Client::get(env.addr, "/play/s1").await;
    first.read_body(TS_PACKET_SIZE).await;
    let second = Client::get(env.addr, "/play/s1").await;
    assert_eq!(second.status, 503);
    assert!(second.headers.contains("retry-after"));
    assert_eq!(env.sessions().len(), 1);

    drop(first);
    assert!(wait_until(WAIT, || env.sessions().is_empty()).await);
    let third = Client::get(env.addr, "/play/s1").await;
    assert_eq!(third.status, 200);
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_registry_can_close_a_session_by_id() {
    let env = Env::start(serde_json::json!({}), 4000).await;
    let mut c = Client::get(env.addr, "/play/s1").await;
    c.read_body(TS_PACKET_SIZE).await;
    let id = env.sessions().snapshots()[0].id;
    assert!(env.sessions().close(id, "closed_by_admin"));
    assert!(
        c.drain_until_closed(Duration::from_secs(10)).await,
        "client must be disconnected"
    );
    assert!(wait_until(WAIT, || env.sessions().is_empty()).await);
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn custom_path_is_served_and_removed_with_the_stream() {
    let env = Env::start(serde_json::json!({ "path": "/live/{id}.ts" }), 4000).await;
    assert!(wait_until(WAIT, || env.play.lookup("/live/s1.ts").is_some()).await);
    assert_eq!(Client::get(env.addr, "/play/s1").await.status, 404);
    let mut c = Client::get(env.addr, "/live/s1.ts").await;
    assert_eq!(c.status, 200);
    c.read_body(TS_PACKET_SIZE).await;

    // Removing the stream stops the output: the path goes away and the client is cut.
    let mut env = env;
    env.sup.apply(ApplyPlan::Remove(StreamId::new("s1"))).await;
    assert!(c.drain_until_closed(Duration::from_secs(10)).await);
    assert!(env.play.lookup("/live/s1.ts").is_none());
    assert!(wait_until(WAIT, || env.sessions().is_empty()).await);
    env.stop().await;
}

/// A client that stops reading is thrown out within 15 s and does not hinder a second
/// client, which keeps receiving the whole time.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stalled_client_is_dropped_within_15_seconds_without_hindering_another() {
    // 40 Mbit/s fills the socket buffers of the stalled client within a second or two. The
    // queue is large enough (512 KB is ~100 ms at this rate) that a descheduled test process
    // under heavy load does not make the healthy client a slow consumer as well.
    let env = Env::start(serde_json::json!({ "client_buffer_kb": 512 }), 40_000).await;
    let mut stalled = Client::get(env.addr, "/play/s1").await;
    let mut healthy = Client::get(env.addr, "/play/s1").await;
    healthy.read_body(10 * TS_PACKET_SIZE).await;
    assert_eq!(env.sessions().len(), 2);
    let stalled_id = env.sessions().snapshots()[0].id;
    let stalled_session = env.sessions().get(stalled_id).unwrap();

    // `healthy` reads all the time; `stalled` never reads again.
    let started = Instant::now();
    let mut healthy_bytes = 0usize;
    while !stalled_session.is_closed() && started.elapsed() < Duration::from_secs(15) {
        healthy_bytes += healthy.read_body(64 * TS_PACKET_SIZE).await.len();
    }
    let elapsed = started.elapsed();
    assert_eq!(
        stalled_session.close_reason(),
        Some("slow_consumer"),
        "stalled client still open after {elapsed:?}"
    );
    assert!(elapsed < Duration::from_secs(15), "took {elapsed:?}");
    assert!(
        wait_until(WAIT, || env.sessions().len() == 1).await,
        "stalled session must leave the registry"
    );

    // The healthy client was not slowed down: it keeps receiving after the other one left.
    let before = healthy_bytes;
    let more = healthy.read_body(500 * TS_PACKET_SIZE).await;
    assert!(more.len() >= 500 * TS_PACKET_SIZE);
    assert!(before > 0);
    assert!(
        more.as_chunks::<TS_PACKET_SIZE>()
            .0
            .iter()
            .all(|p| p[0] == 0x47),
        "healthy stream must stay aligned"
    );
    assert!(!env.sessions().list().iter().any(|s| s.is_closed()));

    // The kernel resets the stalled connection soon after (TCP_USER_TIMEOUT, Linux only), so
    // reading it ends instead of blocking for ever.
    if cfg!(target_os = "linux") {
        assert!(
            stalled.drain_until_closed(Duration::from_secs(30)).await,
            "stalled connection should be reset by the kernel"
        );
    }
    drop(stalled);
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ffprobe_recognises_the_program_on_play_url() {
    if !ffprobe_available() {
        eprintln!("skipping: ffprobe not installed");
        return;
    }
    let env = Env::start(serde_json::json!({}), 2000).await;
    let url = format!("http://{}/play/s1", env.addr);
    let codecs = probe_codecs(url, Duration::from_secs(30)).await;
    assert_eq!(codecs, Some(vec!["aac".to_owned(), "h264".to_owned()]));
    assert!(env.source.is_running());
    env.stop().await;
}
