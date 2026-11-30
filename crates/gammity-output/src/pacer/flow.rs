//! One constant-bitrate flow: ingress queue, departure schedule, null padding, PCR restamping
//! and the clock steering loop. Pure logic driven by [`Flow::service`] with an explicit `now`,
//! so the timing can be tested without a thread.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use gammity_core::stats::Counter;
use gammity_ts::packet::{PID_NULL, TS_PACKET_SIZE, write_null_packet};
use gammity_ts::pcr::PCR_HZ;

use super::pcr::{PcrEvent, PcrRestamper};
use super::{ClockMode, FlowConfig, PacedSink, Shaping};

/// Datagrams built and sent per [`PacedSink::send`] call at most.
pub(crate) const MAX_BATCH: usize = 64;
/// Datagrams due within this lead are sent in the current wake-up.
const LEAD: Duration = Duration::from_micros(20);
/// Kernel-paced flows: datagrams due within this horizon are handed to the kernel now (with
/// their transmit times); the flow wakes again when half of it is left.
const KERNEL_HORIZON: Duration = Duration::from_millis(8);
/// Behind schedule by more than this (a stalled machine): restart the schedule at `now`
/// instead of bursting to catch up.
const MAX_LATE: Duration = Duration::from_millis(100);
/// Largest rate adjustment of the steering loop: 500 ppm (0.05 %).
const MAX_ADJUST: f64 = 500e-6;
/// Steering loop: natural frequency 0.005 Hz (time constant ~30 s), critically damped.
const STEER_KP: f64 = 2.0 * std::f64::consts::TAU * 0.005;
const STEER_KI: f64 = (std::f64::consts::TAU * 0.005) * (std::f64::consts::TAU * 0.005);
/// Smoothing of the error per reference PCR before it enters the loop.
const STEER_ALPHA: f64 = 0.05;
/// High-water mark of the queue (fraction of its capacity) that counts as an overrun.
const HIGH_WATER: usize = 2;
/// Overrun warnings are logged at most this often.
const WARN_EVERY: Duration = Duration::from_secs(10);

/// Counters of a CBR flow; shared with the producer and readable at any time.
#[derive(Debug, Default)]
pub struct CbrStats {
    /// Datagrams handed to the sink.
    pub datagrams: Counter,
    /// TS packets of the stream sent.
    pub payload_packets: Counter,
    /// Null packets inserted to keep the bitrate.
    pub null_packets: Counter,
    /// Null packets of the source removed on ingress (the flow pads itself).
    pub stripped_nulls: Counter,
    /// Times the queue went above half full: the stream was above the target bitrate.
    pub overruns: Counter,
    /// Packets dropped because the queue was full (stream above the target bitrate for
    /// longer than the buffer allows).
    pub dropped_packets: Counter,
    /// PCRs rewritten.
    pub pcr_restamped: Counter,
    /// PCR discontinuities (source jumps); the PID was re-anchored.
    pub pcr_discontinuities: Counter,
    /// Datagrams the sink dropped (full send buffer).
    pub send_dropped: Counter,
    /// Datagrams lost to send errors.
    pub send_errors: Counter,
    /// Schedule restarts after the pacer fell more than 100 ms behind.
    pub resyncs: Counter,
    /// Pre-shaped flows: slots for which no packet was queued (the producer was late); the
    /// schedule waits and catches up when packets arrive.
    pub underruns: Counter,
    /// Current rate adjustment of the steering loop in parts per billion.
    pub rate_adjust_ppb: AtomicI64,
}

/// State shared between the producer ([`super::FlowHandle`]) and the pacer thread.
#[derive(Debug)]
pub(crate) struct Shared {
    pub(crate) ingress: Mutex<Ingress>,
    pub(crate) stats: Arc<CbrStats>,
    pub(crate) closed: AtomicBool,
    /// Remove null packets on ingress (padding mode only).
    strip_nulls: bool,
}

pub(crate) struct Ingress {
    packets: VecDeque<[u8; TS_PACKET_SIZE]>,
    capacity: usize,
    new_sink: Option<Box<dyn PacedSink>>,
    /// A new bitrate for a pre-shaped flow, applied by the pacer at the next datagram.
    new_bitrate: Option<u64>,
    over_high_water: bool,
    last_warning: Option<Instant>,
    unwarned_overruns: u64,
}

impl std::fmt::Debug for Ingress {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ingress")
            .field("queued", &self.packets.len())
            .field("capacity", &self.capacity)
            .finish_non_exhaustive()
    }
}

impl Shared {
    pub(crate) fn new(capacity: usize, stats: Arc<CbrStats>, strip_nulls: bool) -> Self {
        Self {
            ingress: Mutex::new(Ingress {
                packets: VecDeque::with_capacity(capacity.min(4096)),
                capacity,
                new_sink: None,
                new_bitrate: None,
                over_high_water: false,
                last_warning: None,
                unwarned_overruns: 0,
            }),
            stats,
            closed: AtomicBool::new(false),
            strip_nulls,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Ingress> {
        self.ingress.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Queues the packets of `data` (whole 188-byte packets); returns how many were queued.
    pub(crate) fn push(&self, data: &[u8], name: &str) -> usize {
        let stats = &self.stats;
        let mut q = self.lock();
        let mut queued = 0;
        for packet in data.as_chunks::<TS_PACKET_SIZE>().0 {
            let pid = (u16::from(packet[1] & 0x1F) << 8) | u16::from(packet[2]);
            if pid == PID_NULL && self.strip_nulls {
                stats.stripped_nulls.inc();
                continue;
            }
            if q.packets.len() >= q.capacity {
                stats.dropped_packets.inc();
                continue;
            }
            q.packets.push_back(*packet);
            queued += 1;
        }
        let len = q.packets.len();
        if !q.over_high_water && len * HIGH_WATER >= q.capacity {
            q.over_high_water = true;
            stats.overruns.inc();
            q.unwarned_overruns += 1;
            let now = Instant::now();
            if q.last_warning
                .is_none_or(|t| now.duration_since(t) >= WARN_EVERY)
            {
                tracing::warn!(
                    "CBR output {name}: the stream is above the target bitrate ({} overrun(s), {} packet(s) dropped so far)",
                    q.unwarned_overruns,
                    stats.dropped_packets.get()
                );
                q.last_warning = Some(now);
                q.unwarned_overruns = 0;
            }
        } else if q.over_high_water && len * HIGH_WATER * 2 < q.capacity {
            q.over_high_water = false;
        }
        queued
    }

    pub(crate) fn replace_sink(&self, sink: Box<dyn PacedSink>) {
        self.lock().new_sink = Some(sink);
    }

    /// Changes the bitrate of a pre-shaped flow; false (and nothing changes) for a padding
    /// flow, whose PCR restamping is tied to its bitrate.
    pub(crate) fn set_bitrate(&self, bitrate: u64) -> bool {
        if self.strip_nulls || bitrate < (TS_PACKET_SIZE * 8) as u64 {
            return false;
        }
        self.lock().new_bitrate = Some(bitrate);
        true
    }
}

/// Clock steering: a PI loop on the reference PID's PCR error; see the `pacer` module docs.
#[derive(Debug, Default)]
struct Steering {
    filtered: f64,
    integral: f64,
    last_n: Option<u64>,
}

impl Steering {
    /// Feeds one reference error (`restamped - source`, seconds) at position `n`; returns the
    /// new rate adjustment (positive = the wall-clock schedule runs faster).
    fn update(&mut self, error_s: f64, n: u64, slot_s: f64) -> f64 {
        self.filtered += STEER_ALPHA * (error_s - self.filtered);
        let dt = self.last_n.map_or(0.0, |last| {
            #[allow(clippy::cast_precision_loss)]
            let packets = n.saturating_sub(last) as f64;
            packets * slot_s
        });
        self.last_n = Some(n);
        let integral = self.integral + self.filtered * dt;
        let adjust = -(STEER_KP * self.filtered + STEER_KI * integral);
        if adjust.abs() <= MAX_ADJUST {
            self.integral = integral;
            adjust
        } else {
            // Anti-windup: keep the integral where it was while saturated.
            adjust.clamp(-MAX_ADJUST, MAX_ADJUST)
        }
    }

    /// A discontinuity: the error restarts from zero, the drift estimate stays.
    fn reset_error(&mut self) {
        self.filtered = 0.0;
        self.last_n = None;
    }
}

/// What [`Flow::service`] reports back to the pacer thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Serviced {
    /// The next datagram is due at this time.
    Next(Instant),
    /// The producer is gone; remove the flow.
    Closed,
}

/// One CBR flow as owned by the pacer thread.
pub(crate) struct Flow {
    shared: Arc<Shared>,
    sink: Box<dyn PacedSink>,
    name: String,
    packets_per_datagram: usize,
    wire_packet: usize,
    /// Nominal duration of one 188-byte packet in nanoseconds.
    slot_ns: f64,
    /// Position of the next packet.
    n: u64,
    anchor_n: u64,
    anchor_t: Instant,
    adjust: f64,
    steering: Option<Steering>,
    pcr: PcrRestamper,
    /// [`Shaping::PreShaped`]: no padding, no restamping.
    pre_shaped: bool,
    /// Longest queueing time (sizes the queue when the bitrate changes).
    max_delay: Duration,
    /// The sink takes transmit times and this is a padding flow: send ahead (see the module
    /// docs of the pacer, "Kernel pacing").
    kernel_paced: bool,
    bufs: Vec<Vec<u8>>,
    /// Scheduled departure of each datagram in `bufs`.
    departures: Vec<Instant>,
}

impl std::fmt::Debug for Flow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Flow")
            .field("name", &self.name)
            .field("n", &self.n)
            .finish_non_exhaustive()
    }
}

impl Flow {
    pub(crate) fn new(
        cfg: &FlowConfig,
        sink: Box<dyn PacedSink>,
        shared: Arc<Shared>,
        start: Instant,
    ) -> Self {
        #[allow(clippy::cast_precision_loss)]
        let slot_ns = (TS_PACKET_SIZE * 8) as f64 * 1e9 / cfg.bitrate as f64;
        let steered = cfg.clock == ClockMode::FollowPcr && cfg.shaping == Shaping::Pad;
        let pre_shaped = cfg.shaping == Shaping::PreShaped;
        Self {
            kernel_paced: !pre_shaped && sink.kernel_paced(),
            shared,
            sink,
            name: cfg.name.clone(),
            packets_per_datagram: cfg.packets_per_datagram,
            wire_packet: cfg.packet_size,
            slot_ns,
            n: 0,
            anchor_n: 0,
            anchor_t: start,
            adjust: 0.0,
            steering: steered.then(Steering::default),
            pcr: PcrRestamper::new(cfg.bitrate, steered, cfg.max_delay.as_secs_f64()),
            pre_shaped,
            max_delay: cfg.max_delay,
            bufs: (0..MAX_BATCH).map(|_| Vec::with_capacity(1500)).collect(),
            departures: Vec::with_capacity(MAX_BATCH),
        }
    }

    /// How far ahead of `now` datagrams are sent: [`LEAD`] in user space; for a kernel-paced
    /// flow [`KERNEL_HORIZON`], but never more than [`MAX_BATCH`] datagrams (so one wake-up
    /// covers it and the qdisc's per-flow limit, 100 packets by default for `fq`, is safe).
    fn horizon(&self) -> Duration {
        if !self.kernel_paced {
            return LEAD;
        }
        #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
        let batch_ns = (self.slot_ns * (self.packets_per_datagram * MAX_BATCH) as f64) as u64;
        KERNEL_HORIZON.min(Duration::from_nanos(batch_ns))
    }

    /// When the pacer thread should service this flow next: the departure of the next
    /// datagram, or for a kernel-paced flow the moment half of its horizon is left.
    pub(crate) fn wake_at(&self) -> Instant {
        let due = self.next_due();
        if self.kernel_paced {
            due.checked_sub(self.horizon() / 2).unwrap_or(due)
        } else {
            due
        }
    }

    /// Whether the flow currently sends ahead with transmit times.
    #[cfg(test)]
    pub(crate) fn is_kernel_paced(&self) -> bool {
        self.kernel_paced
    }

    /// Departure time of the packet at position `n` (`n >= anchor_n`).
    fn departure(&self, n: u64) -> Instant {
        #[allow(clippy::cast_precision_loss)]
        let packets = n.saturating_sub(self.anchor_n) as f64;
        let ns = packets * self.slot_ns / (1.0 + self.adjust);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let offset = Duration::from_nanos(ns.max(0.0) as u64);
        self.anchor_t + offset
    }

    /// The departure time of the next datagram.
    pub(crate) fn next_due(&self) -> Instant {
        self.departure(self.n)
    }

    /// Changes the rate adjustment without moving the schedule: re-anchors at position `n`.
    fn set_adjust(&mut self, n: u64, adjust: f64) {
        self.anchor_t = self.departure(n);
        self.anchor_n = n;
        self.adjust = adjust;
        #[allow(clippy::cast_possible_truncation)]
        self.shared
            .stats
            .rate_adjust_ppb
            .store((adjust * 1e9) as i64, Ordering::Relaxed);
    }

    /// Sends every datagram that is due at `now` (at most [`MAX_BATCH`]).
    pub(crate) fn service(&mut self, now: Instant) -> Serviced {
        if self.shared.closed.load(Ordering::Acquire) {
            return Serviced::Closed;
        }
        // The thread wakes for every flow. A kernel-paced flow whose own wake-up is more than a
        // quarter horizon away has enough in the kernel and waits (a sink swap waits with it);
        // one that is closer refills now. Sending early costs no accuracy (every datagram
        // carries its transmit time), and it gathers the wake-ups of all kernel-paced flows
        // into about one per quarter horizon instead of one per flow.
        if self.kernel_paced && now + self.horizon() / 4 < self.wake_at() {
            return Serviced::Next(self.wake_at());
        }
        let shared = Arc::clone(&self.shared);
        let stats = &shared.stats;
        let mut due = self.next_due();
        if now > due + MAX_LATE {
            self.anchor_t = now;
            self.anchor_n = self.n;
            due = now;
            stats.resyncs.inc();
        }
        let mut count = 0;
        {
            let mut q = shared.lock();
            if let Some(sink) = q.new_sink.take() {
                self.sink = sink;
                self.kernel_paced = !self.pre_shaped && self.sink.kernel_paced();
            }
            if let Some(bitrate) = q.new_bitrate.take() {
                // Re-anchor at the next packet: what is queued keeps its place and leaves at
                // the new rate from here on.
                self.anchor_t = self.departure(self.n);
                self.anchor_n = self.n;
                #[allow(clippy::cast_precision_loss)]
                {
                    self.slot_ns = (TS_PACKET_SIZE * 8) as f64 * 1e9 / bitrate as f64;
                }
                q.capacity = super::capacity_for(bitrate, self.max_delay);
                due = self.next_due();
            }
            let header_len = self.sink.header_len();
            let horizon = self.horizon();
            self.departures.clear();
            while due <= now + horizon && count < MAX_BATCH {
                if self.pre_shaped && q.packets.is_empty() {
                    // Nothing to send: the schedule waits for the producer.
                    stats.underruns.inc();
                    break;
                }
                let mut buf = std::mem::take(&mut self.bufs[count]);
                buf.clear();
                buf.resize(header_len, 0);
                self.sink.write_header(&mut buf[..header_len], due);
                for _ in 0..self.packets_per_datagram {
                    let start = buf.len();
                    match q.packets.pop_front() {
                        Some(packet) => {
                            buf.extend_from_slice(&packet);
                            stats.payload_packets.inc();
                            if !self.pre_shaped {
                                let n = self.n;
                                self.on_pcr(&mut buf[start..start + TS_PACKET_SIZE], n);
                            }
                        }
                        // Pre-shaped: a short datagram rather than invented padding.
                        None if self.pre_shaped => break,
                        None => {
                            buf.resize(start + TS_PACKET_SIZE, 0);
                            let _ = write_null_packet(&mut buf[start..]);
                            stats.null_packets.inc();
                        }
                    }
                    // 204-byte mode: 16 zero bytes after each packet.
                    buf.resize(start + self.wire_packet, 0);
                    self.n += 1;
                }
                self.bufs[count] = buf;
                self.departures.push(due);
                count += 1;
                due = self.next_due();
            }
            if q.over_high_water && q.packets.len() * HIGH_WATER * 2 < q.capacity {
                q.over_high_water = false;
            }
        }
        if count > 0 {
            let datagrams: Vec<&[u8]> = self.bufs[..count].iter().map(Vec::as_slice).collect();
            let report = if self.kernel_paced {
                self.sink.send_at(&datagrams, &self.departures)
            } else {
                self.sink.send(&datagrams)
            };
            stats.datagrams.add(report.sent as u64);
            stats.send_dropped.add(report.dropped as u64);
            stats.send_errors.add(report.errors as u64);
        }
        if self.kernel_paced {
            Serviced::Next(self.wake_at())
        } else {
            Serviced::Next(due)
        }
    }

    fn on_pcr(&mut self, packet: &mut [u8], n: u64) {
        let stats = Arc::clone(&self.shared.stats);
        match self.pcr.restamp(packet, n) {
            PcrEvent::None => {}
            PcrEvent::Anchored { reference } => {
                stats.pcr_discontinuities.inc();
                if reference && let Some(s) = &mut self.steering {
                    s.reset_error();
                }
            }
            PcrEvent::Restamped { reference, error } => {
                stats.pcr_restamped.inc();
                if reference && let Some(s) = &mut self.steering {
                    #[allow(clippy::cast_precision_loss)]
                    let error_s = error as f64 / PCR_HZ as f64;
                    let adjust = s.update(error_s, n, self.slot_ns * 1e-9);
                    self.set_adjust(n, adjust);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::SendReport;
    use super::*;
    use gammity_ts::packet::{SYNC_BYTE, TsPacket};
    use gammity_ts::pcr::Pcr;

    /// Records every datagram with the time it was handed over.
    #[derive(Default, Clone)]
    struct Capture(Arc<Mutex<Vec<Vec<u8>>>>);

    impl PacedSink for Capture {
        fn send(&mut self, datagrams: &[&[u8]]) -> SendReport {
            let mut all = self.0.lock().unwrap();
            all.extend(datagrams.iter().map(|d| d.to_vec()));
            SendReport {
                sent: datagrams.len(),
                ..SendReport::default()
            }
        }
    }

    fn cfg(bitrate: u64, packet_size: usize) -> FlowConfig {
        FlowConfig {
            name: "test".into(),
            bitrate,
            packets_per_datagram: 7,
            packet_size,
            max_delay: Duration::from_millis(200),
            clock: ClockMode::FollowPcr,
            shaping: Shaping::Pad,
        }
    }

    fn flow(cfg: &FlowConfig, start: Instant) -> (Flow, Arc<Shared>, Capture) {
        let stats = Arc::new(CbrStats::default());
        let capacity = super::super::queue_capacity(cfg);
        let shared = Arc::new(Shared::new(capacity, stats, cfg.shaping == Shaping::Pad));
        let capture = Capture::default();
        let f = Flow::new(cfg, Box::new(capture.clone()), Arc::clone(&shared), start);
        (f, shared, capture)
    }

    /// Services the flow every millisecond up to `until_ms` after `start`.
    fn run(f: &mut Flow, start: Instant, until_ms: u64) {
        for ms in 0..=until_ms {
            f.service(start + Duration::from_millis(ms));
        }
    }

    fn es_packet(pid: u16, pcr: Option<Pcr>) -> [u8; TS_PACKET_SIZE] {
        let mut p = [0x55u8; TS_PACKET_SIZE];
        p[0] = SYNC_BYTE;
        p[1] = (pid >> 8) as u8 & 0x1F;
        p[2] = pid as u8;
        p[3] = 0x10;
        if let Some(pcr) = pcr {
            p[3] = 0x30;
            p[4] = 7;
            p[5] = 0x10;
            p[6..12].copy_from_slice(&pcr.to_bytes());
        }
        p
    }

    #[test]
    fn schedule_matches_the_bitrate_and_pads_with_nulls() {
        // 1.504 Mbit/s: one packet per ms, one 7-packet datagram per 7 ms.
        let start = Instant::now();
        let c = cfg(1_504_000, 188);
        let (mut f, shared, capture) = flow(&c, start);
        shared.push(&es_packet(0x100, None), "t");
        assert_eq!(
            f.service(start),
            Serviced::Next(start + Duration::from_millis(7))
        );
        // Up to one second: datagrams 0..=142 are due (7 ms apart).
        run(&mut f, start, 1000);
        let all = capture.0.lock().unwrap();
        assert_eq!(all.len(), 143);
        assert!(all.iter().all(|d| d.len() == 7 * 188));
        let stats = &shared.stats;
        assert_eq!(stats.payload_packets.get(), 1);
        assert_eq!(stats.null_packets.get(), 143 * 7 - 1);
        assert_eq!(TsPacket::from_slice(&all[0][..188]).unwrap().pid(), 0x100);
        assert_eq!(
            TsPacket::from_slice(&all[0][188..376]).unwrap().pid(),
            PID_NULL
        );
    }

    #[test]
    fn ts_size_204_appends_sixteen_zero_bytes() {
        let start = Instant::now();
        let (mut f, shared, capture) = flow(&cfg(1_504_000, 204), start);
        shared.push(&es_packet(0x100, None), "t");
        f.service(start);
        let all = capture.0.lock().unwrap();
        assert_eq!(all[0].len(), 7 * 204);
        for i in 0..7 {
            let p = &all[0][i * 204..(i + 1) * 204];
            assert_eq!(p[0], SYNC_BYTE);
            assert!(p[188..].iter().all(|&b| b == 0));
        }
    }

    #[test]
    fn overrun_is_counted_and_excess_dropped() {
        let start = Instant::now();
        let c = cfg(1_504_000, 188);
        let capacity = super::super::queue_capacity(&c);
        let (_f, shared, _) = flow(&c, start);
        let packet = es_packet(0x100, None);
        let mut burst = Vec::new();
        for _ in 0..capacity + 50 {
            burst.extend_from_slice(&packet);
        }
        let queued = shared.push(&burst, "t");
        assert_eq!(queued, capacity);
        assert_eq!(shared.stats.dropped_packets.get(), 50);
        assert_eq!(shared.stats.overruns.get(), 1);
        // Nulls of the source are not queued.
        let mut null = [0xFFu8; TS_PACKET_SIZE];
        write_null_packet(&mut null).unwrap();
        shared.push(&null, "t");
        assert_eq!(shared.stats.stripped_nulls.get(), 1);
    }

    #[test]
    fn pcrs_are_linear_in_position() {
        let start = Instant::now();
        let (mut f, shared, capture) = flow(&cfg(1_504_000, 188), start);
        // A PCR every 40 ms of source time, delivered in bursts.
        for i in 0..10u64 {
            let pcr = Pcr::from_27mhz(1_000_000 + i * 40 * 27_000);
            shared.push(&es_packet(0x100, Some(pcr)), "t");
            for _ in 0..3 {
                shared.push(&es_packet(0x100, None), "t");
            }
        }
        run(&mut f, start, 1000);
        let all = capture.0.lock().unwrap();
        let mut seen = Vec::new();
        for (d, datagram) in all.iter().enumerate() {
            for (i, p) in datagram.chunks(188).enumerate() {
                if let Some(pcr) = TsPacket::from_slice(p).unwrap().pcr() {
                    seen.push(((d * 7 + i) as u64, pcr));
                }
            }
        }
        assert_eq!(seen.len(), 10);
        let (n0, p0) = seen[0];
        for (n, pcr) in &seen {
            assert_eq!(pcr.ticks_since(p0), (n - n0) * 27_000, "packet {n}");
        }
    }

    #[test]
    fn pre_shaped_flow_is_paced_without_padding_or_restamping() {
        let start = Instant::now();
        let c = FlowConfig {
            shaping: Shaping::PreShaped,
            ..cfg(1_504_000, 188)
        };
        let (mut f, shared, capture) = flow(&c, start);
        // 21 packets: a PCR packet with an off-grid PCR, nulls (kept) and payload.
        let pcr = Pcr::from_27mhz(123_456);
        let mut input = Vec::new();
        input.extend_from_slice(&es_packet(0x100, Some(pcr)));
        let mut null = [0xFFu8; TS_PACKET_SIZE];
        write_null_packet(&mut null).unwrap();
        for i in 0..20 {
            if i % 2 == 0 {
                input.extend_from_slice(&null);
            } else {
                input.extend_from_slice(&es_packet(0x101, None));
            }
        }
        shared.push(&input, "t");
        assert_eq!(shared.stats.stripped_nulls.get(), 0);
        // Slots of 1 ms: datagram k is due at 7k ms. Before 14 ms only two datagrams.
        run(&mut f, start, 13);
        assert_eq!(capture.0.lock().unwrap().len(), 2);
        run(&mut f, start, 100);
        let all = capture.0.lock().unwrap();
        assert_eq!(all.len(), 3, "21 packets = 3 datagrams, nothing invented");
        let out: Vec<u8> = all.concat();
        assert_eq!(
            out, input,
            "packets unchanged (PCR not restamped, nulls kept)"
        );
        assert_eq!(shared.stats.null_packets.get(), 0);
        assert!(shared.stats.underruns.get() > 0);
    }

    #[test]
    fn a_pre_shaped_flow_changes_its_bitrate_without_losing_the_queue() {
        let start = Instant::now();
        let c = FlowConfig {
            shaping: Shaping::PreShaped,
            ..cfg(1_504_000, 188)
        };
        let (mut f, shared, capture) = flow(&c, start);
        assert!(!Shared::new(64, Arc::default(), true).set_bitrate(1_000_000));
        let input: Vec<u8> = (0..70).flat_map(|_| es_packet(0x101, None)).collect();
        shared.push(&input, "t");
        // 1 ms slots: datagrams at 0, 7 and 14 ms.
        run(&mut f, start, 15);
        assert_eq!(capture.0.lock().unwrap().len(), 3);
        // Twice the rate from the next packet (21) on: datagram k > 3 at 21 + (k - 3) * 3.5 ms.
        assert!(shared.set_bitrate(3_008_000));
        run(&mut f, start, 30);
        assert_eq!(
            capture.0.lock().unwrap().len(),
            6,
            "datagrams at 21, 24.5, 28 ms"
        );
        run(&mut f, start, 100);
        let all = capture.0.lock().unwrap();
        assert_eq!(all.concat(), input, "every queued packet, in order");
    }

    type TimedLog = Arc<Mutex<Vec<(Vec<u8>, Instant)>>>;

    /// A sink that takes transmit times: records each datagram with its departure.
    #[derive(Default, Clone)]
    struct Timed {
        sent: TimedLog,
        calls: Arc<Mutex<usize>>,
    }

    impl PacedSink for Timed {
        fn send(&mut self, _datagrams: &[&[u8]]) -> SendReport {
            panic!("a kernel-paced flow must call send_at");
        }

        fn kernel_paced(&self) -> bool {
            true
        }

        fn send_at(&mut self, datagrams: &[&[u8]], departures: &[Instant]) -> SendReport {
            assert_eq!(datagrams.len(), departures.len());
            *self.calls.lock().unwrap() += 1;
            let mut all = self.sent.lock().unwrap();
            all.extend(
                datagrams
                    .iter()
                    .map(|d| d.to_vec())
                    .zip(departures.iter().copied()),
            );
            SendReport {
                sent: datagrams.len(),
                ..SendReport::default()
            }
        }
    }

    #[test]
    fn kernel_paced_flow_sends_ahead_with_the_same_schedule() {
        // 1.504 Mbit/s: datagram k departs at 7k ms. Horizon 8 ms, wake 4 ms before.
        let start = Instant::now();
        let c = cfg(1_504_000, 188);
        let stats = Arc::new(CbrStats::default());
        let shared = Arc::new(Shared::new(super::super::queue_capacity(&c), stats, true));
        let sink = Timed::default();
        let mut f = Flow::new(&c, Box::new(sink.clone()), Arc::clone(&shared), start);
        assert!(f.is_kernel_paced());
        // No PCRs: the steering would move the schedule by a few microseconds.
        for _ in 0..10 {
            shared.push(&es_packet(0x100, None), "t");
        }
        // At start: datagrams due at 0 and 7 ms are within 8 ms; next departure 14 ms, so
        // the flow wants to be woken at 10 ms.
        assert_eq!(
            f.service(start),
            Serviced::Next(start + Duration::from_millis(10))
        );
        assert_eq!(sink.sent.lock().unwrap().len(), 2);
        // Woken early by another flow: nothing is sent while more than 2 ms (a quarter
        // horizon) are left; closer to its own wake-up it refills at once.
        f.service(start + Duration::from_millis(5));
        assert_eq!(*sink.calls.lock().unwrap(), 1);
        f.service(start + Duration::from_millis(9));
        assert_eq!(*sink.calls.lock().unwrap(), 2);
        assert_eq!(
            sink.sent.lock().unwrap().len(),
            3,
            "the datagram due at 14 ms"
        );
        // Service whenever it asks, for one second.
        let mut now = start;
        while now < start + Duration::from_secs(1) {
            match f.service(now) {
                Serviced::Next(t) => now = t.max(now + Duration::from_micros(1)),
                Serviced::Closed => unreachable!(),
            }
        }
        let sent = sink.sent.lock().unwrap();
        // Same departures as the user-space schedule: 7 ms apart, in order.
        for (k, (_, at)) in sent.iter().enumerate() {
            assert_eq!(
                *at,
                start + Duration::from_millis(7 * k as u64),
                "datagram {k}"
            );
        }
        assert!(sent.len() >= 143, "{}", sent.len());
        assert_eq!(shared.stats.payload_packets.get(), 10);
    }

    #[test]
    fn kernel_paced_horizon_is_capped_at_one_batch() {
        // 100 Mbit/s of 7-packet datagrams: 64 datagrams take 6.7 ms, less than 8 ms.
        let start = Instant::now();
        let c = cfg(100_000_000, 188);
        let stats = Arc::new(CbrStats::default());
        let shared = Arc::new(Shared::new(super::super::queue_capacity(&c), stats, true));
        let sink = Timed::default();
        let mut f = Flow::new(&c, Box::new(sink.clone()), shared, start);
        f.service(start);
        let n = sink.sent.lock().unwrap().len();
        assert!((60..=MAX_BATCH).contains(&n), "{n}");
        assert!(f.horizon() < KERNEL_HORIZON);
        // 8 Mbit/s (a datagram every 1.3 ms): about three datagrams per wake-up.
        let c = cfg(8_000_000, 188);
        let shared = Arc::new(Shared::new(
            super::super::queue_capacity(&c),
            Arc::default(),
            true,
        ));
        let sink = Timed::default();
        let mut f = Flow::new(&c, Box::new(sink.clone()), shared, start);
        let mut now = start;
        while now < start + Duration::from_secs(1) {
            if let Serviced::Next(t) = f.service(now) {
                now = t.max(now + Duration::from_micros(1));
            }
        }
        let calls = *sink.calls.lock().unwrap();
        let sent = sink.sent.lock().unwrap().len();
        assert!(sent >= 3 * calls - 3, "{calls} calls for {sent} datagrams");
    }

    #[test]
    fn pre_shaped_flows_stay_in_user_space() {
        let start = Instant::now();
        let c = FlowConfig {
            shaping: Shaping::PreShaped,
            ..cfg(1_504_000, 188)
        };
        let shared = Arc::new(Shared::new(64, Arc::default(), false));
        let f = Flow::new(&c, Box::new(Timed::default()), shared, start);
        assert!(!f.is_kernel_paced());
        assert_eq!(f.wake_at(), f.next_due());
    }

    #[test]
    fn falls_back_to_now_after_a_stall() {
        let start = Instant::now();
        let (mut f, shared, _) = flow(&cfg(1_504_000, 188), start);
        f.service(start);
        let later = start + Duration::from_secs(2);
        let next = f.service(later);
        assert_eq!(shared.stats.resyncs.get(), 1);
        assert!(matches!(next, Serviced::Next(t) if t > later));
    }

    #[test]
    fn steering_follows_a_faster_source() {
        // Feed the loop errors of a source that runs 100 ppm fast and check the adjustment
        // converges towards +100 ppm.
        let mut s = Steering::default();
        let slot = 0.001;
        let mut adjust = 0.0;
        let mut error = 0.0;
        for k in 0..200_000u64 {
            // 40 ms between PCRs; the error grows by (adjust - drift) * dt.
            error += (adjust - 100e-6) * 0.04;
            adjust = s.update(error, k * 40, slot);
        }
        assert!((adjust - 100e-6).abs() < 2e-6, "{adjust}");
        assert!(error.abs() < 1e-4, "{error}");
    }
}
