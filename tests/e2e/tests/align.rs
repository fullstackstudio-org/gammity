//! Cluster alignment measured end to end: three `gammity run` processes form a cluster and run
//! the same channel with `align`, fed the same real-shaped content (a live ffmpeg encode:
//! H.264 with B-frames, AAC, MPEG-TS at a constant mux rate, a keyframe every 2 s) through
//! three relays that delay it by 0, 5 and 11 seconds (plus a few milliseconds of jitter), like
//! three paths of different length to one source. Each server sends its output over UDP to a
//! TSDuck `tsp` that records the kernel arrival time of every video PES start (`pcrextract
//! --pts --input-timestamp`); the keyframes among them (the PTS values the test saw in the
//! source) are compared across the three captures.
//!
//! The measuring window starts when all three servers report `aligned` and lasts
//! `ALIGN_E2E_MEASURE_S` seconds (default 600). Inside it one member is killed with SIGKILL
//! and started again (the slowest one, or the middle one when the slowest is the controller).
//! Acceptance: every keyframe that all three outputs carried arrived within 100 ms of each
//! other, the restarted server's included (it holds its output back until it has its plan
//! again), and the two servers that were not restarted never left `aligned`. The first
//! keyframes of the restarted server are listed with their align state (from its debug log)
//! and their offset to the others (`ALIGN_E2E_RESTART` picks the member to restart).
//!
//! `ALIGN_E2E_REPORT=<file>` writes the numbers as JSON (the "Measured" section of
//! `docs/alignment.md` quotes them). Needs ffmpeg and TSDuck (skipped without them unless
//! `E2E_REQUIRE` names them or `all`). Takes about twelve minutes with the default window.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gammity_e2e::auth::{TOKEN, add_credentials};
use gammity_e2e::process::{ChildGuard, TempDir, gammity_binary, tcp_port, udp_port};
use gammity_e2e::require_tool;
use gammity_ts::packet::{TS_PACKET_SIZE, TsPacket};
use serde_json::{Value, json};

/// PID of the video the ffmpeg muxer writes.
const VIDEO_PID: u16 = 0x100;
/// How far behind the first one each server receives the channel.
const RELAY_DELAYS_S: [u64; 3] = [0, 5, 11];
/// The jitter the relays add, milliseconds.
const JITTER_MS: u64 = 15;
/// What the spread of the keyframes must stay within.
const SPREAD_LIMIT_MS: f64 = 100.0;
/// The cluster secret of the test (not a real one).
const SECRET: &str = "e2e-align-cluster-secret-0123456789abcdef";
/// The 27 MHz clock of TSDuck's input timestamps wraps at 2^33 x 300.
const WRAP_27MHZ: i128 = (1i128 << 33) * 300;

/// The `tolerance_ms` of the aligned streams: 50 (the smallest) unless `ALIGN_E2E_TOLERANCE_MS`
/// says otherwise (250 is the default of gammity).
fn tolerance_ms() -> u64 {
    std::env::var("ALIGN_E2E_TOLERANCE_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(50)
}

fn measure_seconds() -> u64 {
    std::env::var("ALIGN_E2E_MEASURE_S")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(600)
}

// --- keyframe identity ----------------------------------------------------------------------------

/// The most of a PES the digester keeps (a keyframe of this encode is tens of kilobytes).
const PES_KEEP: usize = 1 << 20;

/// Finds the keyframes of a video PID and names each by a digest of its picture data: the
/// same picture has the same digest on every server, whatever the timestamps say after the
/// timestamp folds of an aligned buffer.
#[derive(Default)]
struct Digester {
    buf: Vec<u8>,
    active: bool,
}

impl Digester {
    /// Feeds the next packet of the video PID; returns `(pts, digest)` of the previous PES
    /// when it was a keyframe.
    fn push(&mut self, p: &TsPacket<'_>) -> Option<(u64, u64)> {
        let mut out = None;
        if p.pusi() {
            out = self.finish();
            self.buf.clear();
            self.active = true;
        }
        if self.active
            && let Some(payload) = p.payload()
        {
            let room = PES_KEEP.saturating_sub(self.buf.len());
            self.buf
                .extend_from_slice(&payload[..payload.len().min(room)]);
        }
        out
    }

    /// The verdict for the PES being collected (at the end of a stream).
    fn finish(&mut self) -> Option<(u64, u64)> {
        let b = &self.buf;
        if b.len() < 14 || b[..3] != [0, 0, 1] || b[7] & 0x80 == 0 {
            return None;
        }
        let t = &b[9..14];
        let pts = (u64::from(t[0] >> 1) & 7) << 30
            | u64::from(t[1]) << 22
            | u64::from(t[2] >> 1) << 15
            | u64::from(t[3]) << 7
            | u64::from(t[4] >> 1);
        let es = b.get(9 + usize::from(b[8])..)?;
        let at = es
            .windows(4)
            .position(|w| w[..3] == [0, 0, 1] && w[3] & 0x1F == 5)?;
        let digest = es[at..].iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &x| {
            (h ^ u64::from(x)).wrapping_mul(0x0100_0000_01b3)
        });
        Some((pts, digest))
    }
}

// --- the source and the relays ----------------------------------------------------------------

/// The ffmpeg encoder that is the one source of the channel.
fn start_encoder(port: u16) -> ChildGuard {
    let child = Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-re"])
        .args(["-f", "lavfi", "-i", "testsrc2=size=640x360:rate=25"])
        .args(["-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000"])
        .args(["-c:v", "libx264", "-preset", "veryfast"])
        .args([
            "-g",
            "50",
            "-keyint_min",
            "50",
            "-sc_threshold",
            "0",
            "-bf",
            "2",
        ])
        .args(["-b:v", "1500k", "-maxrate", "1500k", "-bufsize", "1500k"])
        .args(["-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", "96k"])
        .args([
            "-muxrate",
            "1800k",
            "-pes_payload_size",
            "0",
            "-f",
            "mpegts",
        ])
        .arg(format!("udp://127.0.0.1:{port}?pkt_size=1316"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()
        .expect("spawn ffmpeg");
    ChildGuard(child)
}

/// Receives the encoder's datagrams, notes the PTS of every keyframe and hands each datagram to
/// three delaying senders.
struct Relays {
    stop: Arc<AtomicBool>,
    handles: Vec<JoinHandle<()>>,
    keyframes: Arc<Mutex<HashSet<u64>>>,
    /// Source PTS of every keyframe to its digest (the servers log source PTS values).
    by_pts: Arc<Mutex<HashMap<u64, u64>>>,
}

impl Relays {
    fn start(listen: u16, targets: [u16; 3]) -> Self {
        let socket = UdpSocket::bind(("127.0.0.1", listen)).expect("bind the relay port");
        socket
            .set_read_timeout(Some(Duration::from_millis(100)))
            .unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let keyframes = Arc::new(Mutex::new(HashSet::new()));
        let by_pts = Arc::new(Mutex::new(HashMap::new()));
        let mut handles = Vec::new();
        let mut queues: Vec<Sender<(Instant, Arc<Vec<u8>>)>> = Vec::new();
        for (i, port) in targets.into_iter().enumerate() {
            let (tx, rx) = channel();
            queues.push(tx);
            let flag = Arc::clone(&stop);
            let delay = Duration::from_secs(RELAY_DELAYS_S[i]);
            handles.push(std::thread::spawn(move || {
                delay_and_send(rx, delay, port, i as u64 + 1, &flag);
            }));
        }
        let (flag, seen, pts_seen) = (
            Arc::clone(&stop),
            Arc::clone(&keyframes),
            Arc::clone(&by_pts),
        );
        handles.push(std::thread::spawn(move || {
            let mut digester = Digester::default();
            let mut buf = vec![0u8; 4096];
            while !flag.load(Ordering::Relaxed) {
                let Ok(n) = socket.recv(&mut buf) else {
                    continue;
                };
                let at = Instant::now();
                for packet in buf[..n].as_chunks::<TS_PACKET_SIZE>().0 {
                    let p = TsPacket::new(packet);
                    if p.pid() == VIDEO_PID
                        && let Some((pts, digest)) = digester.push(&p)
                    {
                        seen.lock().unwrap().insert(digest);
                        pts_seen.lock().unwrap().insert(pts, digest);
                    }
                }
                let data = Arc::new(buf[..n].to_vec());
                for q in &queues {
                    let _ = q.send((at, Arc::clone(&data)));
                }
            }
        }));
        Self {
            stop,
            handles,
            keyframes,
            by_pts,
        }
    }

    fn keyframes(&self) -> HashSet<u64> {
        self.keyframes.lock().unwrap().clone()
    }

    fn by_pts(&self) -> HashMap<u64, u64> {
        self.by_pts.lock().unwrap().clone()
    }
}

impl Drop for Relays {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for h in self.handles.drain(..) {
            let _ = h.join();
        }
    }
}

/// Sends every datagram `delay` (plus a little jitter, never reordering) after it arrived.
#[allow(clippy::needless_pass_by_value)] // the receiver is owned by the relay thread
fn delay_and_send(
    rx: Receiver<(Instant, Arc<Vec<u8>>)>,
    delay: Duration,
    port: u16,
    seed: u64,
    stop: &AtomicBool,
) {
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    let mut rng = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut last = Instant::now();
    while !stop.load(Ordering::Relaxed) {
        let Ok((at, data)) = rx.recv_timeout(Duration::from_millis(100)) else {
            continue;
        };
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        let jitter = Duration::from_micros(rng % (JITTER_MS * 1000 + 1));
        let due = (at + delay + jitter).max(last);
        last = due;
        std::thread::sleep(due.saturating_duration_since(Instant::now()));
        let _ = socket.send_to(&data, ("127.0.0.1", port));
    }
}

// --- the servers --------------------------------------------------------------------------------

struct Node {
    id: String,
    api_port: u16,
    config: PathBuf,
    log: PathBuf,
    child: Option<ChildGuard>,
}

impl Node {
    fn spawn(&mut self) {
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.log)
            .unwrap();
        let child = Command::new(gammity_binary())
            .arg("run")
            .arg("-c")
            .arg(&self.config)
            .env("NO_COLOR", "1")
            // Every GOP the playout buffer places, with its state (the restart table).
            .env("RUST_LOG", "info,gammity_core::align::playout=debug")
            .stdin(Stdio::null())
            .stdout(Stdio::from(log.try_clone().unwrap()))
            .stderr(Stdio::from(log))
            .spawn()
            .expect("spawn gammity");
        self.child = Some(ChildGuard(child));
    }

    /// SIGKILL, like a crash.
    fn kill(&mut self) {
        self.child = None;
    }

    fn log(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }

    fn get(&self, path: &str) -> Option<Value> {
        let (status, body) = http_get(self.api_port, path)?;
        (status == 200).then(|| serde_json::from_str(&body).unwrap_or(Value::Null))
    }

    /// The `align` block of the stream, `Null` while the server does not answer.
    fn align(&self) -> Value {
        self.get("/api/v1/streams/news/status")
            .map_or(Value::Null, |v| v["data"]["align"].clone())
    }
}

fn http_get(port: u16, path: &str) -> Option<(u16, String)> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\nAuthorization: Bearer {TOKEN}\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).ok()?;
    let mut response = Vec::new();
    stream.read_to_end(&mut response).ok()?;
    let text = String::from_utf8_lossy(&response).into_owned();
    let (head, body) = text.split_once("\r\n\r\n")?;
    let status = head.lines().next()?.split(' ').nth(1)?.parse().ok()?;
    Some((status, body.to_owned()))
}

/// Writes the config of every node and returns the nodes (not started yet).
fn make_nodes(root: &Path, inputs: [u16; 3], outputs: [u16; 3]) -> Vec<Node> {
    let ports: Vec<(u16, u16)> = (0..3).map(|_| (tcp_port(), tcp_port())).collect();
    // The documented spelling: the cluster section holds this server's id and the secret, the
    // servers are `nodes[]` with the relation `neighbor`.
    let neighbors: Vec<Value> = ports
        .iter()
        .enumerate()
        .map(|(i, (api, cluster))| {
            json!({
                "id": format!("n{i}"),
                "relation": "neighbor",
                "url": format!("http://127.0.0.1:{cluster}"),
                "api_url": format!("http://127.0.0.1:{api}"),
                "roles": ["controller", "ingest"],
            })
        })
        .collect();
    (0..3)
        .map(|i| {
            let id = format!("n{i}");
            let dir = root.join(&id);
            std::fs::create_dir_all(&dir).unwrap();
            let mut config = json!({
                "version": 1,
                "settings": { "data_dir": dir.join("data") },
                "http": { "listeners": [
                    { "bind": format!("127.0.0.1:{}", ports[i].0), "roles": ["api"] },
                    { "bind": format!("127.0.0.1:{}", ports[i].1), "roles": ["cluster"] },
                ] },
                "cluster": {
                    "id": id,
                    "secret": SECRET,
                    "allow_plaintext": true,
                    "dead_after_ms": 2000,
                },
                "nodes": neighbors,
                "streams": [{
                    "id": "news",
                    "inputs": [{ "type": "udp", "id": "in", "address": "127.0.0.1", "port": inputs[i] }],
                    "outputs": [{ "type": "udp", "id": "out", "address": "127.0.0.1", "port": outputs[i] }],
                    "align": { "min_s": 2, "max_s": 30, "tolerance_ms": tolerance_ms() },
                }],
            });
            add_credentials(&mut config);
            let path = dir.join("gammity.json");
            std::fs::write(&path, serde_json::to_vec_pretty(&config).unwrap()).unwrap();
            Node {
                id,
                api_port: ports[i].0,
                config: path,
                log: dir.join("gammity.log"),
                child: None,
            }
        })
        .collect()
}

// --- the capture ----------------------------------------------------------------------------------

struct Capture {
    child: ChildGuard,
    csv: PathBuf,
    ts: PathBuf,
}

/// TSDuck listening on `port`: the arrival time (kernel timestamp) of every PES start of the
/// video PID in a CSV, and the video PID itself in a file (to tell the keyframes apart).
fn start_capture(port: u16, csv: PathBuf, ts: PathBuf) -> Capture {
    let child = Command::new("tsp")
        .args(["-I", "ip", &port.to_string()])
        .args(["--timestamp-priority", "kernel-tsp"])
        .args(["-P", "pcrextract", "--pid", &VIDEO_PID.to_string()])
        .args(["--pts", "--input-timestamp", "--csv", "--noheader"])
        .arg("-o")
        .arg(&csv)
        .args(["-P", "filter", "--pid", &VIDEO_PID.to_string()])
        .arg("-O")
        .arg("file")
        .arg(&ts)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn tsp");
    Capture {
        child: ChildGuard(child),
        csv,
        ts,
    }
}

impl Capture {
    /// Stops tsp the way an operator would (SIGINT, so it writes what it has) and returns the
    /// keyframes it saw: digest of the picture to the arrival of its first packet, 27 MHz mod
    /// 2^33 x 300.
    fn stop(&self) {
        let pid = self.child.0.id().to_string();
        let _ = Command::new("kill").args(["-INT", &pid]).status();
    }

    fn finish(mut self) -> BTreeMap<u64, i128> {
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline && !self.child.exited() {
            std::thread::sleep(Duration::from_millis(100));
        }
        let text = std::fs::read_to_string(&self.csv).unwrap_or_default();
        let mut arrival: BTreeMap<u64, i128> = BTreeMap::new();
        let (mut rows, mut kernel) = (0usize, 0usize);
        for line in text.lines() {
            let f: Vec<&str> = line.split(',').collect();
            if f.len() < 10 || f[3] != "PTS" {
                continue;
            }
            let (Ok(pts), Ok(at)) = (f[5].parse::<u64>(), f[8].parse::<i128>()) else {
                continue;
            };
            rows += 1;
            kernel += usize::from(f[9] == "kernel");
            arrival.entry(pts).or_insert(at);
        }
        assert_eq!(kernel, rows, "every timestamp must be a kernel timestamp");
        let mut out = BTreeMap::new();
        let mut digester = Digester::default();
        let mut file = BufReader::new(std::fs::File::open(&self.ts).expect("the tsp file"));
        let mut packet = [0u8; TS_PACKET_SIZE];
        // The last PES is cut where tsp was stopped: it is not looked at.
        let mut note = |found: Option<(u64, u64)>| {
            if let Some((pts, digest)) = found
                && let Some(at) = arrival.get(&pts)
            {
                out.entry(digest).or_insert(*at);
            }
        };
        while file.read_exact(&mut packet).is_ok() {
            let p = TsPacket::new(&packet);
            if p.pid() == VIDEO_PID {
                note(digester.push(&p));
            }
        }
        out
    }
}

/// `a - b` on the wrapped 27 MHz clock, as a signed number of milliseconds.
fn diff_ms(a: i128, b: i128) -> f64 {
    let d = (a - b + WRAP_27MHZ / 2).rem_euclid(WRAP_27MHZ) - WRAP_27MHZ / 2;
    d as f64 / 27_000.0
}

fn unix_27mhz(t: SystemTime) -> i128 {
    let ns = t.duration_since(UNIX_EPOCH).unwrap().as_nanos() as i128;
    (ns * 27 / 1000).rem_euclid(WRAP_27MHZ)
}

// --- the scenario ---------------------------------------------------------------------------------

fn all_aligned(nodes: &[Node]) -> bool {
    nodes.iter().all(|n| n.align()["state"] == "aligned")
}

fn wait_for(
    what: &str,
    nodes: &[Node],
    timeout: Duration,
    ok: impl Fn(&[Node]) -> bool,
) -> Duration {
    let start = Instant::now();
    loop {
        if ok(nodes) {
            return start.elapsed();
        }
        if start.elapsed() > timeout {
            let logs: Vec<String> = nodes
                .iter()
                .map(|n| {
                    let log = n.log();
                    let lines: Vec<&str> = log.lines().collect();
                    format!(
                        "{}: {}\n    {}",
                        n.id,
                        n.align(),
                        lines[lines.len().saturating_sub(8)..].join("\n    ")
                    )
                })
                .collect();
            panic!("timed out waiting for {what}:\n{}", logs.join("\n"));
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// The moment of a log line (its RFC 3339 UTC timestamp, `2026-12-04T23:14:38.249041Z`) on
/// the wrapped 27 MHz clock of [`unix_27mhz`].
fn log_time(line: &str) -> Option<i128> {
    let ts = line.split_whitespace().next()?.strip_suffix('Z')?;
    let (date, time) = ts.split_once('T')?;
    let mut d = date.split('-').map(|v| v.parse::<i64>().ok());
    let (y, m, day) = (d.next()??, d.next()??, d.next()??);
    let (hms, frac) = time.split_once('.').unwrap_or((time, "0"));
    let mut t = hms.split(':').map(|v| v.parse::<i64>().ok());
    let (h, min, sec) = (t.next()??, t.next()??, t.next()??);
    // Days since 1970-01-01 of a civil date (Howard Hinnant's algorithm).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let ns_frac: i128 = format!("{frac:0<9}")[..9].parse().ok()?;
    let ns = i128::from(((days * 24 + h) * 60 + min) * 60 + sec) * 1_000_000_000 + ns_frac;
    Some((ns * 27 / 1000).rem_euclid(WRAP_27MHZ))
}

/// The `key=value` fields of a log line (quotes taken off).
fn log_fields(line: &str) -> HashMap<&str, &str> {
    line.split_whitespace()
        .filter_map(|w| w.split_once('='))
        .map(|(k, v)| (k, v.trim_matches('"')))
        .collect()
}

/// The first keyframes the restarted server placed (from its debug log `align: GOP placed`):
/// per keyframe the moment it went out (seconds after the server was started), its align
/// state, its error against the plan as the server saw it, and its offset to the other two
/// servers as the captures saw it (its arrival minus the mean of theirs). Lines
/// `align: new plan` and the end of the start hold are listed where they came, with their
/// moment (`log_t_s`, seconds after the server was started).
fn restart_keyframes(
    log: &str,
    by_pts: &HashMap<u64, u64>,
    arrivals: &[BTreeMap<u64, i128>],
    victim: usize,
    spawn_wall: i128,
) -> Vec<Value> {
    let mut rows = Vec::new();
    for line in log.lines() {
        let since_start = |t: i128| diff_ms(t, spawn_wall) / 1000.0;
        for event in [
            "align: new plan",
            "align: start hold released onto the plan",
            "align: start hold over without a plan",
        ] {
            if line.contains(event) {
                rows.push(json!({
                    "event": event,
                    "log_t_s": log_time(line).map(since_start),
                    "fields": log_fields(line),
                }));
            }
        }
        if !line.contains("align: GOP placed") {
            continue;
        }
        let f = log_fields(line);
        let Some(src) = f.get("src").and_then(|v| v.parse::<u64>().ok()) else {
            continue;
        };
        let at = by_pts
            .get(&src)
            .and_then(|d| arrivals[victim].get(d).map(|&t| (*d, t)));
        let offset = at.and_then(|(d, t)| {
            let others: Vec<f64> = (0..arrivals.len())
                .filter(|&i| i != victim)
                .filter_map(|i| arrivals[i].get(&d).map(|&o| diff_ms(t, o)))
                .collect();
            (others.len() == arrivals.len() - 1)
                .then(|| others.iter().sum::<f64>() / others.len() as f64)
        });
        rows.push(json!({
            "t_s": at.map(|(_, t)| since_start(t)),
            "log_t_s": log_time(line).map(since_start),
            "src": src,
            "state": f.get("state"),
            "error_ms": f.get("error_ms").and_then(|v| v.parse::<f64>().ok()),
            "held_ms": f.get("held_ms").and_then(|v| v.parse::<f64>().ok()),
            "offset_to_others_ms": offset,
        }));
        if rows.len() >= 16 {
            break;
        }
    }
    rows
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return f64::NAN;
    }
    let i = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[i]
}

#[test]
fn three_servers_send_the_same_keyframes_within_100_ms_for_the_whole_window() {
    require_tool!("ffmpeg");
    require_tool!("tsp");
    let window = Duration::from_secs(measure_seconds());
    let dir = TempDir::new("align");

    let relay_in = udp_port();
    let inputs = [udp_port(), udp_port(), udp_port()];
    let outputs = [udp_port(), udp_port(), udp_port()];
    let relays = Relays::start(relay_in, inputs);
    let captures: Vec<Capture> = (0..3)
        .map(|i| {
            start_capture(
                outputs[i],
                dir.path().join(format!("n{i}.csv")),
                dir.path().join(format!("n{i}.ts")),
            )
        })
        .collect();
    let mut nodes = make_nodes(dir.path(), inputs, outputs);
    let _encoder = start_encoder(relay_in);
    for n in &mut nodes {
        n.spawn();
    }

    // The first plan needs four keyframes of every member; the slowest receives the channel
    // 11 s late, and the fastest then waits out the rest of its buffer.
    let first = wait_for(
        "all three servers aligned",
        &nodes,
        Duration::from_secs(240),
        all_aligned,
    );
    let window_start = Instant::now();
    let window_start_wall = unix_27mhz(SystemTime::now());
    let target_before = nodes[0].align()["target_delay_ms"].as_u64();
    eprintln!("aligned after {first:?}; target {target_before:?} ms; window {window:?}");

    // The member to restart: the slowest, unless it is the controller.
    let controller = nodes[0]
        .get("/api/v1/cluster/controller")
        .and_then(|v| v["data"]["id"].as_str().map(str::to_owned))
        .unwrap_or_default();
    let victim = std::env::var("ALIGN_E2E_RESTART")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(if controller == "n2" { 1 } else { 2 });
    let slowest = victim == 2;
    let restart_at = window.mul_f64(0.4);

    let mut polls: Vec<Value> = Vec::new();
    let mut left_aligned = [0u32; 3];
    let mut restart = json!(null);
    let mut restarted = false;
    let mut kill_wall = 0i128;
    let mut back_wall = 0i128;
    let mut spawn_wall = 0i128;
    let mut log_mark = 0usize;
    while window_start.elapsed() < window {
        let t = window_start.elapsed();
        if !restarted && t >= restart_at {
            restarted = true;
            let down = Instant::now();
            kill_wall = unix_27mhz(SystemTime::now());
            nodes[victim].kill();
            log_mark = nodes[victim].log().len();
            std::thread::sleep(Duration::from_secs(8));
            spawn_wall = unix_27mhz(SystemTime::now());
            nodes[victim].spawn();
            let started = Instant::now();
            // Back in step: all three aligned again. The wait is part of the window; the
            // polling of the others goes on in the loop below.
            let back = wait_for(
                "the restarted server aligned again",
                &nodes,
                Duration::from_secs(180),
                all_aligned,
            );
            back_wall = unix_27mhz(SystemTime::now());
            restart = json!({
                "member": nodes[victim].id,
                "down_s": started.duration_since(down).as_secs_f64(),
                "aligned_again_after_start_s": back.as_secs_f64(),
            });
            eprintln!("restart of {}: {restart}", nodes[victim].id);
            continue;
        }
        for (i, n) in nodes.iter().enumerate() {
            let a = n.align();
            if i != victim && !a.is_null() && a["state"] != "aligned" {
                left_aligned[i] += 1;
            }
            polls.push(json!({
                "t_s": t.as_secs(), "node": n.id, "state": a["state"],
                "delay_ms": a["delay_ms"], "target_ms": a["target_delay_ms"], "error_ms": a["error_ms"],
            }));
        }
        std::thread::sleep(Duration::from_secs(5));
    }
    let window_end_wall = unix_27mhz(SystemTime::now());
    let target_after = nodes[0].align()["target_delay_ms"].as_u64();
    let source_keyframes = relays.keyframes();
    let end_states: Vec<Value> = nodes.iter().map(|n| n.align()).collect();

    captures.iter().for_each(Capture::stop);
    let arrivals: Vec<BTreeMap<u64, i128>> = captures.into_iter().map(Capture::finish).collect();

    // Keyframes the source had that a server sent inside the window: the earliest arrival is
    // after the moment all three reported `aligned` (what was sent before was not meant to be
    // together yet) and three seconds before the end (the captures stop one after the other).
    let inside = |times: &[Option<i128>]| {
        times
            .iter()
            .flatten()
            .min_by(|a, b| diff_ms(**a, **b).total_cmp(&0.0))
            .is_some_and(|&first| {
                diff_ms(first, window_start_wall) >= 0.0
                    && diff_ms(window_end_wall, first) >= 3000.0
            })
    };
    let foreign: usize = arrivals
        .iter()
        .map(|a| a.keys().filter(|d| !source_keyframes.contains(d)).count())
        .sum();
    // (digest, spread, sent while the restarted server was starting up again)
    let mut spreads: Vec<(u64, f64, bool)> = Vec::new();
    let mut missed = [0usize; 3];
    let mut expected = 0usize;
    let mut bias = [Vec::new(), Vec::new()];
    let mut per_keyframe: Vec<Value> = Vec::new();
    for digest in &source_keyframes {
        let times: Vec<Option<i128>> = arrivals.iter().map(|a| a.get(digest).copied()).collect();
        if !inside(&times) {
            continue;
        }
        expected += 1;
        for (i, t) in times.iter().enumerate() {
            if t.is_none() {
                missed[i] += 1;
            }
        }
        if let [Some(a), Some(b), Some(c)] = times[..] {
            let d = [
                diff_ms(a, b).abs(),
                diff_ms(a, c).abs(),
                diff_ms(b, c).abs(),
            ];
            let first = times
                .iter()
                .flatten()
                .copied()
                .min_by(|x, y| diff_ms(*x, *y).total_cmp(&0.0))
                .unwrap();
            let restarting =
                restarted && diff_ms(first, kill_wall) >= 0.0 && diff_ms(back_wall, first) >= 0.0;
            spreads.push((*digest, d.into_iter().fold(0.0, f64::max), restarting));
            per_keyframe.push(json!({
                "t_s": diff_ms(a, window_start_wall) / 1000.0,
                "restarting": restarting,
                "n1_minus_n0_ms": diff_ms(b, a), "n2_minus_n0_ms": diff_ms(c, a),
            }));
            bias[0].push(diff_ms(b, a));
            bias[1].push(diff_ms(c, a));
        }
    }
    let restart_table = restart_keyframes(
        &nodes[victim].log()[log_mark.min(nodes[victim].log().len())..],
        &relays.by_pts(),
        &arrivals,
        victim,
        spawn_wall,
    );
    // The first keyframe the restarted server sent (seconds after it was started).
    let first_after_start = restart_table
        .iter()
        .filter_map(|r| r["t_s"].as_f64())
        .reduce(f64::min);
    eprintln!(
        "keyframes of the restarted server (t from its start, state when it was placed, offset to the others):"
    );
    for row in &restart_table {
        eprintln!("  {row}");
    }
    let stats = |restarting: bool| -> (Vec<f64>, Value, Option<u64>) {
        let mut sorted: Vec<f64> = spreads
            .iter()
            .filter(|s| s.2 == restarting)
            .map(|s| s.1)
            .collect();
        sorted.sort_by(f64::total_cmp);
        let mean = sorted.iter().sum::<f64>() / sorted.len().max(1) as f64;
        let worst_at = spreads
            .iter()
            .filter(|s| s.2 == restarting)
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .map(|s| s.0);
        let value = json!({
            "keyframes": sorted.len(),
            "max": sorted.last(), "mean": mean,
            "p50": percentile(&sorted, 0.5), "p95": percentile(&sorted, 0.95), "p99": percentile(&sorted, 0.99),
        });
        (sorted, value, worst_at)
    };
    let (steady, steady_stats, steady_worst_at) = stats(false);
    let (during, during_stats, _) = stats(true);
    let worst = steady.last().copied().unwrap_or(f64::NAN);
    let worst_during = during.last().copied().unwrap_or(0.0);
    let worst_at = steady_worst_at;
    let mean_bias = |v: &Vec<f64>| v.iter().sum::<f64>() / v.len().max(1) as f64;
    let kill_offset_s = diff_ms(kill_wall, window_start_wall) / 1000.0;
    let report = json!({
        "window_s": window.as_secs(),
        "delays_s": RELAY_DELAYS_S,
        "keyframes_in_window": expected,
        "keyframes_compared": spreads.len(),
        "keyframes_not_from_the_source": foreign,
        "missed_by_node": missed,
        "spread_ms_while_all_aligned": steady_stats,
        "spread_ms_while_the_restarted_server_starts": during_stats,
        "mean_offset_to_n0_ms": [mean_bias(&bias[0]), mean_bias(&bias[1])],
        "first_aligned_after_s": first.as_secs_f64(),
        "target_ms_before_after": [target_before, target_after],
        "restart": restart,
        "restarted_the_slowest": slowest,
        "restart_started_at_s_into_window": kill_offset_s,
        "restart_keyframes": restart_table,
        "first_keyframe_after_start_s": first_after_start,
        "polls_not_aligned_on_unrestarted": left_aligned,
        "end_states": end_states,
        "keyframes": per_keyframe,
        "polls": polls,
    });
    if let Some(path) = std::env::var_os("ALIGN_E2E_REPORT") {
        std::fs::write(path, serde_json::to_vec_pretty(&report).unwrap()).unwrap();
    }
    let mut brief = report;
    brief["polls"] = json!(format!("{} polls", polls.len()));
    eprintln!("{}", serde_json::to_string_pretty(&brief).unwrap());

    let nodes_log: Vec<String> = nodes.iter().map(Node::log).collect();
    assert!(
        spreads.len() >= expected * 8 / 10
            && spreads.len() >= (window.as_secs() as usize / 2) * 7 / 10,
        "too few keyframes in all three captures ({} of {expected})\n{}",
        spreads.len(),
        nodes_log.join("\n---\n")
    );
    assert_eq!(
        foreign, 0,
        "an output carried a keyframe the source never sent"
    );
    assert!(
        worst <= SPREAD_LIMIT_MS,
        "spread {worst:.1} ms is over {SPREAD_LIMIT_MS} ms (keyframe digest {worst_at:x?})"
    );
    // A restarted server holds its output back until it has its plan again: its first
    // keyframes are on the plan like every other one (without the hold the slowest server
    // sent two keyframes about 175 ms early and the middle one two keyframes 6 s early).
    assert!(
        worst_during <= SPREAD_LIMIT_MS,
        "the restarted server was {worst_during:.1} ms off while it started"
    );
    let off: Vec<&Value> = restart_table
        .iter()
        .filter(|r| {
            r["offset_to_others_ms"]
                .as_f64()
                .is_some_and(|o| o.abs() > SPREAD_LIMIT_MS)
        })
        .collect();
    assert!(
        off.is_empty(),
        "keyframes of the restarted server off the others: {off:?}"
    );
    assert!(
        first_after_start.is_some(),
        "the restarted server sent no keyframe"
    );
    assert_eq!(
        left_aligned
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != victim)
            .map(|(_, n)| *n)
            .sum::<u32>(),
        0,
        "a server that was not restarted left `aligned`"
    );
    let moved = target_before.zip(target_after).map(|(a, b)| a.abs_diff(b));
    assert!(
        moved.is_some_and(|m| m <= 150),
        "the group target moved: {target_before:?} -> {target_after:?}"
    );
}
