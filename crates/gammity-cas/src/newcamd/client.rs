//! [`CamClient`]: one newcamd connection as a tokio task, with reconnect and backoff.
//!
//! The task connects, runs the handshake of a [`NewcamdSession`] (bounded by the connect
//! timeout), and then serves ECM jobs one at a time: a job waits in a small queue, where a
//! newer job with the same tag (the same key slot) replaces the older one; the job in flight
//! times out after the ECM timeout without ending the connection. Keepalives go out when the
//! connection is idle; a connection that stays silent for three keepalive intervals is closed.
//! After a failure the task waits (`reconnect_delay`, doubling up to 60 s, reset by a good
//! login) and connects again. Every job gets exactly one [`EcmReply`].
//!
//! A safety cap protects the card: at most `max_ecm_per_s` requests go out in any second
//! (across reconnects). A job beyond the cap waits in the queue (where a newer job with the
//! same tag still replaces it) and is counted as capped. Urgent jobs (the new ECM of a key slot
//! whose channel delivers) leave the queue before the others (probes, retries); within each
//! kind the oldest goes first. A job that finds the queue full is answered
//! [`EcmOutcome::Busy`] at once (an urgent one first displaces the newest non-urgent job);
//! queued jobs are never pushed out by newer ones of other tags.
//!
//! When the task stops (the handle is dropped), every job it holds or that is still in its
//! command queue is answered [`EcmOutcome::Down`].
//!
//! Control words, ECM and EMM content and the password never appear in logs.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Serialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, watch};
use tokio::time::{Instant, sleep, sleep_until, timeout};
use tokio_util::sync::CancellationToken;

use super::frame::Route;
use super::session::{CardData, Event, NewcamdSession, Phase, SessionConfig, SessionError};

/// Longest wait between two connection attempts.
pub const MAX_BACKOFF: Duration = Duration::from_secs(60);
/// Jobs waiting per connection (beyond the one in flight).
pub const QUEUE_LEN: usize = 32;
/// Response times kept for the percentile.
const SAMPLES: usize = 128;

/// Settings of one connection.
#[derive(Debug, Clone)]
pub struct ClientConfig {
    /// Softcam id (for logs and status).
    pub id: String,
    /// Server host.
    pub host: String,
    /// Server port.
    pub port: u16,
    /// Login.
    pub session: SessionConfig,
    /// Connect and login timeout.
    pub connect_timeout: Duration,
    /// Timeout of one ECM request.
    pub ecm_timeout: Duration,
    /// First wait before reconnecting.
    pub reconnect_delay: Duration,
    /// Keepalive interval of an idle connection.
    pub keepalive: Duration,
    /// Most ECM requests sent in any second. The config allows 1..1000; 0 turns the cap off
    /// (only tests of the client itself use that).
    pub max_ecm_per_s: u32,
}

/// Connection state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CamState {
    /// Connecting or logging in.
    Connecting,
    /// Logged in; ECMs are served.
    Connected,
    /// The server refused the login (user, password or DES key).
    LoginFailed,
    /// Not connected (failed, lost, or stopped); a new attempt follows.
    Down,
}

/// State of a connection at one moment.
#[derive(Debug, Clone)]
pub struct CamStatus {
    /// State.
    pub state: CamState,
    /// Card data while connected.
    pub card: Option<Arc<CardData>>,
    /// Since when it is connected.
    pub connected_since: Option<Instant>,
    /// The last error, for people (never contains secrets).
    pub last_error: Option<String>,
}

impl CamStatus {
    fn new() -> Self {
        Self {
            state: CamState::Connecting,
            card: None,
            connected_since: None,
            last_error: None,
        }
    }

    /// How long it has been connected.
    pub fn connected_for(&self, now: Instant) -> Option<Duration> {
        (self.state == CamState::Connected)
            .then_some(self.connected_since)
            .flatten()
            .map(|t| now.saturating_duration_since(t))
    }
}

/// Counters of one connection (across reconnects).
#[derive(Debug, Default)]
pub struct CamStats {
    connects: AtomicU64,
    ecm_requests: AtomicU64,
    ecm_ok: AtomicU64,
    ecm_empty: AtomicU64,
    ecm_timeouts: AtomicU64,
    ecm_capped: AtomicU64,
    emm_sent: AtomicU64,
    times: Mutex<Times>,
}

#[derive(Debug, Default)]
struct Times {
    last_ms: Option<u32>,
    sum_ms: u64,
    count: u64,
    ring: VecDeque<u32>,
}

/// A copy of [`CamStats`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub struct CamStatsSnapshot {
    /// Successful logins.
    pub connects: u64,
    /// ECM requests sent.
    pub ecm_requests: u64,
    /// Answers with control words.
    pub ecm_ok: u64,
    /// Empty answers (the server cannot decode the ECM).
    pub ecm_empty: u64,
    /// Requests without an answer in time.
    pub ecm_timeouts: u64,
    /// Requests that had to wait for the cap (`max_ecm_per_s`).
    pub ecm_capped: u64,
    /// EMMs sent.
    pub emm_sent: u64,
    /// Response time of the last answer, in ms.
    pub last_ms: Option<u32>,
    /// Mean response time, in ms.
    pub avg_ms: Option<u32>,
    /// 95th percentile of the last 128 response times, in ms.
    pub p95_ms: Option<u32>,
}

fn inc(c: &AtomicU64) {
    c.fetch_add(1, Ordering::Relaxed);
}

impl CamStats {
    fn answer(&self, elapsed: Duration, ok: bool) {
        inc(if ok { &self.ecm_ok } else { &self.ecm_empty });
        let ms = u32::try_from(elapsed.as_millis()).unwrap_or(u32::MAX);
        let mut t = self
            .times
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        t.last_ms = Some(ms);
        t.sum_ms += u64::from(ms);
        t.count += 1;
        if t.ring.len() == SAMPLES {
            t.ring.pop_front();
        }
        t.ring.push_back(ms);
    }

    /// A copy of the counters.
    pub fn snapshot(&self) -> CamStatsSnapshot {
        let get = |c: &AtomicU64| c.load(Ordering::Relaxed);
        let t = self
            .times
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let p95 = (!t.ring.is_empty()).then(|| {
            let mut v: Vec<u32> = t.ring.iter().copied().collect();
            v.sort_unstable();
            v[(v.len() * 95).div_ceil(100).saturating_sub(1)]
        });
        CamStatsSnapshot {
            connects: get(&self.connects),
            ecm_requests: get(&self.ecm_requests),
            ecm_ok: get(&self.ecm_ok),
            ecm_empty: get(&self.ecm_empty),
            ecm_timeouts: get(&self.ecm_timeouts),
            ecm_capped: get(&self.ecm_capped),
            emm_sent: get(&self.emm_sent),
            last_ms: t.last_ms,
            avg_ms: (t.count > 0).then(|| u32::try_from(t.sum_ms / t.count).unwrap_or(u32::MAX)),
            p95_ms: p95,
        }
    }
}

/// One ECM request.
#[derive(Clone)]
pub struct EcmJob {
    /// Id of the job (echoed in the reply).
    pub id: u64,
    /// A queued job with the same tag is replaced by a newer one.
    pub tag: u64,
    /// Leaves the queue before non-urgent jobs (see the [module docs](self)).
    pub urgent: bool,
    /// Service, CAID and provider.
    pub route: Route,
    /// The ECM section.
    pub section: Vec<u8>,
}

impl std::fmt::Debug for EcmJob {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EcmJob")
            .field("id", &self.id)
            .field("tag", &self.tag)
            .finish_non_exhaustive()
    }
}

/// How an ECM job ended.
#[derive(Clone, PartialEq, Eq)]
pub enum EcmOutcome {
    /// Control words: even, then odd.
    Cw([u8; 16]),
    /// The server cannot decode the ECM.
    Empty,
    /// No answer within the ECM timeout.
    Timeout,
    /// Not connected, or the connection was lost before the answer.
    Down,
    /// A newer job with the same tag replaced it in the queue.
    Superseded,
    /// Not taken: the queue was full (or an urgent job needed its place). Nothing was sent.
    Busy,
    /// The section cannot be sent (too long, not an ECM).
    Rejected,
}

impl std::fmt::Debug for EcmOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Cw(_) => "Cw(..)",
            Self::Empty => "Empty",
            Self::Timeout => "Timeout",
            Self::Down => "Down",
            Self::Superseded => "Superseded",
            Self::Busy => "Busy",
            Self::Rejected => "Rejected",
        })
    }
}

/// The reply to an [`EcmJob`].
#[derive(Debug, Clone)]
pub struct EcmReply {
    /// Key of the client that served it.
    pub client: u64,
    /// The job id.
    pub id: u64,
    /// The result.
    pub outcome: EcmOutcome,
    /// Time from sending to the answer (zero when it was not sent).
    pub elapsed: Duration,
}

enum Cmd {
    Ecm(EcmJob),
    Emm(Route, Vec<u8>),
    Reconnect,
}

/// Handle of a connection task; dropping it stops the task.
#[derive(Debug)]
pub struct CamClient {
    key: u64,
    tx: mpsc::Sender<Cmd>,
    status: watch::Receiver<CamStatus>,
    stats: Arc<CamStats>,
    cancel: CancellationToken,
}

impl Drop for CamClient {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl CamClient {
    /// Starts the connection task (needs a tokio runtime). Replies go to `replies`, tagged with
    /// `key`.
    pub fn spawn(key: u64, cfg: ClientConfig, replies: mpsc::UnboundedSender<EcmReply>) -> Self {
        let (tx, rx) = mpsc::channel(QUEUE_LEN * 2);
        let (status_tx, status) = watch::channel(CamStatus::new());
        let stats = Arc::new(CamStats::default());
        let cancel = CancellationToken::new();
        let task = Task {
            key,
            cfg,
            rx,
            replies,
            status: status_tx,
            stats: Arc::clone(&stats),
            cancel: cancel.clone(),
            queue: VecDeque::new(),
            sent: VecDeque::new(),
        };
        tokio::spawn(task.run());
        Self {
            key,
            tx,
            status,
            stats,
            cancel,
        }
    }

    /// Key given at spawn.
    pub fn key(&self) -> u64 {
        self.key
    }

    /// Queues an ECM job; `false` when the command queue is full (the job is not taken and
    /// gets no reply).
    pub fn ecm(&self, job: EcmJob) -> bool {
        self.tx.try_send(Cmd::Ecm(job)).is_ok()
    }

    /// Sends an EMM if connected; dropped otherwise or when the queue is full.
    pub fn emm(&self, route: Route, section: Vec<u8>) -> bool {
        self.tx.try_send(Cmd::Emm(route, section)).is_ok()
    }

    /// Drops the connection and connects again right away.
    pub fn reconnect(&self) {
        let _ = self.tx.try_send(Cmd::Reconnect);
    }

    /// The current state.
    pub fn status(&self) -> CamStatus {
        self.status.borrow().clone()
    }

    /// A receiver that sees every state change.
    pub fn watch(&self) -> watch::Receiver<CamStatus> {
        self.status.clone()
    }

    /// Counters.
    pub fn stats(&self) -> &Arc<CamStats> {
        &self.stats
    }
}

/// Why a connection ended.
#[derive(Debug, thiserror::Error)]
enum ConnError {
    #[error("connect timeout")]
    ConnectTimeout,
    #[error("login failed")]
    LoginFailed,
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Session(SessionError),
    #[error("connection closed by the server")]
    Closed,
    #[error("no data from the server for too long")]
    Silent,
    #[error("reconnect requested")]
    Reconnect,
    #[error("stopped")]
    Stopped,
}

impl From<SessionError> for ConnError {
    fn from(e: SessionError) -> Self {
        match e {
            SessionError::LoginFailed => Self::LoginFailed,
            e => Self::Session(e),
        }
    }
}

struct Pending {
    msg_id: u16,
    job: u64,
    sent: Instant,
}

struct Task {
    key: u64,
    cfg: ClientConfig,
    rx: mpsc::Receiver<Cmd>,
    replies: mpsc::UnboundedSender<EcmReply>,
    status: watch::Sender<CamStatus>,
    stats: Arc<CamStats>,
    cancel: CancellationToken,
    /// Jobs waiting, each with whether it was counted as capped.
    queue: VecDeque<(EcmJob, bool)>,
    /// When the requests of the last second went out (for the cap).
    sent: VecDeque<Instant>,
}

impl Task {
    /// When the cap lets the next request out: `None` now, else the time it frees up.
    fn cap_wait(&mut self, now: Instant) -> Option<Instant> {
        let max = usize::try_from(self.cfg.max_ecm_per_s).unwrap_or(usize::MAX);
        if max == 0 {
            return None;
        }
        while self
            .sent
            .front()
            .is_some_and(|t| now.saturating_duration_since(*t) >= Duration::from_secs(1))
        {
            self.sent.pop_front();
        }
        (self.sent.len() >= max)
            .then(|| self.sent.front().map(|t| *t + Duration::from_secs(1)))
            .flatten()
    }

    fn reply(&self, id: u64, outcome: EcmOutcome, elapsed: Duration) {
        let _ = self.replies.send(EcmReply {
            client: self.key,
            id,
            outcome,
            elapsed,
        });
    }

    fn set_state(&self, state: CamState, card: Option<Arc<CardData>>, error: Option<String>) {
        self.status.send_modify(|s| {
            s.state = state;
            s.connected_since = (state == CamState::Connected).then(Instant::now);
            s.card = card;
            if error.is_some() {
                s.last_error = error;
            }
        });
    }

    fn enqueue(&mut self, job: EcmJob) {
        if let Some(old) = self.queue.iter_mut().find(|(j, _)| j.tag == job.tag) {
            let (old, _) = std::mem::replace(old, (job, false));
            self.reply(old.id, EcmOutcome::Superseded, Duration::ZERO);
            return;
        }
        if self.queue.len() >= QUEUE_LEN {
            let newest_plain = job
                .urgent
                .then(|| self.queue.iter().rposition(|(j, _)| !j.urgent))
                .flatten();
            match newest_plain.and_then(|i| self.queue.remove(i)) {
                Some((old, _)) => self.reply(old.id, EcmOutcome::Busy, Duration::ZERO),
                None => {
                    self.reply(job.id, EcmOutcome::Busy, Duration::ZERO);
                    return;
                }
            }
        }
        self.queue.push_back((job, false));
    }

    /// The next job to send: the oldest urgent one, else the oldest.
    fn next_index(&self) -> Option<usize> {
        self.queue
            .iter()
            .position(|(j, _)| j.urgent)
            .or((!self.queue.is_empty()).then_some(0))
    }

    /// Answers `Down` to every job still in the command queue (the task stops).
    fn drain_commands(&mut self) {
        self.rx.close();
        while let Ok(cmd) = self.rx.try_recv() {
            if let Cmd::Ecm(job) = cmd {
                self.reply(job.id, EcmOutcome::Down, Duration::ZERO);
            }
        }
    }

    fn fail_queue(&mut self) {
        for (job, _) in std::mem::take(&mut self.queue) {
            self.reply(job.id, EcmOutcome::Down, Duration::ZERO);
        }
    }

    async fn run(mut self) {
        let mut backoff = self.cfg.reconnect_delay.max(Duration::from_millis(100));
        loop {
            self.set_state(CamState::Connecting, None, None);
            let result = match self.connect().await {
                Ok((stream, session)) => {
                    backoff = self.cfg.reconnect_delay.max(Duration::from_millis(100));
                    inc(&self.stats.connects);
                    let card = session.card().cloned().map(Arc::new);
                    tracing::info!(softcam = %self.cfg.id, caid = ?card.as_ref().map(|c| format!("{:04X}", c.caid)), "softcam connected");
                    self.set_state(CamState::Connected, card, None);
                    self.serve(stream, session).await
                }
                Err(e) => Err(e),
            };
            let err = match result {
                Ok(()) | Err(ConnError::Stopped) => break,
                Err(e) => e,
            };
            self.fail_queue();
            let state = if matches!(err, ConnError::LoginFailed) {
                CamState::LoginFailed
            } else {
                CamState::Down
            };
            tracing::warn!(softcam = %self.cfg.id, error = %err, "softcam connection failed");
            self.set_state(state, None, Some(err.to_string()));
            let wait = if matches!(err, ConnError::Reconnect) {
                Duration::ZERO
            } else {
                let w = backoff;
                backoff = (backoff * 2).min(MAX_BACKOFF);
                w
            };
            if !self.wait(wait).await {
                break;
            }
        }
        self.fail_queue();
        self.drain_commands();
        self.set_state(CamState::Down, None, None);
    }

    /// Waits `d` while answering jobs with `Down`; `false` when stopped.
    async fn wait(&mut self, d: Duration) -> bool {
        let until = Instant::now() + d;
        loop {
            tokio::select! {
                () = self.cancel.cancelled() => return false,
                () = sleep_until(until) => return true,
                cmd = self.rx.recv() => match cmd {
                    None => return false,
                    Some(Cmd::Ecm(job)) => self.reply(job.id, EcmOutcome::Down, Duration::ZERO),
                    Some(Cmd::Emm(..)) => {}
                    Some(Cmd::Reconnect) => return true,
                },
            }
        }
    }

    async fn connect(&mut self) -> Result<(TcpStream, NewcamdSession), ConnError> {
        let limit = self.cfg.connect_timeout;
        let cancel = self.cancel.clone();
        let work = async {
            let mut stream = TcpStream::connect((self.cfg.host.as_str(), self.cfg.port)).await?;
            let _ = stream.set_nodelay(true);
            let mut session = NewcamdSession::new(self.cfg.session.clone());
            let mut buf = [0u8; 512];
            while session.phase() != Phase::Ready {
                let n = stream.read(&mut buf).await?;
                if n == 0 {
                    return Err(ConnError::Closed);
                }
                session.receive(&buf[..n])?;
                let out = session.take_output();
                if !out.is_empty() {
                    stream.write_all(&out).await?;
                }
            }
            Ok((stream, session))
        };
        tokio::select! {
            () = cancel.cancelled() => Err(ConnError::Stopped),
            r = timeout(limit, work) => r.unwrap_or(Err(ConnError::ConnectTimeout)),
        }
    }

    async fn serve(
        &mut self,
        mut stream: TcpStream,
        mut session: NewcamdSession,
    ) -> Result<(), ConnError> {
        let mut pending: Option<Pending> = None;
        let mut last_rx = Instant::now();
        let mut last_tx = Instant::now();
        let keepalive = self.cfg.keepalive.max(Duration::from_millis(100));
        let mut buf = [0u8; 1024];
        let result = loop {
            // Send the next job when nothing is in flight and the cap allows it.
            let mut cap_wake = None;
            if pending.is_none() && !self.queue.is_empty() {
                cap_wake = self.cap_wait(Instant::now());
                if cap_wake.is_some()
                    && let Some(i) = self.next_index()
                    && let Some((_, counted)) = self.queue.get_mut(i)
                    && !*counted
                {
                    *counted = true;
                    inc(&self.stats.ecm_capped);
                }
            }
            if pending.is_none()
                && cap_wake.is_none()
                && let Some((job, _)) = self.next_index().and_then(|i| self.queue.remove(i))
            {
                match session.send_ecm(job.route, &job.section) {
                    Ok(msg_id) => {
                        inc(&self.stats.ecm_requests);
                        self.sent.push_back(Instant::now());
                        pending = Some(Pending {
                            msg_id,
                            job: job.id,
                            sent: Instant::now(),
                        });
                    }
                    Err(_) => self.reply(job.id, EcmOutcome::Rejected, Duration::ZERO),
                }
            }
            let out = session.take_output();
            if !out.is_empty() {
                if let Err(e) = stream.write_all(&out).await {
                    break Err(e.into());
                }
                last_tx = Instant::now();
            }
            if pending.is_none() && !self.queue.is_empty() && cap_wake.is_none() {
                continue;
            }
            let ecm_deadline = pending.as_ref().map(|p| p.sent + self.cfg.ecm_timeout);
            let ka_due = last_tx.max(last_rx) + keepalive;
            tokio::select! {
                () = self.cancel.cancelled() => break Err(ConnError::Stopped),
                r = stream.read(&mut buf) => {
                    let n = match r {
                        Ok(0) => break Err(ConnError::Closed),
                        Ok(n) => n,
                        Err(e) => break Err(e.into()),
                    };
                    last_rx = Instant::now();
                    let events = match session.receive(&buf[..n]) {
                        Ok(ev) => ev,
                        Err(e) => break Err(e.into()),
                    };
                    for ev in events {
                        if let Event::Ecm { msg_id, cw } = ev
                            && let Some(p) = pending.take_if(|p| p.msg_id == msg_id)
                        {
                            let elapsed = p.sent.elapsed();
                            self.stats.answer(elapsed, cw.is_some());
                            let outcome = cw.map_or(EcmOutcome::Empty, EcmOutcome::Cw);
                            self.reply(p.job, outcome, elapsed);
                        }
                        // Answers to timed-out requests and keepalives need nothing more.
                    }
                }
                () = sleep_until(ecm_deadline.unwrap_or_else(Instant::now)), if ecm_deadline.is_some() => {
                    if let Some(p) = pending.take() {
                        inc(&self.stats.ecm_timeouts);
                        tracing::debug!(softcam = %self.cfg.id, "ECM request timed out");
                        self.reply(p.job, EcmOutcome::Timeout, p.sent.elapsed());
                    }
                }
                () = sleep_until(cap_wake.unwrap_or_else(Instant::now)), if cap_wake.is_some() => {}
                () = sleep_until(ka_due) => {
                    if last_rx.elapsed() >= keepalive * 3 {
                        break Err(ConnError::Silent);
                    }
                    if let Err(e) = session.send_keepalive() {
                        break Err(e.into());
                    }
                    // Counts as traffic, so the next keepalive waits a whole interval.
                    last_tx = Instant::now();
                }
                cmd = self.rx.recv() => match cmd {
                    None => break Err(ConnError::Stopped),
                    Some(Cmd::Ecm(job)) => self.enqueue(job),
                    Some(Cmd::Emm(route, section)) => {
                        if session.send_emm(route, &section).is_ok() {
                            inc(&self.stats.emm_sent);
                        }
                    }
                    Some(Cmd::Reconnect) => break Err(ConnError::Reconnect),
                },
            }
        };
        if let Some(p) = pending {
            self.reply(p.job, EcmOutcome::Down, Duration::ZERO);
        }
        let _ = stream.shutdown().await;
        // A short pause keeps a refused or flapping server from being hammered.
        if !matches!(result, Err(ConnError::Reconnect | ConnError::Stopped)) {
            sleep(Duration::from_millis(10)).await;
        }
        result
    }
}
