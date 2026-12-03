//! UDP and RTP-over-UDP output: unicast and multicast.
//!
//! Without `cbr_kbps`, one bus chunk (at most 7 packets, 1316 bytes) becomes one datagram.
//! With `packets_per_datagram` below 7 a chunk is split; a chunk is never merged with the next
//! one. Datagrams are sent in batches: when a chunk arrives the output takes every chunk that
//! is ready and sends them all with as few system calls as possible (`sendmmsg`, up to 64
//! datagrams per call, on Linux; one `send` per datagram elsewhere). After a batch it does not
//! look at the bus again for `settings.udp_flush_ms` (default 4 ms, read live from
//! [`gammity_core::tuning`]): a chunk arriving within that window waits for its end, so a busy
//! output sends at most one batch per window, while a slow one sends every chunk at once. A
//! full send buffer waits for room, as a single send did. `udp_flush_ms: 0` never waits.
//!
//! With `cbr_kbps` the output hands its packets to the shared CBR pacer (see
//! [`crate::pacer`]), which sends them at a constant bitrate with null padding and restamped
//! PCRs; the datagrams are then always `packets_per_datagram` packets long.
//!
//! The output of a multiplex is paced pre-shaped (one packet per slot, nothing added). When
//! such an output stops it hands its pacer flow and bus position to its successor (see
//! [`handover`]), so a restart for a new bitrate loses no packet.
//!
//! Further options: `ts_size: 204` (16 zero bytes after every packet), `sap` (SAP/SDP
//! announcements, see [`crate::sap`]), `join` (IGMP/MLD join of the destination group on the
//! sending socket, for switches that only forward groups with a member), `reload` (re-create
//! the socket every day at a local time) and `dscp`.

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use arc_swap::ArcSwapOption;
use async_trait::async_trait;
use gammity_config::model::UdpOutput;
use gammity_core::gate::SendGate;
use gammity_core::stats::Counter;
use gammity_core::{
    Output, OutputCtx, OutputError, OutputEvent, OutputFactory, OutputStatus, TsChunk,
};
use gammity_ts::packet::TS_PACKET_SIZE;
use socket2::{Domain, Protocol, Socket, Type};
use tokio::net::UdpSocket;

use crate::OutputBuildError;
use crate::net;
use crate::pacer::sys::MAX_BATCH;
use crate::pacer::{self, CbrStats, ClockMode, FlowConfig, PacedSink, Pacer, SendReport, Shaping};
use crate::rtp::{RTP_HEADER_LEN, RtpState};
use crate::sap;

/// Send buffer requested when the config does not set one.
const DEFAULT_SNDBUF_KB: u32 = 1024;
/// Default queue of a CBR output.
const DEFAULT_CBR_BUFFER_MS: u32 = 200;
/// Zero bytes after each packet in 204-byte mode.
const ZEROS_204: [u8; 16] = [0; 16];

/// Counters of a UDP output; they survive restarts of the output.
#[derive(Debug, Default)]
pub struct UdpOutputStats {
    /// Datagrams handed to the kernel.
    pub datagrams: Counter,
    /// Sends that failed (other than "connection refused").
    pub send_errors: Counter,
    /// Sends that failed with "connection refused" (ICMP port unreachable from the peer).
    pub refused: Counter,
    /// CBR datagrams dropped because the send buffer was full.
    pub send_dropped: Counter,
    /// Daily socket re-creations (`reload`).
    pub reloads: Counter,
    /// SAP announcements sent.
    pub sap_announcements: Counter,
    /// Counters of the running CBR flow (`cbr_kbps` only; replaced on every start).
    pub cbr: ArcSwapOption<CbrStats>,
    /// How the CBR flow is paced, for status displays: `kernel (fq on eth0)` with
    /// `settings.net.txtime`, otherwise `user space` and, when kernel pacing was asked for
    /// but is not possible, the reason. `None` without `cbr_kbps`.
    pub pacing: ArcSwapOption<String>,
    /// Datagrams of the direct (non-CBR) unicast path sent through UDP GSO.
    pub gso_datagrams: Counter,
    /// Datagrams dropped because the output's cluster fence was closed (task 15.7).
    pub gated_datagrams: Counter,
}

/// CBR parameters of one UDP output.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CbrParams {
    bitrate: u64,
    max_delay: Duration,
    /// `Pad` for `cbr_kbps`; `PreShaped` for the output of a multiplex.
    shaping: Shaping,
}

/// Socket parameters of one UDP output.
#[derive(Debug, Clone, PartialEq, Eq)]
struct UdpParams {
    dest: SocketAddr,
    interface: Option<String>,
    /// `source_address`: the bind address (and so the source of every datagram).
    source: Option<IpAddr>,
    ttl: u8,
    rtp: bool,
    /// TS packets per datagram, 1 to 7.
    packets_per_datagram: usize,
    send_buffer_kb: Option<u32>,
    /// Bytes per packet on the wire: 188 or 204.
    ts_size: usize,
    join: bool,
    dscp: Option<u8>,
    sap: bool,
    reload: Option<(u8, u8)>,
    cbr: Option<CbrParams>,
}

/// Creates [`Output`]s that send a stream as UDP or RTP datagrams.
///
/// Keep a clone of [`UdpOutputFactory::stats`] to read the counters.
#[derive(Debug, Clone)]
pub struct UdpOutputFactory {
    params: UdpParams,
    /// SAP session name (the stream name).
    session_name: Option<String>,
    stats: Arc<UdpOutputStats>,
}

impl UdpOutputFactory {
    /// Validates the output configuration and builds the factory.
    pub fn new(cfg: &UdpOutput) -> Result<Self, OutputBuildError> {
        let invalid = |m: &str| Err(OutputBuildError::Invalid(m.to_owned()));
        if cfg.port == 0 {
            return invalid("UDP port must not be 0");
        }
        if !(1..=7).contains(&cfg.packets_per_datagram) {
            return invalid("`packets_per_datagram` must be 1 to 7");
        }
        if cfg.ttl == 0 {
            return invalid("`ttl` must be at least 1");
        }
        if !matches!(cfg.ts_size, 188 | 204) {
            return invalid("`ts_size` must be 188 or 204");
        }
        let multicast = cfg.address.is_multicast();
        if cfg.sap && !multicast {
            return invalid("`sap` needs a multicast address");
        }
        if cfg.join && !multicast {
            return invalid("`join` needs a multicast address");
        }
        if cfg.dscp.is_some_and(|d| d > 63) {
            return invalid("`dscp` must be 0 to 63");
        }
        let reload = cfg.reload_time().map_err(OutputBuildError::Invalid)?;
        let cbr = match cfg.cbr_kbps {
            None => None,
            Some(kbps) => {
                let buffer_ms = cfg.cbr_buffer_ms.unwrap_or(DEFAULT_CBR_BUFFER_MS);
                if !(10..=5000).contains(&buffer_ms) {
                    return invalid("`cbr_buffer_ms` must be 10 to 5000");
                }
                let bitrate = u64::from(kbps) * 1000;
                if bitrate < 8 * TS_PACKET_SIZE as u64 {
                    return invalid("`cbr_kbps` must be at least 2");
                }
                Some(CbrParams {
                    bitrate,
                    max_delay: Duration::from_millis(u64::from(buffer_ms)),
                    shaping: Shaping::Pad,
                })
            }
        };
        Ok(Self {
            params: UdpParams {
                dest: SocketAddr::new(cfg.address, cfg.port),
                interface: cfg.interface.clone(),
                source: cfg.source_address,
                ttl: cfg.ttl,
                rtp: cfg.rtp,
                packets_per_datagram: usize::from(cfg.packets_per_datagram),
                send_buffer_kb: cfg.socket_buffer_kb,
                ts_size: usize::from(cfg.ts_size),
                join: cfg.join,
                dscp: cfg.dscp,
                sap: cfg.sap,
                reload,
                cbr,
            },
            session_name: None,
            stats: Arc::new(UdpOutputStats::default()),
        })
    }

    /// Sets the SAP session name (default: the stream id).
    #[must_use]
    pub fn with_session_name(mut self, name: Option<String>) -> Self {
        self.session_name = name;
        self
    }

    /// Sends a stream that is already a complete CBR stream of `bitrate_bps` (the output of a
    /// multiplex): paced one packet per slot by the CBR pacer in [`Shaping::PreShaped`] mode,
    /// without padding or PCR restamping. Replaces `cbr_kbps`.
    #[must_use]
    pub fn with_pre_shaped(mut self, bitrate_bps: u64) -> Self {
        let max_delay = self.params.cbr.as_ref().map_or(
            Duration::from_millis(u64::from(DEFAULT_CBR_BUFFER_MS)),
            |c| c.max_delay,
        );
        self.params.cbr = Some(CbrParams {
            bitrate: bitrate_bps.max(8 * TS_PACKET_SIZE as u64),
            max_delay,
            shaping: Shaping::PreShaped,
        });
        self
    }

    /// Counters shared by every output this factory creates.
    pub fn stats(&self) -> Arc<UdpOutputStats> {
        Arc::clone(&self.stats)
    }
}

impl OutputFactory for UdpOutputFactory {
    fn create(&self) -> Result<Box<dyn Output>, OutputError> {
        Ok(Box::new(UdpOutputTask {
            params: self.params.clone(),
            session_name: self.session_name.clone(),
            stats: Arc::clone(&self.stats),
        }))
    }
}

#[derive(Debug)]
struct UdpOutputTask {
    params: UdpParams,
    session_name: Option<String>,
    stats: Arc<UdpOutputStats>,
}

/// How chunks leave: directly, or through the CBR pacer.
enum Path<'a> {
    Direct(Sender<'a>),
    Paced(pacer::FlowHandle),
}

#[async_trait]
impl Output for UdpOutputTask {
    async fn run(self: Box<Self>, mut ctx: OutputCtx) -> Result<(), OutputError> {
        let p = &self.params;
        let socket = open_socket(p)?;
        // A packet capture of this output records the datagrams as they are sent.
        ctx.stats.tap.provides_datagrams();
        let tap = DatagramTap {
            stats: Arc::clone(&ctx.stats),
            src: socket.local_addr().ok(),
            dst: p.dest,
        };
        // A deletion is sent only for a session that was announced (a gated output may never
        // have announced).
        let mut announced = false;
        let mut announcer = if p.sap {
            let name = self
                .session_name
                .clone()
                .unwrap_or_else(|| ctx.stream_id.as_str().to_owned());
            Some(SapAnnouncer::new(
                p,
                &socket,
                &name,
                ctx.output_id.as_str(),
            )?)
        } else {
            None
        };
        let mut path = match &p.cbr {
            Some(cbr) => {
                let cfg = FlowConfig {
                    name: format!("{}/{}", ctx.stream_id.as_str(), ctx.output_id.as_str()),
                    bitrate: cbr.bitrate,
                    packets_per_datagram: p.packets_per_datagram,
                    packet_size: p.ts_size,
                    max_delay: cbr.max_delay,
                    clock: match cbr.shaping {
                        Shaping::Pad => ClockMode::FollowPcr,
                        Shaping::PreShaped => ClockMode::Free,
                    },
                    shaping: cbr.shaping,
                };
                let name = format!("{}/{}", ctx.stream_id.as_str(), ctx.output_id.as_str());
                let sink = Box::new(
                    cbr_sink(p, cbr, socket, &self.stats, &name, &ctx.gate).with_tap(tap.clone()),
                );
                let key = handover_key(&ctx);
                let adopted = (cbr.shaping == Shaping::PreShaped)
                    .then(|| handover::take(&key, &cfg, &ctx.bus))
                    .flatten();
                let flow = match adopted {
                    Some((flow, bus)) => {
                        // The predecessor's flow and bus position: nothing in between is lost.
                        flow.set_bitrate(cbr.bitrate);
                        flow.replace_sink(sink);
                        ctx.bus = bus;
                        flow
                    }
                    None => Pacer::global()
                        .and_then(|pacer| pacer.register(cfg, sink))
                        .map_err(|e| OutputError::Other(e.to_string()))?,
                };
                self.stats.cbr.store(Some(flow.stats()));
                Path::Paced(flow)
            }
            None => Path::Direct(Sender {
                socket: UdpSocket::from_std(socket)?,
                // Unicast bursts may go out back to back as one GSO message; a multicast
                // receiver set is better served by plain datagrams (and GSO buys little there).
                gso: cfg!(any(target_os = "linux", target_os = "android"))
                    && !p.dest.ip().is_multicast(),
                rtp: p.rtp.then(RtpState::new),
                // Grows to the largest batch seen; a low-bitrate output stays small.
                buf: Vec::with_capacity(RTP_HEADER_LEN + 7 * 204),
                ends: Vec::new(),
                per_datagram: p.packets_per_datagram * TS_PACKET_SIZE,
                ts_204: p.ts_size == 204,
                stats: &self.stats,
                errors_logged: 0,
                gate: ctx.gate.clone(),
                tap: tap.clone(),
            }),
        };
        ctx.set_status(OutputStatus::Running);

        let mut reload = p
            .reload
            .map(|(h, m)| Box::pin(tokio::time::sleep(until_reload(h, m))));
        let mut sap_tick = tokio::time::interval(sap::SAP_INTERVAL);
        // Direct path: datagrams are waiting until this instant (the bus is not read
        // meanwhile; its ring holds what arrives).
        let mut hold: Option<tokio::time::Instant> = None;
        // When the direct path last sent a batch.
        let mut last_send: Option<tokio::time::Instant> = None;
        let cancel = ctx.cancel.clone();
        let cancelled = loop {
            tokio::select! {
                event = ctx.next(), if hold.is_none() => match event {
                    OutputEvent::Chunk(chunk) => match &mut path {
                        Path::Direct(sender) => {
                            sender.push(&chunk);
                            let now = tokio::time::Instant::now();
                            // Hold only while the last batch is less than a window old: a
                            // slow stream sends at once (one wake-up per chunk, as before),
                            // a busy one sends at most once per window.
                            let due = last_send
                                .map(|t| t + gammity_core::tuning::udp_flush())
                                .filter(|&due| due > now);
                            if let Some(due) = due {
                                hold = Some(due);
                            } else {
                                last_send = Some(now);
                                match sender.drain(&mut ctx).await {
                                    Drained::Empty => {}
                                    Drained::More => hold = Some(now),
                                    Drained::Closed => break false,
                                }
                            }
                        }
                        Path::Paced(flow) => {
                            flow.push(chunk.data());
                        }
                    },
                    // Lag is counted by the context; there is nothing to repair on UDP.
                    OutputEvent::Lagged(_) => {}
                    OutputEvent::Closed => break false,
                    OutputEvent::Cancelled => break true,
                },
                () = sleep_until(hold), if hold.is_some() => {
                    hold = None;
                    if let Path::Direct(sender) = &mut path {
                        last_send = Some(tokio::time::Instant::now());
                        match sender.drain(&mut ctx).await {
                            Drained::Empty => {}
                            Drained::More => hold = Some(tokio::time::Instant::now()),
                            Drained::Closed => break false,
                        }
                    }
                }
                () = cancel.cancelled(), if hold.is_some() => {
                    if let Path::Direct(sender) = &mut path {
                        sender.flush().await;
                    }
                    break true;
                }
                () = wait_reload(&mut reload) => {
                    let socket = open_socket(p)?;
                    match &mut path {
                        Path::Direct(sender) => sender.socket = UdpSocket::from_std(socket)?,
                        Path::Paced(flow) => {
                            if let Some(cbr) = &p.cbr {
                                let name = format!(
                                    "{}/{}",
                                    ctx.stream_id.as_str(),
                                    ctx.output_id.as_str()
                                );
                                flow.replace_sink(Box::new(cbr_sink(
                                    p,
                                    cbr,
                                    socket,
                                    &self.stats,
                                    &name,
                                    &ctx.gate,
                                )));
                            }
                        }
                    }
                    self.stats.reloads.inc();
                    tracing::info!(
                        "UDP output {}/{}: socket re-created (daily reload)",
                        ctx.stream_id.as_str(),
                        ctx.output_id.as_str()
                    );
                    if let (Some(r), Some((h, m))) = (&mut reload, p.reload) {
                        r.as_mut().reset(tokio::time::Instant::now() + until_reload(h, m));
                    }
                }
                _ = sap_tick.tick(), if announcer.is_some() => {
                    if let Some(a) = announcer.as_mut().filter(|_| ctx.may_send()) {
                        a.announce(&self.stats).await;
                        announced = true;
                    }
                }
            }
        };
        if let Some(a) = announcer.as_ref().filter(|_| announced) {
            a.withdraw().await;
        }
        if let (true, Some(cbr), Path::Paced(flow)) = (cancelled, &p.cbr, path)
            && cbr.shaping == Shaping::PreShaped
        {
            // Stopped (replaced, removed or the multiplex stops): the flow keeps sending what
            // is queued, and a successor taking over within the handover time continues it
            // from the exact bus position of this output.
            let key = handover_key(&ctx);
            handover::park(
                key,
                flow,
                ctx.bus,
                p.packets_per_datagram,
                p.ts_size,
                cbr.max_delay,
            );
        }
        Ok(())
    }
}

fn handover_key(ctx: &OutputCtx) -> (String, String) {
    (
        ctx.stream_id.as_str().to_owned(),
        ctx.output_id.as_str().to_owned(),
    )
}

/// Hand-over of a pre-shaped (multiplex) UDP output to its successor.
///
/// A multiplex output restarts when its fingerprint changes, which includes the multiplex
/// bitrate. Dropping its pacer flow would throw away the packets still queued there, and the
/// successor's fresh bus subscription would miss every chunk published between the stop of
/// one and the start of the other: a receiver would see a continuity error on almost every
/// PID. Instead a stopping output parks its flow and its bus receiver under (publisher,
/// output id); the successor takes both over (new socket, new bitrate) and continues where
/// the predecessor stopped. A parked flow keeps sending its queue; one that nobody takes
/// within [`handover::HANDOVER`] is dropped.
mod handover {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex, OnceLock, PoisonError};
    use std::time::Duration;

    use gammity_core::StreamBusRx;

    use crate::pacer::{FlowConfig, FlowHandle};

    /// How long a parked flow waits for a successor.
    pub(super) const HANDOVER: Duration = Duration::from_secs(2);

    type Key = (String, String);

    struct Parked {
        flow: FlowHandle,
        bus: StreamBusRx,
        packets_per_datagram: usize,
        packet_size: usize,
        max_delay: Duration,
        token: u64,
    }

    fn parked() -> std::sync::MutexGuard<'static, HashMap<Key, Parked>> {
        static PARKED: OnceLock<Mutex<HashMap<Key, Parked>>> = OnceLock::new();
        PARKED
            .get_or_init(Mutex::default)
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Parks `flow` and `bus` for a successor of the same key.
    pub(super) fn park(
        key: Key,
        flow: FlowHandle,
        bus: StreamBusRx,
        packets_per_datagram: usize,
        packet_size: usize,
        max_delay: Duration,
    ) {
        static TOKENS: AtomicU64 = AtomicU64::new(0);
        let token = TOKENS.fetch_add(1, Ordering::Relaxed);
        let entry = Parked {
            flow,
            bus,
            packets_per_datagram,
            packet_size,
            max_delay,
            token,
        };
        parked().insert(key.clone(), entry);
        // Without a runtime (cannot happen inside an output) the entry stays until the next
        // output of the same key replaces or takes it.
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            rt.spawn(async move {
                tokio::time::sleep(HANDOVER).await;
                let mut map = parked();
                if map.get(&key).is_some_and(|p| p.token == token) {
                    map.remove(&key);
                }
            });
        }
    }

    /// Takes the flow and bus receiver parked under `key`, if they belong to the same bus as
    /// `current` (a multiplex that was removed and added again has a new one), read it
    /// through the same component filter (the parked receiver carries its own: a changed
    /// filter must not be adopted) and the datagram layout of `cfg` matches (the bitrate may
    /// differ).
    pub(super) fn take(
        key: &Key,
        cfg: &FlowConfig,
        current: &StreamBusRx,
    ) -> Option<(FlowHandle, StreamBusRx)> {
        let p = parked().remove(key)?;
        (Arc::ptr_eq(p.bus.stats(), current.stats())
            && p.bus.filter_fingerprint() == current.filter_fingerprint()
            && p.packets_per_datagram == cfg.packets_per_datagram
            && p.packet_size == cfg.packet_size
            && p.max_delay == cfg.max_delay)
            .then_some((p.flow, p.bus))
    }
}

/// Resolves at `at`; never without one.
async fn sleep_until(at: Option<tokio::time::Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

/// Resolves when the reload timer fires; never when there is none.
async fn wait_reload(reload: &mut Option<Pin<Box<tokio::time::Sleep>>>) {
    match reload {
        Some(sleep) => sleep.as_mut().await,
        None => std::future::pending().await,
    }
}

/// Time until the next `hour:minute` in the local time zone (at least one second, so a
/// reload never repeats within the same minute).
fn until_reload(hour: u8, minute: u8) -> Duration {
    let tz = jiff::tz::TimeZone::system();
    let now = jiff::Timestamp::now();
    next_reload(now, &tz, hour, minute)
        .and_then(|next| Duration::try_from(next.duration_since(now)).ok())
        .unwrap_or(Duration::from_secs(86_400))
        .max(Duration::from_secs(1))
}

/// The first `hour:minute` local time strictly after `now`. A time that does not exist on a
/// day (DST gap) is moved forward by the gap.
fn next_reload(
    now: jiff::Timestamp,
    tz: &jiff::tz::TimeZone,
    hour: u8,
    minute: u8,
) -> Option<jiff::Timestamp> {
    let (h, m) = (i8::try_from(hour).ok()?, i8::try_from(minute).ok()?);
    let mut date = now.to_zoned_datetime(tz.clone()).date();
    for _ in 0..3 {
        if let Ok(at) = date.at(h, m, 0, 0).to_zoned_datetime(tz.clone())
            && at.timestamp() > now
        {
            return Some(at.timestamp());
        }
        date = date.tomorrow().ok()?;
    }
    None
}

/// Chunks taken by one [`Sender::drain`] at most before it lets other tasks run.
const MAX_DRAIN_CHUNKS: usize = 1024;

/// What [`Sender::drain`] left behind.
enum Drained {
    /// Everything ready was sent.
    Empty,
    /// It stopped at [`MAX_DRAIN_CHUNKS`]; more chunks are ready.
    More,
    /// The bus closed (what was taken is sent).
    Closed,
}

/// The direct (non-CBR) path: collects datagrams and sends them in batches.
struct Sender<'a> {
    socket: UdpSocket,
    /// Send runs of same-size datagrams as one UDP GSO message (unicast on Linux; turned off
    /// for good when the path refuses it).
    gso: bool,
    rtp: Option<RtpState>,
    /// The waiting datagrams, back to back.
    buf: Vec<u8>,
    /// End offset in `buf` of each waiting datagram.
    ends: Vec<usize>,
    per_datagram: usize,
    ts_204: bool,
    stats: &'a UdpOutputStats,
    errors_logged: u64,
    /// The cluster fence of the output (task 15.7): checked at every flush.
    gate: SendGate,
    /// Where a packet capture of this output attaches.
    tap: DatagramTap,
}

/// What a UDP output needs to hand its datagrams to a packet capture.
#[derive(Clone)]
struct DatagramTap {
    stats: Arc<gammity_core::stats::OutputStats>,
    /// The local address of the socket.
    src: Option<SocketAddr>,
    /// Where the datagrams go.
    dst: SocketAddr,
}

impl DatagramTap {
    /// Copies the datagrams that were sent to the capture, if one is attached.
    fn sent(&self, datagrams: &[&[u8]]) {
        if !self.stats.tap.is_active() {
            return;
        }
        for d in datagrams {
            self.stats.tap.datagram(self.src, Some(self.dst), d);
        }
    }
}

impl Sender<'_> {
    /// Turns `chunk` into waiting datagrams (RTP header and 204-byte padding included).
    fn push(&mut self, chunk: &TsChunk) {
        for payload in chunk.data().chunks(self.per_datagram) {
            if let Some(rtp) = &mut self.rtp {
                self.buf.extend_from_slice(&rtp.next_header(chunk.recv()));
            }
            if self.ts_204 {
                for packet in payload.chunks(TS_PACKET_SIZE) {
                    self.buf.extend_from_slice(packet);
                    self.buf.extend_from_slice(&ZEROS_204);
                }
            } else {
                self.buf.extend_from_slice(payload);
            }
            self.ends.push(self.buf.len());
        }
    }

    /// Takes every chunk that is ready on the bus and sends all waiting datagrams.
    async fn drain(&mut self, ctx: &mut OutputCtx) -> Drained {
        let mut taken = 0usize;
        let outcome = loop {
            if self.ends.len() >= MAX_BATCH {
                self.flush().await;
            }
            if taken == MAX_DRAIN_CHUNKS {
                break Drained::More;
            }
            match ctx.try_next() {
                Some(OutputEvent::Chunk(chunk)) => {
                    self.push(&chunk);
                    taken += 1;
                }
                // Counted by the context; nothing to repair on UDP.
                Some(OutputEvent::Lagged(_)) => {}
                Some(OutputEvent::Closed) => break Drained::Closed,
                Some(OutputEvent::Cancelled) | None => break Drained::Empty,
            }
        };
        self.flush().await;
        outcome
    }

    /// Sends every waiting datagram, in order. A full send buffer waits for room (no loss);
    /// other errors are counted and the datagram is skipped.
    async fn flush(&mut self) {
        if !self.gate.is_open() {
            // A lapsed cluster fence: nothing of this output may leave the node.
            self.stats.gated_datagrams.add(self.ends.len() as u64);
            self.buf.clear();
            self.ends.clear();
            return;
        }
        let mut next = 0usize;
        while next < self.ends.len() {
            let mut batch: [&[u8]; MAX_BATCH] = [&[]; MAX_BATCH];
            let mut n = 0;
            let mut start = if next == 0 { 0 } else { self.ends[next - 1] };
            for &end in &self.ends[next..] {
                if n == MAX_BATCH {
                    break;
                }
                batch[n] = &self.buf[start..end];
                start = end;
                n += 1;
            }
            let batch = &batch[..n];
            let result = loop {
                if let Err(e) = self.socket.writable().await {
                    break Err(e);
                }
                let gso = self.gso;
                match self.socket.try_io(tokio::io::Interest::WRITABLE, || {
                    if gso {
                        pacer::sys::send_some_gso(&self.socket, batch)
                    } else {
                        pacer::sys::send_some(&self.socket, batch)
                    }
                }) {
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    other => break other,
                }
            };
            match result {
                Ok(sent) => {
                    self.tap.sent(&batch[..sent.min(batch.len())]);
                    self.stats.datagrams.add(sent as u64);
                    if self.gso {
                        self.stats.gso_datagrams.add(sent as u64);
                    }
                    next += sent.max(1);
                }
                Err(e) if self.gso && gso_refused(&e) => {
                    // The route or device cannot do UDP GSO: plain datagrams from now on.
                    tracing::debug!("UDP GSO not available on this path ({e}); sending plain");
                    self.gso = false;
                }
                Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => {
                    self.stats.refused.inc();
                    next += 1;
                }
                Err(e) => {
                    self.stats.send_errors.inc();
                    // Log the first error and then one in a thousand, so a dead interface
                    // does not flood the log at line rate.
                    if self.errors_logged.is_multiple_of(1000) {
                        tracing::warn!("UDP send failed: {e}");
                    }
                    self.errors_logged += 1;
                    next += 1;
                }
            }
        }
        self.buf.clear();
        self.ends.clear();
    }
}

/// Errors with which a send says the path cannot do UDP GSO (no checksum offload, an
/// old kernel, a segment above the MTU).
fn gso_refused(e: &io::Error) -> bool {
    matches!(
        e.raw_os_error(),
        Some(libc::EIO | libc::EINVAL | libc::ENOPROTOOPT | libc::EOPNOTSUPP)
    )
}

/// The sink of a CBR output: kernel-paced when `settings.net.txtime` is on, the flow pads
/// (multiplex outputs stay in user space) and the interface allows it; the outcome is logged
/// and kept in [`UdpOutputStats::pacing`].
fn cbr_sink(
    p: &UdpParams,
    cbr: &CbrParams,
    socket: std::net::UdpSocket,
    stats: &Arc<UdpOutputStats>,
    name: &str,
    gate: &SendGate,
) -> UdpSink {
    let mut txtime = None;
    let pacing = if cbr.shaping != Shaping::Pad {
        "user space (multiplex output)".to_owned()
    } else if !gammity_core::tuning::net_txtime() {
        "user space".to_owned()
    } else {
        match kernel_pacing(p, &socket) {
            Ok((clock, how)) => {
                tracing::info!("CBR output {name}: kernel pacing, {how}");
                txtime = Some(clock);
                format!("kernel ({how})")
            }
            Err(why) => {
                tracing::warn!(
                    "CBR output {name}: settings.net.txtime is on but {why}; using the user-space pacer"
                );
                format!("user space: {why}")
            }
        }
    };
    stats.pacing.store(Some(Arc::new(pacing)));
    UdpSink::new(socket, p.rtp, Arc::clone(stats), txtime).with_gate(gate.clone())
}

/// Checks that the interface of the output has a qdisc that honours transmit times and turns
/// on `SO_TXTIME`. Returns the clock to use and a description (`fq on eth0`), or why not.
#[cfg(target_os = "linux")]
fn kernel_pacing(
    p: &UdpParams,
    socket: &std::net::UdpSocket,
) -> Result<(pacer::sys::TxClock, String), String> {
    let index = match p.interface.as_deref() {
        Some(spec) => match spec.parse::<IpAddr>() {
            Ok(ip) => net::address_interface(ip),
            Err(_) => net::interface_index(spec),
        },
        None => net::route_interface(p.dest.ip()),
    }
    .map_err(|e| format!("the outgoing interface is unknown ({e})"))?;
    let ifname = net::interface_name(index).unwrap_or_else(|| format!("interface {index}"));
    let kinds = net::qdisc_kinds(index)
        .map_err(|e| format!("the qdiscs of {ifname} cannot be read ({e})"))?;
    let qdisc = net::PacingQdisc::among(kinds.iter().map(String::as_str)).ok_or_else(|| {
        let has = if kinds.is_empty() {
            "none".to_owned()
        } else {
            kinds.join(", ")
        };
        format!(
            "{ifname} has no fq or etf qdisc (it has: {has}; add one with `tc qdisc replace dev {ifname} root fq`)"
        )
    })?;
    let clock = match qdisc {
        net::PacingQdisc::Fq => pacer::sys::TxClock::Monotonic,
        net::PacingQdisc::Etf => pacer::sys::TxClock::Tai,
    };
    pacer::sys::enable_txtime(socket, clock)
        .map_err(|e| format!("SO_TXTIME cannot be enabled ({e})"))?;
    Ok((clock, format!("{} on {ifname}", qdisc.name())))
}

/// Kernel pacing needs Linux.
#[cfg(not(target_os = "linux"))]
fn kernel_pacing(
    _p: &UdpParams,
    _socket: &std::net::UdpSocket,
) -> Result<(pacer::sys::TxClock, String), String> {
    Err("kernel pacing needs Linux".to_owned())
}

/// Warns once at start-up when `settings.net.txtime` is on and no interface has a qdisc that
/// honours transmit times (every CBR output then uses the user-space pacer), and says which
/// interfaces have one otherwise.
pub fn warn_without_kernel_pacing() {
    #[cfg(target_os = "linux")]
    match net::pacing_interfaces() {
        Ok(found) if found.is_empty() => tracing::warn!(
            "settings.net.txtime is on, but no network interface has an fq or etf qdisc: CBR outputs use the user-space pacer (add one with `tc qdisc replace dev <interface> root fq`)"
        ),
        Ok(found) => {
            let list: Vec<String> = found
                .iter()
                .map(|(name, q)| format!("{name} ({})", q.name()))
                .collect();
            tracing::info!(
                "settings.net.txtime: kernel pacing possible on {}",
                list.join(", ")
            );
        }
        Err(e) => tracing::warn!("settings.net.txtime: cannot list the qdiscs: {e}"),
    }
    #[cfg(not(target_os = "linux"))]
    tracing::warn!(
        "settings.net.txtime is on, but kernel pacing needs Linux: CBR outputs use the user-space pacer"
    );
}

/// Extra lead for `etf`, which drops a datagram whose transmit time has passed.
const ETF_MARGIN_NS: u64 = 50_000;

/// The pacer's view of a UDP socket: batched, non-blocking sends, with transmit times when
/// kernel pacing is on.
struct UdpSink {
    socket: std::net::UdpSocket,
    rtp: Option<RtpState>,
    stats: Arc<UdpOutputStats>,
    errors_logged: u64,
    /// The `SO_TXTIME` clock when kernel pacing is on.
    txtime: Option<pacer::sys::TxClock>,
    txtimes: Vec<u64>,
    /// The cluster fence of the output (task 15.7): checked for every batch.
    gate: SendGate,
    /// Where a packet capture of this output attaches.
    tap: Option<DatagramTap>,
}

impl UdpSink {
    fn new(
        socket: std::net::UdpSocket,
        rtp: bool,
        stats: Arc<UdpOutputStats>,
        txtime: Option<pacer::sys::TxClock>,
    ) -> Self {
        Self {
            socket,
            rtp: rtp.then(RtpState::new),
            stats,
            errors_logged: 0,
            txtime,
            txtimes: Vec::with_capacity(MAX_BATCH),
            gate: SendGate::open(),
            tap: None,
        }
    }

    /// Hands the sent datagrams to a packet capture.
    fn with_tap(mut self, tap: DatagramTap) -> Self {
        self.tap = Some(tap);
        self
    }

    /// A gate for the sink.
    fn with_gate(mut self, gate: SendGate) -> Self {
        self.gate = gate;
        self
    }

    /// While the gate is closed: the report of a batch that is dropped.
    fn gated(&self, n: usize) -> Option<SendReport> {
        if self.gate.is_open() {
            return None;
        }
        self.stats.gated_datagrams.add(n as u64);
        Some(SendReport {
            sent: 0,
            dropped: n,
            errors: 0,
        })
    }

    fn account(&mut self, r: pacer::sys::BatchResult) -> SendReport {
        self.stats.datagrams.add(r.sent as u64);
        self.stats.refused.add(r.refused as u64);
        self.stats.send_errors.add(r.errors as u64);
        self.stats.send_dropped.add(r.would_block as u64);
        if let Some(kind) = r.last_error {
            if self.errors_logged.is_multiple_of(1000) {
                tracing::warn!("UDP send failed: {kind}");
            }
            self.errors_logged += 1;
        }
        SendReport {
            sent: r.sent,
            dropped: r.would_block,
            errors: r.errors + r.refused,
        }
    }
}

/// Converts the departures (pacer clock, `Instant`) to transmit times in nanoseconds of the
/// kernel clock that reads `base_ns` at `base`; none earlier than `floor_ns`.
fn transmit_times(
    departures: &[std::time::Instant],
    base: std::time::Instant,
    base_ns: u64,
    floor_ns: u64,
    out: &mut Vec<u64>,
) {
    out.clear();
    out.extend(departures.iter().map(|&at| {
        let t = if at >= base {
            let ahead = u64::try_from((at - base).as_nanos()).unwrap_or(u64::MAX);
            base_ns.saturating_add(ahead)
        } else {
            let late = u64::try_from((base - at).as_nanos()).unwrap_or(u64::MAX);
            base_ns.saturating_sub(late)
        };
        t.max(floor_ns)
    }));
}

impl PacedSink for UdpSink {
    fn header_len(&self) -> usize {
        if self.rtp.is_some() {
            RTP_HEADER_LEN
        } else {
            0
        }
    }

    fn write_header(&mut self, header: &mut [u8], departure: std::time::Instant) {
        if let Some(rtp) = &mut self.rtp {
            header.copy_from_slice(&rtp.next_header(departure));
        }
    }

    fn send(&mut self, datagrams: &[&[u8]]) -> SendReport {
        if let Some(r) = self.gated(datagrams.len()) {
            return r;
        }
        let r = pacer::sys::send_batch(&self.socket, datagrams);
        if let Some(tap) = &self.tap {
            tap.sent(&datagrams[..r.sent.min(datagrams.len())]);
        }
        self.account(r)
    }

    fn kernel_paced(&self) -> bool {
        self.txtime.is_some()
    }

    fn send_at(&mut self, datagrams: &[&[u8]], departures: &[std::time::Instant]) -> SendReport {
        if let Some(r) = self.gated(datagrams.len()) {
            return r;
        }
        let Some(clock) = self.txtime else {
            return self.send(datagrams);
        };
        let base = std::time::Instant::now();
        let base_ns = pacer::sys::clock_ns(clock);
        let floor_ns = match clock {
            pacer::sys::TxClock::Monotonic => base_ns,
            pacer::sys::TxClock::Tai => base_ns + ETF_MARGIN_NS,
        };
        let mut times = std::mem::take(&mut self.txtimes);
        transmit_times(departures, base, base_ns, floor_ns, &mut times);
        let r = pacer::sys::send_batch_at(&self.socket, datagrams, Some(&times));
        self.txtimes = times;
        if let Some(tap) = &self.tap {
            tap.sent(&datagrams[..r.sent.min(datagrams.len())]);
        }
        self.account(r)
    }
}

/// Sends the SAP announcements of one output.
struct SapAnnouncer {
    socket: UdpSocket,
    announce: Vec<u8>,
    delete: Vec<u8>,
}

impl SapAnnouncer {
    fn new(
        p: &UdpParams,
        stream_socket: &std::net::UdpSocket,
        name: &str,
        output_id: &str,
    ) -> io::Result<Self> {
        // The connected stream socket knows the source address the kernel picked.
        let origin = stream_socket.local_addr()?.ip();
        let sap_params = UdpParams {
            dest: sap::sap_destination(p.dest),
            join: false,
            reload: None,
            cbr: None,
            sap: false,
            ..p.clone()
        };
        let socket = UdpSocket::from_std(open_socket(&sap_params)?)?;
        let identity = format!("{name}\0{output_id}\0{}", p.dest);
        let version = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let sdp = sap::sdp(&sap::SessionInfo {
            name,
            origin,
            dest: p.dest,
            ttl: p.ttl,
            rtp: p.rtp,
            session_id: sap::fnv1a(identity.as_bytes()) >> 1,
            version,
        });
        Ok(Self {
            socket,
            announce: sap::sap_packet(origin, &sdp, false),
            delete: sap::sap_packet(origin, &sdp, true),
        })
    }

    async fn announce(&mut self, stats: &UdpOutputStats) {
        match self.socket.send(&self.announce).await {
            Ok(_) => stats.sap_announcements.inc(),
            Err(e) => tracing::debug!("SAP announcement failed: {e}"),
        }
    }

    async fn withdraw(&self) {
        let _ = self.socket.send(&self.delete).await;
    }
}

/// Opens, configures and connects the (non-blocking) sending socket.
fn open_socket(p: &UdpParams) -> io::Result<std::net::UdpSocket> {
    let domain = if p.dest.is_ipv4() {
        Domain::IPV4
    } else {
        Domain::IPV6
    };
    let socket = Socket::new(domain, Type::DGRAM, Some(Protocol::UDP))?;
    set_send_buffer(&socket, p.send_buffer_kb);

    let multicast = p.dest.ip().is_multicast();
    let mut bind_ip: IpAddr = match p.dest {
        SocketAddr::V4(_) => Ipv4Addr::UNSPECIFIED.into(),
        SocketAddr::V6(_) => Ipv6Addr::UNSPECIFIED.into(),
    };
    match (p.dest.ip(), p.interface.as_deref()) {
        (IpAddr::V4(group), iface) => {
            if let Some(dscp) = p.dscp {
                socket.set_tos_v4(u32::from(dscp) << 2)?;
            }
            if multicast {
                socket.set_multicast_ttl_v4(u32::from(p.ttl))?;
                socket.set_multicast_loop_v4(true)?;
            } else {
                socket.set_ttl_v4(u32::from(p.ttl))?;
            }
            let iface_ip = iface.map(net::interface_ipv4).transpose()?;
            if let Some(ip) = iface_ip {
                if multicast {
                    socket.set_multicast_if_v4(&ip)?;
                } else {
                    // The source address of unicast follows the bind address.
                    bind_ip = ip.into();
                }
            }
            if p.join {
                socket.join_multicast_v4(&group, &iface_ip.unwrap_or(Ipv4Addr::UNSPECIFIED))?;
            }
        }
        (IpAddr::V6(group), iface) => {
            if let Some(dscp) = p.dscp {
                set_tclass_v6(&socket, u32::from(dscp) << 2)?;
            }
            if multicast {
                socket.set_multicast_hops_v6(u32::from(p.ttl))?;
                socket.set_multicast_loop_v6(true)?;
            } else {
                socket.set_unicast_hops_v6(u32::from(p.ttl))?;
            }
            let index = match iface {
                Some(spec) if multicast => {
                    let index = net::interface_index(spec)?;
                    socket.set_multicast_if_v6(index)?;
                    index
                }
                Some(spec) => {
                    bind_device(&socket, spec)?;
                    0
                }
                None => 0,
            };
            if p.join {
                socket.join_multicast_v6(&group, index)?;
            }
        }
    }
    if let Some(source) = p.source {
        // `source_address`: the datagrams leave with it (a source-specific multicast sender
        // of a hot-standby pair binds the virtual address, task 15.12).
        bind_ip = source;
    }
    socket
        .bind(&SocketAddr::new(bind_ip, 0).into())
        .map_err(|e| match p.source {
            Some(source) if e.kind() == io::ErrorKind::AddrNotAvailable => io::Error::new(
                e.kind(),
                format!(
                    "source_address {source} is not on this host ({e}); for a virtual address that moves between nodes set net.ipv4.ip_nonlocal_bind = 1 (net.ipv6.ip_nonlocal_bind for IPv6)"
                ),
            ),
            _ => e,
        })?;
    socket.connect(&p.dest.into())?;
    socket.set_nonblocking(true)?;
    Ok(socket.into())
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn set_tclass_v6(socket: &Socket, tclass: u32) -> io::Result<()> {
    socket.set_tclass_v6(tclass)
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn set_tclass_v6(_socket: &Socket, _tclass: u32) -> io::Result<()> {
    // Development platforms only; the traffic class is a Linux feature here.
    Ok(())
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn bind_device(socket: &Socket, name: &str) -> io::Result<()> {
    socket.bind_device(Some(name.as_bytes()))
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn bind_device(_socket: &Socket, _name: &str) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "binding an IPv6 unicast output to an interface needs Linux",
    ))
}

/// Asks for the configured (or default) send buffer. Best effort; the kernel clamps it to
/// `net.core.wmem_max`.
fn set_send_buffer(socket: &Socket, kb: Option<u32>) {
    let wanted = kb.unwrap_or(DEFAULT_SNDBUF_KB) as usize * 1024;
    if let Err(e) = socket.set_send_buffer_size(wanted) {
        tracing::warn!("cannot set the send buffer to {wanted} bytes: {e}");
        return;
    }
    // Linux reports twice the requested size (bookkeeping overhead), so compare with half.
    if let Ok(got) = socket.send_buffer_size()
        && kb.is_some()
        && got / 2 < wanted / 2
    {
        tracing::warn!(
            "send buffer is {got} bytes, less than the {wanted} requested; raise net.core.wmem_max"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[allow(clippy::needless_pass_by_value)]
    fn cfg(v: serde_json::Value) -> UdpOutput {
        let mut base = serde_json::json!({ "id": "u", "address": "127.0.0.1", "port": 5000 });
        for (k, val) in v.as_object().into_iter().flatten() {
            base[k] = val.clone();
        }
        serde_json::from_value(base).unwrap()
    }

    fn ok(v: serde_json::Value) -> bool {
        UdpOutputFactory::new(&cfg(v)).is_ok()
    }

    #[test]
    fn validates_config() {
        use serde_json::json;
        assert!(ok(json!({})));
        assert!(!ok(json!({"port": 0})));
        assert!(!ok(json!({"packets_per_datagram": 8})));
        assert!(ok(json!({"cbr_kbps": 4000})));
        assert!(!ok(json!({"cbr_kbps": 1})));
        assert!(!ok(json!({"cbr_kbps": 4000, "cbr_buffer_ms": 5})));
        assert!(ok(json!({"ts_size": 204})));
        assert!(!ok(json!({"ts_size": 200})));
        assert!(!ok(json!({"sap": true})), "SAP needs multicast");
        assert!(!ok(json!({"join": true})), "join needs multicast");
        assert!(ok(
            json!({"address": "239.0.0.1", "sap": true, "join": true})
        ));
        assert!(ok(json!({"reload": "04:30", "dscp": 46})));
        assert!(!ok(json!({"reload": "4:30"})));
        assert!(!ok(json!({"reload": "24:00"})));
        assert!(!ok(json!({"dscp": 64})));
    }

    #[test]
    fn transmit_times_follow_the_departures() {
        let base = std::time::Instant::now();
        let ms = Duration::from_millis;
        let departures = [base - ms(2), base, base + ms(1), base + ms(8)];
        let mut out = Vec::new();
        transmit_times(&departures, base, 1_000_000_000, 0, &mut out);
        assert_eq!(
            out,
            vec![998_000_000, 1_000_000_000, 1_001_000_000, 1_008_000_000]
        );
        // Nothing earlier than the floor (now, or now plus a margin for etf).
        transmit_times(&departures, base, 1_000_000_000, 1_000_000_000, &mut out);
        assert_eq!(out[0], 1_000_000_000);
        assert_eq!(out[3], 1_008_000_000);
    }

    #[test]
    fn gso_refusals_are_recognised() {
        assert!(gso_refused(&io::Error::from_raw_os_error(libc::EIO)));
        assert!(gso_refused(&io::Error::from_raw_os_error(libc::EINVAL)));
        assert!(!gso_refused(&io::Error::from_raw_os_error(
            libc::ECONNREFUSED
        )));
        assert!(!gso_refused(&io::Error::other("x")));
    }

    #[test]
    fn next_reload_is_the_next_local_occurrence() {
        let tz = jiff::tz::TimeZone::get("Europe/Amsterdam").unwrap();
        let at = |s: &str| {
            s.parse::<jiff::civil::DateTime>()
                .unwrap()
                .to_zoned_datetime(tz.clone())
                .unwrap()
                .timestamp()
        };
        // Later the same day.
        let now = at("2026-11-28T03:00:00");
        assert_eq!(
            next_reload(now, &tz, 4, 30),
            Some(at("2026-11-28T04:30:00"))
        );
        // Already past: tomorrow. Exactly now: tomorrow as well.
        assert_eq!(next_reload(now, &tz, 2, 0), Some(at("2026-11-29T02:00:00")));
        assert_eq!(next_reload(now, &tz, 3, 0), Some(at("2026-11-29T03:00:00")));
        // 02:30 does not exist on 2027-03-28 (DST starts): moved forward to 03:30 CEST.
        let before_gap = at("2027-03-28T01:00:00");
        let next = next_reload(before_gap, &tz, 2, 30).unwrap();
        assert_eq!(next, at("2027-03-28T03:30:00"));
    }
}
