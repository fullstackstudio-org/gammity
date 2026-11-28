//! Sources for gammity's inputs: a paced looping TS feed, sent over UDP, served over HTTP or
//! pushed through SRT, plus wrappers for external senders (ffmpeg, srt-live-transmit).

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::process::{Command, Stdio};
use std::time::Duration;

use gammity_srt::{SrtOptions, SrtServer};
use gammity_ts::packet::{PID_NULL, TS_PACKET_SIZE, TsPacket, set_cc, set_discontinuity};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::process::{ChildGuard, fixture_path};

/// Packets per datagram / SRT message (the usual 7 x 188 = 1316 bytes).
pub const PACKETS_PER_MESSAGE: usize = 7;

/// A fixture played over and over as one continuous stream.
///
/// Continuity counters are rewritten so they continue across passes, and the first PCR packet
/// of every PCR PID in every pass after the first carries the discontinuity indicator (the PCR jumps back).
/// The rate is the fixture's own average bitrate, measured from its PCRs.
#[derive(Debug, Clone)]
pub struct LoopingStream {
    packets: Vec<[u8; TS_PACKET_SIZE]>,
    pos: usize,
    passes: u64,
    cc: HashMap<u16, u8>,
    pcr_pids: HashSet<u16>,
    flagged: HashSet<u16>,
    /// Bytes per second.
    rate: f64,
}

impl LoopingStream {
    /// Loops the given TS data (a whole number of packets).
    pub fn new(data: &[u8]) -> Self {
        assert!(!data.is_empty() && data.len().is_multiple_of(TS_PACKET_SIZE));
        let packets: Vec<[u8; TS_PACKET_SIZE]> = data.as_chunks::<TS_PACKET_SIZE>().0.to_vec();
        let (mut pcr_pids, mut first_pid, mut first, mut last) = (HashSet::new(), None, None, None);
        for raw in &packets {
            let p = TsPacket::new(raw);
            if let Some(pcr) = p.pcr() {
                pcr_pids.insert(p.pid());
                // The rate is measured on the first PCR PID only.
                if first_pid.is_none_or(|x| x == p.pid()) {
                    first_pid = Some(p.pid());
                    first.get_or_insert(pcr.to_27mhz());
                    last = Some(pcr.to_27mhz());
                }
            }
        }
        let span_s = match (first, last) {
            (Some(f), Some(l)) if l > f => (l - f) as f64 / 27_000_000.0,
            _ => 2.0,
        };
        Self {
            rate: data.len() as f64 / span_s,
            packets,
            pos: 0,
            passes: 0,
            cc: HashMap::new(),
            pcr_pids,
            flagged: HashSet::new(),
        }
    }

    /// Loops a fixture from `tests/fixtures`.
    pub fn fixture(name: &str) -> Self {
        Self::new(&crate::process::fixture(name))
    }

    /// Average rate of the fixture in bytes per second.
    pub fn rate(&self) -> f64 {
        self.rate
    }

    /// The next packet of the endless stream.
    fn next_packet(&mut self) -> [u8; TS_PACKET_SIZE] {
        let mut raw = self.packets[self.pos];
        self.pos += 1;
        let wrapped = self.pos == self.packets.len();
        let (pid, has_payload, has_pcr) = {
            let p = TsPacket::new(&raw);
            (p.pid(), p.has_payload(), p.pcr().is_some())
        };
        if pid != PID_NULL && has_payload {
            let cc = self.cc.entry(pid).or_insert(raw[3] & 0x0F);
            set_cc(&mut raw, *cc).expect("set cc");
            *cc = (*cc + 1) & 0x0F;
        }
        if self.passes > 0 && has_pcr && self.pcr_pids.contains(&pid) && self.flagged.insert(pid) {
            set_discontinuity(&mut raw, true).expect("set discontinuity");
        }
        if wrapped {
            self.pos = 0;
            self.passes += 1;
            self.flagged.clear();
        }
        raw
    }

    /// The next `n` packets, concatenated.
    pub fn next_message(&mut self, n: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(n * TS_PACKET_SIZE);
        for _ in 0..n {
            out.extend_from_slice(&self.next_packet());
        }
        out
    }
}

/// Paces messages: message `i` is due at `start + i * interval`.
#[derive(Debug)]
struct Pacer {
    start: Instant,
    sent_bytes: f64,
    rate: f64,
}

impl Pacer {
    fn new(rate: f64) -> Self {
        Self {
            start: Instant::now(),
            sent_bytes: 0.0,
            rate,
        }
    }

    /// Waits until `bytes` more may go out, then books them.
    async fn wait(&mut self, bytes: usize) {
        let due = self.start + Duration::from_secs_f64(self.sent_bytes / self.rate);
        tokio::time::sleep_until(due).await;
        self.sent_bytes += bytes as f64;
    }
}

/// A background sender; the task is aborted on drop.
#[derive(Debug)]
pub struct Sender {
    task: JoinHandle<()>,
}

impl Drop for Sender {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Sends `stream` as paced UDP datagrams to `127.0.0.1:port` until dropped.
pub fn udp_sender(port: u16, mut stream: LoopingStream) -> Sender {
    let task = tokio::spawn(async move {
        let socket = UdpSocket::bind("127.0.0.1:0").await.expect("bind sender");
        socket
            .connect(("127.0.0.1", port))
            .await
            .expect("connect sender");
        let mut pacer = Pacer::new(stream.rate());
        loop {
            let msg = stream.next_message(PACKETS_PER_MESSAGE);
            pacer.wait(msg.len()).await;
            // The receiver may not be bound yet; a refused/lost datagram is fine.
            let _ = socket.send(&msg).await;
        }
    });
    Sender { task }
}

/// A tiny HTTP server that streams the looping fixture to every client (a live TS source).
/// Dropping it stops serving at once, also for connected clients (an abrupt source failure).
#[derive(Debug)]
pub struct HttpTsServer {
    /// `host:port` of the server.
    pub addr: SocketAddr,
    task: JoinHandle<()>,
}

impl HttpTsServer {
    /// Starts serving on a free loopback port.
    pub async fn start(stream: LoopingStream) -> Self {
        Self::start_on("127.0.0.1:0".parse().expect("addr"), stream).await
    }

    /// Starts serving on `addr` (for example the address of a server that was stopped, so an
    /// input pointing at it comes back).
    pub async fn start_on(addr: SocketAddr, stream: LoopingStream) -> Self {
        let listener = TcpListener::bind(addr).await.expect("bind http");
        let addr = listener.local_addr().expect("addr");
        let task = tokio::spawn(async move {
            // Dropping the server aborts this task and with it every client connection.
            let mut clients: Vec<AbortOnDrop> = Vec::new();
            loop {
                let Ok((conn, _)) = listener.accept().await else {
                    break;
                };
                let stream = stream.clone();
                clients.push(AbortOnDrop(tokio::spawn(serve_client(conn, stream))));
                clients.retain(|c| !c.0.is_finished());
            }
        });
        Self { addr, task }
    }

    /// URL of the (only) resource.
    pub fn url(&self) -> String {
        format!("http://{}/live.ts", self.addr)
    }
}

impl Drop for HttpTsServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Aborts the task when dropped.
struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn serve_client(mut conn: TcpStream, mut stream: LoopingStream) {
    // Read the request head; the path and headers do not matter.
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        match conn.read(&mut byte).await {
            Ok(1) => head.push(byte[0]),
            _ => return,
        }
    }
    let response = b"HTTP/1.1 200 OK\r\nContent-Type: video/mp2t\r\nConnection: close\r\n\r\n";
    if conn.write_all(response).await.is_err() {
        return;
    }
    let mut pacer = Pacer::new(stream.rate());
    loop {
        let msg = stream.next_message(PACKETS_PER_MESSAGE);
        pacer.wait(msg.len()).await;
        if conn.write_all(&msg).await.is_err() {
            return;
        }
    }
}

fn srt_options() -> SrtOptions {
    SrtOptions {
        latency: Duration::from_millis(200),
        connect_timeout: Duration::from_secs(2),
        local_ip: Some("127.0.0.1".parse().expect("ip")),
        ..SrtOptions::default()
    }
}

/// SRT caller that pushes `stream` to a gammity SRT listener on `port` (retrying the connect
/// until gammity listens).
pub fn srt_caller_sender(port: u16, mut stream: LoopingStream) -> Sender {
    let task = tokio::spawn(async move {
        let remote = format!("127.0.0.1:{port}");
        let conn = loop {
            match gammity_srt::connect(&remote, &srt_options()).await {
                Ok(conn) => break conn,
                Err(_) => tokio::time::sleep(Duration::from_millis(200)).await,
            }
        };
        let mut pacer = Pacer::new(stream.rate());
        loop {
            let msg = stream.next_message(PACKETS_PER_MESSAGE);
            pacer.wait(msg.len()).await;
            if conn.send(&msg).is_err() {
                return;
            }
        }
    });
    Sender { task }
}

/// SRT listener on `port` that pushes `stream` to the first caller (gammity in caller mode).
pub fn srt_listener_sender(port: u16, mut stream: LoopingStream) -> Sender {
    let task = tokio::spawn(async move {
        let mut server = SrtServer::bind(port, &srt_options(), None)
            .await
            .expect("bind SRT listener");
        while let Some(request) = server.next_request().await {
            let Ok(conn) = request.accept().await else {
                continue;
            };
            let mut pacer = Pacer::new(stream.rate());
            loop {
                let msg = stream.next_message(PACKETS_PER_MESSAGE);
                pacer.wait(msg.len()).await;
                if conn.send(&msg).is_err() {
                    break;
                }
            }
        }
    });
    Sender { task }
}

/// ffmpeg playing a fixture in real time (looped) to `url`, as an external sender.
pub fn ffmpeg_sender(fixture: &str, url: &str) -> ChildGuard {
    let child = Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-re",
            "-stream_loop",
            "-1",
        ])
        .arg("-i")
        .arg(fixture_path(fixture))
        .args(["-c", "copy", "-f", "mpegts"])
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn ffmpeg");
    ChildGuard(child)
}

/// ffmpeg receiving SRT from `url` (it retries in caller mode until the peer listens) and
/// re-muxing it (`-c copy`) to UDP datagrams on `127.0.0.1:udp_port`: an external libsrt
/// receiver for gammity's SRT output.
pub fn ffmpeg_srt_receiver(url: &str, udp_port: u16) -> ChildGuard {
    let child = Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-i", url])
        .args(["-map", "0", "-c", "copy", "-f", "mpegts"])
        .arg(format!("udp://127.0.0.1:{udp_port}?pkt_size=1316"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn ffmpeg");
    ChildGuard(child)
}

/// `srt-live-transmit` relaying UDP datagrams on `udp_port` to SRT port `srt_port`, as SRT
/// `mode` (`caller` or `listener`): a libsrt peer that is not ffmpeg.
pub fn srt_live_transmit(udp_port: u16, srt_port: u16, mode: &str) -> ChildGuard {
    let child = Command::new("srt-live-transmit")
        .arg(format!("udp://127.0.0.1:{udp_port}"))
        .arg(format!(
            "srt://127.0.0.1:{srt_port}?mode={mode}&latency=200&transtype=live"
        ))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn srt-live-transmit");
    ChildGuard(child)
}
