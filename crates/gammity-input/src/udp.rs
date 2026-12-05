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
    /// Read windows shortened because the socket buffer could not hold a whole window of
    /// the stream (`settings.udp_read_ms`).
    pub read_window_capped: Counter,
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
        // A packet capture of this input records the datagrams as they are received.
        ctx.stats.tap.provides_datagrams();
        ctx.set_status(SourceStatus::Running);

        let mut renew = self.renew.map(|period| {
            let mut i = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
            i.set_missed_tick_behavior(MissedTickBehavior::Delay);
            i
        });

        // `settings.udp_read_ms`, bounded by what the socket buffer can hold.
        let granted = SockRef::from(&socket).recv_buffer_size().unwrap_or(0);
        let mut window = ReadWindow::new(granted);
        // One cancellation future and one timer for the whole loop: creating them per turn
        // registers and removes a waiter (and a timer entry) under a lock every time.
        let cancelled = ctx.cancel.cancelled();
        tokio::pin!(cancelled);
        let wait = tokio::time::sleep_until(tokio::time::Instant::now());
        tokio::pin!(wait);
        loop {
            tokio::select! {
                biased;
                () = &mut cancelled => return Ok(()),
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
                    let configured = gammity_core::tuning::udp_read();
                    if let Some(due) = window.due(configured, tokio::time::Instant::now()) {
                        wait.as_mut().reset(due);
                        tokio::select! {
                            biased;
                            () = &mut cancelled => return Ok(()),
                            () = &mut wait => {}
                        }
                    }
                    let now = tokio::time::Instant::now();
                    let read = self.drain(&socket, &ctx, configured)?;
                    match window.after_read(now, read, configured) {
                        Capped::No => {}
                        Capped::Yes => self.stats.read_window_capped.inc(),
                        Capped::FirstTime { granted, needed } => {
                            self.stats.read_window_capped.inc();
                            tracing::warn!(
                                source = %ctx.key,
                                "the socket receive buffer ({} KiB granted) is too small for a \
                                 {} ms read window at this bitrate (about {} KiB needed); the \
                                 window is shortened. Raise net.core.rmem_max (packaging/tune.sh, \
                                 or the Optimize page) or the input's socket_buffer_kb",
                                granted / 1024,
                                configured.as_millis(),
                                needed / 1024,
                            );
                        }
                    }
                }
            }
        }
    }
}

/// A read that took more than this does not hold the next read back.
const HOLD_MAX_BYTES: usize = 64 * 1024;

/// How much older than the read window a kernel arrival time may be before it counts as a
/// step of the wall clock.
const ARRIVAL_SLACK: Duration = Duration::from_millis(50);

/// The share of the granted receive buffer a read window may fill with payload (see
/// [`ReadWindow`]).
const BUDGET_DIVISOR: usize = 8;

/// What became of the read window after a read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Capped {
    No,
    /// The next window is shorter than configured: the socket buffer is too small for it.
    Yes,
    /// The same, for the first time on this socket (worth a warning).
    FirstTime {
        granted: usize,
        needed: usize,
    },
}

/// The read window of one socket (`settings.udp_read_ms`): while data keeps coming, the next
/// read waits until the window since the last one is over. The window never collects more
/// payload than an eighth of the granted receive buffer at the observed rate: the kernel
/// charges a datagram's whole buffer (`truesize`, on loopback up to about 3.5 times a
/// 1316-byte payload) against the receive buffer, so that is about half of what really fits.
#[derive(Debug)]
struct ReadWindow {
    /// Payload bytes a window may collect.
    budget: usize,
    granted: usize,
    /// The last read, if it may hold the next one back.
    last: Option<tokio::time::Instant>,
    /// The previous read, for the rate.
    prev: Option<tokio::time::Instant>,
    /// The longest window the buffer allows at the observed rate.
    limit: Duration,
    warned: bool,
}

impl ReadWindow {
    fn new(granted: usize) -> Self {
        Self {
            budget: if granted == 0 {
                HOLD_MAX_BYTES
            } else {
                granted / BUDGET_DIVISOR
            },
            granted,
            last: None,
            prev: None,
            // No window until the rate is known (after two reads): a fast stream must not
            // fill a small buffer in its first window.
            limit: Duration::ZERO,
            warned: false,
        }
    }

    /// Until when the next read waits, if at all.
    fn due(&self, configured: Duration, now: tokio::time::Instant) -> Option<tokio::time::Instant> {
        let due = self.last? + configured.min(self.limit);
        (due > now).then_some(due)
    }

    /// Records a read of `bytes` at `now`.
    fn after_read(
        &mut self,
        now: tokio::time::Instant,
        bytes: usize,
        configured: Duration,
    ) -> Capped {
        let since = self.prev.map(|p| now.saturating_duration_since(p));
        self.prev = Some(now);
        // A busy socket is read again at once: its reads are big anyway, and a window must
        // not fill the socket buffer.
        self.last = (bytes <= HOLD_MAX_BYTES).then_some(now);
        let Some(since) = since.filter(|d| !d.is_zero() && bytes > 0) else {
            return Capped::No;
        };
        // bytes / since is the rate; the budget lasts budget / rate.
        let limit = since.mul_f64(self.budget as f64 / bytes as f64);
        self.limit = limit;
        if configured.is_zero() || limit >= configured {
            return Capped::No;
        }
        if !self.warned && limit < configured / 2 {
            self.warned = true;
            let needed = (bytes as f64 * configured.as_secs_f64() / since.as_secs_f64()) as usize;
            return Capped::FirstTime {
                granted: self.granted,
                needed: needed * BUDGET_DIVISOR,
            };
        }
        Capped::Yes
    }
}

/// The arrival time of a datagram from its kernel timestamp, against a pair of clock
/// readings taken together; `fallback` when there is none or it is implausible: from the
/// future or older than `max_age` (a step of the wall clock; a datagram waits at most about
/// one read window in the buffer).
fn arrival(
    stamp: Option<std::time::SystemTime>,
    wall: std::time::SystemTime,
    mono: std::time::Instant,
    fallback: std::time::Instant,
    max_age: Duration,
) -> std::time::Instant {
    stamp
        .and_then(|s| wall.duration_since(s).ok())
        .filter(|age| *age <= max_age)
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
    fn drain(
        &mut self,
        socket: &UdpSocket,
        ctx: &SourceCtx,
        window: Duration,
    ) -> std::io::Result<usize> {
        let max_age = window + ARRIVAL_SLACK;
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
                        self.handle(datagram, arrival(stamp, wall, now, now, max_age), ctx);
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
        if ctx.stats.tap.is_active() {
            // The source address is not read from the socket (only a source-specific multicast
            // setting names it, without a port); the destination is the group (or the
            // address) that was joined.
            let dst = std::net::SocketAddr::new(self.params.addr, self.params.port);
            let src = self.params.source.map(|a| std::net::SocketAddr::new(a, 0));
            ctx.stats.tap.datagram(src, Some(dst), &datagram);
        }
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
        let max = ms(60);
        assert_eq!(
            arrival(Some(wall - ms(30)), wall, mono, fallback, max),
            mono - ms(30)
        );
        assert_eq!(arrival(Some(wall), wall, mono, fallback, max), mono);
        assert_eq!(arrival(None, wall, mono, fallback, max), fallback);
        // From the future, or older than the window plus slack: a step of the wall clock.
        assert_eq!(
            arrival(Some(wall + ms(5)), wall, mono, fallback, max),
            fallback
        );
        assert_eq!(
            arrival(Some(wall - ms(61)), wall, mono, fallback, max),
            fallback
        );
    }

    #[test]
    fn a_read_holds_the_next_one_back_only_within_the_window() {
        let ms = Duration::from_millis;
        let w = ms(10);
        let t0 = tokio::time::Instant::now();
        let mut rw = ReadWindow::new(1 << 20);
        assert_eq!(rw.due(w, t0), None, "the first read is at once");
        assert_eq!(rw.after_read(t0, 1316, w), Capped::No);
        assert_eq!(rw.due(w, t0), None, "no window before the rate is known");
        let t1 = t0 + ms(1);
        assert_eq!(rw.after_read(t1, 1316, w), Capped::No);
        assert_eq!(rw.due(w, t1), Some(t1 + w));
        assert_eq!(rw.due(Duration::ZERO, t1), None, "0: no window");
        assert_eq!(
            rw.due(w, t1 + ms(11)),
            None,
            "a slow stream is read at once"
        );
        // A read above 64 KiB does not hold the next one back.
        assert_eq!(rw.after_read(t0 + ms(10), 70_000, w), Capped::No);
        assert_eq!(rw.due(w, t0 + ms(10)), None);
    }

    #[test]
    fn a_small_socket_buffer_shortens_the_window_and_warns_once() {
        let ms = Duration::from_millis;
        let w = ms(20);
        let t0 = tokio::time::Instant::now();
        // 128 KiB granted: 16 KiB per window. 26 320 bytes per 10 ms fill it in about 6 ms.
        let mut rw = ReadWindow::new(128 * 1024);
        assert_eq!(rw.after_read(t0, 26_320, w), Capped::No);
        let first = rw.after_read(t0 + ms(10), 26_320, w);
        assert!(
            matches!(first, Capped::FirstTime { granted: 131_072, needed } if needed > 128 * 1024),
            "{first:?}"
        );
        let due = rw.due(w, t0 + ms(10)).unwrap();
        let held = due - (t0 + ms(10));
        assert!(held < ms(7) && held > ms(5), "{held:?}");
        assert_eq!(
            rw.after_read(t0 + ms(16), 15_800, w),
            Capped::Yes,
            "no second warning"
        );
        // A buffer large enough leaves the window as configured.
        let mut big = ReadWindow::new(4 << 20);
        big.after_read(t0, 13_160, w);
        assert_eq!(big.after_read(t0 + ms(10), 13_160, w), Capped::No);
        assert_eq!(big.due(w, t0 + ms(10)), Some(t0 + ms(30)));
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

    /// Serialises the tests that change the process-wide `settings.udp_read_ms`.
    static READ_MS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    /// Sets `settings.udp_read_ms` for one test and resets it when the test ends, also when
    /// it fails.
    struct ReadMsGuard {
        _lock: tokio::sync::MutexGuard<'static, ()>,
    }

    impl ReadMsGuard {
        async fn set(ms: u32) -> Self {
            let lock = READ_MS.lock().await;
            gammity_core::tuning::set_udp_read_ms(ms);
            Self { _lock: lock }
        }
    }

    impl Drop for ReadMsGuard {
        fn drop(&mut self) {
            gammity_core::tuning::set_udp_read_ms(gammity_core::tuning::DEFAULT_UDP_READ_MS);
        }
    }

    /// A running UDP source on a loopback port.
    struct Running {
        port: u16,
        rx: gammity_core::SourceBusRx,
        cancel: tokio_util::sync::CancellationToken,
        task: tokio::task::JoinHandle<Result<(), SourceError>>,
        _demand: tokio::sync::watch::Sender<gammity_core::Demand>,
    }

    async fn start_source() -> Running {
        let port = std::net::UdpSocket::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let factory = UdpFactory::new(
            &serde_json::from_value(serde_json::json!({
                "id": "u", "address": "127.0.0.1", "port": port,
            }))
            .unwrap(),
        )
        .unwrap();
        let source = factory.create().unwrap();
        let bus = gammity_core::SourceBusTx::new(64);
        let rx = bus.subscribe();
        let (status, mut status_rx) = tokio::sync::watch::channel(SourceStatus::Connecting);
        let (demand_tx, demand) = tokio::sync::watch::channel(gammity_core::Demand::all());
        let cancel = tokio_util::sync::CancellationToken::new();
        let ctx = SourceCtx {
            key: SourceKey::new("udp://test"),
            bus,
            status,
            demand,
            cancel: cancel.clone(),
            stats: Arc::default(),
            air: gammity_core::AirState::default(),
        };
        let task = tokio::spawn(source.run(ctx));
        status_rx
            .wait_for(|s| *s == SourceStatus::Running)
            .await
            .unwrap();
        Running {
            port,
            rx,
            cancel,
            task,
            _demand: demand_tx,
        }
    }

    /// A stop request ends the source at once, also while it waits out a read window.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancel_during_the_read_window_returns_at_once() {
        // Far beyond the configured maximum, so the source is surely inside the wait.
        let _guard = ReadMsGuard::set(5_000).await;
        let Running {
            port,
            mut rx,
            cancel,
            task,
            _demand,
        } = start_source().await;
        let tx = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let packet = gammity_core::mock::chunk(0x100, 0, 7).into_data();
        // The first two datagrams are read at once (the window starts once the rate is
        // known); the third waits for the window.
        for _ in 0..2 {
            tx.send_to(&packet, ("127.0.0.1", port)).unwrap();
            tokio::time::timeout(Duration::from_secs(2), rx.recv())
                .await
                .unwrap()
                .unwrap();
            tokio::time::sleep(Duration::from_millis(20)).await;
            while rx.try_recv().is_ok() {}
        }
        tx.send_to(&packet, ("127.0.0.1", port)).unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(rx.try_recv().is_err(), "held by the window");
        let t0 = std::time::Instant::now();
        cancel.cancel();
        let ended = tokio::time::timeout(Duration::from_millis(500), task).await;
        assert!(ended.is_ok(), "the source did not stop during the window");
        assert!(t0.elapsed() < Duration::from_millis(500));
    }
    /// The source's one timer, re-armed per read window, holds every window, not only the
    /// first; and a stop request after many windows still ends the source at once.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn every_read_window_holds_and_a_late_cancel_returns_at_once() {
        // A window far longer than the 30 ms look below: on a loaded machine this task can
        // wake up well after the read that opened a window, and with a short window the next
        // datagram may then rightly be read at once.
        let _guard = ReadMsGuard::set(500).await;
        let Running {
            port,
            mut rx,
            cancel,
            task,
            _demand,
        } = start_source().await;
        let tx = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let packet = gammity_core::mock::chunk(0x100, 0, 7).into_data();
        // The first two reads happen at once: the window starts once the rate is known.
        for _ in 0..2 {
            tx.send_to(&packet, ("127.0.0.1", port)).unwrap();
            tokio::time::timeout(Duration::from_secs(2), rx.recv())
                .await
                .unwrap()
                .unwrap();
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        for round in 0..4 {
            // Sent shortly after a read: it waits until the window since that read is over.
            // Not right after it: a chunk is published while its read still drains the socket,
            // so a datagram sent the moment the chunk arrives can rightly be taken by that
            // same read (the next `recvmmsg` before the socket would block).
            let sent = std::time::Instant::now();
            tx.send_to(&packet, ("127.0.0.1", port)).unwrap();
            tokio::time::sleep(Duration::from_millis(30)).await;
            assert!(
                rx.try_recv().is_err(),
                "window {round}: read before the window"
            );
            tokio::time::timeout(Duration::from_secs(2), rx.recv())
                .await
                .unwrap()
                .unwrap();
            assert!(
                sent.elapsed() >= Duration::from_millis(300),
                "window {round} did not hold ({:?})",
                sent.elapsed()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let t0 = std::time::Instant::now();
        cancel.cancel();
        let ended = tokio::time::timeout(Duration::from_millis(500), task).await;
        assert!(ended.is_ok(), "the source did not stop after many windows");
        assert!(t0.elapsed() < Duration::from_millis(500));
    }
}
