//! Receivers for gammity's outputs: a UDP socket and a plain HTTP client for `/play/{id}`.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gammity_ts::packet::TS_PACKET_SIZE;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpStream, UdpSocket};
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::process::{Gammity, TempDir};

/// How long a scenario may take to deliver its capture.
pub const CAPTURE_TIMEOUT: Duration = Duration::from_secs(30);

/// A captured stream, aligned to whole packets, with a helper to write it to disk for the
/// external validators.
#[derive(Debug)]
pub struct Capture {
    /// The bytes (a whole number of 188-byte packets).
    pub data: Vec<u8>,
    dir: TempDir,
}

impl Capture {
    /// Wraps bytes (truncated to whole packets).
    pub fn from_bytes(data: Vec<u8>) -> Self {
        Self::new(data)
    }

    fn new(mut data: Vec<u8>) -> Self {
        data.truncate(data.len() / TS_PACKET_SIZE * TS_PACKET_SIZE);
        Self {
            data,
            dir: TempDir::new("capture"),
        }
    }

    /// Writes the capture to a file in a temporary directory and returns its path.
    pub fn path(&self) -> PathBuf {
        let path = self.dir.path().join("capture.ts");
        std::fs::write(&path, &self.data).expect("write capture");
        path
    }
}

/// Receive buffer sizes the UDP receiver asks for, largest first (the kernel caps them at
/// `net.core.rmem_max`, macOS refuses sizes above `kern.ipc.maxsockbuf`). The 212 KiB Linux
/// default holds less than 100 ms of a 20 Mbit/s multiplex, so a receiver task that is not
/// scheduled for a moment (a loaded test machine, a large copy of the capture) would lose
/// datagrams in the kernel, and the scenario would report continuity errors gammity never
/// made.
const UDP_RECEIVE_BUFFERS: [usize; 4] = [16 << 20, 8 << 20, 4 << 20, 2 << 20];

/// A UDP receiver collecting everything sent to its port.
///
/// The receive task never waits for the capture buffer: while a reader holds it, datagrams
/// collect in a local buffer and are appended at the next chance. [`UdpCapture::dropped`]
/// reports datagrams the kernel dropped for lack of buffer space (Linux), so a scenario can
/// tell a loss in the receiver from a loss in gammity.
#[derive(Debug)]
pub struct UdpCapture {
    /// The loopback port gammity's UDP output must target.
    pub port: u16,
    buf: Arc<Mutex<Vec<u8>>>,
    task: JoinHandle<()>,
}

impl UdpCapture {
    /// Binds a receiver on a free loopback port and starts collecting.
    pub async fn start() -> Self {
        let socket = bind_receiver().expect("bind receiver");
        let port = socket.local_addr().expect("addr").port();
        let buf = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&buf);
        let task = tokio::spawn(async move {
            let mut dgram = vec![0u8; 65536];
            let mut pending: Vec<u8> = Vec::new();
            loop {
                let received = if pending.is_empty() {
                    socket.recv(&mut dgram).await.map(Some)
                } else {
                    // Flush what is pending even when nothing more arrives.
                    tokio::time::timeout(Duration::from_millis(5), socket.recv(&mut dgram))
                        .await
                        .unwrap_or(Ok(0))
                        .map(|n| (n > 0).then_some(n))
                };
                match received {
                    Ok(Some(n)) => pending.extend_from_slice(&dgram[..n]),
                    Ok(None) => {}
                    Err(_) => break,
                }
                if let Ok(mut all) = sink.try_lock() {
                    all.extend_from_slice(&pending);
                    pending.clear();
                }
            }
        });
        Self { port, buf, task }
    }

    /// Bytes received so far.
    pub fn len(&self) -> usize {
        self.buf.lock().expect("capture buffer").len()
    }

    /// True when nothing was received yet.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Panics when the kernel dropped datagrams on the receiver: the capture is then not
    /// what gammity sent, and a continuity error in it says nothing about gammity.
    pub fn assert_no_receiver_loss(&self, what: &str) {
        if let Some(n) = self.dropped() {
            assert_eq!(
                n, 0,
                "{what}: the test receiver dropped {n} datagram(s) (kernel receive buffer full); the capture is incomplete"
            );
        }
    }

    /// Waits until at least `want` bytes arrived, then returns everything captured so far.
    /// Panics (with the gammity log) on timeout.
    pub async fn collect(&self, want: usize, gammity: &mut Gammity) -> Capture {
        let deadline = Instant::now() + CAPTURE_TIMEOUT;
        loop {
            let len = self.len();
            if len >= want {
                break;
            }
            gammity.assert_alive();
            assert!(
                Instant::now() < deadline,
                "UDP capture: only {len} of {want} bytes after {CAPTURE_TIMEOUT:?}\n{}",
                gammity.log()
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        Capture::new(self.buf.lock().expect("capture buffer").clone())
    }

    /// Like [`UdpCapture::collect`] without a gammity process: waits up to `timeout` for
    /// `want` bytes and returns what arrived.
    pub async fn wait(&self, want: usize, timeout: Duration) -> Capture {
        let deadline = Instant::now() + timeout;
        while self.len() < want && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        Capture::new(self.buf.lock().expect("capture buffer").clone())
    }

    /// Datagrams the kernel dropped on this socket because its receive buffer was full
    /// (`drops` in `/proc/net/udp`). `None` where that is not available (not Linux).
    pub fn dropped(&self) -> Option<u64> {
        udp_drops(self.port)
    }
}

/// A loopback UDP socket on a free port with the largest receive buffer the system allows.
fn bind_receiver() -> std::io::Result<UdpSocket> {
    use socket2::{Domain, Protocol, Socket, Type};
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    // Best effort: a smaller buffer still works, it only tolerates shorter stalls.
    for size in UDP_RECEIVE_BUFFERS {
        if socket.set_recv_buffer_size(size).is_ok() {
            break;
        }
    }
    socket.bind(&std::net::SocketAddr::from(([127, 0, 0, 1], 0)).into())?;
    socket.set_nonblocking(true)?;
    UdpSocket::from_std(socket.into())
}

/// The `drops` counter of the IPv4 UDP socket bound to `port`, from `/proc/net/udp`.
fn udp_drops(port: u16) -> Option<u64> {
    let table = std::fs::read_to_string("/proc/net/udp").ok()?;
    let local = format!(":{port:04X}");
    table.lines().skip(1).find_map(|line| {
        let mut fields = line.split_whitespace();
        if !fields.nth(1)?.ends_with(&local) {
            return None;
        }
        fields.last()?.parse().ok()
    })
}

impl Drop for UdpCapture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Response of [`http_get`].
#[derive(Debug)]
pub struct HttpResponse {
    /// Status code.
    pub status: u16,
    /// Header lines, lower-cased names.
    pub headers: Vec<(String, String)>,
    /// Body bytes read before the reader stopped.
    pub body: Vec<u8>,
}

impl HttpResponse {
    /// First header with this (lower-case) name.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }
}

/// One `GET` over HTTP/1.0 (no chunked framing): reads the body until `want` bytes arrived,
/// the server closed, or `timeout` passed. Returns whatever was read.
pub async fn http_get(
    port: u16,
    path: &str,
    want: usize,
    timeout: Duration,
) -> std::io::Result<HttpResponse> {
    let deadline = Instant::now() + timeout;
    let mut conn = TcpStream::connect(("127.0.0.1", port)).await?;
    conn.write_all(
        format!(
            "GET {path} HTTP/1.0\r\nHost: 127.0.0.1\r\n{}\r\n",
            crate::auth::header_for(path)
        )
        .as_bytes(),
    )
    .await?;
    let mut raw = Vec::new();
    let mut head_end = None;
    let mut chunk = vec![0u8; 16 * 1024];
    while head_end.is_none_or(|h| raw.len() < h + want) {
        let read = tokio::time::timeout_at(deadline, conn.read(&mut chunk)).await;
        match read {
            Ok(Ok(0)) | Err(_) => break,
            Ok(Ok(n)) => raw.extend_from_slice(&chunk[..n]),
            Ok(Err(e)) => return Err(e),
        }
        if head_end.is_none() {
            head_end = raw.windows(4).position(|w| w == b"\r\n\r\n").map(|p| p + 4);
        }
    }
    let head_end = head_end.ok_or_else(|| std::io::Error::other("no HTTP response head"))?;
    let head = String::from_utf8_lossy(&raw[..head_end]).into_owned();
    let mut lines = head.lines();
    let status = lines
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| std::io::Error::other("bad status line"))?;
    let headers = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(n, v)| (n.trim().to_ascii_lowercase(), v.trim().to_owned()))
        .collect();
    Ok(HttpResponse {
        status,
        headers,
        body: raw[head_end..].to_vec(),
    })
}

/// Plays `/play/{stream}` until `want` body bytes arrived; retries while the stream is not
/// up yet (404/503, connection errors). Panics (with the gammity log) on timeout.
pub async fn play(gammity: &mut Gammity, stream: &str, want: usize) -> Capture {
    let deadline = Instant::now() + CAPTURE_TIMEOUT;
    let path = format!("/play/{stream}");
    loop {
        gammity.assert_alive();
        let remaining = deadline.saturating_duration_since(Instant::now());
        if let Ok(resp) = http_get(
            gammity.http_port,
            &path,
            want,
            remaining.min(Duration::from_secs(20)),
        )
        .await
        {
            if resp.status == 200 && resp.body.len() >= want {
                assert_eq!(
                    resp.header("content-type"),
                    Some("video/mp2t"),
                    "play content type"
                );
                return Capture::new(resp.body);
            }
            if resp.status == 200 {
                eprintln!(
                    "play: stream ended after {} of {want} bytes",
                    resp.body.len()
                );
            }
        }
        assert!(
            Instant::now() < deadline,
            "GET {path}: no {want} bytes of TS within {CAPTURE_TIMEOUT:?}\n{}",
            gammity.log()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}
