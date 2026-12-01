//! UDP and RTP-over-UDP source: unicast, multicast, SSM.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bytes::{Bytes, BytesMut};
use gammity_config::model::{RtpMode, T2mi, UdpInput};
use gammity_core::stats::Counter;
use gammity_core::{
    Source, SourceCtx, SourceError, SourceFactory, SourceKey, SourceStatus, T2miSlot, T2miStage,
    TsChunk,
};
use gammity_ts::aligner::{Aligned, TsAligner};
use socket2::SockRef;
use tokio::net::UdpSocket;
use tokio::time::{Interval, MissedTickBehavior};

use crate::net::{self, UdpParams};
use crate::rtp::{self, RtpStats, SeqTracker};
use crate::{AlignStats, AlignerSync, InputError, SLAB_SIZE};

/// A datagram bigger than this is truncated; the slab is renewed when less room is left.
/// Large enough for jumbo frames.
const MAX_DATAGRAM: usize = 9216;
/// Datagrams read per wake-up before yielding to other tasks (fairness on a flooded socket).
const MAX_READS_PER_WAKEUP: usize = 512;

/// Counters of a UDP source; they survive restarts of the source.
#[derive(Debug, Default)]
pub struct UdpStats {
    /// Datagrams received.
    pub datagrams: Counter,
    /// RTP layer counters (all zero for plain TS over UDP).
    pub rtp: RtpStats,
    /// TS alignment counters.
    pub align: AlignStats,
    /// Times the multicast join was renewed (`igmp_renew_s`).
    pub renewals: Counter,
}

/// Creates UDP/RTP sources from a [`UdpInput`].
///
/// Keep a clone of [`UdpFactory::stats`] to read the counters (RTP loss in particular).
#[derive(Debug, Clone)]
pub struct UdpFactory {
    params: UdpParams,
    rtp: RtpMode,
    renew: Option<Duration>,
    key: SourceKey,
    stats: Arc<UdpStats>,
    t2mi: Option<(T2mi, Arc<T2miSlot>)>,
}

impl UdpFactory {
    /// Validates the input and builds the factory.
    pub fn new(input: &UdpInput) -> Result<Self, InputError> {
        if input.port == 0 {
            return Err(InputError::Invalid("UDP port must not be 0".into()));
        }
        if let Some(source) = input.source {
            if !input.address.is_multicast() {
                return Err(InputError::Invalid(
                    "`source` (SSM) needs a multicast `address`".into(),
                ));
            }
            if source.is_ipv4() != input.address.is_ipv4() {
                return Err(InputError::Invalid(
                    "`source` and `address` must be the same IP version".into(),
                ));
            }
        }
        let params = UdpParams {
            addr: input.address,
            port: input.port,
            interface: input.interface.clone(),
            source: input.source,
            buffer_kb: input.socket_buffer_kb,
        };
        Ok(Self {
            key: key_of(&params, input.rtp, input.t2mi.as_ref()),
            params,
            rtp: input.rtp,
            renew: input
                .igmp_renew_s
                .map(|s| Duration::from_secs(u64::from(s.max(1)))),
            stats: Arc::new(UdpStats::default()),
            t2mi: input.t2mi.map(|t| (t, T2miSlot::new())),
        })
    }

    /// Counters shared by every source this factory creates.
    pub fn stats(&self) -> Arc<UdpStats> {
        Arc::clone(&self.stats)
    }
}

/// Canonical key such as `udp://239.1.2.3:1234?iface=eth0&ssm=10.0.0.1&rtp=on&t2mi=4096:0`.
///
/// Receive buffer and renew interval are left out: they do not change what is received, so
/// inputs that only differ there share one socket.
fn key_of(p: &UdpParams, rtp: RtpMode, t2mi: Option<&T2mi>) -> SourceKey {
    let mut key = format!("udp://{}", std::net::SocketAddr::new(p.addr, p.port));
    let mut sep = '?';
    let mut add = |name: &str, value: &str| {
        key.push(sep);
        key.push_str(name);
        key.push('=');
        key.push_str(value);
        sep = '&';
    };
    if let Some(iface) = &p.interface {
        add("iface", &net::normalise_interface(iface));
    }
    if let Some(src) = p.source {
        add("ssm", &src.to_string());
    }
    match rtp {
        RtpMode::Auto => {}
        RtpMode::On => add("rtp", "on"),
        RtpMode::Off => add("rtp", "off"),
    }
    if let Some(t2mi) = t2mi {
        add("t2mi", &t2mi.key());
    }
    // Addresses and receive options only: nothing secret.
    SourceKey::public(key)
}

impl SourceFactory for UdpFactory {
    fn key(&self) -> SourceKey {
        self.key.clone()
    }

    fn create(&self) -> Result<Box<dyn Source>, SourceError> {
        Ok(Box::new(UdpSource {
            params: self.params.clone(),
            rtp: self.rtp,
            renew: self.renew,
            stats: Arc::clone(&self.stats),
            aligner: TsAligner::new(),
            aligner_sync: AlignerSync::default(),
            seq: SeqTracker::default(),
            slab: BytesMut::with_capacity(SLAB_SIZE),
            t2mi: self
                .t2mi
                .as_ref()
                .map(|(t, slot)| T2miStage::new(t.pid, t.plp, Arc::clone(slot))),
        }))
    }

    fn t2mi_slot(&self) -> Option<Arc<T2miSlot>> {
        self.t2mi.as_ref().map(|(_, slot)| Arc::clone(slot))
    }
}

struct UdpSource {
    params: UdpParams,
    rtp: RtpMode,
    renew: Option<Duration>,
    stats: Arc<UdpStats>,
    aligner: TsAligner,
    aligner_sync: AlignerSync,
    seq: SeqTracker,
    slab: BytesMut,
    /// Decapsulates T2-MI before publishing; `None` without a `t2mi` setting.
    t2mi: Option<T2miStage>,
}

#[async_trait]
impl Source for UdpSource {
    async fn run(mut self: Box<Self>, ctx: SourceCtx) -> Result<(), SourceError> {
        ctx.set_status(SourceStatus::Connecting);
        let (std_socket, membership) = net::open_udp(&self.params)?;
        let socket = UdpSocket::from_std(std_socket)?;
        ctx.set_status(SourceStatus::Running);

        let mut renew = self.renew.map(|period| {
            let mut i = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
            i.set_missed_tick_behavior(MissedTickBehavior::Delay);
            i
        });

        // When the socket was last read, if that read may hold the next one back (see
        // `settings.udp_read_ms`).
        let mut last_read: Option<tokio::time::Instant> = None;
        loop {
            tokio::select! {
                biased;
                () = ctx.cancel.cancelled() => return Ok(()),
                () = tick(&mut renew) => {
                    match membership.renew(&SockRef::from(&socket)) {
                        Ok(()) => self.stats.renewals.inc(),
                        Err(e) => warn_on_air!(ctx, source = %ctx.key, "multicast re-join failed: {e}"),
                    }
                }
                ready = socket.readable() => {
                    ready?;
                    // Read window: while data keeps coming, leave it in the socket buffer
                    // until the window since the last read is over, then read it all at
                    // once. A slow stream (last read longer ago) is read at once.
                    if let Some(due) = read_due(last_read, gammity_core::tuning::udp_read()) {
                        tokio::select! {
                            biased;
                            () = ctx.cancel.cancelled() => return Ok(()),
                            () = tokio::time::sleep_until(due) => {}
                        }
                    }
                    let now = tokio::time::Instant::now();
                    let read = self.drain(&socket, &ctx)?;
                    // A busy socket is read again at once: its reads are big anyway, and a
                    // window must not fill the socket buffer.
                    last_read = (read <= HOLD_MAX_BYTES).then_some(now);
                }
            }
        }
    }
}

/// A read that took more than this does not hold the next read back.
const HOLD_MAX_BYTES: usize = 64 * 1024;

/// Until when the next read waits: the end of the window since the last read, if that is
/// still ahead.
fn read_due(
    last_read: Option<tokio::time::Instant>,
    window: Duration,
) -> Option<tokio::time::Instant> {
    let due = last_read? + window;
    (due > tokio::time::Instant::now()).then_some(due)
}

/// The arrival time of a datagram from its kernel timestamp, against a pair of clock
/// readings taken together; `fallback` when there is none or it is implausible (a step of
/// the wall clock).
fn arrival(
    stamp: Option<std::time::SystemTime>,
    wall: std::time::SystemTime,
    mono: std::time::Instant,
    fallback: std::time::Instant,
) -> std::time::Instant {
    const MAX_AGE: Duration = Duration::from_secs(2);
    stamp
        .and_then(|s| wall.duration_since(s).ok())
        .filter(|age| *age <= MAX_AGE)
        .and_then(|age| mono.checked_sub(age))
        .unwrap_or(fallback)
}

/// Waits for the next renew tick, or forever when renewing is off.
async fn tick(interval: &mut Option<Interval>) {
    match interval {
        Some(i) => {
            i.tick().await;
        }
        None => std::future::pending().await,
    }
}

impl UdpSource {
    /// Reads datagrams until the socket would block (or the per-wake-up budget is used up).
    /// Returns the bytes read.
    fn drain(&mut self, socket: &UdpSocket, ctx: &SourceCtx) -> std::io::Result<usize> {
        let now = std::time::Instant::now();
        let wall = std::time::SystemTime::now();
        let mut lens = [0usize; net::MAX_RECV_BATCH];
        let mut stamps = [None; net::MAX_RECV_BATCH];
        let mut read = 0;
        let mut bytes = 0;
        while read < MAX_READS_PER_WAKEUP {
            if self.slab.capacity() < MAX_DATAGRAM {
                // The old slab stays alive for as long as chunks point into it.
                self.slab = BytesMut::with_capacity(SLAB_SIZE);
            }
            // One `recvmmsg` for every datagram that is ready (as many as fit the slab).
            let batch = socket.try_io(tokio::io::Interest::READABLE, || {
                net::recv_batch(socket, &mut self.slab, MAX_DATAGRAM, &mut lens, &mut stamps)
            });
            match batch {
                Ok(n) => {
                    read += n.max(1);
                    for (&len, &stamp) in lens[..n].iter().zip(&stamps) {
                        // `split_to` hands out one datagram and keeps the rest of the slab.
                        let datagram = self.slab.split_to(len).freeze();
                        if len == 0 {
                            continue;
                        }
                        self.stats.datagrams.inc();
                        bytes += len;
                        self.handle(datagram, arrival(stamp, wall, now, now), ctx);
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return Ok(bytes),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        // Budget used up: the socket is still readable, so the caller's `readable()` returns
        // immediately after other tasks had a turn.
        Ok(bytes)
    }

    fn handle(&mut self, datagram: Bytes, now: std::time::Instant, ctx: &SourceCtx) {
        let payload = match self.rtp {
            RtpMode::Off => datagram,
            RtpMode::Auto if !rtp::looks_like_rtp(&datagram) => datagram,
            RtpMode::Auto | RtpMode::On => match rtp::parse(&datagram) {
                Ok(h) => {
                    self.seq.observe(&h, &self.stats.rtp);
                    datagram.slice(h.payload)
                }
                Err(_) => {
                    self.stats.rtp.malformed.inc();
                    return;
                }
            },
        };
        let t2mi = &mut self.t2mi;
        self.aligner.push(&payload, |run| {
            if let Some(stage) = t2mi {
                stage.push_chunks(run.packets(), |inner| {
                    ctx.publish(TsChunk::new_unchecked(inner, now));
                });
                return;
            }
            let data = match run {
                Aligned::Input { offset, packets } => payload.slice(offset..offset + packets.len()),
                // Straddles two datagrams: the only copy, and rare for aligned senders.
                Aligned::Carried(bytes) => Bytes::copy_from_slice(bytes),
            };
            ctx.publish(TsChunk::new_unchecked(data, now));
        });
        self.aligner_sync.sync(&self.aligner, &self.stats.align);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(address: &str) -> UdpInput {
        serde_json::from_value(serde_json::json!({
            "id": "a",
            "address": address,
            "port": 1234,
        }))
        .unwrap()
    }

    #[test]
    fn arrival_comes_from_the_kernel_stamp_unless_it_is_implausible() {
        let mono = std::time::Instant::now();
        let wall = std::time::SystemTime::now();
        let fallback = mono + Duration::from_millis(1);
        let ms = Duration::from_millis;
        assert_eq!(
            arrival(Some(wall - ms(30)), wall, mono, fallback),
            mono - ms(30)
        );
        assert_eq!(arrival(Some(wall), wall, mono, fallback), mono);
        assert_eq!(arrival(None, wall, mono, fallback), fallback);
        // From the future, or older than 2 s: a step of the wall clock.
        assert_eq!(arrival(Some(wall + ms(5)), wall, mono, fallback), fallback);
        assert_eq!(
            arrival(Some(wall - ms(2500)), wall, mono, fallback),
            fallback
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_read_holds_the_next_one_back_only_within_the_window() {
        let window = Duration::from_millis(10);
        let now = tokio::time::Instant::now();
        assert_eq!(read_due(None, window), None);
        assert_eq!(read_due(Some(now), window), Some(now + window));
        assert_eq!(read_due(Some(now), Duration::ZERO), None);
        tokio::time::advance(Duration::from_millis(11)).await;
        assert_eq!(
            read_due(Some(now), window),
            None,
            "a slow stream is read at once"
        );
    }

    #[test]
    fn key_is_canonical() {
        let a = UdpFactory::new(&input("239.1.2.3")).unwrap();
        assert_eq!(a.key().as_str(), "udp://239.1.2.3:1234");

        let mut i = input("239.1.2.3");
        i.interface = Some("::1".into());
        i.source = None;
        i.rtp = RtpMode::On;
        i.socket_buffer_kb = Some(99);
        assert_eq!(
            UdpFactory::new(&i).unwrap().key().as_str(),
            "udp://239.1.2.3:1234?iface=::1&rtp=on"
        );
    }

    #[test]
    fn rejects_bad_ssm() {
        let mut i = input("10.0.0.1");
        i.source = Some("10.0.0.2".parse().unwrap());
        assert!(UdpFactory::new(&i).is_err());
        let mut i = input("239.1.1.1");
        i.source = Some("::1".parse().unwrap());
        assert!(UdpFactory::new(&i).is_err());
    }
}
