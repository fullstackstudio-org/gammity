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

/// A UDP receiver collecting everything sent to its port.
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
        let socket = UdpSocket::bind("127.0.0.1:0").await.expect("bind receiver");
        let port = socket.local_addr().expect("addr").port();
        let buf = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&buf);
        let task = tokio::spawn(async move {
            let mut dgram = vec![0u8; 65536];
            while let Ok(n) = socket.recv(&mut dgram).await {
                sink.lock()
                    .expect("capture buffer")
                    .extend_from_slice(&dgram[..n]);
            }
        });
        Self { port, buf, task }
    }

    /// Waits until at least `want` bytes arrived, then returns everything captured so far.
    /// Panics (with the gammity log) on timeout.
    pub async fn collect(&self, want: usize, gammity: &mut Gammity) -> Capture {
        let deadline = Instant::now() + CAPTURE_TIMEOUT;
        loop {
            let len = self.buf.lock().expect("capture buffer").len();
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
    conn.write_all(format!("GET {path} HTTP/1.0\r\nHost: 127.0.0.1\r\n\r\n").as_bytes())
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
