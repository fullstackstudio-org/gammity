//! The async side of the SAT>IP client: one task per opened tuner owns the RTSP connection
//! to the server (`OPTIONS`, `SETUP`, `PLAY`, keepalive, `TEARDOWN`), the UDP sockets or the
//! interleaved channels, and feeds the RTP payload to a channel that the tuner's DVR reader
//! drains. The blocking [`Tuner`](crate::backend::Tuner) side talks to it through commands
//! with std channels (see `mod.rs`), so the adapter's control thread never touches a socket.
//!
//! Everything read from the server is hostile until parsed: message sizes are bounded by
//! `gammity-rtsp`, RTP and RTCP by [`super::rtcp`], and every wait has a timeout.

use std::{
    io,
    net::{IpAddr, SocketAddr},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use async_trait::async_trait;
use bytes::{Buf, Bytes};
use gammity_config::model::SatipTransport;
use gammity_rtsp::{
    auth::{Auth, Credentials, Retry},
    proto::{
        Item, Reader, Request, Response, keepalive_interval, parse_session, parse_transport,
        reply_to,
    },
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpStream, UdpSocket},
    sync::mpsc,
    task::JoinHandle,
    time::{sleep_until, timeout},
};

use super::{
    query::{pids_change, pids_value},
    rtcp::{TunerReport, parse_rtcp, parse_rtp},
};
use crate::backend::{FeStatus, FilterOutcome, FilterPlan, SignalReading, TsSource};

/// What the server sees of us.
const USER_AGENT: &str = concat!("gammity/", env!("CARGO_PKG_VERSION"));
/// Size of one TS packet.
const TS: usize = 188;
/// RTP packets queued for the DVR reader before new ones are dropped (about 5 MB).
pub(super) const QUEUE: usize = 4096;
/// Receive buffer of the UDP sockets.
const UDP_RCVBUF: usize = 2 * 1024 * 1024;
/// How long a status report counts as current.
const REPORT_MAX_AGE: Duration = Duration::from_secs(5);
/// Without any report, data seen within this long stands for lock ...
const DATA_LOCK_WINDOW: Duration = Duration::from_secs(2);
/// ... once data has flowed for this long without a single report (servers that send RTCP
/// APP packets send the first one well within a second).
const NO_REPORT_GRACE: Duration = Duration::from_secs(2);
/// How often a waiting DVR read looks at whether the session is gone.
const DEAD_POLL: Duration = Duration::from_millis(200);
/// How long `TEARDOWN` may take.
const TEARDOWN_TIMEOUT: Duration = Duration::from_secs(1);
/// Attempts to find a free UDP port pair.
const PORT_TRIES: usize = 32;

/// How to reach a server.
#[derive(Clone)]
pub struct Settings {
    /// Host name or address.
    pub host: String,
    /// RTSP port.
    pub port: u16,
    /// How the stream arrives.
    pub transport: SatipTransport,
    /// Basic or Digest credentials, used when the server asks.
    pub credentials: Option<Credentials>,
    /// Timeout of the connection and of every RTSP response.
    pub timeout: Duration,
    /// For log lines.
    pub label: String,
}

impl std::fmt::Debug for Settings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Settings")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("transport", &self.transport)
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

/// Counters of one session.
#[derive(Debug, Default)]
pub struct Stats {
    /// RTP packets delivered to the reader.
    pub packets: AtomicU64,
    /// RTP packets missing in the sequence.
    pub lost: AtomicU64,
    /// Datagrams that were not valid RTP carrying whole TS packets.
    pub malformed: AtomicU64,
    /// Datagrams that did not come from the server.
    pub foreign: AtomicU64,
    /// Packets dropped because the reader was behind.
    pub dropped: AtomicU64,
}

/// What the task shares with the tuner.
#[derive(Debug)]
pub struct Link {
    state: Mutex<LinkState>,
    created: Instant,
    last_data_ms: AtomicU64,
    first_data_ms: AtomicU64,
    /// Counters.
    pub stats: Stats,
}

#[derive(Debug, Default)]
struct LinkState {
    /// Why the session is gone.
    dead: Option<String>,
    /// The last frontend status of the server and when it arrived.
    report: Option<(TunerReport, Instant)>,
    /// Whether any report ever arrived.
    reports_seen: bool,
}

impl Link {
    /// A fresh link.
    #[must_use]
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(LinkState::default()),
            created: Instant::now(),
            // 0 = never.
            last_data_ms: AtomicU64::new(0),
            first_data_ms: AtomicU64::new(0),
            stats: Stats::default(),
        })
    }

    fn state(&self) -> MutexGuard<'_, LinkState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Why the session ended, if it did.
    #[must_use]
    pub fn dead(&self) -> Option<String> {
        self.state().dead.clone()
    }

    fn mark_dead(&self, reason: &str) {
        let mut state = self.state();
        if state.dead.is_none() {
            state.dead = Some(reason.to_owned());
        }
    }

    fn saw_data(&self) {
        let ms = u64::try_from(self.created.elapsed().as_millis()).unwrap_or(u64::MAX);
        let _ =
            self.first_data_ms
                .compare_exchange(0, ms.max(1), Ordering::Relaxed, Ordering::Relaxed);
        self.last_data_ms.store(ms.max(1), Ordering::Relaxed);
    }

    fn data_for(&self, span: Duration) -> bool {
        let first = self.first_data_ms.load(Ordering::Relaxed);
        let now = u64::try_from(self.created.elapsed().as_millis()).unwrap_or(u64::MAX);
        first != 0 && Duration::from_millis(now.saturating_sub(first)) >= span
    }

    fn data_within(&self, window: Duration) -> bool {
        let last = self.last_data_ms.load(Ordering::Relaxed);
        if last == 0 {
            return false;
        }
        let now = u64::try_from(self.created.elapsed().as_millis()).unwrap_or(u64::MAX);
        Duration::from_millis(now.saturating_sub(last)) <= window
    }

    fn set_report(&self, report: TunerReport) {
        let mut state = self.state();
        state.report = Some((report, Instant::now()));
        state.reports_seen = true;
    }

    /// The frontend status: from the last status report of the server while it is current;
    /// without any report ever (a server that sends no RTCP APP packets) data on the stream
    /// stands for lock.
    #[must_use]
    pub fn fe_status(&self) -> FeStatus {
        let state = self.state();
        match &state.report {
            Some((report, at)) if at.elapsed() <= REPORT_MAX_AGE => report.status(),
            Some(_) => FeStatus::default(),
            None if !state.reports_seen
                && self.data_within(DATA_LOCK_WINDOW)
                && self.data_for(NO_REPORT_GRACE) =>
            {
                FeStatus::locked()
            }
            None => FeStatus::default(),
        }
    }

    /// The signal reading of the last current report.
    #[must_use]
    pub fn reading(&self) -> SignalReading {
        match &self.state().report {
            Some((report, at)) if at.elapsed() <= REPORT_MAX_AGE => report.reading(),
            _ => SignalReading::default(),
        }
    }
}

/// A reply channel to the blocking side.
pub type Reply<T> = std::sync::mpsc::Sender<io::Result<T>>;

/// What the tuner asks of the task.
#[derive(Debug)]
pub enum Cmd {
    /// Tune to `query`: `SETUP` on a new session, `PLAY` with the query on a running one.
    Tune {
        /// The rendered tuning query.
        query: String,
        /// Where to report.
        reply: Reply<()>,
    },
    /// Make the server send exactly the PIDs of `plan`.
    Filters {
        /// The wanted PIDs.
        plan: FilterPlan,
        /// Where to report.
        reply: Reply<FilterOutcome>,
    },
}

/// The DVR of a SAT>IP tuner: the RTP payload as a byte stream.
pub struct RtpSource {
    rx: mpsc::Receiver<Bytes>,
    link: Arc<Link>,
    rest: Bytes,
}

impl RtpSource {
    pub(super) fn new(rx: mpsc::Receiver<Bytes>, link: Arc<Link>) -> Self {
        Self {
            rx,
            link,
            rest: Bytes::new(),
        }
    }
}

#[async_trait]
impl TsSource for RtpSource {
    async fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        // Whole TS packets only.
        let limit = if buf.len() >= TS {
            buf.len() / TS * TS
        } else {
            buf.len()
        };
        let mut filled = 0;
        loop {
            if self.rest.is_empty() {
                let next = if filled == 0 {
                    // The session task keeps the sending side alive, so a dead session
                    // is found by looking, not by the channel closing.
                    loop {
                        match tokio::time::timeout(DEAD_POLL, self.rx.recv()).await {
                            Ok(Some(b)) => break b,
                            Ok(None) | Err(_) if self.link.dead().is_some() => {
                                return Err(io::Error::new(
                                    io::ErrorKind::ConnectionAborted,
                                    self.link.dead().unwrap_or_default(),
                                ));
                            }
                            Ok(None) => {
                                return Err(io::Error::new(
                                    io::ErrorKind::ConnectionAborted,
                                    "the SAT>IP stream ended",
                                ));
                            }
                            Err(_) => {}
                        }
                    }
                } else {
                    match self.rx.try_recv() {
                        Ok(b) => b,
                        Err(_) => break,
                    }
                };
                self.rest = next;
            }
            let n = self.rest.len().min(limit - filled);
            if n == 0 {
                break;
            }
            buf[filled..filled + n].copy_from_slice(&self.rest[..n]);
            self.rest.advance(n);
            filled += n;
            if filled == limit {
                break;
            }
        }
        Ok(filled)
    }
}

/// Whether a datagram from `from` is accepted for a server at `server`: only the address of
/// the server counts (its source port is not fixed by the specification).
#[must_use]
pub fn accepts(server: IpAddr, from: SocketAddr) -> bool {
    from.ip() == server || from.ip().to_canonical() == server.to_canonical()
}

/// Feeds RTP datagrams into the DVR channel and counts what goes wrong.
struct RtpIngest {
    link: Arc<Link>,
    tx: mpsc::Sender<Bytes>,
    state: Option<(u32, u16)>,
}

impl RtpIngest {
    fn new(link: Arc<Link>, tx: mpsc::Sender<Bytes>) -> Self {
        Self {
            link,
            tx,
            state: None,
        }
    }

    fn packet(&mut self, datagram: &[u8]) {
        let stats = &self.link.stats;
        let Ok(header) = parse_rtp(datagram) else {
            stats.malformed.fetch_add(1, Ordering::Relaxed);
            return;
        };
        let payload = &datagram[header.payload];
        if payload.is_empty() || !payload.len().is_multiple_of(TS) || payload[0] != 0x47 {
            stats.malformed.fetch_add(1, Ordering::Relaxed);
            return;
        }
        match self.state {
            Some((ssrc, expected)) if ssrc == header.ssrc => {
                let gap = header.seq.wrapping_sub(expected);
                if gap >= 0x8000 {
                    // Late or duplicate: dropping it keeps the continuity counters sane.
                    return;
                }
                if gap != 0 {
                    stats.lost.fetch_add(u64::from(gap), Ordering::Relaxed);
                }
            }
            // A new stream: no loss to count.
            _ => {}
        }
        self.state = Some((header.ssrc, header.seq.wrapping_add(1)));
        self.link.saw_data();
        if self.tx.try_send(Bytes::copy_from_slice(payload)).is_ok() {
            stats.packets.fetch_add(1, Ordering::Relaxed);
        } else {
            stats.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Applies the reports of an RTCP datagram.
fn apply_rtcp(link: &Link, datagram: &[u8]) {
    for report in parse_rtcp(datagram) {
        if let Some(tuner) = report.tuner {
            link.set_report(tuner);
        }
    }
}

/// An RTP and RTCP socket pair on consecutive ports, the RTP port even.
struct UdpPair {
    rtp: UdpSocket,
    rtcp: UdpSocket,
    port: u16,
}

fn bind(addr: SocketAddr) -> io::Result<UdpSocket> {
    use socket2::{Domain, Socket, Type};
    let socket = Socket::new(Domain::for_address(addr), Type::DGRAM, None)?;
    // A burst of RTP must not be lost while the task is busy: ask for a larger buffer (the
    // system may grant less).
    let _ = socket.set_recv_buffer_size(UDP_RCVBUF);
    socket.bind(&addr.into())?;
    socket.set_nonblocking(true)?;
    UdpSocket::from_std(socket.into())
}

fn udp_pair(local: IpAddr) -> io::Result<UdpPair> {
    let mut last = None;
    for _ in 0..PORT_TRIES {
        let rtp = bind(SocketAddr::new(local, 0))?;
        let port = rtp.local_addr()?.port();
        if !port.is_multiple_of(2) || port == u16::MAX {
            continue;
        }
        match bind(SocketAddr::new(local, port + 1)) {
            Ok(rtcp) => return Ok(UdpPair { rtp, rtcp, port }),
            Err(err) => last = Some(err),
        }
    }
    Err(last.unwrap_or_else(|| io::Error::new(io::ErrorKind::AddrInUse, "no free UDP port pair")))
}

fn spawn_rtp(sock: UdpSocket, server: IpAddr, mut ingest: RtpIngest) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut buf = vec![0u8; 4096];
        loop {
            match sock.recv_from(&mut buf).await {
                Ok((n, from)) if accepts(server, from) => ingest.packet(&buf[..n]),
                Ok(_) => {
                    ingest.link.stats.foreign.fetch_add(1, Ordering::Relaxed);
                }
                // A receive error (ICMP port unreachable and the like) is not the end.
                Err(_) => tokio::time::sleep(Duration::from_millis(10)).await,
            }
        }
    })
}

fn spawn_rtcp(sock: UdpSocket, server: IpAddr, link: Arc<Link>) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut buf = vec![0u8; 2048];
        loop {
            match sock.recv_from(&mut buf).await {
                Ok((n, from)) if accepts(server, from) => apply_rtcp(&link, &buf[..n]),
                Ok(_) => {
                    link.stats.foreign.fetch_add(1, Ordering::Relaxed);
                }
                Err(_) => tokio::time::sleep(Duration::from_millis(10)).await,
            }
        }
    })
}

/// A session the server accepted.
struct Established {
    id: String,
    timeout_s: u32,
    /// `rtsp://host:port/stream=<id>`.
    control: String,
    /// The channels of the RTP and RTCP data of a TCP session.
    interleaved: Option<(u8, u8)>,
    /// What the server was last told to send; `None` before the first `PLAY`.
    applied: Option<FilterPlan>,
}

/// The task: owns the connection.
pub struct Session {
    settings: Settings,
    link: Arc<Link>,
    stream: TcpStream,
    reader: Reader,
    auth: Auth,
    cseq: u32,
    /// `rtsp://host:port`.
    base: String,
    server_ip: IpAddr,
    local_ip: IpAddr,
    ingest: RtpIngest,
    est: Option<Established>,
    udp: Vec<JoinHandle<()>>,
    wanted: FilterPlan,
    dead: Option<String>,
    keepalive_at: Instant,
}

fn refused(what: &str, resp: &Response) -> io::Error {
    let reason = if resp.reason.is_empty() {
        String::new()
    } else {
        format!(" {}", resp.reason)
    };
    io::Error::other(format!(
        "the SAT>IP server refused the {what}: {}{reason}",
        resp.status
    ))
}

fn timed_out(what: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::TimedOut,
        format!("the SAT>IP server did not answer in time ({what})"),
    )
}

impl Session {
    /// Connects to the server and checks that it speaks RTSP (`OPTIONS *`).
    ///
    /// # Errors
    ///
    /// Connection, timeout and protocol errors, with a readable message.
    pub async fn connect(
        settings: Settings,
        link: Arc<Link>,
        data_tx: mpsc::Sender<Bytes>,
    ) -> io::Result<Self> {
        let stream = timeout(
            settings.timeout,
            TcpStream::connect((settings.host.as_str(), settings.port)),
        )
        .await
        .map_err(|_| timed_out("connect"))?
        .map_err(|e| {
            io::Error::new(
                e.kind(),
                format!(
                    "cannot connect to the SAT>IP server {}:{}: {e}",
                    settings.host, settings.port
                ),
            )
        })?;
        stream.set_nodelay(true)?;
        let server_ip = stream.peer_addr()?.ip();
        let local_ip = stream.local_addr()?.ip();
        let hostport = if settings.host.contains(':') {
            format!("[{}]:{}", settings.host, settings.port)
        } else {
            format!("{}:{}", settings.host, settings.port)
        };
        let auth = Auth::new(settings.credentials.clone());
        let mut session = Self {
            base: format!("rtsp://{hostport}"),
            settings,
            ingest: RtpIngest::new(Arc::clone(&link), data_tx),
            link,
            stream,
            reader: Reader::default(),
            auth,
            cseq: 0,
            server_ip,
            local_ip,
            est: None,
            udp: Vec::new(),
            wanted: FilterPlan::none(),
            dead: None,
            keepalive_at: Instant::now() + Duration::from_secs(3600),
        };
        let resp = session.request("OPTIONS", "*", &[]).await?;
        if !(200..300).contains(&resp.status) {
            return Err(refused("OPTIONS request", &resp));
        }
        Ok(session)
    }

    /// Runs until the tuner drops its command channel; then closes the session.
    pub async fn run(mut self, mut cmds: mpsc::UnboundedReceiver<Cmd>) {
        loop {
            let keepalive = self.est.is_some() && self.dead.is_none();
            let wake = self.keepalive_at;
            tokio::select! {
                cmd = cmds.recv() => match cmd {
                    Some(cmd) => self.command(cmd).await,
                    None => break,
                },
                read = self.read_more(), if self.dead.is_none() => {
                    match read {
                        Ok(0) => self.die("the SAT>IP server closed the RTSP connection".to_owned()),
                        Ok(_) => {
                            if let Err(err) = self.process().await {
                                self.die(format!("RTSP connection lost: {err}"));
                            }
                        }
                        Err(err) => self.die(format!("RTSP connection lost: {err}")),
                    }
                }
                () = sleep_until_instant(wake), if keepalive => {
                    if let Err(err) = self.keepalive().await {
                        self.die(format!("session lost: {err}"));
                    }
                }
            }
        }
        self.teardown().await;
    }

    async fn read_more(&mut self) -> io::Result<usize> {
        self.stream.read_buf(self.reader.buffer(16 * 1024)).await
    }

    /// Handles what the reader holds: frames, requests of the server, stray responses.
    async fn process(&mut self) -> io::Result<()> {
        loop {
            match self.reader.next_item() {
                Ok(Some(Item::Frame(channel, data))) => self.frame(channel, &data),
                Ok(Some(Item::Request(req))) => {
                    self.stream.write_all(&reply_to(&req)).await?;
                }
                Ok(Some(Item::Response(_))) => {}
                Ok(None) => return Ok(()),
                Err(err) => {
                    return Err(io::Error::new(io::ErrorKind::InvalidData, err.to_string()));
                }
            }
        }
    }

    fn frame(&mut self, channel: u8, data: &[u8]) {
        let Some((rtp, rtcp)) = self.est.as_ref().and_then(|e| e.interleaved) else {
            return;
        };
        if channel == rtp {
            self.ingest.packet(data);
        } else if channel == rtcp {
            apply_rtcp(&self.link, data);
        }
    }

    fn die(&mut self, reason: String) {
        if self.dead.is_some() {
            return;
        }
        tracing::warn!(server = %self.settings.label, "SAT>IP session ended: {reason}");
        self.link.mark_dead(&reason);
        for task in self.udp.drain(..) {
            task.abort();
        }
        self.est = None;
        self.dead = Some(reason);
    }

    fn dead_error(&self) -> Option<io::Error> {
        self.dead
            .as_ref()
            .map(|reason| io::Error::new(io::ErrorKind::ConnectionAborted, reason.clone()))
    }

    async fn command(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Tune { query, reply } => {
                let result = match self.dead_error() {
                    Some(err) => Err(err),
                    None => self.tune(&query).await,
                };
                self.settle(&result);
                let _ = reply.send(result);
                self.drain().await;
            }
            Cmd::Filters { plan, reply } => {
                let result = match self.dead_error() {
                    Some(err) => Err(err),
                    None => self.filters(plan).await,
                };
                self.settle(&result);
                let _ = reply.send(result);
                self.drain().await;
            }
        }
    }

    /// Handles what a request left in the reader (data frames behind the response).
    async fn drain(&mut self) {
        if self.dead.is_none()
            && let Err(err) = self.process().await
        {
            self.die(format!("RTSP connection lost: {err}"));
        }
    }

    /// A failed command that means the connection or the session is gone ends the session;
    /// a refusal by the server does not.
    fn settle<T>(&mut self, result: &io::Result<T>) {
        if let Err(err) = result
            && !matches!(
                err.kind(),
                io::ErrorKind::Other | io::ErrorKind::PermissionDenied
            )
        {
            self.die(err.to_string());
        }
    }

    // -- requests -----------------------------------------------------------------------

    async fn request(
        &mut self,
        method: &str,
        uri: &str,
        headers: &[(&str, &str)],
    ) -> io::Result<Response> {
        for attempt in 0..2 {
            self.cseq += 1;
            let cseq = self.cseq;
            let mut req = Request::new(method, uri, cseq).header("User-Agent", USER_AGENT);
            if let Some(est) = &self.est {
                req = req.header("Session", &est.id);
            }
            for (name, value) in headers {
                req = req.header(name, value);
            }
            if let Some(value) = self.auth.header(method, uri) {
                req = req.header("Authorization", &value);
            }
            timeout(self.settings.timeout, self.stream.write_all(&req.finish()))
                .await
                .map_err(|_| timed_out(method))??;
            let resp = self.read_response(cseq, method).await?;
            if resp.status == 401 {
                if attempt == 0
                    && self.auth.challenge(resp.headers("WWW-Authenticate")) == Retry::Yes
                {
                    continue;
                }
                let message = if self.auth.has_credentials() {
                    "the SAT>IP server refused the credentials"
                } else {
                    "the SAT>IP server asks for credentials (set satip.username and satip.password)"
                };
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, message));
            }
            return Ok(resp);
        }
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "the SAT>IP server refused the credentials",
        ))
    }

    async fn read_response(&mut self, cseq: u32, what: &str) -> io::Result<Response> {
        let deadline = Instant::now() + self.settings.timeout;
        loop {
            loop {
                match self.reader.next_item() {
                    Ok(Some(Item::Response(resp))) if resp.cseq().is_none_or(|c| c == cseq) => {
                        return Ok(resp);
                    }
                    Ok(Some(Item::Response(_))) => {}
                    Ok(Some(Item::Request(req))) => {
                        self.stream.write_all(&reply_to(&req)).await?;
                    }
                    Ok(Some(Item::Frame(channel, data))) => self.frame(channel, &data),
                    Ok(None) => break,
                    Err(err) => {
                        return Err(io::Error::new(io::ErrorKind::InvalidData, err.to_string()));
                    }
                }
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(timed_out(what));
            }
            let n = timeout(left, self.read_more())
                .await
                .map_err(|_| timed_out(what))??;
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::ConnectionAborted,
                    "the SAT>IP server closed the RTSP connection",
                ));
            }
        }
    }

    // -- the session --------------------------------------------------------------------

    async fn tune(&mut self, query: &str) -> io::Result<()> {
        // A new session starts with `SETUP`; its stream starts with the first `PLAY`. A
        // running session is retuned by a `PLAY` that carries the new tuning.
        let (params, what) = if self.est.is_none() {
            self.setup(query).await?;
            (pids_param(&self.wanted), "PLAY request")
        } else {
            (format!("{query}&{}", pids_param(&self.wanted)), "tune")
        };
        self.play(&params, what).await?;
        if let Some(est) = &mut self.est {
            est.applied = Some(self.wanted.clone());
        }
        Ok(())
    }

    async fn setup(&mut self, query: &str) -> io::Result<()> {
        let (transport, pair) = match self.settings.transport {
            SatipTransport::Udp => {
                let pair = udp_pair(self.local_ip)?;
                (
                    format!(
                        "RTP/AVP;unicast;client_port={}-{}",
                        pair.port,
                        pair.port + 1
                    ),
                    Some(pair),
                )
            }
            SatipTransport::Tcp => ("RTP/AVP/TCP;interleaved=0-1".to_owned(), None),
        };
        let uri = format!("{}/?{query}", self.base);
        let resp = self
            .request("SETUP", &uri, &[("Transport", &transport)])
            .await?;
        if !(200..300).contains(&resp.status) {
            return Err(refused("tune", &resp));
        }
        let (id, timeout_s) = resp
            .header("Session")
            .and_then(parse_session)
            .ok_or_else(|| io::Error::other("the SAT>IP server sent no session"))?;
        let stream_id = resp
            .stream_id()
            .ok_or_else(|| io::Error::other("the SAT>IP server sent no com.ses.streamID"))?;
        let granted = resp
            .header("Transport")
            .map(parse_transport)
            .unwrap_or_default();
        let interleaved = match self.settings.transport {
            SatipTransport::Tcp => Some(granted.interleaved.unwrap_or((0, 1))),
            SatipTransport::Udp => None,
        };
        if let Some(pair) = pair {
            self.udp.push(spawn_rtp(
                pair.rtp,
                self.server_ip,
                RtpIngest::new(Arc::clone(&self.link), self.ingest.tx.clone()),
            ));
            self.udp.push(spawn_rtcp(
                pair.rtcp,
                self.server_ip,
                Arc::clone(&self.link),
            ));
        }
        self.est = Some(Established {
            control: format!("{}/stream={stream_id}", self.base),
            id,
            timeout_s,
            interleaved,
            applied: None,
        });
        self.keepalive_at = Instant::now() + keepalive_interval(timeout_s);
        Ok(())
    }

    /// `PLAY` on the control URL with `params` as query.
    async fn play(&mut self, params: &str, what: &str) -> io::Result<()> {
        let Some(est) = &self.est else {
            return Err(io::Error::other("no SAT>IP session"));
        };
        let uri = format!("{}?{params}", est.control);
        let timeout_s = est.timeout_s;
        let resp = self.request("PLAY", &uri, &[]).await?;
        if resp.status == 454 {
            return Err(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                "the SAT>IP server dropped the session (454 Session Not Found)",
            ));
        }
        if !(200..300).contains(&resp.status) {
            return Err(refused(what, &resp));
        }
        self.keepalive_at = Instant::now() + keepalive_interval(timeout_s);
        Ok(())
    }

    async fn filters(&mut self, plan: FilterPlan) -> io::Result<FilterOutcome> {
        self.wanted = plan.clone();
        let Some(est) = &self.est else {
            // Before the tune: the first PLAY carries the plan.
            return Ok(FilterOutcome::default());
        };
        let Some(applied) = est.applied.clone() else {
            return Ok(FilterOutcome::default());
        };
        let Some(params) = pids_change(&applied, &plan) else {
            return Ok(FilterOutcome::default());
        };
        match self.play(&params, "PID filter").await {
            Ok(()) => {
                if let Some(est) = &mut self.est {
                    est.applied = Some(plan);
                }
                Ok(FilterOutcome::default())
            }
            // The server says no to a PID list (too many PIDs): report them as rejected so
            // that the adapter takes the whole TS. A refused `pids=all` is an error.
            Err(err) if err.kind() == io::ErrorKind::Other => match plan {
                FilterPlan::Pids(set) if !set.is_empty() => Ok(FilterOutcome {
                    rejected: set.into_iter().collect(),
                }),
                _ => Err(err),
            },
            Err(err) => Err(err),
        }
    }

    async fn keepalive(&mut self) -> io::Result<()> {
        let Some(est) = &self.est else {
            return Ok(());
        };
        let (uri, timeout_s) = (est.control.clone(), est.timeout_s);
        let resp = self.request("OPTIONS", &uri, &[]).await?;
        if !(200..300).contains(&resp.status) {
            return Err(refused("keepalive", &resp));
        }
        self.keepalive_at = Instant::now() + keepalive_interval(timeout_s);
        Ok(())
    }

    async fn teardown(&mut self) {
        for task in self.udp.drain(..) {
            task.abort();
        }
        let Some(est) = self.est.take() else {
            return;
        };
        if self.dead.is_some() {
            return;
        }
        let uri = est.control.clone();
        self.est = Some(est);
        let previous = self.settings.timeout;
        self.settings.timeout = TEARDOWN_TIMEOUT.min(previous);
        let _ = self.request("TEARDOWN", &uri, &[]).await;
        self.settings.timeout = previous;
        self.est = None;
    }
}

async fn sleep_until_instant(at: Instant) {
    sleep_until(tokio::time::Instant::from_std(at)).await;
}

/// The `pids=` parameter of a full PID plan.
fn pids_param(plan: &FilterPlan) -> String {
    format!("pids={}", pids_value(plan))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_server_address_is_accepted() {
        let server: IpAddr = "192.0.2.10".parse().unwrap();
        assert!(accepts(server, "192.0.2.10:5004".parse().unwrap()));
        assert!(accepts(server, "192.0.2.10:1".parse().unwrap()));
        assert!(!accepts(server, "192.0.2.11:5004".parse().unwrap()));
        assert!(!accepts(server, "[2001:db8::1]:5004".parse().unwrap()));
        // An IPv4 server seen through an IPv6 socket.
        assert!(accepts(server, "[::ffff:192.0.2.10]:5004".parse().unwrap()));
    }

    #[tokio::test]
    async fn the_ingest_checks_ts_and_counts_loss() {
        let link = Link::new();
        let (tx, mut rx) = mpsc::channel(8);
        let mut ingest = RtpIngest::new(Arc::clone(&link), tx);
        let ts = [0x47u8; TS * 2];
        ingest.packet(&super::super::rtcp::build_rtp(10, 0, 1, &ts));
        // Packets 11 and 12 are lost.
        ingest.packet(&super::super::rtcp::build_rtp(13, 0, 1, &ts));
        // A duplicate of an older packet is dropped.
        ingest.packet(&super::super::rtcp::build_rtp(12, 0, 1, &ts));
        // Not whole TS packets, no sync byte, not RTP.
        ingest.packet(&super::super::rtcp::build_rtp(14, 0, 1, &ts[..100]));
        ingest.packet(&super::super::rtcp::build_rtp(14, 0, 1, &[0u8; TS]));
        ingest.packet(b"garbage");
        let stats = &link.stats;
        assert_eq!(stats.packets.load(Ordering::Relaxed), 2);
        assert_eq!(stats.lost.load(Ordering::Relaxed), 2);
        assert_eq!(stats.malformed.load(Ordering::Relaxed), 3);
        assert_eq!(rx.recv().await.unwrap().len(), TS * 2);
        assert_eq!(rx.recv().await.unwrap().len(), TS * 2);
        // A new SSRC restarts the count without counting loss.
        ingest.packet(&super::super::rtcp::build_rtp(900, 0, 2, &ts));
        assert_eq!(stats.lost.load(Ordering::Relaxed), 2);
    }

    #[tokio::test]
    async fn a_full_queue_drops_instead_of_blocking() {
        let link = Link::new();
        let (tx, _rx) = mpsc::channel(1);
        let mut ingest = RtpIngest::new(Arc::clone(&link), tx);
        for seq in 0..5 {
            ingest.packet(&super::super::rtcp::build_rtp(seq, 0, 1, &[0x47; TS]));
        }
        assert_eq!(link.stats.packets.load(Ordering::Relaxed), 1);
        assert_eq!(link.stats.dropped.load(Ordering::Relaxed), 4);
    }

    #[tokio::test]
    async fn the_source_reads_whole_packets_across_chunks() {
        let link = Link::new();
        let (tx, rx) = mpsc::channel(8);
        let mut source = RtpSource::new(rx, Arc::clone(&link));
        tx.send(Bytes::from(vec![1u8; TS * 7])).await.unwrap();
        tx.send(Bytes::from(vec![2u8; TS * 7])).await.unwrap();
        let mut buf = vec![0u8; TS * 10 + 5];
        let n = source.read(&mut buf).await.unwrap();
        assert_eq!(n, TS * 10);
        assert_eq!(buf[0], 1);
        assert_eq!(buf[TS * 7], 2);
        // The rest of the second chunk is kept for the next read.
        let n = source.read(&mut buf).await.unwrap();
        assert_eq!(n, TS * 4);
        assert_eq!(buf[0], 2);
        link.mark_dead("gone");
        drop(tx);
        let err = source.read(&mut buf).await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::ConnectionAborted);
        assert_eq!(err.to_string(), "gone");
    }

    #[test]
    fn the_link_reads_lock_from_reports_and_falls_back_to_data() {
        let link = Link::new();
        assert_eq!(link.fe_status(), FeStatus::default());
        // Data without a report counts as lock only after a grace period.
        link.saw_data();
        assert_eq!(link.fe_status(), FeStatus::default());
        link.first_data_ms.store(1, Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(5));
        link.last_data_ms.store(
            u64::try_from(link.created.elapsed().as_millis()).unwrap(),
            Ordering::Relaxed,
        );
        // (the grace period is two seconds from the first data; see the session tests)
        // From the first report on, the report decides.
        link.set_report(TunerReport {
            frontend: 1,
            level: 10,
            lock: false,
            quality: 0,
            frequency_mhz: None,
        });
        assert!(!link.fe_status().lock);
        assert!(link.fe_status().signal);
        link.set_report(TunerReport {
            frontend: 1,
            level: 200,
            lock: true,
            quality: 15,
            frequency_mhz: None,
        });
        assert!(link.fe_status().lock);
        assert_eq!(link.reading().signal_pct, Some(78.0));
    }
}
