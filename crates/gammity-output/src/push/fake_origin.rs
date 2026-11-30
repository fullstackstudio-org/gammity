//! A fake HTTP origin for the push tests: a tiny HTTP/1.1 server that records every request
//! (the body of a chunked request while it arrives) and answers as a script says. Tests never
//! talk to a real CDN or object store.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

/// One request as the origin saw it.
#[derive(Debug, Clone, Default)]
pub(crate) struct Seen {
    pub method: String,
    /// Path and query as sent.
    pub target: String,
    /// Header names in lower case.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// The request body ended (a chunked body had its last chunk).
    pub complete: bool,
}

impl Seen {
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    /// The path without the query.
    pub(crate) fn path(&self) -> &str {
        self.target.split('?').next().unwrap_or("")
    }
}

/// How the origin answers one request.
#[derive(Debug, Clone)]
pub(crate) struct Reply {
    pub status: u16,
    pub delay: Duration,
    /// Sent as `Location` (for 3xx).
    pub location: Option<String>,
    /// Close the connection after the answer.
    pub close: bool,
}

impl Reply {
    pub(crate) fn status(status: u16) -> Self {
        Self {
            status,
            delay: Duration::ZERO,
            location: None,
            close: false,
        }
    }
}

type Script = dyn Fn(&Seen, usize) -> Reply + Send + Sync;

/// The server. Dropping it stops it.
pub(crate) struct FakeOrigin {
    addr: SocketAddr,
    log: Arc<Mutex<Vec<Seen>>>,
    script: Arc<Mutex<Arc<Script>>>,
    cut_after: Arc<AtomicUsize>,
    task: JoinHandle<()>,
}

impl std::fmt::Debug for FakeOrigin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FakeOrigin")
            .field("addr", &self.addr)
            .finish_non_exhaustive()
    }
}

impl FakeOrigin {
    /// Answers every request with 200.
    pub(crate) async fn start() -> Self {
        Self::with_script(|_, _| Reply::status(200)).await
    }

    /// `script(request, number of the request, from 0)` decides the answer.
    pub(crate) async fn with_script(
        script: impl Fn(&Seen, usize) -> Reply + Send + Sync + 'static,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let log: Arc<Mutex<Vec<Seen>>> = Arc::default();
        let script: Arc<Mutex<Arc<Script>>> = Arc::new(Mutex::new(Arc::new(script)));
        let cut_after = Arc::new(AtomicUsize::new(0));
        let task = tokio::spawn({
            let log = Arc::clone(&log);
            let script = Arc::clone(&script);
            let cut_after = Arc::clone(&cut_after);
            async move {
                loop {
                    let Ok((stream, _)) = listener.accept().await else {
                        return;
                    };
                    tokio::spawn(serve(
                        stream,
                        Arc::clone(&log),
                        Arc::clone(&script),
                        Arc::clone(&cut_after),
                    ));
                }
            }
        });
        Self {
            addr,
            log,
            script,
            cut_after,
            task,
        }
    }

    /// Replaces the script.
    pub(crate) fn set_script(
        &self,
        script: impl Fn(&Seen, usize) -> Reply + Send + Sync + 'static,
    ) {
        *self.script.lock().unwrap_or_else(PoisonError::into_inner) = Arc::new(script);
    }

    /// Closes a connection abruptly once a chunked body of it reached `bytes` (0: never).
    pub(crate) fn cut_after(&self, bytes: usize) {
        self.cut_after.store(bytes, Ordering::Relaxed);
    }

    /// `http://127.0.0.1:port`.
    pub(crate) fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Every request so far, in the order they arrived.
    pub(crate) fn seen(&self) -> Vec<Seen> {
        self.log
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// `(method, path)` of every request so far.
    pub(crate) fn calls(&self) -> Vec<(String, String)> {
        self.seen()
            .into_iter()
            .map(|s| (s.method.clone(), s.path().to_owned()))
            .collect()
    }
}

impl Drop for FakeOrigin {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn serve(
    stream: TcpStream,
    log: Arc<Mutex<Vec<Seen>>>,
    script: Arc<Mutex<Arc<Script>>>,
    cut_after: Arc<AtomicUsize>,
) {
    let (read, mut write) = stream.into_split();
    let mut read = BufReader::new(read);
    loop {
        let mut line = String::new();
        if read.read_line(&mut line).await.unwrap_or(0) == 0 {
            return;
        }
        let mut parts = line.split_whitespace();
        let (Some(method), Some(target)) = (parts.next(), parts.next()) else {
            return;
        };
        let mut seen = Seen {
            method: method.to_owned(),
            target: target.to_owned(),
            ..Seen::default()
        };
        let mut length = 0usize;
        let mut chunked = false;
        loop {
            let mut h = String::new();
            if read.read_line(&mut h).await.unwrap_or(0) == 0 {
                return;
            }
            let h = h.trim_end();
            if h.is_empty() {
                break;
            }
            if let Some((k, v)) = h.split_once(':') {
                let (k, v) = (k.trim().to_ascii_lowercase(), v.trim().to_owned());
                if k == "content-length" {
                    length = v.parse().unwrap_or(0);
                }
                if k == "transfer-encoding" && v.to_ascii_lowercase().contains("chunked") {
                    chunked = true;
                }
                seen.headers.push((k, v));
            }
        }
        let index = {
            let mut log = log.lock().unwrap_or_else(PoisonError::into_inner);
            log.push(seen.clone());
            log.len() - 1
        };
        let append = |data: &[u8], complete: bool| {
            let mut log = log.lock().unwrap_or_else(PoisonError::into_inner);
            log[index].body.extend_from_slice(data);
            log[index].complete = complete;
        };
        if chunked {
            loop {
                let mut size = String::new();
                if read.read_line(&mut size).await.unwrap_or(0) == 0 {
                    return;
                }
                let n = usize::from_str_radix(size.trim(), 16).unwrap_or(0);
                if n == 0 {
                    let mut end = String::new();
                    let _ = read.read_line(&mut end).await;
                    append(&[], true);
                    break;
                }
                let mut data = vec![0u8; n];
                if read.read_exact(&mut data).await.is_err() {
                    return;
                }
                let mut crlf = [0u8; 2];
                if read.read_exact(&mut crlf).await.is_err() {
                    return;
                }
                append(&data, false);
                let cut = cut_after.load(Ordering::Relaxed);
                if cut > 0
                    && log.lock().unwrap_or_else(PoisonError::into_inner)[index]
                        .body
                        .len()
                        >= cut
                {
                    return;
                }
            }
        } else {
            let mut data = vec![0u8; length];
            if read.read_exact(&mut data).await.is_err() {
                return;
            }
            append(&data, true);
        }
        let current = log.lock().unwrap_or_else(PoisonError::into_inner)[index].clone();
        let reply = {
            let script = Arc::clone(&script.lock().unwrap_or_else(PoisonError::into_inner));
            script(&current, index)
        };
        if !reply.delay.is_zero() {
            tokio::time::sleep(reply.delay).await;
        }
        let mut head = format!("HTTP/1.1 {} X\r\nContent-Length: 0\r\n", reply.status);
        if let Some(l) = &reply.location {
            head.push_str(&format!("Location: {l}\r\n"));
        }
        if reply.close {
            head.push_str("Connection: close\r\n");
        }
        head.push_str("\r\n");
        if write.write_all(head.as_bytes()).await.is_err() || reply.close {
            return;
        }
    }
}
