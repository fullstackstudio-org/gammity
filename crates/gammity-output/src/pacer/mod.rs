//! Constant-bitrate pacer: one shared thread that sends every CBR flow on its own clock.
//!
//! The UDP output with `cbr_kbps` (and later the MPTS mux of task 6.2) hands its packets to a
//! [`FlowHandle`]; the pacer thread takes them out at exactly the configured bitrate, fills
//! the gaps with null packets, rewrites the PCRs to match the new packet positions and sends
//! the datagrams through a [`PacedSink`]. The [`Output`](gammity_core::Output) trait does not
//! change: the output task only moves chunks from the bus into the flow.
//!
//! # Usage
//!
//! ```ignore
//! let pacer = Pacer::global()?;
//! let flow = pacer.register(FlowConfig::new("stream/out", 12_000_000), Box::new(sink))?;
//! flow.push(chunk.data());          // whole 188-byte packets, from any thread
//! flow.replace_sink(Box::new(new)); // e.g. a re-created socket
//! drop(flow);                       // unregisters; the pacer drops the sink
//! ```
//!
//! # Threading and clock
//!
//! One thread for all flows (started on first use), with its own monotonic clock
//! (`Instant`). It sleeps until the earliest departure of any flow (a `recv_timeout` on its
//! command channel, so a new flow wakes it), sends everything that is due, and sleeps again.
//! On Linux it asks for 1 ns timer slack and, unless `GAMMITY_PACER_RT=0` is set, for
//! `SCHED_FIFO` priority 10; without the permission it simply runs as a normal thread.
//! Datagrams of one flow that are due together go out in one `sendmmsg` call.
//!
//! # Kernel pacing (`settings.net.txtime`)
//!
//! A padding flow whose sink is [`PacedSink::kernel_paced`] is serviced differently: instead
//! of waking for every datagram, the thread hands the kernel everything due within the next
//! 8 ms (at most 64 datagrams), each with its scheduled departure as transmit time, and wakes
//! again when 4 ms of that are left; a wake-up for another flow also refills every
//! kernel-paced flow that is within 2 ms of its own, so the wake-ups of all of them gather.
//! The `fq` (or `etf`) qdisc then sends each datagram at its time. The schedule, the null padding and the PCR restamping are the same as in user
//! space: only who waits for the departure time changes. Pre-shaped flows always stay in
//! user space (their producer delivers just in time, so there is nothing to send ahead).
//!
//! # Schedule
//!
//! Packet `n` of a flow (null or payload, counting 188-byte packets) has the nominal
//! departure time `T(n) = T_a + (n - n_a) * 1504 / R / (1 + a)`, with `R` the target bitrate,
//! `(n_a, T_a)` an anchor and `a` the rate adjustment of the steering loop (below). A datagram
//! of `k` packets leaves at the time of its first packet. When the queue is empty at that
//! moment, null packets take the place of payload. A thread that falls more than 100 ms
//! behind (a stalled machine) restarts the schedule at the current time instead of bursting.
//!
//! # PCR restamping
//!
//! The PCR of a payload packet is rewritten to fit its position: `pcr = pcr_a + (n - n_a) *
//! 1504 * 27 MHz / R` per PCR PID (see [`pcr`] for the details, discontinuities and the
//! handling of more than one PCR PID). The PCRs are therefore exact in the transmit domain:
//! the difference between two PCRs equals the bit distance at the target bitrate, to within
//! one 27 MHz tick. That is what decoders and `tsp -P pcrverify` check.
//!
//! # Keeping PCR and PTS together (steering)
//!
//! PTS/DTS stay untouched, so the PCRs must keep following the *source* clock, or the
//! decoder buffer would slowly drain or overflow. For the reference PCR PID the restamper
//! reports `e = restamped - source` for every PCR: the queueing delay plus the drift between
//! the source clock and our monotonic clock. A PI loop (critically damped, ~30 s time
//! constant) turns the smoothed `e` into the rate adjustment `a` (at most ±500 ppm), so the
//! wall-clock departure rate follows the source while the bitrate *in PCR time* stays exactly
//! `R`. With [`ClockMode::Free`] there is no steering (the local clock is the output clock)
//! and every PCR PID is slewed by at most 370 ns per PCR instead.
//!
//! # Pre-shaped flows
//!
//! With [`Shaping::PreShaped`] the producer (the MPTS mux) already delivers a complete CBR
//! stream with its own PCR clock model. The pacer then only times it: one packet per slot,
//! unchanged, no null stripping, no padding, no restamping. [`FlowHandle::set_bitrate`]
//! changes its rate in place (queue and schedule continue), for a multiplex that restarts
//! with a new bitrate.
//!
//! # Above the target bitrate
//!
//! Packets wait in a bounded queue (`max_delay` worth of packets at the target bitrate). The
//! first time the queue passes half full, [`CbrStats::overruns`] counts up and a warning is
//! logged (at most every 10 s); when it is full, packets are dropped and counted in
//! [`CbrStats::dropped_packets`]. Delaying first keeps short bursts intact; dropping bounds
//! the latency. Null packets of the source are removed on ingress, since the flow pads
//! itself.

mod flow;
mod pcr;
#[allow(unsafe_code)] // sendmmsg, prctl and sched_setscheduler; see `sys`.
pub(crate) mod sys;

use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock, mpsc};
use std::time::{Duration, Instant};

use gammity_ts::packet::TS_PACKET_SIZE;

pub use flow::CbrStats;
use flow::{Flow, Serviced, Shared};

/// Smallest queue of a flow, in packets.
const MIN_QUEUE_PACKETS: usize = 64;
/// Delay before the first datagram of a new flow.
const START_DELAY: Duration = Duration::from_millis(1);

/// Which clock the output PCRs follow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ClockMode {
    /// The first PCR PID of the stream steers the departure rate (an SPTS output).
    #[default]
    FollowPcr,
    /// The local monotonic clock is the output clock; every PCR PID is slewed towards its
    /// source (a mux of services with independent clocks).
    Free,
}

/// What the pacer does with the packets besides timing them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Shaping {
    /// Single-stream CBR: strip source nulls, pad empty slots with null packets and restamp
    /// the PCRs to the transmit position.
    #[default]
    Pad,
    /// The producer delivers a complete CBR stream on an exact slot grid with correct PCRs
    /// (the MPTS mux of task 6.2): packets go out unchanged, one per slot, nulls included.
    /// Nothing is inserted or rewritten; when the queue runs dry the schedule waits for the
    /// producer (counted in [`CbrStats::underruns`]) and catches up when packets arrive (a
    /// stall over 100 ms restarts the schedule). [`FlowConfig::clock`] is ignored.
    PreShaped,
}

/// Parameters of one CBR flow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlowConfig {
    /// Name used in log messages (for example `stream/output`).
    pub name: String,
    /// Target bitrate in bit/s, counted over 188-byte TS packets.
    pub bitrate: u64,
    /// TS packets per datagram, 1 to 7.
    pub packets_per_datagram: usize,
    /// Bytes per packet on the wire: 188, or 204 (16 zero bytes appended).
    pub packet_size: usize,
    /// Longest time a packet may wait in the queue before excess packets are dropped.
    pub max_delay: Duration,
    /// Clock the PCRs follow.
    pub clock: ClockMode,
    /// Padding and restamping, or a pre-shaped stream.
    pub shaping: Shaping,
}

impl FlowConfig {
    /// 7 packets of 188 bytes per datagram, 200 ms queue, PCR-following clock.
    pub fn new(name: impl Into<String>, bitrate: u64) -> Self {
        Self {
            name: name.into(),
            bitrate,
            packets_per_datagram: 7,
            packet_size: TS_PACKET_SIZE,
            max_delay: Duration::from_millis(200),
            clock: ClockMode::FollowPcr,
            shaping: Shaping::Pad,
        }
    }

    fn validate(&self) -> Result<(), PacerError> {
        if self.bitrate < 8 * TS_PACKET_SIZE as u64 {
            return Err(PacerError::Invalid("bitrate below one packet per second"));
        }
        if !(1..=7).contains(&self.packets_per_datagram) {
            return Err(PacerError::Invalid("packets per datagram must be 1 to 7"));
        }
        if !matches!(self.packet_size, 188 | 204) {
            return Err(PacerError::Invalid("packet size must be 188 or 204"));
        }
        if self.max_delay.is_zero() {
            return Err(PacerError::Invalid("max delay must not be 0"));
        }
        Ok(())
    }
}

/// Queue capacity of a flow in packets: `max_delay` at the target bitrate.
pub(crate) fn queue_capacity(cfg: &FlowConfig) -> usize {
    capacity_for(cfg.bitrate, cfg.max_delay)
}

/// Queue capacity in packets: `max_delay` at `bitrate`, at least [`MIN_QUEUE_PACKETS`].
pub(crate) fn capacity_for(bitrate: u64, max_delay: Duration) -> usize {
    let packets =
        u128::from(bitrate) * max_delay.as_micros() / (1_000_000 * TS_PACKET_SIZE as u128 * 8);
    usize::try_from(packets)
        .unwrap_or(usize::MAX)
        .max(MIN_QUEUE_PACKETS)
}

/// Outcome of one [`PacedSink::send`] call.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SendReport {
    /// Datagrams sent.
    pub sent: usize,
    /// Datagrams dropped without an error (send buffer full).
    pub dropped: usize,
    /// Datagrams lost to errors.
    pub errors: usize,
}

/// Where a flow's datagrams go. Called on the pacer thread: must never block.
pub trait PacedSink: Send + 'static {
    /// Bytes reserved before the TS packets of every datagram (12 for RTP).
    fn header_len(&self) -> usize {
        0
    }

    /// Writes the header of a datagram that departs at `departure` (its scheduled time).
    fn write_header(&mut self, header: &mut [u8], departure: Instant) {
        let _ = (header, departure);
    }

    /// Sends the datagrams in order.
    fn send(&mut self, datagrams: &[&[u8]]) -> SendReport;

    /// Whether the sink hands every datagram to the kernel with its transmit time
    /// ([`PacedSink::send_at`]), so the pacer may send datagrams ahead of their departure and
    /// the kernel releases them on time (`SO_TXTIME` with an `fq` or `etf` qdisc).
    fn kernel_paced(&self) -> bool {
        false
    }

    /// Sends the datagrams in order, `datagrams[i]` to leave at `departures[i]`. Called
    /// instead of [`PacedSink::send`] when [`PacedSink::kernel_paced`] is true.
    fn send_at(&mut self, datagrams: &[&[u8]], departures: &[Instant]) -> SendReport {
        let _ = departures;
        self.send(datagrams)
    }
}

/// Errors of the pacer.
#[derive(Debug, thiserror::Error)]
pub enum PacerError {
    /// The flow configuration is not usable.
    #[error("invalid CBR flow: {0}")]
    Invalid(&'static str),
    /// The pacer thread could not be started or is gone.
    #[error("the CBR pacer thread is not running")]
    NotRunning,
}

/// Handle to a pacer thread; [`Pacer::global`] is the shared one.
#[derive(Debug)]
pub struct Pacer {
    tx: mpsc::Sender<Flow>,
}

impl Pacer {
    /// The shared pacer of the process, started on first use.
    pub fn global() -> Result<&'static Pacer, PacerError> {
        static GLOBAL: OnceLock<Option<Pacer>> = OnceLock::new();
        GLOBAL
            .get_or_init(|| match Pacer::spawn("gammity-pacer") {
                Ok(p) => Some(p),
                Err(e) => {
                    tracing::error!("cannot start the CBR pacer thread: {e}");
                    None
                }
            })
            .as_ref()
            .ok_or(PacerError::NotRunning)
    }

    /// Starts a separate pacer thread. It ends when the handle and all its flows are gone.
    pub fn spawn(name: &str) -> std::io::Result<Pacer> {
        let realtime = std::env::var("GAMMITY_PACER_RT").map_or(true, |v| v != "0");
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name(name.to_owned())
            .spawn(move || run(&rx, realtime))?;
        Ok(Pacer { tx })
    }

    /// Adds a flow; packets pushed into the returned handle are sent through `sink`.
    pub fn register(
        &self,
        cfg: FlowConfig,
        sink: Box<dyn PacedSink>,
    ) -> Result<FlowHandle, PacerError> {
        cfg.validate()?;
        let stats = Arc::new(CbrStats::default());
        let shared = Arc::new(Shared::new(
            queue_capacity(&cfg),
            Arc::clone(&stats),
            cfg.shaping == Shaping::Pad,
        ));
        let flow = Flow::new(
            &cfg,
            sink,
            Arc::clone(&shared),
            Instant::now() + START_DELAY,
        );
        self.tx.send(flow).map_err(|_| PacerError::NotRunning)?;
        Ok(FlowHandle {
            shared,
            name: cfg.name,
        })
    }
}

/// The producer side of a CBR flow. Dropping it removes the flow from the pacer.
#[derive(Debug)]
pub struct FlowHandle {
    shared: Arc<Shared>,
    name: String,
}

impl FlowHandle {
    /// Queues whole 188-byte TS packets (a trailing partial packet is ignored). Returns the
    /// number of packets queued; nulls are skipped and packets beyond the queue are dropped
    /// (both counted in [`FlowHandle::stats`]).
    pub fn push(&self, packets: &[u8]) -> usize {
        self.shared.push(packets, &self.name)
    }

    /// Replaces the sink; the pacer switches at the next datagram.
    pub fn replace_sink(&self, sink: Box<dyn PacedSink>) {
        self.shared.replace_sink(sink);
    }

    /// Changes the bitrate of a [`Shaping::PreShaped`] flow (the multiplex restarted with a
    /// new bitrate); the queue and the schedule continue, at the new rate from the next
    /// packet on. Returns false, and changes nothing, for a padding flow.
    pub fn set_bitrate(&self, bitrate: u64) -> bool {
        self.shared.set_bitrate(bitrate)
    }

    /// Counters of the flow.
    pub fn stats(&self) -> Arc<CbrStats> {
        Arc::clone(&self.shared.stats)
    }
}

impl Drop for FlowHandle {
    fn drop(&mut self) {
        self.shared.closed.store(true, Ordering::Release);
    }
}

/// The pacer thread.
fn run(rx: &mpsc::Receiver<Flow>, realtime: bool) {
    if sys::tune_current_thread(realtime) {
        tracing::info!("CBR pacer thread runs with SCHED_FIFO");
    }
    let mut flows: Vec<Flow> = Vec::new();
    let mut connected = true;
    loop {
        let next = flows.iter().map(Flow::wake_at).min();
        let now = Instant::now();
        let received = match next {
            None if connected => rx.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected),
            None => return,
            Some(due) => {
                let wait = due.saturating_duration_since(now);
                if !connected {
                    std::thread::sleep(wait);
                    Err(mpsc::RecvTimeoutError::Timeout)
                } else if wait.is_zero() {
                    rx.try_recv().map_err(|e| match e {
                        mpsc::TryRecvError::Empty => mpsc::RecvTimeoutError::Timeout,
                        mpsc::TryRecvError::Disconnected => mpsc::RecvTimeoutError::Disconnected,
                    })
                } else {
                    rx.recv_timeout(wait)
                }
            }
        };
        match received {
            Ok(flow) => flows.push(flow),
            Err(mpsc::RecvTimeoutError::Disconnected) => connected = false,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        while let Ok(flow) = rx.try_recv() {
            flows.push(flow);
        }
        let now = Instant::now();
        flows.retain_mut(|flow| {
            // A bug in one flow must not stop the others.
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| flow.service(now))) {
                Ok(Serviced::Next(_)) => true,
                Ok(Serviced::Closed) => false,
                Err(_) => {
                    tracing::error!("CBR flow {flow:?} panicked and was removed");
                    false
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    type Seen = (usize, Option<Instant>, Option<Instant>);

    #[derive(Clone, Default)]
    struct Count(Arc<Mutex<Seen>>);

    impl PacedSink for Count {
        fn send(&mut self, datagrams: &[&[u8]]) -> SendReport {
            let mut c = self.0.lock().unwrap();
            let now = Instant::now();
            c.0 += datagrams.len();
            c.1.get_or_insert(now);
            c.2 = Some(now);
            SendReport {
                sent: datagrams.len(),
                ..SendReport::default()
            }
        }
    }

    #[test]
    fn rejects_bad_configs() {
        let ok = FlowConfig::new("t", 1_000_000);
        assert!(ok.validate().is_ok());
        assert!(
            FlowConfig {
                bitrate: 100,
                ..ok.clone()
            }
            .validate()
            .is_err()
        );
        assert!(
            FlowConfig {
                packets_per_datagram: 8,
                ..ok.clone()
            }
            .validate()
            .is_err()
        );
        assert!(
            FlowConfig {
                packet_size: 200,
                ..ok
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn queue_holds_max_delay_at_the_bitrate() {
        let mut cfg = FlowConfig::new("t", 15_040_000);
        assert_eq!(queue_capacity(&cfg), 2000); // 200 ms of 10_000 packets/s
        cfg.bitrate = 2000;
        assert_eq!(queue_capacity(&cfg), MIN_QUEUE_PACKETS);
    }

    #[test]
    fn thread_sends_at_the_bitrate_and_stops_on_drop() {
        let pacer = Pacer::spawn("pacer-test").unwrap();
        let sink = Count::default();
        let seen = |sink: &Count| {
            let (count, _, last) = *sink.0.lock().unwrap();
            (count, last.unwrap())
        };
        // 10.528 Mbit/s = 1000 datagrams of 7 packets per second.
        let flow = pacer
            .register(FlowConfig::new("t", 10_528_000), Box::new(sink.clone()))
            .unwrap();
        // The rate between two observations of the sink. Each wake-up sends every datagram due
        // by then, so the count at the time of a send follows the schedule within one datagram,
        // however late the pacer thread (or this thread) wakes. Measuring from the first send
        // instead would count the backlog of a late first wake-up as extra rate. A stall of
        // the whole machine (a busy test host) can still break one window: up to three
        // windows are measured, and a pacer that under- or over-sends fails all of them.
        std::thread::sleep(Duration::from_millis(100));
        let mut rates = Vec::new();
        for _ in 0..3 {
            let (c0, t0) = seen(&sink);
            std::thread::sleep(Duration::from_millis(400));
            let (c1, t1) = seen(&sink);
            #[allow(clippy::cast_precision_loss)]
            let rate = (c1 - c0) as f64 / t1.duration_since(t0).as_secs_f64();
            rates.push(rate);
            if (rate - 1000.0).abs() < 30.0 {
                break;
            }
        }
        assert!(
            rates.iter().any(|rate| (rate - 1000.0).abs() < 30.0),
            "{rates:?} datagrams/s"
        );
        stop_and_check(flow, &sink);
    }

    /// Drops `flow`, waits until the pacer has accounted its last send (the stats are counted
    /// after the sink returns), checks the stats against the sink and that nothing is sent any
    /// more.
    fn stop_and_check(flow: FlowHandle, sink: &Count) {
        let stats = flow.stats();
        drop(flow);
        let deadline = Instant::now() + Duration::from_secs(2);
        let after = loop {
            std::thread::sleep(Duration::from_millis(50));
            let count = sink.0.lock().unwrap().0;
            if stats.datagrams.get() == count as u64 || Instant::now() > deadline {
                break count;
            }
        };
        assert_eq!(stats.datagrams.get(), after as u64);
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(
            sink.0.lock().unwrap().0,
            after,
            "flow still running after drop"
        );
    }
}
