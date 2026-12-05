//! The notify spool survives a hard kill (hooks, at-least-once delivery): the real binary is
//! started with a `config_changed` or a `session_events` endpoint, delivers a few events,
//! then spools more while its receiver answers `503`, and is killed with `SIGKILL`. After a
//! restart every spooled event arrives, in `seq` order. The only repeats allowed are those
//! the documented at-least-once delivery permits: events that were delivered before the kill
//! (their acknowledgement may not have reached the disk). Unix only.

#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::test_auth;

use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// Events delivered while the receiver answers.
const BEFORE: usize = 3;
/// How long any wait of the test may take.
const WAIT: Duration = Duration::from_secs(60);

// ---- the receiver -------------------------------------------------------------------------

/// A hook receiver on its own thread: answers every request with `status` and keeps the
/// events of the accepted batches in arrival order.
struct Receiver {
    port: u16,
    status: Arc<AtomicU16>,
    events: Arc<Mutex<Vec<Value>>>,
}

impl Receiver {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let status = Arc::new(AtomicU16::new(200));
        let events = Arc::new(Mutex::new(Vec::new()));
        let (st, ev) = (Arc::clone(&status), Arc::clone(&events));
        std::thread::spawn(move || {
            for conn in listener.incoming() {
                let Ok(conn) = conn else { continue };
                let (st, ev) = (Arc::clone(&st), Arc::clone(&ev));
                std::thread::spawn(move || serve(conn, &st, &ev));
            }
        });
        Self {
            port,
            status,
            events,
        }
    }

    fn set_status(&self, status: u16) {
        self.status.store(status, Ordering::SeqCst);
    }

    fn events(&self) -> Vec<Value> {
        self.events.lock().unwrap().clone()
    }

    fn seqs(&self) -> Vec<u64> {
        self.events()
            .iter()
            .map(|e| e["seq"].as_u64().unwrap())
            .collect()
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}/hook", self.port)
    }
}

/// One request: reads it whole, answers with the current status and records the events of
/// an accepted batch.
fn serve(mut conn: TcpStream, status: &AtomicU16, events: &Mutex<Vec<Value>>) {
    conn.set_read_timeout(Some(Duration::from_secs(10))).ok();
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    let (head_end, length) = loop {
        let Ok(n) = conn.read(&mut chunk) else { return };
        if n == 0 {
            return;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..end]).to_ascii_lowercase();
            let length = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(0);
            break (end + 4, length);
        }
    };
    while buf.len() < head_end + length {
        let Ok(n) = conn.read(&mut chunk) else { return };
        if n == 0 {
            return;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let code = status.load(Ordering::SeqCst);
    if code == 200 {
        let body: Value = serde_json::from_slice(&buf[head_end..head_end + length]).unwrap();
        if let Some(list) = body["events"].as_array() {
            events.lock().unwrap().extend(list.iter().cloned());
        }
    }
    let reply = format!("HTTP/1.1 {code} X\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
    let _ = conn.write_all(reply.as_bytes());
}

// ---- the gammity process ------------------------------------------------------------------

/// A minimal HTTP/1.1 request to gammity; the status and the JSON body.
fn request(
    addr: SocketAddr,
    method: &str,
    path: &str,
    if_match: Option<&str>,
    body: Option<&Value>,
) -> Option<(u16, Value)> {
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).ok()?;
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .ok()?;
    let body = body.map(Value::to_string).unwrap_or_default();
    let mut head = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\nAuthorization: {}\r\n",
        body.len(),
        test_auth::BEARER
    );
    if let Some(rev) = if_match {
        head.push_str(&format!("If-Match: {rev}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).ok()?;
    stream.write_all(body.as_bytes()).ok()?;
    let mut response = Vec::new();
    stream.read_to_end(&mut response).ok()?;
    let text = String::from_utf8_lossy(&response);
    let status = text.split(' ').nth(1)?.parse().ok()?;
    let json = text
        .split_once("\r\n\r\n")
        .and_then(|(_, b)| serde_json::from_str(b).ok())
        .unwrap_or(Value::Null);
    Some((status, json))
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// A gammity process on its own config and data directory.
struct Gammity {
    dir: PathBuf,
    path: PathBuf,
    addr: SocketAddr,
    child: Option<Child>,
}

impl Gammity {
    fn new(tag: &str, mut config: Value) -> Self {
        let dir = std::env::temp_dir().join(format!("gammity-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("gammity.json");
        let port = free_port();
        config["http"] = json!({ "listeners": [{ "bind": format!("127.0.0.1:{port}") }] });
        config["settings"]["data_dir"] = json!(dir.join("data").display().to_string());
        test_auth::add_token(&mut config);
        test_auth::add_user(&mut config);
        std::fs::write(&path, serde_json::to_string_pretty(&config).unwrap()).unwrap();
        Self {
            dir,
            path,
            addr: format!("127.0.0.1:{port}").parse().unwrap(),
            child: None,
        }
    }

    fn start(&mut self) {
        let child = Command::new(env!("CARGO_BIN_EXE_gammity"))
            .args(["run", "-c"])
            .arg(&self.path)
            .stdin(Stdio::null())
            .stdout(std::fs::File::create(self.dir.join("stdout.log")).unwrap())
            .stderr(std::fs::File::create(self.dir.join("stderr.log")).unwrap())
            .spawn()
            .expect("spawn gammity");
        self.child = Some(child);
        let deadline = Instant::now() + WAIT;
        while Instant::now() < deadline {
            if let Some(status) = self.child.as_mut().unwrap().try_wait().unwrap() {
                let log = std::fs::read_to_string(self.dir.join("stderr.log")).unwrap_or_default();
                panic!("gammity exited early: {status}\n{log}");
            }
            if request(self.addr, "GET", "/api/v1/health", None, None)
                .is_some_and(|(s, _)| s == 200)
            {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("gammity did not become healthy");
    }

    /// `SIGKILL`, and waits for the process to be gone.
    fn kill(&mut self) {
        let mut child = self.child.take().unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
    }

    /// The queue of hook endpoint `id` (`GET /hooks`).
    fn queue(&self, id: &str) -> Value {
        let (status, body) = request(self.addr, "GET", "/api/v1/hooks", None, None).unwrap();
        assert_eq!(status, 200, "{body}");
        body["data"]["endpoints"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["id"] == id)
            .map(|e| e["queue"].clone())
            .unwrap_or(Value::Null)
    }
}

impl Drop for Gammity {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The spool files of endpoint `id` exist under the data directory.
fn spool_dir(g: &Gammity, id: &str) -> PathBuf {
    Path::new(&g.dir).join("data").join("hooks").join(id)
}

/// The kill cycle: `BEFORE` events delivered, `produce` more spooled while the receiver
/// answers `503`, `SIGKILL`, restart, everything delivered. Returns the events the receiver
/// got and the highest `seq` that was spooled before the kill.
fn kill_cycle(g: &mut Gammity, r: &Receiver, id: &str, produce: impl Fn(&Gammity, usize)) -> u64 {
    g.start();
    produce(g, BEFORE);
    let deadline = Instant::now() + WAIT;
    while !(r.seqs().len() >= BEFORE && g.queue(id)["delivered"].as_u64() >= Some(BEFORE as u64)) {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for the first events: received {:?}, queue {}\n{}",
            r.events(),
            g.queue(id),
            std::fs::read_to_string(g.dir.join("stdout.log")).unwrap_or_default()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let delivered_before: BTreeSet<u64> = r.seqs().into_iter().collect();

    // The receiver is down: everything from here on stays in the spool.
    r.set_status(503);
    let first_spooled = g.queue(id)["last_seq"].as_u64().unwrap();
    produce(g, 5);
    wait_until("the events in the spool", || {
        g.queue(id)["last_seq"].as_u64().unwrap() >= first_spooled + 5
    });
    let last_seq = g.queue(id)["last_seq"].as_u64().unwrap();
    assert!(spool_dir(g, id).is_dir(), "no spool on disk");
    g.kill();

    r.set_status(200);
    g.start();
    wait_until("the spooled events after the restart", || {
        r.seqs().iter().copied().collect::<BTreeSet<u64>>().len() as u64 >= last_seq
    });
    // A little longer, so a repeat that is still under way is seen too.
    std::thread::sleep(Duration::from_millis(500));

    let seqs = r.seqs();
    let distinct: BTreeSet<u64> = seqs.iter().copied().collect();
    let expected: BTreeSet<u64> = (1..=last_seq).collect();
    assert_eq!(distinct, expected, "every spooled event arrives: {seqs:?}");
    // In order: a repeat only starts over at an earlier batch, after which `seq` climbs again
    // without a gap.
    let mut seen = BTreeSet::new();
    for (i, s) in seqs.iter().enumerate() {
        if !seen.insert(*s) {
            assert!(
                delivered_before.contains(s),
                "seq {s} came twice but was not delivered before the kill: {seqs:?}"
            );
        } else if i > 0 {
            let highest = seqs[..i].iter().max().copied().unwrap_or(0);
            assert_eq!(*s, highest + 1, "out of order: {seqs:?}");
        }
    }
    last_seq
}

// ---- config.changed -----------------------------------------------------------------------

#[test]
fn config_changed_events_survive_a_sigkill_and_arrive_in_order() {
    let r = Receiver::start();
    let mut g = Gammity::new(
        "spool-kill-changed",
        json!({
            "version": 1,
            "settings": {},
            "hooks": { "endpoints": [{
                "type": "config_changed", "id": "audit", "url": r.url(),
                "batch_ms": 100, "timeout_ms": 2000
            }] },
            // Enabled: a change of a disabled stream is no change of what runs, and is not
            // announced.
            "streams": [{ "id": "a",
                          "inputs": [{ "type": "file", "id": "f",
                                       "path": common::fixture("h264_aac_spts.ts") }] }]
        }),
    );
    let revisions = Arc::new(Mutex::new(Vec::<String>::new()));
    let made = Arc::clone(&revisions);
    let last = kill_cycle(&mut g, &r, "audit", move |g, n| {
        for _ in 0..n {
            let (_, current) = request(g.addr, "GET", "/api/v1/config", None, None).unwrap();
            let rev = current["revision"].as_str().unwrap().to_owned();
            let k = made.lock().unwrap().len();
            let (status, body) = request(
                g.addr,
                "PATCH",
                "/api/v1/streams/a",
                Some(&rev),
                Some(&json!({ "name": format!("change {k}") })),
            )
            .unwrap();
            assert_eq!(status, 200, "{body}");
            made.lock()
                .unwrap()
                .push(body["revision"].as_str().unwrap().to_owned());
        }
    });
    // The events carry the revisions of the changes, in the order they were made.
    let mut by_seq: Vec<(u64, String)> = r
        .events()
        .iter()
        .map(|e| {
            (
                e["seq"].as_u64().unwrap(),
                e["revision"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    by_seq.sort();
    by_seq.dedup();
    let got: Vec<String> = by_seq.into_iter().map(|(_, rev)| rev).collect();
    assert_eq!(got, *revisions.lock().unwrap());
    assert_eq!(last as usize, revisions.lock().unwrap().len());

    // The sequence goes on after the restart.
    let (_, current) = request(g.addr, "GET", "/api/v1/config", None, None).unwrap();
    let rev = current["revision"].as_str().unwrap().to_owned();
    let (status, _) = request(
        g.addr,
        "PATCH",
        "/api/v1/streams/a",
        Some(&rev),
        Some(&json!({ "name": "after the restart" })),
    )
    .unwrap();
    assert_eq!(status, 200);
    wait_until("the next event", || r.seqs().contains(&(last + 1)));
}

// ---- session.events -----------------------------------------------------------------------

/// One HTTP-TS viewer of stream `news` that watches for a moment and leaves.
fn view(addr: SocketAddr) {
    let mut conn = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).unwrap();
    conn.set_read_timeout(Some(Duration::from_secs(5))).ok();
    conn.write_all(b"GET /play/news HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
        .unwrap();
    let mut buf = [0u8; 16 * 1024];
    let until = Instant::now() + Duration::from_millis(600);
    let mut got = 0;
    while Instant::now() < until {
        match conn.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => got += n,
        }
    }
    assert!(got > 0, "the viewer got no data");
}

#[test]
fn session_events_survive_a_sigkill_and_arrive_in_order() {
    let r = Receiver::start();
    let mut g = Gammity::new(
        "spool-kill-sessions",
        json!({
            "version": 1,
            "settings": {},
            "hooks": { "endpoints": [{
                "type": "session_events", "id": "billing", "url": r.url(),
                "batch_ms": 100, "timeout_ms": 2000
            }] },
            "streams": [{
                "id": "news",
                "inputs": [{ "type": "file", "id": "f", "path": common::fixture("h264_aac_spts.ts") }],
                "outputs": [{ "type": "http_ts", "id": "http" }]
            }]
        }),
    );
    // Every viewer gives `session.start` and `session.end`: `n` events from `n / 2` viewers
    // (at least one).
    kill_cycle(&mut g, &r, "billing", |g, n| {
        wait_until("the stream is on air", || {
            request(g.addr, "GET", "/api/v1/streams", None, None).is_some_and(|(_, b)| {
                b["data"]
                    .as_array()
                    .is_some_and(|rows| rows.iter().any(|s| s["status"] == "onair"))
            })
        });
        for _ in 0..n.div_ceil(2) {
            view(g.addr);
        }
    });
    // Every session that started also ended, start first.
    let mut by_seq: Vec<Value> = r.events();
    by_seq.sort_by_key(|e| e["seq"].as_u64().unwrap());
    by_seq.dedup_by_key(|e| e["seq"].as_u64().unwrap());
    let mut open = BTreeSet::new();
    for e in &by_seq {
        let session = e["session"]["id"].as_str().unwrap().to_owned();
        match e["event"].as_str().unwrap() {
            "session.start" => assert!(open.insert(session), "{e}"),
            "session.end" => assert!(open.remove(&session), "end before start: {e}"),
            _ => {}
        }
    }
    assert!(open.is_empty(), "sessions without end: {open:?}");
}
