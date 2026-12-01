//! [`EcmgClient`]: the tokio side of one ECMG channel (one per `cas[]` entry).
//!
//! The client keeps one TCP connection with one channel to the ECMG and sets up an ECM stream
//! for every [`EcmgStream`] handed out (one per scrambled service). It reconnects after a
//! failure (with the same streams) and can be given new settings without the streams noticing
//! more than a short outage. The protocol logic is the sans-IO [`EcmgSession`]; this module
//! only moves bytes and messages.
//!
//! Nothing on the packet path waits for it: a stream sends `CW_provision` with a non-blocking
//! [`EcmgStream::provision`] and picks up ECMs and channel changes with
//! [`EcmgStream::try_event`].
//!
//! On a node of a hot-standby pair (task 15.12, AD-56) the client is started with the pair's
//! active gate ([`EcmgClient::start_gated`]): it connects only while the node is active,
//! ends its connection when the node becomes passive and keeps its streams registered, so
//! they get [`StreamEvent::Open`] again as soon as the node is active.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use gammity_core::stats::Counter;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

use super::ecmg::{ChannelState, ChannelStatus, CpCw, EcmgSession, Opaque, SessionEvent};
use super::tlv::{MAX_MESSAGE, Message};

/// Room for ECM responses and channel changes per stream.
const STREAM_EVENTS: usize = 64;
/// Room for commands to the client task.
const COMMANDS: usize = 256;
/// How often the session's keepalive and timeouts run.
const TICK: Duration = Duration::from_millis(250);

/// Settings of one ECMG channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EcmgConfig {
    /// Host name or address.
    pub host: String,
    /// TCP port.
    pub port: u16,
    /// `ECM_channel_id`.
    pub channel_id: u16,
    /// `Super_CAS_id`.
    pub super_cas_id: u32,
    /// Protocol version (2 or 3).
    pub version: u8,
    /// Connect timeout and answer timeout.
    pub timeout: Duration,
    /// Wait before reconnecting.
    pub reconnect_delay: Duration,
    /// `ECM_stream_id` of the first stream.
    pub first_stream_id: u16,
}

/// The connection state of an [`EcmgClient`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EcmgLink {
    /// Connecting or setting up the channel.
    Connecting,
    /// The channel is open.
    Open(ChannelStatus),
    /// The last attempt failed; the client retries.
    Down(String),
    /// Stopped.
    Stopped,
    /// Not connected on purpose: this node is the passive node of a hot-standby pair; it
    /// connects when it becomes active.
    Standby,
}

/// What an [`EcmgStream`] receives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamEvent {
    /// The ECM stream is open with these channel parameters (also after a reconnect, and when
    /// the parameters change).
    Open(ChannelStatus),
    /// The channel or the stream is gone; ECMs stop until the next [`StreamEvent::Open`].
    Down,
    /// An ECM for crypto period `cp`.
    Ecm {
        /// `CP_number`.
        cp: u16,
        /// The ECM datagram.
        datagram: Opaque,
    },
}

/// Upper bounds of the ECM latency buckets, in milliseconds (the last bucket is everything
/// above).
pub const ECM_LATENCY_BUCKETS_MS: [u64; 10] = [5, 10, 25, 50, 100, 250, 500, 1000, 2500, 5000];

/// Time from a `CW_provision` to its `ECM_response`.
#[derive(Debug, Default)]
pub struct EcmLatency {
    /// The last one, microseconds.
    pub last_us: Counter,
    /// Sum of all, microseconds.
    pub sum_us: Counter,
    /// How many were measured.
    pub count: Counter,
    /// Per bucket of [`ECM_LATENCY_BUCKETS_MS`] (not cumulative), plus one for the rest.
    pub buckets: [Counter; 11],
}

impl EcmLatency {
    fn record(&self, d: Duration) {
        let us = u64::try_from(d.as_micros()).unwrap_or(u64::MAX);
        self.last_us.set(us);
        self.sum_us.add(us);
        self.count.inc();
        let ms = us / 1000;
        let i = ECM_LATENCY_BUCKETS_MS
            .iter()
            .position(|b| ms <= *b)
            .unwrap_or(ECM_LATENCY_BUCKETS_MS.len());
        if let Some(b) = self.buckets.get(i) {
            b.inc();
        }
    }
}

/// Counters of one client.
#[derive(Debug, Default)]
pub struct EcmgStats {
    /// Connections that reached an open channel.
    pub connects: Counter,
    /// Failed or lost connections.
    pub failures: Counter,
    /// `CW_provision` messages sent.
    pub provisions: Counter,
    /// ECMs received.
    pub ecms: Counter,
    /// `stream_error` messages received.
    pub stream_errors: Counter,
    /// Commands or events dropped because a queue was full.
    pub dropped: Counter,
    /// ECM streams set up.
    pub streams: Counter,
    /// Time from `CW_provision` to `ECM_response`.
    pub latency: EcmLatency,
}

#[derive(Debug)]
enum Cmd {
    Add {
        id: u16,
        nominal_cp: u16,
        events: mpsc::Sender<StreamEvent>,
    },
    Remove(u16),
    Provision {
        stream: u16,
        cp: u16,
        cws: Vec<CpCw>,
        cp_duration: Option<u16>,
        access_criteria: Option<Vec<u8>>,
    },
    Reconfigure(EcmgConfig),
}

#[derive(Debug)]
struct Shared {
    link: watch::Sender<EcmgLink>,
    stats: EcmgStats,
    ids: Mutex<std::collections::BTreeSet<u16>>,
    first_stream_id: Mutex<u16>,
}

/// See the [module docs](self). Cheap to clone; the task stops when the last clone is dropped
/// (or on [`EcmgClient::stop`]).
#[derive(Debug, Clone)]
pub struct EcmgClient {
    shared: Arc<Shared>,
    cmd: mpsc::Sender<Cmd>,
    guard: Arc<StopGuard>,
}

#[derive(Debug)]
struct StopGuard(tokio::task::AbortHandle);

impl Drop for StopGuard {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl EcmgClient {
    /// Starts the client task (needs a tokio runtime).
    #[must_use]
    pub fn start(config: EcmgConfig) -> Self {
        Self::start_gated(config, None)
    }

    /// Starts the client task with an active gate (`Some`): it connects only while the gate
    /// is `true` (the node is the active node of a hot-standby pair). `None` is
    /// [`EcmgClient::start`].
    #[must_use]
    pub fn start_gated(config: EcmgConfig, active: Option<watch::Receiver<bool>>) -> Self {
        let (link, _) = watch::channel(EcmgLink::Connecting);
        let shared = Arc::new(Shared {
            link,
            stats: EcmgStats::default(),
            ids: Mutex::new(std::collections::BTreeSet::new()),
            first_stream_id: Mutex::new(config.first_stream_id),
        });
        let (cmd, rx) = mpsc::channel(COMMANDS);
        let task = tokio::spawn(run(config, Arc::clone(&shared), rx, active));
        Self {
            shared,
            cmd,
            guard: Arc::new(StopGuard(task.abort_handle())),
        }
    }

    /// The connection state.
    #[must_use]
    pub fn link(&self) -> EcmgLink {
        self.shared.link.borrow().clone()
    }

    /// Watches the connection state.
    #[must_use]
    pub fn watch(&self) -> watch::Receiver<EcmgLink> {
        self.shared.link.subscribe()
    }

    /// ECM streams registered now.
    #[must_use]
    pub fn stream_count(&self) -> usize {
        self.shared
            .ids
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    /// The counters.
    #[must_use]
    pub fn stats(&self) -> &EcmgStats {
        &self.shared.stats
    }

    /// Applies new settings: the connection is set up again when they differ; the streams
    /// stay registered and see [`StreamEvent::Down`] and then [`StreamEvent::Open`].
    pub fn reconfigure(&self, config: EcmgConfig) {
        *self
            .shared
            .first_stream_id
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = config.first_stream_id;
        if self.cmd.try_send(Cmd::Reconfigure(config)).is_err() {
            self.shared.stats.dropped.inc();
        }
    }

    /// Stops the task (the channel is closed politely when it is open).
    pub fn stop(&self) {
        self.guard.0.abort();
        self.shared.link.send_replace(EcmgLink::Stopped);
    }

    /// A new ECM stream with a nominal crypto period of `nominal_cp`. Its `ECM_stream_id` (and
    /// `ECM_id`) is the lowest free id from `first_stream_id` on.
    #[must_use]
    pub fn stream(&self, nominal_cp: Duration) -> EcmgStream {
        let first = *self
            .shared
            .first_stream_id
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let id = {
            let mut ids = self
                .shared
                .ids
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let mut id = first;
            while ids.contains(&id) {
                id = id.wrapping_add(1);
            }
            ids.insert(id);
            id
        };
        let (tx, events) = mpsc::channel(STREAM_EVENTS);
        let units = u16::try_from(nominal_cp.as_millis() / 100).unwrap_or(u16::MAX);
        if self
            .cmd
            .try_send(Cmd::Add {
                id,
                nominal_cp: units.max(1),
                events: tx,
            })
            .is_err()
        {
            self.shared.stats.dropped.inc();
        }
        EcmgStream {
            id,
            client: self.clone(),
            events,
        }
    }
}

/// One ECM stream of an [`EcmgClient`]; closed when dropped.
#[derive(Debug)]
pub struct EcmgStream {
    id: u16,
    client: EcmgClient,
    events: mpsc::Receiver<StreamEvent>,
}

impl EcmgStream {
    /// The `ECM_stream_id`.
    #[must_use]
    pub fn id(&self) -> u16 {
        self.id
    }

    /// The next event, if one is waiting. Never blocks.
    pub fn try_event(&mut self) -> Option<StreamEvent> {
        self.events.try_recv().ok()
    }

    /// Waits for the next event (for tests and tools).
    pub async fn event(&mut self) -> Option<StreamEvent> {
        self.events.recv().await
    }

    /// Queues `CW_provision` for crypto period `cp` with control words `cws`. Never blocks;
    /// returns `false` when the queue is full (the caller provisions again later).
    pub fn provision(
        &self,
        cp: u16,
        cws: Vec<CpCw>,
        cp_duration: Option<u16>,
        access_criteria: Option<Vec<u8>>,
    ) -> bool {
        let ok = self
            .client
            .cmd
            .try_send(Cmd::Provision {
                stream: self.id,
                cp,
                cws,
                cp_duration,
                access_criteria,
            })
            .is_ok();
        if !ok {
            self.client.shared.stats.dropped.inc();
        }
        ok
    }
}

impl Drop for EcmgStream {
    fn drop(&mut self) {
        self.client
            .shared
            .ids
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.id);
        let _ = self.client.cmd.try_send(Cmd::Remove(self.id));
    }
}

struct StreamReg {
    nominal_cp: u16,
    events: mpsc::Sender<StreamEvent>,
    open: bool,
}

fn notify(shared: &Shared, reg: &StreamReg, ev: StreamEvent) {
    if reg.events.try_send(ev).is_err() {
        shared.stats.dropped.inc();
    }
}

/// What a command means while the client is not connected.
enum Idle {
    /// Keep waiting.
    Wait,
    /// New settings: connect at once.
    Reconfigured,
    /// Every handle is gone.
    Closed,
}

/// Takes a command while not connected: streams come and go, provisions are dropped.
fn idle_command(
    cmd: Option<Cmd>,
    config: &mut EcmgConfig,
    streams: &mut BTreeMap<u16, StreamReg>,
) -> Idle {
    match cmd {
        None => Idle::Closed,
        Some(Cmd::Add {
            id,
            nominal_cp,
            events,
        }) => {
            streams.insert(
                id,
                StreamReg {
                    nominal_cp,
                    events,
                    open: false,
                },
            );
            Idle::Wait
        }
        Some(Cmd::Remove(id)) => {
            streams.remove(&id);
            Idle::Wait
        }
        Some(Cmd::Provision { .. }) => Idle::Wait,
        Some(Cmd::Reconfigure(c)) => {
            *config = c;
            Idle::Reconfigured
        }
    }
}

/// Whether the active gate is open (no gate: always).
fn gate_open(active: Option<&mut watch::Receiver<bool>>) -> bool {
    active.is_none_or(|a| *a.borrow_and_update())
}

/// Resolves when the active gate closes (never without a gate, or once its sender is gone).
async fn gate_closed(active: Option<&mut watch::Receiver<bool>>) {
    let Some(a) = active else {
        return std::future::pending().await;
    };
    loop {
        if !*a.borrow_and_update() {
            return;
        }
        if a.changed().await.is_err() {
            return std::future::pending().await;
        }
    }
}

async fn run(
    mut config: EcmgConfig,
    shared: Arc<Shared>,
    mut rx: mpsc::Receiver<Cmd>,
    mut active: Option<watch::Receiver<bool>>,
) {
    let mut streams: BTreeMap<u16, StreamReg> = BTreeMap::new();
    loop {
        // A passive node of a hot-standby pair does not connect; it keeps its streams.
        if !gate_open(active.as_mut()) {
            shared.link.send_replace(EcmgLink::Standby);
            tracing::info!(
                host = %config.host,
                port = config.port,
                channel = config.channel_id,
                "ECMG not connected: this node is the passive node of the standby pair"
            );
            while let Some(gate) = active.as_mut() {
                tokio::select! {
                    changed = gate.changed() => {
                        if changed.is_err() || *gate.borrow_and_update() {
                            break;
                        }
                    }
                    cmd = rx.recv() => match idle_command(cmd, &mut config, &mut streams) {
                        Idle::Closed => return,
                        Idle::Wait | Idle::Reconfigured => {}
                    },
                }
            }
        }
        shared.link.send_replace(EcmgLink::Connecting);
        let why = match connect(&config).await {
            Ok(sock) => {
                let (gate, link) = (&mut active, &mut rx);
                tokio::select! {
                    why = session(&mut config, &shared, link, &mut streams, sock) => why,
                    () = gate_closed(gate.as_mut()) => {
                        Some("this node became the passive node of the standby pair".to_owned())
                    }
                }
            }
            Err(e) => Some(e),
        };
        for reg in streams.values_mut() {
            if reg.open {
                reg.open = false;
                notify(&shared, reg, StreamEvent::Down);
            }
        }
        match why {
            None => {
                // Reconfigured: reconnect at once with the new settings.
                continue;
            }
            Some(_) if !gate_open(active.as_mut()) => {
                // Passive now: the loop waits for the gate without counting a failure.
                continue;
            }
            Some(why) => {
                shared.stats.failures.inc();
                tracing::warn!(
                    host = %config.host,
                    port = config.port,
                    channel = config.channel_id,
                    error = %why,
                    "ECMG connection failed"
                );
                shared.link.send_replace(EcmgLink::Down(why));
            }
        }
        // Wait, but keep taking commands (streams come and go; provisions are dropped).
        let wake = Instant::now() + config.reconnect_delay;
        loop {
            tokio::select! {
                () = tokio::time::sleep_until(wake) => break,
                () = gate_closed(active.as_mut()) => break,
                cmd = rx.recv() => match idle_command(cmd, &mut config, &mut streams) {
                    Idle::Closed => return,
                    Idle::Wait => {}
                    Idle::Reconfigured => break,
                },
            }
        }
    }
}

async fn connect(config: &EcmgConfig) -> Result<TcpStream, String> {
    let addr = format!("{}:{}", config.host, config.port);
    match tokio::time::timeout(config.timeout, TcpStream::connect(&addr)).await {
        Err(_) => Err(format!("connecting to {addr} timed out")),
        Ok(Err(e)) => Err(format!("cannot connect to {addr}: {e}")),
        Ok(Ok(s)) => {
            let _ = s.set_nodelay(true);
            Ok(s)
        }
    }
}

async fn flush(sock: &mut TcpStream, session: &mut EcmgSession) -> Result<(), String> {
    let out = session.take_outgoing();
    if out.is_empty() {
        return Ok(());
    }
    let mut buf = Vec::new();
    for m in &out {
        m.encode(&mut buf).map_err(|e| e.to_string())?;
    }
    sock.write_all(&buf)
        .await
        .map_err(|e| format!("write failed: {e}"))
}

/// Runs one connection. Returns `None` when it ended for a reconfiguration, else why it
/// failed.
async fn session(
    config: &mut EcmgConfig,
    shared: &Shared,
    rx: &mut mpsc::Receiver<Cmd>,
    streams: &mut BTreeMap<u16, StreamReg>,
    mut sock: TcpStream,
) -> Option<String> {
    let mut s = EcmgSession::new(
        config.version,
        config.channel_id,
        config.super_cas_id,
        config.timeout,
        Instant::now(),
    );
    for (id, reg) in streams.iter() {
        s.add_stream(*id, *id, reg.nominal_cp);
    }
    let mut buf: Vec<u8> = Vec::with_capacity(4096);
    let mut chunk = vec![0u8; 16 * 1024];
    // When each (stream, CP) was provisioned, for the ECM latency.
    let mut sent: BTreeMap<(u16, u16), Instant> = BTreeMap::new();
    let mut tick = tokio::time::interval(TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        if let Err(e) = flush(&mut sock, &mut s).await {
            return Some(e);
        }
        if s.state() == ChannelState::Closed {
            return Some("channel closed".to_owned());
        }
        let events = tokio::select! {
            r = sock.read(&mut chunk) => match r {
                Ok(0) => return Some("the ECMG closed the connection".to_owned()),
                Err(e) => return Some(format!("read failed: {e}")),
                Ok(n) => {
                    buf.extend_from_slice(&chunk[..n]);
                    let mut events = Vec::new();
                    loop {
                        match Message::decode(&buf) {
                            Ok(None) => break,
                            Ok(Some((m, used))) => {
                                buf.drain(..used);
                                events.extend(s.on_message(&m, Instant::now()));
                            }
                            Err(e) => return Some(format!("bad message from the ECMG: {e}")),
                        }
                    }
                    if buf.len() > MAX_MESSAGE {
                        return Some("message from the ECMG is too long".to_owned());
                    }
                    events
                }
            },
            _ = tick.tick() => s.tick(Instant::now()),
            cmd = rx.recv() => {
                match cmd {
                    None => {
                        s.close();
                        let _ = flush(&mut sock, &mut s).await;
                        return Some("stopped".to_owned());
                    }
                    Some(Cmd::Add { id, nominal_cp, events }) => {
                        streams.insert(id, StreamReg { nominal_cp, events, open: false });
                        s.add_stream(id, id, nominal_cp);
                    }
                    Some(Cmd::Remove(id)) => {
                        streams.remove(&id);
                        s.close_stream(id);
                    }
                    Some(Cmd::Provision { stream, cp, cws, cp_duration, access_criteria }) => {
                        if s.provision(stream, cp, cws, cp_duration, access_criteria) {
                            shared.stats.provisions.inc();
                            if sent.len() >= 1024 {
                                sent.clear();
                            }
                            sent.entry((stream, cp)).or_insert_with(Instant::now);
                        }
                    }
                    Some(Cmd::Reconfigure(c)) => {
                        if c != *config {
                            *config = c;
                            s.close();
                            let _ = flush(&mut sock, &mut s).await;
                            return None;
                        }
                    }
                }
                Vec::new()
            }
        };
        for ev in events {
            match ev {
                SessionEvent::ChannelOpen(status) => {
                    let was_open = matches!(&*shared.link.borrow(), EcmgLink::Open(_));
                    let changed =
                        !matches!(&*shared.link.borrow(), EcmgLink::Open(old) if *old == status);
                    if !was_open {
                        shared.stats.connects.inc();
                        tracing::info!(
                            host = %config.host,
                            port = config.port,
                            channel = config.channel_id,
                            "ECMG channel open"
                        );
                    }
                    shared.link.send_replace(EcmgLink::Open(status));
                    if changed {
                        for reg in streams.values().filter(|r| r.open) {
                            notify(shared, reg, StreamEvent::Open(status));
                        }
                    }
                }
                SessionEvent::StreamOpen(id) => {
                    shared.stats.streams.inc();
                    let status = match &*shared.link.borrow() {
                        EcmgLink::Open(st) => Some(*st),
                        _ => None,
                    };
                    if let (Some(reg), Some(status)) = (streams.get_mut(&id), status) {
                        reg.open = true;
                        notify(shared, reg, StreamEvent::Open(status));
                    }
                }
                SessionEvent::StreamClosed(id) => {
                    if let Some(reg) = streams.get_mut(&id) {
                        reg.open = false;
                        notify(shared, reg, StreamEvent::Down);
                    }
                }
                SessionEvent::Ecm {
                    stream,
                    cp,
                    datagram,
                } => {
                    shared.stats.ecms.inc();
                    if let Some(at) = sent.remove(&(stream, cp)) {
                        shared.stats.latency.record(at.elapsed());
                    }
                    if let Some(reg) = streams.get(&stream) {
                        notify(shared, reg, StreamEvent::Ecm { cp, datagram });
                    }
                }
                SessionEvent::StreamError { stream, status } => {
                    shared.stats.stream_errors.inc();
                    tracing::warn!(
                        channel = config.channel_id,
                        stream,
                        status = ?status,
                        "stream_error from the ECMG"
                    );
                }
                SessionEvent::Failed(why) => return Some(why),
            }
        }
    }
}
