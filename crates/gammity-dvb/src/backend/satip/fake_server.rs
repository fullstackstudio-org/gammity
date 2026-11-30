//! An in-process SAT>IP server for tests: it accepts the RTSP requests of a client
//! (`OPTIONS`, `SETUP` with the tuning query, `PLAY` with `pids=`/`addpids=`/`delpids=` and
//! a new tuning, `TEARDOWN`), serves a TS fixture filtered by the requested PIDs as RTP over
//! UDP or interleaved in the RTSP connection, sends RTCP APP packets with lock, level and
//! quality, and can refuse a tune, drop a session or ask for credentials.
//!
//! It follows SAT>IP specification 1.2.2 as it is understood, not a real server: a real one
//! is the only proof (see docs/testing.md). Not for production use: it has no limits on the
//! number of connections and speaks only what the tests need.

use std::{
    collections::{BTreeSet, HashMap},
    io,
    net::{IpAddr, SocketAddr},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering},
    },
    time::Duration,
};

use gammity_rtsp::auth::base64_encode;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream, UdpSocket},
    sync::mpsc,
    task::JoinHandle,
};

use super::rtcp::{build_app, build_rtp};

const TS: usize = 188;
/// TS packets per RTP packet.
const PER_RTP: usize = 7;
/// Longest request head the fake server reads.
const MAX_HEAD: usize = 16 * 1024;

/// How the fake server behaves.
#[derive(Debug, Clone)]
pub struct FakeSatipConfig {
    /// The TS fixture, looped; whole packets (a trailing partial packet is ignored).
    pub ts: Vec<u8>,
    /// How fast the fixture is served, in bit/s.
    pub bitrate_bps: u64,
    /// The `timeout=` of the sessions, in seconds.
    pub session_timeout_s: u32,
    /// Time between two RTCP APP packets; `None` sends none (a server without them).
    pub rtcp_interval: Option<Duration>,
    /// Lock of the frontend in the reports.
    pub lock: bool,
    /// Level (0..=255) of the reports.
    pub level: u8,
    /// Quality (0..=15) of the reports.
    pub quality: u8,
    /// Frontends of the server: sessions beyond that get `503`.
    pub frontends: usize,
    /// Refuse every tune (`SETUP`, and `PLAY` with a tuning) with this status and reason.
    pub refuse_tune: Option<(u16, String)>,
    /// Refuse a `PLAY` with more PIDs than this (`406`), like a server with few filters.
    pub max_pids: Option<usize>,
    /// Require Basic authentication with this user and password.
    pub credentials: Option<(String, String)>,
}

impl FakeSatipConfig {
    /// A server that serves `ts` at 8 Mbit/s, locked, with reports every 100 ms.
    #[must_use]
    pub fn new(ts: Vec<u8>) -> Self {
        Self {
            ts,
            bitrate_bps: 8_000_000,
            session_timeout_s: 30,
            rtcp_interval: Some(Duration::from_millis(100)),
            lock: true,
            level: 200,
            quality: 15,
            frontends: 4,
            refuse_tune: None,
            max_pids: None,
            credentials: None,
        }
    }
}

/// The PIDs a session is served.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServedPids {
    /// The whole TS (`pids=all`).
    All,
    /// These PIDs (`none` is the empty list).
    List(BTreeSet<u16>),
}

impl ServedPids {
    fn passes(&self, pid: u16) -> bool {
        match self {
            Self::All => true,
            Self::List(set) => set.contains(&pid),
        }
    }
}

#[derive(Debug)]
struct Shared {
    pids: Mutex<ServedPids>,
    query: Mutex<String>,
}

enum Sink {
    Udp {
        socket: Arc<UdpSocket>,
        rtp: SocketAddr,
        rtcp: SocketAddr,
    },
    Tcp {
        writer: mpsc::UnboundedSender<Vec<u8>>,
        rtp: u8,
        rtcp: u8,
    },
}

struct SessionEntry {
    stream_id: u32,
    shared: Arc<Shared>,
    sink: Option<Sink>,
    streamer: Option<JoinHandle<()>>,
}

impl Drop for SessionEntry {
    fn drop(&mut self) {
        if let Some(task) = self.streamer.take() {
            task.abort();
        }
    }
}

struct State {
    config: Mutex<FakeSatipConfig>,
    fixture: Arc<Vec<u8>>,
    sessions: Mutex<HashMap<String, SessionEntry>>,
    requests: Mutex<Vec<String>>,
    tunes: Mutex<Vec<String>>,
    next_session: AtomicU32,
    next_stream: AtomicU32,
    lock: AtomicBool,
    level: AtomicU8,
    /// Bumped to make every connection close.
    epoch: tokio::sync::watch::Sender<u64>,
}

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A running fake server on loopback. Dropping it stops everything.
pub struct FakeSatipServer {
    addr: SocketAddr,
    state: Arc<State>,
    accept: JoinHandle<()>,
}

impl Drop for FakeSatipServer {
    fn drop(&mut self) {
        self.accept.abort();
        // Connection tasks end with the epoch bump; sessions end with the state.
        self.state.epoch.send_modify(|e| *e += 1);
        locked(&self.state.sessions).clear();
    }
}

impl std::fmt::Debug for FakeSatipServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FakeSatipServer")
            .field("addr", &self.addr)
            .finish_non_exhaustive()
    }
}

impl FakeSatipServer {
    /// Starts a server on `127.0.0.1` and a free port.
    ///
    /// # Errors
    ///
    /// The bind error.
    pub async fn start(config: FakeSatipConfig) -> io::Result<Self> {
        Self::start_on(IpAddr::from([127, 0, 0, 1]), 0, config).await
    }

    /// Starts a server on `ip` and `port` (0 for a free one).
    ///
    /// # Errors
    ///
    /// The bind error.
    pub async fn start_on(ip: IpAddr, port: u16, mut config: FakeSatipConfig) -> io::Result<Self> {
        let usable = config.ts.len() / TS * TS;
        config.ts.truncate(usable);
        let listener = TcpListener::bind((ip, port)).await?;
        let addr = listener.local_addr()?;
        let (epoch, _) = tokio::sync::watch::channel(0);
        let state = Arc::new(State {
            fixture: Arc::new(config.ts.clone()),
            lock: AtomicBool::new(config.lock),
            level: AtomicU8::new(config.level),
            config: Mutex::new(config),
            sessions: Mutex::new(HashMap::new()),
            requests: Mutex::new(Vec::new()),
            tunes: Mutex::new(Vec::new()),
            next_session: AtomicU32::new(0x1000_0000),
            next_stream: AtomicU32::new(1),
            epoch,
        });
        let accept = tokio::spawn({
            let state = Arc::clone(&state);
            async move {
                while let Ok((stream, peer)) = listener.accept().await {
                    tokio::spawn(connection(Arc::clone(&state), stream, peer));
                }
            }
        });
        Ok(Self {
            addr,
            state,
            accept,
        })
    }

    /// The address of the RTSP listener.
    #[must_use]
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// The RTSP port.
    #[must_use]
    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    /// Every request seen so far as `METHOD uri`, in order.
    #[must_use]
    pub fn requests(&self) -> Vec<String> {
        locked(&self.state.requests).clone()
    }

    /// The requests of one method.
    #[must_use]
    pub fn requests_of(&self, method: &str) -> Vec<String> {
        let prefix = format!("{method} ");
        self.requests()
            .into_iter()
            .filter(|r| r.starts_with(&prefix))
            .collect()
    }

    /// The tuning queries accepted so far (`SETUP` and tuning `PLAY`), in order.
    #[must_use]
    pub fn tunes(&self) -> Vec<String> {
        locked(&self.state.tunes).clone()
    }

    /// Open sessions.
    #[must_use]
    pub fn sessions(&self) -> usize {
        locked(&self.state.sessions).len()
    }

    /// The PIDs of the first session, if there is one.
    #[must_use]
    pub fn served_pids(&self) -> Option<ServedPids> {
        locked(&self.state.sessions)
            .values()
            .next()
            .map(|s| locked(&s.shared.pids).clone())
    }

    /// The current tuning query of the first session.
    #[must_use]
    pub fn current_query(&self) -> Option<String> {
        locked(&self.state.sessions)
            .values()
            .next()
            .map(|s| locked(&s.shared.query).clone())
    }

    /// Changes the lock the reports carry.
    pub fn set_lock(&self, lock: bool) {
        self.state.lock.store(lock, Ordering::SeqCst);
    }

    /// Changes the level the reports carry.
    pub fn set_level(&self, level: u8) {
        self.state.level.store(level, Ordering::SeqCst);
    }

    /// Refuses (or accepts again) every tune with `status` and `reason`.
    pub fn refuse_tunes(&self, refusal: Option<(u16, &str)>) {
        locked(&self.state.config).refuse_tune = refusal.map(|(s, r)| (s, r.to_owned()));
    }

    /// Requires (or stops requiring) Basic credentials.
    pub fn set_credentials(&self, credentials: Option<(&str, &str)>) {
        locked(&self.state.config).credentials =
            credentials.map(|(u, p)| (u.to_owned(), p.to_owned()));
    }

    /// Forgets every session and stops their streams: the next request that names one gets
    /// `454 Session Not Found`, like after a server restart or a timeout.
    pub fn forget_sessions(&self) {
        locked(&self.state.sessions).clear();
    }

    /// Closes every RTSP connection (and with them their sessions).
    pub fn drop_connections(&self) {
        self.state.epoch.send_modify(|e| *e += 1);
        locked(&self.state.sessions).clear();
    }
}

// -- a connection ----------------------------------------------------------------------

struct Request {
    method: String,
    uri: String,
    headers: Vec<(String, String)>,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

fn parse_request(head: &str) -> Option<Request> {
    let mut lines = head.split("\r\n");
    let mut parts = lines.next()?.split_whitespace();
    let (method, uri) = (parts.next()?, parts.next()?);
    let headers = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(n, v)| (n.trim().to_owned(), v.trim().to_owned()))
        .collect();
    Some(Request {
        method: method.to_owned(),
        uri: uri.to_owned(),
        headers,
    })
}

struct Reply {
    status: u16,
    reason: String,
    headers: Vec<(String, String)>,
}

impl Reply {
    fn ok() -> Self {
        Self::status(200, "OK")
    }

    fn status(status: u16, reason: impl Into<String>) -> Self {
        Self {
            status,
            reason: reason.into(),
            headers: Vec::new(),
        }
    }

    fn header(mut self, name: &str, value: impl Into<String>) -> Self {
        self.headers.push((name.to_owned(), value.into()));
        self
    }

    fn bytes(&self, cseq: &str) -> Vec<u8> {
        let mut text = format!(
            "RTSP/1.0 {} {}\r\nCSeq: {cseq}\r\n",
            self.status, self.reason
        );
        for (n, v) in &self.headers {
            text.push_str(&format!("{n}: {v}\r\n"));
        }
        text.push_str("\r\n");
        text.into_bytes()
    }
}

async fn connection(state: Arc<State>, stream: TcpStream, peer: SocketAddr) {
    let local_ip = stream.local_addr().map_or(peer.ip(), |a| a.ip());
    let (mut read, mut write) = stream.into_split();
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let mut epoch = state.epoch.subscribe();
    let writer = tokio::spawn(async move {
        while let Some(bytes) = out_rx.recv().await {
            if write.write_all(&bytes).await.is_err() {
                break;
            }
        }
    });
    let mut buf = Vec::new();
    let mut chunk = vec![0u8; 4096];
    'conn: loop {
        // A complete head?
        while let Some(end) = find_head_end(&buf) {
            let head = String::from_utf8_lossy(&buf[..end]).into_owned();
            buf.drain(..end + 4);
            let Some(request) = parse_request(&head) else {
                break 'conn;
            };
            let reply = handle(&state, &request, local_ip, peer, &out_tx);
            let cseq = request.header("CSeq").unwrap_or("0").to_owned();
            if out_tx.send(reply.bytes(&cseq)).is_err() {
                break 'conn;
            }
        }
        if buf.len() > MAX_HEAD {
            break;
        }
        tokio::select! {
            n = read.read(&mut chunk) => match n {
                Ok(0) | Err(_) => break,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
            },
            _ = epoch.changed() => break,
        }
    }
    // Sessions that were set up on this connection end with it: those whose frames went
    // through this writer. UDP sessions live on (they end by timeout or TEARDOWN), like on a
    // real server; tests that need them gone call `forget_sessions`.
    writer.abort();
    locked(&state.sessions).retain(|_, s| match &s.sink {
        Some(Sink::Tcp { writer, .. }) => !writer.same_channel(&out_tx),
        _ => true,
    });
}

fn find_head_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

/// The query part of a URI.
fn query_of(uri: &str) -> &str {
    uri.split_once('?').map_or("", |(_, q)| q)
}

/// The stream id of `.../stream=N?...`.
fn stream_id_of(uri: &str) -> Option<u32> {
    let path = uri.split('?').next()?;
    path.rsplit_once("stream=")?
        .1
        .trim_end_matches('/')
        .parse()
        .ok()
}

fn session_id(request: &Request) -> Option<String> {
    request
        .header("Session")
        .map(|s| s.split(';').next().unwrap_or("").trim().to_owned())
}

fn handle(
    state: &Arc<State>,
    request: &Request,
    local_ip: IpAddr,
    peer: SocketAddr,
    out: &mpsc::UnboundedSender<Vec<u8>>,
) -> Reply {
    locked(&state.requests).push(format!("{} {}", request.method, request.uri));
    let config = locked(&state.config).clone();

    if let Some((user, pass)) = &config.credentials {
        let expected = format!(
            "Basic {}",
            base64_encode(format!("{user}:{pass}").as_bytes())
        );
        if request.header("Authorization") != Some(expected.as_str()) {
            return Reply::status(401, "Unauthorized")
                .header("WWW-Authenticate", "Basic realm=\"satip\"");
        }
    }

    match request.method.as_str() {
        "OPTIONS" => {
            let unknown =
                session_id(request).is_some_and(|id| !locked(&state.sessions).contains_key(&id));
            if unknown {
                Reply::status(454, "Session Not Found")
            } else {
                Reply::ok().header("Public", "OPTIONS, DESCRIBE, SETUP, PLAY, TEARDOWN")
            }
        }
        "SETUP" => setup(state, request, &config, local_ip, peer, out),
        "PLAY" => play(state, request, &config),
        "TEARDOWN" => match session_id(request) {
            Some(id) if locked(&state.sessions).remove(&id).is_some() => Reply::ok(),
            _ => Reply::status(454, "Session Not Found"),
        },
        _ => Reply::status(501, "Not Implemented"),
    }
}

fn parse_pair(text: &str) -> Option<(u16, u16)> {
    let (a, b) = text.split_once('-')?;
    Some((a.trim().parse().ok()?, b.trim().parse().ok()?))
}

fn setup(
    state: &Arc<State>,
    request: &Request,
    config: &FakeSatipConfig,
    local_ip: IpAddr,
    peer: SocketAddr,
    out: &mpsc::UnboundedSender<Vec<u8>>,
) -> Reply {
    if let Some((status, reason)) = &config.refuse_tune {
        return Reply::status(*status, reason.clone());
    }
    let query = query_of(&request.uri).to_owned();
    if !query.split('&').any(|p| p.starts_with("freq=")) || !query.contains("msys=") {
        return Reply::status(400, "Bad Request");
    }
    let mut sessions = locked(&state.sessions);
    if sessions.len() >= config.frontends {
        return Reply::status(503, "Service Unavailable");
    }
    let Some(transport) = request.header("Transport") else {
        return Reply::status(461, "Unsupported Transport");
    };
    let mut interleaved = None;
    let mut client_port = None;
    for part in transport.split(';') {
        let part = part.trim();
        if let Some(v) = part.strip_prefix("interleaved=") {
            interleaved = parse_pair(v);
        } else if let Some(v) = part.strip_prefix("client_port=") {
            client_port = parse_pair(v);
        }
    }
    let id = format!("{:08X}", state.next_session.fetch_add(1, Ordering::SeqCst));
    let stream_id = state.next_stream.fetch_add(1, Ordering::SeqCst);
    let (sink, transport_reply) = match (interleaved, client_port) {
        (Some((a, b)), _) if transport.contains("/TCP") => (
            Sink::Tcp {
                writer: out.clone(),
                rtp: u8::try_from(a).unwrap_or(0),
                rtcp: u8::try_from(b).unwrap_or(1),
            },
            format!("RTP/AVP/TCP;interleaved={a}-{b}"),
        ),
        (_, Some((a, b))) => {
            let Ok(socket) = std::net::UdpSocket::bind((local_ip, 0)) else {
                return Reply::status(500, "Internal Server Error");
            };
            let _ = socket.set_nonblocking(true);
            let server_port = socket.local_addr().map_or(0, |a| a.port());
            let Ok(socket) = UdpSocket::from_std(socket) else {
                return Reply::status(500, "Internal Server Error");
            };
            (
                Sink::Udp {
                    socket: Arc::new(socket),
                    rtp: SocketAddr::new(peer.ip(), a),
                    rtcp: SocketAddr::new(peer.ip(), b),
                },
                format!(
                    "RTP/AVP;unicast;destination={};client_port={a}-{b};server_port={server_port}-{}",
                    peer.ip(),
                    server_port.saturating_add(1)
                ),
            )
        }
        _ => return Reply::status(461, "Unsupported Transport"),
    };
    locked(&state.tunes).push(query.clone());
    sessions.insert(
        id.clone(),
        SessionEntry {
            stream_id,
            shared: Arc::new(Shared {
                pids: Mutex::new(ServedPids::List(BTreeSet::new())),
                query: Mutex::new(query),
            }),
            sink: Some(sink),
            streamer: None,
        },
    );
    Reply::ok()
        .header(
            "Session",
            format!("{id};timeout={}", config.session_timeout_s),
        )
        .header("Transport", transport_reply)
        .header("com.ses.streamID", stream_id.to_string())
}

fn play(state: &Arc<State>, request: &Request, config: &FakeSatipConfig) -> Reply {
    let Some(id) = session_id(request) else {
        return Reply::status(454, "Session Not Found");
    };
    let mut sessions = locked(&state.sessions);
    let Some(entry) = sessions.get_mut(&id) else {
        return Reply::status(454, "Session Not Found");
    };
    if stream_id_of(&request.uri) != Some(entry.stream_id) {
        return Reply::status(454, "Session Not Found");
    }
    let mut tuning = Vec::new();
    let mut pids = locked(&entry.shared.pids).clone();
    for param in query_of(&request.uri).split('&').filter(|p| !p.is_empty()) {
        let (name, value) = param.split_once('=').unwrap_or((param, ""));
        match name {
            "pids" => {
                pids = match value {
                    "all" => ServedPids::All,
                    "none" => ServedPids::List(BTreeSet::new()),
                    list => ServedPids::List(parse_pids(list)),
                }
            }
            "addpids" => {
                if let ServedPids::List(set) = &mut pids {
                    set.extend(parse_pids(value));
                }
            }
            "delpids" => {
                if let ServedPids::List(set) = &mut pids {
                    for pid in parse_pids(value) {
                        set.remove(&pid);
                    }
                } else if let ServedPids::All = pids {
                    pids = ServedPids::All;
                }
            }
            _ => tuning.push(param),
        }
    }
    if !tuning.is_empty() {
        if let Some((status, reason)) = &config.refuse_tune {
            return Reply::status(*status, reason.clone());
        }
        let query = tuning.join("&");
        locked(&state.tunes).push(query.clone());
        *locked(&entry.shared.query) = query;
    }
    if let (Some(max), ServedPids::List(set)) = (config.max_pids, &pids)
        && set.len() > max
    {
        return Reply::status(406, "Not Acceptable");
    }
    *locked(&entry.shared.pids) = pids;
    if entry.streamer.is_none()
        && let Some(sink) = entry.sink.take()
    {
        entry.streamer = Some(tokio::spawn(stream(
            Arc::clone(state),
            Arc::clone(&entry.shared),
            sink,
            entry.stream_id,
        )));
    }
    Reply::ok()
        .header(
            "Session",
            format!("{id};timeout={}", config.session_timeout_s),
        )
        .header("RTP-Info", format!("url=rtsp://stream={}", entry.stream_id))
}

fn parse_pids(list: &str) -> BTreeSet<u16> {
    list.split(',')
        .filter_map(|p| p.trim().parse::<u16>().ok())
        .filter(|p| *p < 0x2000)
        .collect()
}

// -- the stream ------------------------------------------------------------------------

async fn send(sink: &Sink, rtp: Option<&[u8]>, rtcp: Option<&[u8]>) -> bool {
    match sink {
        Sink::Udp {
            socket,
            rtp: rtp_addr,
            rtcp: rtcp_addr,
        } => {
            if let Some(p) = rtp {
                let _ = socket.send_to(p, rtp_addr).await;
            }
            if let Some(p) = rtcp {
                let _ = socket.send_to(p, rtcp_addr).await;
            }
            true
        }
        Sink::Tcp {
            writer,
            rtp: rtp_ch,
            rtcp: rtcp_ch,
        } => {
            for (channel, packet) in [(*rtp_ch, rtp), (*rtcp_ch, rtcp)] {
                let Some(p) = packet else { continue };
                let mut frame = vec![b'$', channel];
                frame.extend_from_slice(&u16::try_from(p.len()).unwrap_or(0).to_be_bytes());
                frame.extend_from_slice(p);
                if writer.send(frame).is_err() {
                    return false;
                }
            }
            true
        }
    }
}

fn report(state: &State, shared: &Shared, stream_id: u32) -> String {
    let query = locked(&shared.query).clone();
    let freq = query
        .split('&')
        .find_map(|p| p.strip_prefix("freq="))
        .unwrap_or("0");
    let msys = query
        .split('&')
        .find_map(|p| p.strip_prefix("msys="))
        .unwrap_or("dvbs2");
    let pids = match &*locked(&shared.pids) {
        ServedPids::All => "all".to_owned(),
        ServedPids::List(set) if set.is_empty() => "none".to_owned(),
        ServedPids::List(set) => set.iter().map(u16::to_string).collect::<Vec<_>>().join(","),
    };
    let quality = locked(&state.config).quality;
    format!(
        "ver=1.0;src=1;tuner={stream_id},{},{},{quality},{freq},,{msys};pids={pids}",
        state.level.load(Ordering::SeqCst),
        u8::from(state.lock.load(Ordering::SeqCst)),
    )
}

async fn stream(state: Arc<State>, shared: Arc<Shared>, sink: Sink, stream_id: u32) {
    let (bitrate, rtcp_interval) = {
        let config = locked(&state.config);
        (config.bitrate_bps.max(1), config.rtcp_interval)
    };
    let tick = Duration::from_millis(2);
    let per_tick = u64::try_from(tick.as_micros()).unwrap_or(2000) * bitrate / 1_000_000;
    let mut budget_bits: u64 = 0;
    let mut cursor = 0usize;
    let mut seq: u16 = 0;
    let mut timestamp: u32 = 0;
    let ssrc = 0x5A71_9000 + stream_id;
    let mut since_rtcp = Duration::ZERO;
    let mut group: Vec<u8> = Vec::with_capacity(PER_RTP * TS);
    let packets = state.fixture.len() / TS;
    let mut interval = tokio::time::interval(tick);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Burst);
    loop {
        interval.tick().await;
        // The fixture runs at the configured bit rate; what the PID filter drops is simply
        // not sent, so a filtered stream is smaller on the wire, like on a real server.
        budget_bits += per_tick;
        let pids = locked(&shared.pids).clone();
        while budget_bits >= (TS as u64) * 8 && packets > 0 {
            budget_bits -= (TS as u64) * 8;
            let at = cursor * TS;
            let packet = &state.fixture[at..at + TS];
            cursor = (cursor + 1) % packets;
            let pid = (u16::from(packet[1] & 0x1F) << 8) | u16::from(packet[2]);
            if !pids.passes(pid) {
                continue;
            }
            group.extend_from_slice(packet);
            if group.len() == PER_RTP * TS {
                let rtp = build_rtp(seq, timestamp, ssrc, &group);
                seq = seq.wrapping_add(1);
                timestamp = timestamp.wrapping_add(1);
                group.clear();
                if !send(&sink, Some(&rtp), None).await {
                    return;
                }
            }
        }
        if !group.is_empty() {
            let rtp = build_rtp(seq, timestamp, ssrc, &group);
            seq = seq.wrapping_add(1);
            group.clear();
            if !send(&sink, Some(&rtp), None).await {
                return;
            }
        }
        since_rtcp += tick;
        if let Some(every) = rtcp_interval
            && since_rtcp >= every
        {
            since_rtcp = Duration::ZERO;
            let app = build_app(ssrc, &report(&state, &shared, stream_id));
            if !send(&sink, None, Some(&app)).await {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_parse() {
        let r = parse_request(
            "SETUP rtsp://h:1/?freq=1 RTSP/1.0\r\nCSeq: 3\r\nTransport: RTP/AVP;unicast;client_port=1-2",
        )
        .unwrap();
        assert_eq!(r.method, "SETUP");
        assert_eq!(r.header("cseq"), Some("3"));
        assert_eq!(query_of(&r.uri), "freq=1");
        assert_eq!(stream_id_of("rtsp://h:1/stream=12?pids=1"), Some(12));
        assert_eq!(stream_id_of("rtsp://h:1/?freq=1"), None);
    }

    #[test]
    fn pid_lists_parse() {
        assert_eq!(
            parse_pids("0,17, 8191,8192,x,256"),
            [0, 17, 256, 8191].into_iter().collect()
        );
    }
}
