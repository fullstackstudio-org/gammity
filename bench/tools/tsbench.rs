// tsbench: load generator and receiver for the gammity benchmark harness (bench/).
//
// Standalone, std-only (no cargo, no crates): `rustc -O -o tsbench tsbench.rs`. It is NOT part of
// the gammity workspace and nothing in gammity depends on it.
//
//   tsbench feed    --file F --port P --count N [--host 127.0.0.1] [--threads T] [--duration S]
//       Plays the MPEG-TS file F as N UDP streams to host:P .. host:P+N-1, paced by the PCR in the
//       file (so the stream has the real bitrate of the file, not a nominal one). Streams start
//       staggered by a few ms. Stops after --duration seconds (the file must be long enough).
//
//   tsbench sink    --port P --count N
//       Binds UDP ports P .. P+N-1 and analyses what arrives: packets, bytes, continuity-counter
//       errors per PID, PCR jitter, longest gap, first-packet time.
//
//   tsbench clients --host H:PORT (--path /x | --paths-file F) --count M
//       Opens M HTTP clients that GET the path (client i: line i % lines of F) and read the body as
//       fast as it comes, per client byte counts (chunked bodies are decoded, framing not counted).
//
//   tsbench fanout  --host H:PORT --paths-file F --port P --count N
//       Fetch once, share locally: one HTTP-TS connection per line of F (a path on H, plain HTTP),
//       re-sent as 7-packet UDP datagrams to 127.0.0.1:P+i for every stream i with i % lines == line
//       (round-robin when N is larger than the number of lines). Reconnects after a second when a
//       connection drops. Counts the bytes it sent like `feed`.
//
// `sink` and `clients` are driven over stdin: `reset` (start a measuring window), `report` (print one
// JSON line for the window so far), `quit`. They print {"ready":true} once they are set up. `feed` and
// `fanout` answer `reset` and `report` (bytes sent since the reset) on stdin as well.

use std::io::{BufRead, Read, Write};
use std::net::{TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const PKT: usize = 188;

fn now_ns() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos() as u64
}

#[cfg(target_os = "linux")]
fn set_buf(s: &UdpSocket, name: i32, bytes: i32) {
    use std::os::fd::AsRawFd;
    extern "C" {
        fn setsockopt(fd: i32, level: i32, name: i32, val: *const core::ffi::c_void, len: u32) -> i32;
    }
    // SAFETY: plain setsockopt on a valid fd with a pointer to a live i32 of the stated length.
    unsafe {
        setsockopt(s.as_raw_fd(), 1, name, &bytes as *const i32 as *const _, 4);
    }
}
#[cfg(not(target_os = "linux"))]
fn set_buf(_s: &UdpSocket, _name: i32, _bytes: i32) {}

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
}
fn arg_or<T: std::str::FromStr>(args: &[String], name: &str, d: T) -> T {
    arg(args, name).and_then(|v| v.parse().ok()).unwrap_or(d)
}

fn pcr_of(p: &[u8]) -> u64 {
    let base = (p[6] as u64) << 25 | (p[7] as u64) << 17 | (p[8] as u64) << 9 | (p[9] as u64) << 1 | (p[10] >> 7) as u64;
    let ext = ((p[10] & 1) as u64) << 8 | p[11] as u64;
    base * 300 + ext
}

fn jf(v: Option<f64>) -> String {
    match v {
        Some(x) if x.is_finite() => format!("{:.3}", x),
        _ => "null".to_string(),
    }
}

fn pct(sorted: &[f64], q: f64) -> Option<f64> {
    if sorted.is_empty() {
        return None;
    }
    let i = ((sorted.len() - 1) as f64 * q).round() as usize;
    Some(sorted[i])
}

// ---------------------------------------------------------------- feed

fn feed(args: &[String]) {
    let file = arg(args, "--file").expect("--file");
    let host = arg_or(args, "--host", "127.0.0.1".to_string());
    let port: u16 = arg_or(args, "--port", 20000);
    let count: usize = arg_or(args, "--count", 1);
    let threads: usize = arg_or(args, "--threads", 4);
    let duration: f64 = arg_or(args, "--duration", 60.0);
    let data = std::fs::read(&file).expect("read file");
    let npk = data.len() / PKT;
    // PCR pid = first pid with a PCR; collect (packet index, unwrapped pcr).
    const M: u64 = (1u64 << 33) * 300;
    let (mut pcr_pid, mut wraps, mut last_raw) = (-1i32, 0u64, 0u64);
    let mut marks: Vec<(usize, f64)> = Vec::new();
    for i in 0..npk {
        let p = &data[i * PKT..(i + 1) * PKT];
        if p[0] != 0x47 {
            panic!("file is not 188-byte aligned TS");
        }
        let pid = (((p[1] & 0x1f) as i32) << 8) | p[2] as i32;
        let afc = (p[3] >> 4) & 3;
        if afc & 2 != 0 && p[4] >= 7 && p[5] & 0x10 != 0 && (pcr_pid < 0 || pcr_pid == pid) {
            pcr_pid = pid;
            let raw = pcr_of(p);
            if raw + M / 2 < last_raw {
                wraps += 1;
            }
            last_raw = raw;
            marks.push((i, (raw + wraps * M) as f64 / 27e6));
        }
    }
    assert!(marks.len() >= 2, "need at least two PCRs in the file");
    // Time of every packet by linear interpolation between PCR packets, extrapolated at the ends.
    let mut t = vec![0f64; npk];
    for w in marks.windows(2) {
        let ((i0, t0), (i1, t1)) = (w[0], w[1]);
        let slope = (t1 - t0) / (i1 - i0) as f64;
        for i in i0..i1 {
            t[i] = t0 + (i - i0) as f64 * slope;
        }
    }
    let (fi, ft) = marks[0];
    let (li, lt) = *marks.last().unwrap();
    let s0 = (marks[1].1 - ft) / (marks[1].0 - fi) as f64;
    for i in 0..fi {
        t[i] = ft - (fi - i) as f64 * s0;
    }
    let sl = (lt - marks[marks.len() - 2].1) / (li - marks[marks.len() - 2].0) as f64;
    for i in li..npk {
        t[i] = lt + (i - li) as f64 * sl;
    }
    let base = t[0];
    let file_s = t[npk - 1] - base;
    let rate = data.len() as f64 * 8.0 / file_s;
    eprintln!("feed: {} packets, {:.1} s, {:.3} Mbit/s (PCR pid {})", npk, file_s, rate / 1e6, pcr_pid);
    if file_s < duration {
        eprintln!("feed: warning: file ({:.0} s) is shorter than --duration ({:.0} s); stops early", file_s, duration);
    }
    // Datagrams of 7 packets, due when the last of their packets is due.
    let per = 7usize;
    let ndg = npk / per;
    let due: Arc<Vec<f64>> = Arc::new((0..ndg).map(|d| t[d * per + per - 1] - base).collect());
    let data = Arc::new(data);
    // Bytes handed to the kernel, so the harness can compare what came out of a tool with what went in over the
    // same window (stdin: `reset` starts a window, `report` prints the bytes sent since).
    let sent = Arc::new(AtomicU64::new(0));
    let start = Instant::now();
    let mut hs = Vec::new();
    for tid in 0..threads {
        let (data, due, host, sent) = (data.clone(), due.clone(), host.clone(), sent.clone());
        hs.push(std::thread::spawn(move || {
            let sock = UdpSocket::bind("0.0.0.0:0").unwrap();
            set_buf(&sock, 7, 4 << 20);
            let mine: Vec<usize> = (0..count).filter(|i| i % threads == tid).collect();
            let offs: Vec<f64> = mine.iter().map(|i| (i % 16) as f64 * 0.0025).collect();
            let mut next = vec![0usize; mine.len()];
            let dests: Vec<String> = mine.iter().map(|i| format!("{}:{}", host, port as usize + i)).collect();
            loop {
                let now = start.elapsed().as_secs_f64();
                if now > duration {
                    break;
                }
                let mut soonest = now + 0.001;
                let mut live = false;
                for k in 0..mine.len() {
                    let mut burst = 0;
                    while next[k] < ndg && due[next[k]] + offs[k] <= now && burst < 64 {
                        let d = next[k];
                        if let Ok(b) = sock.send_to(&data[d * per * PKT..(d + 1) * per * PKT], &dests[k]) {
                            sent.fetch_add(b as u64, Ordering::Relaxed);
                        }
                        next[k] += 1;
                        burst += 1;
                    }
                    if next[k] < ndg {
                        live = true;
                        let nd = due[next[k]] + offs[k];
                        if nd < soonest {
                            soonest = nd;
                        }
                    }
                }
                if !live {
                    break;
                }
                let wait = soonest - start.elapsed().as_secs_f64();
                if wait > 0.0 {
                    std::thread::sleep(Duration::from_secs_f64(wait));
                }
            }
        }));
    }
    println!("{{\"ready\":true,\"rate_bps\":{:.0},\"file_s\":{:.2}}}", rate, file_s);
    std::io::stdout().flush().unwrap();
    sent_reporter(sent, Arc::new(AtomicU64::new(0)));
    for h in hs {
        let _ = h.join();
    }
}

/// Answers `reset` / `report` on stdin with the bytes sent (and reconnects) since the last reset.
fn sent_reporter(sent: Arc<AtomicU64>, reconnects: Arc<AtomicU64>) {
    std::thread::spawn(move || {
        let (mut base, mut rbase, mut t0) = (0u64, 0u64, Instant::now());
        for line in std::io::stdin().lock().lines() {
            match line.unwrap_or_default().trim() {
                "reset" => {
                    base = sent.load(Ordering::Relaxed);
                    rbase = reconnects.load(Ordering::Relaxed);
                    t0 = Instant::now();
                }
                "report" => {
                    println!(
                        "{{\"bytes_sent\":{},\"reconnects\":{},\"elapsed_s\":{:.3}}}",
                        sent.load(Ordering::Relaxed) - base,
                        reconnects.load(Ordering::Relaxed) - rbase,
                        t0.elapsed().as_secs_f64()
                    );
                    std::io::stdout().flush().unwrap();
                }
                _ => {}
            }
        }
    });
}

// ---------------------------------------------------------------- HTTP body reading

/// Decodes an HTTP/1.1 body: plain (`chunked == false`) or chunked transfer coding.
struct Body {
    chunked: bool,
    left: usize,      // bytes left in the current chunk
    line: Vec<u8>,    // chunk-size line being collected
    skip_crlf: usize, // CRLF after a chunk's data
}

impl Body {
    fn new(chunked: bool) -> Self {
        Body { chunked, left: 0, line: Vec::new(), skip_crlf: 0 }
    }
    /// Appends the payload in `inp` to `out`.
    fn feed(&mut self, mut inp: &[u8], out: &mut Vec<u8>) {
        if !self.chunked {
            out.extend_from_slice(inp);
            return;
        }
        while !inp.is_empty() {
            if self.skip_crlf > 0 {
                let n = self.skip_crlf.min(inp.len());
                self.skip_crlf -= n;
                inp = &inp[n..];
            } else if self.left > 0 {
                let n = self.left.min(inp.len());
                out.extend_from_slice(&inp[..n]);
                self.left -= n;
                inp = &inp[n..];
                if self.left == 0 {
                    self.skip_crlf = 2;
                }
            } else {
                let c = inp[0];
                inp = &inp[1..];
                if c == b'\n' {
                    let txt = String::from_utf8_lossy(&self.line).to_string();
                    let hex = txt.trim().split(';').next().unwrap_or("").trim().to_string();
                    self.line.clear();
                    if !hex.is_empty() {
                        self.left = usize::from_str_radix(&hex, 16).unwrap_or(0);
                    }
                } else {
                    self.line.push(c);
                }
            }
        }
    }
}

/// Splits a response head into (status code, chunked?).
fn parse_head(head: &[u8]) -> (u32, bool) {
    let txt = String::from_utf8_lossy(head).to_ascii_lowercase();
    let code = txt.lines().next().and_then(|l| l.split(' ').nth(1)).and_then(|c| c.parse().ok()).unwrap_or(1);
    let chunked = txt.lines().any(|l| l.starts_with("transfer-encoding:") && l.contains("chunked"));
    (code, chunked)
}

// ---------------------------------------------------------------- fanout

fn read_lines(path: &str) -> Vec<String> {
    std::fs::read_to_string(path)
        .expect("read paths file")
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect()
}

fn fanout(args: &[String]) {
    let host = arg(args, "--host").expect("--host");
    let paths = read_lines(&arg(args, "--paths-file").expect("--paths-file"));
    let port: u16 = arg_or(args, "--port", 20000);
    let count: usize = arg_or(args, "--count", 1);
    let sent = Arc::new(AtomicU64::new(0));
    let reconnects = Arc::new(AtomicU64::new(0));
    let k = paths.len().min(count);
    for (ch, path) in paths.into_iter().take(k).enumerate() {
        let dests: Vec<String> = (0..count).filter(|i| i % k == ch).map(|i| format!("127.0.0.1:{}", port as usize + i)).collect();
        let (host, sent, reconnects) = (host.clone(), sent.clone(), reconnects.clone());
        std::thread::spawn(move || {
            let sock = UdpSocket::bind("0.0.0.0:0").unwrap();
            set_buf(&sock, 7, 4 << 20);
            let mut first = true;
            loop {
                if !first {
                    reconnects.fetch_add(1, Ordering::Relaxed);
                    std::thread::sleep(Duration::from_secs(1));
                }
                first = false;
                let mut s = match TcpStream::connect(&host) {
                    Ok(s) => s,
                    Err(e) => {
                        eprintln!("fanout: channel {}: connect: {}", ch + 1, e);
                        continue;
                    }
                };
                let _ = s.set_read_timeout(Some(Duration::from_secs(10)));
                let req = format!("GET {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: tsbench\r\nConnection: close\r\n\r\n", path, host);
                if s.write_all(req.as_bytes()).is_err() {
                    continue;
                }
                let mut buf = vec![0u8; 65536];
                let mut head: Vec<u8> = Vec::new();
                let mut body: Option<Body> = None;
                let mut ts: Vec<u8> = Vec::new();
                loop {
                    let n = match s.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    let mut payload = Vec::new();
                    match body.as_mut() {
                        Some(b) => b.feed(&buf[..n], &mut payload),
                        None => {
                            head.extend_from_slice(&buf[..n]);
                            if let Some(pos) = head.windows(4).position(|w| w == b"\r\n\r\n") {
                                let (code, chunked) = parse_head(&head[..pos]);
                                if code != 200 {
                                    eprintln!("fanout: channel {}: HTTP {}", ch + 1, code);
                                    break;
                                }
                                let mut b = Body::new(chunked);
                                b.feed(&head[pos + 4..], &mut payload);
                                body = Some(b);
                            }
                        }
                    }
                    ts.extend_from_slice(&payload);
                    // Resynchronise on the sync byte, then send whole 7-packet datagrams.
                    while !ts.is_empty() && ts[0] != 0x47 {
                        ts.remove(0);
                    }
                    let whole = ts.len() / (7 * PKT) * (7 * PKT);
                    for dg in ts[..whole].chunks(7 * PKT) {
                        for d in &dests {
                            if let Ok(b) = sock.send_to(dg, d) {
                                sent.fetch_add(b as u64, Ordering::Relaxed);
                            }
                        }
                    }
                    ts.drain(..whole);
                }
                eprintln!("fanout: channel {}: connection ended, reconnecting", ch + 1);
            }
        });
    }
    println!("{{\"ready\":true,\"rate_bps\":0,\"channels\":{}}}", k);
    std::io::stdout().flush().unwrap();
    sent_reporter(sent, reconnects);
    loop {
        std::thread::sleep(Duration::from_secs(3600));
    }
}

// ---------------------------------------------------------------- sink

struct Port {
    dgrams: u64,
    pkts: u64,
    bytes: u64,
    cc_err: u64,
    cc_checked: u64,
    cc_dup: u64,
    sync_err: u64,
    malformed: u64,
    first_ns: u64,
    last_ns: u64,
    max_gap_ns: u64,
    gaps_1s: u64,
    last_cc: Vec<i16>,
    pcr_pid: i32,
    wraps: u64,
    last_raw: u64,
    pcr: Vec<(u64, f64)>,
}

impl Port {
    fn new() -> Self {
        Port {
            dgrams: 0, pkts: 0, bytes: 0, cc_err: 0, cc_checked: 0, cc_dup: 0, sync_err: 0, malformed: 0,
            first_ns: 0, last_ns: 0, max_gap_ns: 0, gaps_1s: 0, last_cc: vec![-1; 8192], pcr_pid: -1, wraps: 0,
            last_raw: 0, pcr: Vec::new(),
        }
    }
    fn reset(&mut self) {
        self.dgrams = 0; self.pkts = 0; self.bytes = 0; self.cc_err = 0; self.cc_checked = 0;
        self.cc_dup = 0; self.sync_err = 0; self.malformed = 0; self.max_gap_ns = 0; self.gaps_1s = 0; self.last_ns = 0;
        self.pcr.clear();
    }
    fn feed(&mut self, buf: &[u8], at: u64) {
        const M: u64 = (1u64 << 33) * 300;
        self.dgrams += 1;
        self.bytes += buf.len() as u64;
        if self.first_ns == 0 {
            self.first_ns = at;
        }
        if self.last_ns != 0 {
            let g = at.saturating_sub(self.last_ns);
            if g > self.max_gap_ns {
                self.max_gap_ns = g;
            }
            if g > 1_000_000_000 {
                self.gaps_1s += 1;
            }
        }
        self.last_ns = at;
        if buf.len() % PKT != 0 {
            self.malformed += 1;
        }
        for p in buf.chunks_exact(PKT) {
            if p[0] != 0x47 {
                self.sync_err += 1;
                continue;
            }
            self.pkts += 1;
            let pid = (((p[1] & 0x1f) as usize) << 8) | p[2] as usize;
            if pid == 0x1fff {
                continue;
            }
            let afc = (p[3] >> 4) & 3;
            let cc = (p[3] & 0xf) as i16;
            let mut disc = false;
            if afc & 2 != 0 && p[4] > 0 {
                let fl = p[5];
                disc = fl & 0x80 != 0;
                if fl & 0x10 != 0 && p[4] >= 7 && (self.pcr_pid < 0 || self.pcr_pid == pid as i32) {
                    self.pcr_pid = pid as i32;
                    let raw = pcr_of(p);
                    if raw + M / 2 < self.last_raw {
                        self.wraps += 1;
                    }
                    self.last_raw = raw;
                    self.pcr.push((at, (raw + self.wraps * M) as f64 / 27e6));
                }
            }
            if afc & 1 != 0 {
                let last = self.last_cc[pid];
                if last >= 0 && !disc {
                    self.cc_checked += 1;
                    if cc == last {
                        self.cc_dup += 1;
                    } else if cc != (last + 1) & 15 {
                        self.cc_err += 1;
                    }
                }
                self.last_cc[pid] = cc;
            }
        }
    }
    /// (p99 |residual| ns, stddev ns, drift ppm) of arrival time against PCR time, after a linear fit.
    fn jitter(&self) -> Option<(f64, f64, f64)> {
        let n = self.pcr.len();
        if n < 10 {
            return None;
        }
        let (a0, p0) = self.pcr[0];
        let xs: Vec<f64> = self.pcr.iter().map(|&(_, p)| (p - p0) * 1e9).collect();
        let ys: Vec<f64> = self.pcr.iter().map(|&(a, _)| a as f64 - a0 as f64).collect();
        let nf = n as f64;
        let (mx, my) = (xs.iter().sum::<f64>() / nf, ys.iter().sum::<f64>() / nf);
        let (mut sxx, mut sxy) = (0.0, 0.0);
        for i in 0..n {
            sxx += (xs[i] - mx) * (xs[i] - mx);
            sxy += (xs[i] - mx) * (ys[i] - my);
        }
        let beta = sxy / sxx;
        let alpha = my - beta * mx;
        let res: Vec<f64> = (0..n).map(|i| ys[i] - (alpha + beta * xs[i])).collect();
        let mut abs: Vec<f64> = res.iter().map(|r| r.abs()).collect();
        abs.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let var = res.iter().map(|r| r * r).sum::<f64>() / nf;
        Some((pct(&abs, 0.99).unwrap(), var.sqrt(), (beta - 1.0) * 1e6))
    }
}

fn median(v: &mut Vec<f64>) -> Option<f64> {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    pct(v, 0.5)
}

fn sink(args: &[String]) {
    let port: u16 = arg_or(args, "--port", 30000);
    let count: usize = arg_or(args, "--count", 1);
    let quit = Arc::new(AtomicBool::new(false));
    let ports: Vec<Arc<Mutex<Port>>> = (0..count).map(|_| Arc::new(Mutex::new(Port::new()))).collect();
    let mut hs = Vec::new();
    for i in 0..count {
        let sock = UdpSocket::bind(("127.0.0.1", port + i as u16)).expect("bind sink port");
        set_buf(&sock, 8, 4 << 20);
        sock.set_read_timeout(Some(Duration::from_millis(200))).unwrap();
        let (st, q) = (ports[i].clone(), quit.clone());
        hs.push(std::thread::Builder::new().stack_size(256 << 10).spawn(move || {
            let mut buf = vec![0u8; 65536];
            while !q.load(Ordering::Relaxed) {
                if let Ok(n) = sock.recv(&mut buf) {
                    let at = now_ns();
                    st.lock().unwrap().feed(&buf[..n], at);
                }
            }
        }).unwrap());
    }
    println!("{{\"ready\":true}}");
    std::io::stdout().flush().unwrap();
    let mut t0 = Instant::now();
    for line in std::io::stdin().lock().lines() {
        let line = line.unwrap_or_default();
        match line.trim() {
            "reset" => {
                for p in &ports {
                    p.lock().unwrap().reset();
                }
                t0 = Instant::now();
            }
            "report" => {
                let elapsed = t0.elapsed().as_secs_f64();
                let (mut pk, mut by, mut cce, mut ccc, mut ccd, mut sy, mut mf) = (vec![], 0u64, 0u64, 0u64, 0u64, 0u64, 0u64);
                let (mut with_data, mut with_cc, mut g1) = (0, 0, 0u64);
                let (mut p99, mut sd, mut dr, mut gaps, mut firsts) = (vec![], vec![], vec![], vec![], vec![]);
                for p in &ports {
                    let p = p.lock().unwrap();
                    pk.push(p.pkts as f64);
                    by += p.bytes; cce += p.cc_err; ccc += p.cc_checked; ccd += p.cc_dup; sy += p.sync_err; mf += p.malformed;
                    if p.pkts > 0 { with_data += 1; }
                    if p.cc_err > 0 { with_cc += 1; }
                    if let Some((a, b, c)) = p.jitter() { p99.push(a); sd.push(b); dr.push(c); }
                    gaps.push(p.max_gap_ns as f64 / 1e6);
                    g1 += p.gaps_1s;
                    firsts.push(p.first_ns.to_string());
                }
                let pkt_total: f64 = pk.iter().sum();
                let (pmin, pmax) = (pk.iter().cloned().fold(f64::MAX, f64::min), pk.iter().cloned().fold(0.0, f64::max));
                let pmed = median(&mut pk);
                let p99max = p99.iter().cloned().fold(f64::NAN, f64::max);
                let gmax = gaps.iter().cloned().fold(0.0, f64::max);
                println!(
                    "{{\"ports\":{},\"ports_with_data\":{},\"elapsed_s\":{:.3},\"pkts_total\":{},\"bytes_total\":{},\"pkts_min\":{},\"pkts_median\":{},\"pkts_max\":{},\"cc_errors\":{},\"cc_checked\":{},\"cc_dups\":{},\"ports_with_cc_errors\":{},\"sync_errors\":{},\"malformed_datagrams\":{},\"pcr_streams\":{},\"pcr_p99_abs_ns_median\":{},\"pcr_p99_abs_ns_max\":{},\"pcr_std_ns_median\":{},\"pcr_drift_ppm_median\":{},\"max_gap_ms_median\":{},\"max_gap_ms_max\":{:.3},\"gaps_over_1s\":{},\"first_ns\":[{}]}}",
                    count, with_data, elapsed, pkt_total as u64, by, pmin as u64, jf(pmed), pmax as u64, cce, ccc, ccd, with_cc, sy, mf,
                    p99.len(), jf(median(&mut p99.clone())), jf(Some(p99max)), jf(median(&mut sd)), jf(median(&mut dr)),
                    jf(median(&mut gaps)), gmax, g1, firsts.join(",")
                );
                std::io::stdout().flush().unwrap();
            }
            "quit" => break,
            _ => {}
        }
    }
    quit.store(true, Ordering::Relaxed);
    for h in hs {
        let _ = h.join();
    }
}

// ---------------------------------------------------------------- clients

fn clients(args: &[String]) {
    let host = arg_or(args, "--host", "127.0.0.1:8000".to_string());
    let path = arg_or(args, "--path", "/".to_string());
    let paths: Vec<String> = arg(args, "--paths-file").map(|f| read_lines(&f)).unwrap_or_else(|| vec![path]);
    let count: usize = arg_or(args, "--count", 1);
    let bytes: Arc<Vec<AtomicU64>> = Arc::new((0..count).map(|_| AtomicU64::new(0)).collect());
    let status: Arc<Vec<AtomicU32>> = Arc::new((0..count).map(|_| AtomicU32::new(0)).collect());
    let quit = Arc::new(AtomicBool::new(false));
    for i in 0..count {
        let (bytes, status, quit, host, path) = (bytes.clone(), status.clone(), quit.clone(), host.clone(), paths[i % paths.len()].clone());
        std::thread::Builder::new().stack_size(128 << 10).spawn(move || {
            std::thread::sleep(Duration::from_micros(1500 * i as u64));
            let mut s = match TcpStream::connect(&host) {
                Ok(s) => s,
                Err(_) => return,
            };
            let _ = s.set_read_timeout(Some(Duration::from_millis(500)));
            let _ = s.write_all(format!("GET {} HTTP/1.1\r\nHost: bench\r\nConnection: close\r\n\r\n", path).as_bytes());
            let mut buf = vec![0u8; 65536];
            let mut head: Vec<u8> = Vec::new();
            let mut body: Option<Body> = None;
            let mut payload = Vec::new();
            while !quit.load(Ordering::Relaxed) {
                match s.read(&mut buf) {
                    Ok(0) => return,
                    Ok(n) => {
                        payload.clear();
                        if let Some(b) = body.as_mut() {
                            b.feed(&buf[..n], &mut payload);
                        } else {
                            head.extend_from_slice(&buf[..n]);
                            if let Some(pos) = head.windows(4).position(|w| w == b"\r\n\r\n") {
                                let (code, chunked) = parse_head(&head[..pos]);
                                status[i].store(code, Ordering::Relaxed);
                                let mut b = Body::new(chunked);
                                b.feed(&head[pos + 4..], &mut payload);
                                body = Some(b);
                            }
                        }
                        bytes[i].fetch_add(payload.len() as u64, Ordering::Relaxed);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock || e.kind() == std::io::ErrorKind::TimedOut => {}
                    Err(_) => return,
                }
            }
        }).unwrap();
    }
    println!("{{\"ready\":true}}");
    std::io::stdout().flush().unwrap();
    let mut base = vec![0u64; count];
    let mut t0 = Instant::now();
    for line in std::io::stdin().lock().lines() {
        match line.unwrap_or_default().trim() {
            "reset" => {
                for i in 0..count {
                    base[i] = bytes[i].load(Ordering::Relaxed);
                }
                t0 = Instant::now();
            }
            "report" => {
                let el = t0.elapsed().as_secs_f64();
                let connected = (0..count).filter(|&i| status[i].load(Ordering::Relaxed) != 0).count();
                let ok200 = (0..count).filter(|&i| status[i].load(Ordering::Relaxed) == 200).count();
                let mut mb: Vec<f64> = (0..count)
                    .map(|i| (bytes[i].load(Ordering::Relaxed) - base[i]) as f64 * 8.0 / el / 1e6)
                    .collect();
                let total: f64 = mb.iter().sum();
                let total_bytes: u64 = (0..count).map(|i| bytes[i].load(Ordering::Relaxed) - base[i]).sum();
                mb.sort_by(|a, b| a.partial_cmp(b).unwrap());
                let med = pct(&mb, 0.5).unwrap_or(0.0);
                let starved = mb.iter().filter(|&&x| x < med * 0.5).count();
                let receiving = mb.iter().filter(|&&x| x > 0.1).count();
                println!(
                    "{{\"clients\":{},\"connected\":{},\"http_200\":{},\"receiving\":{},\"starved\":{},\"elapsed_s\":{:.3},\"bytes_total\":{},\"total_mbps\":{:.2},\"min_mbps\":{},\"p5_mbps\":{},\"median_mbps\":{},\"max_mbps\":{}}}",
                    count, connected, ok200, receiving, starved, el, total_bytes, total, jf(pct(&mb, 0.0)), jf(pct(&mb, 0.05)), jf(Some(med)), jf(pct(&mb, 1.0))
                );
                std::io::stdout().flush().unwrap();
            }
            "quit" => break,
            _ => {}
        }
    }
    quit.store(true, Ordering::Relaxed);
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(|s| s.as_str()) {
        Some("feed") => feed(&args[2..]),
        Some("sink") => sink(&args[2..]),
        Some("clients") => clients(&args[2..]),
        Some("fanout") => fanout(&args[2..]),
        _ => {
            eprintln!("usage: tsbench feed|sink|clients|fanout ... (see the header of tsbench.rs)");
            std::process::exit(2);
        }
    }
}
